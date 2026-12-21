//! Bind one approved, offline wheel read to a live registration and task.
//! No lock is held during review. Only the project's private operation
//! directory stays locked while the caller supplies bytes.
use super::{Claim, Issue, ProjectLocation, Registration, Registry, SetupStore, registry};
use crate::setup::{LocalIssue, state};
use crate::staging::{StageError, StagedWheel, stage_wheel};
use slingy_core::inspection::plan::{
    Candidate, InputComparison, Plan, Request, WheelChoiceError, WheelKey, WheelReview, plan,
};
use std::fmt;
use std::fs::File;
use std::io::Read;

mod local;
mod retained;
pub use local::LocalWheelProposal;
pub use retained::Retention;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelPreparationError {
    Local(LocalIssue),
    Unregistered,
    NoPlan,
    Choice(WheelChoiceError),
    Source,
    SourceSize,
    NotRetained,
    InvalidRetained,
    RetentionUncertain,
    Changed,
    Stage(StageError),
}

impl fmt::Display for WheelPreparationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(issue) => issue.fmt(f),
            Self::Unregistered => {
                f.write_str("wheel preparation needs a completed Main registration")
            }
            Self::NoPlan => f.write_str("the selected task could not be planned"),
            Self::Choice(issue) => issue.fmt(f),
            Self::Source => f.write_str("select one owned wheel in a separate private library"),
            Self::SourceSize => f.write_str("the local wheel size differs from the lock entry"),
            Self::NotRetained => f.write_str("no retained wheel matches this Main and lock entry"),
            Self::InvalidRetained => f.write_str("the retained wheel failed verification and was left untouched"),
            Self::RetentionUncertain => f.write_str("wheel publication could not be confirmed. Review the retained copy before retrying"),
            Self::Changed => f.write_str("the reviewed task, registration or storage changed"),
            Self::Stage(issue) => issue.fmt(f),
        }
    }
}

impl std::error::Error for WheelPreparationError {}

impl From<LocalIssue> for WheelPreparationError {
    fn from(issue: LocalIssue) -> Self {
        Self::Local(issue)
    }
}

impl From<Issue> for WheelPreparationError {
    fn from(issue: Issue) -> Self {
        Self::Local(issue.into())
    }
}

impl From<registry::Issue> for WheelPreparationError {
    fn from(issue: registry::Issue) -> Self {
        Issue::Registry(issue).into()
    }
}

/// A live, one-use review. A caller must separately approve its source,
/// scope and byte budget. A registration grants no permission to prepare.
#[must_use]
pub struct WheelProposal<'a> {
    store: &'a SetupStore<'a>,
    checkout: &'a ProjectLocation,
    staging: ProjectLocation,
    registry: Registry<'a>,
    receipt: Registration,
    claim: Claim,
    request: Request<'a>,
    plan: Plan,
    key: WheelKey<'a>,
    limit: u64,
    process: u32,
}

impl fmt::Debug for WheelProposal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WheelProposal [private]")
    }
}

fn current_plan(
    checkout: &ProjectLocation,
    request: Request<'_>,
) -> Result<Plan, WheelPreparationError> {
    plan(checkout.project(), request)
        .ok()
        .and_then(|(_, plan)| plan)
        .ok_or(WheelPreparationError::NoPlan)
}

impl SetupStore<'_> {
    /// For trusted controllers with permission to inspect this checkout
    /// and open its existing private registry (SQLite may recover a journal).
    /// Never creates storage, contacts a provider or consumes artifact bytes.
    pub fn review_wheel<'a>(
        &'a self,
        checkout: &'a ProjectLocation,
        request: Request<'a>,
        key: WheelKey<'a>,
        limit: u64,
    ) -> Result<WheelProposal<'a>, WheelPreparationError> {
        self.check(checkout)?;
        state::check_preparation(checkout, self.home, &self.state, None)?;
        let registry = Registry::open(&self.state, checkout)?;
        let (receipt, claim) = registry
            .registered_claim()?
            .ok_or(WheelPreparationError::Unregistered)?;
        let staging = self.bound_staging(checkout, &claim)?;
        let plan = current_plan(checkout, request)?;
        plan.select_wheel(key, limit)
            .map_err(WheelPreparationError::Choice)?;
        let proposal = WheelProposal {
            store: self,
            checkout,
            staging,
            registry,
            receipt,
            claim,
            request,
            plan,
            key,
            limit,
            process: std::process::id(),
        };
        proposal.recheck()?;
        Ok(proposal)
    }
}

impl WheelProposal<'_> {
    pub fn registration(&self) -> &Registration {
        &self.receipt
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// Present the exact selected release and file with the task, case
    /// and target. The controller never supplies a replacement candidate.
    pub fn selected(&self) -> (&WheelReview, &Candidate) {
        self.plan
            .select_wheel(self.key, self.limit)
            .expect("the proposal owns the immutable reviewed choice")
    }

    fn check_locations(&self) -> Result<(), WheelPreparationError> {
        if self.process != std::process::id() {
            return Err(WheelPreparationError::Changed);
        }
        self.store.check(self.checkout)?;
        state::check_preparation(
            self.checkout,
            self.store.home,
            &self.store.state,
            Some(&self.staging),
        )?;
        if super::staging_identity(&self.store.state, &self.staging, self.checkout)?
            != self.claim.staging
            || !matches!(self.staging.project().probe("pending"), Ok(None))
        {
            return Err(WheelPreparationError::Changed);
        }
        Ok(())
    }

    fn recheck(&self) -> Result<(), WheelPreparationError> {
        self.check_locations()?;
        let fresh = current_plan(self.checkout, self.request)
            .map_err(|_| WheelPreparationError::Changed)?;
        if self.plan.compare_inputs(&fresh) != InputComparison::SameObservations
            || fresh.select_wheel(self.key, self.limit).is_err()
        {
            return Err(WheelPreparationError::Changed);
        }
        self.check_locations()?;
        let Some((receipt, claim)) = self.registry.registered_claim()? else {
            return Err(WheelPreparationError::Changed);
        };
        if self.receipt != receipt || self.claim != claim {
            return Err(WheelPreparationError::Changed);
        }
        Ok(())
    }

    /// After explicit approval, consume one controller-provided stream.
    /// The controller owns source access, timeouts and cancellation. A read
    /// may consume one extra byte beyond the approved size to detect overflow.
    /// Success returns a temporary stream only. A digest cannot establish
    /// publisher identity, archive safety, installability or task success.
    pub fn stage_approved(self, input: impl Read) -> Result<StagedWheel, WheelPreparationError> {
        self.with_staging(|directory, candidate, limit| {
            stage_wheel(directory, candidate, input, limit).map_err(WheelPreparationError::Stage)
        })
    }

    // Verify again before releasing the temporary copy to a caller.
    fn with_staging(
        &self,
        copy: impl FnOnce(&File, &Candidate, u64) -> Result<StagedWheel, WheelPreparationError>,
    ) -> Result<StagedWheel, WheelPreparationError> {
        let _operation = self.begin_operation()?;
        let directory = self
            .staging
            .project()
            .root
            .try_clone()
            .map(File::from)
            .map_err(|_| Issue::Location)?;
        let (_, candidate) = self.selected();
        let staged = copy(&directory, candidate, self.limit)?;
        self.recheck()?;
        Ok(staged)
    }

    fn begin_operation(&self) -> Result<registry::DirectoryLock, WheelPreparationError> {
        self.check_locations()?;
        let lock = registry::DirectoryLock::acquire(&self.staging)?;
        self.recheck()?;
        Ok(lock)
    }
}

//! The original process installed its file but did not record Main.
//! This path has no rename operation and cannot continue a staged draft.
use super::{
    Claim, Draft, Issue, ProjectLocation, Registration, Registry, fingerprint, index,
    staging_identity,
};
use crate::recovery::{Checked, Installed};
use rustix::fs::fsync;
use slingy_core::inspection::adoption::Bindings;
use std::fmt;

/// Review the missing registration only. Neither a database transaction
/// nor the operation lock remains held while the decision is outstanding.
#[must_use]
pub struct RegistrationReview<'a> {
    source: Source<'a>,
    checked: Checked,
    registry: Registry<'a>,
}

struct Source<'a> {
    state: &'a ProjectLocation,
    staging: &'a ProjectLocation,
    checkout: &'a ProjectLocation,
    claim: Claim,
    process: u32,
}

impl fmt::Debug for RegistrationReview<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RegistrationReview [private]")
    }
}

impl<'a> RegistrationReview<'a> {
    /// The caller needs current permission to inspect the checkout, Git
    /// index and private setup state under the same restrictions as a new
    /// proposal. SQLite may recover its journal. No setup step is replayed.
    pub fn new(
        state: &'a ProjectLocation,
        staging: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
    ) -> Result<Self, Issue> {
        let registry = Registry::open(state, checkout).map_err(Issue::Registry)?;
        let source = Source {
            state,
            staging,
            checkout,
            claim: registry.pending_claim().map_err(Issue::Registry)?,
            process: std::process::id(),
        };
        let checked = source.acquire()?.check(None).map_err(Issue::Staging)?;
        registry.confirm(&source.claim).map_err(Issue::Registry)?;
        Ok(Self {
            source,
            checked,
            registry,
        })
    }

    pub fn draft(&self) -> &Draft {
        &self.checked.draft
    }

    pub fn bindings(&self) -> &Bindings {
        &self.checked.bindings
    }

    /// Call only after fresh approval. Reacquire ownership, sync both
    /// directories in case the original process died during the move, then
    /// recheck the exact files and inputs before recording the original IDs.
    /// After an uncertain result, look up the receipt before retrying.
    pub fn approve_registration(mut self) -> Result<Registration, Issue> {
        let source = &self.source;
        let installed = source.acquire()?;
        self.registry
            .confirm(&source.claim)
            .map_err(Issue::Registry)?;
        fsync(&source.checkout.project().root)
            .and_then(|()| fsync(&source.staging.project().root))
            .map_err(|_| Issue::Reconcile)?;
        installed
            .check(Some(&self.checked))
            .map_err(Issue::Staging)?;
        self.registry
            .publish(&source.claim)
            .map_err(|_| Issue::Reconcile)
    }
}

impl<'a> Source<'a> {
    fn acquire(&self) -> Result<Installed<'a>, Issue> {
        if self.process != std::process::id()
            || staging_identity(self.state, self.staging, self.checkout)? != self.claim.staging
        {
            return Err(Issue::Location);
        }
        let installed = Installed::acquire(self.checkout, self.staging, self.claim.operation)
            .map_err(Issue::Staging)?;
        // Verify the plan against the independent intent record before
        // setting aside the installed definition for a fresh discovery.
        if fingerprint(
            &self.claim,
            installed.inputs().map_err(Issue::Staging)?,
            [self.state, self.staging, self.checkout],
        ) != self.claim.fingerprint
        {
            return Err(Issue::Changed);
        }
        index::check(self.checkout)?;
        Ok(installed)
    }
}

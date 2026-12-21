//! Resume one bound setup. Opening the registry can recover its journal,
//! so even looking up a receipt requires a separate, informed decision.
use super::{
    Draft, Issue, LocalIssue, ProjectLocation, Registration, Selection, Settings, SetupStore,
};
use crate::recovery::Placement;
use crate::registry::Target;
use crate::setup::RecoveryReview;
use slingy_core::inspection::adoption::Bindings;
use std::path::Path;

/// Show these paths only on the developer's foreground terminal.
pub struct LocalRecovery<'a> {
    pub checkout: &'a Path,
    pub state: &'a Path,
    pub step: RecoveryStep<'a>,
}

pub enum RecoveryStep<'a> {
    /// Authorises the database lookup and inspection of a pending operation.
    Inspect,
    /// Authorises only the displayed action on the original operation.
    /// An installed definition can never be moved by this decision.
    Finish {
        placement: Placement,
        draft: &'a Draft,
        bindings: &'a Bindings,
        inspection_gaps: u32,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResumeOutcome {
    /// No matching record at this location. Never infer that it is safe to
    /// create a replacement or remove files.
    NoRecord,
    /// A historical receipt only. Current project files were not verified.
    AlreadyRegistered(Registration),
    /// The private draft was installed and Main was registered.
    Installed(Registration),
    /// The draft was in the checkout already. Only registration was needed.
    Registered(Registration),
}

/// Use a trusted terminal and an idle checkout, as for [super::register_local].
/// A first approval permits SQLite journal recovery and review of the Git,
/// project and private setup evidence. A second approval is required to
/// continue. Returning false at either prompt leaves setup unapproved.
/// A missing registry or staging directory is never recreated.
pub fn resume_local(
    checkout: &ProjectLocation,
    confirm: impl FnMut(&LocalRecovery<'_>) -> bool,
) -> Result<Option<ResumeOutcome>, LocalIssue> {
    resume(checkout, Settings::current, confirm)
}

pub(super) fn resume(
    checkout: &ProjectLocation,
    settings: impl Fn() -> Result<Settings, LocalIssue>,
    mut confirm: impl FnMut(&LocalRecovery<'_>) -> bool,
) -> Result<Option<ResumeOutcome>, LocalIssue> {
    let selection = Selection::new(checkout, settings()?)?;
    let Some(state) = &selection.observed.registry else {
        return Ok(Some(ResumeOutcome::NoRecord));
    };
    let store = SetupStore::open(&selection.observed.base)?;
    // Inspect metadata only. Refuse a missing file before using connect,
    // which can otherwise initialise an absent database for fresh setup.
    let target = Target::inspect(state, checkout).map_err(Issue::Registry)?;
    if target.creates_database() {
        return Err(LocalIssue::Incomplete);
    }

    let root = checkout.normalized_path();
    let mut approve = |step| {
        if !confirm(&LocalRecovery {
            checkout: &root,
            state: &selection.state,
            step,
        }) {
            return Ok(false);
        }
        selection.recheck(settings()?)?;
        Ok::<_, LocalIssue>(true)
    };
    if !approve(RecoveryStep::Inspect)? {
        return Ok(None);
    }

    // Keep one checked connection throughout. The pending operation, its
    // review and final publication must all use the selected database.
    let registry = target.connect(state, checkout).map_err(Issue::Registry)?;
    if registry.pending().map_err(Issue::Registry)?.is_none() {
        let receipt = registry.registered().map_err(Issue::Registry)?;
        return Ok(Some(match receipt {
            Some(value) => ResumeOutcome::AlreadyRegistered(value),
            None => ResumeOutcome::NoRecord,
        }));
    }
    let pending = store.pending_in(checkout, &registry)?;
    let review = pending.review_in(registry)?;
    let (placement, draft, bindings) = match &review {
        RecoveryReview::Install(r) => (Placement::Staged, r.draft(), r.bindings()),
        RecoveryReview::Register(r) => (Placement::InCheckout, r.draft(), r.bindings()),
    };
    if !approve(RecoveryStep::Finish {
        placement,
        draft,
        bindings,
        inspection_gaps: pending.inspection_gaps(),
    })? {
        return Ok(None);
    }
    Ok(Some(match review {
        RecoveryReview::Install(r) => ResumeOutcome::Installed(r.approve_installation()?),
        RecoveryReview::Register(r) => ResumeOutcome::Registered(r.approve_registration()?),
    }))
}

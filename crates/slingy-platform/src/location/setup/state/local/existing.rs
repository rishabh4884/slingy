//! A project with its own definitions needs a private registration only.
//! The working files remain the developer's throughout the operation.
use super::{AdoptionReview, Issue, LocalIssue, Selection, Settings, SetupStore};
use crate::setup::AdoptOutcome;
use std::path::Path;

/// Terminal-only paths. Render these with the project, definition list,
/// inspection gaps and private access warnings from the live review.
pub struct LocalAdoption<'a> {
    pub checkout: &'a Path,
    pub state: &'a Path,
    pub create_below: Option<&'a Path>,
}

/// Register an existing project after a foreground decision. Disclose
/// private storage creation, possible SQLite journal recovery and the
/// unverified result. Declining leaves the registry database unopened.
/// No project file, Git record or private input is written or installed.
pub fn adopt_local(
    review: &AdoptionReview<'_>,
    confirm: impl FnOnce(&LocalAdoption<'_>) -> bool,
) -> Result<Option<AdoptOutcome>, LocalIssue> {
    adopt(review, Settings::current, confirm)
}

pub(super) fn adopt(
    review: &AdoptionReview<'_>,
    settings: impl Fn() -> Result<Settings, LocalIssue>,
    confirm: impl FnOnce(&LocalAdoption<'_>) -> bool,
) -> Result<Option<AdoptOutcome>, LocalIssue> {
    let checkout = review.location;
    review.recheck_existing().map_err(|_| Issue::Changed)?;
    let selection = Selection::new(checkout, settings()?)?;
    let observed = &selection.observed;
    let store = observed
        .registry
        .as_ref()
        .map(|_| SetupStore::open(&observed.base))
        .transpose()?;
    let proposal = if let Some(store) = &store {
        let proposal = store.propose_existing(review)?;
        if proposal.creates_registry() {
            return Err(LocalIssue::Incomplete);
        }
        Some(proposal)
    } else {
        None
    };
    let parent = observed.base.normalized_path();
    if !confirm(&LocalAdoption {
        checkout: &checkout.normalized_path(),
        state: &selection.state,
        create_below: proposal.is_none().then_some(parent.as_path()),
    }) {
        return Ok(None);
    }
    selection.recheck(settings()?)?;
    let outcome = match proposal {
        Some(proposal) => proposal.approve_registration()?,
        None => {
            review.recheck_existing().map_err(|_| Issue::Changed)?;
            let state = observed.create_state(&selection.anchor, checkout)?;
            let store = SetupStore::create(&state)?;
            let proposal = store.propose_existing(review)?;
            if !proposal.creates_registry() {
                return Err(Issue::Changed.into());
            }
            proposal.approve_registration()?
        }
    };
    Ok(Some(outcome))
}

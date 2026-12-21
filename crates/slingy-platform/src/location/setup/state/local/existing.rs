//! A project with its own definitions needs a private registration only.
//! The working files remain the developer's throughout the operation.
use super::{AdoptionReview, Issue, LocalIssue, Selection, Settings, SetupStore};
use crate::registry::Target;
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
    let target = if let Some(state) = &observed.registry {
        let target = Target::inspect(state, checkout).map_err(Issue::Registry)?;
        if target.creates_database() {
            return Err(LocalIssue::Incomplete);
        }
        Some(target)
    } else {
        None
    };
    let parent = observed.base.normalized_path();
    if !confirm(&LocalAdoption {
        checkout: &checkout.normalized_path(),
        state: &selection.state,
        create_below: target.is_none().then_some(parent.as_path()),
    }) {
        return Ok(None);
    }
    selection.recheck(settings()?)?;
    review.recheck_existing().map_err(|_| Issue::Changed)?;
    let outcome = match target {
        Some(target) => SetupStore::open(&observed.base)?.adopt(review, Some(target))?,
        None => {
            let state = observed.create_state(&selection.anchor, checkout)?;
            SetupStore::create(&state)?.adopt(review, None)?
        }
    };
    Ok(Some(outcome))
}

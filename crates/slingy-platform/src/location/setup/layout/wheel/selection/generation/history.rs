//! A page of local observations, with no authority to launch or restore.
//! Use checkpoint numbers for display. Keep raw generation IDs private.
use super::{
    Error, GenerationCheckpoint, ProjectLocation, Registry, Result, SetupStore,
    WheelPreparationError,
};
use crate::registry::GenerationEntry;
use crate::setup::state;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationChange {
    Initial,
    /// Selected a newly prepared directory.
    Switch,
    /// The same directory and runtime passed a different review.
    Recheck,
    /// Reverified and selected an older directory.
    Restore,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HistoryEntry(GenerationEntry);

impl HistoryEntry {
    pub fn checkpoint(self) -> GenerationCheckpoint {
        GenerationCheckpoint(self.0.record)
    }

    /// Earliest checkpoint that selected this generation.
    pub fn first_revision(self) -> u64 {
        self.0.first_revision
    }

    /// Wall clock in Unix seconds. Order by revision even if clocks change.
    pub fn published_at(self) -> i64 {
        self.0.published_at
    }

    pub fn change(self) -> GenerationChange {
        let checkpoint = self.checkpoint();
        if checkpoint.revision() == 1 {
            GenerationChange::Initial
        } else if checkpoint.previous() == Some(checkpoint.id()) {
            GenerationChange::Recheck
        } else if self.first_revision() == checkpoint.revision() {
            GenerationChange::Switch
        } else {
            GenerationChange::Restore
        }
    }

    /// Compare the recorded runtime, task and inputs together. A match
    /// cannot establish identical outputs or current availability.
    pub fn same_review(self, other: Self) -> bool {
        self.0.record.evidence == other.0.record.evidence
    }
}

impl fmt::Debug for HistoryEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HistoryEntry")
            .field("revision", &self.checkpoint().revision())
            .field("change", &self.change())
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct GenerationHistory {
    active: Option<GenerationCheckpoint>,
    entries: Vec<HistoryEntry>,
}

impl GenerationHistory {
    /// Current selection at lookup time, including on older pages.
    pub fn active(&self) -> Option<GenerationCheckpoint> {
        self.active
    }

    /// Newest to oldest. No prefix or approved input is opened for this lookup.
    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    /// Inclusive upper revision for the next page. Later switches append
    /// entries and cannot shift the boundary into the current page.
    pub fn next_through(&self) -> Option<u64> {
        let oldest = self.entries.last()?.checkpoint().revision();
        (oldest > 1).then_some(oldest - 1)
    }
}

impl SetupStore<'_> {
    /// Read a verified page from the existing registry in read-only mode.
    /// A pending journal needs separate recovery. The caller must still
    /// establish the storage location and authority to read local state.
    pub fn generation_history(
        &self,
        checkout: &ProjectLocation,
        through: Option<u64>,
        limit: usize,
    ) -> Result<GenerationHistory> {
        if through == Some(0) || !(1..=128).contains(&limit) {
            return Err(Error::InvalidPage);
        }
        self.check(checkout).map_err(WheelPreparationError::from)?;
        state::check_preparation(checkout, self.home, &self.state, None)
            .map_err(WheelPreparationError::from)?;
        let registry = Registry::open_read_only(&self.state, checkout)?;
        let (_, claim) = registry
            .registered_claim()?
            .ok_or(WheelPreparationError::Unregistered)?;
        let staging = self
            .bound_staging(checkout, &claim)
            .map_err(WheelPreparationError::from)?;
        let recheck = || {
            state::check_preparation(checkout, self.home, &self.state, Some(&staging))
                .map_err(WheelPreparationError::from)
        };
        recheck()?;
        let (active, entries) = registry.generation_page(&claim, through, limit)?;
        recheck()?;
        if through.is_some() && entries.is_empty() {
            return Err(Error::UnknownCheckpoint);
        }
        Ok(GenerationHistory {
            active: active.map(GenerationCheckpoint),
            entries: entries.into_iter().map(HistoryEntry).collect(),
        })
    }
}

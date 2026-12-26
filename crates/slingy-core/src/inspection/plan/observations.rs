use super::{Plan, Selection, verification};
use crate::inspection::observations::{Observations, Observer};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Area {
    Selection,
    Definitions,
    Paths,
    Manifests,
    Python,
    Preferences,
}

// This order and the presence marker for each area define the v1 encoding.
const AREAS: [Area; 6] = [
    Area::Selection,
    Area::Definitions,
    Area::Paths,
    Area::Manifests,
    Area::Python,
    Area::Preferences,
];

#[derive(Debug, PartialEq, Eq)]
pub enum InputComparison {
    /// Only the selected context and the observations made during planning.
    SameObservations,
    Changed(Vec<Area>),
    /// A source operation failed during one or both reviews.
    Incomplete,
}

impl Plan {
    /// Private evidence for a local generation review. Never print or share
    /// this value. Recompute from a fresh plan on reopen. Plans without
    /// checks can still have an identity. A match cannot certify a run,
    /// unread inputs, chosen builds or permission to activate.
    pub fn generation_evidence(&self) -> Option<[u8; 32]> {
        let checks = self.generation_checks.as_ref()?;
        if self.wheel_review_limited
            || self
                .checks
                .iter()
                .map(String::as_str)
                .ne(self.verification.iter().map(|v| v.check()))
            || *checks != verification::Evidence::capture(&self.verification)
        {
            return None;
        }
        let mut hash = Sha256::new()
            .chain_update(b"slingy-local-generation-plan-v1")
            .chain_update(self.generation_wheels()?);
        checks.bind(&mut hash);
        for area in AREAS {
            let observed = self.observations.observed.get(&area);
            hash.update([u8::from(observed.is_some())]);
            if let Some(bytes) = observed {
                hash.update(bytes);
            }
        }
        Some(hash.finalize().into())
    }

    /// Compare two live plans. Each must come from a fresh planning pass so
    /// new data exclusions apply before reading any source or metadata.
    ///
    /// This cannot establish the identity of unread data, project-wide
    /// consistency, available tools or authority to carry out an action.
    pub fn compare_inputs(&self, other: &Plan) -> InputComparison {
        let (a, b) = (&self.observations, &other.observations);
        if a.failed || b.failed {
            return InputComparison::Incomplete;
        }
        let changed: Vec<_> = AREAS
            .into_iter()
            .filter(|area| a.observed.get(area) != b.observed.get(area))
            .collect();
        if changed.is_empty() {
            InputComparison::SameObservations
        } else {
            InputComparison::Changed(changed)
        }
    }
}

pub(super) fn finish(
    mut observer: Observer<'_, Area>,
    selection: &Selection,
) -> Observations<Area> {
    observer.stage(Area::Selection);
    observer.record(1, "task", Some(selection.task.as_bytes()));
    observer.record(2, "case", selection.case.as_ref().map(String::as_bytes));
    observer.record(3, "target", selection.target.as_ref().map(String::as_bytes));
    observer.finish()
}

use super::{Plan, Selection};
use crate::inspection::observations::{Observations, Observer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Area {
    Selection,
    Definitions,
    Paths,
    Manifests,
    Python,
    Preferences,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputComparison {
    /// Only the selected context and the observations made during planning.
    SameObservations,
    Changed(Vec<Area>),
    /// A source operation failed during one or both reviews.
    Incomplete,
}

impl Plan {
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
        let changed: Vec<_> = [
            Area::Selection,
            Area::Definitions,
            Area::Paths,
            Area::Manifests,
            Area::Python,
            Area::Preferences,
        ]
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

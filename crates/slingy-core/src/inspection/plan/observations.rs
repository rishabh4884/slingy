//! Compare two passive reviews without retaining a second copy of private
//! data or probing old paths after the input declarations have changed.
use super::{Entry, Plan, Selection, Source};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;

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

pub(super) struct Observations {
    observed: BTreeMap<Area, [u8; 32]>,
    failed: bool,
}

// Even a digest of a private setting should not appear in diagnostic output.
impl fmt::Debug for Observations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Observations [private]")
    }
}

pub(super) struct Observer<'a> {
    inner: &'a dyn Source,
    area: Area,
    observed: RefCell<BTreeMap<Area, Sha256>>,
    failed: Cell<bool>,
}

impl<'a> Observer<'a> {
    pub(super) fn new(inner: &'a dyn Source) -> Self {
        Self {
            inner,
            area: Area::Definitions,
            observed: RefCell::default(),
            failed: Cell::new(false),
        }
    }

    pub(super) fn stage(&mut self, area: Area) -> &Self {
        self.area = area;
        self
    }

    // Frame variable-length fields and keep an independent stream for each
    // stage. Read order is part of the observation, so changed discovery
    // paths conservatively invalidate the corresponding stage.
    fn record(&self, operation: u8, path: &str, value: Option<&[u8]>) {
        let mut areas = self.observed.borrow_mut();
        let state = areas.entry(self.area).or_insert_with(|| {
            let mut hash = Sha256::new();
            hash.update(b"slingy-inputs-v1");
            hash
        });
        state.update([operation]);
        state.update((path.len() as u64).to_le_bytes());
        state.update(path.as_bytes());
        match value {
            Some(bytes) => {
                state.update([1]);
                state.update((bytes.len() as u64).to_le_bytes());
                state.update(bytes);
            }
            None => state.update([0]),
        }
    }

    pub(super) fn finish(mut self, selection: &Selection) -> Observations {
        self.area = Area::Selection;
        self.record(1, "task", Some(selection.task.as_bytes()));
        self.record(2, "case", selection.case.as_ref().map(String::as_bytes));
        self.record(3, "target", selection.target.as_ref().map(String::as_bytes));
        Observations {
            observed: self
                .observed
                .into_inner()
                .into_iter()
                .map(|(area, hash)| (area, hash.finalize().into()))
                .collect(),
            failed: self.failed.get(),
        }
    }
}

impl Source for Observer<'_> {
    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
        let value = self
            .inner
            .read(path, limit)
            .inspect_err(|_| self.failed.set(true))?;
        self.record(1, path, value.as_ref().map(String::as_bytes));
        Ok(value)
    }

    fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
        let value = self
            .inner
            .probe(path)
            .inspect_err(|_| self.failed.set(true))?;
        self.record(
            2,
            path,
            match value {
                Some(Entry::File) => Some(b"file"),
                Some(Entry::Directory) => Some(b"directory"),
                None => None,
            },
        );
        Ok(value)
    }

    fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
        let value = self
            .inner
            .identity(path)
            .inspect_err(|_| self.failed.set(true))?;
        if let Some((device, inode)) = value {
            let mut bytes = [0; 16];
            bytes[..8].copy_from_slice(&device.to_le_bytes());
            bytes[8..].copy_from_slice(&inode.to_le_bytes());
            self.record(3, path, Some(&bytes));
        } else {
            self.record(3, path, None);
        }
        Ok(value)
    }
}

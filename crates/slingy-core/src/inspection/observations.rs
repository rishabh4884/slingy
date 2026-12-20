//! Compare two passive reviews without retaining a second copy of private
//! data or probing old paths after the input declarations have changed.
use super::{Entry, Source};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;

pub(super) struct Observations<K> {
    pub(super) observed: BTreeMap<K, [u8; 32]>,
    pub(super) failed: bool,
}

// Even a digest of a private setting should not appear in diagnostic output.
impl<K> fmt::Debug for Observations<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Observations [private]")
    }
}

pub(super) struct Observer<'a, K> {
    inner: &'a dyn Source,
    area: K,
    observed: RefCell<BTreeMap<K, Sha256>>,
    failed: Cell<bool>,
}

impl<'a, K: Ord + Copy> Observer<'a, K> {
    pub(super) fn new(inner: &'a dyn Source, area: K) -> Self {
        Self {
            inner,
            area,
            observed: RefCell::default(),
            failed: Cell::new(false),
        }
    }

    pub(super) fn stage(&mut self, area: K) -> &Self {
        self.area = area;
        self
    }

    // Frame variable-length fields and keep an independent stream for each
    // stage. Read order is part of the observation, so changed discovery
    // paths conservatively invalidate the corresponding stage.
    pub(super) fn record(&self, operation: u8, path: &str, value: Option<&[u8]>) {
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

    pub(super) fn finish(self) -> Observations<K> {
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

impl<K: Ord + Copy> Source for Observer<'_, K> {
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

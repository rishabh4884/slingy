//! The safe native APIs clone a whole inode. A length check before that
//! syscall cannot bound a growing Main file. Only clone from a closed writer's
//! verified output in this exclusively controlled draft. Never reuse old
//! captures or accept a caller-supplied clone source.
use super::{Error, Result, disk::Stamp, running};
use rustix::io::Errno;
use std::collections::BTreeMap;
use std::fs::File;
use std::sync::atomic::AtomicBool;

/// Selected before review. Both options require approval and enough space
/// for the entire bounded byte copy, even on a clone-capable volume.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CaptureMethod {
    /// Stream every file directly from its reviewed Main descriptor.
    #[default]
    Copy,
    /// Stream the first occurrence. Try to clone repeated nonempty content
    /// with matching owner execute permission from the private draft. Copy
    /// other files and use a bounded copy if cloning is unsupported. No
    /// fallback after an ambiguous result or a permission or storage error.
    /// No blocks are reserved for later writes, which can still run out
    /// of space as the files diverge.
    CloneOrCopy,
}

/// Regular files in the verified capture, by the operation that created
/// their contents. A successful clone says nothing about physical savings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureTransfers {
    pub cloned_files: usize,
    pub copied_files: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key {
    pub bytes: u64,
    pub digest: [u8; 32],
    executable: bool,
}

impl Key {
    pub fn new(stamp: &Stamp, digest: [u8; 32]) -> Self {
        Self {
            bytes: stamp.size(),
            digest,
            executable: stamp.executable(),
        }
    }
}

// One pinned read-only descriptor per group. Pick the most repeated bytes,
// breaking ties by the key so traversal order cannot change eligibility.
const MAX_GROUPS: usize = 32;

#[derive(Default)]
pub(super) struct Plan(BTreeMap<Key, usize>);

impl Plan {
    pub fn count(&mut self, key: Key) {
        if key.bytes != 0 {
            *self.0.entry(key).or_default() += 1;
        }
    }

    pub fn select(self) -> Self {
        let mut repeated: Vec<_> = self.0.into_iter().filter(|(_, count)| *count > 1).collect();
        repeated.sort_unstable_by_key(|(key, count)| {
            (std::cmp::Reverse(key.bytes * (*count as u64 - 1)), *key)
        });
        Self(repeated.into_iter().take(MAX_GROUPS).collect())
    }

    pub fn candidates(&self) -> usize {
        self.0.values().map(|count| count - 1).sum()
    }
}

struct Seed {
    reader: File,
    stamp: Stamp,
}

pub(super) struct Sources<'a> {
    plan: &'a Plan,
    seeds: BTreeMap<Key, Seed>,
    pub transfers: CaptureTransfers,
    backend: Backend,
}

pub(super) type Backend = fn(&File, &Stamp, &File, &str) -> Result<Destination>;

pub(super) enum Destination {
    Empty(File),
    Cloned(File),
}

impl<'a> Sources<'a> {
    pub fn new(plan: &'a Plan, backend: Backend) -> Self {
        Self {
            plan,
            seeds: BTreeMap::new(),
            transfers: CaptureTransfers::default(),
            backend,
        }
    }

    pub fn needs_seed(&self, key: Key) -> bool {
        self.plan.0.contains_key(&key) && !self.seeds.contains_key(&key)
    }

    pub fn pin(&mut self, key: Key, reader: File, stamp: Stamp) {
        self.seeds.insert(key, Seed { reader, stamp });
    }

    pub fn create(
        &self,
        key: Key,
        input: &Stamp,
        parent: &File,
        name: &str,
        cancel: &AtomicBool,
    ) -> Result<Destination> {
        let Some(seed) = self.seeds.get(&key) else {
            return input.create(parent, name).map(Destination::Empty);
        };
        seed.stamp.confirm(&seed.reader)?;
        running(cancel)?;
        let target = (self.backend)(&seed.reader, input, parent, name)?;
        seed.stamp.confirm(&seed.reader)?;
        if let Destination::Cloned(file) = &target {
            let actual = Stamp::read(file)?;
            actual.check_clone(input, &seed.stamp)?;
            actual.named(parent, name)?;
        }
        running(cancel)?;
        Ok(target)
    }
}

fn unsupported(error: Errno) -> bool {
    [Errno::XDEV, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS].contains(&error)
}

fn failure(error: Errno) -> Error {
    if error == Errno::EXIST {
        Error::Occupied
    } else {
        Error::Storage
    }
}

#[cfg(target_os = "macos")]
pub(super) fn native(seed: &File, input: &Stamp, parent: &File, name: &str) -> Result<Destination> {
    use rustix::fs::{CloneFlags, fclonefileat};

    by_name(input, parent, name, || {
        fclonefileat(
            seed,
            parent,
            name,
            CloneFlags::NOFOLLOW | CloneFlags::NOOWNERCOPY,
        )
    })
}

// macOS creates a new name. Never unlink an entry, even after an error
// that would otherwise permit fallback.
#[cfg(any(target_os = "macos", test))]
pub(super) fn by_name(
    input: &Stamp,
    parent: &File,
    name: &str,
    attempt: impl FnOnce() -> rustix::io::Result<()>,
) -> Result<Destination> {
    use super::disk;
    disk::absent(parent, name)?;
    match attempt() {
        Ok(()) => disk::open(parent, name, None).map(|(file, _)| Destination::Cloned(file)),
        Err(error) if unsupported(error) => {
            disk::absent(parent, name)?;
            input.create(parent, name).map(Destination::Empty)
        }
        Err(error) => Err(failure(error)),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn native(seed: &File, input: &Stamp, parent: &File, name: &str) -> Result<Destination> {
    into_empty(input, parent, name, |file| {
        rustix::fs::ioctl_ficlone(file, seed)
    })
}

// Linux clones into an exclusively created inode. The only fallback target
// is that same, still empty, unchanged descriptor at offset zero.
#[cfg(any(target_os = "linux", test))]
pub(super) fn into_empty(
    input: &Stamp,
    parent: &File,
    name: &str,
    attempt: impl FnOnce(&File) -> rustix::io::Result<()>,
) -> Result<Destination> {
    use std::io::Seek;
    let mut file = input.create(parent, name)?;
    let original = Stamp::read(&file)?;
    match attempt(&file) {
        Ok(()) => Ok(Destination::Cloned(file)),
        Err(error) if unsupported(error) || matches!(error, Errno::NOTTY | Errno::INVAL) => {
            original.confirm(&file)?;
            original.named(parent, name)?;
            if original.size() != 0 || file.stream_position().map_err(|_| Error::Storage)? != 0 {
                return Err(Error::Changed);
            }
            Ok(Destination::Empty(file))
        }
        Err(error) => Err(failure(error)),
    }
}

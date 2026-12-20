use crate::{READ, check_unchanged, private_directory};
use rustix::fs::{AtFlags, Mode, OFlags, Stat, fstat, openat, statat, unlinkat};
use rustix::io::Errno;
use rustix::process::geteuid;
use std::fmt;
use std::fs::{File, TryLockError};
use std::os::unix::fs::MetadataExt;

const MARKER: &str = ".active";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReserveError {
    Busy,
    RecoveryRequired,
    Directory,
    Storage,
    Durability,
}

impl fmt::Display for ReserveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "another controller holds the session reservation",
            Self::RecoveryRequired => "session cleanup is unconfirmed, recovery is required",
            Self::Directory => "a private session directory is required",
            Self::Storage => "could not access the session reservation",
            Self::Durability => "could not confirm the session change reached storage",
        })
    }
}

impl std::error::Error for ReserveError {}

/// One controller's right to start a session. Dropping the guard releases
/// the live lock and deliberately leaves the marker for recovery.
#[must_use = "keep the reservation until cleanup has been confirmed"]
pub struct Reservation {
    lock: DirectoryLock,
    marker: File,
    original: Stat,
}

struct DirectoryLock {
    directory: File,
    owner: u32,
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        // Close-on-exec still permits a short-lived inherited descriptor
        // between fork and exec. Release the shared lock explicitly, including
        // on failed acquisition after try_lock. Only the owner may do this.
        if std::process::id() == self.owner {
            let _ = self.directory.unlock();
        }
    }
}

impl fmt::Debug for Reservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Reservation [private]")
    }
}

impl Reservation {
    pub(super) fn owned_here(&self) -> bool {
        std::process::id() == self.lock.owner
    }

    /// Use one stable, dedicated local directory per Bag, outside the
    /// project and inaccessible to workloads. All controllers must use this
    /// same directory and respect its advisory lock. Its parent, access
    /// grants and contents must remain under the controllers' exclusive control.
    ///
    /// Acquire before creating any worker. An existing entry blocks startup
    /// even when the live lock is free. No time or process ID can clear it.
    pub fn acquire(directory: &File) -> Result<Self, ReserveError> {
        // A cloned descriptor would share a lock with other callers using
        // the same handle. Open the pinned directory independently instead.
        let directory = File::from(
            openat(directory, ".", READ | OFlags::DIRECTORY, Mode::empty())
                .map_err(|_| ReserveError::Directory)?,
        );
        if !private_directory(&directory) {
            return Err(ReserveError::Directory);
        }
        directory.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => ReserveError::Busy,
            TryLockError::Error(_) => ReserveError::Storage,
        })?;
        let lock = DirectoryLock {
            directory,
            owner: std::process::id(),
        };
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let marker = File::from(
            openat(&lock.directory, MARKER, flags, Mode::RUSR | Mode::WUSR).map_err(
                |e| match e {
                    Errno::EXIST | Errno::ISDIR | Errno::LOOP => ReserveError::RecoveryRequired,
                    _ => ReserveError::Storage,
                },
            )?,
        );
        let meta = marker.metadata().map_err(|_| ReserveError::Storage)?;
        if !meta.is_file()
            || meta.uid() != geteuid().as_raw()
            || meta.mode() & 0o777 != 0o600
            || meta.nlink() != 1
            || meta.len() != 0
        {
            return Err(ReserveError::RecoveryRequired);
        }
        marker
            .sync_all()
            .and_then(|()| lock.directory.sync_all())
            .map_err(|_| ReserveError::Durability)?;
        let original = fstat(&marker).map_err(|_| ReserveError::Storage)?;
        Ok(Self {
            lock,
            marker,
            original,
        })
    }

    pub(super) fn recheck(&self) -> Result<(), ReserveError> {
        let directory = &self.lock.directory;
        if !self.owned_here() || !private_directory(directory) {
            return Err(ReserveError::Directory);
        }
        let held = fstat(&self.marker).map_err(|_| ReserveError::RecoveryRequired)?;
        let named = statat(directory, MARKER, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| ReserveError::RecoveryRequired)?;
        check_unchanged(&self.original, &held)
            .and_then(|()| check_unchanged(&self.original, &named))
            .map_err(|_| ReserveError::RecoveryRequired)
    }

    /// Call only after independently confirming the worker scope is empty.
    /// A direct child's exit alone is insufficient. If the final sync fails,
    /// the name has been removed but that change may not survive a crash.
    pub fn release_after_cleanup(self) -> Result<(), ReserveError> {
        self.recheck()?;
        let directory = &self.lock.directory;
        // Only the cooperating lock holder may mutate this directory.
        unlinkat(directory, MARKER, AtFlags::empty()).map_err(|_| ReserveError::Storage)?;
        directory.sync_all().map_err(|_| ReserveError::Durability)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn copied_descriptor_cannot_keep_a_finished_controller_busy() {
        // Reproduce the descriptor lifetime between a concurrent fork and
        // exec without scheduling a race or relying on a particular launcher.
        for clean in [false, true] {
            let root = Fixture::new();
            let directory = File::open(&root.0).unwrap();
            let owner = Reservation::acquire(&directory).unwrap();
            let copy = owner.lock.directory.try_clone().unwrap();
            if clean {
                owner.release_after_cleanup().unwrap();
                Reservation::acquire(&directory)
                    .unwrap()
                    .release_after_cleanup()
                    .unwrap();
            } else {
                drop(owner);
                assert_eq!(
                    Reservation::acquire(&directory).unwrap_err(),
                    ReserveError::RecoveryRequired
                );
            }
            drop(copy);
        }
    }

    #[test]
    fn rejects_non_private_directories_and_file_handles_before_writing() {
        let root = Fixture::new();
        let directory = File::open(&root.0).unwrap();
        let path = root.0.join("unrelated");
        let file = File::create(&path).unwrap();
        assert_eq!(
            Reservation::acquire(&file).unwrap_err(),
            ReserveError::Directory
        );
        directory
            .set_permissions(fs::Permissions::from_mode(0o750))
            .unwrap();
        assert_eq!(
            Reservation::acquire(&directory).unwrap_err(),
            ReserveError::Directory
        );
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn preserves_unexpected_entries_and_never_follows_a_link() {
        let root = Fixture::new();
        let directory = File::open(&root.0).unwrap();
        let path = root.0.join(MARKER);
        let other = root.0.join("other");
        fs::write(&other, b"keep").unwrap();
        symlink(&other, &path).unwrap();
        assert_eq!(
            Reservation::acquire(&directory).unwrap_err(),
            ReserveError::RecoveryRequired
        );
        assert_eq!(fs::read_link(&path).unwrap(), other);
        assert_eq!(fs::read(&other).unwrap(), b"keep");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(
            Reservation::acquire(&directory).unwrap_err(),
            ReserveError::RecoveryRequired
        );
        assert!(path.is_dir());
    }

    #[test]
    fn release_leaves_changed_linked_and_replaced_markers_for_recovery() {
        for change in ["write", "link", "replace"] {
            let root = Fixture::new();
            let directory = File::open(&root.0).unwrap();
            let owner = Reservation::acquire(&directory).unwrap();
            let path = root.0.join(MARKER);
            let other = root.0.join("other");
            match change {
                "write" => fs::write(&path, b"keep").unwrap(),
                "link" => fs::hard_link(&path, &other).unwrap(),
                _ => {
                    fs::rename(&path, &other).unwrap();
                    File::create(&path).unwrap();
                }
            }
            let before = path.metadata().unwrap();
            assert_eq!(
                owner.release_after_cleanup(),
                Err(ReserveError::RecoveryRequired)
            );
            assert_eq!(
                Reservation::acquire(&directory).unwrap_err(),
                ReserveError::RecoveryRequired
            );
            assert_eq!(path.metadata().unwrap().ino(), before.ino());
            if change == "write" {
                assert_eq!(fs::read(&path).unwrap(), b"keep");
            }
        }
    }

    #[test]
    fn reservations_are_independent_and_contain_no_project_details() {
        let a = Fixture::new();
        let b = Fixture::new();
        let first = Reservation::acquire(&File::open(&a.0).unwrap()).unwrap();
        let second = Reservation::acquire(&File::open(&b.0).unwrap()).unwrap();
        let meta = a.0.join(MARKER).metadata().unwrap();
        assert_eq!(meta.len(), 0);
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert_eq!(format!("{first:?}"), "Reservation [private]");
        second.release_after_cleanup().unwrap();
        first.release_after_cleanup().unwrap();
        assert_eq!(fs::read_dir(&a.0).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&b.0).unwrap().count(), 0);
    }
}

use crate::{READ, check_unchanged, private_directory};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat, fstat, openat, statat, unlinkat};
use rustix::io::Errno;
use rustix::process::geteuid;
use std::fmt;
use std::fs::{File, TryLockError};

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
    marker: Marker,
}

/// A live observer's reference to exactly one session. It cannot be
/// reconstructed from a path after all the session's observers disappear.
#[must_use = "retain the watch and independent worker evidence together"]
pub struct RecoveryWatch {
    directory: File,
    marker: Marker,
    observer: u32,
}

/// Exclusive access for cleanup only. Dropping this guard keeps the
/// interrupted session blocked. It never grants permission to launch.
#[must_use = "verify the whole worker scope before releasing this guard"]
pub struct Recovery<'a> {
    lock: DirectoryLock,
    marker: &'a Marker,
}

struct Marker {
    file: File,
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

impl fmt::Debug for RecoveryWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryWatch [private]")
    }
}

impl fmt::Debug for Recovery<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Recovery [private]")
    }
}

fn open_directory(directory: &File) -> Result<File, ReserveError> {
    // A cloned descriptor would share a lock with other callers.
    let directory = File::from(
        openat(directory, ".", READ | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| ReserveError::Directory)?,
    );
    if !private_directory(&directory) {
        return Err(ReserveError::Directory);
    }
    Ok(directory)
}

impl DirectoryLock {
    fn acquire(directory: &File) -> Result<Self, ReserveError> {
        let directory = open_directory(directory)?;
        directory.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => ReserveError::Busy,
            TryLockError::Error(_) => ReserveError::Storage,
        })?;
        Ok(Self {
            directory,
            owner: std::process::id(),
        })
    }
}

impl Marker {
    fn check(info: &Stat) -> Result<(), ReserveError> {
        if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile
            || info.st_uid != geteuid().as_raw()
            || info.st_mode & 0o7777 != 0o600
            || info.st_nlink != 1
            || info.st_size != 0
        {
            return Err(ReserveError::RecoveryRequired);
        }
        Ok(())
    }

    fn recheck(&self, directory: &File) -> Result<(), ReserveError> {
        if !private_directory(directory) {
            return Err(ReserveError::Directory);
        }
        let held = fstat(&self.file).map_err(|_| ReserveError::RecoveryRequired)?;
        let named = statat(directory, MARKER, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| ReserveError::RecoveryRequired)?;
        Self::check(&held)?;
        check_unchanged(&self.original, &held)
            .and_then(|()| check_unchanged(&self.original, &named))
            .map_err(|_| ReserveError::RecoveryRequired)
    }

    // A directory lock alone can belong to a failed open or a recovery
    // attempt. Only a session owner exclusively locks the marker. Shared
    // probes by simultaneous observers cannot impersonate that owner.
    fn owner_present(&self) -> Result<bool, ReserveError> {
        match self.file.try_lock_shared() {
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(_)) => Err(ReserveError::Storage),
            Ok(()) => {
                self.file.unlock().map_err(|_| ReserveError::Storage)?;
                Ok(false)
            }
        }
    }

    fn release(&self, lock: &DirectoryLock) -> Result<(), ReserveError> {
        if std::process::id() != lock.owner {
            return Err(ReserveError::Directory);
        }
        self.recheck(&lock.directory)?;
        // Only the cooperating lock holder may mutate this directory.
        unlinkat(&lock.directory, MARKER, AtFlags::empty()).map_err(|_| ReserveError::Storage)?;
        lock.directory
            .sync_all()
            .map_err(|_| ReserveError::Durability)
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
        let lock = DirectoryLock::acquire(directory)?;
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
        let original = fstat(&marker).map_err(|_| ReserveError::Storage)?;
        Marker::check(&original)?;
        marker
            .sync_all()
            .and_then(|()| lock.directory.sync_all())
            .map_err(|_| ReserveError::Durability)?;
        marker.try_lock().map_err(|_| ReserveError::Storage)?;
        let reservation = Self {
            lock,
            marker: Marker {
                file: marker,
                original,
            },
        };
        reservation.recheck()?;
        Ok(reservation)
    }

    pub(super) fn recheck(&self) -> Result<(), ReserveError> {
        if !self.owned_here() {
            return Err(ReserveError::Directory);
        }
        self.marker.recheck(&self.lock.directory)
    }

    /// Call only after independently confirming the worker scope is empty.
    /// A direct child's exit alone is insufficient. If the final sync fails,
    /// the name has been removed but that change may not survive a crash.
    pub fn release_after_cleanup(self) -> Result<(), ReserveError> {
        self.marker.release(&self.lock)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.owned_here() {
            // End registration before releasing the directory, even if a
            // fork temporarily holds another copy of this descriptor.
            let _ = self.marker.file.unlock();
        }
    }
}

impl RecoveryWatch {
    /// Register a trusted observer during the owner's startup handshake,
    /// before any worker starts. Require the same private directory and
    /// exclusive controller access as [Reservation::acquire]. The caller
    /// must confirm attachment on the same live owner's private channel
    /// while it retains its reservation. Discard the watch on disconnect
    /// before confirmation. A delayed ready message can name a past owner.
    /// Establish which workers this generation owns separately.
    pub fn attach(directory: &File) -> Result<Self, ReserveError> {
        let directory = open_directory(directory)?;
        let original = statat(&directory, MARKER, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| ReserveError::RecoveryRequired)?;
        Marker::check(&original)?;
        let file = openat(&directory, MARKER, READ, Mode::empty())
            .map_err(|_| ReserveError::RecoveryRequired)?;
        let marker = Marker {
            file: file.into(),
            original,
        };
        if !marker.owner_present()? {
            return Err(ReserveError::RecoveryRequired);
        }
        marker.recheck(&directory)?;
        Ok(Self {
            directory,
            marker,
            observer: std::process::id(),
        })
    }

    /// Take over cleanup if the original owner is gone. Neither successful
    /// acquisition nor the loss of a lock proves any worker has exited.
    pub fn claim(&self) -> Result<Recovery<'_>, ReserveError> {
        if self.observer != std::process::id() {
            return Err(ReserveError::Directory);
        }
        let recovery = Recovery {
            lock: DirectoryLock::acquire(&self.directory)?,
            marker: &self.marker,
        };
        recovery.recheck()?;
        Ok(recovery)
    }
}

impl Recovery<'_> {
    /// Revalidate the original marker under the cleanup lock immediately
    /// before acting, especially after waiting for another process. This
    /// checks the reservation only. A backend must verify worker identity,
    /// scope and permission to stop it independently.
    pub fn recheck(&self) -> Result<(), ReserveError> {
        if self.lock.owner != std::process::id() {
            return Err(ReserveError::Directory);
        }
        self.marker.recheck(&self.lock.directory)?;
        if self.marker.owner_present()? {
            return Err(ReserveError::Busy);
        }
        Ok(())
    }

    /// Only after independently confirming the complete registered scope
    /// is empty and interrupted effects have been accounted for. On doubt,
    /// drop the guard. A new session must acquire its own fresh reservation.
    pub fn release_after_cleanup(self) -> Result<(), ReserveError> {
        self.recheck()?;
        self.marker.release(&self.lock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    #[test]
    fn copied_descriptor_cannot_keep_a_finished_controller_busy() {
        // Reproduce the descriptor lifetime between a concurrent fork and
        // exec without scheduling a race or relying on a particular launcher.
        for clean in [false, true] {
            let root = Fixture::new();
            let directory = File::open(&root.0).unwrap();
            let owner = Reservation::acquire(&directory).unwrap();
            let copy = owner.lock.directory.try_clone().unwrap();
            let marker = owner.marker.file.try_clone().unwrap();
            let watch = RecoveryWatch::attach(&directory).unwrap();
            if clean {
                owner.release_after_cleanup().unwrap();
                assert!(watch.claim().is_err());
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
                assert!(RecoveryWatch::attach(&directory).is_err());
                watch.claim().unwrap().release_after_cleanup().unwrap();
            }
            drop(marker);
            drop(copy);
        }
    }

    #[test]
    fn a_shared_marker_reader_cannot_register_recovery_or_impersonate_an_owner() {
        let root = Fixture::new();
        let directory = File::open(&root.0).unwrap();
        let owner = Reservation::acquire(&directory).unwrap();
        let watch = RecoveryWatch::attach(&directory).unwrap();
        assert_eq!(format!("{watch:?}"), "RecoveryWatch [private]");
        drop(owner);
        let reader = File::open(root.0.join(MARKER)).unwrap();
        reader.try_lock_shared().unwrap();
        assert!(RecoveryWatch::attach(&directory).is_err());
        let recovery = watch.claim().unwrap();
        assert_eq!(format!("{recovery:?}"), "Recovery [private]");
        assert!(RecoveryWatch::attach(&directory).is_err());
        recovery.release_after_cleanup().unwrap();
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

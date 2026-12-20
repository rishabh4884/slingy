//! One pending setup per checkout, in caller-selected, private local storage.
//! None of these operations edits a checkout, grants permissions, or registers
//! a project as Main. SQLite may recover a rollback journal even on a lookup.

use super::{ProjectLocation, RootRelationship};
use crate::{Entry, READ, device, private_directory};
use rusqlite::{Connection, ErrorCode, TransactionBehavior};
use rustix::fs::{Mode, OFlags, Stat, fstat, openat};
use rustix::process::geteuid;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{File, TryLockError};

mod database;

const DATABASE: &str = "registry.sqlite3";
type Key = [u8; 16];
type Fingerprint = [u8; 32];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Issue {
    Location,
    Occupied,
    Missing,
    Invalid,
    Conflict,
    Busy,
    Storage,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Location => "setup needs separate private state and a stable checkout",
            Self::Occupied => "the registry location is already occupied",
            Self::Missing => "no local registry was found",
            Self::Invalid => "the local registry is damaged or unsupported",
            Self::Conflict => "the recorded location or its identity changed",
            Self::Busy => "the local registry is in use, try again later",
            Self::Storage => "could not access local setup state",
        })
    }
}

impl std::error::Error for Issue {}

impl From<rusqlite::Error> for Issue {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::Busy,
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) | None => Self::Invalid,
            _ => Self::Storage,
        }
    }
}

/// Only the creator has a fresh operation. An existing operation needs
/// reconciliation, including when the previous caller never saw success.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Reservation {
    Created(u128),
    Existing(u128),
}

impl fmt::Debug for Reservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Created(_) => "Created [private]",
            Self::Existing(_) => "Existing [private]",
        })
    }
}

/// A registry handle bound to two live selections. The caller must protect
/// state, its parents and SQLite's sidecars from aliases, extra ACL grants,
/// untrusted writers and changes during access. Use a stable local filesystem
/// and one state directory per installation. Never share a handle across fork.
pub struct Registry<'a> {
    state: &'a ProjectLocation,
    checkout: &'a ProjectLocation,
    file: Key,
    connection: Connection,
}

impl fmt::Debug for Registry<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Registry [private]")
    }
}

impl<'a> Registry<'a> {
    /// Explicitly create a new registry in an existing 0700 directory.
    /// Creation never replaces or repairs an existing file. If interrupted,
    /// a partial database needs review before setup can proceed.
    pub fn create(
        state: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
    ) -> Result<Self, Issue> {
        Self::connect(state, checkout, true)
    }

    /// Require an existing, supported registry. Never create a missing one.
    pub fn open(state: &'a ProjectLocation, checkout: &'a ProjectLocation) -> Result<Self, Issue> {
        Self::connect(state, checkout, false)
    }

    fn connect(
        state: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
        create: bool,
    ) -> Result<Self, Issue> {
        let access = Access::acquire(state, checkout)?;
        let path = state.normalized_path().join(DATABASE);
        // The bundled Unix SQLite VFS reserves eight bytes for "-journal".
        // Check before creating a file that SQLite would be unable to open.
        if path.as_os_str().len() + "-journal".len() > 512 {
            return Err(Issue::Location);
        }
        if create {
            access.create()?;
        }
        let file = access.database()?;
        let mut connection = database::connect(&path)?;
        access.confirm(file)?;
        let origin = access.origin(file)?;
        if create {
            database::initialize(&mut connection, &origin)?;
            access.directory.sync_all().map_err(|_| Issue::Storage)?;
        }
        database::validate(&connection, &origin)?;
        access.confirm(file)?;
        Ok(Self {
            state,
            checkout,
            file,
            connection,
        })
    }

    /// Look up an operation without claiming the checkout. An ID is only
    /// a key for matching evidence. It says nothing about process liveness.
    pub fn pending(&self) -> Result<Option<u128>, Issue> {
        let access = Access::acquire(self.state, self.checkout)?;
        access.confirm(self.file)?;
        let tx = self.connection.unchecked_transaction()?;
        database::check_schema(&tx, &access.origin(self.file)?)?;
        let pending = access.identity.find(&tx)?;
        tx.commit()?;
        access.confirm(self.file)?;
        Ok(pending)
    }

    /// Reserve after approval. Never hold a transaction across staging,
    /// user interaction, or retries. On an ambiguous error, reopen and
    /// reconcile before proceeding. A commit may already have taken effect.
    pub fn reserve(&mut self) -> Result<Reservation, Issue> {
        let access = Access::acquire(self.state, self.checkout)?;
        access.confirm(self.file)?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        database::check_schema(&tx, &access.origin(self.file)?)?;
        let result = match access.identity.find(&tx)? {
            Some(id) => Reservation::Existing(id),
            None => Reservation::Created(access.identity.insert(&tx)?),
        };
        access.confirm(self.file)?;
        tx.commit()?;
        access.confirm(self.file)?;
        Ok(result)
    }
}

fn key(info: &Stat) -> Key {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&device(info).to_le_bytes());
    bytes[8..].copy_from_slice(&info.st_ino.to_le_bytes());
    bytes
}

fn chain(location: &ProjectLocation) -> Result<Sha256, Issue> {
    let mut hash = Sha256::new();
    hash.update(b"slingy-registry-chain-v1");
    for dir in location.parents.iter().chain([location.project()]) {
        let info = fstat(&dir.root).map_err(|_| Issue::Location)?;
        hash.update(key(&info));
        hash.update(info.st_uid.to_le_bytes());
        hash.update(info.st_gid.to_le_bytes());
    }
    Ok(hash)
}

#[derive(PartialEq)]
struct Identity {
    root: Key,
    path: Fingerprint,
    evidence: Fingerprint,
}

impl Identity {
    fn read(checkout: &ProjectLocation) -> Result<Self, Issue> {
        let root = fstat(&checkout.project().root).map_err(|_| Issue::Location)?;
        let mut hash = chain(checkout)?;
        // A deleted directory's number can be recycled. Include creation
        // time where available. Ordinary edits change mtime and ctime.
        let handle = checkout
            .project()
            .root
            .try_clone()
            .map_err(|_| Issue::Location)?;
        let meta = File::from(handle).metadata().map_err(|_| Issue::Location)?;
        match meta.created() {
            Ok(time) => {
                let since = time
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| Issue::Location)?;
                hash.update(b"created");
                hash.update(since.as_nanos().to_le_bytes());
            }
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => hash.update(b"unavailable"),
            Err(_) => return Err(Issue::Location),
        }
        if let Some(git) = checkout.setup_git().map_err(|_| Issue::Location)? {
            hash.update(b"git");
            hash.update(key(&git));
        }
        Ok(Self {
            root: key(&root),
            path: Sha256::digest(checkout.normalized_path().as_os_str().as_encoded_bytes()).into(),
            evidence: hash.finalize().into(),
        })
    }
}

// Serialize checks of SQLite's path-based opens and journal files with
// cooperating callers. The lock is independent of SQLite's transaction locks.
// A fresh directory descriptor releases its lock on drop, even on errors.
struct Access<'a> {
    state: &'a ProjectLocation,
    checkout: &'a ProjectLocation,
    identity: Identity,
    directory: File,
}

impl<'a> Access<'a> {
    fn acquire(state: &'a ProjectLocation, checkout: &'a ProjectLocation) -> Result<Self, Issue> {
        if state.relationship(checkout) != Ok(RootRelationship::Separate)
            || !state.outside_project_markers()
        {
            return Err(Issue::Location);
        }
        let directory = File::from(
            openat(
                &state.project().root,
                ".",
                READ | OFlags::DIRECTORY,
                Mode::empty(),
            )
            .map_err(|_| Issue::Location)?,
        );
        if !private_directory(&directory) {
            return Err(Issue::Location);
        }
        directory.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => Issue::Busy,
            TryLockError::Error(_) => Issue::Storage,
        })?;
        let identity = Identity::read(checkout)?;
        Ok(Self {
            state,
            checkout,
            identity,
            directory,
        })
    }

    // Only stat an existing database. Opening and closing a second file
    // descriptor outside SQLite can disrupt a process's database locks.
    fn file(&self, name: &str) -> Result<Option<Stat>, Issue> {
        let Some(node) = self
            .state
            .project()
            .lookup(name)
            .map_err(|_| Issue::Conflict)?
        else {
            return Ok(None);
        };
        if node.kind != Entry::File
            || node.info.st_uid != geteuid().as_raw()
            || node.info.st_mode & 0o7777 != 0o600
        {
            return Err(Issue::Conflict);
        }
        Ok(Some(node.info))
    }

    fn database(&self) -> Result<Key, Issue> {
        self.state.recheck().map_err(|_| Issue::Location)?;
        if !private_directory(&self.directory) || !self.state.outside_project_markers() {
            return Err(Issue::Location);
        }
        if self.file("registry.sqlite3-wal")?.is_some()
            || self.file("registry.sqlite3-shm")?.is_some()
        {
            return Err(Issue::Conflict);
        }
        let journal = self.file("registry.sqlite3-journal")?.is_some();
        match self.file(DATABASE)? {
            // Opening a zero-page database can discard its journal before
            // SQLite validates the schema. Preserve incomplete creation.
            Some(info) if journal && info.st_size < 512 => Err(Issue::Invalid),
            Some(info) => Ok(key(&info)),
            None if journal => Err(Issue::Conflict),
            None => Err(Issue::Missing),
        }
    }

    fn create(&self) -> Result<(), Issue> {
        match self.database() {
            Err(Issue::Missing) => {}
            Ok(_) => return Err(Issue::Occupied),
            Err(err) => return Err(err),
        }
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let file = File::from(
            openat(&self.directory, DATABASE, flags, Mode::RUSR | Mode::WUSR)
                .map_err(|_| Issue::Storage)?,
        );
        file.sync_all().map_err(|_| Issue::Storage)?;
        self.directory.sync_all().map_err(|_| Issue::Storage)
    }

    fn origin(&self, file: Key) -> Result<Fingerprint, Issue> {
        let mut hash = chain(self.state)?;
        hash.update(file);
        Ok(hash.finalize().into())
    }

    fn confirm(&self, file: Key) -> Result<(), Issue> {
        self.checkout.recheck().map_err(|_| Issue::Location)?;
        if self.database()? != file || Identity::read(self.checkout)? != self.identity {
            return Err(Issue::Conflict);
        }
        Ok(())
    }
}

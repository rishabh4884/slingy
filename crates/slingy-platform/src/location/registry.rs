//! Local checkout reservations, Main registration and environment history.
//! No operation here writes a project file or grants permission to run code.
//! Regular opens may recover a rollback journal even on a lookup.
//! The read-only history reader refuses a journal before asking SQLite.

use super::{ProjectLocation, RootRelationship};
use crate::{Entry, READ, device, private_directory};
use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};
use rustix::fs::{Mode, OFlags, Stat, fstat, openat};
use rustix::process::geteuid;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{File, TryLockError};

mod database;
mod generation;
pub(crate) use generation::{GenerationEntry, GenerationRecord};
#[cfg(test)]
mod tests;
use database::Schema;

const DATABASE: &str = "registry.sqlite3";
type Key = [u8; 16];
type Fingerprint = [u8; 32];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Issue {
    Location,
    Occupied,
    Registered,
    Legacy,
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
            Self::Registered => "the checkout has already been registered",
            Self::Legacy => "this older registry does not support the requested operation",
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

/// Initial Main registration. This historical receipt remains valid when
/// files change. It proves neither the current contents nor runtime readiness.
#[derive(Clone, PartialEq, Eq)]
pub struct Registration {
    project: u128,
    main: u128,
    name: String,
    revision: u32,
    gaps: u32,
}

impl fmt::Debug for Registration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Registration [private]")
    }
}

impl Registration {
    pub fn project_id(&self) -> u128 {
        self.project
    }
    pub fn main_id(&self) -> u128 {
        self.main
    }
    pub fn project_name(&self) -> &str {
        &self.name
    }
    pub fn revision(&self) -> u32 {
        self.revision
    }
    pub fn inspection_gaps(&self) -> u32 {
        self.gaps
    }
}

// Only setup can ask for a bound reservation. The fingerprint is private
// evidence of the approved action, never a reusable permission.
#[derive(PartialEq, Eq)]
pub(super) struct Claim {
    pub(super) operation: u128,
    pub(super) project: Key,
    pub(super) main: Key,
    pub(super) fingerprint: Fingerprint,
    pub(super) staging: Fingerprint,
    pub(super) staging_tree: DirectoryTree,
    pub(super) created_registry: bool,
    pub(super) name: String,
    pub(super) gaps: u32,
}

#[derive(PartialEq)]
pub(super) struct Target {
    file: Option<Key>,
    home: Fingerprint,
    identity: Identity,
}

impl Target {
    fn read(access: &Access<'_>) -> Result<Self, Issue> {
        let file = match access.database() {
            Ok(id) => Some(id),
            Err(Issue::Missing) => None,
            Err(issue) => return Err(issue),
        };
        Ok(Self {
            file,
            home: chain(access.state)?.finalize().into(),
            identity: access.identity.clone(),
        })
    }

    pub(super) fn inspect(
        state: &ProjectLocation,
        checkout: &ProjectLocation,
    ) -> Result<Self, Issue> {
        database_path(state)?;
        Self::read(&Access::acquire(state, checkout)?)
    }

    pub(super) fn creates_database(&self) -> bool {
        self.file.is_none()
    }

    pub(super) fn connect<'a>(
        &self,
        state: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
    ) -> Result<Registry<'a>, Issue> {
        let mode = if self.creates_database() {
            Open::Create
        } else {
            Open::Existing
        };
        Registry::connect(state, checkout, mode, Some(self))
    }
}

fn database_path(state: &ProjectLocation) -> Result<std::path::PathBuf, Issue> {
    checked_database_path(&state.normalized_path())
}

pub(super) fn checked_database_path(state: &std::path::Path) -> Result<std::path::PathBuf, Issue> {
    let path = state.join(DATABASE);
    // The bundled Unix SQLite VFS reserves eight bytes for "-journal".
    // Check before creating a file or private staging directory.
    if path.as_os_str().len() + "-journal".len() > 512 {
        return Err(Issue::Location);
    }
    Ok(path)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Open {
    Create,
    Existing,
    ReadOnly,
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
        Self::connect(state, checkout, Open::Create, None)
    }

    /// Require an existing, supported registry. Never create a missing one.
    pub fn open(state: &'a ProjectLocation, checkout: &'a ProjectLocation) -> Result<Self, Issue> {
        Self::connect(state, checkout, Open::Existing, None)
    }

    /// Never create, update or recover the registry during history inspection.
    pub(in crate::location) fn open_read_only(
        state: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
    ) -> Result<Self, Issue> {
        Self::connect(state, checkout, Open::ReadOnly, None)
    }

    fn connect(
        state: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
        mode: Open,
        expected: Option<&Target>,
    ) -> Result<Self, Issue> {
        let access = Access::acquire(state, checkout)?;
        if let Some(target) = expected
            && Target::read(&access)? != *target
        {
            return Err(Issue::Conflict);
        }
        let path = database_path(state)?;
        if mode == Open::Create {
            access.create()?;
        }
        let file = access.database()?;
        if mode == Open::ReadOnly {
            access.require_clean(file)?;
        }
        let mut connection = database::connect(&path, mode == Open::ReadOnly)?;
        access.confirm(file)?;
        let origin = access.origin(file)?;
        if mode == Open::Create {
            database::initialize(&mut connection, &origin)?;
            access
                .lock
                .directory
                .sync_all()
                .map_err(|_| Issue::Storage)?;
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

    // Bound the lock to a single registry operation. Never call a user,
    // provider, or project discovery routine from a database transaction.
    fn read<T>(
        &self,
        check: impl FnOnce(&Identity, &Connection, Schema) -> Result<T, Issue>,
    ) -> Result<T, Issue> {
        let access = Access::acquire(self.state, self.checkout)?;
        access.confirm(self.file)?;
        if self.connection.is_readonly("main")? {
            access.require_clean(self.file)?;
        }
        let tx = self.connection.unchecked_transaction()?;
        let schema = database::check_schema(&tx, &access.origin(self.file)?)?;
        let value = check(&access.identity, &tx, schema)?;
        tx.commit()?;
        access.confirm(self.file)?;
        Ok(value)
    }

    fn write<T>(
        &self,
        change: impl FnOnce(&Identity, &Connection, Schema) -> Result<T, Issue>,
    ) -> Result<T, Issue> {
        if self.connection.is_readonly("main")? {
            return Err(Issue::Storage);
        }
        let access = Access::acquire(self.state, self.checkout)?;
        access.confirm(self.file)?;
        // A live preparation holds a shared registry handle. SQLite refuses
        // nesting and Access already excludes competing Slingy operations.
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let schema = database::check_schema(&tx, &access.origin(self.file)?)?;
        if !schema.supports_setup() {
            return Err(Issue::Legacy);
        }
        let value = change(&access.identity, &tx, schema)?;
        access.confirm(self.file)?;
        tx.commit()?;
        // After commit, even an identity conflict cannot be reported as
        // a refused write. Callers must reconcile the durable receipt.
        access.confirm(self.file).map_err(|_| Issue::Storage)?;
        Ok(value)
    }

    /// Look up a pending operation. A completed registration consumes the
    /// reservation. An ID is never evidence of permission or liveness.
    pub fn pending(&self) -> Result<Option<u128>, Issue> {
        self.read(|identity, db, schema| {
            let operation = identity.find(db, schema)?;
            if schema != Schema::Reservations
                && let Some(id) = operation
                && database::registration(db, id)?.is_some()
            {
                return Ok(None);
            }
            Ok(operation)
        })
    }

    /// Recover the original result after a lost reply. This never reads,
    /// recreates or repairs the definition.
    pub fn registered(&self) -> Result<Option<Registration>, Issue> {
        self.read(|identity, db, schema| {
            let Some(id) = identity.find(db, schema)? else {
                return Ok(None);
            };
            if schema == Schema::Reservations {
                return Ok(None);
            }
            database::registration(db, id)
        })
    }

    /// A historical receipt alone cannot identify a safe staging directory.
    /// Read both records under one transaction and require current ancestry.
    pub(super) fn registered_claim(&self) -> Result<Option<(Registration, Claim)>, Issue> {
        self.read(|identity, db, schema| {
            if !schema.supports_setup() {
                return Err(Issue::Legacy);
            }
            let Some(id) = identity.find(db, schema)? else {
                return Ok(None);
            };
            let Some(receipt) = database::registration(db, id)? else {
                return Ok(None);
            };
            Ok(Some((receipt, Claim::load(db, id)?)))
        })
    }

    /// Reserve after approval. An unbound reservation cannot publish Main.
    /// On ambiguous errors, reopen and reconcile before proceeding.
    pub fn reserve(&mut self) -> Result<Reservation, Issue> {
        self.write(|identity, db, schema| match identity.find(db, schema)? {
            Some(id) if database::registration(db, id)?.is_some() => Err(Issue::Registered),
            Some(id) => Ok(Reservation::Existing(id)),
            None => Ok(Reservation::Created(identity.insert(db)?)),
        })
    }

    pub(super) fn claim(
        &mut self,
        target: &Target,
        bind: impl FnOnce(u128, Key, Key) -> Result<Claim, Issue>,
    ) -> Result<Claim, Issue> {
        self.write(|identity, db, _| identity.claim(db, target, bind))
    }

    // Existing definitions need no file move. Publish in the very same
    // transaction as the reservation so an interrupted adoption can never
    // leave a pending installation for a file Slingy did not create.
    pub(super) fn adopt(
        &mut self,
        target: &Target,
        bind: impl FnOnce(u128, Key, Key) -> Result<Claim, Issue>,
    ) -> Result<Registration, Issue> {
        self.write(|identity, db, _| {
            let claim = identity.claim(db, target, bind)?;
            database::publish(db, claim.operation)
        })
    }

    // Preflight before allocating an operation directory. The subsequent
    // write transaction must still recheck the target and reserve both roots.
    pub(super) fn check_available(&self) -> Result<(), Issue> {
        self.read(|identity, db, schema| {
            if !schema.supports_setup() {
                return Err(Issue::Legacy);
            }
            identity.require_unclaimed(db)?;
            identity.tree.require_separation(db)
        })
    }

    pub(super) fn pending_claim(&self) -> Result<Claim, Issue> {
        self.read(|identity, db, schema| {
            if !schema.supports_setup() {
                return Err(Issue::Legacy);
            }
            let id = identity.find(db, schema)?.ok_or(Issue::Missing)?;
            if database::registration(db, id)?.is_some() {
                return Err(Issue::Registered);
            }
            Claim::load(db, id)
        })
    }

    pub(super) fn confirm(&self, claim: &Claim) -> Result<(), Issue> {
        self.read(|identity, db, schema| {
            if !schema.supports_setup()
                || identity.find(db, schema)? != Some(claim.operation)
                || database::registration(db, claim.operation)?.is_some()
            {
                return Err(Issue::Conflict);
            }
            claim.confirm(db)
        })
    }

    pub(super) fn publish(&mut self, claim: &Claim) -> Result<Registration, Issue> {
        self.write(|identity, db, schema| {
            if identity.find(db, schema)? != Some(claim.operation) {
                return Err(Issue::Conflict);
            }
            claim.confirm(db)?;
            database::publish(db, claim.operation)
        })
    }
}

fn key(info: &Stat) -> Key {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&device(info).to_le_bytes());
    bytes[8..].copy_from_slice(&info.st_ino.to_le_bytes());
    bytes
}

pub(super) fn chain(location: &ProjectLocation) -> Result<Sha256, Issue> {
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

// The same containment checks apply to developers' checkouts and private
// operation directories. Store only directory numbers, never a path to open.
#[derive(PartialEq, Eq, Clone)]
pub(super) struct DirectoryTree {
    ancestors: Vec<Key>,
    root: Key,
}

impl DirectoryTree {
    pub(super) fn read(location: &ProjectLocation) -> Result<Self, Issue> {
        let root = key(&fstat(&location.project().root).map_err(|_| Issue::Location)?);
        let mut ancestors = location
            .parents
            .iter()
            .map(|dir| {
                fstat(&dir.root)
                    .map(|info| key(&info))
                    .map_err(|_| Issue::Location)
            })
            .collect::<Result<Vec<_>, _>>()?;
        ancestors.sort_unstable();
        ancestors.dedup();
        if ancestors.contains(&root) {
            return Err(Issue::Location);
        }
        Ok(Self { root, ancestors })
    }
}

#[derive(PartialEq, Clone)]
struct Identity {
    tree: DirectoryTree,
    path: Fingerprint,
    evidence: Fingerprint,
}

impl Identity {
    fn claim(
        &self,
        db: &Connection,
        target: &Target,
        bind: impl FnOnce(u128, Key, Key) -> Result<Claim, Issue>,
    ) -> Result<Claim, Issue> {
        if self != &target.identity {
            return Err(Issue::Conflict);
        }
        self.require_unclaimed(db)?;
        let (project, main) = db.query_row("SELECT randomblob(16), randomblob(16)", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        let claim = bind(self.insert(db)?, project, main)?;
        claim.save(db)?;
        Ok(claim)
    }

    fn require_unclaimed(&self, db: &Connection) -> Result<(), Issue> {
        match self.find(db, Schema::Current)? {
            Some(id) if database::registration(db, id)?.is_some() => Err(Issue::Registered),
            Some(_) => Err(Issue::Occupied),
            None => Ok(()),
        }
    }

    fn read(checkout: &ProjectLocation) -> Result<Self, Issue> {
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
            tree: DirectoryTree::read(checkout)?,
            path: Sha256::digest(checkout.normalized_path().as_os_str().as_encoded_bytes()).into(),
            evidence: hash.finalize().into(),
        })
    }
}

// Use a separate open description for each cooperating caller. This lock
// is independent of SQLite's transaction locks.
// A child starting on another thread can temporarily inherit the open file
// description until exec. Explicitly unlock in the acquiring process so an
// unrelated child cannot extend a completed registry operation's lifetime.
pub(super) struct DirectoryLock {
    directory: File,
    owner: u32,
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        if self.owner == std::process::id() {
            let _ = self.directory.unlock();
        }
    }
}

impl DirectoryLock {
    pub(super) fn acquire(location: &ProjectLocation) -> Result<Self, Issue> {
        let directory = File::from(
            openat(
                &location.project().root,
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
        Ok(Self {
            directory,
            owner: std::process::id(),
        })
    }
}

// Serialize SQLite's path-based opens and journal checks separately from
// creating a managed staging directory under the installation home.
struct Access<'a> {
    state: &'a ProjectLocation,
    checkout: &'a ProjectLocation,
    identity: Identity,
    lock: DirectoryLock,
}

impl<'a> Access<'a> {
    fn acquire(state: &'a ProjectLocation, checkout: &'a ProjectLocation) -> Result<Self, Issue> {
        if state.relationship(checkout) != Ok(RootRelationship::Separate)
            || !state.outside_project_markers()
        {
            return Err(Issue::Location);
        }
        Ok(Self {
            state,
            checkout,
            identity: Identity::read(checkout)?,
            lock: DirectoryLock::acquire(state)?,
        })
    }

    // Only stat the database while an SQLite transaction may be active.
    // Closing a second descriptor can disrupt the process's database locks.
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
        if !private_directory(&self.lock.directory) || !self.state.outside_project_markers() {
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
            openat(
                &self.lock.directory,
                DATABASE,
                flags,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(|_| Issue::Storage)?,
        );
        file.sync_all().map_err(|_| Issue::Storage)?;
        self.lock.directory.sync_all().map_err(|_| Issue::Storage)
    }

    // A database in WAL mode can require new sidecars even for a reader.
    // Check its file-format bytes before asking SQLite to read any pages.
    // Open and close this descriptor only *between* transactions, under
    // the same directory lock that excludes every other registry operation.
    fn require_clean(&self, expected: Key) -> Result<(), Issue> {
        use std::os::unix::fs::FileExt;
        if self.file("registry.sqlite3-journal")?.is_some() {
            return Err(Issue::Conflict);
        }
        let file = File::from(
            openat(&self.lock.directory, DATABASE, READ, Mode::empty())
                .map_err(|_| Issue::Storage)?,
        );
        if key(&fstat(&file).map_err(|_| Issue::Storage)?) != expected {
            return Err(Issue::Conflict);
        }
        let mut header = [0; 20];
        file.read_exact_at(&mut header, 0)
            .map_err(|_| Issue::Invalid)?;
        if &header[..16] != b"SQLite format 3\0" || header[18..20] != [1, 1] {
            return Err(Issue::Invalid);
        }
        Ok(())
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

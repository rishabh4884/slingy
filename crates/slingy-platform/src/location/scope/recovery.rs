//! Private staging and read-only recovery of a single new definition.
//! No operation in this module writes to the checkout. The caller owns the
//! per-operation directory, its parents, and the independent operation ID.

use super::{AdoptionReview, ProjectLocation};
use crate::location::setup::access;
use crate::{Project, READ, RootRelationship, check_unchanged, device, private_directory};
use rustix::fs::{FileType, Mode, OFlags, Stat, fstat, openat};
use rustix::io::Errno;
use rustix::process::geteuid;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{File, TryLockError};
use std::io::Write;

mod inputs;
mod record;
pub(in crate::location) use inputs::{Checked, Reopened};
pub use inputs::{InputStatus, SetupEvidence, recheck_definition};
use record::Record;

const PENDING: &str = "pending";
const NAME: &str = ".slingy";
const INTENT: &str = "intent";
const MAX_DRAFT: usize = 16 * 1024;
type Fingerprint = [u8; 32];

/// Where the expected file was observed. Neither result establishes a
/// current approval, unchanged project inputs or a completed registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Staged,
    InCheckout,
}

/// Holds a private copy and the live operation lock. Dropping the guard
/// releases the lock, leaving the evidence intact. It cannot move a file.
#[must_use]
pub struct PreparedDefinition<'a> {
    operation: Operation<'a>,
    record: Record,
    pending: File,
    intent: File,
}

impl fmt::Debug for PreparedDefinition<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PreparedDefinition [private]")
    }
}

impl PreparedDefinition<'_> {
    /// Check the held files and current placement. Project inputs and
    /// permission to continue require their own live review.
    pub fn placement(&self) -> Result<Placement, Issue> {
        let (side, named) = self.operation.observe(Some(&self.record))?;
        let held = fstat(&self.pending).map_err(|_| Issue::Storage)?;
        let intent = fstat(&self.intent).map_err(|_| Issue::Storage)?;
        if check_unchanged(&named, &held).is_err() {
            return Err(Issue::Conflict);
        }
        let (record, current) = Record::load(&self.operation)?;
        if record != self.record || check_unchanged(&intent, &current).is_err() {
            return Err(Issue::InvalidRecord);
        }
        Ok(side)
    }

    /// Repeat discovery with current inspection permission while this
    /// operation is still held. An input match never authorises a write.
    pub fn recheck_inputs(&self) -> Result<SetupEvidence, Issue> {
        let evidence = self.operation.recheck_inputs(&self.record)?;
        if self.placement()? != evidence.placement {
            return Err(Issue::Conflict);
        }
        Ok(evidence)
    }
}

/// Call only after approval. Supply a fresh, exclusively controlled local
/// directory outside the project on the same volume, mode 0700, and a
/// unique nonzero ID reserved independently by the caller. Prevent extra
/// access via ACLs, mounts and other processes running under the same UID.
/// All cooperating controllers must use the same directory for this ID.
/// A failure can leave private files. Never reuse that directory blindly.
pub fn stage_definition<'a>(
    review: &'a AdoptionReview<'_>,
    staging: &'a ProjectLocation,
    operation_id: u128,
) -> Result<PreparedDefinition<'a>, Issue> {
    let operation = Operation::acquire(review.location, staging, operation_id)?;
    let roots = operation.roots()?;
    let source = staging.project();
    for name in [INTENT, PENDING] {
        if !matches!(source.probe(name), Ok(None)) {
            return Err(Issue::Occupied);
        }
    }
    let draft = review.recheck_draft().map_err(|_| Issue::Changed)?;
    if draft.path != NAME || draft.text.len() > MAX_DRAFT {
        return Err(Issue::Changed);
    }
    let mut pending = operation.create(PENDING)?;
    operation.persist(&mut pending, draft.text.as_bytes())?;
    let info = fstat(&pending).map_err(|_| Issue::Storage)?;
    let record = Record {
        roots,
        file: file_fingerprint(&info)?,
        content: Sha256::digest(draft.text.as_bytes()).into(),
        review: Some(
            review
                .adoption()
                .draft_fingerprint(operation_id)
                .ok_or(Issue::Changed)?,
        ),
    };
    if fingerprint(source, PENDING, &info)?.0 != record.content {
        return Err(Issue::Conflict);
    }
    if operation.roots()? != roots || review.recheck_draft().is_err() {
        return Err(Issue::Changed);
    }
    let mut intent = operation.create(INTENT)?;
    let identity = fstat(&intent).map_err(|_| Issue::Storage)?;
    operation.persist(&mut intent, &record.encode(operation.id, &identity))?;
    let prepared = PreparedDefinition {
        operation,
        record,
        pending,
        intent,
    };
    if prepared.placement()? != Placement::Staged {
        return Err(Issue::Conflict);
    }
    Ok(prepared)
}

/// Inspect one interrupted operation without creating, deleting or
/// repairing anything. Require independently selected locations and ID,
/// with the same protection as [stage_definition]. A match is evidence
/// about these names only. It cannot prove continuous ownership, renew
/// consent or establish whether the rest of the project has changed.
pub fn observe_definition(
    checkout: &ProjectLocation,
    staging: &ProjectLocation,
    operation_id: u128,
) -> Result<Placement, Issue> {
    Operation::acquire(checkout, staging, operation_id)?
        .observe(None)
        .map(|(side, _)| side)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue {
    Busy,
    Location,
    Changed,
    Occupied,
    NoRecord,
    InvalidRecord,
    Missing,
    Conflict,
    Storage,
    Durability,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "another controller holds the operation directory",
            Self::Location => {
                "the selected project or private operation directory cannot be confirmed"
            }
            Self::Changed => "the reviewed setup changed or is no longer available",
            Self::Occupied => "this operation directory already has setup files",
            Self::NoRecord => "no completed setup record was found",
            Self::InvalidRecord => "the setup record is incomplete or belongs to another operation",
            Self::Missing => "the expected definition was found in neither location",
            Self::Conflict => "the observed files disagree with the setup record",
            Self::Storage => "could not access private setup storage",
            Self::Durability => "could not confirm that setup storage was synced",
        })
    }
}

impl std::error::Error for Issue {}

struct Operation<'a> {
    checkout: &'a ProjectLocation,
    staging: &'a ProjectLocation,
    directory: File,
    owner: u32,
    id: u128,
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        if self.owner == std::process::id() {
            let _ = self.directory.unlock();
        }
    }
}

impl<'a> Operation<'a> {
    fn acquire(
        checkout: &'a ProjectLocation,
        staging: &'a ProjectLocation,
        id: u128,
    ) -> Result<Self, Issue> {
        if id == 0
            || checkout.relationship(staging) != Ok(RootRelationship::Separate)
            || checkout.project().device != staging.project().device
        {
            return Err(Issue::Location);
        }
        // Independent open descriptions must contend even in one process.
        let directory = File::from(
            openat(
                &staging.project().root,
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
            checkout,
            staging,
            directory,
            owner: std::process::id(),
            id,
        })
    }

    fn roots(&self) -> Result<Fingerprint, Issue> {
        self.fingerprint_roots(ProjectLocation::normalized_path)
    }

    fn fingerprint_roots(
        &self,
        spelling: fn(&ProjectLocation) -> std::path::PathBuf,
    ) -> Result<Fingerprint, Issue> {
        if self.owner != std::process::id() || !private_directory(&self.directory) {
            return Err(Issue::Location);
        }
        let mut hash = Sha256::new();
        hash.update(b"slingy-setup-roots-v1");
        for location in [self.checkout, self.staging] {
            location.recheck().map_err(|_| Issue::Location)?;
            // Record only a private fingerprint. Never take a path to
            // open from the record. A renamed root needs separate review.
            let selected = spelling(location);
            let path = selected.as_os_str().as_encoded_bytes();
            hash.update((path.len() as u64).to_le_bytes());
            hash.update(path);
            hash.update((location.parents.len() as u64).to_le_bytes());
            for dir in location.parents.iter().chain([location.project()]) {
                add_identity(&mut hash, &fstat(&dir.root).map_err(|_| Issue::Location)?);
            }
        }
        if let Some(info) = self.checkout.setup_git().map_err(|_| Issue::Location)? {
            add_identity(&mut hash, &info);
        }
        Ok(hash.finalize().into())
    }

    fn create(&self, name: &str) -> Result<File, Issue> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let file = File::from(
            openat(&self.directory, name, flags, Mode::RUSR | Mode::WUSR).map_err(|e| {
                if e == Errno::EXIST {
                    Issue::Occupied
                } else {
                    Issue::Storage
                }
            })?,
        );
        check_file(&fstat(&file).map_err(|_| Issue::Storage)?)?;
        Ok(file)
    }

    fn persist(&self, file: &mut File, bytes: &[u8]) -> Result<(), Issue> {
        file.write_all(bytes).map_err(|_| Issue::Storage)?;
        file.sync_all()
            .and_then(|()| self.directory.sync_all())
            .map_err(|_| Issue::Durability)
    }

    fn side(&self, record: &Record) -> Result<(Placement, Stat), Issue> {
        let staged = self
            .staging
            .project()
            .lookup(PENDING)
            .map_err(|_| Issue::Conflict)?;
        let installed = self
            .checkout
            .project()
            .lookup(NAME)
            .map_err(|_| Issue::Conflict)?;
        let (side, info) = match (staged, installed) {
            (Some(node), None) => (Placement::Staged, node.info),
            (None, Some(node)) => (Placement::InCheckout, node.info),
            (None, None) => return Err(Issue::Missing),
            (Some(_), Some(_)) => return Err(Issue::Conflict),
        };
        if record.file != file_fingerprint(&info)? {
            return Err(Issue::Conflict);
        }
        Ok((side, info))
    }

    fn observe(&self, expected: Option<&Record>) -> Result<(Placement, Stat), Issue> {
        let roots = self.roots()?;
        let (record, intent) = Record::load(self)?;
        if expected.is_some_and(|original| original != &record) {
            return Err(Issue::InvalidRecord);
        }
        // Earlier records used the caller's exact spelling. Accept it
        // only if the original walk still checks out, including all '..'.
        if roots != record.roots
            && self.fingerprint_roots(|location| location.path.clone())? != record.roots
        {
            return Err(Issue::Location);
        }
        // Only after checking both names and the exact file metadata may
        // we read the candidate. Never replay a list of old input paths.
        let (side, before) = self.side(&record)?;
        let (dir, name) = match side {
            Placement::Staged => (self.staging.project(), PENDING),
            Placement::InCheckout => (self.checkout.project(), NAME),
        };
        let (content, read) = fingerprint(dir, name, &before)?;
        if content != record.content || check_unchanged(&before, &read).is_err() {
            return Err(Issue::Conflict);
        }
        let (current, after) = self.side(&record)?;
        if current != side || check_unchanged(&read, &after).is_err() {
            return Err(Issue::Conflict);
        }
        let (again, named) = Record::load(self)?;
        if again != record || check_unchanged(&intent, &named).is_err() {
            return Err(Issue::InvalidRecord);
        }
        if roots != self.roots()? {
            return Err(Issue::Location);
        }
        Ok((side, after))
    }
}

fn add_identity(hash: &mut Sha256, info: &Stat) {
    hash.update(device(info).to_le_bytes());
    hash.update(info.st_ino.to_le_bytes());
    hash.update(info.st_uid.to_le_bytes());
    hash.update(info.st_gid.to_le_bytes());
    hash.update(info.st_mode.to_le_bytes());
}

fn check_file(info: &Stat) -> Result<(), Issue> {
    if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile
        || info.st_uid != geteuid().as_raw()
        || info.st_nlink != 1
        || info.st_mode & 0o7777 != 0o600
    {
        return Err(Issue::Conflict);
    }
    Ok(())
}

fn file_fingerprint(info: &Stat) -> Result<Fingerprint, Issue> {
    check_file(info)?;
    let mut hash = Sha256::new();
    add_identity(&mut hash, info);
    // A legitimate rename can change ctime. Check it within a read only.
    hash.update(info.st_size.to_le_bytes());
    hash.update(info.st_mtime.to_le_bytes());
    hash.update(info.st_mtime_nsec.to_le_bytes());
    Ok(hash.finalize().into())
}

fn fingerprint(project: &Project, name: &str, before: &Stat) -> Result<(Fingerprint, Stat), Issue> {
    let mut hash = Sha256::new();
    let (file, info) = project
        .read_expected(name, MAX_DRAFT as u64, Some(before), |chunk| {
            hash.update(chunk)
        })
        .map_err(|_| Issue::Conflict)?
        .ok_or(Issue::Missing)?;
    // A rename can carry an ACL into the checkout without changing the
    // mode, mtime or bytes. Check the file we actually read on either side.
    if !access::permits(&file, true) {
        return Err(Issue::Conflict);
    }
    Ok((hash.finalize().into(), info))
}

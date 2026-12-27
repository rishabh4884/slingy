//! The editable root is one child of a private folder. Only a completed
//! record in that folder can bind it to a name. Neither user edits nor a
//! checkpoint switch should invalidate the binding. Never open a path read
//! from the record, enter the editable tree on lookup, or adopt a leftover.
use super::{
    CaptureLimits, CaptureMethod, CaptureProposal, CaptureReport, CaptureTransfers, Error, File,
    Main, ProjectLocation, Result, SetupStore, Stamp, cloning, directory, disk, running,
};
use rustix::fs::{Dir, Mode, OFlags, RenameFlags, fsync, openat, renameat_with};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

mod check;
pub use check::WorkspaceCheck;

const PREFIX: &str = "workspace-v1-";
const FILES: &str = "files";
const PENDING: &str = ".pending";
const RECORD: &str = "complete";
const MAX_ENTRIES: usize = 8192;
const MAX_WORKSPACES: usize = 256;
const RECORD_BYTES: u64 = 32;

/// A one-use review of a specific name and its full capture.
#[must_use]
pub struct WorkspaceProposal<'a> {
    capture: CaptureProposal<'a>,
    name: String,
}

/// A private editable directory. No execution, registration or promotion
/// rights. The name and path are for a trusted local foreground caller.
pub struct Workspace {
    name: String,
    path: PathBuf,
    transfers: Option<CaptureTransfers>,
}

impl Workspace {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// A point-in-time observation. Do not reuse this path for a privileged
    /// operation. Revalidate the binding under the storage lock instead.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Only the fresh result reports the operations used for its files.
    pub fn transfers(&self) -> Option<CaptureTransfers> {
        self.transfers
    }
}

impl fmt::Debug for Workspace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Workspace [private]")
    }
}

impl fmt::Debug for WorkspaceProposal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WorkspaceProposal [private]")
    }
}

fn valid(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name != "main"
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn names(parent: &File, creating: bool, cancel: &AtomicBool) -> Result<(BTreeSet<String>, usize)> {
    let mut names = BTreeSet::new();
    let mut remaining = MAX_ENTRIES;
    let extra = usize::from(creating);
    for (i, entry) in Dir::read_from(parent)
        .map_err(|_| Error::Storage)?
        .enumerate()
    {
        running(cancel)?;
        if i >= MAX_ENTRIES - extra {
            return Err(Error::Limit);
        }
        remaining -= 1;
        let entry = entry.map_err(|_| Error::Storage)?;
        let bytes = entry.file_name().to_bytes();
        if !bytes
            .get(..PREFIX.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(PREFIX.as_bytes()))
        {
            continue;
        }
        let name = entry
            .file_name()
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix(PREFIX))
            .filter(|s| valid(s))
            .ok_or(Error::Changed)?;
        if names.len() >= MAX_WORKSPACES - extra {
            return Err(Error::Limit);
        }
        if !names.insert(name.to_owned()) {
            return Err(Error::Changed);
        }
    }
    Ok((names, remaining))
}

pub(super) struct Request<'a> {
    name: &'a str,
    from: Option<&'a str>,
}

impl Request<'_> {
    pub(super) fn review(
        &self,
        main: &Main<'_>,
        parent: &File,
        cancel: &AtomicBool,
    ) -> Result<(String, File, Option<Box<Origin>>)> {
        let slot = format!("{PREFIX}{}", self.name);
        disk::absent(parent, &slot)?;
        check::unused(parent, self.name)?;
        // A fresh store has no bindings to test yet. Reject unsupported storage
        // at review instead of finding out after copying the whole project.
        creation_nanos(&parent.metadata().map_err(|_| Error::Storage)?)?;
        let listed = inspect(main, parent, true, cancel)?;
        if let Some(name) = self.from {
            let (root, origin) = Origin::open(main, parent, name, &listed)?;
            Ok((slot, root, Some(Box::new(origin))))
        } else {
            Ok((slot, directory(main.checkout)?, None))
        }
    }
}

fn creation_nanos(meta: &std::fs::Metadata) -> Result<u128> {
    meta.created()
        .map_err(|_| Error::Metadata)?
        .duration_since(UNIX_EPOCH)
        .map(|age| age.as_nanos())
        .map_err(|_| Error::Metadata)
}

pub(super) fn charge_record(report: &mut CaptureReport) -> Result<()> {
    let unit = report.unit_bytes;
    let bytes = RECORD_BYTES
        .div_ceil(unit)
        .checked_mul(unit)
        .ok_or(Error::Capacity)?;
    report.space.required_bytes = report
        .space
        .required_bytes
        .checked_add(bytes)
        .ok_or(Error::Capacity)?;
    Ok(())
}

impl SetupStore<'_> {
    /// Like [Self::review_capture_with], including consent for every saved
    /// file. Also inspect staging names and private workspace records.
    /// Bind a name matching `[a-z][a-z0-9_-]{0,47}` except `main`. Charge
    /// space for a fixed private record in addition to the copied files.
    /// The private filesystem must report creation times.
    pub fn review_workspace<'a>(
        &'a self,
        checkout: &'a ProjectLocation,
        name: &str,
        limits: CaptureLimits,
        method: CaptureMethod,
        cancel: &AtomicBool,
    ) -> Result<WorkspaceProposal<'a>> {
        if !valid(name) {
            return Err(Error::InvalidName);
        }
        let request = Request { name, from: None };
        let capture = self.review_copy(checkout, limits, method, cancel, Some(request))?;
        Ok(WorkspaceProposal {
            capture,
            name: name.to_owned(),
        })
    }

    /// Review a new independent copy of the named workspace's current
    /// saved files, including hidden files. Keep both Main and the source
    /// idle. The same limits, approvals and external-writer restrictions as
    /// [Self::review_workspace] apply. Main remains the registered checkout.
    /// No session, history or parent relationship is copied.
    pub fn review_workspace_from<'a>(
        &'a self,
        checkout: &'a ProjectLocation,
        source_name: &str,
        new_name: &str,
        limits: CaptureLimits,
        method: CaptureMethod,
        cancel: &AtomicBool,
    ) -> Result<WorkspaceProposal<'a>> {
        if !valid(source_name) || !valid(new_name) || source_name == new_name {
            return Err(Error::InvalidName);
        }
        let request = Request {
            name: new_name,
            from: Some(source_name),
        };
        let capture = self.review_copy(checkout, limits, method, cancel, Some(request))?;
        Ok(WorkspaceProposal {
            capture,
            name: new_name.to_owned(),
        })
    }

    /// Require the same idle Main and protected staging area as creation.
    /// Validate all bindings or fail the listing. At most 8192 staging
    /// entries and 256 workspaces. Do not inspect or attest to edited files.
    pub fn workspaces(&self, checkout: &ProjectLocation) -> Result<Vec<Workspace>> {
        let main = Main::open(self, checkout)?;
        let idle = main.lock()?;
        main.check(&idle)?;
        let parent = directory(&main.staging)?;
        let stamp = Stamp::read(&parent)?;
        let results = inspect(&main, &parent, false, &AtomicBool::new(false))?;
        main.check(&idle)?;
        stamp.confirm(&parent)?;
        Ok(results)
    }
}

// A partial or damaged slot blocks new names as well as listing. Otherwise
// a new approval could succeed without a usable way to find the result.
fn inspect(
    main: &Main<'_>,
    parent: &File,
    creating: bool,
    cancel: &AtomicBool,
) -> Result<Vec<Workspace>> {
    let mut results = Vec::new();
    for name in names(parent, creating, cancel)?.0 {
        running(cancel)?;
        let slot = format!("{PREFIX}{name}");
        let (folder, before) = disk::open(parent, &slot, None)?;
        validate(main, &name, &folder, RECORD)?;
        before.confirm(&folder)?;
        before.named(parent, &slot)?;
        results.push(Workspace {
            name,
            path: main.staging.normalized_path().join(slot).join(FILES),
            transfers: None,
        });
    }
    Ok(results)
}

// A checksum over fixed-width registration evidence, three identities
// (including the record itself), and the final name. Birth times distinguish
// recycled inode numbers. Refuse a filesystem without that evidence. This
// detects damage or replacement, not forgery by a writer with storage access.
fn binding(
    main: &Main<'_>,
    name: &str,
    folder: &File,
    root: &File,
    record: &File,
) -> Result<[u8; 32]> {
    let claim = &main.claim;
    let mut hash = Sha256::new()
        .chain_update(b"slingy-workspace-v1")
        .chain_update(claim.operation.to_le_bytes())
        .chain_update(claim.project)
        .chain_update(claim.main)
        .chain_update(claim.fingerprint)
        .chain_update(claim.staging);
    for (file, dir, mode) in [
        (folder, true, 0o700),
        (root, true, 0o700),
        (record, false, 0o600),
    ] {
        let meta = file.metadata().map_err(|_| Error::Storage)?;
        if meta.is_dir() != dir || (!dir && !meta.is_file()) || meta.mode() & 0o7777 != mode {
            return Err(Error::Metadata);
        }
        hash.update(meta.dev().to_le_bytes());
        hash.update(meta.ino().to_le_bytes());
        hash.update(creation_nanos(&meta)?.to_le_bytes());
    }
    Ok(hash.chain_update(name.as_bytes()).finalize().into())
}

fn members(folder: &File, marker: &str) -> Result<()> {
    if !crate::private_directory(folder) {
        return Err(Error::Metadata);
    }
    let mut entries = 0;
    for (i, entry) in Dir::read_from(folder)
        .map_err(|_| Error::Storage)?
        .enumerate()
    {
        if i >= 4 {
            return Err(Error::Changed);
        }
        let entry = entry.map_err(|_| Error::Storage)?;
        match entry.file_name().to_str() {
            Ok("." | "..") => continue,
            Ok(s) if s == FILES || s == marker => entries += 1,
            Ok(PENDING) => return Err(Error::Uncertain),
            _ => return Err(Error::Changed),
        }
    }
    if entries != 2 {
        return Err(Error::Changed);
    }
    Ok(())
}

struct Validated {
    root: File,
    tree: Stamp,
    record: Stamp,
    digest: [u8; 32],
}

fn validate(main: &Main<'_>, name: &str, folder: &File, marker: &str) -> Result<Validated> {
    members(folder, marker)?;
    let (root, tree) = disk::open(folder, FILES, None)?;
    let (mut record, stamp) = disk::open(folder, marker, None)?;
    if stamp.size() != RECORD_BYTES || stamp.is_dir() {
        return Err(Error::Changed);
    }
    let expected = binding(main, name, folder, &root, &record)?;
    let mut bytes = [0; RECORD_BYTES as usize];
    record.read_exact(&mut bytes).map_err(|_| Error::Storage)?;
    if bytes != expected {
        return Err(Error::Changed);
    }
    tree.named(folder, FILES)?;
    stamp.named(folder, marker)?;
    Ok(Validated {
        root,
        tree,
        record: stamp,
        digest: expected,
    })
}

// The editable descriptor alone can outlive a renamed or replaced slot.
// Pin the complete binding and any existing reservation directory as well.
pub(super) struct Origin {
    name: String,
    folder: File,
    pinned: Stamp,
    tree: Stamp,
    record: Stamp,
    session: Option<check::Session>,
}

impl Origin {
    fn open(
        main: &Main<'_>,
        parent: &File,
        name: &str,
        listed: &[Workspace],
    ) -> Result<(File, Self)> {
        if !listed.iter().any(|w| w.name() == name) {
            return Err(Error::UnknownWorkspace);
        }
        let slot = format!("{PREFIX}{name}");
        let (folder, pinned) = disk::open(parent, &slot, None)?;
        let Validated {
            root,
            tree,
            record,
            digest,
        } = validate(main, name, &folder, RECORD)?;
        let session = check::require_idle(main, parent, name, &folder, digest)?;
        pinned.named(parent, &slot)?;
        Ok((
            root,
            Self {
                name: name.to_owned(),
                folder,
                pinned,
                tree,
                record,
                session,
            },
        ))
    }

    pub(super) fn confirm(&self, main: &Main<'_>, parent: &File) -> Result<()> {
        let selected = validate(main, &self.name, &self.folder, RECORD)?;
        let current = check::require_idle(main, parent, &self.name, &self.folder, selected.digest)?;
        if current.is_some() != self.session.is_some() {
            return Err(Error::Changed);
        }
        if let Some(session) = &self.session {
            session.confirm(parent, &self.name)?;
        }
        self.record.named(&self.folder, RECORD)?;
        self.tree.named(&self.folder, FILES)?;
        self.pinned.named(parent, &format!("{PREFIX}{}", self.name))
    }
}

// Pass only the two pinned roots to a read-only operation. Neither a past
// listing nor a path returned to the foreground authorizes opening a tree.
pub(super) fn read_bound<T>(
    store: &SetupStore<'_>,
    checkout: &ProjectLocation,
    name: &str,
    cancel: &AtomicBool,
    read: impl FnOnce(&File, &File) -> Result<T>,
) -> Result<T> {
    running(cancel)?;
    if !valid(name) {
        return Err(Error::InvalidName);
    }
    let main = Main::open(store, checkout)?;
    let idle = main.lock()?;
    main.check(&idle)?;
    let parent = directory(&main.staging)?;
    let before = Stamp::read(&parent)?;
    let listed = inspect(&main, &parent, false, cancel)?;
    let (source, origin) = Origin::open(&main, &parent, name, &listed)?;
    before.confirm(&parent)?;
    let result = read(&directory(checkout)?, &source)?;
    main.check(&idle)?;
    origin.confirm(&main, &parent)?;
    before.confirm(&parent)?;
    running(cancel)?;
    Ok(result)
}

impl<'a> WorkspaceProposal<'a> {
    /// The private source name for a fork. Main is represented by `None`.
    pub fn source_name(&self) -> Option<&str> {
        self.capture
            .origin
            .as_ref()
            .map(|origin| origin.name.as_str())
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Borrow the capture for review. Approval consumes the named proposal.
    pub fn capture(&self) -> &CaptureProposal<'a> {
        &self.capture
    }

    /// Approve the reviewed name, storage, transfer policy, and complete
    /// capture under the same conditions as [CaptureProposal::copy_approved].
    /// Preserve interrupted drafts and occupied names for separate review.
    /// A lost acknowledgement can leave a completed record. Only a fresh
    /// validation of that record can establish the current binding.
    pub fn copy_approved(self, cancel: &AtomicBool) -> Result<Workspace> {
        self.publish(cancel, |dir| fsync(dir))
    }

    pub(super) fn publish(
        self,
        cancel: &AtomicBool,
        sync: impl FnOnce(&File) -> rustix::io::Result<()>,
    ) -> Result<Workspace> {
        let p = &self.capture;
        let (idle, writer) = p.preflight(cancel, cloning::native)?;
        inspect(&p.main, &p.parent, true, cancel)?;
        p.ready(&idle)?;
        check::unused(&p.parent, &self.name)?;
        running(cancel)?;
        let folder = disk::create_dir(&p.parent, &p.draft)?;
        let root = disk::create_dir(&folder, FILES)?;
        let draft = p.copy_into(idle, writer, root)?;
        let flags =
            OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::WRONLY;
        let mut record = File::from(
            openat(&folder, PENDING, flags, Mode::RUSR | Mode::WUSR).map_err(|_| Error::Storage)?,
        );
        let empty = Stamp::read(&record)?;
        if empty.is_dir() || empty.size() != 0 {
            return Err(Error::Changed);
        }
        empty.named(&folder, PENDING)?;
        let bytes = binding(&p.main, &self.name, &folder, &draft.root, &record)?;
        fsync(&folder).map_err(|_| Error::Storage)?;
        let mut stamp = Stamp::read(&folder)?;
        draft.verify(cancel)?;
        check::unused(&p.parent, &self.name)?;
        members(&folder, PENDING)?;
        empty.named(&folder, PENDING)?;
        draft.output.stamp.named(&folder, FILES)?;
        draft.move_exclusive(&stamp, cancel)?;

        // The name is reserved, but a pending copy never passes lookup.
        // Keep the marker empty until the move is durable and both trees
        // rechecked. Renaming a failed draft's marker cannot certify it.
        let finish = || -> Result<()> {
            sync(&p.parent).map_err(|_| Error::Storage)?;
            stamp.renamed(&folder)?;
            draft.verify(cancel)?;
            members(&folder, PENDING)?;
            empty.confirm(&record)?;
            empty.named(&folder, PENDING)?;
            draft.output.stamp.named(&folder, FILES)?;
            stamp.named(&p.parent, &p.name)?;
            running(cancel)?;
            record
                .write_all(&bytes)
                .and_then(|()| record.sync_all())
                .map_err(|_| Error::Storage)?;
            validate(&p.main, &self.name, &folder, PENDING)?;
            p.check_source(&draft.idle)?;
            check::unused(&p.parent, &self.name)?;
            stamp.named(&p.parent, &p.name)?;
            renameat_with(&folder, PENDING, &folder, RECORD, RenameFlags::NOREPLACE)
                .map_err(|_| Error::Storage)?;
            fsync(&folder).map_err(|_| Error::Storage)?;
            let published = Stamp::read(&folder)?;
            validate(&p.main, &self.name, &folder, RECORD)?;
            p.check_source(&draft.idle)?;
            draft.output.stamp.named(&folder, FILES)?;
            published.named(&p.parent, &p.name)
        };
        finish().map_err(|_| Error::Uncertain)?;
        Ok(Workspace {
            name: self.name,
            path: p.main.staging.normalized_path().join(&p.name).join(FILES),
            transfers: Some(draft.transfers),
        })
    }
}

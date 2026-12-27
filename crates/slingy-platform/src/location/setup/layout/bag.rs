//! Private file copies of one idle registered Main and reservations for
//! trusted checks. No execution, promotion, Git operation or new registry row.
//!
//! A trusted controller must establish exclusive control of storage and its
//! mounts, and quiescence of the entire source (including external writers,
//! databases and surviving workers) throughout each operation. Managed locks
//! and repeated checks cannot freeze a tree or detect every intervening edit.
//!
//! This first capture supports an ordinary non-Git directory tree with
//! unambiguous ASCII names, owned writable files and directories, no links,
//! shared writes, special modes, ACLs, file flags or extra attributes. Matching
//! OS-managed macOS provenance is allowed. The capture includes hidden
//! files. It retains owner permissions and modification times, makes access
//! owner-only, and can expand sparse data. Inodes and creation, access and
//! change times are local to each copy. Linux needs statx mount-root
//! reporting and readable inode flags. Unsupported metadata fails closed.
use super::{Claim, Issue, ProjectLocation, Registration, Registry, SetupStore, registry};
use crate::setup::{LocalIssue, state};
use crate::staging::CopySpace;
use rustix::fs::{RenameFlags, fsync, renameat_with};
use rustix::io::Errno;
use std::fmt;
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};

mod cloning;
mod diff;
mod disk;
mod idle;
#[cfg(test)]
mod tests;
mod tree;
mod workspace;
pub use cloning::{CaptureMethod, CaptureTransfers};
pub use diff::{DiffCounts, WorkspaceChange, WorkspaceDiff};
use disk::Stamp;
use idle::Idle;
use tree::Check;
pub use tree::{CaptureEntry, CaptureReport};
pub use workspace::{Workspace, WorkspaceCheck, WorkspaceProposal};

type Result<T> = std::result::Result<T, CaptureError>;
use CaptureError as Error;

/// Per traversal. Depth counts components below Main, including filenames.
/// Hard ceilings are 16,384 files, 4,096 subdirectories, 32 levels and 1 GiB.
/// The reserve adds a safety margin to the rounded file sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureLimits {
    pub max_files: usize,
    pub max_directories: usize,
    pub max_depth: usize,
    pub max_bytes: u64,
    pub reserve_bytes: u64,
}

impl Default for CaptureLimits {
    fn default() -> Self {
        Self {
            max_files: 4096,
            max_directories: 1024,
            max_depth: 16,
            max_bytes: 256 << 20,
            reserve_bytes: 0,
        }
    }
}

impl CaptureLimits {
    fn check(&self) -> Result<()> {
        if self.max_files > 16384
            || self.max_directories > 4096
            || self.max_depth > 32
            || self.max_bytes > 1 << 30
        {
            return Err(Error::Limit);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureError {
    Local(LocalIssue),
    Unregistered,
    InvalidName,
    UnknownWorkspace,
    Reservation(crate::supervision::ReserveError),
    Busy,
    Git,
    Unsupported,
    Metadata,
    Limit,
    Capacity,
    Shortfall(CopySpace),
    Cancelled,
    Changed,
    Occupied,
    Storage,
    Uncertain,
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Local(issue) => return issue.fmt(f),
            Self::Unregistered => "capture requires a registered Main",
            Self::InvalidName => {
                "use 1 to 48 lowercase ASCII letters, digits, underscores or hyphens. Start with a letter. The name main is reserved"
            }
            Self::UnknownWorkspace => "no such workspace under this Main",
            Self::Reservation(issue) => return issue.fmt(f),
            Self::Busy => "Main is in use or recovery is pending",
            Self::Git => "capture requires a non-Git Main outside other projects",
            Self::Unsupported => {
                "capture needs ordinary files and directories with supported names on one volume"
            }
            Self::Metadata => "capture cannot preserve these permissions or file attributes",
            Self::Limit => "capture exceeds a file, directory, depth, path or byte limit",
            Self::Capacity => "could not estimate private copy space",
            Self::Shortfall(_) => "insufficient available space for the private copy",
            Self::Cancelled => "capture cancelled before publication",
            Self::Changed => "Main, its registration or private storage changed. Review again",
            Self::Occupied => "the capture destination is occupied",
            Self::Storage => "could not read, write or sync the capture",
            Self::Uncertain => {
                "publication could not be confirmed. Preserve the private copy for review"
            }
        })
    }
}

impl std::error::Error for CaptureError {}

impl From<Issue> for CaptureError {
    fn from(issue: Issue) -> Self {
        Self::Local(issue.into())
    }
}

impl From<registry::Issue> for CaptureError {
    fn from(issue: registry::Issue) -> Self {
        Issue::Registry(issue).into()
    }
}

fn running(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

struct Main<'a> {
    store: &'a SetupStore<'a>,
    checkout: &'a ProjectLocation,
    staging: ProjectLocation,
    registry: Registry<'a>,
    receipt: Registration,
    claim: Claim,
    head: Option<registry::GenerationRecord>,
    process: u32,
}

impl<'a> Main<'a> {
    fn open(store: &'a SetupStore<'a>, checkout: &'a ProjectLocation) -> Result<Self> {
        store.check(checkout)?;
        state::check_preparation(checkout, store.home, &store.state, None).map_err(Error::Local)?;
        let registry = Registry::open_read_only(&store.state, checkout)?;
        let (receipt, claim) = registry.registered_claim()?.ok_or(Error::Unregistered)?;
        let staging = store.bound_staging(checkout, &claim)?;
        let head = registry.generation(&claim, None)?;
        Ok(Self {
            store,
            checkout,
            staging,
            registry,
            receipt,
            claim,
            head,
            process: std::process::id(),
        })
    }

    fn check_locations(&self) -> Result<()> {
        if self.process != std::process::id() {
            return Err(Error::Changed);
        }
        self.store.check(self.checkout)?;
        state::check_preparation(
            self.checkout,
            self.store.home,
            &self.store.state,
            Some(&self.staging),
        )
        .map_err(Error::Local)?;
        if !matches!(self.checkout.setup_git(), Ok(None))
            || self.checkout.parents.iter().any(|parent| {
                let present = |name| !matches!(parent.probe(name), Ok(None));
                present("HEAD") && (present("objects") || present("refs") || present("commondir"))
            })
        {
            return Err(Error::Git);
        }
        if super::staging_identity(&self.store.state, &self.staging, self.checkout)?
            != self.claim.staging
        {
            return Err(Error::Changed);
        }
        for name in ["pending", ".active"] {
            if !matches!(self.staging.project().probe(name), Ok(None)) {
                return Err(Error::Busy);
            }
        }
        Ok(())
    }

    fn lock(&self) -> Result<Idle> {
        self.check_locations()?;
        Idle::acquire(&self.staging, self.head)
    }

    fn check(&self, idle: &Idle) -> Result<()> {
        self.check_locations()?;
        idle.recheck(&self.staging)?;
        let Some((receipt, claim)) = self.registry.registered_claim()? else {
            return Err(Error::Changed);
        };
        if receipt != self.receipt
            || claim != self.claim
            || self.registry.generation(&claim, None)? != self.head
        {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

/// A process-bound, one-use decision. Dropping the review creates nothing.
/// No operation lock or database transaction spans the approval prompt.
#[must_use]
pub struct CaptureProposal<'a> {
    main: Main<'a>,
    source: File,
    origin: Option<Box<workspace::Origin>>,
    parent: File,
    parent_stamp: Stamp,
    manifest: tree::Node,
    report: CaptureReport,
    method: CaptureMethod,
    clones: cloning::Plan,
    id: u128,
    draft: String,
    name: String,
}

/// A verified, independently writable directory in this Main's private
/// storage. Its ID and descriptor are local and grant no execution rights.
/// Dropping the handle leaves the files in place.
pub struct Capture {
    id: u128,
    directory: File,
    transfers: CaptureTransfers,
}

impl Capture {
    pub fn transfers(&self) -> CaptureTransfers {
        self.transfers
    }

    pub fn id(&self) -> u128 {
        self.id
    }

    /// For the trusted controller only. Never pass private storage handles
    /// to project code. Observations expire as soon as the tree changes.
    pub fn directory(&self) -> &File {
        &self.directory
    }
}

impl fmt::Debug for CaptureProposal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CaptureProposal [private]")
    }
}

impl fmt::Debug for Capture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Capture [private]")
    }
}

fn directory(location: &ProjectLocation) -> Result<File> {
    location
        .project()
        .root
        .try_clone()
        .map(File::from)
        .map_err(|_| Error::Storage)
}

impl SetupStore<'_> {
    /// Requires permission to inspect the complete tree, fixed project and
    /// bare Git markers on its ancestors, private registry and reservations.
    /// Read-only, including refusal of a pending journal.
    /// No project code is run. Reads can update filesystem access times.
    pub fn review_capture<'a>(
        &'a self,
        checkout: &'a ProjectLocation,
        limits: CaptureLimits,
        cancel: &AtomicBool,
    ) -> Result<CaptureProposal<'a>> {
        self.review_capture_with(checkout, limits, CaptureMethod::Copy, cancel)
    }

    /// Same authority and limits as [Self::review_capture]. Bind the
    /// transfer method and its fallback to the one-use decision. Native
    /// whole-file clones cannot enforce a byte bound on a growing Main file,
    /// so only identical data already in this private draft is eligible.
    pub fn review_capture_with<'a>(
        &'a self,
        checkout: &'a ProjectLocation,
        limits: CaptureLimits,
        method: CaptureMethod,
        cancel: &AtomicBool,
    ) -> Result<CaptureProposal<'a>> {
        self.review_copy(checkout, limits, method, cancel, None)
    }

    fn review_copy<'a>(
        &'a self,
        checkout: &'a ProjectLocation,
        limits: CaptureLimits,
        method: CaptureMethod,
        cancel: &AtomicBool,
        workspace: Option<workspace::Request<'_>>,
    ) -> Result<CaptureProposal<'a>> {
        running(cancel)?;
        limits.check()?;
        let main = Main::open(self, checkout)?;
        let idle = main.lock()?;
        main.check(&idle)?;
        let parent = directory(&main.staging)?;
        let parent_stamp = Stamp::read(&parent)?;
        // Reuse the registry's read-only opaque ID generator in a separate
        // namespace. Only exclusive creation and rename can claim the names.
        let id = main.registry.generation_id()?;
        let draft = format!(".capture-v1-{id:032x}");
        let (name, source, origin) = if let Some(request) = &workspace {
            request.review(&main, &parent, cancel)?
        } else {
            (format!("capture-v1-{id:032x}"), directory(checkout)?, None)
        };
        let (manifest, mut report) = tree::review(&source, &parent, limits, cancel)?;
        if workspace.is_some() {
            workspace::charge_record(&mut report)?;
        }
        let mut clones = cloning::Plan::default();
        if method == CaptureMethod::CloneOrCopy {
            manifest.count_files(&mut clones);
            clones = clones.select();
        }
        let proposal = CaptureProposal {
            main,
            source,
            origin,
            parent,
            parent_stamp,
            manifest,
            report,
            method,
            clones,
            id,
            draft,
            name,
        };
        proposal.ready(&idle)?;
        running(cancel)?;
        Ok(proposal)
    }
}

impl CaptureProposal<'_> {
    /// Retain this private attempt ID locally to correlate an uncertain
    /// outcome. A name or ID alone never establishes successful publication.
    pub fn id(&self) -> u128 {
        self.id
    }

    pub fn registration(&self) -> &Registration {
        &self.main.receipt
    }

    pub fn report(&self) -> CaptureReport {
        self.report
    }

    pub fn method(&self) -> CaptureMethod {
        self.method
    }

    /// Upper bound on successful file clones. We pin at most 32 groups
    /// ranked by total bytes in repeated occurrences. Always present the
    /// full copy estimate and fallback policy, even for eligible files.
    pub fn clone_candidates(&self) -> usize {
        self.clones.candidates()
    }

    /// Local review only. Visit the exact relative names in component order,
    /// parents first, without reopening the source. Keep these private names
    /// out of automatic summaries, diagnostics and portable records.
    pub fn visit_entries(&self, mut visit: impl FnMut(&str, CaptureEntry)) {
        self.manifest.visit(&mut String::new(), &mut visit);
    }

    fn check_source(&self, idle: &Idle) -> Result<()> {
        self.main.check(idle)?;
        if let Some(origin) = &self.origin {
            origin.confirm(&self.main, &self.parent)?;
        }
        Ok(())
    }

    fn ready(&self, idle: &Idle) -> Result<()> {
        self.check_source(idle)?;
        disk::absent(&self.parent, &self.draft)?;
        disk::absent(&self.parent, &self.name)?;
        self.parent_stamp.confirm(&self.parent)
    }

    /// After explicit approval of the entire tree, owner-only permissions,
    /// copy cost and private destination. Budget for four source reads
    /// after review (preflight, copy, verification before and after the
    /// move), one full write and two readbacks. With [CaptureMethod::CloneOrCopy],
    /// also allow one extra readback of each private clone source and approve
    /// bounded copying for all unsupported clones. Each read may probe one
    /// extra byte per file for growth. No retry, deletion or adoption of
    /// previous drafts. Cancellation before the exclusive rename can leave
    /// hidden private files. An interruption during final verification
    /// reports [CaptureError::Uncertain] and requires separate review.
    pub fn copy_approved(self, cancel: &AtomicBool) -> Result<Capture> {
        self.prepare(cancel)?.publish(cancel)
    }

    fn prepare(&self, cancel: &AtomicBool) -> Result<Draft<'_>> {
        self.prepare_with(cancel, cloning::native)
    }

    fn prepare_with(&self, cancel: &AtomicBool, backend: cloning::Backend) -> Result<Draft<'_>> {
        let (idle, writer) = self.preflight(cancel, backend)?;
        let root = disk::create_dir(&self.parent, &self.draft)?;
        self.copy_into(idle, writer, root)
    }

    fn preflight<'a>(
        &'a self,
        cancel: &'a AtomicBool,
        backend: cloning::Backend,
    ) -> Result<(Idle, tree::Writer<'a>)> {
        running(cancel)?;
        let idle = self.main.lock()?;
        self.ready(&idle)?;
        self.manifest
            .verify(&self.source, Check::Contents, cancel)?;
        self.ready(&idle)?;
        let writer = tree::Writer::new(&self.parent, self.report, cancel, &self.clones, backend)?;
        Ok((idle, writer))
    }

    fn copy_into(&self, idle: Idle, mut writer: tree::Writer<'_>, root: File) -> Result<Draft<'_>> {
        let parent_stamp = Stamp::read(&self.parent)?;
        let output = writer.copy(&self.manifest, &self.source, &root)?;
        writer.check_space()?;
        Ok(Draft {
            proposal: self,
            idle,
            root,
            output,
            parent_stamp,
            transfers: writer.transfers(),
        })
    }
}

struct Draft<'a> {
    proposal: &'a CaptureProposal<'a>,
    idle: Idle,
    root: File,
    output: tree::Node,
    parent_stamp: Stamp,
    transfers: CaptureTransfers,
}

impl Draft<'_> {
    fn verify(&self, cancel: &AtomicBool) -> Result<()> {
        let p = self.proposal;
        tree::verify_pair((&p.manifest, &p.source), (&self.output, &self.root), cancel)?;
        p.check_source(&self.idle)
    }

    fn publish(self, cancel: &AtomicBool) -> Result<Capture> {
        self.publish_with_sync(cancel, |parent| fsync(parent))
    }

    fn move_exclusive(&self, stamp: &Stamp, cancel: &AtomicBool) -> Result<()> {
        let p = self.proposal;
        disk::absent(&p.parent, &p.name)?;
        self.parent_stamp.confirm(&p.parent)?;
        stamp.named(&p.parent, &p.draft)?;
        running(cancel)?;
        renameat_with(
            &p.parent,
            p.draft.as_str(),
            &p.parent,
            p.name.as_str(),
            RenameFlags::NOREPLACE,
        )
        .map_err(|e| {
            if e == Errno::EXIST {
                Error::Occupied
            } else {
                Error::Uncertain
            }
        })
    }

    fn publish_with_sync(
        mut self,
        cancel: &AtomicBool,
        sync: impl FnOnce(&File) -> rustix::io::Result<()>,
    ) -> Result<Capture> {
        let p = self.proposal;
        self.verify(cancel)?;
        self.move_exclusive(&self.output.stamp, cancel)?;
        // The move can change root ctime. Compare the pinned root against
        // its new name. No failure after the move permits a retry or cleanup.
        sync(&p.parent).map_err(|_| Error::Uncertain)?;
        self.output
            .stamp
            .renamed(&self.root)
            .and_then(|()| self.verify(cancel))
            .and_then(|()| self.output.stamp.named(&p.parent, &p.name))
            .map_err(|_| Error::Uncertain)?;
        Ok(Capture {
            id: p.id,
            directory: self.root,
            transfers: self.transfers,
        })
    }
}

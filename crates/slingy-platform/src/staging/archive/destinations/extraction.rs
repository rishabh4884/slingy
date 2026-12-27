//! Materialise a reviewed set as an inert candidate. The caller owns the
//! approval, private parent, mount policy and any subsequent activation.
use super::super::{Member, payload};
use super::{
    ArchiveError, ArchiveLimits, StagedWheel, WheelScheme, WheelSetReport, WheelSpace, set,
};
use crate::staging::StageError;
use rustix::fs::Stat;
use std::fmt;
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};

mod disk;
mod tree;
mod write;
use tree::{Children, Node, Source, Tree};

type Result<T> = std::result::Result<T, ExtractionError>;
use ExtractionError as Error;

/// The controller must supply an exclusively controlled, private local
/// directory outside all checkouts and active environments. No other process
/// may mutate this namespace or change mounts during review and extraction.
pub struct ExtractionTarget<'a, Parent = File> {
    /// A pinned location for a registered task, or a directory handle for
    /// a controller independently responsible for checking separation.
    pub parent: &'a Parent,
    /// Fresh controller-chosen ASCII component. Never derive it from a wheel.
    pub name: &'a str,
    /// Relative file or subtree names reserved for the runtime and launchers.
    /// These are exclusions, not files to create.
    pub reserved: &'a [&'a str],
    /// Includes implicit parents and the scheme roots, excludes the prefix.
    pub max_directories: usize,
    /// Additional free-space allowance for overhead. No disk reservation.
    pub reserve_bytes: u64,
}

impl<P> Copy for ExtractionTarget<'_, P> {}

impl<P> Clone for ExtractionTarget<'_, P> {
    fn clone(&self) -> Self {
        *self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractionError {
    Archive(ArchiveError),
    Target,
    Occupied,
    Capacity,
    Shortfall,
    Cancelled,
    Storage,
    Changed,
    Uncertain,
}

impl fmt::Display for ExtractionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Archive(error) => return error.fmt(f),
            Self::Target => "a private local parent and a valid candidate name are required",
            Self::Occupied => "the candidate name is already occupied",
            Self::Capacity => "cannot estimate the remaining extraction space",
            Self::Shortfall => "insufficient available space for the remaining extraction",
            Self::Cancelled => "extraction cancelled before publication",
            Self::Storage => "could not prepare the private candidate",
            Self::Changed => "the candidate or its inputs changed or failed verification",
            Self::Uncertain => "publication is uncertain, verify the candidate before proceeding",
        })
    }
}

impl std::error::Error for ExtractionError {}

impl From<ArchiveError> for ExtractionError {
    fn from(error: ArchiveError) -> Self {
        Self::Archive(error)
    }
}

impl From<StageError> for ExtractionError {
    fn from(error: StageError) -> Self {
        match error {
            StageError::Directory => Self::Target,
            StageError::InsufficientSpace(_) => Self::Shortfall,
            StageError::CapacityUnknown => Self::Capacity,
            _ => Self::Storage,
        }
    }
}

/// A one-use plan pinned to the original process, descriptors and checked
/// contents. The report is for display only. A proposal grants no authority.
#[must_use]
pub struct ExtractionProposal<'a> {
    wheels: Vec<&'a StagedWheel>,
    directory: File,
    name: String,
    report: WheelSetReport,
    space: WheelSpace,
    root: Tree,
    pid: u32,
    parent: Stat,
}

impl fmt::Debug for ExtractionProposal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExtractionProposal [private]")
    }
}

/// After approval to inspect the staged bytes and destination volume, plan
/// every file before writing anything. At most 4096 provider exclusions,
/// 65536 directories and 131072 regular files in this first extractor.
/// No lookup of the candidate name until extraction or verification.
pub fn review_extraction<'a>(
    wheels: &[&'a StagedWheel],
    limits: ArchiveLimits,
    scheme: WheelScheme<'_>,
    target: ExtractionTarget<'_>,
) -> std::result::Result<ExtractionProposal<'a>, ExtractionError> {
    review(set::Payload::Wheels(wheels), limits, scheme, target)
}

impl ExtractionProposal<'_> {
    /// A registered task with an explicitly reviewed package-free runtime
    /// still needs all prefix, scheme, reservation and capacity checks.
    pub(crate) fn review_standard_library(
        limits: ArchiveLimits,
        scheme: WheelScheme<'_>,
        target: ExtractionTarget<'_>,
    ) -> Result<Self> {
        review(set::Payload::StandardLibrary, limits, scheme, target)
    }
}

fn review<'a>(
    payload: set::Payload<'_, 'a>,
    limits: ArchiveLimits,
    scheme: WheelScheme<'_>,
    target: ExtractionTarget<'_>,
) -> Result<ExtractionProposal<'a>> {
    if !target
        .name
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        || target.name.len() > 128
        || !target
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || target.reserved.len() > 4096
    {
        return Err(Error::Target);
    }
    let parent = disk::parent(target.parent)?;
    let mut root = Tree::new(target.max_directories);
    // Validate the scheme before splitting any provider-controlled path.
    let report = set::collect(
        payload,
        limits,
        scheme,
        target.reserved,
        |wheel, path, entry| {
            let source = if entry.directory {
                None
            } else {
                Some(Source {
                    wheel,
                    member: entry.data,
                    digest: entry.digest.ok_or(ArchiveError::InvalidRecord)?,
                })
            };
            root.insert(path, source)
        },
    )?;
    for base in scheme.reserved().into_iter().chain([scheme.data]) {
        if !base.is_empty() {
            root.insert(base, None)?;
        }
    }
    if root.directories != report.directories || root.files != report.files {
        return Err(Error::Changed);
    }
    let space = report.estimate_space(target.parent, target.reserve_bytes)?;
    Ok(ExtractionProposal {
        wheels: payload.wheels().to_vec(),
        directory: target.parent.try_clone().map_err(|_| Error::Target)?,
        name: target.name.to_owned(),
        report,
        space,
        root,
        pid: std::process::id(),
        parent,
    })
}

impl ExtractionProposal<'_> {
    pub fn report(&self) -> &WheelSetReport {
        &self.report
    }

    pub(crate) fn file_owner(&self, relative_path: &str) -> Option<usize> {
        self.root.file_owner(relative_path)
    }

    pub fn space(&self) -> WheelSpace {
        self.space
    }

    fn recheck(&self) -> Result<()> {
        if self.pid != std::process::id()
            || !disk::same(&self.parent, &disk::parent(&self.directory)?)
        {
            return Err(Error::Changed);
        }
        for wheel in &self.wheels {
            wheel.source.checked_size()?;
        }
        Ok(())
    }

    /// With separate approval, extract to a new private draft, read back
    /// the entire tree and rename exclusively. Cancellation is cooperative
    /// up to the rename. Interrupted or rejected drafts may remain private.
    /// No interpreter, package, script or install hook runs.
    pub fn extract_approved(
        self,
        cancel: &AtomicBool,
    ) -> std::result::Result<WheelSetReport, ExtractionError> {
        self.extract_if_current(cancel, || Ok(()))
    }

    // A registered provider rechecks its live task after the expensive
    // write and readback, while a refusal can still leave the name absent.
    pub(crate) fn extract_if_current(
        self,
        cancel: &AtomicBool,
        current: impl FnOnce() -> Result<()>,
    ) -> Result<WheelSetReport> {
        self.write_if_current(cancel, current)?;
        Ok(self.report)
    }

    pub(crate) fn write_if_current(
        &self,
        cancel: &AtomicBool,
        current: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.recheck()?;
        cancelled(cancel)?;
        disk::require_absent(&self.directory, &self.name)?;
        let space = self
            .report
            .estimate_space(&self.directory, self.space.reserve_bytes)?;
        let mut writer = write::Writer::new(self, space, cancel)?;
        let draft = disk::Draft::new(&self.directory)?;
        writer.populate(&draft.root, &self.root.children)?;
        tree::verify(&draft.root, &self.root.children, cancel)?;
        current()?;
        self.recheck()?;
        writer.check_space()?;
        draft.publish(&self.name, cancel)
    }

    /// With separate approval, verify a named candidate against newly
    /// reviewed inputs. Never adopt an unfinished draft, modify a file,
    /// select an environment or infer that a previous rename was durable.
    pub fn verify_existing_approved(self) -> std::result::Result<WheelSetReport, ExtractionError> {
        self.verified_directory(&AtomicBool::new(false))?;
        Ok(self.report)
    }

    pub(crate) fn verified_directory(&self, cancel: &AtomicBool) -> Result<File> {
        cancelled(cancel)?;
        self.recheck()?;
        let root = disk::directory(&self.directory, &self.name)?;
        tree::verify(&root, &self.root.children, cancel)?;
        disk::confirm(&self.directory, &self.name, &root)?;
        self.recheck()?;
        Ok(root)
    }
}

fn cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

//! Controller-selected offline sources. Only an explicit directory review
//! lists entries. No project-supplied paths or repository fallback.
use super::{
    ProjectLocation, StagedWheel, WheelPreparationError as Error, WheelProposal, stage_wheel, state,
};
use crate::setup::access;
use crate::{Entry, READ, RootRelationship, check_unchanged};
use rustix::fs::{Mode, Stat, fstat, openat};
use rustix::process::geteuid;
use std::fmt;
use std::fs::File;
use std::io::{Read, Take};

mod directory;
pub use directory::{WheelDirectory, WheelDirectoryError};

/// A single-use review tied to a library, one filename and one lock pin.
/// The controller must disclose the selected source in its local review.
#[must_use]
pub struct LocalWheelProposal<'a, 's> {
    proposal: WheelProposal<'a>,
    library: &'s ProjectLocation,
    name: &'s str,
    observed: Stat,
    directory: Option<&'s Stat>,
}

impl fmt::Debug for LocalWheelProposal<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalWheelProposal [private]")
    }
}

impl<'a> WheelProposal<'a> {
    /// Inspect metadata for one explicitly selected file. The caller must
    /// control this separate, local library and its mounts. Never derive
    /// the library path from the checkout or take a filename from a URL.
    /// Opening the wheel requires [LocalWheelProposal::stage_approved] or
    /// [LocalWheelProposal::retain_approved].
    pub fn review_local_file<'s>(
        self,
        library: &'s ProjectLocation,
        name: &'s str,
    ) -> Result<LocalWheelProposal<'a, 's>, Error> {
        if name.len() > 255
            || !name.ends_with(".whl")
            || name.starts_with('.')
            || name.contains('/')
            || crate::validate_relative(name).is_err()
        {
            return Err(Error::Source);
        }
        self.task.check_locations()?;
        let observed = observe(&self, library, name)?;
        if u64::try_from(observed.st_size).ok() != self.selected().1.bytes {
            return Err(Error::SourceSize);
        }
        Ok(LocalWheelProposal {
            proposal: self,
            library,
            name,
            observed,
            directory: None,
        })
    }
}

fn observe(
    proposal: &WheelProposal<'_>,
    library: &ProjectLocation,
    name: &str,
) -> Result<Stat, Error> {
    check_library(library, proposal.task.checkout)?;
    if library.relationship(proposal.task.store.home) != Ok(RootRelationship::Separate) {
        return Err(Error::Source);
    }
    file_info(library, name)
}

fn check_library(library: &ProjectLocation, checkout: &ProjectLocation) -> Result<(), Error> {
    state::check_wheel_library(library)?;
    if library.relationship(checkout) != Ok(RootRelationship::Separate)
        || !library.outside_project_markers()
    {
        return Err(Error::Source);
    }
    Ok(())
}

fn file_info(library: &ProjectLocation, name: &str) -> Result<Stat, Error> {
    // lookup uses no-follow metadata and rejects hard links, special files
    // and changes of device without opening the selected file.
    let node = library
        .project()
        .lookup(name)
        .ok()
        .flatten()
        .ok_or(Error::Source)?;
    if node.kind != Entry::File || !eligible(&node.info) {
        return Err(Error::Source);
    }
    Ok(node.info)
}

pub(super) fn eligible(info: &Stat) -> bool {
    // Darwin sys/stat.h, SF_DATALESS. Opening an evicted file can trigger
    // a provider fetch. Reject the flag on both the name and descriptor.
    #[cfg(target_os = "macos")]
    if info.st_flags & 0x4000_0000 != 0 {
        return false;
    }
    info.st_uid == geteuid().as_raw() && info.st_mode & 0o400 != 0 && info.st_mode & 0o7022 == 0
}

impl<'a> LocalWheelProposal<'a, '_> {
    pub fn proposal(&self) -> &WheelProposal<'a> {
        &self.proposal
    }

    fn matches(&self, current: &Stat) -> Result<(), Error> {
        if !eligible(current) || current.st_gid != self.observed.st_gid {
            return Err(Error::Changed);
        }
        check_unchanged(&self.observed, current).map_err(|_| Error::Changed)
    }

    fn check_file(&self, file: &File) -> Result<(), Error> {
        self.matches(&fstat(file).map_err(|_| Error::Changed)?)?;
        if !access::permits(file, true) {
            return Err(Error::Source);
        }
        Ok(())
    }

    /// After approval, open the reviewed name relative to the pinned library.
    /// Check both the descriptor and the name around the bounded copy. The
    /// caller receives only the independently verified temporary stream.
    pub fn stage_approved(self) -> Result<StagedWheel, Error> {
        self.proposal.with_staging(|directory, candidate, limit| {
            self.with_source(|file| {
                stage_wheel(directory, candidate, file, limit).map_err(Error::Stage)
            })
        })
    }

    pub(super) fn with_source<T>(
        &self,
        copy: impl FnOnce(Take<&File>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.check_name()?;
        let file = File::from(
            openat(&self.library.project().root, self.name, READ, Mode::empty())
                .map_err(|_| Error::Changed)?,
        );
        self.check_file(&file)?;
        let size = u64::try_from(self.observed.st_size).map_err(|_| Error::SourceSize)?;
        let result = copy((&file).take(size))?;
        self.check_file(&file)?;
        self.check_name()?;
        Ok(result)
    }

    fn check_name(&self) -> Result<(), Error> {
        if let Some(before) = self.directory {
            directory::check_root(self.library, before)?;
        }
        self.matches(&observe(&self.proposal, self.library, self.name)?)
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_dataless_flag_disqualifies_an_otherwise_eligible_source() {
    let root = crate::tests::Fixture::new();
    let file = File::create_new(root.0.join("test.whl")).unwrap();
    let mut info = fstat(&file).unwrap();
    info.st_mode &= !0o022;
    assert!(eligible(&info));
    info.st_flags |= 0x4000_0000;
    assert!(!eligible(&info));
}

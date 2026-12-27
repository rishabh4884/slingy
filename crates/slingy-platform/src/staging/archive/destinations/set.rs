//! One destination index for a provider's selected builds. Never combine
//! alternatives from an inventory or carry a partial result across attempts.
use super::{ArchiveError, ArchiveLimits, DestinationReport, Index, StagedWheel, WheelScheme};
use slingy_core::inspection::plan::{RequirementIssue, WheelRequirements};

mod allocation;
use allocation::FileSizes;
pub use allocation::WheelSpace;

/// Counts for the proposed tree. Directories include the scheme roots and
/// all distinct parents, excluding the prefix itself. Payload sizes exclude
/// filesystem overhead and anything an installer would generate or rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WheelSetReport {
    pub wheels: Vec<DestinationReport>,
    pub archive_bytes: u64,
    pub expanded_bytes: u64,
    pub files: usize,
    pub directories: usize,
    sizes: FileSizes,
    requirements: Vec<Result<WheelRequirements, RequirementIssue>>,
}

impl WheelSetReport {
    /// Declarations from each verified METADATA file, in selection order.
    /// An unsupported requirement leaves the destination review usable.
    /// The caller must still check the chosen interpreter and dependencies.
    pub fn requirements(&self) -> &[Result<WheelRequirements, RequirementIssue>] {
        &self.requirements
    }
}

/// After approval, review 1 to 1024 selected wheels for one empty prefix
/// with a common scheme. The archive, entry and expanded byte limits cover
/// the entire set. The per-file limit still applies to each member.
/// Results follow input order. No package paths or partial reports escape
/// on failure. This does not resolve dependencies or grant install access.
pub fn review_wheel_set(
    wheels: &[&StagedWheel],
    limits: ArchiveLimits,
    scheme: WheelScheme<'_>,
) -> Result<WheelSetReport, ArchiveError> {
    collect(Payload::Wheels(wheels), limits, scheme, &[], |_, _, _| {
        Ok(())
    })
}

// An empty archive selection must never stand in for a package-free runtime.
#[derive(Clone, Copy)]
pub(super) enum Payload<'s, 'w> {
    Wheels(&'s [&'w StagedWheel]),
    StandardLibrary,
}

impl<'s, 'w> Payload<'s, 'w> {
    pub(super) fn wheels(self) -> &'s [&'w StagedWheel] {
        match self {
            Self::Wheels(wheels) => wheels,
            Self::StandardLibrary => &[],
        }
    }
}

pub(super) fn collect(
    payload: Payload<'_, '_>,
    limits: ArchiveLimits,
    scheme: WheelScheme<'_>,
    reserved: &[&str],
    mut placed: impl FnMut(usize, &str, &super::NamedMember) -> Result<(), ArchiveError>,
) -> Result<WheelSetReport, ArchiveError> {
    let wheels = payload.wheels();
    if matches!(payload, Payload::Wheels(_)) && !(1..=1024).contains(&wheels.len()) {
        return Err(ArchiveError::InvalidSet);
    }
    let mut index = Index::new(scheme)?;
    let mut remaining = limits;
    let mut reports = Vec::with_capacity(wheels.len());
    let mut requirements = Vec::with_capacity(wheels.len());
    let mut sizes = FileSizes::default();
    for (i, wheel) in wheels.iter().enumerate() {
        if wheels[..i]
            .iter()
            .any(|prior| prior.identity.same_distribution(&wheel.identity))
        {
            return Err(ArchiveError::Conflict);
        }
        let report = wheel.with_identity(remaining, |identity, checked, entries| {
            let report = index.review(identity, checked.release, entries, |path, entry| {
                placed(i, path, entry)
            })?;
            requirements.push(checked.requirements());
            sizes.0.extend(
                entries
                    .iter()
                    .filter(|e| !e.directory)
                    .map(|e| e.data.expanded),
            );
            Ok(report)
        })?;
        let archive = report.identity.record.archive;
        // The archive reader checked each of these against the remaining
        // budget before inflating this wheel. Include explicit ZIP folders.
        remaining.max_archive_bytes -= archive.archive_bytes;
        remaining.max_entries -= archive.files + archive.directories;
        remaining.max_expanded_bytes -= archive.expanded_bytes;
        reports.push(report);
    }
    // A previous wheel may have changed while a later one was being read.
    // The caller still needs to verify again at the point of use.
    for wheel in wheels {
        wheel.source.checked_size()?;
    }
    let directories = index.paths.directories();
    // Reserve interpreter files and future launchers against direct and
    // ancestor conflicts. These names never create output directories.
    for path in reserved {
        index.paths.place(path, false)?;
    }
    Ok(WheelSetReport {
        wheels: reports,
        requirements,
        archive_bytes: limits.max_archive_bytes - remaining.max_archive_bytes,
        expanded_bytes: limits.max_expanded_bytes - remaining.max_expanded_bytes,
        files: sizes.0.len(),
        sizes,
        directories,
    })
}

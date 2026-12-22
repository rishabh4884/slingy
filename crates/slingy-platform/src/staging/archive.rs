//! Measure a narrow subset of ZIP wheels held in private staging. Neither
//! member names nor payloads are returned to callers. This is no installer.
use super::{StagedWheel, check_file};
use rustix::fs::fstat;
use std::fmt;

mod layout;
mod paths;
mod payload;

const MAX_NAME: usize = 1024;

/// Bounds for one review. The archive limit covers the input file length.
/// Entries include explicit directories. The byte limits cover uncompressed
/// payload, independent of the space used for the staged copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    pub max_archive_bytes: u64,
    pub max_entries: usize,
    pub max_file_bytes: u64,
    pub max_expanded_bytes: u64,
}

/// Streamed payload sizes only. Actual installation can require space for
/// filesystem metadata, allocation rounding, generated files and build steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveReport {
    pub archive_bytes: u64,
    pub files: usize,
    /// Explicit directory records. Implicit parent folders are excluded.
    pub directories: usize,
    pub deflated_files: usize,
    pub expanded_bytes: u64,
    pub largest_file_bytes: u64,
}

/// Diagnostics intentionally omit archive contents, paths and OS details.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveError {
    Storage,
    Invalid,
    Integrity,
    Unsupported,
    UnsafePath,
    Conflict,
    ArchiveLimit,
    EntryLimit,
    MemberLimit,
    ExpansionLimit,
    MetadataLimit,
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Storage => "the staged wheel changed or could not be read",
            Self::Invalid => "the wheel has an invalid or inconsistent ZIP layout",
            Self::Integrity => "a wheel payload failed its stream, size or checksum check",
            Self::Unsupported => "the wheel uses an unsupported ZIP feature",
            Self::UnsafePath => "the wheel contains an unsafe path or file type",
            Self::Conflict => "wheel entries have conflicting paths",
            Self::ArchiveLimit => "the wheel exceeds the archive size limit",
            Self::EntryLimit => "the wheel exceeds the entry count limit",
            Self::MemberLimit => "a wheel file exceeds the per-file expansion limit",
            Self::ExpansionLimit => "the wheel exceeds the total expansion limit",
            Self::MetadataLimit => "the wheel exceeds the archive metadata limit",
        })
    }
}

impl std::error::Error for ArchiveError {}

struct Member {
    offset: u64,
    compressed: u64,
    expanded: u64,
    crc32: u32,
    deflated: bool,
}

impl StagedWheel {
    /// After approval, check an ordinary single-disk ZIP32 layout and stream
    /// stored or DEFLATE payloads into a bounded scratch buffer. No extraction,
    /// imports or cursor changes. A decoder may inspect one excess output byte
    /// to reject a false length. The entire review stops on the first error.
    ///
    /// Success describes expansion only. Wheel metadata, RECORD hashes, target
    /// compatibility and permission to install or run still need separate checks.
    pub fn review_expansion(&self, limits: ArchiveLimits) -> Result<ArchiveReport, ArchiveError> {
        use ArchiveError::*;
        let file = &self.file;
        let before = fstat(file).map_err(|_| Storage)?;
        crate::check_unchanged(&self.verified, &before).map_err(|_| Storage)?;
        let size = u64::try_from(before.st_size).map_err(|_| Storage)?;
        check_file(file, size).map_err(|_| Storage)?;
        if size > limits.max_archive_bytes {
            return Err(ArchiveLimit);
        }

        // No inflation until all paths, regions and declared sizes agree.
        let (report, entries) = layout::review(file, size, limits)?;
        let mut total = 0u64;
        for entry in entries {
            let actual = payload::check(file, &entry)?;
            if actual != entry.expanded {
                return Err(Integrity);
            }
            total = total.checked_add(actual).ok_or(ExpansionLimit)?;
        }
        if total != report.expanded_bytes {
            return Err(Integrity);
        }
        check_file(file, size).map_err(|_| Storage)?;
        let after = fstat(file).map_err(|_| Storage)?;
        crate::check_unchanged(&before, &after).map_err(|_| Storage)?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs::File;

    #[test]
    fn a_staged_file_changed_after_readback_cannot_supply_a_report() {
        let root = Fixture::new();
        let directory = File::open(&root.0).unwrap();
        let file = super::super::scratch(&directory).unwrap();
        let verified = fstat(&file).unwrap();
        let staged = StagedWheel { file, verified };
        staged.file.set_len(22).unwrap();
        let limits = ArchiveLimits {
            max_archive_bytes: 1024,
            max_entries: 1,
            max_file_bytes: 1024,
            max_expanded_bytes: 1024,
        };
        assert_eq!(staged.review_expansion(limits), Err(ArchiveError::Storage));
    }
}

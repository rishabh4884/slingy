//! Review and prepare a narrow subset of wheels held in private staging.
//! Reports omit member names and contents. Extraction requires a new approval.
use super::{StagedWheel, VerifiedFile, check_file};
use rustix::fs::fstat;
use std::fmt;
use std::fs::File;
use std::rc::Rc;

mod destinations;
mod identity;
mod layout;
mod paths;
mod payload;
mod record;
pub(super) use destinations::extraction;

pub use destinations::{
    DestinationReport, WheelScheme, WheelSetReport, WheelSpace, review_wheel_set,
};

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

/// The archive expansion and the number of files that matched a SHA-256
/// entry. The manifest cannot hash itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordReport {
    pub archive: ArchiveReport,
    pub hashed_files: usize,
}

/// Internal file hashes and package labels agree with the staged candidate.
/// The placement flag is the wheel's declaration, not a check for native code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentityReport {
    pub record: RecordReport,
    pub root_is_purelib: bool,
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
    InvalidRecord,
    RecordMismatch,
    InvalidMetadata,
    IdentityMismatch,
    InvalidScheme,
    InvalidDestination,
    InvalidSet,
    DirectoryLimit,
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Storage => "the staged wheel changed or could not be read",
            Self::Invalid => "the wheel has an invalid or inconsistent ZIP layout",
            Self::Integrity => "a wheel payload failed its stream, size or checksum check",
            Self::Unsupported => "the wheel uses an unsupported archive or metadata feature",
            Self::UnsafePath => "the wheel contains an unsafe path or file type",
            Self::Conflict => "wheel entries conflict by path or distribution",
            Self::ArchiveLimit => "the wheel exceeds the archive size limit",
            Self::EntryLimit => "the wheel exceeds the entry count limit",
            Self::MemberLimit => "a wheel file exceeds the per-file expansion limit",
            Self::ExpansionLimit => "the wheel exceeds the total expansion limit",
            Self::MetadataLimit => "the wheel exceeds the archive metadata limit",
            Self::InvalidRecord => {
                "the wheel has missing or inconsistent RECORD entries or metadata files"
            }
            Self::RecordMismatch => "a wheel file differs from the size or digest in RECORD",
            Self::InvalidMetadata => "wheel identity fields are missing, malformed or ambiguous",
            Self::IdentityMismatch => "the wheel's release or build labels differ from the lock",
            Self::InvalidScheme => "wheel installation roots are invalid or overlap",
            Self::InvalidDestination => "a wheel entry cannot be placed in its installation area",
            Self::InvalidSet => "a destination review needs between 1 and 1024 selected wheels",
            Self::DirectoryLimit => "the proposed tree has too many directories",
        })
    }
}

impl std::error::Error for ArchiveError {}

#[derive(Clone, Copy)]
struct Member {
    offset: u64,
    compressed: u64,
    expanded: u64,
    crc32: u32,
    deflated: bool,
}

struct NamedMember {
    path: Rc<str>,
    directory: bool,
    data: Member,
    digest: Option<[u8; 32]>,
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
        self.source.inspect(limits, |file, entries, report| {
            let mut total = 0u64;
            for entry in entries {
                let actual = payload::check(file, &entry.data)?;
                total = total
                    .checked_add(actual)
                    .ok_or(ArchiveError::ExpansionLimit)?;
            }
            if total != report.expanded_bytes {
                return Err(ArchiveError::Integrity);
            }
            Ok(report)
        })
    }

    /// After approval, check the same expansion limits and verify an
    /// unquoted SHA-256 wheel RECORD against the actual file contents.
    /// Internal consistency establishes neither origin nor compatibility.
    pub fn verify_record(&self, limits: ArchiveLimits) -> Result<RecordReport, ArchiveError> {
        self.source.inspect(limits, |file, entries, report| {
            record::verify(file, entries, report, None)
        })
    }

    /// After approval, verify RECORD and compare the release, build and
    /// single compatibility tag with the screened lock filename. This
    /// does not test the interpreter, dependencies, publisher or code.
    pub fn verify_identity(&self, limits: ArchiveLimits) -> Result<IdentityReport, ArchiveError> {
        self.with_identity(limits, |report, _, _| Ok(report))
    }

    fn with_identity<T>(
        &self,
        limits: ArchiveLimits,
        review: impl FnOnce(
            IdentityReport,
            identity::Checked<'_>,
            &[NamedMember],
        ) -> Result<T, ArchiveError>,
    ) -> Result<T, ArchiveError> {
        self.source.inspect(limits, |file, entries, report| {
            let mut headers = identity::Headers::default();
            let record = record::verify(file, entries, report, Some(&mut headers))?;
            let checked = headers.check(&self.identity)?;
            let identity = IdentityReport {
                record,
                root_is_purelib: checked.root_is_purelib,
            };
            review(identity, checked, entries)
        })
    }
}

impl VerifiedFile {
    fn checked_size(&self) -> Result<u64, ArchiveError> {
        use ArchiveError::Storage;
        let size = u64::try_from(self.verified.st_size).map_err(|_| Storage)?;
        check_file(&self.file, size).map_err(|_| Storage)?;
        let current = fstat(&self.file).map_err(|_| Storage)?;
        crate::check_unchanged(&self.verified, &current).map_err(|_| Storage)?;
        Ok(size)
    }

    fn inspect<T>(
        &self,
        limits: ArchiveLimits,
        inspect: impl FnOnce(&File, &mut [NamedMember], ArchiveReport) -> Result<T, ArchiveError>,
    ) -> Result<T, ArchiveError> {
        let file = &self.file;
        let size = self.checked_size()?;
        if size > limits.max_archive_bytes {
            return Err(ArchiveError::ArchiveLimit);
        }

        // No inflation until all paths, regions and declared sizes agree.
        let (report, mut entries) = layout::review(file, size, limits)?;
        let result = inspect(file, &mut entries, report)?;
        self.checked_size()?;
        Ok(result)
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
        let staged = VerifiedFile { file, verified };
        staged.file.set_len(22).unwrap();
        let limits = ArchiveLimits {
            max_archive_bytes: 1024,
            max_entries: 1,
            max_file_bytes: 1024,
            max_expanded_bytes: 1024,
        };
        assert_eq!(
            staged.inspect(limits, |_, _, _| Ok(())),
            Err(ArchiveError::Storage)
        );
    }
}

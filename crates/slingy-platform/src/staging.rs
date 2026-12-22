//! Private staging and separately approved extraction of wheel candidates.
//! No package installation, activation, project lookup or network operations.
use crate::setup::access;
use rustix::fs::{AtFlags, Mode, OFlags, Stat, fstat, openat, unlinkat};
use rustix::io::Errno;
use rustix::process::geteuid;
use slingy_core::artifact::IntegrityError;
use slingy_core::inspection::plan::{Candidate, WheelIdentity};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicU64, Ordering};

mod archive;
mod space;
pub use archive::extraction::{
    ExtractionError, ExtractionProposal, ExtractionTarget, review_extraction,
};
pub use archive::{
    ArchiveError, ArchiveLimits, ArchiveReport, DestinationReport, IdentityReport, RecordReport,
    WheelScheme, WheelSetReport, WheelSpace, review_wheel_set,
};
pub use space::CopySpace;
pub(crate) use space::WheelCopy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageError {
    Directory,
    CapacityUnknown,
    InsufficientSpace(CopySpace),
    Storage,
    Integrity(IntegrityError),
}

impl fmt::Display for StageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory => f.write_str("a private staging directory is required"),
            Self::CapacityUnknown => {
                f.write_str("could not measure available space in private storage")
            }
            Self::InsufficientSpace(space) => write!(
                f,
                "the wheel copy has {} bytes left to write and private storage reports {} available",
                space.required_bytes, space.available_bytes
            ),
            Self::Storage => f.write_str("could not retain and verify the private copy"),
            Self::Integrity(reason) => reason.fmt(f),
        }
    }
}

impl std::error::Error for StageError {}

/// A single readable stream, with no public path or writable handle.
/// Dropping it releases the temporary file. Its contents match a lock entry,
/// which cannot establish the publisher, archive safety or installability.
pub struct StagedWheel {
    source: VerifiedFile,
    identity: WheelIdentity,
}

struct VerifiedFile {
    file: File,
    verified: Stat,
}

impl fmt::Debug for StagedWheel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StagedWheel [private]")
    }
}

impl Read for StagedWheel {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.source.file.read(buf)
    }
}

const PRIVATE: Mode = Mode::RUSR.union(Mode::WUSR);
const FLAGS: OFlags = OFlags::RDWR.union(OFlags::EXCL).union(OFlags::CLOEXEC);

fn scratch(directory: &File) -> rustix::io::Result<File> {
    #[cfg(target_os = "linux")]
    match openat(directory, ".", FLAGS | OFlags::TMPFILE, PRIVATE) {
        Ok(fd) => return Ok(fd.into()),
        Err(Errno::OPNOTSUPP | Errno::ISDIR | Errno::NOENT) => {}
        Err(error) => return Err(error),
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);
    named_scratch(directory, &NEXT)
}

fn named_scratch(directory: &File, next: &AtomicU64) -> rustix::io::Result<File> {
    // The fallback name is exclusively created and removed while empty.
    // A collision never authorises cleanup of an existing entry.
    for _ in 0..8 {
        let id = next.fetch_add(1, Ordering::Relaxed);
        let name = format!(".slingy-stage-{}-{id}", std::process::id());
        let flags = FLAGS | OFlags::CREATE | OFlags::NOFOLLOW;
        match openat(directory, name.as_str(), flags, PRIVATE) {
            Ok(fd) => {
                unlinkat(directory, name.as_str(), AtFlags::empty())?;
                return Ok(fd.into());
            }
            Err(Errno::EXIST) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(Errno::EXIST)
}

fn check_file(file: &File, expected_len: u64) -> Result<(), StageError> {
    let meta = file.metadata().map_err(|_| StageError::Storage)?;
    if !meta.is_file()
        || meta.uid() != geteuid().as_raw()
        || meta.mode() & 0o7777 != 0o600
        || !access::permits(file, true)
        || meta.nlink() != 0
        || meta.len() != expected_len
    {
        return Err(StageError::Storage);
    }
    Ok(())
}

/// Copy a bounded input into private storage and recheck the stored bytes
/// against the original pin before handing the stream to the caller.
///
/// Supply an open, exclusively controlled local scratch directory outside
/// the project. Ownership, mode and ACL checks cannot exclude other
/// processes with the same identity. The caller controls source access,
/// timeouts and disk budget. Available space is checked before copying and
/// periodically during writes. The check cannot reserve that space.
/// As with [Candidate::check_bytes], one extra
/// input byte can be consumed to detect overflow.
pub fn stage_wheel(
    directory: &File,
    candidate: &Candidate,
    input: impl Read,
    limit: u64,
) -> Result<StagedWheel, StageError> {
    if !crate::private_directory(directory) || !access::permits(directory, true) {
        return Err(StageError::Directory);
    }
    let copy = WheelCopy::prepare(directory, candidate, limit)?;
    let mut file = scratch(directory).map_err(|_| StageError::Storage)?;
    check_file(&file, 0)?;
    let bytes = copy.write(input, &file)?;
    file.sync_all().map_err(|_| StageError::Storage)?;
    check_file(&file, bytes)?;
    let verified = fstat(&file).map_err(|_| StageError::Storage)?;
    file.rewind().map_err(|_| StageError::Storage)?;
    candidate
        .check_bytes(&mut file, limit)
        .map_err(|_| StageError::Storage)?;
    file.rewind().map_err(|_| StageError::Storage)?;
    check_file(&file, bytes)?;
    let after = fstat(&file).map_err(|_| StageError::Storage)?;
    crate::check_unchanged(&verified, &after).map_err(|_| StageError::Storage)?;
    Ok(StagedWheel {
        source: VerifiedFile { file, verified },
        identity: candidate.identity(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;

    #[test]
    fn a_fallback_name_collision_leaves_the_existing_file_intact() {
        let root = Fixture::new();
        let dir = File::open(&root.0).unwrap();
        let occupied = root
            .0
            .join(format!(".slingy-stage-{}-0", std::process::id()));
        fs::write(&occupied, b"keep").unwrap();
        let file = named_scratch(&dir, &AtomicU64::new(0)).unwrap();
        check_file(&file, 0).unwrap();
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        assert_eq!(fs::read(occupied).unwrap(), b"keep");
    }
}

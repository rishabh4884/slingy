use super::{Project, ReadError, check_unchanged};
use rustix::fs::{Stat, fstat};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::File;

/// Local evidence for one approved file. Equality binds its pinned root,
/// relative path, device, inode, mode, link count, size, modification and
/// change times, and the SHA-256 digest of its contents.
///
/// Compare within one local operation. Inodes can be reused and timestamps
/// may be coarse. Matching observations cannot prove that a file stayed
/// unchanged between reads or that a process consumed those exact bytes.
pub struct FileRevision {
    root: (u64, u64),
    path: String,
    info: Stat,
    digest: [u8; 32],
}

impl fmt::Debug for FileRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FileRevision [private]")
    }
}

impl PartialEq for FileRevision {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root
            && self.path == other.path
            && check_unchanged(&self.info, &other.info).is_ok()
            && self.digest == other.digest
    }
}

impl Eq for FileRevision {}

impl FileRevision {
    /// Compare length and SHA-256 only, including across separate copies.
    /// This says nothing about provenance, permissions or file identity.
    pub fn same_contents(&self, other: &Self) -> bool {
        self.info.st_size == other.info.st_size && self.digest == other.digest
    }
}

impl Project {
    /// Stream one explicitly approved input or output, including binary data.
    /// The caller must authorise this exact project-relative path and budget.
    /// Passive inspection never requests a revision.
    ///
    /// Missing files return `None`. Like [Project::read], this rejects links
    /// and Git metadata, checks the descriptor and rewalks the path. A growing
    /// file can consume one extra byte to detect overflow. These checks cannot
    /// supply a snapshot or prevent a subsequent write.
    pub fn revision(&self, path: &str, limit: u64) -> Result<Option<FileRevision>, ReadError> {
        Ok(self
            .open_revision(path, limit)?
            .map(|(_, revision)| revision))
    }

    // Keep the exact read-only descriptor whose bytes were measured.
    // The caller must rewind it before passing it to a reader.
    pub(crate) fn open_revision(
        &self,
        path: &str,
        limit: u64,
    ) -> Result<Option<(File, FileRevision)>, ReadError> {
        let mut digest = Sha256::new();
        let Some((file, info)) = self.read_checked(path, limit, |chunk| digest.update(chunk))?
        else {
            return Ok(None);
        };
        let revision = FileRevision {
            root: (self.device, fstat(&self.root)?.st_ino),
            path: path.to_owned(),
            info,
            digest: digest.finalize().into(),
        };
        Ok(Some((file, revision)))
    }
}

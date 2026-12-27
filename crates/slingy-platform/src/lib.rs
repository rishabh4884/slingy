//! Platform observations and project access on macOS and Linux, with
//! separate operations for approved setup and session supervision.
//!
//! An open project pins one directory. All project-supplied names are resolved
//! from that descriptor, one component at a time, without following symlinks.
//! This detects common file replacement races. It cannot provide an atomic
//! snapshot of a directory tree or protect against a malicious filesystem.

#![forbid(unsafe_code)]

#[path = "observation/diagnostics.rs"]
pub mod diagnostics;
mod location;
pub mod observation;
pub mod python_worker;
mod revision;
pub mod staging;
pub mod supervision;

pub use location::{AdoptionReview, ProjectLocation, RootRelationship, recovery, registry, setup};
pub use revision::{FileRevision, GenerationBindings, InputSnapshot};
use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, Stat, fstat, openat, statat};
use rustix::io::Errno;
use rustix::process::geteuid;
pub use slingy_core::inspection::Entry;
use slingy_core::inspection::Source;

/// Return the OS and architecture visible to this process. Translation such
/// as Rosetta can change that view, so it cannot establish physical CPU type.
/// Only recognised labels leave this function. Hostnames are never included.
pub fn machine() -> (&'static str, &'static str) {
    let info = rustix::system::uname();
    machine_labels(info.sysname().to_bytes(), info.machine().to_bytes())
}

fn machine_labels(system: &[u8], architecture: &[u8]) -> (&'static str, &'static str) {
    let os = match system {
        b"Darwin" => "macos",
        b"Linux" => "linux",
        _ => "unknown",
    };
    let arch = match architecture {
        b"arm64" | b"aarch64" => "aarch64",
        b"x86_64" | b"amd64" => "x86_64",
        _ => "unknown",
    };
    (os, arch)
}

const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOCTTY);

// The caller must also exclude extra ACL grants and untrusted processes
// running as the owner. Neither is visible in these mode bits.
fn private_directory(directory: &File) -> bool {
    directory.metadata().is_ok_and(|meta| {
        meta.is_dir() && meta.uid() == geteuid().as_raw() && meta.mode() & 0o777 == 0o700
    })
}

/// No project bytes, private paths or OS error text appear in these messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    MissingRoot,
    InvalidPath,
    NotDirectory,
    NotFile,
    Symlink,
    HardLink,
    Blocked,
    DifferentFilesystem,
    Changed,
    TooLarge,
    InvalidUtf8,
    PermissionDenied,
    Io,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingRoot => "project directory does not exist",
            Self::InvalidPath => "invalid or ambiguous path",
            Self::NotDirectory => "expected a directory",
            Self::NotFile => "expected a regular file",
            Self::Symlink => "inspection will not follow a symbolic link",
            Self::HardLink => "inspection will not read a file with multiple hard links",
            Self::Blocked => "this path is excluded from passive inspection",
            Self::DifferentFilesystem => "path crosses a filesystem boundary",
            Self::Changed => "file changed during inspection, retry when edits have finished",
            Self::TooLarge => "file exceeds the inspection byte limit",
            Self::InvalidUtf8 => "expected UTF-8 text",
            Self::PermissionDenied => "permission denied during inspection",
            Self::Io => "filesystem error during inspection",
        })
    }
}

impl std::error::Error for ReadError {}

impl From<Errno> for ReadError {
    fn from(error: Errno) -> Self {
        match error {
            Errno::LOOP => Self::Symlink,
            Errno::NOTDIR => Self::NotDirectory,
            Errno::PERM | Errno::ACCESS => Self::PermissionDenied,
            Errno::NAMETOOLONG | Errno::INVAL => Self::InvalidPath,
            Errno::NOENT => Self::Changed,
            _ => Self::Io,
        }
    }
}

#[derive(Debug)]
pub struct Project {
    root: OwnedFd,
    device: u64,
}

struct Node<'a> {
    parent: OwnedFd,
    name: &'a str,
    info: Stat,
    kind: Entry,
}

// The two standard macOS temporary-directory aliases are the only
// substitutions we make. Never follow a link supplied by a checkout.
fn selected_path(root: &Path) -> Cow<'_, Path> {
    #[cfg(target_os = "macos")]
    if let Ok(rest) = root.strip_prefix("/")
        && (rest.starts_with("tmp") || rest.starts_with("var"))
    {
        return Cow::Owned(Path::new("/private").join(rest));
    }
    Cow::Borrowed(root)
}

impl Project {
    /// Open only the directory explicitly selected by the caller. A subsequent
    /// rename of that directory cannot redirect lookups to a new project.
    pub fn open(root: &Path) -> Result<Self, ReadError> {
        if root.as_os_str().is_empty() {
            return Err(ReadError::InvalidPath);
        }

        let root = selected_path(root);
        let base = if root.is_absolute() { "/" } else { "." };
        let mut dir = directory(CWD, OsStr::new(base))?.ok_or(ReadError::MissingRoot)?;
        for part in root.components() {
            if matches!(part, Component::RootDir | Component::CurDir) {
                continue;
            }
            dir = directory(&dir, part.as_os_str())?.ok_or(ReadError::MissingRoot)?;
        }
        Ok(Self {
            device: device(&fstat(&dir)?),
            root: dir,
        })
    }

    /// Determine the kind of an entry without opening its contents.
    pub fn probe(&self, path: &str) -> Result<Option<Entry>, ReadError> {
        Ok(self.lookup(path)?.map(|node| node.kind))
    }

    /// Compare aliases within this inspection. Device and inode are not
    /// persistent identifiers across deletions or moves between machines.
    pub fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, ReadError> {
        Ok(self
            .lookup(path)?
            .map(|node| (device(&node.info), node.info.st_ino)))
    }

    /// Read a regular file within the byte budget. Missing entries are
    /// distinct from unreadable, unsafe or unstable entries.
    pub fn read(&self, path: &str, max_bytes: usize) -> Result<Option<String>, ReadError> {
        let mut bytes = Vec::new();
        let found = self.read_checked(path, max_bytes as u64, |chunk| {
            bytes.extend_from_slice(chunk)
        })?;
        if found.is_none() {
            return Ok(None);
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| ReadError::InvalidUtf8)
    }

    // Consumers only accumulate private state. Discard it if the final
    // metadata or path check fails, even if the byte count matched.
    fn read_checked(
        &self,
        path: &str,
        limit: u64,
        consume: impl FnMut(&[u8]),
    ) -> Result<Option<(File, Stat)>, ReadError> {
        self.read_expected(path, limit, None, consume)
    }

    // A recovery reader may have checked the name already. Reject a
    // replacement before consuming any bytes from the opened descriptor.
    fn read_expected(
        &self,
        path: &str,
        limit: u64,
        previous: Option<&Stat>,
        mut consume: impl FnMut(&[u8]),
    ) -> Result<Option<(File, Stat)>, ReadError> {
        if path.eq_ignore_ascii_case(".git") {
            return Err(ReadError::Blocked);
        }
        let Some(node) = self.lookup(path)? else {
            return Ok(None);
        };
        if node.kind != Entry::File {
            return Err(ReadError::NotFile);
        }
        if let Some(previous) = previous {
            check_unchanged(previous, &node.info)?;
        }

        let expected = u64::try_from(node.info.st_size).map_err(|_| ReadError::TooLarge)?;
        if expected > limit {
            return Err(ReadError::TooLarge);
        }

        // Preflight above rejects special files without opening them. Even if
        // a FIFO replaces the file now, O_NONBLOCK keeps the open from waiting.
        let file = File::from(openat(&node.parent, node.name, READ, Mode::empty())?);
        check_unchanged(&node.info, &fstat(&file)?)?;

        // Never reserve a buffer based on untrusted metadata. Read one extra
        // byte at most to detect a growing file, even on a coarse timestamp FS.
        let mut input = (&file).take(expected + 1);
        let mut buffer = [0; 16 * 1024];
        loop {
            match input.read(&mut buffer) {
                Ok(0) => break,
                Ok(_) if input.limit() == 0 => return Err(ReadError::Changed),
                Ok(count) => consume(&buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(ReadError::Io),
            }
        }
        if input.limit() != 1 {
            return Err(ReadError::Changed);
        }

        // Rewalk from the root too. The file descriptor alone would miss a
        // parent directory being replaced while the original file stays open.
        let current = self.lookup(path)?.ok_or(ReadError::Changed)?;
        check_unchanged(&node.info, &current.info)?;
        check_unchanged(&node.info, &fstat(&file)?)?;
        Ok(Some((file, node.info)))
    }

    fn lookup<'a>(&self, path: &'a str) -> Result<Option<Node<'a>>, ReadError> {
        validate_relative(path)?;
        let mut parts = path.split('/');
        let name = parts.next_back().ok_or(ReadError::InvalidPath)?;
        let mut parent = self.root.try_clone().map_err(|_| ReadError::Io)?;
        for part in parts {
            let Some(dir) = directory(&parent, OsStr::new(part))? else {
                return Ok(None);
            };
            self.check_device(&fstat(&dir)?)?;
            parent = dir;
        }
        let info = match statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(info) => info,
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        self.check_device(&info)?;
        let kind = match FileType::from_raw_mode(info.st_mode) {
            FileType::Directory => Entry::Directory,
            FileType::RegularFile if info.st_nlink != 1 => return Err(ReadError::HardLink),
            FileType::RegularFile => Entry::File,
            FileType::Symlink => return Err(ReadError::Symlink),
            _ => return Err(ReadError::NotFile),
        };
        Ok(Some(Node {
            parent,
            name,
            info,
            kind,
        }))
    }

    fn check_device(&self, info: &Stat) -> Result<(), ReadError> {
        if device(info) == self.device {
            Ok(())
        } else {
            Err(ReadError::DifferentFilesystem)
        }
    }
}

impl Source for Project {
    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
        Project::read(self, path, limit).map_err(|e| e.to_string())
    }

    fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
        Project::identity(self, path).map_err(|e| e.to_string())
    }

    fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
        Project::probe(self, path).map_err(|e| e.to_string())
    }
}

fn directory(parent: impl AsFd, name: &OsStr) -> Result<Option<OwnedFd>, ReadError> {
    match openat(&parent, name, READ | OFlags::DIRECTORY, Mode::empty()) {
        Ok(dir) => Ok(Some(dir)),
        Err(Errno::NOENT) => Ok(None),
        // Linux may report ENOTDIR for O_DIRECTORY with O_NOFOLLOW on a
        // symlink. Look at metadata only to make that diagnostic specific.
        Err(Errno::NOTDIR) => {
            let info = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if FileType::from_raw_mode(info.st_mode) == FileType::Symlink {
                Err(ReadError::Symlink)
            } else {
                Err(ReadError::NotDirectory)
            }
        }
        Err(error) => Err(error.into()),
    }
}

fn validate_relative(path: &str) -> Result<(), ReadError> {
    if path.len() > 4096
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.as_bytes().get(1) == Some(&b':')
    {
        return Err(ReadError::InvalidPath);
    }
    for (index, part) in path.split('/').enumerate() {
        if index >= 128 || matches!(part, "" | "." | "..") {
            return Err(ReadError::InvalidPath);
        }
        if part.eq_ignore_ascii_case(".git") && part != path {
            return Err(ReadError::Blocked);
        }
    }
    Ok(())
}

fn check_unchanged(before: &Stat, after: &Stat) -> Result<(), ReadError> {
    if before.st_dev != after.st_dev
        || before.st_ino != after.st_ino
        || before.st_mode != after.st_mode
        || before.st_nlink != after.st_nlink
        || before.st_size != after.st_size
        || before.st_mtime != after.st_mtime
        || before.st_mtime_nsec != after.st_mtime_nsec
        || before.st_ctime != after.st_ctime
        || before.st_ctime_nsec != after.st_ctime_nsec
    {
        return Err(ReadError::Changed);
    }
    Ok(())
}

// Darwin dev_t is signed, whereas Linux dev_t is already u64.
#[allow(clippy::unnecessary_cast)]
fn device(info: &Stat) -> u64 {
    info.st_dev as u64
}

#[cfg(test)]
#[path = "../tests/support/git.rs"]
mod test_git;
#[cfg(test)]
mod tests;

//! One fresh output for one coordinated job. The controller owns the
//! parent directory and separately controls every worker's write grants.
use super::{DirectOutcome, DirectSession, Phase, Stop};
use crate::{Project, READ, ReadError, check_unchanged, private_directory, validate_relative};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat, fstat, mkdirat, openat, statat};
use rustix::io::Errno;
use rustix::process::geteuid;
use std::fmt;
use std::fs::File;
use std::io::Seek;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputError {
    Session,
    Directory,
    Occupied,
    Missing,
    Read(ReadError),
}

impl fmt::Display for OutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Session => "session cannot prepare or inspect this output",
            Self::Directory => "could not establish the private output directory",
            Self::Occupied => "output location is already occupied",
            Self::Missing => "expected output is missing",
            Self::Read(error) => return error.fmt(f),
        })
    }
}

impl std::error::Error for OutputError {}

pub(super) struct Output {
    parent: File,
    directory: File,
    name: String,
    leaf: String,
    limit: u64,
}

// During launch another worker can legitimately change the timestamps,
// size and link count. Check all metadata across quiet inspection below.
fn same_directory(held: &Stat, named: &Stat) -> bool {
    held.st_dev == named.st_dev
        && held.st_ino == named.st_ino
        && held.st_mode == named.st_mode
        && held.st_uid == named.st_uid
        && named.st_uid == geteuid().as_raw()
        && named.st_mode & 0o777 == 0o700
        && FileType::from_raw_mode(named.st_mode) == FileType::Directory
}

impl Output {
    fn create(parent: &File, subject: &str, limit: u64) -> Result<Self, OutputError> {
        validate_relative(subject).map_err(OutputError::Read)?;
        let invalid = OutputError::Read(ReadError::InvalidPath);
        let (name, leaf) = subject.split_once('/').ok_or(invalid)?;
        if leaf.contains('/') {
            return Err(invalid);
        }
        validate_relative(leaf).map_err(OutputError::Read)?;
        if !private_directory(parent) {
            return Err(OutputError::Directory);
        }
        let parent = parent.try_clone().map_err(|_| OutputError::Directory)?;
        mkdirat(&parent, name, Mode::RWXU).map_err(|error| match error {
            Errno::EXIST => OutputError::Occupied,
            _ => OutputError::Directory,
        })?;
        let directory = openat(&parent, name, READ | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| OutputError::Directory)?;
        let output = Self {
            parent,
            directory: directory.into(),
            name: name.to_owned(),
            leaf: leaf.to_owned(),
            limit,
        };
        output.check_directory()?;
        Ok(output)
    }

    fn check_directory(&self) -> Result<Stat, OutputError> {
        if !private_directory(&self.parent) {
            return Err(OutputError::Directory);
        }
        let parent = fstat(&self.parent).map_err(|_| OutputError::Directory)?;
        let held = fstat(&self.directory).map_err(|_| OutputError::Directory)?;
        let named = statat(&self.parent, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| OutputError::Directory)?;
        if parent.st_dev != held.st_dev || !same_directory(&held, &named) {
            return Err(OutputError::Directory);
        }
        Ok(named)
    }

    pub(super) fn before_launch(&self, first: bool) -> Result<(), OutputError> {
        self.check_directory()?;
        // An earlier worker may already have started writing the file.
        if !first {
            return Ok(());
        }
        match statat(
            &self.directory,
            self.leaf.as_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Err(Errno::NOENT) => Ok(()),
            Ok(_) => Err(OutputError::Occupied),
            Err(_) => Err(OutputError::Directory),
        }
    }
}

impl DirectSession {
    fn check_reservation(&self) -> Result<(), OutputError> {
        self.owner
            .as_ref()
            .ok_or(OutputError::Session)?
            .recheck()
            .map_err(|_| OutputError::Session)
    }

    /// Before the first launch, exclusively create one directory for an
    /// approved `directory/file` subject. A failed creation closes admission.
    /// Use a stable private staging root under exclusive controller control,
    /// outside user projects. Deny other writers, ACL grants and mount changes.
    /// Grant workers only the intended access separately. No directory or file
    /// is removed on failure, release or drop.
    pub fn prepare_output(
        &mut self,
        parent: &File,
        subject: &str,
        limit: u64,
    ) -> Result<(), OutputError> {
        if !self.owned_here()
            || self.phase != Phase::Open
            || !self.workers.is_empty()
            || self.output.is_some()
        {
            return Err(OutputError::Session);
        }
        match self
            .check_reservation()
            .and_then(|()| Output::create(parent, subject, limit))
        {
            Ok(output) => {
                self.output = Some(Box::new(output));
                Ok(())
            }
            Err(error) => {
                let _ = self.finish(Stop::LaunchFailed, Duration::ZERO);
                Err(error)
            }
        }
    }

    /// After clean direct exits and independent confirmation that all writers
    /// are gone, give a trusted reader the exact read-only file measured here.
    /// Wait for readers inside the callback. Keep its observations private
    /// until the file, directory and reservation have been rechecked.
    ///
    /// A stable observation alone cannot establish who wrote the file, that
    /// the check passed, or that a later publication is safe. The controller
    /// must still verify inputs, permissions and cancellation separately.
    pub fn inspect_output<T>(&self, inspect: impl FnOnce(&File) -> T) -> Result<T, OutputError> {
        if self.outcome() != DirectOutcome::ExitedCleanly {
            return Err(OutputError::Session);
        }
        self.check_reservation()?;
        let output = self.output.as_ref().ok_or(OutputError::Session)?;
        let directory = output.check_directory()?;
        let project = Project {
            root: output
                .directory
                .try_clone()
                .map_err(|_| OutputError::Directory)?
                .into(),
            device: crate::device(&directory),
        };
        let (mut file, before) = project
            .open_revision(&output.leaf, output.limit)
            .map_err(OutputError::Read)?
            .ok_or(OutputError::Missing)?;
        file.rewind()
            .map_err(|_| OutputError::Read(ReadError::Io))?;
        let result = inspect(&file);
        let after = project
            .revision(&output.leaf, output.limit)
            .map_err(OutputError::Read)?;
        if after.as_ref() != Some(&before) {
            return Err(OutputError::Read(ReadError::Changed));
        }
        check_unchanged(&directory, &output.check_directory()?).map_err(OutputError::Read)?;
        self.check_reservation()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_worker_can_create_entries_between_the_two_directory_lookups() {
        let root = Fixture::new();
        let parent = File::open(&root.0).unwrap();
        let output = Output::create(&parent, "out/movie", 64).unwrap();
        let held = fstat(&output.directory).unwrap();
        let named = || statat(&parent, "out", AtFlags::SYMLINK_NOFOLLOW).unwrap();
        fs::create_dir(root.0.join("out/work")).unwrap();
        assert!(same_directory(&held, &named()));
        fs::set_permissions(root.0.join("out"), fs::Permissions::from_mode(0o750)).unwrap();
        assert!(!same_directory(&held, &named()));
        assert!(output.before_launch(false).is_err());
    }
}

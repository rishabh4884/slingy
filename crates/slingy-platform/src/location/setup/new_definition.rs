//! A single approved file in an idle checkout. No registry, private state
//! discovery, adoption, alternate destination or automatic cleanup.
use super::{LocalIssue, ProjectLocation, access, index, state};
use crate::{Entry, Project, check_unchanged, directory};
use rustix::fs::{FileType, Mode, OFlags, RenameFlags, Stat, fstat, fsync, openat, renameat_with};
use rustix::io::Errno;
use rustix::process::geteuid;
use slingy_core::inspection::{Source, definitions};
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
mod tests;

const ROOT: &str = ".slingy";
// Two maximum-size decimal bounds, a filename and the declaration text.
const MAX_BYTES: usize = 2 * crate::python_worker::MAX_STDOUT_BYTES + 1024;

use NewDefinitionError as Error;
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewDefinitionError {
    Invalid,
    Local(LocalIssue),
    Scope,
    Git,
    Changed,
    Occupied,
    Storage,
    /// A temporary file may remain. Publication was stopped.
    Staged,
    /// The exclusive move may have succeeded. Preserve both names.
    Uncertain,
}

impl fmt::Display for NewDefinitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "expected one small, valid Slingy definition without includes",
            Self::Local(issue) => return issue.fmt(f),
            Self::Scope => "choose a standalone project outside enclosing Git or Slingy projects",
            Self::Git => "check Git overrides, the index and HEAD before creating .slingy",
            Self::Changed => "the reviewed project changed. Review the draft again",
            Self::Occupied => "cannot confirm that .slingy is absent. Preserve the existing entry",
            Self::Storage => "could not create a private draft in the project",
            Self::Staged => "publication stopped. Preserve any .slingy-draft-* file and check .slingy and Git before continuing",
            Self::Uncertain => "the write may have taken effect. Preserve .slingy and any .slingy-draft-* file and inspect both before continuing",
        })
    }
}

impl std::error::Error for NewDefinitionError {}

// Resolve references in just the proposed bytes. An include can never
// cause a read of another file, even if it exists in this checkout.
struct Document<'a>(&'a str);

impl Source for Document<'_> {
    fn identity(&self, path: &str) -> std::result::Result<Option<(u64, u64)>, String> {
        Ok((path == ROOT).then_some((0, 0)))
    }

    fn probe(&self, path: &str) -> std::result::Result<Option<Entry>, String> {
        Ok((path == ROOT).then_some(Entry::File))
    }

    fn read(&self, path: &str, limit: usize) -> std::result::Result<Option<String>, String> {
        Ok((path == ROOT && self.0.len() <= limit).then(|| self.0.to_owned()))
    }
}

/// Borrow the exact text and pin the reviewed project until one decision.
/// Dropping a proposal writes nothing. It grants no execution authority.
#[must_use]
pub struct NewDefinitionProposal<'a> {
    checkout: &'a ProjectLocation,
    text: &'a str,
    process: u32,
    root: Stat,
    git: Option<File>,
}

impl fmt::Debug for NewDefinitionProposal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NewDefinitionProposal [private]")
    }
}

fn free(project: &Project) -> Result<()> {
    match project.probe(ROOT) {
        Ok(None) => Ok(()),
        _ => Err(Error::Occupied),
    }
}

impl ProjectLocation {
    /// Review a single proposed root on a trusted, idle local checkout.
    /// Inspect markers and permissions only. Git contents require approval.
    /// The controller must bind any source inputs separately.
    pub fn review_new_definition<'a>(&'a self, text: &'a str) -> Result<NewDefinitionProposal<'a>> {
        if text.len() > MAX_BYTES
            || !text
                .bytes()
                .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\n'))
            || definitions::read(&Document(text)).is_err()
        {
            return Err(Error::Invalid);
        }
        state::check_project(self).map_err(Error::Local)?;
        let project = self.project();
        let root = fstat(&project.root).map_err(|_| Error::Changed)?;
        free(project)?;
        let git = match self.setup_git().map_err(|_| Error::Scope)? {
            None => None,
            Some(before) => {
                let fd = directory(&project.root, OsStr::new(".git"))
                    .map_err(|_| Error::Git)?
                    .ok_or(Error::Changed)?;
                check_unchanged(&before, &fstat(&fd).map_err(|_| Error::Git)?)
                    .map_err(|_| Error::Changed)?;
                Some(File::from(fd))
            }
        };
        let proposal = NewDefinitionProposal {
            checkout: self,
            text,
            process: std::process::id(),
            root,
            git,
        };
        proposal.check_scope()?;
        Ok(proposal)
    }
}

impl<'a> NewDefinitionProposal<'a> {
    /// Exact proposed location for the trusted foreground review only.
    /// Never include this path in redirected errors, logs or reports.
    pub fn destination(&self) -> std::path::PathBuf {
        self.checkout.normalized_path().join(ROOT)
    }

    fn check_scope(&self) -> Result<()> {
        if self.process != std::process::id() {
            return Err(Error::Changed);
        }
        state::check_project(self.checkout).map_err(Error::Local)?;
        if index::git_overrides().next().is_some() {
            return Err(Error::Git);
        }
        match (
            &self.git,
            self.checkout.setup_git().map_err(|_| Error::Scope)?,
        ) {
            (None, None) => Ok(()),
            (Some(git), Some(marker)) => {
                let current = fstat(git).map_err(|_| Error::Git)?;
                if current.st_uid != geteuid().as_raw()
                    || current.st_mode & 0o022 != 0
                    || !access::permits(git, false)
                {
                    return Err(Error::Git);
                }
                check_unchanged(&current, &marker).map_err(|_| Error::Changed)
            }
            _ => Err(Error::Changed),
        }
    }

    fn approved_scope(&self) -> Result<()> {
        self.check_scope()?;
        index::check(self.checkout).map_err(|_| Error::Git)?;
        self.check_scope()
    }

    /// Consume a fresh foreground decision to inspect the Git index and
    /// HEAD as described in [crate::setup], stage this exact text and create
    /// .slingy exclusively. The controller must have shown the text and
    /// destination, rechecked its inputs and excluded concurrent writers.
    /// Neither a successful write nor a retained draft registers the project.
    pub fn write_approved(self) -> Result<()> {
        self.stage()?.publish(|project| fsync(&project.root))
    }

    fn stage(self) -> Result<Staged<'a>> {
        let project = self.checkout.project();
        free(project)?;
        self.approved_scope()?;
        // Include directory timestamps until our own first directory edit.
        free(project)?;
        check_unchanged(
            &self.root,
            &fstat(&project.root).map_err(|_| Error::Changed)?,
        )
        .map_err(|_| Error::Changed)?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        for _ in 0..8 {
            let attempt = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!(".slingy-draft-{}-{attempt}", self.process);
            let mut file =
                match openat(&project.root, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
                    Ok(fd) => File::from(fd),
                    Err(Errno::EXIST) => continue,
                    Err(_) => return Err(Error::Storage),
                };
            if metadata(&file)?.st_size != 0 {
                return Err(Error::Staged);
            }
            file.write_all(self.text.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|_| Error::Staged)?;
            fsync(&project.root).map_err(|_| Error::Staged)?;
            let info = metadata(&file)?;
            return Ok(Staged {
                proposal: self,
                name,
                file,
                info,
            });
        }
        Err(Error::Storage)
    }
}

fn metadata(file: &File) -> Result<Stat> {
    let info = fstat(file).map_err(|_| Error::Staged)?;
    if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile
        || info.st_uid != geteuid().as_raw()
        || info.st_mode & 0o7777 != 0o600
        || info.st_nlink != 1
        || !access::permits(file, true)
    {
        return Err(Error::Staged);
    }
    Ok(info)
}

// Never unlink a guessed name, retry a rename or recover a previous draft.
struct Staged<'a> {
    proposal: NewDefinitionProposal<'a>,
    name: String,
    file: File,
    info: Stat,
}

impl Staged<'_> {
    fn confirm(&self, name: &str) -> Result<()> {
        let project = self.proposal.checkout.project();
        let expected = self.proposal.text.as_bytes();
        let mut remaining = Some(expected);
        let (reader, info) = project
            .read_expected(name, expected.len() as u64, Some(&self.info), |chunk| {
                remaining = remaining.and_then(|bytes| bytes.strip_prefix(chunk));
            })
            .map_err(|_| Error::Staged)?
            .ok_or(Error::Staged)?;
        if !matches!(remaining, Some([]))
            || !access::permits(&reader, true)
            || info.st_gid != self.info.st_gid
        {
            return Err(Error::Staged);
        }
        check_unchanged(&info, &metadata(&self.file)?).map_err(|_| Error::Staged)
    }

    fn publish(mut self, sync: impl FnOnce(&Project) -> rustix::io::Result<()>) -> Result<()> {
        let project = self.proposal.checkout.project();
        self.proposal.approved_scope().map_err(|_| Error::Staged)?;
        free(project).map_err(|_| Error::Staged)?;
        self.confirm(&self.name)?;
        renameat_with(
            &project.root,
            self.name.as_str(),
            &project.root,
            ROOT,
            RenameFlags::NOREPLACE,
        )
        .map_err(|e| {
            if e == Errno::EXIST {
                Error::Staged
            } else {
                Error::Uncertain
            }
        })?;
        sync(project).map_err(|_| Error::Uncertain)?;
        self.proposal
            .approved_scope()
            .map_err(|_| Error::Uncertain)?;
        if project.probe(&self.name) != Ok(None) {
            return Err(Error::Uncertain);
        }
        // A rename may change ctime. Keep all other evidence, including
        // the original open file, and compare the published bytes again.
        let moved = metadata(&self.file).map_err(|_| Error::Uncertain)?;
        self.info.st_ctime = moved.st_ctime;
        self.info.st_ctime_nsec = moved.st_ctime_nsec;
        self.confirm(ROOT).map_err(|_| Error::Uncertain)
    }
}

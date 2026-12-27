//! Metadata only. A filename identifies a possible source for one reviewed
//! build. The registered local reader still has to verify the actual bytes.
use super::{
    Error, LocalWheelProposal, ProjectLocation, RootRelationship, WheelProposal, check_library,
    check_unchanged, file_info,
};
use crate::setup::SetupStore;
use rustix::fs::{Dir, Stat, fstat};
use slingy_core::inspection::plan::{Plan, WheelIdentity, WheelKey};
use std::fmt;
use std::path::Path;

const MAX_ENTRIES: usize = 1024;
const MAX_BUILDS: usize = 16;

/// A short-lived review for one generation. Keep the directory and its
/// ancestors pinned, including across the foreground approval prompt.
#[must_use]
pub struct WheelDirectory<'a> {
    checkout: &'a ProjectLocation,
    library: ProjectLocation,
    root: Stat,
    builds: Vec<Build>,
    files: Vec<Source>,
    plan: [u8; 32],
}

struct Build {
    packages: String,
    row: usize,
    wheel: usize,
    identity: WheelIdentity,
    bytes: u64,
}

struct Source {
    name: String,
    info: Stat,
}

impl fmt::Debug for WheelDirectory<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WheelDirectory [private]")
    }
}

#[derive(Debug)]
pub enum WheelDirectoryError {
    Preparation(Error),
    Selection,
    Library,
    Limit,
    Candidates(Vec<(usize, &'static str)>),
    Changed,
}

impl fmt::Display for WheelDirectoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preparation(issue) => issue.fmt(f),
            Self::Selection => write!(
                f,
                "Select 1 to {MAX_BUILDS} locked wheels for one runtime, at most one per distribution"
            ),
            Self::Library => f.write_str(
                "Choose a separate, private local wheel directory without links in its path",
            ),
            Self::Limit => write!(
                f,
                "The wheel directory exceeds {MAX_ENTRIES} entries. Choose a smaller directory"
            ),
            Self::Candidates(issues) => {
                for (number, problem) in issues {
                    write!(f, "Wheel {number} {problem}. ")?;
                }
                f.write_str(
                    "Check the numbered builds with slingy run --preview without --wheel-dir",
                )
            }
            Self::Changed => {
                f.write_str("The wheel directory or a selected file changed. Review again")
            }
        }
    }
}

impl std::error::Error for WheelDirectoryError {}

use WheelDirectoryError as Issue;

impl<'a> WheelDirectory<'a> {
    /// Inspect only an explicitly selected, trusted library. Neither the
    /// checkout nor any lock locator may supply this path. No registration,
    /// account lookup, archive open or recursive search is needed.
    pub fn review(
        checkout: &'a ProjectLocation,
        path: &Path,
        plan: &Plan,
        keys: &[WheelKey<'_>],
        mut remaining: u64,
    ) -> Result<Self, Issue> {
        if !(1..=MAX_BUILDS).contains(&keys.len()) {
            return Err(Issue::Selection);
        }
        let mut builds: Vec<Build> = Vec::with_capacity(keys.len());
        let mut runtime = None;
        for &key in keys {
            let (release, pin) = plan
                .select_wheel(key, remaining)
                .map_err(|e| Issue::Preparation(Error::Choice(e)))?;
            let identity = pin.identity();
            if runtime.is_some_and(|other| other != &release.runtime)
                || builds
                    .iter()
                    .any(|b| b.identity.same_distribution(&identity))
            {
                return Err(Issue::Selection);
            }
            runtime = Some(&release.runtime);
            let bytes = pin.bytes.ok_or(Issue::Changed)?;
            remaining -= bytes;
            builds.push(Build {
                packages: key.packages.to_owned(),
                row: key.row,
                wheel: key.wheel,
                identity,
                bytes,
            });
        }
        let plan = plan.generation_evidence().ok_or(Issue::Changed)?;
        let library = ProjectLocation::open(path).map_err(|_| Issue::Library)?;
        let root = root_info(&library).map_err(|_| Issue::Library)?;
        check_library(&library, checkout).map_err(Issue::Preparation)?;
        let files = scan(&library, &builds)?;
        check_library(&library, checkout).map_err(|_| Issue::Changed)?;
        check_root(&library, &root).map_err(|_| Issue::Changed)?;
        Ok(Self {
            checkout,
            library,
            root,
            builds,
            files,
            plan,
        })
    }

    pub fn required_bytes(&self) -> u64 {
        self.builds.iter().map(|b| b.bytes).sum()
    }

    /// Private names in the order of the reviewed keys. Disclose these only
    /// on the foreground terminal, together with the selected library.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.files.iter().map(|file| file.name.as_str())
    }

    /// Recheck the whole set before use, including ambiguity on a filesystem
    /// whose timestamps might not distinguish two directory edits.
    pub fn recheck(&self, store: &SetupStore<'_>) -> Result<(), Issue> {
        check_root(&self.library, &self.root).map_err(|_| Issue::Changed)?;
        if self
            .library
            .relationship(store.home)
            .map_err(|_| Issue::Changed)?
            != RootRelationship::Separate
        {
            return Err(Issue::Library);
        }
        check_library(&self.library, self.checkout).map_err(|_| Issue::Changed)?;
        let current = scan(&self.library, &self.builds).map_err(|_| Issue::Changed)?;
        for (before, after) in self.files.iter().zip(current) {
            if before.name != after.name
                || before.info.st_gid != after.info.st_gid
                || check_unchanged(&before.info, &after.info).is_err()
            {
                return Err(Issue::Changed);
            }
        }
        check_root(&self.library, &self.root).map_err(|_| Issue::Changed)
    }

    /// Bind a fresh registration and plan to the original observation at
    /// this zero-based position. Retention still requires separate approval.
    pub fn bind<'p>(
        &self,
        index: usize,
        proposal: WheelProposal<'p>,
    ) -> Result<LocalWheelProposal<'p, '_>, Issue> {
        let file = self.files.get(index).ok_or(Issue::Changed)?;
        // The plan binds all pins. Two of them may share a filename and
        // size, so the exact selected position must agree independently.
        let build = &self.builds[index];
        if proposal.key.packages != build.packages
            || proposal.key.row != build.row
            || proposal.key.wheel != build.wheel
            || self.checkout.relationship(proposal.task.checkout) != Ok(RootRelationship::Same)
            || proposal.plan().generation_evidence() != Some(self.plan)
        {
            return Err(Issue::Changed);
        }
        check_root(&self.library, &self.root).map_err(|_| Issue::Changed)?;
        let mut local = proposal
            .review_local_file(&self.library, &file.name)
            .map_err(Issue::Preparation)?;
        local.matches(&file.info).map_err(|_| Issue::Changed)?;
        local.directory = Some(&self.root);
        Ok(local)
    }
}

fn root_info(library: &ProjectLocation) -> Result<Stat, Error> {
    let now = fstat(&library.project().root).map_err(|_| Error::Changed)?;
    // Darwin SF_DATALESS. Even a marker lookup could trigger a fetch.
    #[cfg(target_os = "macos")]
    if now.st_flags & 0x4000_0000 != 0 {
        return Err(Error::Source);
    }
    Ok(now)
}

pub(super) fn check_root(library: &ProjectLocation, before: &Stat) -> Result<(), Error> {
    let now = root_info(library)?;
    if before.st_uid != now.st_uid || before.st_gid != now.st_gid {
        return Err(Error::Changed);
    }
    check_unchanged(before, &now).map_err(|_| Error::Changed)
}

fn scan(library: &ProjectLocation, builds: &[Build]) -> Result<Vec<Source>, Issue> {
    // Count every direct entry, including hidden, unrelated and non-UTF-8
    // names. Never stop at the first hit or use size to resolve a conflict.
    let mut matches = vec![Vec::new(); builds.len()];
    let mut remaining = MAX_ENTRIES;
    for entry in Dir::read_from(&library.project().root).map_err(|_| Issue::Library)? {
        let entry = entry.map_err(|_| Issue::Library)?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        remaining = remaining.checked_sub(1).ok_or(Issue::Limit)?;
        if let Ok(name) = name.to_str()
            && let Some(i) = builds
                .iter()
                .position(|b| b.identity.matches_filename(name))
        {
            matches[i].push(name.to_owned());
        }
    }
    let mut files = Vec::new();
    let mut issues = Vec::new();
    for (i, names) in matches.into_iter().enumerate() {
        let problem = match names.as_slice() {
            [] => "is missing from the directory",
            [name] => match file_info(library, name) {
                Err(_) => {
                    "needs an owned, readable regular file without links or shared write access"
                }
                Ok(info) if u64::try_from(info.st_size).ok() != Some(builds[i].bytes) => {
                    "has a different size from the lock"
                }
                Ok(info) => {
                    files.push(Source {
                        name: name.clone(),
                        info,
                    });
                    continue;
                }
            },
            _ => "has multiple matching filenames",
        };
        issues.push((i + 1, problem));
    }
    if issues.is_empty() {
        Ok(files)
    } else {
        Err(Issue::Candidates(issues))
    }
}

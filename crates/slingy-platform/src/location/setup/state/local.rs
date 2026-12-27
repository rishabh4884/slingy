//! Select local storage independently of the checkout. Registration, recovery
//! and history check the OS account record. A storage preview never does.
use super::super::{AdoptionReview, Draft, Issue, Registration, SetupStore, access, index};
use super::{
    FirstSetup, Observation, ProjectLocation, RootRelationship, Source, Status, destination,
};
use nix::unistd::{Uid, User};
use rustix::fs::fstat;
use rustix::process::{getegid, geteuid, getgid, getuid};
use std::fmt;
use std::path::{Component, Path, PathBuf};

mod existing;
mod history;
mod recovery;
#[cfg(test)]
mod tests;
pub use existing::{LocalAdoption, adopt_local};
pub use history::{HistoryIssue, LocalMain, local_history};
pub use recovery::{LocalRecovery, RecoveryStep, ResumeOutcome, resume_local};

/// Exact local locations for the foreground terminal only. Never put these
/// in a portable report, a diagnostic, a debug log or a project file.
pub struct LocalReview<'a> {
    pub checkout: &'a Path,
    pub state: &'a Path,
    /// Existing parent of the first directory to create, if installing.
    pub create_below: Option<&'a Path>,
    pub draft: &'a Draft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalIssue {
    Account,
    Base,
    /// Fixed descriptions only. Even a redirected error stream must never
    /// receive a path from the account record or the checkout.
    Permissions {
        folder: &'static str,
        parent: bool,
        reason: &'static str,
    },
    Incomplete,
    Storage(Status),
    Setup(Issue),
}

impl From<Issue> for LocalIssue {
    fn from(value: Issue) -> Self {
        Self::Setup(value)
    }
}

impl fmt::Display for LocalIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Account => f.write_str("the current account or home could not be verified. Use your own home directory without elevated privileges"),
            Self::Base => f.write_str("setup requires an existing state base inside the account home"),
            Self::Permissions { folder, parent, reason } => {
                if *parent {
                    f.write_str("a parent of ")?;
                }
                write!(f, "the {folder} {reason}")
            }
            Self::Incomplete => f.write_str("private storage is incomplete. Preserve it and check for an interrupted setup"),
            Self::Storage(Status::Overlap) => f.write_str("the project and private state must be separate"),
            Self::Storage(Status::DifferentVolume) => f.write_str("the project and private state must be on the same volume"),
            Self::Storage(_) => f.write_str("private storage is unavailable. Check the state folder in slingy init --preview"),
            Self::Setup(issue) => issue.fmt(f),
        }
    }
}

impl std::error::Error for LocalIssue {}

#[derive(PartialEq, Eq)]
struct Settings {
    account: PathBuf,
    home: PathBuf,
    xdg: Option<PathBuf>,
    uid: u32,
    gid: u32,
}

impl Settings {
    fn current() -> Result<Self, LocalIssue> {
        let uid = getuid();
        if uid.is_root() || uid != geteuid() || getgid() != getegid() {
            return Err(LocalIssue::Account);
        }
        let id = Uid::from_raw(uid.as_raw());
        let account = User::from_uid(id)
            .ok()
            .flatten()
            .filter(|u| u.uid == id)
            .ok_or(LocalIssue::Account)?
            .dir;
        let home = std::env::var_os("HOME").ok_or(LocalIssue::Account)?;
        let xdg = if cfg!(target_os = "linux") {
            std::env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        } else {
            None
        };
        Ok(Self {
            account,
            home: home.into(),
            xdg,
            uid: uid.as_raw(),
            gid: getgid().as_raw(),
        })
    }

    fn base(&self) -> Result<ProjectLocation, LocalIssue> {
        if self.home != self.account || !self.account.is_absolute() {
            return Err(LocalIssue::Account);
        }
        let path = self.xdg.as_ref().unwrap_or(&self.account);
        if !path.starts_with(&self.account) || path.components().any(|p| p == Component::ParentDir)
        {
            return Err(LocalIssue::Base);
        }
        let home = ProjectLocation::open(&self.account).map_err(|_| LocalIssue::Account)?;
        protected(&home, Folder::Home)?;
        if self.xdg.is_none() {
            return Ok(home);
        }
        let base = ProjectLocation::open(path).map_err(|_| LocalIssue::Base)?;
        if !matches!(
            home.relationship(&base),
            Ok(RootRelationship::Same | RootRelationship::Ancestor)
        ) {
            return Err(LocalIssue::Base);
        }
        protected(&base, Folder::Base)?;
        Ok(base)
    }
}

#[derive(Clone, Copy)]
enum Folder {
    Home,
    Base,
    Project,
    State,
    Registry,
    Staging,
    WheelLibrary,
    CandidateParent,
}

impl Folder {
    fn issue(self, parent: bool, reason: &'static str) -> LocalIssue {
        let folder = match self {
            Self::Home => "account home",
            Self::Base => "state base folder",
            Self::Project => "project folder",
            Self::State => "private state folder",
            Self::Registry => "registry folder",
            Self::Staging => "private staging folder",
            Self::WheelLibrary => "wheel library",
            Self::CandidateParent => "candidate parent directory",
        };
        LocalIssue::Permissions {
            folder,
            parent,
            reason,
        }
    }
}

// Only an input library can be read-only. A sticky system directory
// can hold a protected child but can never itself be the selected root.
fn protected(location: &ProjectLocation, folder: Folder) -> Result<(), LocalIssue> {
    const METADATA: &str = "has unreadable permissions";
    const SHARED: &str = "allows group or other users to write";
    const ACL: &str = "has an unsupported or unreadable access control list";
    let private = matches!(
        folder,
        Folder::State
            | Folder::Registry
            | Folder::Staging
            | Folder::WheelLibrary
            | Folder::CandidateParent
    );
    let uid = geteuid().as_raw();
    location.recheck().map_err(|_| Issue::Changed)?;
    for parent in &location.parents {
        let stat = fstat(&parent.root).map_err(|_| folder.issue(true, METADATA))?;
        let sticky = stat.st_uid == 0 && stat.st_mode & 0o1000 != 0;
        if stat.st_uid != 0 && stat.st_uid != uid {
            return Err(folder.issue(true, "belongs to another account"));
        }
        if stat.st_mode & 0o022 != 0 && !sticky {
            return Err(folder.issue(true, SHARED));
        }
        if !access::permits(&parent.root, false) {
            return Err(folder.issue(true, ACL));
        }
    }
    let fd = &location.project().root;
    let stat = fstat(fd).map_err(|_| folder.issue(false, METADATA))?;
    if stat.st_uid != uid {
        return Err(folder.issue(false, "belongs to another account"));
    }
    if stat.st_mode & 0o022 != 0 {
        return Err(folder.issue(false, SHARED));
    }
    let writable = !matches!(folder, Folder::WheelLibrary);
    if !writable && !matches!(stat.st_mode & 0o7777, 0o500 | 0o700) {
        return Err(folder.issue(false, "requires owner-only permissions (0500 or 0700)"));
    }
    if writable && stat.st_mode & 0o700 != 0o700 {
        return Err(folder.issue(false, "requires owner read, write and search access"));
    }
    if writable && private && stat.st_mode & 0o7777 != 0o700 {
        return Err(folder.issue(false, "requires owner-only permissions (0700)"));
    }
    if !access::permits(fd, private) {
        return Err(folder.issue(false, ACL));
    }
    if !access::local_volume(fd, writable) {
        if !writable {
            return Err(folder.issue(false, "requires a supported local filesystem"));
        }
        return Err(folder.issue(false, "requires a supported writable local filesystem"));
    }
    Ok(())
}

// A definition-only write needs the same checkout protection without
// resolving the account home or looking up any private state.
pub(in crate::location::setup) fn check_project(
    checkout: &ProjectLocation,
) -> Result<(), LocalIssue> {
    let uid = getuid();
    if uid.is_root() || uid != geteuid() || getgid() != getegid() {
        return Err(LocalIssue::Account);
    }
    protected(checkout, Folder::Project)
}

pub(in crate::location::setup) fn check_wheel_library(
    library: &ProjectLocation,
) -> Result<(), LocalIssue> {
    protected(library, Folder::WheelLibrary)
}

pub(in crate::location::setup) fn check_candidate_parent(
    parent: &ProjectLocation,
) -> Result<(), LocalIssue> {
    protected(parent, Folder::CandidateParent)
}

pub(in crate::location::setup) fn check_preparation(
    checkout: &ProjectLocation,
    home: &ProjectLocation,
    registry: &ProjectLocation,
    staging: Option<&ProjectLocation>,
) -> Result<(), LocalIssue> {
    if index::git_overrides().next().is_some() {
        return Err(Issue::Git.into());
    }
    protected(checkout, Folder::Project)?;
    protected(home, Folder::State)?;
    protected(registry, Folder::Registry)?;
    if let Some(staging) = staging {
        protected(staging, Folder::Staging)?;
    }
    Ok(())
}

// Setup, recovery and history must use the same account, directory handles
// and safety checks through every decision. None of this opens SQLite.
struct Selection<'a> {
    checkout: &'a ProjectLocation,
    account: Settings,
    anchor: ProjectLocation,
    observed: Observation,
    state: PathBuf,
    source: Source,
    process: u32,
}

impl<'a> Selection<'a> {
    fn new(checkout: &'a ProjectLocation, account: Settings) -> Result<Self, LocalIssue> {
        let anchor = account.base()?;
        let target = destination(
            cfg!(target_os = "macos"),
            Some(account.home.clone()),
            account.xdg.clone(),
        );
        let observed = target.observe(checkout).map_err(|s| match s {
            Status::Incomplete => LocalIssue::Incomplete,
            _ => LocalIssue::Storage(s),
        })?;
        let selection = Self {
            checkout,
            account,
            anchor,
            observed,
            state: target.path.ok_or(LocalIssue::Base)?,
            source: target.source,
            process: std::process::id(),
        };
        selection.validate()?;
        Ok(selection)
    }

    fn recheck(&self, account: Settings) -> Result<(), LocalIssue> {
        if self.process != std::process::id() || self.account != account {
            return Err(Issue::Changed.into());
        }
        self.validate()
    }

    fn validate(&self) -> Result<(), LocalIssue> {
        if index::git_overrides().next().is_some() {
            return Err(Issue::Git.into());
        }
        let anchor = if self.account.xdg.is_some() {
            Folder::Base
        } else {
            Folder::Home
        };
        protected(&self.anchor, anchor)?;
        protected(self.checkout, Folder::Project)?;
        if let Some(registry) = &self.observed.registry {
            protected(&self.observed.base, Folder::State)?;
            protected(registry, Folder::Registry)?;
        } else {
            protected(&self.observed.base, Folder::Base)?;
        }
        self.observed
            .recheck(self.checkout)
            .map_err(LocalIssue::Storage)
    }
}

/// Propose initial registration of a new root definition. The caller must
/// present the local paths, exact draft and effects to a trusted developer
/// on an idle local checkout. Returning false never opens a database.
/// Returning true permits the Git check and the disclosed setup writes.
pub fn register_local(
    review: &AdoptionReview<'_>,
    confirm: impl FnOnce(&LocalReview<'_>) -> bool,
) -> Result<Option<Registration>, LocalIssue> {
    register(review, Settings::current, confirm)
}

fn register(
    review: &AdoptionReview<'_>,
    settings: impl Fn() -> Result<Settings, LocalIssue>,
    confirm: impl FnOnce(&LocalReview<'_>) -> bool,
) -> Result<Option<Registration>, LocalIssue> {
    let checkout = review.location;
    let selection = Selection::new(checkout, settings()?)?;
    let existing = selection.observed.registry.is_some();
    let observed = &selection.observed;
    let anchor = &selection.anchor;
    let root = checkout.normalized_path();
    let parent = observed.base.normalized_path();
    let approve = |draft: &Draft| -> Result<bool, LocalIssue> {
        if !confirm(&LocalReview {
            checkout: &root,
            state: &selection.state,
            draft,
            create_below: (!existing).then_some(parent.as_path()),
        }) {
            return Ok(false);
        }
        selection.recheck(settings()?)?;
        Ok(true)
    };
    let result = if existing {
        let store = SetupStore::open(&observed.base)?;
        let proposal = store.propose(review)?;
        if proposal.creates_registry() {
            return Err(LocalIssue::Incomplete);
        }
        if !approve(proposal.draft())? {
            return Ok(None);
        }
        proposal.approve_installation()
    } else {
        let proposal = match selection.source {
            #[cfg(target_os = "linux")]
            Source::XdgStateHome => FirstSetup::in_xdg_state_home(anchor, review)?,
            _ => FirstSetup::in_home(anchor, review)?,
        };
        if !approve(proposal.draft())? {
            return Ok(None);
        }
        proposal.approve_installation()
    };
    result.map(Some).map_err(LocalIssue::Setup)
}

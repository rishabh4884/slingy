//! Select local storage independently of the checkout. Only the interactive
//! controller asks the OS for an account record. Passive commands never do.
use super::super::{AdoptionReview, Draft, Issue, Registration, SetupStore, access, index};
use super::{FirstSetup, ProjectLocation, RootRelationship, Status, destination};
use nix::unistd::{Uid, User};
use rustix::fs::fstat;
use rustix::process::{getegid, geteuid, getgid, getuid};
use std::fmt;
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
mod tests;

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
    Permissions,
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
            Self::Permissions => f.write_str("the selected folders failed a safety check. Check ownership, parent permissions, access lists and local filesystem support"),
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
        protected(&home, false)?;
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
        protected(&base, false)?;
        Ok(base)
    }
}

// Roots are writable by the signed-in owner. A sticky system directory
// can hold a protected child but can never itself be the selected root.
fn protected(location: &ProjectLocation, private: bool) -> Result<(), LocalIssue> {
    let uid = geteuid().as_raw();
    location.recheck().map_err(|_| Issue::Changed)?;
    for parent in &location.parents {
        let stat = fstat(&parent.root).map_err(|_| LocalIssue::Permissions)?;
        let sticky = stat.st_uid == 0 && stat.st_mode & 0o1000 != 0;
        if (stat.st_uid != 0 && stat.st_uid != uid)
            || (stat.st_mode & 0o022 != 0 && !sticky)
            || !access::permits(&parent.root, false)
        {
            return Err(LocalIssue::Permissions);
        }
    }
    let fd = &location.project().root;
    let stat = fstat(fd).map_err(|_| LocalIssue::Permissions)?;
    if stat.st_uid != uid
        || stat.st_mode & 0o722 != 0o700
        || (private && stat.st_mode & 0o7777 != 0o700)
        || !access::permits(fd, private)
        || !access::local_volume(fd)
    {
        return Err(LocalIssue::Permissions);
    }
    Ok(())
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
    let initial = settings()?;
    let anchor = initial.base()?;
    let checkout = review.location;
    let target = destination(
        cfg!(target_os = "macos"),
        Some(initial.home.clone()),
        initial.xdg.clone(),
    );
    let state = target.path.as_deref().ok_or(LocalIssue::Base)?;
    let observed = target.observe(checkout).map_err(|s| match s {
        Status::Incomplete => LocalIssue::Incomplete,
        _ => LocalIssue::Storage(s),
    })?;
    let existing = observed.registry.is_some();
    let validate = || {
        if index::git_overrides().next().is_some() {
            return Err(LocalIssue::Setup(Issue::Git));
        }
        protected(checkout, false)?;
        protected(&anchor, false)?;
        protected(&observed.base, existing)?;
        if let Some(registry) = &observed.registry {
            protected(registry, true)?;
        }
        observed.recheck(checkout).map_err(LocalIssue::Storage)
    };
    validate()?;
    let root = checkout.normalized_path();
    let parent = observed.base.normalized_path();
    let approve = |draft: &Draft| {
        if !confirm(&LocalReview {
            checkout: &root,
            state,
            draft,
            create_below: (!existing).then_some(parent.as_path()),
        }) {
            return Ok(false);
        }
        if initial != settings()? {
            return Err(LocalIssue::Setup(Issue::Changed));
        }
        validate()?;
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
        let proposal = match target.source {
            #[cfg(target_os = "linux")]
            super::Source::XdgStateHome => FirstSetup::in_xdg_state_home(&anchor, review)?,
            _ => FirstSetup::in_home(&anchor, review)?,
        };
        if !approve(proposal.draft())? {
            return Ok(None);
        }
        proposal.approve_installation()
    };
    result.map(Some).map_err(LocalIssue::Setup)
}

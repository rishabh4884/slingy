//! Passive discovery of an installation's state folder. Host preferences
//! name a candidate only. Discovery never opens a database or searches for
//! alternatives. Local operations independently verify the selection.
use super::super::MAX_COMPONENTS;
use super::{ProjectLocation, RootRelationship, registry};
use crate::{Project, ReadError, device, directory, selected_path};
use rustix::fs::{AtFlags, fstat, statat};
use rustix::io::Errno;
use rustix::process::{geteuid, getuid};
use slingy_core::inspection::adoption::{
    StoragePreview, StorageSource as Source, StorageStatus as Status,
};
use std::path::{Component, Path, PathBuf};

mod first_use;
mod local;
#[cfg(test)]
mod tests;
pub use first_use::FirstSetup;
pub use local::{
    HistoryIssue, LocalAdoption, LocalIssue, LocalMain, LocalRecovery, LocalReview, RecoveryStep,
    ResumeOutcome, adopt_local, local_history, register_local, resume_local,
};
pub(super) use local::{
    check_candidate_parent, check_preparation, check_project, check_wheel_library,
};

/// Report the convention and folder status only. This does not approve
/// storage or verify that the environment came from a trusted launcher.
pub fn preview_storage(checkout: &ProjectLocation) -> StoragePreview {
    let macos = cfg!(target_os = "macos");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = if macos {
        None
    } else {
        std::env::var_os("XDG_STATE_HOME").map(PathBuf::from)
    };
    destination(macos, home, xdg).preview(checkout)
}

struct Destination {
    source: Source,
    path: Option<PathBuf>,
    // Setup can create fixed children only under an existing home or XDG base.
    required_depth: usize,
}

fn destination(macos: bool, home: Option<PathBuf>, xdg: Option<PathBuf>) -> Destination {
    if !macos && let Some(base) = xdg.filter(|p| p.is_absolute()) {
        let base = selected_path(&base);
        return Destination {
            source: Source::XdgStateHome,
            path: Some(base.join("slingy")),
            required_depth: base.components().skip(1).count(),
        };
    }
    let (source, suffix) = if macos {
        (
            Source::MacosApplicationSupport,
            "Library/Application Support/Slingy/state",
        )
    } else {
        (Source::LinuxHome, ".local/state/slingy")
    };
    let base = home
        .filter(|p| p.is_absolute())
        .map(|p| selected_path(&p).into_owned());
    Destination {
        source,
        required_depth: base.as_ref().map_or(0, |p| p.components().skip(1).count()),
        path: base.map(|p| p.join(suffix)),
    }
}

struct Observation {
    // Nearest existing directory and the names missing below it.
    base: ProjectLocation,
    missing: PathBuf,
    registry: Option<ProjectLocation>,
}

fn problem(error: ReadError) -> Status {
    match error {
        ReadError::Symlink
        | ReadError::NotDirectory
        | ReadError::Blocked
        | ReadError::InvalidPath => Status::Unsafe,
        ReadError::DifferentFilesystem => Status::DifferentVolume,
        ReadError::Changed => Status::Changed,
        _ => Status::Unavailable,
    }
}

impl Destination {
    fn preview(&self, checkout: &ProjectLocation) -> StoragePreview {
        let status = match self.observe(checkout) {
            Ok(seen) if seen.registry.is_some() => Status::Existing,
            Ok(_) => Status::NeedsCreation,
            Err(reason) => reason,
        };
        StoragePreview {
            source: self.source,
            status,
        }
    }

    fn observe(&self, checkout: &ProjectLocation) -> Result<Observation, Status> {
        let path = self.path.as_ref().ok_or(Status::Unavailable)?;
        if geteuid() != getuid()
            || path.components().skip(1).any(|part| {
                !matches!(part, Component::Normal(_))
                    || part
                        .as_os_str()
                        .as_encoded_bytes()
                        .eq_ignore_ascii_case(b".git")
            })
        {
            return Err(Status::Unsafe);
        }
        // Leave room for the registry or a single opaque staging child.
        if path.components().skip(1).count() >= MAX_COMPONENTS
            || path.components().any(|part| part.as_os_str().len() > 255)
            || registry::checked_database_path(&path.join("registry")).is_err()
        {
            return Err(Status::PathLimit);
        }
        checkout.recheck().map_err(problem)?;
        let mut current = Project::open(Path::new("/")).map_err(problem)?;
        let mut parents = Vec::new();
        let mut prefix = PathBuf::from("/");
        // Stop at the first absent name. Never infer absence from a denied
        // lookup or descend into a checkout to inspect its proposed storage.
        for part in path.components().skip(1) {
            let name = part.as_os_str();
            let Some(root) = directory(&current.root, name).map_err(problem)? else {
                break;
            };
            let next = Project {
                device: device(&fstat(&root).map_err(|_| Status::Unavailable)?),
                root,
            };
            if next.same_directory(checkout.project()).map_err(problem)? {
                return Err(Status::Overlap);
            }
            parents.push(current);
            current = next;
            prefix.push(name);
        }
        if parents.is_empty() || parents.len() < self.required_depth {
            return Err(Status::Unavailable);
        }
        let missing = path
            .strip_prefix(&prefix)
            .map_err(|_| Status::Unsafe)?
            .to_owned();
        let base = ProjectLocation {
            path: prefix,
            parents,
            selected: current,
        };
        let mut seen = Observation {
            base,
            missing,
            registry: None,
        };
        if seen.missing.as_os_str().is_empty() {
            seen.check_base(checkout)?;
            let path = seen.base.normalized_path().join("registry");
            let registry = ProjectLocation::open(&path).map_err(|error| match error {
                ReadError::MissingRoot => Status::Incomplete,
                _ => problem(error),
            })?;
            seen.registry = Some(registry);
        }
        seen.recheck(checkout)?;
        Ok(seen)
    }
}

impl Observation {
    fn check_base(&self, checkout: &ProjectLocation) -> Result<(), Status> {
        let complete = self.missing.as_os_str().is_empty();
        match self.base.relationship(checkout).map_err(problem)? {
            RootRelationship::Separate => {}
            // HOME can contain both a project and the future state folder.
            RootRelationship::Ancestor if !complete => {}
            _ => return Err(Status::Overlap),
        }
        if self.base.project().device != checkout.project().device {
            return Err(Status::DifferentVolume);
        }
        if !self.base.outside_project_markers() {
            return Err(Status::Unsafe);
        }
        let uid = geteuid().as_raw();
        for parent in &self.base.parents {
            let stat = fstat(&parent.root).map_err(|_| Status::Unavailable)?;
            // A system-owned sticky ancestor such as /tmp can contain a
            // protected user directory. Never use it as the writable base.
            if (stat.st_uid != 0 && stat.st_uid != uid)
                || (stat.st_mode & 0o022 != 0 && !(stat.st_uid == 0 && stat.st_mode & 0o1000 != 0))
            {
                return Err(Status::Unsafe);
            }
        }
        let stat = fstat(&self.base.project().root).map_err(|_| Status::Unavailable)?;
        if stat.st_uid != uid
            || stat.st_mode & 0o022 != 0
            || stat.st_mode & 0o300 != 0o300
            || (complete && stat.st_mode & 0o7777 != 0o700)
        {
            return Err(Status::Unsafe);
        }
        Ok(())
    }

    fn recheck(&self, checkout: &ProjectLocation) -> Result<(), Status> {
        self.check_base(checkout)?;
        if let Some(name) = self.missing.iter().next() {
            match statat(&self.base.project().root, name, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => return Ok(()),
                _ => return Err(Status::Changed),
            }
        }
        let child = self.registry.as_ref().ok_or(Status::Incomplete)?;
        child.recheck().map_err(|_| Status::Changed)?;
        let stat = fstat(&child.project().root).map_err(|_| Status::Unavailable)?;
        if child.project().device != self.base.project().device {
            return Err(Status::DifferentVolume);
        }
        if stat.st_uid != geteuid().as_raw()
            || stat.st_mode & 0o7777 != 0o700
            || !child.outside_project_markers()
        {
            return Err(Status::Unsafe);
        }
        Ok(())
    }
}

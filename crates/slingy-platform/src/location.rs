//! Hold a local selection across a review. Reading through a pinned project
//! alone would keep working even after a replacement at the selected path.
use super::{Project, ReadError, device, directory, selected_path};
use rustix::fs::fstat;
use std::fmt;
use std::path::{Component, Path, PathBuf};

pub mod registry;
mod scope;
pub mod setup;
pub use scope::AdoptionReview;
pub use scope::recovery;

const MAX_COMPONENTS: usize = 64;

/// Observed relationship of two live selections, from the first to the second.
/// Separate paths can still share data through mounts or filesystem aliases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootRelationship {
    Same,
    Ancestor,
    Descendant,
    Separate,
}

/// A short-lived guard for a possible project root. The caller's path and
/// every parent stay private. Directory IDs are meaningful only while pinned.
/// The guard expires with this operation and confers no authority to write.
pub struct ProjectLocation {
    path: PathBuf,
    parents: Vec<Project>,
    selected: Project,
}

impl fmt::Debug for ProjectLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProjectLocation [private]")
    }
}

impl Project {
    fn same_directory(&self, other: &Self) -> Result<bool, ReadError> {
        Ok(self.device == other.device && fstat(&self.root)?.st_ino == fstat(&other.root)?.st_ino)
    }
}

impl ProjectLocation {
    /// Resolve an explicit selection without following links, including
    /// components followed by `..`. Limit the number of open ancestors and
    /// refuse the filesystem root and paths through Git metadata.
    pub fn open(path: &Path) -> Result<Self, ReadError> {
        if path.as_os_str().is_empty() {
            return Err(ReadError::InvalidPath);
        }
        if path.is_absolute() {
            return Self::walk(selected_path(path).into_owned());
        }
        let here = std::env::current_dir().map_err(|_| ReadError::Io)?;
        let location = Self::walk(here.join(path))?;
        // The working directory or one of its parents may have moved
        // between obtaining the absolute path and walking it.
        if !location.selected.same_directory(&Project::open(path)?)? {
            return Err(ReadError::Changed);
        }
        Ok(location)
    }

    fn walk(path: PathBuf) -> Result<Self, ReadError> {
        let mut selected = Project::open(Path::new("/"))?;
        let mut parents = Vec::new();
        for (depth, part) in path.components().skip(1).enumerate() {
            if depth >= MAX_COMPONENTS {
                return Err(ReadError::InvalidPath);
            }
            let name = part.as_os_str();
            if name.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                return Err(ReadError::Blocked);
            }
            let root = directory(&selected.root, name)?.ok_or(ReadError::MissingRoot)?;
            let next = Project {
                device: device(&fstat(&root)?),
                root,
            };
            if part == Component::ParentDir {
                // Resolve through the opened child. A lexical pop could
                // erase an invalid component or hide a concurrent move.
                let parent = parents.pop().unwrap_or(selected);
                if !next.same_directory(&parent)? {
                    return Err(ReadError::Changed);
                }
            } else {
                parents.push(selected);
            }
            selected = next;
        }
        if parents.is_empty() {
            return Err(ReadError::Blocked);
        }
        Ok(Self {
            path,
            parents,
            selected,
        })
    }

    // ProjectLocation has already walked each component without following links,
    // including the ones cancelled by '..'. Only collapse after that check.
    fn normalized_path(&self) -> PathBuf {
        let mut path = PathBuf::new();
        for part in self.path.components() {
            if part == Component::ParentDir {
                path.pop();
            } else {
                path.push(part.as_os_str());
            }
        }
        path
    }

    /// Read the pinned project even if a later recheck detects a move.
    pub fn project(&self) -> &Project {
        &self.selected
    }

    /// Confirm that the same absolute selection still reaches the same
    /// directories. Ordinary edits leave this check intact. Revalidate the
    /// reviewed files separately. This check cannot prevent a later move.
    pub fn recheck(&self) -> Result<(), ReadError> {
        let current = Self::walk(self.path.clone())?;
        if !self.selected.same_directory(&current.selected)?
            || self.parents.len() != current.parents.len()
        {
            return Err(ReadError::Changed);
        }
        for (before, after) in self.parents.iter().zip(&current.parents) {
            if !before.same_directory(after)? {
                return Err(ReadError::Changed);
            }
        }
        Ok(())
    }

    /// Recheck both locations before comparing them. Use both containment
    /// directions when reviewing where a separate workspace would live.
    pub fn relationship(&self, other: &Self) -> Result<RootRelationship, ReadError> {
        self.recheck()?;
        other.recheck()?;
        if self.selected.same_directory(&other.selected)? {
            return Ok(RootRelationship::Same);
        }
        for parent in &other.parents {
            if self.selected.same_directory(parent)? {
                return Ok(RootRelationship::Ancestor);
            }
        }
        for parent in &self.parents {
            if other.selected.same_directory(parent)? {
                return Ok(RootRelationship::Descendant);
            }
        }
        Ok(RootRelationship::Separate)
    }
}

//! Compare two present-day trees. A binding identifies an editable root,
//! and says nothing about the files it contained when it was created.
use super::tree::{self, Content, Node};
use super::{CaptureEntry, CaptureLimits, ProjectLocation, Result, SetupStore, running, workspace};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::AtomicBool;

/// Counts of relative paths. A file/directory transition counts once at
/// that path. Its descendants are individually added or removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DiffCounts {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub type_changed: usize,
}

/// Changes from current Main to the current workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceChange {
    /// Present only in the workspace.
    Added(CaptureEntry),
    /// Present only in Main.
    Removed(CaptureEntry),
    /// Each flag indicates a difference, including owner execute permission.
    Modified { content: bool, executable: bool },
    TypeChanged {
        main: CaptureEntry,
        workspace: CaptureEntry,
    },
}

/// Private paths are available only through the explicit foreground visitor.
/// No file bytes, content hashes or storage handles are retained.
pub struct WorkspaceDiff {
    entries: BTreeMap<String, WorkspaceChange>,
}

impl fmt::Debug for WorkspaceDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WorkspaceDiff [private]")
    }
}

impl SetupStore<'_> {
    /// Read both complete trees, including hidden files, under the same
    /// idle and storage guards as [Self::workspaces]. Require permission
    /// to inspect both and keep external writers quiescent throughout.
    /// Each tree independently uses the capture limits. No copy space is
    /// reserved. Each file is read twice and reads may update access times.
    /// Compares bytes and owner execute permission, ignoring timestamps.
    /// This establishes neither a common ancestor nor an atomic snapshot.
    pub fn diff_workspace(
        &self,
        checkout: &ProjectLocation,
        name: &str,
        limits: CaptureLimits,
        cancel: &AtomicBool,
    ) -> Result<WorkspaceDiff> {
        limits.check()?;
        workspace::read_bound(self, checkout, name, cancel, |main, workspace| {
            let limits = CaptureLimits {
                reserve_bytes: 0,
                ..limits
            };
            let (left, _) = tree::review(main, main, limits, cancel)?;
            let (right, _) = tree::review(workspace, workspace, limits, cancel)?;
            let mut diff = WorkspaceDiff {
                entries: BTreeMap::new(),
            };
            diff.compare(&mut String::new(), Some(&left), Some(&right), cancel)?;
            tree::verify_pair((&left, main), (&right, workspace), cancel)?;
            Ok(diff)
        })
    }
}

impl WorkspaceDiff {
    pub fn counts(&self) -> DiffCounts {
        let mut counts = DiffCounts::default();
        for change in self.entries.values() {
            match change {
                WorkspaceChange::Added(_) => counts.added += 1,
                WorkspaceChange::Removed(_) => counts.removed += 1,
                WorkspaceChange::Modified { .. } => counts.modified += 1,
                WorkspaceChange::TypeChanged { .. } => counts.type_changed += 1,
            }
        }
        counts
    }

    /// Visit private relative paths in byte order. Escape names locally
    /// before display. Keep names out of automatic summaries and logs.
    pub fn visit_entries(&self, mut visit: impl FnMut(&str, WorkspaceChange)) {
        for (path, change) in &self.entries {
            visit(path, *change);
        }
    }

    fn compare(
        &mut self,
        path: &mut String,
        main: Option<&Node>,
        workspace: Option<&Node>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        running(cancel)?;
        if let Some(change) = difference(main, workspace) {
            self.entries.insert(path.clone(), change);
        }
        let left = main.and_then(children);
        let right = workspace.and_then(children);
        let names: BTreeSet<_> = left
            .into_iter()
            .chain(right)
            .flat_map(BTreeMap::keys)
            .collect();
        let prefix = path.len();
        for name in names {
            if prefix != 0 {
                path.push('/');
            }
            path.push_str(name);
            self.compare(
                path,
                left.and_then(|m| m.get(name)),
                right.and_then(|m| m.get(name)),
                cancel,
            )?;
            path.truncate(prefix);
        }
        Ok(())
    }
}

fn children(node: &Node) -> Option<&BTreeMap<String, Node>> {
    match &node.content {
        Content::Directory(children) => Some(children),
        Content::File(_) => None,
    }
}

fn difference(main: Option<&Node>, workspace: Option<&Node>) -> Option<WorkspaceChange> {
    use WorkspaceChange::*;
    match (main, workspace) {
        (None, Some(b)) => Some(Added(b.entry())),
        (Some(a), None) => Some(Removed(a.entry())),
        (Some(a), Some(b)) => match (&a.content, &b.content) {
            (Content::Directory(_), Content::Directory(_)) => None,
            (Content::File(left), Content::File(right)) => {
                let content = left != right || a.stamp.size() != b.stamp.size();
                let executable = a.stamp.executable() != b.stamp.executable();
                (content || executable).then_some(Modified {
                    content,
                    executable,
                })
            }
            _ => Some(TypeChanged {
                main: a.entry(),
                workspace: b.entry(),
            }),
        },
        (None, None) => None,
    }
}

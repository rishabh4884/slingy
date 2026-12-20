//! Look only for two fixed names. Never list an ancestor or follow a marker.
use super::ProjectLocation;
use crate::{Entry, Project, ReadError, check_unchanged, device};
use rustix::fs::Stat;
use slingy_core::inspection::adoption::{self, Adoption, MarkerKind, ParentMarker, Scope};
use slingy_core::inspection::{self, Action, Report};

// Keep identity and file metadata private, including for Git files that
// redirect to another directory. A new file of the same kind can change scope.
struct Marker {
    kind: MarkerKind,
    info: Option<Stat>,
}

impl Marker {
    fn probe(project: &Project, name: &str) -> Option<Self> {
        match project.lookup(name) {
            Ok(None) => None,
            Ok(Some(node)) => Some(Self {
                kind: match node.kind {
                    Entry::File => MarkerKind::File,
                    Entry::Directory => MarkerKind::Directory,
                },
                info: Some(node.info),
            }),
            Err(_) => Some(Self {
                kind: MarkerKind::Unavailable,
                info: None,
            }),
        }
    }
}

impl PartialEq for Marker {
    fn eq(&self, other: &Self) -> bool {
        if self.kind != other.kind {
            return false;
        }
        match (&self.info, &other.info) {
            (Some(a), Some(b)) if self.kind == MarkerKind::Directory => {
                device(a) == device(b) && a.st_ino == b.st_ino
            }
            (Some(a), Some(b)) => check_unchanged(a, b).is_ok(),
            (None, None) => true,
            _ => false,
        }
    }
}

#[derive(PartialEq)]
struct Boundary {
    here: Option<Marker>,
    above: Option<(usize, Marker)>,
}

impl Boundary {
    fn enclosing(&self) -> Option<ParentMarker> {
        self.above.as_ref().map(|(levels_up, marker)| ParentMarker {
            levels_up: *levels_up,
            kind: marker.kind,
        })
    }
}

impl ProjectLocation {
    fn boundary(&self, name: &str) -> Boundary {
        let above = self
            .parents
            .iter()
            .rev()
            .take_while(|parent| parent.device == self.selected.device)
            .enumerate()
            .find_map(|(index, parent)| {
                Marker::probe(parent, name).map(|marker| (index + 1, marker))
            });
        Boundary {
            here: Marker::probe(self.project(), name),
            above,
        }
    }

    fn review_scope(
        &self,
        inspect: impl FnOnce(&Project) -> Report,
    ) -> Result<(Report, Adoption), ReadError> {
        self.recheck()?;
        let git = self.boundary(".git");
        let definition = self.boundary(".slingy");
        let report = inspect(self.project());
        let scope = Scope {
            git: git.here.as_ref().map(|marker| marker.kind),
            definition: definition.here.as_ref().map(|marker| marker.kind),
            enclosing_git: git.enclosing(),
            enclosing_definition: definition.enclosing(),
        };
        // A temporary replacement may have been removed before the second
        // walk. Reject contradictory evidence from the inspection itself.
        let observed_git = match report.git_marker {
            Some(Entry::Directory) => Some(MarkerKind::Directory),
            Some(Entry::File) => Some(MarkerKind::File),
            None if report.diagnostics.iter().any(|d| d.code == "git_marker") => {
                Some(MarkerKind::Unavailable)
            }
            None => None,
        };
        let definition_read = !report.definitions.is_empty();
        let inconsistent_definition = match scope.definition {
            // An unreadable or oversized file can fail before it is parsed.
            Some(MarkerKind::File) => report.is_valid() && !definition_read,
            _ => definition_read,
        };
        if scope.git != observed_git || inconsistent_definition {
            return Err(ReadError::Changed);
        }
        let adoption = adoption::review(self.project(), &report, scope);
        if git != self.boundary(".git") || definition != self.boundary(".slingy") {
            return Err(ReadError::Changed);
        }
        self.recheck()?;
        Ok((report, adoption))
    }

    /// Review the selected folder for adoption. Only this operation also
    /// checks metadata for the nearest enclosing .git and .slingy entries
    /// on the same device. Their contents and locations remain private.
    /// These repeated observations cannot guarantee an atomic snapshot.
    pub fn preview_adoption(&self) -> Result<(Report, Adoption), ReadError> {
        self.review_scope(|project| inspection::inspect(project, Action::Inspect))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;

    #[test]
    fn a_marker_visible_only_to_the_inspector_still_invalidates_the_preview() {
        for name in [".git", ".slingy"] {
            let root = Fixture::new();
            let marker = root.0.join(name);
            let location = ProjectLocation::open(&root.0).unwrap();
            let result = location.review_scope(|project| {
                fs::write(&marker, r#"slingy 1 project "temporary""#).unwrap();
                let report = inspection::inspect(project, Action::Inspect);
                fs::remove_file(&marker).unwrap();
                report
            });
            assert_eq!(result.unwrap_err(), ReadError::Changed);
        }
    }

    #[test]
    fn a_boundary_change_during_review_invalidates_the_result() {
        for name in [".git", ".slingy", "app/.git", "app/.slingy"] {
            let root = Fixture::new();
            fs::create_dir(root.0.join("app")).unwrap();
            let location = ProjectLocation::open(&root.0.join("app")).unwrap();
            let marker = root.0.join(name);
            let review = |change: &dyn Fn()| {
                let result = location.review_scope(|project| {
                    let report = inspection::inspect(project, Action::Inspect);
                    change();
                    report
                });
                assert_eq!(result.unwrap_err(), ReadError::Changed);
            };
            review(&|| fs::write(&marker, "original").unwrap());
            review(&|| {
                fs::rename(&marker, root.0.join("previous")).unwrap();
                fs::write(&marker, "original").unwrap();
            });
            review(&|| fs::write(&marker, "longer value").unwrap());
            review(&|| fs::remove_file(&marker).unwrap());
        }
    }
}

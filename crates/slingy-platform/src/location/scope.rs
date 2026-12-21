//! Look only for two fixed names. Never list an ancestor or follow a marker.
use super::ProjectLocation;
use crate::{Entry, Project, ReadError, check_unchanged, device};
use rustix::fs::Stat;
use slingy_core::inspection::Report;
use slingy_core::inspection::adoption::{
    self, Adoption, Draft, ExistingPreview, MarkerKind, ParentMarker, Scope,
};
use std::fmt;

#[cfg(test)]
mod creation;
pub mod recovery;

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

/// A live preview tied to its original location. Keep this while displaying
/// a proposal. A serialised report cannot be converted back into a review.
pub struct AdoptionReview<'a> {
    pub(super) location: &'a ProjectLocation,
    git: Boundary,
    definition: Boundary,
    report: Report,
    adoption: Adoption,
}

impl fmt::Debug for AdoptionReview<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdoptionReview [private]")
    }
}

impl AdoptionReview<'_> {
    pub fn report(&self) -> &Report {
        &self.report
    }

    pub fn adoption(&self) -> &Adoption {
        &self.adoption
    }

    fn check_markers(&self) -> Result<(), ReadError> {
        if self.git != self.location.boundary(".git")
            || self.definition != self.location.boundary(".slingy")
        {
            return Err(ReadError::Changed);
        }
        self.location.recheck()
    }

    /// Repeat discovery after a delay, including checks of hidden package
    /// sources. Return only the original proposal. This grants no authority,
    /// prevents no later changes and never creates a file.
    pub fn recheck_draft(&self) -> Result<&Draft, ReadError> {
        let draft = self.adoption.draft.as_ref().ok_or(ReadError::Blocked)?;
        self.recheck_inputs()?;
        Ok(draft)
    }

    /// Recheck the existing root, included modules and their original
    /// observations. The returned preview grants no authority to write.
    pub fn recheck_existing(&self) -> Result<&ExistingPreview, ReadError> {
        let existing = self.adoption.existing.as_ref().ok_or(ReadError::Blocked)?;
        self.recheck_inputs()?;
        Ok(existing)
    }

    fn recheck_inputs(&self) -> Result<(), ReadError> {
        self.check_markers()?;
        let (_, fresh) = adoption::review(self.location.project(), self.adoption.scope);
        if !self.adoption.same_inputs(&fresh) {
            return Err(ReadError::Changed);
        }
        self.check_markers()
    }
}

impl ProjectLocation {
    pub(super) fn outside_project_markers(&self) -> bool {
        [".git", ".slingy"].into_iter().all(|name| {
            let marker = self.boundary(name);
            marker.here.is_none() && marker.above.is_none()
        })
    }

    // Initial single-root setup only. A Git file can redirect the checkout.
    // An enclosing project needs a separate scope decision before setup.
    pub(super) fn setup_git(&self) -> Result<Option<Stat>, ReadError> {
        let git = self.boundary(".git");
        if git.above.is_some() || self.boundary(".slingy").above.is_some() {
            return Err(ReadError::Blocked);
        }
        match git.here {
            None => Ok(None),
            Some(marker) if marker.kind == MarkerKind::Directory => Ok(marker.info),
            _ => Err(ReadError::Blocked),
        }
    }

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
        inspect: impl FnOnce(&Project, Scope) -> (Report, Adoption),
    ) -> Result<AdoptionReview<'_>, ReadError> {
        self.recheck()?;
        let git = self.boundary(".git");
        let definition = self.boundary(".slingy");
        let scope = Scope {
            git: git.here.as_ref().map(|marker| marker.kind),
            definition: definition.here.as_ref().map(|marker| marker.kind),
            enclosing_git: git.enclosing(),
            enclosing_definition: definition.enclosing(),
        };
        let (report, adoption) = inspect(self.project(), scope);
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
        let review = AdoptionReview {
            location: self,
            git,
            definition,
            report,
            adoption,
        };
        if review.adoption.draft.is_some() || review.adoption.existing.is_some() {
            review.recheck_inputs()?;
        } else {
            review.check_markers()?;
        }
        Ok(review)
    }

    /// Review the selected folder for adoption. Only this operation also
    /// checks metadata for the nearest enclosing .git and .slingy entries
    /// on the same device. Their contents and locations remain private.
    /// A proposed registration requires two matching reviews of its inputs.
    /// These repeated observations cannot guarantee an atomic snapshot.
    pub fn review_adoption(&self) -> Result<AdoptionReview<'_>, ReadError> {
        self.review_scope(|project, scope| adoption::review(project, scope))
    }

    /// Return the display data alone when no live recheck will be needed.
    pub fn preview_adoption(&self) -> Result<(Report, Adoption), ReadError> {
        let review = self.review_adoption()?;
        Ok((review.report, review.adoption))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;

    const LOCK: &str = r#"[[package]]
name="widget"
version="1"
source={registry="https://canary-one.invalid/simple"}
"#;

    fn draft_project() -> Fixture {
        let root = Fixture::new();
        fs::write(
            root.0.join("pyproject.toml"),
            "[project]\nname='reader'\nrequires-python='>=3.11'\ndependencies=['widget']",
        )
        .unwrap();
        fs::write(root.0.join("uv.lock"), LOCK).unwrap();
        root
    }

    const MODULE: &str = r#"module 1
        secret token { from private "canary-one" expose as "AUTH" }"#;

    fn existing_project() -> Fixture {
        let root = Fixture::new();
        fs::write(
            root.0.join(".slingy"),
            r#"slingy 1 project "reader" include "access.slingy""#,
        )
        .unwrap();
        fs::write(root.0.join("access.slingy"), MODULE).unwrap();
        fs::create_dir(root.0.join(".git")).unwrap();
        root
    }

    #[test]
    fn a_module_edit_during_the_initial_review_invalidates_the_preview() {
        let root = existing_project();
        let location = ProjectLocation::open(&root.0).unwrap();
        let result = location.review_scope(|project, scope| {
            let first = adoption::review(project, scope);
            assert_eq!(first.1.existing.as_ref().unwrap().definitions, 2);
            fs::write(root.0.join("access.slingy"), MODULE.replace("one", "two")).unwrap();
            first
        });
        assert_eq!(result.unwrap_err(), ReadError::Changed);
        let current = location.review_adoption().unwrap();
        assert_eq!(current.recheck_existing().unwrap().project, "reader");
        assert_eq!(current.recheck_draft().unwrap_err(), ReadError::Blocked);
        assert!(!format!("{current:?}").contains("canary"));
    }

    #[test]
    fn a_registration_is_bound_to_observed_files_and_markers_only() {
        for name in [".git", ".slingy", "access.slingy"] {
            let root = existing_project();
            let location = ProjectLocation::open(&root.0).unwrap();
            let review = location.review_adoption().unwrap();
            fs::write(root.0.join("notes"), "unrelated work").unwrap();
            fs::write(root.0.join(".git/index"), "staged edits").unwrap();
            review.recheck_existing().unwrap();
            let original = root.0.join(name);
            let saved = root.0.join("saved");
            fs::rename(&original, &saved).unwrap();
            if name == ".git" {
                fs::create_dir(&original).unwrap();
            } else {
                fs::copy(&saved, &original).unwrap();
            }
            assert_eq!(
                review.recheck_existing().unwrap_err(),
                ReadError::Changed,
                "{name}"
            );
        }
    }

    #[test]
    fn existing_projects_with_enclosing_or_redirected_markers_stay_passive() {
        for marker in [".slingy", ".git", "app/.git"] {
            let root = Fixture::new();
            let repo = root.0.join("app");
            fs::create_dir(&repo).unwrap();
            fs::write(repo.join(".slingy"), r#"slingy 1 project "reader""#).unwrap();
            fs::write(root.0.join(marker), "canary-unrelated").unwrap();
            let location = ProjectLocation::open(&repo).unwrap();
            let review = location.review_adoption().unwrap();
            assert!(review.adoption().existing_reason.is_some());
            assert_eq!(review.recheck_existing().unwrap_err(), ReadError::Blocked);
            assert!(!format!("{:?}", review.adoption()).contains("canary"));
        }
    }

    #[test]
    fn the_same_draft_after_a_private_source_edit_still_requires_a_new_review() {
        let root = draft_project();
        let location = ProjectLocation::open(&root.0).unwrap();
        let result = location.review_scope(|project, scope| {
            let first = adoption::review(project, scope);
            assert!(first.1.draft.is_some());
            fs::write(root.0.join("uv.lock"), LOCK.replace("one", "two")).unwrap();
            let second = adoption::review(project, scope);
            assert_eq!(first.1.draft, second.1.draft);
            assert_eq!(format!("{first:?}"), format!("{second:?}"));
            assert!(!format!("{first:?}").contains("canary"));
            assert!(!first.1.same_inputs(&second.1));
            first
        });
        assert_eq!(result.unwrap_err(), ReadError::Changed);
        assert!(location.preview_adoption().unwrap().1.draft.is_some());
        assert!(!root.0.join(".slingy").exists());
    }

    #[test]
    fn a_new_lock_manager_changed_identity_or_failed_read_invalidates_a_draft() {
        for change in ["competing", "replaced", "unreadable", "missing"] {
            let root = draft_project();
            let location = ProjectLocation::open(&root.0).unwrap();
            let result = location.review_scope(|project, scope| {
                let first = adoption::review(project, scope);
                assert!(first.1.draft.is_some());
                let lock = root.0.join("uv.lock");
                match change {
                    "competing" => fs::write(root.0.join("pdm.lock"), b"\xff").unwrap(),
                    "replaced" => {
                        fs::rename(&lock, root.0.join("previous")).unwrap();
                        fs::write(lock, LOCK).unwrap();
                    }
                    "unreadable" => fs::write(lock, b"\xff").unwrap(),
                    "missing" => fs::remove_file(lock).unwrap(),
                    _ => unreachable!(),
                }
                first
            });
            assert_eq!(result.unwrap_err(), ReadError::Changed, "{change}");
        }
    }

    #[test]
    fn an_unrelated_edit_does_not_interrupt_a_draft() {
        let root = draft_project();
        let location = ProjectLocation::open(&root.0).unwrap();
        let result = location.review_scope(|project, scope| {
            let first = adoption::review(project, scope);
            fs::write(root.0.join("notes.txt"), "work in progress").unwrap();
            first
        });
        assert!(result.unwrap().adoption().draft.is_some());
    }

    #[test]
    fn a_marker_visible_only_to_the_inspector_still_invalidates_the_preview() {
        for name in [".git", ".slingy"] {
            let root = Fixture::new();
            let marker = root.0.join(name);
            let location = ProjectLocation::open(&root.0).unwrap();
            let result = location.review_scope(|project, scope| {
                fs::write(&marker, r#"slingy 1 project "temporary""#).unwrap();
                let report = adoption::review(project, scope);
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
                let result = location.review_scope(|project, scope| {
                    let report = adoption::review(project, scope);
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

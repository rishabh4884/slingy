//! First use starts at a directory chosen by a trusted controller. Ambient
//! environment variables and serialised previews never confer write access.
use super::super::{AdoptionReview, Draft, Issue, Registration, SetupStore, index, layout};
use super::{
    Destination, Observation, ProjectLocation, RootRelationship, Source, Status, destination,
};
use std::{ffi::OsStr, fmt};

/// Review creation of one new store and installation of one draft. The
/// controller must independently establish the user's home or state base,
/// control any extra ACL grants and mounts, and present the location, draft,
/// local access warnings and registration effects together before approval.
#[must_use]
pub struct FirstSetup<'a> {
    anchor: &'a ProjectLocation,
    observation: Observation,
    source: Source,
    review: &'a AdoptionReview<'a>,
    draft: &'a Draft,
    process: u32,
}

impl fmt::Debug for FirstSetup<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FirstSetup [private]")
    }
}

fn issue(status: Status) -> Issue {
    match status {
        Status::Existing | Status::Incomplete => Issue::Occupied,
        Status::Changed => Issue::Changed,
        _ => Issue::Location,
    }
}

impl<'a> FirstSetup<'a> {
    /// Use the platform's home-relative default. On Linux this is for
    /// installations without a separate XDG state directory.
    pub fn in_home(
        home: &'a ProjectLocation,
        review: &'a AdoptionReview<'a>,
    ) -> Result<Self, Issue> {
        let target = destination(
            cfg!(target_os = "macos"),
            Some(home.normalized_path()),
            None,
        );
        Self::new(home, target, review)
    }

    /// Use an independently selected, existing XDG state base on Linux.
    #[cfg(any(target_os = "linux", test))]
    pub fn in_xdg_state_home(
        base: &'a ProjectLocation,
        review: &'a AdoptionReview<'a>,
    ) -> Result<Self, Issue> {
        let target = destination(false, None, Some(base.normalized_path()));
        Self::new(base, target, review)
    }

    fn new(
        anchor: &'a ProjectLocation,
        target: Destination,
        review: &'a AdoptionReview<'a>,
    ) -> Result<Self, Issue> {
        anchor.recheck().map_err(|_| Issue::Location)?;
        let observation = target.observe(review.location).map_err(issue)?;
        if observation.registry.is_some() {
            return Err(Issue::Occupied);
        }
        if !matches!(
            anchor.relationship(&observation.base),
            Ok(RootRelationship::Same | RootRelationship::Ancestor)
        ) {
            return Err(Issue::Location);
        }
        Ok(Self {
            anchor,
            observation,
            source: target.source,
            review,
            draft: review.recheck_draft().map_err(|_| Issue::Changed)?,
            process: std::process::id(),
        })
    }

    pub fn source(&self) -> Source {
        self.source
    }

    pub fn draft(&self) -> &Draft {
        self.draft
    }

    /// Only fixed child names, in creation order from the last existing
    /// parent. The per-project staging child is allocated by SetupStore.
    pub fn missing_directories(&self) -> impl Iterator<Item = &OsStr> {
        self.observation
            .missing
            .iter()
            .chain([OsStr::new("registry")])
    }

    /// Call once after explicit approval. No effect occurs before rechecking
    /// the project, Git and storage. A later failure may leave new private
    /// directories. Never remove, repair or adopt them on a retry.
    pub fn approve_installation(self) -> Result<Registration, Issue> {
        let state = self.create_state()?;
        let store = SetupStore::create(&state)?;
        let proposal = store.propose(self.review)?;
        if !proposal.creates_registry() || proposal.draft() != self.draft {
            return Err(Issue::Changed);
        }
        proposal.approve_installation()
    }

    fn create_state(&self) -> Result<ProjectLocation, Issue> {
        if self.process != std::process::id() {
            return Err(Issue::Location);
        }
        self.anchor.recheck().map_err(|_| Issue::Location)?;
        let checkout = self.review.location;
        self.review.recheck_draft().map_err(|_| Issue::Changed)?;
        index::check(checkout)?;
        self.observation.create_state(self.anchor, checkout)
    }
}

impl Observation {
    /// Create only the missing suffix under the same approved anchor.
    /// Both new drafts and existing definitions use this exact path.
    pub(super) fn create_state(
        &self,
        anchor: &ProjectLocation,
        checkout: &ProjectLocation,
    ) -> Result<ProjectLocation, Issue> {
        if self.registry.is_some()
            || !matches!(
                anchor.relationship(&self.base),
                Ok(RootRelationship::Same | RootRelationship::Ancestor)
            )
        {
            return Err(Issue::Location);
        }
        self.recheck(checkout).map_err(issue)?;
        let mut created = None;
        for component in self.missing.iter() {
            let name = component.to_str().ok_or(Issue::Location)?;
            let parent = created.as_ref().unwrap_or(&self.base);
            let child = layout::create_child(parent, name)?;
            layout::check_home(&child, checkout)?;
            created = Some(child);
        }
        created.ok_or(Issue::Occupied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::path::Path;
    use std::process::{self, Command};

    fn prepare(root: &Path) -> (ProjectLocation, ProjectLocation) {
        let checkout = root.join("checkout");
        let anchor = root.join("state-base");
        for path in [&checkout, &anchor] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        fs::write(
            checkout.join("Cargo.toml"),
            "[package]\nname='demo'\nrust-version='1.81'",
        )
        .unwrap();
        fs::write(
            checkout.join("Cargo.lock"),
            "[[package]]\nname='demo'\nversion='1.0.0'",
        )
        .unwrap();
        (
            ProjectLocation::open(&checkout).unwrap(),
            ProjectLocation::open(&anchor).unwrap(),
        )
    }

    #[test]
    fn the_selected_state_base_is_the_only_destination() {
        let root = Fixture::new();
        let (checkout, anchor) = prepare(&root.0);
        let review = checkout.review_adoption().unwrap();
        let proposal = FirstSetup::in_xdg_state_home(&anchor, &review).unwrap();
        assert_eq!(proposal.source(), Source::XdgStateHome);
        assert_eq!(
            proposal.missing_directories().collect::<Vec<_>>(),
            ["slingy", "registry"]
        );
        assert_eq!(format!("{proposal:?}"), "FirstSetup [private]");
        let receipt = proposal.approve_installation().unwrap();
        let path = root.0.join("state-base/slingy");
        for dir in [path.clone(), path.join("registry")] {
            assert_eq!(fs::metadata(dir).unwrap().mode() & 0o7777, 0o700);
        }
        let store = ProjectLocation::open(&path).unwrap();
        assert_eq!(
            SetupStore::open(&store).unwrap().registered(&checkout),
            Ok(Some(receipt))
        );
        assert!(FirstSetup::in_xdg_state_home(&anchor, &review).is_err());
    }

    #[test]
    fn replacing_or_sharing_the_reviewed_base_stops_creation() {
        for changed in ["replace", "access", "marker"] {
            let root = Fixture::new();
            let (checkout, anchor) = prepare(&root.0);
            let review = checkout.review_adoption().unwrap();
            let proposal = FirstSetup::in_xdg_state_home(&anchor, &review).unwrap();
            let base = root.0.join("state-base");
            match changed {
                "replace" => {
                    fs::rename(&base, root.0.join("original")).unwrap();
                    fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
                }
                "access" => fs::set_permissions(&base, fs::Permissions::from_mode(0o770)).unwrap(),
                _ => fs::write(base.join(".git"), "redirect").unwrap(),
            }
            assert!(proposal.approve_installation().is_err());
            for dir in [&base, &root.0.join("original")] {
                assert!(!dir.join("slingy").try_exists().unwrap());
            }
            assert!(!root.0.join("checkout/.slingy").try_exists().unwrap());
        }
    }

    #[test]
    fn interruption_before_registry_creation_preserves_the_incomplete_folder() {
        const CHILD: &str = "SLINGY_TEST_FIRST_SETUP_STOP";
        if std::env::var_os(CHILD).is_some() {
            let (checkout, anchor) = prepare(&std::env::current_dir().unwrap());
            let review = checkout.review_adoption().unwrap();
            let proposal = FirstSetup::in_xdg_state_home(&anchor, &review).unwrap();
            let _state = proposal.create_state().unwrap();
            process::exit(87);
        }
        let root = Fixture::new();
        let output = Command::new(std::env::current_exe().unwrap())
            .current_dir(&root.0)
            .env_clear()
            .env(CHILD, "yes")
            .arg("interruption_before_registry_creation_preserves_the_incomplete_folder")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(87), "{output:?}");
        let base = root.0.join("state-base");
        let state = base.join("slingy");
        let original = fs::metadata(&state).unwrap().ino();
        let checkout = ProjectLocation::open(&root.0.join("checkout")).unwrap();
        let anchor = ProjectLocation::open(&base).unwrap();
        let review = checkout.review_adoption().unwrap();
        assert_eq!(
            destination(false, None, Some(base))
                .preview(&checkout)
                .status,
            Status::Incomplete
        );
        assert_eq!(
            FirstSetup::in_xdg_state_home(&anchor, &review).unwrap_err(),
            Issue::Occupied
        );
        assert_eq!(fs::metadata(&state).unwrap().ino(), original);
        assert_eq!(fs::read_dir(state).unwrap().count(), 0);
        assert!(!root.0.join("checkout/.slingy").try_exists().unwrap());
    }
}

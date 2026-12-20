//! The controller may only install a reviewed definition in these disposable
//! checkouts. The registry and each operation directory are separate siblings.
use slingy_platform::{ProjectLocation, registry::Registry, setup::Proposal};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const MANIFEST: &str =
    "[project]\nname='reader'\nrequires-python='>=3.11'\ndependencies=['widget']";
const LOCK: &str =
    "[[package]]\nname='widget'\nversion='1'\nsource={registry='https://canary-one.invalid'}";

fn directory(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn project(path: &Path) {
    directory(path);
    directory(&path.join(".git"));
    directory(&path.join(".git/objects"));
    directory(&path.join(".git/refs"));
    directory(&path.join(".git/refs/heads"));
    fs::write(path.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(path.join("pyproject.toml"), MANIFEST).unwrap();
    fs::write(path.join("uv.lock"), LOCK).unwrap();
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "slingy-setup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        directory(&root);
        let f = Self(root);
        for path in ["state", "staging", "work"] {
            directory(&f.0.join(path));
        }
        project(&f.0.join("work/repo"));
        f
    }

    fn select(&self, name: &str) -> ProjectLocation {
        ProjectLocation::open(&self.0.join(name)).unwrap()
    }

    fn locations(&self) -> [ProjectLocation; 3] {
        ["state", "staging", "work/repo"].map(|name| self.select(name))
    }

    fn pending(&self) -> u128 {
        let [state, _, checkout] = self.locations();
        let registry = Registry::open(&state, &checkout).unwrap();
        assert_eq!(registry.registered().unwrap(), None);
        registry.pending().unwrap().expect("lost the reservation")
    }

    fn assert_untouched(&self) {
        for name in ["state", "staging"] {
            assert_eq!(fs::read_dir(self.0.join(name)).unwrap().count(), 0);
        }
        assert_eq!(fs::read_dir(self.0.join("work/repo")).unwrap().count(), 3);
        assert!(!self.0.join("work/repo/.slingy").try_exists().unwrap());
    }

    fn assert_original_checkout(&self) {
        let repo = self.0.join("work/repo");
        assert_eq!(fs::read_dir(&repo).unwrap().count(), 3);
        assert!(repo.join(".git").is_dir());
        assert_eq!(
            fs::read_to_string(repo.join("pyproject.toml")).unwrap(),
            MANIFEST
        );
        assert_eq!(fs::read_to_string(repo.join("uv.lock")).unwrap(), LOCK);
    }

    // Compare both bytes and identities. Only call this on fixture directories
    // containing regular files and no database still open in this process.
    fn snapshot(&self, directory: &str) -> Vec<(PathBuf, u64, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(self.0.join(directory))
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let info = fs::symlink_metadata(&path).unwrap();
                assert!(info.is_file());
                let bytes = fs::read(&path).unwrap();
                (path, info.ino(), bytes)
            })
            .collect();
        files.sort();
        files
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn reviewing_or_declining_a_proposal_never_creates_files() {
    let f = Fixture::new();
    let [state, staging, checkout] = f.locations();
    let review = checkout.review_adoption().unwrap();
    {
        let proposal = Proposal::new(&state, &staging, &review).unwrap();
        assert_eq!(proposal.draft(), review.adoption().draft.as_ref().unwrap());
    }
    f.assert_untouched();
    {
        let _unused = Proposal::new(&state, &staging, &review).unwrap().approve();
    }
    f.assert_untouched();
}

#[test]
fn the_reviewed_file_and_original_directory_become_one_stable_registration() {
    let f = Fixture::new();
    let [state, staging, checkout] = f.locations();
    let repo = f.0.join("work/repo");
    let root = fs::metadata(&repo).unwrap();
    let review = checkout.review_adoption().unwrap();
    let proposal = Proposal::new(&state, &staging, &review).unwrap();
    let draft = proposal.draft().text.clone();
    let staged = proposal.approve().stage().unwrap();
    let operation = f.pending();
    assert!(!repo.join(".slingy").try_exists().unwrap());
    let pending = f.0.join("staging/pending");
    let file = fs::metadata(&pending).unwrap();
    assert_eq!(fs::read_to_string(&pending).unwrap(), draft);
    assert!(f.0.join("staging/intent").is_file());
    // An edit outside discovery is independent of the approved operation.
    fs::write(repo.join("notes"), "keep this").unwrap();
    let registration = staged.register().unwrap();
    let project = registration.project_id();
    let main = registration.main_id();
    assert_ne!(project, 0);
    assert_ne!(main, 0);
    assert_ne!(project, main);
    assert_ne!(project, operation);
    assert_ne!(main, operation);
    let debug = format!("{registration:?} {registration:#?}");
    for id in [project, main, operation] {
        assert!(!debug.contains(&id.to_string()));
    }
    assert!(!debug.contains("canary") && !debug.contains("slingy-setup-"));
    let installed = repo.join(".slingy");
    assert_eq!(fs::metadata(&repo).unwrap().ino(), root.ino());
    assert_eq!(fs::metadata(&installed).unwrap().ino(), file.ino());
    assert_eq!(fs::read_to_string(&installed).unwrap(), draft);
    assert!(!pending.try_exists().unwrap());
    assert_eq!(fs::read(repo.join("notes")).unwrap(), b"keep this");
    assert_eq!(fs::read_to_string(repo.join("uv.lock")).unwrap(), LOCK);
    for selected in [f.select("work/repo"), f.select("work/../work/repo")] {
        let reopened = Registry::open(&state, &selected).unwrap();
        assert_eq!(reopened.pending().unwrap(), None);
        assert_eq!(reopened.registered().unwrap().as_ref(), Some(&registration));
    }
}

#[test]
fn copying_the_definition_to_a_replacement_checkout_cannot_transfer_ownership() {
    let f = Fixture::new();
    let [state, staging, checkout] = f.locations();
    let review = checkout.review_adoption().unwrap();
    let original = Proposal::new(&state, &staging, &review)
        .unwrap()
        .approve()
        .stage()
        .unwrap()
        .register()
        .unwrap();
    let repo = f.0.join("work/repo");
    let moved = f.0.join("moved");
    fs::rename(&repo, &moved).unwrap();
    project(&repo);
    fs::copy(moved.join(".slingy"), repo.join(".slingy")).unwrap();
    for candidate in [f.select("work/repo"), f.select("moved")] {
        assert!(
            Registry::open(&state, &candidate)
                .and_then(|registry| registry.registered())
                .is_err()
        );
    }
    fs::rename(&repo, f.0.join("replacement")).unwrap();
    fs::rename(&moved, &repo).unwrap();
    let restored = Registry::open(&state, &checkout).unwrap();
    assert_eq!(restored.registered().unwrap(), Some(original));
}

#[test]
fn a_second_live_proposal_cannot_take_over_an_operation_or_repeat_registration() {
    for retry_after_commit in [false, true] {
        let f = Fixture::new();
        let [state, staging, checkout] = f.locations();
        // Both proposals see the same pre-existing database and no owner.
        Registry::create(&state, &checkout).unwrap();
        directory(&f.0.join("other"));
        let other = f.select("other");
        let review = checkout.review_adoption().unwrap();
        let first = Proposal::new(&state, &staging, &review).unwrap();
        let second = Proposal::new(&state, &other, &review).unwrap();
        let staged = first.approve().stage().unwrap();
        let registered = if retry_after_commit {
            let result = staged.register().unwrap();
            assert!(second.approve().stage().is_err());
            result
        } else {
            let original = f.pending();
            assert!(second.approve().stage().is_err());
            assert_eq!(f.pending(), original);
            staged.register().unwrap()
        };
        assert_eq!(fs::read_dir(f.0.join("other")).unwrap().count(), 0);
        let reopened = Registry::open(&state, &checkout).unwrap();
        assert_eq!(reopened.pending().unwrap(), None);
        assert_eq!(reopened.registered().unwrap(), Some(registered));
    }
}

#[test]
fn identically_named_projects_can_register_independently_in_one_registry() {
    let f = Fixture::new();
    let [state, staging, checkout] = f.locations();
    let review = checkout.review_adoption().unwrap();
    let first = Proposal::new(&state, &staging, &review)
        .unwrap()
        .approve()
        .stage()
        .unwrap();
    project(&f.0.join("repo"));
    directory(&f.0.join("other"));
    let second = f.select("repo");
    let other = f.select("other");
    let review = second.review_adoption().unwrap();
    let b = Proposal::new(&state, &other, &review)
        .unwrap()
        .approve()
        .stage()
        .unwrap()
        .register()
        .unwrap();
    let a = first.register().unwrap();
    assert_ne!(a.project_id(), b.project_id());
    assert_ne!(a.main_id(), b.main_id());
    for (location, expected) in [(&checkout, a), (&second, b)] {
        let registry = Registry::open(&state, location).unwrap();
        assert_eq!(registry.registered().unwrap(), Some(expected));
        assert_eq!(registry.pending().unwrap(), None);
    }
}

#[test]
fn a_hidden_source_change_invalidates_approval_even_when_the_draft_is_identical() {
    for after_stage in [false, true] {
        let f = Fixture::new();
        let [state, staging, checkout] = f.locations();
        let review = checkout.review_adoption().unwrap();
        let approved = Proposal::new(&state, &staging, &review).unwrap().approve();
        let lock = f.0.join("work/repo/uv.lock");
        let edited = LOCK.replace("one", "two");
        if after_stage {
            let staged = approved.stage().unwrap();
            let operation = f.pending();
            fs::write(&lock, &edited).unwrap();
            assert!(staged.register().is_err());
            assert_eq!(f.pending(), operation);
            assert!(f.0.join("staging/pending").is_file());
        } else {
            fs::write(&lock, &edited).unwrap();
            assert!(approved.stage().is_err());
            f.assert_untouched();
        }
        assert_eq!(
            review.adoption().draft,
            checkout.review_adoption().unwrap().adoption().draft
        );
        assert_eq!(fs::read_to_string(lock).unwrap(), edited);
        assert!(!f.0.join("work/repo/.slingy").try_exists().unwrap());
    }
}

#[test]
fn another_definition_or_link_wins_and_private_evidence_survives() {
    for link in [false, true] {
        let f = Fixture::new();
        let [state, staging, checkout] = f.locations();
        let review = checkout.review_adoption().unwrap();
        let proposal = Proposal::new(&state, &staging, &review).unwrap();
        let staged = proposal.approve().stage().unwrap();
        let id = f.pending();
        let target = f.0.join("work/repo/.slingy");
        let external = f.0.join("editor");
        fs::write(&external, "editor data").unwrap();
        if link {
            symlink(&external, &target).unwrap();
        } else {
            fs::write(&target, "editor data").unwrap();
        }
        let original = fs::symlink_metadata(&target).unwrap();
        assert!(staged.register().is_err());
        assert_eq!(fs::symlink_metadata(&target).unwrap().ino(), original.ino());
        if link {
            assert_eq!(fs::read_link(&target).unwrap(), external);
        }
        assert_eq!(fs::read(&target).unwrap(), b"editor data");
        assert_eq!(fs::read(&external).unwrap(), b"editor data");
        assert_eq!(f.pending(), id);
        assert!(f.0.join("staging/intent").is_file());
        assert_eq!(
            fs::read_to_string(f.0.join("staging/pending")).unwrap(),
            review.adoption().draft.as_ref().unwrap().text
        );
    }
}

#[test]
fn a_new_git_directory_or_parent_blocks_the_move_even_if_checkout_bytes_match() {
    for replace_git in [false, true] {
        let f = Fixture::new();
        let [state, staging, checkout] = f.locations();
        let review = checkout.review_adoption().unwrap();
        let staged = Proposal::new(&state, &staging, &review)
            .unwrap()
            .approve()
            .stage()
            .unwrap();
        let id = f.pending();
        let old = f.0.join("old");
        let repo = f.0.join("work/repo");
        let changed = if replace_git {
            repo.join(".git")
        } else {
            f.0.join("work")
        };
        fs::rename(&changed, &old).unwrap();
        directory(&changed);
        if !replace_git {
            fs::rename(old.join("repo"), &repo).unwrap();
        }
        assert!(staged.register().is_err());
        assert!(!repo.join(".slingy").try_exists().unwrap());
        if !replace_git {
            fs::rename(&repo, old.join("repo")).unwrap();
        }
        fs::rename(&changed, f.0.join("replacement")).unwrap();
        fs::rename(&old, &changed).unwrap();
        assert_eq!(f.pending(), id);
    }
}

#[test]
fn the_two_private_areas_and_checkout_must_stay_separate() {
    let f = Fixture::new();
    let [_, _, checkout] = f.locations();
    let review = checkout.review_adoption().unwrap();
    for (state, staging) in [
        ("state", "state"),
        ("state", "work/repo"),
        ("work/repo", "staging"),
        ("work", "staging"),
        ("state", "work"),
        ("", "staging"),
        ("state", ""),
    ] {
        let state = f.select(state);
        let staging = f.select(staging);
        assert!(Proposal::new(&state, &staging, &review).is_err());
        f.assert_untouched();
    }
}

#[test]
fn widening_private_access_after_staging_blocks_installation() {
    for name in ["state", "staging"] {
        let f = Fixture::new();
        let [state, staging, checkout] = f.locations();
        let review = checkout.review_adoption().unwrap();
        let staged = Proposal::new(&state, &staging, &review)
            .unwrap()
            .approve()
            .stage()
            .unwrap();
        let operation = f.pending();
        let private = f.0.join(name);
        fs::set_permissions(&private, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(staged.register().is_err());
        assert!(!f.0.join("work/repo/.slingy").try_exists().unwrap());
        fs::set_permissions(private, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(f.pending(), operation);
    }
}

#[test]
fn approval_cannot_switch_to_a_new_registry_or_recreate_a_missing_one() {
    for (present_at_review, present_at_stage) in [(false, true), (true, false), (true, true)] {
        let f = Fixture::new();
        let [state, staging, checkout] = f.locations();
        let review = checkout.review_adoption().unwrap();
        let database = f.0.join("state/registry.sqlite3");
        if present_at_review {
            Registry::create(&state, &checkout).unwrap();
        }
        let proposal = Proposal::new(&state, &staging, &review).unwrap();
        assert_eq!(proposal.creates_registry(), !present_at_review);
        let approved = proposal.approve();
        if present_at_review && present_at_stage {
            fs::rename(&database, f.0.join("original")).unwrap();
        } else if present_at_review {
            fs::remove_file(&database).unwrap();
        }
        if present_at_stage {
            // Even a valid database with the same schema needs a new review.
            Registry::create(&state, &checkout).unwrap();
        }
        let before = f.snapshot("state");
        assert!(approved.stage().is_err());
        assert_eq!(f.snapshot("state"), before);
        assert!(f.snapshot("staging").is_empty());
        f.assert_original_checkout();
    }
}

#[test]
fn losing_the_reserved_database_stops_installation_and_preserves_the_pending_files() {
    for replace in [false, true] {
        let f = Fixture::new();
        let [state, staging, checkout] = f.locations();
        let review = checkout.review_adoption().unwrap();
        let staged = Proposal::new(&state, &staging, &review)
            .unwrap()
            .approve()
            .stage()
            .unwrap();
        let operation = f.pending();
        let before = f.snapshot("staging");
        let database = f.0.join("state/registry.sqlite3");
        let saved = f.0.join("original");
        if replace {
            fs::rename(&database, &saved).unwrap();
            Registry::create(&state, &checkout).unwrap();
        } else {
            fs::remove_file(&database).unwrap();
        }
        let replacement = f.snapshot("state");
        assert!(staged.register().is_err());
        assert_eq!(f.snapshot("state"), replacement);
        assert_eq!(f.snapshot("staging"), before);
        f.assert_original_checkout();
        if replace {
            fs::rename(&database, f.0.join("replacement")).unwrap();
            fs::rename(saved, database).unwrap();
            assert_eq!(f.pending(), operation);
        }
    }
}

#[test]
fn foreign_staging_files_are_preserved_before_and_after_approval() {
    for name in ["intent", "pending"] {
        let f = Fixture::new();
        let [state, staging, checkout] = f.locations();
        let review = checkout.review_adoption().unwrap();
        let approved = Proposal::new(&state, &staging, &review).unwrap().approve();
        fs::write(f.0.join("staging").join(name), "other operation").unwrap();
        let before = f.snapshot("staging");
        assert!(approved.stage().is_err());
        assert!(Proposal::new(&state, &staging, &review).is_err());
        assert_eq!(f.snapshot("staging"), before);
        assert!(f.snapshot("state").is_empty());
        f.assert_original_checkout();
    }
}

#[test]
fn edits_and_identical_replacements_of_either_staged_file_block_installation() {
    for name in ["intent", "pending"] {
        for copy in [false, true] {
            let f = Fixture::new();
            let [state, staging, checkout] = f.locations();
            let review = checkout.review_adoption().unwrap();
            let staged = Proposal::new(&state, &staging, &review)
                .unwrap()
                .approve()
                .stage()
                .unwrap();
            let operation = f.pending();
            let file = f.0.join("staging").join(name);
            if copy {
                let saved = f.0.join("original");
                fs::rename(&file, &saved).unwrap();
                fs::copy(saved, &file).unwrap();
            } else {
                fs::write(file, "changed in place").unwrap();
            }
            let before = f.snapshot("staging");
            assert!(staged.register().is_err());
            assert_eq!(f.snapshot("staging"), before);
            assert_eq!(f.pending(), operation);
            f.assert_original_checkout();
        }
    }
}

#[path = "setup/recovery.rs"]
mod recovery;

#[path = "setup/installation.rs"]
mod installation;

#[path = "setup/separation.rs"]
mod separation;

#[path = "setup/layout.rs"]
mod layout;

#[path = "setup/first_use.rs"]
mod first_use;

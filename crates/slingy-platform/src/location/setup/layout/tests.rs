//! The returning controller knows the checkout and installation home only.
use super::*;
use crate::tests::Fixture;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::{self, Command};

fn directory(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn checkout(root: &Path, name: &str) -> ProjectLocation {
    let path = root.join(name);
    directory(&path);
    fs::write(
        path.join("Cargo.toml"),
        "[package]\nname='same'\nrust-version='1.81'",
    )
    .unwrap();
    fs::write(
        path.join("Cargo.lock"),
        "[[package]]\nname='same'\nversion='1.0.0'",
    )
    .unwrap();
    ProjectLocation::open(&path).unwrap()
}

fn home(root: &Path) -> ProjectLocation {
    let path = root.join("store");
    directory(&path);
    directory(&path.join("registry"));
    ProjectLocation::open(&path).unwrap()
}

const INTERRUPT: &str = "SLINGY_TEST_SETUP_STORE";

// A test controller can stop at a durable boundary without adding a
// hidden failure switch to the command developers install.
impl StoreProposal<'_> {
    pub(in crate::location::setup) fn interrupt_at(
        self,
        placement: recovery::Placement,
        stop: impl FnOnce(),
    ) {
        let _writer = registry::DirectoryLock::acquire(self.store.home).unwrap();
        let staging = self.allocate().unwrap();
        let staged = self.proposal(&staging).unwrap().approve().stage().unwrap();
        if placement == recovery::Placement::InCheckout {
            staged.install().unwrap();
        }
        stop();
    }
}

#[test]
fn locate_both_drafts_after_exit() {
    if std::env::var_os(INTERRUPT).is_some() {
        let root = std::env::current_dir().unwrap();
        let anchor = home(&root);
        let store = SetupStore::open(&anchor).unwrap();
        let a = checkout(&root, "first");
        let b = checkout(&root, "second");
        let review_a = a.review_adoption().unwrap();
        let proposal_a = store.propose(&review_a).unwrap();
        let private_a = proposal_a.allocate().unwrap();
        let _first = proposal_a
            .proposal(&private_a)
            .unwrap()
            .approve()
            .stage()
            .unwrap();
        let review_b = b.review_adoption().unwrap();
        let proposal_b = store.propose(&review_b).unwrap();
        let private_b = proposal_b.allocate().unwrap();
        let second = proposal_b
            .proposal(&private_b)
            .unwrap()
            .approve()
            .stage()
            .unwrap();
        second.install().unwrap();
        process::exit(86);
    }
    let root = Fixture::new();
    let result = Command::new(std::env::current_exe().unwrap())
        .current_dir(&root.0)
        .env_clear()
        .env(INTERRUPT, "1")
        .args([
            "--exact",
            "location::setup::layout::tests::locate_both_drafts_after_exit",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(86), "{result:?}");
    let anchor = ProjectLocation::open(&root.0.join("store")).unwrap();
    let store = SetupStore::open(&anchor).unwrap();
    let a = ProjectLocation::open(&root.0.join("first")).unwrap();
    let b = ProjectLocation::open(&root.0.join("second")).unwrap();
    let pending_a = store.pending(&a).unwrap();
    let pending_b = store.pending(&b).unwrap();
    let RecoveryReview::Register(second) = pending_b.review().unwrap() else {
        panic!("already installed");
    };
    let receipt_b = second.approve_registration().unwrap();
    assert!(store.pending(&b).is_err());
    assert!(!root.0.join("first/.slingy").try_exists().unwrap());
    assert_eq!(store.registered(&a).unwrap(), None);
    let RecoveryReview::Install(first) = pending_a.review().unwrap() else {
        panic!("still private");
    };
    let receipt_a = first.approve_installation().unwrap();
    assert_ne!(receipt_a.main_id(), receipt_b.main_id());
    assert_eq!(store.registered(&a).unwrap(), Some(receipt_a));
    assert_eq!(store.registered(&b).unwrap(), Some(receipt_b));
}

#[test]
fn another_setup_writer_blocks_allocation_but_never_the_review() {
    let root = Fixture::new();
    let anchor = home(&root.0);
    let store = SetupStore::open(&anchor).unwrap();
    let checkout = checkout(&root.0, "project");
    let review = checkout.review_adoption().unwrap();
    let other = registry::DirectoryLock::acquire(&anchor).unwrap();
    let decision = store.propose(&review).unwrap();
    assert_eq!(
        decision.approve_installation(),
        Err(Issue::Registry(registry::Issue::Busy))
    );
    assert_eq!(fs::read_dir(root.0.join("store")).unwrap().count(), 1);
    drop(other);
    store
        .propose(&review)
        .unwrap()
        .approve_installation()
        .unwrap();
}

#[test]
fn a_directory_left_before_reservation_is_never_adopted_or_cleaned() {
    let root = Fixture::new();
    let anchor = home(&root.0);
    let store = SetupStore::open(&anchor).unwrap();
    let checkout = checkout(&root.0, "project");
    let review = checkout.review_adoption().unwrap();
    let first = store.propose(&review).unwrap();
    let second = store.propose(&review).unwrap();
    let leftover = first.allocate().unwrap();
    assert!(matches!(
        second.approve_installation(),
        Err(Issue::Occupied)
    ));
    assert!(store.propose(&review).is_err());
    assert!(store.pending(&checkout).is_err());
    assert_eq!(fs::read_dir(leftover.normalized_path()).unwrap().count(), 0);
    assert_eq!(
        fs::read_dir(root.0.join("store/registry")).unwrap().count(),
        0
    );
}

#[test]
fn a_missing_or_replaced_stage_cannot_be_recreated_from_a_new_proposal() {
    let root = Fixture::new();
    let anchor = home(&root.0);
    let store = SetupStore::open(&anchor).unwrap();
    let checkout = checkout(&root.0, "project");
    let review = checkout.review_adoption().unwrap();
    let proposal = store.propose(&review).unwrap();
    let staging = proposal.allocate().unwrap();
    drop(
        proposal
            .proposal(&staging)
            .unwrap()
            .approve()
            .stage()
            .unwrap(),
    );
    let saved = root.0.join("moved");
    let path = staging.normalized_path();
    fs::rename(&path, &saved).unwrap();
    assert!(store.pending(&checkout).is_err());
    assert!(
        store
            .propose(&review)
            .unwrap()
            .approve_installation()
            .is_err()
    );
    assert!(!path.try_exists().unwrap());
    symlink(&saved, &path).unwrap();
    assert!(store.pending(&checkout).is_err());
    fs::remove_file(&path).unwrap();
    directory(&path);
    for name in ["intent", "pending"] {
        fs::copy(saved.join(name), path.join(name)).unwrap();
    }
    assert!(store.pending(&checkout).is_err());
    assert!(saved.join("pending").is_file());
    assert!(!root.0.join("project/.slingy").try_exists().unwrap());
}

#[test]
fn loosening_home_permissions_during_a_fresh_decision_stops_recovery() {
    let root = Fixture::new();
    let anchor = home(&root.0);
    let store = SetupStore::open(&anchor).unwrap();
    let checkout = checkout(&root.0, "project");
    let review = checkout.review_adoption().unwrap();
    let proposal = store.propose(&review).unwrap();
    let staging = proposal.allocate().unwrap();
    drop(
        proposal
            .proposal(&staging)
            .unwrap()
            .approve()
            .stage()
            .unwrap(),
    );
    let pending = store.pending(&checkout).unwrap();
    let RecoveryReview::Install(decision) = pending.review().unwrap() else {
        panic!()
    };
    fs::set_permissions(root.0.join("store"), fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(decision.approve_installation(), Err(Issue::Location));
    assert!(staging.normalized_path().join("pending").is_file());
    assert!(!root.0.join("project/.slingy").try_exists().unwrap());
}

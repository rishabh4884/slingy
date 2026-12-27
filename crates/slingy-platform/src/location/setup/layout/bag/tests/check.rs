use super::*;
use crate::supervision::{DirectSession, ReserveError};
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::time::Duration;

fn create(store: &SetupStore<'_>, checkout: &ProjectLocation, name: &str) -> Workspace {
    store
        .review_workspace(
            checkout,
            name,
            CaptureLimits::default(),
            CaptureMethod::Copy,
            &RUN,
        )
        .unwrap()
        .copy_approved(&RUN)
        .unwrap()
}

fn stage(workspace: &Workspace) -> PathBuf {
    workspace
        .path()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned()
}

#[test]
fn only_approval_creates_private_session_state_and_cleanup_allows_fresh_review() {
    let fixture = Fixture::new();
    let (home, checkout) = setup(&fixture);
    let store = SetupStore::open(&home).unwrap();
    let ws = create(&store, &checkout, "first");
    let parent = stage(&ws);
    let trial = parent.join("bag-trial-v1-first");
    let owner = parent.join("bag-owner-v1-first");
    let db = home.normalized_path().join("registry/registry.sqlite3");
    let registry = fs::read(&db).unwrap();
    let record = ws.path().parent().unwrap().join("complete");
    let binding = fs::read(&record).unwrap();
    // Approval is scoped to the binding. A full scan would follow or
    // reject this unrelated entry and must not be part of this review.
    symlink("absent", ws.path().join("unrelated")).unwrap();
    let review = || store.review_workspace_check(&checkout, "first").unwrap();
    drop(review());
    let proposal = review();
    let competitor = review();
    assert_eq!(format!("{proposal:?}"), "WorkspaceCheck [private]");
    assert_eq!(proposal.path(), ws.path());
    assert_eq!(proposal.checkout().normalized_path(), ws.path());
    proposal.recheck().unwrap();
    assert!(!trial.exists() && !owner.exists());
    let reservation = proposal.reserve_approved().unwrap();
    let mut session = DirectSession::new(reservation, Duration::from_secs(1));
    proposal.recheck().unwrap();
    assert_eq!(proposal.reserve_approved().unwrap_err(), Error::Busy);
    assert_eq!(competitor.reserve_approved().unwrap_err(), Error::Busy);
    assert_eq!(store.workspaces(&checkout).unwrap_err(), Error::Busy);
    assert_eq!(trial.metadata().unwrap().mode() & 0o7777, 0o700);
    assert_eq!(owner.metadata().unwrap().mode() & 0o7777, 0o600);
    assert_eq!(
        trial.join(".active").metadata().unwrap().mode() & 0o7777,
        0o600
    );
    let inode = trial.metadata().unwrap().ino();
    assert!(session.cancel(Duration::ZERO).is_empty());
    proposal.recheck().unwrap();
    session
        .into_reservation()
        .ok()
        .unwrap()
        .release_after_cleanup()
        .unwrap();
    assert!(!trial.join(".active").exists());
    assert!(proposal.recheck().is_err());
    drop(proposal);
    assert!(competitor.reserve_approved().is_err());
    let next = review();
    let guard = next.reserve_approved().unwrap();
    assert_eq!(trial.metadata().unwrap().ino(), inode);
    next.recheck().unwrap();
    guard.release_after_cleanup().unwrap();
    drop(next);
    assert_eq!(fs::read(db).unwrap(), registry);
    assert_eq!(fs::read(record).unwrap(), binding);
    assert_eq!(store.workspaces(&checkout).unwrap()[0].path(), ws.path());
}

#[test]
fn interrupted_controller_blocks_that_name_and_preserves_its_marker() {
    let fixture = Fixture::new();
    let (home, checkout) = setup(&fixture);
    let store = SetupStore::open(&home).unwrap();
    let first = create(&store, &checkout, "first");
    let second = create(&store, &checkout, "second");
    let parent = stage(&first);
    let check = store
        .review_workspace_check(&checkout, first.name())
        .unwrap();
    let reserved = check.reserve_approved().unwrap();
    drop(reserved);
    assert!(check.recheck().is_err());
    drop(check);
    let marker = parent.join("bag-trial-v1-first/.active");
    let id = marker.metadata().unwrap().ino();
    let issue = Error::Reservation(ReserveError::RecoveryRequired);
    assert_eq!(
        store
            .review_workspace_check(&checkout, first.name())
            .unwrap_err(),
        issue
    );
    assert_eq!(
        store
            .diff_workspace(&checkout, first.name(), CaptureLimits::default(), &RUN)
            .unwrap_err(),
        issue
    );
    let next = store
        .review_workspace_check(&checkout, second.name())
        .unwrap();
    let guard = next.reserve_approved().unwrap();
    next.recheck().unwrap();
    guard.release_after_cleanup().unwrap();
    assert_eq!(marker.metadata().unwrap().ino(), id);
}

#[test]
fn refuse_collisions_stale_locations_and_an_interrupted_main_before_startup() {
    for change in [
        "dir", "owner", "link", "root", "record", "main", "git", "bare", "trial",
    ] {
        let fixture = Fixture::new();
        let (home, checkout) = setup(&fixture);
        let store = SetupStore::open(&home).unwrap();
        let ws = create(&store, &checkout, "first");
        let parent = stage(&ws);
        let trial = parent.join("bag-trial-v1-first");
        let owner = parent.join("bag-owner-v1-first");
        let review = || store.review_workspace_check(&checkout, "first");
        assert_eq!(
            store
                .review_workspace_check(&checkout, "../first")
                .unwrap_err(),
            Error::InvalidName
        );
        assert_eq!(
            store
                .review_workspace_check(&checkout, "missing")
                .unwrap_err(),
            Error::UnknownWorkspace
        );
        let proposal = review().unwrap();
        match change {
            "dir" => directory(&trial),
            "owner" => write(&owner, "preserve"),
            "link" => symlink(ws.path(), &trial).unwrap(),
            "root" => {
                fs::rename(ws.path(), fixture.0.join("moved")).unwrap();
                directory(ws.path());
            }
            "record" => write(&ws.path().parent().unwrap().join("complete"), [0; 32]),
            "main" => fs::rename(checkout.normalized_path(), fixture.0.join("moved")).unwrap(),
            "git" => directory(&ws.path().join(".git")),
            "bare" => {
                write(&ws.path().join("HEAD"), "ref");
                directory(&ws.path().join("refs"));
            }
            _ => {
                directory(&parent.join("generation-trial-v1"));
                write(&parent.join("generation-trial-v1/.active"), "unresolved");
            }
        }
        assert!(proposal.reserve_approved().is_err(), "{change}");
        assert!(review().is_err(), "{change}");
        assert!(!trial.join(".active").exists());
        if change == "owner" {
            assert_eq!(fs::read(&owner).unwrap(), b"preserve");
        }
    }
}

#[test]
fn idle_session_identity_is_durable_and_damaged_state_is_never_adopted() {
    for change in [
        "replace", "move", "mode", "extra", "record", "alias", "links",
    ] {
        let fixture = Fixture::new();
        let (home, checkout) = setup(&fixture);
        let store = SetupStore::open(&home).unwrap();
        let ws = create(&store, &checkout, "first");
        let parent = stage(&ws);
        let trial = parent.join("bag-trial-v1-first");
        let owner = parent.join("bag-owner-v1-first");
        let saved = fixture.0.join("saved");
        let review = || store.review_workspace_check(&checkout, "first");
        let check = review().unwrap();
        check
            .reserve_approved()
            .unwrap()
            .release_after_cleanup()
            .unwrap();
        drop(check);
        let next = review().unwrap();
        match change {
            "replace" => {
                fs::rename(&trial, &saved).unwrap();
                directory(&trial);
            }
            "move" => fs::rename(&trial, &saved).unwrap(),
            "mode" => fs::set_permissions(&trial, fs::Permissions::from_mode(0o755)).unwrap(),
            "extra" => write(&trial.join("unknown"), "preserve"),
            "record" => {
                fs::rename(&owner, &saved).unwrap();
                write(&owner, fs::read(&saved).unwrap());
            }
            "alias" => fs::hard_link(&owner, &saved).unwrap(),
            _ => symlink(ws.path(), trial.join(".active")).unwrap(),
        }
        assert!(next.reserve_approved().is_err(), "{change}");
        assert!(review().is_err(), "{change}");
        assert!(owner.exists());
    }
}

#[test]
fn live_rechecks_detect_substitution_without_clearing_recovery_evidence() {
    for change in ["session", "workspace", "marker", "binding", "trial"] {
        let fixture = Fixture::new();
        let (home, checkout) = setup(&fixture);
        let store = SetupStore::open(&home).unwrap();
        let ws = create(&store, &checkout, "first");
        let parent = stage(&ws);
        let trial = parent.join("bag-trial-v1-first");
        let check = store.review_workspace_check(&checkout, "first").unwrap();
        let guard = check.reserve_approved().unwrap();
        let saved = fixture.0.join("saved");
        let marker = trial.join(".active");
        match change {
            "session" => fs::rename(&trial, &saved).unwrap(),
            "workspace" => fs::rename(ws.path(), &saved).unwrap(),
            "marker" => {
                fs::rename(&marker, &saved).unwrap();
                write(&marker, []);
            }
            "binding" => write(&parent.join("bag-owner-v1-first"), [0; 32]),
            _ => write(&parent.join("pending"), "pending"),
        }
        assert!(check.recheck().is_err(), "{change}");
        drop(guard);
        drop(check);
        assert!(marker.exists() || saved.join(".active").exists());
        assert!(store.review_workspace_check(&checkout, "first").is_err());
    }
}

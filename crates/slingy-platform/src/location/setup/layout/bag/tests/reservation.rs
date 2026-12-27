use super::*;
use crate::supervision::{Reservation, ReserveError};
use std::fs::TryLockError;

fn staging(store: &SetupStore<'_>, checkout: &ProjectLocation) -> std::path::PathBuf {
    store
        .home
        .normalized_path()
        .join(store.name(checkout).unwrap())
}

#[test]
fn an_interrupted_trial_stays_blocked_after_the_controller_lock_drops() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let trial = staging(&store, &checkout).join("generation-trial-v1");
    directory(&trial);
    let proposal = review(&store, &checkout);
    let controller = Reservation::acquire(&File::open(&trial).unwrap()).unwrap();
    let current = || store.review_capture(&checkout, CaptureLimits::default(), &RUN);
    assert_eq!(current().unwrap_err(), Error::Busy);
    drop(controller);
    let lock = File::open(&trial).unwrap();
    lock.try_lock().unwrap();
    drop(lock);
    assert_eq!(current().unwrap_err(), Error::Busy);
    assert_eq!(proposal.copy_approved(&RUN).unwrap_err(), Error::Busy);
    assert!(trial.join(".active").is_file());
}

#[test]
fn an_active_reader_blocks_review_and_invalidates_a_previous_decision() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let users = staging(&store, &checkout).join("generation-users-v1");
    directory(&users);
    let proposal = review(&store, &checkout);
    let reader = File::open(users).unwrap();
    reader.try_lock_shared().unwrap();
    assert_eq!(
        store
            .review_capture(&checkout, CaptureLimits::default(), &RUN)
            .unwrap_err(),
        Error::Busy
    );
    assert_eq!(proposal.copy_approved(&RUN).unwrap_err(), Error::Busy);
    drop(reader);
    review(&store, &checkout).copy_approved(&RUN).unwrap();
}

#[test]
fn publication_holds_the_operation_and_both_idle_locks_through_parent_sync() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let parent = staging(&store, &checkout);
    let users = parent.join("generation-users-v1");
    let trial = parent.join("generation-trial-v1");
    directory(&users);
    directory(&trial);
    let proposal = review(&store, &checkout);
    let staging = &proposal.main.staging;
    drop(registry::DirectoryLock::acquire(staging).unwrap());
    let draft = proposal.prepare(&RUN).unwrap();
    let reader = File::open(users).unwrap();
    let session = File::open(&trial).unwrap();
    draft
        .publish_with_sync(&RUN, |dir| {
            assert!(parent.join(&proposal.name).is_dir());
            assert!(matches!(
                registry::DirectoryLock::acquire(staging),
                Err(registry::Issue::Busy)
            ));
            assert!(matches!(
                reader.try_lock_shared(),
                Err(TryLockError::WouldBlock)
            ));
            assert_eq!(
                Reservation::acquire(&session).unwrap_err(),
                ReserveError::Busy
            );
            fsync(dir)
        })
        .unwrap();
    drop(registry::DirectoryLock::acquire(staging).unwrap());
    reader.try_lock_shared().unwrap();
    assert!(!trial.join(".active").exists());
}

#[test]
fn pending_state_or_a_replaced_lease_directory_prevents_publication() {
    for marker in ["pending", ".active", "generation-users-v1"] {
        let root = Fixture::new();
        let (home, checkout) = setup(&root);
        let store = SetupStore::open(&home).unwrap();
        let parent = staging(&store, &checkout);
        let path = parent.join(marker);
        if marker == "generation-users-v1" {
            directory(&path);
        }
        let proposal = review(&store, &checkout);
        let draft = proposal.prepare(&RUN).unwrap();
        if marker == "generation-users-v1" {
            fs::rename(&path, parent.join("moved")).unwrap();
            directory(&path);
        } else {
            write(&path, b"preserve");
        }
        assert!(draft.publish(&RUN).is_err());
        assert!(!parent.join(&proposal.name).exists());
        assert!(path.exists());
    }
}

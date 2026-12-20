use super::*;
use crate::tests::Fixture;
use std::fs;

fn reserve(registry: &mut Registry<'_>) -> u128 {
    let Reservation::Created(id) = registry.reserve().unwrap() else {
        panic!("unexpected existing reservation");
    };
    id
}

#[test]
fn version_one_reservations_remain_readable_without_automatic_upgrade() {
    let home = Fixture::new();
    let project = Fixture::new();
    let state = ProjectLocation::open(&home.0).unwrap();
    let checkout = ProjectLocation::open(&project.0).unwrap();
    let id = reserve(&mut Registry::create(&state, &checkout).unwrap());
    let file = home.0.join(DATABASE);

    // Reproduce the original schema independently of today's reader. Keep
    // the original database inode, storage identity and reservation bytes.
    let db = Connection::open(&file).unwrap();
    db.execute_batch(
        "BEGIN IMMEDIATE;
        ALTER TABLE storage RENAME TO saved_storage;
        CREATE TABLE storage (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    origin BLOB NOT NULL CHECK(length(origin) = 32)
) STRICT;
        INSERT INTO storage SELECT singleton, origin FROM saved_storage;
        DROP TABLE saved_storage;
        CREATE TABLE pending_setup (
    operation BLOB PRIMARY KEY CHECK(length(operation) = 16 AND operation != zeroblob(16)),
    root BLOB UNIQUE NOT NULL CHECK(length(root) = 16),
    path BLOB UNIQUE NOT NULL CHECK(length(path) = 32),
    evidence BLOB NOT NULL CHECK(length(evidence) = 32)
) STRICT;
        INSERT INTO pending_setup SELECT operation, root, path, evidence FROM checkout_setup;
        DROP TABLE main_registration;
        DROP TABLE setup_plan;
        DROP TABLE checkout_ancestor;
        DROP TABLE checkout_setup;
        PRAGMA user_version=1;
        COMMIT;",
    )
    .unwrap();
    drop(db);
    let before = fs::read(&file).unwrap();
    let mut registry = Registry::open(&state, &checkout).unwrap();
    assert_eq!(registry.pending(), Ok(Some(id)));
    assert_eq!(registry.registered(), Ok(None));
    assert_eq!(registry.reserve(), Err(Issue::Legacy));
    drop(registry);
    assert_eq!(
        Registry::open(&state, &checkout).unwrap().pending(),
        Ok(Some(id))
    );
    assert_eq!(fs::read(file).unwrap(), before);
    assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
}

#[test]
fn overlapping_roots_conflict_in_both_orders_but_siblings_can_coexist() {
    for member_first in [false, true] {
        let home = Fixture::new();
        let project = Fixture::new();
        let state = ProjectLocation::open(&home.0).unwrap();
        fs::create_dir(project.0.join("member")).unwrap();
        fs::create_dir(project.0.join("sibling")).unwrap();
        let parent = ProjectLocation::open(&project.0).unwrap();
        let member = ProjectLocation::open(&project.0.join("member")).unwrap();
        let (first, second) = if member_first {
            (&member, &parent)
        } else {
            (&parent, &member)
        };
        let id = reserve(&mut Registry::create(&state, first).unwrap());
        let mut other = Registry::open(&state, second).unwrap();
        assert_eq!(other.reserve(), Err(Issue::Conflict));
        if member_first {
            let sibling = ProjectLocation::open(&project.0.join("sibling")).unwrap();
            let sibling_id = reserve(&mut Registry::open(&state, &sibling).unwrap());
            assert_ne!(sibling_id, id);
        }
        let mut original = Registry::open(&state, first).unwrap();
        assert_eq!(original.reserve(), Ok(Reservation::Existing(id)));
    }
}

#[test]
fn a_missing_ancestor_cannot_reassign_the_member_or_free_its_parent() {
    let home = Fixture::new();
    let project = Fixture::new();
    let state = ProjectLocation::open(&home.0).unwrap();
    fs::create_dir(project.0.join("member")).unwrap();
    let parent = ProjectLocation::open(&project.0).unwrap();
    let member = ProjectLocation::open(&project.0.join("member")).unwrap();
    let mut original = Registry::create(&state, &member).unwrap();
    let id = reserve(&mut original);
    let mut other = Registry::open(&state, &parent).unwrap();
    let db = Connection::open(home.0.join(DATABASE)).unwrap();
    let parent_id = key(&fstat(&parent.project().root).unwrap());
    assert_eq!(
        db.execute(
            "DELETE FROM checkout_ancestor WHERE ancestor=?1 AND operation=?2",
            [parent_id, id.to_le_bytes()],
        )
        .unwrap(),
        1
    );
    // Depending on the directory numbers, the live lookup can encounter
    // a mismatching ancestor or run out of rows first.
    assert!(matches!(
        original.pending(),
        Err(Issue::Invalid | Issue::Conflict)
    ));
    assert!(matches!(
        original.reserve(),
        Err(Issue::Invalid | Issue::Conflict)
    ));
    assert_eq!(other.reserve(), Err(Issue::Invalid));
    for selected in [&member, &parent] {
        assert_eq!(
            Registry::open(&state, selected).unwrap_err(),
            Issue::Invalid
        );
    }
    let count: i64 = db
        .query_row("SELECT count(*) FROM checkout_setup", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn a_duplicate_directory_handle_cannot_extend_the_registry_lock() {
    let home = Fixture::new();
    let project = Fixture::new();
    let state = ProjectLocation::open(&home.0).unwrap();
    let checkout = ProjectLocation::open(&project.0).unwrap();
    let access = Access::acquire(&state, &checkout).unwrap();
    // Simulate the interval between inheritance and close-on-exec.
    let other = access.directory.try_clone().unwrap();
    assert!(matches!(
        Access::acquire(&state, &checkout),
        Err(Issue::Busy)
    ));
    drop(access);
    let _next = Access::acquire(&state, &checkout).unwrap();
    drop(other);
}

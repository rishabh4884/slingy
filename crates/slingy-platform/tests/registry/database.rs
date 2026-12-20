//! Policy on open, recovery and contention in the private registry.
use super::*;
use rusqlite::Connection;

fn private_file(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_busy_writer_or_directory_lock_never_creates_a_second_operation() {
    let f = Fixture::new();
    let state = f.state();
    let checkout = f.checkout();
    let mut registry = Registry::create(&state, &checkout).unwrap();
    let dir = fs::File::open(f.0.join("private-state")).unwrap();
    dir.try_lock().unwrap();
    assert_eq!(registry.pending(), Err(Issue::Busy));
    assert_eq!(registry.reserve(), Err(Issue::Busy));
    dir.unlock().unwrap();
    let db = Connection::open(f.database()).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(registry.reserve(), Err(Issue::Busy));
    assert_eq!(registry.pending(), Ok(None));
    db.execute_batch("ROLLBACK").unwrap();
    let id = reserve_new(&mut registry);
    assert_eq!(registry.reserve(), Ok(Reservation::Existing(id)));
}

#[test]
fn an_incomplete_database_does_not_discard_its_journal() {
    for main in [false, true] {
        let f = Fixture::new();
        let journal = f.0.join("private-state/registry.sqlite3-journal");
        private_file(&journal, b"interrupted setup");
        if main {
            private_file(&f.database(), b"");
        }
        assert!(Registry::open(&f.state(), &f.checkout()).is_err());
        assert!(Registry::create(&f.state(), &f.checkout()).is_err());
        assert_eq!(fs::read(journal).unwrap(), b"interrupted setup");
        assert_eq!(f.database().try_exists().unwrap(), main);
    }
}

#[test]
fn a_foreign_database_is_left_intact() {
    let f = Fixture::new();
    private_file(&f.database(), b"");
    let db = Connection::open(f.database()).unwrap();
    db.execute_batch("CREATE TABLE unrelated(x); INSERT INTO unrelated VALUES(17)")
        .unwrap();
    drop(db);
    let before = fs::read(f.database()).unwrap();
    assert_eq!(
        Registry::open(&f.state(), &f.checkout()).unwrap_err(),
        Issue::Invalid
    );
    assert_eq!(fs::read(f.database()).unwrap(), before);
}

#[test]
fn a_copied_database_and_a_stale_handle_cannot_claim_the_original_id() {
    let f = Fixture::new();
    let state = f.state();
    let checkout = f.checkout();
    let mut registry = Registry::create(&state, &checkout).unwrap();
    let id = reserve_new(&mut registry);
    let saved = f.0.join("previous");
    fs::rename(f.database(), &saved).unwrap();
    fs::copy(&saved, f.database()).unwrap();
    assert_eq!(registry.pending(), Err(Issue::Conflict));
    assert_eq!(registry.reserve(), Err(Issue::Conflict));
    drop(registry);
    assert_eq!(
        Registry::open(&state, &checkout).unwrap_err(),
        Issue::Conflict
    );
    fs::rename(f.database(), f.0.join("copy")).unwrap();
    fs::rename(&saved, f.database()).unwrap();
    assert_eq!(
        Registry::open(&state, &checkout).unwrap().pending(),
        Ok(Some(id))
    );
}

#[test]
fn version_changes_and_unexpected_schema_objects_block_live_and_fresh_handles() {
    for sql in [
        "PRAGMA application_id=1",
        "PRAGMA user_version=2",
        "PRAGMA user_version=2147483647",
        "CREATE TRIGGER unexpected AFTER INSERT ON checkout_setup BEGIN DELETE FROM checkout_setup; END",
    ] {
        let f = Fixture::new();
        let state = f.state();
        let checkout = f.checkout();
        let mut registry = Registry::create(&state, &checkout).unwrap();
        let db = Connection::open(f.database()).unwrap();
        db.execute_batch(sql).unwrap();
        assert_eq!(registry.reserve(), Err(Issue::Invalid));
        assert_eq!(registry.pending(), Err(Issue::Invalid));
        assert_eq!(
            Registry::open(&state, &checkout).unwrap_err(),
            Issue::Invalid
        );
        assert!(
            !db.prepare("SELECT 1 FROM checkout_setup")
                .unwrap()
                .exists([])
                .unwrap()
        );
    }
}

#[test]
fn changed_permissions_and_redirected_sidecars_stop_access() {
    let f = Fixture::new();
    let state = f.state();
    let checkout = f.checkout();
    let mut registry = Registry::create(&state, &checkout).unwrap();
    fs::set_permissions(f.database(), fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(registry.reserve(), Err(Issue::Conflict));
    fs::set_permissions(f.database(), fs::Permissions::from_mode(0o600)).unwrap();
    let target = f.0.join("untouched");
    private_file(&target, b"keep");
    for suffix in ["journal", "wal", "shm"] {
        let path = f.0.join(format!("private-state/{DATABASE}-{suffix}"));
        symlink(&target, &path).unwrap();
        assert_eq!(registry.reserve(), Err(Issue::Conflict));
        assert_eq!(
            Registry::open(&state, &checkout).unwrap_err(),
            Issue::Conflict
        );
        assert_eq!(fs::read_link(&path).unwrap(), target);
        fs::remove_file(&path).unwrap();
    }
    assert_eq!(registry.pending(), Ok(None));
    assert_eq!(fs::read(&target).unwrap(), b"keep");
}

use super::*;
use std::os::unix::fs::symlink;

fn replace(file: &Path) {
    fs::rename(file, file.with_file_name("prior")).unwrap();
    write(file, DEFINITION);
}

fn change_tree(root: &Path, change: &str) {
    let file = root.join(".slingy");
    match change {
        "content" => write(&file, DEFINITION.replace("private", "changed")),
        "identity" => replace(&file),
        "membership" => directory(&root.join("extra")),
        "mode" => fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap(),
        "removed" => fs::rename(file, root.join("other")).unwrap(),
        "symlink" => {
            fs::rename(&file, root.join("other")).unwrap();
            symlink("other", file).unwrap();
        }
        _ => unreachable!(),
    }
}

#[test]
fn approval_cannot_follow_a_changed_source_or_occupied_destination() {
    for change in [
        "content",
        "identity",
        "membership",
        "mode",
        "removed",
        "symlink",
        "occupied",
        "draft",
    ] {
        let root = Fixture::new();
        let (home, checkout) = setup(&root);
        let store = SetupStore::open(&home).unwrap();
        let proposal = review(&store, &checkout);
        let staging = proposal.main.staging.normalized_path();
        let draft = staging.join(&proposal.draft);
        let published = staging.join(&proposal.name);
        match change {
            "occupied" => write(&published, b"existing"),
            "draft" => symlink(checkout.normalized_path(), &draft).unwrap(),
            _ => change_tree(&checkout.normalized_path(), change),
        }
        let error = proposal.copy_approved(&RUN).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("private-project"));
        match change {
            "occupied" => assert_eq!(fs::read(&published).unwrap(), b"existing"),
            "draft" => assert!(draft.is_symlink()),
            _ => assert_eq!(fs::read_dir(staging).unwrap().count(), 0),
        }
    }
}

#[test]
fn changes_to_either_tree_after_copy_block_the_exclusive_move() {
    for (source, change) in [
        (true, "content"),
        (true, "membership"),
        (false, "content"),
        (false, "identity"),
        (false, "membership"),
        (false, "mode"),
        (false, "symlink"),
    ] {
        let root = Fixture::new();
        let (home, checkout) = setup(&root);
        let store = SetupStore::open(&home).unwrap();
        let proposal = review(&store, &checkout);
        let parent = proposal.main.staging.normalized_path();
        let hidden = parent.join(&proposal.draft);
        let draft = proposal.prepare(&RUN).unwrap();
        let target = if source {
            checkout.normalized_path()
        } else {
            hidden.clone()
        };
        change_tree(&target, change);
        assert!(draft.publish(&RUN).is_err());
        assert!(!parent.join(&proposal.name).exists());
        assert!(hidden.exists());
    }
}

#[test]
fn a_replaced_main_staging_or_draft_cannot_redirect_publication() {
    for target in ["main", "staging", "draft"] {
        let root = Fixture::new();
        let (home, checkout) = setup(&root);
        let store = SetupStore::open(&home).unwrap();
        let proposal = review(&store, &checkout);
        let parent = proposal.main.staging.normalized_path();
        let draft = proposal.prepare(&RUN).unwrap();
        let path = match target {
            "main" => checkout.normalized_path(),
            "staging" => parent.clone(),
            _ => parent.join(&proposal.draft),
        };
        let moved = root.0.join("moved");
        fs::rename(&path, &moved).unwrap();
        directory(&path);
        write(&path.join(".slingy"), DEFINITION);
        assert!(draft.publish(&RUN).is_err());
        assert!(!parent.join(&proposal.name).exists());
        assert!(!moved.join(&proposal.name).exists());
        assert_eq!(
            fs::read_to_string(path.join(".slingy")).unwrap(),
            DEFINITION
        );
    }
}

#[test]
fn a_withdrawn_registration_stops_publication_without_a_long_transaction() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let proposal = review(&store, &checkout);
    let draft = proposal.prepare(&RUN).unwrap();
    let db = store.state.normalized_path().join("registry.sqlite3");
    let connection = rusqlite::Connection::open(db).unwrap();
    connection.busy_timeout(std::time::Duration::ZERO).unwrap();
    assert_eq!(
        connection
            .execute("DELETE FROM main_registration", [])
            .unwrap(),
        1
    );
    assert_eq!(draft.publish(&RUN).unwrap_err(), Error::Changed);
    assert!(
        !proposal
            .main
            .staging
            .normalized_path()
            .join(&proposal.name)
            .exists()
    );
}

#[test]
fn review_drop_and_early_cancellation_write_nothing_late_cancellation_preserves_only_a_draft() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let proposal = review(&store, &checkout);
    let parent = proposal.main.staging.normalized_path();
    drop(proposal);
    let stop = AtomicBool::new(true);
    assert_eq!(
        store
            .review_capture(&checkout, CaptureLimits::default(), &stop)
            .unwrap_err(),
        Error::Cancelled
    );
    assert_eq!(
        review(&store, &checkout).copy_approved(&stop).unwrap_err(),
        Error::Cancelled
    );
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
    let proposal = review(&store, &checkout);
    let draft = proposal.prepare(&RUN).unwrap();
    assert_eq!(draft.publish(&stop).unwrap_err(), Error::Cancelled);
    assert!(!parent.join(&proposal.name).exists());
    let hidden = parent.join(&proposal.draft);
    write(&hidden.join(".slingy"), b"partial");
    let retry = review(&store, &checkout).copy_approved(&RUN).unwrap();
    assert_ne!(proposal.id(), retry.id());
    assert_eq!(fs::read(hidden.join(".slingy")).unwrap(), b"partial");
    assert_eq!(
        fs::read_to_string(checkout.normalized_path().join(".slingy")).unwrap(),
        DEFINITION
    );
}

#[test]
fn a_late_collision_preserves_both_trees() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let proposal = review(&store, &checkout);
    let parent = proposal.main.staging.normalized_path();
    let draft = proposal.prepare(&RUN).unwrap();
    let occupied = parent.join(&proposal.name);
    directory(&occupied);
    assert_eq!(draft.publish(&RUN).unwrap_err(), Error::Occupied);
    assert_eq!(fs::read_dir(occupied).unwrap().count(), 0);
    assert!(parent.join(&proposal.draft).join(".slingy").is_file());
}

#[test]
fn lost_sync_or_an_unconfirmed_move_never_returns_a_capture_or_retries() {
    for damage in ["sync", "root", "file", "source", "checkout"] {
        let root = Fixture::new();
        let (home, checkout) = setup(&root);
        let store = SetupStore::open(&home).unwrap();
        let proposal = review(&store, &checkout);
        let parent = proposal.main.staging.normalized_path();
        let name = parent.join(&proposal.name);
        let draft = proposal.prepare(&RUN).unwrap();
        let outcome = draft.publish_with_sync(&RUN, |dir| {
            match damage {
                "sync" => return Err(Errno::IO),
                "root" => fs::set_permissions(&name, fs::Permissions::from_mode(0o755)).unwrap(),
                "file" => change_tree(&name, "content"),
                "source" => change_tree(&checkout.normalized_path(), "content"),
                _ => fs::rename(checkout.normalized_path(), root.0.join("moved")).unwrap(),
            }
            fsync(dir)
        });
        assert_eq!(outcome.unwrap_err(), Error::Uncertain);
        assert!(name.join(".slingy").is_file());
        assert!(!parent.join(&proposal.draft).exists());
    }
}

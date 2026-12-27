use super::*;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

mod fork;

fn named<'a>(
    store: &'a SetupStore<'a>,
    checkout: &'a ProjectLocation,
    name: &str,
) -> Result<WorkspaceProposal<'a>> {
    store.review_workspace(
        checkout,
        name,
        CaptureLimits::default(),
        CaptureMethod::CloneOrCopy,
        &RUN,
    )
}

fn staging(store: &SetupStore<'_>, checkout: &ProjectLocation) -> PathBuf {
    store
        .home
        .normalized_path()
        .join(store.name(checkout).unwrap())
}

#[test]
fn reviews_are_read_only_strict_and_bound_to_one_name() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let parent = staging(&store, &checkout);
    let proposal = |name: &str| named(&store, &checkout, name);
    for bad in [
        "",
        "main",
        "Main",
        "sPace",
        "a.b",
        "a b",
        "a\n",
        "a\0",
        "_x",
        "-x",
        "1",
        "../abc",
        "a/b",
        "é",
        &"z".repeat(49),
    ] {
        let error = proposal(bad).unwrap_err();
        assert_eq!(error, Error::InvalidName);
    }
    for good in ["a", "a-_0", &"z".repeat(48)] {
        let review = proposal(good).unwrap();
        assert_eq!(review.name(), good);
        assert_eq!(format!("{review:?}"), "WorkspaceProposal [private]");
    }
    let cancel = AtomicBool::new(true);
    assert_eq!(
        proposal("drop")
            .unwrap()
            .copy_approved(&cancel)
            .unwrap_err(),
        Error::Cancelled
    );
    assert!(store.workspaces(&checkout).unwrap().is_empty());
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
    let stale = proposal("stale").unwrap();
    write(&checkout.normalized_path().join("late"), "added");
    assert!(stale.copy_approved(&RUN).is_err());
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
    let winner = proposal("first").unwrap();
    let other = proposal("first").unwrap();
    let created = winner.copy_approved(&RUN).unwrap();
    assert_eq!(other.copy_approved(&RUN).unwrap_err(), Error::Occupied);
    assert_eq!(proposal("first").unwrap_err(), Error::Occupied);
    assert!(created.path().join("late").is_file());
}

#[test]
fn independent_edits_survive_reopening_without_registration_or_history_changes() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let main = checkout.normalized_path();
    let db = home.normalized_path().join("registry/registry.sqlite3");
    let registry_before = fs::read(&db).unwrap();
    write(&main.join("a"), "source");
    write(&main.join("b"), "source");
    let created = {
        let store = SetupStore::open(&home).unwrap();
        let plain = review(&store, &checkout);
        let cost = plain.report().space.required_bytes;
        plain.copy_approved(&RUN).unwrap();
        let proposal = named(&store, &checkout, "z_9-x").unwrap();
        let capture = proposal.capture();
        assert_eq!(capture.method(), CaptureMethod::CloneOrCopy);
        assert_eq!(capture.clone_candidates(), 1);
        let report = capture.report();
        assert_eq!(report.space.required_bytes, cost + report.unit_bytes);
        let mut paths = Vec::new();
        capture.visit_entries(|name, _| paths.push(name.to_owned()));
        assert_eq!(paths, [".slingy", "a", "b"]);
        let created = proposal.copy_approved(&RUN).unwrap();
        assert_eq!(format!("{created:?}"), "Workspace [private]");
        let counts = created.transfers().unwrap();
        assert_eq!(counts.cloned_files + counts.copied_files, 3);
        assert_eq!(created.name(), "z_9-x");
        assert_eq!(fs::read_dir(created.path()).unwrap().count(), 3);
        assert_eq!(created.path().metadata().unwrap().mode() & 0o7777, 0o700);
        assert_eq!(
            created
                .path()
                .parent()
                .unwrap()
                .join("complete")
                .metadata()
                .unwrap()
                .mode()
                & 0o7777,
            0o600
        );
        named(&store, &checkout, "a")
            .unwrap()
            .copy_approved(&RUN)
            .unwrap();
        created
    };
    write(&main.join("a"), "main edit");
    write(&created.path().join("b"), "saved");
    write(&created.path().join("complete"), "user file");
    assert_eq!(fs::read(created.path().join("a")).unwrap(), b"source");
    assert_eq!(fs::read(main.join("b")).unwrap(), b"source");
    let reopened = ProjectLocation::open(&home.normalized_path()).unwrap();
    let store = SetupStore::open(&reopened).unwrap();
    let checkout = ProjectLocation::open(&main).unwrap();
    let list = store.workspaces(&checkout).unwrap();
    assert_eq!(
        list.iter().map(Workspace::name).collect::<Vec<_>>(),
        ["a", "z_9-x"]
    );
    assert!(list.iter().all(|entry| entry.transfers().is_none()));
    assert_eq!(list[1].path(), created.path());
    assert_eq!(fs::read(list[0].path().join("b")).unwrap(), b"source");
    assert_eq!(fs::read(list[1].path().join("b")).unwrap(), b"saved");
    assert_eq!(fs::read(db).unwrap(), registry_before);
}

#[test]
fn listing_requires_the_original_private_binding_and_editable_directory() {
    for change in [
        "name",
        "folder",
        "record",
        "content",
        "length",
        "permissions",
        "public_record",
        "record_link",
        "root",
        "alias",
        "link",
        "extra",
    ] {
        let root = Fixture::new();
        let (home, checkout) = setup(&root);
        let store = SetupStore::open(&home).unwrap();
        let created = named(&store, &checkout, "one")
            .unwrap()
            .copy_approved(&RUN)
            .unwrap();
        let files = created.path();
        let slot = files.parent().unwrap();
        let record = slot.join("complete");
        let moved = root.0.join("saved");
        match change {
            "name" => fs::rename(slot, slot.with_file_name("workspace-v1-other")).unwrap(),
            "folder" => {
                fs::rename(slot, &moved).unwrap();
                directory(slot);
                fs::rename(moved.join("files"), files).unwrap();
                fs::rename(moved.join("complete"), &record).unwrap();
            }
            "record" => {
                fs::rename(&record, &moved).unwrap();
                write(&record, fs::read(&moved).unwrap());
            }
            "content" => write(&record, [0; 32]),
            "length" => write(&record, [0; 33]),
            "public_record" => {
                fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).unwrap()
            }
            "record_link" => {
                fs::rename(&record, &moved).unwrap();
                symlink(&moved, &record).unwrap();
            }
            "permissions" => fs::set_permissions(files, fs::Permissions::from_mode(0o750)).unwrap(),
            "root" => {
                fs::rename(files, &moved).unwrap();
                directory(files);
            }
            "alias" => fs::hard_link(&record, &moved).unwrap(),
            "link" => {
                fs::rename(files, &moved).unwrap();
                symlink(&moved, files).unwrap();
            }
            _ => write(&slot.join("extra"), "preserve"),
        }
        assert!(store.workspaces(&checkout).is_err(), "{change}");
        assert_eq!(
            fs::read(checkout.normalized_path().join(".slingy")).unwrap(),
            DEFINITION.as_bytes()
        );
    }
}

#[test]
fn an_uncertain_move_never_completes_or_releases_a_name_for_reuse() {
    for change in ["sync", "main", "copy", "marker", "replace", "cancel"] {
        let root = Fixture::new();
        let (home, checkout) = setup(&root);
        let store = SetupStore::open(&home).unwrap();
        let parent = staging(&store, &checkout);
        let users = parent.join("generation-users-v1");
        directory(&users);
        let proposal = named(&store, &checkout, "mine").unwrap();
        let slot = parent.join(&proposal.capture().name);
        let cancel = AtomicBool::new(false);
        let result = proposal.publish(&cancel, |parent| {
            assert!(slot.join(".pending").is_file());
            assert_eq!(store.workspaces(&checkout).unwrap_err(), Error::Busy);
            assert!(matches!(
                File::open(&users).unwrap().try_lock_shared(),
                Err(fs::TryLockError::WouldBlock)
            ));
            match change {
                "sync" => return Err(Errno::IO),
                "main" => write(&checkout.normalized_path().join("new"), "late"),
                "copy" => write(&slot.join("files/.slingy"), "different"),
                "marker" => write(&slot.join(".pending"), "changed"),
                "replace" => {
                    fs::rename(&slot, root.0.join("reserved")).unwrap();
                    directory(&slot);
                }
                _ => cancel.store(true, Ordering::Release),
            }
            fsync(parent)
        });
        assert_eq!(result.unwrap_err(), Error::Uncertain);
        assert!(!slot.join("complete").exists());
        assert!(store.workspaces(&checkout).is_err());
        assert_eq!(
            named(&store, &checkout, "mine").unwrap_err(),
            Error::Occupied
        );
        assert!(slot.exists());
        assert!(named(&store, &checkout, "another").is_err());
        if change == "copy" {
            fs::rename(slot.join(".pending"), slot.join("complete")).unwrap();
            assert!(store.workspaces(&checkout).is_err());
        }
    }
}

#[test]
fn listing_rejects_a_binding_moved_between_registered_mains() {
    let first = Fixture::new();
    let second = Fixture::new();
    let (home, checkout) = setup(&first);
    let (other_home, other) = setup(&second);
    let store = SetupStore::open(&home).unwrap();
    let another = SetupStore::open(&other_home).unwrap();
    let ws = named(&store, &checkout, "local")
        .unwrap()
        .copy_approved(&RUN)
        .unwrap();
    let slot = ws.path().parent().unwrap();
    fs::rename(
        slot,
        staging(&another, &other).join(slot.file_name().unwrap()),
    )
    .unwrap();
    assert_eq!(another.workspaces(&other).unwrap_err(), Error::Changed);
}

#[test]
fn unsafe_destinations_and_oversized_indexes_fail_closed() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let parent = staging(&store, &checkout);
    let proposal = named(&store, &checkout, "taken").unwrap();
    let slot = parent.join(&proposal.capture().name);
    symlink(checkout.normalized_path(), &slot).unwrap();
    assert_eq!(proposal.copy_approved(&RUN).unwrap_err(), Error::Occupied);
    assert!(store.workspaces(&checkout).is_err());
    assert!(slot.is_symlink());
    for i in 0..256 {
        write(&parent.join(format!("workspace-v1-x{i}")), []);
    }
    assert_eq!(store.workspaces(&checkout).unwrap_err(), Error::Limit);
    assert_eq!(named(&store, &checkout, "free").unwrap_err(), Error::Limit);
}

#[test]
fn an_idle_main_and_intact_bindings_are_required_again_on_approval() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let parent = staging(&store, &checkout);
    let trial = parent.join("generation-trial-v1");
    directory(&trial);
    let first = named(&store, &checkout, "one")
        .unwrap()
        .copy_approved(&RUN)
        .unwrap();
    let second = named(&store, &checkout, "two").unwrap();
    let next = parent.join(&second.capture().name);
    let third = named(&store, &checkout, "three").unwrap();
    let marker = first.path().parent().unwrap().join("complete");
    write(&marker, [1; 32]);
    assert_eq!(second.copy_approved(&RUN).unwrap_err(), Error::Changed);
    assert!(!next.exists());
    write(&trial.join(".active"), b"unresolved");
    assert_eq!(store.workspaces(&checkout).unwrap_err(), Error::Busy);
    assert_eq!(third.copy_approved(&RUN).unwrap_err(), Error::Busy);
    assert_eq!(named(&store, &checkout, "four").unwrap_err(), Error::Busy);
    assert_eq!(fs::read(marker).unwrap(), [1; 32]);
}

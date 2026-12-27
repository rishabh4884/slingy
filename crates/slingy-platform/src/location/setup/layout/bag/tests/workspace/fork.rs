use super::*;
use crate::supervision::ReserveError;

fn fork<'a>(
    store: &'a SetupStore<'a>,
    checkout: &'a ProjectLocation,
) -> Result<WorkspaceProposal<'a>> {
    store.review_workspace_from(
        checkout,
        "source",
        "fork",
        CaptureLimits::default(),
        CaptureMethod::CloneOrCopy,
        &RUN,
    )
}

#[test]
fn fork_uses_current_source_only_and_all_copies_are_independent() {
    let fixture = Fixture::new();
    let (home, checkout) = setup(&fixture);
    let store = SetupStore::open(&home).unwrap();
    let main = checkout.normalized_path();
    write(&main.join("a"), "initial");
    let first = named(&store, &checkout, "source").unwrap();
    assert_eq!(first.source_name(), None);
    let receipt = first.capture().registration().clone();
    let source = first.copy_approved(&RUN).unwrap();
    write(&main.join("a"), "main");
    write(&main.join("unrelated"), "only in Main");
    for name in ["a", "b"] {
        write(&source.path().join(name), [7; 4096]);
        fs::set_permissions(source.path().join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    directory(&source.path().join("empty"));
    let before = fs::read(home.normalized_path().join("registry/registry.sqlite3")).unwrap();
    let proposal = fork(&store, &checkout).unwrap();
    assert_eq!(proposal.source_name(), Some("source"));
    assert_eq!(proposal.name(), "fork");
    assert_eq!(proposal.capture().registration(), &receipt);
    assert_eq!(proposal.capture().clone_candidates(), 1);
    let mut entries = Vec::new();
    proposal
        .capture()
        .visit_entries(|path, _| entries.push(path.to_owned()));
    assert_eq!(entries, [".slingy", "a", "b", "empty"]);
    let created = proposal.copy_approved(&RUN).unwrap();
    let counts = created.transfers().unwrap();
    assert_eq!(counts.cloned_files + counts.copied_files, 3);
    assert!(!created.path().join("unrelated").exists());
    assert!(created.path().join("empty").is_dir());
    let mut inodes = std::collections::BTreeSet::new();
    for path in [source.path(), created.path()] {
        for name in ["a", "b"] {
            let file = path.join(name);
            let m = file.metadata().unwrap();
            assert!(inodes.insert(m.ino()));
            assert_eq!(m.nlink(), 1);
            assert_eq!(fs::read(file).unwrap(), [7; 4096]);
        }
    }
    assert_eq!(
        created.path().join("a").metadata().unwrap().mode() & 0o7777,
        0o700
    );
    write(&source.path().join("a"), "source edit");
    write(&created.path().join("b"), "fork edit");
    assert_eq!(fs::read(created.path().join("a")).unwrap(), [7; 4096]);
    assert_eq!(fs::read(source.path().join("b")).unwrap(), [7; 4096]);
    assert_eq!(fs::read(main.join("a")).unwrap(), b"main");
    assert_eq!(store.workspaces(&checkout).unwrap().len(), 2);
    assert_eq!(
        fs::read(home.normalized_path().join("registry/registry.sqlite3")).unwrap(),
        before
    );
}

#[test]
fn reviews_refuse_missing_invalid_occupied_over_budget_cancelled_and_unsafe_sources() {
    let fixture = Fixture::new();
    let (home, checkout) = setup(&fixture);
    let store = SetupStore::open(&home).unwrap();
    let parent = staging(&store, &checkout);
    let limits = CaptureLimits::default();
    let review = |src: &str, dst: &str, budget| {
        store.review_workspace_from(&checkout, src, dst, budget, CaptureMethod::Copy, &RUN)
    };
    for (src, dst) in [
        ("main", "fork"),
        ("source", "main"),
        ("a", "a"),
        ("../a", "b"),
        ("a", "B"),
    ] {
        assert_eq!(review(src, dst, limits).unwrap_err(), Error::InvalidName);
    }
    assert_eq!(
        fork(&store, &checkout).unwrap_err(),
        Error::UnknownWorkspace
    );
    let source = named(&store, &checkout, "source")
        .unwrap()
        .copy_approved(&RUN)
        .unwrap();
    write(&source.path().join("extra"), "fork only");
    let budget = CaptureLimits {
        max_files: 1,
        ..limits
    };
    assert_eq!(review("source", "fork", budget).unwrap_err(), Error::Limit);
    let stop = AtomicBool::new(true);
    assert_eq!(
        fork(&store, &checkout)
            .unwrap()
            .copy_approved(&stop)
            .unwrap_err(),
        Error::Cancelled
    );
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
    let proposal = review("source", "other", limits).unwrap();
    named(&store, &checkout, "other")
        .unwrap()
        .copy_approved(&RUN)
        .unwrap();
    assert_eq!(proposal.copy_approved(&RUN).unwrap_err(), Error::Occupied);
    assert_eq!(
        review("source", "other", limits).unwrap_err(),
        Error::Occupied
    );
    write(&parent.join("bag-owner-v1-reserved"), "preserve");
    assert_eq!(
        review("source", "reserved", limits).unwrap_err(),
        Error::Occupied
    );
    symlink(checkout.normalized_path(), source.path().join("outside")).unwrap();
    assert!(fork(&store, &checkout).is_err());
}

#[test]
fn a_live_or_interrupted_source_cannot_be_forked() {
    let fixture = Fixture::new();
    let (home, checkout) = setup(&fixture);
    let store = SetupStore::open(&home).unwrap();
    named(&store, &checkout, "source")
        .unwrap()
        .copy_approved(&RUN)
        .unwrap();
    let check = || store.review_workspace_check(&checkout, "source").unwrap();
    let first = check();
    first
        .reserve_approved()
        .unwrap()
        .release_after_cleanup()
        .unwrap();
    drop(first);
    let stale = fork(&store, &checkout).unwrap();
    let busy = fork(&store, &checkout).unwrap();
    let current = check();
    let guard = current.reserve_approved().unwrap();
    assert_eq!(fork(&store, &checkout).unwrap_err(), Error::Busy);
    assert_eq!(busy.copy_approved(&RUN).unwrap_err(), Error::Busy);
    drop(guard);
    drop(current);
    let issue = Error::Reservation(ReserveError::RecoveryRequired);
    assert_eq!(fork(&store, &checkout).unwrap_err(), issue);
    assert_eq!(stale.copy_approved(&RUN).unwrap_err(), issue);
    assert!(
        staging(&store, &checkout)
            .join("bag-trial-v1-source/.active")
            .is_file()
    );
}

#[test]
fn stale_source_edits_and_changes_during_publication_preserve_the_source() {
    for change in ["edit", "root", "late", "record", "cancel"] {
        let fixture = Fixture::new();
        let (home, checkout) = setup(&fixture);
        let store = SetupStore::open(&home).unwrap();
        let source = named(&store, &checkout, "source")
            .unwrap()
            .copy_approved(&RUN)
            .unwrap();
        let file = source.path().join("saved");
        write(&file, "original");
        let proposal = fork(&store, &checkout).unwrap();
        let dest = staging(&store, &checkout).join(&proposal.capture().name);
        if change == "edit" {
            write(&file, "modified");
            assert!(proposal.copy_approved(&RUN).is_err());
            assert!(!dest.exists());
            assert_eq!(fs::read(file).unwrap(), b"modified");
            continue;
        }
        let cancel = AtomicBool::new(false);
        let result = proposal.publish(&cancel, |parent| {
            match change {
                "root" => {
                    fs::rename(source.path(), fixture.0.join("prior")).unwrap();
                    directory(source.path());
                }
                "late" => write(&file, "modified"),
                "record" => write(&source.path().parent().unwrap().join("complete"), [0; 32]),
                _ => cancel.store(true, Ordering::Release),
            }
            fsync(parent)
        });
        assert_eq!(result.unwrap_err(), Error::Uncertain);
        assert!(!dest.join("complete").exists());
        assert!(dest.join(".pending").is_file());
        let saved = if change == "root" {
            fixture.0.join("prior/saved")
        } else {
            file
        };
        let expected = if change == "late" {
            "modified"
        } else {
            "original"
        };
        assert_eq!(fs::read_to_string(saved).unwrap(), expected);
    }
}

use super::super::workspace::read_bound;
use super::*;
use std::os::unix::fs::symlink;

fn create(store: &SetupStore<'_>, checkout: &ProjectLocation) -> Workspace {
    store
        .review_workspace(
            checkout,
            "secret",
            CaptureLimits::default(),
            CaptureMethod::Copy,
            &RUN,
        )
        .unwrap()
        .copy_approved(&RUN)
        .unwrap()
}

fn compare(store: &SetupStore<'_>, checkout: &ProjectLocation) -> Result<WorkspaceDiff> {
    store.diff_workspace(checkout, "secret", CaptureLimits::default(), &RUN)
}

#[test]
fn reports_current_paths_in_byte_order_without_exposing_bytes_or_changing_files() {
    use CaptureEntry::{Directory, File};
    use WorkspaceChange::*;
    let fixture = Fixture::new();
    let (home, checkout) = setup(&fixture);
    let store = SetupStore::open(&home).unwrap();
    let main = checkout.normalized_path();
    let ws = create(&store, &checkout);
    let root = ws.path();
    assert_eq!(
        compare(&store, &checkout).unwrap().counts(),
        DiffCounts::default()
    );

    // Both sides have moved on since creation. Equal new files and mtime
    // differences must not be reported as changes.
    for dir in [&main, root] {
        for name in ["same", "mode", "both", "bytes"] {
            write(&dir.join(name), [0; 3]);
        }
    }
    std::fs::File::open(root.join("same"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    write(&root.join("bytes"), [0, 0xff, 0]);
    write(&root.join("both"), "private");
    for name in ["mode", "both"] {
        fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }
    directory(&root.join("a"));
    directory(&root.join("a/empty"));
    write(&root.join("a-"), "x");
    directory(&main.join("gone"));
    write(&main.join("gone/only"), "x");
    write(&main.join("a"), "x");
    write(&root.join("gone"), "x");
    directory(&main.join("removed"));
    write(&root.join(".hidden"), "x");
    let registry = home.normalized_path().join("registry/registry.sqlite3");
    let record = root.parent().unwrap().join("complete");
    let observed = [&main, root, &root.join("bytes"), &record, &registry];
    let stamps = || {
        observed.map(|p| {
            let m = p.metadata().unwrap();
            (m.ino(), m.size(), m.ctime(), m.ctime_nsec())
        })
    };
    let before = stamps();
    let diff = compare(&store, &checkout).unwrap();
    assert_eq!(before, stamps());
    assert_eq!(format!("{diff:?}"), "WorkspaceDiff [private]");
    assert_eq!(
        diff.counts(),
        DiffCounts {
            added: 3,
            removed: 2,
            modified: 3,
            type_changed: 2
        }
    );
    let mut changes = Vec::new();
    diff.visit_entries(|path, change| changes.push((path.to_owned(), change)));
    let file = File {
        bytes: 1,
        executable: false,
    };
    let expected = [
        (".hidden", Added(file)),
        (
            "a",
            TypeChanged {
                main: file,
                workspace: Directory,
            },
        ),
        ("a-", Added(file)),
        ("a/empty", Added(Directory)),
        (
            "both",
            Modified {
                content: true,
                executable: true,
            },
        ),
        (
            "bytes",
            Modified {
                content: true,
                executable: false,
            },
        ),
        (
            "gone",
            TypeChanged {
                main: Directory,
                workspace: file,
            },
        ),
        ("gone/only", Removed(file)),
        (
            "mode",
            Modified {
                content: false,
                executable: true,
            },
        ),
        ("removed", Removed(Directory)),
    ];
    assert_eq!(
        changes,
        expected.map(|(path, change)| (path.to_owned(), change))
    );
}

#[test]
fn both_trees_are_independently_bounded_and_unsafe_edits_are_refused() {
    for edit_main in [true, false] {
        let fixture = Fixture::new();
        let (home, checkout) = setup(&fixture);
        let store = SetupStore::open(&home).unwrap();
        let ws = create(&store, &checkout);
        let main = checkout.normalized_path();
        let root = if edit_main { &main } else { ws.path() };
        let limited = |budget| store.diff_workspace(&checkout, "secret", budget, &RUN);
        let exact = CaptureLimits {
            max_bytes: DEFINITION.len() as u64,
            reserve_bytes: u64::MAX,
            ..CaptureLimits::default()
        };
        assert_eq!(limited(exact).unwrap().counts(), DiffCounts::default());
        assert_eq!(
            limited(CaptureLimits {
                max_files: usize::MAX,
                ..exact
            })
            .unwrap_err(),
            Error::Limit
        );
        write(&root.join("new"), b"x");
        assert_eq!(limited(exact).unwrap_err(), Error::Limit);
        directory(&root.join("dir"));
        symlink(main.join(".slingy"), root.join("dir/unsafe")).unwrap();
        assert!(compare(&store, &checkout).is_err());
        // A marker at Main's root would first invalidate its registration.
        // Exercise the tree reader's own nested-repository refusal on both.
        directory(&root.join("dir/.git"));
        assert_eq!(compare(&store, &checkout).unwrap_err(), Error::Git);
    }
}

#[test]
fn missing_names_cancellation_pending_trials_and_damaged_records_return_no_results() {
    let fixture = Fixture::new();
    let (home, checkout) = setup(&fixture);
    let store = SetupStore::open(&home).unwrap();
    let issue = |name: &str, stop| {
        store
            .diff_workspace(
                &checkout,
                name,
                CaptureLimits::default(),
                &AtomicBool::new(stop),
            )
            .unwrap_err()
    };
    assert_eq!(issue("../secret", false), Error::InvalidName);
    assert_eq!(issue("main", false), Error::InvalidName);
    let missing = issue("secret", false);
    assert_eq!(missing, Error::UnknownWorkspace);
    assert!(!format!("{missing} {missing:?}").contains("secret"));
    let ws = create(&store, &checkout);
    assert_eq!(issue("secret", true), Error::Cancelled);
    let slot = ws.path().parent().unwrap();
    write(&slot.join("complete"), [0; 32]);
    assert_eq!(issue("secret", false), Error::Changed);
    let trial = slot.parent().unwrap().join("generation-trial-v1");
    directory(&trial);
    write(&trial.join(".active"), "unresolved");
    assert_eq!(issue("secret", false), Error::Busy);
}

#[test]
fn changes_during_the_read_invalidate_the_pinned_binding_or_either_manifest() {
    for damage in ["main", "edited", "root", "record", "membership"] {
        let fixture = Fixture::new();
        let (home, checkout) = setup(&fixture);
        let store = SetupStore::open(&home).unwrap();
        let ws = create(&store, &checkout);
        let result = read_bound(&store, &checkout, "secret", &RUN, |main, workspace| {
            assert_eq!(store.workspaces(&checkout).unwrap_err(), Error::Busy);
            let scan = |dir: &File| {
                tree::review(dir, dir, CaptureLimits::default(), &RUN)
                    .unwrap()
                    .0
            };
            let left = scan(main);
            let right = scan(workspace);
            match damage {
                "main" => write(
                    &checkout.normalized_path().join(".slingy"),
                    DEFINITION.replace("private", "changed"),
                ),
                "edited" => write(
                    &ws.path().join(".slingy"),
                    DEFINITION.replace("private", "changed"),
                ),
                "root" => {
                    fs::rename(ws.path(), fixture.0.join("old")).unwrap();
                    directory(ws.path());
                }
                "record" => write(&ws.path().parent().unwrap().join("complete"), [1; 32]),
                _ => directory(&ws.path().join("added")),
            }
            tree::verify_pair((&left, main), (&right, workspace), &RUN)
        });
        assert!(result.is_err(), "{damage}");
    }
}

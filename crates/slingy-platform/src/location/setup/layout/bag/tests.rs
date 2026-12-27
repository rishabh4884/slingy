use super::*;
use crate::setup::AdoptOutcome;
use crate::tests::Fixture;
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::AtomicBool;

mod change;
mod check;
mod cloning;
mod diff;
mod refusal;
mod reservation;
mod workspace;

const DEFINITION: &str = r#"slingy 1 project "private-project""#;
static RUN: AtomicBool = AtomicBool::new(false);

fn directory(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn setup(root: &Fixture) -> (ProjectLocation, ProjectLocation) {
    let path = root.0.canonicalize().unwrap();
    let project = path.join("main");
    let home = path.join("store");
    for folder in [&project, &home, &home.join("registry")] {
        directory(folder);
    }
    write(&project.join(".slingy"), DEFINITION);
    let home = ProjectLocation::open(&home).unwrap();
    let checkout = ProjectLocation::open(&project).unwrap();
    let store = SetupStore::open(&home).unwrap();
    let adoption = checkout.review_adoption().unwrap();
    let proposal = store.propose_existing(&adoption).unwrap();
    assert!(matches!(
        proposal.approve_registration(),
        Ok(AdoptOutcome::Registered(_))
    ));
    (home, checkout)
}

fn review<'a>(store: &'a SetupStore<'a>, checkout: &'a ProjectLocation) -> CaptureProposal<'a> {
    store
        .review_capture(checkout, CaptureLimits::default(), &RUN)
        .unwrap()
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_local_manifest_lists_exact_reviewed_names_in_component_order() {
    use CaptureEntry::{Directory, File};

    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let main = checkout.normalized_path();
    directory(&main.join("z"));
    directory(&main.join("tools"));
    write(&main.join("tools/job"), b"job");
    fs::set_permissions(main.join("tools/job"), fs::Permissions::from_mode(0o700)).unwrap();
    let proposal = review(&store, &checkout);
    write(&main.join("late"), b"changed");
    let mut entries = Vec::new();
    proposal.visit_entries(|name, entry| entries.push((name.to_owned(), entry)));
    assert_eq!(
        entries,
        vec![
            (
                ".slingy".into(),
                File {
                    bytes: DEFINITION.len() as u64,
                    executable: false
                }
            ),
            ("tools".into(), Directory),
            (
                "tools/job".into(),
                File {
                    bytes: 3,
                    executable: true
                }
            ),
            ("z".into(), Directory),
        ]
    );
    assert!(proposal.copy_approved(&RUN).is_err());
}

#[test]
fn private_copy_preserves_saved_work_and_writes_are_independent_both_ways() {
    use rustix::fs::{Mode, OFlags, openat};
    use std::os::unix::fs::FileExt;

    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let main = checkout.normalized_path();
    let db = store.state.normalized_path().join("registry.sqlite3");
    let registry_before = fs::read(&db).unwrap();
    let data = [0xff; 40_000];
    directory(&main.join("bin"));
    directory(&main.join("empty"));
    write(&main.join("bin/run"), data);
    fs::set_permissions(main.join("bin/run"), fs::Permissions::from_mode(0o755)).unwrap();
    write(&main.join(".hidden"), []);
    let proposal = review(&store, &checkout);
    let id = proposal.id();
    let receipt = proposal.registration().clone();
    let report = proposal.report();
    assert_eq!((report.files, report.directories, report.depth), (3, 2, 2));
    assert_eq!(report.bytes, (DEFINITION.len() + data.len()) as u64);
    assert!(report.space.required_bytes >= report.bytes);
    assert!(report.space.fits());
    assert_eq!(format!("{proposal:?}"), "CaptureProposal [private]");
    let child = proposal.main.staging.normalized_path().join(&proposal.name);
    assert!(!child.exists());
    let capture = proposal.copy_approved(&RUN).unwrap();
    assert_eq!(capture.id(), id);
    assert_eq!(format!("{capture:?}"), "Capture [private]");
    assert_eq!(
        capture.directory().metadata().unwrap().ino(),
        child.metadata().unwrap().ino()
    );
    for (name, mode) in [
        ("", 0o700),
        ("empty", 0o700),
        ("bin", 0o700),
        ("bin/run", 0o700),
        (".slingy", 0o600),
        (".hidden", 0o600),
    ] {
        let source = main.join(name).metadata().unwrap();
        let copied = child.join(name).metadata().unwrap();
        assert_ne!(source.ino(), copied.ino());
        assert_eq!(source.modified().unwrap(), copied.modified().unwrap());
        assert_eq!(copied.mode() & 0o7777, mode);
        if source.is_file() {
            assert_eq!((source.nlink(), copied.nlink()), (1, 1));
            assert_eq!(
                fs::read(main.join(name)).unwrap(),
                fs::read(child.join(name)).unwrap()
            );
        }
    }
    let source = main.join("bin/run");
    let copy = child.join("bin/run");
    File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .write_all_at(b"main", 4094)
        .unwrap();
    assert_eq!(fs::read(&copy).unwrap(), data);
    let before = fs::read(&source).unwrap();
    let bin = openat(
        capture.directory(),
        "bin",
        crate::READ | OFlags::DIRECTORY,
        Mode::empty(),
    )
    .unwrap();
    let writer = openat(
        &bin,
        "run",
        OFlags::WRONLY | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .unwrap();
    File::from(writer).write_all_at(b"copy", 4096).unwrap();
    assert_eq!(&fs::read(&copy).unwrap()[4096..4100], b"copy");
    assert_eq!(fs::read(&source).unwrap(), before);
    assert_eq!(store.registered(&checkout).unwrap(), Some(receipt));
    assert_eq!(fs::read(db).unwrap(), registry_before);
    let later = review(&store, &checkout).copy_approved(&RUN).unwrap();
    assert_ne!(later.id(), id);
    assert_eq!(&fs::read(copy).unwrap()[4096..4100], b"copy");
}

#[test]
fn exact_budgets_include_hidden_files_and_empty_directories() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let path = checkout.normalized_path();
    directory(&path.join("data"));
    directory(&path.join("data/empty"));
    write(&path.join("data/.input"), b"x");
    let exact = CaptureLimits {
        max_files: 2,
        max_directories: 2,
        max_bytes: DEFINITION.len() as u64 + 1,
        max_depth: 2,
        reserve_bytes: 123,
    };
    let inspect = |limits| store.review_capture(&checkout, limits, &RUN);
    for limits in [
        CaptureLimits {
            max_files: 1,
            ..exact
        },
        CaptureLimits {
            max_directories: 1,
            ..exact
        },
        CaptureLimits {
            max_depth: 1,
            ..exact
        },
        CaptureLimits {
            max_bytes: exact.max_bytes - 1,
            ..exact
        },
        CaptureLimits {
            max_depth: usize::MAX,
            ..exact
        },
        CaptureLimits {
            max_files: usize::MAX,
            ..exact
        },
        CaptureLimits {
            max_bytes: u64::MAX,
            ..exact
        },
    ] {
        assert_eq!(inspect(limits).unwrap_err(), Error::Limit);
    }
    let proposal = inspect(exact).unwrap();
    let report = proposal.report();
    assert_eq!(report.bytes, exact.max_bytes);
    assert_eq!(report.space.required_bytes, report.unit_bytes * 2 + 123);
    proposal.copy_approved(&RUN).unwrap();
}

#[test]
fn an_unaffordable_copy_is_reviewable_but_creates_nothing() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let with_reserve = |reserve_bytes| {
        store.review_capture(
            &checkout,
            CaptureLimits {
                reserve_bytes,
                ..CaptureLimits::default()
            },
            &RUN,
        )
    };
    assert_eq!(with_reserve(u64::MAX).unwrap_err(), Error::Capacity);
    let proposal = with_reserve(1 << 62).unwrap();
    assert!(!proposal.report().space.fits());
    let staging = proposal.main.staging.normalized_path();
    assert!(matches!(
        proposal.copy_approved(&RUN),
        Err(Error::Shortfall(_))
    ));
    assert_eq!(fs::read_dir(staging).unwrap().count(), 0);
}

#[test]
fn no_registration_or_an_unrecovered_registry_cannot_authorise_capture() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    directory(&root.0.join("other"));
    let other = ProjectLocation::open(&root.0.join("other")).unwrap();
    assert_eq!(
        store
            .review_capture(&other, CaptureLimits::default(), &RUN)
            .unwrap_err(),
        Error::Unregistered
    );
    let journal = store
        .state
        .normalized_path()
        .join("registry.sqlite3-journal");
    write(&journal, b"unrecovered");
    assert!(
        store
            .review_capture(&checkout, CaptureLimits::default(), &RUN)
            .is_err()
    );
    assert_eq!(fs::read(journal).unwrap(), b"unrecovered");
}

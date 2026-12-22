//! Only a newly verified private candidate may acquire the requested name.
use super::{Fixture, LIMITS, SHARED, stage};
use slingy_platform::staging::{ExtractionTarget, review_extraction};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::sync::atomic::AtomicBool;

fn parent(fixture: &Fixture) -> File {
    File::open(fixture.0.join("scratch")).unwrap()
}

fn target(parent: &File) -> ExtractionTarget<'_> {
    ExtractionTarget {
        parent,
        name: "next",
        reserved: &["bin/python", "bin/launcher"],
        max_directories: 32,
        reserve_bytes: 4096,
    }
}

fn check_private(path: &Path, files: &mut usize, directories: &mut usize) {
    let info = path.symlink_metadata().unwrap();
    if info.is_dir() {
        assert_eq!(info.mode() & 0o7777, 0o700);
        *directories += 1;
        for child in fs::read_dir(path).unwrap() {
            check_private(&child.unwrap().path(), files, directories);
        }
    } else {
        assert!(info.is_file());
        assert_eq!(info.mode() & 0o7777, 0o400);
        assert_eq!(info.nlink(), 1);
        *files += 1;
    }
}

#[test]
fn extract_the_reviewed_tree_without_activating_scripts_or_moving_the_input_cursor() {
    let (first, mut a, original) = stage("one", "1", &["shared/a.py", "empty/"]);
    let (second, b, _) = stage(
        "two",
        "1",
        &[
            "two-1.data/platlib/shared/b.py",
            "two-1.data/scripts/tool",
            "two-1.data/headers/api.h",
            "two-1.data/data/share/example",
        ],
    );
    a.read_exact(&mut [0; 5]).unwrap();
    let wheels = [&a, &b];
    let dir = parent(&first);
    let review = || review_extraction(&wheels, LIMITS, SHARED, target(&dir)).unwrap();
    let proposal = review();
    let expected = proposal.report().clone();
    assert_eq!(proposal.space().reserve_bytes, 4096);
    first.check();
    let report = proposal.extract_approved(&AtomicBool::new(false)).unwrap();
    assert_eq!(report, expected);
    let root = first.0.join("scratch/next");
    let (mut files, mut directories) = (0, 0);
    check_private(&root, &mut files, &mut directories);
    assert_eq!((files, directories), (report.files, report.directories + 1));
    for relative in [
        "lib/site/shared/a.py",
        "lib/site/shared/b.py",
        "bin/tool",
        "include/pkg/api.h",
        "share/example",
    ] {
        assert_eq!(fs::read(root.join(relative)).unwrap(), b"payload\n");
    }
    assert_eq!(
        fs::read_dir(root.join("lib/site/empty")).unwrap().count(),
        0
    );
    assert_eq!(
        fs::read(root.join("lib/site/one-1.dist-info/METADATA")).unwrap(),
        b"Metadata-Version: 2.1\nName: one\nVersion: 1\n"
    );
    assert_eq!(review().verify_existing_approved().unwrap(), report);
    assert!(review().extract_approved(&AtomicBool::new(false)).is_err());
    assert_eq!(fs::read_dir(first.0.join("scratch")).unwrap().count(), 2);
    second.check();
    let mut rest = vec![];
    a.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, original[5..]);
}

#[test]
fn deny_unsafe_names_reserved_paths_and_excess_implicit_directories_before_writing() {
    let (fixture, wheel, _) = stage("pkg", "1", &["a/b/c.py", "pkg-1.data/scripts/tool"]);
    let wheels = [&wheel];
    let dir = parent(&fixture);
    let mut options = target(&dir);
    for name in [
        "", ".", "..", "../other", "a/b", "/root", ".part", "a\\b", "a\0b",
    ] {
        assert!(
            review_extraction(
                &wheels,
                LIMITS,
                SHARED,
                ExtractionTarget { name, ..options }
            )
            .is_err()
        );
    }
    let proposal = review_extraction(&wheels, LIMITS, SHARED, options).unwrap();
    options.max_directories = proposal.report().directories - 1;
    assert!(review_extraction(&wheels, LIMITS, SHARED, options).is_err());
    for reserved in [
        "bin/tool",
        "BIN/Tool",
        "lib/site/a",
        "lib/site/a/b/c.py/child",
    ] {
        let blocked = ExtractionTarget {
            reserved: &[reserved],
            ..target(&dir)
        };
        assert!(review_extraction(&wheels, LIMITS, SHARED, blocked).is_err());
    }
    assert!(proposal.extract_approved(&AtomicBool::new(true)).is_err());
    fixture.check();
}

#[test]
fn recheck_parent_privacy_and_never_replace_a_new_destination() {
    let (fixture, wheel, _) = stage("one", "1", &["tool.py"]);
    let wheels = [&wheel];
    let dir = parent(&fixture);
    let review = || review_extraction(&wheels, LIMITS, SHARED, target(&dir));
    let proposal = review().unwrap();
    dir.set_permissions(fs::Permissions::from_mode(0o750))
        .unwrap();
    assert!(proposal.extract_approved(&AtomicBool::new(false)).is_err());
    assert!(review().is_err());
    fixture.check();
    dir.set_permissions(fs::Permissions::from_mode(0o700))
        .unwrap();

    let occupied = fixture.0.join("scratch/next");
    let proposal = review().unwrap();
    fs::write(&occupied, b"existing").unwrap();
    assert!(proposal.extract_approved(&AtomicBool::new(false)).is_err());
    assert_eq!(fs::read(&occupied).unwrap(), b"existing");
    fs::remove_file(&occupied).unwrap();
    let proposal = review().unwrap();
    let outside = fixture.0.join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, &occupied).unwrap();
    assert!(proposal.extract_approved(&AtomicBool::new(false)).is_err());
    assert_eq!(fs::read_link(&occupied).unwrap(), outside);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    fs::remove_file(&occupied).unwrap();
    let proposal = review().unwrap();
    fs::create_dir(&occupied).unwrap();
    assert!(proposal.extract_approved(&AtomicBool::new(false)).is_err());
    assert_eq!(fs::read_dir(&occupied).unwrap().count(), 0);
}

#[test]
fn a_deficit_refuses_the_whole_set_before_even_creating_a_draft() {
    use slingy_platform::staging::ExtractionError;
    let (fixture, wheel, _) = stage("one", "1", &["canary.py"]);
    let wheels = [&wheel];
    let dir = parent(&fixture);
    let mut options = target(&dir);
    let plan = review_extraction(&wheels, LIMITS, SHARED, options).unwrap();
    options.reserve_bytes = u64::MAX - plan.space().rounded_file_bytes;
    let short = review_extraction(&wheels, LIMITS, SHARED, options).unwrap();
    assert!(short.space().shortfall_bytes() > 0);
    assert_eq!(
        short.extract_approved(&AtomicBool::new(false)),
        Err(ExtractionError::Shortfall)
    );
    fixture.check();
}

#[test]
fn recovery_detects_drift_and_never_repairs_or_follows_links() {
    let (fixture, wheel, _) = stage("one", "1", &["canary.py"]);
    let wheels = [&wheel];
    let dir = parent(&fixture);
    let review = || review_extraction(&wheels, LIMITS, SHARED, target(&dir)).unwrap();
    review().extract_approved(&AtomicBool::new(false)).unwrap();
    let verify = || review().verify_existing_approved();
    let root = fixture.0.join("scratch/next");
    let module = root.join("lib/site/canary.py");
    let extra = root.join("extra");
    fs::write(&extra, b"unknown").unwrap();
    assert!(verify().is_err());
    assert_eq!(fs::read(&extra).unwrap(), b"unknown");
    fs::remove_file(&extra).unwrap();

    let outside = fixture.0.join("copy");
    fs::rename(&module, &outside).unwrap();
    assert!(verify().is_err());
    assert!(!module.try_exists().unwrap());
    for link in [symlink::<&Path, &Path>, fs::hard_link::<&Path, &Path>] {
        link(&outside, &module).unwrap();
        assert!(verify().is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"payload\n");
        fs::remove_file(&module).unwrap();
    }
    fs::write(&module, b"changed\n").unwrap();
    fs::set_permissions(&module, fs::Permissions::from_mode(0o400)).unwrap();
    let error = verify().unwrap_err();
    assert!(!format!("{error:?} {error}").contains("canary"));
    assert_eq!(fs::read(&module).unwrap(), b"changed\n");
}

#[test]
fn verify_the_deepest_allowed_prefix_and_refuse_a_linked_parent() {
    // Two library components, 125 directories and one file.
    let deep = "d/".repeat(125) + "end";
    let (fixture, wheel, _) = stage("one", "1", &[&deep]);
    let wheels = [&wheel];
    let dir = parent(&fixture);
    let options = ExtractionTarget {
        max_directories: 140,
        ..target(&dir)
    };
    let review = || review_extraction(&wheels, LIMITS, SHARED, options).unwrap();
    review().extract_approved(&AtomicBool::new(false)).unwrap();
    review().verify_existing_approved().unwrap();
    let root = fixture.0.join("scratch/next/lib/site");
    let moved = fixture.0.join("moved");
    fs::rename(root.join("d"), &moved).unwrap();
    symlink(&moved, root.join("d")).unwrap();
    assert!(review().verify_existing_approved().is_err());
    assert_eq!(fs::read(root.join(&deep)).unwrap(), b"payload\n");
}

#[test]
fn recovery_requires_the_exact_manifest_including_its_own_bytes() {
    let (fixture, wheel, _) = stage("one", "1", &["module.py"]);
    let wheels = [&wheel];
    let dir = parent(&fixture);
    let review = || review_extraction(&wheels, LIMITS, SHARED, target(&dir)).unwrap();
    review().extract_approved(&AtomicBool::new(false)).unwrap();
    let record = fixture
        .0
        .join("scratch/next/lib/site/one-1.dist-info/RECORD");
    let mut edited = fs::read(&record).unwrap();
    edited[0] ^= 1;
    fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&record, &edited).unwrap();
    fs::set_permissions(&record, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(review().verify_existing_approved().is_err());
    assert_eq!(fs::read(&record).unwrap(), edited);
}

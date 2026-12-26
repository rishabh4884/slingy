//! A registered Main selects two private copies after the source library is gone.
use super::{Fixture, LIMITS, SHARED, build_release};
use sha2::{Digest, Sha256};
use slingy_core::inspection::plan::{Request, WheelKey};
use slingy_platform::ProjectLocation;
use slingy_platform::setup::{AdoptOutcome, SetupStore, StagedBuilds, WheelPreparationError};
use slingy_platform::staging::{ExtractionError, ExtractionTarget};
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::AtomicBool;

#[path = "registered/generations.rs"]
mod generations;

const FIRST: WheelKey<'static> = WheelKey {
    packages: "deps",
    row: 1,
    wheel: 1,
};
const SECOND: WheelKey<'static> = WheelKey { row: 2, ..FIRST };

fn private(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn registered(check: impl FnOnce(&Path, &SetupStore<'_>, &ProjectLocation, &ProjectLocation)) {
    let fixture = Fixture::new();
    let root = fixture.0.canonicalize().unwrap();
    for child in [
        "checkout",
        "state",
        "state/registry",
        "library",
        "candidates",
    ] {
        private(&root.join(child));
    }
    let project = root.join("checkout");
    fs::write(
        project.join(".slingy"),
        r#"slingy 1 project "test"
runtime py { using "cpython" version "3.12" }
packages deps { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
task job { using @deps run @py "job.py" }
check score { for @job expect metric "quality" { minimum 10 } timeout 1m }"#,
    )
    .unwrap();
    fs::write(project.join("job.py"), "pass").unwrap();
    fs::write(
        project.join("pyproject.toml"),
        "project.dependencies=['one', 'two']",
    )
    .unwrap();
    let mut lock = String::new();
    let mut sources = Vec::new();
    for (key, name, module) in [
        (FIRST, "one", "shared/a.py"),
        (SECOND, "two", "two-1.data/platlib/shared/b.py"),
    ] {
        let bytes = build_release(name, "1", &[module], true, "py3-none-any");
        let filename = format!("{name}-1-py3-none-any.whl");
        let mut digest = String::new();
        for byte in Sha256::digest(&bytes) {
            write!(&mut digest, "{byte:02x}").unwrap();
        }
        writeln!(
            lock,
            "[[package]]\nname='{name}'\nversion='1'\n\
             wheels=[{{filename='{filename}',size={},hash='sha256:{digest}'}}]",
            bytes.len(),
        )
        .unwrap();
        let path = root.join("library").join(&filename);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        sources.push((key, filename));
    }
    fs::write(project.join("uv.lock"), lock).unwrap();
    let home = ProjectLocation::open(&root.join("state")).unwrap();
    let checkout = ProjectLocation::open(&project).unwrap();
    let store = SetupStore::open(&home).unwrap();
    let adoption = checkout.review_adoption().unwrap();
    let AdoptOutcome::Registered(receipt) = store
        .propose_existing(&adoption)
        .unwrap()
        .approve_registration()
        .unwrap()
    else {
        panic!("expected a fresh Main");
    };
    let library = ProjectLocation::open(&root.join("library")).unwrap();
    for (key, filename) in sources {
        store
            .review_wheel(&checkout, Request::default(), key, LIMITS.max_archive_bytes)
            .unwrap()
            .review_local_file(&library, &filename)
            .unwrap()
            .retain_approved()
            .unwrap();
        fs::remove_file(root.join("library").join(filename)).unwrap();
    }
    drop(library);
    fs::remove_dir(root.join("library")).unwrap();
    let parent = ProjectLocation::open(&root.join("candidates")).unwrap();
    check(&root, &store, &checkout, &parent);
    assert_eq!(store.registered(&checkout).unwrap(), Some(receipt));
}

fn stage<'a>(store: &'a SetupStore<'a>, checkout: &'a ProjectLocation) -> StagedBuilds<'a> {
    store
        .review_offline_wheels(checkout, Request::default(), LIMITS.max_archive_bytes)
        .unwrap()
        .select_builds(&[SECOND, FIRST])
        .unwrap()
        .stage_approved()
        .unwrap()
}

fn target(parent: &ProjectLocation) -> ExtractionTarget<'_, ProjectLocation> {
    ExtractionTarget {
        parent,
        name: "next",
        reserved: &["bin/python"],
        max_directories: 32,
        reserve_bytes: 4096,
    }
}

#[test]
fn verify_the_whole_candidate_from_fresh_private_copies_and_refuse_drift() {
    registered(|root, store, checkout, parent| {
        let target = target(parent);
        let dest = root.join("candidates/next");
        let builds = stage(store, checkout);
        let proposal = builds.review_extraction(LIMITS, SHARED, target).unwrap();
        assert_eq!(proposal.report().files, 8);
        assert_eq!(proposal.space().reserve_bytes, 4096);
        assert!(!dest.try_exists().unwrap());
        let report = proposal.extract_approved(&AtomicBool::new(false)).unwrap();
        drop(builds);
        let modules = dest.join("lib/site/shared");
        for name in ["a.py", "b.py"] {
            assert_eq!(fs::read(modules.join(name)).unwrap(), b"payload\n");
        }
        let verify = || {
            stage(store, checkout)
                .review_extraction(LIMITS, SHARED, target)
                .unwrap()
                .verify_existing_approved()
        };
        assert_eq!(verify().unwrap(), report);
        let changed = modules.join("b.py");
        fs::set_permissions(&changed, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&changed, b"changed\n").unwrap();
        fs::set_permissions(&changed, fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(
            verify(),
            Err(WheelPreparationError::Extraction(ExtractionError::Changed))
        );
        assert_eq!(fs::read(changed).unwrap(), b"changed\n");
    });
}

#[test]
fn a_changed_task_or_replaced_parent_stops_an_approved_extraction() {
    registered(|root, store, checkout, parent| {
        let dir = root.join("candidates");
        let target = target(parent);
        let builds = stage(store, checkout);
        let stale = builds.review_extraction(LIMITS, SHARED, target).unwrap();
        fs::write(root.join("checkout/job.py"), "None").unwrap();
        assert_eq!(
            stale.extract_approved(&AtomicBool::new(false)),
            Err(WheelPreparationError::Changed)
        );
        assert!(builds.review_extraction(LIMITS, SHARED, target).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

        let fresh = stage(store, checkout);
        let proposal = fresh.review_extraction(LIMITS, SHARED, target).unwrap();
        let moved = root.join("moved");
        fs::rename(&dir, &moved).unwrap();
        private(&dir);
        assert!(proposal.extract_approved(&AtomicBool::new(false)).is_err());
        for path in [dir, moved] {
            assert_eq!(fs::read_dir(path).unwrap().count(), 0);
        }
    });
}

#[test]
fn private_subdirectories_of_main_and_storage_are_not_candidate_roots() {
    registered(|root, store, checkout, parent| {
        let builds = stage(store, checkout);
        for name in ["checkout", "state"] {
            let child = root.join(name).join("private");
            private(&child);
            let location = ProjectLocation::open(&child).unwrap();
            assert_eq!(
                builds
                    .review_extraction(LIMITS, SHARED, target(&location))
                    .unwrap_err(),
                WheelPreparationError::Extraction(ExtractionError::Target)
            );
            assert_eq!(fs::read_dir(child).unwrap().count(), 0);
        }
        assert!(
            builds
                .review_extraction(LIMITS, SHARED, target(parent))
                .is_ok()
        );
    });
}

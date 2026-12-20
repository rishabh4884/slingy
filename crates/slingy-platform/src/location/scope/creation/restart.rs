//! Run the writer and each observer in separate processes. A forced exit
//! skips Rust destructors. These tests do not simulate lost disk writes.
use super::*;
use crate::recovery::recheck_definition;
use crate::registry::{self, Registry, Reservation};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::process::{self, Command};

const ROLE: &str = "SLINGY_TEST_CREATION_ROLE";
const STOP: i32 = 81;
// A mistyped filter would also produce exit code zero.
const OBSERVED: i32 = 82;

fn worker(step: &str) -> ! {
    let cwd = std::env::current_dir().unwrap();
    let repo = cwd.join("checkout");
    let private = cwd.join("private");
    let state = cwd.join("state");
    if let Some(expected) = step.strip_prefix("observe-") {
        let checkout = ProjectLocation::open(&repo).unwrap();
        let storage = ProjectLocation::open(&state).unwrap();
        // The observer learns the operation ID only from the registry.
        let pending = Registry::open(&storage, &checkout).unwrap().pending();
        if expected == "moved" {
            assert_eq!(pending, Err(registry::Issue::Conflict));
            process::exit(OBSERVED);
        }
        let operation = pending.unwrap().expect("lost the pending reservation");
        let staging = ProjectLocation::open(&private).unwrap();
        let placement = observe_definition(&checkout, &staging, operation);
        assert_eq!(
            placement,
            match expected {
                "pending" | "staged-drift" => Ok(Placement::Staged),
                "present" | "lock-drift" | "source-drift" | "unrelated" =>
                    Ok(Placement::InCheckout),
                "conflict" => Err(Issue::Conflict),
                "missing" => Err(Issue::Missing),
                "reserved" | "no-record" => Err(Issue::NoRecord),
                "partial" => Err(Issue::InvalidRecord),
                _ => panic!("unknown observation"),
            }
        );
        let rechecked = recheck_definition(&checkout, &staging, operation);
        assert_eq!(
            rechecked,
            placement.map(|placement| SetupEvidence {
                placement,
                inputs: if expected.ends_with("-drift") {
                    InputStatus::ChangedOrUnavailable
                } else {
                    InputStatus::Match
                },
            })
        );
        process::exit(OBSERVED);
    }

    // A worker can only write into the fresh directories it creates.
    for path in [&repo, &private, &state] {
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    fs::write(repo.join("pyproject.toml"), MANIFEST).unwrap();
    fs::write(repo.join("uv.lock"), LOCK).unwrap();
    fs::write(repo.join("main.py"), "import helper\n").unwrap();
    fs::write(repo.join("helper.py"), "setting = 'canary-one'\n").unwrap();
    // Start with a different, verified spelling than either observer.
    let checkout = ProjectLocation::open(&private.join("../checkout/.")).unwrap();
    let review = checkout.review_adoption().unwrap();
    let storage = ProjectLocation::open(&state).unwrap();
    let mut registry = Registry::create(&storage, &checkout).unwrap();
    let Reservation::Created(operation) = registry.reserve().unwrap() else {
        panic!("fresh checkout already reserved");
    };
    if step == "reserved" {
        process::exit(STOP);
    }
    drop(registry);
    let staging = Fixture(private);
    let result = publish_reserved(
        &review,
        &staging,
        operation,
        || {
            if step == "before" {
                process::exit(STOP);
            }
        },
        || {
            if step == "after" {
                process::exit(STOP);
            }
        },
    );
    assert_eq!(step, "synced");
    assert_eq!(result, Outcome::Created);
    process::exit(STOP);
}

fn child(root: &Fixture, role: &str, code: i32) {
    let result = Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env(ROLE, role)
        .current_dir(&root.0)
        .args([
            "--exact",
            "location::scope::creation::restart::interrupt_and_observe_twice",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(code), "{role}: {result:?}");
}

fn snapshot(root: &Fixture) -> Vec<(String, u64, Vec<u8>)> {
    let mut entries = vec![];
    for dir in ["checkout", "private", "state", "moved"] {
        let path = root.0.join(dir);
        if !path.try_exists().unwrap() {
            continue;
        }
        for entry in fs::read_dir(&path).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{dir}/{}", entry.file_name().to_str().unwrap());
            let info = entry.metadata().unwrap();
            entries.push((name, info.ino(), fs::read(entry.path()).unwrap()));
        }
    }
    entries.sort();
    entries
}

#[test]
fn interrupt_and_observe_twice() {
    if let Ok(role) = std::env::var(ROLE) {
        worker(&role);
    }
    for (stop, expected) in [
        ("reserved", "reserved"),
        ("before", "pending"),
        ("after", "present"),
        ("synced", "present"),
        ("before", "conflict"),
        ("after", "conflict"),
        ("after", "missing"),
        ("after", "moved"),
        ("before", "no-record"),
        ("before", "partial"),
        ("before", "staged-drift"),
        ("after", "lock-drift"),
        ("after", "source-drift"),
        ("after", "unrelated"),
    ] {
        let root = Fixture::new();
        child(&root, stop, STOP);
        let repo = root.0.join("checkout");
        let installed = repo.join(NAME);
        match expected {
            "reserved" => {
                assert!(!installed.try_exists().unwrap());
                assert_eq!(fs::read_dir(root.0.join("private")).unwrap().count(), 0);
            }
            // A new editor file or a third version must survive every retry.
            "conflict" => fs::write(&installed, b"developer edit").unwrap(),
            "missing" => fs::remove_file(&installed).unwrap(),
            "lock-drift" | "staged-drift" => {
                fs::write(repo.join("uv.lock"), LOCK.replace("one", "two")).unwrap()
            }
            "source-drift" => {
                fs::write(repo.join("helper.py"), "setting = 'canary-two'\n").unwrap()
            }
            "unrelated" => fs::write(repo.join("notes"), "editor notes").unwrap(),
            "no-record" => fs::remove_file(root.0.join("private/intent")).unwrap(),
            "partial" => fs::OpenOptions::new()
                .write(true)
                .open(root.0.join("private/intent"))
                .unwrap()
                .set_len(12)
                .unwrap(),
            "moved" => {
                let moved = root.0.join("moved");
                fs::rename(&repo, &moved).unwrap();
                fs::create_dir(&repo).unwrap();
                fs::copy(moved.join(NAME), &installed).unwrap();
            }
            _ => {}
        }
        let before = snapshot(&root);
        for _ in 0..2 {
            child(&root, &format!("observe-{expected}"), OBSERVED);
            assert_eq!(snapshot(&root), before);
        }
    }
}

//! Installation experiment confined to trusted, disposable directories.
//! No write entry point is compiled into the CLI. The harness owns staging
//! exclusively and controls every concurrent edit. It has no crash journal.
#[path = "../../../tests/support/git.rs"]
mod commands;

use super::{AdoptionReview, ProjectLocation};
use crate::tests::Fixture;
use crate::{ReadError, RootRelationship, check_unchanged};
use commands::{git, init};
use rustix::fs::{Mode, OFlags, RenameFlags, fstat, openat, renameat_with};
use rustix::io::Errno;
use slingy_core::git::ObjectFormat;
use slingy_core::inspection::adoption::DefinitionAction;
use slingy_core::inspection::{Action, inspect};
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

const NAME: &str = ".slingy";
const PENDING: &str = "pending";
const MANIFEST: &str =
    "[project]\nname='working'\nrequires-python='>=3.11'\ndependencies=['reader']";
const LOCK: &str =
    "[[package]]\nname='reader'\nversion='1'\nsource={registry='https://canary-one.invalid'}";

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Stale,
    Occupied,
    Created,
    // The move succeeded. Never treat a failed check as permission to
    // delete the destination or retry blindly.
    InspectDestination,
}

// Each test supplies a fresh private staging root on the same volume.
// A failed attempt leaves the staged bytes for inspection by the harness.
fn publish(
    review: &AdoptionReview<'_>,
    scratch: &Fixture,
    before_move: impl FnOnce(),
    after_move: impl FnOnce(),
) -> Outcome {
    let staging = ProjectLocation::open(&scratch.0).unwrap();
    let selected = review.location;
    let source = staging.project();
    let destination = selected.project();
    if selected.relationship(&staging) != Ok(RootRelationship::Separate)
        || source.device != destination.device
    {
        return Outcome::Stale;
    }
    let Some(draft) = review.adoption().draft.as_ref() else {
        return Outcome::Stale;
    };
    assert_eq!(draft.path, NAME);
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut file =
        File::from(openat(&source.root, PENDING, flags, Mode::RUSR | Mode::WUSR).unwrap());
    file.write_all(draft.text.as_bytes()).unwrap();
    file.sync_all().unwrap();
    let held = fstat(&file).unwrap();
    // Keep the created inode pinned across rename and post-move checks.
    assert_eq!(
        source.read(PENDING, draft.text.len()).unwrap().as_ref(),
        Some(&draft.text)
    );
    // The harness owns these two small fixture files. Measure them before
    // the final review to catch an update in the move window. A general
    // installer would need evidence for all approved inputs and exclusions.
    let inputs = || ["pyproject.toml", "uv.lock"].map(|path| destination.revision(path, 1024));
    let before = inputs();
    assert!(
        before
            .iter()
            .all(|revision| matches!(revision, Ok(Some(_))))
    );
    if review.recheck_draft() != Ok(draft) || staging.recheck().is_err() {
        return Outcome::Stale;
    }
    let pending = source.lookup(PENDING).unwrap().unwrap();
    check_unchanged(&held, &pending.info).unwrap();
    before_move();
    match renameat_with(
        &source.root,
        PENDING,
        &destination.root,
        NAME,
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => {}
        Err(Errno::EXIST) => return Outcome::Occupied,
        Err(error) => panic!("exclusive rename failed in test fixture: {error}"),
    }
    after_move();
    let original = (source.device, held.st_ino);
    if selected.recheck().is_err()
        || selected.boundary(".git") != review.git
        || destination.identity(NAME) != Ok(Some(original))
        || !matches!(destination.read(NAME, draft.text.len()), Ok(Some(text)) if text == draft.text)
        || destination.identity(NAME) != Ok(Some(original))
        || inputs() != before
        || selected.recheck().is_err()
    {
        return Outcome::InspectDestination;
    }
    Outcome::Created
}

fn project() -> Fixture {
    let root = Fixture::new();
    fs::write(root.0.join("pyproject.toml"), MANIFEST).unwrap();
    fs::write(root.0.join("uv.lock"), LOCK).unwrap();
    root
}

#[test]
fn a_changed_hidden_source_or_replaced_git_directory_retains_only_the_private_copy() {
    for replace_git in [false, true] {
        let root = project();
        let path = &root.0;
        fs::create_dir(path.join(".git")).unwrap();
        let location = ProjectLocation::open(path).unwrap();
        let original = location.review_adoption().unwrap();
        if replace_git {
            fs::rename(path.join(".git"), path.join("previous")).unwrap();
            fs::create_dir(path.join(".git")).unwrap();
        } else {
            fs::write(path.join("uv.lock"), LOCK.replace("one", "two")).unwrap();
        }
        let new = location.review_adoption().unwrap();
        assert_eq!(original.adoption().draft, new.adoption().draft);
        let scratch = Fixture::new();
        assert_eq!(
            publish(&original, &scratch, || panic!(), || panic!()),
            Outcome::Stale
        );
        assert!(scratch.0.join(PENDING).is_file());
        assert!(!path.join(NAME).try_exists().unwrap());
    }
}

#[test]
fn another_entry_after_the_final_check_wins_even_if_it_is_a_link() {
    for link in [false, true] {
        let root = project();
        let other = Fixture::new();
        let scratch = Fixture::new();
        let location = ProjectLocation::open(&root.0).unwrap();
        let review = location.review_adoption().unwrap();
        let target = root.0.join(NAME);
        let unrelated = other.0.join("other");
        fs::write(&unrelated, "neighbour").unwrap();
        let outcome = publish(
            &review,
            &scratch,
            || {
                if link {
                    symlink(&unrelated, &target).unwrap();
                } else {
                    fs::write(&target, "editor").unwrap();
                }
            },
            || panic!(),
        );
        assert_eq!(outcome, Outcome::Occupied);
        assert_eq!(fs::read_to_string(&unrelated).unwrap(), "neighbour");
        if link {
            assert_eq!(fs::read_link(&target).unwrap(), unrelated);
        } else {
            assert_eq!(fs::read_to_string(&target).unwrap(), "editor");
        }
        assert!(scratch.0.join(PENDING).is_file());
    }
}

#[test]
fn two_simultaneous_publishers_can_only_create_once() {
    let root = project();
    let location = ProjectLocation::open(&root.0).unwrap();
    // A zero-capacity channel releases the pair only after both have
    // rechecked. Dropping either endpoint also releases a failed trial.
    let (send, receive) = std::sync::mpsc::sync_channel(0);
    let first = location.review_adoption().unwrap();
    let second = location.review_adoption().unwrap();
    let stages = [Fixture::new(), Fixture::new()];
    let outcomes = std::thread::scope(|threads| {
        let a =
            threads.spawn(|| publish(&first, &stages[0], move || send.send(()).unwrap(), || {}));
        let b = threads.spawn(|| {
            publish(
                &second,
                &stages[1],
                move || {
                    receive
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap()
                },
                || {},
            )
        });
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert!(outcomes.contains(&Outcome::Created));
    assert!(outcomes.contains(&Outcome::Occupied));
    assert_eq!(
        stages
            .iter()
            .filter(|stage| stage.0.join(PENDING).is_file())
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(root.0.join(NAME)).unwrap(),
        first.adoption().draft.as_ref().unwrap().text
    );
}

#[test]
fn a_lock_change_during_the_move_preserves_both_files_for_review() {
    let root = project();
    let location = ProjectLocation::open(&root.0).unwrap();
    let review = location.review_adoption().unwrap();
    let updated = LOCK.replace("one", "two");
    let outcome = publish(
        &review,
        &Fixture::new(),
        || fs::write(root.0.join("uv.lock"), &updated).unwrap(),
        || {},
    );
    assert_eq!(outcome, Outcome::InspectDestination);
    assert_eq!(fs::read_to_string(root.0.join("uv.lock")).unwrap(), updated);
    assert_eq!(
        fs::read_to_string(root.0.join(NAME)).unwrap(),
        review.adoption().draft.as_ref().unwrap().text
    );
}

#[test]
fn an_editor_replacing_the_new_file_with_identical_bytes_keeps_it() {
    let root = project();
    let location = ProjectLocation::open(&root.0).unwrap();
    let review = location.review_adoption().unwrap();
    let target = root.0.join(NAME);
    let expected = &review.adoption().draft.as_ref().unwrap().text;
    let result = publish(
        &review,
        &Fixture::new(),
        || {},
        || {
            fs::rename(&target, root.0.join("original")).unwrap();
            fs::write(&target, expected).unwrap();
        },
    );
    assert_eq!(result, Outcome::InspectDestination);
    assert_eq!(&fs::read_to_string(target).unwrap(), expected);
    assert_eq!(
        &fs::read_to_string(root.0.join("original")).unwrap(),
        expected
    );
}

#[test]
fn a_late_checkout_move_never_redirects_the_write_to_its_replacement() {
    let root = project();
    let adjacent = Fixture::new();
    let moved = adjacent.0.join("moved");
    let location = ProjectLocation::open(&root.0).unwrap();
    let review = location.review_adoption().unwrap();
    let result = publish(
        &review,
        &Fixture::new(),
        || {
            fs::rename(&root.0, &moved).unwrap();
            fs::create_dir(&root.0).unwrap();
        },
        || {},
    );
    assert_eq!(result, Outcome::InspectDestination);
    assert!(!root.0.join(NAME).try_exists().unwrap());
    assert_eq!(
        fs::read_to_string(moved.join(NAME)).unwrap(),
        review.adoption().draft.as_ref().unwrap().text
    );
}

fn verify_git_state(repo: &Path, index: &[u8], hook: &[u8]) {
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read(repo.join("pyproject.toml")).unwrap(),
        MANIFEST.as_bytes()
    );
    assert_eq!(fs::read(repo.join("uv.lock")).unwrap(), LOCK.as_bytes());
    assert_eq!(fs::read(repo.join("private.bin")).unwrap(), b"local\0\xff");
    let script = repo.join(".git/hooks/post-index-change");
    assert_eq!(fs::read(&script).unwrap(), hook);
    assert_eq!(
        fs::metadata(script).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(!repo.join(".git/hooks/ran").try_exists().unwrap());
}

#[test]
fn only_the_approved_definition_appears_in_a_dirty_checkout() {
    let root = project();
    let repo = root.0.canonicalize().unwrap();
    init(&repo, ObjectFormat::Sha1);
    fs::write(repo.join("pyproject.toml"), "[project]\nname='staged'").unwrap();
    fs::write(repo.join(".gitignore"), "/private.bin\n").unwrap();
    git(
        &repo,
        &["add", "--", "pyproject.toml", ".gitignore", "uv.lock"],
    );
    fs::write(repo.join("pyproject.toml"), MANIFEST).unwrap();
    fs::write(repo.join("private.bin"), b"local\0\xff").unwrap();
    git(&repo, &["check-ignore", "--", "private.bin"]);
    fs::create_dir_all(repo.join(".git/hooks")).unwrap();
    let script = repo.join(".git/hooks/post-index-change");
    let hook = b"#!/bin/sh\n: > \"${0%/*}/ran\"\n";
    fs::write(&script, hook).unwrap();
    fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
    let index = fs::read(repo.join(".git/index")).unwrap();
    let location = ProjectLocation::open(&repo).unwrap();

    // Cancellation has no effect on either the working tree or the index.
    drop(location.review_adoption().unwrap());
    verify_git_state(&repo, &index, hook);
    assert!(!repo.join(NAME).try_exists().unwrap());

    let review = location.review_adoption().unwrap();
    assert!(review.report().is_valid());
    assert_eq!(format!("{review:?}"), "AdoptionReview [private]");
    let expected = review.adoption().draft.as_ref().unwrap().text.as_bytes();
    let stage = Fixture::new();
    let installed = publish(
        &review,
        &stage,
        || {
            assert_eq!(fs::read(stage.0.join(PENDING)).unwrap(), expected);
            assert!(!repo.join(NAME).try_exists().unwrap());
        },
        || {},
    );
    assert_eq!(installed, Outcome::Created);
    verify_git_state(&repo, &index, hook);
    assert_eq!(fs::read(repo.join(NAME)).unwrap(), expected);
    assert!(!stage.0.join(PENDING).try_exists().unwrap());
    assert!(inspect(location.project(), Action::Validate).is_valid());
    assert_eq!(review.recheck_draft(), Err(ReadError::Changed));
    let next = location.review_adoption().unwrap();
    assert_eq!(
        next.adoption().definition_action,
        DefinitionAction::Preserve
    );
    assert_eq!(next.recheck_draft(), Err(ReadError::Blocked));
    assert_eq!(
        git(&repo, &["ls-files", "--others", "--exclude-standard", "-z"]),
        b".slingy\0"
    );
    assert_eq!(
        git(&repo, &["show", ":pyproject.toml"]),
        b"[project]\nname='staged'"
    );
}

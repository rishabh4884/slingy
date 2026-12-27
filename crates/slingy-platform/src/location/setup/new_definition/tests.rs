use super::*;
use crate::test_git::{git, init};
use crate::tests::Fixture;
use slingy_core::git::ObjectFormat;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::Path;

const TEXT: &str = r#"slingy 1
project "standalone"

runtime py { using "cpython" version "3" }

task main { run @py "private_canary.py" }

check answer {
    for @main
    expect metric "stdout.number" { minimum 42 maximum 42 }
    timeout 10s
}
"#;

fn project(root: &Fixture) -> ProjectLocation {
    let path = root.0.join("private-project");
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    ProjectLocation::open(&path).unwrap()
}

fn entries(path: &Path) -> usize {
    fs::read_dir(path).unwrap().count()
}

fn repository(dir: &Path) {
    init(dir, ObjectFormat::Sha1);
    fs::set_permissions(dir.join(".git"), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn review_is_inert_and_only_one_approved_write_creates_the_exact_private_file() {
    let root = Fixture::new();
    let checkout = project(&root);
    let dir = checkout.normalized_path();
    let script = dir.join("private_canary.py");
    fs::write(&script, "print(42)").unwrap();
    let review = || checkout.review_new_definition(TEXT).unwrap();
    let cancelled = review();
    assert_eq!(cancelled.destination(), dir.join(ROOT));
    assert_eq!(format!("{cancelled:?}"), "NewDefinitionProposal [private]");
    drop(cancelled);
    let first = review();
    let second = review();
    assert_eq!(entries(&dir), 1);
    first.write_approved().unwrap();
    assert_eq!(second.write_approved(), Err(Error::Occupied));
    let definition = dir.join(ROOT);
    assert_eq!(fs::read_to_string(&definition).unwrap(), TEXT);
    let info = fs::metadata(definition).unwrap();
    assert_eq!(info.mode() & 0o7777, 0o600);
    assert_eq!(info.nlink(), 1);
    assert_eq!(info.uid(), geteuid().as_raw());
    assert_eq!(fs::read_to_string(script).unwrap(), "print(42)");
    assert_eq!(entries(&dir), 2);
    assert_eq!(entries(&root.0), 1);
}

#[test]
fn invalid_unresolved_and_multi_document_proposals_never_create_files() {
    let root = Fixture::new();
    let checkout = project(&root);
    for text in [
        "",
        "slingy 1 project",
        "module 1",
        "slingy 1 project \"test\" include \"more.slingy\"",
        &TEXT.replace("run @py", "run @missing"),
        &format!("{TEXT}# \x1b[31m"),
        &format!("{TEXT}# {}", "x".repeat(MAX_BYTES)),
    ] {
        assert_eq!(
            checkout.review_new_definition(text).unwrap_err(),
            Error::Invalid
        );
    }
    assert_eq!(entries(&checkout.normalized_path()), 0);
}

#[test]
fn existing_or_late_entries_including_dangling_links_are_never_replaced() {
    for kind in ["directory", "file", "link"] {
        let root = Fixture::new();
        let checkout = project(&root);
        let dir = checkout.normalized_path();
        let proposal = checkout.review_new_definition(TEXT).unwrap();
        let dest = dir.join(ROOT);
        match kind {
            "file" => fs::write(&dest, "existing").unwrap(),
            "directory" => fs::create_dir(&dest).unwrap(),
            _ => symlink("../missing", &dest).unwrap(),
        }
        let id = fs::symlink_metadata(&dest).unwrap().ino();
        assert_eq!(proposal.write_approved(), Err(Error::Occupied));
        assert_eq!(
            checkout.review_new_definition(TEXT).unwrap_err(),
            Error::Occupied
        );
        assert_eq!(fs::symlink_metadata(&dest).unwrap().ino(), id);
        if kind == "file" {
            assert_eq!(fs::read_to_string(&dest).unwrap(), "existing");
        }
        assert_eq!(entries(&dir), 1);
    }
}

#[test]
fn permissions_ancestor_markers_and_project_replacement_invalidate_approval() {
    for change in ["project", "parent", "move", "git", "nested", "redirect"] {
        let root = Fixture::new();
        let checkout = project(&root);
        let dir = checkout.normalized_path();
        let proposal = checkout.review_new_definition(TEXT).unwrap();
        let shared = fs::Permissions::from_mode(0o770);
        let moved = root.0.join("moved");
        match change {
            "project" => fs::set_permissions(&dir, shared).unwrap(),
            "parent" => fs::set_permissions(&root.0, shared).unwrap(),
            "move" => {
                fs::rename(&dir, &moved).unwrap();
                fs::create_dir(&dir).unwrap();
            }
            "git" => fs::create_dir(root.0.join(".git")).unwrap(),
            "nested" => symlink("missing", root.0.join(ROOT)).unwrap(),
            _ => fs::write(dir.join(".git"), "gitdir: private_canary").unwrap(),
        }
        let error = proposal.write_approved().unwrap_err();
        assert!(!format!("{error} {error:?}").contains("private"));
        assert!(checkout.review_new_definition(TEXT).is_err());
        assert_eq!(entries(&dir), usize::from(change == "redirect"));
        if change == "move" {
            assert_eq!(entries(&moved), 0);
        }
    }
}

#[test]
fn overrides_block_even_a_non_git_checkout_without_following_the_override() {
    const CHILD: &str = "SLINGY_TEST_DRAFT_OVERRIDE";
    if std::env::var_os(CHILD).is_some() {
        let checkout = ProjectLocation::open(Path::new(".")).unwrap();
        assert_eq!(
            checkout.review_new_definition(TEXT).unwrap_err(),
            Error::Git
        );
        return;
    }
    let root = Fixture::new();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(&root.0)
        .env_clear()
        .env(CHILD, "1")
        .env("GIT_INDEX_FILE", "private_canary")
        .args(["--exact", "location::setup::new_definition::tests::overrides_block_even_a_non_git_checkout_without_following_the_override"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
    assert_eq!(entries(&root.0), 0);
}

#[test]
fn approval_checks_index_and_head_and_preserves_unrelated_work() {
    for case in ["index", "head", "lock", "free"] {
        let root = Fixture::new();
        let checkout = project(&root);
        let dir = checkout.normalized_path();
        repository(&dir);
        let dest = dir.join(ROOT);
        let notes = dir.join("notes");
        fs::write(&notes, "staged").unwrap();
        git(&dir, &["add", "notes"]);
        if matches!(case, "index" | "head") {
            fs::write(&dest, "previous").unwrap();
            git(&dir, &["add", ROOT]);
            if case == "head" {
                git(&dir, &["commit", "-qm", "fixture"]);
                git(&dir, &["rm", "-q", ROOT]);
            } else {
                fs::remove_file(&dest).unwrap();
            }
        }
        fs::write(&notes, "unstaged").unwrap();
        let before = fs::read(dir.join(".git/index")).unwrap();
        let proposal = checkout.review_new_definition(TEXT).unwrap();
        if case == "lock" {
            fs::write(dir.join(".git/index.lock"), "busy").unwrap();
        }
        let result = proposal.write_approved();
        if case == "free" {
            result.unwrap();
            assert_eq!(fs::read_to_string(dest).unwrap(), TEXT);
        } else {
            assert_eq!(result, Err(Error::Git));
            assert!(!dest.exists());
            assert_eq!(entries(&dir), 2);
        }
        assert_eq!(fs::read(dir.join(".git/index")).unwrap(), before);
        assert_eq!(fs::read_to_string(notes).unwrap(), "unstaged");
    }
}

#[test]
fn late_conflicts_retain_the_staged_file_and_never_replace_an_entry() {
    for change in [
        "destination",
        "link",
        "content",
        "alias",
        "swap",
        "git-lock",
    ] {
        let root = Fixture::new();
        let checkout = project(&root);
        let dir = checkout.normalized_path();
        if change == "git-lock" {
            repository(&dir);
        }
        let staged = checkout
            .review_new_definition(TEXT)
            .unwrap()
            .stage()
            .unwrap();
        let path = dir.join(&staged.name);
        let dest = dir.join(ROOT);
        assert_eq!(fs::read_to_string(&path).unwrap(), TEXT);
        match change {
            "destination" => fs::write(&dest, "existing").unwrap(),
            "link" => symlink("missing", &dest).unwrap(),
            "content" => fs::write(&path, TEXT.replace("42", "43")).unwrap(),
            "alias" => fs::hard_link(&path, dir.join("alias")).unwrap(),
            "swap" => {
                fs::rename(&path, dir.join("original")).unwrap();
                fs::write(&path, TEXT).unwrap();
            }
            _ => fs::write(dir.join(".git/index.lock"), "busy").unwrap(),
        }
        let before = fs::read(&path).unwrap();
        assert_eq!(
            staged.publish(|_| panic!("unexpected rename")),
            Err(Error::Staged)
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        match change {
            "destination" => assert_eq!(fs::read_to_string(&dest).unwrap(), "existing"),
            "link" => assert!(dest.is_symlink()),
            _ => assert!(!dest.exists()),
        }
    }
}

#[test]
fn lost_sync_or_replacement_after_rename_requires_manual_inspection() {
    for change in ["sync", "replacement", "scope"] {
        let root = Fixture::new();
        let checkout = project(&root);
        let dir = checkout.normalized_path();
        let dest = dir.join(ROOT);
        let staged = checkout
            .review_new_definition(TEXT)
            .unwrap()
            .stage()
            .unwrap();
        let result = staged.publish(|_| {
            assert_eq!(fs::read_to_string(&dest).unwrap(), TEXT);
            match change {
                "sync" => return Err(Errno::IO),
                "replacement" => {
                    fs::rename(&dest, dir.join("prior")).unwrap();
                    fs::write(&dest, "existing").unwrap();
                }
                _ => fs::create_dir(root.0.join(".git")).unwrap(),
            }
            Ok(())
        });
        assert_eq!(result, Err(Error::Uncertain));
        if change == "replacement" {
            assert_eq!(fs::read_to_string(dir.join("prior")).unwrap(), TEXT);
            assert_eq!(fs::read_to_string(dest).unwrap(), "existing");
        } else {
            assert_eq!(fs::read_to_string(dest).unwrap(), TEXT);
        }
    }
}

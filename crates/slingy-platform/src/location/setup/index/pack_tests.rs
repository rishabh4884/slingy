use super::*;
use crate::setup::FirstSetup;
use crate::test_git::{git, init};
use crate::tests::Fixture;
use slingy_core::git::ObjectFormat;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

const FORMATS: [ObjectFormat; 2] = [ObjectFormat::Sha1, ObjectFormat::Sha256];

fn packed(format: ObjectFormat, tracked: &str) -> Fixture {
    let root = Fixture::new();
    let repo = &root.0;
    init(repo, format);
    fs::write(repo.join(tracked), "original").unwrap();
    git(repo, &["add", "--", tracked]);
    git(repo, &["commit", "-qm", "Initial content"]);
    git(repo, &["repack", "-adf", "--window=0"]);
    git(repo, &["pack-refs", "--all", "--prune"]);
    assert!(git(repo, &["count-objects", "-v"]).starts_with(b"count: 0\n"));
    assert!(!repo.join(".git/refs/heads/main").try_exists().unwrap());
    root
}

fn pack_file(repo: &Path) -> PathBuf {
    let mut files = fs::read_dir(repo.join(".git/objects/pack"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some(OsStr::new("pack")));
    let pack = files.next().unwrap();
    assert!(files.next().is_none());
    pack
}

#[track_caller]
fn guard(repo: &Path, expected: Result<(), Issue>) {
    let checkout = ProjectLocation::open(repo).unwrap();
    let index = repo.join(".git/index");
    let before = fs::read(&index).unwrap();
    let result = check(&checkout);
    assert_eq!(fs::read(index).unwrap(), before);
    assert!(!repo.join(".slingy").try_exists().unwrap());
    assert_eq!(result, expected);
}

#[test]
fn a_packed_branch_can_have_unrelated_staged_and_local_changes() {
    for format in FORMATS {
        let root = packed(format, "notes");
        let repo = &root.0;
        fs::write(repo.join("notes"), "staged").unwrap();
        git(repo, &["add", "--", "notes"]);
        fs::write(repo.join("notes"), "local").unwrap();
        guard(repo, Ok(()));
        assert_eq!(fs::read(repo.join("notes")).unwrap(), b"local");
    }
}

#[test]
fn packed_head_reserves_the_name_until_the_deletion_or_rename_is_committed() {
    for format in FORMATS {
        for rename in [false, true] {
            let root = packed(format, ".slingy");
            let repo = &root.0;
            if rename {
                git(repo, &["mv", "--", ".slingy", "renamed"]);
            } else {
                git(repo, &["rm", "--", ".slingy"]);
            }
            guard(repo, Err(Issue::Git));
            git(repo, &["commit", "-qm", "Free the name"]);
            // The new loose tip now takes precedence over the old packed branch.
            guard(repo, Ok(()));
        }
    }
}

#[test]
fn selected_pack_files_and_refs_must_be_intact_unlinked_and_quiet() {
    for format in FORMATS {
        let root = packed(format, "notes");
        let repo = &root.0;
        let pack = pack_file(repo);
        let saved = repo.join("saved");
        let refs = repo.join(".git/refs");
        fs::rename(&refs, &saved).unwrap();
        guard(repo, Err(Issue::Git));
        fs::rename(&saved, &refs).unwrap();
        guard(repo, Ok(()));
        for lock in [".git/packed-refs.lock", ".git/refs/heads/main.lock"] {
            fs::write(repo.join(lock), "busy").unwrap();
            guard(repo, Err(Issue::Git));
            fs::remove_file(repo.join(lock)).unwrap();
        }
        for file in [
            pack.with_extension("idx"),
            pack,
            repo.join(".git/packed-refs"),
        ] {
            fs::rename(&file, &saved).unwrap();
            symlink(&saved, &file).unwrap();
            guard(repo, Err(Issue::Git));
            fs::remove_file(&file).unwrap();
            let mut bytes = fs::read(&saved).unwrap();
            match file.extension().and_then(OsStr::to_str) {
                Some("pack") => bytes[0] = 0, // Damage the mandatory header.
                Some("idx") => *bytes.last_mut().unwrap() ^= 1,
                _ => bytes.truncate(1),
            }
            fs::write(&file, &bytes).unwrap();
            guard(repo, Err(Issue::Git));
            assert_eq!(fs::read(&file).unwrap(), bytes);
            fs::rename(&saved, file).unwrap();
            guard(repo, Ok(()));
        }
    }
}

#[test]
fn a_fresh_clone_reads_packed_objects_without_loose_copies() {
    for format in FORMATS {
        let source = packed(format, "notes");
        let clone = Fixture::new();
        // The standard helper pins GIT_DIR. Let clone create its own Git
        // directory, permitting only the local file transport.
        let output = Command::new("/usr/bin/git")
            .current_dir(&clone.0)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", source.0.join(".git/home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "clone",
                "-q",
                "--no-local",
                "--template=",
                "--",
            ])
            .arg(&source.0)
            .arg(".")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let pack = pack_file(&clone.0);
        assert!(pack.is_file());
        guard(&clone.0, Ok(()));
        let files = [
            pack.with_extension("idx"),
            pack,
            clone.0.join(".git/index"),
            clone.0.join(".git/HEAD"),
            clone.0.join(".git/packed-refs"),
        ];
        let snapshot = || files.each_ref().map(|p| fs::read(p).unwrap());
        let before = snapshot();
        let checkout = ProjectLocation::open(&clone.0).unwrap();
        let home = Fixture::new();
        let base = ProjectLocation::open(&home.0).unwrap();
        fs::write(
            clone.0.join("pyproject.toml"),
            "[project]\nname='reader'\nrequires-python='>=3.11'",
        )
        .unwrap();
        fs::write(
            clone.0.join("uv.lock"),
            "[[package]]\nname='reader'\nversion='1'",
        )
        .unwrap();
        let review = checkout.review_adoption().unwrap();
        let proposal = FirstSetup::in_home(&base, &review).unwrap();
        let draft = proposal.draft().text.clone();
        proposal.approve_installation().unwrap();
        assert_eq!(fs::read_to_string(clone.0.join(".slingy")).unwrap(), draft);
        assert_eq!(snapshot(), before);
    }
}

#[test]
fn a_damaged_loose_copy_cannot_fall_back_to_a_good_pack() {
    let root = packed(ObjectFormat::Sha1, "notes");
    let repo = &root.0;
    let id = String::from_utf8(git(repo, &["rev-parse", "HEAD"])).unwrap();
    let path = repo
        .join(".git/objects")
        .join(&id[..2])
        .join(id[2..].trim_end());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"damaged").unwrap();
    guard(repo, Err(Issue::Git));
    fs::remove_file(&path).unwrap();
    guard(repo, Ok(()));
}

#[test]
fn a_loose_commit_can_still_require_a_packed_tree() {
    let root = packed(ObjectFormat::Sha256, "notes");
    let repo = &root.0;
    let original = git(repo, &["rev-parse", "HEAD^{tree}"]);
    git(
        repo,
        &["commit", "--allow-empty", "-qm", "Keep the same files"],
    );
    assert_eq!(git(repo, &["rev-parse", "HEAD^{tree}"]), original);
    guard(repo, Ok(()));
    let index = pack_file(repo).with_extension("idx");
    let saved = repo.join("saved");
    fs::rename(&index, &saved).unwrap();
    guard(repo, Err(Issue::Git));
    fs::File::create(&index)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    guard(repo, Err(Issue::Git));
    fs::rename(saved, &index).unwrap();
    guard(repo, Ok(()));
}

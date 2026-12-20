//! Mechanism trial on a fixed, disposable repository created by this test.
//! Never run this helper on an existing project. It trusts the entire fixture.
//! The CLI and passive inspection never launch Git.
#[path = "support/git.rs"]
mod commands;

use commands::{feed, git, init};
use slingy_core::git::{ObjectFormat, staged};
use slingy_core::inspection::adoption::MarkerKind;
use slingy_platform::ProjectLocation;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Trial(PathBuf);

impl Trial {
    fn new() -> Self {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "slingy-transfer-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root.canonicalize().unwrap())
    }

    fn repository(&self, name: &str, format: ObjectFormat) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir(&path).unwrap();
        init(&path, format);
        path
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const ODD: &str = "tool\twith\nlines";
const ALL: [&str; 5] = ["config", "added", "removed", ODD, "notes"];

fn fixture(repo: &Path, detached: bool) {
    fs::write(repo.join("config"), b"A\n").unwrap();
    fs::write(repo.join("removed"), b"tracked\n").unwrap();
    git(repo, &["add", "--", "config", "removed"]);
    git(repo, &["commit", "-qm", "Baseline"]);
    if detached {
        git(repo, &["switch", "--detach", "--quiet"]);
    }
    fs::write(repo.join("config"), b"B\n").unwrap();
    fs::write(repo.join("added"), b"staged only\0\xff").unwrap();
    fs::write(repo.join(ODD), b"executable\n").unwrap();
    fs::set_permissions(repo.join(ODD), fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(repo.join("removed")).unwrap();
    git(repo, &["add", "-A", "--", "."]);
    fs::write(repo.join("config"), b"C\n").unwrap();
    fs::remove_file(repo.join("added")).unwrap();
    fs::write(repo.join("removed"), b"untracked replacement\n").unwrap();
    fs::write(repo.join("notes"), b"local only\n").unwrap();
}

#[derive(Debug, PartialEq, Eq)]
struct State {
    head: Vec<u8>,
    branch: Vec<u8>,
    index: Vec<u8>,
    staged: Vec<u8>,
    unstaged: Vec<u8>,
    untracked: Vec<u8>,
    disk: Vec<Option<(Vec<u8>, u32)>>,
}

fn state(repo: &Path) -> State {
    let disk = ALL
        .iter()
        .map(|name| {
            let path = repo.join(name);
            if !path.try_exists().unwrap() {
                return None;
            }
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            Some((fs::read(path).unwrap(), mode))
        })
        .collect();
    State {
        head: git(repo, &["rev-parse", "HEAD"]),
        branch: git(repo, &["branch", "--show-current"]),
        index: git(repo, &["ls-files", "--stage", "-z"]),
        staged: git(repo, &["diff", "--cached", "--binary", "--no-ext-diff"]),
        unstaged: git(repo, &["diff", "--binary", "--no-ext-diff"]),
        untracked: git(repo, &["ls-files", "--others", "-z"]),
        disk,
    }
}

#[test]
fn adoption_reads_the_working_manifest_without_touching_the_dirty_checkout() {
    let trial = Trial::new();
    let repo = trial.repository("original", ObjectFormat::Sha1);
    fixture(&repo, false);
    let manifest = repo.join("pyproject.toml");
    fs::write(&manifest, "[project]\nname = 'indexed'\n").unwrap();
    fs::write(repo.join(".gitignore"), "/private.bin\n").unwrap();
    git(&repo, &["add", "--", "pyproject.toml", ".gitignore"]);
    let working = b"[project]\nname = 'working-copy'\n";
    fs::write(&manifest, working).unwrap();
    let private = b"local only\0\xff";
    fs::write(repo.join("private.bin"), private).unwrap();
    git(&repo, &["check-ignore", "--", "private.bin"]);

    let hooks = repo.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-index-change");
    let script = b"#!/bin/sh\n: > \"${0%/*}/ran\"\n";
    fs::write(&hook, script).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    let before = state(&repo);
    assert!(!before.staged.is_empty() && !before.unstaged.is_empty());
    let index = fs::read(repo.join(".git/index")).unwrap();

    let (report, adoption) = ProjectLocation::open(&repo)
        .unwrap()
        .preview_adoption()
        .unwrap();

    // Even a read-only Git query could refresh the index stat cache.
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
    assert_eq!(adoption.scope.git, Some(MarkerKind::Directory));
    assert_eq!(adoption.scope.definition, None);
    assert_eq!(
        report.manifests[0].metadata.name.as_deref(),
        Some("working-copy")
    );
    assert_eq!(fs::read(manifest).unwrap(), working);
    assert_eq!(fs::read(repo.join("private.bin")).unwrap(), private);
    assert_eq!(fs::read(&hook).unwrap(), script);
    let mode = fs::metadata(&hook).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    assert!(!hooks.join("ran").try_exists().unwrap());
    assert!(!repo.join(".slingy").try_exists().unwrap());
    assert_eq!(state(&repo), before);
}

fn transfer(detached: bool, format: ObjectFormat) {
    let trial = Trial::new();
    let parent = trial.repository("original", format);
    let child = trial.repository("experiment", format);
    fixture(&parent, detached);
    let original = state(&parent);
    assert!(!original.staged.is_empty() && !original.unstaged.is_empty());
    assert!(!original.untracked.is_empty());
    assert_eq!(
        original.branch,
        if detached { &b""[..] } else { &b"main\n"[..] }
    );
    let entries = staged(&original.index, format).unwrap();
    assert_eq!(entries.len(), 3);
    assert!(
        entries
            .iter()
            .any(|entry| entry.path == ODD.as_bytes() && entry.executable)
    );

    // HEAD alone would lose staged objects unreachable from any commit.
    let mut roots = original.head.clone();
    for entry in entries {
        writeln!(&mut roots, "{}", entry.oid).unwrap();
    }
    let pack = feed(&parent, &["pack-objects", "--stdout", "--revs"], &roots);
    let moved = trial.0.join("retired");
    fs::rename(&parent, &moved).unwrap();
    feed(&child, &["index-pack", "--stdin", "--strict"], &pack);
    let tip = std::str::from_utf8(&original.head).unwrap().trim();
    if detached {
        git(&child, &["update-ref", "--no-deref", "HEAD", tip]);
    } else {
        git(&child, &["update-ref", "refs/heads/main", tip]);
    }
    feed(
        &child,
        &["update-index", "-z", "--index-info"],
        &original.index,
    );
    // This test knows every fixture path. Never interpret untrusted index
    // names as write destinations. Never check out over the working bytes.
    for (name, content) in ALL.iter().zip(&original.disk) {
        if let Some((bytes, mode)) = content {
            let path = child.join(name);
            fs::write(&path, bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(*mode)).unwrap();
        }
    }
    assert!(git(&child, &["remote"]).is_empty());
    assert!(
        !child
            .join(".git/objects/info/alternates")
            .try_exists()
            .unwrap()
    );
    git(&child, &["fsck", "--full", "--strict"]);
    assert_eq!(state(&child), original);
    git(&child, &["commit", "-qm", "Commit the index"]);
    assert_eq!(git(&child, &["show", "HEAD:config"]), b"B\n");
    assert_eq!(git(&child, &["show", "HEAD:added"]), b"staged only\0\xff");
    assert_eq!(fs::read(child.join("config")).unwrap(), b"C\n");
    assert!(!child.join("added").try_exists().unwrap());
    let after = state(&child);
    assert_ne!(after.head, original.head);
    assert_eq!(after.branch, original.branch);
    assert!(after.staged.is_empty());
    assert_eq!(after.unstaged, original.unstaged);
    assert_eq!(after.untracked, original.untracked);
    assert_eq!(after.disk, original.disk);
    assert_eq!(state(&moved), original);
}

#[test]
fn independent_main_preserves_staged_and_dirty_work() {
    transfer(false, ObjectFormat::Sha1);
    transfer(false, ObjectFormat::Sha256);
}

#[test]
fn detached_tip_stays_detached_and_can_advance_independently() {
    transfer(true, ObjectFormat::Sha1);
    transfer(true, ObjectFormat::Sha256);
}

#[test]
fn history_only_transfer_loses_the_staged_addition() {
    let trial = Trial::new();
    let parent = trial.repository("original", ObjectFormat::Sha1);
    let child = trial.repository("history", ObjectFormat::Sha1);
    fixture(&parent, false);
    let head = git(&parent, &["rev-parse", "HEAD"]);
    let staged_blob = git(&parent, &["rev-parse", ":added"]);
    let pack = feed(&parent, &["pack-objects", "--stdout", "--revs"], &head);
    feed(&child, &["index-pack", "--stdin", "--strict"], &pack);
    assert_eq!(
        feed(&child, &["cat-file", "--batch-check=%(objecttype)"], &head),
        b"commit\n"
    );
    let missing = feed(&child, &["cat-file", "--batch-check"], &staged_blob);
    assert_eq!(
        missing,
        format!(
            "{} missing\n",
            std::str::from_utf8(&staged_blob).unwrap().trim()
        )
        .as_bytes()
    );
}

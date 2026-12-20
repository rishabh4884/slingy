use super::*;
use crate::test_git::{git, init};
use crate::tests::Fixture;
use slingy_core::git::ObjectFormat;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const FORMATS: [ObjectFormat; 2] = [ObjectFormat::Sha1, ObjectFormat::Sha256];

#[track_caller]
fn assert_guard(repo: &Path, expected: Result<(), Issue>) {
    let checkout = ProjectLocation::open(repo).unwrap();
    let snapshot = || {
        [".git/index", ".git/HEAD"].map(|name| {
            let path = repo.join(name);
            (fs::metadata(&path).unwrap().ino(), fs::read(path).unwrap())
        })
    };
    let before = snapshot();
    let actual = check(&checkout);
    assert_eq!(snapshot(), before);
    assert!(!repo.join(".git/index.lock").try_exists().unwrap());
    assert!(!repo.join(".slingy").try_exists().unwrap());
    assert_eq!(actual, expected);
}

#[test]
fn staged_deletions_cannot_free_a_name_still_present_in_head() {
    for format in FORMATS {
        for path in [
            ".slingy",
            ".SLINGY",
            ".slingy/child",
            ".\u{017f}lingy",
            ".\u{017f}LINGY/child",
        ] {
            let fixture = Fixture::new();
            let repo = &fixture.0;
            init(repo, format);
            let file = repo.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "original").unwrap();
            git(repo, &["add", "--", path]);
            git(repo, &["commit", "-qm", "Track the definition"]);
            git(repo, &["rm", "-q", "--", path]);
            assert!(git(repo, &["ls-files", "-z"]).is_empty());
            assert_guard(repo, Err(Issue::Git));
            assert!(!repo.join(path).try_exists().unwrap());
            git(repo, &["commit", "-qm", "Remove the definition"]);
            assert_guard(repo, Ok(()));
        }
    }
}

#[test]
fn renaming_the_committed_definition_away_on_detached_head_keeps_the_name_reserved() {
    for format in FORMATS {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, format);
        fs::write(repo.join(".slingy"), "original").unwrap();
        git(repo, &["add", "--", ".slingy"]);
        git(repo, &["commit", "-qm", "Original"]);
        git(repo, &["switch", "--detach", "--quiet"]);
        git(repo, &["mv", "--", ".slingy", "renamed"]);
        assert_eq!(git(repo, &["ls-files", "-z"]), b"renamed\0");
        assert_guard(repo, Err(Issue::Git));
        assert_eq!(fs::read(repo.join("renamed")).unwrap(), b"original");
    }
}

#[test]
fn nested_definitions_and_unrelated_staged_and_unstaged_edits_remain_usable() {
    for format in FORMATS {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, format);
        fs::create_dir(repo.join("sub")).unwrap();
        fs::write(repo.join("sub/.slingy"), "nested").unwrap();
        fs::write(repo.join("notes"), "original").unwrap();
        git(repo, &["add", "--", "sub/.slingy", "notes"]);
        git(repo, &["commit", "-qm", "Track nested project"]);
        assert_guard(repo, Ok(()));
        git(repo, &["switch", "--detach", "--quiet"]);
        fs::write(repo.join("notes"), "staged").unwrap();
        git(repo, &["add", "--", "notes"]);
        assert_guard(repo, Ok(()));
        fs::write(repo.join("notes"), "unstaged").unwrap();
        fs::write(repo.join("scratch"), "untracked").unwrap();
        assert_guard(repo, Ok(()));
        for (path, value) in [
            ("notes", "unstaged"),
            ("scratch", "untracked"),
            ("sub/.slingy", "nested"),
        ] {
            assert_eq!(fs::read_to_string(repo.join(path)).unwrap(), value);
        }
    }
}

#[test]
fn a_parseable_index_requires_a_matching_nonzero_checksum() {
    for (format, width) in [(ObjectFormat::Sha1, 20), (ObjectFormat::Sha256, 32)] {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, format);
        fs::write(repo.join("file"), "staged").unwrap();
        git(repo, &["add", "--", "file"]);
        assert_guard(repo, Ok(()));
        let index = repo.join(".git/index");
        let original = fs::read(&index).unwrap();
        let trailer = original.len() - width;
        let mut missing = original.clone();
        missing[trailer..].fill(0);
        let mut changed = original.clone();
        changed[trailer] ^= 1;
        let mut stale = original.clone();
        stale[12] ^= 1; // Entry timestamp changed, layout and checksum untouched.
        for bytes in [missing, changed, stale] {
            fs::write(&index, bytes).unwrap();
            assert_guard(repo, Err(Issue::Git));
        }
        fs::write(&index, original).unwrap();
        assert_guard(repo, Ok(()));
    }
}

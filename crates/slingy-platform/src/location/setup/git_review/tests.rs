use super::*;
use crate::test_git::{git, init};
use crate::tests::Fixture;
use slingy_core::git::ObjectFormat;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

fn committed() -> Fixture {
    let fixture = Fixture::new();
    let repo = &fixture.0;
    init(repo, ObjectFormat::Sha1);
    fs::write(repo.join(".slingy"), "private").unwrap();
    fs::write(repo.join("job.py"), "print(1)").unwrap();
    git(repo, &["add", "--", ".slingy", "job.py"]);
    git(repo, &["commit", "-qm", "initial"]);
    fs::remove_dir(repo.join(".git/home")).unwrap();
    fixture
}

#[test]
fn review_is_private_read_only_and_rejects_both_kinds_of_edits() {
    let fixture = committed();
    let repo = &fixture.0;
    let checkout = ProjectLocation::open(repo).unwrap();
    let snapshot = || {
        [".git/index", ".git/HEAD", ".git/refs/heads/main", "job.py"].map(|name| {
            let path = repo.join(name);
            (fs::metadata(&path).unwrap().ino(), fs::read(path).unwrap())
        })
    };
    let before = snapshot();
    let review = GitReview::read(&checkout).unwrap();
    assert_eq!(review.tracked_files(), 2);
    assert_eq!(format!("{review:?}"), "GitReview [private]");
    review.recheck().unwrap();
    assert_eq!(snapshot(), before);
    fs::write(repo.join("job.py"), "print(2)").unwrap();
    assert!(review.recheck().is_err());
    assert!(GitReview::read(&checkout).is_err());
    git(repo, &["add", "--", "job.py"]);
    assert!(GitReview::read(&checkout).is_err());
}

#[test]
fn identical_replacements_invalidate_the_review() {
    let fixture = committed();
    let repo = &fixture.0;
    let checkout = ProjectLocation::open(repo).unwrap();
    for name in [
        ".git/HEAD",
        ".git/refs/heads/main",
        ".git/index",
        ".git/config",
        "job.py",
    ] {
        let review = GitReview::read(&checkout).unwrap();
        let temp = repo.join("replacement");
        fs::copy(repo.join(name), &temp).unwrap();
        fs::rename(temp, repo.join(name)).unwrap();
        assert!(review.recheck().is_err());
    }
    let review = GitReview::read(&checkout).unwrap();
    fs::rename(repo.join(".git"), repo.join("moved")).unwrap();
    symlink("moved", repo.join(".git")).unwrap();
    assert!(review.recheck().is_err());
    assert!(GitReview::read(&checkout).is_err());
}

#[test]
fn reject_extra_files_hooks_locks_config_and_links() {
    let fixture = committed();
    let repo = &fixture.0;
    let checkout = ProjectLocation::open(repo).unwrap();
    for name in [
        "untracked",
        ".git/index.lock",
        ".git/hooks",
        ".git/refs/heads/other",
        ".git/objects/info/alternates",
        ".git/objects/extra",
    ] {
        let review = GitReview::read(&checkout).unwrap();
        let path = repo.join(name);
        fs::create_dir(&path).unwrap();
        assert!(review.recheck().is_err());
        assert!(GitReview::read(&checkout).is_err());
        fs::remove_dir(path).unwrap();
    }
    let path = repo.join(".git/config");
    let mut config = fs::read(&path).unwrap();
    config.extend(b"[include]\n\tpath = redirected\n");
    fs::write(&path, config).unwrap();
    assert!(GitReview::read(&checkout).is_err());
    fs::remove_file(&path).unwrap();
    symlink("HEAD", path).unwrap();
    assert!(GitReview::read(&checkout).is_err());
}

#[test]
fn reject_modes_flags_and_corrupt_loose_objects() {
    let fixture = committed();
    let repo = &fixture.0;
    let checkout = ProjectLocation::open(repo).unwrap();
    let job = repo.join("job.py");
    fs::set_permissions(&job, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(GitReview::read(&checkout).is_err());
    fs::set_permissions(&job, fs::Permissions::from_mode(0o644)).unwrap();
    let path = repo.join(".git/index");
    let index = fs::read(&path).unwrap();
    git(repo, &["update-index", "--assume-unchanged", "job.py"]);
    assert!(GitReview::read(&checkout).is_err());
    fs::write(path, index).unwrap();
    let review = GitReview::read(&checkout).unwrap();
    let tip = fs::read_to_string(repo.join(".git/refs/heads/main")).unwrap();
    let object = repo.join(".git/objects").join(&tip[..2]).join(&tip[2..40]);
    fs::remove_file(&object).unwrap();
    fs::write(object, b"invalid").unwrap();
    assert!(review.recheck().is_err());
    assert!(GitReview::read(&checkout).is_err());
}

#[test]
fn block_oversized_files_and_untrusted_index_records() {
    let fixture = committed();
    let repo = &fixture.0;
    let checkout = ProjectLocation::open(repo).unwrap();
    let path = repo.join(".git/index");
    let index = fs::read(&path).unwrap();
    let end = index.len() - 20;
    for offset in [7, 11, 12 + 60, 12 + 62, end - 1] {
        let mut data = index[..end].to_vec();
        data[offset] ^= 0x10;
        data.extend(Sha1::digest(&data));
        fs::write(&path, data).unwrap();
        assert!(GitReview::read(&checkout).is_err());
    }
    fs::write(&path, &index[..end]).unwrap();
    assert!(GitReview::read(&checkout).is_err());
    fs::write(path, index).unwrap();
    let review = GitReview::read(&checkout).unwrap();
    fs::write(repo.join("job.py"), vec![0; BYTES + 1]).unwrap();
    assert!(review.recheck().is_err());
    assert!(matches!(
        GitReview::read(&checkout),
        Err(ReadError::TooLarge)
    ));
}

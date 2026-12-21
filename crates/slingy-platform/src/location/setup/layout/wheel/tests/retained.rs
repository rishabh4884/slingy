//! A retained wheel must stay private to its registration and lock evidence.
use super::local::{NAME, library};
use super::*;
use crate::setup::{Retention, WheelPreparationError::InvalidRetained};
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::PathBuf;
use std::process::Command;

fn retain(
    store: &SetupStore<'_>,
    checkout: &ProjectLocation,
    folder: &ProjectLocation,
) -> Result<Retention, WheelPreparationError> {
    review(store, checkout)
        .review_local_file(folder, NAME)?
        .retain_approved()
}

fn object(directory: &Path) -> PathBuf {
    let mut files = fs::read_dir(directory).unwrap();
    let file = files.next().unwrap().unwrap();
    assert!(files.next().is_none(), "expected one private copy");
    let name = file.file_name().into_string().unwrap();
    assert!(name.starts_with("wheel-v1-"));
    for label in [NAME, HASH, "pkg", "one.invalid"] {
        assert!(!name.contains(label));
    }
    let meta = file.metadata().unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.nlink(), 1);
    assert_eq!(meta.mode() & 0o7777, 0o400);
    file.path()
}

fn check_bytes(mut staged: StagedWheel) {
    let mut copy = Vec::new();
    staged.read_to_end(&mut copy).unwrap();
    assert_eq!(copy, DATA);
}

fn miss(proposal: WheelProposal<'_>) {
    assert_eq!(
        proposal.reuse_approved().unwrap_err(),
        WheelPreparationError::NotRetained
    );
}

#[test]
fn temporary_staging_never_retains_a_file() {
    library(|store, checkout, folder| {
        let proposal = review(store, checkout);
        let directory = proposal.task.staging.normalized_path();
        let local = proposal.review_local_file(folder, NAME).unwrap();
        let staged = local.stage_approved().unwrap();
        miss(review(store, checkout));
        check_bytes(staged);
        check_bytes(review(store, checkout).stage_approved(DATA).unwrap());
        miss(review(store, checkout));
        assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
    });
}

#[test]
fn reopen_without_source() {
    const CHILD: &str = "SLINGY_TEST_RETAINED_WHEEL";
    if std::env::var_os(CHILD).is_some() {
        let root = std::env::current_dir().unwrap();
        let home = ProjectLocation::open(&root.join("state")).unwrap();
        let checkout = ProjectLocation::open(&root.join("project")).unwrap();
        let store = SetupStore::open(&home).unwrap();
        check_bytes(review(&store, &checkout).reuse_approved().unwrap());
        // Distinguish a successful reopen from a test filter matching nothing.
        std::process::exit(86);
    }
    library(|store, checkout, folder| {
        let receipt = store.registered(checkout).unwrap().unwrap();
        assert_eq!(retain(store, checkout, folder).unwrap(), Retention::Stored);
        fs::remove_file(folder.normalized_path().join(NAME)).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .current_dir(checkout.normalized_path().parent().unwrap())
            .env_clear()
            .env(CHILD, "1")
            .args([
                "--exact",
                "location::setup::layout::wheel::tests::retained::reopen_without_source",
            ])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(86), "{result:?}");
        assert_eq!(store.registered(checkout).unwrap(), Some(receipt));
    });
}

#[test]
fn retry_after_a_lost_directory_sync_must_confirm_the_same_object() {
    library(|store, checkout, folder| {
        let directory = review(store, checkout).task.staging.normalized_path();
        let interrupted = || {
            review(store, checkout)
                .review_local_file(folder, NAME)
                .unwrap()
                .retain_with_sync(|_| Err(rustix::io::Errno::IO))
        };
        let uncertain = Err(WheelPreparationError::RetentionUncertain);
        assert_eq!(interrupted(), uncertain);
        let opened = File::open(object(&directory)).unwrap();
        assert_eq!(interrupted(), uncertain);
        assert_eq!(
            retain(store, checkout, folder),
            Ok(Retention::AlreadyStored)
        );
        assert_eq!(
            opened.metadata().unwrap().ino(),
            fs::metadata(object(&directory)).unwrap().ino()
        );
        check_bytes(review(store, checkout).reuse_approved().unwrap());
    });
}

#[test]
fn a_script_edit_and_a_larger_budget_reuse_one_object_after_review() {
    library(|store, checkout, folder| {
        assert_eq!(retain(store, checkout, folder).unwrap(), Retention::Stored);
        let stale = review(store, checkout);
        let dir = stale.task.staging.normalized_path();
        let path = object(&dir);
        let original = File::open(&path).unwrap();
        fs::write(checkout.normalized_path().join("job.py"), "value = 2").unwrap();
        assert_eq!(
            stale.reuse_approved().unwrap_err(),
            WheelPreparationError::Changed
        );
        let fresh = store
            .review_wheel(checkout, Request::default(), KEY, LIMIT * 2)
            .unwrap();
        check_bytes(fresh.reuse_approved().unwrap());
        assert_eq!(
            retain(store, checkout, folder).unwrap(),
            Retention::AlreadyStored
        );
        assert_eq!(object(&dir), path);
        assert_eq!(
            fs::metadata(path).unwrap().ino(),
            original.metadata().unwrap().ino()
        );
    });
}

#[test]
fn neither_a_second_checkout_nor_a_new_provider_can_borrow_the_object() {
    library(|store, checkout, folder| {
        assert_eq!(retain(store, checkout, folder).unwrap(), Retention::Stored);
        let project = checkout.normalized_path();
        let other = project.with_file_name("other");
        fs::DirBuilder::new().mode(0o700).create(&other).unwrap();
        for name in [".slingy", "job.py", "pyproject.toml", "uv.lock"] {
            fs::copy(project.join(name), other.join(name)).unwrap();
        }
        let second = ProjectLocation::open(&other).unwrap();
        register(store, &second);
        miss(review(store, &second));
        check_bytes(review(store, checkout).reuse_approved().unwrap());
        lock(&project, "two");
        miss(review(store, checkout));
    });
}

#[test]
fn a_valid_retained_copy_cannot_vouch_for_changed_source_bytes() {
    use slingy_core::artifact::IntegrityError;

    library(|store, checkout, folder| {
        assert_eq!(retain(store, checkout, folder).unwrap(), Retention::Stored);
        let mut damaged = DATA.to_vec();
        damaged[0] ^= 1;
        fs::write(folder.normalized_path().join(NAME), damaged).unwrap();
        assert_eq!(
            retain(store, checkout, folder),
            Err(WheelPreparationError::Stage(StageError::Integrity(
                IntegrityError::DigestMismatch
            )))
        );
        check_bytes(review(store, checkout).reuse_approved().unwrap());
    });
}

#[test]
fn a_changed_object_is_neither_reused_nor_overwritten() {
    library(|store, checkout, folder| {
        assert_eq!(retain(store, checkout, folder).unwrap(), Retention::Stored);
        let dir = review(store, checkout).task.staging.normalized_path();
        let path = object(&dir);
        let staged = review(store, checkout).reuse_approved().unwrap();
        let mut damaged = DATA.to_vec();
        damaged[0] ^= 1;
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        fs::write(&path, &damaged).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        check_bytes(staged);
        assert_eq!(
            review(store, checkout).reuse_approved().unwrap_err(),
            InvalidRetained
        );
        assert_eq!(retain(store, checkout, folder), Err(InvalidRetained));
        assert_eq!(fs::read(object(&dir)).unwrap(), damaged);
    });
}

#[test]
fn permissions_and_aliases_are_checked_even_when_the_bytes_match() {
    library(|store, checkout, folder| {
        assert_eq!(retain(store, checkout, folder).unwrap(), Retention::Stored);
        let path = object(&review(store, checkout).task.staging.normalized_path());
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            review(store, checkout).reuse_approved().unwrap_err(),
            InvalidRetained
        );
        fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        let alias = path.with_file_name("alias");
        fs::hard_link(&path, &alias).unwrap();
        assert_eq!(
            review(store, checkout).reuse_approved().unwrap_err(),
            InvalidRetained
        );
        fs::remove_file(&path).unwrap();
        symlink(&alias, &path).unwrap();
        assert_eq!(
            review(store, checkout).reuse_approved().unwrap_err(),
            InvalidRetained
        );
        assert_eq!(retain(store, checkout, folder), Err(InvalidRetained));
        assert!(path.is_symlink());
        assert_eq!(fs::read(alias).unwrap(), DATA);
    });
}

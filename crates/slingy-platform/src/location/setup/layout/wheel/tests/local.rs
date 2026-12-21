//! Bind approval to a single file in an independently selected local library.
use super::*;
use slingy_core::artifact::IntegrityError;
use std::os::unix::fs::symlink;

pub(super) const NAME: &str = "pkg-1-py3-none-any.whl";

pub(super) fn library(check: impl FnOnce(&SetupStore<'_>, &ProjectLocation, &ProjectLocation)) {
    let root = Fixture::new();
    let (home, checkout) = setup(&root, true);
    let store = SetupStore::open(&home).unwrap();
    register(&store, &checkout);
    let folder = root.0.canonicalize().unwrap().join("offline-canary/wheels");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .unwrap();
    let path = folder.join(NAME);
    fs::write(&path, DATA).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    check(&store, &checkout, &ProjectLocation::open(&folder).unwrap());
}

#[test]
fn the_prepared_copy_survives_a_source_edit_and_removal() {
    library(|store, checkout, folder| {
        let path = folder.normalized_path().join(NAME);
        let local = review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap();
        assert_eq!(local.proposal().plan().task, "job");
        let debug = format!("{local:?}");
        for private in ["offline-canary", NAME, HASH] {
            assert!(!debug.contains(private));
        }
        let mut staged = local.stage_approved().unwrap();
        assert_eq!(fs::read(&path).unwrap(), DATA);
        fs::write(&path, b"edited").unwrap();
        fs::remove_file(path).unwrap();
        let mut bytes = vec![];
        staged.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, DATA);
    });
}

#[test]
fn a_same_size_mismatch_passes_metadata_review_but_fails_the_approved_read() {
    library(|store, checkout, folder| {
        let path = folder.normalized_path().join(NAME);
        let mut damaged = DATA.to_vec();
        damaged[0] ^= 1;
        fs::write(&path, &damaged).unwrap();
        let local = review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap();
        let staging = local.proposal().task.staging.normalized_path();
        assert_eq!(
            local.stage_approved().unwrap_err(),
            WheelPreparationError::Stage(StageError::Integrity(IntegrityError::DigestMismatch))
        );
        assert_eq!(fs::read(path).unwrap(), damaged);
        assert_eq!(fs::read_dir(staging).unwrap().count(), 0);
    });
}

#[test]
fn an_identical_replacement_needs_new_approval() {
    library(|store, checkout, folder| {
        let path = folder.normalized_path().join(NAME);
        let local = review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap();
        let backup = path.with_extension("old");
        fs::rename(&path, &backup).unwrap();
        fs::copy(backup, path).unwrap();
        assert!(local.stage_approved().is_err());
        review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap()
            .stage_approved()
            .unwrap();
    });
}

#[test]
fn a_replaced_parent_invalidates_even_the_original_folder_and_file() {
    library(|store, checkout, folder| {
        let path = folder.normalized_path();
        let parent = path.parent().unwrap();
        let moved = parent.with_file_name("moved");
        let local = review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap();
        fs::rename(parent, &moved).unwrap();
        fs::DirBuilder::new().mode(0o700).create(parent).unwrap();
        fs::rename(moved.join("wheels"), path).unwrap();
        assert!(local.stage_approved().is_err());
    });
}

#[test]
fn only_a_direct_single_link_file_is_eligible() {
    library(|store, checkout, folder| {
        let dir = folder.normalized_path();
        let path = dir.join(NAME);
        let alias = dir.join("alias.whl");
        symlink(&path, &alias).unwrap();
        fs::create_dir(dir.join("child")).unwrap();
        fs::copy(&path, dir.join("child").join(NAME)).unwrap();
        fs::copy(&path, dir.join("wrong-extension.zip")).unwrap();
        for name in [
            path.to_str().unwrap(),
            &format!("./{NAME}"),
            &format!("../wheels/{NAME}"),
            &format!("child/{NAME}"),
            "wrong-extension.zip",
            "alias.whl",
        ] {
            let result = review(store, checkout).review_local_file(folder, name);
            assert!(result.is_err(), "unexpectedly accepted {name}");
        }
        let local = review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap();
        fs::hard_link(&path, dir.join("second.whl")).unwrap();
        assert!(local.stage_approved().is_err());
        assert!(
            review(store, checkout)
                .review_local_file(folder, NAME)
                .is_err()
        );
    });
}

#[test]
fn neither_the_checkout_nor_private_state_can_supply_the_wheel() {
    library(|store, checkout, folder| {
        let path = folder.normalized_path().join(NAME);
        for location in [checkout, store.home] {
            let nested = location.normalized_path().join("wheels");
            fs::DirBuilder::new().mode(0o700).create(&nested).unwrap();
            let child = ProjectLocation::open(&nested).unwrap();
            for source in [location, &child] {
                fs::copy(&path, source.normalized_path().join(NAME)).unwrap();
                assert!(
                    review(store, checkout)
                        .review_local_file(source, NAME)
                        .is_err()
                );
            }
        }
    });
}

#[test]
fn reject_wrong_sizes_and_changes_to_write_access() {
    library(|store, checkout, folder| {
        let path = folder.normalized_path().join(NAME);
        fs::write(&path, &DATA[1..]).unwrap();
        assert!(
            review(store, checkout)
                .review_local_file(folder, NAME)
                .is_err()
        );
        fs::write(&path, DATA).unwrap();
        let local = review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o666)).unwrap();
        assert!(local.stage_approved().is_err());
        assert!(
            review(store, checkout)
                .review_local_file(folder, NAME)
                .is_err()
        );
    });
}

#[test]
fn no_write_access_is_required_to_the_source_and_its_library() {
    library(|store, checkout, folder| {
        let dir = folder.normalized_path();
        let path = dir.join(NAME);
        fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o500)).unwrap();
        let result = review(store, checkout)
            .review_local_file(folder, NAME)
            .and_then(|local| local.stage_approved());
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        let mut bytes = vec![];
        result.unwrap().read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, DATA);
        assert_eq!(fs::read(path).unwrap(), DATA);
    });
}

#[test]
fn a_new_checkout_marker_or_a_fifo_replacement_stops_the_approved_read() {
    library(|store, checkout, folder| {
        let dir = folder.normalized_path();
        let local = review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap();
        let marker = dir.join(".slingy");
        fs::write(&marker, "changed scope").unwrap();
        assert_eq!(
            local.stage_approved().unwrap_err(),
            WheelPreparationError::Source
        );
        fs::remove_file(marker).unwrap();
        let local = review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap();
        fs::remove_file(dir.join(NAME)).unwrap();
        #[cfg(target_os = "linux")]
        rustix::fs::mkfifoat(&folder.project().root, NAME, rustix::fs::Mode::RUSR).unwrap();
        #[cfg(target_os = "macos")]
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .env_clear()
                .arg(dir.join(NAME))
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            local.stage_approved().unwrap_err(),
            WheelPreparationError::Source
        );
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_masked_acl_is_rejected_before_the_first_byte() {
    use rustix::fs::{XattrFlags, fsetxattr};
    library(|store, checkout, folder| {
        let file = File::open(folder.normalized_path().join(NAME)).unwrap();
        let acl = crate::setup::access::masked_acl(6);
        fsetxattr(&file, "system.posix_acl_access", &acl, XattrFlags::CREATE).unwrap();
        let local = review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap();
        assert_eq!(
            local.stage_approved().unwrap_err(),
            WheelPreparationError::Source
        );
    });
}

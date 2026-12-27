use super::local::{NAME, library};
use super::*;
use crate::setup::generation::{WheelDirectory, WheelDirectoryError as Issue};
use slingy_core::artifact::IntegrityError;
use std::time::UNIX_EPOCH;

fn inspect<'a>(checkout: &'a ProjectLocation, path: &Path) -> Result<WheelDirectory<'a>, Issue> {
    let plan = current_plan(checkout, Request::default()).unwrap();
    WheelDirectory::review(checkout, path, &plan, &[KEY], LIMIT)
}

#[test]
fn the_listing_limit_counts_every_direct_entry_before_filtering() {
    let root = Fixture::new();
    let (_, checkout) = setup(&root, true);
    let path = root.0.canonicalize().unwrap().join("library");
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    fs::write(path.join(NAME), DATA).unwrap();
    fs::set_permissions(path.join(NAME), Permissions::from_mode(0o600)).unwrap();
    for index in 1..1024 {
        File::create_new(path.join(format!(".other-{index}"))).unwrap();
    }
    let directory = inspect(&checkout, &path).unwrap();
    assert_eq!(directory.names().collect::<Vec<_>>(), [NAME]);
    fs::create_dir(path.join("last")).unwrap();
    assert!(matches!(inspect(&checkout, &path), Err(Issue::Limit)));
}

#[test]
fn a_read_only_library_needs_no_archive_reads_until_approval() {
    library(|store, checkout, folder| {
        let path = folder.normalized_path();
        let file = path.join(NAME);
        fs::write(&file, vec![0; DATA.len()]).unwrap();
        File::open(&file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(UNIX_EPOCH))
            .unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o500)).unwrap();
        let selection = inspect(checkout, &path).unwrap();
        assert_eq!(selection.required_bytes(), LIMIT);
        assert_eq!(format!("{selection:?}"), "WheelDirectory [private]");
        selection.recheck(store).unwrap();
        let source = selection.bind(0, review(store, checkout)).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().accessed().unwrap(), UNIX_EPOCH);
        let result = source.retain_approved();
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            result.unwrap_err(),
            WheelPreparationError::Stage(StageError::Integrity(IntegrityError::DigestMismatch))
        );
        assert_eq!(
            review(store, checkout).reuse_approved().unwrap_err(),
            WheelPreparationError::NotRetained
        );
    });
}

#[test]
fn identical_filenames_cannot_substitute_another_pin_or_approval() {
    library(|store, checkout, folder| {
        let path = folder.normalized_path();
        let lockfile = checkout.normalized_path().join("uv.lock");
        let record = fs::read_to_string(&lockfile).unwrap();
        let other = format!(
            ", {{ filename=\"{NAME}\", size={LIMIT}, hash=\"sha256:{}\" }}]",
            "a".repeat(64)
        );
        fs::write(&lockfile, record.replace("}]", &format!("}}{other}"))).unwrap();
        let original = review(store, checkout);
        let select = |keys: &[WheelKey<'_>], limit| {
            WheelDirectory::review(checkout, &path, original.plan(), keys, limit)
        };
        let alternate = WheelKey { wheel: 2, ..KEY };
        assert!(matches!(
            select(&[KEY, alternate], 2 * LIMIT),
            Err(Issue::Selection)
        ));
        assert!(matches!(
            select(&[KEY], LIMIT - 1),
            Err(Issue::Preparation(WheelPreparationError::Choice(
                WheelChoiceError::LimitExceeded
            )))
        ));
        let selected = select(&[KEY], LIMIT).unwrap();
        let swapped = store
            .review_wheel(checkout, Request::default(), alternate, LIMIT)
            .unwrap();
        assert!(matches!(selected.bind(0, swapped), Err(Issue::Changed)));
        fs::write(lockfile, record).unwrap();
        assert!(matches!(
            selected.bind(0, review(store, checkout)),
            Err(Issue::Changed)
        ));
    });
}

#[test]
fn unsafe_sources_never_become_directory_choices() {
    library(|store, checkout, folder| {
        let dir = folder.normalized_path();
        let file = dir.join(NAME);
        let rejected = || {
            let issue = inspect(checkout, &dir).unwrap_err();
            assert!(issue.to_string().contains("Wheel 1"));
            for secret in [NAME, HASH, "offline-canary"] {
                assert!(!format!("{issue:?} {issue}").contains(secret));
            }
        };
        fs::write(&file, &DATA[1..]).unwrap();
        rejected();
        fs::write(&file, DATA).unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o620)).unwrap();
        rejected();
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&file, dir.join("alias")).unwrap();
        rejected();
        fs::remove_file(&file).unwrap();
        fs::create_dir(file).unwrap();
        rejected();

        let state = store.home.normalized_path();
        fs::copy(dir.join("alias"), state.join(NAME)).unwrap();
        let selected = inspect(checkout, &state).unwrap();
        assert!(selected.recheck(store).is_err());
        assert!(selected.bind(0, review(store, checkout)).is_err());
        assert!(inspect(checkout, &checkout.normalized_path()).is_err());
    });
}

#[test]
fn in_place_edits_and_directory_replacement_require_a_new_review() {
    library(|store, checkout, folder| {
        let dir = folder.normalized_path();
        let file = dir.join(NAME);
        let selected = inspect(checkout, &dir).unwrap();
        fs::write(&file, vec![0; DATA.len()]).unwrap();
        File::open(&file).unwrap().set_modified(UNIX_EPOCH).unwrap();
        assert!(matches!(selected.recheck(store), Err(Issue::Changed)));
        assert!(matches!(
            selected.bind(0, review(store, checkout)),
            Err(Issue::Changed)
        ));

        fs::write(&file, DATA).unwrap();
        let selected = inspect(checkout, &dir).unwrap();
        let backup = dir.with_file_name("old");
        fs::rename(&dir, &backup).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        fs::copy(backup.join(NAME), &file).unwrap();
        assert!(matches!(selected.recheck(store), Err(Issue::Changed)));
        assert!(selected.bind(0, review(store, checkout)).is_err());
    });
}

#[test]
fn changed_membership_after_binding_stops_the_copy_before_reading() {
    library(|store, checkout, folder| {
        let dir = folder.normalized_path();
        let selected = inspect(checkout, &dir).unwrap();
        let source = selected.bind(0, review(store, checkout)).unwrap();
        fs::create_dir(dir.join("new")).unwrap();
        let result: Result<(), _> =
            source.with_source(|_| panic!("stale directory supplied a reader"));
        assert_eq!(result, Err(WheelPreparationError::Changed));
    });
}

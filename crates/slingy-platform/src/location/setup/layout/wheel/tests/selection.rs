//! A provider selects builds by lock position, before any retained object is opened.
use super::local::{NAME, library};
use super::*;

const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const HELPER: &str = "helper-2-py3-none-any.whl";
const SECOND: WheelKey<'static> = WheelKey {
    row: 2,
    wheel: 2,
    ..KEY
};
const TOTAL: u64 = LIMIT + 3;

fn releases(checkout: &ProjectLocation) {
    fs::write(
        checkout.normalized_path().join("uv.lock"),
        format!(
            r#"[[package]]
name="pkg"
version="1"
dependencies=[{{name="helper"}}]
wheels=[
  {{filename="{NAME}", size={LIMIT}, hash="sha256:{HASH}"}},
  {{filename="pkg-1-1-py3-none-any.whl", size=3, hash="sha256:{ABC}"}},
]
[[package]]
name="helper"
version="2"
wheels=[
  {{filename="helper-2-1-py3-none-any.whl", size=3}},
  {{filename="{HELPER}", size=3, hash="sha256:{ABC}"}},
]"#
        ),
    )
    .unwrap();
}

#[test]
fn selection_requires_distinct_pinned_builds_within_one_budget() {
    library(|store, checkout, _| {
        releases(checkout);
        let review = |limit| {
            store
                .review_offline_wheels(checkout, Request::default(), limit)
                .unwrap()
        };
        let alternative = WheelKey { wheel: 2, ..KEY };
        let unpinned = WheelKey { wheel: 1, ..SECOND };
        let unknown = WheelKey { row: 3, ..KEY };
        for invalid in [
            &[][..],
            &[KEY, KEY],
            &[KEY, alternative],
            &[KEY, unpinned],
            &[KEY, unknown],
        ] {
            assert!(review(2 * TOTAL).select_builds(invalid).is_err());
        }
        assert!(review(TOTAL - 1).select_builds(&[SECOND, KEY]).is_err());
        let selection = review(TOTAL).select_builds(&[SECOND, KEY]).unwrap();
        assert_eq!(selection.required_bytes(), TOTAL);
        assert_eq!(selection.copy_space().unwrap().required_bytes, TOTAL);
        assert_eq!(format!("{selection:?}"), "RetainedBuildProposal [private]");
        assert_eq!(selection.plan().task, "job");
        assert_eq!(
            store.registered(checkout).unwrap().as_ref(),
            Some(selection.registration())
        );
        let selected = selection.selected();
        assert_eq!(selected.len(), 2);
        assert_eq!(
            (selected[0].0.name.as_str(), selected[0].1.wheel),
            ("helper", 2)
        );
        assert_eq!(
            (selected[1].0.name.as_str(), selected[1].1.wheel),
            ("pkg", 1)
        );
    });
}

#[test]
fn staging_requires_every_selected_object_and_never_repairs_a_failed_pin() {
    library(|store, checkout, folder| {
        releases(checkout);
        let select = || {
            store
                .review_offline_wheels(checkout, Request::default(), TOTAL)
                .unwrap()
                .select_builds(&[KEY, SECOND])
                .unwrap()
        };
        review(store, checkout)
            .review_local_file(folder, NAME)
            .unwrap()
            .retain_approved()
            .unwrap();
        fs::write(folder.normalized_path().join(HELPER), b"abc").unwrap();
        // The source exists but approval covers retained objects only.
        assert!(matches!(
            select().stage_approved(),
            Err(WheelPreparationError::NotRetained)
        ));
        assert_eq!(
            select().stage_approved_with_missing().unwrap_err(),
            (WheelPreparationError::NotRetained, Some(2))
        );
        // The same missing pin can be first in a different selection.
        let reversed = store
            .review_offline_wheels(checkout, Request::default(), TOTAL)
            .unwrap()
            .select_builds(&[SECOND, KEY])
            .unwrap();
        assert_eq!(
            reversed.stage_approved_with_missing().unwrap_err(),
            (WheelPreparationError::NotRetained, Some(1))
        );
        let second = store
            .review_wheel(checkout, Request::default(), SECOND, 3)
            .unwrap();
        let key = second
            .plan()
            .wheel_storage_key(SECOND, 3, second.task.storage_scope())
            .unwrap();
        let dir = second.task.staging.normalized_path();
        let path = dir.join(super::super::retained::object_name(key));
        second
            .review_local_file(folder, HELPER)
            .unwrap()
            .retain_approved()
            .unwrap();
        for name in [NAME, HELPER] {
            fs::remove_file(folder.normalized_path().join(name)).unwrap();
        }
        let before = store.registered(checkout).unwrap();
        let staged = select().stage_approved().unwrap();
        assert_eq!(staged.selection().selected().len(), 2);
        assert_eq!(format!("{staged:?}"), "StagedBuilds [private]");
        drop(staged);

        let pending = select();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        fs::write(&path, b"abd").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        assert!(matches!(
            pending.stage_approved(),
            Err(WheelPreparationError::InvalidRetained)
        ));
        assert_eq!(
            select().stage_approved_with_missing().unwrap_err(),
            (WheelPreparationError::InvalidRetained, None)
        );
        assert_eq!(fs::read(path).unwrap(), b"abd");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
        assert_eq!(store.registered(checkout).unwrap(), before);
    });
}

#[test]
fn changed_inputs_stop_selection_and_approved_staging_before_any_lookup() {
    library(|store, checkout, _| {
        releases(checkout);
        let review = || {
            store
                .review_offline_wheels(checkout, Request::default(), TOTAL)
                .unwrap()
        };
        let stale = review();
        fs::write(checkout.normalized_path().join("job.py"), "None").unwrap();
        assert!(matches!(
            stale.select_builds(&[KEY, SECOND]),
            Err(WheelPreparationError::Changed)
        ));
        let selected = review().select_builds(&[KEY, SECOND]).unwrap();
        lock(&checkout.normalized_path(), "other");
        assert!(matches!(
            selected.stage_approved(),
            Err(WheelPreparationError::Changed)
        ));
    });
}

// The final plan check can fail on either side of the no-replace rename.
// Use the same verified ZIP as the external extraction tests and edit the
// task at the boundary, without a timing dependency on the local disk.
fn change_at_publication(early: bool) {
    use crate::staging::{ArchiveLimits, ExtractionTarget, WheelScheme};
    use crate::tests::wheel::build_release;
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    use std::sync::atomic::AtomicBool;
    library(|store, checkout, folder| {
        let bytes = build_release("pkg", "1", &["pkg.py"], true, "py3-none-any");
        let size = bytes.len() as u64;
        let mut digest = String::new();
        for byte in Sha256::digest(&bytes) {
            write!(&mut digest, "{byte:02x}").unwrap();
        }
        fs::write(checkout.normalized_path().join("uv.lock"), format!(
            "[[package]]\nname='pkg'\nversion='1'\nwheels=[{{filename='{NAME}',size={size},hash='sha256:{digest}'}}]\n"
        )).unwrap();
        fs::write(folder.normalized_path().join(NAME), &bytes).unwrap();
        store
            .review_wheel(checkout, Request::default(), KEY, size)
            .unwrap()
            .review_local_file(folder, NAME)
            .unwrap()
            .retain_approved()
            .unwrap();
        let stage = || {
            store
                .review_offline_wheels(checkout, Request::default(), size)
                .unwrap()
                .select_builds(&[KEY])
                .unwrap()
                .stage_approved()
                .unwrap()
        };
        let private = Fixture::new();
        let parent = ProjectLocation::open(&private.0.canonicalize().unwrap()).unwrap();
        let target = ExtractionTarget {
            parent: &parent,
            name: "ready",
            reserved: &[],
            max_directories: 8,
            reserve_bytes: 0,
        };
        let scheme = WheelScheme {
            purelib: "lib",
            platlib: "lib",
            scripts: "bin",
            headers: "include",
            data: "",
        };
        let limits = ArchiveLimits {
            max_archive_bytes: size,
            max_entries: 4,
            max_file_bytes: 1024,
            max_expanded_bytes: 2048,
        };
        let run = stage();
        let proposal = run.review_extraction(limits, scheme, target).unwrap();
        let ready = private.0.join("ready");
        let change = || fs::write(checkout.normalized_path().join("job.py"), "None").unwrap();
        let cancelled = AtomicBool::new(false);
        let result = if early {
            proposal.extract_with(&cancelled, change, || panic!("stale draft was published"))
        } else {
            proposal.extract_with(&cancelled, || {}, change)
        };
        let only = fs::read_dir(&private.0)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(
            fs::read(only[0].path().join("lib/pkg.py")).unwrap(),
            b"payload\n"
        );
        if early {
            assert_eq!(
                result,
                Err(WheelPreparationError::Extraction(ExtractionError::Changed))
            );
            assert!(!ready.try_exists().unwrap());
            assert!(
                only[0]
                    .file_name()
                    .to_str()
                    .unwrap()
                    .starts_with(".slingy-unpack-")
            );
        } else {
            assert_eq!(result, Err(WheelPreparationError::PublishedStale));
            assert!(ready.is_dir());
            assert!(run.review_extraction(limits, scheme, target).is_err());
            // The same locked wheel is still applicable to the edited task.
            // Only a new approval can verify the inactive candidate.
            stage()
                .review_extraction(limits, scheme, target)
                .unwrap()
                .verify_existing_approved()
                .unwrap();
        }
    });
}

#[test]
fn changing_the_task_after_readback_leaves_only_an_unpublished_draft() {
    change_at_publication(true);
}

#[test]
fn changing_the_task_after_publication_requires_fresh_review_without_rollback() {
    change_at_publication(false);
}

#[test]
fn distinct_releases_for_different_interpreters_cannot_share_one_candidate() {
    library(|store, checkout, _| {
        releases(checkout);
        let definition = DEFINITION.replace(
            "task job { using @deps",
            r#"
runtime other { using "cpython" version "3.11" }
packages tools { using "uv" into @other from "pyproject.toml" locked by "uv.lock" }
task job { using @deps, @tools"#,
        );
        fs::write(checkout.normalized_path().join(".slingy"), definition).unwrap();
        let review = || {
            store
                .review_offline_wheels(checkout, Request::default(), TOTAL)
                .unwrap()
        };
        let other = WheelKey {
            packages: "tools",
            ..SECOND
        };
        assert_eq!(
            review().select_builds(&[other]).unwrap().selected()[0]
                .0
                .runtime,
            "other"
        );
        assert_eq!(
            review().select_builds(&[KEY, other]).unwrap_err(),
            WheelPreparationError::InvalidBuildSet
        );
    });
}

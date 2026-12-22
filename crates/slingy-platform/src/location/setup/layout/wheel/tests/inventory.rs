//! A single approval covers only the reviewed Main and one total read limit.
use super::local::{NAME, library};
use super::*;
use crate::setup::Retention;
use OfflineStatus::{Invalid, Missing, OverBudget, Verified};

const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn alternatives(checkout: &ProjectLocation, sizes: [u64; 3]) {
    let [first, second, third] = sizes;
    fs::write(
        checkout.normalized_path().join("uv.lock"),
        format!(
            r#"[[package]]
name="pkg"
version="1"
dependencies=[{{name="helper"}}]
wheels=[
  {{filename="{NAME}", size={first}, hash="sha256:{HASH}"}},
  {{filename="pkg-1-1-py3-none-any.whl", size={second}, hash="sha256:{ABC}"}},
  {{filename="pkg-1-2-py3-none-any.whl", size=0, hash="sha256:{ABC}"}},
]
[[package]]
name="helper"
version="2"
wheels=[
  {{filename="helper-2-py3-none-any.whl"}},
  {{filename="helper-2-1-py3-none-any.whl", size={third}, hash="sha256:{ABC}"}},
]"#
        ),
    )
    .unwrap();
}

fn inventory(store: &SetupStore<'_>, checkout: &ProjectLocation, limit: u64) -> OfflineInventory {
    let review = store
        .review_offline_wheels(checkout, Request::default(), limit)
        .unwrap();
    assert_eq!(review.byte_limit(), limit);
    assert_eq!(review.plan().task, "job");
    let report = review.verify_approved().unwrap();
    assert_eq!(report.task, "job");
    assert_eq!(report.byte_limit, limit);
    assert!(report.verified_bytes <= report.charged_bytes);
    assert!(report.charged_bytes <= limit);
    report
}

fn states(report: &OfflineInventory) -> Vec<OfflineStatus> {
    report.entries.iter().map(|entry| entry.status).collect()
}

fn keep_two(store: &SetupStore<'_>, checkout: &ProjectLocation, folder: &ProjectLocation) {
    alternatives(checkout, [LIMIT, 3, 3]);
    for (wheel, bytes) in [(1, DATA), (2, b"abc")] {
        fs::write(folder.normalized_path().join(NAME), bytes).unwrap();
        let proposal = store
            .review_wheel(
                checkout,
                Request::default(),
                WheelKey { wheel, ..KEY },
                LIMIT,
            )
            .unwrap();
        let local = proposal.review_local_file(folder, NAME).unwrap();
        assert_eq!(local.retain_approved().unwrap(), Retention::Stored);
    }
    fs::remove_file(folder.normalized_path().join(NAME)).unwrap();
}

#[test]
fn absent_alternatives_and_transitive_pins_keep_their_original_positions() {
    library(|store, checkout, _| {
        alternatives(checkout, [LIMIT, 3, 3]);
        let proposal = store
            .review_offline_wheels(checkout, Request::default(), 0)
            .unwrap();
        let dir = review(store, checkout).task.staging.normalized_path();
        let before = proposal.registration();
        let report = inventory(store, checkout, 0);
        assert_eq!(states(&report), [Missing; 3]);
        assert_eq!(report.missing_bytes, Some(LIMIT + 6));
        let estimate = &report.transfers[0];
        assert_eq!(
            (estimate.missing_releases, estimate.reviewed_releases),
            (2, 2)
        );
        assert_eq!(
            (estimate.min_bytes, estimate.max_bytes),
            (Some(6), Some(LIMIT + 3))
        );
        assert_eq!(report.charged_bytes, 0);
        assert_eq!(
            report
                .entries
                .iter()
                .map(|e| (e.row, e.wheel))
                .collect::<Vec<_>>(),
            [(1, 1), (1, 2), (2, 2)]
        );
        let coverage = &report.coverage[0];
        assert_eq!(
            (
                coverage.reviewed_releases,
                coverage.one_pinned,
                coverage.multiple_pinned
            ),
            (2, 1, 1)
        );
        assert_eq!(
            (
                coverage.missing_size,
                coverage.missing_digest,
                coverage.empty_files
            ),
            (1, 1, 1)
        );
        for private in [NAME, HASH, ABC, "wheel-v1-", "offline-canary"] {
            assert!(!format!("{proposal:?} {report:?}").contains(private));
        }
        assert_eq!(store.registered(checkout).unwrap().as_ref(), Some(before));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    });
}

#[test]
fn one_budget_covers_all_files_and_allows_a_later_smaller_option() {
    library(|store, checkout, folder| {
        keep_two(store, checkout, folder);
        for (limit, first, second, charged) in [
            (0, OverBudget, OverBudget, 0),
            (3, OverBudget, Verified, 3),
            (LIMIT + 2, Verified, OverBudget, LIMIT),
            (LIMIT + 3, Verified, Verified, LIMIT + 3),
        ] {
            let report = inventory(store, checkout, limit);
            assert_eq!(states(&report), [first, second, Missing]);
            assert_eq!(report.charged_bytes, charged);
            assert_eq!(report.verified_bytes, charged);
            assert_eq!(report.missing_bytes, Some(3));
            let estimate = &report.transfers[0];
            assert_eq!(estimate.reusable_releases, usize::from(charged > 0));
            assert_eq!(estimate.review_releases, usize::from(charged == 0));
            assert_eq!(estimate.missing_releases, 1);
            assert_eq!((estimate.min_bytes, estimate.max_bytes), (Some(3), Some(3)));
        }
    });
}

#[test]
fn same_size_damage_uses_budget_and_never_triggers_repair() {
    library(|store, checkout, folder| {
        keep_two(store, checkout, folder);
        let first = review(store, checkout);
        let key = first
            .plan()
            .wheel_storage_key(KEY, LIMIT, first.task.storage_scope())
            .unwrap();
        let path = first
            .task
            .staging
            .normalized_path()
            .join(super::super::retained::object_name(key));
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        let damaged = vec![0; DATA.len()];
        fs::write(&path, &damaged).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        let report = inventory(store, checkout, LIMIT);
        assert_eq!(states(&report), [Invalid, OverBudget, Missing]);
        assert_eq!(report.transfers[0].review_releases, 1);
        assert_eq!(report.charged_bytes, LIMIT);
        assert_eq!(report.verified_bytes, 0);
        assert_eq!(report.missing_bytes, Some(3));
        assert_eq!(fs::read(&path).unwrap(), damaged);
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        let report = inventory(store, checkout, LIMIT);
        assert_eq!(states(&report), [Invalid, Verified, Missing]);
        assert_eq!(report.transfers[0].reusable_releases, 1);
        assert_eq!(report.charged_bytes, 3);
    });
}

#[test]
fn changed_inputs_and_busy_storage_cancel_the_review() {
    library(|store, checkout, _| {
        let check = || {
            store
                .review_offline_wheels(checkout, Request::default(), LIMIT)
                .unwrap()
        };
        let first = check();
        let guard =
            registry::DirectoryLock::acquire(&review(store, checkout).task.staging).unwrap();
        assert_eq!(
            first.verify_approved().unwrap_err(),
            WheelPreparationError::Local(LocalIssue::Setup(Issue::Registry(registry::Issue::Busy)))
        );
        drop(guard);
        let second = check();
        lock(&checkout.normalized_path(), "two");
        assert_eq!(
            second.verify_approved().unwrap_err(),
            WheelPreparationError::Changed
        );
    });
}

#[test]
fn missing_total_overflow_preserves_every_individual_identity() {
    library(|store, checkout, _| {
        alternatives(checkout, [i64::MAX as u64; 3]);
        let report = inventory(store, checkout, 0);
        assert_eq!(states(&report), [Missing; 3]);
        assert_eq!(report.missing_bytes, None);
        // All three files overflow together, but a provider would only
        // need one of the first release's two alternative builds.
        let estimate = &report.transfers[0];
        assert_eq!(estimate.min_bytes, Some(u64::MAX - 1));
        assert_eq!(estimate.max_bytes, estimate.min_bytes);
        assert!(!estimate.overflow);
    });
}

#[test]
fn the_inventory_discloses_releases_beyond_the_planners_screening_limit() {
    library(|store, checkout, _| {
        // One lock shared across sixteen package sets. Each set costs a
        // release plus 1,024 tag comparisons, exceeding 16,384 in total.
        let mut packages = String::new();
        let mut names = Vec::new();
        for i in 0..16 {
            packages.push_str(&format!(
                "packages deps{i} {{ using \"uv\" into @py from \"pyproject.toml\" }}\n"
            ));
            names.push(format!("@deps{i}"));
        }
        let definition = format!(
            "{}{}task job {{ using {} run @py \"job.py\" }}",
            DEFINITION.split_once("packages").unwrap().0,
            packages,
            names.join(", ")
        );
        let dir = checkout.normalized_path();
        fs::write(dir.join(".slingy"), definition).unwrap();
        let files = "{filename='pkg-1-py3-none-any.whl'},".repeat(1024);
        fs::write(
            dir.join("uv.lock"),
            format!("[[package]]\nname='pkg'\nversion='1'\nwheels=[{files}]"),
        )
        .unwrap();
        let report = inventory(store, checkout, 0);
        assert!(report.wheel_review_limited);
        assert_eq!(report.coverage.len(), 15);
        assert_eq!(report.transfers.len(), 15);
        for group in &report.transfers {
            assert_eq!(group.unpinned_releases, 1);
            assert_eq!((group.min_bytes, group.max_bytes), (None, None));
        }
        assert!(report.entries.is_empty());
    });
}

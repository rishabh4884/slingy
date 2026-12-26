use sha2::{Digest, Sha256};
use slingy_core::artifact::IntegrityError;
use slingy_core::inspection::plan::{
    Area, InputComparison, Plan, Readiness, Request, WheelChoiceError, WheelIdentity, WheelKey,
    plan,
};
use slingy_core::inspection::{Entry, Source};

struct Project<'a, const N: usize>([(&'a str, &'a str); N]);

impl<const N: usize> Source for Project<'_, N> {
    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
        let Some((_, text)) = self.0.iter().find(|(name, _)| *name == path) else {
            return Ok(None);
        };
        assert!(text.len() <= limit);
        Ok(Some(text.to_string()))
    }

    fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
        Ok(self
            .0
            .iter()
            .position(|(name, _)| *name == path)
            .map(|i| (1, i as u64 + 1)))
    }

    fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
        Ok(self.identity(path)?.map(|_| Entry::File))
    }
}

const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

const XYZ: &str = "3608bca1e44ea6c4d268eb6db02260269892c0b42b86bbf1e77a6fa16c3c9282";

#[test]
fn wheel_bytes_are_checked_against_their_exact_lock_row_and_position() {
    // Identical distribution, version, filename and length. Only the lock row
    // distinguishes the two pins. Malformed earlier entries still occupy slots.
    let lock = format!(
        r#"
        [[package]]
        name = "pkg"
        version = "1"
        source = {{registry="https://canary-one.invalid"}}
        wheels = [
            false,
            {{filename="canary.whl", hash="sha256:{XYZ}", size=3}},
            {{url="https://canary-one.invalid/pkg-1-py3-none-any.whl?token=canary", hash="sha256:{ABC}", size=3}},
            {{filename="pkg-1-1-py3-none-any.whl", hash="sha256:canary", size=3}},
        ]
        [[package]]
        name = "pkg"
        version = "1"
        source = {{registry="https://canary-two.invalid"}}
        wheels = [
            {{size=3, hash="sha256:{ABC}"}},
            {{filename="canary-1-py3-none-any.whl", hash="sha256:{ABC}", size=3}},
            {{url="https://canary-two.invalid/pkg-1-py3-none-any.whl", hash="sha256:{XYZ}", size=3}},
        ]
    "#
    );
    let project = Project([
        (
            ".slingy",
            r#"slingy 1 project "test"
            runtime py { using "cpython" version "3.12" }
            packages deps { using "uv" into @py from "pyproject.toml" }
            task job { using @deps run @py "job.py" }"#,
        ),
        ("job.py", "pass"),
        ("pyproject.toml", "project.dependencies=['pkg']"),
        ("uv.lock", &lock),
    ]);
    let (report, plan) = plan(&project, Request::default()).unwrap();
    assert!(report.is_valid());
    let mut plan = plan.unwrap();
    assert_eq!(plan.wheel_reviews.len(), 2);
    for (row, good, bad) in [(1, b"abc", b"xyz"), (2, b"xyz", b"abc")] {
        let (review, candidate) = plan
            .select_wheel(
                WheelKey {
                    packages: "deps",
                    row,
                    wheel: 3,
                },
                3,
            )
            .unwrap();
        assert_eq!(review.row, row);
        assert_eq!(candidate.wheel, 3);
        assert_eq!(candidate.check_bytes(&good[..], 3).unwrap(), 3);
        assert!(matches!(
            candidate.check_bytes(&bad[..], 3),
            Err(IntegrityError::DigestMismatch)
        ));
        assert!(matches!(
            candidate.check_bytes(&good[..2], 3),
            Err(IntegrityError::SizeMismatch)
        ));
        if row == 1 {
            let unpinned = &review.candidates[1];
            assert_eq!(unpinned.wheel, 4);
            assert!(matches!(
                unpinned.check_bytes(&good[..], 3),
                Err(IntegrityError::MissingDigest)
            ));
        }
    }

    let debug = format!("{report:?} {plan:?}");
    let json = serde_json::to_string(&(&report, &plan)).unwrap();
    for digest in [Sha256::digest(b"abc"), Sha256::digest(b"xyz")] {
        let bytes: &[u8] = digest.as_ref();
        assert!(!debug.contains(&format!("{bytes:?}")));
        assert!(!json.contains(&serde_json::to_string(bytes).unwrap()));
    }
    for output in [&debug, &json] {
        for hidden in [ABC, XYZ, "canary", ".whl"] {
            assert!(!output.contains(hidden));
        }
    }

    // Presentation fields are never authority to change the original pin.
    let edited = &mut plan.wheel_reviews[0].candidates[0];
    edited.wheel = 4;
    edited.bytes = Some(0);
    edited.sha256 = false;
    assert_eq!(edited.check_bytes(&b"abc"[..], 3), Ok(3));
    let missing = &mut plan.wheel_reviews[0].candidates[1];
    missing.sha256 = true;
    assert_eq!(
        missing.check_bytes(&b"abc"[..], 3),
        Err(IntegrityError::MissingDigest)
    );
}

const KEY: WheelKey<'_> = WheelKey {
    packages: "main",
    row: 1,
    wheel: 1,
};

fn selected(lock: &str, script: &str) -> Plan {
    let project = Project([
        (
            ".slingy",
            r#"slingy 1 project "test"
        runtime py { using "cpython" version "3.12" }
        packages main { using "uv" into @py from "pyproject.toml" }
        task job { using @main run @py "job.py" }"#,
        ),
        (script, "pass"),
        ("pyproject.toml", "project.dependencies=['pkg']"),
        ("uv.lock", lock),
    ]);
    plan(&project, Request::default()).unwrap().1.unwrap()
}

fn lock(digest: &str) -> String {
    format!(
        r#"
        [[package]]
        name = "pkg"
        version = "1"
        wheels = [
          {{ filename = "pkg-1-py3-none-any.whl", size = 3, hash = "sha256:{digest}" }},
          {{ filename = "pkg-1-1-py3-none-any.whl", size = 3 }},
          {{ filename = "pkg-1-2-py3-none-any.whl", hash = "sha256:{digest}" }},
          {{ filename = "pkg-1-3-py3-none-any.whl", size = 0, hash = "sha256:{digest}" }},
          {{ filename = "pkg-1-cp311-cp311-any.whl", size = 3, hash = "sha256:{digest}" }},
        ]"#
    )
}

#[test]
fn package_sets_select_their_own_row_and_pin() {
    let first = lock(ABC);
    let second = lock(XYZ);
    let project = Project([
        (
            ".slingy",
            r#"slingy 1 project "test"
        runtime py { using "cpython" version "3.12" }
        packages main { using "uv" into @py from "pyproject.toml" }
        packages extra { using "uv" into @py from "sub/pyproject.toml" }
        task job { using @main, @extra run @py "job.py" }"#,
        ),
        ("job.py", "pass"),
        ("pyproject.toml", "project.dependencies=['pkg']"),
        ("uv.lock", &first),
        ("sub/pyproject.toml", "project.dependencies=['pkg']"),
        ("sub/uv.lock", &second),
    ]);
    let mut plan = plan(&project, Request::default()).unwrap().1.unwrap();
    let entries = plan.wheel_storage_keys([1; 32]).unwrap();
    assert_eq!(entries.len(), 2);
    for (entry, review) in entries.iter().zip(&plan.wheel_reviews) {
        assert!(std::ptr::eq(entry.review, review));
    }
    assert_ne!(entries[0].storage_key(), entries[1].storage_key());
    for (packages, bytes) in [("main", b"abc"), ("extra", b"xyz")] {
        let (review, candidate) = plan.select_wheel(WheelKey { packages, ..KEY }, 3).unwrap();
        assert_eq!(review.packages, packages);
        assert_eq!(candidate.check_bytes(&bytes[..], 3), Ok(3));
    }
    // Even a candidate with identical public fields cannot supply a pin
    // from another package set.
    let [a, b] = plan.wheel_reviews.as_mut_slice() else {
        panic!()
    };
    std::mem::swap(&mut a.candidates[0], &mut b.candidates[0]);
    assert_eq!(
        plan.select_wheel(KEY, 3).unwrap_err(),
        WheelChoiceError::Changed
    );
    assert_eq!(
        plan.wheel_storage_keys([0; 32]).unwrap_err(),
        WheelChoiceError::Changed
    );
}

#[test]
fn choices_require_an_unblocked_plan_a_complete_pin_and_a_bounded_size() {
    use WheelChoiceError::*;
    let lock = lock(ABC);
    let mut blocked = selected(&lock, "other.py");
    assert_eq!(blocked.generation_evidence(), None);
    assert_eq!(blocked.select_wheel(KEY, 3).unwrap_err(), Blocked);
    assert_eq!(blocked.wheel_storage_keys([0; 32]).unwrap_err(), Blocked);
    blocked.blockers.clear();
    blocked.readiness = Readiness::ReviewRequired;
    assert_eq!(blocked.generation_evidence(), None);
    assert_eq!(blocked.select_wheel(KEY, 3).unwrap_err(), Changed);

    let plan = selected(&lock, "job.py");
    assert_eq!(plan.select_wheel(KEY, 2).unwrap_err(), LimitExceeded);
    let valid = plan.select_wheel(KEY, 3).unwrap().1;
    assert_eq!(valid.bytes, Some(3));
    for (wheel, expected) in [
        (0, Unknown),
        (2, MissingDigest),
        (3, MissingSize),
        (4, Empty),
        (5, Unknown),
    ] {
        let key = WheelKey { wheel, ..KEY };
        assert_eq!(plan.select_wheel(key, 3).unwrap_err(), expected);
    }
    for key in [
        WheelKey {
            packages: "canary-private",
            ..KEY
        },
        WheelKey { row: 0, ..KEY },
    ] {
        let error = plan.select_wheel(key, 3).unwrap_err();
        assert_eq!(error, Unknown);
        assert!(!format!("{error} {error:?}").contains("canary"));
    }
}

#[test]
fn changed_lock_bytes_can_leave_the_entire_public_review_unchanged() {
    use WheelChoiceError::*;
    let mut old = selected(&lock(ABC), "job.py");
    let mut new = selected(&lock(XYZ), "job.py");
    assert_eq!(
        serde_json::to_string(&old).unwrap(),
        serde_json::to_string(&new).unwrap()
    );
    assert_eq!(format!("{old:?}"), format!("{new:?}"));
    assert_eq!(
        old.compare_inputs(&new),
        InputComparison::Changed(vec![Area::Manifests])
    );
    assert_eq!(
        old.select_wheel(KEY, 3)
            .unwrap()
            .1
            .check_bytes(&b"abc"[..], 3),
        Ok(3)
    );
    assert_eq!(
        new.select_wheel(KEY, 3)
            .unwrap()
            .1
            .check_bytes(&b"abc"[..], 3),
        Err(IntegrityError::DigestMismatch)
    );
    old.wheel_reviews.append(&mut new.wheel_reviews);
    assert_eq!(old.select_wheel(KEY, 3).unwrap_err(), Ambiguous);
    assert_eq!(old.wheel_storage_keys([0; 32]).unwrap_err(), Ambiguous);
}

#[test]
fn hidden_build_and_tag_stay_with_the_exact_candidate_even_for_equal_pins() {
    let original = lock(ABC);
    for replacement in ["1canary-py3-none-any", "cp312-none-any"] {
        let mut first = selected(&original, "job.py");
        let changed = original.replacen("py3-none-any", replacement, 1);
        let mut other = selected(&changed, "job.py");
        let candidate = first.select_wheel(KEY, 3).unwrap().1;
        let identity: WheelIdentity = candidate.identity();
        assert!(identity.matches_release("PKG", "1"));
        assert!(identity.matches_tag("py3-none-any", None));
        assert!(!identity.matches_tag("py3-none-any", Some("")));
        let alternative = other.select_wheel(KEY, 3).unwrap().1;
        assert!(!alternative.identity().matches_tag("py3-none-any", None));
        assert_eq!(candidate.check_bytes(&b"abc"[..], 3), Ok(3));
        assert_eq!(alternative.check_bytes(&b"abc"[..], 3), Ok(3));
        assert_eq!(format!("{candidate:?}"), format!("{alternative:?}"));
        assert_eq!(
            serde_json::to_value(alternative).unwrap(),
            serde_json::json!({"wheel":1,"bytes":3,"sha256":true})
        );
        std::mem::swap(
            &mut first.wheel_reviews[0].candidates[0],
            &mut other.wheel_reviews[0].candidates[0],
        );
        assert_eq!(first.generation_evidence(), None);
        assert_eq!(
            first.select_wheel(KEY, 3).unwrap_err(),
            WheelChoiceError::Changed
        );
        assert_eq!(
            first.wheel_storage_keys([0; 32]).unwrap_err(),
            WheelChoiceError::Changed
        );
    }
}

#[test]
fn a_display_edit_cannot_redirect_an_existing_choice() {
    use WheelChoiceError::*;
    let mut plan = selected(&lock(ABC), "job.py");
    plan.wheel_reviews[0].candidates[1].wheel = 1;
    assert_eq!(plan.select_wheel(KEY, 3).unwrap_err(), Ambiguous);
    assert_eq!(plan.wheel_storage_keys([0; 32]).unwrap_err(), Ambiguous);
    plan.wheel_reviews[0].candidates[1].wheel = 2;
    plan.wheel_reviews[0].candidates[1].sha256 = true;
    assert_eq!(plan.generation_evidence(), None);
    // Validate even the display fields of normally omitted candidates.
    assert_eq!(plan.wheel_storage_keys([0; 32]).unwrap_err(), Changed);
    assert_eq!(
        plan.select_wheel(WheelKey { wheel: 2, ..KEY }, 3)
            .unwrap_err(),
        Changed
    );
    plan.wheel_reviews[0].candidates[1].sha256 = false;
    plan.wheel_reviews[0].candidates[0].bytes = Some(1);
    assert_eq!(plan.generation_evidence(), None);
    assert_eq!(plan.select_wheel(KEY, 1).unwrap_err(), Changed);
    plan.wheel_reviews[0].candidates[0].bytes = Some(3);
    plan.wheel_reviews[0].runtime = "other".into();
    assert_eq!(plan.select_wheel(KEY, 3).unwrap_err(), Changed);
    assert_eq!(plan.wheel_storage_key(KEY, 3, [0; 32]), Err(Changed));
}

#[test]
fn storage_is_private_to_the_scope_and_lock_source_even_with_the_same_pin() {
    let lock = lock(ABC).replace(
        "[[package]]",
        "[[package]]\nsource={registry='https://first.invalid'}",
    );
    let old = selected(&lock, "job.py");
    let new = selected(&lock.replace("first.invalid", "second.invalid"), "job.py");
    let scope = [7; 32];
    let key = old.wheel_storage_key(KEY, 3, scope).unwrap();
    assert_ne!(key, old.wheel_storage_key(KEY, 3, [8; 32]).unwrap());
    assert_ne!(key, new.wheel_storage_key(KEY, 3, scope).unwrap());
    assert_eq!(key, old.wheel_storage_key(KEY, u64::MAX, scope).unwrap());
    assert_eq!(
        old.wheel_storage_key(KEY, 2, scope),
        Err(WheelChoiceError::LimitExceeded)
    );
    let debug = format!("{old:?}");
    let json = serde_json::to_string(&old).unwrap();
    for private in [scope, key] {
        assert!(!debug.contains(&format!("{private:?}")));
        assert!(!json.contains(&serde_json::to_string(&private).unwrap()));
    }
    for private in ["first.invalid", ABC] {
        assert!(!debug.contains(private) && !json.contains(private));
    }
}

#[test]
fn storage_follows_the_selected_target_and_wheel_across_task_edits() {
    let lock = format!(
        r#"[[package]]
        name = "pkg"
        version = "1"
        wheels = [
          {{ filename = "pkg-1-py3-none-any.whl", size = 3, hash = "sha256:{ABC}" }},
          {{ filename = "pkg-1-1-py3-none-any.whl", size = 3, hash = "sha256:{ABC}" }},
        ]"#
    );
    let review = |task, target, code| {
        let project = Project([
            (
                ".slingy",
                r#"slingy 1 project "test"
            target desk { os "macos" arch "arm64" }
            target host { os "linux" arch "x86_64" }
            runtime py { using "cpython" version "3.12" }
            packages main { using "uv" into @py from "pyproject.toml" }
            task first { using @main run @py "job.py" }
            task second { using @main run @py "job.py" }"#,
            ),
            ("job.py", code),
            ("pyproject.toml", "project.dependencies=['pkg']"),
            ("uv.lock", &lock),
        ]);
        let request = Request {
            task: Some(task),
            target: Some(target),
            case: None,
        };
        plan(&project, request).unwrap().1.unwrap()
    };
    let initial = review("first", "desk", "pass");
    let changed = review("first", "desk", "value = 1");
    assert_eq!(
        initial.compare_inputs(&changed),
        InputComparison::Changed(vec![Area::Python])
    );
    let lookup = |p: &Plan, wheel| {
        p.wheel_storage_key(WheelKey { wheel, ..KEY }, 3, [0; 32])
            .unwrap()
    };
    let key = lookup(&initial, 1);
    let second = review("second", "desk", "pass");
    assert_eq!(key, lookup(&changed, 1));
    assert_eq!(key, lookup(&second, 1));
    // Reusing the same wheel cannot carry readiness across tasks.
    assert_ne!(
        initial.generation_evidence().unwrap(),
        second.generation_evidence().unwrap()
    );
    assert_ne!(key, lookup(&review("first", "host", "pass"), 1));
    assert_ne!(key, lookup(&initial, 2));
}

#[test]
fn inventory_preserves_order_and_positions_and_only_includes_complete_pins() {
    let row = |digest| lock(digest).replace("size = 0,", "size = 4,");
    let reviewed = selected(&format!("{}{}", row(ABC), row(XYZ)), "job.py");
    let scope = [7; 32];
    let batch = reviewed.wheel_storage_keys(scope).unwrap();
    let actual: Vec<_> = batch
        .iter()
        .map(|entry| (entry.review.row, entry.candidate.wheel))
        .collect();
    // Leave out a digestless file, a missing size and an incompatible tag.
    assert_eq!(actual, [(1, 1), (1, 4), (2, 1), (2, 4)]);
    for entry in batch {
        let key = WheelKey {
            packages: &entry.review.packages,
            row: entry.review.row,
            wheel: entry.candidate.wheel,
        };
        let expected = reviewed.wheel_storage_key(key, u64::MAX, scope).unwrap();
        assert_eq!(entry.storage_key(), expected);
        assert!(!format!("{entry:?}").contains(&format!("{expected:?}")));
    }

    let no_pin = selected(&lock("invalid"), "job.py");
    assert!(no_pin.wheel_storage_keys(scope).unwrap().is_empty());
    let no_wheel = selected("[[package]]\nname='pkg'\nversion='1'", "job.py");
    assert!(no_wheel.wheel_storage_keys(scope).unwrap().is_empty());
    let no_packages = Project([
        (
            ".slingy",
            r#"slingy 1 project "test"
            runtime py { using "cpython" version "3.12" }
            task job { run @py "job.py" }"#,
        ),
        ("job.py", "pass"),
    ]);
    let empty = plan(&no_packages, Request::default()).unwrap().1.unwrap();
    assert!(empty.wheel_storage_keys(scope).unwrap().is_empty());
}

#[test]
fn failed_observations_are_not_an_empty_inventory() {
    struct Unreadable<'a>(Project<'a, 4>);
    impl Source for Unreadable<'_> {
        fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
            if path == "job.py" {
                return Err("unavailable".into());
            }
            self.0.read(path, limit)
        }
        fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
            self.0.probe(path)
        }
        fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
            self.0.identity(path)
        }
    }
    let lock = lock(ABC);
    let project = Unreadable(Project([
        (
            ".slingy",
            r#"slingy 1 project "test"
            runtime py { using "cpython" version "3.12" }
            packages main { using "uv" into @py from "pyproject.toml" }
            task job { using @main run @py "job.py" }"#,
        ),
        ("job.py", "pass"),
        ("pyproject.toml", "project.dependencies=['pkg']"),
        ("uv.lock", &lock),
    ]));
    let incomplete = plan(&project, Request::default()).unwrap().1.unwrap();
    assert_eq!(
        incomplete.wheel_storage_keys([0; 32]).unwrap_err(),
        WheelChoiceError::Incomplete
    );
}

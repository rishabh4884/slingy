use sha2::{Digest, Sha256};
use slingy_core::artifact::IntegrityError;
use slingy_core::inspection::plan::{Request, plan};
use slingy_core::inspection::{Entry, Source};

struct Project<'a>([(&'a str, &'a str); 4]);

impl Source for Project<'_> {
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

#[test]
fn wheel_bytes_are_checked_against_their_exact_lock_row_and_position() {
    // Identical distribution, version, filename and length. Only the lock row
    // distinguishes the two pins. Malformed earlier entries still occupy slots.
    let first = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let second = "3608bca1e44ea6c4d268eb6db02260269892c0b42b86bbf1e77a6fa16c3c9282";
    let lock = format!(
        r#"
        [[package]]
        name = "pkg"
        version = "1"
        source = {{registry="https://canary-one.invalid"}}
        wheels = [
            false,
            {{filename="canary.whl", hash="sha256:{second}", size=3}},
            {{url="https://canary-one.invalid/pkg-1-py3-none-any.whl?token=canary", hash="sha256:{first}", size=3}},
            {{filename="pkg-1-1-py3-none-any.whl", hash="sha256:canary", size=3}},
        ]
        [[package]]
        name = "pkg"
        version = "1"
        source = {{registry="https://canary-two.invalid"}}
        wheels = [
            {{size=3, hash="sha256:{first}"}},
            {{filename="canary-1-py3-none-any.whl", hash="sha256:{first}", size=3}},
            {{url="https://canary-two.invalid/pkg-1-py3-none-any.whl", hash="sha256:{second}", size=3}},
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
        let review = plan.wheel_reviews.iter().find(|r| r.row == row).unwrap();
        let candidate = &review.candidates[0];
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
        for hidden in [first, second, "canary", ".whl"] {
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

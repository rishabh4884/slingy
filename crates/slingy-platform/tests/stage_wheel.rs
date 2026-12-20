//! Stage synthetic bytes using a candidate from an actual project review.
use slingy_core::artifact::IntegrityError;
use slingy_core::inspection::plan::{Candidate, Request, plan};
use slingy_platform::Project;
use slingy_platform::staging::{StageError, StagedWheel, stage_wheel};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const DATA: &[u8] = b"wheel-content-canary";
const HASH: &str = "b37f4aa6265d350d18056b2948cf5009fd86730a028038f50466191f63af1941";
const LIMIT: u64 = DATA.len() as u64;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "stage-canary-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        let mut private = fs::DirBuilder::new();
        private.mode(0o700).create(&path).unwrap();
        let fixture = Self(path);
        private.create(fixture.0.join("scratch")).unwrap();
        fs::write(fixture.0.join("scratch/keep"), b"existing").unwrap();
        fixture
    }

    fn candidate(&self) -> Candidate {
        let path = self.0.join("project");
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join(".slingy"),
            r#"slingy 1 project "test"
            runtime py { using "cpython" version "3.12" }
            packages deps { using "uv" into @py from "pyproject.toml" }
            task job { using @deps run @py "job.py" }"#,
        )
        .unwrap();
        fs::write(path.join("job.py"), "pass").unwrap();
        fs::write(path.join("pyproject.toml"), "project.dependencies=['pkg']").unwrap();
        fs::write(
            path.join("uv.lock"),
            format!(
                r#"[[package]]
            name = "pkg"
            version = "1"
            wheels = [{{filename="pkg-1-py3-none-any.whl", size={LIMIT}, hash="sha256:{HASH}"}}]"#
            ),
        )
        .unwrap();
        let project = Project::open(&path).unwrap();
        let (report, review) = plan(&project, Request::default()).unwrap();
        assert!(report.is_valid(), "{:?}", report.diagnostics);
        review.unwrap().wheel_reviews[0].candidates.remove(0)
    }

    fn check(&self) {
        let dir = self.0.join("scratch");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(fs::read(dir.join("keep")).unwrap(), b"existing");
    }

    fn stage(&self, candidate: &Candidate, input: impl Read) -> Result<StagedWheel, StageError> {
        let dir = File::open(self.0.join("scratch")).unwrap();
        let result = stage_wheel(&dir, candidate, Observed(self, input), LIMIT);
        self.check();
        result
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Inspect the directory between chunks, including the final EOF probe.
struct Observed<'a, R>(&'a Fixture, R);
impl<R: Read> Read for Observed<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.check();
        let n = buf.len().min(7);
        self.1.read(&mut buf[..n])
    }
}

#[test]
fn only_the_verified_bytes_survive_a_change_to_the_source() {
    let fixture = Fixture::new();
    let source = fixture.0.join("input");
    fs::write(&source, DATA).unwrap();
    let mut wheel = fixture
        .stage(&fixture.candidate(), File::open(&source).unwrap())
        .unwrap();
    fs::write(source, b"changed").unwrap();
    let debug = format!("{wheel:?}");
    for hidden in ["canary", HASH, &format!("{DATA:?}"), "179, 127, 74, 166"] {
        assert!(!debug.contains(hidden));
    }
    let mut bytes = vec![];
    wheel.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, DATA);
    drop(wheel);
    fixture.check();
}

#[test]
fn incomplete_or_changed_inputs_leave_no_staged_file() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("canary"))
        }
    }
    let fixture = Fixture::new();
    let candidate = fixture.candidate();
    for (data, expected) in [
        (&DATA[..4], IntegrityError::SizeMismatch),
        (&b"wheel-content-canary!"[..], IntegrityError::SizeMismatch),
        (&b"wheel-content-CANARY"[..], IntegrityError::DigestMismatch),
    ] {
        let err = fixture.stage(&candidate, data).unwrap_err();
        assert!(matches!(err, StageError::Integrity(issue) if issue == expected));
    }
    let err = fixture.stage(&candidate, DATA.chain(Broken)).unwrap_err();
    assert!(matches!(err, StageError::Integrity(IntegrityError::Read)));
    assert!(!format!("{err:?}").contains("canary"));
}

#[test]
fn staging_keeps_the_original_limit_even_if_display_fields_change() {
    let fixture = Fixture::new();
    let mut candidate = fixture.candidate();
    candidate.bytes = Some(0);
    candidate.sha256 = false;
    let dir = File::open(fixture.0.join("scratch")).unwrap();
    let mut input = DATA;
    let error = stage_wheel(&dir, &candidate, &mut input, LIMIT - 1).unwrap_err();
    assert_eq!(error, StageError::Integrity(IntegrityError::LimitExceeded));
    assert_eq!(input, DATA);
    fixture.check();
    let mut wheel = fixture.stage(&candidate, DATA).unwrap();
    let mut bytes = vec![];
    wheel.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, DATA);
}

#[test]
fn invalid_scratch_handles_are_rejected_before_consuming_input() {
    let fixture = Fixture::new();
    let candidate = fixture.candidate();
    let dir = fixture.0.join("scratch");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();
    for path in [dir.join("keep"), dir] {
        let handle = File::open(path).unwrap();
        let mut input = DATA;
        let err = stage_wheel(&handle, &candidate, &mut input, LIMIT).unwrap_err();
        assert!(matches!(err, StageError::Directory));
        assert_eq!(input, DATA);
        fixture.check();
    }
}

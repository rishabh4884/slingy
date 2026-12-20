//! Opt-in trial with one disposable project. Only the embedded program and
//! fixed host tools may execute. Never take commands from a checkout.
#![forbid(unsafe_code)]

#[path = "export/evidence.rs"]
mod evidence;
#[cfg(target_os = "macos")]
#[path = "export/homebrew.rs"]
mod homebrew;
#[path = "export/launch.rs"]
mod launch;
#[path = "support/python.rs"]
mod python;

use launch::{Role, collect, restricted};
use slingy_core::inspection::plan::{
    CheckOutcome, InputComparison, Plan, Readiness, Request, plan,
};
use slingy_platform::{Project, machine};
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const SUBJECT: &str = "out/clip.mp4";
// A zlib stream containing the 30 luma levels 32, 38, ..., 206.
const SAMPLE: &[u8] = &[
    120, 156, 83, 80, 211, 49, 178, 176, 115, 241, 10, 8, 139, 73, 202, 200, 43, 169, 106, 104,
    235, 153, 52, 99, 222, 146, 85, 27, 182, 237, 57, 116, 226, 28, 0, 163, 152, 13, 243,
];
const SCRIPT: &str = r#"
import errno, os, subprocess, sys, zlib
assert sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
assert 'HOME' not in os.environ and 'PYTHONPATH' not in os.environ
with open(os.environ['SAMPLE'], 'rb') as stream:
    levels = zlib.decompress(stream.read(64))
assert len(levels) == 30
# The launch grants the selected sample only. A nearby real file exists
# in both runs and must remain inaccessible after the encoder is added.
try:
    open(os.environ['SAMPLE'] + '.adjacent', 'rb')
except OSError as error:
    assert error.errno in (errno.EACCES, errno.EPERM, errno.ENOENT)
else:
    sys.exit(43)
frames = b''.join(bytes([level]) * 256 + bytes([128]) * 128 for level in levels)
try:
    subprocess.run([
        'ffmpeg', '-nostdin', '-v', 'error', '-n', '-threads', '1',
        '-f', 'rawvideo', '-pixel_format', 'yuv420p', '-video_size', '16x16',
        '-framerate', '1', '-i', 'pipe:0', '-filter_threads', '1',
        '-vf', 'scale=1920:1080:flags=neighbor', '-frames:v', '30',
        '-c:v', 'libx264', '-threads', '1', '-preset', 'ultrafast', '-qp', '0',
        '-pix_fmt', 'yuv420p', '-f', 'mp4', sys.argv[1]
    ], input=frames, timeout=25, check=True)
except OSError as error:
    if error.filename == 'ffmpeg' and error.errno in (errno.EACCES, errno.EPERM, errno.ENOENT):
        sys.exit(42)
    raise
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "slingy-export-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        let fixture = Self(root);
        fs::write(fixture.0.join("sample.z"), SAMPLE).unwrap();
        fs::write(fixture.0.join("sample.z.adjacent"), b"control").unwrap();
        fs::write(fixture.0.join("job.py"), SCRIPT).unwrap();
        fixture
    }

    fn define(&self, declared: bool) {
        let (os, arch) = machine();
        let tool = if declared {
            r#"tool encoder { using "ffmpeg" from "system" version "*" requires "h264" }"#
        } else {
            ""
        };
        let uses = if declared { "using @encoder" } else { "" };
        fs::write(
            self.0.join(".slingy"),
            format!(
                r#"slingy 1 project "test"
            target host {{ os "{os}" arch "{arch}" }}
            runtime py {{ using "cpython" version "3" }}
            input sample {{ from "sample.z" expose as "SAMPLE" }}
            input full {{ from private "unavailable" expose as "SAMPLE" }}
            {tool}
            task export {{ {uses} reading @sample or @full run @py "job.py" "{SUBJECT}" }}
            check clip {{ for @export with @sample expect video "{SUBJECT}" {{
                codec "h264" resolution 1920 x 1080 duration 30s within 100ms
            }} timeout 2m }}
        "#
            ),
        )
        .unwrap();
    }

    fn review(&self, declared: bool) -> Plan {
        let project = Project::open(&self.0).unwrap();
        let request = Request {
            case: Some("sample"),
            ..Request::default()
        };
        let (report, plan) = plan(&project, request).unwrap();
        let plan = plan.expect("invalid trial definition");
        assert_eq!(plan.readiness, Readiness::ReviewRequired);
        assert_eq!(plan.checks, ["clip"]);
        assert_eq!(report.python.len(), 1);
        let link = &report.python[0].tool_links["ffmpeg"][0];
        assert_eq!(link.task, "export");
        assert_eq!(link.declarations.is_empty(), !declared);
        assert_eq!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "undeclared_tool"),
            !declared
        );
        plan
    }

    fn fresh_output(&self) -> std::io::Result<()> {
        DirBuilder::new().mode(0o700).create(self.0.join("out"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn changed_sample_invalidates_the_result_even_with_the_same_passive_review() {
    let project = Fixture::new();
    project.define(true);
    let reader = Project::open(&project.0).unwrap();
    let reviewed = project.review(true);
    let original = reader.revision("sample.z", 64).unwrap().unwrap();
    let mut changed = SAMPLE.to_vec();
    changed[2] ^= 1;
    fs::write(project.0.join("sample.z"), changed).unwrap();

    // Passive review never reads the dataset. A check also needs explicit
    // input evidence even when the plan, path and file length still match.
    assert_eq!(
        reviewed.compare_inputs(&project.review(true)),
        InputComparison::SameObservations
    );
    let current = reader.revision("sample.z", 64).unwrap().unwrap();
    assert!(!original.same_contents(&current));
}

#[test]
fn stale_output_cannot_be_admitted_even_when_its_name_matches() {
    let project = Fixture::new();
    project.define(false);
    let before = project.review(false);
    project.define(true);
    assert!(matches!(
        before.compare_inputs(&project.review(true)),
        InputComparison::Changed(_)
    ));
    project.fresh_output().unwrap();
    let path = project.0.join(SUBJECT);
    fs::write(&path, b"previous").unwrap();
    assert_eq!(
        project.fresh_output().unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(path).unwrap(), b"previous");
}

#[cfg(target_os = "macos")]
const BIN: &str = "/opt/homebrew/bin";
#[cfg(target_os = "linux")]
const BIN: &str = "/usr/bin";

fn run(project: &Fixture, python: &Path, encoder: &Path, grant: bool, log: &Path) {
    let root = &project.0;
    let mut cmd = restricted(
        root,
        Role::Export {
            python,
            encoder: grant.then_some(encoder),
        },
    );
    #[cfg(target_os = "linux")]
    let search = Path::new(BIN); // The bind destination inside the namespace.
    #[cfg(target_os = "macos")]
    let search = encoder.parent().unwrap();
    cmd.env_clear()
        .env("SAMPLE", root.join("sample.z"))
        .env("PATH", search)
        .args(["-I", "-S", "-B", "-c", SCRIPT])
        .arg(root.join(SUBJECT));
    let (step, expected) = if grant {
        ("encode", 0)
    } else {
        ("missing", 42)
    };
    assert!(collect(cmd, log, step, expected).is_empty());
}

#[test]
#[ignore = "requires trusted installed FFmpeg with libx264, FFprobe and the native trial launcher"]
fn protected_export() {
    let python = python::interpreter().expect("missing system Python");
    let encoder = Path::new(BIN)
        .join("ffmpeg")
        .canonicalize()
        .expect("missing FFmpeg");
    let probe = Path::new(BIN)
        .join("ffprobe")
        .canonicalize()
        .expect("missing FFprobe");
    assert!(encoder.is_file() && probe.is_file() && encoder.parent() == probe.parent());
    let project = Fixture::new();
    project.define(false);
    let before = project.review(false);
    let root = &project.0;
    let reader = Project::open(root).unwrap();
    let sample = || reader.revision("sample.z", 64).unwrap().unwrap();
    let input = sample();
    project.define(true);
    let reviewed = project.review(true);
    assert!(matches!(
        before.compare_inputs(&reviewed),
        InputComparison::Changed(_)
    ));
    // Change only access to the tool. Keep each result out of reach of the
    // later runs and start each launch with a newly created destination.
    let mut version = None;
    for (attempt, grant) in [("first", true), ("without", false), ("restored", true)] {
        let log = root.join(attempt);
        DirBuilder::new().mode(0o700).create(&log).unwrap();
        project.fresh_output().expect("refusing to reuse output");
        assert_eq!(
            reviewed.compare_inputs(&project.review(true)),
            InputComparison::SameObservations
        );
        assert_eq!(sample(), input);
        let started = Instant::now();
        run(&project, &python, &encoder, grant, &log);
        let output = root.join("out");
        if grant {
            let release = verify(
                &reader,
                root,
                &log,
                &encoder,
                &probe,
                &reviewed.verification[0],
                started,
            );
            if let Some(previous) = version.replace(release.clone()) {
                assert_eq!(previous, release);
            }
        } else {
            assert_eq!(fs::read_dir(&output).unwrap().count(), 0);
        }
        assert_eq!(
            reviewed.compare_inputs(&project.review(true)),
            InputComparison::SameObservations
        );
        assert_eq!(sample(), input);
        fs::rename(output, log.join("result")).unwrap();
    }
    assert_eq!(
        fs::read(root.join("sample.z.adjacent")).unwrap(),
        b"control"
    );
    let (os, arch) = machine();
    eprintln!("Video reader   {os}/{arch}   FFprobe {}", version.unwrap());
    eprintln!(
        "Video export   exercised   passed, encoder withheld at lookup, passed after restore. H.264 1920x1080, 30 s within 100 ms, all 30 decoded frames matched twice"
    );
}

fn verify(
    reader: &Project,
    root: &Path,
    log: &Path,
    encoder: &Path,
    probe: &Path,
    check: &slingy_core::inspection::plan::Verification,
    started: Instant,
) -> String {
    let movie = root.join(SUBJECT);
    let revision = || {
        reader
            .revision(SUBJECT, 4_194_304)
            .unwrap()
            .expect("missing movie")
    };
    let before = revision();
    let mut inspect = restricted(root, Role::Read(probe));
    inspect
        .env_clear()
        .args([
            "-v",
            "error",
            "-threads",
            "1",
            "-count_frames",
            "-show_entries",
            "program_version=version:stream=codec_name,width,height,duration,nb_read_frames",
            "-of",
            "default=noprint_wrappers=1",
            "-i",
        ])
        .arg(&movie);
    let text = collect(inspect, log, "probe", 0);
    let (version, stream) = text.split_once('\n').expect("missing FFprobe version");
    let version = version
        .strip_prefix("version=")
        .expect("missing program version");
    let release = version.split(['-', '+']).next().unwrap();
    assert!(release.len() <= 32 && release.split('.').all(|n| n.parse::<u32>().is_ok()));
    let measured = evidence::measurement(stream).expect("incomplete video evidence");

    let mut decode = restricted(root, Role::Read(encoder));
    decode
        .env_clear()
        .args(["-nostdin", "-v", "error", "-xerror", "-threads", "1", "-i"])
        .arg(&movie)
        .args([
            "-map",
            "0:v:0",
            "-threads",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "framehash",
            "-hash",
            "sha256",
            "pipe:1",
        ]);
    let frames = collect(decode, log, "decode", 0);
    let mut levels = (32..212).step_by(6).collect::<Vec<u8>>();
    assert!(
        evidence::pixels_match(&frames, &levels),
        "decoded frame mismatch"
    );
    assert_eq!(
        check.compare(SUBJECT, started.elapsed(), &[measured]),
        CheckOutcome::Matched
    );
    // A different source can have identical dimensions, codec and duration.
    levels[0] += 1;
    assert!(!evidence::pixels_match(&frames, &levels));
    assert_eq!(before, revision(), "movie changed during inspection");
    release.to_owned()
}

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
#[cfg(target_os = "macos")]
#[path = "support/limit.rs"]
mod limit;
#[path = "export/pipeline.rs"]
mod pipeline;
#[path = "support/python.rs"]
mod python;
#[path = "export/transfer.rs"]
mod transfer;
#[path = "export/wheel.rs"]
mod wheel;

use launch::{Role, collect, collect_reader, restricted};
use slingy_core::inspection::PackageMatch;
use slingy_core::inspection::doctor::{Machine, PlatformMatch, diagnose};
use slingy_core::inspection::plan::{
    CheckOutcome, InputComparison, Measurement, Plan, Readiness, Request, plan,
};
use slingy_platform::{FileRevision, Project, machine};
use std::fs::{self, DirBuilder};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const SUBJECT: &str = "out/clip.mp4";
// A zlib stream containing the 30 luma levels 32, 38, ..., 206.
const SAMPLE: &[u8] = &[
    120, 156, 83, 80, 211, 49, 178, 176, 115, 241, 10, 8, 139, 73, 202, 200, 43, 169, 106, 104,
    235, 153, 52, 99, 222, 146, 85, 27, 182, 237, 57, 116, 226, 28, 0, 163, 152, 13, 243,
];
const SCRIPT: &str = r#"
import errno, os, subprocess, sys, zipimport
from importlib import metadata
assert sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
assert 'HOME' not in os.environ and 'PYTHONPATH' not in os.environ
archive, app = sys.argv[2:]
sys.path[:0] = [app, archive]
import framelevels
dist, = metadata.distributions(path=[archive])
assert dist.metadata['Name'] == 'framelevels' and dist.version == '1.0'
assert 'framelevels.py' in {str(path) for path in dist.files}
origin = framelevels.__spec__.origin
assert framelevels.__version__ == dist.version
if origin == os.path.join(app, 'framelevels.py'):
    print('local origin with matching version')
    sys.exit(44)
assert isinstance(framelevels.__loader__, zipimport.zipimporter)
assert framelevels.__loader__.archive == archive
assert origin == archive + '/framelevels.py'
with open(os.environ['SAMPLE'], 'rb') as stream:
    levels = framelevels.unpack(stream.read(64))
assert len(levels) == 30
# The launch grants the selected sample only. A nearby real file exists
# throughout the trial and must stay inaccessible with the encoder present.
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
        print('ffmpeg lookup denied or absent')
        sys.exit(42)
    raise
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn empty() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "slingy-export-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }

    fn new() -> Self {
        let fixture = Self::empty();
        fs::write(fixture.0.join("sample.z"), SAMPLE).unwrap();
        fs::write(fixture.0.join("sample.z.adjacent"), b"control").unwrap();
        fs::create_dir(fixture.0.join("app")).unwrap();
        fs::write(fixture.0.join("app/job.py"), SCRIPT).unwrap();
        fs::write(
            fixture.0.join("pyproject.toml"),
            "project.dependencies=['framelevels==1.0']",
        )
        .unwrap();
        fs::write(fixture.0.join("uv.lock"), format!(
            "version=1\n[[package]]\nname='framelevels'\nversion='1.0'\nwheels=[{{filename='{}',size={},hash='sha256:{}'}}]\n",
            wheel::FILENAME, wheel::SIZE, wheel::SHA256,
        )).unwrap();
        fixture
    }

    fn define(&self, declared: bool) {
        let tool = if declared {
            r#"tool encoder { using "ffmpeg" from "system" version "*" requires "h264" }"#
        } else {
            ""
        };
        let uses = if declared { ", @encoder" } else { "" };
        fs::write(
            self.0.join(".slingy"),
            format!(
                r#"slingy 1 project "test"
            target macarm {{ os "macos" arch "aarch64" }}
            target macintel {{ os "macos" arch "x86_64" }}
            target linuxarm {{ os "linux" arch "aarch64" }}
            target linuxintel {{ os "linux" arch "x86_64" }}
            runtime py {{ using "cpython" version "3" }}
            packages libs {{ using "uv" into @py from "pyproject.toml" locked by "uv.lock" }}
            input sample {{ from "sample.z" expose as "SAMPLE" }}
            input full {{ from private "unavailable" expose as "SAMPLE" }}
            {tool}
            task export {{ using @libs{uses} reading @sample or @full run @py "app/job.py" "{SUBJECT}" }}
            check clip {{ for @export with @sample expect video "{SUBJECT}" {{
                codec "h264" resolution 1920 x 1080 duration 30s within 100ms
            }} timeout 2m }}
        "#
            ),
        )
        .unwrap();
    }

    fn review(&self, declared: bool) -> Plan {
        self.review_import(declared, PackageMatch::DeclaredName)
    }

    fn review_import(&self, declared: bool, expected: PackageMatch) -> Plan {
        let project = Project::open(&self.0).unwrap();
        // This trial runs only the embedded program. Reject a checkout with
        // even a one-byte difference from the program we are about to run.
        assert!(project.read("app/job.py", SCRIPT.len()).unwrap().as_deref() == Some(SCRIPT));
        let (report, plan) = plan(&project, sample_request()).unwrap();
        let plan = plan.expect("invalid trial definition");
        assert_eq!(plan.readiness, Readiness::ReviewRequired);
        assert_eq!(plan.checks, ["clip"]);
        assert_eq!(plan.verification.len(), 1);
        let check = &plan.verification[0];
        assert_eq!(check.assertions(), ["codec", "resolution", "duration"]);
        assert_eq!(check.timeout(), Duration::from_secs(120));
        let (os, arch) = machine();
        let diagnosis = diagnose(&report, &plan, Machine { os, arch });
        assert_eq!(diagnosis.platform_match, PlatformMatch::SameFamily);
        assert!(
            !diagnosis
                .findings
                .iter()
                .any(|f| f.code == "private_input_unverified")
        );
        let job = report
            .python
            .iter()
            .find(|file| file.path == "app/job.py")
            .unwrap();
        assert_eq!(job.packages["framelevels"].kind, expected);
        assert_eq!(
            diagnosis
                .findings
                .iter()
                .any(|f| f.code == "possible_shadow"),
            expected == PackageMatch::PossibleShadow
        );
        assert_eq!(job.packages["framelevels"].locked, ["1.0"]);
        assert_eq!(plan.wheel_reviews.len(), 1);
        assert_eq!(plan.wheel_reviews[0].candidates.len(), 1);
        let link = &job.tool_links["ffmpeg"][0];
        assert_eq!(link.task, "export");
        assert_eq!(link.declarations.is_empty(), !declared);
        // Declaring the encoder resolves its name. Its lifetime still needs
        // supervision, even on a machine where the export already worked.
        let supervision = diagnosis
            .findings
            .iter()
            .find(|f| f.code == "child_process_supervision_unverified")
            .unwrap();
        assert_eq!(supervision.component, "export");
        assert!(supervision.detail.contains("app/job.py:"));
        assert_eq!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "undeclared_tool"),
            !declared
        );
        plan
    }

    fn check_private_case(&self) {
        let project = Project::open(&self.0).unwrap();
        let request = Request {
            case: Some("full"),
            target: Some(target()),
            ..Request::default()
        };
        let (report, selected) = plan(&project, request).unwrap();
        let selected = selected.unwrap();
        assert!(selected.verification.is_empty() && selected.checks.is_empty());
        let (os, arch) = machine();
        let diagnosis = diagnose(&report, &selected, Machine { os, arch });
        assert!(
            diagnosis
                .findings
                .iter()
                .any(|f| f.code == "private_input_unverified" && f.component == "full")
        );
        assert!(diagnosis.findings.iter().any(|f| f.code == "missing_check"));
    }

    fn fresh_output(&self) -> std::io::Result<()> {
        DirBuilder::new().mode(0o700).create(self.0.join("out"))
    }
}

fn sample_request() -> Request<'static> {
    Request {
        task: Some("export"),
        case: Some("sample"),
        target: Some(target()),
    }
}

fn target() -> &'static str {
    match machine() {
        ("macos", "aarch64") => "macarm",
        ("macos", "x86_64") => "macintel",
        ("linux", "x86_64") => "linuxintel",
        ("linux", "aarch64") => "linuxarm",
        _ => panic!("unsupported trial target"),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Attempt {
    Encode,
    WithholdEncoder,
    LocalModule,
}

fn run(
    project: &Fixture,
    python: &Path,
    encoder: &Path,
    wheel: &Path,
    log: &Path,
    attempt: Attempt,
) {
    let root = &project.0;
    let mut cmd = restricted(
        root,
        Role::Export {
            python,
            encoder: (attempt == Attempt::Encode).then_some(encoder),
            wheel,
            shadow: attempt == Attempt::LocalModule,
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
        .arg(root.join(SUBJECT))
        .arg(wheel)
        .arg(root.join("app"));
    let (step, expected, marker) = match attempt {
        Attempt::LocalModule => ("local", 44, "local origin with matching version\n"),
        Attempt::Encode => ("encode", 0, ""),
        Attempt::WithholdEncoder => ("missing", 42, "ffmpeg lookup denied or absent\n"),
    };
    assert!(
        collect(cmd, log, step, expected) == marker,
        "unexpected trial report"
    );
}

// Each checkout starts with its own Main, tool lookup, plan, input revision
// and privately prepared wheel. Only the Git tree travels between checkouts.
struct Prepared {
    main: wheel::Main,
    project: Fixture,
    reader: Project,
    reviewed: Plan,
    input: FileRevision,
    python: PathBuf,
    encoder: PathBuf,
    probe: PathBuf,
    storage: Fixture,
    archive: PathBuf,
    pinned: FileRevision,
}

impl Prepared {
    fn new(project: Fixture) -> Self {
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
        let reader = Project::open(&project.0).unwrap();
        let reviewed = project.review(true);
        let input = reader.revision("sample.z", 64).unwrap().unwrap();
        let main = wheel::Main::register(&project);
        let storage = Fixture::empty();
        let archive = main.prepare(&storage.0, &python, &reviewed);
        let pinned = package(&storage);
        Self {
            main,
            project,
            reader,
            reviewed,
            input,
            python,
            encoder,
            probe,
            storage,
            archive,
            pinned,
        }
    }

    fn attempt(&self, name: &str, attempt: Attempt) -> Option<String> {
        let root = &self.project.0;
        let log = root.join(name);
        DirBuilder::new().mode(0o700).create(&log).unwrap();
        self.project
            .fresh_output()
            .expect("refusing to reuse output");
        let expected = if attempt == Attempt::LocalModule {
            PackageMatch::PossibleShadow
        } else {
            PackageMatch::DeclaredName
        };
        let current = self.project.review_import(true, expected);
        match (attempt, self.reviewed.compare_inputs(&current)) {
            (Attempt::LocalModule, InputComparison::Changed(_)) => {}
            (Attempt::Encode | Attempt::WithholdEncoder, InputComparison::SameObservations) => {}
            _ => panic!("unexpected change in the reviewed trial"),
        }
        let recheck = || {
            assert_eq!(
                self.reader.revision("sample.z", 64).unwrap().unwrap(),
                self.input
            );
            assert_eq!(package(&self.storage), self.pinned);
            assert_eq!(
                fs::read(root.join("sample.z.adjacent")).unwrap(),
                b"control"
            );
        };
        recheck();
        let started = Instant::now();
        run(
            &self.project,
            &self.python,
            &self.encoder,
            &self.archive,
            &log,
            attempt,
        );
        let output = root.join("out");
        let version = if attempt == Attempt::Encode {
            let report = inspect_movie(self, &log, started, None, Reference::Original);
            assert!(report.matches(), "export failed independent video checks");
            Some(report.version)
        } else {
            assert_eq!(fs::read_dir(&output).unwrap().count(), 0);
            None
        };
        assert_eq!(
            current.compare_inputs(&self.project.review_import(true, expected)),
            InputComparison::SameObservations
        );
        recheck();
        fs::rename(output, log.join("result")).unwrap();
        version
    }
}

fn package(storage: &Fixture) -> FileRevision {
    Project::open(&storage.0)
        .unwrap()
        .revision(wheel::FILENAME, wheel::SIZE)
        .unwrap()
        .unwrap()
}

#[test]
#[ignore = "requires trusted installed FFmpeg with libx264, FFprobe and the native trial launcher"]
fn protected_export() {
    let project = Fixture::new();
    project.define(false);
    let before = project.review(false);
    project.define(true);
    let first = Prepared::new(project);
    assert!(matches!(
        before.compare_inputs(&first.reviewed),
        InputComparison::Changed(_)
    ));
    drop(before);
    let lock = first.reader.revision("uv.lock", 4096).unwrap().unwrap();
    let version = first.attempt("first", Attempt::Encode).unwrap();
    assert!(first.attempt("without", Attempt::WithholdEncoder).is_none());
    assert_eq!(first.attempt("restored", Attempt::Encode).unwrap(), version);

    let sender = first.project.0.clone();
    let storage = first.storage.0.clone();
    fs::write(sender.join("app/framelevels.py"), "__version__ = '1.0'\n").unwrap();
    assert!(first.attempt("local", Attempt::LocalModule).is_none());
    assert_eq!(
        first.reader.revision("uv.lock", 4096).unwrap().unwrap(),
        lock
    );

    // Keep the local shadow, logs, neighbour and previous results in place
    // during capture. The recipient must get none of them.
    let transfer = transfer::Transfer::capture(&sender);
    let home = first.main.home.0.clone();
    let original = first.main.registration.clone();
    drop(first);
    for removed in [sender, storage, home] {
        assert!(!removed.try_exists().unwrap());
    }
    let recipient = Fixture::empty();
    let tree = transfer.checkout(&recipient.0);
    // Replace the neighbour with a recipient-owned denial control.
    fs::File::create_new(recipient.0.join("sample.z.adjacent"))
        .unwrap()
        .write_all(b"control")
        .unwrap();
    let fresh = Prepared::new(recipient);
    assert!(fresh.main.registration.project_id() != original.project_id());
    assert!(fresh.main.registration.main_id() != original.main_id());
    assert!(lock.same_contents(&fresh.reader.revision("uv.lock", 4096).unwrap().unwrap()));
    assert_eq!(fresh.attempt("replay", Attempt::Encode).unwrap(), version);
    fresh.project.check_private_case();

    let (os, arch) = machine();
    eprintln!("Video reader   {os}/{arch}   FFprobe {version}");
    eprintln!(
        "Registered preparation   exercised   sender and Git replay each registered a fresh Main, rejected altered bytes and staged the approved wheel for export/sample"
    );
    eprintln!(
        "Offline source   exercised   both checkouts left the approved file unchanged and imported the staged copy after removal of the source library"
    );
    eprintln!(
        "Offline reuse   exercised   both checkouts started empty, retained one wheel across two approvals and reused it after reopening the store with unchanged Main"
    );
    eprintln!(
        "Offline inventory   exercised   each checkout still needed {} bytes after rejected input, then verified the retained wheel without its source and estimated zero further transfer bytes",
        wheel::SIZE
    );
    eprintln!(
        "Wheel expansion   exercised   both checkouts refused a one-byte shortfall, then measured {} bytes in four files before import",
        wheel::PAYLOAD
    );
    eprintln!(
        "Wheel RECORD   exercised   both checkouts verified the module and both metadata files against the internal SHA-256 entries before import"
    );
    eprintln!(
        "Wheel identity   exercised   both checkouts matched framelevels 1.0 and py3-none-any to the lock before import"
    );
    eprintln!(
        "Wheel destinations   exercised   both checkouts mapped four files under one library and counted five directories without installing"
    );
    eprintln!(
        "Wheel space   exercised   both checkouts estimated storage per file and checked a simulated shortfall without reserving space"
    );
    eprintln!(
        "Wheel extraction   exercised   each checkout independently extracted, imported and reverified its own read-only library"
    );
    eprintln!(
        "Python import   exercised   pinned wheel loaded, same-version local shadow detected, lock unchanged"
    );
    eprintln!(
        "Video export   exercised   passed, encoder withheld at lookup, passed after restore. H.264 1920x1080, 30 s within 100 ms, all 30 decoded frames matched twice"
    );
    eprintln!(
        "Git replay   exercised   tree {tree}   rebuilt wheel and matched all 30 frames after removing sender. Private case unverified"
    );
}

struct MovieReport {
    version: String,
    stream: String,
    check: CheckOutcome,
    pixels_match: bool,
}

impl MovieReport {
    fn matches(&self) -> bool {
        self.check == CheckOutcome::Matched && self.pixels_match
    }
}

#[derive(Clone, Copy)]
enum Reference {
    Original,
    Edited,
}

// Select the expected pixels from the approved input before inspecting the
// output. The reader knows nothing about how the workers exited.
fn inspect_movie(
    prepared: &Prepared,
    log: &Path,
    started: Instant,
    source: Option<&fs::File>,
    reference: Reference,
) -> MovieReport {
    let root = &prepared.project.0;
    // The platform brackets the descriptor case with revision checks.
    // Neither reader receives the movie's path or a grant to reopen it.
    let movie = match source {
        Some(_) => PathBuf::from("pipe:0"),
        None => root.join(SUBJECT),
    };
    let reader = |tool: &Path| match source {
        Some(_) => restricted(root, Role::ReadStream(tool)),
        None => restricted(root, Role::Read(tool)),
    };
    let revision = || {
        prepared
            .reader
            .revision(SUBJECT, 4_194_304)
            .unwrap()
            .expect("missing movie")
    };
    let before = source.is_none().then(revision);
    let mut inspect = reader(&prepared.probe);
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
    let text = collect_reader(inspect, log, "probe", source);
    let (version, stream) = text.split_once('\n').expect("missing FFprobe version");
    let version = version
        .strip_prefix("version=")
        .expect("missing program version");
    let release = version.split(['-', '+']).next().unwrap();
    assert!(release.len() <= 32 && release.split('.').all(|n| n.parse::<u32>().is_ok()));
    let measured = evidence::measurement(stream, 30).unwrap_or_else(|| {
        // The only other expected output in this fixture is the short clip.
        let short = evidence::measurement(stream, 12).expect("unexpected movie evidence");
        assert!(matches!(short, Measurement::Video { duration, .. }
            if duration == Duration::from_secs(12)));
        short
    });

    let mut decode = reader(&prepared.encoder);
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
    let frames = collect_reader(decode, log, "decode", source);
    let mut levels = (32..212).step_by(6).collect::<Vec<u8>>();
    if matches!(reference, Reference::Edited) {
        levels[29] += 1;
    }
    let pixels_match = evidence::pixels_match(&frames, &levels);
    let check = prepared.reviewed.verification[0].compare(SUBJECT, started.elapsed(), &[measured]);
    // A different source can have identical dimensions, codec and duration.
    if matches!(reference, Reference::Edited) {
        levels[29] -= 1;
    } else {
        levels[0] += 1;
    }
    assert!(!evidence::pixels_match(&frames, &levels));
    if let Some(before) = before {
        assert_eq!(before, revision(), "movie changed during inspection");
    }
    MovieReport {
        version: release.to_owned(),
        stream: stream.to_owned(),
        check,
        pixels_match,
    }
}

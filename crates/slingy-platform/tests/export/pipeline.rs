//! A separate fixed pipeline using the same sample and video checks.
//! The project task still launches its own encoder. This trial does not
//! execute that task or change the files in its Git tree.
use super::launch::{Role, collect, restricted};
use super::{Fixture, Prepared, SUBJECT, evidence, package, verify};
use slingy_core::inspection::plan::{CheckOutcome, InputComparison, Measurement};
use slingy_platform::Project;
use slingy_platform::supervision::{DirectSession, Reservation, ReserveError};
use std::fs::{self, File};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

// Only raw frames go to stdout. The controller receives fixed markers on
// stderr and is the sole writer of the one-byte continuation request.
const PRODUCER: &str = r#"
import errno, os, signal, sys, zipimport
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGALRM})
signal.alarm(30)
archive, sample = sys.argv[1:]
if sys.platform == 'darwin':
    import resource
    assert resource.getrlimit(resource.RLIMIT_NPROC) == (0, 0)
sys.path.insert(0, archive)
import framelevels
assert isinstance(framelevels.__loader__, zipimport.zipimporter)
assert framelevels.__loader__.archive == archive
with open(sample, 'rb') as stream:
    levels = framelevels.unpack(stream.read(64))
assert len(levels) == 30
# Even while the encoder writes the movie, the producer must not be
# able to put its own files in the same directory.
try:
    open(os.path.join(os.path.dirname(sample), 'out', 'unexpected'), 'xb')
except OSError as error:
    assert error.errno in (errno.EPERM, errno.EACCES, errno.ENOENT)
else:
    sys.exit(47)

def emit(values):
    for value in values:
        sys.stdout.buffer.write(bytes([value]) * 256 + bytes([128]) * 128)
    sys.stdout.buffer.flush()

emit(levels[:12])
os.write(2, b'R')
request = os.read(0, 1)
if request == b'':
    os.write(2, b'C')
    sys.exit(45)
if request != b'G':
    sys.exit(46)
emit(levels[12:])
os.write(2, b'D')
"#;

const CONFIRM: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Cancel,
    Crash,
    Resume,
}

fn run(prepared: &Prepared, log: &Path, action: Action, session: &mut DirectSession) {
    let root = &prepared.project.0;
    let movie = root.join(SUBJECT);
    let mut producer = restricted(
        root,
        Role::Producer {
            python: &prepared.python,
            wheel: &prepared.archive,
        },
    );
    producer
        .env_clear()
        .current_dir("/")
        .args(["-I", "-S", "-B", "-c"]);
    // Only the new interpreter changes its own limits. Do this before
    // loading any sample or package code. The Mac profile also omits fork.
    #[cfg(target_os = "macos")]
    producer
        .arg(super::limit::LIMIT_AND_EXEC)
        .arg(&prepared.python);
    producer
        .arg(PRODUCER)
        .arg(&prepared.archive)
        .arg(root.join("sample.z"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(File::create_new(log.join("events")).unwrap());
    let mut encoder = restricted(root, Role::Encoder(&prepared.encoder));
    encoder
        .env_clear()
        .current_dir("/")
        .args(["-nostdin", "-v", "error", "-xerror", "-n", "-threads", "1"])
        .args([
            "-f",
            "rawvideo",
            "-pixel_format",
            "yuv420p",
            "-video_size",
            "16x16",
        ])
        .args(["-framerate", "1", "-probesize", "32", "-i", "pipe:0"])
        .args([
            "-filter_threads",
            "1",
            "-vf",
            "scale=1920:1080:flags=neighbor",
        ])
        .args(["-frames:v", "30", "-c:v", "libx264", "-threads", "1"])
        .args([
            "-preset",
            "ultrafast",
            "-qp",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "mp4",
        ])
        .arg(&movie)
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let events = Project::open(log).unwrap();
    let source = session.spawn(producer).unwrap();
    encoder.stdin(session.take_stdout(&source).unwrap());
    let sink = session.spawn(encoder).unwrap();
    let start = Instant::now();
    loop {
        assert!(
            session.try_wait(&source).unwrap().is_none(),
            "producer stopped early"
        );
        assert!(
            session.try_wait(&sink).unwrap().is_none(),
            "encoder stopped early"
        );
        if movie.try_exists().unwrap() && fs::metadata(log.join("events")).unwrap().len() > 0 {
            assert!(events.read("events", 2).unwrap().as_deref() == Some("R"));
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "pipeline stalled"
        );
        thread::sleep(Duration::from_millis(10));
    }
    match action {
        Action::Cancel => {}
        Action::Crash => {
            // Keep stdin live until the forced exit is confirmed so this
            // cannot accidentally become a cooperative cancellation.
            session.request_force(&source).unwrap();
            let start = Instant::now();
            while session.try_wait(&source).unwrap().is_none() {
                assert!(start.elapsed() < CONFIRM);
                thread::sleep(Duration::from_millis(5));
            }
        }
        Action::Resume => session.stdin(&source).unwrap().write_all(b"G").unwrap(),
    }
    // Closing the producer's stdin without G cancels. FFmpeg can still
    // finalise a perfectly decodable short movie and exit successfully.
    let exits = session.shutdown(Duration::from_secs(25));
    let sink = exits[sink.position()].as_ref().unwrap();
    let source = exits[source.position()].as_ref().unwrap();
    assert!(!sink.force_requested);
    assert_eq!(source.force_requested, action == Action::Crash);
    assert!(sink.status.success());
    let expected = match action {
        Action::Resume if source.status.success() => "RD",
        Action::Cancel if source.status.code() == Some(45) => "RC",
        Action::Crash if source.status.signal() == Some(rustix::process::Signal::KILL.as_raw()) => {
            "R"
        }
        _ => panic!("unexpected producer exit"),
    };
    assert!(events.read("events", 2).unwrap().as_deref() == Some(expected));
    assert!(!root.join("out/unexpected").try_exists().unwrap());
}

fn reject_partial(prepared: &Prepared, log: &Path, started: Instant) {
    let root = &prepared.project.0;
    let revision = || {
        prepared
            .reader
            .revision(SUBJECT, 4_194_304)
            .unwrap()
            .unwrap()
    };
    let before = revision();
    let mut probe = restricted(root, Role::Read(&prepared.probe));
    probe
        .env_clear()
        .args(["-v", "error", "-threads", "1", "-count_frames"])
        .args([
            "-show_entries",
            "stream=codec_name,width,height,duration,nb_read_frames",
        ])
        .args(["-of", "default=noprint_wrappers=1", "-i"])
        .arg(root.join(SUBJECT));
    let report = collect(probe, log, "probe", 0);
    let measured = evidence::measurement(&report, 12).expect("expected a 12-frame partial movie");
    assert!(
        matches!(measured, Measurement::Video { duration, .. } if duration == Duration::from_secs(12))
    );
    assert_eq!(
        prepared.reviewed.verification[0].compare(SUBJECT, started.elapsed(), &[measured]),
        CheckOutcome::Mismatch(vec!["duration"])
    );
    assert!(evidence::measurement(&report, 30).is_none());
    assert_eq!(before, revision());
}

#[test]
#[ignore = "requires the export trial's trusted Python, FFmpeg, FFprobe and launcher"]
fn supervised_pipeline() {
    let project = Fixture::new();
    project.define(true);
    let prepared = Prepared::new(project);
    let root = &prepared.project.0;
    let controller = Fixture::empty();
    let directory = File::open(&controller.0).unwrap();
    let recheck = || {
        assert_eq!(
            prepared
                .reviewed
                .compare_inputs(&prepared.project.review(true)),
            InputComparison::SameObservations
        );
        assert_eq!(
            prepared.reader.revision("sample.z", 64).unwrap().unwrap(),
            prepared.input
        );
        assert_eq!(package(&prepared.storage), prepared.pinned);
    };
    for (name, action) in [
        ("cancelled", Action::Cancel),
        ("crashed", Action::Crash),
        ("retry", Action::Resume),
    ] {
        let log = prepared.storage.0.join(name);
        fs::create_dir(&log).unwrap();
        prepared.project.fresh_output().unwrap();
        recheck();
        let started = Instant::now();
        let owner = Reservation::acquire(&directory).unwrap();
        let mut session = DirectSession::new(owner, CONFIRM);
        run(&prepared, &log, action, &mut session);
        let owner = session
            .into_reservation()
            .unwrap_or_else(|_| panic!("workers still pending"));
        assert_eq!(
            Reservation::acquire(&directory).unwrap_err(),
            ReserveError::Busy
        );
        if action == Action::Resume {
            verify(
                &prepared.reader,
                root,
                &log,
                &prepared.encoder,
                &prepared.probe,
                &prepared.reviewed.verification[0],
                started,
            );
        } else {
            reject_partial(&prepared, &log, started);
        }
        recheck();
        fs::rename(root.join("out"), log.join("result")).unwrap();
        // Only the trusted, fixed producer and encoder participate here.
        // Keep the reservation while validating and setting aside output.
        owner.release_after_cleanup().unwrap();
    }
    eprintln!(
        "Supervised pipeline   exercised   cancelled and crashed after 12 frames, encoder exited successfully twice, rejected both short movies, fresh retry matched all 30 frames"
    );
}

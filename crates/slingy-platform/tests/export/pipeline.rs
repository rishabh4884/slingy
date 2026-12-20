//! A separate fixed pipeline using the same sample and video checks.
//! The project task still launches its own encoder. This trial does not
//! execute that task or change the files in its Git tree.
use super::launch::{Role, expect_failure, restricted};
use super::{Fixture, Prepared, Reference, SUBJECT, inspect_movie, package};
use slingy_core::inspection::plan::{CheckOutcome, InputComparison};
use slingy_platform::supervision::{DirectOutcome, DirectSession, Reservation, ReserveError};
use slingy_platform::{InputSnapshot, Project, ReadError};
use std::fs::{self, File};
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

// Only raw frames go to stdout. The controller receives fixed markers on
// stderr and is the sole writer of the sample and continuation request.
const PRODUCER: &str = r#"
import errno, os, signal, sys, zipimport
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGALRM})
signal.alarm(30)
archive, sample, startup = sys.argv[1:]
if sys.platform == 'darwin':
    import resource
    assert resource.getrlimit(resource.RLIMIT_NPROC) == (0, 0)
sys.path.insert(0, archive)
import framelevels
assert isinstance(framelevels.__loader__, zipimport.zipimporter)
assert framelevels.__loader__.archive == archive
try:
    open(sample, 'rb')
except OSError as error:
    assert error.errno in (errno.EPERM, errno.EACCES, errno.ENOENT)
else:
    sys.exit(49)
size, = sys.stdin.buffer.read(1)
assert 0 < size <= 64
payload = sys.stdin.buffer.read(size)
assert len(payload) == size
levels = framelevels.unpack(payload)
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
os.write(2, b'X' if startup == 'bad-reply' else b'R')
request = sys.stdin.buffer.read(1)
if request == b'':
    os.write(2, b'C')
    sys.exit(45)
if request == b'S':
    os.write(2, b'S')
    sys.exit(0)
if request not in (b'G', b'F', b'L'):
    sys.exit(46)
emit(levels[12:])
os.write(2, b'D')
if request == b'F':
    sys.exit(48)
if request == b'L':
    # All frames have been sent. Wait for the controller to cancel, then
    # cooperate and exit successfully, just as the encoder does.
    assert sys.stdin.buffer.read(1) == b''
"#;

const CONFIRM: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    BadReply,
    Cancel,
    Crash,
    Short,
    LateFailure,
    LateCancel,
    Resume,
    EditInput,
}

fn run(
    prepared: &Prepared,
    log: &Path,
    action: Action,
    session: &mut DirectSession,
    sample: &InputSnapshot<'_>,
) {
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
        .arg(if action == Action::BadReply {
            "bad-reply"
        } else {
            "normal"
        })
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
            // The readers can consume the movie sequentially from stdin.
            "-movflags",
            "+faststart",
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
    let stream = session.stdin(&source).unwrap();
    let length = u8::try_from(sample.bytes().len()).unwrap();
    stream.write_all(&[length]).unwrap();
    stream.write_all(sample.bytes()).unwrap();
    let ready = session.wait_until_ready(&[&source, &sink], Duration::from_secs(10), || {
        if !movie.try_exists()? || fs::metadata(log.join("events"))?.len() == 0 {
            return Ok(false);
        }
        match events
            .read("events", 2)
            .map_err(io::Error::other)?
            .as_deref()
        {
            Some("R") => Ok(true),
            // Identify the injected fault before rollback closes stdin.
            // A subsequent cancellation byte can race the launcher's exit.
            Some("X") => Err(io::ErrorKind::InvalidData.into()),
            _ => Err(io::Error::other("unexpected producer event")),
        }
    });
    if action == Action::BadReply {
        assert_eq!(ready.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
        assert!(session.try_wait(&source).unwrap().is_some());
        assert!(session.try_wait(&sink).unwrap().is_some());
        return;
    }
    ready.unwrap();
    match action {
        Action::BadReply => unreachable!(),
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
        Action::Short => session.stdin(&source).unwrap().write_all(b"S").unwrap(),
        Action::LateFailure => session.stdin(&source).unwrap().write_all(b"F").unwrap(),
        Action::LateCancel => {
            session.stdin(&source).unwrap().write_all(b"L").unwrap();
            let start = Instant::now();
            while fs::metadata(log.join("events")).unwrap().len() < 2 {
                assert!(start.elapsed() < Duration::from_secs(10));
                thread::sleep(Duration::from_millis(5));
            }
            assert!(events.read("events", 2).unwrap().as_deref() == Some("RD"));
            assert!(session.try_wait(&source).unwrap().is_none());
        }
        Action::Resume | Action::EditInput => {
            if action == Action::EditInput {
                // Another valid zlib stream of the same length. Only the
                // last luma level changes from 206 to 207.
                let mut next = sample.bytes().to_vec();
                next[33] = 60;
                next[36] = 153;
                next[38] = 244;
                fs::write(root.join("sample.z"), &next).unwrap();
            }
            session.stdin(&source).unwrap().write_all(b"G").unwrap();
        }
    }
    let grace = Duration::from_secs(25);
    let exits = match action {
        Action::Cancel | Action::LateCancel => session.cancel(grace),
        _ => session.shutdown(grace),
    };
    let sink = exits[sink.position()].as_ref().unwrap();
    let source = exits[source.position()].as_ref().unwrap();
    assert!(!sink.force_requested);
    assert_eq!(source.force_requested, action == Action::Crash);
    assert!(sink.status.success());
    let expected = match action {
        Action::Resume | Action::LateCancel | Action::EditInput if source.status.success() => "RD",
        Action::Short if source.status.success() => "RS",
        Action::LateFailure if source.status.code() == Some(48) => "RD",
        Action::Cancel if source.status.code() == Some(45) => "RC",
        Action::Crash if source.status.signal() == Some(rustix::process::Signal::KILL.as_raw()) => {
            "R"
        }
        _ => panic!("unexpected producer exit"),
    };
    assert!(events.read("events", 2).unwrap().as_deref() == Some(expected));
    assert!(!root.join("out/unexpected").try_exists().unwrap());
}

// Run the same trusted readers without a descriptor. Even though the
// movie exists, neither profile should be able to open it by name.
fn check_path_denial(prepared: &Prepared, log: &Path) {
    let root = &prepared.project.0;
    let reader = Project::open(log).unwrap();
    for (step, tool) in [
        ("probe-path", &prepared.probe),
        ("decode-path", &prepared.encoder),
    ] {
        let mut cmd = restricted(root, Role::ReadStream(tool));
        cmd.env_clear()
            .args(["-v", "error", "-i"])
            .arg(root.join(SUBJECT));
        if step == "decode-path" {
            cmd.args(["-frames:v", "1", "-f", "null", "-"]);
        }
        expect_failure(cmd, log, step);
        let errors = reader.read(&format!("{step}.err"), 4096).unwrap().unwrap();
        assert!(errors.contains(root.join(SUBJECT).to_str().unwrap()));
        assert!(
            [
                "No such file or directory",
                "Operation not permitted",
                "Permission denied"
            ]
            .iter()
            .any(|cause| errors.contains(cause)),
            "unexpected reader failure"
        );
    }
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
    let staging = File::open(root).unwrap();
    let recheck = || {
        assert_eq!(
            prepared
                .reviewed
                .compare_inputs(&prepared.project.review(true)),
            InputComparison::SameObservations
        );
        assert_eq!(package(&prepared.storage), prepared.pinned);
    };
    let mut saved = Vec::new();
    let mut results = Vec::new();
    let mut refreshed = None;
    let movie_name = SUBJECT.strip_prefix("out/").unwrap();
    for (name, action, expected) in [
        ("bad-reply", Action::BadReply, DirectOutcome::LaunchFailed),
        ("cancelled", Action::Cancel, DirectOutcome::Cancelled),
        ("crashed", Action::Crash, DirectOutcome::Forced),
        ("short", Action::Short, DirectOutcome::ExitedCleanly),
        ("late-failure", Action::LateFailure, DirectOutcome::Failed),
        ("late-cancel", Action::LateCancel, DirectOutcome::Cancelled),
        ("retry", Action::Resume, DirectOutcome::ExitedCleanly),
        ("edited", Action::EditInput, DirectOutcome::ExitedCleanly),
        ("refreshed", Action::Resume, DirectOutcome::ExitedCleanly),
    ] {
        let log = prepared.storage.0.join(name);
        fs::create_dir(&log).unwrap();
        recheck();
        let started = Instant::now();
        let owner = Reservation::acquire(&directory).unwrap();
        let mut session = DirectSession::new(owner, CONFIRM);
        session
            .prepare_output(&staging, SUBJECT, 4_194_304)
            .unwrap();
        let sample = prepared.reader.snapshot("sample.z", 64).unwrap().unwrap();
        let reference = if let Some(updated) = &refreshed {
            assert_eq!(sample.revision(), updated);
            Reference::Edited
        } else {
            assert_eq!(sample.revision(), &prepared.input);
            Reference::Original
        };
        run(&prepared, &log, action, &mut session, &sample);
        let workers = session.outcome();
        assert_eq!(workers, expected);
        let movie = if workers == DirectOutcome::ExitedCleanly {
            Some(
                session
                    .inspect_output(|file| {
                        if action == Action::Resume {
                            check_path_denial(&prepared, &log);
                        }
                        inspect_movie(&prepared, &log, started, Some(file), reference)
                    })
                    .unwrap(),
            )
        } else {
            assert!(
                session
                    .inspect_output(|_| panic!("interrupted output admitted"))
                    .is_err()
            );
            // Only the test observer inspects a rejected synthetic movie.
            // Its measurements cannot turn the attempt into a clean run.
            // The failed startup may have left only an empty file.
            (action != Action::BadReply)
                .then(|| inspect_movie(&prepared, &log, started, None, reference))
        };
        let owner = session
            .into_reservation()
            .unwrap_or_else(|_| panic!("workers still pending"));
        assert_eq!(
            Reservation::acquire(&directory).unwrap_err(),
            ReserveError::Busy
        );
        if let Some(movie) = &movie {
            if matches!(action, Action::Cancel | Action::Crash | Action::Short) {
                assert_eq!(movie.check, CheckOutcome::Mismatch(vec!["duration"]));
                assert!(!movie.pixels_match);
            } else {
                assert!(movie.matches());
            }
        }
        recheck();
        let current = sample.recheck();
        if action == Action::EditInput {
            assert_eq!(current, Err(ReadError::Changed));
            assert!(sample.bytes() == super::SAMPLE);
            let new = prepared.reader.revision("sample.z", 64).unwrap().unwrap();
            assert!(!new.same_contents(sample.revision()));
            // The trial explicitly selects the new sample for the next run.
            refreshed = Some(new);
        } else {
            current.unwrap();
        }
        let clean = workers == DirectOutcome::ExitedCleanly && movie.is_some_and(|m| m.matches());
        let disposition = match (clean, current.is_ok()) {
            (false, _) => "rejected",
            (true, false) => "stale",
            (true, true) => "result",
        };
        let output = log.join(disposition);
        fs::rename(root.join("out"), &output).unwrap();
        results.push((name, disposition));
        let reader = Project::open(&output).unwrap();
        let revision = reader.revision(movie_name, 4_194_304).unwrap().unwrap();
        saved.push((reader, revision));
        // Only the trusted, fixed producer and encoder participate here.
        // Keep the reservation while validating and setting aside output.
        owner.release_after_cleanup().unwrap();
    }
    assert!(results[..6].iter().all(|(_, state)| *state == "rejected"));
    assert_eq!(
        &results[6..],
        &[
            ("retry", "result"),
            ("edited", "stale"),
            ("refreshed", "result")
        ]
    );
    for (reader, original) in saved {
        assert_eq!(
            reader.revision(movie_name, 4_194_304).unwrap().unwrap(),
            original
        );
    }
    eprintln!(
        "Worker startup   exercised   bad producer reply stopped both workers, rejected output stayed unchanged across retries"
    );
    eprintln!(
        "Supervised pipeline   exercised   rejected three short movies including clean exits, rejected complete movies after failure and cancellation, fresh retry passed"
    );
    eprintln!(
        "Video descriptor   exercised   both readers denied by path, probed and decoded the same open file"
    );
    eprintln!(
        "Input snapshot   exercised   producer denied by path, edit at frame 12, original frames matched but result stale, rerun matched changed frame 30"
    );
}

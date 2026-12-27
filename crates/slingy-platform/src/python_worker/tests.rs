use super::*;
use crate::supervision::Reservation;
use crate::tests::Fixture;
use std::fs::{self, File};
use std::time::Instant;

fn job<'a>(version: &'a str, script: &'a [u8]) -> Job<'a> {
    Job {
        script,
        version,
        timeout: Duration::from_secs(5),
        library: None,
        input: None,
    }
}

fn execute(
    worker: &PythonWorker,
    job: Job<'_>,
    cancel: &AtomicBool,
) -> Result<Output, WorkerError> {
    let work = Fixture::new();
    let directory = File::open(&work.0).unwrap();
    let reservation = Reservation::acquire(&directory).unwrap();
    let mut session = DirectSession::new(reservation, Duration::from_secs(3));
    let result = worker.run(&mut session, job, cancel);
    assert_eq!(
        result.is_ok(),
        session.outcome() == DirectOutcome::ExitedCleanly
    );
    session
        .into_reservation()
        .unwrap_or_else(|_| panic!("worker exit unconfirmed"))
        .release_after_cleanup()
        .unwrap();
    result
}

#[test]
fn limits_and_aliases_are_checked_before_launch() {
    let mut request = job("3.11.10", b"");
    request.validate().unwrap();
    for bad in ["", "3.11", "2.7.1", "3.011.0", "3.11.1\n", "3.11.2 -V"] {
        assert!(!valid_version(bad));
    }
    for name in ["", "a=b", "LD_PRELOAD", "PATH", "PYTHONPATH", "HOME"] {
        request.input = Some((name, b""));
        assert_eq!(request.validate(), Err(WorkerError::InvalidJob));
    }
    let oversized = vec![0; MAX_INPUT_BYTES + 1];
    request.input = Some(("INPUT", &oversized));
    assert_eq!(request.validate(), Err(WorkerError::InvalidJob));
    request.input = None;
    request.timeout = Duration::ZERO;
    assert_eq!(request.validate(), Err(WorkerError::InvalidJob));
    request.timeout = MAX_TIMEOUT + Duration::from_nanos(1);
    assert_eq!(request.validate(), Err(WorkerError::InvalidJob));
    request.timeout = MAX_TIMEOUT;
    let oversized = vec![0; MAX_SCRIPT_BYTES + 1];
    request.script = &oversized;
    assert_eq!(request.validate(), Err(WorkerError::InvalidJob));
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn version_check_and_script_stream_are_independent() {
    let worker = PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    let cancel = AtomicBool::new(false);
    let mut script = b"import sys\nassert sys.stdin.read() == ''\nprint('3.99.99')\n#".to_vec();
    script.resize(MAX_SCRIPT_BYTES, b' ');
    let result = execute(&worker, job(&version, &script), &cancel).unwrap();
    assert_eq!(result.version, version);
    assert!(result.stdout == b"3.99.99\n");
    assert!(!format!("{result:?}").contains("3.99"));
    let mismatched = job("3.0.0", b"raise RuntimeError()");
    assert_eq!(
        execute(&worker, mismatched, &cancel).unwrap_err(),
        WorkerError::Version
    );
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn approved_import_and_binary_stream_are_read_only() {
    let worker = PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    let library = Fixture::new();
    let path = library.0.canonicalize().unwrap();
    fs::write(path.join("approved.py"), b"size = 1048576\n").unwrap();
    let script = br#"
import approved, os, sys
assert dict(os.environ) == {'PAYLOAD': '/dev/stdin'}
with open(os.environ['PAYLOAD'], 'rb') as stream:
    assert stream.read() == b'\x00\xff' * (approved.size // 2)
try:
    with open(approved.__file__, 'ab') as target:
        target.write(b'!')
except OSError:
    pass
else:
    raise SystemExit(1)
sys.stdout.buffer.write(b'\x00\xfedone')
"#;
    let data = [0, 255].repeat(MAX_INPUT_BYTES / 2);
    let mut request = job(&version, script);
    request.input = Some(("PAYLOAD", &data));
    request.library = Some(&path);
    let result = execute(&worker, request, &AtomicBool::new(false)).unwrap();
    assert!(result.stdout == b"\x00\xfedone");
    assert_eq!(fs::read_dir(path).unwrap().count(), 1);
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn no_unapproved_reads_writes_exec_or_fork() {
    let worker = PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    let outside = Fixture::new();
    let file = outside.0.canonicalize().unwrap().join("hidden");
    fs::write(&file, b"unapproved").unwrap();
    let script = br#"
import os, sys, resource
assert dict(os.environ) == {'PROBE': '/dev/stdin'} and os.getcwd() == '/'
assert resource.getrlimit(resource.RLIMIT_NPROC) == (0, 0)
path = os.fsdecode(sys.stdin.buffer.read())
for mode in ('rb', 'ab'):
    try:
        open(path, mode).close()
    except OSError:
        pass
    else:
        raise SystemExit(1)
try:
    pid = os.fork()
except OSError:
    pass
else:
    if not pid:
        os._exit(1)
    os.waitpid(pid, 0)
    raise SystemExit(1)
try:
    os.execve('/bin/true', ['true'], {})
except OSError:
    print('denied')
"#;
    let mut request = job(&version, script);
    request.input = Some(("PROBE", file.as_os_str().as_encoded_bytes()));
    let result = execute(&worker, request, &AtomicBool::new(false)).unwrap();
    assert!(result.stdout == b"denied\n");
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn bounded_failure_and_cancellation_always_collect() {
    let worker = PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    let cancel = AtomicBool::new(false);
    for (script, expected) in [
        ("raise ValueError('private')", WorkerError::Failed),
        ("print('x' * 65536)", WorkerError::OutputLimit),
        (
            "import sys; sys.stderr.write('x' * 16385)",
            WorkerError::OutputLimit,
        ),
    ] {
        let request = job(&version, script.as_bytes());
        assert_eq!(execute(&worker, request, &cancel).unwrap_err(), expected);
    }
    let data = vec![1; MAX_INPUT_BYTES];
    let mut request = job(&version, b"import time; time.sleep(20)");
    request.input = Some(("UNUSED", &data));
    request.timeout = Duration::from_millis(500);
    let start = Instant::now();
    assert_eq!(
        execute(&worker, request, &cancel).unwrap_err(),
        WorkerError::TimedOut
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::Release);
        });
        let request = job(&version, b"import time; time.sleep(20)");
        assert_eq!(
            execute(&worker, request, &cancel).unwrap_err(),
            WorkerError::Cancelled
        );
    });
}

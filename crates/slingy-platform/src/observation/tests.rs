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
    worker: &v1::PythonWorker,
    job: Job<'_>,
    modules: &[String],
    cancel: &AtomicBool,
) -> Result<(Output, Option<Vec<Observation>>), WorkerError> {
    let work = Fixture::new();
    let directory = File::open(&work.0).unwrap();
    let reservation = Reservation::acquire(&directory).unwrap();
    let mut session = DirectSession::new(reservation, Duration::from_secs(3));
    let result = run(worker, &mut session, job, modules, cancel);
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
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn only_the_observation_pipe_reports_which_imports_ran() {
    use Origin::{Absent, Builtin, WheelModule, WheelPackage};

    let worker = v1::PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    assert_ne!(provider(&worker), worker.provider());
    let library = Fixture::new();
    let path = library.0.canonicalize().unwrap();
    fs::create_dir(path.join("sample_pkg")).unwrap();
    fs::write(path.join("sample_pkg/__init__.py"), b"").unwrap();
    fs::write(path.join("sample_pkg/active.py"), b"value = 7\n").unwrap();
    fs::write(path.join("unused.py"), b"raise RuntimeError()\n").unwrap();
    let script = br#"
import os, sys
assert sys.argv == ['<slingy-script>']
assert dict(os.environ) == {'PAYLOAD': '/dev/stdin'}
with open(os.environ['PAYLOAD'], 'rb') as stream:
    if stream.read() == b'\xff\x00\x01\n':
        from sample_pkg import active
        assert active.value == 7
    else:
        import unused
fake = b'MOD1\x00\x04' + bytes(8)
os.write(1, fake + b'\xff')
os.write(2, fake + b'private')
"#;
    let mut request = job(&version, script);
    request.input = Some(("PAYLOAD", b"\xff\0\x01\n"));
    request.library = Some(&path);
    let cases = [
        ("unused", Absent, Absent),
        ("sample_pkg.active", Absent, WheelModule),
        ("sys", Builtin, Builtin),
        ("sample_pkg", Absent, WheelPackage),
    ];
    let modules = cases.map(|(name, _, _)| name.to_owned());
    let (output, report) = execute(&worker, request, &modules, &AtomicBool::new(false)).unwrap();
    assert_eq!(output.version, version);
    assert_eq!(output.stdout, b"MOD1\0\x04\0\0\0\0\0\0\0\0\xff");
    let observations = report.unwrap();
    assert_eq!(observations.len(), cases.len());
    for (entry, (name, before, after)) in observations.iter().zip(cases) {
        assert_eq!(entry.module, name);
        assert_eq!((entry.before, entry.after), (before, after), "{name}");
    }
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn maximum_frames_and_stream_budgets_are_independent() {
    let worker = v1::PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    let modules: Vec<_> = (0..MAX_MODULES).map(|n| format!("n{n:0255}")).collect();
    let data = [0, 255].repeat(v1::MAX_INPUT_BYTES / 2);
    let mut script = format!(
        r#"
import sys
sys.stderr.buffer.write(b'e' * {})
sys.stdout.buffer.write(b'o' * {})
assert sys.stdin.buffer.read() == b'\x00\xff' * {}
#"#,
        v1::MAX_STDERR_BYTES,
        v1::MAX_STDOUT_BYTES,
        data.len() / 2,
    )
    .into_bytes();
    script.resize(v1::MAX_SCRIPT_BYTES, b' ');
    let mut request = job(&version, &script);
    request.input = Some(("PAYLOAD", &data));
    let (output, report) = execute(&worker, request, &modules, &AtomicBool::new(false)).unwrap();
    assert!(output.stdout == vec![b'o'; v1::MAX_STDOUT_BYTES]);
    let observations = report.unwrap();
    assert_eq!(observations.len(), modules.len());
    for (entry, name) in observations.iter().zip(modules) {
        assert_eq!(entry.module, name);
        assert_eq!(entry.before, Origin::Absent);
        assert_eq!(entry.after, Origin::Absent);
    }
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn missing_or_invalid_reports_leave_successful_stdout_intact() {
    let worker = v1::PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    let modules = ["sys".to_owned()];
    let setup = r#"
import os
os.write(1, b'done')
extra = []
for fd in range(3, 64):
    try:
        os.fstat(fd)
    except OSError:
        continue
    extra.append(fd)
event, = extra
assert not os.get_inheritable(event)
"#;
    for action in [
        "os._exit(0)",
        "os.close(event)",
        "os.dup2(1, event)",
        "os.write(event, b'invalid')",
        "os.write(event, b'x' * 65536)",
    ] {
        let script = format!("{setup}\n{action}");
        let request = job(&version, script.as_bytes());
        let (output, report) =
            execute(&worker, request, &modules, &AtomicBool::new(false)).unwrap();
        assert_eq!(output.stdout, b"done", "{action}");
        assert!(report.is_none(), "{action}");
    }
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn observation_keeps_library_read_only_and_host_access_restricted() {
    let worker = v1::PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    let library = Fixture::new();
    let path = library.0.canonicalize().unwrap();
    fs::write(path.join("approved.py"), b"value = 1\n").unwrap();
    let outside = Fixture::new();
    let file = outside.0.canonicalize().unwrap().join("hidden");
    fs::write(&file, b"unapproved").unwrap();
    let script = br#"
import approved, os, resource, sys
assert os.getcwd() == '/'
assert resource.getrlimit(resource.RLIMIT_NPROC) == (0, 0)
hidden = os.fsdecode(sys.stdin.buffer.read())
for path, mode in ((hidden, 'rb'), (hidden, 'ab'), (approved.__file__, 'ab')):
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
    request.library = Some(&path);
    let modules = ["approved".to_owned()];
    let (output, report) = execute(&worker, request, &modules, &AtomicBool::new(false)).unwrap();
    assert_eq!(output.stdout, b"denied\n");
    assert_eq!(report.unwrap()[0].after, Origin::WheelModule);
    assert_eq!(fs::read_dir(path).unwrap().count(), 1);
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn cancellation_timeout_errors_and_output_limits_collect_the_worker() {
    let worker = v1::PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    let modules = ["sys".to_owned()];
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
        assert_eq!(
            execute(&worker, request, &modules, &cancel).unwrap_err(),
            expected
        );
    }
    let mismatch = job("3.0.0", b"raise RuntimeError()");
    assert_eq!(
        execute(&worker, mismatch, &modules, &cancel).unwrap_err(),
        WorkerError::Version
    );
    let data = vec![1; v1::MAX_INPUT_BYTES];
    let mut request = job(&version, b"import time; time.sleep(20)");
    request.input = Some(("UNUSED", &data));
    request.timeout = Duration::from_millis(500);
    let start = Instant::now();
    assert_eq!(
        execute(&worker, request, &modules, &cancel).unwrap_err(),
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
            execute(&worker, request, &modules, &cancel).unwrap_err(),
            WorkerError::Cancelled
        );
    });
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn observers_do_not_call_application_tracers_or_mapping_hooks() {
    let worker = v1::PythonWorker::discover().unwrap();
    let version = worker.version().unwrap();
    let cancel = AtomicBool::new(false);
    let names = ["private_key".to_owned()];
    let setup = r#"
import sys
def trace(frame, event, arg):
    if event == 'call':
        print('unexpected callback')
print('done')
"#;
    for action in ["sys.settrace(trace)", "sys.setprofile(trace)"] {
        let script = format!("{setup}\n{action}");
        let (output, report) =
            execute(&worker, job(&version, script.as_bytes()), &names, &cancel).unwrap();
        assert_eq!(output.stdout, b"done\n");
        assert!(report.is_none());
    }
    let script = br#"
import sys
class Key(str):
    __hash__ = str.__hash__
    def __eq__(self, other):
        print('unexpected lookup')
        return False
sys.modules[Key('private_key')] = None
print('done')
"#;
    let (output, report) = execute(&worker, job(&version, script), &names, &cancel).unwrap();
    assert_eq!(output.stdout, b"done\n");
    assert_eq!(report.unwrap()[0].after, Origin::Unknown);
}

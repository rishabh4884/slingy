use super::*;
use crate::supervision::Reservation;
use crate::tests::Fixture;
use std::fs::{self, File};

struct Runner {
    worker: v1::PythonWorker,
    version: String,
}

impl Runner {
    fn new() -> Self {
        let worker = v1::PythonWorker::discover().unwrap();
        assert_ne!(provider(&worker), v2::provider(&worker));
        let version = worker.version().unwrap();
        Self { worker, version }
    }

    fn execute(
        &self,
        script: &str,
        names: &[&str],
        library: Option<&Path>,
    ) -> Result<(Output, Option<Vec<Observation>>), Failure> {
        let root = Fixture::new();
        let reservation = Reservation::acquire(&File::open(&root.0).unwrap()).unwrap();
        let mut session = DirectSession::new(reservation, Duration::from_secs(3));
        let job = Job {
            script: script.as_bytes(),
            input: None,
            library,
            version: &self.version,
            timeout: Duration::from_secs(5),
        };
        let modules: Vec<_> = names.iter().map(|s| s.to_string()).collect();
        let result = run(
            &self.worker,
            &mut session,
            job,
            &modules,
            &AtomicBool::new(false),
        );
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
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn direct_imports_report_the_missing_slot_or_member_and_script_line() {
    let runner = Runner::new();
    let names = ["slingy_absent.child", "slingy_absent", "sys"];
    for (source, detail) in [
        (
            "# first line\nimport slingy_absent.child\n",
            ImportFailure::Missing { index: 1, line: 2 },
        ),
        (
            "import sys\n\nfrom sys import slingy_nonexistent_member\n",
            ImportFailure::Member { index: 2, line: 3 },
        ),
    ] {
        let failed = runner.execute(source, &names, None).unwrap_err();
        assert_eq!(failed.cause, WorkerError::Failed);
        assert_eq!(failed.import, Some(detail));
    }

    // A caught failure must leave both stdout and the v2 snapshot intact,
    // even when the script prints a complete failure frame.
    let optional = r#"
import sys
try:
    import slingy_absent.child
except ModuleNotFoundError:
    sys.stdout.buffer.write(b'IMP1\x01\x00\x01\x00\x00\x00\x04\xff')
"#;
    let (output, report) = runner.execute(optional, &names, None).unwrap();
    assert_eq!(output.stdout, b"IMP1\x01\x00\x01\x00\x00\x00\x04\xff");
    let rows = report.unwrap();
    assert_eq!(rows.len(), names.len());
    assert_eq!(rows[1].after, Origin::Absent);
    assert_eq!(rows[2].after, Origin::Builtin);
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn a_missing_dependency_only_identifies_reviewed_names_and_the_origin_file_kind() {
    let runner = Runner::new();
    let library = Fixture::new();
    let path = library.0.canonicalize().unwrap();
    fs::create_dir(path.join("slingy_pkg")).unwrap();
    fs::write(
        path.join("slingy_pkg/__init__.py"),
        "import private_canary_module\n",
    )
    .unwrap();
    fs::create_dir(path.join("slingy_tools")).unwrap();
    fs::write(path.join("slingy_tools/__init__.py"), "").unwrap();
    fs::write(
        path.join("slingy_tools/reader.py"),
        "import slingy_absent\n",
    )
    .unwrap();
    let names = [
        "slingy_absent",
        "slingy_pkg",
        "slingy_tools.reader",
        "slingy_tools",
    ];
    for (source, index, package, missing) in [
        ("import slingy_pkg", 1, true, None),
        ("import slingy_tools.reader", 2, false, Some(0)),
    ] {
        let failed = runner.execute(source, &names, Some(&path)).unwrap_err();
        assert_eq!(failed.cause, WorkerError::Failed);
        assert_eq!(
            failed.import,
            Some(ImportFailure::Dependency {
                index,
                package,
                missing
            })
        );
        assert!(!format!("{failed:?}").contains("private_canary"));
    }
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn ordinary_exits_forged_exceptions_and_damaged_reports_stay_generic() {
    let runner = Runner::new();
    let names = ["slingy_absent"];
    for source in [
        "raise SystemExit(7)",
        "import private_canary_module",
        "raise ModuleNotFoundError('private_canary', name='slingy_absent')",
        "class Custom(ModuleNotFoundError): pass\nraise Custom('private_canary', name='slingy_absent')",
        r#"
import os
os.write(2, b"ModuleNotFoundError: No module named 'slingy_absent'\n")
os.write(2, b'IMP1\x01\x00\x00\x00\x00\x00\x01')
raise RuntimeError('private_canary')
"#,
        // Prepend an extra byte to an otherwise genuine failure report.
        r#"
import os
for fd in range(3, 64):
    try:
        os.write(fd, b'x')
    except OSError:
        continue
    break
else:
    raise SystemExit(0)
import slingy_absent
"#,
    ] {
        let failed = runner.execute(source, &names, None).unwrap_err();
        assert_eq!(failed, Failure::from(WorkerError::Failed), "{source}");
    }
}

#[test]
#[ignore = "requires a non-root account and restricted native Python launcher"]
fn import_observation_never_overrides_limits_or_calls_an_application_tracer() {
    let runner = Runner::new();
    let names = ["slingy_absent"];
    for script in [
        "import sys\nsys.stderr.write('x' * 16385)\nimport slingy_absent",
        "print('x' * 65536)\nimport slingy_absent",
    ] {
        let failed = runner.execute(script, &names, None).unwrap_err();
        assert_eq!(failed, Failure::from(WorkerError::OutputLimit));
    }
    // Python 3.14 can make thousands of traced calls while formatting an
    // uncaught exception. Only a call into the observer should fail this
    // test. Make it visible even when the failing script's output is withheld.
    let source = r#"
import sys
def trace(frame, event, arg):
    if event == 'call' and frame.f_code.co_name in ('snapshot', 'report_modules', 'import_failure'):
        sys.stdout.buffer.write(b'x' * 65537)
        sys.stdout.buffer.flush()
print('done')
sys.settrace(trace)
"#;
    let (output, report) = runner.execute(source, &names, None).unwrap();
    assert_eq!(output.stdout, b"done\n");
    assert!(report.is_none());
    let traced = format!("{source}\nimport slingy_absent");
    let failed = runner.execute(&traced, &names, None).unwrap_err();
    assert_eq!(failed, Failure::from(WorkerError::Failed));
}

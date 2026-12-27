//! Keep the lock independent of the generated archive. This fixture needs no
//! package manager, network, external wheel or installed Python dependencies.
use super::super::{
    Checkpoint, Options, ProjectLocation, PythonWorker, Result, Review, Selection, SetupStore,
};
use slingy_platform::setup::AdoptOutcome;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) struct Fixture(pub(super) PathBuf);

impl Fixture {
    pub(super) fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "slingy-workflow-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        let mut private = fs::DirBuilder::new();
        private.mode(0o700).create(&root).unwrap();
        let fixture = Self(root);
        for child in ["checkout", "state", "state/registry", "library"] {
            private.create(fixture.0.join(child)).unwrap();
        }
        fixture
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

const FILENAME: &str = "slingytrial-1.0-py3-none-any.whl";
const SIZE: usize = 1296;
const SHA256: &str = "8f0b553516f2d216f28888ea889d9ab61eae3733dc5bad4760e373696e8983b6";
const CONTENTS: &str = r#"
info = "slingytrial-1.0.dist-info/"
files = {
    "localwidget.py": b"def result():\n    return 'from the locked wheel'\n",
    "optionalwidget.py": (
        b"import sys\n"
        b"print('private_stdout_canary')\n"
        b"print('private_stderr_canary', file=sys.stderr)\n"
        b"import private_dependency_canary\n"
    ),
    info + "METADATA": b"Metadata-Version: 2.1\nName: slingytrial\nVersion: 1.0\n\n",
    info + "WHEEL": b"Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n\n",
}
"#;
const PACK: &str = r#"
record = []
for name, data in files.items():
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")
    record.append(f"{name},sha256={digest},{len(data)}\n")
record.append(info + "RECORD,,\n")
files[info + "RECORD"] = "".join(record).encode("ascii")

buffer = io.BytesIO()
with zipfile.ZipFile(buffer, "w") as archive:
    for name, data in files.items():
        entry = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
        entry.create_system = 3
        entry.external_attr = 0o100644 << 16
        archive.writestr(entry, data)
sys.stdout.buffer.write(buffer.getvalue())
"#;

fn archive(worker: &PythonWorker) -> Result<Vec<u8>> {
    let bytes = build(worker, CONTENTS)?;
    assert_eq!(bytes.len(), SIZE);
    Ok(bytes)
}

pub(super) fn build(worker: &PythonWorker, contents: &str) -> Result<Vec<u8>> {
    // Run only this fixed test-data generator, with no project or user imports.
    let script = format!("import base64, hashlib, io, sys, zipfile\n{contents}\n{PACK}");
    let tools = worker.executables();
    let [_, python] = tools.as_slice() else {
        panic!("expected the launcher and one system Python");
    };
    let output = Command::new(python)
        .current_dir("/")
        .env_clear()
        .args(["-I", "-S", "-B", "-c", &script])
        .output()?;
    assert!(output.status.success());
    Ok(output.stdout)
}

fn run(
    store: &SetupStore<'_>,
    checkout: &ProjectLocation,
    worker: &PythonWorker,
    options: &Options,
) -> Result<Checkpoint> {
    let review = Review::new(checkout, options)?;
    assert_eq!(review.job.wheels.len(), 1);
    let selection = Selection::read(store, &review)?;
    review.run_approved(
        store,
        selection,
        worker,
        &std::sync::atomic::AtomicBool::new(false),
        || Ok(()),
        |result| {
            assert_eq!(result.output.stdout, b"from the locked wheel\n");
            // Distribution, module and local alias use different names.
            let mut terminal = Vec::new();
            result.show(&mut terminal)?;
            let text = String::from_utf8(terminal)?;
            assert!(text.contains("localwidget.py   ←   slingytrial 1.0"));
            assert!(
                text.contains("localwidget.py   ←   slingytrial 1.0   ·   reported after run"),
                "{text}"
            );
            assert!(text.contains("localwidget   ·   appeared during run"));
            assert!(text.contains("sys   ·   already present"));
            assert!(text.contains("never_loaded   ·   absent both times"));
            assert_eq!(result.imports.len(), 1);
            Ok(true)
        },
    )
}

#[test]
#[ignore = "requires a supported system Python and a working OS sandbox"]
fn run_imports_only_the_locked_wheel_and_reuses_it_after_the_source_is_gone() -> Result<()> {
    let fixture = Fixture::new();
    let project = fixture.0.join("checkout");
    fs::write(
        project.join(".slingy"),
        r#"slingy 1 project "wheel-test"
runtime py { using "cpython" version "3" }
packages deps { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
task job { using @deps run @py "job.py" }
check output { for @job expect metric "stdout.bytes" { minimum 22 maximum 22 } timeout 10s }"#,
    )?;
    let script = project.join("job.py");
    let working = "import sys\nimport localwidget as widget\nif False:\n    import never_loaded\nprint(widget.result())\n";
    fs::write(&script, working)?;
    fs::write(
        project.join("pyproject.toml"),
        "project.dependencies=['slingytrial==1.0']\n",
    )?;
    fs::write(
        project.join("uv.lock"),
        format!(
            "[[package]]\nname='slingytrial'\nversion='1.0'\n\
             wheels=[{{filename='{FILENAME}',size={SIZE},hash='sha256:{SHA256}'}}]\n"
        ),
    )?;
    let home = ProjectLocation::open(&fixture.0.join("state"))?;
    let store = SetupStore::open(&home)?;
    let checkout = ProjectLocation::open(&project)?;
    let adoption = checkout.review_adoption()?;
    let registration = store.propose_existing(&adoption)?.approve_registration()?;
    assert!(matches!(registration, AdoptOutcome::Registered(_)));
    let worker = PythonWorker::discover()?;
    let source = fixture.0.join("library").join(FILENAME);
    let mut options = Options::default();
    options.parse(["run".into(), "--wheel".into(), source.clone().into()])?;

    let mut bytes = archive(&worker)?;
    bytes[0] ^= 1;
    fs::write(&source, &bytes)?;
    fs::set_permissions(&source, fs::Permissions::from_mode(0o600))?;
    let issue = run(&store, &checkout, &worker, &options).unwrap_err();
    assert!(matches!(
        issue.downcast_ref::<slingy_platform::setup::WheelPreparationError>(),
        Some(slingy_platform::setup::WheelPreparationError::Stage(
            slingy_platform::staging::StageError::Integrity(
                slingy_core::artifact::IntegrityError::DigestMismatch
            )
        ))
    ));
    assert_eq!(store.generation_checkpoint(&checkout, None)?, None);

    bytes[0] ^= 1;
    fs::write(&source, bytes)?;
    let first = run(&store, &checkout, &worker, &options)?;
    assert_eq!(first.revision(), 1);
    fs::remove_file(&source)?;
    let mut retained = Options::default();
    retained.parse(["run".into()])?;
    assert_eq!(run(&store, &checkout, &worker, &retained)?, first);
    assert_eq!(store.generation_checkpoint(&checkout, None)?, Some(first));

    // The broken module prints exactly 22 bytes before a nested import
    // fails. Even a matching output count must never reach activation.
    fs::write(&script, "import optionalwidget as widget\n")?;
    let review = Review::new(&checkout, &retained)?;
    let selection = Selection::read(&store, &review)?;
    let message = review
        .run_approved(
            &store,
            selection,
            &worker,
            &std::sync::atomic::AtomicBool::new(false),
            || Ok(()),
            |_| panic!("failed import reached activation approval"),
        )
        .unwrap_err()
        .to_string();
    assert!(message.contains("optionalwidget") && message.contains("slingytrial 1.0"));
    assert!(message.contains("dependency"));
    for private in [
        "canary",
        "Traceback",
        "<slingy-script>",
        "slingy-workflow-",
        "site-packages",
        "/slingy-purelib",
    ] {
        assert!(!message.contains(private));
    }
    assert_eq!(store.generation_checkpoint(&checkout, None)?, Some(first));
    fs::write(&script, working)?;
    assert_eq!(run(&store, &checkout, &worker, &retained)?.id(), first.id());
    assert_eq!(fs::read_dir(&project)?.count(), 4);
    Ok(())
}

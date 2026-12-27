//! All four wheels contain the same working module. Only their declared
//! requirements differ, and each archive has its own matching lock pin.
use super::*;
use std::os::unix::fs::PermissionsExt;

const FILENAME: &str = "trialguard-1.0-py3-none-any.whl";
const CONTENTS: &str = r#"
info = "trialguard-1.0.dist-info/"
files = {
    "trialguard.py": b"value = 42\n",
    info + "METADATA": f"Metadata-Version: 2.1\nName: trialguard\nVersion: 1.0\n{header}\n\n".encode(),
    info + "WHEEL": b"Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n\n",
}
"#;

#[test]
#[ignore = "requires a supported system Python and a working OS sandbox"]
fn wheel_requirements_block_incompatible_replacements_before_activation() -> Result<()> {
    let fixture = Fixture::new();
    let project = fixture.0.join("checkout");
    fs::write(
        project.join(".slingy"),
        r#"slingy 1 project "requirements"
runtime py { using "cpython" version "3" }
packages deps { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
task job { using @deps run @py "job.py" }
check answer { for @job expect metric "stdout.number" { minimum 42 maximum 42 } timeout 10s }"#,
    )?;
    fs::write(
        project.join("job.py"),
        "import trialguard\nprint(trialguard.value)\n",
    )?;
    fs::write(
        project.join("pyproject.toml"),
        "project.dependencies=['trialguard==1.0']\n",
    )?;
    let worker = PythonWorker::discover()?;
    let source = fixture.0.join("library").join(FILENAME);
    let prepare = |header: &str, digest: &str| -> Result<()> {
        let header = serde_json::to_string(header)?;
        let bytes = locked::build(&worker, &format!("header = {header}\n{CONTENTS}"))?;
        fs::write(&source, &bytes)?;
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600))?;
        fs::write(
            project.join("uv.lock"),
            format!(
                "[[package]]\nname='trialguard'\nversion='1.0'\n\
                 wheels=[{{filename='{FILENAME}',size={},hash='sha256:{digest}'}}]\n",
                bytes.len()
            ),
        )?;
        Ok(())
    };
    // No extra was requested, so the optional dependency can be absent.
    prepare(
        r#"Requires-Python: >=3.8,<4
Provides-Extra: feature
Requires-Dist: private_canary_dependency>=1; extra == "feature""#,
        "f384b192342209c64b8b2b53a5eaf26d04d6970d18f037d46c20e7ee68add6bb",
    )?;
    let home = ProjectLocation::open(&fixture.0.join("state"))?;
    let store = SetupStore::open(&home)?;
    let checkout = ProjectLocation::open(&project)?;
    let adoption = checkout.review_adoption()?;
    assert!(matches!(
        store.propose_existing(&adoption)?.approve_registration()?,
        AdoptOutcome::Registered(_)
    ));
    let mut options = Options::default();
    options.parse([
        "run".into(),
        "--fresh".into(),
        "--wheel".into(),
        source.clone().into(),
    ])?;
    let run = |expect_success: bool| -> Result<Checkpoint> {
        let review = Review::new(&checkout, &options)?;
        let selection = Selection::read(&store, &review)?;
        review.run_approved(
            &store,
            selection,
            &worker,
            &AtomicBool::new(false),
            || Ok(()),
            |pass| {
                assert!(
                    expect_success,
                    "incompatible wheel reached activation approval"
                );
                assert_eq!(pass.output.stdout, b"42\n");
                assert_eq!(pass.inactive_requirements, 1);
                let mut display = Vec::new();
                pass.show(&mut display)?;
                let text = String::from_utf8(display)?;
                assert!(text.contains("No extras selected"));
                assert!(!text.contains("canary"));
                Ok(true)
            },
        )
    };
    let first = run(true)?;
    assert_eq!(first.revision(), 1);
    for (header, digest, reason) in [
        (
            "Requires-Python: >=99",
            "41f887d33eb200754f4334dc778f4fac59849e8a2077349383d968e7cf547087",
            "Python",
        ),
        (
            "Requires-Dist: private_canary_dependency==1.0",
            "5fa309b6f486697a36a507a343667ec55fe2edc1b78a518614792264359b6948",
            "dependency",
        ),
        // A prefix match on the unselected extra would miss the second clause.
        (
            r#"Provides-Extra: x
Requires-Dist: private_canary_dependency>=1; extra == "x" or python_version > "3""#,
            "5b3a47fc06f24e4990d9f5cc327fbf6ed9796cd2b340746b06a8cbf93ab541a4",
            "cannot verify",
        ),
    ] {
        prepare(header, digest)?;
        let message = run(false).unwrap_err().to_string();
        assert!(message.contains("Wheel 1") && message.contains(reason));
        assert!(!message.contains("canary") && !message.contains("slingy-workflow-"));
        let history = store.generation_history(&checkout, None, 2)?;
        assert_eq!(history.active(), Some(first));
        assert_eq!(history.entries().len(), 1);
    }
    Ok(())
}

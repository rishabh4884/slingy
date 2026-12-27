//! Two direct wheels share one dependency. The script never imports the
//! shared module itself, so a direct-only selection cannot pass the trial.
use super::*;
use std::os::unix::fs::PermissionsExt;

// Lock order deliberately differs from both manifest and alphabetical
// order. Keep these pins independent of the generated wheel bytes.
const LOCK: &str = r#"[[package]]
name = "alpha"
version = "1.0"
dependencies = [{name = "common"}]
wheels = [{filename="alpha-1.0-py3-none-any.whl", size=928, hash="sha256:967ded9ec86ee708986c752380e3d192bc3eea28d837ddab297ed453a97b6356"}]

[[package]]
name = "common"
version = "1.0"
wheels = [{filename="common-1.0-py3-none-any.whl", size=886, hash="sha256:716c184ddd3766e67212017e53b5f2db97f8306063137fc5b5492c96332cb04a"}]

[[package]]
name = "beta"
version = "1.0"
dependencies = [{name = "common"}]
wheels = [{filename="beta-1.0-py3-none-any.whl", size=915, hash="sha256:e78631b5de6bddd76b0f7b96f927c0dc77ee385e6207444d5bcacf68d4163bfb"}]
"#;

const CONTENTS: &str = r#"
code = {
    "alpha": b"import common\nvalue = common.base - 1\n",
    "beta": b"import common\nvalue = common.base + 1\n",
    "common": b"base = 21\n",
}[name]
info = f"{name}-1.0.dist-info/"
requires = "" if name == "common" else "Requires-Dist: common==1.0\n"
files = {
    name + ".py": code,
    info + "METADATA": f"Metadata-Version: 2.1\nName: {name}\nVersion: 1.0\n{requires}\n".encode(),
    info + "WHEEL": b"Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n\n",
}
"#;

#[test]
#[ignore = "requires a supported system Python and a working OS sandbox"]
fn a_shared_transitive_wheel_is_selected_once_and_reused_offline() -> Result<()> {
    let fixture = Fixture::new();
    let project = fixture.0.join("checkout");
    fs::write(
        project.join(".slingy"),
        r#"slingy 1 project "shared"
runtime py { using "cpython" version "3" }
packages deps { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
task job { using @deps run @py "job.py" }
check total { for @job expect metric "stdout.number" { minimum 42 maximum 42 } timeout 10s }"#,
    )?;
    fs::write(
        project.join("job.py"),
        "import alpha, beta\nassert alpha.common is beta.common\nprint(alpha.value + beta.value)\n",
    )?;
    fs::write(
        project.join("pyproject.toml"),
        "project.dependencies=['beta==1.0', 'alpha==1.0']\n",
    )?;
    fs::write(project.join("uv.lock"), LOCK)?;
    let home = ProjectLocation::open(&fixture.0.join("state"))?;
    let store = SetupStore::open(&home)?;
    let checkout = ProjectLocation::open(&project)?;
    let adoption = checkout.review_adoption()?;
    assert!(matches!(
        store.propose_existing(&adoption)?.approve_registration()?,
        AdoptOutcome::Registered(_)
    ));
    let worker = PythonWorker::discover()?;
    let mut args = vec!["run".into()];
    for name in ["alpha", "common", "beta"] {
        let bytes = locked::build(&worker, &format!("name = '{name}'\n{CONTENTS}"))?;
        let path = fixture
            .0
            .join("library")
            .join(format!("{name}-1.0-py3-none-any.whl"));
        fs::write(&path, bytes)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        args.extend(["--wheel".into(), path.into_os_string()]);
    }
    let mut supplied = Options::default();
    supplied.parse(args)?;
    let missing_link = LOCK.replacen("dependencies = [{name = \"common\"}]", "", 1);
    // Beta still selects common. Alpha's own verified metadata requires it
    // too, so the graph is incomplete even though all three wheels are here.
    fs::write(project.join("uv.lock"), &missing_link)?;
    let incomplete = Review::new(&checkout, &supplied)?;
    assert_eq!(incomplete.job.wheels[1].required_by, [3]);
    let issue = incomplete
        .run_approved(
            &store,
            Selection::read(&store, &incomplete)?,
            &worker,
            &AtomicBool::new(false),
            || Ok(()),
            |_| panic!("a missing link reached activation approval"),
        )
        .unwrap_err();
    assert!(
        issue
            .to_string()
            .contains("Wheel 1 declares a dependency missing")
    );
    assert_eq!(store.generation_checkpoint(&checkout, None)?, None);
    fs::write(project.join("uv.lock"), LOCK)?;
    let run = |options: &Options, edit_lock: bool| -> Result<Checkpoint> {
        let review = Review::new(&checkout, options)?;
        let [alpha, common, beta] = review.job.wheels.as_slice() else {
            panic!("expected exactly three wheels")
        };
        assert_eq!([alpha.row, common.row, beta.row], [1, 2, 3]);
        assert!(alpha.direct && !common.direct && beta.direct);
        assert_eq!(common.required_by, [1, 3]);
        assert_eq!(review.locked_bytes, 928 + 886 + 915);
        let mut preview = Vec::new();
        review.preview(&mut preview)?;
        let text = String::from_utf8(preview)?;
        assert_eq!(text.matches("common 1.0").count(), 1);
        assert!(text.contains("required by alpha, beta"));
        let selection = Selection::read(&store, &review)?;
        review.run_approved(
            &store,
            selection,
            &worker,
            &AtomicBool::new(false),
            || Ok(()),
            |pass| {
                assert_eq!(pass.output.stdout, b"42\n");
                if edit_lock {
                    // The same three files still suffice, but the reason
                    // for selecting common changes during final approval.
                    fs::write(project.join("uv.lock"), &missing_link)?;
                }
                Ok(true)
            },
        )
    };
    let first = run(&supplied, false)?;
    assert_eq!(first.revision(), 1);
    for path in &supplied.wheels {
        fs::remove_file(path)?;
    }
    assert_eq!(run(&Options::default(), false)?, first);
    assert_eq!(store.generation_checkpoint(&checkout, None)?, Some(first));
    let fresh = Options {
        fresh: true,
        ..Options::default()
    };
    let second = run(&fresh, false)?;
    assert_ne!(second.id(), first.id());
    let restore = Options {
        checkpoint: Some(1),
        ..Options::default()
    };
    let restored = run(&restore, false)?;
    assert_eq!(restored.id(), first.id());
    assert_eq!(restored.revision(), 3);
    assert_eq!(fs::read_to_string(project.join("uv.lock"))?, LOCK);
    assert!(run(&fresh, true).is_err());
    assert_ne!(fs::read_to_string(project.join("uv.lock"))?, LOCK);
    assert_eq!(
        store.generation_checkpoint(&checkout, None)?,
        Some(restored)
    );
    Ok(())
}

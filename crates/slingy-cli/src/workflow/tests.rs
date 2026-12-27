mod chain;
mod legacy;
mod locked;
mod number;
mod requirements;

use super::metrics::count;
use super::trial::Passed;
use super::*;
use locked::Fixture;
use slingy_platform::python_worker::Output;
use slingy_platform::setup::AdoptOutcome;
use slingy_platform::setup::generation::GenerationChange;
use std::fs;
use std::sync::atomic::AtomicBool;

const DEFINITION: &str = r#"slingy 1 project "trial"
runtime py { using "cpython" version "3" }
input rows { from "values.txt" expose as "VALUES" access "read" }
task sum { reading @rows run @py "total.py" }
check lines { for @sum expect metric "stdout.lines" { minimum 1 maximum 1 } timeout 5s }
check size { for @sum expect metric "stdout.bytes" { minimum 2 maximum 8 } timeout 5s }"#;
const SCRIPT: &str = "import os\nwith open(os.environ['VALUES'], 'rb') as rows:\n    print(sum(int(row) for row in rows))\n";

#[test]
fn measured_output_counts_bytes_and_unterminated_binary_lines() {
    for (bytes, lines) in [
        (b"".as_slice(), 0),
        (b"\n", 1),
        (b"a\n\n", 2),
        (b"a\r\nb", 2),
        (b"\xff\x00", 1),
    ] {
        assert_eq!(count(bytes, "stdout.lines"), Some(lines));
        assert_eq!(count(bytes, "stdout.bytes"), Some(bytes.len()));
        assert_eq!(count(bytes, "stdout.unavailable"), None);
    }
}

#[test]
fn import_hints_require_matching_source_positions_and_an_exact_file_owner() -> Result<()> {
    use slingy_platform::diagnostics::ImportFailure::{Dependency, Member, Missing};
    let root = Fixture::new();
    let folder = root.0.join("checkout");
    fs::write(folder.join(".slingy"), DEFINITION)?;
    fs::write(folder.join("values.txt"), "10\n20\n")?;
    fs::write(
        folder.join("total.py"),
        "import alpha.api as private_alias\nfrom sys import private_name\n",
    )?;
    let checkout = ProjectLocation::open(&folder)?;
    let options = Options::default();
    let review = Review::new(&checkout, &options)?;
    let (names, _) = imports::sample(&review.job.import_modules);
    assert_eq!(names, ["alpha.api", "sys", "alpha"]);
    let explain = |hint| imports::explain(hint, &names, &review.job, &[]);
    let direct = explain(Missing { index: 2, line: 1 }).unwrap();
    assert!(direct.to_string().contains("'alpha' on line 1"));
    assert!(!format!("{direct:?}").contains("alpha"));
    let member = explain(Member { index: 1, line: 2 }).unwrap();
    assert!(member.to_string().contains("a name from 'sys' on line 2"));
    assert!(!member.to_string().contains("private_name"));
    for inconsistent in [
        Missing { index: 2, line: 2 },
        Member { index: 1, line: 3 },
        Missing { index: 3, line: 1 },
        Dependency {
            index: 0,
            package: false,
            missing: Some(1),
        },
    ] {
        assert!(explain(inconsistent).is_none());
    }
    Ok(())
}

#[test]
#[ignore = "requires a supported system Python and a working OS sandbox"]
fn verified_runs_reuse_change_and_restore_with_current_inputs() -> Result<()> {
    let root = Fixture::new();
    let folder = root.0.join("checkout");
    let data = folder.join("values.txt");
    let script = folder.join("total.py");
    fs::write(folder.join(".slingy"), DEFINITION)?;
    fs::write(&script, SCRIPT)?;
    fs::write(&data, "10\n20\n")?;
    let state = ProjectLocation::open(&root.0.join("state"))?;
    let checkout = ProjectLocation::open(&folder)?;
    let store = SetupStore::open(&state)?;
    let adoption = checkout.review_adoption()?;
    assert!(matches!(
        store.propose_existing(&adoption)?.approve_registration()?,
        AdoptOutcome::Registered(_)
    ));
    let worker = PythonWorker::discover()?;
    let run = Options::default();
    let fresh = Options {
        fresh: true,
        ..Options::default()
    };
    let restore = Options {
        checkpoint: Some(1),
        ..Options::default()
    };
    let check = |options: &Options, expected: &[u8]| -> Result<Checkpoint> {
        let review = Review::new(&checkout, options)?;
        let selection = Selection::read(&store, &review)?;
        review.run_approved(
            &store,
            selection,
            &worker,
            &AtomicBool::new(false),
            || Ok(()),
            |pass| {
                assert_eq!(pass.output.stdout, expected);
                let sample = Passed {
                    proposed: pass.proposed,
                    output: Output {
                        stdout: b"\x1b[2J\x07\r\nType activate XXXXXXXX\x00\xff".to_vec(),
                        version: pass.output.version.clone(),
                    },
                    review: pass.review,
                    imports: vec![],
                    runtime: imports::Runtime::Unavailable,
                    inactive_requirements: 0,
                };
                let mut display = Vec::new();
                sample.show(&mut display)?;
                assert!(display.iter().all(|&b| b == b'\n' || !b.is_ascii_control()));
                assert!(String::from_utf8(display)?.contains(r"\x1b[2J\x07\r\nType activate"));
                Ok(true)
            },
        )
    };
    let first = check(&run, b"30\n")?;
    assert_eq!(first.revision(), 1);
    assert_eq!(check(&run, b"30\n")?, first);
    assert!(check(&restore, b"30\n").is_err());
    fs::write(&data, "20\n30\n")?;
    let changed = check(&run, b"50\n")?;
    assert_eq!(changed.id(), first.id());
    assert_eq!(changed.revision(), 2);
    let separate = check(&fresh, b"50\n")?;
    assert_ne!(separate.id(), first.id());
    assert_eq!(separate.revision(), 3);

    let rejected = Review::new(&checkout, &restore)?;
    let selection = Selection::read(&store, &rejected)?;
    assert!(
        rejected
            .run_approved(
                &store,
                selection,
                &worker,
                &AtomicBool::new(false),
                || Ok(()),
                |_| Ok(false)
            )
            .is_err()
    );
    let error = rejected
        .run_approved(
            &store,
            selection,
            &worker,
            &AtomicBool::new(false),
            || Ok(()),
            |_| {
                fs::write(&data, "20\n40\n")?;
                Ok(true)
            },
        )
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<GenerationError>(),
        Some(&GenerationError::Bindings)
    );
    assert_eq!(
        store.generation_checkpoint(&checkout, None)?,
        Some(separate)
    );

    fs::write(&script, "print('one')\nprint('two')\n")?;
    let failure = check(&run, b"").unwrap_err();
    assert!(failure.to_string().contains("stdout.lines = 2"));
    fs::write(&script, "raise RuntimeError('private failure')\n")?;
    assert!(
        !check(&run, b"")
            .unwrap_err()
            .to_string()
            .contains("private failure")
    );
    assert_eq!(
        store.generation_checkpoint(&checkout, None)?,
        Some(separate)
    );
    fs::write(&script, SCRIPT)?;
    let restored = check(&restore, b"60\n")?;
    assert_eq!(restored.id(), first.id());
    assert_eq!(restored.revision(), 4);
    let page = store.generation_history(&checkout, None, 10)?;
    assert_eq!(
        page.entries()
            .iter()
            .map(|item| item.change())
            .collect::<Vec<_>>(),
        [
            GenerationChange::Restore,
            GenerationChange::Switch,
            GenerationChange::Recheck,
            GenerationChange::Initial
        ]
    );
    assert_eq!(fs::read_to_string(data)?, "20\n40\n");
    assert_eq!(fs::read_to_string(script)?, SCRIPT);
    assert_eq!(fs::read_dir(folder)?.count(), 3);
    Ok(())
}

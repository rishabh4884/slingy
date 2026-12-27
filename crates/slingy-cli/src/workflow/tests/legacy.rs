//! Seed history through earlier workers so the fixture is independent
//! of the controller's choice of worker for new environments.
use super::*;
use slingy_core::inspection::plan::Measurement;
use slingy_platform::GenerationBindings;
use slingy_platform::observation;
use slingy_platform::python_worker::{Job, MAX_INPUT_BYTES, MAX_SCRIPT_BYTES};
use slingy_platform::setup::generation::Coexistence;
use slingy_platform::supervision::DirectSession;
use trial::LAYOUT;

#[derive(Clone, Copy)]
enum Seed {
    Original,
    Observing,
}

fn activate(
    checkout: &ProjectLocation,
    store: &SetupStore<'_>,
    worker: &PythonWorker,
    seed: Seed,
) -> Result<Checkpoint> {
    // Pin the provider shipped before runtime observations. Otherwise an
    // edit to its bootstrap could silently change both sides of this test.
    assert_eq!(
        worker.provider(),
        [
            0x04, 0x75, 0xa3, 0x60, 0x35, 0x53, 0x62, 0x1a, 0xfb, 0x50, 0x15, 0x56, 0xb3, 0xe0,
            0x19, 0xf1, 0x3b, 0xb6, 0xd2, 0x23, 0x34, 0x49, 0x83, 0x4f, 0x20, 0x48, 0xdd, 0x90,
            0x19, 0x39, 0xbc, 0x10,
        ]
    );
    let provider = match seed {
        Seed::Original => worker.provider(),
        Seed::Observing => {
            let fingerprint = observation::provider(worker);
            // This is the worker shipped before import failure diagnostics.
            assert_eq!(
                fingerprint,
                [
                    0xf3, 0xa6, 0x18, 0xa6, 0x2e, 0x54, 0xbb, 0x93, 0x0b, 0xb3, 0xe9, 0x4d, 0xef,
                    0xcd, 0x55, 0xcd, 0x33, 0xc3, 0xce, 0x89, 0x58, 0x8b, 0x3b, 0x50, 0x6b, 0x2a,
                    0x94, 0x0e, 0x35, 0xbe, 0x7c, 0x02,
                ]
            );
            fingerprint
        }
    };
    let options = Options::default();
    let review = Review::new(checkout, &options)?;
    let cancel = AtomicBool::new(false);
    let script = checkout.snapshot("total.py", MAX_SCRIPT_BYTES)?.unwrap();
    let rows = checkout.snapshot("values.txt", MAX_INPUT_BYTES)?.unwrap();
    let version = worker.version()?;
    let bindings = GenerationBindings {
        executables: &worker.executables(),
        max_executable_bytes: LOCK_LIMIT,
        inputs: &[&script, &rows],
        provider,
    };
    let staged = store
        .review_offline_wheels(checkout, review.request, LOCK_LIMIT)?
        .select_standard_library()?
        .stage_approved()?;
    let candidate = staged
        .review_generation(LAYOUT)?
        .prepare_approved(&cancel)?;
    let mut session =
        DirectSession::new(candidate.reserve_trial_approved()?, Duration::from_secs(3));
    let checked =
        candidate.verify_approved(bindings, &mut session, &cancel, |trial, session| {
            let job = Job {
                script: script.bytes(),
                input: Some(("VALUES", rows.bytes())),
                library: None,
                version: &version,
                timeout: review.timeout,
            };
            let output = match seed {
                Seed::Original => worker.run(session, job, &cancel).unwrap(),
                Seed::Observing => {
                    let (output, report) =
                        observation::run(worker, session, job, &review.job.import_modules, &cancel)
                            .unwrap();
                    let rows = report.unwrap();
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0].module, "os");
                    output
                }
            };
            assert_eq!(output.stdout, b"30\n");
            for (name, subject) in [("lines", "stdout.lines"), ("size", "stdout.bytes")] {
                let value = count(&output.stdout, subject).unwrap().to_string();
                trial.measure(name, subject, Measurement::Metric(&value))?;
            }
            Ok(())
        })?;
    session
        .into_reservation()
        .map_err(|_| GenerationError::Workers)?
        .release_after_cleanup()?;
    Ok(checked.activate_approved(bindings, Coexistence::RequireIdle, &cancel)?)
}

#[test]
#[ignore = "requires a supported system Python and a working OS sandbox"]
fn original_worker_checkpoints_survive_rechecks_and_restore_across_a_fresh_run() -> Result<()> {
    let root = Fixture::new();
    let folder = root.0.join("checkout");
    fs::write(folder.join(".slingy"), DEFINITION)?;
    fs::write(folder.join("total.py"), SCRIPT)?;
    fs::write(folder.join("values.txt"), "10\n20\n")?;
    let state = ProjectLocation::open(&root.0.join("state"))?;
    let checkout = ProjectLocation::open(&folder)?;
    let store = SetupStore::open(&state)?;
    let adoption = checkout.review_adoption()?;
    assert!(matches!(
        store.propose_existing(&adoption)?.approve_registration()?,
        AdoptOutcome::Registered(_)
    ));
    let worker = PythonWorker::discover()?;
    let first = activate(&checkout, &store, &worker, Seed::Original)?;
    assert_eq!(first.revision(), 1);

    let run = |options: Options, expected: &[u8], original: bool| -> Result<Checkpoint> {
        let review = Review::new(&checkout, &options)?;
        let selection = Selection::read(&store, &review)?;
        review.run_approved(
            &store,
            selection,
            &worker,
            &AtomicBool::new(false),
            || Ok(()),
            |passed| {
                assert_eq!(passed.output.stdout, expected);
                let mut display = Vec::new();
                passed.show(&mut display)?;
                let text = String::from_utf8(display)?;
                assert_eq!(text.contains("original worker"), original, "{text}");
                assert_eq!(text.contains("Runtime modules"), !original, "{text}");
                Ok(true)
            },
        )
    };
    assert_eq!(run(Options::default(), b"30\n", true)?, first);
    let fresh = Options {
        fresh: true,
        ..Options::default()
    };
    let second = run(fresh, b"30\n", false)?;
    assert_ne!(second.id(), first.id());
    assert_eq!(second.revision(), 2);
    assert_eq!(run(Options::default(), b"30\n", false)?, second);

    fs::write(folder.join("values.txt"), "20\n30\n")?;
    let restore = Options {
        checkpoint: Some(1),
        ..Options::default()
    };
    let restored = run(restore, b"50\n", true)?;
    assert_eq!(restored.id(), first.id());
    assert_eq!(restored.revision(), 3);
    assert_eq!(
        store.generation_checkpoint(&checkout, None)?,
        Some(restored)
    );
    Ok(())
}

#[test]
#[ignore = "requires a supported system Python and a working OS sandbox"]
fn observing_checkpoints_keep_their_worker_across_import_failures_and_restore() -> Result<()> {
    let root = Fixture::new();
    let folder = root.0.join("checkout");
    let script = folder.join("total.py");
    let input = folder.join("values.txt");
    fs::write(folder.join(".slingy"), DEFINITION)?;
    fs::write(&script, SCRIPT)?;
    fs::write(&input, "10\n20\n")?;
    let state = ProjectLocation::open(&root.0.join("state"))?;
    let checkout = ProjectLocation::open(&folder)?;
    let store = SetupStore::open(&state)?;
    let adoption = checkout.review_adoption()?;
    assert!(matches!(
        store.propose_existing(&adoption)?.approve_registration()?,
        AdoptOutcome::Registered(_)
    ));
    let worker = PythonWorker::discover()?;
    let first = activate(&checkout, &store, &worker, Seed::Observing)?;
    assert_eq!(first.revision(), 1);

    let run = |options: &Options, expected: Option<&[u8]>| -> Result<Checkpoint> {
        let review = Review::new(&checkout, options)?;
        let selection = Selection::read(&store, &review)?;
        review.run_approved(
            &store,
            selection,
            &worker,
            &AtomicBool::new(false),
            || Ok(()),
            |passed| {
                let bytes = expected.expect("import failure reached activation");
                assert_eq!(passed.output.stdout, bytes);
                let mut display = Vec::new();
                passed.show(&mut display)?;
                assert!(String::from_utf8(display)?.contains("Runtime modules"));
                Ok(true)
            },
        )
    };
    let recheck = Options::default();
    let fresh = Options {
        fresh: true,
        ..Options::default()
    };
    let restore = Options {
        checkpoint: Some(1),
        ..Options::default()
    };
    assert_eq!(run(&recheck, Some(b"30\n"))?, first);
    let second = run(&fresh, Some(b"30\n"))?;
    assert_ne!(second.id(), first.id());
    assert_eq!(second.revision(), 2);

    // A restore must use H1's provider even when H2 has better diagnostics.
    // Neither failure should reach activation or get retried on a different worker.
    const MISSING: &str = "slingy_unavailable_checkpoint_module";
    fs::write(&script, format!("import {MISSING}\n{SCRIPT}"))?;
    let current = run(&recheck, None).unwrap_err().to_string();
    assert!(current.contains(MISSING), "{current}");
    let old = run(&restore, None).unwrap_err().to_string();
    assert!(!old.contains(MISSING));
    assert!(
        old.contains(&slingy_platform::python_worker::WorkerError::Failed.to_string()),
        "{old}"
    );
    assert_eq!(store.generation_checkpoint(&checkout, None)?, Some(second));

    fs::write(&script, SCRIPT)?;
    fs::write(&input, "20\n30\n")?;
    let restored = run(&restore, Some(b"50\n"))?;
    assert_eq!(restored.id(), first.id());
    assert_eq!(restored.revision(), 3);
    assert_eq!(
        store.generation_checkpoint(&checkout, None)?,
        Some(restored)
    );
    Ok(())
}

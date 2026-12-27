//! Seed history through the original worker so the fixture is independent
//! of the controller's choice of worker for new environments.
use super::*;
use slingy_core::inspection::plan::Measurement;
use slingy_platform::GenerationBindings;
use slingy_platform::python_worker::{Job, MAX_INPUT_BYTES, MAX_SCRIPT_BYTES};
use slingy_platform::setup::generation::Coexistence;
use slingy_platform::supervision::DirectSession;
use trial::LAYOUT;

fn activate_original(
    checkout: &ProjectLocation,
    store: &SetupStore<'_>,
    worker: &PythonWorker,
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
        provider: worker.provider(),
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
            let output = worker.run(session, job, &cancel).unwrap();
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
    let first = activate_original(&checkout, &store, &worker)?;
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

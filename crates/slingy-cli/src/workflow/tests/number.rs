use super::*;

const NUMERIC: &str = r#"slingy 1 project "precision"
runtime py { using "cpython" version "3" }
input sample { from "value.bin" expose as "VALUE" access "read" }
input hidden { from private "unavailable" expose as "OTHER" }
task echo { reading @sample or @hidden run @py "echo.py" }
check lines { for @echo with @sample expect metric "stdout.lines" { minimum 1 maximum 1 } timeout 5s }
check size { for @echo with @sample expect metric "stdout.bytes" { minimum 24 maximum 24 } timeout 5s }
check score { for @echo with @sample expect metric "stdout.number" { minimum 1.123456789012345678901 maximum 1.123456789012345678901 } timeout 5s }
check other { for @echo with @hidden expect metric "stdout.number" { maximum 0 } timeout 5s }"#;

#[test]
#[ignore = "requires a supported system Python and a working OS sandbox"]
fn exact_stdout_number_rejects_wrong_or_malformed_results_before_approval() -> Result<()> {
    let root = Fixture::new();
    let folder = root.0.join("checkout");
    let data = folder.join("value.bin");
    let exact = b"1.123456789012345678901\n";
    fs::write(&data, exact)?;
    fs::write(folder.join(".slingy"), NUMERIC)?;
    fs::write(
        folder.join("echo.py"),
        r#"import os, sys
assert dict(os.environ) == {'VALUE': '/dev/stdin'}
with open(os.environ['VALUE'], 'rb') as stream:
    sys.stdout.buffer.write(stream.read())
sys.stderr.write('stderr_canary')
"#,
    )?;
    let state = ProjectLocation::open(&root.0.join("state"))?;
    let checkout = ProjectLocation::open(&folder)?;
    let store = SetupStore::open(&state)?;
    let adoption = checkout.review_adoption()?;
    assert!(matches!(
        store.propose_existing(&adoption)?.approve_registration()?,
        AdoptOutcome::Registered(_)
    ));
    let worker = PythonWorker::discover()?;
    let options = Options {
        case: Some("sample".into()),
        ..Options::default()
    };
    let run = |expected: Option<&[u8]>| -> Result<Checkpoint> {
        let review = Review::new(&checkout, &options)?;
        assert_eq!(review.plan.verification.len(), 3);
        let selection = Selection::read(&store, &review)?;
        review.run_approved(
            &store,
            selection,
            &worker,
            &AtomicBool::new(false),
            || Ok(()),
            |pass| {
                let bytes = expected.expect("failed numeric check reached activation approval");
                assert_eq!(pass.output.stdout, bytes);
                let mut terminal = Vec::new();
                pass.show(&mut terminal)?;
                let text = String::from_utf8(terminal)?;
                assert!(text.contains("@score   ·   stdout.number within range"));
                assert!(text.contains("stdout.lines = 1") && text.contains("stdout.bytes = 24"));
                assert_eq!(text.matches("1.123456789").count(), 1);
                assert!(!text.contains("stderr_canary"));
                Ok(true)
            },
        )
    };
    let first = run(Some(exact))?;
    assert_eq!(first.revision(), 1);
    // Both failures still satisfy the byte and line checks. Binary64 would
    // round the two adjacent decimals to the same value.
    for rejected in [
        b"1.123456789012345678902\n",
        b"secret_canary_payload!\xff\n",
    ] {
        fs::write(&data, rejected)?;
        let message = run(None).unwrap_err().to_string();
        assert!(message.contains("stdout.number"));
        assert!(!message.contains("1.123456") && !message.contains("canary"));
        assert_eq!(store.generation_checkpoint(&checkout, None)?, Some(first));
    }
    let equivalent = b"1.1234567890123456789010";
    fs::write(&data, equivalent)?;
    let next = run(Some(equivalent))?;
    assert_eq!(next.id(), first.id());
    assert_eq!(next.revision(), 2);
    assert_eq!(store.generation_checkpoint(&checkout, None)?, Some(next));
    Ok(())
}

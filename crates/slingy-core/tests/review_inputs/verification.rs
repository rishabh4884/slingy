use super::{Area, InputComparison, Project};
use slingy_core::inspection::plan::{CheckOutcome::*, Measurement, Verification};
use std::time::Duration;

fn check(assertions: &str) -> Verification {
    let mut project = Project::new();
    project.files[0].1.push_str(&format!(
        "\ncheck result {{ for @job expect {assertions} timeout 2s }}"
    ));
    project.review().0.verification.pop().unwrap()
}

#[test]
fn video_compares_all_fields_at_both_edges_without_rounding() {
    let rule = check(
        r#"video "canary.mp4" {
        duration 30s within 100ms resolution 1920 x 1080 codec "h264" }"#,
    );
    let compare = |duration| {
        rule.compare(
            "canary.mp4",
            rule.timeout(),
            &[Measurement::Video {
                codec: "h264",
                width: 1920,
                height: 1080,
                duration,
            }],
        )
    };
    let low = Duration::from_millis(29900);
    let high = Duration::from_millis(30100);
    assert_eq!(compare(low), Matched);
    assert_eq!(compare(high), Matched);
    assert_eq!(
        compare(low - Duration::from_nanos(1)),
        Mismatch(vec!["duration"])
    );
    assert_eq!(
        compare(high + Duration::from_nanos(1)),
        Mismatch(vec!["duration"])
    );
    assert_eq!(compare(Duration::ZERO), InvalidMeasurement);
    let different = Measurement::Video {
        codec: "other",
        width: 1080,
        height: 1920,
        duration: Duration::from_secs(10),
    };
    assert_eq!(
        rule.compare("canary.mp4", Duration::ZERO, &[different]),
        Mismatch(vec!["codec", "resolution", "duration"])
    );
    let only = check(r#"video "canary.mp4" { duration 10s }"#);
    assert_eq!(
        only.compare("canary.mp4", Duration::ZERO, &[different]),
        Matched
    );
}

#[test]
fn missing_ambiguous_wrong_and_late_observations_are_distinct() {
    let rule = check(r#"metric "canary" { minimum 0.9999999999999999999 maximum 1 }"#);
    let elapsed = rule.timeout();
    let metric = Measurement::Metric("1.000");
    assert_eq!(rule.compare("canary", elapsed, &[]), Missing);
    assert_eq!(
        rule.compare("canary", elapsed, &[metric, metric]),
        Duplicate
    );
    assert_eq!(
        rule.compare("different", elapsed, &[metric]),
        DifferentSubject
    );
    assert_eq!(
        rule.compare("canary", elapsed + Duration::from_nanos(1), &[metric]),
        TimedOut
    );
    assert_eq!(rule.compare("canary", elapsed, &[metric]), Matched);
    for (value, result) in [
        ("0.9999999999999999999", Matched),
        ("0.9999999999999999998", Mismatch(vec!["minimum"])),
        ("1.0000000000000000001", Mismatch(vec!["maximum"])),
        ("NaN", InvalidMeasurement),
        ("1\n1", InvalidMeasurement),
    ] {
        assert_eq!(
            rule.compare("canary", elapsed, &[Measurement::Metric(value)]),
            result
        );
    }
}

#[test]
fn http_checks_the_response_time_separately_from_the_whole_deadline() {
    let rule = check(r#"http "/canary" { response within 500ms status 204 }"#);
    let compare = |status, response| {
        rule.compare(
            "/canary",
            rule.timeout(),
            &[Measurement::Http { status, response }],
        )
    };
    let bound = Duration::from_millis(500);
    assert_eq!(compare(204, bound), Matched);
    assert_eq!(
        compare(200, bound + Duration::from_nanos(1)),
        Mismatch(vec!["status", "response"])
    );
    assert_eq!(compare(99, bound), InvalidMeasurement);
    assert_eq!(compare(204, Duration::from_secs(3)), InvalidMeasurement);
    assert_eq!(
        rule.compare("/canary", bound, &[Measurement::Metric("204")]),
        DifferentKind
    );
}

#[test]
fn changing_a_private_threshold_invalidates_the_review_even_when_its_summary_matches() {
    let mut project = Project::new();
    project.files[0].1.push_str(
        r#"
        check result { for @job expect metric "canary" { maximum 11 } timeout 1m }"#,
    );
    let (mut before, original) = project.review();
    project.files[0].1 = project.files[0].1.replace("maximum 11", "maximum 10");
    let (after, revised) = project.review();
    assert_eq!(original, revised);
    assert_eq!(
        before.compare_inputs(&after),
        InputComparison::Changed(vec![Area::Definitions])
    );
    let value = [Measurement::Metric("11")];
    assert_eq!(
        before.verification[0].compare("canary", Duration::ZERO, &value),
        Matched
    );
    assert_eq!(
        after.verification[0].compare("canary", Duration::ZERO, &value),
        Mismatch(vec!["maximum"])
    );
    assert_eq!(project.review().1, revised);
    assert_ne!(
        before.generation_evidence().unwrap(),
        after.generation_evidence().unwrap()
    );
    // Replacing the public list must not detach it from the private rule.
    before.verification = after.verification;
    assert_eq!(before.generation_evidence(), None);
}

#[test]
fn generation_checks_cannot_be_removed_or_replaced_by_a_lookalike() {
    for (first, other) in [
        (
            r#"video "clip" { duration 30s within 10ms }"#,
            r#"video "clip" { duration 30s within 20ms }"#,
        ),
        (
            r#"http "/health" { status 204 }"#,
            r#"http "/other" { status 204 }"#,
        ),
        (
            r#"metric "rate" { minimum 0.123 }"#,
            r#"metric "rate" { minimum 0.124 }"#,
        ),
    ] {
        let mut project = Project::new();
        project.files[0].1.push_str(&format!(
            "\ncheck result {{ for @job expect {first} timeout 2s }}"
        ));
        let (mut plan, _) = project.review();
        let expected = plan.generation_evidence().unwrap();
        plan.verification[0] = check(other);
        assert_eq!(plan.generation_evidence(), None);
        plan.verification[0] = check(first);
        assert_eq!(plan.generation_evidence(), Some(expected));
        plan.checks.clear();
        assert_eq!(plan.generation_evidence(), None);
        plan.verification.clear();
        assert_eq!(plan.generation_evidence(), None);
    }
}

#[test]
fn stdout_number_accepts_one_complete_decimal_with_an_optional_line_ending() {
    let rule = check(r#"metric "stdout.number" { minimum -1.0000000000000000001 maximum 0 }"#);
    let compare = |bytes| {
        let value = Measurement::stdout_number(bytes).unwrap();
        rule.compare("stdout.number", rule.timeout(), &[value])
    };
    for bytes in [
        b"-1.0000000000000000001".as_slice(),
        b"-1.00000000000000000010\n",
        b"-0.90\r\n",
        b"-0.000",
        b"0\n",
    ] {
        assert_eq!(compare(bytes), Matched);
    }
    assert_eq!(
        compare(b"-1.0000000000000000002"),
        Mismatch(vec!["minimum"])
    );
    assert_eq!(
        compare(b"0.00000000000000000001"),
        Mismatch(vec!["maximum"])
    );
    assert!(Measurement::stdout_number(b"9007199254740991.9").is_some());
    let long = format!("0.{}1", "0".repeat(65533));
    assert_eq!(compare(long.as_bytes()), Mismatch(vec!["maximum"]));
    assert!(Measurement::stdout_number(format!("{long}0").as_bytes()).is_none());
}

#[test]
fn stdout_number_never_selects_a_numeric_substring() {
    for bytes in [
        b"".as_slice(),
        b"\n",
        b" \n",
        b"\r\n",
        b"00",
        b"-01",
        b"0.",
        b".1",
        b"+1",
        b"--1",
        b"1e0",
        b"NaN",
        b"-inf",
        b"9007199254740992",
        b" 42",
        b"42\t",
        b"42\r",
        b"42\n\n",
        b"42\r\n\r\n",
        b"42\n7",
        b"42\nlog",
        b"result=42",
        b"42\x00",
        b"42\xff",
        b"4_2",
        b"1,000",
        "４２".as_bytes(),
    ] {
        assert!(Measurement::stdout_number(bytes).is_none(), "{bytes:?}");
    }
}

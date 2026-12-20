use super::*;
use serde_json::json;

fn private(output: &str) {
    for value in ["canary", "8173", "4217", "9682", "3187", "594", "6193"] {
        assert!(
            !output.contains(value),
            "private assertion value appeared in output"
        );
    }
}

#[test]
fn verification_follows_task_and_input_across_modules_without_running_checks() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        include "checks.slingy"
        runtime app { using "runner" version "2" }
        input sample { from "sample.bin" expose as "INPUT" }
        input full { from private "canary-binding" expose as "INPUT" }
        task job { reading @sample or @full run @app }
        task other { run @app }
        check score { for @job with @sample
            expect metric "canary-metric" { maximum 9682.50 minimum -3187.5 } timeout 725ms }"#,
    );
    dir.write(
        "checks.slingy",
        r#"module 1
        check clip { for @job with @sample expect video "canary.mp4" {
            duration 6193ms within 4217ms resolution 8173 x 4217 codec "canary-codec"
        } timeout 2m }
        check live { for @job with @full expect http "https://canary.invalid/" {
            response within 3187ms status 594
        } timeout 19s }
        check count { for @other expect metric "canary-count" { minimum 4217 } timeout 1s }"#,
    );
    dir.write("sample.bin", "canary-input");
    let before = snapshot(&dir.0);
    for command in ["plan", "doctor"] {
        let sample = dir.json(&[command, "job", "--case", "sample", "--json"], 0);
        assert_eq!(sample["checks"], json!(["clip", "score"]));
        assert_eq!(
            sample["verification"],
            json!([
                {"check":"clip","kind":"video","assertions":["codec","resolution","duration"],
                    "timeout_ms":120000,"status":"unverified"},
                {"check":"score","kind":"metric","assertions":["minimum","maximum"],
                    "timeout_ms":725,"status":"unverified"}
            ])
        );
        let full = dir.json(&[command, "job", "--case", "full", "--json"], 0);
        assert_eq!(full["checks"], json!(["live"]));
        assert_eq!(
            full["verification"],
            json!([
                {"check":"live","kind":"http","assertions":["status","response"],
                    "timeout_ms":19000,"status":"unverified"}
            ])
        );
        let other = dir.json(&[command, "other", "--json"], 0);
        assert_eq!(other["checks"], json!(["count"]));
        assert_eq!(
            other["verification"],
            json!([
                {"check":"count","kind":"metric","assertions":["minimum"],
                    "timeout_ms":1000,"status":"unverified"}
            ])
        );
        for item in [sample, full, other] {
            private(&item.to_string());
        }
        for case in ["sample", "full"] {
            let result = dir.run(&[command, "job", "--case", case], 0);
            let text = String::from_utf8(result.stdout).unwrap();
            private(&text);
            private(&String::from_utf8(result.stderr).unwrap());
            if command == "plan" {
                let (_, verification) = text.split_once("Verification").unwrap();
                let expected: &[&str] = match case {
                    "sample" => &[
                        "@clip",
                        "codec",
                        "resolution",
                        "duration",
                        "2m",
                        "@score",
                        "minimum",
                        "maximum",
                        "725ms",
                    ],
                    _ => &["@live", "status", "response", "19s"],
                };
                for label in expected {
                    assert!(verification.contains(label), "missing {label}");
                }
            }
        }
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn reversed_metric_bounds_fail_without_disclosing_either_value() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "runner" version "2" }
        task job { run @app }
        check score { for @job expect metric "canary-score" {
            maximum -8173.1 minimum -4217.2
        } timeout 2s }"#,
    );
    let before = snapshot(&dir.0);
    for command in ["validate", "plan", "doctor"] {
        let data = dir.json(&[command, "--json"], 6);
        assert_eq!(data["outcome"], "invalid");
        assert!(data["verification"].is_null());
        private(&data.to_string());
        let output = dir.run(&[command], 6);
        private(&String::from_utf8(output.stdout).unwrap());
        private(&String::from_utf8(output.stderr).unwrap());
    }
    assert_eq!(snapshot(&dir.0), before);
}

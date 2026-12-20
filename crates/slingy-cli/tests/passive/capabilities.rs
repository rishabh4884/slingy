use super::*;
use serde_json::json;

#[test]
fn capability_checks_stay_passive_and_follow_the_selected_task_even_when_blocked() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        hardware gpu { requires "acceleration" }
        hardware memory { requires "large-memory" }
        tool encode { using "encoder" from "catalog" version "2" requires "video-encode" }
        tool preview { using "viewer" from "system" version "1" }
        input sample { from "missing.dat" expose as "INPUT" }
        task export { requires @memory prefers @gpu reading @sample run @encode }
        task view { requires @gpu run @preview }"#,
    );
    for name in ["encoder", "viewer", "nvidia-smi", "system_profiler"] {
        dir.write(name, "#!/bin/sh\necho started > unexpected-probe\n");
        fs::set_permissions(dir.0.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let before = snapshot(&dir.0);
    let plan = dir.json(&["plan", "export", "--json"], 0);
    let doctor = dir.json(&["doctor", "export", "--json"], 0);
    assert_eq!(plan["readiness"], "blocked");
    assert_eq!(doctor["capabilities"], plan["capabilities"]);
    let items = plan["capabilities"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let findings = doctor["diagnosis"]["findings"].as_array().unwrap();
    for (id, kind, label, priority, code) in [
        (
            "memory",
            "hardware",
            "large-memory",
            "required",
            "required_device_unverified",
        ),
        (
            "gpu",
            "hardware",
            "acceleration",
            "preferred",
            "preferred_device_unverified",
        ),
        (
            "encode",
            "tool",
            "video-encode",
            "required",
            "tool_capability_unverified",
        ),
    ] {
        let item = items.iter().find(|item| item["component"] == id).unwrap();
        assert_eq!(item["kind"], kind);
        assert_eq!(item["capability"], label);
        assert_eq!(item["requirement"], priority);
        assert_eq!(item["status"], "unverified");
        assert!(
            findings
                .iter()
                .any(|f| f["code"] == code && f["component"] == id)
        );
    }
    let text = String::from_utf8(dir.run(&["plan", "export"], 0).stdout).unwrap();
    assert!(text.contains("Capabilities   ·   unverified"));
    assert!(text.contains("video-encode") && text.contains("acceleration"));

    let view = dir.json(&["doctor", "view", "--json"], 0);
    assert_eq!(view["readiness"], "review_required");
    assert_eq!(view["capabilities"].as_array().unwrap().len(), 1);
    assert_eq!(view["capabilities"][0]["component"], "gpu");
    assert_eq!(view["capabilities"][0]["requirement"], "required");
    assert!(!view.to_string().contains("video-encode"));
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn required_wins_only_for_the_same_device_and_preserves_both_declared_edges() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        hardware main { requires "compute" }
        hardware spare { requires "compute" }
        runtime app { using "runner" version "1" }
        task job { prefers @main, @spare requires @main run @app }"#,
    );
    let result = dir.json(&["plan", "--json"], 0);
    assert_eq!(result["readiness"], "review_required");
    let report = &result["report"];
    let gaps = report["diagnostics"].as_array().unwrap();
    assert_eq!(
        gaps.iter()
            .filter(|g| g["code"] == "device_priority_overlap")
            .count(),
        1
    );
    let task = report["declarations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "job")
        .unwrap();
    let items = result["capabilities"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for (id, relation, requirement, access) in [
        ("main", "requires", "required", "required_device"),
        ("spare", "prefers", "preferred", "preferred_device"),
    ] {
        assert!(
            task["references"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["name"] == "main" && r["relation"] == relation)
        );
        assert!(
            items
                .iter()
                .any(|c| c["component"] == id && c["requirement"] == requirement)
        );
        for (group, kind, field) in [
            ("review", relation, "components"),
            ("access", access, "owners"),
        ] {
            let rows = result[group].as_array().unwrap();
            let row = rows.iter().find(|row| row["kind"] == kind).unwrap();
            assert_eq!(row[field], json!([id]));
        }
    }
}

#[test]
fn withheld_capabilities_remain_distinct_without_exposing_raw_values() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        hardware fast { requires "private/canary-one" }
        hardware other { requires "private/canary-two" }
        tool job { using "process" version "1" from "system" requires "private/canary-three" }
        task build { prefers @other requires @fast run @job }"#,
    );
    for command in ["plan", "doctor"] {
        let result = dir.json(&[command, "--json"], 0);
        let items = result["capabilities"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        for id in ["fast", "other", "job"] {
            assert!(
                items
                    .iter()
                    .any(|c| c["component"] == id && c["capability"] == "[withheld]")
            );
        }
        assert!(!result.to_string().contains("device_priority_overlap"));
        assert!(!result.to_string().contains("canary"));
        let text = dir.run(&[command], 0);
        for output in [text.stdout, text.stderr] {
            assert!(!String::from_utf8(output).unwrap().contains("canary"));
        }
    }
}

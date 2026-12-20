use super::*;
use serde_json::json;

fn provider<'a>(plan: &'a Value, id: &str) -> &'a Value {
    plan["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["component"] == id)
        .unwrap_or_else(|| panic!("Missing provider for @{id}"))
}

#[test]
fn tool_sources_are_classified_without_disclosing_locations_or_other_tasks() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "cpython" version "3" }
        tool render { using "encoder" from "catalog" version "1" }
        tool view { using "viewer" from "system" version "2" }
        tool convert { using "converter" from "uv-tool" version "3" runtime @py }
        tool local { using "reader" from "canary-source" version "1" }
        tool remote { using "writer" from "https://canary.invalid/file" version "1" }
        service db { using "postgres" version "16" storage private port auto ready within 1m }
        task job { using @view, @convert, @local, @remote connecting @db run @render }
        tool unused { using "canary-tool" from "system" version "1" }
        task other { run @unused }"#,
    );
    let before = snapshot(&dir.0);
    let plan = dir.json(&["plan", "job", "--json"], 0);
    assert_eq!(plan["providers"].as_array().unwrap().len(), 7);
    for (id, role, name) in [("py", "runtime", "cpython"), ("db", "service", "postgres")] {
        assert_eq!(provider(&plan, id)["role"], role);
        assert_eq!(provider(&plan, id)["name"], name);
    }
    for (id, source) in [
        ("render", "catalog"),
        ("view", "system"),
        ("convert", "uv-tool"),
        ("local", "withheld"),
        ("remote", "withheld"),
    ] {
        assert_eq!(provider(&plan, id)["role"], "tool");
        assert_eq!(provider(&plan, id)["source"], source);
    }
    assert_eq!(provider(&plan, "render")["name"], "encoder");
    assert_eq!(provider(&plan, "convert")["runtime"], "py");
    let doctor = dir.json(&["doctor", "job", "--json"], 0);
    assert_eq!(doctor["providers"], plan["providers"]);
    let unclassified = doctor["diagnosis"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["code"] == "unclassified_tool_source")
        .map(|finding| finding["component"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(unclassified, ["local", "remote"]);
    for (command, data) in [("plan", plan), ("doctor", doctor)] {
        assert!(!data.to_string().contains("canary"));
        let text = dir.run(&[command, "job"], 0);
        for output in [text.stdout, text.stderr] {
            assert!(!String::from_utf8(output).unwrap().contains("canary"));
        }
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn manager_review_follows_the_selected_runtime_and_keeps_native_lock_ownership() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        runtime aux { using "python" version "3" }
        packages root { using "uv" into @py from "pyproject.toml" locked by "shared/uv.lock" }
        packages member { using "uv" into @py from "sub/pyproject.toml" }
        packages plain { using "pip" into @py from "pyproject.toml" locked by "shared/uv.lock" }
        packages separate { using "pip" into @aux from "pyproject.toml" }
        task split { using @root, @member, @separate run @py "job.py" }
        task mixed { using @root, @separate, @plain, @member run @py "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write("pyproject.toml", "tool.uv.workspace.members=['sub']");
    dir.write("sub/pyproject.toml", "project.dependencies=['pkg']");
    dir.write("shared/uv.lock", "package=[{name='pkg',version='1'}]");
    let before = snapshot(&dir.0);
    for task in ["split", "mixed"] {
        let plan = dir.json(&["plan", task, "--json"], 0);
        let doctor = dir.json(&["doctor", task, "--json"], 0);
        assert_eq!(plan["readiness"], "review_required");
        assert_eq!(doctor["providers"], plan["providers"]);
        assert_eq!(doctor["manager_reviews"], plan["manager_reviews"]);
        for id in ["root", "member"] {
            let item = provider(&plan, id);
            assert_eq!(item["role"], "packages");
            assert_eq!(item["name"], "uv");
            assert_eq!(item["runtime"], "py");
            assert_eq!(item["evidence"], "lock_read");
            assert_eq!(item["lock"], "shared/uv.lock");
        }
        let check_pip = |id: &str, runtime: &str| {
            let item = provider(&plan, id);
            assert_eq!(item["name"], "pip");
            assert_eq!(item["runtime"], runtime);
            assert_eq!(item["evidence"], "manifest_read");
            assert!(item.get("lock").is_none());
        };
        check_pip("separate", "aux");
        let findings = doctor["diagnosis"]["findings"].as_array().unwrap();
        let mixed = findings
            .iter()
            .find(|issue| issue["code"] == "mixed_managers");
        if task == "mixed" {
            let text = String::from_utf8(dir.run(&["plan", task], 0).stdout).unwrap();
            assert!(text.contains("read sub/pyproject.toml and shared/uv.lock"));
            assert!(text.contains("Review @py   Different managers for @member, @plain, @root"));
            check_pip("plain", "py");
            assert_eq!(
                plan["manager_reviews"],
                json!([{"runtime":"py","packages":["member","plain","root"]}])
            );
            assert_eq!(mixed.unwrap()["component"], "py");
        } else {
            assert!(plan.get("manager_reviews").is_none());
            assert!(mixed.is_none());
        }
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn withheld_manager_labels_do_not_decide_whether_ownership_differs() {
    let dir = Directory::new();
    dir.write("pyproject.toml", "project.dependencies=[]");
    dir.write("job.py", "pass");
    for manager in ["private/canary", "other/canary"] {
        dir.write(
            ".slingy",
            &format!(
                r#"slingy 1 project "test"
            runtime py {{ using "python" version "3" }}
            packages a {{ using "private/canary" into @py from "pyproject.toml" }}
            packages b {{ using "{manager}" into @py from "pyproject.toml" }}
            task job {{ using @a, @b run @py "job.py" }}"#
            ),
        );
        let result = dir.json(&["doctor", "--json"], 0);
        assert_eq!(
            result.get("manager_reviews").is_some(),
            manager == "other/canary"
        );
        assert!(!result.to_string().contains("canary"));
    }
}

#[test]
fn provider_evidence_only_advances_when_the_file_is_read() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime rust { using "rust" version "1" }
        packages deps { using "cargo" into @rust from "Cargo.toml" }
        task build { using @deps run @rust }"#,
    );
    let review = || dir.json(&["plan", "--json"], 0);
    let missing = review();
    assert_eq!(missing["readiness"], "blocked");
    assert_eq!(provider(&missing, "deps")["evidence"], "declared");
    dir.write("Cargo.toml", "package.name='app'");
    let manifest = review();
    assert_eq!(provider(&manifest, "deps")["evidence"], "manifest_read");
    assert!(provider(&manifest, "deps").get("lock").is_none());
    dir.write("Cargo.lock", "package=[]");
    let locked = review();
    assert_eq!(provider(&locked, "deps")["evidence"], "lock_read");
    assert_eq!(provider(&locked, "deps")["lock"], "Cargo.lock");
}

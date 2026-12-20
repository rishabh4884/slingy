use super::*;

#[test]
fn shared_lock_links_follow_each_tasks_manifest_and_keep_sources_private() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        packages a { using "uv" into @py from "a/pyproject.toml" locked by "uv.lock" }
        packages b { using "uv" into @py from "b/pyproject.toml" locked by "uv.lock" }
        task one { using @a run @py "main.py" }
        task two { using @b run @py "main.py" }"#,
    );
    dir.write("main.py", "pass");
    dir.write("pyproject.toml", "[tool.uv.workspace]\nmembers=['a','b']");
    dir.write("a/pyproject.toml", "project.dependencies=['alpha']");
    dir.write("b/pyproject.toml", "project.dependencies=['beta']");
    dir.write(
        "uv.lock",
        r#"
        [[package]]
        name = "alpha"
        version = "1"
        dependencies = [
            {name="bridge", version="2", marker="sys_platform == 'canary'", extra=["canary"], source={registry="https://canary.invalid"}},
            {name="modern"},
        ]
        [package.optional-dependencies]
        extra = [{name="canary"}]
        [package.dev-dependencies]
        test = [{name="canary"}]

        [[package]]
        name = "beta"
        version = "1"
        dependencies = [{name="bridge", version="1"}]

        [[package]]
        name = "bridge"
        version = "1"
        dependencies = [{name="legacy"}]
        wheels = [{size=11}]

        [[package]]
        name = "bridge"
        version = "2"
        dependencies = [{name="modern"}]
        wheels = [{size=22}]

        [[package]]
        name = "legacy"
        version = "3"
        sdist = {size=33}

        [[package]]
        name = "modern"
        version = "4"
        sdist = {size=44}

        [[package]]
        name = "canary"
        version = "5"
        wheels = [{size=55}]
    "#,
    );
    let before = snapshot(&dir.0);
    let all = dir.json(&["inspect", "--json"], 0);
    assert!(!all.to_string().contains("canary"));
    let manifests = all["report"]["manifests"].as_array().unwrap();
    for (task, path, rows, other) in [
        ("one", "a/pyproject.toml", [4, 6], "legacy"),
        ("two", "b/pyproject.toml", [3, 5], "modern"),
    ] {
        let plan = dir.json(&["plan", task, "--json"], 0);
        assert!(!plan.to_string().contains("canary"));
        assert!(!plan.to_string().contains(other));
        let selected = plan["report"]["manifests"].as_array().unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0]["path"], path);
        let meta = &selected[0]["metadata"];
        let inspected = manifests.iter().find(|m| m["path"] == path).unwrap();
        assert_eq!(meta, &inspected["metadata"]);
        let links = meta["lock_links"].as_array().unwrap();
        let first = task == "one";
        assert_eq!(links.len(), if first { 3 } else { 2 });
        assert!(links.iter().all(|link| link["status"] == "candidate"));
        let bridge = links.iter().find(|link| link["name"] == "bridge").unwrap();
        assert_eq!(bridge["from"]["row"], if first { 1 } else { 2 });
        assert_eq!(bridge["version"], if first { "2" } else { "1" });
        assert_eq!(bridge["row"], rows[0]);
        for field in ["marker", "extra", "source"] {
            assert_eq!(bridge[field], first);
        }
        assert!(
            links
                .iter()
                .any(|link| link["from"]["row"] == rows[0] && link["row"] == rows[1])
        );
        // Both paths from alpha lead to the same archive. Count it once.
        let mut releases: Vec<_> = meta["releases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|release| release["row"].as_u64().unwrap())
            .collect();
        releases.sort_unstable();
        assert_eq!(releases, rows);

        let output = dir.run(&["plan", task], 0);
        for stream in [output.stdout, output.stderr] {
            let text = String::from_utf8(stream).unwrap();
            assert!(!text.contains("canary") && !text.contains(other));
        }
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn origin_review_follows_the_selected_lock_without_exposing_or_opening_locations() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3.12" }
        packages a { using "uv" into @py from "a/pyproject.toml" locked by "uv.lock" }
        packages b { using "uv" into @py from "b/pyproject.toml" locked by "uv.lock" }
        task first { using @a run @py "job.py" }
        task second { using @b run @py "job.py" }
        task both { using @a, @b run @py "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write("a/pyproject.toml", "project.dependencies=['parent']");
    dir.write("b/pyproject.toml", "project.dependencies=['other','setup']");
    dir.write(
        "uv.lock",
        r#"
        [[package]]
        name="parent"
        version="1"
        source={registry="https://canary.invalid"}
        dependencies=[{name="child"},{name="archive"}]
        [[package]]
        name="child"
        source={editable="../canary"}
        [[package]]
        name="archive"
        version="2"
        source={url="https://admin:canary@invalid.example/data"}
        [[package]]
        name="other"
        version="1"
        source={git="ssh://admin@canary.invalid/lib"}
        [[package]]
        name="setup"
        version="3"
        source={custom="canary"}
        [[package]]
        name="unrelated"
        source={directory="/canary"}
    "#,
    );
    let before = snapshot(&dir.0);
    let first = dir.json(&["plan", "first", "--json"], 0);
    let sources = first["report"]["manifests"][0]["metadata"]["lock_sources"]
        .as_array()
        .unwrap();
    assert_eq!(sources.len(), 3);
    assert_eq!(sources[0]["kind"], "remote_index");
    assert_eq!(sources[1]["kind"], "editable");
    assert_eq!(sources[1]["name"], "child");
    assert!(sources[1]["version"].is_null());
    assert_eq!(sources[2]["kind"], "remote_archive");
    let second = dir.json(&["plan", "second", "--json"], 0);
    let both = dir.json(&["plan", "both", "--json"], 0);
    assert!(!first.to_string().contains("git_package"));
    assert!(!second.to_string().contains("local_package"));
    let accesses = both["access"].as_array().unwrap();
    for (kind, owner, basis) in [
        ("local_package", "a", "possible"),
        ("remote_package", "a", "possible"),
        ("git_package", "b", "possible"),
        ("unknown_source", "b", "unknown"),
    ] {
        let item = accesses.iter().find(|a| a["kind"] == kind).unwrap();
        assert_eq!(item["owners"], serde_json::json!([owner]));
        assert_eq!(item["stage"], "prepare");
        assert_eq!(item["basis"], basis);
    }
    let output = dir.run(&["plan", "both"], 0);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("child #2   editable package"));
    for value in [
        text,
        String::from_utf8(output.stderr).unwrap(),
        first.to_string(),
        second.to_string(),
        both.to_string(),
    ] {
        for hidden in ["unrelated", "canary", "admin", "invalid.example"] {
            assert!(!value.contains(hidden));
        }
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn local_declarations_follow_the_selected_package_set_even_without_a_lock() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "demo"
        runtime rust { using "rust" version "1.82" }
        runtime py { using "python" version "3.12" }
        packages crates { using "cargo" into @rust from "Cargo.toml" }
        packages python { using "uv" into @py from "pyproject.toml" }
        packages separate { using "uv" into @py from "other/pyproject.toml" }
        task first { using @crates run @rust "main.rs" }
        task second { using @python run @py "job.py" }
        task third { using @separate run @py "job.py" }"#,
    );
    dir.write("main.rs", "fn main() {}");
    dir.write("job.py", "pass");
    dir.write(
        "Cargo.toml",
        "[package]\nname='writer'\n[dependencies]\nhelper={path='../canary'}",
    );
    dir.write(
        "pyproject.toml",
        "project.dependencies=['widget']\ntool.uv.sources.widget={path='canary'}",
    );
    dir.write(
        "other/pyproject.toml",
        "project.dependencies=['widget @ https://canary.invalid/p.whl']",
    );
    let before = snapshot(&dir.0);
    for (task, owner) in [
        ("first", Some("crates")),
        ("second", Some("python")),
        ("third", None),
    ] {
        let result = dir.json(&["doctor", task, "--json"], 0);
        assert!(!result.to_string().contains("canary"));
        let local: Vec<_> = result["access"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["kind"] == "local_package")
            .collect();
        let findings: Vec<_> = result["diagnosis"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["code"] == "local_package")
            .collect();
        if let Some(owner) = owner {
            assert_eq!(local.len(), 1);
            assert_eq!(local[0]["basis"], "possible");
            assert_eq!(local[0]["owners"], serde_json::json!([owner]));
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0]["component"], owner);
        } else {
            assert!(local.is_empty() && findings.is_empty());
        }
    }
    assert_eq!(snapshot(&dir.0), before);
}

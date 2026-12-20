use super::*;
use serde_json::json;

#[test]
fn one_lock_can_offer_different_wheels_for_each_runtime_and_target() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        target desk { os "macos" arch "arm64" }
        target server { os "linux" arch "x86_64" }
        runtime app { using "cpython" version "3.12" }
        runtime aux { using "cpython" version "3.11" }
        packages a { using "uv" into @app from "pyproject.toml" }
        packages b { using "uv" into @aux from "pyproject.toml" }
        task both { using @a, @b run @app "job.py" }
        task single { using @a run @app "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write("pyproject.toml", "project.dependencies=['codec']");
    let digest = "0123456789abcdef".repeat(4);
    dir.write(
        "uv.lock",
        &format!(
            r#"
        [[package]]
        name = "codec"
        version = "1.0"
        wheels = [
            {{filename="codec-1.0-cp312-cp312-macosx_11_0_arm64.whl", size=12, hash="sha256:{digest}"}},
            {{filename="codec-1.0-cp311-cp311-macosx_11_0_arm64.whl", size=11}},
            {{url="https://canary.invalid/codec-1.0-cp37-abi3-manylinux_2_17_x86_64.whl?key=canary", size=37}},
            {{filename="codec-1.0-cp312-abi3-manylinux_2_17_x86_64.whl", size=42, hash="sha256:{digest}"}},
            {{filename="codec-1.0-py3-none-any.whl"}},
            {{filename="canary-1.0-py3-none-any.whl", size=71, hash="sha256:{digest}"}},
            {{filename="codec-2.0-py3-none-any.whl", size=72}},
            {{size=73}},
            {{filename="canary.whl"}},
            {{filename="codec-1.0-cp37-abi3-manylinux_2_17_aarch64.whl", size=74}},
        ]"#
        ),
    );
    let before = snapshot(&dir.0);
    let portable = json!({"wheel":5, "bytes":null, "sha256":false});
    let linux = json!({"wheel":3, "bytes":37, "sha256":false});
    for (target, app, aux) in [
        (
            "desk",
            json!([{"wheel":1,"bytes":12,"sha256":true}, portable]),
            json!([{"wheel":2,"bytes":11,"sha256":false}, portable]),
        ),
        (
            "server",
            json!([linux, {"wheel":4,"bytes":42,"sha256":true}, portable]),
            json!([linux, portable]),
        ),
    ] {
        let args = ["plan", "both", "--target", target, "--json"];
        let plan = dir.json(&args, 0);
        assert_eq!(plan["readiness"], "review_required");
        let reviews = plan["wheel_reviews"].as_array().unwrap();
        assert_eq!(reviews.len(), 2);
        for (packages, runtime, expected) in [("a", "app", app), ("b", "aux", aux)] {
            let review = reviews.iter().find(|r| r["packages"] == packages).unwrap();
            assert_eq!(review["runtime"], runtime);
            assert_eq!(review["name"], "codec");
            assert_eq!(review["version"], "1.0");
            assert_eq!(review["row"], 1);
            assert_eq!(review["total"], 10);
            assert_eq!(review["platform_mismatch"], 3);
            assert_eq!(
                review["python_mismatch"],
                3 - expected.as_array().unwrap().len()
            );
            assert_eq!(review["unresolved"], 4);
            assert_eq!(review["candidates"], expected);
        }
        let text = dir.run(&args[..4], 0);
        for output in [
            plan.to_string(),
            String::from_utf8(text.stdout).unwrap(),
            String::from_utf8(text.stderr).unwrap(),
        ] {
            for hidden in ["canary", "codec-1.0-", "codec-2.0-", &digest] {
                assert!(!output.contains(hidden));
            }
        }
    }
    let single = dir.json(&["plan", "single", "--target", "desk", "--json"], 0);
    assert_eq!(single["wheel_reviews"].as_array().unwrap().len(), 1);
    assert_eq!(single["wheel_reviews"][0]["packages"], "a");
    assert_eq!(before, snapshot(&dir.0));
}

#[test]
fn a_source_archive_alone_cannot_establish_a_wheel_candidate() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        target desk { os "macos" arch "arm64" }
        runtime app { using "cpython" version "3.12" }
        packages a { using "uv" into @app from "pyproject.toml" }
        task job { using @a run @app "job.py" }
        task other { run @app "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write("pyproject.toml", "project.dependencies=['codec']");
    dir.write(
        "uv.lock",
        "package=[{name='codec',version='1',sdist={size=10}}]",
    );
    let before = snapshot(&dir.0);
    let plan = dir.json(&["plan", "job", "--json"], 0);
    assert_eq!(plan["readiness"], "review_required");
    let review = &plan["wheel_reviews"][0];
    for field in [
        "total",
        "platform_mismatch",
        "python_mismatch",
        "unresolved",
    ] {
        assert_eq!(review[field], 0);
    }
    assert_eq!(review["candidates"], json!([]));
    let other = dir.json(&["plan", "other", "--json"], 0);
    assert!(other.get("wheel_reviews").is_none());
    assert_eq!(before, snapshot(&dir.0));
}

#[test]
fn review_checks_transitive_linux_libc_and_preserves_array_positions() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        target alpine { os "linux" arch "arm64" abi "musl" }
        target gnu { os "linux" arch "aarch64" abi "gnu" }
        runtime py { using "python" version ">=3.10" }
        packages libs { using "uv" into @py from "pyproject.toml" }
        task job { using @libs run @py "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write(".python-version", "3.14");
    dir.write(
        "pyproject.toml",
        "project.dependencies=['frontend']\nproject.requires-python='<3.12'",
    );
    dir.write(
        "uv.lock",
        r#"
        [[package]]
        name = "frontend"
        version = "2"
        dependencies = [{name="helper"}]
        [[package]]
        name = "helper"
        version = "1"
        wheels = [
           false,
           {path="helper-1-cp311-cp311-manylinux_2_17_aarch64.whl", size=12},
           {filename="helper-1-cp310-cp310-musllinux_1_2_aarch64.whl", size=3},
           {filename="helper-1-cp314-cp314-linux_aarch64.whl"},
           {filename="helper-1-py3-none-any.whl",url="https://private.invalid/unknown"},
           {filename="helper-1-py2.py3-none-any.whl"}
        ]"#,
    );
    for (target, id, bytes) in [("alpine", 3, 3), ("gnu", 2, 12)] {
        let plan = dir.json(&["plan", "--target", target, "--json"], 0);
        let review = &plan["wheel_reviews"][0];
        assert_eq!(review["row"], 2);
        assert_eq!(review["total"], 5);
        assert_eq!(review["platform_mismatch"], 1);
        assert_eq!(review["python_mismatch"], 1);
        assert_eq!(review["unresolved"], 2);
        assert_eq!(
            review["candidates"],
            json!([{"wheel":id,"bytes":bytes,"sha256":false}])
        );
        let text = String::from_utf8(dir.run(&["plan", "--target", target], 0).stdout).unwrap();
        assert!(text.contains(&format!(
            "Wheel #{id}   {bytes} bytes   no valid SHA-256 listed"
        )));
        assert!(!text.contains("private.invalid"));
    }
}

#[test]
fn a_missing_target_and_unsupported_version_remain_visible_as_uncertainty() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3.12" }
        packages libs { using "uv" into @py from "pyproject.toml" }
        task job { using @libs run @py "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write("pyproject.toml", "project.dependencies=['pkg']");
    dir.write(
        "uv.lock",
        r#"
        [[package]]
        name="pkg"
        version="1"
        wheels=[
            {filename="pkg-1-cp312-cp312-linux_aarch64.whl"},
            {filename="pkg-1-py3-none-any.whl"},
            {filename="pkg-1-cp311-cp311-linux_x86_64.whl"}
        ]"#,
    );
    let original = dir.json(&["plan", "--json"], 0);
    let review = &original["wheel_reviews"][0];
    assert_eq!(review["unresolved"], 1);
    assert_eq!(review["python_mismatch"], 1);
    assert_eq!(review["candidates"][0]["wheel"], 2);
    dir.write(
        "pyproject.toml",
        "project.dependencies=['pkg']\nproject.requires-python='!=3.12.3'",
    );
    let uncertain = dir.json(&["plan", "--json"], 0);
    let review = &uncertain["wheel_reviews"][0];
    assert_eq!(review["unresolved"], 2);
    assert_eq!(review["python_mismatch"], 1);
    assert_eq!(review["candidates"], json!([]));
}

#[test]
fn only_uv_constrains_a_runtime_to_the_selected_locks_python_range() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3.12" }
        packages shared { using "uv" into @py from "sub/pyproject.toml" locked by "uv.lock" }
        packages local { using "uv" into @py from "sub/pyproject.toml" }
        packages other { using "pip" into @py from "sub/pyproject.toml" }
        task strict { using @shared run @py "job.py" }
        task nearby { using @local run @py "job.py" }
        task independent { using @other run @py "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write(
        "sub/pyproject.toml",
        "project.requires-python='>=3.10'\nproject.dependencies=['pkg']",
    );
    dir.write("sub/uv.lock", "requires-python='>=3.14'\npackage=[]");
    dir.write("uv.lock", "requires-python='==3.12.*'\npackage=[]");
    let before = snapshot(&dir.0);
    let strict = dir.json(&["plan", "strict", "--json"], 0);
    assert_eq!(strict["readiness"], "review_required");
    assert_eq!(
        strict["python_runtimes"][0]["constraints"][2],
        json!({
            "component":"shared","file":"uv.lock","requirement":"==3.12.*"
        })
    );
    let nearby = dir.json(&["plan", "nearby", "--json"], 0);
    assert_eq!(nearby["readiness"], "blocked");
    assert_eq!(nearby["blockers"][0]["code"], "runtime_conflict");
    assert_eq!(
        nearby["python_runtimes"][0]["constraints"][2]["file"],
        "sub/uv.lock"
    );
    let independent = dir.json(&["plan", "independent", "--json"], 0);
    assert_eq!(independent["readiness"], "review_required");
    assert_eq!(
        independent["python_runtimes"][0]["constraints"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(before, snapshot(&dir.0));
    dir.write("uv.lock", "requires-python='!=3.12.3'\npackage=[]");
    let unknown = dir.json(&["plan", "strict", "--json"], 0);
    assert_eq!(unknown["python_runtimes"][0]["result"], "unresolved");
    dir.write("uv.lock", "requires-python='3.12/@canary'\npackage=[]");
    let invalid = dir.json(&["plan", "strict", "--json"], 6);
    assert!(!invalid.to_string().contains("canary"));
    assert_eq!(invalid["report"]["diagnostics"][0]["code"], "lock_syntax");
}

#[test]
fn unrelated_locks_cannot_supply_versions_or_break_task_planning() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        packages deps { using "pip" into @py from "pyproject.toml" }
        packages pinned { using "pip" into @py from "pyproject.toml" locked by "uv.lock" }
        packages app { using "uv" into @py from "pyproject.toml" }
        task plain { using @deps run @py "job.py" }
        task explicit { using @pinned run @py "job.py" }
        task shared { using @deps, @app run @py "job.py" }"#,
    );
    dir.write("job.py", "import pkg\nimport helper");
    dir.write("pyproject.toml", "project.dependencies=['pkg']");
    dir.write(
        "uv.lock",
        "package=[{name='pkg',version='1'},{name='helper',version='2'}]",
    );
    let before = snapshot(&dir.0);
    for command in ["plan", "doctor"] {
        let plain = dir.json(&[command, "plain", "--json"], 0);
        let manifest = &plain["report"]["manifests"][0];
        assert!(manifest["lock"].is_null());
        assert_eq!(manifest["metadata"]["dependencies"][0]["locked"], json!([]));
        let imports = &plain["report"]["python"][0]["packages"];
        assert_eq!(imports["pkg"]["kind"], "declared_name");
        assert_eq!(imports["pkg"]["locked"], json!([]));
        assert_eq!(imports["helper"]["kind"], "no_name_match");
    }
    for args in [
        &["inspect", "--json"][..],
        &["plan", "shared", "--json"],
        &["plan", "explicit", "--json"],
    ] {
        let report = dir.json(args, 0);
        assert_eq!(report["report"]["manifests"][0]["lock"], "uv.lock");
    }
    assert_eq!(before, snapshot(&dir.0));
    dir.write("uv.lock", "invalid");
    for command in ["plan", "doctor"] {
        dir.json(&[command, "plain", "--json"], 0);
        for task in ["explicit", "shared"] {
            let invalid = dir.json(&[command, task, "--json"], 6);
            assert_eq!(invalid["report"]["diagnostics"][0]["code"], "lock_syntax");
        }
    }
}

#[test]
fn only_workspace_members_using_the_native_manager_inherit_its_lock() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        packages workspace { using "uv" into @py from "pyproject.toml" }
        packages root { using "pip" into @py from "pyproject.toml" }
        packages plain { using "pip" into @py from "plain/pyproject.toml" }
        packages member { using "uv" into @py from "member/pyproject.toml" }
        task job { using @workspace, @plain, @member run @py "job.py" }
        task other { using @root, @member run @py "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write(
        "pyproject.toml",
        "tool.uv.workspace.members=['plain','member']",
    );
    dir.write("uv.lock", "package=[{name='pkg',version='1'}]");
    for name in ["plain", "member"] {
        dir.write(
            &format!("{name}/pyproject.toml"),
            "project.dependencies=['pkg']",
        );
        dir.write(&format!("{name}/uv.lock"), "invalid");
    }
    let plan = dir.json(&["plan", "job", "--json"], 0);
    let manifests = plan["report"]["manifests"].as_array().unwrap();
    for (name, lock, versions) in [
        ("plain", Value::Null, json!([])),
        ("member", json!("uv.lock"), json!(["1"])),
    ] {
        let path = format!("{name}/pyproject.toml");
        let item = manifests.iter().find(|m| m["path"] == path).unwrap();
        assert_eq!(item["lock"], lock);
        assert_eq!(item["metadata"]["dependencies"][0]["locked"], versions);
    }
    let other = dir.json(&["plan", "other", "--json"], 0);
    let manifests = &other["report"]["manifests"];
    assert!(manifests[0]["lock"].is_null());
    assert_eq!(manifests[1]["lock"], "uv.lock");
}

#[test]
fn shared_manifest_does_not_lend_import_versions_to_another_interpreter() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "python" version "3" }
        runtime helper { using "python" version "3" }
        packages plain { using "pip" into @app from "pyproject.toml" }
        packages pinned { using "uv" into @helper from "pyproject.toml" }
        task main { using @plain, @pinned run @app "job.py" }
        task utility { using @plain, @pinned run @helper "job.py" }"#,
    );
    dir.write("job.py", "import pkg\nimport extra");
    dir.write("pyproject.toml", "project.dependencies=['pkg']");
    dir.write(
        "uv.lock",
        "package=[{name='pkg',version='3'},{name='extra',version='2'}]",
    );
    for command in ["plan", "doctor"] {
        let main = dir.json(&[command, "main", "--json"], 0);
        assert_eq!(main["report"]["manifests"][0]["lock"], "uv.lock");
        let packages = &main["report"]["python"][0]["packages"];
        assert_eq!(packages["pkg"]["kind"], "declared_name");
        assert_eq!(packages["pkg"]["locked"], json!([]));
        assert_eq!(packages["extra"]["kind"], "no_name_match");
        let utility = dir.json(&[command, "utility", "--json"], 0);
        let packages = &utility["report"]["python"][0]["packages"];
        assert_eq!(packages["pkg"]["locked"], json!(["3"]));
        assert_eq!(packages["extra"]["kind"], "lock_only");
    }
}

#[test]
fn a_cargo_manifest_alone_cannot_select_cargo_as_the_manager() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime rust { using "rust" version "1" }
        packages custom { using "custom" into @rust from "Cargo.toml" }
        packages native { using "cargo" into @rust from "Cargo.toml" }
        task plain { using @custom run @rust }
        task pinned { using @native run @rust }"#,
    );
    dir.write("Cargo.toml", "package.name='app'");
    dir.write("Cargo.lock", "invalid");
    dir.json(&["plan", "plain", "--json"], 0);
    let invalid = dir.json(&["plan", "pinned", "--json"], 6);
    assert_eq!(invalid["report"]["diagnostics"][0]["code"], "lock_syntax");
}

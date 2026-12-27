//! Black-box checks of the installed command surface. No external tools,
//! credentials, or persistent project fixtures are required.
#[path = "passive/adoption.rs"]
mod adoption;
#[path = "passive/capabilities.rs"]
mod capabilities;
#[path = "passive/doctor.rs"]
mod doctor;
#[path = "passive/draft.rs"]
mod draft;
#[path = "passive/history.rs"]
mod history;
#[path = "passive/links.rs"]
mod links;
#[path = "passive/providers.rs"]
mod providers;
#[path = "passive/show.rs"]
mod show;
#[path = "passive/storage.rs"]
mod storage;
#[path = "passive/verification.rs"]
mod verification;
#[path = "passive/wheel_reasons.rs"]
mod wheel_reasons;
#[path = "passive/wheels.rs"]
mod wheels;
#[path = "passive/workflow.rs"]
mod workflow;
#[path = "passive/workspaces.rs"]
mod workspaces;

use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "slingy-cli-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn write(&self, path: &str, text: &str) {
        let file = self.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn run(&self, args: &[&str], code: i32) -> Output {
        let result = Command::new(env!("CARGO_BIN_EXE_slingy"))
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", &self.0)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(code), "{result:?}");
        result
    }

    fn json(&self, args: &[&str], code: i32) -> Value {
        let out = self.run(args, code);
        assert!(out.stderr.is_empty());
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(data["schema"], 1);
        assert_eq!(data["changed"], false);
        assert_eq!(data["verified"], false);
        data
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn snapshot(path: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(path).unwrap() {
        let file = entry.unwrap().path();
        if file.is_dir() {
            entries.extend(snapshot(&file));
            entries.insert(file, vec![]);
        } else {
            entries.insert(file.clone(), fs::read(file).unwrap());
        }
    }
    entries
}

#[test]
fn does_not_run_hooks_providers_or_declared_commands() {
    let dir = Directory::new();
    for path in [
        "git",
        "python",
        "uv",
        "cargo",
        ".git/hooks/post-checkout",
        "runner",
    ] {
        dir.write(path, "#!/bin/sh\necho started > unexpected-execution\n");
        fs::set_permissions(dir.0.join(path), fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir.write(".git/config", "[core]\nfsmonitor = ./runner\n");
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "runner" version "1" }
        task build { run @app "private-argument" }"#,
    );
    dir.write("pyproject.toml","[project]\nname='test'\ndependencies=['abc >=1', 'x @ https://invalid.example/hidden-value']\n");
    dir.write("uv.lock", "[[package]]\nname='abc'\nversion='1.2'\n");
    dir.write(".env", "SECRET=hidden-value");
    let before = snapshot(&dir.0);
    let report = dir.json(
        &[
            "inspect",
            "--json",
            "--offline",
            "--preview",
            "--non-interactive",
        ],
        0,
    );
    assert_eq!(report["report"]["git_marker"], "directory");
    let deps = &report["report"]["manifests"][0]["metadata"]["dependencies"];
    assert_eq!(deps[0]["requirement"], ">=1");
    assert_eq!(deps[0]["locked"][0], "1.2");
    assert_eq!(deps[1]["name"], "x");
    assert!(!report.to_string().contains("hidden-value"));
    assert!(!report.to_string().contains("private-argument"));
    dir.run(&["validate"], 0);
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn unknown_command_bad_directory_and_missing_definition_are_distinct() {
    let dir = Directory::new();
    dir.json(&["inspect", "--json"], 0);
    dir.json(&["--json", "inspect", "missing"], 3);
    dir.json(&["validate", "--json"], 6);
    dir.json(&["inspect", "--bad", "--json"], 2);
    dir.json(&["run", "--json"], 2);
    dir.json(&["inspect", "a", "b", "--json"], 2);
    assert!(snapshot(&dir.0).is_empty());
}

#[test]
fn reports_source_locations_without_echoing_bad_input() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        "slingy 1 project \"test\"\nprivate-string { bad }\n",
    );
    let result = dir.run(&["inspect"], 6);
    let err = String::from_utf8(result.stderr).unwrap();
    assert!(err.contains(".slingy:2:1"));
    assert!(!err.contains("private-string"));
    dir.write("pyproject.toml", "[project]\ninvalid = \"sensitive-value");
    let result = dir.json(&["inspect", "--json"], 6);
    assert!(!result.to_string().contains("sensitive-value"));
    let diagnostics = result["report"]["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(diagnostics[0]["code"], "definition_syntax");
    assert_eq!(diagnostics[1]["code"], "metadata_scope");

    // Only after repairing the definition can inspection read the manifest.
    dir.write(".slingy", r#"slingy 1 project "test""#);
    let result = dir.json(&["inspect", "--json"], 6);
    assert!(!result.to_string().contains("sensitive-value"));
    let error = &result["report"]["diagnostics"][0];
    assert_eq!(error["code"], "manifest_syntax");
    assert_eq!(error["origin"]["file"], "pyproject.toml");
    assert_eq!(error["origin"]["line"], 2);
}

#[test]
fn explicit_root_is_never_expanded_to_a_parent() {
    let dir = Directory::new();
    dir.write("Cargo.toml", "invalid");
    dir.write("-sub/.slingy", "slingy 1 project \"\\u001b[2J\"");
    let out = dir.run(&["inspect", "--", "-sub"], 0);
    assert!(!out.stdout.contains(&0x1b));
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("[withheld]")
    );
    dir.json(&["--json", "validate", "--", "-sub"], 0);
}

#[test]
fn rejects_linked_manifest_and_does_not_touch_its_target() {
    let dir = Directory::new();
    let other = Directory::new();
    other.write("outside", "[project]\nname='undisclosed'\n");
    symlink(other.0.join("outside"), dir.0.join("pyproject.toml")).unwrap();
    let report = dir.json(&["inspect", "--json"], 6);
    assert!(!report.to_string().contains("undisclosed"));
    assert_eq!(report["report"]["diagnostics"][0]["code"], "metadata_read");
}

#[test]
fn workspace_members_share_lock_evidence_without_using_their_local_lock() {
    let dir = Directory::new();
    dir.write("Cargo.toml", "[workspace]\nmembers=['a', 'b']\n");
    dir.write(
        "Cargo.lock",
        "[[package]]\nname='common'\nversion='2.7.0'\n",
    );
    for name in ["a", "b"] {
        dir.write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\n[dependencies]\ncommon='2'\n"),
        );
    }
    dir.write("a/Cargo.lock", "broken");
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime rust { using "rust" version "1" }
        packages member { using "cargo" into @rust from "a/Cargo.toml" }"#,
    );
    let result = dir.json(&["inspect", "--json"], 0);
    let manifests = result["report"]["manifests"].as_array().unwrap();
    assert_eq!(manifests.len(), 3);
    for member in &manifests[1..] {
        assert_eq!(member["lock"], "Cargo.lock");
        assert_eq!(member["metadata"]["dependencies"][0]["locked"][0], "2.7.0");
    }
}

#[test]
fn explicit_lock_wins_over_an_inferred_workspace_lock() {
    let dir = Directory::new();
    dir.write("Cargo.toml", "[workspace]\nmembers=['a']\n");
    dir.write(
        "a/Cargo.toml",
        "[package]\nname='a'\n[dependencies]\ncommon='2'\n",
    );
    dir.write("Cargo.lock", "package=[]");
    dir.write(
        "other/Cargo.lock",
        "package=[{name='common', version='2.1'}]",
    );
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime rust { using "rust" version "1" }
        packages member { using "cargo" into @rust from "a/Cargo.toml" locked by "other/Cargo.lock" }"#,
    );
    let report = dir.json(&["inspect", "--json"], 0);
    let results = report["report"]["manifests"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[1]["lock"], "other/Cargo.lock");
    assert_eq!(
        results[1]["metadata"]["dependencies"][0]["locked"][0],
        "2.1"
    );
}

#[test]
fn an_unsupported_lock_never_reuses_another_providers_cache_entry() {
    let dir = Directory::new();
    dir.write("Cargo.toml", "[workspace]");
    dir.write("Cargo.lock", "package=[]");
    dir.write("pyproject.toml", "[project]\nname='app'");
    dir.write("uv.lock", "invalid");
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        packages app { using "uv" into @py from "pyproject.toml" locked by "Cargo.lock" }"#,
    );
    let result = dir.json(&["inspect", "--json"], 0);
    let report = &result["report"];
    assert_eq!(report["diagnostics"][0]["code"], "unknown_lock");
    assert_eq!(report["manifests"].as_array().unwrap().len(), 2);
    assert!(report["manifests"][1]["lock"].is_null());
}

#[test]
fn a_missing_input_is_a_gap_but_a_missing_declared_lock_is_an_error() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        input data { from "missing" expose as "IN" }
        runtime app { using "python" version "3" }
        packages deps { using "uv" into @app from "pyproject.toml" locked by "uv.lock" }
        task job { using @deps reading @data run @app }"#,
    );
    dir.write("pyproject.toml", "[project]\nname='test'\n");
    let a = dir.json(&["validate", "--json"], 6);
    assert_eq!(a["report"]["diagnostics"][1]["code"], "missing_file");
    assert!(
        a["report"]["diagnostics"][1]["message"]
            .as_str()
            .unwrap()
            .contains("@job")
    );
    dir.write("uv.lock", "package = []");
    let b = dir.json(&["validate", "--json"], 0);
    assert_eq!(b["report"]["diagnostics"][0]["severity"], "gap");
    assert_eq!(b["report"]["diagnostics"][0]["code"], "missing_input");
    assert!(
        b["report"]["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains("@job")
    );
}

#[test]
fn checks_with_alternative_inputs_must_identify_their_case() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "python" version "3" }
        input a { from private "a" expose as "IN" }
        input b { from private "b" expose as "IN" }
        task first { reading @a or @b run @app }
        task second { reading @a run @app }
        check test { for @first expect metric "count" { minimum 1 } timeout 30s }"#,
    );
    let result = dir.json(&["validate", "--json"], 6);
    let report = &result["report"];
    assert_eq!(report["diagnostics"][0]["code"], "missing_case");
    assert_eq!(
        report["declarations"][0]["referenced_by_tasks"],
        serde_json::json!(["first", "second"])
    );
}

#[test]
fn conflicting_explicit_lockfiles_do_not_pick_a_winner() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        packages a { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
        packages b { using "uv" into @py from "pyproject.toml" locked by "b/uv.lock" }"#,
    );
    dir.write("pyproject.toml", "[project]\nname='test'");
    dir.write("uv.lock", "package=[]");
    dir.write("b/uv.lock", "package=[]");
    let result = dir.json(&["validate", "--json"], 6);
    assert_eq!(
        result["report"]["diagnostics"][0]["code"],
        "conflicting_locks"
    );
}

#[test]
fn reads_a_standalone_script_without_running_it_or_scanning_other_files() {
    let dir = Directory::new();
    dir.write("main.py", "import sys\nopen('started', 'w')\nif flag:\n    from one.two import three as four\n__import__('private_value')\n");
    dir.write("unrelated.py", "import unrelated\n");
    dir.write("python", "#!/bin/sh\necho started > started\n");
    fs::set_permissions(dir.0.join("python"), fs::Permissions::from_mode(0o700)).unwrap();
    let before = snapshot(&dir.0);
    let result = dir.json(&["inspect", "--json"], 0);
    let report = &result["report"];
    let file = &report["python"][0];
    assert_eq!(file["path"], "main.py");
    assert_eq!(file["imports"][1]["module"], "one.two");
    assert_eq!(file["imports"][1]["conditional"], true);
    assert_eq!(report["diagnostics"][0]["code"], "dynamic_import");
    assert!(!result.to_string().contains("private_value"));
    assert!(!result.to_string().contains("unrelated"));
    let text = dir.run(&["inspect"], 0);
    let out = String::from_utf8(text.stdout).unwrap();
    assert!(out.contains("4:25   from one.two import three as four   conditional"));
    assert!(!out.contains("private_value"));
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn merges_entry_points_in_the_same_scope_and_leaves_validation_alone() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "cpython" version "3" }
        packages deps { using "uv" into @py from "pkg/pyproject.toml" }
        task a { using @deps run @py "-m" "worker.cli" "--private" }
        task b { using @deps run @py "pkg/src/worker/cli.py" }
        task c { run @py "-c" "private.py" }"#,
    );
    dir.write(
        "pkg/pyproject.toml",
        "[project.scripts]\nprivate = 'worker.cli:private'\n",
    );
    dir.write("pkg/src/worker/cli.py", "def work():\n    import dep\n");
    dir.write("main.py", "import unrelated\n");
    dir.write("private.py", "import unrelated\n");
    let report = &dir.json(&["inspect", "--json"], 0)["report"];
    assert_eq!(report["python"].as_array().unwrap().len(), 1);
    let file = &report["python"][0];
    assert_eq!(file["path"], "pkg/src/worker/cli.py");
    assert_eq!(file["manifest"], "pkg/pyproject.toml");
    assert_eq!(file["tasks"], serde_json::json!(["a", "b"]));
    assert_eq!(file["imports"][0]["deferred"], true);
    assert_eq!(report["diagnostics"][0]["code"], "python_entry");
    assert!(!report["python"].to_string().contains("private"));
    assert!(!report.to_string().contains("unrelated"));

    dir.write("pkg/src/worker/cli.py", "from private import (");
    let validated = &dir.json(&["validate", "--json"], 0)["report"];
    assert_eq!(validated["python"], serde_json::json!([]));
    assert_eq!(validated["diagnostics"], serde_json::json!([]));
    let invalid = &dir.json(&["inspect", "--json"], 0)["report"];
    assert_eq!(invalid["python"], serde_json::json!([]));
    assert_eq!(invalid["diagnostics"][1]["code"], "python_parse");
    assert!(!invalid.to_string().contains("from private"));
}

#[test]
fn ambiguous_modules_links_and_large_files_are_explicit_gaps() {
    let dir = Directory::new();
    let other = Directory::new();
    other.write("outside.py", "import outside\n");
    symlink(other.0.join("outside.py"), dir.0.join("linked.py")).unwrap();
    dir.write("pyproject.toml", "[project.scripts]\na='app:start'\nb='linked:start'\nc='oversize:start'\nd='missing:start'\n");
    dir.write("app.py", "import unrelated\n");
    dir.write("src/app.py", "import unrelated\n");
    dir.write("oversize.py", &"x".repeat(512 * 1024 + 1));
    let report = &dir.json(&["inspect", "--json"], 0)["report"];
    assert_eq!(report["python"], serde_json::json!([]));
    let gaps = report["diagnostics"].as_array().unwrap();
    assert_eq!(gaps.len(), 4);
    assert!(gaps.iter().all(|gap| gap["severity"] == "gap"));
    assert!(!report.to_string().contains("outside"));
    assert!(!report.to_string().contains("unrelated"));
}

#[test]
fn traces_shared_python_modules_across_cycles_and_package_initializers() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        task batch { run @py "-m" "pkg" }
        task preview { run @py "preview.py" }"#,
    );
    dir.write("src/pkg/__main__.py", "from . import helper");
    dir.write("src/pkg/__init__.py", "import setup_dep");
    dir.write("src/pkg/helper.py", "from .inner import load");
    dir.write("src/pkg/inner/__init__.py", "from .. import helper");
    dir.write("src/pkg/inner/load.py", "import deep_dep");
    dir.write("preview.py", "from pkg import helper");
    dir.write("src/pkg/unrelated.py", "import unrelated");
    let report = &dir.json(&["inspect", "--json"], 0)["report"];
    assert_eq!(report["diagnostics"], serde_json::json!([]));
    let files = report["python"].as_array().unwrap();
    assert_eq!(files.len(), 6);
    for file in files {
        if file["entry_point"] == true {
            assert_eq!(file["tasks"].as_array().unwrap().len(), 1);
        } else {
            assert_eq!(file["tasks"], serde_json::json!(["batch", "preview"]));
        }
    }
    let main = files
        .iter()
        .find(|f| f["path"] == "src/pkg/__main__.py")
        .unwrap();
    assert_eq!(
        main["initializers"],
        serde_json::json!(["src/pkg/__init__.py"])
    );
    assert!(report.to_string().contains("deep_dep"));
    assert!(!report.to_string().contains("unrelated"));
    let text = String::from_utf8(dir.run(&["inspect"], 0).stdout).unwrap();
    assert!(text.contains("src/pkg/inner/load.py   local module   @batch, @preview"));
}

#[test]
fn skips_ambiguous_and_blocked_helpers_without_guessing_a_source() {
    let dir = Directory::new();
    let other = Directory::new();
    dir.write(
        "main.py",
        "import collision\nimport linked\nfrom .. import private\nimport okay",
    );
    dir.write("collision.py", "import hidden");
    dir.write("src/collision.py", "import hidden");
    dir.write("okay.py", "import visible");
    other.write("target", "import hidden");
    symlink(other.0.join("target"), dir.0.join("linked.py")).unwrap();
    let report = &dir.json(&["inspect", "--json"], 0)["report"];
    assert_eq!(report["python"].as_array().unwrap().len(), 2);
    assert_eq!(report["diagnostics"].as_array().unwrap().len(), 3);
    assert!(
        report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["code"] == "python_local")
    );
    assert!(!report.to_string().contains("hidden"));
    assert!(report.to_string().contains("visible"));
}

#[test]
fn python_read_budget_reports_a_gap_without_following_a_partial_import() {
    let dir = Directory::new();
    dir.write(
        "main.py",
        &format!("import early\n{}import late\n", "# canary\n\n".repeat(2000)),
    );
    dir.write("early.py", "import canary_module");
    let json = dir.json(&["inspect", "--json"], 0);
    assert_eq!(json["report"]["python"], serde_json::json!([]));
    let gap = &json["report"]["diagnostics"][0];
    assert_eq!(gap["code"], "python_parse");
    assert_eq!(gap["severity"], "gap");
    assert_eq!(gap["origin"]["file"], "main.py");
    assert!(gap["message"].as_str().unwrap().contains("budget"));
    assert!(!json.to_string().contains("canary"));

    let result = dir.run(&["inspect"], 0);
    assert!(!String::from_utf8(result.stdout).unwrap().contains("early"));
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(stderr.contains("main.py") && stderr.contains("budget"));
    assert!(!stderr.contains("canary"));
}

#[test]
fn a_long_local_chain_stops_at_the_source_budget() {
    let dir = Directory::new();
    dir.write("main.py", "import step1");
    for i in 1..=256 {
        dir.write(&format!("step{i}.py"), &format!("import step{}", i + 1));
    }
    let report = &dir.json(&["inspect", "--json"], 0)["report"];
    assert_eq!(report["python"].as_array().unwrap().len(), 256);
    assert_eq!(report["diagnostics"][0]["code"], "python_limit");
}

#[test]
fn a_local_module_can_shadow_a_locked_dependency_without_changing_the_lock() {
    let dir = Directory::new();
    dir.write(
        "pyproject.toml",
        "[project]\nname='test'\ndependencies=['Sample-Lib>=2']\n",
    );
    dir.write("uv.lock", "[[package]]\nname='sample_lib'\nversion='2.3'\n");
    dir.write(
        "main.py",
        "import sample_lib as lib\nfrom sample_lib.io import read\nimport sys\n",
    );
    let before = dir.json(&["inspect", "--json"], 0);
    let packages = &before["report"]["python"][0]["packages"];
    assert_eq!(packages["sample_lib"]["kind"], "declared_name");
    assert_eq!(
        packages["sample_lib"]["declarations"][0]["requirement"],
        ">=2"
    );
    assert_eq!(packages["sys"]["kind"], "no_name_match");
    assert_eq!(before["report"]["diagnostics"], serde_json::json!([]));

    dir.write("sample_lib.py", "import helper\n");
    let saved = snapshot(&dir.0);
    let result = dir.json(&["inspect", "--json"], 0);
    let report = &result["report"];
    let evidence = &report["python"][0]["packages"]["sample_lib"];
    assert_eq!(evidence["kind"], "possible_shadow");
    assert_eq!(evidence["locked"], serde_json::json!(["2.3"]));
    assert_eq!(report["diagnostics"].as_array().unwrap().len(), 1);
    assert_eq!(report["diagnostics"][0]["code"], "possible_shadow");
    assert_eq!(report["diagnostics"][0]["origin"]["column"], 8);
    let out = String::from_utf8(dir.run(&["inspect"], 0).stdout).unwrap();
    assert!(out.contains("sample_lib   possible shadow   lock matches  2.3"));
    assert!(out.contains("project.dependencies   Sample-Lib  >=2"));
    assert_eq!(snapshot(&dir.0), saved);
}

#[test]
fn two_tasks_sharing_source_keep_their_own_package_evidence() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        packages a { using "uv" into @py from "a/pyproject.toml" }
        packages b { using "uv" into @py from "b/pyproject.toml" }
        task one { using @a run @py "main.py" }
        task two { using @b run @py "main.py" }"#,
    );
    dir.write("pyproject.toml", "[tool.uv.workspace]\nmembers=['a','b']");
    dir.write("a/pyproject.toml", "[project]\ndependencies=['helper']");
    dir.write("b/pyproject.toml", "[project]\nname='test'");
    dir.write("uv.lock", "[[package]]\nname='helper'\nversion='2'\n");
    dir.write("b/uv.lock", "invalid");
    dir.write("main.py", "from helper import func");
    let report = &dir.json(&["inspect", "--json"], 0)["report"];
    let a = &report["python"][0];
    let b = &report["python"][1];
    assert_eq!(a["tasks"], serde_json::json!(["one"]));
    assert_eq!(b["tasks"], serde_json::json!(["two"]));
    assert_eq!(a["packages"]["helper"]["kind"], "declared_name");
    assert_eq!(b["packages"]["helper"]["kind"], "lock_only");
    assert_eq!(b["packages"]["helper"]["locked"][0], "2");
    assert_eq!(report["diagnostics"][0]["code"], "lock_only");
}

#[test]
fn a_shared_helper_can_have_a_declared_tool_in_only_one_task() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        tool render { using "encoder" from "system" version "1" }
        tool other { using "encoder" from "system" version "2" }
        task a { using @render run @py "one.py" }
        task b { run @py "two.py" }
        task c { using @other, @render run @py "two.py" }"#,
    );
    dir.write("one.py", "import common");
    dir.write("two.py", "import common");
    dir.write("common.py", "import subprocess as p\ndef write():\n    if ready:\n        p.run(['encoder', 'private-value'])\n");
    dir.write("encoder", "#!/bin/sh\necho started > unexpected\n");
    fs::set_permissions(dir.0.join("encoder"), fs::Permissions::from_mode(0o700)).unwrap();
    let before = snapshot(&dir.0);
    let report = &dir.json(&["inspect", "--json"], 0)["report"];
    let helper = &report["python"][2];
    assert_eq!(helper["tools"][0]["executable"], "encoder");
    assert_eq!(helper["tools"][0]["conditional"], true);
    assert_eq!(helper["tools"][0]["deferred"], true);
    assert_eq!(
        helper["tool_links"]["encoder"],
        serde_json::json!([
            {"task":"a","declarations":["render"]},
            {"task":"b","declarations":[]},
            {"task":"c","declarations":["other","render"]},
        ])
    );
    assert_eq!(report["diagnostics"][0]["code"], "undeclared_tool");
    assert_eq!(report["diagnostics"][1]["code"], "ambiguous_tool");
    assert!(!report.to_string().contains("private-value"));
    let out = String::from_utf8(dir.run(&["inspect"], 0).stdout).unwrap();
    assert!(out.contains("@a   declares @render"));
    assert!(out.contains("@b   no matching tool declared"));
    assert!(!out.contains("private-value"));
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn distinguishes_module_startup_from_a_script_and_keeps_the_script_search_directory() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        task direct { run @py "pkg/run.py" }
        task module { run @py "-m" "pkg.run" }"#,
    );
    dir.write("pkg/run.py", "import helper");
    dir.write(
        "pkg/__init__.py",
        "from subprocess import run\nrun(['module-only'])",
    );
    dir.write("pkg/helper.py", "import nested");
    dir.write(
        "pkg/nested.py",
        "import subprocess\nsubprocess.check_call(['script-only'])",
    );
    let result = dir.json(&["inspect", "--json"], 0);
    let files = result["report"]["python"].as_array().unwrap();
    let file = |path: &str| files.iter().find(|f| f["path"] == path).unwrap();
    assert_eq!(
        file("pkg/__init__.py")["tasks"],
        serde_json::json!(["module"])
    );
    assert_eq!(
        file("pkg/nested.py")["tasks"],
        serde_json::json!(["direct"])
    );
    assert_eq!(
        file("pkg/nested.py")["tools"][0]["executable"],
        "script-only"
    );
    assert_eq!(
        file("pkg/__init__.py")["tools"][0]["executable"],
        "module-only"
    );
}

#[test]
fn subprocess_shadowing_and_shell_expressions_keep_commands_opaque() {
    let dir = Directory::new();
    dir.write(
        "main.py",
        "import subprocess\nsubprocess.run(['hidden'], shell=True)\nsubprocess.run(['helper'])\n",
    );
    let a = dir.json(&["inspect", "--json"], 0);
    assert!(!a.to_string().contains("hidden"));
    assert_eq!(a["report"]["python"][0]["tools"][1]["executable"], "helper");
    dir.write("subprocess.py", "def run(args): pass");
    let b = dir.json(&["inspect", "--json"], 0);
    assert!(!b.to_string().contains("hidden"));
    assert!(!b.to_string().contains("helper"));
    assert_eq!(b["report"]["diagnostics"][0]["code"], "opaque_tool");
    assert!(b["report"]["python"][0]["tools"][1]["executable"].is_null());
}

#[test]
fn excessive_subprocess_calls_keep_the_imports_available() {
    let dir = Directory::new();
    dir.write(
        "main.py",
        &format!(
            "import subprocess, other\n{}",
            "subprocess.run(['tool'])\n".repeat(2049)
        ),
    );
    let result = dir.json(&["inspect", "--json"], 0);
    assert_eq!(
        result["report"]["diagnostics"][0]["code"],
        "python_tool_limit"
    );
    let file = &result["report"]["python"][0];
    assert_eq!(file["imports"][1]["module"], "other");
    assert_eq!(file["tools"], serde_json::json!([]));
}

#[test]
fn a_plan_selects_one_workload_and_its_check_without_effects() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        target server { os "linux" arch "aarch64" abi "gnu" }
        target laptop { os "macos" arch "arm64" }
        runtime py { using "python" version "3" }
        runtime legacy { using "python" version "2" }
        packages libs { using "uv" into @py from "pyproject.toml" }
        tool process { using "encoder" from "system" version "1" runtime @legacy }
        service db { using "db" version "3" storage private port auto ready within 1m }
        hardware fast { requires "acceleration" }
        hardware memory { requires "memory" }
        input sample { from "sample.dat" expose as "DATA" }
        input corpus { from "missing.dat" expose as "DATA" }
        secret token { from private "hidden-binding" expose as "TOKEN" }
        settings config { "host" = "hidden-endpoint" }
        task job {
            using @libs, @process reading @sample or @corpus requesting @token
            connecting @db configured by @config prefers @fast requires @memory
            run @py "job.py" "hidden-argument"
        }
        task unrelated { using @libs run @py "other.py" }
        check first { for @job with @sample expect metric "hidden-metric" { minimum 1 } timeout 3s }
        check second { for @job with @corpus expect metric "score" { minimum 5 } timeout 2m }"#,
    );
    dir.write("pyproject.toml", "[project]\ndependencies=['dep']");
    dir.write("sample.dat", "hidden-data");
    dir.write(
        "job.py",
        "import dep, subprocess\nsubprocess.run(['encoder','hidden-command'])",
    );
    dir.write("other.py", "import hidden");
    let before = snapshot(&dir.0);
    let args = [
        "plan", "job", "--case", "@sample", "--target", "server", "--json",
    ];
    let result = dir.json(&args, 0);
    assert_eq!(result["action"], "plan");
    assert_eq!(result["outcome"], "ok");
    assert_eq!(result["readiness"], "review_required");
    assert_eq!(result["checks"], serde_json::json!(["first"]));
    assert_eq!(result["task"], "job");
    assert_eq!(result["target"], "server");
    assert_eq!(result["case"], "sample");
    let summary = result.to_string();
    for absent in ["hidden", "unrelated", "corpus", "laptop", "missing.dat"] {
        assert!(!summary.contains(absent), "{absent}");
    }
    let declarations = result["report"]["declarations"].as_array().unwrap();
    let get = |name: &str| {
        declarations
            .iter()
            .find(|decl| decl["name"] == name)
            .unwrap()
    };
    assert_eq!(get("legacy")["version"], "2");
    assert_eq!(get("db")["storage"], "private");
    assert_eq!(get("server")["abi"], "gnu");
    assert_eq!(get("first")["timeout"], "3s");
    let review = result["review"].as_array().unwrap();
    for (kind, component) in [
        ("requires", "memory"),
        ("prefers", "fast"),
        ("secret", "token"),
        ("service", "db"),
    ] {
        assert!(
            review
                .iter()
                .any(|entry| entry["kind"] == kind && entry["components"][0] == component)
        );
    }
    let text = dir.run(&args[..6], 0);
    assert!(text.stderr.is_empty());
    let out = String::from_utf8(text.stdout).unwrap();
    assert!(out.contains("Task @job   input @sample   target @server"));
    assert!(out.contains("@job   declares @process"));
    assert!(!out.contains("hidden"));
    assert_eq!(before, snapshot(&dir.0));
}

#[test]
fn a_blocked_task_can_still_be_planned_and_is_never_verified() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "runner" version "2" }
        input chosen { from "missing" expose as "INPUT" }
        task work { reading @chosen run @app }"#,
    );
    let result = dir.json(&["plan", "--json"], 0);
    assert_eq!(result["outcome"], "ok");
    assert_eq!(result["readiness"], "blocked");
    assert_eq!(result["case"], "chosen");
    assert_eq!(result["blockers"][0]["path"], "missing");
    assert!(result["target"].is_null());
    assert!(result["checks"].as_array().unwrap().is_empty());
    assert!(
        String::from_utf8(dir.run(&["plan"], 0).stdout)
            .unwrap()
            .contains("Task blocked")
    );
    dir.write("missing", "input");
    let updated = dir.json(&["plan", "--json"], 0);
    assert_eq!(updated["readiness"], "review_required");
    assert_eq!(updated["blockers"], serde_json::json!([]));
}

#[test]
fn plan_context_errors_are_distinct_from_static_errors_and_hide_unknown_selectors() {
    let dir = Directory::new();
    dir.json(&["plan", "--json"], 6);
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        input a { from private "secret-a" expose as "IN" }
        input b { from private "secret-b" expose as "IN" }
        task job { reading @a or @b run @py "job.py" }"#,
    );
    dir.write("job.py", "pass");
    for args in [
        &["plan", "--json"][..],
        &["plan", "unknown", "--json"],
        &["plan", "--case", "unknown", "--json"],
        &["plan", "--case", "a", "--target", "unknown", "--json"],
    ] {
        let error = dir.json(args, 3);
        assert!(!error.to_string().contains("unknown"));
        assert!(error["report"].is_null());
    }
    let result = dir.json(&["plan", "--case", "a", "--json"], 0);
    assert_eq!(result["readiness"], "review_required");
    assert!(!result.to_string().contains("secret-a"));
    assert!(
        result["review"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "private_input")
    );
    dir.write(
        ".slingy",
        r#"slingy 1 project "test" task bad { run @missing }"#,
    );
    let bad = dir.json(&["plan", "bad", "--json"], 6);
    assert_eq!(bad["report"]["diagnostics"][0]["code"], "unknown_reference");
    assert!(bad["readiness"].is_null());
}

#[test]
fn a_missing_literal_script_blocks_its_task_while_an_installed_module_could_still_work() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        task script { run @py "withheld.py" }
        task module { run @py "-m" "withheld" }"#,
    );
    let script = dir.json(&["plan", "script", "--json"], 0);
    assert_eq!(script["readiness"], "blocked");
    assert!(!script.to_string().contains("withheld"));
    let module = dir.json(&["plan", "module", "--json"], 0);
    assert_eq!(module["readiness"], "review_required");
    assert!(!module.to_string().contains("withheld"));
}

#[test]
fn a_plan_compares_all_package_sets_sharing_one_interpreter() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "cpython" version ">=3.9" }
        runtime aux { using "python" version "3.10" }
        packages core { using "uv" into @app from "pyproject.toml" }
        packages plugin { using "uv" into @app from "plugin/pyproject.toml" }
        tool fmt { using "format" runtime @aux version "2" from "system" }
        task job { using @core, @plugin, @fmt run @app "job.py" }"#,
    );
    dir.write("pyproject.toml", "[project]\nrequires-python='>=3.13'");
    dir.write(
        "plugin/pyproject.toml",
        "[project]\nrequires-python='<3.13'",
    );
    dir.write("job.py", "pass");
    dir.write(".python-version", "3.13.1 # hidden\n");
    let result = dir.json(&["plan", "--json"], 0);
    assert_eq!(result["readiness"], "blocked");
    assert_eq!(result["blockers"].as_array().unwrap().len(), 1);
    assert_eq!(result["blockers"][0]["component"], "app");
    let runtimes = &result["python_runtimes"];
    assert_eq!(runtimes[0]["result"], "conflict");
    assert_eq!(runtimes[0]["constraints"].as_array().unwrap().len(), 3);
    assert_eq!(runtimes[1]["runtime"], "aux");
    assert_eq!(runtimes[1]["result"], "overlap");
    assert_eq!(runtimes[1]["mismatches"], serde_json::json!([]));
    assert!(!result.to_string().contains("hidden"));
    let text = String::from_utf8(dir.run(&["plan"], 0).stdout).unwrap();
    assert!(text.contains("Python @app   conflicting requirements"));
    assert!(text.contains("@plugin   plugin/pyproject.toml   <3.13"));
    assert!(text.contains("@core   pyproject.toml   >=3.13"));

    dir.write(
        "plugin/pyproject.toml",
        "[project]\nrequires-python='<3.14'",
    );
    dir.write(".python-version", "3.12");
    let result = dir.json(&["plan", "--json"], 0);
    assert_eq!(result["readiness"], "review_required");
    assert_eq!(
        result["python_runtimes"][0]["mismatches"],
        serde_json::json!([".python-version"])
    );
    assert_eq!(
        result["report"]["python_versions"][".python-version"],
        "3.12"
    );
    assert_eq!(
        result["python_runtimes"][1]["mismatches"],
        serde_json::json!([])
    );

    dir.write(
        "plugin/pyproject.toml",
        "[project]\nrequires-python='~=3.11'",
    );
    let result = dir.json(&["plan", "--json"], 0);
    assert_eq!(result["python_runtimes"][0]["result"], "unresolved");
    assert_eq!(result["readiness"], "review_required");
}

#[test]
fn selector_discovery_is_local_bounded_and_keeps_unsupported_values_private() {
    let dir = Directory::new();
    dir.write("pyproject.toml", "[tool.uv.workspace]\nmembers=['member']");
    dir.write("member/pyproject.toml", "[project]");
    dir.write("member/.python-version", "3.12.8\n");
    dir.write(".python-version", "/UsersPrivate/hidden\n");
    let result = dir.json(&["inspect", "--json"], 0);
    assert_eq!(
        result["report"]["python_versions"],
        serde_json::json!({"member/.python-version":"3.12.8"})
    );
    assert!(!result.to_string().contains("hidden"));
    assert_eq!(
        result["report"]["diagnostics"][0]["code"],
        "python_selector"
    );
    dir.write(".python-version", "3.10\n3.14\n");
    assert!(
        dir.json(&["inspect", "--json"], 0)["report"]["python_versions"][".python-version"]
            .is_null()
    );
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "python" version "3" }
        input private { from ".python-version" expose as "INPUT" }
        task a { run @app "main.py" }"#,
    );
    dir.write("main.py", "pass");
    dir.write(".python-version", "3.11");
    let result = dir.json(&["plan", "--json"], 0);
    assert_eq!(result["report"]["python_versions"], serde_json::json!({}));
    assert_eq!(
        result["report"]["diagnostics"][0]["code"],
        "python_selector"
    );
}

#[test]
fn only_names_in_the_selected_launch_can_conflict() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "python" version "3" }
        input a { from private "hidden-data" expose as "hidden_shared" }
        input b { from private "hidden-data" expose as "ALTERNATE" }
        secret auth { from private "hidden-secret" expose as "hidden_shared" }
        settings normal { "MODE" = "hidden-value" }
        settings other { "hidden_shared" = "hidden-value" }
        task first { run @app "-m" "job" reading @a or @b requesting @auth configured by @normal }
        task second { run @app "-m" "job" reading @a configured by @other }
        task third { run @app "-m" "job" reading @a }"#,
    );
    dir.write("job.py", "pass");
    let a = dir.json(&["plan", "first", "--case", "a", "--json"], 0);
    assert_eq!(a["readiness"], "blocked");
    let problem = &a["blockers"][0];
    assert_eq!(problem["code"], "variable_collision");
    assert_eq!(problem["component"], "auth");
    assert_eq!(problem["conflicts_with"], "a");
    assert!(!a.to_string().contains("hidden"));
    let b = dir.json(&["plan", "first", "--case", "b", "--json"], 0);
    assert_eq!(b["readiness"], "review_required");
    let text = String::from_utf8(dir.run(&["plan", "second"], 0).stdout).unwrap();
    assert!(text.contains("Blocked   @other"));
    assert!(text.contains("named by @a"));
    assert!(!text.contains("hidden"));
    assert_eq!(
        dir.json(&["plan", "third", "--json"], 0)["readiness"],
        "review_required"
    );
}

#[test]
fn identical_executable_names_need_distinct_owners_to_collide() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime helper { using "program" version "3" }
        tool a { using "program" version "1" from "system" runtime @helper }
        tool b { using "program" version "2" from "system" }
        task same { using @a run @a }
        task distinct { using @a run @b }"#,
    );
    assert_eq!(
        dir.json(&["plan", "same", "--json"], 0)["readiness"],
        "review_required"
    );
    let both = dir.json(&["plan", "distinct", "--json"], 0);
    assert_eq!(both["readiness"], "blocked");
    assert_eq!(both["blockers"].as_array().unwrap().len(), 1);
    assert_eq!(both["blockers"][0]["code"], "executable_collision");
    assert_eq!(both["blockers"][0]["conflicts_with"], "a");
}

#[test]
fn invalid_variable_names_stay_out_of_blocker_messages() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "runner" version "1" }
        secret token { from private "private-value" expose as "hidden=bad" }
        settings config { "hidden=key" = "private-value" }
        task work { run @app requesting @token configured by @config }"#,
    );
    let result = dir.json(&["plan", "--json"], 0);
    assert_eq!(result["readiness"], "blocked");
    assert_eq!(result["blockers"].as_array().unwrap().len(), 2);
    assert!(!result.to_string().contains("private-value"));
    assert!(!result.to_string().contains("hidden"));
}

#[test]
fn a_blocked_plan_separates_declared_access_from_possible_and_unknown_effects() {
    let dir = Directory::new();
    dir.write(".slingy",r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        packages libs { using "uv" into @py from "pyproject.toml" }
        service store { using "sql" version "1" storage private port auto ready within 1m }
        service cache { using "cache" version "2" storage temporary port auto ready within 2s }
        service unused { using "unused" version "1" storage private port auto ready within 1m }
        secret token { from private "hidden-secret" expose as "TOKEN" }
        input data { from "missing.dat" expose as "DATA" }
        input alt { from private "hidden-data" expose as "DATA" }
        task serve { using @libs connecting @store, @cache requesting @token reading @data or @alt run @py "server.py" }
        check test { for @serve with @data expect http "hidden-endpoint" { status 200 } timeout 10s }"#);
    dir.write(
        "pyproject.toml",
        "[project]\ndependencies=['foo']\n[build-system]\nrequires=['build']\n",
    );
    dir.write(
        "server.py",
        "import subprocess\nif enabled:\n    subprocess.run(['worker','hidden-arg'])",
    );
    for locked in [false, true] {
        if locked {
            dir.write("uv.lock", "package=[{name='foo',version='1'}]");
        }
        let before = snapshot(&dir.0);
        let result = dir.json(&["plan", "serve", "--case", "data", "--json"], 0);
        assert_eq!(result["readiness"], "blocked");
        let list = result["access"].as_array().unwrap();
        let step = |kind: &str| list.iter().find(|r| r["kind"] == kind).unwrap();
        assert_eq!(step("fetch")["basis"], "possible");
        assert_eq!(step("build")["stage"], "prepare");
        assert_eq!(step("build")["basis"], "possible");
        assert_eq!(step("expose_secret")["stage"], "run");
        assert_eq!(step("read_input")["basis"], "requested");
        assert_eq!(
            step("private_storage")["owners"],
            serde_json::json!(["store"])
        );
        assert_eq!(
            step("temporary_storage")["owners"],
            serde_json::json!(["cache"])
        );
        assert_eq!(step("runtime_io")["basis"], "unknown");
        assert_eq!(step("child_process")["basis"], "possible");
        assert_eq!(step("check_result")["stage"], "verify");
        assert!(
            list.iter().all(
                |r| r["if_declined"].is_string() && !r["owners"].as_array().unwrap().is_empty()
            )
        );
        assert!(
            list.iter()
                .filter(|r| r["stage"] == "prepare")
                .all(|r| !r["owners"].to_string().contains("token"))
        );
        assert!(!result.to_string().contains("hidden"));
        assert!(!result.to_string().contains("unused"));
        assert!(list.iter().all(|r| r["kind"] != "read_private_input"));

        let other = dir.json(&["plan", "serve", "--case", "alt", "--json"], 0);
        let access = other["access"].as_array().unwrap();
        assert!(access.iter().any(|r| r["kind"] == "read_private_input"));
        assert!(
            access
                .iter()
                .all(|r| r["stage"] != "verify" && r["kind"] != "read_input")
        );
        let text =
            String::from_utf8(dir.run(&["plan", "serve", "--case", "data"], 0).stdout).unwrap();
        assert!(text.contains("no permissions granted"));
        assert!(text.contains("If declined"));
        assert!(!text.contains("hidden"));
        assert_eq!(before, snapshot(&dir.0));
    }
}

#[test]
fn shows_candidate_artifact_coverage_once_and_never_selects_or_downloads_a_wheel() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime app { using "python" version "3" }
        packages deps { using "uv" into @app from "pyproject.toml" }
        task work { using @deps run @app "run.py" }"#,
    );
    dir.write("run.py", "import some_lib");
    dir.write(
        "pyproject.toml",
        "[project]\ndependencies=['some-lib']\n[dependency-groups]\ndev=['Some.Lib']",
    );
    let digest = "0123456789abcdef".repeat(4);
    dir.write(
        "uv.lock",
        &format!(
            r#"
        [[package]]
        name = "some-lib"
        version = "1.2.0"
        source = {{registry="https://private.invalid/canary"}}
        sdist = {{url="https://canary.invalid/archive",hash="sha256:{digest}",size=32}}
        wheels = [
            {{url="https://private:canary@invalid.example/file",hash="sha256:{digest}",size=12}},
            {{url="https://canary.invalid/wheel",size=17}},
            {{filename="canary.whl",hash="sha256:canary"}}
        ]
        [[package]]
        name="unrelated"
        version="1"
        wheels=[{{size=1000}}]
    "#
        ),
    );
    let before = snapshot(&dir.0);
    for command in ["inspect", "plan", "validate"] {
        let result = dir.json(&[command, "--json"], 0);
        let releases = &result["report"]["manifests"][0]["metadata"]["releases"];
        assert_eq!(releases.as_array().unwrap().len(), 1);
        assert_eq!(releases[0]["name"], "some-lib");
        let artifacts = &releases[0]["artifacts"];
        assert_eq!(artifacts["wheels"]["files"], 3);
        assert_eq!(artifacts["wheels"]["with_sha256"], 1);
        assert_eq!(artifacts["wheels"]["with_size"], 2);
        assert_eq!(artifacts["wheels"]["min_bytes"], 12);
        assert_eq!(artifacts["wheels"]["max_bytes"], 17);
        assert_eq!(artifacts["source"]["min_bytes"], 32);
        for hidden in ["canary", "unrelated", &digest] {
            assert!(!result.to_string().contains(hidden));
        }
    }
    let out = String::from_utf8(dir.run(&["plan"], 0).stdout).unwrap();
    assert!(
        out.contains("3 wheels   SHA-256 listed for 1/3   12–17 bytes per file   1 without a size")
    );
    assert!(out.contains("1 source archive   SHA-256 listed for 1/1   32 bytes per file"));
    assert!(!out.contains("canary"));
    assert_eq!(before, snapshot(&dir.0));
}

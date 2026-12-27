use super::*;

#[test]
fn either_draft_check_can_use_one_local_input_without_opening_its_contents() {
    let dir = Directory::new();
    dir.write(
        "job.py",
        "import os\nopen('ran', 'w').close()\nprint(os.environ['DATA'])\n",
    );
    let file = dir.0.join("records.v1.bin");
    fs::write(&file, b"\xff\x00private_canary").unwrap();
    let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
    fs::File::open(&file).unwrap().set_times(times).unwrap();
    let args = [
        "draft",
        "job.py",
        "--input",
        "records.v1.bin",
        "--as",
        "DATA",
    ];
    for (flag, value, metric) in [
        ("--expect", "-3.25", "stdout.number"),
        ("--expect-lines", "2", "stdout.lines"),
    ] {
        let cmd = [&args[..], &[flag, value, "--non-interactive"]].concat();
        let out = dir.run(&cmd, 0);
        assert!(out.stderr.is_empty());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.contains(r#"input data { from "records.v1.bin" expose as "DATA" access "read" }"#)
        );
        assert!(text.contains(r#"task main { reading @data run @py "job.py" }"#));
        assert!(text.contains("for @main with @data"));
        assert!(text.contains(&format!(
            r#"expect metric "{metric}" {{ minimum {value} maximum {value} }}"#
        )));
        assert!(text.contains("/dev/stdin") && text.contains("current contents"));
        assert!(!text.contains("private_canary") && !dir.0.join("ran").exists());
        assert!(!dir.0.join(".slingy").exists());
        let again = dir.run(
            &[
                "draft",
                "--as",
                "DATA",
                flag,
                value,
                "job.py",
                "--input",
                "records.v1.bin",
            ],
            0,
        );
        assert_eq!(again.stdout, text.as_bytes());
        dir.write(".slingy", &text);
        dir.run(&["validate"], 0);
        let run = dir.json(&["run", "--preview", "--json"], 0);
        assert_eq!(run["case"], "data");
        assert_eq!(run["has_input"], true);
        for private in ["records.v1.bin", "DATA", "private_canary"] {
            assert!(!run.to_string().contains(private));
        }
        assert_eq!(
            fs::metadata(&file).unwrap().accessed().unwrap(),
            std::time::UNIX_EPOCH
        );
        fs::remove_file(dir.0.join(".slingy")).unwrap();
    }
}

#[test]
fn draft_line_counts_are_unsigned_exact_and_possible_within_the_stdout_limit() {
    let dir = Directory::new();
    dir.write("canary.py", "print('private')\n");
    for count in ["0", "1", "65536"] {
        let output = dir.run(&["draft", "canary.py", "--expect-lines", count], 0);
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(&format!(
            r#""stdout.lines" {{ minimum {count} maximum {count} }}"#
        )));
        assert!(!text.contains("stdout.number") && !text.contains("@data"));
    }
    for count in [
        "-1",
        "-0",
        "00",
        "01",
        "+1",
        "1.0",
        "1e3",
        " 1",
        "1\n",
        "65537",
        "9999999999999999999999",
        "1 } # canary",
    ] {
        let output = dir.run(&["draft", "canary.py", "--expect-lines", count], 6);
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("canary"));
    }
}

#[test]
fn draft_rejects_unsafe_missing_or_aliased_inputs_and_reserved_environment_names() {
    let dir = Directory::new();
    dir.write("canary.py", "print(1)\n");
    dir.write("canary.bin", "private");
    dir.write("sub/data", "private");
    symlink("canary.bin", dir.0.join("link")).unwrap();
    dir.write("other", "private");
    fs::hard_link(dir.0.join("other"), dir.0.join("alias")).unwrap();
    let reject = |path, name| {
        let out = dir.run(
            &[
                "draft",
                "canary.py",
                "--expect",
                "1",
                "--input",
                path,
                "--as",
                name,
            ],
            6,
        );
        assert!(out.stdout.is_empty());
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(!error.contains("canary") && !error.contains("CANARY"));
    };
    for path in [
        "missing",
        "canary.py",
        "link",
        "alias",
        "sub",
        "sub/data",
        "../canary.bin",
        "./canary.bin",
        "/data",
        "a\\b",
        ".python-version",
        "a..b",
        "a.",
        "a b",
        "a\" } # canary",
        "canary\n.bin",
        "a\u{202e}.bin",
    ] {
        reject(path, "DATA");
    }
    for name in [
        "canary",
        "1DATA",
        "HOME",
        "PATH",
        "PYTHONCANARY",
        "LD_CANARY",
        "DATA-CANARY",
        "CANARY\"",
        &"A".repeat(65),
    ] {
        reject("canary.bin", name);
    }
    assert!(!dir.0.join(".slingy").exists());
}

#[test]
fn draft_options_are_paired_exclusive_private_and_never_bypass_foreground_approval() {
    let dir = Directory::new();
    dir.write("canary.py", "print(1)");
    dir.write("canary.bin", "data");
    let before = snapshot(&dir.0);
    let base = ["draft", "canary.py", "--expect-lines", "1"];
    for extra in [
        &["--expect", "1"][..],
        &["--expect-lines", "2"],
        &["--input", "canary.bin"],
        &["--as", "CANARY"],
        &["--input", "canary.bin", "--as", "CANARY", "--as", "DATA"],
        &["--input", "canary.bin", "--as", "DATA", "--input", "other"],
        &["--input", "canary.bin", "--as"],
        &["--as", "DATA", "--input"],
        &["--case", "data"],
        &["--wheel", "canary"],
    ] {
        let args = [&base[..], extra].concat();
        let output = dir.run(&args, 2);
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("canary"));
        let json = dir.json(&[&args[..], &["--json"]].concat(), 2);
        assert!(!json.to_string().to_lowercase().contains("canary"));
    }
    for args in [
        &[
            "draft",
            "canary.py",
            "--input",
            "canary.bin",
            "--as",
            "DATA",
        ][..],
        &["init", "--preview", "--expect-lines", "1"],
        &["run", "--preview", "--input", "canary.bin", "--as", "DATA"],
    ] {
        dir.run(args, 2);
    }
    let write = [
        &base[..],
        &["--input", "canary.bin", "--as", "DATA", "--write"],
    ]
    .concat();
    let output = dir.run(&write, 4);
    assert!(
        output.stdout.is_empty()
            && String::from_utf8_lossy(&output.stderr).contains("foreground terminal")
    );
    for option in ["--preview", "--non-interactive", "--write", "--json"] {
        dir.run(&[&write[..], &[option]].concat(), 2);
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn standalone_draft_round_trips_through_the_real_cli_without_running_python() {
    let dir = Directory::new();
    dir.write("balance.py", "open('ran', 'w').close()\nprint(-3.25)\n");
    let before = snapshot(&dir.0);
    let output = dir.run(
        &[
            "draft",
            "balance.py",
            "--expect",
            "-3.2500",
            "--non-interactive",
        ],
        0,
    );
    assert!(output.stderr.is_empty());
    assert_eq!(snapshot(&dir.0), before);
    let definition = String::from_utf8(output.stdout).unwrap();
    assert!(definition.contains("minimum -3.25 maximum -3.25"));
    assert!(definition.ends_with('\n'));
    dir.write(".slingy", &definition);
    let saved = snapshot(&dir.0);
    dir.run(&["validate"], 0);
    assert_eq!(dir.run(&["show", "--raw"], 0).stdout, definition.as_bytes());
    let run = dir.json(&["run", "--preview", "--json"], 0);
    assert_eq!(run["task"], "main");
    assert_eq!(run["wheels"], 0);
    assert!(
        dir.run(&["draft", "balance.py", "--expect", "1"], 6)
            .stdout
            .is_empty()
    );
    assert_eq!(snapshot(&dir.0), saved);
}

#[test]
fn draft_arguments_never_turn_into_another_action_or_leak_through_errors() {
    let dir = Directory::new();
    dir.write("canary.py", "print(0)\n");
    for args in [
        &["draft", "canary.py", "--expect", "--json"][..],
        &["draft", "canary.py", "--expect", "42", "--json"],
        &[
            "draft",
            "canary.py",
            "--expect",
            "2",
            "--expect",
            "1",
            "--json",
        ],
        &["draft", "canary.py", "extra", "--expect", "3", "--json"],
        &["init", "--expect", "1", "--preview", "--json"],
    ] {
        assert!(!dir.json(args, 2).to_string().contains("canary"));
    }
    for value in ["canary", "1e3", "0\n", "1 } runtime canary {", "NaN"] {
        let output = dir.run(&["draft", "canary.py", "--expect", value], 6);
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8(output.stderr).unwrap().contains("canary"));
    }
    assert!(!dir.0.join(".slingy").exists());
}

const PYTHON: &str =
    "[project]\nname='reader'\nrequires-python='>=3.11,<3.14'\ndependencies=['widget']\n";
const UV: &str = r#"version=1
[[package]]
name="widget"
version="1.0"
source={registry="https://user:canary@example.invalid/simple"}
"#;
const RUST: &str =
    "[package]\nname='writer'\nversion='0.1.0'\nrust-version='1.82'\n[dependencies]\nwidget='1'\n";
const CARGO: &str = r#"version=3
[[package]]
name="widget"
version="1.0.0"
source="registry+https://user:canary@example.invalid/index"
"#;

fn project() -> Directory {
    let dir = Directory::new();
    fs::create_dir(dir.0.join(".git")).unwrap();
    dir
}

fn preview(dir: &Directory, path: &str, code: i32) -> Value {
    let before = snapshot(&dir.0);
    let result = dir.json(&["init", "--preview", path, "--json"], code);
    let output = dir.run(&["init", "--preview", path], code);
    let text = String::from_utf8(output.stdout).unwrap();
    if result["adoption"]["draft"].is_null() {
        assert!(result["adoption"].get("setup").is_none());
        assert_eq!(
            text.contains("If approved"),
            result["adoption"]["existing"].is_object()
        );
    }
    for rendered in [
        result.to_string(),
        text,
        String::from_utf8(output.stderr).unwrap(),
    ] {
        assert!(!rendered.contains("canary") && !rendered.contains("example.invalid"));
    }
    assert_eq!(snapshot(&dir.0), before);
    result
}

#[test]
fn preview_describes_the_proposed_writes_and_defers_the_git_index_check() {
    for git in [false, true] {
        let dir = if git { project() } else { Directory::new() };
        let metadata = [
            ".git/index",
            ".git/HEAD",
            ".git/packed-refs",
            ".git/objects/pack/pack-canary.idx",
            ".git/objects/pack/pack-canary.pack",
        ];
        if git {
            dir.write("Cargo.toml", RUST);
            dir.write("Cargo.lock", CARGO);
            // A busy, invalid index must not affect a passive review.
            for name in metadata {
                dir.write(name, "canary-invalid-metadata");
            }
            dir.write(".git/index.lock", "canary-lock");
        } else {
            dir.write("pyproject.toml", PYTHON);
            dir.write("uv.lock", UV);
        }
        let before = snapshot(&dir.0);
        if git {
            // On filesystems tracking access time, an index read will
            // advance this old timestamp. Snapshotting also reads the file.
            let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
            for name in metadata {
                fs::File::open(dir.0.join(name))
                    .unwrap()
                    .set_times(times)
                    .unwrap();
            }
        }
        let result = dir.json(&["init", "--preview", "--json"], 0);
        assert_eq!(result["preview"], true);
        let adoption = &result["adoption"];
        let draft = adoption["draft"]["text"].as_str().unwrap();
        let index_check = if git {
            "check_after_approval"
        } else {
            "no_marker"
        };
        assert_eq!(
            adoption["setup"],
            serde_json::json!({
                "definition": {"create": ".slingy", "bytes": draft.len()},
                "private_writes": ["registry", "staging"],
                "main": "register_in_place_unverified",
                "git_index": index_check,
                "git_head": index_check,
                "git_packed_metadata": index_check,
                "git_writes": false,
                "network": false,
                "installs": false,
                "runs_project_code": false,
                "storage_selected": false,
                "approved": false
            })
        );
        let output = dir.run(&["init", "--preview"], 0);
        let text = String::from_utf8(output.stdout).unwrap();
        for expected in ["If approved", "Create .slingy", "unverified"] {
            assert!(text.contains(expected), "{text}");
        }
        assert_eq!(text.contains("Check the Git index and last commit"), git);
        assert_eq!(text.contains("packed refs and pack indexes"), git);
        assert!(!text.contains("canary") && !result.to_string().contains("canary"));
        assert!(output.stderr.is_empty());
        if git {
            for name in metadata {
                assert_eq!(
                    fs::metadata(dir.0.join(name)).unwrap().accessed().unwrap(),
                    std::time::UNIX_EPOCH,
                    "{name}"
                );
            }
        }
        assert_eq!(snapshot(&dir.0), before);
    }
}

#[test]
fn git_overrides_disclose_only_known_names_and_leave_alternate_files_closed() {
    let outside = Directory::new();
    outside.write("canary-index", "canary-private");
    let index = outside.0.join("canary-index");
    let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
    fs::File::open(&index).unwrap().set_times(times).unwrap();
    for dir in [Directory::new(), project()] {
        dir.write("pyproject.toml", PYTHON);
        dir.write("uv.lock", UV);
        let before = snapshot(&dir.0);
        let run = |args: &[&str], key: &str, redirect: bool| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_slingy"));
            cmd.current_dir(&dir.0)
                .env_clear()
                .env("HOME", &outside.0)
                .env("PATH", &outside.0)
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", key)
                .env("GIT_CONFIG_VALUE_0", "canary-settings");
            if redirect {
                cmd.env("GIT_INDEX_FILE", &index)
                    .env("GIT_DIR", "canary-directory");
            }
            let output = cmd.args(args).output().unwrap();
            assert!(output.status.success() && output.stderr.is_empty());
            let text = String::from_utf8(output.stdout).unwrap();
            assert!(!text.contains("canary") && !text.contains("example.invalid"));
            text
        };
        let blocked = "includeIf.gitdir:canary.path";
        let text = run(&["init", "--preview"], blocked, true);
        assert!(text.contains("Setup blocked") && text.contains("GIT_INDEX_FILE"));
        assert!(
            text.contains("stage changes in a different file") && !text.contains("If approved")
        );
        let json = |key, redirect| {
            serde_json::from_str::<Value>(&run(&["init", "--preview", "--json"], key, redirect))
                .unwrap()
        };
        let review = json(blocked, true);
        assert_eq!(
            review["git_overrides"],
            serde_json::json!(["GIT_DIR", "GIT_INDEX_FILE", "GIT_CONFIG_COUNT"])
        );
        assert_eq!(review["adoption"]["setup"]["approved"], false);
        assert_eq!(review["changed"], false);
        assert_eq!(
            json("core.workTree", false)["git_overrides"],
            serde_json::json!(["GIT_CONFIG_COUNT"])
        );
        assert!(json("core.pager", false).get("git_overrides").is_none());
        assert!(!run(&["inspect", "--json"], blocked, true).contains("git_overrides"));
        assert_eq!(snapshot(&dir.0), before);
    }
    assert_eq!(
        fs::metadata(index).unwrap().accessed().unwrap(),
        std::time::UNIX_EPOCH
    );
}

#[test]
fn exact_python_and_cargo_drafts_validate_and_are_preserved_on_reinspection() {
    for (manifest, source, lock, pins, name, manager, requirement) in [
        (
            "pyproject.toml",
            PYTHON,
            "uv.lock",
            UV,
            "reader",
            "uv",
            ">=3.11,<3.14",
        ),
        (
            "Cargo.toml",
            RUST,
            "Cargo.lock",
            CARGO,
            "writer",
            "cargo",
            ">=1.82",
        ),
    ] {
        let dir = project();
        dir.write(manifest, source);
        dir.write(lock, pins);
        let result = preview(&dir, ".", 0);
        let adoption = &result["adoption"];
        assert_eq!(adoption["definition_action"], "missing");
        assert_eq!(adoption["draft"]["path"], ".slingy");
        assert!(adoption["draft_reason"].is_null());
        let text = adoption["draft"]["text"]
            .as_str()
            .expect("expected a draft");
        assert!(text.starts_with("slingy 1"));
        assert!(text.contains(&format!("locked by \"{lock}\"")));
        assert!(!dir.0.join(".slingy").try_exists().unwrap());

        // Only the test installs the exact bytes returned in the preview.
        dir.write(".slingy", text);
        let validated = dir.json(&["validate", "--json"], 0);
        let report = &validated["report"];
        assert_eq!(report["project"], name);
        let declarations = report["declarations"].as_array().unwrap();
        assert_eq!(declarations.len(), 2);
        let app = declarations
            .iter()
            .find(|d| d["kind"] == "runtime")
            .unwrap();
        assert_eq!(app["name"], "app");
        assert_eq!(
            app["provider"],
            if manager == "uv" { "python" } else { "rust" }
        );
        assert_eq!(app["version"], requirement);
        let core = declarations
            .iter()
            .find(|d| d["kind"] == "packages")
            .unwrap();
        assert_eq!(core["name"], "core");
        assert_eq!(core["provider"], manager);
        assert_eq!(core["references"][0]["name"], "app");
        assert_eq!(report["manifests"][0]["path"], manifest);
        assert_eq!(report["manifests"][0]["lock"], lock);
        assert!(!validated.to_string().contains("canary"));
        let next = preview(&dir, ".", 0);
        assert_eq!(next["adoption"]["definition_action"], "preserve");
        assert!(next["adoption"]["draft"].is_null());
    }
}

fn no_draft(dir: &Directory, path: &str, code: i32) {
    let result = preview(dir, path, code);
    let adoption = &result["adoption"];
    assert!(adoption.is_object() && adoption["draft"].is_null());
    if adoption["definition_action"] == "missing" {
        assert!(
            adoption["draft_reason"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }
}

#[test]
fn a_lock_and_explicit_compatible_python_requirements_are_needed() {
    let dir = project();
    dir.write("pyproject.toml", PYTHON);
    no_draft(&dir, ".", 0);
    dir.write("uv.lock", "package=[]");
    no_draft(&dir, ".", 0);
    dir.write("uv.lock", &UV.replace("widget", "unrelated"));
    no_draft(&dir, ".", 0);
    dir.write("uv.lock", &format!("requires-python='>=3.14'\n{UV}"));
    no_draft(&dir, ".", 0);
    dir.write("uv.lock", UV);
    for (range, code) in [(">=3.13,<3.12", 0), ("~=3.11", 0), ("canary", 6)] {
        dir.write("pyproject.toml", &PYTHON.replace(">=3.11,<3.14", range));
        no_draft(&dir, ".", code);
    }
    dir.write("pyproject.toml", "[project]\nname='reader'\n");
    dir.write(".python-version", "3.12\n");
    no_draft(&dir, ".", 0);
}

#[test]
fn a_draft_needs_evidence_linking_the_lock_to_this_project() {
    let dir = project();
    dir.write(
        "pyproject.toml",
        &PYTHON.replace("['widget']", "['widget', 'other']"),
    );
    dir.write("uv.lock", UV);
    no_draft(&dir, ".", 0);
    dir.write(
        "pyproject.toml",
        "[project]\nname='read-er'\nrequires-python='>=3.11'\n",
    );
    no_draft(&dir, ".", 0);
    // Match Python distribution names using the same rules as inspection.
    dir.write("uv.lock", &UV.replace("widget", "read_er"));
    let result = preview(&dir, ".", 0);
    assert!(result["adoption"]["draft"]["text"].is_string());
}

#[test]
fn rust_drafts_require_a_direct_minimum_and_independent_package_ownership() {
    let dir = project();
    dir.write("Cargo.lock", CARGO);
    for source in [
        RUST.replace("version='0.1.0'", "version.workspace=true"),
        RUST.replace("[dependencies]", "edition={workspace=true}\n[dependencies]"),
        format!("{RUST}\n[lints]\nworkspace=true\n"),
        RUST.replace("rust-version='1.82'", "rust-version.workspace=true"),
        RUST.replace("1.82", "1.82-nightly"),
        RUST.replace("1.82", "1.082"),
        RUST.replace("widget='1'", "widget.workspace=true"),
        format!("{RUST}\n[workspace]\n"),
    ] {
        dir.write("Cargo.toml", &source);
        no_draft(&dir, ".", 0);
    }
}

#[test]
fn competing_locks_need_review_without_reading_them() {
    for name in ["poetry.lock", "pdm.lock", "Pipfile.lock", "pylock.toml"] {
        let dir = project();
        dir.write("pyproject.toml", PYTHON);
        dir.write("uv.lock", UV);
        fs::write(dir.0.join(name), b"canary\xff").unwrap();
        no_draft(&dir, ".", 0);
    }
}

#[test]
fn an_unreadable_selector_leaves_the_report_available_without_a_draft() {
    let dir = project();
    dir.write("pyproject.toml", PYTHON);
    dir.write("uv.lock", UV);
    fs::write(dir.0.join(".python-version"), b"canary\xff").unwrap();
    let result = preview(&dir, ".", 0);
    assert_eq!(
        result["report"]["diagnostics"][0]["code"],
        "python_selector"
    );
    assert!(result["adoption"]["draft"].is_null());
    assert!(
        result["adoption"]["draft_reason"]
            .as_str()
            .unwrap()
            .contains("could not be checked")
    );
    assert!(result["adoption"].get("inputs").is_none());
}

#[test]
fn a_uv_member_or_dynamic_dependency_list_needs_more_evidence() {
    let dir = project();
    dir.write("uv.lock", &UV.replace("widget", "reader"));
    let project = "[project]\nname='reader'\nrequires-python='>=3.11'\n";
    dir.write(
        "pyproject.toml",
        &format!("{project}dynamic=['dependencies']"),
    );
    no_draft(&dir, ".", 0);

    dir.write("uv.lock", UV);
    for source in [
        "{workspace=true}",
        "[{path='../canary'}, {workspace=true, marker='canary'}]",
    ] {
        dir.write(
            "pyproject.toml",
            &format!("{PYTHON}[tool.uv.sources]\nwidget={source}"),
        );
        no_draft(&dir, ".", 0);
    }

    // A private source location containing the word workspace is not inheritance.
    dir.write(
        "pyproject.toml",
        &format!("{PYTHON}[tool.uv.sources]\nwidget={{path='../workspace-canary'}}"),
    );
    assert!(preview(&dir, ".", 0)["adoption"]["draft"].is_object());
}

#[test]
fn ambiguous_manager_workspace_or_checkout_scope_withholds_the_draft() {
    let dir = project();
    dir.write("uv.lock", UV);
    for section in [
        "[tool.poetry]\nname='reader'",
        "[tool.uv.workspace]\nmembers=['libs/*']",
    ] {
        dir.write("pyproject.toml", &format!("{PYTHON}{section}"));
        no_draft(&dir, ".", 0);
    }
    dir.write("pyproject.toml", PYTHON);
    dir.write("Cargo.toml", RUST);
    dir.write("Cargo.lock", CARGO);
    no_draft(&dir, ".", 0);
    dir.write("nested/pyproject.toml", PYTHON);
    dir.write("nested/uv.lock", UV);
    no_draft(&dir, "nested", 0);
}

#[test]
fn local_sources_warn_without_changing_the_draft_or_revealing_the_location() {
    for (manifest, original, local, lock, pins) in [
        (
            "pyproject.toml",
            PYTHON,
            format!(
                "{PYTHON}[tool.uv.sources]\nwidget=[{{index='canary'}}, {{path='../canary', marker='canary'}}]\nunrelated_canary={{path='/canary'}}"
            ),
            "uv.lock",
            UV,
        ),
        (
            "pyproject.toml",
            PYTHON,
            PYTHON.replace("['widget']", "['widget[extra] @ file:///canary.whl']"),
            "uv.lock",
            UV,
        ),
        (
            "Cargo.toml",
            RUST,
            RUST.replace(
                "widget='1'",
                "alias={package='widget',version='1',path='../canary'}",
            ),
            "Cargo.lock",
            CARGO,
        ),
    ] {
        let dir = project();
        dir.write(manifest, original);
        dir.write(lock, pins);
        let remote = preview(&dir, ".", 0);
        let draft = &remote["adoption"]["draft"];
        assert!(draft.is_object());
        assert_eq!(
            remote["adoption"]["bindings"]["local_packages"],
            serde_json::json!([])
        );
        dir.write(manifest, &local);
        let result = preview(&dir, ".", 0);
        assert_eq!(&result["adoption"]["draft"], draft);
        assert_eq!(
            result["adoption"]["bindings"]["local_packages"],
            serde_json::json!([{"manifest": manifest, "names": ["widget"]}])
        );
        assert_eq!(
            result["report"]["manifests"][0]["metadata"]["dependencies"][0]["local_source"],
            true
        );
        let text = String::from_utf8(dir.run(&["init", "--preview"], 0).stdout).unwrap();
        assert!(text.contains(&format!("{manifest}   widget")));
        assert!(text.contains("Collaborators may need separate access"));
        let inspect = String::from_utf8(dir.run(&["inspect"], 0).stdout).unwrap();
        assert!(inspect.contains("local source · location withheld"));
        assert!(!inspect.contains("canary"));
    }
}

#[test]
fn local_source_summary_deduplicates_reachable_packages_and_omits_unrelated_rows() {
    let dir = project();
    dir.write(
        "pyproject.toml",
        &format!(
            "{}[tool.uv.sources]\nread_er={{path='canary'}}",
            PYTHON.replace("widget", "Read.Er")
        ),
    );
    dir.write(
        "uv.lock",
        r#"
        [[package]]
        name="read-er"
        version="1"
        source={editable="../canary"}
        dependencies=[{name="child"}]
        [[package]]
        name="child"
        version="2"
        source={directory="canary"}
        [[package]]
        name="unrelated"
        version="1"
        source={path="canary.whl"}
    "#,
    );
    let result = preview(&dir, ".", 0);
    assert_eq!(
        result["adoption"]["bindings"]["local_packages"],
        serde_json::json!([{"manifest":"pyproject.toml","names":["child","Read.Er"]}])
    );
    dir.write(".slingy", "invalid canary");
    assert!(preview(&dir, ".", 6)["adoption"]["bindings"].is_null());
}

#[test]
fn text_limits_long_lists_but_json_retains_each_local_package() {
    let dir = project();
    let mut cargo = RUST.to_owned();
    for i in 0..7 {
        cargo.push_str(&format!("dep{i}={{path='../canary-{i}'}}\n"));
    }
    dir.write("Cargo.toml", &cargo);
    let result = preview(&dir, ".", 0);
    let names = &result["adoption"]["bindings"]["local_packages"][0]["names"];
    assert_eq!(names.as_array().unwrap().len(), 7);
    let text = String::from_utf8(dir.run(&["init", "--preview"], 0).stdout).unwrap();
    assert!(text.contains("dep0, dep1, dep2, dep3, dep4   +2 more"));
    assert!(!text.contains("dep5"));
}

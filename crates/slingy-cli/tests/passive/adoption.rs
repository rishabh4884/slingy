use super::*;

fn preview(dir: &Directory, args: &[&str], code: i32) -> Value {
    let mut json = vec!["--json"];
    json.extend_from_slice(args);
    let result = dir.json(&json, code);
    assert_eq!(result["action"], "init");
    let text = dir.run(args, code);
    let root = dir.0.file_name().unwrap().to_str().unwrap();
    for rendered in [
        result.to_string(),
        String::from_utf8(text.stdout).unwrap(),
        String::from_utf8(text.stderr).unwrap(),
    ] {
        assert!(!rendered.to_ascii_lowercase().contains("canary"));
        assert!(!rendered.contains(root));
    }
    if matches!(code, 0 | 6) {
        assert_eq!(result["preview"], true);
        assert!(result["report"].is_object() && result["adoption"].is_object());
        assert_eq!(result["outcome"], if code == 0 { "ok" } else { "invalid" });
    } else {
        assert!(result["report"].is_null() && result["adoption"].is_null());
        assert_eq!(result["outcome"], "error");
    }
    result
}

#[test]
fn redirected_init_and_unattended_registration_stop_before_inspection() {
    let dir = Directory::new();
    dir.write(".slingy", "canary-invalid");
    dir.write(".git/config", "canary-config");
    let before = snapshot(&dir.0);
    for args in [
        &["init"][..],
        &["init", "canary-missing"],
        &["init", "--offline", "--non-interactive"],
        &["init", "--", "--preview"],
    ] {
        let json = [&["--json"][..], args].concat();
        let result = dir.json(&json, 2);
        assert!(result["report"].is_null() && result["adoption"].is_null());
        assert!(
            result["message"]
                .as_str()
                .unwrap()
                .contains("init --preview")
        );
        let exit = if args.contains(&"--non-interactive") {
            2
        } else {
            4
        };
        let output = dir.run(args, exit);
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        assert!(output.stdout.is_empty());
        assert!(diagnostic.contains("init --preview") && !diagnostic.contains("canary"));
    }
    preview(&dir, &["init", "--preview", "--case", "canary"], 2);
    preview(&dir, &["init", "--preview", "canary-missing"], 3);
    preview(&dir, &["init", "--preview", ".git"], 3);
    assert_eq!(dir.json(&["init", "--help", "--json"], 0)["action"], "help");
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn resume_never_inspects_a_project_from_a_pipe_or_an_unattended_request() {
    let dir = Directory::new();
    dir.write(".slingy", "canary-invalid");
    dir.write(".git/config", "canary-config");
    let before = snapshot(&dir.0);
    for args in [
        &["init", "--resume"][..],
        &["init", "canary-missing", "--resume", "--offline"],
        &["init", "--resume", "--", "--preview"],
    ] {
        let output = dir.run(args, 4);
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        assert!(output.stdout.is_empty());
        assert!(diagnostic.contains("foreground terminal") && !diagnostic.contains("canary"));
        let json = dir.json(&[&["--json"][..], args].concat(), 2);
        assert_eq!(json["action"], "init");
        assert!(json["report"].is_null() && json["adoption"].is_null());
        assert!(!json.to_string().contains("canary"));
    }
    preview(&dir, &["init", "--resume", "--preview", "canary"], 2);
    preview(&dir, &["init", "--resume", "--non-interactive"], 2);
    let help = dir.json(&["init", "--resume", "--help", "--json"], 0);
    assert_eq!(help["action"], "help");
    assert!(help["message"].as_str().unwrap().contains("init --resume"));
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn an_empty_folder_needs_a_scope_review_only_when_enclosed() {
    let dir = Directory::new();
    let result = preview(&dir, &["init", "--preview"], 0);
    let adoption = &result["adoption"];
    let scope = &adoption["scope"];
    assert!(scope["git"].is_null() && scope["definition"].is_null());
    let enclosed = !scope["enclosing_git"].is_null() || !scope["enclosing_definition"].is_null();
    assert_eq!(
        adoption["definition_action"],
        if enclosed { "review_scope" } else { "missing" }
    );
    assert_eq!(adoption["bindings"]["private_inputs"], 0);
    assert_eq!(adoption["bindings"]["secrets"], 0);
    assert!(snapshot(&dir.0).is_empty());
}

#[test]
fn existing_definitions_and_local_work_survive_without_running_hooks_or_providers() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "demo"
        include "bindings.slingy"
        runtime py { using "python" version "3" }
        input sample { from "sample.bin" expose as "DATA" }
        task job { reading @sample or @full requesting @reader, @writer run @py "job.py" "canary-arg" }"#,
    );
    dir.write(
        "bindings.slingy",
        r#"module 1
        input full { from private "canary-data" expose as "DATA" }
        secret reader { from private "canary-reader" expose as "CANARY_READ" }
        secret writer { from private "canary-writer" expose as "CANARY_WRITE" }"#,
    );
    dir.write("sample.bin", "canary-sample");
    dir.write("job.py", "open('unexpected', 'w')");
    dir.write(".env", "KEY=canary-key");
    dir.write(".git/config", "[core]\nfsmonitor = ./runner\n");
    dir.write(".git/index", "canary-staging");
    dir.write(".git/objects/pack/pack-sample.idx", "canary-object");
    for path in ["git", "python", "runner", ".git/hooks/post-checkout"] {
        dir.write(path, "#!/bin/sh\necho started > unexpected\n");
        fs::set_permissions(dir.0.join(path), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let before = snapshot(&dir.0);
    let untouched = [
        ".git/config",
        ".git/index",
        ".git/objects/pack/pack-sample.idx",
        "sample.bin",
        ".env",
    ];
    let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
    for path in untouched {
        fs::File::open(dir.0.join(path))
            .unwrap()
            .set_times(times)
            .unwrap();
    }
    let result = preview(&dir, &["init", ".", "--preview"], 0);
    let adoption = &result["adoption"];
    assert_eq!(adoption["scope"]["git"], "directory");
    assert_eq!(adoption["scope"]["definition"], "file");
    assert_eq!(adoption["definition_action"], "preserve");
    assert_eq!(adoption["bindings"]["private_inputs"], 1);
    assert_eq!(adoption["bindings"]["secrets"], 2);
    assert_eq!(result["report"]["definitions"].as_array().unwrap().len(), 2);
    assert!(adoption.get("draft").is_none() && adoption.get("setup").is_none());
    assert_eq!(
        adoption["existing"],
        serde_json::json!({
            "project": "demo", "definitions": 2, "definition_writes": false,
            "private_writes": ["registry", "staging"], "main": "register_in_place_unverified",
            "git_writes": false, "network": false, "installs": false, "runs_project_code": false,
            "storage_selected": false, "approved": false
        })
    );
    let text = String::from_utf8(dir.run(&["init", "--preview"], 0).stdout).unwrap();
    assert!(text.contains("Keep all files in \"demo\" unchanged."));
    assert!(text.contains("index and objects stay unread") && !text.contains("packed refs"));
    assert!(text.contains("State folder") && text.contains("environment stays unverified"));
    assert!(!text.contains("Proposed .slingy") && !text.contains("Create .slingy"));
    for path in untouched {
        assert_eq!(
            fs::metadata(dir.0.join(path)).unwrap().accessed().unwrap(),
            std::time::UNIX_EPOCH,
            "{path}"
        );
    }
    assert!(
        dir.json(&["inspect", "--json"], 0)
            .get("adoption")
            .is_none()
    );
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn a_nested_or_redirected_existing_definition_stays_in_place_without_offering_setup() {
    for marker in [".git/config", "checkout/.git", ".slingy"] {
        let dir = Directory::new();
        dir.write(marker, "canary-outside");
        dir.write("checkout/.slingy", r#"slingy 1 project "reader""#);
        let before = snapshot(&dir.0);
        let args = ["init", "--preview", "checkout"];
        let result = preview(&dir, &args, 0);
        let adoption = &result["adoption"];
        assert_eq!(adoption["definition_action"], "preserve");
        assert!(adoption.get("existing").is_none() && adoption.get("setup").is_none());
        assert!(result.get("storage").is_none());
        let reason = adoption["existing_reason"].as_str().unwrap();
        let text = String::from_utf8(dir.run(&args, 0).stdout).unwrap();
        assert!(text.contains(reason) && !text.contains("If approved"));
        assert_eq!(snapshot(&dir.0), before);
    }
}

#[test]
fn only_nearest_parent_marker_metadata_crosses_the_selected_boundary() {
    let dir = Directory::new();
    dir.write(".git/config", "canary-config");
    dir.write(".slingy", "canary-outer");
    dir.write("canary-parent/.slingy", "invalid canary-parent");
    dir.write("canary-parent/pyproject.toml", "invalid canary-manifest");
    dir.write("canary-parent/--preview/main.py", "import selected");
    let before = snapshot(&dir.0);
    let result = preview(
        &dir,
        &[
            "--preview",
            "init",
            "--offline",
            "--non-interactive",
            "--",
            "canary-parent/--preview",
        ],
        0,
    );
    let adoption = &result["adoption"];
    let scope = &adoption["scope"];
    assert!(scope["git"].is_null() && scope["definition"].is_null());
    assert_eq!(
        scope["enclosing_git"],
        serde_json::json!({"levels_up": 2, "kind": "directory"})
    );
    assert_eq!(
        scope["enclosing_definition"],
        serde_json::json!({"levels_up": 1, "kind": "file"})
    );
    assert_eq!(adoption["definition_action"], "review_scope");
    assert_eq!(result["report"]["python"][0]["path"], "main.py");
    assert!(
        result["report"]["definitions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn a_git_file_is_only_a_marker_even_when_it_names_a_real_neighbour() {
    let dir = Directory::new();
    dir.write("--target/.git", "gitdir: ../canary-repo\n");
    dir.write("canary-repo/config", "canary-config");
    dir.write("canary-repo/.slingy", "invalid canary-project");
    dir.write("--target/sub/main.py", "pass");
    let before = snapshot(&dir.0);
    let local = preview(&dir, &["init", "--preview", "--", "--target"], 0);
    assert_eq!(local["adoption"]["scope"]["git"], "file");
    assert_eq!(local["adoption"]["definition_action"], "review_scope");
    assert_eq!(local["report"]["git_marker"], "file");
    let nested = preview(&dir, &["init", "--preview", "--", "--target/sub"], 0);
    assert_eq!(
        nested["adoption"]["scope"]["enclosing_git"],
        serde_json::json!({"levels_up": 1, "kind": "file"})
    );
    assert_eq!(nested["adoption"]["definition_action"], "review_scope");
    assert!(nested["report"]["git_marker"].is_null());
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn a_broken_definition_cannot_expose_an_input_through_manifest_discovery() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "demo"
        input data { from "pyproject.toml" expose as "DATA" }
        unfinished"#,
    );
    dir.write("pyproject.toml", "[project]\nname='canary-private'\n");
    let result = preview(&dir, &["init", "--preview"], 6);
    assert_eq!(result["adoption"]["definition_action"], "resolve_errors");
    assert_eq!(
        result["report"]["diagnostics"][0]["code"],
        "definition_syntax"
    );
    assert_eq!(result["report"]["diagnostics"][1]["code"], "metadata_scope");
    assert!(result["report"]["manifests"].as_array().unwrap().is_empty());
}

#[test]
fn invalid_or_inaccessible_definitions_never_suggest_a_replacement() {
    let dir = Directory::new();
    dir.write(".slingy", "slingy 1 project \"demo\"\ncanary-invalid {}");
    let invalid = preview(&dir, &["init", "--preview"], 6);
    assert_eq!(invalid["adoption"]["scope"]["definition"], "file");
    assert_eq!(invalid["adoption"]["definition_action"], "resolve_errors");
    assert!(invalid["adoption"]["bindings"].is_null());

    let other = Directory::new();
    other.write("canary-source", "slingy 1 project \"canary-project\"");
    let inaccessible = Directory::new();
    symlink(other.0.join("canary-source"), inaccessible.0.join(".git")).unwrap();
    let marker = preview(&inaccessible, &["init", "--preview"], 0);
    assert_eq!(marker["adoption"]["scope"]["git"], "unavailable");
    assert_eq!(marker["adoption"]["definition_action"], "review_scope");

    symlink(
        other.0.join("canary-source"),
        inaccessible.0.join(".slingy"),
    )
    .unwrap();
    let before = snapshot(&inaccessible.0);
    let denied = preview(&inaccessible, &["init", "--preview"], 6);
    let adoption = &denied["adoption"];
    assert_eq!(adoption["scope"]["definition"], "unavailable");
    assert_eq!(adoption["scope"]["git"], "unavailable");
    assert_eq!(adoption["definition_action"], "resolve_errors");
    assert!(adoption["bindings"].is_null());
    assert_eq!(snapshot(&inaccessible.0), before);

    let misplaced = Directory::new();
    misplaced.write(".slingy/inside", "canary-child");
    let result = preview(&misplaced, &["init", "--preview"], 6);
    assert_eq!(result["adoption"]["scope"]["definition"], "directory");
    assert_eq!(result["adoption"]["definition_action"], "resolve_errors");
}

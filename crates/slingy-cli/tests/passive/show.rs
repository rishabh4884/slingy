//! Exercise the public reader from a pipe. Source views intentionally include
//! literals. A structural view must never acquire them from those same files.
use super::{Directory, PermissionsExt, fs, snapshot, symlink};

const ROOT: &str = r#"slingy 1 project "example"
include "parts/job.slingy" # preserve this comment
include "parts/check.slingy"
settings local { "CANARY_NAME" = "canary-setting" }
secret token { from private "canary-binding" expose as "CANARY_SECRET" }
"#;
const TASK: &str = "task build {\r\n\t# } @ignore\r\n\tconfigured by @local requesting @token\r\n\trun @py \"launch.py\" \"canary-arg } # \\\"quoted\\\"\"\r\n}";

fn project() -> Directory {
    let dir = Directory::new();
    dir.write(".slingy", ROOT);
    dir.write(
        "parts/job.slingy",
        &format!("module 1\r\ninclude \"shared.slingy\"\r\n  {TASK} # trailing comment\r\n"),
    );
    dir.write(
        "parts/check.slingy",
        r#"module 1 include "shared.slingy"
check result { for @build expect metric "canary-subject" { minimum 1 } timeout 1s }"#,
    );
    dir.write(
        "shared.slingy",
        r#"module 1 # shared once
runtime py { using "cpython" version "3" }"#,
    );
    dir.write("unused.slingy", "this is not a module");
    dir.write("launch.py", "open('executed', 'w').close()\n");
    dir.write("cpython", "#!/bin/sh\necho launched > executed\n");
    fs::set_permissions(dir.0.join("cpython"), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn text(dir: &Directory, args: &[&str]) -> String {
    let output = dir.run(args, 0);
    assert!(output.stderr.is_empty());
    let plain = String::from_utf8(output.stdout).unwrap();
    assert!(!plain.contains('\x1b'));
    plain
}

#[test]
fn plain_root_does_not_need_a_valid_module_or_a_finished_document() {
    let dir = Directory::new();
    dir.run(&["show"], 3);
    let root = "slingy 1 project \"日本語\"\r\ninclude \"missing.slingy\"\r\n# \x1b[2J\u{202e}\r\ntask incomplete {";
    dir.write("sub/.slingy", root);
    let before = snapshot(&dir.0);
    assert_eq!(
        dir.run(&["show", "--raw", "sub"], 0).stdout,
        root.as_bytes()
    );
    let display = text(&dir, &["show", "sub"]);
    assert!(display.contains("日本語") && display.contains("task incomplete {"));
    assert!(!display.contains(['\r', '\u{202e}']));
    assert!(dir.run(&["show", "--expanded", "sub"], 6).stdout.is_empty());
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn focused_source_uses_the_parser_span_across_module_boundaries() {
    let dir = project();
    let before = snapshot(&dir.0);
    assert_eq!(text(&dir, &["show", "--raw"]), ROOT);
    let plain = text(&dir, &["show"]);
    assert!(plain.contains("include \"parts/job.slingy\""));
    assert!(!plain.contains("task build"));
    assert_eq!(text(&dir, &["show", "@build", "--raw"]), TASK);
    let focus = text(&dir, &["show", "@build", "."]);
    assert!(focus.contains(&TASK.replace("\r\n", "\n")));
    assert!(!focus.contains("trailing comment") && !focus.contains("canary-setting"));
    assert!(dir.run(&["show", "--raw", "@unknown"], 6).stdout.is_empty());
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn expanded_output_is_a_single_document_including_each_shared_module_once() {
    let dir = project();
    let before = snapshot(&dir.0);
    let expanded = text(&dir, &["show", "--expanded"]);
    for path in ["parts/job.slingy", "parts/check.slingy", "shared.slingy"] {
        assert_eq!(expanded.matches(&format!("# begin {path}")).count(), 1);
        assert_eq!(expanded.matches(&format!("# end {path}")).count(), 1);
    }
    assert_eq!(expanded.matches("runtime py").count(), 1);
    assert!(expanded.contains("# preserve this comment"));
    assert!(expanded.contains("# shared once"));
    assert!(!expanded.contains("module 1") && !expanded.contains("include \""));
    assert!(expanded.find("runtime py").unwrap() < expanded.find("task build").unwrap());
    assert!(expanded.find("task build").unwrap() < expanded.find("check result").unwrap());
    let flattened = Directory::new();
    flattened.write(".slingy", &expanded);
    flattened.run(&["validate"], 0);
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn tree_and_json_only_expose_structure_and_focus_filters() {
    let dir = project();
    let before = snapshot(&dir.0);
    let tree = text(&dir, &["show", "--tree"]);
    for label in [
        "task @build",
        "runtime @py",
        "check @result",
        "settings @local",
        "secret @token",
    ] {
        assert!(tree.contains(label), "{tree}");
    }
    assert!(!tree.to_lowercase().contains("canary") && !tree.contains("launch.py"));
    let focused = text(&dir, &["show", "--tree", "@py"]);
    assert!(focused.contains("runtime @py") && focused.contains("task @build"));
    assert!(!focused.contains("@token") && !focused.contains("@result"));
    for args in [&["show", "--json"][..], &["show", "@build", "--json"]] {
        let response = dir.json(args, 0);
        assert_eq!(response["action"], "show");
        assert_eq!(response["outcome"], "ok");
        assert!(!response.to_string().to_lowercase().contains("canary"));
        assert!(!response.to_string().contains("launch.py"));
        let items = response["declarations"].as_array().unwrap();
        assert_eq!(items.len(), if args.contains(&"@build") { 1 } else { 5 });
        for item in items {
            let fields = item.as_object().unwrap();
            assert_eq!(fields.len(), 4);
            for key in ["name", "kind", "origin", "references"] {
                assert!(fields.contains_key(key), "{item}");
            }
        }
        let build = items.iter().find(|item| item["name"] == "build").unwrap();
        assert_eq!(build["origin"]["file"], "parts/job.slingy");
        assert_eq!(build["origin"]["line"], 3);
        assert!(
            build["references"]
                .as_array()
                .unwrap()
                .iter()
                .any(|reference| reference["relation"] == "run" && reference["name"] == "py")
        );
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn unresolved_graphs_never_print_partial_expansions_or_private_literals() {
    let dir = project();
    dir.write("shared.slingy", "module 1 include \"parts/job.slingy\"");
    assert_eq!(text(&dir, &["show", "--raw"]), ROOT);
    for args in [
        &["show", "--expanded"][..],
        &["show", "--tree"],
        &["show", "@build"],
    ] {
        let output = dir.run(args, 6);
        assert!(output.stdout.is_empty());
        assert!(
            !String::from_utf8_lossy(&output.stderr)
                .to_lowercase()
                .contains("canary")
        );
    }
    let response = dir.json(&["show", "--json"], 6);
    assert!(!response.to_string().to_lowercase().contains("canary"));
}

#[test]
fn show_cannot_follow_root_or_module_symlinks_out_of_the_project() {
    let outside = Directory::new();
    outside.write("external.slingy", "module 1 # external-canary");
    let dir = Directory::new();
    symlink(outside.0.join("external.slingy"), dir.0.join(".slingy")).unwrap();
    assert!(dir.run(&["show", "--raw"], 3).stdout.is_empty());
    let dir = Directory::new();
    dir.write(
        ".slingy",
        "slingy 1 project \"test\" include \"linked.slingy\"",
    );
    symlink(
        outside.0.join("external.slingy"),
        dir.0.join("linked.slingy"),
    )
    .unwrap();
    let output = dir.run(&["show", "--expanded"], 6);
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("external-canary"));
}

#[test]
fn conflicting_source_views_are_usage_errors_even_without_a_project() {
    let dir = Directory::new();
    for args in [
        &["show", "--raw", "--json"][..],
        &["show", "--expanded", "--json"],
        &["show", "--expanded", "@build"],
    ] {
        if args.contains(&"--json") {
            assert_eq!(dir.json(args, 2)["action"], "show");
        } else {
            assert!(dir.run(args, 2).stdout.is_empty());
        }
    }
}

#[test]
fn a_definition_graph_is_readable_before_the_working_files_arrive() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "first"
runtime py { using "cpython" version "3" }
packages env { using "uv" into @py from "missing.toml" locked by "missing.lock" }
task report { using @env run @py "missing.py" }"#,
    );
    let before = snapshot(&dir.0);
    dir.run(&["validate"], 6);
    let tree = text(&dir, &["show", "--tree", "@report"]);
    assert!(tree.contains("packages @env") && tree.contains("runtime @py"));
    let response = dir.json(&["show", "--json", "@env"], 0);
    assert!(!response.to_string().contains("missing."));
    assert!(text(&dir, &["show", "@env"]).contains("missing.toml"));
    assert_eq!(snapshot(&dir.0), before);
}

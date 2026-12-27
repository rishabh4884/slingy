use super::*;

#[test]
fn declined_or_ambiguous_writes_never_create_files_or_register_main() {
    let dir = Directory::new();
    dir.write("canary.py", "print(42)\n");
    let before = snapshot(&dir.0);
    let write = ["draft", "canary.py", "--expect", "42", "--write"];
    for args in [
        &write[..],
        &["bag", "create", "canary"],
        &["bag", "check", "canary"],
        &["bag", "path", "canary"],
        &["bag", "path", "main"],
    ] {
        let output = dir.run(args, 4);
        assert!(output.stdout.is_empty());
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(message.contains("foreground terminal"));
        assert!(!message.contains("canary"));
    }
    for flag in ["--non-interactive", "--preview", "--write", "--json"] {
        let args = [&write[..], &[flag]].concat();
        let result = dir.run(&args, 2);
        assert!(!String::from_utf8_lossy(&result.stdout).contains("canary"));
        assert!(!String::from_utf8_lossy(&result.stderr).contains("canary"));
    }
    for args in [
        &["bag", "create", "canary", "--non-interactive"][..],
        &["bag", "path", "canary", "--non-interactive"],
        &["bag", "check", "canary", "--non-interactive"],
        &["bag", "path", "main", "--preview"],
        &["init", "--write"],
    ] {
        dir.run(args, 2);
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn bag_commands_reject_unsafe_names_and_invalid_modes_before_opening_main() {
    let dir = Directory::new();
    dir.write(".slingy", "slingy 1 project \"canary\"\n");
    let before = snapshot(&dir.0);
    for name in [
        "",
        "main",
        "Main",
        "../canary",
        "1canary",
        "canary/",
        "a b",
        "canary\n",
        "canaryλ",
        &"a".repeat(49),
    ] {
        let result = dir.json(&["bag", "create", name, "--preview", "--json"], 2);
        assert!(!result.to_string().contains("canary"));
    }
    for args in [
        &["bag", "--json"][..],
        &["bag", "create", "--json"],
        &["bag", "create", "canary", "--json"],
        &["bag", "path", "canary", "--json"],
        &["bag", "list", "canary", "--json"],
        &["bag", "diff", "main", "--json"],
        &["bag", "diff", "../canary", "--json"],
        &["bag", "diff", "--json"],
        &["bag", "check", "main", "--preview", "--json"],
        &["bag", "check", "canary", "--json"],
        &["bag", "check", "canary", "--fresh", "--preview", "--json"],
        &["bag", "diff", "canary", "extra", "--json"],
        &["bag", "create", "canary", "extra", "--preview", "--json"],
        &["bag", "list", "--write", "--json"],
        &["bag", "list", "--from", "canary", "--json"],
        &[
            "bag",
            "check",
            "test",
            "--from",
            "canary",
            "--preview",
            "--json",
        ],
        &[
            "bag",
            "create",
            "canary",
            "--from",
            "canary",
            "--preview",
            "--json",
        ],
        &[
            "bag",
            "create",
            "canary",
            "--from",
            "../canary",
            "--preview",
            "--json",
        ],
        &["bag", "create", "canary", "--from", "--preview", "--json"],
        &[
            "bag",
            "create",
            "canary",
            "--from",
            "first",
            "--from",
            "second",
            "--preview",
            "--json",
        ],
        &["inspect", "--from", "canary", "--json"],
    ] {
        assert!(!dir.json(args, 2).to_string().contains("canary"));
    }
    for args in [
        &["bag", "list", "--json"][..],
        &["bag", "diff", "canary", "--non-interactive", "--json"],
        &["bag", "check", "canary", "--preview", "--json"],
        &["bag", "create", "canary", "--preview", "--json"],
        &[
            "bag",
            "create",
            "other",
            "--from",
            "canary",
            "--preview",
            "--json",
        ],
    ] {
        let data = dir.json(args, 7);
        assert_eq!(data["action"], "bag");
        assert!(!data.to_string().contains("canary"));
    }
    assert_eq!(snapshot(&dir.0), before);
}

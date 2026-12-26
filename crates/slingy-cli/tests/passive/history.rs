use super::*;
use std::time::UNIX_EPOCH;

fn rejected(dir: &Directory, args: &[&str], code: i32) -> String {
    // A bad argument cannot hide a later request for machine-readable errors.
    let json = dir.json(&[args, &["--json"]].concat(), code);
    assert_eq!(json["action"], "history");
    assert_eq!(json["outcome"], "error");
    assert!(json.get("history").is_none() && json.get("report").is_none());
    let message = json["message"].as_str().unwrap();
    assert!(!message.is_empty());
    let output = dir.run(args, code);
    assert!(output.stdout.is_empty());
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    assert!(diagnostic.contains(message));
    for text in [json.to_string(), diagnostic] {
        assert!(!text.contains("canary"));
        assert!(!text.contains(dir.0.file_name().unwrap().to_str().unwrap()));
    }
    message.to_owned()
}

#[test]
fn history_requires_canonical_checkpoint_numbers_and_list_only_flags() {
    let dir = Directory::new();
    for number in [
        "0",
        "h1",
        "H",
        "H0",
        "H01",
        "H-1",
        "H+2",
        "H1\ncanary",
        "H9223372036854775808",
        "H18446744073709551616",
    ] {
        rejected(&dir, &["history", "show", number], 2);
    }
    for args in [
        &["history", "show"][..],
        &["history", "diff", "H1"],
        &["history", "diff", "H1", "canary"],
        &["history", "diff", "H1", "H2", "H3"],
        &["history", "show", "H1", "--expand"],
        &["history", "diff", "H1", "H2", "--through", "H3"],
        &["history", "--through"],
        &["history", "--through", "H0"],
        &["history", "--through", "H2", "--through", "H1"],
        &["history", "--case", "canary"],
        &["history", "--target", "canary"],
        &["history", "--resume"],
    ] {
        rejected(&dir, args, 2);
    }
    dir.json(&["inspect", "--expand", "--json"], 2);
    dir.json(&["init", "--preview", "--through", "H2", "--json"], 2);
    assert!(snapshot(&dir.0).is_empty());
}

#[test]
fn history_help_and_account_refusals_leave_the_checkout_and_home_untouched() {
    let dir = Directory::new();
    let files = [".slingy", ".git/index", ".env"];
    for file in files {
        dir.write(file, "canary-private");
    }
    let before = snapshot(&dir.0);
    for file in files {
        fs::File::open(dir.0.join(file))
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(UNIX_EPOCH))
            .unwrap();
    }
    let help = dir.json(&["history", "--help", "--json"], 0);
    assert_eq!(help["action"], "help");
    for syntax in ["history show", "history diff", "--through", "--expand"] {
        assert!(help["message"].as_str().unwrap().contains(syntax));
    }
    // Directory::run supplies an artificial HOME, separate from the account.
    // A redirected invocation must refuse it without asking for a terminal.
    for args in [
        &["history"][..],
        &["history", "--expand", "--through", "H1", "--offline"],
        &[
            "history",
            "show",
            "H9223372036854775807",
            "--non-interactive",
        ],
        &["history", "diff", "H3", "H4"],
    ] {
        assert!(rejected(&dir, args, 5).contains("account"));
    }
    for file in files {
        assert_eq!(
            fs::metadata(dir.0.join(file)).unwrap().accessed().unwrap(),
            UNIX_EPOCH
        );
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn history_rejects_git_redirection_before_selecting_private_storage() {
    let dir = Directory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_slingy"))
        .current_dir(&dir.0)
        .env_clear()
        .env("HOME", &dir.0)
        .env("PATH", &dir.0)
        .env("GIT_DIR", dir.0.join("canary-redirect"))
        .args(["history", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stderr.is_empty());
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["action"], "history");
    assert_eq!(json["changed"], false);
    assert!(json["message"].as_str().unwrap().contains("Git"));
    assert!(!json.to_string().contains("canary"));
    assert!(snapshot(&dir.0).is_empty());
}

use super::{Directory, snapshot};

const PROJECT: &str = r#"slingy 1 project "test"
runtime py { using "cpython" version "3" }
input rows { from "canary.bin" expose as "CANARY" access "read" }
task show { reading @rows run @py "canary.py" }
check result { for @show expect metric "stdout.bytes" { minimum 2 } timeout 5s }"#;

#[test]
fn preview_needs_no_account_and_never_executes_or_publishes_paths() {
    let dir = Directory::new();
    dir.write(".slingy", PROJECT);
    dir.write(
        "canary.py",
        "open('executed', 'w').close()\nprint('canary')\n",
    );
    dir.write("canary.bin", "private input");
    let before = snapshot(&dir.0);
    let preview = dir.json(
        &["run", "show", "--preview", "--non-interactive", "--json"],
        0,
    );
    assert_eq!(preview["preview"], true);
    assert_eq!(preview["task"], "show");
    assert_eq!(preview["has_input"], true);
    assert_eq!(preview["timeout_ms"], 5000);
    assert_eq!(preview["wheels"], 0);
    assert!(!preview.to_string().to_lowercase().contains("canary"));
    let human = dir.run(&["run", "--preview", "--fresh"], 0);
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(text.contains("stdout.bytes") && !text.to_lowercase().contains("canary"));
    for command in [
        &["run", "--json"][..],
        &["restore", "H1", "--json"],
        &["run", "--non-interactive", "--json"],
    ] {
        assert_eq!(dir.json(command, 2)["outcome"], "error");
    }
    dir.run(&["run"], 7);
    dir.run(&["restore", "H1"], 7);
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn unsupported_reviews_and_missing_wheels_stay_private() {
    let dir = Directory::new();
    dir.write(".slingy", PROJECT);
    dir.write("canary.py", "print('hello')\n");
    dir.write("canary.bin", "private input");
    let response = dir.json(&["run", "--preview", "--wheel", "secret.whl", "--json"], 7);
    assert_eq!(response["outcome"], "error");
    assert!(!response.to_string().contains("secret"));
    dir.write(
        ".slingy",
        &PROJECT.replace("stdout.bytes", "private.metric"),
    );
    let response = dir.json(&["run", "--preview", "--json"], 7);
    assert_eq!(response["outcome"], "error");
    assert!(!response.to_string().contains("private"));
}

#[test]
fn a_numeric_check_can_be_previewed_without_reading_input_or_printing_limits() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        &PROJECT
            .replace("stdout.bytes", "stdout.number")
            .replace("minimum 2", "minimum -123456.123 maximum 654321.321"),
    );
    dir.write("canary.py", "open('executed', 'w').close()\nprint(42)\n");
    dir.write("canary.bin", "hidden input");
    let before = snapshot(&dir.0);
    let human = String::from_utf8(dir.run(&["run", "--preview"], 0).stdout).unwrap();
    assert!(human.contains("stdout.number"));
    let preview = dir.json(&["run", "--preview", "--json"], 0);
    assert_eq!(preview["verified"], false);
    assert_eq!(preview["checks"][0]["status"], "unverified");
    let json = preview.to_string();
    assert!(!json.contains("stdout.number"));
    for hidden in [
        "123456.123",
        "654321.321",
        "hidden input",
        "canary",
        "executed",
    ] {
        assert!(!json.contains(hidden) && !human.contains(hidden));
    }
    assert_eq!(snapshot(&dir.0), before);
}

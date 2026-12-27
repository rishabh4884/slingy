use super::{Directory, json, project, snapshot};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

const SECOND: &str = "Alpha_Pkg-1-py3-none-any.whl";

fn fixture() -> (Directory, Directory) {
    let dir = project("");
    // Two different distribution spellings can coexist even on a
    // case-insensitive filesystem.
    for name in ["pyproject.toml", "uv.lock"] {
        let text = fs::read_to_string(dir.0.join(name)).unwrap();
        dir.write(name, &text.replace("alpha", "alpha_pkg"));
    }
    let library = Directory::new();
    // The sizes match the pins. None of these bytes are valid archives.
    for (name, size) in [
        ("beta-2-py3-none-any.whl", 23),
        (SECOND, 17),
        ("shared-3-py3-none-any.whl", 11),
    ] {
        library.write(name, &"x".repeat(size));
        fs::set_permissions(library.0.join(name), fs::Permissions::from_mode(0o600)).unwrap();
    }
    (dir, library)
}

#[test]
fn metadata_matches_follow_lock_order_and_leave_the_project_and_library_alone() {
    let (dir, library) = fixture();
    for decoy in [
        "canary.txt",
        "unused-4-py3-none-any.whl",
        "alpha_pkg-1-2-py3-none-any.whl",
        "alpha_pkg-1-py2-none-any.whl",
        "alpha_pkg-1.0-py3-none-any.whl",
        "nested/alpha.pkg-1-py3-none-any.whl",
    ] {
        library.write(decoy, "private");
    }
    let path = library.0.canonicalize().unwrap();
    let before = (snapshot(&dir.0), snapshot(&path));
    let relative = Path::new("..").join(path.file_name().unwrap());
    let mut args = vec![
        "run",
        "job",
        "--fresh",
        "--preview",
        "--non-interactive",
        "--wheel-dir",
        relative.to_str().unwrap(),
    ];
    let output = dir.run(&args, 0);
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Archive contents remain unverified") && text.contains("SHA-256"));
    assert!(!text.contains("slingy-cli-") && !text.contains(".whl"));
    assert!(text.contains("1. shared 3") && text.contains("2. alpha_pkg 1"));
    assert!(text.contains("3. beta 2") && !text.contains("unused"));
    args.push("--json");
    let preview = dir.json(&args, 0);
    assert_eq!(
        preview["wheel_directory"],
        json!({"matched": 3, "verified": false})
    );
    assert_eq!(preview["locked_bytes"], 51);
    assert_eq!(preview["wheels"], 3);
    assert_eq!(preview["wheel_reasons"][0]["required_by"], json!([2, 3]));
    let json = preview.to_string();
    assert_redacted(&json);
    assert!(!json.contains("shared") && !json.contains("unused") && !json.contains(".whl"));
    assert_eq!((snapshot(&dir.0), snapshot(&path)), before);
}

fn assert_redacted(text: &str) {
    let lower = text.to_ascii_lowercase();
    for hidden in ["slingy-cli-", "canary", "alpha", "beta", "py3-none-any"] {
        assert!(!lower.contains(hidden));
    }
}

fn rejected(dir: &Directory, path: &Path) -> String {
    let mut args = vec!["run", "--preview", "--wheel-dir", path.to_str().unwrap()];
    let output = dir.run(&args, 7);
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    args.push("--json");
    let response = dir.json(&args, 7);
    assert_eq!(response["outcome"], "error");
    let message = response["message"].as_str().unwrap();
    assert!(!message.is_empty() && stderr.contains(message));
    assert_redacted(&stderr);
    assert_redacted(&response.to_string());
    message.to_owned()
}

#[test]
fn missing_ambiguous_and_linked_files_are_reported_by_preview_number() {
    let (dir, library) = fixture();
    let path = library.0.canonicalize().unwrap();
    let nested = path.join("nested/alpha.pkg-1-py3-none-any.whl");
    fs::create_dir(path.join("nested")).unwrap();
    fs::copy(path.join(SECOND), &nested).unwrap();
    fs::rename(path.join(SECOND), path.join("canary.whl")).unwrap();
    let missing = rejected(&dir, &path);
    assert!(missing.contains("Wheel 2 is missing"));

    symlink("canary.whl", path.join(SECOND)).unwrap();
    let linked = rejected(&dir, &path);
    assert!(linked.contains("Wheel 2") && linked.contains("without links"));

    fs::rename(path.join("canary.whl"), path.join(SECOND)).unwrap();
    fs::rename(nested, path.join("alpha.pkg-1-py3-none-any.whl")).unwrap();
    let conflict = rejected(&dir, &path);
    assert!(conflict.contains("Wheel 2 has multiple"));

    // Wrong size cannot break a tie. Report every problem in lock order.
    library.write("alpha.pkg-1-py3-none-any.whl", "short");
    fs::remove_file(path.join("shared-3-py3-none-any.whl")).unwrap();
    library.write("beta-2-py3-none-any.whl", "short");
    let all = rejected(&dir, &path);
    let first = all.find("Wheel 1 is missing").unwrap();
    let second = all.find("Wheel 2 has multiple").unwrap();
    let third = all.find("Wheel 3 has a different size").unwrap();
    assert!(first < second && second < third);
}

#[test]
fn a_directory_link_cannot_stand_in_for_the_selected_library() {
    let (dir, library) = fixture();
    let other = Directory::new();
    let link = other.0.canonicalize().unwrap().join("canary-dir");
    symlink(library.0.canonicalize().unwrap(), &link).unwrap();
    rejected(&dir, &link);
}

#[test]
fn only_one_directory_is_accepted_for_a_run_with_locked_wheels() {
    let dir = Directory::new();
    for command in [
        &["run", "--wheel-dir"][..],
        &["run", "--wheel-dir", ""],
        &["run", "--wheel-dir", "canary", "--wheel-dir", "canary"],
        &["run", "--wheel-dir", "canary", "--wheel", "canary.whl"],
        &["run", "--wheel", "canary.whl", "--wheel-dir", "canary"],
        &["restore", "H1", "--wheel-dir", "canary"],
        &["plan", "--wheel-dir", "canary"],
    ] {
        let mut args = command.to_vec();
        args.extend(["--preview", "--json"]);
        let response = dir.json(&args, 2);
        assert!(!response.to_string().contains("canary"));
    }
    dir.write(
        ".slingy",
        r#"slingy 1 project "stdlib"
runtime py { using "cpython" version "3" }
task job { run @py "canary.py" }
check result { for @job expect metric "stdout.lines" { minimum 1 } timeout 5s }"#,
    );
    dir.write("canary.py", "print('done')\n");
    let library = Directory::new();
    let preview = dir.json(&["run", "--preview", "--json"], 0);
    assert_eq!(preview["wheels"], 0);
    assert!(preview.get("wheel_directory").is_none());
    rejected(&dir, &library.0.canonicalize().unwrap());
}

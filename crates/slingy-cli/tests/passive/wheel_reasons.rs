use super::{Directory, snapshot};
use serde_json::json;

#[path = "wheel_reasons/directory.rs"]
mod directory;

// The first lock entry is unrelated. The remaining entries have a different
// order from the manifest, and both direct dependencies need the same wheel.
fn project(marker: &str) -> Directory {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "preview"
runtime py { using "cpython" version "3" }
packages deps { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
task job { using @deps run @py "canary.py" }
check result { for @job expect metric "stdout.lines" { minimum 1 } timeout 5s }"#,
    );
    dir.write(
        "canary.py",
        "open('executed', 'w').close()\nprint('done')\n",
    );
    dir.write(
        "pyproject.toml",
        "project.dependencies=['beta==2','alpha==1']\n",
    );
    let mut lock = String::new();
    for (name, version, size, edge) in [
        ("unused", 4, 1000, None),
        ("shared", 3, 11, None),
        ("alpha", 1, 17, Some(marker)),
        ("beta", 2, 23, Some("")),
    ] {
        lock.push_str(&format!(
            "[[package]]\nname='{name}'\nversion='{version}'\n"
        ));
        if let Some(fields) = edge {
            lock.push_str(&format!("dependencies=[{{name='shared'{fields}}}]\n"));
        }
        let digest = version.to_string().repeat(64);
        lock.push_str(&format!(
            "wheels=[{{filename='{name}-{version}-py3-none-any.whl',size={size},hash='sha256:{digest}'}}]\n"
        ));
    }
    dir.write("uv.lock", &lock);
    dir
}

#[test]
fn preview_counts_a_shared_wheel_once_and_explains_both_parents_in_preview_order() {
    let dir = project("");
    let before = snapshot(&dir.0);
    // None of the supplied archives or their parent directory exists.
    let mut args = vec![
        "run",
        "job",
        "--preview",
        "--non-interactive",
        "--wheel",
        "canary/shared-3-py3-none-any.whl",
        "--wheel",
        "canary/alpha-1-py3-none-any.whl",
        "--wheel",
        "canary/beta-2-py3-none-any.whl",
    ];
    let output = dir.run(&args, 0);
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("51 bytes, from local files"));
    assert_eq!(text.matches("1. shared 3").count(), 1);
    assert!(text.contains("2. alpha 1") && text.contains("3. beta 2"));
    assert!(text.contains("required by alpha, beta"), "{text}");
    assert!(!text.contains("canary") && !text.contains("unused"));

    args.push("--json");
    let preview = dir.json(&args, 0);
    assert_eq!(preview["preview"], true);
    assert_eq!(preview["wheels"], 3);
    assert_eq!(preview["locked_bytes"], 51);
    assert_eq!(
        preview["wheel_reasons"],
        json!([
            {"direct": false, "required_by": [2, 3]},
            {"direct": true, "required_by": []},
            {"direct": true, "required_by": []}
        ])
    );
    let json = preview.to_string();
    for hidden in ["canary", "unused", "shared", "alpha", "beta", ".whl"] {
        assert!(!json.contains(hidden));
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn an_unconditional_second_parent_cannot_hide_a_marked_dependency() {
    let dir = project(r#", marker="sys_platform == 'canary-platform'""#);
    let before = snapshot(&dir.0);
    let output = dir.run(&["run", "--preview"], 7);
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.is_empty());
    let response = dir.json(&["run", "--preview", "--json"], 7);
    assert_eq!(response["outcome"], "error");
    assert!(response.get("wheel_reasons").is_none());
    let json = response.to_string();
    for hidden in ["canary", "sys_platform", "alpha", "beta", ".whl"] {
        assert!(!stderr.contains(hidden) && !json.contains(hidden));
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn lock_errors_identify_the_original_package_row_before_looking_for_local_wheels() {
    // The unrelated package is row 1. A second entry still counts when
    // its locator supplies no usable tags.
    for (original, replacement, row, reason, pin) in [
        ("size=11,", "", 2, "size", true),
        (
            "size=17,hash='sha256:",
            "size=17,hash='sha256:canary",
            3,
            "SHA-256",
            true,
        ),
        (
            "beta-2-py3-none-any",
            "beta-2-py2-none-any",
            4,
            "py3-none-any",
            false,
        ),
        (
            "wheels=[{filename='alpha-",
            "wheels=[{url='https://canary.invalid/private.whl'},{filename='alpha-",
            3,
            "multiple wheel entries",
            false,
        ),
    ] {
        let dir = project("");
        let lock = std::fs::read_to_string(dir.0.join("uv.lock")).unwrap();
        assert_eq!(lock.matches(original).count(), 1);
        dir.write("uv.lock", &lock.replace(original, replacement));
        let before = snapshot(&dir.0);
        let output = dir.run(&["run", "--preview"], 7);
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        let response = dir.json(
            &[
                "run",
                "--preview",
                "--wheel-dir",
                "canary-missing",
                "--json",
            ],
            7,
        );
        assert_eq!(response["outcome"], "error");
        assert!(response.get("wheel_directory").is_none());
        let message = response["message"].as_str().unwrap();
        assert!(stderr.contains(message));
        assert!(
            message.contains(&format!("Lock package #{row}")),
            "{message}"
        );
        assert!(
            message.contains(reason) && message.contains("slingy plan"),
            "{message}"
        );
        if pin {
            assert!(message.contains("wheel #1"), "{message}");
        }
        let json = response.to_string();
        for hidden in [
            "canary", "unused", "shared", "alpha", "beta", ".whl", "sha256:", "11111111",
            "33333333",
        ] {
            assert!(!stderr.contains(hidden) && !json.contains(hidden));
        }
        assert_eq!(snapshot(&dir.0), before);
    }
}

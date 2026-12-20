use super::*;

#[test]
fn doctor_explains_the_selected_plan_without_launching_probes() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        target server { os "linux" arch "x86_64" }
        target other { os "macos" arch "arm64" }
        runtime py { using "python" version "3" }
        packages deps { using "uv" into @py from "pyproject.toml" }
        input sample { from "sample.bin" expose as "INPUT" }
        input absent { from "missing.bin" expose as "INPUT" }
        secret auth { from private "canary-binding" expose as "KEY" }
        task job { using @deps reading @sample or @absent requesting @auth run @py "job.py" "canary-arg" }
        task unused { run @py "canary.py" }
        check score { for @job with @sample expect metric "value" { minimum 1 } timeout 1s }"#,
    );
    dir.write("pyproject.toml", "project.dependencies=['pkg']");
    dir.write("uv.lock", "package=[{name='pkg',version='1'}]");
    dir.write("sample.bin", "canary-data");
    dir.write("canary.py", "import canary");
    dir.write(
        "job.py",
        "import subprocess\nsubprocess.run(['encoder','canary-flag'])",
    );
    for command in ["git", "python", "python3", "uv", "encoder", "uname"] {
        dir.write(command, "#!/bin/sh\necho started > unexpected-probe\n");
        fs::set_permissions(dir.0.join(command), fs::Permissions::from_mode(0o700)).unwrap();
    }

    let before = snapshot(&dir.0);
    for (case, readiness) in [("sample", "review_required"), ("absent", "blocked")] {
        let mut args = [
            "doctor", "job", "--target", "server", "--case", case, "--json",
        ];
        let result = dir.json(&args, 0);
        assert_eq!(result["action"], "doctor");
        assert_eq!(result["outcome"], "ok");
        assert_eq!(result["readiness"], readiness);
        let diagnosis = &result["diagnosis"];
        assert_eq!(diagnosis["execution"], "inspection_only");
        assert_eq!(diagnosis["omitted"], 0);
        for key in ["os", "arch"] {
            assert!(!diagnosis["machine"][key].as_str().unwrap().is_empty());
        }
        assert!(matches!(
            diagnosis["platform_match"].as_str(),
            Some("different" | "same_family" | "unknown")
        ));
        let findings = diagnosis["findings"].as_array().unwrap();
        let has = |code: &str| findings.iter().any(|item| item["code"] == code);
        assert!(has("isolation_unavailable") && has("undeclared_tool"));
        assert_eq!(has("missing_check"), case == "absent");
        assert_eq!(has("unavailable_path"), case == "absent");
        for finding in findings {
            for key in ["detail", "next"] {
                assert!(!finding[key].as_str().unwrap().is_empty());
            }
        }
        let text = dir.run(&args[..6], 0);
        for output in [
            result.to_string(),
            String::from_utf8(text.stdout).unwrap(),
            String::from_utf8(text.stderr).unwrap(),
        ] {
            assert!(!output.contains("canary"));
        }
        args[0] = "plan";
        let plan = dir.json(&args, 0);
        for key in [
            "task",
            "case",
            "target",
            "report",
            "readiness",
            "blockers",
            "checks",
        ] {
            assert_eq!(result[key], plan[key], "{key}");
        }
        assert!(plan.get("diagnosis").is_none());
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn only_the_selected_case_and_task_need_their_private_bindings() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        packages deps { using "uv" into @py from "pyproject.toml" }
        input sample { from "sample.bin" expose as "CANARY_INPUT" }
        input full { from private "canary-data" expose as "CANARY_INPUT" }
        secret reader { from private "canary-reader" expose as "CANARY_READER" }
        secret writer { from private "canary-writer" expose as "CANARY_WRITER" }
        task preview { using @deps reading @sample or @full run @py "job.py" }
        task publish { reading @full requesting @reader, @writer run @py "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write("sample.bin", "canary");
    dir.write("pyproject.toml", "project.dependencies=['pkg']");
    dir.write(
        "uv.lock",
        "package=[{name='pkg',version='1',source={registry='https://example.invalid/simple'}}]",
    );
    let before = snapshot(&dir.0);
    for (task, case, private, secrets) in [
        ("preview", "sample", false, false),
        ("preview", "full", true, false),
        ("publish", "full", true, true),
    ] {
        let args = ["doctor", task, "--case", case, "--json"];
        let report = dir.json(&args, 0);
        assert_eq!(report["readiness"], "review_required");
        let issues = report["diagnosis"]["findings"].as_array().unwrap();
        let owners = |code: &str| {
            issues
                .iter()
                .filter(|item| item["code"] == code)
                .map(|item| item["component"].as_str().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            owners("private_input_unverified"),
            if private { vec!["full"] } else { vec![] }
        );
        assert_eq!(
            owners("secret_binding_unverified"),
            if secrets {
                vec!["reader", "writer"]
            } else {
                vec![]
            }
        );
        assert!(owners("local_package").is_empty());
        if task == "preview" {
            assert!(
                report["access"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["kind"] == "remote_package")
            );
        }
        let output = dir.run(&args[..4], 0);
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.contains("collaborators"), private);
        assert_eq!(text.contains("child processes"), secrets);
        assert!(output.stderr.is_empty());
        for rendered in [report.to_string(), text] {
            assert!(!rendered.to_ascii_lowercase().contains("canary"));
        }
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn doctor_rejects_bad_context_before_inspecting_task_metadata() {
    let dir = Directory::new();
    dir.json(&["doctor", "--json"], 6);
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3" }
        packages deps { using "uv" into @py from "pyproject.toml" }
        task work { using @deps run @py "job.py" }"#,
    );
    dir.write("pyproject.toml", "invalid canary");
    dir.write("job.py", "import canary");
    let before = snapshot(&dir.0);
    for (args, exit) in [
        (&["doctor", "--case", "--json"][..], 2),
        (&["doctor", "canary", "--json"], 3),
        (&["doctor", "work", "--case", "canary", "--json"], 3),
        (&["doctor", "work", "--target", "canary", "--json"], 3),
        (&["doctor", "work", "--json"], 6),
    ] {
        let result = dir.json(args, exit);
        assert!(!result.to_string().contains("canary"));
        assert!(result["diagnosis"].is_null());
        if exit == 6 {
            assert_eq!(
                result["report"]["diagnostics"][0]["code"],
                "manifest_syntax"
            );
        } else {
            assert!(result["report"].is_null());
        }
    }
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn wheel_diagnosis_distinguishes_missing_pins_unresolved_tags_and_no_match() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        target server { os "linux" arch "aarch64" }
        runtime py { using "python" version "3.12" }
        packages libs { using "uv" into @py from "pyproject.toml" }
        task job { using @libs run @py "job.py" }"#,
    );
    dir.write("job.py", "pass");
    dir.write(
        "pyproject.toml",
        "project.dependencies=['alpha','beta','gamma']",
    );
    dir.write(
        "uv.lock",
        r#"
        [[package]]
        name="alpha"
        version="1"
        source={registry="offline"}
        wheels=[{path="alpha-1-py3-none-any.whl"}]
        [[package]]
        name="beta"
        version="1"
        wheels=[{filename="unknown.whl"}]
        [[package]]
        name="gamma"
        version="1"
        wheels=[{filename="gamma-1-cp312-cp312-macosx_11_0_arm64.whl"}]"#,
    );
    let result = dir.json(&["doctor", "--json"], 0);
    let issues = result["diagnosis"]["findings"].as_array().unwrap();
    for (kind, package) in [
        ("wheel_digest_missing", "alpha"),
        ("wheel_unresolved", "beta"),
        ("no_matching_wheel", "gamma"),
        ("local_package", "local package source"),
    ] {
        let finding = issues.iter().find(|issue| issue["code"] == kind).unwrap();
        assert_eq!(finding["component"], "libs");
        assert!(finding["detail"].as_str().unwrap().contains(package));
    }
    let output = String::from_utf8(dir.run(&["doctor"], 0).stdout).unwrap();
    assert!(output.contains("alpha 1 #1 has no candidate wheel with a usable SHA-256 digest."));
    assert!(!output.contains("unknown.whl"));
}

#[test]
fn bounded_findings_preserve_the_full_plan_and_make_omissions_explicit() {
    let dir = Directory::new();
    dir.write(
        ".slingy",
        r#"slingy 1 project "test"
        runtime py { using "python" version "3.12" }
        input full { from private "local" expose as "DATA" }
        secret reader { from private "key" expose as "KEY" }
        task job { reading @full requesting @reader run @py "job.py" }"#,
    );
    let commands = (0..60)
        .map(|i| format!("subprocess.run(['tool{i}'])\n"))
        .collect::<String>();
    dir.write("job.py", &format!("import subprocess\n{commands}"));
    let result = dir.json(&["doctor", "--json"], 0);
    assert_eq!(
        result["diagnosis"]["findings"].as_array().unwrap().len(),
        48
    );
    assert_eq!(result["diagnosis"]["omitted"], 17);
    let findings = result["diagnosis"]["findings"].as_array().unwrap();
    for code in ["private_input_unverified", "secret_binding_unverified"] {
        assert!(findings.iter().any(|finding| finding["code"] == code));
    }
    assert_eq!(
        result["report"]["diagnostics"].as_array().unwrap().len(),
        60
    );
}

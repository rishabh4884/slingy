use super::{Plan, Project, Request};
use slingy_core::inspection::plan::{PythonRun, python_run, valid_input_name};

#[path = "python_run/chain.rs"]
mod chain;

const BASIC: &str = r#"slingy 1 project "test"
    runtime py { using "cpython" version "3" }
    task job { run @py "./job.py" }
    check result { for @job expect metric "stdout.lines" { minimum 1 } timeout 5s }"#;

const PACKAGES: &str =
    r#"packages deps { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }"#;

fn select(project: &Project) -> Result<(Plan, PythonRun), &'static str> {
    python_run(project, Request::default(), "linux", "x86_64")
}

fn basic() -> Project {
    let mut project = Project::new();
    project.files[0].1 = BASIC.into();
    project.files[3].1 = "print('Hello')".into();
    project
}

fn packaged() -> Project {
    let mut project = basic();
    project.files[0].1 = BASIC.replace("run @py", "using @deps run @py") + PACKAGES;
    project.files[1].1 = "project.dependencies=['pkg==1']\nproject.requires-python='>=3.10'".into();
    project.files[2].1 = "requires-python='<3.13'\n".to_owned()
        + &project.files[2].1.replace("hash=", "size=128,hash=");
    project.files[3].1 = "import pkg\nprint(pkg)".into();
    project
}

#[test]
fn minimal_script_has_exactly_the_same_review_and_measurements() {
    let mut project = basic();
    project.files[0].1.push_str(
        r#"check bytes { for @job expect metric "stdout.bytes" { maximum 100 } timeout 5s }
           check value { for @job expect metric "stdout.number" { minimum -1.5 maximum 1.5 } timeout 5s }"#,
    );
    let (plan, run) = select(&project).unwrap();
    assert_eq!(run.version, "3");
    assert_eq!(run.script, "job.py");
    assert!(run.input.is_none() && run.input_env.is_none() && run.wheels.is_empty());
    assert_eq!(plan.verification[0].stdout_metric(), Some("stdout.bytes"));
    assert_eq!(plan.verification[1].stdout_metric(), Some("stdout.lines"));
    assert_eq!(plan.verification[2].stdout_metric(), Some("stdout.number"));
    let runtime = &plan.python_runtimes[0];
    assert!(runtime.accepts_python("3.11.6"));
    for actual in ["3.11", "3.11.0rc1", "3.01.1", "3.11.0 ", "2.7.3", "4.0.0"] {
        assert!(!runtime.accepts_python(actual));
    }
    let (review, _) = project.review();
    assert_eq!(review.generation_evidence(), plan.generation_evidence());
}

#[test]
fn selected_input_is_private_and_unread_and_other_cases_stay_inactive() {
    let mut project = basic();
    project.files[0].1 = BASIC
        .replace("run @py", "reading @local or @hidden run @py")
        .replace("for @job", "for @job with @local")
        + r#"input local { from "data.bin" expose as "INPUT_CANARY" access "read" }
            input hidden { from private "unavailable" expose as "OTHER" }
            check skip { for @job with @hidden expect metric "other" { maximum 1 } timeout 1s }"#;
    project.files[3].1 = "import os\nprint(os.environ['INPUT_CANARY'])".into();
    let request = |case| Request {
        case: Some(case),
        ..Request::default()
    };
    assert!(select(&project).is_err());
    let (plan, run) = python_run(&project, request("local"), "linux", "x86_64").unwrap();
    assert_eq!(run.input.as_deref(), Some("data.bin"));
    assert_eq!(run.input_env.as_deref(), Some("INPUT_CANARY"));
    let debug = format!("{run:?}");
    assert!(
        !debug.contains("INPUT_CANARY") && !debug.contains("data.bin") && !debug.contains("job.py")
    );
    assert!(!format!("{plan:?}").contains("INPUT_CANARY"));
    assert!(python_run(&project, request("hidden"), "linux", "x86_64").is_err());
}

#[test]
fn reject_reserved_environment_names_and_private_bindings() {
    for name in [
        "",
        "2DATA",
        "A=B",
        "Data",
        "PATH",
        "HOME",
        "LANG",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "PYTHONPATH",
        "TMPDIR",
        "BASH_ENV",
        &"A".repeat(65),
    ] {
        assert!(!valid_input_name(name));
    }
    assert!(valid_input_name("_DATA_2"));
    for input in [
        r#"from private "private" expose as "DATA""#,
        r#"from "data.bin" expose as "PYTHONHOME""#,
    ] {
        let mut project = basic();
        project.files[0].1 = BASIC.replace("run @py", "reading @local run @py")
            + &format!("input local {{ {input} }}");
        assert!(select(&project).is_err());
    }
}

#[test]
fn unsupported_invocations_and_unmeasurable_checks_cannot_be_silently_dropped() {
    for invocation in [
        "",
        r#""-m" "job""#,
        r#""-c" "print(1)""#,
        r#""job.py" """#,
        r#""job.py" "canary-secret" "other""#,
        r#""../job.py""#,
        r#""--flag.py""#,
    ] {
        let mut project = basic();
        project.files[0].1 = BASIC.replace(r#""./job.py""#, invocation);
        assert!(!select(&project).unwrap_err().contains("canary"));
    }
    for definition in [
        BASIC.split("check result").next().unwrap().into(),
        BASIC.replace("stdout.lines", "canary-secret"),
        BASIC.replace("stdout.lines", "stdout.number.extra"),
        BASIC.replace(
            r#"metric "stdout.lines" { minimum 1 }"#,
            r#"http "stdout.number" { status 200 }"#,
        ),
        BASIC.to_owned()
            + r#"check other { for @job expect metric "elapsed" { minimum 0 } timeout 1s }"#,
        BASIC.replace("run @py", "configured by @mode run @py")
            + r#"settings mode { "MODE" = "x" }"#,
        BASIC.replace("run @py", "prefers @gpu run @py") + r#"hardware gpu { requires "gpu" }"#,
        BASIC.replace("run @py", "requesting @key run @py")
            + r#"secret key { from private "hidden" expose as "KEY" }"#,
        BASIC.replace("run @py", "using @helper run @py")
            + r#"tool helper { using "a" from "system" version "1" }"#,
        BASIC.replace("cpython", "node"),
        BASIC.replace(r#""3""#, r#""4""#),
    ] {
        let mut project = basic();
        project.files[0].1 = definition;
        assert!(!select(&project).unwrap_err().contains("canary"));
    }
    for script in [
        "import helper",
        "import subprocess\nsubprocess.run(['ls'])",
        "import importlib\nimportlib.import_module('pkg')",
        "print(",
    ] {
        let mut project = basic();
        project.files[3].1 = script.into();
        assert!(select(&project).is_err(), "{script}");
    }
}

#[test]
fn target_is_explicitly_checked_against_the_host() {
    let mut project = basic();
    project.files[0]
        .1
        .push_str(r#"target host { os "linux" arch "x86_64" }"#);
    select(&project).unwrap();
    assert!(python_run(&project, Request::default(), "macos", "x86_64").is_err());
    assert!(python_run(&project, Request::default(), "linux", "aarch64").is_err());
    project.files[0].1 = project.files[0].1.replace("arch", r#"abi "gnu" arch"#);
    assert!(select(&project).is_err());
}

#[test]
fn selected_wheels_are_in_lock_order_and_all_python_constraints_apply() {
    let mut project = packaged();
    project.files[1].1 = project.files[1]
        .1
        .replace("['pkg==1']", "['pkg==1','extra']");
    project.files[2].1 = format!(
        "requires-python='<3.13'\npackage=[{{name='unused'}},{{name='extra',version='1',wheels=[{{filename='extra-1-py3-none-any.whl',size=18,hash='sha256:{}'}}]}},{}",
        "b".repeat(64),
        project.files[2].1.split_once("package=[").unwrap().1
    );
    let (plan, run) = select(&project).unwrap();
    let keys = run.keys();
    assert_eq!(keys.len(), 2);
    assert_eq!(
        (keys[0].packages, keys[0].row, keys[0].wheel),
        ("deps", 2, 1)
    );
    assert_eq!(
        (keys[1].packages, keys[1].row, keys[1].wheel),
        ("deps", 3, 1)
    );
    let runtime = &plan.python_runtimes[0];
    assert!(runtime.accepts_python("3.10.0") && runtime.accepts_python("3.12.9"));
    assert!(!runtime.accepts_python("3.9.9") && !runtime.accepts_python("3.13.0"));
}

#[test]
fn unsupported_dependencies_and_incomplete_lock_evidence_block_the_entire_run() {
    select(&packaged()).unwrap();
    for (file, before, after) in [
        (0, r#"locked by "uv.lock""#, ""),
        (0, r#"using "uv""#, r#"using "pip""#),
        (1, "pkg==1", "pkg==2"),
        (1, "pkg==1", "pkg>=1"),
        (1, "pkg==1", "pkg[extra]"),
        (1, "pkg==1", "pkg; sys_platform == \"linux\""),
        (1, "pkg==1", "pkg @ https://invalid"),
        (1, "pkg==1", "pkg','missing"),
        (1, "pkg==1", "pkg','PKG"),
        (2, "size=128,", ""),
        (2, "size=128,", "size=0,"),
        (2, "sha256:", "sha1:"),
        (2, "py3-none-any", "cp311-cp311-linux_x86_64"),
        (2, "py3-none-any", "py3-none-linux_x86_64"),
        (2, "py3-none-any", "py2.py3-none-any"),
        (2, "pkg-1-", "different-1-"),
        (2, "package=[", "package=[{name='pkg'},"),
        (2, "wheels=[", "wheels=[{},"),
        (2, "wheels=", "dependencies=[{name='additional'}],wheels="),
    ] {
        let mut project = packaged();
        assert!(project.files[file].1.contains(before));
        project.files[file].1 = project.files[file].1.replace(before, after);
        assert!(select(&project).is_err(), "{before} to {after}");
    }
    let mut project = packaged();
    project.files.push(("pkg.py", "pass".into()));
    assert!(select(&project).is_err());
}

#[test]
fn imports_keep_case_and_module_paths_without_inferring_attribute_names() {
    let mut project = basic();
    project.files[3].1 = "from MainPart.api import method as other\nimport MainPart.api\nif False:\n    import lower\ndef later():\n    import Lower\n".into();
    let (_, run) = select(&project).unwrap();
    assert_eq!(run.import_modules, ["Lower", "MainPart.api", "lower"]);
    assert!(run.imports_at("MainPart", 1) && run.imports_at("MainPart.api", 2));
    assert!(run.imports_at("lower", 4) && run.imports_at("Lower", 6));
    assert!(!run.imports_at("Main", 1) && !run.imports_at("method", 1));
    assert!(!run.imports_at("lower", 6) && !run.imports_at("other", 1));
    assert!(!format!("{run:?}").contains("MainPart"));
}

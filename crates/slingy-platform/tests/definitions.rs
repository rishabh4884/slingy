//! Inspect small, disposable definition graphs through the real platform reader.
use slingy_core::inspection::{Action, Diagnostic, Entry, Report, Source, inspect};
use slingy_platform::Project;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new(directives: &str) -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "slingy-def-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let fixture = Self(dir);
        fixture.write(
            ".slingy",
            &format!("slingy 1 project \"test\"\n{directives}"),
        );
        fixture
    }

    fn write(&self, path: &str, contents: &str) {
        let file = self.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, contents).unwrap();
    }

    fn validate(&self) -> Report {
        inspect(&Project::open(&self.0).unwrap(), Action::Validate)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn error<'a>(report: &'a Report, code: &str) -> &'a Diagnostic {
    assert!(!report.is_valid());
    report
        .diagnostics
        .iter()
        .find(|d| d.code == code && d.severity == "error")
        .unwrap_or_else(|| panic!("expected {code}, got {:?}", report.diagnostics))
}

#[test]
fn diamond_uses_root_relative_paths_and_resolves_forward_references_once() {
    let files = Fixture::new(r#"include "left/.slingy" include "right.slingy""#);
    files.write(
        "left/.slingy",
        r#"module 1 include "base.slingy" task build { run @app }"#,
    );
    files.write(
        "right.slingy",
        r#"module 1 include "base.slingy" runtime app { using "x" version "1" }"#,
    );
    files.write(
        "base.slingy",
        r#"module 1 hardware cpu { requires "compute" }"#,
    );
    files.write("left/base.slingy", "must never be parsed");
    let report = files.validate();
    assert!(report.is_valid(), "{:?}", report.diagnostics);
    assert_eq!(report.definitions.len(), 4);
    assert_eq!(report.declarations.len(), 3);
    let task = report
        .declarations
        .iter()
        .find(|d| d.name == "build")
        .unwrap();
    assert_eq!(task.origin.file, "left/.slingy");
    assert_eq!(task.references[0].name, "app");
}

#[test]
fn reports_the_cycle_at_the_closing_edge() {
    let files = Fixture::new(r#"include "a.slingy""#);
    files.write("a.slingy", r#"module 1 include "b.slingy""#);
    files.write("b.slingy", "module 1\ninclude \"a.slingy\"");
    let report = files.validate();
    let cycle = error(&report, "include_cycle");
    assert_eq!(cycle.origin.file, "b.slingy");
    assert_eq!(cycle.origin.line, 2);
    assert!(cycle.message.contains("a.slingy -> b.slingy -> a.slingy"));
}

#[test]
fn distinguishes_unknown_names_from_wrong_reference_types() {
    let files = Fixture::new(
        r#"hardware chip { requires "compute" }
task job { using @missing run @chip }"#,
    );
    let report = files.validate();
    let unknown = error(&report, "unknown_reference");
    assert_eq!((unknown.origin.line, unknown.origin.column), (3, 18));
    assert!(unknown.message.contains("@missing"));
    let wrong = error(&report, "reference_type");
    assert_eq!((wrong.origin.line, wrong.origin.column), (3, 31));
    assert!(wrong.message.contains("@chip"));
}

#[test]
fn a_check_cannot_claim_an_input_outside_the_task() {
    let files = Fixture::new(
        r#"runtime app { using "x" version "1" }
input first { from private "one" expose as "INPUT" }
input second { from private "two" expose as "INPUT" }
task job { reading @first run @app }
check test { for @job with @second expect metric "score" { minimum 1 } timeout 2s }"#,
    );
    let report = files.validate();
    assert_eq!(error(&report, "invalid_case").origin.line, 6);
}

#[test]
fn rejects_escaping_aliased_and_non_definition_includes() {
    for path in [
        "/file.slingy",
        "../file.slingy",
        "./file.slingy",
        ".git/x.slingy",
        ".env",
    ] {
        let files = Fixture::new(&format!("include \"{path}\""));
        let report = files.validate();
        assert_eq!(error(&report, "include_path").origin.line, 2);
        assert_eq!(report.definitions, [".slingy"]);
    }
}

#[test]
fn two_spellings_of_one_include_never_succeed_silently() {
    let files = Fixture::new(r#"include "part.slingy" include "PART.slingy""#);
    files.write("part.slingy", "module 1");
    let report = files.validate();
    // Only case-insensitive volumes see the second name as an alias.
    let code = if files.0.join("PART.slingy").exists() {
        "include_alias"
    } else {
        "missing_definition"
    };
    error(&report, code);
    assert_eq!(report.definitions, [".slingy", "part.slingy"]);
}

#[test]
fn inspection_keeps_data_unread_and_private_values_out_of_the_report() {
    // Fail on attempted access, even if its result would be discarded later.
    struct Guard(Project);
    impl Source for Guard {
        fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
            assert!(matches!(path, ".slingy" | "pyproject.toml" | "Cargo.toml"));
            Source::read(&self.0, path, limit)
        }
        fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
            assert!(matches!(
                path,
                ".slingy" | "records" | "pyproject.toml" | "Cargo.toml"
            ));
            Source::identity(&self.0, path)
        }
        fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
            assert!(matches!(path, "records" | ".git"));
            Source::probe(&self.0, path)
        }
    }
    let files = Fixture::new(
        r#"runtime app { using "x" version "1" }
input local { from "records" expose as "IN" }
input other { from private "private-marker" expose as "IN" }
secret auth { from private "secret-marker" expose as "AUTH" }
task job { reading @local or @other requesting @auth run @app "argument-marker" }"#,
    );
    files.write("records", "data-marker");
    files.write(".env", "env-marker");
    let guarded = Guard(Project::open(&files.0).unwrap());
    for action in [Action::Validate, Action::Inspect] {
        let report = inspect(&guarded, action);
        assert!(report.is_valid());
        assert_eq!(report.declarations.iter().filter(|d| d.private).count(), 2);
        assert!(!format!("{report:?}").contains("-marker"));
    }
}

#[test]
fn declared_inputs_take_precedence_over_manifests_workspace_members_and_locks() {
    struct Guard(Project);
    impl Source for Guard {
        fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
            assert!(matches!(
                path,
                ".slingy" | "pyproject.toml" | "clean/pyproject.toml"
            ));
            Source::read(&self.0, path, limit)
        }
        fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
            // Simulate a case-insensitive volume and reject attempts to
            // descend into an input even while probing for a manifest.
            assert!(!path.starts_with("DATA/") && !path.starts_with("future/"));
            let path = if path == "DATA" { "data" } else { path };
            Source::identity(&self.0, path)
        }
        fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
            Source::probe(&self.0, path)
        }
    }
    let files = Fixture::new(
        r#"runtime py { using "python" version "3" }
        packages app { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
        input records { from "data" expose as "RECORDS" }
        input saved { from "uv.lock" expose as "SAVED" }
        input source { from "Cargo.toml" expose as "SOURCE" }
        input later { from "future" expose as "LATER" }"#,
    );
    files.write(
        "pyproject.toml",
        "[tool.uv.workspace]\nmembers=['DATA','future','clean']",
    );
    files.write("clean/pyproject.toml", "[project]\nname='allowed'");
    files.write("data/pyproject.toml", "invalid");
    files.write("uv.lock", "invalid");
    files.write("Cargo.toml", "invalid");
    let guard = Guard(Project::open(&files.0).unwrap());
    for action in [Action::Inspect, Action::Validate] {
        let report = inspect(&guard, action);
        assert!(report.is_valid(), "{:?}", report.diagnostics);
        assert_eq!(report.manifests.len(), 2);
        assert!(report.manifests.iter().all(|m| m.lock.is_none()));
        assert_eq!(
            report.manifests[1].metadata.name.as_deref(),
            Some("allowed")
        );
        assert!(report.diagnostics.iter().any(|d| d.code == "missing_input"));
        let blocked = report
            .diagnostics
            .iter()
            .filter(|d| d.code == "metadata_input")
            .count();
        assert_eq!(blocked, if action == Action::Inspect { 4 } else { 3 });
    }
}

#[test]
fn failed_reads_spend_their_allowance_in_both_discovery_passes() {
    struct Guard(Project);
    impl Source for Guard {
        fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
            assert!(!path.starts_with('z'), "read after budget exhaustion");
            Source::read(&self.0, path, limit)
        }
        fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
            Source::identity(&self.0, path)
        }
        fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
            Source::probe(&self.0, path)
        }
    }
    let mut tasks = String::from(r#"runtime py { using "python" version "3" }"#);
    for name in ["a", "b", "c", "d", "e", "f", "g", "h", "z"] {
        tasks.push_str(&format!(r#" task {name} {{ run @py "{name}.py" }}"#));
    }
    let files = Fixture::new(&tasks);
    for name in ["a", "b", "c", "d", "e", "f", "g", "h", "z"] {
        fs::write(files.0.join(format!("{name}.py")), [0xff]).unwrap();
    }
    let guard = Guard(Project::open(&files.0).unwrap());
    let report = inspect(&guard, Action::Inspect);
    assert!(report.is_valid());
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.origin.file == "z.py" && d.message.contains("byte limit"))
    );

    let mut members = vec![];
    for index in 0..32 {
        let name = format!("a{index}");
        members.push(format!("'{name}'"));
        fs::create_dir(files.0.join(&name)).unwrap();
        fs::write(files.0.join(name).join("pyproject.toml"), [0xff]).unwrap();
    }
    members.push("'z'".into());
    files.write("z/pyproject.toml", "[project]");
    files.write(
        "pyproject.toml",
        &format!("[tool.uv.workspace]\nmembers=[{}]", members.join(",")),
    );
    let report = inspect(&guard, Action::Inspect);
    error(&report, "manifest_limit");
}

#[test]
fn never_reads_a_declared_input_as_python_source_even_through_an_alias() {
    struct Guard(Project);
    impl Source for Guard {
        fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
            assert!(!path.ends_with(".py"), "unexpected source read");
            Source::read(&self.0, path, limit)
        }
        fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
            // Simulate a case-insensitive filesystem on both CI platforms.
            Source::identity(&self.0, &path.to_ascii_lowercase())
        }
        fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
            Source::probe(&self.0, path)
        }
    }
    let files = Fixture::new(
        r#"runtime py { using "python" version "3" }
        input data { from "data" expose as "DATA" }
        input single { from "sample.py" expose as "SAMPLE" }
        task one { run @py "DATA/job.py" }
        task two { run @py "SAMPLE.py" }"#,
    );
    files.write("sample.py", "import hidden");
    files.write("data/job.py", "import hidden");
    let guarded = Guard(Project::open(&files.0).unwrap());
    let report = inspect(&guarded, Action::Inspect);
    assert!(report.is_valid());
    assert!(report.python.is_empty());
    assert_eq!(report.diagnostics.len(), 2);
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.message.contains("declared input"))
    );
}

mod planning {
    use super::{Entry, Fixture, Project, Source};
    use slingy_core::inspection::plan::{Request, plan};

    // Reject even an attempted read. A filtered report alone cannot show
    // whether planning opened unrelated source files before discarding them.
    struct Guard<'a> {
        project: Project,
        allowed: &'a [&'a str],
    }

    impl Source for Guard<'_> {
        fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
            assert!(
                path.ends_with(".slingy") || self.allowed.contains(&path),
                "out-of-scope read of {path}"
            );
            Source::read(&self.project, path, limit)
        }

        fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
            assert!(
                path.ends_with(".slingy") || !self.allowed.is_empty(),
                "premature lookup of {path}"
            );
            Source::identity(&self.project, path)
        }

        fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
            assert!(
                path.ends_with(".slingy") || !self.allowed.is_empty(),
                "premature probe of {path}"
            );
            Source::probe(&self.project, path)
        }
    }

    #[test]
    fn reads_only_the_selected_task_and_keeps_all_input_exclusions() {
        let files = Fixture::new(
            r#"include "tasks.slingy"
            runtime py { using "python" version "3" }
            packages app { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
            packages extra { using "uv" into @py from "other/pyproject.toml" }
            input selected { from "chosen" expose as "IN" }
            input alternative { from "alternative.py" expose as "IN" }
            input records { from "records" expose as "DATA" }"#,
        );
        files.write(
            "tasks.slingy",
            r#"module 1
            task a { using @app reading @selected or @alternative run @py "main.py" }
            task b { using @extra reading @records run @py "other.py" }"#,
        );
        files.write(
            "pyproject.toml",
            r#"
            [project]
            name = "app"
            [project.scripts]
            cmd = "unrelated:run"
            [project.gui-scripts]
            gui = "widget:run"
            [tool.uv.workspace]
            members = ["other"]"#,
        );
        files.write("uv.lock", "package = []");
        files.write("other/pyproject.toml", "[project]\nname='other'");
        files.write(
            "main.py",
            "import helper\nimport alternative\nimport records.payload",
        );
        files.write("helper.py", "import sys");
        files.write("chosen", "data");
        for path in [
            "alternative.py",
            "records/payload.py",
            "other.py",
            "unrelated.py",
            "widget.py",
        ] {
            files.write(path, "import hidden");
        }
        let guard = Guard {
            project: Project::open(&files.0).unwrap(),
            allowed: &["pyproject.toml", "uv.lock", "main.py", "helper.py"],
        };
        let (report, result) = plan(
            &guard,
            Request {
                task: Some("a"),
                case: Some("selected"),
                target: None,
            },
        )
        .unwrap();
        assert!(
            report.is_valid() && result.is_some(),
            "{:?}",
            report.diagnostics
        );
        assert_eq!(report.manifests.len(), 1);
        assert_eq!(report.manifests[0].path, "pyproject.toml");
        assert_eq!(report.manifests[0].lock.as_deref(), Some("uv.lock"));
        assert_eq!(report.python.len(), 2);
        assert!(report.python.iter().all(|file| file.tasks == ["a"]));
        assert_eq!(
            report
                .diagnostics
                .iter()
                .filter(|d| d.code == "python_local")
                .count(),
            2
        );
    }

    #[test]
    fn ambiguity_stops_before_any_task_file_lookup() {
        let files = Fixture::new(
            r#"
            runtime py { using "cpython" version "3" }
            target one { os "linux" arch "x86_64" }
            target two { os "linux" arch "aarch64" }
            packages app { using "uv" into @py from "pyproject.toml" }
            input x { from "x" expose as "IN" }
            input y { from "y" expose as "IN" }
            task a { using @app reading @x or @y run @py "main.py" }
            task b { run @py "other.py" }"#,
        );
        let guard = Guard {
            project: Project::open(&files.0).unwrap(),
            allowed: &[],
        };
        for (task, case) in [(None, None), (Some("a"), None), (Some("a"), Some("x"))] {
            assert!(
                plan(
                    &guard,
                    Request {
                        task,
                        case,
                        target: None
                    }
                )
                .is_err()
            );
        }
    }

    #[test]
    fn selects_the_task_before_applying_the_entry_point_limit() {
        let mut definitions = String::from(r#"runtime py { using "python" version "3" }"#);
        for i in 0..257 {
            definitions.push_str(&format!(r#" task a{i} {{ run @py "other.py" }}"#));
        }
        definitions.push_str(r#" task z { run @py "chosen.py" }"#);
        let files = Fixture::new(&definitions);
        files.write("chosen.py", "import sys");
        files.write("other.py", "import unrelated");
        let guard = Guard {
            project: Project::open(&files.0).unwrap(),
            allowed: &["chosen.py"],
        };
        let (report, result) = plan(
            &guard,
            Request {
                task: Some("z"),
                case: None,
                target: None,
            },
        )
        .unwrap();
        assert!(
            report.is_valid() && result.is_some(),
            "{:?}",
            report.diagnostics
        );
        assert_eq!(report.python.len(), 1);
        assert_eq!(report.python[0].path, "chosen.py");
        assert_eq!(report.python[0].tasks, ["z"]);
    }

    #[test]
    fn selected_workspace_members_inherit_the_parent_lock_unless_overridden() {
        let files = Fixture::new(
            r#"runtime py { using "python" version "3" }
            packages workspace { using "uv" into @py from "pyproject.toml" locked by "shared/uv.lock" }
            packages child { using "uv" into @py from "child/pyproject.toml" }
            packages custom { using "uv" into @py from "custom/pyproject.toml" locked by "fixed/uv.lock" }
            task job { using @workspace, @child, @custom run @py "job.py" }"#,
        );
        files.write("job.py", "pass");
        files.write(
            "pyproject.toml",
            "[tool.uv.workspace]\nmembers=['child','custom','unused']",
        );
        for name in ["child", "custom", "unused"] {
            files.write(
                &format!("{name}/pyproject.toml"),
                "[project]\ndependencies=['dep']",
            );
        }
        files.write("shared/uv.lock", "package=[{name='dep', version='1'}]");
        files.write("fixed/uv.lock", "package=[{name='dep', version='2'}]");
        files.write("child/uv.lock", "invalid");
        let guard = Guard {
            project: Project::open(&files.0).unwrap(),
            allowed: &[
                "pyproject.toml",
                "child/pyproject.toml",
                "custom/pyproject.toml",
                "shared/uv.lock",
                "fixed/uv.lock",
                "job.py",
            ],
        };
        let (report, result) = plan(&guard, Request::default()).unwrap();
        assert!(result.unwrap().blockers.is_empty());
        assert_eq!(report.manifests.len(), 3);
        for (path, lock, version) in [
            ("child/pyproject.toml", "shared/uv.lock", "1"),
            ("custom/pyproject.toml", "fixed/uv.lock", "2"),
        ] {
            let member = report.manifests.iter().find(|m| m.path == path).unwrap();
            assert_eq!(member.lock.as_deref(), Some(lock));
            assert_eq!(member.metadata.dependencies[0].locked, [version]);
        }
    }

    #[test]
    fn unavailable_explicit_locks_stay_blockers_without_falling_back_to_siblings() {
        use slingy_core::inspection::plan::Readiness;
        use std::os::unix::fs::symlink;

        for link in [true, false] {
            let files = Fixture::new(
                r#"runtime rust { using "rust" version "1" }
                packages workspace { using "cargo" into @rust from "Cargo.toml" locked by "shared/Cargo.lock" }
                packages child { using "cargo" into @rust from "child/Cargo.toml" }
                task job { using @workspace, @child run @rust }"#,
            );
            files.write("Cargo.toml", "[workspace]\nmembers=['child']");
            files.write(
                "child/Cargo.toml",
                "[package]\nname='child'\n[dependencies]\ndep='1'",
            );
            files.write("Cargo.lock", "package=[{name='dep', version='1'}]");
            files.write("child/Cargo.lock", "package=[{name='dep', version='2'}]");
            std::fs::create_dir(files.0.join("shared")).unwrap();
            let path = files.0.join("shared/Cargo.lock");
            if link {
                symlink("../Cargo.lock", path).unwrap();
            } else {
                std::fs::create_dir(path).unwrap();
            }
            let guard = Guard {
                project: Project::open(&files.0).unwrap(),
                allowed: &["Cargo.toml", "child/Cargo.toml"],
            };
            let (report, result) = plan(&guard, Request::default()).unwrap();
            assert!(report.is_valid(), "{:?}", report.diagnostics);
            let result = result.unwrap();
            assert_eq!(result.readiness, Readiness::Blocked);
            assert_eq!(result.blockers.len(), 1);
            assert_eq!(
                result.blockers[0].path.as_deref(),
                Some("shared/Cargo.lock")
            );
            assert_eq!(report.manifests.len(), 2);
            assert!(report.manifests.iter().all(|m| m.lock.is_none()));
        }
    }
}

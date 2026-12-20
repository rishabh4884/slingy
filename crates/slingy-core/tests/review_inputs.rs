use slingy_core::inspection::adoption::{self, MarkerKind, Scope};
use slingy_core::inspection::plan::{Area, InputComparison, Plan, Request, plan};
use slingy_core::inspection::{Entry, Source};
use std::cell::Cell;

#[path = "review_inputs/verification.rs"]
mod verification;

struct Project {
    files: Vec<(&'static str, String)>,
    calls: Cell<usize>,
    unreadable: Option<&'static str>,
    protected: Option<&'static str>,
}

impl Project {
    fn new() -> Self {
        let definition = r#"slingy 1 project "test"
            runtime py { using "cpython" version "3.12" }
            packages deps { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
            input data { from "data.bin" expose as "DATA" }
            settings options { "MODE" = "canary-light" }
            task job {
                using @deps reading @data configured by @options
                run @py "job.py" "canary-alpha"
            }"#;
        let lock = format!(
            "package=[{{name='pkg',version='1',wheels=[{{filename='pkg-1-py3-none-any.whl',hash='sha256:{}'}}]}}]",
            "a".repeat(64)
        );
        Self {
            files: vec![
                (".slingy", definition.into()),
                ("pyproject.toml", "project.dependencies=['pkg']".into()),
                ("uv.lock", lock),
                ("job.py", "import helper".into()),
                ("helper.py", "value = 'canary-blue'".into()),
                ("data.bin", "canary-data".into()),
                ("unused.py", "canary-unused".into()),
            ],
            calls: Cell::new(0),
            unreadable: None,
            protected: None,
        }
    }

    fn review(&self) -> (Plan, String) {
        let (report, plan) = plan(self, Request::default()).unwrap();
        assert!(report.is_valid());
        let plan = plan.unwrap();
        let json = serde_json::to_string(&(&report, &plan)).unwrap();
        for output in [&json, &format!("{report:?} {plan:?}")] {
            assert!(!output.contains("canary"));
            assert!(!output.contains(&"a".repeat(64)));
            assert!(!output.contains(&"b".repeat(64)));
        }
        (plan, json)
    }

    fn position(&self, path: &str) -> Option<usize> {
        self.calls.set(self.calls.get() + 1);
        assert_ne!(path, "unused.py");
        self.files.iter().position(|(name, _)| *name == path)
    }
}

impl Source for Project {
    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
        assert_ne!(path, "data.bin", "input contents must stay unread");
        assert_ne!(Some(path), self.protected);
        if self.unreadable == Some(path) {
            return Err("read failed".into());
        }
        Ok(self.position(path).map(|i| {
            let text = &self.files[i].1;
            assert!(text.len() <= limit);
            text.clone()
        }))
    }

    fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
        // Editing bytes in place leaves the file's identity unchanged.
        Ok(self.position(path).map(|i| (1, i as u64 + 1)))
    }

    fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
        Ok(self.position(path).map(|_| Entry::File))
    }
}

#[test]
fn compare_only_observations_even_when_the_public_review_does_not_change() {
    use InputComparison::{Changed, SameObservations};

    let mut project = Project::new();
    let (original, json) = project.review();
    for (path, from, to, expected) in [
        (
            ".slingy",
            "canary-alpha",
            "canary-bravo",
            Changed(vec![Area::Definitions]),
        ),
        (
            ".slingy",
            "canary-light",
            "canary-heavy",
            Changed(vec![Area::Definitions]),
        ),
        (
            "uv.lock",
            "aaaaaaaa",
            "bbbbbbbb",
            Changed(vec![Area::Manifests]),
        ),
        ("helper.py", "blue", "pink", Changed(vec![Area::Python])),
        ("data.bin", "data", "file", SameObservations),
        ("unused.py", "unused", "ignore", SameObservations),
    ] {
        let index = project
            .files
            .iter()
            .position(|(name, _)| *name == path)
            .unwrap();
        let saved = project.files[index].1.clone();
        let edited = saved.replace(from, to);
        assert_ne!(saved, edited);
        assert_eq!(saved.len(), edited.len());
        project.files[index].1 = edited;
        let (new, new_json) = project.review();
        assert_eq!(json, new_json, "{path}");
        let calls = project.calls.get();
        assert_eq!(original.compare_inputs(&new), expected, "{path}");
        assert_eq!(new.compare_inputs(&original), expected, "{path}");
        assert_eq!(project.calls.get(), calls);
        project.files[index].1 = saved;
    }
}

#[test]
fn selection_changes_even_when_every_file_stays_the_same() {
    let mut project = Project::new();
    project.files[0].1.push_str(
        r#"
        target desk { os "macos" arch "arm64" }
        target host { os "linux" arch "x86_64" }"#,
    );
    let choose = |target| {
        plan(
            &project,
            Request {
                target: Some(target),
                ..Request::default()
            },
        )
        .unwrap()
        .1
        .unwrap()
    };
    let desk = choose("desk");
    let mut host = choose("host");
    assert_eq!(
        desk.compare_inputs(&choose("desk")),
        InputComparison::SameObservations
    );
    host.target.clone_from(&desk.target);
    assert_eq!(
        desk.compare_inputs(&host),
        InputComparison::Changed(vec![Area::Selection])
    );
}

#[test]
fn a_repeated_source_error_is_insufficient_for_comparison() {
    let mut project = Project::new();
    let (first, _) = project.review();
    project.unreadable = Some("helper.py");
    let (failed, _) = project.review();
    assert_eq!(first.compare_inputs(&failed), InputComparison::Incomplete);
    assert_eq!(failed.compare_inputs(&failed), InputComparison::Incomplete);
}

#[test]
fn a_new_data_declaration_prevents_reopening_a_former_source_file() {
    let mut project = Project::new();
    let (before, _) = project.review();
    project.files[0].1.push_str(
        r#"
        input additional { from "helper.py" expose as "MORE" }"#,
    );
    project.protected = Some("helper.py");
    let (after, _) = project.review();
    let InputComparison::Changed(areas) = before.compare_inputs(&after) else {
        panic!("review must change")
    };
    assert!(areas.contains(&Area::Definitions) && areas.contains(&Area::Python));
}

#[test]
fn adoption_rechecks_hidden_bytes_but_never_reopens_a_new_data_input() {
    let mut project = Project::new();
    let scope = Scope {
        git: None,
        definition: Some(MarkerKind::File),
        enclosing_git: None,
        enclosing_definition: None,
    };
    let first = adoption::review(&project, scope);
    assert!(first.0.is_valid());
    assert!(first.1.same_inputs(&adoption::review(&project, scope).1));
    project.files[0].1 = project.files[0].1.replace("canary-alpha", "canary-bravo");
    let edited = adoption::review(&project, scope);
    let json = serde_json::to_string(&first).unwrap();
    assert_eq!(json, serde_json::to_string(&edited).unwrap());
    assert!(!json.contains("canary"));
    assert!(!json.contains("observed"));
    assert!(!json.contains(&"a".repeat(64)));
    assert!(!first.1.same_inputs(&edited.1));

    project.unreadable = Some("helper.py");
    let failed = adoption::review(&project, scope);
    assert!(!failed.1.same_inputs(&failed.1));
    project.unreadable = None;
    project.files[0].1.push_str(
        r#"
        input additional { from "helper.py" expose as "MORE" }"#,
    );
    project.protected = Some("helper.py");
    let after = adoption::review(&project, scope);
    assert!(after.0.is_valid());
    let calls = project.calls.get();
    assert!(!edited.1.same_inputs(&after.1));
    assert_eq!(calls, project.calls.get());
}

#[test]
fn a_new_local_preference_is_observed_without_changing_the_manifest() {
    let mut project = Project::new();
    let (before, _) = project.review();
    project.files.push((".python-version", "3.12.2".into()));
    let (after, _) = project.review();
    assert_eq!(
        before.compare_inputs(&after),
        InputComparison::Changed(vec![Area::Preferences])
    );
}

use slingy_core::inspection::adoption::{self, DefinitionAction, MarkerKind, ParentMarker, Scope};
use slingy_core::inspection::plan::{
    Area, InputComparison, Plan, Request, WheelChoiceError, WheelKey, plan,
};
use slingy_core::inspection::{Entry, Source};
use std::cell::Cell;

#[path = "review_inputs/python_run.rs"]
mod python_run;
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
    let evidence = original.generation_evidence().unwrap();
    assert!(!json.contains(&serde_json::to_string(&evidence).unwrap()));
    assert!(!format!("{original:?}").contains(&format!("{evidence:?}")));
    assert_eq!(
        Project::new().review().0.generation_evidence(),
        Some(evidence)
    );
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
        assert_eq!(
            evidence == new.generation_evidence().unwrap(),
            expected == SameObservations,
            "{path}"
        );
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
    assert_ne!(
        desk.generation_evidence().unwrap(),
        host.generation_evidence().unwrap()
    );
    assert_eq!(
        desk.compare_inputs(&choose("desk")),
        InputComparison::SameObservations
    );
    host.target.clone_from(&desk.target);
    assert_eq!(host.generation_evidence(), None);
    assert_eq!(
        desk.compare_inputs(&host),
        InputComparison::Changed(vec![Area::Selection])
    );
}

#[test]
fn generation_identity_separates_cases_even_with_the_same_source() {
    let mut project = Project::new();
    let definition = &mut project.files[0].1;
    *definition = definition.replace("reading @data", "reading @data or @other");
    definition.push_str(r#" input other { from "data.bin" expose as "DATA" }"#);
    let choose = |case| {
        plan(
            &project,
            Request {
                case: Some(case),
                ..Request::default()
            },
        )
        .unwrap()
        .1
        .unwrap()
    };
    let a = choose("data");
    let mut b = choose("other");
    assert_ne!(
        a.generation_evidence().unwrap(),
        b.generation_evidence().unwrap()
    );
    b.case.clone_from(&a.case);
    assert_eq!(b.generation_evidence(), None);
}

#[test]
fn a_repeated_source_error_is_insufficient_for_comparison() {
    let mut project = Project::new();
    let (first, _) = project.review();
    project.unreadable = Some("helper.py");
    let (failed, _) = project.review();
    assert_eq!(failed.generation_evidence(), None);
    assert_eq!(first.compare_inputs(&failed), InputComparison::Incomplete);
    assert_eq!(failed.compare_inputs(&failed), InputComparison::Incomplete);
    let key = WheelKey {
        packages: "deps",
        row: 1,
        wheel: 1,
    };
    assert_eq!(
        failed.select_wheel(key, 3).unwrap_err(),
        WheelChoiceError::Incomplete
    );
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

const EXISTING: Scope = Scope {
    git: None,
    definition: Some(MarkerKind::File),
    enclosing_git: None,
    enclosing_definition: None,
};

#[test]
fn adoption_rechecks_hidden_bytes_but_never_reopens_a_new_data_input() {
    let mut project = Project::new();
    let scope = EXISTING;
    let first = adoption::review(&project, scope);
    assert!(first.0.is_valid());
    let again = adoption::review(&project, scope).1;
    assert!(first.1.same_inputs(&again));
    let fingerprint = first.1.existing_fingerprint(1).unwrap();
    assert_eq!(again.existing_fingerprint(1), Some(fingerprint));
    assert_ne!(first.1.existing_fingerprint(2).unwrap(), fingerprint);
    assert_eq!(first.1.existing_fingerprint(0), None);
    assert_eq!(first.1.draft_fingerprint(1), None);
    project.files[0].1 = project.files[0].1.replace("canary-alpha", "canary-bravo");
    let edited = adoption::review(&project, scope);
    let json = serde_json::to_string(&first).unwrap();
    assert_eq!(json, serde_json::to_string(&edited).unwrap());
    assert!(!json.contains("canary"));
    assert!(!json.contains("observed"));
    assert!(!json.contains(&"a".repeat(64)));
    assert!(!first.1.same_inputs(&edited.1));
    assert_ne!(edited.1.existing_fingerprint(1).unwrap(), fingerprint);

    project.unreadable = Some("helper.py");
    let failed = adoption::review(&project, scope);
    assert!(!failed.1.same_inputs(&failed.1));
    assert!(failed.1.existing.is_none());
    assert!(failed.1.existing_reason.is_some());
    assert_eq!(failed.1.existing_fingerprint(1), None);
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
fn existing_modules_are_kept_without_drafting_or_exporting_private_declarations() {
    let mut project = Project::new();
    project.files[0].1 = r#"slingy 1 project "Reader_1-v2.0" include "access.slingy""#.into();
    project.files.push((
        "access.slingy",
        r#"module 1
        input corpus { from private "canary-data" expose as "DATA" }
        secret token { from private "canary-key" expose as "KEY" }"#
            .into(),
    ));
    let (_, first) = adoption::review(&project, EXISTING);
    assert_eq!(first.definition_action, DefinitionAction::Preserve);
    let bindings = first.bindings.as_ref().unwrap();
    assert_eq!((bindings.private_inputs, bindings.secrets), (1, 1));
    let json = serde_json::to_value(&first).unwrap();
    assert_eq!(
        json["existing"],
        serde_json::json!({
            "project": "Reader_1-v2.0", "definitions": 2, "definition_writes": false,
            "private_writes": ["registry", "staging"], "main": "register_in_place_unverified",
            "git_writes": false, "network": false, "installs": false, "runs_project_code": false,
            "storage_selected": false, "approved": false
        })
    );
    for absent in ["draft", "draft_reason", "setup", "existing_reason"] {
        assert!(json.get(absent).is_none());
    }
    assert!(!format!("{first:?} {json}").contains("canary"));
    let module = &mut project.files.last_mut().unwrap().1;
    *module = module.replace("canary-key", "canary-new");
    let (_, edited) = adoption::review(&project, EXISTING);
    assert_eq!(json, serde_json::to_value(&edited).unwrap());
    assert_ne!(
        first.existing_fingerprint(7).unwrap(),
        edited.existing_fingerprint(7).unwrap()
    );
    project.files.pop();
    let (_, broken) = adoption::review(&project, EXISTING);
    assert_eq!(broken.definition_action, DefinitionAction::ResolveErrors);
    assert!(broken.existing.is_none() && broken.existing_reason.is_none());
    assert_eq!(broken.existing_fingerprint(7), None);
}

#[test]
fn preserving_a_definition_does_not_imply_a_safe_registration() {
    let mut project = Project::new();
    let parent = Some(ParentMarker {
        levels_up: 1,
        kind: MarkerKind::Directory,
    });
    for scope in [
        Scope {
            enclosing_git: parent,
            ..EXISTING
        },
        Scope {
            enclosing_definition: parent,
            ..EXISTING
        },
        Scope {
            git: Some(MarkerKind::File),
            ..EXISTING
        },
        Scope {
            git: Some(MarkerKind::Unavailable),
            ..EXISTING
        },
        // The outer controller reports a Git directory but inspection sees none.
        Scope {
            git: Some(MarkerKind::Directory),
            ..EXISTING
        },
    ] {
        let (_, review) = adoption::review(&project, scope);
        assert_eq!(review.definition_action, DefinitionAction::Preserve);
        assert!(review.existing.is_none() && review.existing_reason.is_some());
        assert_eq!(review.existing_fingerprint(1), None);
    }
    for name in ["two words", "._-", "private/canary", "ø", &"a".repeat(129)] {
        project.files[0].1 = format!(r#"slingy 1 project "{name}""#);
        let (_, review) = adoption::review(&project, EXISTING);
        assert_eq!(review.definition_action, DefinitionAction::Preserve);
        assert!(review.existing.is_none() && review.existing_reason.is_some());
        assert!(!format!("{review:?}").contains("canary"));
        assert_eq!(review.existing_fingerprint(1), None);
    }
    let name = "a".repeat(128);
    project.files[0].1 = format!(r#"slingy 1 project "{name}""#);
    let (_, accepted) = adoption::review(&project, EXISTING);
    assert_eq!(accepted.existing.unwrap().project, name);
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

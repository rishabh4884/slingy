use super::*;

fn inspect(manifest: &str, source: &str, lock: Option<&str>) -> Result<Native, NativeError> {
    let index = lock.map(|s| parse_lock(manifest, s)).transpose()?;
    inspect_with_lock(manifest, source, index.as_ref())
}

#[test]
fn python_tracks_groups_and_normalizes_names_without_choosing_a_version() {
    let source = r#"
        [project]
        name = "reader"
        requires-python = ">=3.11,<3.14"
        dependencies = ["Demo_.Pkg[extra] >=1; sys_platform == 'linux'", "other"]
        [project.optional-dependencies]
        docs = ["renderer"]
        [build-system]
        requires = ["backend==5"]
        [dependency-groups]
        dev = ["linter", {include-group = "tests"}]
        tests = ["tester"]
    "#;
    let lock = r#"
        version = 1
        package = [
            {name = "demo-pkg", version = "2.0"},
            {name = "demo-pkg", version = "1.7"},
            {name = "demo-pkg", version = "2.0"},
            {name = "indirect", version = "0.2"},
            {name = "reader", source = {editable = "."}},
        ]
    "#;
    let report = inspect("pyproject.toml", source, Some(lock)).unwrap();
    assert_eq!(report.name.as_deref(), Some("reader"));
    assert_eq!(report.runtime.as_deref(), Some("Python >=3.11,<3.14"));
    let deps = report.dependencies;
    assert_eq!(deps.len(), 6);
    assert_eq!(deps[0].name, "Demo_.Pkg");
    assert_eq!(deps[0].requirement.as_deref(), Some(">=1"));
    assert_eq!(deps[0].locked, ["1.7", "2.0"]);
    assert!(deps[1].locked.is_empty());
    assert_eq!(deps[2].group, "project.optional-dependencies.docs");
    assert_eq!(deps[3].group, "build-system.requires");
    assert_eq!(deps[4].group, "dependency-groups.dev");
    assert_eq!(deps[5].group, "dependency-groups.tests");
    assert!(report.notes.iter().any(|note| note.contains("markers")));
}

#[test]
fn python_scripts_share_module_roots_without_exposing_commands_or_attributes() {
    let source = r#"
        [project.scripts]
        canary = "pkg._CLI2:canary.run"
        other = "pkg.worker"
        [project.gui-scripts]
        launch = "pkg._CLI2 : start"
        tray = "app:main"
        [project.entry-points.plugins]
        extension = "other.module:start"
    "#;
    let report = inspect("pyproject.toml", source, None).unwrap();
    assert_eq!(report.python_modules, ["app", "pkg._CLI2", "pkg.worker"]);
    assert!(report.notes.is_empty());
    assert!(!format!("{report:?}").contains("canary"));
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("python_modules"));
    assert!(!json.contains("pkg._CLI2"));
}

#[test]
fn unsafe_python_targets_are_skipped_without_losing_valid_entries() {
    let source = r#"
        [project.scripts]
        good = "app:run"
        malformed = { path = "../canary" }
        traversal = "../canary:run"
        remote = "https://canary"
        empty = "app..canary:run"
        relative = ".canary:run"
        digit = "app.1canary:run"
        punctuation = "app-canary:run"
        expression = "canary:run()"
        extra = "canary:run [feature]"
        repeated = "canary:run:secret"
        missing = "canary:"
        unicode = "canary.é"
    "#;
    let report = inspect("pyproject.toml", source, None).unwrap();
    assert_eq!(report.python_modules, ["app"]);
    assert_eq!(report.notes.len(), 1);
    assert!(!format!("{report:?}").contains("canary"));
}

#[test]
fn python_script_limits_apply_across_both_tables() {
    assert!(python_module(&"a".repeat(256)));
    assert!(!python_module(&"a".repeat(257)));
    assert!(python_module(&format!("{}z", "a.".repeat(31))));
    assert!(!python_module(&format!("{}z", "a.".repeat(32))));
    let scripts = (0..256)
        .map(|i| format!("s{i} = 'app{i}:run'\n"))
        .collect::<String>();
    let source = format!("[project.scripts]\n{scripts}[project.gui-scripts]\nlast = 'extra:run'");
    let report = inspect("pyproject.toml", &source, None).unwrap();
    assert_eq!(report.python_modules.len(), 256);
    assert!(!report.python_modules.iter().any(|name| name == "extra"));
    assert!(report.notes.iter().any(|note| note.contains("256")));
}

#[test]
fn python_lock_lookup_can_find_undeclared_names_without_crossing_ecosystems() {
    let lock = "package = [{name='Demo-Pkg', version='1.0'}]";
    let index = parse_lock("pyproject.toml", lock).unwrap();
    assert!(index.python_versions("demo_pkg").unwrap().contains("1.0"));
    assert!(index.python_versions("other").is_none());
    let cargo = parse_lock("Cargo.toml", lock).unwrap();
    assert!(cargo.python_versions("Demo-Pkg").is_none());
}

#[test]
fn cargo_uses_package_names_for_lock_matching_and_keeps_section_scope() {
    let source = r#"
        [package]
        name = "reader"
        rust-version = "1.81"
        [dependencies]
        alias = { package = "actual", version = "^1", optional = true }
        [dev-dependencies]
        check.workspace = true
        [build-dependencies]
        helper = { path = "../local" }
        [target.'cfg(unix)'.dependencies]
        unix = "1"
        [workspace.dependencies]
        check = "4"
    "#;
    let lock = r#"
        [[package]]
        name = "actual"
        version = "1.2.3"
        [[package]]
        name = "Actual"
        version = "0.0.1"
    "#;
    let report = inspect("Cargo.toml", source, Some(lock)).unwrap();
    assert_eq!(report.name.as_deref(), Some("reader"));
    assert_eq!(report.runtime.as_deref(), Some("Rust >=1.81"));
    let deps = report.dependencies;
    assert_eq!(deps.len(), 5);
    assert_eq!(deps[0].name, "actual");
    assert_eq!(deps[0].requirement.as_deref(), Some("^1"));
    assert_eq!(deps[0].locked, ["1.2.3"]);
    assert_eq!(deps[1].group, "dev-dependencies");
    assert!(deps[1].requirement.is_none());
    assert_eq!(deps[2].group, "build-dependencies");
    assert_eq!(deps[3].group, "target.dependencies");
    assert_eq!(deps[4].group, "workspace.dependencies");
}

#[test]
fn workspace_members_are_local_names_only() {
    let members = r#"
        members = ["a", "skip/", "./crates/b", "a", "../private", "/private", "other/*", ".git"]
        exclude = ["./skip"]
    "#;
    for (file, section) in [
        ("Cargo.toml", "workspace"),
        ("pyproject.toml", "tool.uv.workspace"),
    ] {
        let source = format!("[{section}]\n{members}");
        let report = inspect(file, &source, None).unwrap();
        assert!(report.workspace_declared);
        assert_eq!(report.members, ["a", "crates/b"]);
        assert!(!report.notes.is_empty());
        assert!(!format!("{report:?}").contains("private"));
    }
}

#[test]
fn only_a_direct_package_requirement_supplies_the_rust_minimum() {
    let direct = "[package]\nname='app'\nrust-version=' 1.81 '";
    let report = inspect("Cargo.toml", direct, None).unwrap();
    assert_eq!(report.rust_minimum.as_deref(), Some("1.81"));
    assert_eq!(report.runtime.as_deref(), Some("Rust >=1.81"));
    assert!(!report.workspace_declared);

    let inherited = "[package]\nname='app'\nrust-version.workspace=true\nworkspace='../canary'";
    let report = inspect("Cargo.toml", inherited, None).unwrap();
    assert!(report.workspace_declared);
    assert!(report.rust_minimum.is_none());
    assert!(!format!("{report:?}").contains("canary"));

    let default = "[workspace.package]\nrust-version='1.80'";
    let report = inspect("Cargo.toml", default, None).unwrap();
    assert!(report.workspace_declared);
    assert!(report.rust_minimum.is_none());
    assert_eq!(
        report.runtime.as_deref(),
        Some("Rust >=1.80 (workspace default)")
    );
}

#[test]
fn cargo_recognises_inheritance_without_following_workspace_metadata() {
    for key in [
        "authors",
        "categories",
        "description",
        "documentation",
        "edition",
        "exclude",
        "homepage",
        "include",
        "keywords",
        "license",
        "license-file",
        "publish",
        "readme",
        "repository",
        "rust-version",
        "version",
    ] {
        let source = format!("[package]\nname='app'\n{key}.workspace=true");
        let report = inspect("Cargo.toml", &source, None).unwrap();
        assert!(report.workspace_declared, "{key}");
    }
    let local = r#"
        [package]
        name = "app"
        version = "0.1.0"
        repository = "https://canary.invalid"
        authors = ["canary"]
        publish = false
        description = "version.workspace = true"
        [package.metadata]
        workspace = true
        version.workspace = true
        [lints.rust]
        unsafe_code = "deny"
    "#;
    let report = inspect("Cargo.toml", local, None).unwrap();
    assert!(!report.workspace_declared);
    assert!(!format!("{report:?}").contains("canary"));
    assert!(!serde_json::to_string(&report).unwrap().contains("canary"));
}

#[test]
fn workspace_presence_survives_empty_and_unexpanded_members() {
    for (file, section) in [
        ("Cargo.toml", "workspace"),
        ("pyproject.toml", "tool.uv.workspace"),
    ] {
        for declarations in [
            "",
            "members=['packages/*']",
            "members=['app']\nexclude=['*']",
        ] {
            let source = format!("[{section}]\n{declarations}");
            let report = inspect(file, &source, None).unwrap();
            assert!(report.workspace_declared);
            assert!(report.members.is_empty());
        }
    }
}

#[test]
fn draft_signals_stay_private_and_require_a_versioned_lock_entry() {
    let python = "[project]\nname='app'\n[tool.uv]";
    let cargo = "[package]\nname='app'\nrust-version='1.80'";
    for (file, source) in [("pyproject.toml", python), ("Cargo.toml", cargo)] {
        for lock in [None, Some("package=[]")] {
            let report = inspect(file, source, lock).unwrap();
            assert!(!report.workspace_declared && !report.manager_ambiguous);
            assert!(!report.lock_populated);
        }
        let lock = "package=[{name='app', version='1.0.0'}]";
        let report = inspect(file, source, Some(lock)).unwrap();
        assert!(report.lock_populated);
        assert!(report.lock_names_project);
        let json = serde_json::to_value(&report).unwrap();
        for field in [
            "rust_minimum",
            "workspace_declared",
            "manager_ambiguous",
            "lock_populated",
            "lock_names_project",
        ] {
            assert!(json.get(field).is_none());
        }
    }
    let mixed = "[tool.uv]\n[tool.poetry]\nname='canary'";
    let lock = "package=[{name='app', source={editable='.'}}]";
    let report = inspect("pyproject.toml", mixed, Some(lock)).unwrap();
    assert!(report.manager_ambiguous);
    assert!(!report.lock_populated);
    assert!(!format!("{report:?}").contains("canary"));
}

#[test]
fn never_echo_url_sources_provider_metadata_or_markers() {
    let source = r#"
        [project]
        dependencies = ["ok @ https://user:canary@example.invalid/pkg", "pkg ; os_name=='canary'"]
        [tool.uv.sources]
        ok = { path = "../canary" }
    "#;
    let report = inspect("pyproject.toml", source, None).unwrap();
    assert_eq!(report.dependencies[0].name, "ok");
    assert!(report.dependencies[0].requirement.is_none());
    assert!(!serde_json::to_string(&report).unwrap().contains("canary"));
    let manifest = r#"
        [package]
        name = "demo"
        [dependencies]
        vendor = { git = "https://user:canary@example.invalid/pkg" }
    "#;
    let lock =
        r#"package = [{ name = "vendor", version = "2.3.4", source = "git+https://canary" }]"#;
    let report = inspect("Cargo.toml", manifest, Some(lock)).unwrap();
    assert!(!serde_json::to_string(&report).unwrap().contains("canary"));
}

#[test]
fn errors_do_not_embed_private_input() {
    for invalid in [
        "[project]\nname = 'canary",
        "project.name = 'canary/path'",
        "project.requires-python = 'canary123'",
        "project.dependencies = ['bad @ canary', 3]",
        "project.dependencies = ['https://canary']",
        "project.dependencies = ['pkg==1@canary']",
        "project.name = 'a'\nproject.name = 'canary'",
    ] {
        let err = inspect("pyproject.toml", invalid, None).unwrap_err();
        assert!(!err.message.contains("canary"));
    }
    for invalid in [
        "package = 'canary'",
        "package = [{name='a',version='1.0/canary'}]",
    ] {
        let err = parse_lock("Cargo.toml", invalid).unwrap_err();
        assert!(!err.message.contains("canary"));
    }
}

#[test]
fn toml_errors_preserve_one_based_line_and_unicode_column() {
    let source = "[project]\r\ndependencies = ['café', 3]";
    let error = inspect("pyproject.toml", source, None).unwrap_err();
    assert_eq!((error.line, error.column), (2, 25));
    assert_eq!(error.message, "Invalid pyproject.toml metadata");

    let lock = "[[package]]\nname = 'a'\nversion = false";
    let error = parse_lock("Cargo.toml", lock).unwrap_err();
    assert_eq!((error.line, error.column), (3, 11));
    assert_eq!(error.message, "Invalid Cargo.lock metadata");
}

#[test]
fn errors_without_toml_spans_point_to_file_start() {
    let error = inspect("Cargo.toml", "[package]\nversion = '0.1.0'", None).unwrap_err();
    assert_eq!((error.line, error.column), (1, 1));
    assert!(error.message.contains("name"));
}

#[test]
fn native_bounds_and_lock_format_are_enforced() {
    assert!(inspect("pyproject.toml", &" ".repeat(MAX_MANIFEST_BYTES + 1), None).is_err());
    assert!(parse_lock("pyproject.toml", &" ".repeat(MAX_LOCK_BYTES + 1)).is_err());
    let lock = parse_lock("Cargo.toml", "package = []").unwrap();
    assert!(inspect_with_lock("pyproject.toml", "", Some(&lock)).is_err());
    let source = format!(
        "project.dependencies = [{}]",
        "'a',".repeat(MAX_DEPENDENCIES + 1)
    );
    assert!(inspect("pyproject.toml", &source, None).is_err());
}

#[test]
fn repeated_groups_cannot_expand_a_lock_unboundedly() {
    let versions = (0..129)
        .map(|n| format!("{{name='a',version='1.{n}'}},"))
        .collect::<String>();
    let lock = format!("package = [{versions}]");
    let manifest = format!("project.dependencies = [{}]", "'a',".repeat(129));
    let error = inspect("pyproject.toml", &manifest, Some(&lock)).unwrap_err();
    assert!(error.message.contains("lock matches"));
}

#[test]
fn static_only_metadata_is_usable_without_a_lock_or_runtime() {
    let source = "project.dynamic = ['dependencies']\ntool.uv.dev-dependencies = ['lint>=2']";
    let report = inspect("pyproject.toml", source, None).unwrap();
    assert_eq!(report.dependencies[0].name, "lint");
    assert!(report.dependencies[0].locked.is_empty());
    assert!(report.runtime.is_none());
    assert!(report.notes.iter().any(|note| note.contains("Dynamic")));
}

#[test]
fn trace_handles_versionless_local_rows_normalized_names_and_cycles_once() {
    let lock = r#"
        [[package]]
        name = "local-pkg"
        dependencies = [{name = "helper"}, {name = "Helper"}]
        [[package]]
        name = "helper"
        version = "2.1"
        wheels = [{size=1}]
        dependencies = [{name = "local_pkg"}]
    "#;
    let report = inspect(
        "pyproject.toml",
        "project.dependencies=['Local..Pkg']",
        Some(lock),
    )
    .unwrap();
    assert_eq!(report.lock_links.len(), 3);
    assert_eq!(report.lock_links[0].from.version, None);
    assert_eq!(report.lock_links[0].row, Some(2));
    assert_eq!(report.lock_links[2].row, Some(1));
    assert_eq!(report.releases.len(), 1);
    assert_eq!(report.releases[0].row, 2);
}

#[test]
fn a_pin_cannot_disambiguate_sources_and_missing_pins_never_fall_back() {
    let lock = r#"
        [[package]]
        name = "first"
        version = "1"
        dependencies = [
            {name="fork",version="2",source={registry="canary"}},
            {name="fork",version="3"},
            {name="absent"},
            {name="fork"},
        ]
        [[package]]
        name = "fork"
        version = "2"
        source = {registry="canary"}
        dependencies = [{name="unrelated"}]
        sdist = {size=1}
        [[package]]
        name = "fork"
        version = "2"
        source = {registry="other"}
        wheels = [{size=3}]
    "#;
    let report = inspect(
        "pyproject.toml",
        "project.dependencies=['first']",
        Some(lock),
    )
    .unwrap();
    use LinkStatus::{Ambiguous, Missing};
    let statuses: Vec<_> = report.lock_links.iter().map(|link| link.status).collect();
    assert_eq!(statuses, [Ambiguous, Missing, Missing, Ambiguous]);
    assert!(report.lock_links.iter().all(|link| link.row.is_none()));
    assert!(report.releases.is_empty());
    assert!(!serde_json::to_string(&report).unwrap().contains("canary"));
    let direct = inspect(
        "pyproject.toml",
        "project.dependencies=['fork']",
        Some(lock),
    )
    .unwrap();
    assert_eq!(direct.releases.len(), 2);
    assert_ne!(direct.releases[0].row, direct.releases[1].row);
    assert!(direct.lock_links.is_empty());
    assert!(
        direct
            .notes
            .iter()
            .any(|n| n.contains("multiple lock entries"))
    );
}

#[test]
fn edge_validation_does_not_echo_private_fields_or_confuse_cargo_dependency_strings() {
    for edge in [
        "{name='_canary'}",
        "{name='a',version='1/canary'}",
        "'canary'",
    ] {
        let input = format!("package = [{{name='root', version='1', dependencies=[{edge}]}}]");
        let error = parse_lock("pyproject.toml", &input).unwrap_err();
        assert!(!error.message.contains("canary"));
        assert!(parse_lock("Cargo.toml", &input).is_ok());
    }
}

#[test]
fn repeated_edges_spend_the_evidence_budget_even_when_they_are_cycles() {
    let lock = format!(
        "package = [{{name='a',version='1',dependencies=[{}]}}]",
        "{name='a'},".repeat(MAX_MATCHES)
    );
    let error = inspect("pyproject.toml", "project.dependencies=['a']", Some(&lock)).unwrap_err();
    assert!(error.message.contains("lock matches"));
}

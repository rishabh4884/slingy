use super::*;

#[cfg(target_os = "macos")]
const DEFAULT: (&str, &str) = (
    "macos_application_support",
    "Library/Application Support/Slingy/state",
);
#[cfg(target_os = "linux")]
const DEFAULT: (&str, &str) = ("linux_home", ".local/state/slingy");

fn private(path: &Path) {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
}

fn project() -> (Directory, PathBuf) {
    let dir = Directory::new();
    let home = dir.0.join("canary-home");
    private(&home.join("project"));
    dir.write(
        "canary-home/project/pyproject.toml",
        "[project]\nname='reader'\nrequires-python='>=3.11'\n",
    );
    dir.write(
        "canary-home/project/uv.lock",
        "version=1\n[[package]]\nname='reader'\nversion='1.0'\n",
    );
    (dir, home)
}

fn render(dir: &Directory, home: &Path, xdg: Option<&Path>, args: &[&str]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_slingy"));
    cmd.current_dir(dir.0.join("canary-home/project"))
        .env_clear()
        .env("HOME", home)
        .env("PATH", &dir.0);
    if let Some(path) = xdg {
        cmd.env("XDG_STATE_HOME", path);
    }
    let out = cmd.args(args).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        !text.contains("canary") && !text.contains(dir.0.file_name().unwrap().to_str().unwrap())
    );
    text
}

fn preview(dir: &Directory, home: &Path, xdg: Option<&Path>, source: &str, status: &str) {
    let before = snapshot(&dir.0);
    let json = render(dir, home, xdg, &["init", "--preview", "--json"]);
    let result: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        result["storage"],
        serde_json::json!({"source":source, "status":status})
    );
    assert_eq!(result["changed"], false);
    assert_eq!(result["adoption"]["setup"]["storage_selected"], false);
    assert_eq!(result["adoption"]["setup"]["approved"], false);
    let text = render(dir, home, xdg, &["init", "--preview"]);
    let note = match status {
        "needs_creation" => "create the private folders",
        "existing" => "Folders exist",
        "overlap" => "Overlaps this project",
        "unsafe" => "permissions",
        "incomplete" => "Registry folder missing",
        "unavailable" => "Could not inspect",
        "path_limit" => "shorter location",
        _ => panic!("missing text check for {status}"),
    };
    let folder = match source {
        "macos_application_support" => "~/Library/Application Support/Slingy/state",
        "xdg_state_home" => "$XDG_STATE_HOME/slingy",
        "linux_home" => "$HOME/.local/state/slingy",
        _ => panic!("missing folder for {source}"),
    };
    assert!(
        text.contains(&format!("State folder  {folder}")) && text.contains(note),
        "{text}"
    );
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn a_project_under_home_allows_separate_private_storage_without_creating_or_repairing_it() {
    let (dir, home) = project();
    let (source, path) = DEFAULT;
    let state = home.join(path);
    preview(&dir, &home, None, source, "needs_creation");
    private(&state);
    preview(&dir, &home, None, source, "incomplete");
    private(&state.join("registry"));
    preview(&dir, &home, None, source, "existing");
    preview(&dir, &home.join("project"), None, source, "overlap");
}

#[test]
fn an_unusable_home_is_reported_without_guessing_a_replacement() {
    let (dir, home) = project();
    let source = DEFAULT.0;
    preview(&dir, &home.join("missing"), None, source, "unavailable");
    preview(
        &dir,
        Path::new("canary-relative"),
        None,
        source,
        "unavailable",
    );
    let mut deep = home;
    for _ in 0..3 {
        deep.push("a".repeat(170));
    }
    private(&deep);
    preview(&dir, &deep, None, source, "path_limit");
}

#[test]
fn existing_storage_is_reported_without_opening_the_private_database() {
    let (dir, home) = project();
    let registry = home.join(DEFAULT.1).join("registry");
    private(&registry);
    let db = registry.join("registry.sqlite3");
    fs::write(&db, "canary-invalid-database").unwrap();
    fs::set_permissions(&db, fs::Permissions::from_mode(0o600)).unwrap();
    let before = snapshot(&dir.0);
    let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
    fs::File::open(&db).unwrap().set_times(times).unwrap();
    let json = render(&dir, &home, None, &["init", "--preview", "--json"]);
    let result: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(result["storage"]["status"], "existing");
    render(&dir, &home, None, &["init", "--preview"]);
    assert_eq!(
        fs::metadata(&db).unwrap().accessed().unwrap(),
        std::time::UNIX_EPOCH
    );
    assert_eq!(snapshot(&dir.0), before);
}

#[test]
fn a_link_or_broad_permissions_on_either_private_directory_are_unsafe() {
    let (dir, home) = project();
    let (source, path) = DEFAULT;
    let state = home.join(path);
    let target = dir.0.join("canary-target");
    private(&target.join("registry"));
    for folder in [&state, &state.join("registry")] {
        private(folder.parent().unwrap());
        symlink(&target, folder).unwrap();
        preview(&dir, &home, None, source, "unsafe");
        fs::remove_file(folder).unwrap();
        private(folder);
        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
        preview(&dir, &home, None, source, "unsafe");
        assert_eq!(
            fs::metadata(folder).unwrap().permissions().mode() & 0o777,
            0o755
        );
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn only_an_init_preview_with_a_registration_proposal_reports_storage() {
    let (dir, home) = project();
    let check = |args: &[&str]| {
        let before = snapshot(&dir.0);
        let json = render(&dir, &home, None, &[args, &["--json"]].concat());
        let result: Value = serde_json::from_str(&json).unwrap();
        assert!(result["adoption"]["draft"].is_null());
        assert!(result.get("storage").is_none());
        assert!(!render(&dir, &home, None, args).contains("State folder"));
        assert_eq!(snapshot(&dir.0), before);
    };
    check(&["inspect"]);
    fs::remove_file(home.join("project/uv.lock")).unwrap();
    check(&["init", "--preview"]);
    dir.write(
        "canary-home/project/.slingy",
        r#"slingy 1 project "reader"
        runtime app { using "runner" version "1" }
        task job { run @app }"#,
    );
    let before = snapshot(&dir.0);
    let json = render(&dir, &home, None, &["init", "--preview", "--json"]);
    let review: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(review["adoption"]["existing"]["project"], "reader");
    assert_eq!(review["storage"]["status"], "needs_creation");
    assert!(render(&dir, &home, None, &["init", "--preview"]).contains("State folder"));
    assert_eq!(snapshot(&dir.0), before);
    for args in [&["validate"][..], &["plan", "job"], &["doctor", "job"]] {
        check(args);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn only_an_absolute_xdg_state_home_overrides_the_home_fallback() {
    let (dir, home) = project();
    let xdg = dir.0.join("canary-xdg");
    preview(&dir, &home, Some(&xdg), "xdg_state_home", "unavailable");
    private(&xdg);
    preview(&dir, &home, Some(&xdg), "xdg_state_home", "needs_creation");
    private(&xdg.join("slingy/registry"));
    preview(&dir, &home, Some(&xdg), "xdg_state_home", "existing");
    for value in ["", "canary-relative"] {
        preview(
            &dir,
            &home,
            Some(Path::new(value)),
            "linux_home",
            "needs_creation",
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_ignores_xdg_state_home() {
    let (dir, home) = project();
    preview(
        &dir,
        &home,
        Some(&home.join("project")),
        DEFAULT.0,
        "needs_creation",
    );
}

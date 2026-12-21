use super::*;
use crate::tests::Fixture;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::Path;

fn private(path: &Path) {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
}

fn project(root: &Fixture) -> ProjectLocation {
    let path = root.0.join("work");
    private(&path);
    ProjectLocation::open(&path).unwrap()
}

#[test]
fn home_can_contain_the_project_in_a_separate_branch() {
    let root = Fixture::new();
    let checkout = project(&root);
    let xdg = Some(root.0.join("work"));
    let mac = destination(true, Some(root.0.clone()), xdg).preview(&checkout);
    assert_eq!(mac.source, Source::MacosApplicationSupport);
    assert_eq!(mac.status, Status::NeedsCreation);
    for xdg in [None, Some(PathBuf::new()), Some("work".into())] {
        let linux = destination(false, Some(root.0.clone()), xdg).preview(&checkout);
        assert_eq!(linux.source, Source::LinuxHome);
        assert_eq!(linux.status, Status::NeedsCreation);
    }
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
}

#[test]
fn home_must_be_available_and_absolute_when_required() {
    let root = Fixture::new();
    let checkout = project(&root);
    for macos in [false, true] {
        for home in [
            None,
            Some(PathBuf::new()),
            Some("work".into()),
            Some(root.0.join("missing")),
        ] {
            let result = destination(macos, home, None).preview(&checkout);
            assert_eq!(result.status, Status::Unavailable);
        }
    }
}

#[test]
fn an_absolute_xdg_base_must_exist_before_setup_can_create_its_child() {
    let root = Fixture::new();
    let checkout = project(&root);
    let base = root.0.join("xdg");
    let candidate = destination(false, Some(root.0.clone()), Some(base.clone()));
    let missing = candidate.preview(&checkout);
    assert_eq!(missing.source, Source::XdgStateHome);
    assert_eq!(missing.status, Status::Unavailable);
    assert!(!base.try_exists().unwrap());
    private(&base);
    assert_eq!(candidate.preview(&checkout).status, Status::NeedsCreation);
    assert!(!base.join("slingy").try_exists().unwrap());
}

#[test]
fn an_absolute_xdg_path_needs_neither_home_nor_unicode_conversion() {
    let root = Fixture::new();
    let checkout = project(&root);
    let xdg = root.0.join(OsString::from_vec(b"state-\xff".to_vec()));
    // APFS does not accept arbitrary bytes in a directory name.
    #[cfg(target_os = "linux")]
    private(&xdg.join("slingy/registry"));
    let candidate = destination(false, None, Some(xdg.clone()));
    assert_eq!(candidate.path, Some(selected_path(&xdg).join("slingy")));
    let preview = candidate.preview(&checkout);
    assert_eq!(preview.source, Source::XdgStateHome);
    #[cfg(target_os = "linux")]
    assert_eq!(preview.status, Status::Existing);
}

#[test]
fn overlap_is_checked_in_both_directions_before_any_creation() {
    let root = Fixture::new();
    let checkout = project(&root);
    let inside = destination(false, None, Some(root.0.join("work")));
    assert_eq!(inside.preview(&checkout).status, Status::Overlap);
    assert!(!root.0.join("work/slingy").try_exists().unwrap());
    private(&root.0.join("slingy/registry"));
    let nested = root.0.join("slingy/project");
    private(&nested);
    let checkout = ProjectLocation::open(&nested).unwrap();
    let above = destination(false, None, Some(root.0.clone()));
    assert_eq!(above.preview(&checkout).status, Status::Overlap);
}

#[test]
fn an_unsafe_xdg_base_never_silently_redirects_to_home() {
    let root = Fixture::new();
    let checkout = project(&root);
    let storage = root.0.join("storage");
    private(&storage);
    symlink(&storage, root.0.join("alias")).unwrap();
    let preview = |path| destination(false, Some(root.0.clone()), Some(path)).preview(&checkout);
    for path in ["missing/../storage", "alias"] {
        assert_eq!(preview(root.0.join(path)).status, Status::Unsafe);
    }
    private(&storage.join("trusted"));
    fs::set_permissions(&storage, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(preview(storage.join("trusted")).status, Status::Unsafe);
    assert_eq!(preview(storage).status, Status::Unsafe);
}

#[test]
fn enclosing_markers_exclude_other_projects_from_storage() {
    let root = Fixture::new();
    let checkout = project(&root);
    for marker in [".git", ".slingy"] {
        let base = root.0.join(format!("other-{marker}"));
        let xdg = base.join("sub");
        private(&xdg);
        fs::write(base.join(marker), b"").unwrap();
        let result = destination(false, None, Some(xdg)).preview(&checkout);
        assert_eq!(result.status, Status::Unsafe);
    }
}

#[test]
fn a_long_registry_path_is_rejected_even_before_creation() {
    let root = Fixture::new();
    let checkout = project(&root);
    let xdg = root
        .0
        .join("a".repeat(180))
        .join("b".repeat(180))
        .join("c".repeat(150));
    private(&xdg);
    let preview = destination(false, None, Some(xdg.clone())).preview(&checkout);
    assert_eq!(preview.status, Status::PathLimit);
    assert_eq!(fs::read_dir(xdg).unwrap().count(), 0);
}

#[test]
fn an_observation_expires_if_the_missing_branch_appears_or_a_parent_moves() {
    let root = Fixture::new();
    let checkout = project(&root);
    let base = root.0.join("data");
    private(&base);
    let target = destination(false, None, Some(base.clone()));
    let missing = target.observe(&checkout).unwrap();
    private(&base.join("slingy/registry"));
    assert_eq!(missing.recheck(&checkout), Err(Status::Changed));
    let existing = target.observe(&checkout).unwrap();
    fs::rename(&base, root.0.join("old")).unwrap();
    private(&base.join("slingy/registry"));
    assert_eq!(existing.recheck(&checkout), Err(Status::Changed));
    let current = target.observe(&checkout).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o770)).unwrap();
    assert_eq!(current.recheck(&checkout), Err(Status::Unsafe));
}

#[test]
fn an_existing_installation_is_neither_repaired_nor_opened_as_sqlite() {
    let root = Fixture::new();
    let checkout = project(&root);
    let state = root.0.join("Library/Application Support/Slingy/state");
    private(&state);
    let preview = || destination(true, Some(root.0.clone()), None).preview(&checkout);
    assert_eq!(preview().status, Status::Incomplete);
    let registry = state.join("registry");
    assert!(!registry.try_exists().unwrap());
    private(&registry);
    let db = registry.join("registry.sqlite3");
    fs::write(&db, b"invalid database").unwrap();
    fs::set_permissions(&db, fs::Permissions::from_mode(0o600)).unwrap();
    let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
    fs::File::open(&db).unwrap().set_times(times).unwrap();
    assert_eq!(preview().status, Status::Existing);
    assert_eq!(
        fs::metadata(&db).unwrap().accessed().unwrap(),
        std::time::UNIX_EPOCH
    );
    assert_eq!(fs::read_dir(registry).unwrap().count(), 1);
}

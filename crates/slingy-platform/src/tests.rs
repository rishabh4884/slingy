use super::*;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

mod storage;

#[test]
fn machine_labels_are_normalised_and_never_echo_unrecognised_bytes() {
    assert_eq!(machine_labels(b"Darwin", b"arm64"), ("macos", "aarch64"));
    assert_eq!(machine_labels(b"Linux", b"aarch64"), ("linux", "aarch64"));
    assert_eq!(machine_labels(b"Linux", b"x86_64"), ("linux", "x86_64"));
    assert_eq!(machine_labels(b"Darwin", b"amd64"), ("macos", "x86_64"));
    assert_eq!(machine_labels(b"Linux", b"arm64\xff"), ("linux", "unknown"));
    assert_eq!(machine_labels(b"private", b"x86_64"), ("unknown", "x86_64"));
}

#[test]
fn machine_uses_only_supported_labels() {
    let (os, arch) = machine();
    #[cfg(target_os = "macos")]
    assert_eq!(os, "macos");
    #[cfg(target_os = "linux")]
    assert_eq!(os, "linux");
    assert!(matches!(arch, "x86_64" | "aarch64" | "unknown"));
}

pub(super) struct Fixture(pub(super) PathBuf);

impl Fixture {
    pub(super) fn new() -> Self {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "slingy-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn open(&self) -> Project {
        Project::open(&self.0).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn reads_unicode_and_distinguishes_missing_from_invalid() {
    let fixture = Fixture::new();
    let project = fixture.open();
    fs::create_dir(fixture.0.join("sub")).unwrap();
    fs::write(fixture.0.join("sub/ñ"), "δ\r\n").unwrap();
    assert_eq!(project.probe("sub"), Ok(Some(Entry::Directory)));
    assert_eq!(project.probe("sub/ñ"), Ok(Some(Entry::File)));
    assert_eq!(project.read("sub/ñ", 4).unwrap().as_deref(), Some("δ\r\n"));
    assert_eq!(project.read("sub/ñ", 3), Err(ReadError::TooLarge));
    assert_eq!(project.read("sub", 4), Err(ReadError::NotFile));
    assert_eq!(
        project.read("sub/ñ/missing", 4),
        Err(ReadError::NotDirectory)
    );
    assert_eq!(project.read("sub/missing", 4), Ok(None));
    assert_eq!(project.read("missing/sub", 4), Ok(None));
    assert_eq!(
        Project::open(&fixture.0.join("missing")).unwrap_err(),
        ReadError::MissingRoot
    );
}

#[test]
fn respects_zero_limit_and_rejects_invalid_bytes() {
    let fixture = Fixture::new();
    let project = fixture.open();
    fs::write(fixture.0.join("empty"), []).unwrap();
    fs::write(fixture.0.join("invalid"), [0xff]).unwrap();
    assert_eq!(project.read("empty", 0), Ok(Some(String::new())));
    assert_eq!(project.read("invalid", 0), Err(ReadError::TooLarge));
    assert_eq!(project.read("invalid", 1), Err(ReadError::InvalidUtf8));
}

#[test]
fn rejects_ambiguous_paths_before_accessing_even_missing_parents() {
    let fixture = Fixture::new();
    let project = fixture.open();
    for name in [
        "",
        "/etc/passwd",
        "foo/../bar",
        "foo//bar",
        ".",
        "foo/.",
        "./x",
        "foo/",
        "..",
        "foo/..",
        "foo\\bar",
        "X:/file",
        "foo\0bar",
        "x\n",
    ] {
        assert_eq!(project.probe(name), Err(ReadError::InvalidPath), "{name:?}");
    }
    assert_eq!(
        project.probe(&"x/".repeat(129)),
        Err(ReadError::InvalidPath)
    );
    assert_eq!(
        project.probe(&"a".repeat(4097)),
        Err(ReadError::InvalidPath)
    );
}

#[test]
fn identifies_git_marker_but_never_opens_it_or_any_nested_metadata() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join(".git"), "gitdir: ../private").unwrap();
    let project = fixture.open();
    assert_eq!(project.probe(".git"), Ok(Some(Entry::File)));
    assert_eq!(project.read(".git", 32), Err(ReadError::Blocked));
    assert_eq!(project.probe(".GIT/config"), Err(ReadError::Blocked));
    assert_eq!(project.read("sub/.git", 32), Err(ReadError::Blocked));
}

#[test]
fn refuses_symlinks_in_root_parents_and_final_components() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("real")).unwrap();
    symlink("real", fixture.0.join("alias")).unwrap();
    symlink("missing", fixture.0.join("dangling")).unwrap();
    assert_eq!(
        Project::open(&fixture.0.join("alias")).unwrap_err(),
        ReadError::Symlink
    );
    let project = fixture.open();
    assert_eq!(project.probe("alias"), Err(ReadError::Symlink));
    assert_eq!(project.read("alias/file", 8), Err(ReadError::Symlink));
    assert_eq!(project.identity("dangling"), Err(ReadError::Symlink));
}

#[test]
fn refuses_hard_links_and_special_files() {
    let fixture = Fixture::new();
    let project = fixture.open();
    fs::write(fixture.0.join("first"), "x").unwrap();
    fs::hard_link(fixture.0.join("first"), fixture.0.join("second")).unwrap();
    assert_eq!(project.read("second", 8), Err(ReadError::HardLink));
    let devices = Project::open(Path::new("/dev")).unwrap();
    assert_eq!(devices.read("null", 8), Err(ReadError::NotFile));
    #[cfg(target_os = "linux")]
    {
        rustix::fs::mkfifoat(&project.root, "pipe", Mode::RUSR).unwrap();
        assert_eq!(project.read("pipe", 8), Err(ReadError::NotFile));
    }
}

#[test]
fn renaming_the_project_cannot_redirect_a_pinned_root() {
    let fixture = Fixture::new();
    let selected = fixture.0.join("selected");
    fs::create_dir(&selected).unwrap();
    fs::write(selected.join("file"), "before").unwrap();
    let project = Project::open(&selected).unwrap();
    fs::rename(&selected, fixture.0.join("moved")).unwrap();
    fs::create_dir(&selected).unwrap();
    fs::write(selected.join("file"), "after").unwrap();
    assert_eq!(project.read("file", 8).unwrap().as_deref(), Some("before"));
}

#[test]
fn replacing_a_parent_changes_the_observed_identity_even_for_equal_bytes() {
    let fixture = Fixture::new();
    let project = fixture.open();
    for name in ["sub", "next"] {
        fs::create_dir(fixture.0.join(name)).unwrap();
        fs::write(fixture.0.join(name).join("file"), "same").unwrap();
    }
    let before = project.lookup("sub/file").unwrap().unwrap();
    let old_id = project.identity("sub/file").unwrap().unwrap();
    fs::rename(fixture.0.join("sub"), fixture.0.join("old")).unwrap();
    fs::rename(fixture.0.join("next"), fixture.0.join("sub")).unwrap();
    let after = project.lookup("sub/file").unwrap().unwrap();
    assert_eq!(
        check_unchanged(&before.info, &after.info),
        Err(ReadError::Changed)
    );
    assert_ne!(project.identity("sub/file").unwrap(), Some(old_id));
}

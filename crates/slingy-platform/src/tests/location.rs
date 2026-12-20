use super::Fixture;
use crate::{ProjectLocation, ReadError, RootRelationship};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;

fn open(path: &Path) -> ProjectLocation {
    ProjectLocation::open(path).unwrap()
}

#[test]
fn aliases_and_nesting_follow_directories_instead_of_name_prefixes() {
    let root = Fixture::new();
    let project = root.0.join("project");
    let nested = project.join("child/nested");
    let sibling = root.0.join("project-backup");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir(&sibling).unwrap();
    let selected = open(&project);
    let branch = open(&project.join("child"));
    for spelling in ["./project", "project/child/.."] {
        let alias = open(&root.0.join(spelling));
        assert_eq!(selected.relationship(&alias), Ok(RootRelationship::Same));
        assert_eq!(alias.relationship(&branch), Ok(RootRelationship::Ancestor));
    }
    let child = open(&nested);
    assert_eq!(
        selected.relationship(&child),
        Ok(RootRelationship::Ancestor)
    );
    assert_eq!(
        child.relationship(&selected),
        Ok(RootRelationship::Descendant)
    );
    assert_eq!(
        selected.relationship(&open(&sibling)),
        Ok(RootRelationship::Separate)
    );
}

#[test]
fn case_aliases_depend_on_the_actual_volume() {
    let root = Fixture::new();
    let upper = root.0.join("Project");
    let lower = root.0.join("project");
    fs::create_dir(&upper).unwrap();
    let expected = match fs::create_dir(&lower) {
        Ok(()) => RootRelationship::Separate,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => RootRelationship::Same,
        Err(e) => panic!("could not create case variant: {e}"),
    };
    assert_eq!(open(&upper).relationship(&open(&lower)), Ok(expected));
}

#[test]
fn ordinary_edits_preserve_the_location_and_debug_keeps_it_private() {
    let root = Fixture::new();
    let project = root.0.join("private-project-name");
    fs::create_dir(&project).unwrap();
    let selected = open(&project);
    let debug = format!("{selected:?}");
    assert!(!debug.contains("private-project-name"));
    assert!(!debug.contains(&fs::metadata(&project).unwrap().ino().to_string()));

    fs::write(project.join("file"), "before").unwrap();
    fs::write(project.join("file"), "after").unwrap();
    fs::create_dir(project.join("new")).unwrap();
    selected.recheck().unwrap();
    assert_eq!(
        selected.project().read("file", 8).unwrap().as_deref(),
        Some("after")
    );
}

#[test]
fn a_reused_name_invalidates_relationships_without_redirecting_the_open_project() {
    let root = Fixture::new();
    let project = root.0.join("selected");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("file"), "old").unwrap();
    let selected = open(&project);
    fs::rename(&project, root.0.join("moved")).unwrap();
    fs::create_dir(&project).unwrap();
    fs::write(project.join("file"), "new").unwrap();
    let replacement = open(&project);
    assert_eq!(selected.recheck(), Err(ReadError::Changed));
    assert_eq!(selected.relationship(&replacement), Err(ReadError::Changed));
    assert_eq!(replacement.relationship(&selected), Err(ReadError::Changed));
    assert_eq!(
        selected.project().read("file", 3).unwrap().as_deref(),
        Some("old")
    );
    assert_eq!(
        replacement.project().read("file", 3).unwrap().as_deref(),
        Some("new")
    );
}

#[test]
fn restoring_the_original_child_under_a_replaced_parent_requires_new_review() {
    let root = Fixture::new();
    let parent = root.0.join("parent");
    let project = parent.join("selected");
    let moved = root.0.join("moved");
    fs::create_dir_all(&project).unwrap();
    let selected = open(&project);
    let original = fs::metadata(&project).unwrap();
    fs::rename(&parent, &moved).unwrap();
    fs::create_dir(&parent).unwrap();
    fs::rename(moved.join("selected"), &project).unwrap();
    assert_eq!(fs::metadata(&project).unwrap().ino(), original.ino());
    assert_eq!(selected.recheck(), Err(ReadError::Changed));
    open(&project).recheck().unwrap();
}

#[test]
fn a_link_cannot_be_hidden_by_a_later_parent_component() {
    let root = Fixture::new();
    fs::create_dir_all(root.0.join("real/child")).unwrap();
    symlink("real", root.0.join("alias")).unwrap();
    for spelling in ["alias", "alias/child", "alias/.."] {
        assert_eq!(
            ProjectLocation::open(&root.0.join(spelling)).unwrap_err(),
            ReadError::Symlink
        );
    }
    let original = open(&root.0.join("real/child"));
    fs::rename(root.0.join("real"), root.0.join("moved")).unwrap();
    symlink("moved", root.0.join("real")).unwrap();
    assert!(original.recheck().is_err());
}

#[test]
fn registration_refuses_the_filesystem_root_and_git_metadata() {
    let root = Fixture::new();
    fs::create_dir_all(root.0.join(".git/objects")).unwrap();
    for path in [root.0.join(".git"), root.0.join(".git/objects"), "/".into()] {
        assert_eq!(
            ProjectLocation::open(&path).unwrap_err(),
            ReadError::Blocked
        );
    }
    assert_eq!(
        ProjectLocation::open(&root.0.join("missing")).unwrap_err(),
        ReadError::MissingRoot
    );
}

#[cfg(target_os = "macos")]
#[test]
fn standard_mac_temporary_directory_aliases_identify_the_physical_root() {
    for path in ["/tmp", "/var"] {
        let alias = open(Path::new(path));
        let physical = open(Path::new(&format!("/private{path}")));
        assert_eq!(alias.relationship(&physical), Ok(RootRelationship::Same));
    }
}

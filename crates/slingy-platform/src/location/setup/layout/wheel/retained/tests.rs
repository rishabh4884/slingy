//! Exercise actual exclusive moves and lost writers on the host filesystem.
use super::*;
use crate::tests::Fixture;
use std::fs;
use std::io::Write;
use std::process::Command;

const NAME: &str = "wheel-v1-test";
const DATA: &[u8] = b"synthetic wheel";

fn sealed(dir: &Project) -> (Draft<'_>, Stat) {
    let mut draft = Draft::new(dir).unwrap();
    draft.file.write_all(DATA).unwrap();
    let info = draft.seal().unwrap();
    assert!(draft.file.write_all(b"late edit").is_err());
    (draft, info)
}

#[test]
fn a_growing_object_cannot_spend_the_next_builds_read_budget() {
    use std::os::unix::fs::PermissionsExt;
    let root = Fixture::new();
    let dir = Project::open(&root.0).unwrap();
    let (draft, info) = sealed(&dir);
    draft.publish(NAME, &info, sync_directory).unwrap();
    let object = Object {
        dir: &dir,
        name: NAME.to_owned(),
        info: stored_info(&dir, NAME).unwrap().unwrap(),
    };
    let mut observed = Vec::new();
    let result = object.read(|mut input| {
        let path = root.0.join(NAME);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        File::options()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"+")
            .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        input.read_to_end(&mut observed).unwrap();
        Ok(())
    });
    assert_eq!(observed, DATA);
    assert_eq!(result, Err(Error::InvalidRetained));
}

#[test]
fn never_replace_an_object_created_between_review_and_publication() {
    let root = Fixture::new();
    let dir = Project::open(&root.0).unwrap();
    let (draft, info) = sealed(&dir);
    fs::write(root.0.join(NAME), b"concurrent").unwrap();
    assert_eq!(
        draft.publish(NAME, &info, sync_directory),
        Err(Error::Changed)
    );
    assert_eq!(fs::read(root.0.join(NAME)).unwrap(), b"concurrent");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
}

#[test]
fn a_foreign_replacement_is_neither_published_nor_cleaned_up() {
    let root = Fixture::new();
    let dir = Project::open(&root.0).unwrap();
    let (draft, info) = sealed(&dir);
    let path = root.0.join(&draft.name);
    fs::rename(&path, root.0.join("old")).unwrap();
    fs::write(&path, b"preserve").unwrap();
    assert!(draft.publish(NAME, &info, sync_directory).is_err());
    assert_eq!(fs::read(path).unwrap(), b"preserve");
    assert!(!root.0.join(NAME).try_exists().unwrap());
}

#[test]
fn interrupted_drafts_are_invisible_and_a_retry_uses_its_own_file() {
    const CHILD: &str = "SLINGY_TEST_RETAIN_EXIT";
    if let Some(step) = std::env::var_os(CHILD) {
        let dir = Project::open(&std::env::current_dir().unwrap()).unwrap();
        let mut draft = Draft::new(&dir).unwrap();
        draft.file.write_all(DATA).unwrap();
        if step == "sealed" {
            draft.seal().unwrap();
        }
        std::process::exit(86);
    }

    for step in ["copy", "sealed"] {
        let root = Fixture::new();
        let result = Command::new(std::env::current_exe().unwrap())
            .current_dir(&root.0)
            .env_clear()
            .env(CHILD, step)
            .args(["--exact", "location::setup::layout::wheel::retained::tests::interrupted_drafts_are_invisible_and_a_retry_uses_its_own_file"])
            .output().unwrap();
        assert_eq!(result.status.code(), Some(86), "{result:?}");
        let dir = Project::open(&root.0).unwrap();
        assert!(stored_info(&dir, NAME).unwrap().is_none());
        let left = fs::read_dir(&root.0)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let (retry, info) = sealed(&dir);
        retry.publish(NAME, &info, sync_directory).unwrap();
        assert_eq!(fs::read(&left).unwrap(), DATA);
        assert_eq!(fs::read(root.0.join(NAME)).unwrap(), DATA);
    }
}

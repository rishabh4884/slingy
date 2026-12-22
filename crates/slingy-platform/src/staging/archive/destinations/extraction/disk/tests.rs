//! Exercise interruption and the publication boundary on the host volume.
use super::*;
use crate::tests::Fixture;
use std::{fs, io::Write, process::Command};

const NAME: &str = "generation-1";

#[test]
fn a_retry_ignores_an_interrupted_private_draft() {
    const CHILD: &str = "SLINGY_TEST_UNPACK_EXIT";
    if let Some(expected) = std::env::var_os(CHILD) {
        assert_eq!(std::env::current_dir().unwrap().as_os_str(), expected);
        let dir = File::open(".").unwrap();
        parent(&dir).unwrap();
        let draft = Draft::new(&dir).unwrap();
        let mut writer = create(&draft.root, "module").unwrap();
        writer.write_all(b"partial").unwrap();
        // Leave the writer and draft open. No destructor gets to run.
        std::process::exit(86);
    }

    let root = Fixture::new();
    let result = Command::new(std::env::current_exe().unwrap())
        .current_dir(&root.0)
        .env_clear()
        .env(CHILD, root.0.canonicalize().unwrap())
        .args(["--exact", "staging::archive::destinations::extraction::disk::tests::a_retry_ignores_an_interrupted_private_draft"])
        .output().unwrap();
    assert_eq!(result.status.code(), Some(86), "{result:?}");
    let dir = File::open(&root.0).unwrap();
    require_absent(&dir, NAME).unwrap();
    let partial = fs::read_dir(&root.0).unwrap().next().unwrap().unwrap();
    let name = partial.file_name();
    let name = name.to_str().unwrap();
    assert!(name.starts_with(".slingy-unpack-"));
    let old = directory(&dir, name).unwrap();

    let retry = Draft::new(&dir).unwrap();
    create(&retry.root, "module")
        .unwrap()
        .write_all(b"complete")
        .unwrap();
    retry.publish(NAME, &AtomicBool::new(false)).unwrap();
    confirm(&dir, name, &old).unwrap();
    assert_eq!(fs::read(partial.path().join("module")).unwrap(), b"partial");
    assert_eq!(
        fs::read(root.0.join(NAME).join("module")).unwrap(),
        b"complete"
    );
}

#[test]
fn a_competing_empty_directory_is_never_replaced() {
    let root = Fixture::new();
    let dir = File::open(&root.0).unwrap();
    require_absent(&dir, NAME).unwrap();
    let draft = Draft::new(&dir).unwrap();
    // A plain rename could silently replace an empty directory.
    mkdirat(&dir, NAME, Mode::RWXU).unwrap();
    let existing = directory(&dir, NAME).unwrap();
    assert_eq!(
        draft.publish(NAME, &AtomicBool::new(false)),
        Err(Error::Occupied)
    );
    confirm(&dir, NAME, &existing).unwrap();
}

#[test]
fn cancellation_at_publication_leaves_the_target_absent() {
    let root = Fixture::new();
    let dir = File::open(&root.0).unwrap();
    let cancel = AtomicBool::new(false);
    let draft = Draft::new(&dir).unwrap();
    cancel.store(true, Ordering::Release);
    assert_eq!(draft.publish(NAME, &cancel), Err(Error::Cancelled));
    require_absent(&dir, NAME).unwrap();
}

#[test]
fn a_failed_parent_sync_never_rolls_back_the_renamed_directory() {
    let root = Fixture::new();
    let dir = File::open(&root.0).unwrap();
    let draft = Draft::new(&dir).unwrap();
    let held = draft.root.try_clone().unwrap();
    let result = draft.publish_with_sync(NAME, &AtomicBool::new(false), |_| Err(Errno::IO));
    assert_eq!(result, Err(Error::Uncertain));
    confirm(&dir, NAME, &held).unwrap();
    assert_eq!(require_absent(&dir, NAME), Err(Error::Occupied));
}

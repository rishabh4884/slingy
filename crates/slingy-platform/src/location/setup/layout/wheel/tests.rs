//! Use real registrations. A receipt alone must never enable a source read.
use super::*;
use crate::setup::AdoptOutcome;
use crate::tests::Fixture;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

mod directory;
mod inventory;
mod local;
mod retained;
mod selection;

const DATA: &[u8] = b"wheel-content-canary";
const LIMIT: u64 = DATA.len() as u64;
const HASH: &str = "b37f4aa6265d350d18056b2948cf5009fd86730a028038f50466191f63af1941";
const KEY: WheelKey<'static> = WheelKey {
    packages: "deps",
    row: 1,
    wheel: 1,
};
const DEFINITION: &str = r#"slingy 1 project "reader"
runtime py { using "cpython" version "3.12" }
packages deps { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
task job { using @deps run @py "job.py" }"#;

fn lock(project: &Path, provider: &str) {
    fs::write(
        project.join("uv.lock"),
        format!(
            r#"[[package]]
name="pkg"
version="1"
source={{ registry="https://{provider}.invalid" }}
wheels=[{{ filename="pkg-1-py3-none-any.whl", size={LIMIT}, hash="sha256:{HASH}" }}]
"#
        ),
    )
    .unwrap();
}

fn setup(root: &Fixture, existing: bool) -> (ProjectLocation, ProjectLocation) {
    let path = root.0.canonicalize().unwrap();
    let project = path.join("project");
    let home = path.join("state");
    for folder in [&project, &home, &home.join("registry")] {
        fs::DirBuilder::new().mode(0o700).create(folder).unwrap();
    }
    fs::write(project.join("job.py"), "pass").unwrap();
    fs::write(
        project.join("pyproject.toml"),
        "[project]\nname='reader'\nrequires-python='>=3.11'\ndependencies=['pkg']",
    )
    .unwrap();
    lock(&project, "one");
    if existing {
        fs::write(project.join(".slingy"), DEFINITION).unwrap();
    }
    (
        ProjectLocation::open(&home).unwrap(),
        ProjectLocation::open(&project).unwrap(),
    )
}

fn register(store: &SetupStore<'_>, checkout: &ProjectLocation) -> Registration {
    let review = checkout.review_adoption().unwrap();
    let approval = store.propose_existing(&review).unwrap();
    let AdoptOutcome::Registered(receipt) = approval.approve_registration().unwrap() else {
        panic!("expected a fresh Main");
    };
    receipt
}

fn review<'a>(store: &'a SetupStore<'a>, checkout: &'a ProjectLocation) -> WheelProposal<'a> {
    store
        .review_wheel(checkout, Request::default(), KEY, LIMIT)
        .unwrap()
}

struct Unread;
impl Read for Unread {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("stale proposal accessed the source");
    }
}

struct DuringRead<F>(Option<F>, &'static [u8]);
impl<F: FnOnce()> Read for DuringRead<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.1.read(buf)?;
        if let Some(change) = self.0.take() {
            change();
        }
        Ok(n)
    }
}

#[test]
fn an_installed_file_awaiting_registration_cannot_prepare() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root, false);
    let store = SetupStore::open(&home).unwrap();
    let adoption = checkout.review_adoption().unwrap();
    store
        .propose(&adoption)
        .unwrap()
        .interrupt_at(crate::recovery::Placement::InCheckout, || {});
    assert_eq!(
        store
            .review_wheel(&checkout, Request::default(), KEY, LIMIT)
            .unwrap_err(),
        WheelPreparationError::Unregistered
    );
    assert!(store.pending(&checkout).is_ok());
}

#[test]
fn a_fresh_setup_can_prepare_a_new_task_without_revising_main_or_retaining_bytes() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root, false);
    let store = SetupStore::open(&home).unwrap();
    let adoption = checkout.review_adoption().unwrap();
    let receipt = store
        .propose(&adoption)
        .unwrap()
        .approve_installation()
        .unwrap();
    fs::write(checkout.normalized_path().join(".slingy"), DEFINITION).unwrap();
    let proposal = review(&store, &checkout);
    assert_eq!(proposal.registration(), &receipt);
    assert_eq!(proposal.plan().task, "job");
    let (pkg, wheel) = proposal.selected();
    assert_eq!(pkg.name, "pkg");
    assert_eq!(wheel.bytes, Some(LIMIT));
    let space = proposal.copy_space().unwrap();
    assert_eq!(space.required_bytes, LIMIT);
    assert!(space.fits());
    assert_eq!(format!("{proposal:?}"), "WheelProposal [private]");
    let staging = proposal.task.staging.normalized_path();
    let prior = fs::read(staging.join("intent")).unwrap();
    let mut staged = proposal.stage_approved(DATA).unwrap();
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 1);
    assert_eq!(fs::read(staging.join("intent")).unwrap(), prior);
    let mut copy = vec![];
    staged.read_to_end(&mut copy).unwrap();
    assert_eq!(copy, DATA);
    assert_eq!(store.registered(&checkout).unwrap(), Some(receipt));
}

#[test]
fn a_changed_source_with_the_same_file_and_pin_invalidates_the_review() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root, true);
    let store = SetupStore::open(&home).unwrap();
    register(&store, &checkout);
    let proposal = review(&store, &checkout);
    let path = checkout.normalized_path();
    lock(&path, "two");
    assert_eq!(
        proposal.copy_space().unwrap_err(),
        WheelPreparationError::Changed
    );
    assert_eq!(
        proposal.stage_approved(Unread).unwrap_err(),
        WheelPreparationError::Changed
    );
    let proposal = review(&store, &checkout);
    let input = DuringRead(Some(|| lock(&path, "three")), DATA);
    assert_eq!(
        proposal.stage_approved(input).unwrap_err(),
        WheelPreparationError::Changed
    );
    review(&store, &checkout).stage_approved(DATA).unwrap();
}

#[test]
fn registration_is_rechecked_without_holding_a_database_transaction_across_reads() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root, true);
    let store = SetupStore::open(&home).unwrap();
    register(&store, &checkout);
    let proposal = review(&store, &checkout);
    let db = store.state.normalized_path().join("registry.sqlite3");
    let input = DuringRead(
        Some(|| {
            let connection = rusqlite::Connection::open(db).unwrap();
            connection.busy_timeout(std::time::Duration::ZERO).unwrap();
            assert_eq!(
                connection
                    .execute("DELETE FROM main_registration", [])
                    .unwrap(),
                1
            );
        }),
        DATA,
    );
    assert_eq!(
        proposal.stage_approved(input).unwrap_err(),
        WheelPreparationError::Changed
    );
}

#[test]
fn a_busy_or_pending_operation_refuses_the_stream() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root, true);
    let store = SetupStore::open(&home).unwrap();
    register(&store, &checkout);
    let proposal = review(&store, &checkout);
    let lock = registry::DirectoryLock::acquire(&proposal.task.staging).unwrap();
    assert_eq!(
        proposal.stage_approved(Unread).unwrap_err(),
        WheelPreparationError::Local(LocalIssue::Setup(Issue::Registry(registry::Issue::Busy)))
    );
    drop(lock);
    let proposal = review(&store, &checkout);
    let path = proposal.task.staging.normalized_path().join("pending");
    fs::write(&path, b"preserve").unwrap();
    assert_eq!(
        proposal.stage_approved(Unread).unwrap_err(),
        WheelPreparationError::Changed
    );
    assert_eq!(fs::read(path).unwrap(), b"preserve");
}

#[test]
fn an_old_receipt_cannot_authorise_a_replacement_private_directory() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root, true);
    let store = SetupStore::open(&home).unwrap();
    let receipt = register(&store, &checkout);
    let proposal = review(&store, &checkout);
    let staging = proposal.task.staging.normalized_path();
    fs::rename(&staging, root.0.join("moved")).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&staging).unwrap();
    assert!(proposal.stage_approved(Unread).is_err());
    assert_eq!(store.registered(&checkout).unwrap(), Some(receipt));
    assert!(
        store
            .review_wheel(&checkout, Request::default(), KEY, LIMIT)
            .is_err()
    );
    assert_eq!(fs::read_dir(staging).unwrap().count(), 0);
}

#[test]
fn permission_changes_above_the_private_directory_stop_preparation() {
    let root = Fixture::new();
    let (home, checkout) = setup(&root, true);
    let store = SetupStore::open(&home).unwrap();
    register(&store, &checkout);
    let proposal = review(&store, &checkout);
    fs::set_permissions(&root.0, Permissions::from_mode(0o770)).unwrap();
    assert!(matches!(
        proposal.stage_approved(Unread),
        Err(WheelPreparationError::Local(LocalIssue::Permissions {
            parent: true,
            ..
        }))
    ));
}

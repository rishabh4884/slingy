//! Interrupt the actual coordinator on each side of the registration commit.
use super::*;
use crate::test_git::{git, init};
use crate::tests::Fixture;
use rusqlite::Connection;
use slingy_core::git::ObjectFormat;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::Path;
use std::process::{self, Command};

fn fresh(root: &Path) -> [ProjectLocation; 3] {
    for name in ["checkout", "state", "private"] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join(name))
            .unwrap();
    }
    fs::write(
        root.join("checkout/Cargo.toml"),
        "[package]\nname='app'\nrust-version='1.82'",
    )
    .unwrap();
    fs::write(
        root.join("checkout/Cargo.lock"),
        "[[package]]\nname='app'\nversion='1.0.0'",
    )
    .unwrap();
    select(root)
}

fn select(root: &Path) -> [ProjectLocation; 3] {
    ["checkout", "state", "private"].map(|dir| ProjectLocation::open(&root.join(dir)).unwrap())
}

fn add_acl(path: &Path) {
    let file = fs::File::open(path).unwrap();
    let before = file.metadata().unwrap();
    #[cfg(target_os = "macos")]
    {
        let result = Command::new("/bin/chmod")
            .env_clear()
            .args(["+a", "everyone allow readattr"])
            .arg(path)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{XattrFlags, fsetxattr};
        let acl = access::masked_acl(if before.is_dir() { 7 } else { 6 });
        fsetxattr(&file, "system.posix_acl_access", &acl, XattrFlags::CREATE).unwrap();
    }
    let after = file.metadata().unwrap();
    assert_eq!(after.mode(), before.mode());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    assert!(!access::permits(&file, true));
}

#[test]
fn a_staging_acl_added_during_review_blocks_the_move() {
    let root = Fixture::new();
    let [checkout, state, private] = fresh(&root.0);
    let review = checkout.review_adoption().unwrap();
    let staged = Proposal::new(&state, &private, &review)
        .unwrap()
        .approve()
        .stage()
        .unwrap();
    let id = staged.claim.operation;
    drop(staged);
    let decision = InstallationReview::new(&state, &private, &checkout).unwrap();
    add_acl(&root.0.join("private"));
    assert_eq!(decision.approve_installation(), Err(Issue::Location));
    assert!(root.0.join("private/pending").is_file());
    assert!(!root.0.join("checkout/.slingy").try_exists().unwrap());
    let registry = Registry::open(&state, &checkout).unwrap();
    assert_eq!(registry.pending(), Ok(Some(id)));
}

#[test]
fn recovery_rejects_acls_on_the_record_or_definition_before_review() {
    for path in ["private/intent", "private/pending", "checkout/.slingy"] {
        let root = Fixture::new();
        let [checkout, state, private] = fresh(&root.0);
        let review = checkout.review_adoption().unwrap();
        let staged = Proposal::new(&state, &private, &review)
            .unwrap()
            .approve()
            .stage()
            .unwrap();
        let id = staged.claim.operation;
        let installed = path == "checkout/.slingy";
        if installed {
            staged.install().unwrap();
        }
        drop(staged);
        let file = root.0.join(path);
        let before = fs::read(&file).unwrap();
        add_acl(&file);
        let expected = if path == "private/intent" {
            recovery::Issue::InvalidRecord
        } else {
            recovery::Issue::Conflict
        };
        let error = if installed {
            RegistrationReview::new(&state, &private, &checkout).unwrap_err()
        } else {
            InstallationReview::new(&state, &private, &checkout).unwrap_err()
        };
        assert_eq!(error, Issue::Staging(expected), "{path}");
        assert_eq!(fs::read(&file).unwrap(), before);
        let registry = Registry::open(&state, &checkout).unwrap();
        assert_eq!(registry.pending(), Ok(Some(id)));
    }
}

const STEP: &str = "SLINGY_TEST_REGISTER_STEP";
const STOPPED: i32 = 85;

fn stop_at(step: &str) -> ! {
    let root = std::env::current_dir().unwrap();
    let [checkout, state, private] = fresh(&root);
    let review = checkout.review_adoption().unwrap();
    let mut staged = Proposal::new(&state, &private, &review)
        .unwrap()
        .approve()
        .stage()
        .unwrap();
    // Keep an independent test witness to compare with the result seen
    // by the next process. No observer receives the IDs as inputs.
    let mut witness = staged.claim.operation.to_le_bytes().to_vec();
    witness.extend_from_slice(&staged.claim.project);
    witness.extend_from_slice(&staged.claim.main);
    std::io::stderr().write_all(&witness).unwrap();
    match step {
        "staged" => {}
        "installed" => staged.install().unwrap(),
        "committed" => {
            staged.install().unwrap();
            staged.finish().unwrap();
        }
        _ => panic!("unknown step"),
    }
    process::exit(STOPPED)
}

#[test]
fn recovery_never_confuses_installed_with_registered() {
    if let Ok(step) = std::env::var(STEP) {
        stop_at(&step);
    }
    for step in ["staged", "installed", "committed"] {
        let root = Fixture::new();
        let result = Command::new(std::env::current_exe().unwrap())
            .current_dir(&root.0)
            .env_clear()
            .env(STEP, step)
            .args([
                "--exact",
                "location::setup::tests::recovery_never_confuses_installed_with_registered",
            ])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(STOPPED), "{result:?}");
        assert_eq!(result.stderr.len(), 48);
        let id = |i: usize| u128::from_le_bytes(result.stderr[i..i + 16].try_into().unwrap());
        let (file, placement) = if step == "staged" {
            ("private/pending", Placement::Staged)
        } else {
            ("checkout/.slingy", Placement::InCheckout)
        };
        let file = root.0.join(file);
        let original = fs::metadata(&file).unwrap().ino();
        let bytes = fs::read(&file).unwrap();
        for _ in 0..2 {
            let [checkout, state, private] = select(&root.0);
            let mut registry = Registry::open(&state, &checkout).unwrap();
            if step == "committed" {
                assert_eq!(registry.pending(), Ok(None));
                let saved = registry.registered().unwrap().unwrap();
                assert_eq!(saved.project_id(), id(16));
                assert_eq!(saved.main_id(), id(32));
                assert_eq!(saved.project_name(), "app");
                assert_eq!(registry.reserve(), Err(registry::Issue::Registered));
            } else {
                assert_eq!(registry.registered(), Ok(None));
                let pending = registry.pending().unwrap().unwrap();
                assert_eq!(pending, id(0));
                assert_eq!(
                    recovery::recheck_definition(&checkout, &private, pending),
                    Ok(SetupEvidence {
                        placement,
                        inputs: InputStatus::Match
                    })
                );
            }
            assert_eq!(fs::metadata(&file).unwrap().ino(), original);
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
        // A new controller has no live proposal or lock from the writer.
        // Only one decision can match the interrupted step.
        let [checkout, state, private] = select(&root.0);
        let installation = InstallationReview::new(&state, &private, &checkout);
        let registration = RegistrationReview::new(&state, &private, &checkout);
        let receipt = match step {
            "staged" => {
                assert!(registration.is_err());
                let decision = installation.unwrap();
                assert_eq!(decision.draft().text.as_bytes(), bytes);
                let receipt = decision.approve_installation().unwrap();
                assert!(!file.try_exists().unwrap());
                Some(receipt)
            }
            "installed" => {
                assert!(installation.is_err());
                let decision = registration.unwrap();
                assert_eq!(decision.draft().text.as_bytes(), bytes);
                Some(decision.approve_registration().unwrap())
            }
            _ => {
                assert!(installation.is_err() && registration.is_err());
                None
            }
        };
        if let Some(receipt) = receipt {
            assert_eq!(receipt.project_id(), id(16));
            assert_eq!(receipt.main_id(), id(32));
            let registry = Registry::open(&state, &checkout).unwrap();
            assert_eq!(registry.registered(), Ok(Some(receipt)));
            assert_eq!(registry.pending(), Ok(None));
        }
        let target = root.0.join("checkout/.slingy");
        assert_eq!(fs::metadata(&target).unwrap().ino(), original);
        assert_eq!(fs::read(&target).unwrap(), bytes);
    }
}

#[test]
fn a_late_edit_or_busy_writer_preserves_the_installed_definition_and_pending_operation() {
    for change in ["file", "lock", "busy"] {
        let root = Fixture::new();
        let [checkout, state, private] = fresh(&root.0);
        let review = checkout.review_adoption().unwrap();
        let mut staged = Proposal::new(&state, &private, &review)
            .unwrap()
            .approve()
            .stage()
            .unwrap();
        staged.install().unwrap();
        let db = Connection::open(root.0.join("state/registry.sqlite3")).unwrap();
        let path = root.0.join("checkout/.slingy");
        match change {
            "file" => fs::write(&path, "editor change").unwrap(),
            "lock" => fs::write(root.0.join("checkout/Cargo.lock"), "package=[]").unwrap(),
            _ => db.execute_batch("BEGIN IMMEDIATE").unwrap(),
        }
        let expected = fs::read(&path).unwrap();
        let id = staged.claim.operation;
        assert_eq!(staged.finish(), Err(Issue::Reconcile));
        drop(db);
        drop(staged);
        let registry = Registry::open(&state, &checkout).unwrap();
        assert_eq!(registry.registered(), Ok(None));
        assert_eq!(registry.pending(), Ok(Some(id)));
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert!(root.0.join("private/intent").is_file());
        let decision = RegistrationReview::new(&state, &private, &checkout);
        if change == "busy" {
            let receipt = decision.unwrap().approve_registration().unwrap();
            assert_eq!(registry.registered(), Ok(Some(receipt)));
        } else {
            assert!(decision.is_err());
        }
    }
}

#[test]
fn a_changed_private_plan_invalidates_a_live_approval() {
    for field in ["project", "main", "fingerprint"] {
        let root = Fixture::new();
        let [checkout, state, private] = fresh(&root.0);
        let review = checkout.review_adoption().unwrap();
        let staged = Proposal::new(&state, &private, &review)
            .unwrap()
            .approve()
            .stage()
            .unwrap();
        let db = Connection::open(root.0.join("state/registry.sqlite3")).unwrap();
        let sql = format!("UPDATE setup_plan SET {field}=randomblob(length({field}))");
        assert_eq!(db.execute(&sql, []).unwrap(), 1);
        assert_eq!(
            staged.register(),
            Err(Issue::Registry(registry::Issue::Conflict))
        );
        assert!(!root.0.join("checkout/.slingy").try_exists().unwrap());
        assert!(root.0.join("private/pending").is_file());
        assert_eq!(
            Registry::open(&state, &checkout).unwrap().registered(),
            Ok(None)
        );
    }
}

#[test]
fn staging_a_definition_in_git_and_deleting_the_working_copy_blocks_approved_setup() {
    for before in [true, false] {
        let root = Fixture::new();
        let [checkout, state, private] = fresh(&root.0);
        let repo = root.0.join("checkout");
        init(&repo, ObjectFormat::Sha1);
        let insert = || {
            fs::write(repo.join(".slingy"), "keep in Git").unwrap();
            git(&repo, &["add", "--", ".slingy"]);
            fs::remove_file(repo.join(".slingy")).unwrap();
        };
        if before {
            insert();
        }
        let review = checkout.review_adoption().unwrap();
        let approval = Proposal::new(&state, &private, &review).unwrap().approve();
        if before {
            assert_eq!(approval.stage().unwrap_err(), Issue::Git);
            assert_eq!(fs::read_dir(root.0.join("state")).unwrap().count(), 0);
        } else {
            let staged = approval.stage().unwrap();
            insert();
            assert_eq!(staged.register(), Err(Issue::Git));
            assert!(root.0.join("private/pending").is_file());
        }
        assert_eq!(git(&repo, &["show", ":.slingy"]), b"keep in Git");
        assert!(!repo.join(".slingy").try_exists().unwrap());
    }
}

#[test]
fn a_second_interruption_after_a_resumed_move_only_needs_registration() {
    let root = Fixture::new();
    let [checkout, state, private] = fresh(&root.0);
    let review = checkout.review_adoption().unwrap();
    let staged = Proposal::new(&state, &private, &review)
        .unwrap()
        .approve()
        .stage()
        .unwrap();
    let project = u128::from_le_bytes(staged.claim.project);
    let main = u128::from_le_bytes(staged.claim.main);
    drop(staged);
    let decision = InstallationReview::new(&state, &private, &checkout).unwrap();
    // Another SQLite writer can allow the preflight read but prevent a
    // commit. Losing that race must leave both the file and receipt recoverable.
    let db = Connection::open(root.0.join("state/registry.sqlite3")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(decision.approve_installation(), Err(Issue::Reconcile));
    drop(db);
    let path = root.0.join("checkout/.slingy");
    let installed = fs::metadata(&path).unwrap();
    assert!(InstallationReview::new(&state, &private, &checkout).is_err());
    let result = RegistrationReview::new(&state, &private, &checkout)
        .unwrap()
        .approve_registration()
        .unwrap();
    assert_eq!(result.project_id(), project);
    assert_eq!(result.main_id(), main);
    assert_eq!(fs::metadata(&path).unwrap().ino(), installed.ino());
}

#[test]
fn a_git_change_after_a_recovery_review_stops_the_installation() {
    let root = Fixture::new();
    let [checkout, state, private] = fresh(&root.0);
    let repo = root.0.join("checkout");
    init(&repo, ObjectFormat::Sha256);
    let review = checkout.review_adoption().unwrap();
    drop(
        Proposal::new(&state, &private, &review)
            .unwrap()
            .approve()
            .stage()
            .unwrap(),
    );
    let decision = InstallationReview::new(&state, &private, &checkout).unwrap();
    fs::write(repo.join(".slingy"), "staged by developer").unwrap();
    git(&repo, &["add", "--", ".slingy"]);
    fs::remove_file(repo.join(".slingy")).unwrap();
    assert_eq!(decision.approve_installation(), Err(Issue::Git));
    assert_eq!(git(&repo, &["show", ":.slingy"]), b"staged by developer");
    assert!(!repo.join(".slingy").try_exists().unwrap());
    assert!(root.0.join("private/pending").is_file());
}

#[test]
fn a_committed_definition_removed_while_deciding_stays_deleted() {
    for recovering in [false, true] {
        let root = Fixture::new();
        let [checkout, state, private] = fresh(&root.0);
        let repo = root.0.join("checkout");
        init(&repo, ObjectFormat::Sha1);
        let review = checkout.review_adoption().unwrap();
        let approval = Proposal::new(&state, &private, &review).unwrap().approve();
        let delete = || {
            fs::write(repo.join(".slingy"), "developer file").unwrap();
            git(&repo, &["add", "--", ".slingy"]);
            git(&repo, &["commit", "-qm", "Track the definition"]);
            git(&repo, &["rm", "-q", "--", ".slingy"]);
            fs::read(repo.join(".git/index")).unwrap()
        };
        let index = if recovering {
            drop(approval.stage().unwrap());
            let decision = InstallationReview::new(&state, &private, &checkout).unwrap();
            let index = delete();
            assert_eq!(decision.approve_installation(), Err(Issue::Git));
            assert!(root.0.join("private/pending").is_file());
            index
        } else {
            let index = delete();
            assert_eq!(approval.stage().unwrap_err(), Issue::Git);
            assert_eq!(fs::read_dir(root.0.join("state")).unwrap().count(), 0);
            index
        };
        assert!(!repo.join(".slingy").try_exists().unwrap());
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        assert_eq!(git(&repo, &["show", "HEAD:.slingy"]), b"developer file");
    }
}

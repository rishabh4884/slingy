//! Recover the private draft before any checkout write has occurred.
use super::*;
use slingy_platform::recovery::{Placement, observe_definition};
use slingy_platform::setup::{InstallationReview, RegistrationReview};

const TARGET: &str = "work/repo/.slingy";
const PENDING: &str = "staging/pending";

fn interrupted() -> Fixture {
    let f = Fixture::new();
    let [state, staging, checkout] = f.locations();
    let review = checkout.review_adoption().unwrap();
    let proposal = Proposal::new(&state, &staging, &review).unwrap();
    let staged = proposal.approve().stage().unwrap();
    assert!(InstallationReview::new(&state, &staging, &checkout).is_err());
    drop(staged);
    f
}

#[test]
fn review_holds_no_operation_or_registry_lock_and_cancellation_keeps_the_draft() {
    let f = interrupted();
    let [state, staging, checkout] = f.locations();
    let private = f.snapshot("staging");
    let database = f.snapshot("state");
    {
        let review = InstallationReview::new(&state, &staging, &checkout).unwrap();
        let draft = fs::read_to_string(f.0.join(PENDING)).unwrap();
        assert_eq!(review.draft().text, draft);
        assert!(review.bindings().local_packages.is_empty());
        assert_eq!(
            observe_definition(&checkout, &staging, f.pending()),
            Ok(Placement::Staged)
        );
    }
    assert_eq!(f.snapshot("state"), database);
    assert_eq!(f.snapshot("staging"), private);
    f.assert_original_checkout();
}

#[test]
fn competing_approvals_move_the_exact_draft_once_and_publish_one_receipt() {
    let f = interrupted();
    let [state, staging, checkout] = f.locations();
    let pending = f.0.join(PENDING);
    let inode = fs::metadata(&pending).unwrap().ino();
    let bytes = fs::read(&pending).unwrap();
    let first = InstallationReview::new(&state, &staging, &checkout).unwrap();
    let second = InstallationReview::new(&state, &staging, &checkout).unwrap();
    let (a, b) = std::thread::scope(|scope| {
        let other = scope.spawn(|| first.approve_installation());
        let b = second.approve_installation();
        (other.join().unwrap(), b)
    });
    let ((Ok(receipt), Err(_)) | (Err(_), Ok(receipt))) = (a, b) else {
        panic!("expected one successful installation");
    };
    assert!(!pending.try_exists().unwrap());
    assert_eq!(fs::metadata(f.0.join(TARGET)).unwrap().ino(), inode);
    assert_eq!(fs::read(f.0.join(TARGET)).unwrap(), bytes);
    assert!(InstallationReview::new(&state, &staging, &checkout).is_err());
    assert!(RegistrationReview::new(&state, &staging, &checkout).is_err());
    let registry = Registry::open(&state, &checkout).unwrap();
    assert_eq!(registry.registered().unwrap(), Some(receipt));
    assert_eq!(registry.pending().unwrap(), None);
}

#[test]
fn a_move_while_reviewing_requires_a_separate_registration_decision() {
    let f = interrupted();
    let [state, staging, checkout] = f.locations();
    let id = f.pending();
    let review = InstallationReview::new(&state, &staging, &checkout).unwrap();
    let installed = f.0.join(TARGET);
    fs::rename(f.0.join(PENDING), &installed).unwrap();
    let inode = fs::metadata(&installed).unwrap().ino();
    assert!(review.approve_installation().is_err());
    assert_eq!(f.pending(), id);
    assert!(InstallationReview::new(&state, &staging, &checkout).is_err());
    assert!(RegistrationReview::new(&state, &staging, &checkout).is_ok());
    assert_eq!(fs::metadata(installed).unwrap().ino(), inode);
}

#[test]
fn a_late_editor_file_or_symbolic_link_stays_in_place() {
    for link in [false, true] {
        let f = interrupted();
        let [state, staging, checkout] = f.locations();
        let private = f.snapshot("staging");
        let id = f.pending();
        let review = InstallationReview::new(&state, &staging, &checkout).unwrap();
        let path = f.0.join(TARGET);
        if link {
            symlink(f.0.join("editor"), &path).unwrap();
            fs::write(f.0.join("editor"), "editor data").unwrap();
        } else {
            fs::write(&path, "editor data").unwrap();
        }
        let original = fs::symlink_metadata(&path).unwrap();
        assert!(review.approve_installation().is_err());
        assert_eq!(fs::symlink_metadata(&path).unwrap().ino(), original.ino());
        assert_eq!(fs::read(path).unwrap(), b"editor data");
        assert_eq!(f.snapshot("staging"), private);
        assert_eq!(f.pending(), id);
    }
}

#[test]
fn recheck_the_hidden_source_and_the_private_plan_before_moving_anything() {
    for edit_source in [false, true] {
        let f = interrupted();
        let [state, staging, checkout] = f.locations();
        let private = f.snapshot("staging");
        let id = f.pending();
        let review = InstallationReview::new(&state, &staging, &checkout).unwrap();
        if edit_source {
            fs::write(f.0.join("work/repo/uv.lock"), LOCK.replace("one", "two")).unwrap();
        } else {
            let db = rusqlite::Connection::open(f.0.join("state/registry.sqlite3")).unwrap();
            assert_eq!(
                db.execute("UPDATE setup_plan SET gaps=gaps+1", []).unwrap(),
                1
            );
        }
        assert!(review.approve_installation().is_err());
        assert!(InstallationReview::new(&state, &staging, &checkout).is_err());
        assert!(!f.0.join(TARGET).try_exists().unwrap());
        assert_eq!(f.snapshot("staging"), private);
        assert_eq!(f.pending(), id);
    }
}

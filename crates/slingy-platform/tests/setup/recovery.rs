//! Supply the missing registration decision after the fixture's rename.
//! The recovering controller never gets the original proposal or IDs.
use super::*;
use slingy_platform::{recovery, registry::Reservation, setup::RegistrationReview};

fn install(f: &Fixture) {
    let target = f.0.join("work/repo/.slingy");
    assert!(!target.try_exists().unwrap());
    fs::rename(f.0.join("staging/pending"), target).unwrap();
}

fn installed(f: &Fixture) -> (u64, Vec<u8>) {
    let file = f.0.join("work/repo/.slingy");
    (
        fs::symlink_metadata(&file).unwrap().ino(),
        fs::read(file).unwrap(),
    )
}

fn interrupted(existing: bool) -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.0.join("work/repo/pyproject.toml"),
        format!("{MANIFEST}\n[tool.uv.sources]\nwidget={{path='../canary-private'}}"),
    )
    .unwrap();
    let [state, staging, checkout] = f.locations();
    if existing {
        Registry::create(&state, &checkout).unwrap();
    }
    let review = checkout.review_adoption().unwrap();
    let proposal = Proposal::new(&state, &staging, &review).unwrap();
    assert_eq!(proposal.creates_registry(), !existing);
    let staged = proposal.approve().stage().unwrap();
    install(&f);
    // Placement alone cannot establish that the original owner is gone.
    assert!(RegistrationReview::new(&state, &staging, &checkout).is_err());
    drop(staged);
    f
}

#[test]
fn cancellation_preserves_evidence_and_approval_records_main_without_reinstalling() {
    for existing in [false, true] {
        let f = interrupted(existing);
        let [state, staging, checkout] = f.locations();
        let pending = f.pending();
        let before = installed(&f);
        let intent = f.snapshot("staging");
        let database = f.snapshot("state");
        {
            let review = RegistrationReview::new(&state, &staging, &checkout).unwrap();
            assert_eq!(review.draft().path, ".slingy");
            assert_eq!(review.draft().text.as_bytes(), before.1);
            let local = &review.bindings().local_packages;
            assert_eq!(local.len(), 1);
            assert_eq!(local[0].names, ["widget"]);
            assert!(!format!("{review:?} {:?} {:?}", review.draft(), local).contains("canary"));
        }
        assert_eq!(f.snapshot("state"), database);
        assert_eq!(f.pending(), pending);
        assert_eq!(installed(&f), before);
        assert_eq!(f.snapshot("staging"), intent);

        let review = RegistrationReview::new(&state, &staging, &checkout).unwrap();
        let registered = review.approve_registration().unwrap();
        assert_eq!(registered.project_name(), "reader");
        assert_eq!(registered.revision(), 1);
        let registry = Registry::open(&state, &checkout).unwrap();
        assert_eq!(registry.pending().unwrap(), None);
        assert_eq!(registry.registered().unwrap(), Some(registered));
        assert!(RegistrationReview::new(&state, &staging, &checkout).is_err());
        assert_eq!(installed(&f), before);
        assert_eq!(f.snapshot("staging"), intent);
    }
}

#[test]
fn two_live_reviews_can_overlap_but_only_one_can_register() {
    let f = interrupted(false);
    let [state, staging, checkout] = f.locations();
    let before = installed(&f);
    let first = RegistrationReview::new(&state, &staging, &checkout).unwrap();
    // A human decision must hold neither the operation nor registry lock.
    let id = f.pending();
    assert_eq!(
        recovery::observe_definition(&checkout, &staging, id),
        Ok(recovery::Placement::InCheckout)
    );
    let second = RegistrationReview::new(&state, &staging, &checkout).unwrap();
    let (a, b) = std::thread::scope(|scope| {
        let other = scope.spawn(|| first.approve_registration());
        let b = second.approve_registration();
        (other.join().unwrap(), b)
    });
    let ((Ok(receipt), Err(_)) | (Err(_), Ok(receipt))) = (a, b) else {
        panic!("expected exactly one registration");
    };
    let registry = Registry::open(&state, &checkout).unwrap();
    assert_eq!(registry.registered().unwrap(), Some(receipt));
    assert_eq!(installed(&f), before);
}

#[test]
fn registration_review_cannot_finish_a_pending_rename() {
    let f = Fixture::new();
    let [state, staging, checkout] = f.locations();
    let review = checkout.review_adoption().unwrap();
    let proposal = Proposal::new(&state, &staging, &review).unwrap();
    drop(proposal.approve().stage().unwrap());
    let pending = f.pending();
    let before = f.snapshot("staging");
    assert!(RegistrationReview::new(&state, &staging, &checkout).is_err());
    assert_eq!(f.pending(), pending);
    assert_eq!(f.snapshot("staging"), before);
    f.assert_original_checkout();
}

#[test]
fn a_late_change_blocks_approval_and_a_fresh_review() {
    for change in ["lock", "intent", "definition", "claim"] {
        let f = interrupted(false);
        let [state, staging, checkout] = f.locations();
        let pending = f.pending();
        let review = RegistrationReview::new(&state, &staging, &checkout).unwrap();
        match change {
            "lock" => fs::write(f.0.join("work/repo/uv.lock"), LOCK.replace("one", "two")).unwrap(),
            "intent" => fs::remove_file(f.0.join("staging/intent")).unwrap(),
            "definition" => fs::write(f.0.join("work/repo/.slingy"), "editor change").unwrap(),
            _ => {
                let db = rusqlite::Connection::open(f.0.join("state/registry.sqlite3")).unwrap();
                assert_eq!(
                    db.execute("UPDATE setup_plan SET created_registry=0", [])
                        .unwrap(),
                    1
                );
            }
        }
        let before = installed(&f);
        let private = f.snapshot("staging");
        assert!(review.approve_registration().is_err(), "{change}");
        assert!(
            RegistrationReview::new(&state, &staging, &checkout).is_err(),
            "{change}"
        );
        assert_eq!(f.pending(), pending);
        assert_eq!(installed(&f), before);
        assert_eq!(f.snapshot("staging"), private);
    }
}

#[test]
fn another_staging_directory_cannot_supply_evidence() {
    let f = interrupted(false);
    let [state, staging, checkout] = f.locations();
    directory(&f.0.join("other"));
    fs::copy(f.0.join("staging/intent"), f.0.join("other/intent")).unwrap();
    let other = f.select("other");
    assert!(RegistrationReview::new(&state, &other, &checkout).is_err());
    assert!(RegistrationReview::new(&state, &staging, &checkout).is_ok());
}

#[test]
fn an_unbound_reservation_and_matching_staging_record_cannot_register_main() {
    let f = Fixture::new();
    let [state, staging, checkout] = f.locations();
    let mut registry = Registry::create(&state, &checkout).unwrap();
    let Reservation::Created(id) = registry.reserve().unwrap() else {
        panic!("expected a new reservation");
    };
    let review = checkout.review_adoption().unwrap();
    let prepared = recovery::stage_definition(&review, &staging, id).unwrap();
    install(&f);
    drop(prepared);
    let evidence = recovery::recheck_definition(&checkout, &staging, id).unwrap();
    assert_eq!(evidence.placement, recovery::Placement::InCheckout);
    assert_eq!(evidence.inputs, recovery::InputStatus::Match);
    let before = installed(&f);
    assert!(RegistrationReview::new(&state, &staging, &checkout).is_err());
    assert_eq!(f.pending(), id);
    assert_eq!(installed(&f), before);
}

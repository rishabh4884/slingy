//! A marker-free checkout and an operation directory can look identical.
//! Their roles in a shared registry must still be mutually exclusive.
use super::*;
use slingy_platform::registry::Reservation;
use slingy_platform::setup::InstallationReview;

#[test]
fn an_empty_reserved_checkout_and_its_relatives_cannot_stage_another_project() {
    for (reserved, stage) in [
        ("staging", "staging"),
        ("staging", "staging/child"),
        ("staging/child", "staging"),
    ] {
        let f = Fixture::new();
        if reserved != stage {
            directory(&f.0.join("staging/child"));
        }
        let [state, _, checkout] = f.locations();
        let owner = f.select(reserved);
        let id = Registry::create(&state, &owner).unwrap().reserve().unwrap();
        if reserved == "staging/child" {
            // Empty the parent so a check for existing files alone cannot
            // protect the reserved location while the checkout is away.
            fs::rename(f.0.join(reserved), f.0.join("away")).unwrap();
        }
        let staging = f.select(stage);
        let review = checkout.review_adoption().unwrap();
        assert!(
            Proposal::new(&state, &staging, &review)
                .and_then(|proposal| proposal.approve().stage())
                .is_err(),
            "{reserved} reserved, {stage} selected for staging"
        );
        assert!(f.snapshot(stage).is_empty());
        assert_eq!(
            Registry::open(&state, &checkout)
                .unwrap()
                .pending()
                .unwrap(),
            None
        );
        if reserved == "staging/child" {
            fs::rename(f.0.join("away"), f.0.join(reserved)).unwrap();
        }
        let Reservation::Created(original) = id else {
            panic!("expected a new reservation");
        };
        assert_eq!(
            Registry::open(&state, &owner).unwrap().pending().unwrap(),
            Some(original)
        );
        f.assert_original_checkout();
    }
}

#[test]
fn pending_and_completed_staging_exclude_overlapping_checkouts_but_allow_siblings() {
    for complete in [false, true] {
        let f = Fixture::new();
        directory(&f.0.join("staging/operation"));
        directory(&f.0.join("staging/sibling"));
        let [state, _, checkout] = f.locations();
        let staging = f.select("staging/operation");
        let review = checkout.review_adoption().unwrap();
        let staged = Proposal::new(&state, &staging, &review)
            .unwrap()
            .approve()
            .stage()
            .unwrap();
        if complete {
            staged.register().unwrap();
        } else {
            drop(staged);
        }
        directory(&f.0.join("staging/operation/child"));
        for candidate in ["staging", "staging/operation", "staging/operation/child"] {
            let selected = f.select(candidate);
            assert!(
                Registry::open(&state, &selected)
                    .and_then(|mut r| r.reserve())
                    .is_err(),
                "{candidate} accepted, completed={complete}"
            );
        }
        let sibling = f.select("staging/sibling");
        let mut registry = Registry::open(&state, &sibling).unwrap();
        let Reservation::Created(id) = registry.reserve().unwrap() else {
            panic!("sibling checkout did not receive its own reservation");
        };
        assert_eq!(registry.reserve().unwrap(), Reservation::Existing(id));
        let original = Registry::open(&state, &checkout).unwrap();
        assert_eq!(original.registered().unwrap().is_some(), complete);
        assert_eq!(original.pending().unwrap().is_none(), complete);
    }
}

#[test]
fn another_operation_cannot_nest_in_a_private_draft_area() {
    let f = Fixture::new();
    let [state, staging, checkout] = f.locations();
    let review = checkout.review_adoption().unwrap();
    drop(
        Proposal::new(&state, &staging, &review)
            .unwrap()
            .approve()
            .stage()
            .unwrap(),
    );
    let original = f.pending();
    project(&f.0.join("work/other"));
    directory(&f.0.join("staging/nested"));
    directory(&f.0.join("sibling"));
    let second = f.select("work/other");
    let second_review = second.review_adoption().unwrap();
    let nested = f.select("staging/nested");
    assert!(
        Proposal::new(&state, &nested, &second_review)
            .unwrap()
            .approve()
            .stage()
            .is_err()
    );
    assert!(f.snapshot("staging/nested").is_empty());
    assert_eq!(Registry::open(&state, &second).unwrap().pending(), Ok(None));
    assert_eq!(f.pending(), original);
    let sibling = f.select("sibling");
    let staged = Proposal::new(&state, &sibling, &second_review)
        .unwrap()
        .approve()
        .stage()
        .unwrap();
    staged.register().unwrap();
    assert_eq!(f.pending(), original);
}

#[test]
fn missing_or_changed_staging_ancestry_blocks_a_live_approval_and_fresh_recovery() {
    for edit in [
        "DELETE FROM staging_ancestor",
        "DELETE FROM staging_root",
        "UPDATE staging_root SET root=zeroblob(16)",
        "UPDATE staging_ancestor SET ancestor=zeroblob(16) WHERE rowid=(SELECT min(rowid) FROM staging_ancestor)",
        "UPDATE tree_check SET staging=zeroblob(32)",
        "UPDATE tree_check SET checkout=zeroblob(32)",
        "DELETE FROM tree_check",
    ] {
        let f = Fixture::new();
        let [state, staging, checkout] = f.locations();
        let review = checkout.review_adoption().unwrap();
        drop(
            Proposal::new(&state, &staging, &review)
                .unwrap()
                .approve()
                .stage()
                .unwrap(),
        );
        let before = f.snapshot("staging");
        let decision = InstallationReview::new(&state, &staging, &checkout).unwrap();
        let mut parent = Registry::open(&state, &staging).unwrap();
        let db = rusqlite::Connection::open(f.0.join("state/registry.sqlite3")).unwrap();
        assert!(db.execute(edit, []).unwrap() > 0);
        drop(db);
        assert!(decision.approve_installation().is_err(), "{edit}");
        assert!(
            InstallationReview::new(&state, &staging, &checkout).is_err(),
            "{edit}"
        );
        assert_eq!(
            parent.reserve(),
            Err(slingy_platform::registry::Issue::Invalid)
        );
        assert!(Registry::open(&state, &staging).is_err());
        assert_eq!(f.snapshot("staging"), before);
        f.assert_original_checkout();
    }
}

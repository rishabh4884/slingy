//! Cross-check Bag capture with the real generation locks and history.
//! No checkout code runs, and all files live under the disposable Main.
use super::{LAYOUT, RequireIdle, check, prepare, stage, with_main};
use slingy_platform::setup::bag::{CaptureError, CaptureLimits};
use slingy_platform::supervision::{RecoveryWatch, ReserveError};
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::AtomicBool;

#[test]
fn capture_waits_for_both_readers_and_confirmed_trial_cleanup() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let (initial, prefix) = check(prepare(&builds), bindings);
        let first = initial
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        let review = || store.review_capture(checkout, CaptureLimits::default(), &cancel);
        let reader = builds
            .pin_active_approved(LAYOUT, bindings, &cancel)
            .unwrap();
        assert_eq!(review().err(), Some(CaptureError::Busy));
        drop(reader);

        let candidate = prepare(&builds);
        let earlier = review().unwrap();
        let reservation = candidate.reserve_trial_approved().unwrap();
        let location = prefix.parent().unwrap().join("generation-trial-v1");
        let directory = File::open(&location).unwrap();
        let marker = location.join(".active");
        let original = fs::symlink_metadata(&marker).unwrap().ino();
        let watch = RecoveryWatch::attach(&directory).unwrap();
        assert_eq!(review().err(), Some(CaptureError::Busy));
        assert_eq!(
            earlier.copy_approved(&cancel).err(),
            Some(CaptureError::Busy)
        );

        // No worker was launched on this reservation. The controller lost its
        // live lock, but a fresh observer cannot take over its cleanup decision.
        drop(reservation);
        assert_eq!(review().err(), Some(CaptureError::Busy));
        assert_eq!(
            RecoveryWatch::attach(&directory).err(),
            Some(ReserveError::RecoveryRequired)
        );
        assert_eq!(fs::symlink_metadata(&marker).unwrap().ino(), original);
        assert_eq!(
            store.generation_checkpoint(checkout, None).unwrap(),
            Some(first)
        );
        watch.claim().unwrap().release_after_cleanup().unwrap();

        let capture = review().unwrap().copy_approved(&cancel).unwrap();
        assert!(capture.directory().metadata().unwrap().is_dir());
        let history = store.generation_history(checkout, None, 4).unwrap();
        assert_eq!(history.active(), Some(first));
        assert_eq!(history.entries().len(), 1);
        let pinned = builds
            .pin_active_approved(LAYOUT, bindings, &cancel)
            .unwrap();
        assert_eq!(pinned.prefix(), prefix);
    });
}

#[test]
fn a_checkpoint_switch_invalidates_capture_even_when_project_files_stay_the_same() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let (initial, _) = check(prepare(&builds), bindings);
        let first = initial
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        let (next, _) = check(prepare(&builds), bindings);
        let review = || store.review_capture(checkout, CaptureLimits::default(), &cancel);
        let stale = review().unwrap();
        let second = next
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        assert_ne!(second.id(), first.id());
        assert_eq!(
            stale.copy_approved(&cancel).err(),
            Some(CaptureError::Changed)
        );
        let _fresh = review().unwrap().copy_approved(&cancel).unwrap();
        let history = store.generation_history(checkout, None, 4).unwrap();
        assert_eq!(history.active(), Some(second));
        assert_eq!(history.entries().len(), 2);
    });
}

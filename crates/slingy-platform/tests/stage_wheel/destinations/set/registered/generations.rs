//! Exercise the transition with real reservations and a fixed system worker.
//! Only the measurements are synthetic. No checkout code is executed.
use super::{Fixture, LIMITS, SHARED, registered, stage};
use slingy_core::inspection::plan::Measurement;
use slingy_platform::setup::generation::{
    CheckedGeneration,
    Coexistence::{Compatible, RequireIdle},
    GenerationCandidate, GenerationChange, GenerationError as Error, GenerationLayout,
};
use slingy_platform::setup::{SetupStore, StagedBuilds};
use slingy_platform::supervision::{DirectOutcome, DirectSession, Reservation};
use slingy_platform::{GenerationBindings, ProjectLocation};
use std::fs::{self, File};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[path = "generations/capture.rs"]
mod capture;
#[path = "generations/standard_library.rs"]
mod standard_library;

const WAIT: Duration = Duration::from_secs(5);
const LAYOUT: GenerationLayout<'static> = GenerationLayout {
    limits: LIMITS,
    scheme: SHARED,
    reserved: &["bin/python"],
    max_directories: 32,
    reserve_bytes: 0,
};
const MODULE: &str = "lib/site/shared/b.py";

fn with_main(test: impl FnOnce(&Path, &SetupStore<'_>, &ProjectLocation, GenerationBindings<'_>)) {
    registered(|root, store, checkout, _| {
        // Some distributions use hard-linked multicall coreutils. Bind a
        // single resolved shell instead, with only the literal exits below.
        let shell = Path::new("/bin/sh").canonicalize().unwrap();
        let bindings = GenerationBindings {
            executables: &[&shell],
            max_executable_bytes: 16 * 1024 * 1024,
            inputs: &[],
            provider: [1; 32],
        };
        test(root, store, checkout, bindings);
    });
}

fn with_session<T>(test: impl FnOnce(&mut DirectSession) -> T) -> T {
    let private = Fixture::new();
    let directory = File::open(&private.0).unwrap();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), WAIT);
    let result = test(&mut session);
    if session.outcome() == DirectOutcome::Open {
        session.shutdown(WAIT);
    }
    session
        .into_reservation()
        .unwrap_or_else(|_| panic!("worker collection incomplete"))
        .release_after_cleanup()
        .unwrap();
    result
}

fn run(session: &mut DirectSession, bindings: GenerationBindings<'_>, expected: DirectOutcome) {
    let fail = expected == DirectOutcome::Failed;
    let mut command = Command::new(bindings.executables[0]);
    command
        .arg0("sh")
        .args(["-c", if fail { "exit 1" } else { "exit 0" }])
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    session.spawn(command).unwrap();
    if expected == DirectOutcome::Cancelled {
        session.cancel(WAIT);
    } else {
        session.shutdown(WAIT);
    }
    assert_eq!(session.outcome(), expected);
}

fn prepare<'s>(builds: &'s StagedBuilds<'_>) -> GenerationCandidate<'s> {
    builds
        .review_generation(LAYOUT)
        .unwrap()
        .prepare_approved(&AtomicBool::new(false))
        .unwrap()
}

fn check<'s>(
    candidate: GenerationCandidate<'s>,
    bindings: GenerationBindings<'_>,
) -> (CheckedGeneration<'s>, PathBuf) {
    let mut prefix = PathBuf::new();
    let checked = with_session(|session| {
        candidate
            .verify_approved(
                bindings,
                session,
                &AtomicBool::new(false),
                |trial, session| {
                    prefix = trial.prefix().to_owned();
                    assert_eq!(fs::read(prefix.join(MODULE)).unwrap(), b"payload\n");
                    run(session, bindings, DirectOutcome::ExitedCleanly);
                    trial.measure("score", "quality", Measurement::Metric("10"))
                },
            )
            .unwrap()
    });
    (checked, prefix)
}

#[test]
fn file_owners_follow_the_selected_build_order_and_exact_relocated_destinations() {
    registered(|_, store, checkout, _| {
        // Stage the second lock entry first. It places b.py under the
        // shared library through its .data/platlib directory.
        let builds = stage(store, checkout);
        let proposal = builds.review_generation(LAYOUT).unwrap();
        let selected = builds.selection().selected();
        assert_eq!(proposal.file_owner(MODULE), Some(0));
        assert_eq!(selected[0].0.name, "two");
        assert_eq!(proposal.file_owner("lib/site/shared/a.py"), Some(1));
        assert_eq!(selected[1].0.name, "one");
        for path in [
            "",
            "lib/site/shared",
            "lib/site/shared/__init__.py",
            "bin/python",
            "two-1.data/platlib/shared/b.py",
            "shared/b.py",
            "lib/site/shared/B.py",
            "/lib/site/shared/b.py",
            "lib//site/shared/b.py",
            "lib/site/./shared/b.py",
            "lib/site/shared/../shared/b.py",
            "lib/site/shared/b.py/",
            "lib/site/shared/b.py/part",
        ] {
            assert_eq!(proposal.file_owner(path), None, "{path:?}");
        }
    });
}

#[test]
fn history_distinguishes_an_empty_main_from_an_unknown_checkpoint_or_invalid_page() {
    with_main(|_, store, checkout, _| {
        let page = |through, limit| store.generation_history(checkout, through, limit);
        let empty = page(None, 128).unwrap();
        assert_eq!(empty.active(), None);
        assert_eq!(empty.next_through(), None);
        assert!(empty.entries().is_empty());
        assert_eq!(page(Some(1), 1).err(), Some(Error::UnknownCheckpoint));
        for (through, limit) in [(None, 0), (None, 129), (Some(0), 1)] {
            assert_eq!(page(through, limit).err(), Some(Error::InvalidPage));
        }
    });
}

#[test]
fn a_restore_between_history_pages_keeps_the_original_cursor_and_reports_the_new_head() {
    with_main(|root, store, checkout, bindings| {
        let builds = stage(store, checkout);
        let cancel = AtomicBool::new(false);
        let activate = |candidate, tools| {
            let (ready, _) = check(candidate, tools);
            ready
                .activate_approved(tools, RequireIdle, &cancel)
                .unwrap()
        };
        let first = activate(prepare(&builds), bindings);
        let second = activate(
            prepare(&builds),
            GenerationBindings {
                provider: [2; 32],
                ..bindings
            },
        );
        let latest = store.generation_history(checkout, None, 1).unwrap();
        assert_eq!(latest.active(), Some(second));
        assert_eq!(latest.entries().len(), 1);
        assert_eq!(latest.entries()[0].checkpoint(), second);
        assert_eq!(latest.next_through(), Some(1));

        let restore = builds
            .review_restore(LAYOUT, first)
            .unwrap()
            .prepare_approved(&cancel)
            .unwrap();
        let third = activate(restore, bindings);
        let older = store
            .generation_history(checkout, latest.next_through(), 2)
            .unwrap();
        assert_eq!(older.active(), Some(third));
        assert_eq!(older.entries().len(), 1);
        assert_eq!(older.entries()[0].checkpoint(), first);
        assert_eq!(older.next_through(), None);

        let all = store.generation_history(checkout, None, 128).unwrap();
        let [restored, switched, original] = all.entries() else {
            panic!("expected a restore, switch and initial selection")
        };
        assert!(restored.same_review(*original));
        assert!(!restored.same_review(*switched));
        for (entry, (checkpoint, change, origin)) in all.entries().iter().zip([
            (third, GenerationChange::Restore, 1),
            (second, GenerationChange::Switch, 2),
            (first, GenerationChange::Initial, 1),
        ]) {
            assert_eq!(entry.checkpoint(), checkpoint);
            assert_eq!(entry.change(), change);
            assert_eq!(entry.first_revision(), origin);
            assert!(entry.published_at() > 0);
        }
        assert_eq!(
            store.generation_history(checkout, Some(4), 128).err(),
            Some(Error::UnknownCheckpoint)
        );
        let debug = format!("{all:?} {:?}", all.entries());
        assert!(!debug.contains(root.to_str().unwrap()));
        assert!(!debug.contains("evidence:") && !debug.contains("content:"));
        assert!(
            !debug
                .split(|c: char| !c.is_ascii_hexdigit())
                .any(|s| s.len() >= 32)
        );
        for id in [first.id(), second.id()] {
            assert!(!debug.contains(&id.to_string()));
        }
    });
}

#[test]
fn compatible_switch_preserves_pins_and_restore_appends_a_reverified_checkpoint() {
    with_main(|root, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let head = || store.generation_checkpoint(checkout, None).unwrap();
        let (initial, first_path) = check(prepare(&builds), bindings);
        assert_eq!(head(), None);
        let first = initial
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        assert_eq!(initial.proposed_checkpoint(), first);
        assert_eq!((first.revision(), first.previous()), (1, None));
        let old = builds
            .pin_active_approved(LAYOUT, bindings, &cancel)
            .unwrap();
        assert_eq!(old.prefix(), first_path);

        // Both proposals saw revision one. Keep one across the round trip
        // to prove that the same generation ID alone cannot revive approval.
        let (stale, _) = check(prepare(&builds), bindings);
        let updated = GenerationBindings {
            provider: [2; 32],
            ..bindings
        };
        let (next, second_path) = check(prepare(&builds), updated);
        assert_eq!(
            next.activate_approved(updated, RequireIdle, &cancel),
            Err(Error::InUse)
        );
        assert_eq!(head(), Some(first));
        let second = next
            .activate_approved(updated, Compatible, &cancel)
            .unwrap();
        assert_eq!(
            (second.revision(), second.previous()),
            (2, Some(first.id()))
        );
        assert_ne!(first.id(), second.id());
        assert_ne!(first_path, second_path);
        let new = builds
            .pin_active_approved(LAYOUT, updated, &cancel)
            .unwrap();
        assert_eq!(new.checkpoint(), second);
        assert_eq!(new.prefix(), second_path);
        assert_eq!(old.checkpoint(), first);
        assert_eq!(fs::read(old.prefix().join(MODULE)).unwrap(), b"payload\n");
        drop(new);

        let proposal = builds.review_restore(LAYOUT, first).unwrap();
        assert!(proposal.space().is_none());
        let restore = proposal.prepare_approved(&cancel).unwrap();
        let (restored, path) = check(restore, bindings);
        assert_eq!(path, first_path);
        assert_eq!(head(), Some(second));
        // A user of an older generation still counts against an idle switch.
        assert_eq!(
            restored.activate_approved(bindings, RequireIdle, &cancel),
            Err(Error::InUse)
        );
        drop(old);
        let third = restored
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        assert_eq!(third.id(), first.id());
        assert_eq!((third.revision(), third.previous()), (3, Some(second.id())));
        assert_eq!(
            stale.activate_approved(bindings, Compatible, &cancel),
            Err(Error::Changed)
        );
        assert_eq!(fs::read(second_path.join(MODULE)).unwrap(), b"payload\n");

        let home = ProjectLocation::open(&root.join("state")).unwrap();
        let fresh = SetupStore::open(&home).unwrap();
        assert_eq!(
            fresh.generation_checkpoint(checkout, None).unwrap(),
            Some(third)
        );
        for entry in [first, second, third] {
            assert_eq!(
                fresh
                    .generation_checkpoint(checkout, Some(entry.revision()))
                    .unwrap(),
                Some(entry)
            );
        }
        let current = stage(&fresh, checkout);
        let pin = current
            .pin_active_approved(LAYOUT, bindings, &cancel)
            .unwrap();
        assert_eq!(pin.prefix(), first_path);
        assert_eq!(pin.checkpoint(), third);
    });
}

#[test]
fn a_live_trial_counts_as_a_reader_and_loses_authority_after_a_compatible_switch() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let (ready, _) = check(prepare(&builds), bindings);
        // Interleave another controller's switch at a known point inside
        // verification, without relying on scheduling or a sleep.
        let result = with_session(|session| {
            prepare(&builds).verify_approved(bindings, session, &cancel, |trial, session| {
                assert_eq!(
                    ready.activate_approved(bindings, RequireIdle, &cancel),
                    Err(Error::InUse)
                );
                ready.activate_approved(bindings, Compatible, &cancel)?;
                run(session, bindings, DirectOutcome::ExitedCleanly);
                trial.measure("score", "quality", Measurement::Metric("10"))
            })
        });
        assert_eq!(result.err(), Some(Error::Changed));
        assert_eq!(
            store.generation_checkpoint(checkout, None).unwrap(),
            Some(ready.proposed_checkpoint())
        );
    });
}

#[test]
fn an_adapter_error_keeps_the_trial_lease_until_its_worker_is_collected() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let (ready, _) = check(prepare(&builds), bindings);
        with_session(|session| {
            let mut worker = None;
            let result =
                prepare(&builds).verify_approved(bindings, session, &cancel, |_, session| {
                    worker = Some(wait_for_input(session, bindings));
                    Err(Error::CheckFailed)
                });
            assert_eq!(result.err(), Some(Error::CheckFailed));
            assert_eq!(
                ready.activate_approved(bindings, RequireIdle, &cancel),
                Err(Error::InUse)
            );
            assert!(session.try_wait(&worker.unwrap()).unwrap().is_none());
            session.shutdown(WAIT);
            assert_eq!(session.outcome(), DirectOutcome::ExitedCleanly);
            assert_eq!(
                ready.activate_approved(bindings, RequireIdle, &cancel),
                Ok(ready.proposed_checkpoint())
            );
        });
    });
}

#[test]
fn an_attached_session_keeps_its_generation_after_the_launcher_drops_the_pin() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let (initial, _) = check(prepare(&builds), bindings);
        let first = initial
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        let pin = builds
            .pin_active_approved(LAYOUT, bindings, &cancel)
            .unwrap();
        let (next, _) = check(prepare(&builds), bindings);
        with_session(|session| {
            pin.attach(session).unwrap();
            assert_eq!(pin.attach(session), Err(Error::Workers));
            let worker = wait_for_input(session, bindings);
            drop(pin);
            assert_eq!(
                next.activate_approved(bindings, RequireIdle, &cancel),
                Err(Error::InUse)
            );
            assert_eq!(
                store.generation_checkpoint(checkout, None).unwrap(),
                Some(first)
            );
            assert!(session.try_wait(&worker).unwrap().is_none());
            session.shutdown(WAIT);
            assert_eq!(session.outcome(), DirectOutcome::ExitedCleanly);
            assert_eq!(
                next.activate_approved(bindings, RequireIdle, &cancel),
                Ok(next.proposed_checkpoint())
            );
        });
    });
}

// Only session shutdown closes the writer. No sleeps or descendants.
fn wait_for_input(
    session: &mut DirectSession,
    bindings: GenerationBindings<'_>,
) -> slingy_platform::supervision::Worker {
    let mut command = Command::new(bindings.executables[0]);
    command
        .arg0("sh")
        .args(["-c", "read -r line; exit 0"])
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    session.spawn(command).unwrap()
}

#[test]
fn a_task_without_checks_cannot_propose_a_working_generation() {
    registered(|root, store, checkout, _| {
        let file = root.join("checkout/.slingy");
        let source = fs::read_to_string(&file).unwrap();
        fs::write(file, source.split_once("check score").unwrap().0).unwrap();
        assert_eq!(
            stage(store, checkout).review_generation(LAYOUT).err(),
            Some(Error::NoChecks)
        );
        assert_eq!(store.generation_checkpoint(checkout, None).unwrap(), None);
    });
}

#[test]
fn a_clean_exit_cannot_excuse_a_missing_wrong_or_duplicate_measurement() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        for measurements in [
            &[][..],
            &[("score", "quality", "9")],
            &[("score", "other", "10")],
            &[("score", "quality", "10"), ("score", "quality", "10")],
            &[("other", "quality", "10"), ("score", "quality", "10")],
        ] {
            let result = with_session(|session| {
                prepare(&builds).verify_approved(bindings, session, &cancel, |trial, session| {
                    run(session, bindings, DirectOutcome::ExitedCleanly);
                    for &(name, subject, value) in measurements {
                        // A faulty adapter ignores measurement failures.
                        let _ = trial.measure(name, subject, Measurement::Metric(value));
                    }
                    Ok(())
                })
            });
            assert_eq!(result.err(), Some(Error::CheckFailed));
        }
        assert_eq!(store.generation_checkpoint(checkout, None).unwrap(), None);
    });
}

#[test]
fn a_matching_measurement_requires_the_original_fresh_session_to_complete_cleanly() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        for outcome in [
            DirectOutcome::NoWorkers,
            DirectOutcome::Failed,
            DirectOutcome::Cancelled,
        ] {
            let result = with_session(|session| {
                prepare(&builds).verify_approved(bindings, session, &cancel, |trial, session| {
                    if outcome == DirectOutcome::NoWorkers {
                        session.shutdown(WAIT);
                    } else {
                        run(session, bindings, outcome);
                    }
                    trial.measure("score", "quality", Measurement::Metric("10"))
                })
            });
            assert_eq!(result.err(), Some(Error::Workers));
        }
        with_session(|previous| {
            run(previous, bindings, DirectOutcome::ExitedCleanly);
            let reused = prepare(&builds).verify_approved(bindings, previous, &cancel, |_, _| {
                panic!("accepted completed session")
            });
            assert_eq!(reused.err(), Some(Error::Workers));
            with_session(|fresh| {
                let swapped =
                    prepare(&builds).verify_approved(bindings, fresh, &cancel, |trial, current| {
                        std::mem::swap(previous, current);
                        trial.measure("score", "quality", Measurement::Metric("10"))
                    });
                std::mem::swap(previous, fresh);
                assert_eq!(swapped.err(), Some(Error::Workers));
            });
        });
        assert_eq!(store.generation_checkpoint(checkout, None).unwrap(), None);
    });
}

#[test]
fn retrying_one_candidate_reuses_the_prefix_and_requires_a_whole_new_trial() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let proposal = builds.review_generation(LAYOUT).unwrap();
        assert!(proposal.space().is_some());
        let id = proposal.id();
        let candidate = proposal.prepare_approved(&cancel).unwrap();
        let mut prefix = PathBuf::new();
        let failed = with_session(|session| {
            candidate.verify_approved(bindings, session, &cancel, |trial, session| {
                prefix = trial.prefix().to_owned();
                run(session, bindings, DirectOutcome::Failed);
                trial.measure("score", "quality", Measurement::Metric("10"))
            })
        });
        assert_eq!(failed.err(), Some(Error::Workers));

        // The previous measurement and this clean exit belong to two
        // different attempts even though the directory is unchanged.
        let incomplete = with_session(|session| {
            candidate.verify_approved(bindings, session, &cancel, |trial, session| {
                assert_eq!(trial.prefix(), prefix);
                run(session, bindings, DirectOutcome::ExitedCleanly);
                Ok(())
            })
        });
        assert_eq!(incomplete.err(), Some(Error::CheckFailed));
        assert_eq!(store.generation_checkpoint(checkout, None).unwrap(), None);

        let ready = with_session(|session| {
            candidate.verify_approved(bindings, session, &cancel, |trial, session| {
                assert_eq!(trial.prefix(), prefix);
                run(session, bindings, DirectOutcome::ExitedCleanly);
                trial.measure("score", "quality", Measurement::Metric("10"))
            })
        })
        .unwrap();
        let first = ready
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        assert_eq!((first.id(), first.revision()), (id, 1));
        let stale = with_session(|session| {
            candidate.verify_approved(bindings, session, &cancel, |_, _| {
                panic!("a stale candidate reached the worker")
            })
        });
        assert_eq!(stale.err(), Some(Error::Changed));
        assert_eq!(
            store.generation_checkpoint(checkout, None).unwrap(),
            Some(first)
        );
    });
}

#[test]
fn cancellation_or_declining_activation_leaves_the_current_generation_untouched() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let (initial, _) = check(prepare(&builds), bindings);
        let first = initial
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();

        let (declined, _) = check(prepare(&builds), bindings);
        let next = declined.proposed_checkpoint().revision();
        drop(declined);

        let late = with_session(|session| {
            prepare(&builds).verify_approved(bindings, session, &cancel, |trial, session| {
                run(session, bindings, DirectOutcome::ExitedCleanly);
                trial.measure("score", "quality", Measurement::Metric("10"))?;
                cancel.store(true, Ordering::Release);
                Ok(())
            })
        });
        assert_eq!(late.err(), Some(Error::Cancelled));
        let (ready, _) = check(prepare(&builds), bindings);
        assert_eq!(
            ready.activate_approved(bindings, RequireIdle, &cancel),
            Err(Error::Cancelled)
        );
        assert_eq!(
            store.generation_checkpoint(checkout, None).unwrap(),
            Some(first)
        );
        assert_eq!(
            store.generation_checkpoint(checkout, Some(next)).unwrap(),
            None
        );
    });
}

#[test]
fn activation_and_reopen_recheck_the_plan_and_external_inputs() {
    with_main(|root, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let sample = root.join("checkout/sample");
        fs::write(&sample, b"old").unwrap();
        let input = checkout.project().snapshot("sample", 3).unwrap().unwrap();
        let bound = GenerationBindings {
            inputs: &[&input],
            ..bindings
        };
        let (initial, _) = check(prepare(&builds), bound);
        let first = initial
            .activate_approved(bound, RequireIdle, &cancel)
            .unwrap();
        let (ready, _) = check(prepare(&builds), bound);
        let changed = GenerationBindings {
            provider: [3; 32],
            ..bound
        };
        assert_eq!(
            ready.activate_approved(changed, Compatible, &cancel),
            Err(Error::Changed)
        );
        assert_eq!(
            builds.pin_active_approved(LAYOUT, changed, &cancel).err(),
            Some(Error::Changed)
        );
        fs::write(&sample, b"new").unwrap();
        assert_eq!(
            ready.activate_approved(bound, Compatible, &cancel),
            Err(Error::Bindings)
        );
        assert_eq!(
            builds.pin_active_approved(LAYOUT, bound, &cancel).err(),
            Some(Error::Bindings)
        );
        let refreshed = checkout.project().snapshot("sample", 3).unwrap().unwrap();
        let now = GenerationBindings {
            inputs: &[&refreshed],
            ..bindings
        };
        assert_eq!(
            ready.activate_approved(now, Compatible, &cancel),
            Err(Error::Changed)
        );
        let (retry, _) = check(prepare(&builds), now);
        fs::write(root.join("checkout/job.py"), "None").unwrap();
        assert_eq!(
            retry.activate_approved(now, Compatible, &cancel),
            Err(Error::Changed)
        );
        assert_eq!(
            store.generation_checkpoint(checkout, None).unwrap(),
            Some(first)
        );
    });
}

#[test]
fn runtime_selection_uses_the_requested_checkpoint_and_rejects_stale_reviews() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let (ready, _) = check(prepare(&builds), bindings);
        let first = ready
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        let recheck = builds
            .review_recheck(LAYOUT)
            .unwrap()
            .prepare_approved(&cancel)
            .unwrap();
        let other = GenerationBindings {
            provider: [2; 32],
            ..bindings
        };
        let providers = [other.provider, bindings.provider, [3; 32]];
        assert_eq!(
            recheck.matching_provider_approved(other, &providers),
            Ok(Some(1))
        );
        let fresh = prepare(&builds);
        assert_eq!(
            fresh.matches_runtime_approved(bindings),
            Err(Error::NoActiveGeneration)
        );
        let (ready, _) = check(fresh, other);
        ready
            .activate_approved(other, RequireIdle, &cancel)
            .unwrap();
        assert_eq!(
            recheck.matches_runtime_approved(bindings),
            Err(Error::Changed)
        );
        assert_eq!(
            recheck.matching_provider_approved(other, &providers),
            Err(Error::Changed)
        );

        let restore = builds
            .review_restore(LAYOUT, first)
            .unwrap()
            .prepare_approved(&cancel)
            .unwrap();
        assert_eq!(restore.matches_runtime_approved(bindings), Ok(true));
        assert_eq!(restore.matches_runtime_approved(other), Ok(false));
        assert_eq!(
            restore.matching_provider_approved(other, &providers),
            Ok(Some(1))
        );
        assert_eq!(
            restore.matching_provider_approved(bindings, &providers[..1]),
            Ok(None)
        );
        // A matching first entry cannot mask an invalid later entry.
        for invalid in [
            &[][..],
            &[bindings.provider, [0; 32]],
            &[bindings.provider, other.provider, bindings.provider],
        ] {
            assert_eq!(
                restore.matching_provider_approved(bindings, invalid),
                Err(Error::Bindings)
            );
        }
        assert_eq!(
            restore.matches_runtime_approved(GenerationBindings {
                provider: [0; 32],
                ..bindings
            }),
            Err(Error::Bindings)
        );
        // A lookup cannot authorize using the base provider in place of
        // the matched one, even with identical executable paths.
        let rejected = with_session(|session| {
            restore.verify_approved(other, session, &cancel, |_, _| {
                panic!("selection bypassed the provider check")
            })
        });
        assert_eq!(rejected.err(), Some(Error::Changed));
    });
}

#[test]
fn new_data_requires_a_fresh_result_but_reuses_the_same_environment() {
    with_main(|root, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let data = ProjectLocation::open(&root.join("candidates")).unwrap();
        let sample = root.join("candidates/sample");
        fs::write(&sample, b"old").unwrap();
        let before = data.project().snapshot("sample", 3).unwrap().unwrap();
        let original = GenerationBindings {
            inputs: &[&before],
            ..bindings
        };
        let (initial, prefix) = check(prepare(&builds), original);
        let first = initial
            .activate_approved(original, RequireIdle, &cancel)
            .unwrap();
        // Keep the original file alive so a fresh extraction cannot reuse
        // its inode and accidentally pass a path-only comparison.
        let module = File::open(prefix.join(MODULE)).unwrap();

        fs::write(&sample, b"new").unwrap();
        let after = data.project().snapshot("sample", 3).unwrap().unwrap();
        let fresh = GenerationBindings {
            inputs: &[&after],
            ..bindings
        };
        assert_eq!(
            builds.pin_active_approved(LAYOUT, fresh, &cancel).err(),
            Some(Error::Changed)
        );
        let recheck = || {
            builds
                .review_recheck(LAYOUT)
                .unwrap()
                .prepare_approved(&cancel)
                .unwrap()
        };
        let changed = GenerationBindings {
            provider: [2; 32],
            ..fresh
        };
        let rejected = with_session(|session| {
            recheck().verify_approved(changed, session, &cancel, |_, _| {
                panic!("a different provider reached the recheck worker")
            })
        });
        assert_eq!(rejected.err(), Some(Error::Changed));

        let candidate = recheck();
        assert_eq!(
            candidate.matches_runtime_approved(original),
            Err(Error::Bindings)
        );
        assert_eq!(candidate.matches_runtime_approved(changed), Ok(false));
        assert_eq!(candidate.matches_runtime_approved(fresh), Ok(true));
        let providers = [fresh.provider, changed.provider];
        assert_eq!(
            candidate.matching_provider_approved(original, &providers),
            Err(Error::Bindings)
        );
        assert_eq!(
            candidate.matching_provider_approved(changed, &providers),
            Ok(Some(0))
        );
        let (ready, reused) = check(candidate, fresh);
        assert_eq!(reused, prefix);
        assert_eq!(
            store.generation_checkpoint(checkout, None).unwrap(),
            Some(first)
        );
        let second = ready
            .activate_approved(fresh, RequireIdle, &cancel)
            .unwrap();
        assert_eq!(second.id(), first.id());
        assert_eq!(
            (second.revision(), second.previous()),
            (2, Some(first.id()))
        );
        let page = store.generation_history(checkout, None, 2).unwrap();
        let recheck = &page.entries()[0];
        assert_eq!(recheck.checkpoint(), second);
        assert_eq!(recheck.change(), GenerationChange::Recheck);
        assert_eq!(recheck.first_revision(), first.revision());
        assert!(!recheck.same_review(page.entries()[1]));
        assert_eq!(
            builds.pin_active_approved(LAYOUT, original, &cancel).err(),
            Some(Error::Bindings)
        );
        let pin = builds.pin_active_approved(LAYOUT, fresh, &cancel).unwrap();
        assert_eq!(pin.checkpoint(), second);
        assert_eq!(pin.prefix(), prefix);
        let before = module.metadata().unwrap();
        let after = fs::metadata(pin.prefix().join(MODULE)).unwrap();
        assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
    });
}

#[test]
fn an_unchanged_recheck_returns_the_current_checkpoint_without_appending() {
    with_main(|_, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        assert_eq!(
            builds.review_recheck(LAYOUT).err(),
            Some(Error::NoActiveGeneration)
        );
        let (initial, prefix) = check(prepare(&builds), bindings);
        let first = initial
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        let proposal = builds.review_recheck(LAYOUT).unwrap();
        assert!(proposal.space().is_none());
        let same = proposal.prepare_approved(&cancel).unwrap();
        let (ready, reused) = check(same, bindings);
        assert_eq!(prefix, reused);
        assert_eq!(ready.proposed_checkpoint(), first);
        assert_eq!(
            ready.activate_approved(bindings, RequireIdle, &cancel),
            Ok(first)
        );
        assert_eq!(
            store.generation_checkpoint(checkout, None).unwrap(),
            Some(first)
        );
        assert_eq!(
            store.generation_checkpoint(checkout, Some(2)).unwrap(),
            None
        );
    });
}

#[test]
fn replacing_the_whole_prefix_or_editing_one_module_invalidates_the_trial() {
    with_main(|root, store, checkout, bindings| {
        let cancel = AtomicBool::new(false);
        let builds = stage(store, checkout);
        let (initial, _) = check(prepare(&builds), bindings);
        let first = initial
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        let (ready, path) = check(prepare(&builds), bindings);
        let (other, other_path) = check(prepare(&builds), bindings);
        // Two independent extractions have exactly the same content.
        fs::rename(&path, root.join("moved")).unwrap();
        fs::rename(&other_path, &path).unwrap();
        assert_eq!(
            ready.activate_approved(bindings, RequireIdle, &cancel),
            Err(Error::Changed)
        );
        assert!(
            other
                .activate_approved(bindings, RequireIdle, &cancel)
                .is_err()
        );

        let (edited, path) = check(prepare(&builds), bindings);
        let module = path.join(MODULE);
        fs::set_permissions(&module, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&module, b"changed\n").unwrap();
        fs::set_permissions(&module, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(matches!(
            edited.activate_approved(bindings, RequireIdle, &cancel),
            Err(Error::Extraction(_))
        ));
        assert_eq!(fs::read(module).unwrap(), b"changed\n");
        assert_eq!(
            store.generation_checkpoint(checkout, None).unwrap(),
            Some(first)
        );
        assert_eq!(
            builds
                .pin_active_approved(LAYOUT, bindings, &cancel)
                .unwrap()
                .checkpoint(),
            first
        );
    });
}

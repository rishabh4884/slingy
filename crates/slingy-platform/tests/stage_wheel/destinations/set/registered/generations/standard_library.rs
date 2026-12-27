use super::{
    AtomicBool, DirectOutcome, Error, GenerationLayout, LAYOUT, Measurement, RequireIdle, fs, run,
    with_main, with_session,
};
use slingy_core::inspection::plan::Request;
use slingy_platform::setup::WheelPreparationError;
use slingy_platform::staging::{
    ArchiveError, ExtractionError, ExtractionTarget, review_extraction,
};

const DEFINITION: &str = r#"slingy 1 project "test"
runtime py { using "cpython" version "3.12" }
task job { run @py "job.py" }
check score { for @job expect metric "quality" { minimum 10 } timeout 1m }"#;

#[test]
fn only_an_explicit_package_free_python_selection_can_stage_zero_wheels() {
    with_main(|root, store, checkout, _| {
        let definition = root.join("checkout/.slingy");
        let original = fs::read(&definition).unwrap();
        let review = || {
            store
                .review_offline_wheels(checkout, Request::default(), 0)
                .unwrap()
        };
        let invalid = || {
            assert_eq!(
                review().select_standard_library().err(),
                Some(WheelPreparationError::InvalidBuildSet)
            );
        };
        invalid();
        fs::write(&definition, DEFINITION.replace("cpython", "pypy")).unwrap();
        invalid();
        fs::write(&definition, DEFINITION).unwrap();
        assert_eq!(
            review().select_builds(&[]).err(),
            Some(WheelPreparationError::InvalidBuildSet)
        );
        let selected = review().select_standard_library().unwrap();
        assert!(selected.plan().generation_evidence().is_some());
        assert!(selected.selected().is_empty());
        assert_eq!(selected.required_bytes(), 0);
        fs::write(&definition, original).unwrap();
        assert_eq!(
            selected.stage_approved().err(),
            Some(WheelPreparationError::Changed)
        );
    });
}

#[test]
fn a_package_free_generation_checks_the_layout_and_detects_added_files_on_reopen() {
    with_main(|root, store, checkout, bindings| {
        fs::write(root.join("checkout/.slingy"), DEFINITION).unwrap();
        let stage = || {
            store
                .review_offline_wheels(checkout, Request::default(), 0)
                .unwrap()
                .select_standard_library()
                .unwrap()
                .stage_approved()
                .unwrap()
        };
        let builds = stage();
        let target = ExtractionTarget {
            parent: &fs::File::open(root.join("candidates")).unwrap(),
            name: "prefix",
            reserved: LAYOUT.reserved,
            max_directories: LAYOUT.max_directories,
            reserve_bytes: LAYOUT.reserve_bytes,
        };
        assert_eq!(
            review_extraction(&[], LAYOUT.limits, LAYOUT.scheme, target).err(),
            Some(ExtractionError::Archive(ArchiveError::InvalidSet))
        );
        for (layout, issue) in [
            (
                GenerationLayout {
                    reserved: &["lib"],
                    ..LAYOUT
                },
                ArchiveError::Conflict,
            ),
            (
                GenerationLayout {
                    max_directories: 4,
                    ..LAYOUT
                },
                ArchiveError::DirectoryLimit,
            ),
        ] {
            assert_eq!(
                builds.review_generation(layout).err(),
                Some(Error::Extraction(ExtractionError::Archive(issue)))
            );
        }
        let proposal = builds.review_generation(LAYOUT).unwrap();
        assert_eq!(proposal.file_owner("lib/site"), None);
        assert_eq!(proposal.file_owner("lib/site/extra.py"), None);
        let report = proposal.report();
        assert!(report.wheels.is_empty());
        assert_eq!((report.files, report.directories), (0, 5));
        assert_eq!((report.archive_bytes, report.expanded_bytes), (0, 0));
        let cancel = AtomicBool::new(false);
        let candidate = proposal.prepare_approved(&cancel).unwrap();
        let ready = with_session(|session| {
            candidate
                .verify_approved(bindings, session, &cancel, |trial, session| {
                    for path in ["lib/site", "bin", "include/pkg"] {
                        let dir = trial.prefix().join(path);
                        assert!(fs::read_dir(dir).unwrap().next().is_none());
                    }
                    run(session, bindings, DirectOutcome::ExitedCleanly);
                    trial.measure("score", "quality", Measurement::Metric("10"))
                })
                .unwrap()
        });
        let checkpoint = ready
            .activate_approved(bindings, RequireIdle, &cancel)
            .unwrap();
        let pin = stage()
            .pin_active_approved(LAYOUT, bindings, &cancel)
            .unwrap();
        let added = pin.prefix().join("lib/site/extra.py");
        drop(pin);
        fs::write(added, "pass").unwrap();
        assert_eq!(
            stage().pin_active_approved(LAYOUT, bindings, &cancel).err(),
            Some(Error::Extraction(ExtractionError::Changed))
        );
        assert_eq!(
            store.generation_checkpoint(checkout, None).unwrap(),
            Some(checkpoint)
        );
    });
}

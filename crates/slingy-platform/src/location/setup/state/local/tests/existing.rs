//! Register a received project without creating or moving a project file.
use super::super::existing::adopt;
use super::super::recovery::resume;
use super::*;
use crate::setup::AdoptOutcome;

const ROOT: &str = "slingy 1\nproject \"garden\"\ninclude \"inputs.slingy\"\n";
const MODULE: &str =
    "module 1\nsecret api { from private \"provider-key\" expose as \"API_KEY\" }\n";

fn received(home: &Path, name: &str) -> ProjectLocation {
    let path = home.join(name);
    private(&path);
    fs::write(path.join(".slingy"), ROOT).unwrap();
    fs::write(path.join("inputs.slingy"), MODULE).unwrap();
    ProjectLocation::open(&path).unwrap()
}

fn approve(home: &Path, checkout: &ProjectLocation) -> Result<AdoptOutcome, LocalIssue> {
    let review = checkout.review_adoption().unwrap();
    adopt(&review, || Ok(settings(home)), |_| true).map(Option::unwrap)
}

#[test]
fn the_first_checkout_and_a_second_copy_keep_their_own_history() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let state = home.join(STATE);
    let mut receipts = vec![];
    for name in ["first", "second"] {
        let checkout = received(&home, name);
        let repo = home.join(name);
        let files = [repo.join(".slingy"), repo.join("inputs.slingy")];
        let snapshot = || {
            files.each_ref().map(|path| {
                let meta = fs::metadata(path).unwrap();
                (
                    meta.ino(),
                    meta.mode(),
                    meta.modified().unwrap(),
                    fs::read(path).unwrap(),
                )
            })
        };
        let before = snapshot();
        let review = checkout.review_adoption().unwrap();
        assert!(review.adoption().draft.is_none());
        let pins = review.recheck_existing().unwrap();
        assert_eq!(pins.project, "garden");
        assert_eq!(pins.definitions, 2);
        let database = state.join("registry/registry.sqlite3");
        let first = receipts.is_empty();
        if !first {
            let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
            fs::File::open(&database).unwrap().set_times(times).unwrap();
        }
        let declined = adopt(
            &review,
            || Ok(settings(&home)),
            |shown| {
                assert_eq!(shown.checkout, repo);
                assert_eq!(shown.state, state);
                assert_eq!(shown.create_below, first.then_some(home.as_path()));
                false
            },
        );
        assert_eq!(declined, Ok(None));
        if first {
            assert!(!state.try_exists().unwrap());
        } else {
            assert_eq!(
                fs::metadata(&database).unwrap().accessed().unwrap(),
                std::time::UNIX_EPOCH
            );
        }
        assert_eq!(snapshot(), before);
        let AdoptOutcome::Registered(receipt) = approve(&home, &checkout).unwrap() else {
            panic!("new checkout");
        };
        assert_eq!(receipt.project_name(), "garden");
        assert_eq!(receipt.revision(), 1);
        assert_eq!(
            approve(&home, &checkout),
            Ok(AdoptOutcome::AlreadyRegistered(receipt.clone()))
        );
        assert_eq!(
            resume(
                &checkout,
                || Ok(settings(&home)),
                |shown| matches!(shown.step, RecoveryStep::Inspect)
            ),
            Ok(Some(ResumeOutcome::AlreadyRegistered(receipt.clone())))
        );
        receipts.push(receipt);
        assert_eq!(snapshot(), before);
        assert_eq!(fs::read_dir(&repo).unwrap().count(), 2);
        let children = fs::read_dir(&state)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(children.len(), 1 + receipts.len());
        for child in children {
            if child != state.join("registry") {
                assert_eq!(fs::read_dir(child).unwrap().count(), 0);
            }
        }
        let bytes = fs::read(&database).unwrap();
        for secret in [
            b"provider-key".as_slice(),
            b"API_KEY",
            home.as_os_str().as_encoded_bytes(),
        ] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret));
        }
    }
    assert_ne!(receipts[0].project_id(), receipts[1].project_id());
    assert_ne!(receipts[0].main_id(), receipts[1].main_id());
}

#[test]
fn private_module_edits_and_replacement_roots_expire_before_storage_creation() {
    for edit in ["private", "replace", "permissions"] {
        let root = Fixture::new();
        let home = root.0.canonicalize().unwrap();
        let checkout = received(&home, "repo");
        let review = checkout.review_adoption().unwrap();
        let result = adopt(
            &review,
            || Ok(settings(&home)),
            |shown| {
                match edit {
                    "private" => fs::write(
                        shown.checkout.join("inputs.slingy"),
                        MODULE.replace("provider-key", "other-secret"),
                    )
                    .unwrap(),
                    "replace" => {
                        fs::rename(shown.checkout.join(".slingy"), home.join("saved")).unwrap();
                        fs::write(shown.checkout.join(".slingy"), ROOT).unwrap();
                    }
                    "permissions" => {
                        fs::set_permissions(shown.checkout, fs::Permissions::from_mode(0o770))
                            .unwrap()
                    }
                    _ => unreachable!(),
                }
                true
            },
        );
        assert!(
            matches!(
                result,
                Err(LocalIssue::Setup(Issue::Changed) | LocalIssue::Permissions { .. })
            ),
            "{edit}: {result:?}"
        );
        assert!(!home.join(STATE).try_exists().unwrap());
        assert_eq!(fs::read_to_string(home.join("repo/.slingy")).unwrap(), ROOT);
    }
}

#[test]
fn adoption_never_takes_over_an_interrupted_installation() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = project(&home, "repo");
    let state = home.join(STATE);
    private(&state.join("registry"));
    let base = ProjectLocation::open(&state).unwrap();
    let store = SetupStore::open(&base).unwrap();
    let review = checkout.review_adoption().unwrap();
    store
        .propose(&review)
        .unwrap()
        .interrupt_at(Placement::InCheckout, || {});
    let definition = home.join("repo/.slingy");
    let inode = fs::metadata(&definition).unwrap().ino();
    assert_eq!(approve(&home, &checkout), Ok(AdoptOutcome::Pending));
    assert_eq!(store.registered(&checkout), Ok(None));
    let registration = resume(&checkout, || Ok(settings(&home)), |_| true).unwrap();
    let Some(ResumeOutcome::Registered(receipt)) = registration else {
        panic!("registration was lost")
    };
    assert_eq!(
        approve(&home, &checkout),
        Ok(AdoptOutcome::AlreadyRegistered(receipt))
    );
    assert_eq!(fs::metadata(&definition).unwrap().ino(), inode);
    assert_eq!(fs::read_dir(state).unwrap().count(), 2);
}

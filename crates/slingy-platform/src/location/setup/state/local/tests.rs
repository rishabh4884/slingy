//! All account settings and checkouts belong to disposable fixtures.
use super::*;
use crate::recovery::Placement;
use crate::tests::Fixture;
use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

mod existing;
mod history;
mod resume;

#[cfg(target_os = "macos")]
const STATE: &str = "Library/Application Support/Slingy/state";
#[cfg(target_os = "linux")]
const STATE: &str = ".local/state/slingy";

fn private(path: &Path) {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
}

fn settings(home: &Path) -> Settings {
    Settings {
        account: home.to_owned(),
        home: home.to_owned(),
        xdg: None,
        uid: getuid().as_raw(),
        gid: getgid().as_raw(),
    }
}

fn project(home: &Path, name: &str) -> ProjectLocation {
    let path = home.join(name);
    private(&path);
    fs::write(
        path.join("pyproject.toml"),
        "[project]\nname='reader'\nrequires-python='>=3.11'",
    )
    .unwrap();
    fs::write(
        path.join("uv.lock"),
        "[[package]]\nname='reader'\nversion='1'",
    )
    .unwrap();
    ProjectLocation::open(&path).unwrap()
}

#[test]
fn first_and_second_checkouts_each_require_their_own_live_approval() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let state = home.join(STATE);
    let database = state.join("registry/registry.sqlite3");
    let mut receipts = Vec::new();
    for (i, name) in ["one", "two"].into_iter().enumerate() {
        let checkout = project(&home, name);
        let review = checkout.review_adoption().unwrap();
        let draft = review.adoption().draft.as_ref().unwrap();
        let definition = home.join(name).join(".slingy");
        let verify = |shown: &LocalReview<'_>| {
            assert_eq!(shown.checkout, home.join(name));
            assert_eq!(shown.state, state);
            assert_eq!(shown.create_below, (i == 0).then_some(home.as_path()));
            assert_eq!(shown.draft, draft);
            assert!(!definition.try_exists().unwrap());
        };
        let prior = (i == 1).then(|| {
            let metadata = fs::metadata(&database).unwrap();
            let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
            fs::File::open(&database).unwrap().set_times(times).unwrap();
            metadata.ino()
        });
        let declined = register(
            &review,
            || Ok(settings(&home)),
            |shown| {
                verify(shown);
                false
            },
        )
        .unwrap();
        assert_eq!(declined, None);
        if prior.is_some() {
            assert_eq!(
                fs::metadata(&database).unwrap().accessed().unwrap(),
                std::time::UNIX_EPOCH
            );
            assert_eq!(fs::read_dir(&state).unwrap().count(), 2);
        } else {
            assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
        }
        let receipt = register(
            &review,
            || Ok(settings(&home)),
            |shown| {
                verify(shown);
                true
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(fs::read_to_string(&definition).unwrap(), draft.text);
        if let Some(ino) = prior {
            assert_eq!(fs::metadata(&database).unwrap().ino(), ino);
        }
        let base = ProjectLocation::open(&state).unwrap();
        let store = SetupStore::open(&base).unwrap();
        assert_eq!(store.registered(&checkout), Ok(Some(receipt.clone())));
        receipts.push(receipt);
    }
    assert_ne!(receipts[0].project_id(), receipts[1].project_id());
    assert_ne!(receipts[0].main_id(), receipts[1].main_id());
}

#[test]
fn empty_private_directories_cannot_authorise_recreating_a_missing_database() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = project(&home, "repo");
    let review = checkout.review_adoption().unwrap();
    let state = home.join(STATE);
    let registry = state.join("registry");
    for path in [&state, &registry] {
        private(path);
        let result = register(
            &review,
            || Ok(settings(&home)),
            |_| panic!("incomplete store"),
        );
        assert_eq!(result, Err(LocalIssue::Incomplete));
        assert_eq!(fs::read_dir(path).unwrap().count(), 0);
        assert!(!home.join("repo/.slingy").try_exists().unwrap());
    }
}

#[test]
fn a_replaced_home_or_changed_account_never_redirects_a_proposal() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = project(&home, "repo");
    let review = checkout.review_adoption().unwrap();
    let other = home.join("other");
    private(&other);
    let result = register(
        &review,
        || {
            Ok(Settings {
                home: other.clone(),
                ..settings(&home)
            })
        },
        |_| panic!("untrusted HOME"),
    );
    assert_eq!(result, Err(LocalIssue::Account));
    let changed = Cell::new(false);
    let result = register(
        &review,
        || Ok(settings(if changed.get() { &other } else { &home })),
        |_| {
            changed.set(true);
            true
        },
    );
    assert_eq!(result, Err(LocalIssue::Setup(Issue::Changed)));
    assert!(!home.join(STATE).try_exists().unwrap());
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
    assert!(!home.join("repo/.slingy").try_exists().unwrap());
}

#[test]
fn approval_expires_on_input_edits_permission_changes_and_parent_replacement() {
    for edit in ["lock", "checkout access", "account access", "replace"] {
        let root = Fixture::new();
        let base = root.0.canonicalize().unwrap();
        let home = base.join("home");
        let saved = base.join("saved");
        let checkout = project(&home, "repo");
        let review = checkout.review_adoption().unwrap();
        let repo = home.join("repo");
        let result = register(
            &review,
            || Ok(settings(&home)),
            |_| {
                match edit {
                    "lock" => fs::write(
                        repo.join("uv.lock"),
                        "[[package]]\nname='reader'\nversion='2'",
                    )
                    .unwrap(),
                    "checkout access" => {
                        fs::set_permissions(&repo, fs::Permissions::from_mode(0o770)).unwrap()
                    }
                    "account access" => {
                        fs::set_permissions(&home, fs::Permissions::from_mode(0o770)).unwrap()
                    }
                    "replace" => {
                        // Preserve the checkout inode at the very same path.
                        fs::rename(&home, &saved).unwrap();
                        private(&home);
                        fs::rename(saved.join("repo"), &repo).unwrap();
                    }
                    _ => unreachable!(),
                }
                true
            },
        );
        let expected = match edit {
            "checkout access" => {
                Folder::Project.issue(false, "allows group or other users to write")
            }
            "account access" => Folder::Home.issue(false, "allows group or other users to write"),
            _ => LocalIssue::Setup(Issue::Changed),
        };
        assert_eq!(result, Err(expected), "{edit}");
        assert!(!repo.join(".slingy").try_exists().unwrap());
        assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
        assert!(!saved.join(STATE).try_exists().unwrap());
    }
}

#[test]
fn folder_errors_name_the_rule_without_disclosing_the_path() {
    let root = Fixture::new();
    let base = root.0.canonicalize().unwrap();
    let parent = base.join("private-name");
    let path = parent.join("repo");
    private(&path);
    let checkout = ProjectLocation::open(&path).unwrap();
    for (folder, target, mode, message) in [
        (
            Folder::Project,
            &parent,
            0o770,
            "a parent of the project folder allows group or other users to write",
        ),
        (
            Folder::Project,
            &path,
            0o702,
            "the project folder allows group or other users to write",
        ),
        (
            Folder::Project,
            &path,
            0o500,
            "the project folder requires owner read, write and search access",
        ),
        (
            Folder::Registry,
            &path,
            0o750,
            "the registry folder requires owner-only permissions (0700)",
        ),
    ] {
        fs::set_permissions(target, fs::Permissions::from_mode(mode)).unwrap();
        let error = protected(&checkout, folder).unwrap_err();
        fs::set_permissions(target, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(error.to_string(), message);
        assert!(!format!("{error:?}").contains("private-name"));
        protected(&checkout, folder).unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_explicit_xdg_base_must_exist_inside_the_account_home() {
    let root = Fixture::new();
    let base = root.0.canonicalize().unwrap();
    let home = base.join("home");
    let checkout = project(&home, "repo");
    let review = checkout.review_adoption().unwrap();
    let xdg = home.join("custom");
    let configured = |p: &Path| {
        Ok(Settings {
            xdg: Some(p.to_owned()),
            ..settings(&home)
        })
    };
    for path in [&base, &xdg, &home.join("repo/..")] {
        let result = register(
            &review,
            || configured(path),
            |_| panic!("invalid state base"),
        );
        assert_eq!(result, Err(LocalIssue::Base));
    }
    private(&xdg);
    let receipt = register(
        &review,
        || configured(&xdg),
        |shown| {
            assert_eq!(shown.create_below, Some(xdg.as_path()));
            assert_eq!(shown.state, xdg.join("slingy"));
            true
        },
    )
    .unwrap();
    assert!(receipt.is_some());
    assert!(xdg.join("slingy/registry/registry.sqlite3").is_file());
    assert!(!home.join(STATE).try_exists().unwrap());
}

// Run only from check-init.py on a disposable runner, after first setup
// created the registry. Never create a registry on behalf of this test.
#[test]
#[ignore = "needs a dedicated hosted CLI fixture"]
fn interrupt_hosted_setup() {
    let Ok(step) = std::env::var("SLINGY_TEST_INTERRUPT") else {
        return;
    };
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let placement = match step.as_str() {
        "staged" => Placement::Staged,
        "installed" => Placement::InCheckout,
        _ => panic!("unknown interruption point"),
    };
    let account = Settings::current().unwrap();
    let repo = std::env::current_dir().unwrap();
    assert_eq!(repo.file_name().unwrap(), step.as_str());
    assert_eq!(repo.parent().unwrap().parent().unwrap(), account.account);
    let checkout = ProjectLocation::open(&repo).unwrap();
    let selection = Selection::new(&checkout, account).unwrap();
    assert!(selection.observed.registry.is_some());
    let store = SetupStore::open(&selection.observed.base).unwrap();
    let review = checkout.review_adoption().unwrap();
    let proposal = store.propose(&review).unwrap();
    assert!(!proposal.creates_registry());
    proposal.interrupt_at(placement, || std::process::exit(86));
}

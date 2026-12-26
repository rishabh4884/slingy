//! Never read or modify the developer's account registry in these tests.
use super::super::history::read;
use super::*;
use crate::registry;
use crate::setup::generation::GenerationError;
use std::os::unix::fs::OpenOptionsExt;

fn registered(home: &Path) -> ProjectLocation {
    let checkout = project(home, "original");
    register(
        &checkout.review_adoption().unwrap(),
        || Ok(settings(home)),
        |_| true,
    )
    .unwrap()
    .unwrap();
    checkout
}

#[test]
fn missing_or_incomplete_state_never_creates_a_store() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = project(&home, "repo");
    let state = home.join(STATE);
    let lookup = || read(&checkout, None, 10, || Ok(settings(&home))).err();
    assert_eq!(lookup(), Some(HistoryIssue::Unregistered));
    assert!(!state.try_exists().unwrap());
    for path in [&state, &state.join("registry")] {
        private(path);
        assert_eq!(lookup(), Some(HistoryIssue::Local(LocalIssue::Incomplete)));
        assert_eq!(fs::read_dir(path).unwrap().count(), 0);
    }
    assert!(!home.join("repo/.slingy").try_exists().unwrap());
}

#[test]
fn an_empty_history_belongs_only_to_the_registered_checkout() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = registered(&home);
    let other = project(&home, "second");
    let registry = home.join(STATE).join("registry");
    let database = registry.join("registry.sqlite3");
    let bytes = fs::read(&database).unwrap();
    let modified = fs::metadata(&database).unwrap().modified().unwrap();
    let account = || Ok(settings(&home));
    let history = read(&checkout, None, 1, account).unwrap();
    assert_eq!(history.active(), None);
    assert!(history.entries().is_empty());
    assert_eq!(
        read(&other, None, 1, account).err(),
        Some(HistoryIssue::Unregistered)
    );
    assert_eq!(
        read(&checkout, Some(1), 1, account).err(),
        Some(HistoryIssue::UnknownCheckpoint)
    );
    assert_eq!(
        read(&checkout, None, 129, account).err(),
        Some(HistoryIssue::InvalidPage)
    );
    assert_eq!(fs::read_dir(registry).unwrap().count(), 1);
    assert_eq!(fs::read(&database).unwrap(), bytes);
    assert_eq!(
        fs::metadata(database).unwrap().modified().unwrap(),
        modified
    );
}

#[test]
fn wrong_home_changed_account_and_shared_permissions_refuse_history() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = registered(&home);
    let other = home.join("private-name");
    private(&other);
    let wrong = read(&checkout, None, 5, || {
        Ok(Settings {
            home: other.clone(),
            ..settings(&home)
        })
    })
    .err()
    .unwrap();
    assert_eq!(wrong, HistoryIssue::Local(LocalIssue::Account));
    assert!(!format!("{wrong:?} {wrong}").contains("private-name"));
    let changed = Cell::new(false);
    let result = read(&checkout, None, 5, || {
        Ok(settings(if changed.replace(true) { &other } else { &home }))
    });
    assert_eq!(
        result.err(),
        Some(HistoryIssue::Local(LocalIssue::Setup(Issue::Changed)))
    );
    for dir in [home.join("original"), home.join(STATE).join("registry")] {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o770)).unwrap();
        let refused = read(&checkout, None, 5, || Ok(settings(&home)));
        assert!(matches!(refused, Err(HistoryIssue::Local(_))));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn a_journal_stops_history_without_triggering_recovery() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = registered(&home);
    let registry = home.join(STATE).join("registry");
    let database = registry.join("registry.sqlite3");
    let journal = registry.join("registry.sqlite3-journal");
    fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&journal)
        .unwrap();
    let original = fs::read(&database).unwrap();
    let before = fs::metadata(&journal).unwrap().ino();
    assert_eq!(
        read(&checkout, None, 5, || Ok(settings(&home))).err(),
        Some(HistoryIssue::Unavailable)
    );
    assert_eq!(fs::metadata(&journal).unwrap().ino(), before);
    assert_eq!(fs::read(database).unwrap(), original);
}

#[test]
fn a_busy_registry_stays_locked_until_its_owner_releases_it() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = registered(&home);
    let state = ProjectLocation::open(&home.join(STATE).join("registry")).unwrap();
    let owner = registry::DirectoryLock::acquire(&state).unwrap();
    let lookup = || read(&checkout, None, 1, || Ok(settings(&home)));
    assert_eq!(lookup().err(), Some(HistoryIssue::Busy));
    assert_eq!(lookup().err(), Some(HistoryIssue::Busy));
    drop(owner);
    assert!(lookup().unwrap().entries().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn a_separate_xdg_selection_cannot_fall_back_to_home_history() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = registered(&home);
    let xdg = home.join("alternate");
    let lookup = || {
        read(&checkout, None, 1, || {
            Ok(Settings {
                xdg: Some(xdg.clone()),
                ..settings(&home)
            })
        })
    };
    assert_eq!(lookup().err(), Some(HistoryIssue::Local(LocalIssue::Base)));
    private(&xdg);
    assert_eq!(lookup().err(), Some(HistoryIssue::Unregistered));
    assert_eq!(fs::read_dir(&xdg).unwrap().count(), 0);
    assert!(read(&checkout, None, 1, || Ok(settings(&home))).is_ok());
}

#[test]
fn legacy_and_busy_registries_have_distinct_diagnostics() {
    for (issue, expected) in [
        (registry::Issue::Legacy, HistoryIssue::Unsupported),
        (registry::Issue::Busy, HistoryIssue::Busy),
        (registry::Issue::Invalid, HistoryIssue::Unavailable),
    ] {
        assert_eq!(
            HistoryIssue::from(GenerationError::Registry(issue)),
            expected
        );
    }
}

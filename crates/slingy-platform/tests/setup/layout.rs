//! The controller supplies a private home and a checkout, never an operation path.
use super::*;
use slingy_platform::setup::SetupStore;

fn untouched(f: &Fixture, home: &str) {
    assert_eq!(fs::read_dir(f.0.join(home)).unwrap().count(), 1);
    assert!(f.snapshot(&format!("{home}/registry")).is_empty());
}

#[test]
fn dropping_a_store_proposal_creates_neither_the_registry_nor_a_staging_directory() {
    let f = Fixture::new();
    let [home, _, checkout] = f.locations();
    assert!(SetupStore::open(&home).is_err());
    directory(&f.0.join("state/registry"));
    let review = checkout.review_adoption().unwrap();
    {
        let store = SetupStore::open(&home).unwrap();
        let proposal = store.propose(&review).unwrap();
        assert!(proposal.creates_registry());
        assert_eq!(proposal.draft(), review.adoption().draft.as_ref().unwrap());
    }
    untouched(&f, "state");
    f.assert_original_checkout();
}

#[test]
fn an_occupied_git_index_stops_approval_before_allocating_a_private_directory() {
    let f = Fixture::new();
    directory(&f.0.join("state/registry"));
    let [home, _, checkout] = f.locations();
    let store = SetupStore::open(&home).unwrap();
    let review = checkout.review_adoption().unwrap();
    let proposal = store.propose(&review).unwrap();
    fs::write(f.0.join("work/repo/.git/index.lock"), "other process").unwrap();
    assert_eq!(
        proposal.approve_installation(),
        Err(slingy_platform::setup::Issue::Git)
    );
    untouched(&f, "state");
    f.assert_original_checkout();
}

#[test]
fn an_unusable_sqlite_path_never_allocates_a_draft_directory() {
    let f = Fixture::new();
    let mut path = f.0.join("state");
    for _ in 0..3 {
        path.push("a".repeat(170));
        directory(&path);
    }
    directory(&path.join("registry"));
    let home = ProjectLocation::open(&path).unwrap();
    let checkout = f.select("work/repo");
    let store = SetupStore::open(&home).unwrap();
    let review = checkout.review_adoption().unwrap();
    assert!(store.propose(&review).is_err());
    assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
    assert_eq!(fs::read_dir(path.join("registry")).unwrap().count(), 0);
    f.assert_original_checkout();
}

#[test]
fn two_first_projects_can_retry_without_leaving_an_empty_private_directory() {
    let f = Fixture::new();
    directory(&f.0.join("state/registry"));
    project(&f.0.join("work/other"));
    let [home, _, checkout] = f.locations();
    let other = f.select("work/other");
    let store = SetupStore::open(&home).unwrap();
    let first = checkout.review_adoption().unwrap();
    let second = other.review_adoption().unwrap();
    let a = store.propose(&first).unwrap();
    let b = store.propose(&second).unwrap();
    assert!(a.creates_registry() && b.creates_registry());
    let barrier = std::sync::Barrier::new(2);
    let (left, right) = std::thread::scope(|threads| {
        let worker = threads.spawn(|| {
            barrier.wait();
            a.approve_installation()
        });
        barrier.wait();
        (worker.join().unwrap(), b.approve_installation())
    });
    let retry = match (left, right) {
        (Ok(_), Err(_)) => &second,
        (Err(_), Ok(_)) => &first,
        pair => panic!("expected one registry creator, got {pair:?}"),
    };
    assert_eq!(fs::read_dir(f.0.join("state")).unwrap().count(), 2);
    let new = store.propose(retry).unwrap();
    assert!(!new.creates_registry());
    new.approve_installation().unwrap();
    for selected in [&checkout, &other] {
        assert!(store.registered(selected).unwrap().is_some());
    }
}

#[test]
fn identical_checkouts_get_distinct_private_directories_and_reopen_after_edits() {
    let f = Fixture::new();
    directory(&f.0.join("state/registry"));
    project(&f.0.join("work/other"));
    let mut receipts = vec![];
    for name in ["work/repo", "work/other"] {
        let home = f.select("state");
        let checkout = f.select(name);
        let store = SetupStore::open(&home).unwrap();
        let review = checkout.review_adoption().unwrap();
        let proposal = store.propose(&review).unwrap();
        assert_eq!(proposal.creates_registry(), receipts.is_empty());
        let bytes = proposal.draft().text.clone();
        receipts.push(proposal.approve_installation().unwrap());
        let target = f.0.join(name).join(".slingy");
        assert_eq!(fs::read_to_string(target).unwrap(), bytes);
    }
    assert_ne!(receipts[0].project_id(), receipts[1].project_id());
    assert_ne!(receipts[0].main_id(), receipts[1].main_id());
    let mut operations = 0;
    for entry in fs::read_dir(f.0.join("state")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "registry" {
            continue;
        }
        assert!(!entry.file_name().to_string_lossy().contains("reader"));
        assert_eq!(entry.metadata().unwrap().mode() & 0o777, 0o700);
        assert!(entry.path().join("intent").is_file());
        operations += 1;
    }
    assert_eq!(operations, 2);
    for (name, expected) in ["work/repo", "work/other"].into_iter().zip(receipts) {
        let file = f.0.join(name).join(".slingy");
        fs::write(&file, "local edit").unwrap();
        let home = f.select("state");
        let store = SetupStore::open(&home).unwrap();
        assert_eq!(store.registered(&f.select(name)).unwrap(), Some(expected));
        assert_eq!(fs::read(file).unwrap(), b"local edit");
    }
}

#[test]
fn both_home_and_registry_must_be_real_private_directories() {
    for name in ["state", "state/registry"] {
        let f = Fixture::new();
        directory(&f.0.join("state/registry"));
        let path = f.0.join(name);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(SetupStore::open(&f.select("state")).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let saved = f.0.join("saved");
        fs::rename(&path, &saved).unwrap();
        symlink(saved, path).unwrap();
        if let Ok(home) = ProjectLocation::open(&f.0.join("state")) {
            assert!(SetupStore::open(&home).is_err());
        }
        untouched(&f, "state");
    }
}

#[test]
fn a_store_must_be_separate_from_the_checkout_in_both_directions() {
    for name in ["work", "work/repo", "work/repo/nested"] {
        let f = Fixture::new();
        fs::rename(f.0.join("work/repo/.git"), f.0.join("unused-git")).unwrap();
        directory(&f.0.join("work/repo/nested"));
        directory(&f.0.join(name).join("registry"));
        let checkout = f.select("work/repo");
        let review = checkout.review_adoption().unwrap();
        let home = f.select(name);
        let store = SetupStore::open(&home).unwrap();
        assert!(store.propose(&review).is_err());
        assert!(f.snapshot(&format!("{name}/registry")).is_empty());
    }
}

#[test]
fn stale_decisions_cannot_create_private_state_or_install_a_definition() {
    for change in ["move", "swap", "manifest", "state", "state/registry"] {
        let f = Fixture::new();
        directory(&f.0.join("state/registry"));
        let [home, _, checkout] = f.locations();
        let store = SetupStore::open(&home).unwrap();
        let review = checkout.review_adoption().unwrap();
        let proposal = store.propose(&review).unwrap();
        match change {
            "move" | "swap" => {
                let path = if change == "move" {
                    "state"
                } else {
                    "state/registry"
                };
                fs::rename(f.0.join(path), f.0.join("saved")).unwrap();
                directory(&f.0.join(path));
                if change == "move" {
                    directory(&f.0.join("state/registry"));
                }
            }
            "manifest" => fs::write(f.0.join("work/repo/pyproject.toml"), "# edited").unwrap(),
            path => fs::set_permissions(f.0.join(path), fs::Permissions::from_mode(0o750)).unwrap(),
        }
        assert!(proposal.approve_installation().is_err(), "{change}");
        untouched(&f, "state");
        if change == "move" {
            untouched(&f, "saved");
        } else if change == "swap" {
            assert!(f.snapshot("saved").is_empty());
        }
        assert!(!f.0.join("work/repo/.slingy").try_exists().unwrap());
    }
}

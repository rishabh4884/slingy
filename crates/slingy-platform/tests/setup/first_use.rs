use super::*;
use slingy_platform::setup::{FirstSetup, SetupStore};

#[cfg(target_os = "macos")]
const STATE: &str = "work/Library/Application Support/Slingy/state";
#[cfg(target_os = "linux")]
const STATE: &str = "work/.local/state/slingy";

fn entries(path: &Path) -> usize {
    fs::read_dir(path).unwrap().count()
}

fn prepare_parent(state: &Path) -> &Path {
    let parent = state.parent().unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(parent)
        .unwrap();
    parent
}

#[test]
fn first_use_reviews_without_writes_then_registers_a_sibling_of_private_storage() {
    let f = Fixture::new();
    let home = f.select("work");
    let checkout = f.select("work/repo");
    let review = checkout.review_adoption().unwrap();
    {
        let proposal = FirstSetup::in_home(&home, &review).unwrap();
        assert_eq!(proposal.draft(), review.adoption().draft.as_ref().unwrap());
    }
    assert_eq!(entries(&f.0.join("work")), 1);
    f.assert_original_checkout();

    let state = f.0.join(STATE);
    let parent = prepare_parent(&state);
    fs::set_permissions(parent, fs::Permissions::from_mode(0o755)).unwrap();
    let proposal = FirstSetup::in_home(&home, &review).unwrap();
    let draft = proposal.draft().text.clone();
    assert_eq!(entries(parent), 0);
    let receipt = proposal.approve_installation().unwrap();
    assert_eq!(
        fs::read_to_string(f.0.join("work/repo/.slingy")).unwrap(),
        draft
    );
    assert_eq!(fs::metadata(parent).unwrap().mode() & 0o777, 0o755);
    assert_eq!(entries(&state), 2);
    let resolved = f.select(STATE);
    let store = SetupStore::open(&resolved).unwrap();
    assert_eq!(store.registered(&checkout).unwrap(), Some(receipt));
}

#[test]
fn a_preexisting_or_competing_folder_or_link_is_never_claimed() {
    for link in [false, true] {
        let f = Fixture::new();
        let home = f.select("work");
        let checkout = f.select("work/repo");
        let review = checkout.review_adoption().unwrap();
        let state = f.0.join(STATE);
        prepare_parent(&state);
        let proposal = FirstSetup::in_home(&home, &review).unwrap();
        if link {
            symlink(f.0.join("state"), &state).unwrap();
        } else {
            directory(&state);
        }
        let original = fs::symlink_metadata(&state).unwrap();
        assert!(proposal.approve_installation().is_err());
        assert!(FirstSetup::in_home(&home, &review).is_err());
        assert_eq!(fs::symlink_metadata(&state).unwrap().ino(), original.ino());
        assert_eq!(entries(&state), 0);
        f.assert_untouched();
    }
}

#[test]
fn changed_lock_inputs_or_busy_git_stop_setup_before_creating_any_directories() {
    for file in ["uv.lock", ".git/index.lock"] {
        let f = Fixture::new();
        let home = f.select("work");
        let checkout = f.select("work/repo");
        let review = checkout.review_adoption().unwrap();
        let proposal = FirstSetup::in_home(&home, &review).unwrap();
        let path = f.0.join("work/repo").join(file);
        let bytes = LOCK.replace("canary-one", "canary-two");
        fs::write(&path, &bytes).unwrap();
        assert!(proposal.approve_installation().is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), bytes);
        assert_eq!(entries(&f.0.join("work")), 1);
        f.assert_untouched();
    }
}

#[test]
fn inherited_git_overrides_stop_first_use_before_any_writes() {
    const CHILD: &str = "SLINGY_TEST_GIT_OVERRIDE";
    const CHECKED: i32 = 73;
    if let Ok(case) = std::env::var(CHILD) {
        for has_git in [true, false] {
            let f = Fixture::new();
            let repo = f.0.join("work/repo");
            if !has_git {
                fs::rename(repo.join(".git"), f.0.join("metadata")).unwrap();
            }
            let home = f.select("work");
            let checkout = f.select("work/repo");
            let review = checkout.review_adoption().unwrap();
            let proposal = FirstSetup::in_home(&home, &review).unwrap();
            if case == "GIT_CONFIG_COUNT" {
                // A count of zero supplies no overrides.
                proposal.approve_installation().unwrap();
                assert!(repo.join(".slingy").is_file());
                continue;
            }
            assert_eq!(
                proposal.approve_installation(),
                Err(slingy_platform::setup::Issue::Git),
                "local Git directory present: {has_git}"
            );
            assert_eq!(entries(&f.0.join("work")), 1);
            assert!(!repo.join(".slingy").try_exists().unwrap());
            assert_eq!(entries(&repo), if has_git { 3 } else { 2 });
        }
        // Distinguish a completed child from an empty test filter.
        std::process::exit(CHECKED);
    }
    // Keep process-wide Git settings out of every other test thread.
    for (key, value) in [
        ("GIT_INDEX_FILE", "metadata"),
        ("GIT_DIR", "metadata"),
        ("GIT_CONFIG_COUNT", "0"),
    ] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env(CHILD, key)
            .env(key, value)
            .args([
                "--exact",
                "first_use::inherited_git_overrides_stop_first_use_before_any_writes",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(CHECKED), "{key}: {output:?}");
    }
}

#[test]
fn only_one_first_use_approval_wins_and_the_other_can_retry_against_that_store() {
    let f = Fixture::new();
    project(&f.0.join("work/other"));
    let home = f.select("work");
    let a = f.select("work/repo");
    let b = f.select("work/other");
    let first = a.review_adoption().unwrap();
    let second = b.review_adoption().unwrap();
    let left = FirstSetup::in_home(&home, &first).unwrap();
    let right = FirstSetup::in_home(&home, &second).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let pair = std::thread::scope(|threads| {
        let worker = threads.spawn(|| {
            barrier.wait();
            left.approve_installation()
        });
        barrier.wait();
        let result = right.approve_installation();
        (worker.join().unwrap(), result)
    });
    let (winner, receipt, loser, path) = match pair {
        (Ok(r), Err(_)) => (&a, r, &b, "work/other"),
        (Err(_), Ok(r)) => (&b, r, &a, "work/repo"),
        other => panic!("expected exactly one installation, got {other:?}"),
    };
    assert_eq!(entries(&f.0.join(path)), 3);
    assert!(!f.0.join(path).join(".slingy").try_exists().unwrap());
    assert_eq!(entries(&f.0.join(STATE)), 2);
    let resolved = f.select(STATE);
    let store = SetupStore::open(&resolved).unwrap();
    assert_eq!(store.registered(loser).unwrap(), None);
    let retry = loser.review_adoption().unwrap();
    assert!(FirstSetup::in_home(&home, &retry).is_err());
    let next = store
        .propose(&retry)
        .unwrap()
        .approve_installation()
        .unwrap();
    assert_ne!(next.project_id(), receipt.project_id());
    assert_ne!(next.main_id(), receipt.main_id());
    assert_eq!(entries(&f.0.join(STATE)), 3);
    assert_eq!(store.registered(winner).unwrap(), Some(receipt));
    assert_eq!(store.registered(loser).unwrap(), Some(next));
}

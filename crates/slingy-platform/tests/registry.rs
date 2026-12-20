//! Every checkout and registry lives inside a disposable private directory.
use slingy_platform::ProjectLocation;
use slingy_platform::registry::{Issue, Registry, Reservation};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const DATABASE: &str = "registry.sqlite3";

fn directory(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "slingy-registry-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        directory(&root);
        let fixture = Self(root);
        directory(&fixture.0.join("private-state"));
        directory(&fixture.0.join("private-project"));
        fixture
    }

    fn select(&self, path: &str) -> ProjectLocation {
        ProjectLocation::open(&self.0.join(path)).unwrap()
    }

    fn state(&self) -> ProjectLocation {
        self.select("private-state")
    }

    fn checkout(&self) -> ProjectLocation {
        self.select("private-project")
    }

    fn database(&self) -> PathBuf {
        self.0.join("private-state").join(DATABASE)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reserve_new(registry: &mut Registry<'_>) -> u128 {
    let Reservation::Created(id) = registry.reserve().unwrap() else {
        panic!("fresh checkout already reserved");
    };
    id
}

#[test]
fn only_explicit_creation_initializes_storage_and_only_reserving_claims_a_checkout() {
    let f = Fixture::new();
    let state = f.state();
    let checkout = f.checkout();
    assert_eq!(
        Registry::open(&state, &checkout).unwrap_err(),
        Issue::Missing
    );
    assert!(!f.database().try_exists().unwrap());
    let registry = Registry::create(&state, &checkout).unwrap();
    assert_eq!(registry.pending(), Ok(None));
    assert!(f.database().is_file());
    drop(registry);

    let mut registry = Registry::open(&state, &checkout).unwrap();
    assert_eq!(registry.pending(), Ok(None));
    let id = reserve_new(&mut registry);
    assert_eq!(registry.pending(), Ok(Some(id)));
    assert_eq!(registry.reserve(), Ok(Reservation::Existing(id)));
    drop(registry);

    assert_eq!(
        Registry::create(&state, &checkout).unwrap_err(),
        Issue::Occupied
    );
    let mut reopened = Registry::open(&state, &checkout).unwrap();
    assert_eq!(reopened.pending(), Ok(Some(id)));
    assert_eq!(reopened.reserve(), Ok(Reservation::Existing(id)));
}

#[test]
fn reservation_preserves_project_files_and_keeps_paths_out_of_debug_output() {
    let f = Fixture::new();
    let path = f.0.join("private-project");
    let definition = path.join(".slingy");
    fs::write(&definition, "local edits").unwrap();
    let original = fs::metadata(&definition).unwrap();
    let state = f.state();
    let checkout = f.checkout();
    let mut registry = Registry::create(&state, &checkout).unwrap();
    reserve_new(&mut registry);
    for debug in [format!("{registry:?}"), format!("{registry:#?}")] {
        for name in ["slingy-registry-", "private-state", "private-project"] {
            assert!(!debug.contains(name));
        }
    }
    drop(registry);
    assert_eq!(fs::read_dir(path).unwrap().count(), 1);
    assert_eq!(fs::metadata(&definition).unwrap().ino(), original.ino());
    assert_eq!(fs::read(definition).unwrap(), b"local edits");
}

#[test]
fn equivalent_paths_reuse_the_owner_but_another_checkout_with_the_same_name_does_not() {
    let f = Fixture::new();
    directory(&f.0.join("private-project/child"));
    directory(&f.0.join("other"));
    directory(&f.0.join("other/private-project"));
    let state = f.state();
    let id = reserve_new(&mut Registry::create(&state, &f.checkout()).unwrap());
    let alias = f.select("private-project/./child/..");
    let mut registry = Registry::open(&state, &alias).unwrap();
    assert_eq!(registry.pending(), Ok(Some(id)));
    assert_eq!(registry.reserve(), Ok(Reservation::Existing(id)));
    drop(registry);

    let other = f.select("other/private-project");
    let mut registry = Registry::open(&state, &other).unwrap();
    assert_eq!(registry.pending(), Ok(None));
    let other_id = reserve_new(&mut registry);
    assert_ne!(id, other_id);
    drop(registry);
    for (checkout, expected) in [(f.checkout(), id), (other, other_id)] {
        let registry = Registry::open(&state, &checkout).unwrap();
        assert_eq!(registry.pending(), Ok(Some(expected)));
    }
}

#[test]
fn neither_a_replacement_nor_the_moved_original_can_take_a_pending_reservation() {
    let f = Fixture::new();
    let state = f.state();
    let checkout = f.checkout();
    let mut registry = Registry::create(&state, &checkout).unwrap();
    let id = reserve_new(&mut registry);
    let original = f.0.join("private-project");
    let moved = f.0.join("moved");
    fs::rename(&original, &moved).unwrap();
    directory(&original);
    assert!(registry.pending().is_err());
    assert!(registry.reserve().is_err());
    drop(registry);

    for selected in [f.checkout(), f.select("moved")] {
        assert!(
            Registry::open(&state, &selected)
                .and_then(|r| r.pending())
                .is_err()
        );
        assert!(
            Registry::open(&state, &selected)
                .and_then(|mut r| r.reserve())
                .is_err()
        );
    }
    fs::rename(&original, f.0.join("replacement")).unwrap();
    fs::rename(&moved, &original).unwrap();
    let registry = Registry::open(&state, &checkout).unwrap();
    assert_eq!(registry.pending(), Ok(Some(id)));
}

#[test]
fn registry_requires_private_storage_outside_the_entire_checkout() {
    let f = Fixture::new();
    let checkout = f.checkout();
    directory(&f.0.join("private-project/nested"));
    fs::set_permissions(f.0.join("private-state"), fs::Permissions::from_mode(0o750)).unwrap();
    for path in [
        "",
        "private-project",
        "private-project/nested",
        "private-state",
    ] {
        let state = f.select(path);
        assert_eq!(
            Registry::create(&state, &checkout).unwrap_err(),
            Issue::Location
        );
        assert_eq!(
            Registry::open(&state, &checkout).unwrap_err(),
            Issue::Location
        );
        assert!(!f.0.join(path).join(DATABASE).try_exists().unwrap());
    }
}

#[test]
fn existing_empty_or_damaged_files_are_never_initialized_or_replaced() {
    for bytes in [b"".as_slice(), b"unrecognized private state"] {
        let f = Fixture::new();
        let state = f.state();
        let checkout = f.checkout();
        fs::write(f.database(), bytes).unwrap();
        fs::set_permissions(f.database(), fs::Permissions::from_mode(0o600)).unwrap();
        let before = fs::metadata(f.database()).unwrap();
        assert!(Registry::open(&state, &checkout).is_err());
        assert!(Registry::create(&state, &checkout).is_err());
        assert_eq!(fs::metadata(f.database()).unwrap().ino(), before.ino());
        assert_eq!(fs::read(f.database()).unwrap(), bytes);
    }
}

#[test]
fn a_dangling_link_never_creates_storage_elsewhere() {
    let f = Fixture::new();
    let state = f.state();
    let checkout = f.checkout();
    let target = f.0.join("outside");
    symlink(&target, f.database()).unwrap();
    assert!(Registry::open(&state, &checkout).is_err());
    assert!(Registry::create(&state, &checkout).is_err());
    assert_eq!(fs::read_link(f.database()).unwrap(), target);
    assert!(!target.try_exists().unwrap());
}

#[test]
fn a_link_to_a_valid_database_never_grants_access() {
    for hard_link in [false, true] {
        let f = Fixture::new();
        let state = f.state();
        let checkout = f.checkout();
        let id = reserve_new(&mut Registry::create(&state, &checkout).unwrap());
        let target = f.0.join("outside");
        fs::rename(f.database(), &target).unwrap();
        let before = fs::read(&target).unwrap();
        if hard_link {
            fs::hard_link(&target, f.database()).unwrap();
        } else {
            symlink(&target, f.database()).unwrap();
        }
        let entry = fs::symlink_metadata(f.database()).unwrap();
        assert!(Registry::open(&state, &checkout).is_err());
        assert!(Registry::create(&state, &checkout).is_err());
        assert_eq!(
            fs::symlink_metadata(f.database()).unwrap().ino(),
            entry.ino()
        );
        assert_eq!(fs::read(&target).unwrap(), before);
        fs::remove_file(f.database()).unwrap();
        fs::rename(target, f.database()).unwrap();
        let registry = Registry::open(&state, &checkout).unwrap();
        assert_eq!(registry.pending(), Ok(Some(id)));
    }
}

#[path = "registry/interruption.rs"]
mod interruption;

#[path = "registry/database.rs"]
mod database;

#[test]
fn a_long_state_path_is_rejected_before_creating_an_unusable_database() {
    let f = Fixture::new();
    let mut path = f.0.join("private-state");
    for _ in 0..3 {
        path.push("a".repeat(170));
        directory(&path);
    }
    let state = ProjectLocation::open(&path).unwrap();
    assert_eq!(
        Registry::create(&state, &f.checkout()).unwrap_err(),
        Issue::Location
    );
    assert_eq!(fs::read_dir(path).unwrap().count(), 0);
}

#[test]
fn checkout_edits_are_distinct_from_a_changed_git_directory_or_parent() {
    let f = Fixture::new();
    let state = f.state();
    let parent = f.0.join("nested");
    directory(&parent);
    let path = parent.join("repo");
    directory(&path);
    directory(&path.join(".git"));
    let checkout = f.select("nested/repo");
    let mut registry = Registry::create(&state, &checkout).unwrap();
    let id = reserve_new(&mut registry);
    fs::write(path.join(".slingy"), "draft").unwrap();
    fs::write(path.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
    assert_eq!(registry.pending(), Ok(Some(id)));
    fs::rename(path.join(".git"), path.join("previous")).unwrap();
    directory(&path.join(".git"));
    assert_eq!(registry.reserve(), Err(Issue::Conflict));
    fs::rename(path.join(".git"), path.join("different")).unwrap();
    fs::rename(path.join("previous"), path.join(".git")).unwrap();
    assert_eq!(registry.pending(), Ok(Some(id)));
    drop(registry);
    fs::rename(&parent, f.0.join("old")).unwrap();
    directory(&parent);
    fs::rename(f.0.join("old/repo"), &path).unwrap();
    let replacement = f.select("nested/repo");
    let mut registry = Registry::open(&state, &replacement).unwrap();
    assert_eq!(registry.reserve(), Err(Issue::Conflict));
}

#[test]
fn a_registry_inside_an_unrelated_checkout_is_refused() {
    let f = Fixture::new();
    directory(&f.0.join("private-state/.git"));
    assert_eq!(
        Registry::create(&f.state(), &f.checkout()).unwrap_err(),
        Issue::Location
    );
    assert!(!f.database().try_exists().unwrap());
}

#[test]
fn concurrent_callers_get_one_new_reservation_and_one_existing_id() {
    use std::sync::Barrier;
    use std::thread;
    use std::time::{Duration, Instant};

    let f = Fixture::new();
    let state = f.state();
    let checkout = f.checkout();
    let first = Registry::create(&state, &checkout).unwrap();
    let second = Registry::open(&state, &checkout).unwrap();
    let ready = Barrier::new(2);
    let attempt = |mut registry: Registry<'_>| {
        ready.wait();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match registry.reserve() {
                Err(Issue::Busy) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1))
                }
                result => return result.unwrap(),
            }
        }
    };
    let (a, b) = thread::scope(|scope| {
        let other = scope.spawn(|| attempt(first));
        let b = attempt(second);
        (other.join().unwrap(), b)
    });
    let ((Reservation::Created(id), Reservation::Existing(other))
    | (Reservation::Existing(other), Reservation::Created(id))) = (a, b)
    else {
        panic!("callers did not share one setup");
    };
    assert_eq!(id, other);
    assert_ne!(id, 0);
    assert_eq!(
        Registry::open(&state, &checkout).unwrap().pending(),
        Ok(Some(id))
    );
}

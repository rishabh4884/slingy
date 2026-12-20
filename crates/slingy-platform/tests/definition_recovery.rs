//! The checkout and private operation directory are both disposable.
use slingy_platform::ProjectLocation;
use slingy_platform::recovery::{
    InputStatus, Issue, Placement, SetupEvidence, observe_definition, recheck_definition,
    stage_definition,
};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const ID: u128 = 0x7226_5573_21c7_ef09_f8f0_62d1_b6ad_2741;
const LOCK: &str =
    "[[package]]\nname='widget'\nversion='1'\nsource={registry='https://canary-one.invalid'}";

struct Fixture(PathBuf);

fn directory(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn open(path: &Path) -> ProjectLocation {
    ProjectLocation::open(path).unwrap()
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "slingy-canary-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        directory(&root);
        let checkout = root.join("project");
        directory(&checkout);
        directory(&root.join("operation"));
        fs::write(
            checkout.join("pyproject.toml"),
            "[project]\nname='canary-app'\nrequires-python='>=3.11'\ndependencies=['widget']",
        )
        .unwrap();
        fs::write(checkout.join("uv.lock"), LOCK).unwrap();
        Self(root)
    }

    fn checkout(&self) -> ProjectLocation {
        open(&self.0.join("project"))
    }

    fn staging(&self) -> ProjectLocation {
        open(&self.0.join("operation"))
    }

    fn stage(&self) {
        let checkout = self.checkout();
        let review = checkout.review_adoption().unwrap();
        drop(stage_definition(&review, &self.staging(), ID).unwrap());
    }

    fn observe(&self) -> Result<Placement, Issue> {
        observe_definition(&self.checkout(), &self.staging(), ID)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn staging_needs_private_storage_separate_from_both_checkout_and_ancestors() {
    let f = Fixture::new();
    let selected = f.checkout();
    let review = selected.review_adoption().unwrap();
    directory(&f.0.join("project/nested"));
    fs::set_permissions(f.0.join("operation"), fs::Permissions::from_mode(0o750)).unwrap();
    for path in ["", "project", "project/nested", "operation"] {
        let path = f.0.join(path);
        let storage = open(&path);
        assert_eq!(
            stage_definition(&review, &storage, ID).unwrap_err(),
            Issue::Location
        );
        assert_eq!(
            observe_definition(&selected, &storage, ID),
            Err(Issue::Location)
        );
        for name in ["intent", "pending", ".slingy"] {
            assert!(!path.join(name).try_exists().unwrap());
        }
    }
}

#[test]
fn a_hidden_source_edit_invalidates_review_before_any_private_write() {
    let f = Fixture::new();
    let checkout = f.checkout();
    let review = checkout.review_adoption().unwrap();
    fs::write(f.0.join("project/uv.lock"), LOCK.replace("one", "two")).unwrap();
    assert_eq!(
        review.adoption().draft,
        checkout.review_adoption().unwrap().adoption().draft
    );
    assert_eq!(
        stage_definition(&review, &f.staging(), ID).unwrap_err(),
        Issue::Changed
    );
    assert_eq!(fs::read_dir(f.0.join("operation")).unwrap().count(), 0);
    assert!(!f.0.join("project/.slingy").exists());
}

#[test]
fn only_one_owner_can_stage_and_repeated_observation_preserves_the_private_files() {
    let f = Fixture::new();
    let checkout = f.checkout();
    let review = checkout.review_adoption().unwrap();
    let storage = f.staging();
    assert_eq!(f.observe(), Err(Issue::NoRecord));
    let owner = stage_definition(&review, &storage, ID).unwrap();
    assert_eq!(format!("{owner:?}"), "PreparedDefinition [private]");
    assert_eq!(owner.placement(), Ok(Placement::Staged));
    assert_eq!(f.observe(), Err(Issue::Busy));
    assert_eq!(
        stage_definition(&review, &f.staging(), ID).unwrap_err(),
        Issue::Busy
    );
    drop(owner);
    let intent = f.0.join("operation/intent");
    let pending = f.0.join("operation/pending");
    for file in [&intent, &pending] {
        assert_eq!(fs::metadata(file).unwrap().mode() & 0o7777, 0o600);
    }
    let bytes = fs::read(&intent).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("canary"));
    assert!(!bytes.windows(16).any(|w| w == ID.to_le_bytes()));
    let wrong = observe_definition(&checkout, &storage, ID + 1).unwrap_err();
    assert_eq!(wrong, Issue::InvalidRecord);
    let message = format!("{wrong:?} {wrong}");
    assert!(!message.contains("canary") && !message.contains(&ID.to_string()));
    assert_eq!(
        stage_definition(&review, &storage, ID).unwrap_err(),
        Issue::Occupied
    );
    for _ in 0..2 {
        assert_eq!(f.observe(), Ok(Placement::Staged));
    }
    assert_eq!(fs::read(&intent).unwrap(), bytes);
    assert_eq!(
        fs::read_to_string(pending).unwrap(),
        review.adoption().draft.as_ref().unwrap().text
    );
    assert!(!f.0.join("project/.slingy").exists());
}

#[test]
fn placement_and_review_freshness_are_independent_after_reopening() {
    let f = Fixture::new();
    f.stage();
    let check = |inputs| {
        assert_eq!(f.observe(), Ok(Placement::Staged));
        let result = recheck_definition(&f.checkout(), &f.staging(), ID);
        assert_eq!(
            result,
            Ok(SetupEvidence {
                placement: Placement::Staged,
                inputs
            })
        );
        assert!(!format!("{result:?}").contains("canary"));
    };
    check(InputStatus::Match);
    let root = f.0.join("project");
    fs::write(root.join("notes"), "unrelated").unwrap();
    check(InputStatus::Match);
    fs::write(root.join(".python-version"), "3.12").unwrap();
    check(InputStatus::ChangedOrUnavailable);
    fs::remove_file(root.join(".python-version")).unwrap();
    check(InputStatus::Match);
    fs::write(root.join("poetry.lock"), b"canary\xff").unwrap();
    check(InputStatus::ChangedOrUnavailable);
    fs::remove_file(root.join("poetry.lock")).unwrap();
    fs::write(root.join("uv.lock"), LOCK.replace("one", "two")).unwrap();
    check(InputStatus::ChangedOrUnavailable);
    fs::write(root.join("uv.lock"), b"\xff").unwrap();
    check(InputStatus::ChangedOrUnavailable);
    assert_eq!(fs::read(root.join("uv.lock")).unwrap(), b"\xff");
}

#[test]
fn corruption_truncation_and_extra_bytes_never_trigger_record_repair() {
    let f = Fixture::new();
    f.stage();
    let path = f.0.join("operation/intent");
    let original = fs::read(&path).unwrap();
    let mut modified = original.clone();
    modified[original.len() / 2] ^= 1;
    let mut extra = original.clone();
    extra.push(0);
    for bad in [
        vec![],
        original[..original.len() - 1].to_vec(),
        modified,
        extra,
    ] {
        fs::write(&path, &bad).unwrap();
        assert_eq!(f.observe(), Err(Issue::InvalidRecord));
        assert_eq!(fs::read(&path).unwrap(), bad);
    }
}

#[test]
fn a_same_size_edit_with_the_original_timestamp_still_blocks_recovery() {
    let f = Fixture::new();
    f.stage();
    let path = f.0.join("operation/pending");
    let metadata = fs::metadata(&path).unwrap();
    let edited = fs::read_to_string(&path)
        .unwrap()
        .replace("canary-app", "canary-new");
    fs::write(&path, &edited).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(metadata.modified().unwrap())
        .unwrap();
    let current = fs::metadata(&path).unwrap();
    assert_eq!(current.ino(), metadata.ino());
    assert_eq!(current.len(), metadata.len());
    assert_eq!(current.modified().unwrap(), metadata.modified().unwrap());
    assert_eq!(f.observe(), Err(Issue::Conflict));
    assert_eq!(fs::read_to_string(path).unwrap(), edited);
}

#[test]
fn even_an_identical_copy_cannot_replace_the_record_or_pending_file_after_restart() {
    for (name, issue) in [
        ("intent", Issue::InvalidRecord),
        ("pending", Issue::Conflict),
    ] {
        let f = Fixture::new();
        let checkout = f.checkout();
        let review = checkout.review_adoption().unwrap();
        let storage = f.staging();
        let owner = stage_definition(&review, &storage, ID).unwrap();
        let path = f.0.join("operation").join(name);
        let old = f.0.join("original");
        fs::rename(&path, &old).unwrap();
        fs::copy(&old, &path).unwrap();
        let modified = fs::metadata(&old).unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(owner.placement(), Err(issue));
        drop(owner);
        assert_eq!(f.observe(), Err(issue));
        assert_eq!(fs::read(path).unwrap(), fs::read(old).unwrap());
    }
}

#[test]
fn links_and_widened_permissions_block_both_private_files() {
    for (name, issue) in [
        ("intent", Issue::InvalidRecord),
        ("pending", Issue::Conflict),
    ] {
        for case in ["hard", "symbolic", "permissions"] {
            let f = Fixture::new();
            f.stage();
            let path = f.0.join("operation").join(name);
            let other = f.0.join("canary-neighbour");
            let bytes = fs::read(&path).unwrap();
            match case {
                "hard" => fs::hard_link(&path, &other).unwrap(),
                "symbolic" => {
                    fs::rename(&path, &other).unwrap();
                    symlink(&other, &path).unwrap();
                }
                _ => fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap(),
            }
            assert_eq!(f.observe(), Err(issue), "{name} {case}");
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(!f.0.join("project/.slingy").exists());
        }
    }
}

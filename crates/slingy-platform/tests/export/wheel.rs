//! A fixed, uncompressed wheel for the export trial. Its lock pins stay
//! independent of the bytes produced during a run.
use super::launch::{Role, collect, collect_bytes, restricted};
use super::{Fixture, package, sample_request};
use slingy_core::artifact::IntegrityError;
use slingy_core::inspection::plan::{InputComparison, Plan, WheelKey};
use slingy_platform::ProjectLocation;
use slingy_platform::setup::generation::GenerationLayout;
use slingy_platform::setup::{
    AdoptOutcome, OfflineStatus, Registration, Retention, SetupStore, StagedBuilds,
    WheelPreparationError, WheelProposal,
};
use slingy_platform::staging::{
    ArchiveError, ArchiveLimits, ExtractionTarget, StageError, StagedWheel, WheelScheme,
};
use std::fs::{DirBuilder, File, Permissions};
use std::io::{self, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

pub(super) const FILENAME: &str = "framelevels-1.0-py3-none-any.whl";
pub(super) const SIZE: u64 = 1049;
pub(super) const PAYLOAD: u64 = 501;
const LIMITS: ArchiveLimits = ArchiveLimits {
    max_archive_bytes: SIZE,
    max_entries: 4,
    max_file_bytes: PAYLOAD,
    max_expanded_bytes: PAYLOAD,
};
const PREFIX: &str = "candidate";
const SCHEME: WheelScheme<'static> = WheelScheme {
    purelib: "lib/site-packages",
    platlib: "lib/site-packages",
    scripts: "bin",
    headers: "include",
    data: "",
};
pub(super) const GENERATION: GenerationLayout<'static> = GenerationLayout {
    limits: LIMITS,
    scheme: SCHEME,
    reserved: &["bin/python", "bin/python3", "bin/ffmpeg"],
    max_directories: 5,
    reserve_bytes: 0,
};
pub(super) const SHA256: &str = "213bad252c24785d975c74318f4c4276a776b307dea6b6cf89f44ba454606501";
const KEY: WheelKey<'static> = WheelKey {
    packages: "libs",
    row: 1,
    wheel: 1,
};
const BAD_DIGEST: WheelPreparationError =
    WheelPreparationError::Stage(StageError::Integrity(IntegrityError::DigestMismatch));

pub(super) const BUILD: &str = r#"
import base64, hashlib, io, sys, zipfile

info = 'framelevels-1.0.dist-info/'
files = {
    'framelevels.py': b'''import zlib

__version__ = '1.0'

def unpack(data):
    return zlib.decompress(data)
''',
    info + 'METADATA': b'Metadata-Version: 2.1\nName: framelevels\nVersion: 1.0\n\n',
    info + 'WHEEL': b'Wheel-Version: 1.0\nGenerator: slingy-test\nRoot-Is-Purelib: true\nTag: py3-none-any\n\n',
}
records = []
for name, data in files.items():
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b'=')
    records.append(f'{name},sha256={digest.decode("ascii")},{len(data)}\n')
records.append(info + 'RECORD,,\n')
files[info + 'RECORD'] = ''.join(records).encode('ascii')

buffer = io.BytesIO()
with zipfile.ZipFile(buffer, 'w') as wheel:
    for name, data in files.items():
        entry = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
        entry.create_system = 3
        entry.external_attr = 0o100644 << 16
        entry.compress_type = zipfile.ZIP_STORED
        wheel.writestr(entry, data)
sys.stdout.buffer.write(buffer.getvalue())
"#;

fn target(parent: &ProjectLocation) -> ExtractionTarget<'_, ProjectLocation> {
    ExtractionTarget {
        parent,
        name: PREFIX,
        reserved: GENERATION.reserved,
        max_directories: GENERATION.max_directories,
        reserve_bytes: GENERATION.reserve_bytes,
    }
}

// The archive exists throughout the probe. Even knowing its exact name
// must not give this worker a second way to import the module.
const IMPORT: &str = r#"
import errno, os, signal, sys
from importlib import machinery, metadata
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGALRM})
signal.alarm(30)
assert sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
assert 'HOME' not in os.environ and 'PYTHONPATH' not in os.environ
if sys.platform == 'darwin':
    import resource
    assert resource.getrlimit(resource.RLIMIT_NPROC) == (0, 0)
library, archive = sys.argv[1:3]
try:
    open(archive, 'rb')
except OSError as error:
    assert error.errno in (errno.EPERM, errno.EACCES, errno.ENOENT)
else:
    sys.exit(50)
sys.path.insert(0, library)
import framelevels
assert isinstance(framelevels.__loader__, machinery.SourceFileLoader)
assert framelevels.__spec__.origin == os.path.join(library, 'framelevels.py')
dist, = metadata.distributions(path=[library])
assert dist.metadata['Name'] == 'framelevels'
assert dist.version == framelevels.__version__ == '1.0'
assert 'framelevels.py' in {str(path) for path in dist.files}
try:
    open(os.path.join(library, 'unexpected'), 'xb')
except OSError as error:
    assert error.errno in (errno.EPERM, errno.EACCES, errno.EROFS)
else:
    sys.exit(51)
"#;

pub(super) fn worker(root: &Path, python: &Path, body: &str, library: &Path) -> Command {
    let mut cmd = restricted(root, Role::Producer { python, library });
    cmd.env_clear()
        .current_dir("/")
        .args(["-I", "-S", "-B", "-c"]);
    // Only the new interpreter changes its own limits, before package code.
    #[cfg(target_os = "macos")]
    cmd.arg(super::limit::LIMIT_AND_EXEC).arg(python);
    cmd.arg(format!("{IMPORT}\n{body}"))
        .arg(library)
        .arg(root.join(FILENAME));
    cmd
}

// Neither the checkout nor the archive directory doubles as private state.
// The builder and the importers never receive a path to the registry.
pub(super) struct Main {
    pub(super) checkout: ProjectLocation,
    location: ProjectLocation,
    pub(super) home: Fixture,
    pub(super) registration: Registration,
}

impl Main {
    pub(super) fn register(project: &Fixture) -> Self {
        let home = Fixture::empty();
        DirBuilder::new()
            .mode(0o700)
            .create(home.0.join("registry"))
            .unwrap();
        let location = ProjectLocation::open(&home.0).unwrap();
        let checkout = ProjectLocation::open(&project.0).unwrap();
        let store = SetupStore::open(&location).unwrap();
        let adoption = checkout.review_adoption().unwrap();
        let proposal = store.propose_existing(&adoption).unwrap();
        assert!(proposal.creates_registry());
        let AdoptOutcome::Registered(registration) = proposal.approve_registration().unwrap()
        else {
            panic!("expected a fresh registration for this checkout");
        };
        assert_eq!(registration.project_name(), "test");
        assert_eq!(registration.revision(), 1);
        Self {
            checkout,
            location,
            home,
            registration,
        }
    }

    fn review<'a>(&'a self, store: &'a SetupStore<'a>, reviewed: &Plan) -> WheelProposal<'a> {
        let proposal = store
            .review_wheel(&self.checkout, sample_request(), KEY, SIZE)
            .unwrap();
        let space = proposal.copy_space().unwrap();
        assert_eq!(space.required_bytes, SIZE);
        assert!(space.fits());
        assert_eq!(proposal.registration(), &self.registration);
        assert_eq!(
            proposal.plan().compare_inputs(reviewed),
            InputComparison::SameObservations
        );
        proposal
    }

    fn retain_file(&self, reviewed: &Plan, bytes: &[u8]) -> Result<(), WheelPreparationError> {
        with_library(bytes, |library| {
            let store = SetupStore::open(&self.location).unwrap();
            let retain = || {
                self.review(&store, reviewed)
                    .review_local_file(library, FILENAME)
                    .unwrap()
                    .retain_approved()
            };
            assert_eq!(retain()?, Retention::Stored);
            assert_eq!(retain()?, Retention::AlreadyStored);
            Ok(())
        })
    }

    fn reuse(&self, reviewed: &Plan) -> Result<StagedWheel, WheelPreparationError> {
        // No original library or open store survives into this fresh review.
        let store = SetupStore::open(&self.location).unwrap();
        let staged = self.review(&store, reviewed).reuse_approved();
        assert_eq!(
            store.registered(&self.checkout).unwrap().as_ref(),
            Some(&self.registration)
        );
        staged
    }

    // Inventory discovers the task's pinned files without a caller-supplied
    // wheel key. Check it against the exact entry used by the importer.
    fn check_inventory(&self, reviewed: &Plan, expected: OfflineStatus) {
        let store = SetupStore::open(&self.location).unwrap();
        let proposal = store
            .review_offline_wheels(&self.checkout, sample_request(), SIZE)
            .unwrap();
        assert_eq!(proposal.registration(), &self.registration);
        assert_eq!(
            proposal.plan().compare_inputs(reviewed),
            InputComparison::SameObservations
        );
        let inventory = proposal.verify_approved().unwrap();
        assert_eq!(inventory.task, reviewed.task);
        assert_eq!(inventory.case, reviewed.case);
        assert_eq!(inventory.target, reviewed.target);
        assert_eq!(inventory.byte_limit, SIZE);
        let [entry] = inventory.entries.as_slice() else {
            panic!("expected one pinned wheel for the sample export");
        };
        assert_eq!(entry.packages, KEY.packages);
        assert_eq!(entry.runtime, "py");
        assert_eq!(entry.name, "framelevels");
        assert_eq!(entry.version, "1.0");
        assert_eq!(
            (entry.row, entry.wheel, entry.bytes),
            (KEY.row, KEY.wheel, SIZE)
        );
        assert_eq!(entry.status, expected);
        let (verified, missing) = match expected {
            OfflineStatus::Missing => (0, SIZE),
            OfflineStatus::Verified => (SIZE, 0),
            _ => panic!("unexpected inventory state in the export trial"),
        };
        assert_eq!(inventory.verified_bytes, verified);
        assert_eq!(inventory.charged_bytes, verified);
        assert_eq!(inventory.missing_bytes, Some(missing));
        let [transfer] = inventory.transfers.as_slice() else {
            panic!("expected one package set for the export");
        };
        assert_eq!(transfer.packages, KEY.packages);
        assert_eq!(transfer.runtime, "py");
        assert_eq!(transfer.reusable_releases, usize::from(verified != 0));
        assert_eq!(transfer.missing_releases, usize::from(missing != 0));
        assert_eq!(transfer.min_bytes, Some(missing));
        assert_eq!(transfer.max_bytes, Some(missing));
        assert_eq!(
            store.registered(&self.checkout).unwrap().as_ref(),
            Some(&self.registration)
        );
    }

    fn check_missing(&self, reviewed: &Plan) {
        self.check_inventory(reviewed, OfflineStatus::Missing);
        assert_eq!(
            self.reuse(reviewed).unwrap_err(),
            WheelPreparationError::NotRetained
        );
    }

    pub(super) fn store(&self) -> SetupStore<'_> {
        SetupStore::open(&self.location).unwrap()
    }

    pub(super) fn builds<'a>(
        &'a self,
        store: &'a SetupStore<'a>,
        reviewed: &Plan,
    ) -> StagedBuilds<'a> {
        let proposal = store
            .review_offline_wheels(&self.checkout, sample_request(), SIZE)
            .unwrap()
            .select_builds(&[KEY])
            .unwrap();
        assert_eq!(proposal.registration(), &self.registration);
        assert_eq!(
            proposal.plan().compare_inputs(reviewed),
            InputComparison::SameObservations
        );
        assert_eq!(proposal.required_bytes(), SIZE);
        proposal.stage_approved().unwrap()
    }

    pub(super) fn verify_candidate(&self, root: &Path, reviewed: &Plan) {
        let store = SetupStore::open(&self.location).unwrap();
        let parent = ProjectLocation::open(root).unwrap();
        self.builds(&store, reviewed)
            .review_extraction(LIMITS, SCHEME, target(&parent))
            .unwrap()
            .verify_existing_approved()
            .unwrap();
    }

    fn extract(&self, root: &Path, reviewed: &Plan) {
        let directory = File::open(root).unwrap();
        let parent = ProjectLocation::open(root).unwrap();
        let store = SetupStore::open(&self.location).unwrap();
        let builds = self.builds(&store, reviewed);
        let proposal = builds
            .review_extraction(LIMITS, SCHEME, target(&parent))
            .unwrap();
        let tree = proposal.report().clone();
        assert_eq!((tree.files, tree.directories), (4, 5));
        assert_eq!(tree.expanded_bytes, PAYLOAD);
        // Query only the disposable private volume. An artificial allowance
        // exercises the deficit calculation without reserving disk space.
        let space = proposal.space();
        assert!(space.rounded_file_bytes >= PAYLOAD);
        assert_eq!(space.rounded_file_bytes % space.unit_bytes, 0);
        if space.unit_bytes >= PAYLOAD {
            assert_eq!(space.rounded_file_bytes, 4 * space.unit_bytes);
        }
        let large = tree
            .estimate_space(&directory, u64::MAX - space.rounded_file_bytes)
            .unwrap();
        assert_eq!(large.shortfall_bytes(), u64::MAX - large.available_bytes);
        let [placement] = tree.wheels.as_slice() else {
            panic!("expected a single selected wheel");
        };
        assert_eq!((placement.purelib_files, placement.relocated_files), (4, 0));
        let identity = placement.identity;
        assert!(identity.root_is_purelib);
        let verified = identity.record;
        assert_eq!(verified.hashed_files, 3);
        let report = verified.archive;
        assert_eq!(report.archive_bytes, SIZE);
        assert_eq!(report.expanded_bytes, PAYLOAD);
        assert_eq!(
            (report.files, report.directories, report.deflated_files),
            (4, 0, 0)
        );
        assert!(!root.join(PREFIX).try_exists().unwrap());
        assert_eq!(
            proposal.extract_approved(&AtomicBool::new(false)).unwrap(),
            tree
        );
    }

    pub(super) fn prepare(&self, root: &Path, python: &Path, reviewed: &Plan) -> PathBuf {
        self.check_missing(reviewed);
        let (_, pin) = reviewed.select_wheel(KEY, SIZE).unwrap();
        let mut build = restricted(root, Role::Build(python));
        build.env_clear().args(["-I", "-S", "-B", "-c", BUILD]);
        let mut bytes = collect_bytes(build, root, "build", 0);
        assert_eq!(bytes.len() as u64, SIZE);
        let path = root.join(FILENAME);
        // Corrupt exactly one byte without changing the declared size. The
        // failed attempt cannot publish a retained object or importable path.
        bytes[0] ^= 1;
        assert_eq!(self.retain_file(reviewed, &bytes).unwrap_err(), BAD_DIGEST);
        self.check_missing(reviewed);
        assert!(!path.try_exists().unwrap());
        bytes[0] ^= 1;
        self.retain_file(reviewed, &bytes).unwrap();
        drop(bytes);
        self.check_inventory(reviewed, OfflineStatus::Verified);
        let mut staged = self.reuse(reviewed).unwrap();
        // The reviewed archive is still private. Refuse an undersized
        // expansion budget before allowing either import route.
        assert_eq!(
            staged.review_expansion(ArchiveLimits {
                max_expanded_bytes: PAYLOAD - 1,
                ..LIMITS
            }),
            Err(ArchiveError::ExpansionLimit)
        );
        self.extract(root, reviewed);
        assert!(!path.try_exists().unwrap());
        // zipimport needs a path. Only the disposable controller can see this
        // copy while it is being written. Recheck it before granting access.
        let mut archive = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        assert_eq!(io::copy(&mut staged, &mut archive).unwrap(), SIZE);
        archive
            .set_permissions(Permissions::from_mode(0o400))
            .unwrap();
        archive.sync_all().unwrap();
        archive.rewind().unwrap();
        assert_eq!(pin.check_bytes(&archive, SIZE).unwrap(), SIZE);
        drop(archive);
        drop(staged);
        self.verify_candidate(root, reviewed);
        let library = root.join(PREFIX).join(SCHEME.purelib);
        let probe = worker(root, python, "print('verified')", &library);
        assert!(collect(probe, root, "extracted", 0) == "verified\n");
        self.verify_candidate(root, reviewed);
        path
    }
}

// The builder has exited before this disposable library exists. The
// importer cannot fall back to it even if it guesses the original path.
fn with_library<T>(bytes: &[u8], check: impl FnOnce(&ProjectLocation) -> T) -> T {
    let source = Fixture::empty();
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(source.0.join(FILENAME))
        .unwrap()
        .write_all(bytes)
        .unwrap();
    let original = package(&source);
    let result = check(&ProjectLocation::open(&source.0).unwrap());
    assert_eq!(package(&source), original);
    let root = source.0.clone();
    drop(source);
    assert!(!root.try_exists().unwrap());
    result
}

#[test]
fn a_registered_export_rejects_wrong_wheel_bytes_before_any_tool_runs() {
    let project = Fixture::new();
    project.define(true);
    let reviewed = project.review(true);
    let main = Main::register(&project);
    main.check_missing(&reviewed);
    let bytes = &[0; SIZE as usize][..];
    with_library(bytes, |library| {
        let store = SetupStore::open(&main.location).unwrap();
        let stream = main.review(&store, &reviewed).stage_approved(bytes);
        assert_eq!(stream.unwrap_err(), BAD_DIGEST);
        let file = main
            .review(&store, &reviewed)
            .review_local_file(library, FILENAME)
            .unwrap();
        assert_eq!(file.stage_approved().unwrap_err(), BAD_DIGEST);
    });
    assert_eq!(main.retain_file(&reviewed, bytes).unwrap_err(), BAD_DIGEST);
    main.check_missing(&reviewed);
}

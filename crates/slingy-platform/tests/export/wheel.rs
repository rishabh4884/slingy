//! A fixed, uncompressed wheel for the export trial. Its lock pins stay
//! independent of the bytes produced during a run.
use super::launch::{Role, collect_bytes, restricted};
use slingy_core::artifact::IntegrityError;
use slingy_core::inspection::plan::Candidate;
use slingy_platform::staging::{StageError, stage_wheel};
use std::fs::{File, Permissions};
use std::io::{self, Seek};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub(super) const FILENAME: &str = "framelevels-1.0-py3-none-any.whl";
pub(super) const SIZE: u64 = 1049;
pub(super) const SHA256: &str = "213bad252c24785d975c74318f4c4276a776b307dea6b6cf89f44ba454606501";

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

pub(super) fn prepare(root: &Path, python: &Path, pin: &Candidate) -> PathBuf {
    let mut build = restricted(root, Role::Build(python));
    build.env_clear().args(["-I", "-S", "-B", "-c", BUILD]);
    let mut bytes = collect_bytes(build, root, "build", 0);
    assert_eq!(bytes.len() as u64, SIZE);
    let storage = File::open(root).unwrap();
    let path = root.join(FILENAME);
    // Corrupt exactly one byte without changing the declared size. The
    // failed attempt cannot expose an importable path.
    bytes[0] ^= 1;
    assert_eq!(
        stage_wheel(&storage, pin, &bytes[..], SIZE).unwrap_err(),
        StageError::Integrity(IntegrityError::DigestMismatch)
    );
    assert!(!path.try_exists().unwrap());
    bytes[0] ^= 1;
    let mut staged = stage_wheel(&storage, pin, &bytes[..], SIZE).unwrap();
    // zipimport needs a path. Only the disposable controller can see this
    // copy while it is being written. Recheck it before granting access.
    let mut archive = File::create_new(&path).unwrap();
    assert_eq!(io::copy(&mut staged, &mut archive).unwrap(), SIZE);
    archive
        .set_permissions(Permissions::from_mode(0o400))
        .unwrap();
    archive.sync_all().unwrap();
    archive.rewind().unwrap();
    assert_eq!(pin.check_bytes(&archive, SIZE).unwrap(), SIZE);
    path
}

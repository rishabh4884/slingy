use super::{Job, PROBE_TIMEOUT, PythonWorker, WorkerError};
use crate::setup::access;
use rustix::fs::{Mode, OFlags, open};
use rustix::process::{getegid, geteuid, getgid, getuid};
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(target_os = "macos")]
pub(super) const LAUNCHER: &str = "/usr/bin/sandbox-exec";
#[cfg(target_os = "linux")]
pub(super) const LAUNCHER: &str = "/usr/bin/bwrap";

#[cfg(target_os = "macos")]
pub(super) fn interpreter() -> Option<PathBuf> {
    [
        "/Library/Developer/CommandLineTools",
        "/Applications/Xcode.app/Contents/Developer",
    ]
    .into_iter()
    .find_map(|developer| {
        let framework = Path::new(developer).join("Library/Frameworks/Python3.framework");
        let binary = framework
            .join("Versions/Current/Resources/Python.app/Contents/MacOS/Python")
            .canonicalize()
            .ok()?;
        (binary.starts_with(framework) && trusted_binary(&binary)).then_some(binary)
    })
}

#[cfg(target_os = "linux")]
pub(super) fn interpreter() -> Option<PathBuf> {
    let binary = Path::new("/usr/bin/python3").canonicalize().ok()?;
    (binary.parent()? == Path::new("/usr/bin")).then_some(binary)
}

fn trusted_binary(path: &Path) -> bool {
    path.canonicalize().is_ok_and(|actual| actual == path)
        && path.metadata().is_ok_and(|meta| {
            meta.is_file()
                && meta.uid() == 0
                && meta.mode() & 0o6022 == 0
                && meta.mode() & 0o111 != 0
        })
}

// This is a second check on a controller-issued directory, not authority
// to import arbitrary directories supplied in a project definition.
fn verify_library(path: &Path) -> Result<&str, WorkerError> {
    let denied = WorkerError::InvalidJob;
    let name = path.to_str().ok_or(denied)?;
    if !path.is_absolute()
        || name.chars().any(char::is_control)
        || path.canonicalize().map_err(|_| denied)?.as_os_str() != path.as_os_str()
    {
        return Err(denied);
    }
    let file =
        File::from(open(path, crate::READ | OFlags::DIRECTORY, Mode::empty()).map_err(|_| denied)?);
    let meta = file.metadata().map_err(|_| denied)?;
    if meta.uid() != geteuid().as_raw()
        || !matches!(meta.mode() & 0o7777, 0o500 | 0o700)
        || !access::permits(&file, true)
    {
        return Err(denied);
    }
    Ok(name)
}

impl PythonWorker {
    pub(super) fn check_tools(&self) -> Result<(), WorkerError> {
        if getuid().is_root()
            || getuid() != geteuid()
            || getgid() != getegid()
            || !self.executables().into_iter().all(trusted_binary)
        {
            return Err(WorkerError::Unavailable);
        }
        Ok(())
    }

    pub(super) fn command(&self, job: Option<&Job<'_>>) -> Result<Command, WorkerError> {
        self.check_tools()?;
        let library = job
            .and_then(|job| job.library)
            .map(verify_library)
            .transpose()?;
        let input = job.is_some_and(|job| job.input.is_some());
        let mut command = Command::new(LAUNCHER);
        command.env_clear().current_dir("/");
        let imports = restrict(&mut command, &self.python, library, input)?;
        let timeout = job.map_or(PROBE_TIMEOUT, |job| job.timeout);
        let seconds = timeout.as_secs() + u64::from(timeout.subsec_nanos() != 0);
        command
            .args(["-I", "-S", "-B", "-c", BOOTSTRAP])
            .arg(job.map_or("", |job| job.version))
            .arg(seconds.to_string())
            .arg(imports);
        Ok(command)
    }
}

#[cfg(target_os = "macos")]
fn restrict<'a>(
    command: &mut Command,
    python: &Path,
    library: Option<&'a str>,
    input: bool,
) -> Result<&'a str, WorkerError> {
    let framework = python
        .ancestors()
        .find(|dir| dir.ends_with("Python3.framework"))
        .ok_or(WorkerError::Unavailable)?;
    let mut profile = String::from(
        r#"
(version 1)
(deny default)
(import "dyld-support.sb")
(allow sysctl-read)
(allow file-read* file-map-executable (subpath "/usr/lib") (subpath "/System/Library"))
(allow file-read* (literal "/dev/null") (literal "/dev/urandom") (literal "/dev/random"))
(allow process-exec (literal (param "PYTHON")))
(allow file-read-metadata (path-ancestors (param "FRAMEWORK")))
(allow file-read* file-map-executable (subpath (param "FRAMEWORK")))
"#,
    );
    command
        .arg("-D")
        .arg(format!("FRAMEWORK={}", framework.display()));
    command
        .arg("-D")
        .arg(format!("PYTHON={}", python.display()));
    if input {
        profile.push_str(r#"(allow file-read* (literal "/dev/stdin") (literal "/dev/fd/0"))"#);
    }
    if let Some(library) = library {
        command.arg("-D").arg(format!("LIBRARY={library}"));
        profile.push_str(
            r#"
(allow file-read-metadata (path-ancestors (param "LIBRARY")))
(allow file-read* (subpath (param "LIBRARY")))
"#,
        );
    }
    command.arg("-p").arg(profile).arg(python);
    Ok(library.unwrap_or(""))
}

#[cfg(target_os = "linux")]
fn restrict(
    command: &mut Command,
    python: &Path,
    library: Option<&str>,
    input: bool,
) -> Result<&'static str, WorkerError> {
    command.args([
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-net",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/usr/lib",
        "/usr/lib",
        "--ro-bind-try",
        "/usr/lib64",
        "/usr/lib64",
        "--ro-bind",
        "/lib",
        "/lib",
        "--ro-bind-try",
        "/lib64",
        "/lib64",
        "--chdir",
        "/",
    ]);
    // Resolve /dev/stdin against a new PID namespace, never host /proc.
    if input {
        command.args([
            "--proc",
            "/proc",
            "--remount-ro",
            "/proc",
            "--symlink",
            "/proc/self/fd/0",
            "/dev/stdin",
        ]);
    }
    let imports = if let Some(library) = library {
        command.args(["--ro-bind", library, "/slingy-purelib"]);
        "/slingy-purelib"
    } else {
        ""
    };
    command.arg("--ro-bind").arg(python).args([
        "/usr/bin/python3",
        "--remount-ro",
        "/",
        "--",
        "/usr/bin/python3",
    ]);
    Ok(imports)
}

// The trusted prelude executes before admitting project imports. Keep the
// source and input off argv. Read exactly the framed source, leaving every
// byte of the optional input in fd 0. The controller checks the version
// prefix written before any project code can write stdout.
const BOOTSTRAP: &str = r#"
import os, resource, signal, sys
expected, seconds, library = sys.argv[1:]
seconds = int(seconds)
if os.getuid() == 0 or os.getuid() != os.geteuid() or os.getgid() != os.getegid():
    sys.exit(1)
if sys.implementation.name != 'cpython':
    sys.exit(1)
os.environ.clear()
os.closerange(3, 1 << 20)
resource.setrlimit(resource.RLIMIT_NPROC, (0, 0))
resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
resource.setrlimit(resource.RLIMIT_FSIZE, (0, 0))
resource.setrlimit(resource.RLIMIT_NOFILE, (64, 64))
resource.setrlimit(resource.RLIMIT_CPU, (seconds, seconds))
if sys.platform == 'linux':
    resource.setrlimit(resource.RLIMIT_AS, (512 << 20, 512 << 20))
signal.alarm(seconds + 1)
version = '.'.join(map(str, sys.version_info[:3]))
os.write(1, version.encode('ascii') + b'\n')
if not expected:
    sys.exit(0)
if version != expected:
    sys.exit(1)

def take(size):
    data = bytearray()
    while len(data) < size:
        part = os.read(0, size - len(data))
        if not part:
            sys.exit(1)
        data.extend(part)
    return bytes(data)

size = int.from_bytes(take(4), 'big')
name = take(take(1)[0]).decode('ascii')
source = take(size)
if name:
    os.environ[name] = '/dev/stdin'
if library:
    sys.path.append(library)
sys.argv = ['<slingy-script>']
exec(compile(source, sys.argv[0], 'exec'), {'__name__': '__main__', '__file__': sys.argv[0]})
"#;

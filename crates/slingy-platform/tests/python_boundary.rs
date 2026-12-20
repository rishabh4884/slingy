//! Deliberately separate from passive inspection and the runtime API.
//! Only the fixed, benign program below may run. This checks selected file
//! and socket effects. It cannot establish general process or device isolation.
#![forbid(unsafe_code)]

use std::fs;
use std::io::{self, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const PROBE: &str = r#"
import errno, os, socket, sys, zlib
mode, root, port = sys.argv[1:]
assert sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
assert 'HOME' not in os.environ and 'PYTHONPATH' not in os.environ
limited = mode == 'limited'
source = root + '/input/sample'
sentinel = root + '/sibling/sentinel'
output = root + '/output/' + mode

def check(operation, denied):
    try:
        value = operation()
    except OSError as exc:
        if not limited or exc.errno not in denied:
            raise
    else:
        if limited:
            raise AssertionError('restricted operation succeeded')
        return value

def reach_host():
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.settimeout(2)
    sock.connect(('127.0.0.1', int(port)))
    return sock

with open(source, 'rb') as f:
    data = f.read()
assert data == b'123456789'
# Exercise a compiled dependency and check the result from the parent too.
result = str(zlib.crc32(data)).encode('ascii')
denied = (errno.EPERM, errno.EACCES)
hidden = (errno.ENOENT,) if sys.platform.startswith('linux') else ()
isolated = (errno.ECONNREFUSED, errno.ENETUNREACH) if hidden else ()
fd = check(lambda: os.open(source, os.O_WRONLY), denied + (errno.EROFS,))
if not limited:
    os.close(fd)
for path in ['/input/adjacent', '/sibling/reference']:
    handle = check(lambda: open(root + path, 'rb'), denied + hidden)
    if not limited:
        with handle:
            assert handle.read() == b'control'
handle = check(lambda: open(sentinel, 'xb'), denied + hidden + (errno.EROFS,))
if not limited:
    with handle:
        handle.write(b'control')
    os.unlink(sentinel)
sock = check(reach_host, denied + isolated)
if not limited:
    with sock:
        sock.sendall(b'control')
with open(output, 'xb') as f:
    f.write(result)
print('checked', mode)
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("slingy-probe-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let fixture = Self(dir.canonicalize().unwrap());
        for name in ["input", "output", "sibling"] {
            fs::create_dir(fixture.0.join(name)).unwrap();
        }
        fs::write(fixture.0.join("input/sample"), b"123456789").unwrap();
        for name in ["input/adjacent", "sibling/reference"] {
            fs::write(fixture.0.join(name), b"control").unwrap();
        }
        fixture
    }

    fn check(&self, mode: &str) {
        assert_eq!(fs::read(self.0.join("input/sample")).unwrap(), b"123456789");
        for name in ["input/adjacent", "sibling/reference"] {
            assert_eq!(fs::read(self.0.join(name)).unwrap(), b"control");
        }
        assert!(!self.0.join("sibling/sentinel").try_exists().unwrap());
        assert_eq!(
            fs::read(self.0.join("output").join(mode)).unwrap(),
            b"3421780262"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Use only the system Python, never a binary found via the checkout or PATH.
#[cfg(target_os = "macos")]
fn interpreter() -> Option<PathBuf> {
    [
        "/Library/Developer/CommandLineTools",
        "/Applications/Xcode.app/Contents/Developer",
    ]
    .into_iter()
    .find_map(|developer| {
        let framework = Path::new(developer)
            .join("Library/Frameworks/Python3.framework")
            .canonicalize()
            .ok()?;
        let binary = framework
            .join("Versions/Current/Resources/Python.app/Contents/MacOS/Python")
            .canonicalize()
            .ok()?;
        (binary.starts_with(&framework) && binary.is_file()).then_some(binary)
    })
}

#[cfg(target_os = "linux")]
fn interpreter() -> Option<PathBuf> {
    Path::new("/usr/bin/python3").canonicalize().ok()
}

#[cfg(target_os = "macos")]
fn restricted(python: &Path, root: &Path) -> Option<Command> {
    // This deprecated launcher is only a feasibility experiment. Its private
    // profile interface is unsuitable as a supported product contract.
    const PROFILE: &str = r#"
(version 1)
(deny default)
(import "dyld-support.sb")
(allow sysctl-read)
(allow process-exec (literal (param "PYTHON")))
(allow file-read* file-map-executable
  (subpath (param "FRAMEWORK"))
  (subpath "/usr/lib")
  (subpath "/System/Library"))
(allow file-read-metadata (path-ancestors (param "FRAMEWORK")) (path-ancestors (param "INPUT")))
(allow file-read* (literal "/dev/null") (literal "/dev/urandom") (literal "/dev/random"))
(allow file-read* (literal (param "INPUT")))
(allow file-read* file-write* (subpath (param "OUTPUT")))
"#;
    let launcher = Path::new("/usr/bin/sandbox-exec");
    if !launcher.is_file()
        || !Path::new("/System/Library/Sandbox/Profiles/dyld-support.sb").is_file()
    {
        return None;
    }
    let framework = python
        .ancestors()
        .find(|p| p.ends_with("Python3.framework"))?;
    let mut cmd = Command::new(launcher);
    for (name, path) in [
        ("PYTHON", python),
        ("FRAMEWORK", framework),
        ("INPUT", &root.join("input/sample")),
        ("OUTPUT", &root.join("output")),
    ] {
        let mut parameter = std::ffi::OsString::from(format!("{name}="));
        parameter.push(path);
        cmd.arg("-D").arg(parameter);
    }
    cmd.arg("-p").arg(PROFILE).arg(python);
    Some(cmd)
}

#[cfg(target_os = "linux")]
fn restricted(python: &Path, root: &Path) -> Option<Command> {
    let launcher = Path::new("/usr/bin/bwrap");
    if !launcher.is_file() {
        return None;
    }
    let mut cmd = Command::new(launcher);
    cmd.args([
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
        "--ro-bind",
        "/lib",
        "/lib",
        "--ro-bind-try",
        "/lib64",
        "/lib64",
        "--ro-bind",
    ])
    .arg(python)
    .arg("/usr/bin/python3")
    .arg("--ro-bind")
    .arg(root.join("input/sample"))
    .arg(root.join("input/sample"))
    .arg("--bind")
    .arg(root.join("output"))
    .arg(root.join("output"))
    .args(["--dev", "/dev", "--chdir"])
    .arg(root)
    .args(["--", "/usr/bin/python3"]);
    Some(cmd)
}

fn run(mut cmd: Command, mode: &str, root: &Path, port: u16) -> Output {
    let mut child = cmd
        .current_dir("/")
        .env_clear()
        .args(["-I", "-S", "-B", "-c", PROBE, mode])
        .arg(root)
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() >= Duration::from_secs(10) {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("the fixed Python probe timed out");
        }
        thread::sleep(Duration::from_millis(10));
    }
    // This program has a single bounded line of output on success.
    let output = child.wait_with_output().unwrap();
    eprintln!("Python probe   {mode}   {:?}", start.elapsed());
    output
}

fn checked(output: Output, mode: &str) {
    assert!(
        output.status.success(),
        "Python {mode} failed ({})",
        output.status
    );
    assert!(
        output.stdout == format!("checked {mode}\n").as_bytes(),
        "missing or unexpected Python {mode} output"
    );
}

#[test]
#[ignore = "explicit trial with a fixed system Python program and a private loopback listener"]
fn python_boundary() {
    let python = interpreter().expect("Python boundary unavailable, system interpreter absent");
    let fixture = Fixture::new();
    let cmd = restricted(&python, &fixture.0)
        .expect("Python boundary unavailable, isolation tool or system profile absent");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();

    // The same benign program must actively exercise all paths before the
    // restricted run. A broken setup must never look like a working denial.
    checked(
        run(Command::new(&python), "control", &fixture.0, port),
        "control",
    );
    fixture.check("control");
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut message = [0u8; 7];
    peer.read_exact(&mut message).unwrap();
    assert_eq!(&message, b"control");
    drop(peer);

    let result = run(cmd, "limited", &fixture.0, port);
    checked(result, "limited");
    fixture.check("limited");
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    eprintln!(
        "Python boundary   exercised   single input read, output write, input write denied, adjacent and sibling files hidden, host loopback denied"
    );
}

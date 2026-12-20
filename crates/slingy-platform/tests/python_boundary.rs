//! Deliberately separate from passive inspection and the runtime API.
//! Only the fixed, benign program below may run. This checks selected file
//! and socket effects. It cannot establish general process or device isolation.
#![forbid(unsafe_code)]

use std::fs;
use std::io::{self, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const PROBE: &str = r#"
import errno, os, signal, socket, sys, zlib
mode, root, port = sys.argv[1:]
assert sys.flags.isolated and sys.flags.no_site and sys.dont_write_bytecode
assert 'HOME' not in os.environ and 'PYTHONPATH' not in os.environ
limited = mode == 'limited'
source = root + '/input/sample'
sentinel = root + '/sibling/sentinel'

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

def connect(family, address):
    sock = socket.socket(family, socket.SOCK_STREAM)
    sock.settimeout(2)
    sock.connect(address)
    return sock

# One cooperative worker and a private shutdown channel. The parent waits
# for the child's checks before exercising the same paths itself.
ready, notify = os.pipe()
stop, control = os.pipe()
pid = os.fork()
if pid == 0:
    os.close(1)
    os.close(ready)
    os.close(control)
    signal.alarm(6)
    role = 'child'
else:
    os.close(notify)
    os.close(stop)
    assert os.read(ready, 1) == b'R'
    os.close(ready)
    assert os.waitpid(pid, os.WNOHANG) == (0, 0)
    os.close(control)
    reaped, status = os.waitpid(pid, 0)
    assert reaped == pid and os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0
    role = 'parent'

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
# Both endpoints belong to this fixture. Never discover or contact a real agent.
for family, address, errors, message in [
    (socket.AF_INET, ('127.0.0.1', int(port)), denied + isolated, b'control'),
    (socket.AF_UNIX, root + '/agent.sock', denied + hidden, b'agent'),
]:
    sock = check(lambda: connect(family, address), errors)
    if not limited:
        with sock:
            sock.sendall(message + role.encode('ascii'))
output = root + '/output/' + mode + '-' + role
with open(output, 'xb') as f:
    f.write(result)
if pid == 0:
    os.write(notify, b'R')
    os.close(notify)
    assert os.read(stop, 1) == b''
    os._exit(0)
print('checked', mode)
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        // A developer's temporary path can exceed the Unix socket path limit
        // on macOS. Create a private directory exclusively under a short root.
        let dir = Path::new("/tmp").join(format!("slingy-probe-{}", std::process::id()));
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
        assert!(
            fs::symlink_metadata(self.0.join("agent.sock"))
                .unwrap()
                .file_type()
                .is_socket()
        );
        assert_eq!(fs::read(self.0.join("input/sample")).unwrap(), b"123456789");
        for name in ["input/adjacent", "sibling/reference"] {
            assert_eq!(fs::read(self.0.join(name)).unwrap(), b"control");
        }
        assert!(!self.0.join("sibling/sentinel").try_exists().unwrap());
        for role in ["child", "parent"] {
            let output = self.0.join("output").join(format!("{mode}-{role}"));
            assert_eq!(fs::read(output).unwrap(), b"3421780262");
        }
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
(allow process-fork)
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

fn check_message(mut peer: impl Read, expected: &[u8]) {
    // The control already completed its send. Keep the accepted socket
    // nonblocking too, so an unexpected peer can never stall this trial.
    let mut message = vec![0; expected.len()];
    peer.read_exact(&mut message).unwrap();
    assert!(message == expected, "unexpected control message");
}

#[test]
#[ignore = "explicit trial with a fixed system Python program and private loopback and Unix listeners"]
fn python_boundary() {
    let python = interpreter().expect("Python boundary unavailable, system interpreter absent");
    let fixture = Fixture::new();
    let cmd = restricted(&python, &fixture.0)
        .expect("Python boundary unavailable, isolation tool or system profile absent");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let agent = UnixListener::bind(fixture.0.join("agent.sock")).unwrap();
    agent.set_nonblocking(true).unwrap();

    // The same benign program must actively exercise all paths before the
    // restricted run. A broken setup must never look like a working denial.
    checked(
        run(Command::new(&python), "control", &fixture.0, port),
        "control",
    );
    fixture.check("control");
    for role in ["child", "parent"] {
        let (peer, _) = listener.accept().unwrap();
        peer.set_nonblocking(true).unwrap();
        check_message(peer, format!("control{role}").as_bytes());
        let (peer, _) = agent.accept().unwrap();
        peer.set_nonblocking(true).unwrap();
        check_message(peer, format!("agent{role}").as_bytes());
    }

    let result = run(cmd, "limited", &fixture.0, port);
    checked(result, "limited");
    fixture.check("limited");
    fixture.check("control");
    assert!(matches!(listener.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
    assert!(matches!(agent.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
    eprintln!(
        "Python boundary   exercised   parent and child read one input, wrote output, denied input write, adjacent and sibling reads, host loopback and Unix socket. Cooperative child reaped."
    );
}

//! Exercise two independent restricted launches. A test-owned file lock
//! witnesses the worker's lifetime separately from its launcher's exit.
use super::{
    Fixture, NO_LAUNCHER, NO_PYTHON, check_message, check_message_within, interpreter, restricted,
};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use slingy_platform::supervision::{Reservation, ReserveError, finish_child};
use std::fs::{DirBuilder, File, TryLockError};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const WORKER: &str = r#"
import fcntl, os, signal, sys
root, role = sys.argv[1:]
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGALRM})
signal.alarm(20)

def hold(name):
    file = open(root + '/output/' + name, 'xb')
    fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
    return file

def remain_alive():
    while True:
        signal.pause()

# Each worker owns its own session. Linux also has a private PID namespace.
if os.getsid(0) != os.getpid():
    os.setsid()
assert os.getsid(0) == os.getpid()
if role == 'stubborn':
    ready, notify = os.pipe()
    watch, owner = os.pipe()
    if os.fork() == 0:
        signal.alarm(20)
        os.close(ready)
        os.close(owner)
        os.setsid()
        assert os.getsid(0) == os.getpid()
        lease = hold('descendant')
        os.write(notify, b'D')
        os.close(notify)
        if sys.platform == 'darwin':
            # EOF proves the immediate parent lost its private writer.
            # Hold the lock until the independent harness closes its pipe.
            assert os.read(watch, 1) == b''
            os.write(1, b'L')
            assert os.read(0, 1) == b''
            os.write(1, b'Q')
            os._exit(0)
        os.close(0)
        os.close(1)
        remain_alive()
    os.close(watch)
    os.close(notify)
    assert os.read(ready, 1) == b'D'
    os.close(ready)

lease = hold('worker')
os.write(1, b'R')
while True:
    request = os.read(0, 1)
    if request == b'P':
        os.write(1, b'P')
    elif request == b'S':
        os.write(1, b'A')
        if role == 'stubborn':
            remain_alive()
        sys.exit(0)
    else:
        sys.exit(1)
"#;

const CONFIRM: Duration = Duration::from_secs(3);

pub(super) fn worker_command(python: &Path, root: &Path, role: &str) -> Command {
    let mut command = restricted(python, root).expect(NO_LAUNCHER);
    command
        .env_clear()
        .current_dir("/")
        .args(["-I", "-S", "-B", "-c", WORKER])
        .arg(root)
        .arg(role)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

struct Job {
    child: Child,
    leases: Vec<File>,
    fixture: Fixture,
}

impl Job {
    fn launch(python: &Path, role: &str) -> Self {
        let fixture = Fixture::new();
        let child = worker_command(python, &fixture.0, role).spawn().unwrap();
        let mut job = Self {
            child,
            leases: vec![],
            fixture,
        };
        let pipe = job.child.stdout.as_mut().unwrap();
        fcntl_setfl(&*pipe, fcntl_getfl(&*pipe).unwrap() | OFlags::NONBLOCK).unwrap();
        check_message_within(pipe, b"R", Duration::from_secs(8));
        let output = job.fixture.0.join("output");
        job.leases.push(File::open(output.join("worker")).unwrap());
        if role == "stubborn" {
            job.leases
                .push(File::open(output.join("descendant")).unwrap());
        }
        job.check_active();
        job
    }

    fn request(&mut self, message: u8, reply: u8) {
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&[message])
            .unwrap();
        check_message(self.child.stdout.as_mut().unwrap(), &[reply]);
    }

    fn check_active(&mut self) {
        assert!(self.child.try_wait().unwrap().is_none());
        for lease in &self.leases {
            assert!(matches!(lease.try_lock(), Err(TryLockError::WouldBlock)));
        }
    }

    fn check_released(&self) {
        let start = Instant::now();
        for lease in &self.leases {
            loop {
                match lease.try_lock() {
                    Ok(()) => break,
                    Err(TryLockError::WouldBlock) if start.elapsed() < CONFIRM => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    _ => panic!("worker lock was not released"),
                }
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // The workers also have independent deadlines in case this harness
        // disappears. This cleanup only ever acts on a test-owned handle.
        let _ = finish_child(&mut self.child, Duration::ZERO, CONFIRM);
    }
}

#[test]
#[ignore = "explicit shutdown trial with two fixed, restricted workers"]
fn independent_shutdown() {
    let python = interpreter().expect(NO_PYTHON);
    // Keep the controller directory separate from both workers' grants.
    let controller = Fixture::new();
    let path = controller.0.join("session");
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let directory = File::open(path).unwrap();
    let mut other = Job::launch(&python, "cooperative");
    let reservation = Reservation::acquire(&directory).unwrap();
    let start = Instant::now();
    let mut target = Job::launch(&python, "stubborn");
    target.request(b'S', b'A');
    target.check_active();
    // On macOS the trial keeps a separate way to stop the cooperative
    // descendant, even after losing the direct worker. No PID lookup.
    #[cfg(target_os = "macos")]
    let recovery = target.child.stdin.take().unwrap();
    let grace = Duration::from_millis(100);
    let stopping = Instant::now();
    let exit = finish_child(&mut target.child, grace, CONFIRM).unwrap();
    assert!(exit.force_requested && stopping.elapsed() >= grace);
    assert_eq!(
        exit.status.signal(),
        Some(rustix::process::Signal::KILL.as_raw())
    );
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::Busy
    );
    #[cfg(target_os = "macos")]
    {
        let response = target.child.stdout.as_mut().unwrap();
        check_message(&mut *response, b"L");
        assert!(matches!(
            target.leases[1].try_lock(),
            Err(TryLockError::WouldBlock)
        ));
        drop(recovery);
        check_message(response, b"Q");
    }
    target.check_released();
    // The 20 second worker deadline must never count as successful cleanup.
    assert!(start.elapsed() < Duration::from_secs(15));
    reservation.release_after_cleanup().unwrap();
    Reservation::acquire(&directory)
        .unwrap()
        .release_after_cleanup()
        .unwrap();

    other.check_active();
    other.request(b'P', b'P');
    other.request(b'S', b'A');
    let exit = finish_child(&mut other.child, CONFIRM, CONFIRM).unwrap();
    assert!(!exit.force_requested && exit.status.success());
    other.check_released();
    #[cfg(target_os = "macos")]
    eprintln!(
        "Python recovery   observed   descendant outlived launcher and required a separate cooperative stop"
    );
    #[cfg(target_os = "linux")]
    eprintln!("Python recovery   observed   both worker locks released without a separate stop");
    eprintln!(
        "Python shutdown   exercised   forced one launcher, blocked reuse until {} locks released, neighbour replied and exited normally",
        target.leases.len()
    );
}

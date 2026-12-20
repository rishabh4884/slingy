//! The broker survives loss of a client. Each managed worker is its direct
//! child, even after starting a new session. This is a fixed Mac trial.
use super::{
    Fixture, NO_LAUNCHER, NO_PYTHON, check_message_within, interpreter, restricted, restricted_leaf,
};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Resource, getrlimit};
use slingy_platform::supervision::{
    DirectOutcome, DirectSession, Reservation, ReserveError, Worker, finish_child,
};
use std::fs::{DirBuilder, File, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const WORKER: &str = r#"
import errno, fcntl, os, resource, signal, sys
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGALRM})
signal.alarm(20)
python, lock, role = sys.argv[1:]
os.setsid()
assert os.getsid(0) == os.getpid()
if role == 'limit':
    assert resource.getrlimit(resource.RLIMIT_NPROC) == (0, 0)
    try:
        resource.setrlimit(resource.RLIMIT_NPROC, (1, 1))
    except (OSError, ValueError):
        assert resource.getrlimit(resource.RLIMIT_NPROC) == (0, 0)
    else:
        sys.exit(18)

# Exercise the same operations in the neighbour and restricted workers.
# Even an unexpected success must be reaped before reporting failure.
for operation in ('fork', 'spawn'):
    try:
        if operation == 'fork':
            pid = os.fork()
        else:
            pid = os.posix_spawn(python, [python, '-I', '-S', '-B', '-c',
                'import os, signal; signal.alarm(5); os._exit(17)'], {})
    except OSError as error:
        if role == 'limit':
            assert error.errno == errno.EAGAIN
        else:
            assert role == 'leaf' and error.errno in (errno.EACCES, errno.EPERM)
    else:
        if pid == 0:
            os._exit(17)
        reaped, status = os.waitpid(pid, 0)
        assert reaped == pid and os.WIFEXITED(status) and os.WEXITSTATUS(status) == 17
        assert role == 'control'

lease = open(lock, 'xb')
fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
os.write(1, b'R')
while True:
    request = os.read(0, 1)
    if request == b'S':
        break
    assert request == b'P'
    os.write(1, b'P')
os.write(1, b'A')
if role != 'control':
    while True:
        signal.pause()
"#;

const LIMIT: Duration = Duration::from_secs(3);
const KILL: i32 = rustix::process::Signal::KILL.as_raw();

struct Client(Child);

impl Client {
    fn launch() -> Self {
        let child = Command::new("/bin/cat")
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let process = Self(child);
        let pipe = process.0.stdout.as_ref().unwrap();
        fcntl_setfl(pipe, fcntl_getfl(pipe).unwrap() | OFlags::NONBLOCK).unwrap();
        process
    }

    fn request(&mut self, send: u8, receive: u8) {
        self.0.stdin.as_mut().unwrap().write_all(&[send]).unwrap();
        check_message_within(self.0.stdout.as_mut().unwrap(), &[receive], LIMIT);
    }

    fn crash_client(mut self) {
        // Keep the input open so cat cannot exit normally. Its output pipe
        // must reach EOF even while every independently launched worker lives.
        let _writer = self.0.stdin.take().unwrap();
        self.0.kill().unwrap();
        let exit = finish_child(&mut self.0, LIMIT, LIMIT).unwrap();
        assert_eq!(exit.status.signal(), Some(KILL));
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < LIMIT, "client pipe still open");
            match self.0.stdout.as_mut().unwrap().read(&mut [0]) {
                Ok(0) => break,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                _ => panic!("unexpected client response"),
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = finish_child(&mut self.0, Duration::ZERO, LIMIT);
    }
}

struct Probe {
    worker: Worker,
    reply: ChildStdout,
    lock: File,
    _fixture: Fixture,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Control,
    NoFork,
    Limit,
}

impl Probe {
    fn launch(
        session: &mut DirectSession,
        python: &Path,
        policy: Policy,
        previous: Option<&Worker>,
    ) -> Self {
        let fixture = Fixture::new();
        let lock = fixture.0.join("output/lease");
        let mut command = match policy {
            Policy::NoFork => restricted_leaf(python, &fixture.0),
            Policy::Control | Policy::Limit => restricted(python, &fixture.0),
        }
        .expect(NO_LAUNCHER);
        command.args(["-I", "-S", "-B", "-c"]);
        if policy == Policy::Limit {
            command.arg(super::limit::LIMIT_AND_EXEC).arg(python);
        }
        let role = match policy {
            Policy::Control => "control",
            Policy::Limit => "limit",
            Policy::NoFork => "leaf",
        };
        command.arg(WORKER).arg(python).arg(&lock).arg(role);
        command
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let worker = session.spawn(command).unwrap();
        let mut reply = session.take_stdout(&worker).unwrap();
        fcntl_setfl(&reply, fcntl_getfl(&reply).unwrap() | OFlags::NONBLOCK).unwrap();
        let required: &[&Worker] = match previous {
            Some(first) => &[first, &worker],
            None => &[&worker],
        };
        session
            .wait_until_ready(required, Duration::from_secs(8), || {
                let mut byte = [0];
                match reply.read(&mut byte)? {
                    0 => Err(io::ErrorKind::UnexpectedEof.into()),
                    1 if byte[0] == b'R' => Ok(true),
                    _ => Err(io::ErrorKind::InvalidData.into()),
                }
            })
            .unwrap();
        Self {
            worker,
            reply,
            lock: File::open(lock).unwrap(),
            _fixture: fixture,
        }
    }

    fn request(&mut self, session: &mut DirectSession, send: u8, receive: u8) {
        session
            .stdin(&self.worker)
            .unwrap()
            .write_all(&[send])
            .unwrap();
        check_message_within(&mut self.reply, &[receive], LIMIT);
    }

    fn active(&mut self, session: &mut DirectSession) {
        self.request(session, b'P', b'P');
        assert!(matches!(
            self.lock.try_lock(),
            Err(TryLockError::WouldBlock)
        ));
    }
}

#[test]
#[ignore = "explicit client-loss trial with three fixed sandboxed Python workers"]
fn client_loss() {
    exercise(Policy::NoFork);
    eprintln!(
        "Mac managed   exercised   client lost, fork and spawn denied, two detached workers reaped, locks released, neighbour responsive"
    );
}

#[test]
#[ignore = "child-only process limit and exec in disposable non-root workers on macOS"]
fn limit_across_exec() {
    let before = getrlimit(Resource::Nproc);
    exercise(Policy::Limit);
    assert_eq!(getrlimit(Resource::Nproc), before);
    eprintln!(
        "Mac worker limit   exercised   fork and spawn refused across exec with sandbox fork permission, neighbour could still launch both"
    );
}

fn exercise(policy: Policy) {
    let python = interpreter().expect(NO_PYTHON);
    let controller = Fixture::new();
    let path = controller.0.join("session");
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let directory = File::open(path).unwrap();
    let mut client = Client::launch();
    let start = Instant::now();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    let mut first = Probe::launch(&mut session, &python, policy, None);
    let mut second = Probe::launch(&mut session, &python, policy, Some(&first.worker));
    // Both restrictions are live while the neighbour exercises exactly
    // the same fork and spawn operations.
    let neighbour = Fixture::new();
    let mut independent = DirectSession::new(
        Reservation::acquire(&File::open(&neighbour.0).unwrap()).unwrap(),
        LIMIT,
    );
    let mut other = Probe::launch(&mut independent, &python, Policy::Control, None);
    other.active(&mut independent);
    assert!(session.request_force(&other.worker).is_err());
    client.request(b'P', b'P');
    client.crash_client();
    for worker in [&mut first, &mut second] {
        worker.active(&mut session);
        worker.request(&mut session, b'S', b'A');
    }
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::Busy
    );
    let exits = session.cancel(Duration::from_millis(100));
    assert_eq!(session.outcome(), DirectOutcome::Cancelled);
    assert_eq!(exits.len(), 2);
    for exit in exits {
        let exit = exit.unwrap();
        assert!(exit.force_requested && exit.status.signal() == Some(KILL));
    }
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::Busy
    );
    first.lock.try_lock().unwrap();
    second.lock.try_lock().unwrap();
    assert!(start.elapsed() < Duration::from_secs(15));
    release(session);
    Reservation::acquire(&directory)
        .unwrap()
        .release_after_cleanup()
        .unwrap();
    other.active(&mut independent);
    other.request(&mut independent, b'S', b'A');
    let exit = independent.shutdown(LIMIT).pop().unwrap().unwrap();
    assert_eq!(independent.outcome(), DirectOutcome::ExitedCleanly);
    assert!(!exit.force_requested && exit.status.success());
    other.lock.try_lock().unwrap();
    release(independent);
}

fn release(session: DirectSession) {
    session
        .into_reservation()
        .unwrap_or_else(|_| panic!("unconfirmed shutdown"))
        .release_after_cleanup()
        .unwrap();
}

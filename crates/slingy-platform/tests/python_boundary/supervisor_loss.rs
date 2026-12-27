//! A reservation identifies a session. This fixed family holds two distinct
//! locks until exit. Their release says nothing about arbitrary descendants.
use super::Fixture;
use slingy_platform::supervision::{RecoveryWatch, Reservation, ReserveError};
use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(3);
const ROLES: [&str; 2] = ["worker", "descendant"];

fn pin(output: &Path, role: &str) -> File {
    let file = File::open(output.join(role)).unwrap();
    assert!(matches!(file.try_lock(), Err(TryLockError::WouldBlock)));
    file
}

fn pending(directory: &File) {
    assert_eq!(
        Reservation::acquire(directory).unwrap_err(),
        ReserveError::RecoveryRequired
    );
    assert_eq!(
        RecoveryWatch::attach(directory).unwrap_err(),
        ReserveError::RecoveryRequired
    );
}

// Consume the provisional watch. Only a fresh confirmation from this owner
// permits launch and returns a watch the observer may keep for cleanup.
fn permit_launch(
    channel: &mut UnixStream,
    watch: RecoveryWatch,
) -> io::Result<(RecoveryWatch, Instant)> {
    channel.write_all(b"A")?;
    let mut reply = [0];
    channel.read_exact(&mut reply)?;
    if &reply != b"C" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let start = Instant::now();
    channel.write_all(b"L")?;
    Ok((watch, start))
}

#[test]
fn interrupted_registration_withholds_launch_and_leaves_recovery_pending() {
    let fixture = Fixture::new();
    let directory = File::open(&fixture.0).unwrap();
    let owner = Reservation::acquire(&directory).unwrap();
    let (mut controller, mut observer) = UnixStream::pair().unwrap();
    for end in [&controller, &observer] {
        end.set_read_timeout(Some(LIMIT)).unwrap();
        end.set_write_timeout(Some(LIMIT)).unwrap();
    }
    let watch = RecoveryWatch::attach(&directory).unwrap();
    thread::scope(|scope| {
        let registration = scope.spawn(move || permit_launch(&mut observer, watch));
        let mut request = [0];
        controller.read_exact(&mut request).unwrap();
        assert_eq!(&request, b"A");
        // Lose the owner before it can confirm. Keep the read half open to
        // detect even a queued launch permit without starting any workers.
        drop(owner);
        controller.shutdown(Shutdown::Write).unwrap();
        assert_eq!(
            registration.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(controller.read(&mut request).unwrap(), 0);
    });
    pending(&directory);
}

fn released(locks: &[File; 2], deadline: Instant) -> bool {
    for file in locks {
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(TryLockError::WouldBlock) => return false,
                Err(TryLockError::Error(_)) => panic!("could not check worker lock"),
            }
        }
    }
    Instant::now() < deadline
}

fn recover(directory: &File, watch: &RecoveryWatch, locks: [File; 2], deadline: Instant) -> bool {
    let recovery = watch.claim().unwrap();
    assert_eq!(
        Reservation::acquire(directory).unwrap_err(),
        ReserveError::Busy
    );
    if !released(&locks, deadline) {
        // Drop the cleanup claim without certifying an uncertain scope.
        return false;
    }
    recovery.recheck().unwrap();
    recovery.release_after_cleanup().unwrap();
    true
}

#[test]
fn either_outstanding_lock_keeps_recovery_pending() {
    // Exercise the observer's decision on both hosts without launching Python.
    for outstanding in ROLES {
        let controller = Fixture::new();
        let directory = File::open(&controller.0).unwrap();
        let owner = Reservation::acquire(&directory).unwrap();
        let watch = RecoveryWatch::attach(&directory).unwrap();
        let fixture = Fixture::new();
        let output = fixture.0.join("output");
        let holders = ROLES.map(|role| {
            let file = File::create_new(output.join(role)).unwrap();
            file.try_lock().unwrap();
            file
        });
        let first = ROLES.map(|role| pin(&output, role));
        let retry = ROLES.map(|role| pin(&output, role));
        drop(owner);
        for (role, file) in ROLES.into_iter().zip(&holders) {
            if role != outstanding {
                file.unlock().unwrap();
            }
        }
        assert!(!recover(
            &directory,
            &watch,
            first,
            Instant::now() + Duration::from_millis(30)
        ));
        pending(&directory);
        drop(holders);
        assert!(recover(&directory, &watch, retry, Instant::now() + LIMIT));
        Reservation::acquire(&directory)
            .unwrap()
            .release_after_cleanup()
            .unwrap();
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::{NO_PYTHON, check_message_within, interpreter, shutdown::worker_command};
    use super::*;
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    use slingy_platform::supervision::{DirectOutcome, DirectSession, Worker, finish_child};
    use std::fs::{self, DirBuilder};
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, ChildStdout, Command, Stdio};

    const HELPER: &str = "SLINGY_TEST_LINUX_SUPERVISOR";
    const STARTUP: Duration = Duration::from_secs(8);
    // Shorter than either fixed worker's 20 second safety alarm.
    const BEFORE_ALARM: Duration = Duration::from_secs(15);

    fn expect(channel: &mut UnixStream, expected: u8) {
        let mut byte = [0];
        channel
            .read_exact(&mut byte)
            .expect("supervisor handshake failed");
        assert!(byte == [expected], "unexpected supervisor message");
    }

    struct Job {
        session: DirectSession,
        worker: Worker,
        reply: ChildStdout,
    }

    impl Job {
        fn launch(owner: Reservation, root: &Path, role: &str) -> Self {
            let mut session = DirectSession::new(owner, LIMIT);
            let command = worker_command(&interpreter().expect(NO_PYTHON), root, role);
            let worker = session.spawn(command).unwrap();
            let mut reply = session.take_stdout(&worker).unwrap();
            fcntl_setfl(&reply, fcntl_getfl(&reply).unwrap() | OFlags::NONBLOCK).unwrap();
            session
                .wait_until_ready(&[&worker], STARTUP, || {
                    let mut byte = [0];
                    match reply.read(&mut byte)? {
                        0 => Err(io::ErrorKind::UnexpectedEof.into()),
                        1 if byte == *b"R" => Ok(true),
                        _ => Err(io::ErrorKind::InvalidData.into()),
                    }
                })
                .unwrap();
            Self {
                session,
                worker,
                reply,
            }
        }

        fn request(&mut self, send: u8, expect: u8) {
            self.session
                .stdin(&self.worker)
                .unwrap()
                .write_all(&[send])
                .unwrap();
            check_message_within(&mut self.reply, &[expect], LIMIT);
        }
    }

    // Run only as a fresh copy of this test. The observer owns the outer
    // fixture and can remove it even when this process bypasses all drops.
    fn supervise() {
        let mut channel = UnixStream::from(io::stdin().as_fd().try_clone_to_owned().unwrap());
        channel.set_read_timeout(Some(STARTUP)).unwrap();
        channel.set_write_timeout(Some(LIMIT)).unwrap();
        let fixture = Fixture::create(std::env::temp_dir().join("target"));
        let path = fixture.0.join("session");
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        let owner = Reservation::acquire(&File::open(path).unwrap()).unwrap();
        channel.write_all(b"R").unwrap();
        expect(&mut channel, b'A');
        channel.write_all(b"C").unwrap();
        expect(&mut channel, b'L');
        let mut target = Job::launch(owner, &fixture.0, "stubborn");
        // After this acknowledgement neither Python process relies on an
        // open stdin to stay alive. Losing a pipe cannot pass the trial.
        target.request(b'S', b'A');
        assert!(target.session.try_wait(&target.worker).unwrap().is_none());
        // A timeout here drops the session and stops the launcher. Keep
        // that fallback strictly outside the observer's success window.
        channel
            .set_read_timeout(Some(BEFORE_ALARM + LIMIT))
            .unwrap();
        channel.write_all(b"P").unwrap();
        assert_eq!(channel.read(&mut [0]).unwrap(), 0);
    }

    struct Supervisor {
        child: Child,
        channel: UnixStream,
    }

    impl Drop for Supervisor {
        fn drop(&mut self) {
            // On early failure give the supervisor a chance to close its
            // own session before forcing the test helper to stop.
            let _ = self.channel.shutdown(Shutdown::Both);
            let _ = finish_child(&mut self.child, LIMIT, LIMIT);
        }
    }

    #[derive(PartialEq, Eq)]
    enum Case {
        LostWatch,
        Confirmed,
        ReplacedMarker,
    }

    fn interrupt(case: Case) {
        let fixture = Fixture::new();
        let (channel, peer) = UnixStream::pair().unwrap();
        channel.set_read_timeout(Some(STARTUP + LIMIT)).unwrap();
        channel.set_write_timeout(Some(LIMIT)).unwrap();
        let mut supervisor = Supervisor {
            channel,
            child: Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "supervisor_loss::linux::restricted_family",
                ])
                .current_dir("/")
                .env_clear()
                .env(HELPER, "1")
                .env("TMPDIR", &fixture.0)
                .stdin(OwnedFd::from(peer))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        };

        let channel = &mut supervisor.channel;
        expect(channel, b'R');
        let root = fixture.0.join("target");
        let directory = File::open(root.join("session")).unwrap();
        assert_eq!(
            Reservation::acquire(&directory).unwrap_err(),
            ReserveError::Busy
        );
        let watch = RecoveryWatch::attach(&directory).unwrap();
        let (watch, start) = permit_launch(channel, watch).unwrap();
        let cutoff = start + BEFORE_ALARM;
        expect(channel, b'P');
        let output = root.join("output");
        let locks = ROLES.map(|role| pin(&output, role));
        assert_eq!(watch.claim().unwrap_err(), ReserveError::Busy);
        let watch = (case != Case::LostWatch).then_some(watch);

        // Keep the channel open. Kill only the test-owned supervisor and
        // require a real signal exit, bypassing DirectSession::drop.
        let exit = finish_child(&mut supervisor.child, Duration::ZERO, LIMIT).unwrap();
        assert!(exit.force_requested);
        assert_eq!(
            exit.status.signal(),
            Some(rustix::process::Signal::KILL.as_raw())
        );
        pending(&directory);
        let deadline = cutoff.min(Instant::now() + LIMIT);
        match watch {
            None => {
                // Even seeing both locks released cannot replace a lost watch.
                assert!(released(&locks, deadline));
                pending(&directory);
            }
            Some(watch) if case == Case::ReplacedMarker => {
                let recovery = watch.claim().unwrap();
                recovery.recheck().unwrap();
                // Swap in an equally empty, private file after the initial
                // check. Cleanup evidence still belongs to the original.
                let marker = root.join("session/.active");
                let saved = root.join("session/saved");
                let original = marker.metadata().unwrap().ino();
                fs::rename(&marker, &saved).unwrap();
                let replacement = File::options()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&marker)
                    .unwrap();
                let new = replacement.metadata().unwrap().ino();
                assert_ne!(original, new);
                assert!(released(&locks, deadline));
                assert_eq!(recovery.recheck(), Err(ReserveError::RecoveryRequired));
                assert_eq!(
                    recovery.release_after_cleanup(),
                    Err(ReserveError::RecoveryRequired)
                );
                assert_eq!(watch.claim().unwrap_err(), ReserveError::RecoveryRequired);
                pending(&directory);
                assert_eq!(saved.metadata().unwrap().ino(), original);
                assert_eq!(marker.metadata().unwrap().ino(), new);
            }
            Some(watch) => {
                assert!(recover(&directory, &watch, locks, deadline));
                Reservation::acquire(&directory)
                    .unwrap()
                    .release_after_cleanup()
                    .unwrap();
            }
        }
    }

    fn exercise(case: Case) {
        // Each interruption gets a fresh neighbour and safety alarm.
        let controller = Fixture::new();
        let directory = File::open(&controller.0).unwrap();
        let neighbour = Fixture::new();
        let mut other = Job::launch(
            Reservation::acquire(&directory).unwrap(),
            &neighbour.0,
            "cooperative",
        );
        let lock = pin(&neighbour.0.join("output"), "worker");
        other.request(b'P', b'P');
        interrupt(case);
        assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
        other.request(b'P', b'P');
        other.request(b'S', b'A');
        let exit = other.session.shutdown(LIMIT).pop().unwrap().unwrap();
        assert!(exit.status.success() && !exit.force_requested);
        assert_eq!(other.session.outcome(), DirectOutcome::ExitedCleanly);
        lock.try_lock().unwrap();
        other
            .session
            .into_reservation()
            .unwrap_or_else(|_| panic!("unconfirmed shutdown"))
            .release_after_cleanup()
            .unwrap();
    }

    #[test]
    #[ignore = "explicit Linux supervisor loss with fixed Bubblewrap Python jobs"]
    fn restricted_family() {
        if std::env::var(HELPER).as_deref() == Ok("1") {
            return supervise();
        }
        exercise(Case::LostWatch);
        exercise(Case::Confirmed);
        eprintln!(
            "Linux supervisor loss   exercised   both locks released, lost watch blocked reuse, confirmed recovery reopened, neighbour responsive"
        );
    }

    #[test]
    #[ignore = "explicit Linux marker replacement during restricted worker recovery"]
    fn replacement_during_cleanup_blocks_reuse_even_after_both_locks_release() {
        interrupt(Case::ReplacedMarker);
    }
}

//! A fixed family tree on macOS. The C test owns every process it addresses.
//! It never accepts a PID, executable name or message from a workload.
use super::{Fixture, check_message_within};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Resource, getrlimit};
use slingy_platform::supervision::{RecoveryWatch, Reservation, ReserveError, finish_child};
use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(3);

fn compile(root: &Path) -> PathBuf {
    fs::write(root.join("detached.c"), include_str!("detached.c")).unwrap();
    let mut child = Command::new("/usr/bin/clang")
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", root)
        .args([
            "-Wall",
            "-Wextra",
            "-Werror",
            "detached.c",
            "-lbsm",
            "-o",
            "detached",
        ])
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let exit = finish_child(&mut child, Duration::from_secs(20), LIMIT).unwrap();
    assert!(!exit.force_requested && exit.status.success());
    root.join("detached")
}

#[test]
fn build_detached_helper() {
    assert!(compile(&Fixture::new().0).is_file());
}

const OWNER: &str = "SLINGY_TRIAL_CONTROLLER";

struct Helper(Child);

impl Drop for Helper {
    fn drop(&mut self) {
        // Closing the controller channel requests cleanup. Every fixed
        // worker has an independent deadline if the guardian itself dies.
        let _ = finish_child(&mut self.0, LIMIT, LIMIT);
    }
}

impl Helper {
    fn interrupt(&mut self) {
        // Keep stdin open. EOF would exercise ordinary cleanup instead.
        self.0.kill().unwrap();
        let exit = finish_child(&mut self.0, LIMIT, LIMIT).unwrap();
        assert_eq!(
            exit.status.signal(),
            Some(rustix::process::Signal::KILL.as_raw())
        );
    }
}

fn ready(stream: &mut (impl Read + std::os::fd::AsFd), byte: u8) {
    let flags = fcntl_getfl(&*stream).unwrap();
    fcntl_setfl(&*stream, flags | OFlags::NONBLOCK).unwrap();
    check_message_within(&mut *stream, &[byte], LIMIT);
    fcntl_setfl(&*stream, flags).unwrap();
}

fn controller(root: &Path) -> (Helper, File, Stdio, RecoveryWatch) {
    let mut owner = Helper(
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "detached::registered_descendant"])
            .env_clear()
            .env(OWNER, "1")
            .env("TMPDIR", root)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut channel = owner.0.stderr.take().unwrap();
    ready(&mut channel, b'R');
    let dir = File::open(root.join(format!("owner-{}", owner.0.id()))).unwrap();
    assert_eq!(Reservation::acquire(&dir).unwrap_err(), ReserveError::Busy);
    // Require a fresh answer on this same controller's private pipe before
    // starting the family. A delayed ready byte could identify an old owner.
    let watch = RecoveryWatch::attach(&dir).unwrap();
    owner.0.stdin.as_mut().unwrap().write_all(b"A").unwrap();
    ready(&mut channel, b'C');
    (owner, dir, channel.into(), watch)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Normal,
    ControllerLost,
    ReaderGone,
    BothLost,
    ObservedLoss,
    ObservedFork,
    Takeover,
    ChangedMarker,
    LateFork,
    Limited,
}

impl Stop {
    fn configure(self, command: &mut Command) -> Option<io::PipeWriter> {
        let argument = match self {
            Self::ObservedFork => "--fork-control",
            Self::LateFork => "--late-fork",
            Self::Limited => "--limited",
            Self::Takeover | Self::ChangedMarker => "--takeover",
            Self::ObservedLoss => {
                command.arg("--observe");
                return None;
            }
            Self::Normal | Self::ControllerLost | Self::ReaderGone | Self::BothLost => return None,
        };
        // In the active cases use the otherwise unused descriptor 2 as a
        // private permit pipe. The controller's channel stays on descriptor 0.
        let (read, write) = io::pipe().unwrap();
        command.arg(argument).stderr(read);
        Some(write)
    }

    fn expected_receipt(self, code: Option<i32>) -> bool {
        match self {
            Self::Normal => code == Some(0),
            Self::ControllerLost => code == Some(40), // command pipe EOF
            Self::ReaderGone => code == Some(41),     // status pipe EPIPE
            Self::BothLost => code.is_none(),
            Self::ObservedLoss => code == Some(44), // passive observer
            Self::ObservedFork => code == Some(45), // fork before permission
            Self::Takeover | Self::Limited => code == Some(46), // confirmed force
            Self::ChangedMarker => code == Some(47), // permission withheld
            Self::LateFork => matches!(code, Some(48 | 49)), // with or without a fork event
        }
    }
}

fn exercise(program: &Path, stop: Stop, while_registered: impl FnOnce()) {
    let fixture = Fixture::new();
    let root = &fixture.0;
    let mut remote = None;
    let mut local = None;
    let (dir, input, watch) = if stop == Stop::Normal {
        let dir = File::open(root).unwrap();
        local = Some(Reservation::acquire(&dir).unwrap());
        (dir, Stdio::piped(), None)
    } else {
        let (owner, dir, input, watch) = controller(root);
        remote = Some(owner);
        (dir, input, Some(watch))
    };
    // Use the return direction only to release the disposable child after
    // checking its inherited lock. The worker never gets this socket.
    let (reader, output) = UnixStream::pair().unwrap();
    let mut status = (stop != Stop::ReaderGone).then_some(reader);
    let start = Instant::now();
    let mut command = Command::new(program);
    command.stderr(Stdio::null());
    let permit = stop.configure(&mut command);
    let mut helper = Helper(
        command
            .env_clear()
            .current_dir(root)
            .stdin(input)
            .stdout(OwnedFd::from(output))
            .spawn()
            .unwrap(),
    );
    drop(command);
    let pinned = if let Some(stream) = &mut status {
        ready(stream, b'L');
        let lock = File::open(root.join("worker")).unwrap();
        assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
        assert_eq!(Reservation::acquire(&dir).unwrap_err(), ReserveError::Busy);
        Some(lock)
    } else {
        None
    };

    while_registered();
    if stop == Stop::Normal {
        assert!(helper.0.try_wait().unwrap().is_none());
        assert!(matches!(
            pinned.as_ref().unwrap().try_lock(),
            Err(TryLockError::WouldBlock)
        ));
        assert_eq!(Reservation::acquire(&dir).unwrap_err(), ReserveError::Busy);
    }
    let interrupted = Instant::now();
    if stop == Stop::BothLost {
        helper.interrupt();
    }
    if let Some(owner) = &mut remote {
        owner.interrupt();
        assert_eq!(
            Reservation::acquire(&dir).unwrap_err(),
            ReserveError::RecoveryRequired
        );
        assert!(RecoveryWatch::attach(&dir).is_err());
    } else {
        helper.0.stdin.as_mut().unwrap().write_all(b"K").unwrap();
    }

    let recovery = watch.as_ref().map(|watch| watch.claim().unwrap());
    assert_eq!(Reservation::acquire(&dir).unwrap_err(), ReserveError::Busy);
    let receipt = if stop == Stop::ObservedLoss || permit.is_some() {
        // The observer has reaped the guardian. Even in the fork control
        // the test leaf is parked until after the permit decision.
        let status = status.as_mut().unwrap();
        ready(status, b'G');
        let lock = pinned.as_ref().unwrap();
        assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
        assert_eq!(Reservation::acquire(&dir).unwrap_err(), ReserveError::Busy);
        if let Some(mut permit) = permit {
            if stop == Stop::ChangedMarker {
                let owner = remote.as_ref().unwrap().0.id();
                fs::write(root.join(format!("owner-{owner}/.active")), b"changed").unwrap();
            }
            let checked = recovery.as_ref().unwrap().recheck();
            if stop == Stop::ChangedMarker {
                assert_eq!(checked, Err(ReserveError::RecoveryRequired));
            } else {
                checked.unwrap();
                permit.write_all(b"K").unwrap();
            }
        }
        if stop == Stop::LateFork {
            // The enrolled parent is gone and the child has just replied.
            // The original lock and recovery claim must still block reuse.
            ready(status, b'C');
            assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
            assert_eq!(Reservation::acquire(&dir).unwrap_err(), ReserveError::Busy);
            status.write_all(b"X").unwrap();
        }
        let exit = finish_child(&mut helper.0, Duration::from_secs(11), LIMIT).unwrap();
        assert!(
            !exit.force_requested && stop.expected_receipt(exit.status.code()),
            "observer {exit:?}"
        );
        wait_for_lock(lock, LIMIT);
        match stop {
            Stop::Takeover | Stop::Limited => {
                assert!(start.elapsed() < Duration::from_secs(6));
                eprintln!(
                    "Mac takeover   {}   controller interruption to confirmed exit and lock   {:.2?}",
                    if stop == Stop::Limited {
                        "limited"
                    } else {
                        "parked"
                    },
                    interrupted.elapsed()
                );
            }
            Stop::LateFork => eprintln!(
                "Mac late fork   observed   child answered after worker exit, original lock still held, fork notification {}",
                if exit.status.code() == Some(48) {
                    "present"
                } else {
                    "absent"
                }
            ),
            Stop::ChangedMarker => assert!(start.elapsed() >= Duration::from_secs(7)),
            _ => {}
        }
        exit.status.code()
    } else if stop == Stop::BothLost {
        let lock = pinned.as_ref().unwrap();
        assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
        // The worker's own alarm is the only thing left. Wait for the
        // fixture to become idle, but never classify this as cleanup.
        wait_for_lock(lock, Duration::from_secs(10));
        None
    } else {
        let exit = finish_child(&mut helper.0, Duration::from_secs(4), LIMIT).unwrap();
        assert!(
            !exit.force_requested && stop.expected_receipt(exit.status.code()),
            "guardian {exit:?}"
        );
        if let Some(lock) = &pinned {
            wait_for_lock(lock, LIMIT);
        } else {
            wait_for_lock(&File::open(root.join("worker")).unwrap(), LIMIT);
        }
        // Independently rule out the worker's seven second alarm.
        assert!(start.elapsed() < Duration::from_secs(6));
        exit.status.code()
    };
    // Use only evidence from the fixed test helpers and the original lock.
    // A missing registration, any fork, or a withheld permit blocks reuse.
    let confirmed = pinned.is_some() && matches!(receipt, Some(0 | 40 | 44 | 46));
    assert_eq!(
        confirmed,
        matches!(
            stop,
            Stop::Normal
                | Stop::ControllerLost
                | Stop::ObservedLoss
                | Stop::Takeover
                | Stop::Limited
        )
    );
    if !confirmed {
        drop(recovery);
        assert_eq!(
            Reservation::acquire(&dir).unwrap_err(),
            ReserveError::RecoveryRequired
        );
        return;
    }
    if let Some(owner) = local {
        owner.release_after_cleanup().unwrap();
    } else {
        recovery.unwrap().release_after_cleanup().unwrap();
    }
    Reservation::acquire(&dir)
        .unwrap()
        .release_after_cleanup()
        .unwrap();
}

fn wait_for_lock(lock: &File, timeout: Duration) {
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return,
            Err(TryLockError::WouldBlock) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => panic!("worker lock unavailable"),
        }
    }
}

#[test]
#[ignore = "Mac process identity trial with fixed, test-owned launchers and workers"]
fn registered_descendant() {
    if std::env::var(OWNER).as_deref() == Ok("1") {
        // Only ever reserve a new, exclusively created fixture directory.
        let path = std::env::temp_dir().join(format!("owner-{}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        let _reservation = Reservation::acquire(&File::open(path).unwrap()).unwrap();
        io::stderr().write_all(b"R").unwrap();
        let mut ack = [0];
        io::stdin().read_exact(&mut ack).unwrap();
        assert_eq!(&ack, b"A");
        io::stderr().write_all(b"C").unwrap();
        assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
        return;
    }
    let fixture = Fixture::new();
    let program = compile(&fixture.0);
    let limits = getrlimit(Resource::Nproc);
    // Keep an identical second family alive across the full takeover. Its
    // lock must stay held until its own controller requests shutdown.
    exercise(&program, Stop::Normal, || {
        exercise(&program, Stop::Takeover, || {});
    });
    for stop in [
        Stop::ControllerLost,
        Stop::ReaderGone,
        Stop::ObservedFork,
        Stop::LateFork,
        Stop::Limited,
        Stop::ChangedMarker,
        Stop::BothLost,
        Stop::ObservedLoss,
    ] {
        exercise(&program, stop, || {});
    }
    assert_eq!(getrlimit(Resource::Nproc), limits);
    eprintln!(
        "Mac detached   exercised   registered worker survived launcher and ignored stop. Confirmed exit and released lock after force"
    );
    eprintln!(
        "Mac recovery   exercised   guardian handled controller loss on both channels. Unobserved exit left reuse blocked after worker expiry"
    );
    eprintln!(
        "Mac reclaim   exercised   prelaunch observer reopened after confirmed cleanup, incomplete registration stayed blocked"
    );
    eprintln!(
        "Mac witness   exercised   worker outlived both supervisors, observed exit and original lock allowed reuse, a fork before exit blocked it"
    );
    eprintln!(
        "Mac takeover   exercised   registered worker stopped, neighbour stayed live, changed marker withheld permission, queued fork blocked force"
    );
    eprintln!(
        "Mac late fork   exercised   surviving child blocked reuse, same fork denied under a worker-only limit, fresh session opened"
    );
}

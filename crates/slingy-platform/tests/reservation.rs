//! Only disposable, exclusively created directories participate in these tests.
use slingy_platform::supervision::{Reservation, ReserveError};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{self, Command, Stdio};
use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "slingy-reservation-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn open(&self) -> File {
        File::open(&self.0).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn simultaneous_opens_admit_one_owner_until_explicit_cleanup() {
    const COUNT: usize = 8;
    let root = Fixture::new();
    let directory = root.open();
    let gate = Barrier::new(COUNT);
    let owner = thread::scope(|scope| {
        let attempts: Vec<_> = (0..COUNT)
            .map(|_| {
                scope.spawn(|| {
                    gate.wait();
                    Reservation::acquire(&directory)
                })
            })
            .collect();
        // Keep the winning reservation live until every contender has returned.
        let mut winner = None;
        for attempt in attempts {
            match attempt.join().unwrap() {
                Ok(owner) => assert!(winner.replace(owner).is_none(), "two owners admitted"),
                Err(ReserveError::Busy) => {}
                Err(error) => panic!("unexpected reservation failure: {error:?}"),
            }
        }
        winner.expect("no owner admitted")
    });
    assert!(matches!(
        Reservation::acquire(&root.open()),
        Err(ReserveError::Busy)
    ));
    owner.release_after_cleanup().unwrap();
    Reservation::acquire(&root.open())
        .unwrap()
        .release_after_cleanup()
        .unwrap();
}

#[test]
fn dropping_an_owner_does_not_certify_cleanup() {
    let root = Fixture::new();
    drop(Reservation::acquire(&root.open()).unwrap());
    assert!(matches!(
        Reservation::acquire(&root.open()),
        Err(ReserveError::RecoveryRequired)
    ));
}

#[test]
fn unrelated_program_does_not_inherit_the_live_lock() {
    let root = Fixture::new();
    let owner = Reservation::acquire(&root.open()).unwrap();
    let mut neighbour = Command::new("/bin/cat")
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // No workers were started under the reservation. The other program
    // must stay responsive while a new owner takes over this directory.
    owner.release_after_cleanup().unwrap();
    let next = Reservation::acquire(&root.open()).unwrap();
    neighbour.stdin.as_mut().unwrap().write_all(b"P").unwrap();
    let mut reply = [0];
    neighbour
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut reply)
        .unwrap();
    assert_eq!(&reply, b"P");
    next.release_after_cleanup().unwrap();
    let limit = Duration::from_secs(3);
    let exit = slingy_platform::supervision::finish_child(&mut neighbour, limit, limit).unwrap();
    assert!(exit.status.success() && !exit.force_requested);
}

#[test]
fn supervisor_exit_leaves_recovery_required() {
    const HELPER: &str = "SLINGY_TEST_RESERVATION_OWNER";
    if std::env::var(HELPER).as_deref() == Ok("1") {
        // Always create a fresh directory. Never take an existing reservation
        // path from argv or the environment.
        let root = Fixture::new();
        let directory = root.open();
        let _owner = Reservation::acquire(&directory).unwrap();
        io::stdout().write_all(b"\nreserved\n").unwrap();
        io::stdout().flush().unwrap();
        // A failed parent also closes this pipe and lets the helper finish.
        assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
        return;
    }
    let parent = Fixture::new();
    let mut owner = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "supervisor_exit_leaves_recovery_required"])
        .env_clear()
        .env(HELPER, "1")
        .env("TMPDIR", &parent.0)
        .current_dir(&parent.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = BufReader::new(owner.stdout.take().unwrap());
    assert!(output.lines().any(|line| line.unwrap() == "reserved"));
    let mut entries = fs::read_dir(&parent.0).unwrap();
    let directory = File::open(entries.next().unwrap().unwrap().path()).unwrap();
    assert!(entries.next().is_none());
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::Busy
    );
    owner.kill().unwrap();
    assert_eq!(
        owner.wait().unwrap().signal(),
        Some(rustix::process::Signal::KILL.as_raw())
    );
    assert!(matches!(
        Reservation::acquire(&directory),
        Err(ReserveError::RecoveryRequired)
    ));
}

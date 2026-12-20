//! Only disposable, exclusively created directories participate in these tests.
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use slingy_platform::supervision::{
    DirectOutcome, DirectSession, RecoveryWatch, Reservation, ReserveError, Worker,
};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{self, Command, Stdio};
use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[path = "reservation/readiness.rs"]
mod readiness;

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

const LIMIT: Duration = Duration::from_secs(3);

fn cat(input: Stdio) -> Command {
    let mut command = Command::new("/bin/cat");
    command
        .env_clear()
        .current_dir("/")
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn pipe_byte(pipe: &mut (impl Read + AsFd)) -> Option<u8> {
    fcntl_setfl(&*pipe, fcntl_getfl(&*pipe).unwrap() | OFlags::NONBLOCK).unwrap();
    let start = Instant::now();
    let mut byte = [0];
    loop {
        assert!(start.elapsed() < LIMIT, "worker pipe timed out");
        match pipe.read(&mut byte) {
            Ok(0) => return None,
            Ok(_) => return Some(byte[0]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("worker pipe read failed: {e}"),
        }
    }
}

fn external_reader(session: &mut DirectSession) -> (Worker, io::PipeWriter, process::ChildStdout) {
    let (reader, mut writer) = io::pipe().unwrap();
    let index = session.spawn(cat(reader.into())).unwrap();
    let mut output = session.take_stdout(&index).unwrap();
    writer.write_all(b"P").unwrap();
    assert_eq!(pipe_byte(&mut output), Some(b'P'));
    (index, writer, output)
}

fn release(session: DirectSession, directory: &File) {
    let owner = session
        .into_reservation()
        .unwrap_or_else(|_| panic!("shutdown incomplete"));
    assert_eq!(
        Reservation::acquire(directory).unwrap_err(),
        ReserveError::Busy
    );
    owner.release_after_cleanup().unwrap();
    Reservation::acquire(directory)
        .unwrap()
        .release_after_cleanup()
        .unwrap();
}

#[test]
fn closing_an_empty_session_never_counts_as_a_clean_run() {
    let root = Fixture::new();
    let directory = root.open();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    assert_eq!(session.outcome(), DirectOutcome::Open);
    assert!(session.shutdown(LIMIT).is_empty());
    assert_eq!(session.outcome(), DirectOutcome::NoWorkers);
    assert!(session.cancel(Duration::ZERO).is_empty());
    assert_eq!(session.outcome(), DirectOutcome::NoWorkers);
    release(session, &directory);
}

#[test]
fn cancellation_survives_clean_exits_and_repeated_collection() {
    let root = Fixture::new();
    let directory = root.open();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    session.spawn(cat(Stdio::piped())).unwrap();
    session.spawn(cat(Stdio::piped())).unwrap();
    let exits = session.cancel(LIMIT);
    assert_eq!(exits.len(), 2);
    for exit in exits {
        let exit = exit.unwrap();
        assert!(exit.status.success() && !exit.force_requested);
    }
    assert_eq!(session.outcome(), DirectOutcome::Cancelled);
    assert_eq!(session.shutdown(Duration::ZERO).len(), 2);
    assert_eq!(session.outcome(), DirectOutcome::Cancelled);
    release(session, &directory);
}

#[test]
fn one_nonzero_exit_fails_the_job_even_when_the_last_worker_succeeds() {
    let root = Fixture::new();
    let directory = root.open();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    let mut missing_input = cat(Stdio::null());
    missing_input
        .arg(root.0.join("absent"))
        .stderr(Stdio::null());
    session.spawn(missing_input).unwrap();
    session.spawn(cat(Stdio::piped())).unwrap();
    let exits = session.shutdown(LIMIT);
    assert_eq!(exits.len(), 2);
    assert!(!exits[0].as_ref().unwrap().status.success());
    assert!(exits[1].as_ref().unwrap().status.success());
    assert_eq!(session.outcome(), DirectOutcome::Failed);
    assert_eq!(session.cancel(Duration::ZERO).len(), 2);
    assert_eq!(session.outcome(), DirectOutcome::Failed);
    release(session, &directory);
}

#[test]
fn shutdown_seals_admission_before_returning_the_reservation() {
    let root = Fixture::new();
    let directory = root.open();
    let session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    let mut session = session.into_reservation().unwrap_err();
    let first = session.spawn(cat(Stdio::piped())).unwrap();
    let (second, _writer, mut forced_output) = external_reader(&mut session);
    assert_eq!((first.position(), second.position()), (0, 1));
    let mut session = session.into_reservation().unwrap_err();
    let mut output = session.take_stdout(&first).unwrap();
    let mut errors = session.take_stderr(&first).unwrap();
    assert!(session.take_stdout(&first).is_none() && session.take_stderr(&first).is_none());
    session.stdin(&first).unwrap().write_all(b"P").unwrap();
    assert_eq!(pipe_byte(&mut output), Some(b'P'));
    assert!(session.try_wait(&first).unwrap().is_none());

    // The session can close the first writer. The second stays open outside
    // the session, so the second reader must be stopped through its handle.
    let exits = session.shutdown(Duration::from_millis(500));
    assert_eq!(session.outcome(), DirectOutcome::Forced);
    assert_eq!(exits.len(), 2);
    let normal = exits[first.position()].as_ref().unwrap();
    let forced = exits[second.position()].as_ref().unwrap();
    assert!(normal.status.success() && !normal.force_requested);
    assert!(forced.force_requested);
    assert_eq!(
        forced.status.signal(),
        Some(rustix::process::Signal::KILL.as_raw())
    );
    assert_eq!(pipe_byte(&mut output), None);
    assert_eq!(pipe_byte(&mut errors), None);
    assert_eq!(pipe_byte(&mut forced_output), None);
    assert!(session.spawn(cat(Stdio::null())).is_err());
    assert_eq!(session.try_wait(&second).unwrap(), Some(forced.status));
    let repeated = session.shutdown(Duration::ZERO);
    assert_eq!(repeated.len(), 2);
    assert_eq!(repeated[first.position()].as_ref().unwrap(), normal);
    assert_eq!(repeated[second.position()].as_ref().unwrap(), forced);
    assert_eq!(session.outcome(), DirectOutcome::Forced);
    release(session, &directory);
}

#[test]
fn a_reopened_session_rejects_old_handles_even_when_positions_match() {
    let root = Fixture::new();
    let directory = root.open();
    let open = || DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    let mut session = open();
    let stale = session.spawn(cat(Stdio::piped())).unwrap();
    assert!(
        session.shutdown(LIMIT)[0]
            .as_ref()
            .unwrap()
            .status
            .success()
    );
    release(session, &directory);

    let mut next = open();
    let current = next.spawn(cat(Stdio::piped())).unwrap();
    assert_eq!(stale.position(), current.position());
    assert!(next.stdin(&stale).is_none());
    assert!(next.take_stdout(&stale).is_none());
    assert!(next.take_stderr(&stale).is_none());
    assert!(next.try_wait(&stale).is_err());
    assert!(next.request_force(&stale).is_err());
    assert_eq!(next.outcome(), DirectOutcome::Open);
    let mut output = next.take_stdout(&current).unwrap();
    next.stdin(&current).unwrap().write_all(b"P").unwrap();
    assert_eq!(pipe_byte(&mut output), Some(b'P'));
    let exit = next.shutdown(LIMIT).pop().unwrap().unwrap();
    assert!(exit.status.success() && !exit.force_requested);
    assert_eq!(next.outcome(), DirectOutcome::ExitedCleanly);
    assert_eq!(next.cancel(Duration::ZERO).pop().unwrap().unwrap(), exit);
    assert_eq!(next.outcome(), DirectOutcome::ExitedCleanly);
    release(next, &directory);
}

#[test]
fn stopping_one_worker_keeps_its_neighbour_responsive_and_records_the_request() {
    let root = Fixture::new();
    let directory = root.open();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    let (target, _writer, mut output) = external_reader(&mut session);
    let other = session.spawn(cat(Stdio::piped())).unwrap();
    let mut reply = session.take_stdout(&other).unwrap();
    session.request_force(&target).unwrap();
    assert_eq!(pipe_byte(&mut output), None);
    session.stdin(&other).unwrap().write_all(b"P").unwrap();
    assert_eq!(pipe_byte(&mut reply), Some(b'P'));
    let exits = session.shutdown(LIMIT);
    let stopped = exits[target.position()].as_ref().unwrap();
    assert!(stopped.force_requested);
    assert_eq!(
        stopped.status.signal(),
        Some(rustix::process::Signal::KILL.as_raw())
    );
    let unaffected = exits[other.position()].as_ref().unwrap();
    assert!(!unaffected.force_requested && unaffected.status.success());
    assert_eq!(session.outcome(), DirectOutcome::Forced);
    release(session, &directory);
}

#[test]
fn an_earlier_clean_exit_cannot_hide_a_missing_executable() {
    let root = Fixture::new();
    let directory = root.open();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    let first = session.spawn(cat(Stdio::null())).unwrap();
    let start = Instant::now();
    while session.try_wait(&first).unwrap().is_none() {
        assert!(start.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.outcome(), DirectOutcome::Open);
    let missing = Command::new(root.0.join("absent"));
    assert_eq!(
        session.spawn(missing).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    let exit = session.shutdown(Duration::ZERO).pop().unwrap().unwrap();
    assert!(exit.status.success() && !exit.force_requested);
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    release(session, &directory);
}

#[test]
fn failed_spawn_stops_previous_worker_before_returning() {
    let root = Fixture::new();
    let directory = root.open();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    let (first, _writer, mut output) = external_reader(&mut session);
    let mut absent = Command::new(root.0.join("absent"));
    absent
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    assert_eq!(
        session.spawn(absent).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    let status = session
        .try_wait(&first)
        .unwrap()
        .expect("first worker still running");
    assert_eq!(
        status.signal(),
        Some(rustix::process::Signal::KILL.as_raw())
    );
    assert_eq!(pipe_byte(&mut output), None);
    assert!(session.spawn(cat(Stdio::null())).is_err());
    let rollback = session.cancel(Duration::ZERO).pop().unwrap().unwrap();
    assert!(rollback.force_requested);
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    release(session, &directory);
}

#[test]
fn changed_reservation_denies_the_next_launch_and_preserves_the_unexpected_file() {
    let root = Fixture::new();
    let directory = root.open();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    let (_, _writer, mut output) = external_reader(&mut session);
    let marker = root.0.join(".active");
    fs::rename(&marker, root.0.join("old")).unwrap();
    fs::write(&marker, b"unexpected").unwrap();
    assert_eq!(
        session.spawn(cat(Stdio::null())).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(pipe_byte(&mut output), None);
    let exits = session.shutdown(Duration::ZERO);
    assert_eq!(exits.len(), 1);
    assert!(exits[0].as_ref().unwrap().force_requested);
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    let owner = session
        .into_reservation()
        .unwrap_or_else(|_| panic!("shutdown incomplete"));
    assert_eq!(
        owner.release_after_cleanup(),
        Err(ReserveError::RecoveryRequired)
    );
    assert_eq!(fs::read(&marker).unwrap(), b"unexpected");
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::RecoveryRequired
    );
}

#[test]
fn interrupted_session_stops_the_reader_but_preserves_the_recovery_marker() {
    let root = Fixture::new();
    let directory = root.open();
    let mut session = DirectSession::new(Reservation::acquire(&directory).unwrap(), LIMIT);
    let (_, _writer, mut output) = external_reader(&mut session);
    drop(session);
    // An independent writer is still open, so dropping the session's own
    // pipes alone cannot cause the reader to exit.
    assert_eq!(pipe_byte(&mut output), None);
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::RecoveryRequired
    );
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
fn a_busy_directory_alone_never_authorises_a_new_watch() {
    let root = Fixture::new();
    let directory = root.open();
    for abandoned in [false, true] {
        if abandoned {
            drop(Reservation::acquire(&directory).unwrap());
        }
        assert!(RecoveryWatch::attach(&directory).is_err());
        directory.try_lock().unwrap();
        assert!(RecoveryWatch::attach(&root.open()).is_err());
        directory.unlock().unwrap();
        assert_eq!(root.0.join(".active").try_exists().unwrap(), abandoned);
    }
}

#[test]
fn only_one_watcher_can_recover_at_a_time_and_drop_allows_retry() {
    let root = Fixture::new();
    let directory = root.open();
    let owner = Reservation::acquire(&directory).unwrap();
    let a = RecoveryWatch::attach(&directory).unwrap();
    let b = RecoveryWatch::attach(&directory).unwrap();
    assert!(matches!(a.claim(), Err(ReserveError::Busy)));
    drop(owner);

    let gate = Barrier::new(2);
    let recovery = thread::scope(|scope| {
        let other = scope.spawn(|| {
            gate.wait();
            a.claim()
        });
        gate.wait();
        let here = b.claim();
        // Keep the winner alive until the other claim has returned.
        match (here, other.join().unwrap()) {
            (Ok(winner), Err(ReserveError::Busy)) | (Err(ReserveError::Busy), Ok(winner)) => winner,
            _ => panic!("expected one exclusive recovery"),
        }
    });
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::Busy
    );
    let neighbour = Fixture::new();
    let independent = Reservation::acquire(&neighbour.open()).unwrap();
    drop(recovery);
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::RecoveryRequired
    );
    a.claim().unwrap().release_after_cleanup().unwrap();
    assert!(b.claim().is_err());
    assert_eq!(
        Reservation::acquire(&neighbour.open()).unwrap_err(),
        ReserveError::Busy
    );
    independent.release_after_cleanup().unwrap();
    Reservation::acquire(&directory)
        .unwrap()
        .release_after_cleanup()
        .unwrap();
}

#[test]
fn an_old_watch_cannot_clear_a_new_owners_identical_marker() {
    let root = Fixture::new();
    let directory = root.open();
    let first = Reservation::acquire(&directory).unwrap();
    let stale = RecoveryWatch::attach(&directory).unwrap();
    first.release_after_cleanup().unwrap();
    let second = Reservation::acquire(&directory).unwrap();
    let current = RecoveryWatch::attach(&directory).unwrap();
    drop(second);
    assert!(stale.claim().is_err());
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::RecoveryRequired
    );
    current.claim().unwrap().release_after_cleanup().unwrap();
}

#[test]
fn a_marker_changed_during_recovery_survives_release_and_retry() {
    for change in ["contents", "permissions", "replacement"] {
        let root = Fixture::new();
        let directory = root.open();
        let owner = Reservation::acquire(&directory).unwrap();
        let watch = RecoveryWatch::attach(&directory).unwrap();
        drop(owner);
        let recovery = watch.claim().unwrap();
        recovery.recheck().unwrap();
        let marker = root.0.join(".active");
        match change {
            "contents" => fs::write(&marker, b"keep").unwrap(),
            "permissions" => {
                fs::set_permissions(&marker, fs::Permissions::from_mode(0o400)).unwrap()
            }
            _ => {
                fs::rename(&marker, root.0.join("saved")).unwrap();
                File::options()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&marker)
                    .unwrap();
            }
        }
        assert_eq!(recovery.recheck(), Err(ReserveError::RecoveryRequired));
        assert_eq!(
            recovery.release_after_cleanup(),
            Err(ReserveError::RecoveryRequired)
        );
        assert!(watch.claim().is_err());
        let expected: &[u8] = if change == "contents" { b"keep" } else { b"" };
        assert_eq!(fs::read(marker).unwrap(), expected);
    }
}

#[test]
fn a_new_exclusive_marker_lock_blocks_cleanup_until_it_is_released() {
    let root = Fixture::new();
    let directory = root.open();
    let owner = Reservation::acquire(&directory).unwrap();
    let watch = RecoveryWatch::attach(&directory).unwrap();
    drop(owner);
    let recovery = watch.claim().unwrap();
    recovery.recheck().unwrap();
    let marker = File::open(root.0.join(".active")).unwrap();
    marker.try_lock().unwrap();
    assert_eq!(recovery.recheck(), Err(ReserveError::Busy));
    assert_eq!(recovery.release_after_cleanup(), Err(ReserveError::Busy));
    assert!(matches!(watch.claim(), Err(ReserveError::Busy)));
    marker.unlock().unwrap();
    let retry = watch.claim().unwrap();
    retry.recheck().unwrap();
    retry.release_after_cleanup().unwrap();
    assert!(!root.0.join(".active").try_exists().unwrap());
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
    let session_path = entries.next().unwrap().unwrap().path();
    let directory = File::open(&session_path).unwrap();
    assert!(entries.next().is_none());
    let watch = RecoveryWatch::attach(&directory).unwrap();
    assert!(matches!(watch.claim(), Err(ReserveError::Busy)));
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
    assert!(RecoveryWatch::attach(&directory).is_err());
    // This disposable owner held the reservation without launching workers.
    watch.claim().unwrap().release_after_cleanup().unwrap();
    assert!(fs::read_dir(session_path).unwrap().next().is_none());
}

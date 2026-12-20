use super::*;
use slingy_platform::supervision::OutputError;
use std::io::ErrorKind;

fn open(root: &Fixture) -> (File, DirectSession) {
    let directory = root.open();
    let owner = Reservation::acquire(&directory).unwrap();
    (directory, DirectSession::new(owner, LIMIT))
}

#[test]
fn a_clean_exit_before_readiness_still_disqualifies_the_output() {
    let root = Fixture::new();
    let (directory, mut session) = open(&root);
    session.prepare_output(&directory, "out/file", 32).unwrap();
    let worker = session.spawn(cat(Stdio::null())).unwrap();
    fs::write(root.0.join("out/file"), b"complete").unwrap();
    let start = Instant::now();
    while session.try_wait(&worker).unwrap().is_none() {
        assert!(start.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(5));
    }
    let error = session
        .wait_until_ready(&[&worker], LIMIT, || Ok(true))
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::BrokenPipe);
    let exit = session.shutdown(Duration::ZERO).pop().unwrap().unwrap();
    assert!(exit.status.success() && !exit.force_requested);
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    assert_eq!(session.inspect_output(|_| ()), Err(OutputError::Session));
    release(session, &directory);
}

#[test]
fn transient_probe_results_keep_the_job_open_until_ready() {
    let root = Fixture::new();
    let (directory, mut session) = open(&root);
    let first = session.spawn(cat(Stdio::piped())).unwrap();
    let second = session.spawn(cat(Stdio::piped())).unwrap();
    let mut replies = [
        Ok(false),
        Err(ErrorKind::WouldBlock.into()),
        Err(ErrorKind::Interrupted.into()),
        Ok(true),
    ]
    .into_iter();
    session
        .wait_until_ready(&[&first, &second], LIMIT, || replies.next().unwrap())
        .unwrap();
    assert!(replies.next().is_none());
    session.spawn(cat(Stdio::null())).unwrap();
    assert_eq!(session.shutdown(LIMIT).len(), 3);
    assert_eq!(session.outcome(), DirectOutcome::ExitedCleanly);
    let error = session
        .wait_until_ready(&[&first], LIMIT, || panic!("closed job probed"))
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    release(session, &directory);
}

#[test]
fn invalid_requests_are_harmless_but_a_bad_reply_stops_the_whole_job() {
    let root = Fixture::new();
    let (directory, mut session) = open(&root);
    let (worker, mut input, mut reply) = external_reader(&mut session);
    let (_, _held_open, mut sibling) = external_reader(&mut session);
    let neighbour = Fixture::new();
    let (other, mut independent) = open(&neighbour);
    let (foreign, mut writer, mut output) = external_reader(&mut independent);
    for (workers, expected) in [
        (&[][..], ErrorKind::InvalidInput),
        (&[&worker, &foreign][..], ErrorKind::PermissionDenied),
    ] {
        let error = session
            .wait_until_ready(workers, LIMIT, || panic!("invalid request probed"))
            .unwrap_err();
        assert_eq!(error.kind(), expected);
        assert_eq!(session.outcome(), DirectOutcome::Open);
    }

    input.write_all(b"!").unwrap();
    let error = session
        .wait_until_ready(&[&worker], LIMIT, || {
            let mut byte = [0];
            reply.read_exact(&mut byte)?;
            if byte[0] != b'R' {
                return Err(ErrorKind::InvalidData.into());
            }
            Ok(true)
        })
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    assert_eq!(pipe_byte(&mut reply), None);
    assert_eq!(pipe_byte(&mut sibling), None);
    assert!(session.spawn(cat(Stdio::null())).is_err());
    let exits = session.cancel(Duration::ZERO);
    assert_eq!(exits.len(), 2);
    assert!(exits.into_iter().all(|exit| exit.unwrap().force_requested));
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    release(session, &directory);

    writer.write_all(b"P").unwrap();
    assert_eq!(pipe_byte(&mut output), Some(b'P'));
    drop(writer);
    let exit = independent.shutdown(LIMIT).pop().unwrap().unwrap();
    assert!(exit.status.success() && !exit.force_requested);
    release(independent, &other);
}

#[test]
fn neither_a_stalled_probe_nor_a_late_success_can_pass_the_deadline() {
    for late_success in [false, true] {
        let root = Fixture::new();
        let (directory, mut session) = open(&root);
        let (worker, _writer, mut output) = external_reader(&mut session);
        let budget = Duration::from_millis(50);
        let start = Instant::now();
        let error = session
            .wait_until_ready(&[&worker], budget, || {
                assert!(start.elapsed() < LIMIT);
                if late_success {
                    thread::sleep(budget);
                }
                Ok(late_success)
            })
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        assert!(start.elapsed() >= budget);
        assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
        assert_eq!(pipe_byte(&mut output), None);
        release(session, &directory);
    }
}

#[test]
fn a_replaced_marker_during_the_last_probe_blocks_handoff() {
    let root = Fixture::new();
    let (directory, mut session) = open(&root);
    let (worker, _writer, mut output) = external_reader(&mut session);
    let marker = root.0.join(".active");
    let error = session
        .wait_until_ready(&[&worker], LIMIT, || {
            fs::rename(&marker, root.0.join("original"))?;
            File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&marker)?;
            Ok(true)
        })
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    assert_eq!(pipe_byte(&mut output), None);
    let owner = session
        .into_reservation()
        .unwrap_or_else(|_| panic!("shutdown incomplete"));
    assert_eq!(
        owner.release_after_cleanup(),
        Err(ReserveError::RecoveryRequired)
    );
    assert_eq!(
        Reservation::acquire(&directory).unwrap_err(),
        ReserveError::RecoveryRequired
    );
    assert!(marker.exists());
}

#[test]
fn changing_the_output_directory_in_the_probe_stops_the_job() {
    let root = Fixture::new();
    let (directory, mut session) = open(&root);
    session.prepare_output(&directory, "out/file", 32).unwrap();
    let (worker, _writer, mut reply) = external_reader(&mut session);
    let error = session
        .wait_until_ready(&[&worker], LIMIT, || {
            fs::rename(root.0.join("out"), root.0.join("old"))?;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(root.0.join("out"))?;
            Ok(true)
        })
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    assert_eq!(pipe_byte(&mut reply), None);
    assert!(root.0.join("old").is_dir() && root.0.join("out").is_dir());
    release(session, &directory);
}

#[test]
fn catching_a_panicked_probe_cannot_reopen_admission() {
    let root = Fixture::new();
    let (directory, mut session) = open(&root);
    let (worker, _writer, mut reply) = external_reader(&mut session);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        session.wait_until_ready(&[&worker], LIMIT, || panic!("controller probe failed"))
    }));
    assert!(result.is_err());
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    assert_eq!(pipe_byte(&mut reply), None);
    assert!(session.spawn(cat(Stdio::null())).is_err());
    release(session, &directory);
}

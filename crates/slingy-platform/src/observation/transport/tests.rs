use super::*;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

fn bootstrap() -> Command {
    // Fixed test-only bootstrap. No project, user modules or inherited
    // environment. Native runner tests separately exercise the launcher.
    let mut command = Command::new("/usr/bin/python3");
    command
        .current_dir("/")
        .env_clear()
        .args(["-I", "-S", "-B", "-c"])
        .arg(format!(
            r#"
import os, sys
os.closerange(3, 1 << 20)
os.write(2, b'launcher-diagnostic')
{HANDOFF}
event_fd = take_observation_fd()
assert not os.get_inheritable(event_fd)
os.write(1, b'out')
os.write(2, b'error')
os.write(event_fd, b'event')
os.close(event_fd)
"#
        ));
    command
}

#[test]
fn transfers_only_the_two_writer_ends_and_restores_stderr() -> io::Result<()> {
    let (mut stderr, errors) = io::pipe()?;
    let (mut events, records) = io::pipe()?;
    let mut command = bootstrap();
    let mut handoff = attach(&mut command, errors, records)?;
    let output = command.output()?;
    assert!(output.status.success());
    assert_eq!(output.stdout, b"out");
    let mut bytes = Vec::new();
    // Keep a peer open deliberately. A concurrent launch can temporarily
    // hold another copy even after this child exits. On the nonblocking
    // socket a drained queue is distinct from EOF.
    let issue = handoff.read_to_end(&mut bytes).unwrap_err();
    assert_eq!(issue.kind(), io::ErrorKind::WouldBlock);
    drop(command);
    let start = Instant::now();
    loop {
        match handoff.read(&mut [0]) {
            Ok(0) => break,
            Ok(_) => panic!("unexpected launcher data"),
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(e) => return Err(e),
        }
    }
    // xcrun can add its own warning before the interpreter starts.
    assert!(bytes.ends_with(b"launcher-diagnostic"));
    bytes.clear();
    stderr.read_to_end(&mut bytes)?;
    assert_eq!(bytes, b"error");
    bytes.clear();
    events.read_to_end(&mut bytes)?;
    assert_eq!(bytes, b"event");
    Ok(())
}

#[test]
fn an_ordinary_socket_message_cannot_substitute_for_descriptors() -> io::Result<()> {
    let (mut parent, child) = UnixStream::pair()?;
    parent.write_all(b"1")?;
    parent.shutdown(Shutdown::Write)?;
    let output = bootstrap()
        .stderr(Stdio::from(OwnedFd::from(child)))
        .output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    Ok(())
}

#[test]
fn a_missing_handoff_never_reaches_the_script() -> io::Result<()> {
    let output = bootstrap().stderr(Stdio::null()).output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    Ok(())
}

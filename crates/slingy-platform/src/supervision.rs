//! Session reservations and bounded shutdown of an owned direct child.
//! A launcher exiting cannot establish that a whole session is empty.
mod reservation;
pub use reservation::{Reservation, ReserveError};

use std::io;
use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildExit {
    pub status: ExitStatus,
    /// A request can race normal exit. Only the exit status describes the
    /// observed result. This flag records what this call attempted.
    pub force_requested: bool,
}

fn wait_for(child: &mut Child, timeout: Duration) -> io::Result<Option<ExitStatus>> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let left = timeout.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Ok(None);
        }
        thread::sleep(left.min(Duration::from_millis(10)));
    }
}

/// Close the child's remaining stdin pipe, allow a grace period, then
/// request termination through the owned handle and collect its status.
///
/// Send any protocol-specific stop request first and keep draining any
/// piped output. Retain the child on error, including a timeout after the
/// force request. The caller still owns cleanup in that case. A successful
/// return covers only this child. Check descendant scopes separately before
/// releasing their files, locks or other resources.
pub fn finish_child(
    child: &mut Child,
    grace: Duration,
    confirmation: Duration,
) -> io::Result<ChildExit> {
    drop(child.stdin.take());
    if let Some(status) = wait_for(child, grace)? {
        return Ok(ChildExit {
            status,
            force_requested: false,
        });
    }
    // Never signal a group or use a numeric ID from an earlier session.
    let status = match child.kill() {
        Ok(()) => wait_for(child, confirmation)?.ok_or(io::ErrorKind::TimedOut)?,
        Err(error) => child.try_wait()?.ok_or(error)?,
    };
    Ok(ChildExit {
        status,
        force_requested: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn stdin_eof_allows_normal_exit_and_repeated_collection_never_signals() {
        let mut child = Command::new("/bin/cat")
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let limit = Duration::from_secs(3);
        let result = finish_child(&mut child, limit, limit).unwrap();
        assert!(result.status.success());
        assert!(!result.force_requested);
        assert_eq!(
            finish_child(&mut child, Duration::ZERO, Duration::ZERO).unwrap(),
            result
        );
    }
}

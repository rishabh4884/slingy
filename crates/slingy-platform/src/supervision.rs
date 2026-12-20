//! Session reservations and bounded shutdown of owned direct children.
//! A launcher exiting cannot establish that a whole session is empty.
mod reservation;
mod session;
pub use reservation::{Recovery, RecoveryWatch, Reservation, ReserveError};
pub use session::{DirectOutcome, DirectSession, OutputError, Worker};

use std::io;
use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildExit {
    pub status: ExitStatus,
    /// A request can race normal exit. Only the exit status describes the
    /// observed result. This flag records requests by this shutdown call,
    /// or by the owning [DirectSession] across its shutdown attempts.
    pub force_requested: bool,
}

fn collect_exits(
    children: &mut [&mut Child],
    results: &mut [Option<io::Result<ChildExit>>],
    timeout: Duration,
    forced: &[bool],
) {
    let start = Instant::now();
    loop {
        let mut pending = false;
        for ((child, result), &force_requested) in
            children.iter_mut().zip(results.iter_mut()).zip(forced)
        {
            if result.is_some() {
                continue;
            }
            match child.try_wait() {
                Ok(None) => pending = true,
                Ok(Some(status)) => {
                    *result = Some(Ok(ChildExit {
                        status,
                        force_requested,
                    }))
                }
                Err(error) => *result = Some(Err(error)),
            }
        }
        let left = timeout.saturating_sub(start.elapsed());
        if !pending || left.is_zero() {
            return;
        }
        thread::sleep(left.min(Duration::from_millis(10)));
    }
}

/// Close all remaining stdin pipes before waiting on any worker. All
/// children share one grace period and one confirmation period. Results
/// follow input order. One failed collection never skips another worker.
///
/// Send any protocol-specific stop requests first and keep draining piped
/// output. Retain every child with an error for further cleanup. Even a
/// complete set of successful results covers only these direct children.
/// Check descendant scopes independently before releasing resources.
pub fn finish_children(
    children: &mut [&mut Child],
    grace: Duration,
    confirmation: Duration,
) -> Vec<io::Result<ChildExit>> {
    let mut forced = vec![false; children.len()];
    finish_tracked(children, &mut forced, grace, confirmation)
}

// A later retry can collect a child that was forced in an earlier round.
fn finish_tracked(
    children: &mut [&mut Child],
    forced: &mut [bool],
    grace: Duration,
    confirmation: Duration,
) -> Vec<io::Result<ChildExit>> {
    for child in children.iter_mut() {
        drop(child.stdin.take());
    }
    let mut results: Vec<_> = (0..children.len()).map(|_| None).collect();
    collect_exits(children, &mut results, grace, forced);
    // Never signal a group or use a numeric ID from an earlier session.
    // Request all remaining stops before starting the confirmation clock.
    for ((child, result), requested) in children.iter_mut().zip(&mut results).zip(forced.iter_mut())
    {
        if result.is_some() {
            continue;
        }
        *requested = true;
        if let Err(error) = child.kill() {
            // The child may have exited between the last poll and kill.
            *result = Some(
                child
                    .try_wait()
                    .and_then(|status| status.ok_or(error))
                    .map(|status| ChildExit {
                        status,
                        force_requested: true,
                    }),
            );
        }
    }
    collect_exits(children, &mut results, confirmation, forced);
    results
        .into_iter()
        .map(|result| result.unwrap_or_else(|| Err(io::ErrorKind::TimedOut.into())))
        .collect()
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
    finish_children(&mut [child], grace, confirmation)
        .pop()
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};

    const LIMIT: Duration = Duration::from_secs(3);

    fn cat(input: Stdio, output: Stdio) -> Child {
        Command::new("/bin/cat")
            .env_clear()
            .current_dir("/")
            .stdin(input)
            .stdout(output)
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn stdin_eof_allows_normal_exit_and_repeated_collection_never_signals() {
        let mut child = cat(Stdio::piped(), Stdio::null());
        let result = finish_child(&mut child, LIMIT, LIMIT).unwrap();
        assert!(result.status.success());
        assert!(!result.force_requested);
        assert_eq!(
            finish_child(&mut child, Duration::ZERO, Duration::ZERO).unwrap(),
            result
        );
    }

    #[test]
    fn downstream_first_still_closes_the_upstream_pipe_before_waiting() {
        let mut source = cat(Stdio::piped(), Stdio::piped());
        let mut sink = cat(source.stdout.take().unwrap().into(), Stdio::null());
        let results = finish_children(&mut [&mut sink, &mut source], LIMIT, LIMIT);
        assert_eq!(results.len(), 2);
        for result in results {
            let exit = result.unwrap();
            assert!(exit.status.success() && !exit.force_requested);
        }
    }

    #[test]
    fn two_forced_exits_and_a_completed_child_keep_their_input_positions() {
        let mut first = cat(Stdio::piped(), Stdio::null());
        let mut done = cat(Stdio::null(), Stdio::null());
        let mut last = cat(Stdio::piped(), Stdio::null());
        // Keep the writers outside the owned child handles. Neither reader
        // can see EOF until the test drops its writer.
        let _writers = [first.stdin.take().unwrap(), last.stdin.take().unwrap()];
        let status = done.wait().unwrap();
        assert!(status.success());
        let results = finish_children(
            &mut [&mut first, &mut done, &mut last],
            Duration::ZERO,
            LIMIT,
        );
        assert_eq!(results.len(), 3);
        assert_eq!(
            results[1].as_ref().unwrap(),
            &ChildExit {
                status,
                force_requested: false
            }
        );
        for index in [0, 2] {
            let exit = results[index].as_ref().unwrap();
            assert!(exit.force_requested);
            assert_eq!(
                exit.status.signal(),
                Some(rustix::process::Signal::KILL.as_raw())
            );
        }
    }

    #[test]
    fn no_workers_need_no_results() {
        assert!(finish_children(&mut [], LIMIT, LIMIT).is_empty());
    }
}

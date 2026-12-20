//! A launch can create a process without starting a usable worker.
use super::{DirectSession, Phase, Stop, Worker};
use std::io::{self, ErrorKind};
use std::thread;
use std::time::{Duration, Instant};

// Roll back the whole coordinated job on every failure path, including an
// unwinding probe. Admission stays closed if collection needs another try.
struct Startup<'a> {
    session: &'a mut DirectSession,
    ready: bool,
}

impl Drop for Startup<'_> {
    fn drop(&mut self) {
        if !self.ready {
            let _ = self.session.finish(Stop::LaunchFailed, Duration::ZERO);
        }
    }
}

impl DirectSession {
    fn check_startup(
        &mut self,
        required: &[&Worker],
        start: Instant,
        timeout: Duration,
    ) -> io::Result<()> {
        self.check_launch()?;
        for worker in required {
            if self.forced[worker.position] || self.try_wait(worker)?.is_some() {
                return Err(io::Error::new(
                    ErrorKind::BrokenPipe,
                    format!("worker {} unavailable during startup", worker.position),
                ));
            }
        }
        if start.elapsed() >= timeout {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    /// Wait for a trusted controller's startup check while the listed direct
    /// workers must all remain live. Omit finite stages allowed to exit early.
    /// An empty list, foreign handle or closed session rejects the request
    /// without probing or stopping any workers.
    ///
    /// The probe must be nonblocking. Return true only for a complete reply,
    /// false for pending, and an error for EOF or an invalid reply. Interrupted
    /// and WouldBlock are retried. The timeout includes the probe's runtime
    /// but cannot preempt it. Failures start immediate rollback of the job,
    /// which may take the additional confirmation budget. Call shutdown for
    /// the individual exit results and retry any incomplete collection.
    ///
    /// Success is a point-in-time observation. It establishes neither future
    /// liveness nor permission to trust the worker or its output.
    pub fn wait_until_ready(
        &mut self,
        required: &[&Worker],
        timeout: Duration,
        mut probe: impl FnMut() -> io::Result<bool>,
    ) -> io::Result<()> {
        if self.phase != Phase::Open || !self.owned_here() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if required.is_empty() {
            return Err(ErrorKind::InvalidInput.into());
        }
        for worker in required {
            self.position(worker)?;
        }

        let mut startup = Startup {
            session: self,
            ready: false,
        };
        let start = Instant::now();
        loop {
            startup.session.check_startup(required, start, timeout)?;
            match probe() {
                Ok(true) => break,
                Ok(false) => {}
                Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {}
                Err(e) => return Err(e),
            }
            thread::sleep(Duration::from_millis(10).min(timeout.saturating_sub(start.elapsed())));
        }
        // A worker could have exited or the reservation changed during
        // the probe. Disarm rollback only after the last check succeeds.
        startup.session.check_startup(required, start, timeout)?;
        startup.ready = true;
        Ok(())
    }
}

//! Lifetime management for a controller's direct workers. The launcher is
//! responsible for containment, resource limits and the source of commands.
use super::{ChildExit, Reservation, finish_tracked};
use crate::setup::generation::Lease;
use std::io::{self, Write};
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

mod output;
mod readiness;
pub use output::OutputError;

/// Local reference to one owned process. Keeping a reference alive prevents
/// another session from reusing its identity, even at the same position.
#[derive(Clone, Debug)]
pub struct Worker {
    session: Arc<()>,
    position: usize,
}

impl Worker {
    /// Position in the launch-ordered results returned by shutdown.
    pub fn position(&self) -> usize {
        self.position
    }
}

/// Process evidence for one coordinated job. Even [Self::ExitedCleanly]
/// requires independent checks of the inputs, output and wider worker scope.
/// Individual statuses and force requests remain in the shutdown results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectOutcome {
    /// The controller can still add workers or cancel.
    Open,
    /// The controller cannot yet confirm every exit.
    Pending,
    NoWorkers,
    /// A failed launch or startup check takes precedence over the effects of rollback.
    LaunchFailed,
    /// The controller cancelled before collection, regardless of exit codes.
    Cancelled,
    /// At least one force request, even if a worker raced it and exited zero.
    Forced,
    /// At least one worker exited unsuccessfully.
    Failed,
    /// At least one launch, all exits successful, no interruption.
    ExitedCleanly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Finish,
    Cancel,
    LaunchFailed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    Closing(Stop),
    Collected(DirectOutcome),
}

impl Phase {
    fn after(self, stop: Stop, exits: &[io::Result<ChildExit>]) -> Self {
        let stop = match self {
            Self::Collected(_) => return self,
            Self::Closing(previous) if previous != Stop::Finish => previous,
            _ => stop,
        };
        if exits.iter().any(Result::is_err) {
            return Self::Closing(stop);
        }
        let outcome = match stop {
            Stop::LaunchFailed => DirectOutcome::LaunchFailed,
            Stop::Cancel => DirectOutcome::Cancelled,
            Stop::Finish if exits.is_empty() => DirectOutcome::NoWorkers,
            Stop::Finish if exits.iter().flatten().any(|exit| exit.force_requested) => {
                DirectOutcome::Forced
            }
            Stop::Finish if exits.iter().flatten().any(|exit| !exit.status.success()) => {
                DirectOutcome::Failed
            }
            Stop::Finish => DirectOutcome::ExitedCleanly,
        };
        Self::Collected(outcome)
    }
}

/// Own the reservation and direct child handles of one coordinated job
/// from the first launch to the last exit. A failed launch closes admission
/// and stops earlier workers. Keep independent jobs in separate scopes.
/// Dropping a session attempts bounded shutdown but never clears the marker.
///
/// Only for trusted controllers with exclusive responsibility for reaping
/// these children. Neither a command nor an exit status proves containment.
/// Never turn unreviewed project input into a launch here.
#[must_use = "finish the direct workers and confirm the wider scope independently"]
pub struct DirectSession {
    owner: Option<Box<Reservation>>,
    generation: Option<Arc<Lease>>,
    identity: Arc<()>,
    phase: Phase,
    workers: Vec<Child>,
    forced: Vec<bool>,
    output: Option<Box<output::Output>>,
    confirmation: Duration,
}

impl DirectSession {
    /// Use a finite force-confirmation budget shared by all workers.
    pub fn new(owner: Reservation, confirmation: Duration) -> Self {
        Self {
            owner: Some(Box::new(owner)),
            generation: None,
            identity: Arc::new(()),
            phase: Phase::Open,
            workers: Vec::new(),
            forced: Vec::new(),
            output: None,
            confirmation,
        }
    }

    fn owned_here(&self) -> bool {
        self.owner.as_deref().is_some_and(Reservation::owned_here)
    }

    // A readiness check cannot import another job's clean exit. Keep the
    // original identity alive even if a controller swaps session handles.
    pub(crate) fn hold_generation(&mut self, lease: Arc<Lease>) -> Option<Arc<()>> {
        if self.generation.is_some() || self.phase != Phase::Open || !self.workers.is_empty() {
            return None;
        }
        self.check_launch().ok()?;
        self.generation = Some(lease);
        Some(Arc::clone(&self.identity))
    }

    pub(crate) fn completed_readiness(&self, original: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.identity, original)
            && self.outcome() == DirectOutcome::ExitedCleanly
            && self
                .owner
                .as_ref()
                .is_some_and(|owner| owner.recheck().is_ok())
    }

    fn position(&self, worker: &Worker) -> io::Result<usize> {
        if !self.owned_here() || !Arc::ptr_eq(&self.identity, &worker.session) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(worker.position)
    }

    fn check_launch(&self) -> io::Result<()> {
        let denied = io::ErrorKind::PermissionDenied;
        self.owner
            .as_ref()
            .ok_or(denied)?
            .recheck()
            .map_err(|error| io::Error::new(denied, error))?;
        if let Some(output) = &self.output {
            output
                .before_launch(self.workers.is_empty())
                .map_err(|error| io::Error::new(denied, error))?;
        }
        Ok(())
    }

    /// Start an independently authorised command. The caller must configure
    /// the executable, environment, working directory, isolation and streams.
    /// The returned handle belongs to this session alone.
    /// On failure, call shutdown again to obtain each earlier worker's result.
    pub fn spawn(&mut self, mut command: Command) -> io::Result<Worker> {
        if !self.owned_here() || self.phase != Phase::Open {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // Reserve both slots before the OS can create a process. Consume the
        // command so a spare pipe endpoint cannot delay rollback or EOF.
        let result = self
            .workers
            .try_reserve(1)
            .and_then(|()| self.forced.try_reserve(1))
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))
            .and_then(|()| self.check_launch())
            .and_then(|()| command.spawn());
        drop(command);
        match result {
            Ok(child) => {
                let position = self.workers.len();
                self.workers.push(child);
                self.forced.push(false);
                Ok(Worker {
                    session: self.identity.clone(),
                    position,
                })
            }
            Err(error) => {
                let _ = self.finish(Stop::LaunchFailed, Duration::ZERO);
                Err(error)
            }
        }
    }

    /// Borrow an input channel. Shutdown retains the right to close it.
    pub fn stdin(&mut self, worker: &Worker) -> Option<&mut dyn Write> {
        if self.phase != Phase::Open {
            return None;
        }
        let position = self.position(worker).ok()?;
        Some(self.workers[position].stdin.as_mut()?)
    }

    /// The caller must drain or redirect piped output before waiting.
    pub fn take_stdout(&mut self, worker: &Worker) -> Option<ChildStdout> {
        let position = self.position(worker).ok()?;
        self.workers[position].stdout.take()
    }

    /// The caller must drain or redirect piped errors before waiting.
    pub fn take_stderr(&mut self, worker: &Worker) -> Option<ChildStderr> {
        let position = self.position(worker).ok()?;
        self.workers[position].stderr.take()
    }

    pub fn try_wait(&mut self, worker: &Worker) -> io::Result<Option<ExitStatus>> {
        let position = self.position(worker)?;
        self.workers[position].try_wait()
    }

    /// Interrupt a direct worker through its owned handle. Keep every
    /// worker until shutdown confirms all exits. A successful request
    /// alone never confirms termination.
    pub fn request_force(&mut self, worker: &Worker) -> io::Result<()> {
        if self.phase != Phase::Open {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let position = self.position(worker)?;
        let child = &mut self.workers[position];
        if child.try_wait()?.is_none() {
            self.forced[position] = true;
            child.kill()?;
        }
        Ok(())
    }

    /// Permanently stop admitting workers. Results follow launch order.
    /// Retry after a timeout or error. Previously requested force remains
    /// visible even if the exit was only observed on a later attempt. Use
    /// [Self::cancel] if the controller wants to abandon the work.
    pub fn shutdown(&mut self, grace: Duration) -> Vec<io::Result<ChildExit>> {
        self.finish(Stop::Finish, grace)
    }

    /// Shut down and record cancellation even if every worker exits zero.
    /// Neither a failed launch nor a completed outcome can be overwritten.
    pub fn cancel(&mut self, grace: Duration) -> Vec<io::Result<ChildExit>> {
        self.finish(Stop::Cancel, grace)
    }

    /// A snapshot of worker progress. Successful individual waits say
    /// nothing about missing launches or a cancellation by the controller.
    pub fn outcome(&self) -> DirectOutcome {
        if !self.owned_here() {
            return DirectOutcome::Pending;
        }
        match self.phase {
            Phase::Open => DirectOutcome::Open,
            Phase::Closing(_) => DirectOutcome::Pending,
            Phase::Collected(outcome) => outcome,
        }
    }

    fn finish(&mut self, stop: Stop, grace: Duration) -> Vec<io::Result<ChildExit>> {
        if !self.owned_here() {
            return self
                .workers
                .iter()
                .map(|_| Err(io::ErrorKind::PermissionDenied.into()))
                .collect();
        }
        let mut handles: Vec<_> = self.workers.iter_mut().collect();
        let results = finish_tracked(&mut handles, &mut self.forced, grace, self.confirmation);
        self.phase = self.phase.after(stop, &results);
        if matches!(self.phase, Phase::Collected(_)) {
            self.generation = None;
        }
        results
    }

    /// Recover the still-locked reservation only after explicit shutdown and
    /// collection of every direct worker. The caller must check the wider
    /// scope before calling [Reservation::release_after_cleanup]. On error,
    /// the session still owns every handle and can retry shutdown.
    pub fn into_reservation(mut self) -> Result<Reservation, Self> {
        if matches!(self.phase, Phase::Collected(_)) && self.owned_here() {
            Ok(*self.owner.take().unwrap())
        } else {
            Err(self)
        }
    }
}

impl Drop for DirectSession {
    fn drop(&mut self) {
        if self.owned_here() && !matches!(self.phase, Phase::Collected(_)) {
            let _ = self.shutdown(Duration::ZERO);
            if !matches!(self.phase, Phase::Collected(_)) {
                collect_late_exits(std::mem::take(&mut self.workers), self.generation.take());
            }
        }
    }
}

// A force request can return before the OS makes the exit status available.
// Dropping Child alone does not collect that status. Hand only unresolved
// children to one temporary waiter per abandoned job. Never signal here,
// retain a pipe, clear the marker or infer that the wider scope is empty.
fn collect_late_exits(mut children: Vec<Child>, mut generation: Option<Arc<Lease>>) {
    fn pending(child: &mut Child, generation: &mut Option<Arc<Lease>>) -> bool {
        match child.try_wait() {
            Ok(status) => status.is_none(),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => true,
            Err(_) => {
                // Do not retry an unrecoverable wait forever or let an
                // unknown exit grant permission for an idle-only switch.
                if let Some(lease) = generation.take() {
                    std::mem::forget(lease);
                }
                false
            }
        }
    }
    for child in &mut children {
        drop(child.stdout.take());
        drop(child.stderr.take());
    }
    children.retain_mut(|child| pending(child, &mut generation));
    if children.is_empty() {
        return;
    }
    fn poll(mut children: Vec<Child>, mut generation: Option<Arc<Lease>>, budget: Duration) {
        let start = std::time::Instant::now();
        while start.elapsed() < budget {
            children.retain_mut(|child| pending(child, &mut generation));
            if children.is_empty() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        // If the fallback also times out, keep idle switches blocked for
        // this supervisor's lifetime. A timed-out wait is no proof of exit.
        if let Some(lease) = generation {
            std::mem::forget(lease);
        }
    }
    // Start the waiter before transferring ownership. If a thread cannot
    // be started, keep the handles for one last bounded collection here.
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let _ = thread::Builder::new()
        .name("slingy-exits".into())
        .spawn(move || {
            if let Ok((children, generation)) = receive.recv() {
                poll(children, generation, Duration::MAX);
            }
        });
    if let Err(error) = send.send((children, generation)) {
        let (children, generation) = error.0;
        poll(children, generation, Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervision::ReserveError;
    use crate::tests::Fixture;
    use rustix::io::Errno;
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    use std::fs::File;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn an_unconfirmed_exit_delays_the_outcome_without_losing_the_stop_reason() {
        let zero = ChildExit {
            status: ExitStatus::from_raw(0),
            force_requested: false,
        };
        let pending = [Ok(zero), Err(io::ErrorKind::TimedOut.into())];
        let raced = ChildExit {
            force_requested: true,
            ..zero
        };
        for (stop, expected) in [
            (Stop::Finish, DirectOutcome::Forced),
            (Stop::Cancel, DirectOutcome::Cancelled),
            (Stop::LaunchFailed, DirectOutcome::LaunchFailed),
        ] {
            let phase = Phase::Open.after(stop, &pending);
            assert!(phase == Phase::Closing(stop));
            let confirmed = phase.after(Stop::Finish, &[Ok(zero), Ok(raced)]);
            assert!(confirmed == Phase::Collected(expected));
        }
        let phase = Phase::Open.after(Stop::Finish, &pending);
        assert!(
            phase.after(Stop::Cancel, &[Ok(zero), Ok(zero)])
                == Phase::Collected(DirectOutcome::Cancelled)
        );
    }

    #[test]
    fn drop_with_no_confirmation_time_collects_late_exits_but_never_reopens() {
        let root = Fixture::new();
        let directory = File::open(&root.0).unwrap();
        let owner = Reservation::acquire(&directory).unwrap();
        let mut session = DirectSession::new(owner, Duration::ZERO);
        let mut writers = Vec::new();
        for _ in 0..3 {
            let (reader, writer) = io::pipe().unwrap();
            let mut command = Command::new("/bin/cat");
            command
                .env_clear()
                .current_dir("/")
                .stdin(reader)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            session.spawn(command).unwrap();
            writers.push(writer);
        }
        // Never signal by PID. Observe only these test children without
        // consuming a status that the controller should be collecting.
        let pids: Vec<_> = session.workers.iter().map(Pid::from_child).collect();
        let flags = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        for &pid in &pids {
            assert!(waitid(WaitId::Pid(pid), flags).unwrap().is_none());
        }
        drop(session);
        let start = Instant::now();
        for pid in pids {
            loop {
                match waitid(WaitId::Pid(pid), flags) {
                    Err(Errno::CHILD) => break,
                    Ok(_) | Err(Errno::INTR) if start.elapsed() < Duration::from_secs(3) => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    _ => panic!("worker exit was not collected"),
                }
            }
        }
        assert_eq!(
            Reservation::acquire(&directory).unwrap_err(),
            ReserveError::RecoveryRequired
        );
    }
}

//! Experimental offline execution for a single, explicitly trusted Python
//! snapshot. No shell, PATH search, checkout mount, or unrestricted fallback.
//! The controller owns approval, tool and input rechecks, and the generation
//! lease. This assumes trusted system libraries and a stable, private host.
//! These restrictions are not a boundary for running hostile native code.

mod launch;
mod streams;
#[cfg(test)]
mod tests;

use crate::supervision::{DirectOutcome, DirectSession, finish_child};
use sha2::{Digest, Sha256};
pub use slingy_core::inspection::plan::valid_input_name;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const MAX_SCRIPT_BYTES: usize = 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
pub const MAX_STDOUT_BYTES: usize = 64 * 1024;
pub const MAX_STDERR_BYTES: usize = 16 * 1024;
pub const MAX_TIMEOUT: Duration = Duration::from_secs(120);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct PythonWorker {
    python: PathBuf,
}

pub struct Job<'a> {
    /// Approved source bytes, never interpreted as command arguments.
    pub script: &'a [u8],
    /// An optional single, sequential input available at /dev/stdin.
    pub input: Option<(&'a str, &'a [u8])>,
    /// Resolved, verified pure-Python import directory of the held generation.
    pub library: Option<&'a Path>,
    /// Exact value of [PythonWorker::version] reviewed by the controller.
    pub version: &'a str,
    pub timeout: Duration,
}

pub struct Output {
    /// Untrusted bytes. Never relay these directly to a terminal.
    pub stdout: Vec<u8>,
    pub version: String,
}

impl fmt::Debug for Output {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Output [private]")
    }
}

/// Intentionally omit host paths, arguments and worker diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerError {
    Unavailable,
    InvalidJob,
    Launch,
    Version,
    Failed,
    OutputLimit,
    Cancelled,
    TimedOut,
    Pending,
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "the restricted system Python worker is unavailable",
            Self::InvalidJob => "the request is outside the supported Python run limits",
            Self::Launch => "the restricted Python worker could not start",
            Self::Version => "the worker could not confirm the selected Python version",
            Self::Failed => "the restricted Python worker did not complete successfully",
            Self::OutputLimit => "the Python worker exceeded its output limit",
            Self::Cancelled => "the Python run was cancelled",
            Self::TimedOut => "the Python run exceeded its time limit",
            Self::Pending => "the Python worker exit is unconfirmed",
        })
    }
}

impl std::error::Error for WorkerError {}

impl PythonWorker {
    /// Discover supported system tools without running a program.
    pub fn discover() -> Result<Self, WorkerError> {
        let worker = Self {
            python: launch::interpreter().ok_or(WorkerError::Unavailable)?,
        };
        worker.check_tools()?;
        Ok(worker)
    }

    pub fn executables(&self) -> Vec<&Path> {
        vec![Path::new(launch::LAUNCHER), &self.python]
    }

    /// Bind the policy and exact trusted bootstrap alongside the separately
    /// measured executable files. Does not fingerprint the operating system.
    pub fn provider(&self) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"slingy-restricted-cpython-v1")
            .chain_update(Sha256::digest(include_bytes!("python_worker.rs")))
            .chain_update(Sha256::digest(include_bytes!("python_worker/launch.rs")))
            .chain_update(Sha256::digest(include_bytes!("python_worker/streams.rs")))
            .finalize()
            .into()
    }

    /// Short sandbox preflight. No project inputs or import paths are passed.
    pub fn version(&self) -> Result<String, WorkerError> {
        let mut command = self.command(None)?;
        let pipes = streams::Pipes::attach(&mut command)?;
        let mut child = command.spawn().map_err(|_| WorkerError::Launch)?;
        drop(command);
        let output = pipes.collect(None, PROBE_TIMEOUT, &AtomicBool::new(false), || {
            child.try_wait()
        });
        if output.is_err()
            && finish_child(&mut child, Duration::ZERO, Duration::from_secs(2)).is_err()
        {
            return Err(WorkerError::Pending);
        }
        let output = output?;
        if !output.stdout.is_empty() {
            return Err(WorkerError::Version);
        }
        Ok(output.version)
    }

    /// Run exactly one script in a fresh session. Collect the worker before
    /// returning. A pending outcome must keep the reservation held.
    pub fn run(
        &self,
        session: &mut DirectSession,
        job: Job<'_>,
        cancel: &AtomicBool,
    ) -> Result<Output, WorkerError> {
        let result = (|| {
            if cancel.load(Ordering::Acquire) {
                return Err(WorkerError::Cancelled);
            }
            job.validate()?;
            let mut command = self.command(Some(&job))?;
            let pipes = streams::Pipes::attach(&mut command)?;
            let handle = session.spawn(command).map_err(|_| WorkerError::Launch)?;
            pipes.collect(Some(&job), job.timeout, cancel, || {
                session.try_wait(&handle)
            })
        })();
        if result.is_ok() {
            let _ = session.shutdown(Duration::ZERO);
        } else {
            let _ = session.cancel(Duration::ZERO);
        }
        match session.outcome() {
            DirectOutcome::Pending => Err(WorkerError::Pending),
            DirectOutcome::ExitedCleanly => result,
            _ => Err(result.err().unwrap_or(WorkerError::Failed)),
        }
    }
}

fn valid_version(version: &str) -> bool {
    let mut parts = version.split('.');
    parts.next() == Some("3")
        && parts.clone().count() == 2
        && parts.all(|part| {
            (1..=3).contains(&part.len())
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
        })
}

impl Job<'_> {
    fn validate(&self) -> Result<(), WorkerError> {
        if self.script.len() > MAX_SCRIPT_BYTES
            || self.timeout.is_zero()
            || self.timeout > MAX_TIMEOUT
            || !valid_version(self.version)
            || self.input.is_some_and(|(name, bytes)| {
                !valid_input_name(name) || bytes.len() > MAX_INPUT_BYTES
            })
        {
            return Err(WorkerError::InvalidJob);
        }
        Ok(())
    }
}

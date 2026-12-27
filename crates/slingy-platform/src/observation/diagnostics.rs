//! Third-generation CPython worker. Only the approved name table can
//! supply text for import diagnostics. Keep all older workers byte-for-byte
//! available for rechecks and restores, including their private helpers.

// v1 and v2 fingerprint their source files (including module visibility).
// Reuse the same launcher, channels and snapshot code under this provider.
#[allow(clippy::duplicate_mod, reason = "immutable v1 launcher")]
#[path = "../python_worker/launch.rs"]
mod launch;
#[allow(clippy::duplicate_mod, reason = "immutable v2 report format")]
mod protocol;
#[allow(clippy::duplicate_mod, reason = "immutable v2 bounded collection")]
mod report;
#[allow(clippy::duplicate_mod, reason = "immutable v1 pump")]
#[path = "../python_worker/streams.rs"]
mod streams;
#[allow(clippy::duplicate_mod, reason = "immutable v2 descriptor handoff")]
mod transport;

#[cfg(test)]
mod diagnostic_tests;
mod failure;
use crate::observation::{self as v2, Observation, Origin};
use crate::python_worker::{
    self as v1, Job, MAX_INPUT_BYTES, MAX_SCRIPT_BYTES, MAX_STDERR_BYTES, MAX_STDOUT_BYTES,
    MAX_TIMEOUT, Output, WorkerError, valid_input_name,
};
use crate::supervision::{DirectOutcome, DirectSession};
pub use failure::{Failure, ImportFailure};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const BOOTSTRAP: &str = include_str!("diagnostics.py");

// The frozen launcher needs only the exact path reviewed by the caller.
struct PythonWorker {
    python: PathBuf,
}

impl PythonWorker {
    fn executables(&self) -> Vec<&Path> {
        vec![Path::new(launch::LAUNCHER), &self.python]
    }
}

/// Bind the approved policy, bootstrap, stream readers and report decoder.
pub fn provider(worker: &v1::PythonWorker) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"slingy-diagnostic-cpython-v3")
        .chain_update(v2::provider(worker))
        .chain_update(Sha256::digest(include_bytes!("diagnostics.rs")))
        .chain_update(Sha256::digest(include_bytes!("failure.rs")))
        .chain_update(Sha256::digest(BOOTSTRAP.as_bytes()))
        .finalize()
        .into()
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

// Both decoders compile the same private protocol. Keep the public
// observation type shared and require an exhaustive origin mapping.
impl From<protocol::Origin> for Origin {
    fn from(value: protocol::Origin) -> Self {
        match value {
            protocol::Origin::Absent => Self::Absent,
            protocol::Origin::Builtin => Self::Builtin,
            protocol::Origin::Frozen => Self::Frozen,
            protocol::Origin::WheelModule => Self::WheelModule,
            protocol::Origin::WheelPackage => Self::WheelPackage,
            protocol::Origin::Other => Self::Other,
            protocol::Origin::Unknown => Self::Unknown,
        }
    }
}

fn collect(
    worker: &v1::PythonWorker,
    session: &mut DirectSession,
    job: Job<'_>,
    modules: &[String],
    cancel: &AtomicBool,
) -> Result<(Output, Option<Vec<Observation>>), Failure> {
    if cancel.load(Ordering::Acquire) {
        return Err(WorkerError::Cancelled.into());
    }
    if job.script.len() > MAX_SCRIPT_BYTES
        || job.timeout.is_zero()
        || job.timeout > MAX_TIMEOUT
        || !valid_version(job.version)
        || job
            .input
            .is_some_and(|(name, bytes)| !valid_input_name(name) || bytes.len() > MAX_INPUT_BYTES)
    {
        return Err(WorkerError::InvalidJob.into());
    }
    let request = protocol::Request::new(modules)?;
    let adapter = PythonWorker {
        python: launch::interpreter().ok_or(WorkerError::Unavailable)?,
    };
    if adapter.executables() != worker.executables() {
        return Err(WorkerError::Unavailable.into());
    }
    let mut command = adapter.command(Some(&job))?;
    let pipes = streams::Pipes::attach(&mut command)?;
    let mut report = report::Channels::attach(&mut command).map_err(|_| WorkerError::Launch)?;
    let wrapper = [transport::HANDOFF, protocol::SNAPSHOT, BOOTSTRAP].join("\n");
    let mut frame = request.frame();
    frame.extend_from_slice(&(job.script.len() as u32).to_be_bytes());
    frame.extend_from_slice(job.script);
    let (alias, input) = job.input.unwrap_or(("", &[]));
    frame.extend_from_slice(input);
    let framed = Job {
        script: wrapper.as_bytes(),
        input: Some((alias, &frame)),
        ..job
    };
    let handle = session.spawn(command).map_err(|_| WorkerError::Launch)?;
    let mut exit = None;
    let result = pipes.collect(Some(&framed), job.timeout, cancel, || {
        if report.drained()? {
            exit = session.try_wait(&handle)?;
        }
        Ok(exit)
    });
    if report.exceeded_limit() {
        return Err(WorkerError::OutputLimit.into());
    }
    let output = result.map_err(|cause| {
        Failure::from_report(
            cause,
            exit.and_then(|status| status.code()),
            report.bytes(),
            modules.len(),
            job.library.is_some(),
        )
    })?;
    let rows = request.decode(report.bytes()).map(|rows| {
        rows.into_iter()
            .map(|row| Observation {
                module: row.module,
                before: row.before.into(),
                after: row.after.into(),
            })
            .collect()
    });
    Ok((output, rows))
}

/// Run once. Missing or inconsistent diagnostic data leaves the original
/// failure in place. A pending outcome always keeps the reservation held.
pub fn run(
    worker: &v1::PythonWorker,
    session: &mut DirectSession,
    job: Job<'_>,
    modules: &[String],
    cancel: &AtomicBool,
) -> Result<(Output, Option<Vec<Observation>>), Failure> {
    let result = collect(worker, session, job, modules, cancel);
    if result.is_ok() {
        let _ = session.shutdown(Duration::ZERO);
    } else {
        let _ = session.cancel(Duration::ZERO);
    }
    match session.outcome() {
        DirectOutcome::Pending => Err(WorkerError::Pending.into()),
        DirectOutcome::ExitedCleanly => result,
        _ => Err(result.err().unwrap_or_else(|| WorkerError::Failed.into())),
    }
}

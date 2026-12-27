//! Sample only the import names reviewed by the controller. The script
//! controls its interpreter, so observations are advisory and never evidence
//! that a verification rule passed. No project paths come back on this wire.

// The launcher and pump are part of the v1 checkpoint fingerprint. Share
// those exact sources without changing the execution of an older checkpoint.
#[allow(
    clippy::duplicate_mod,
    reason = "v1 private modules are part of its immutable worker fingerprint"
)]
#[path = "python_worker/launch.rs"]
mod launch;
mod protocol;
mod report;
#[allow(
    clippy::duplicate_mod,
    reason = "v1 private modules are part of its immutable worker fingerprint"
)]
#[path = "python_worker/streams.rs"]
mod streams;
#[cfg(test)]
mod tests;
mod transport;

use crate::python_worker::{
    self as v1, Job, MAX_INPUT_BYTES, MAX_SCRIPT_BYTES, MAX_STDERR_BYTES, MAX_STDOUT_BYTES,
    MAX_TIMEOUT, Output, WorkerError, valid_input_name,
};
use crate::supervision::{DirectOutcome, DirectSession};
pub use protocol::{MAX_MODULES, Observation, Origin};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

struct PythonWorker {
    python: PathBuf,
}

impl PythonWorker {
    fn executables(&self) -> Vec<&Path> {
        vec![Path::new(launch::LAUNCHER), &self.python]
    }
}

/// Includes the previous sandbox policy, the trusted observer and all
/// controller code responsible for transporting and decoding observations.
pub fn provider(worker: &v1::PythonWorker) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"slingy-observed-cpython-v2")
        .chain_update(worker.provider())
        .chain_update(Sha256::digest(include_bytes!("observation.rs")))
        .chain_update(Sha256::digest(include_bytes!("observation/transport.rs")))
        .chain_update(Sha256::digest(include_bytes!("observation/protocol.rs")))
        .chain_update(Sha256::digest(include_bytes!("observation/report.rs")))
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

// The ordinary bootstrap reads this fixed wrapper as its source. The
// wrapper consumes the exact additional frames from fd 0 before giving
// control to project code, leaving only the optional sequential input.
// Keep the selected library out of the descriptor handoff. Check the pipe
// identity again in case the script closed or repurposed a descriptor.
const WRAPPER: &str = r#"
_boot = sys.modules['__main__']
_library, _take = _boot.library, _boot.take
if _library:
    if sys.path.pop() != _library:
        raise SystemExit(1)
_events = take_observation_fd()
_stat = os.fstat
_pipe = _stat(_events)
if _library:
    sys.path.append(_library)
_names = read_modules(_take)
_size = int.from_bytes(_take(4), 'big')
if _size > 1 << 20:
    raise SystemExit(1)
_code = compile(_take(_size), sys.argv[0], 'exec')
_before = snapshot(_names, _library)
_trace, _profile = sys.gettrace, sys.getprofile
_monitor = getattr(getattr(sys, 'monitoring', None), 'get_events', None)
_tools = range(6)
try:
    exec(_code, {'__name__': '__main__', '__file__': sys.argv[0]})
finally:
    try:
        # Calling our Python helpers under a debugger could trigger
        # application callbacks and change the measured output.
        _skip = _trace() is not None or _profile() is not None
        if not _skip and _monitor is not None:
            for _tool in _tools:
                if _monitor(_tool):
                    _skip = True
                    break
        if not _skip:
            _end = _stat(_events)
            if (_pipe.st_dev, _pipe.st_ino) == (_end.st_dev, _end.st_ino):
                report_modules(_events, _names, _before, _library)
    except BaseException:
        pass
"#;

/// Run one trusted job and collect it before returning. A missing or
/// malformed report is distinct from a valid report of absent modules.
/// As with v1, a pending session must keep its reservation held.
pub fn run(
    worker: &v1::PythonWorker,
    session: &mut DirectSession,
    job: Job<'_>,
    modules: &[String],
    cancel: &AtomicBool,
) -> Result<(Output, Option<Vec<Observation>>), WorkerError> {
    let result = (|| {
        if cancel.load(Ordering::Acquire) {
            return Err(WorkerError::Cancelled);
        }
        if job.script.len() > MAX_SCRIPT_BYTES
            || job.timeout.is_zero()
            || job.timeout > MAX_TIMEOUT
            || !valid_version(job.version)
            || job.input.is_some_and(|(name, bytes)| {
                !valid_input_name(name) || bytes.len() > MAX_INPUT_BYTES
            })
        {
            return Err(WorkerError::InvalidJob);
        }
        let request = protocol::Request::new(modules)?;
        let adapter = PythonWorker {
            python: launch::interpreter().ok_or(WorkerError::Unavailable)?,
        };
        if adapter.executables() != worker.executables() {
            return Err(WorkerError::Unavailable);
        }
        // Only the real job can grant access to the library or /dev/stdin.
        let mut command = adapter.command(Some(&job))?;
        let pipes = streams::Pipes::attach(&mut command)?;
        let mut report = report::Channels::attach(&mut command).map_err(|_| WorkerError::Launch)?;
        let wrapper = [transport::HANDOFF, protocol::SNAPSHOT, WRAPPER].join("\n");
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
        let result = pipes.collect(Some(&framed), job.timeout, cancel, || {
            if report.drained()? {
                session.try_wait(&handle)
            } else {
                Ok(None)
            }
        });
        if report.exceeded_limit() {
            return Err(WorkerError::OutputLimit);
        }
        Ok((result?, request.decode(report.bytes())))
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

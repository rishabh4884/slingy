//! Poll all three channels together. A worker can stop reading stdin,
//! write both outputs or close one channel early. None of these cases
//! can block cancellation or leave a background reader behind.
use super::{Job, MAX_STDERR_BYTES, MAX_STDOUT_BYTES, Output, WorkerError, valid_version};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::AsFd;
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const VERSION_ROOM: usize = 16;

pub(super) struct Pipes {
    writer: Option<PipeWriter>,
    stdout: Option<PipeReader>,
    stderr: Option<PipeReader>,
}

fn nonblocking(fd: impl AsFd) -> io::Result<()> {
    fcntl_setfl(&fd, fcntl_getfl(&fd)? | OFlags::NONBLOCK)?;
    Ok(())
}

fn frame(job: Option<&Job<'_>>) -> Vec<u8> {
    let Some(job) = job else {
        return Vec::new();
    };
    let name = job.input.map_or("", |(name, _)| name);
    let mut bytes = Vec::with_capacity(5 + name.len() + job.script.len());
    bytes.extend_from_slice(&(job.script.len() as u32).to_be_bytes());
    bytes.push(name.len() as u8);
    bytes.extend_from_slice(name.as_bytes());
    bytes.extend_from_slice(job.script);
    bytes
}

impl Pipes {
    pub(super) fn attach(command: &mut Command) -> Result<Self, WorkerError> {
        Self::prepare(command).map_err(|_| WorkerError::Launch)
    }

    fn prepare(command: &mut Command) -> io::Result<Self> {
        let (stdin, writer) = io::pipe()?;
        let (stdout, out) = io::pipe()?;
        let (stderr, err) = io::pipe()?;
        nonblocking(&writer)?;
        nonblocking(&stdout)?;
        nonblocking(&stderr)?;
        command.stdin(stdin).stdout(out).stderr(err);
        Ok(Self {
            writer: Some(writer),
            stdout: Some(stdout),
            stderr: Some(stderr),
        })
    }

    pub(super) fn collect(
        mut self,
        job: Option<&Job<'_>>,
        timeout: Duration,
        cancel: &AtomicBool,
        mut poll: impl FnMut() -> io::Result<Option<ExitStatus>>,
    ) -> Result<Output, WorkerError> {
        let start = Instant::now();
        let header = frame(job);
        let mut source = header.as_slice();
        let mut input = job
            .and_then(|job| job.input)
            .map_or(&[][..], |(_, data)| data);
        let mut stdout = Vec::new();
        let mut stderr_bytes = 0;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(WorkerError::Cancelled);
            }
            if start.elapsed() >= timeout {
                return Err(WorkerError::TimedOut);
            }
            let mut progress = self.send(&mut source, &mut input)?;
            progress |= receive(&mut self.stdout, |bytes| {
                if stdout.len() + bytes.len() > MAX_STDOUT_BYTES + VERSION_ROOM {
                    return Err(WorkerError::OutputLimit);
                }
                stdout.extend_from_slice(bytes);
                Ok(())
            })?;
            progress |= receive(&mut self.stderr, |bytes| {
                stderr_bytes += bytes.len();
                if stderr_bytes > MAX_STDERR_BYTES {
                    return Err(WorkerError::OutputLimit);
                }
                Ok(())
            })?;
            if let Some(status) = poll().map_err(|_| WorkerError::Failed)?
                && self.stdout.is_none()
                && self.stderr.is_none()
            {
                let output = parse(stdout, job.map(|job| job.version))?;
                return if status.success() && source.is_empty() {
                    Ok(output)
                } else {
                    Err(WorkerError::Failed)
                };
            }
            if !progress {
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    fn send<'a>(
        &mut self,
        source: &mut &'a [u8],
        input: &mut &'a [u8],
    ) -> Result<bool, WorkerError> {
        let Some(writer) = self.writer.as_mut() else {
            return Ok(false);
        };
        let bytes = if source.is_empty() { input } else { source };
        if bytes.is_empty() {
            self.writer.take();
            return Ok(true);
        }
        match writer.write(bytes) {
            Ok(0) => Err(WorkerError::Failed),
            Ok(n) => {
                *bytes = &bytes[n..];
                Ok(true)
            }
            Err(error) if retry(&error) => Ok(false),
            // A script may intentionally read only a prefix of the input.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                self.writer.take();
                Ok(true)
            }
            Err(_) => Err(WorkerError::Failed),
        }
    }
}

fn receive(
    pipe: &mut Option<PipeReader>,
    accept: impl FnOnce(&[u8]) -> Result<(), WorkerError>,
) -> Result<bool, WorkerError> {
    let Some(reader) = pipe.as_mut() else {
        return Ok(false);
    };
    let mut bytes = [0; 8192];
    match reader.read(&mut bytes) {
        Ok(0) => {
            pipe.take();
            Ok(true)
        }
        Ok(count) => accept(&bytes[..count]).map(|()| true),
        Err(error) if retry(&error) => Ok(false),
        Err(_) => Err(WorkerError::Failed),
    }
}

fn retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

fn parse(stdout: Vec<u8>, expected: Option<&str>) -> Result<Output, WorkerError> {
    let n = stdout
        .iter()
        .take(VERSION_ROOM)
        .position(|b| *b == b'\n')
        .ok_or(WorkerError::Launch)?;
    let version = std::str::from_utf8(&stdout[..n]).map_err(|_| WorkerError::Version)?;
    if !valid_version(version) || expected.is_some_and(|expected| expected != version) {
        return Err(WorkerError::Version);
    }
    let bytes = &stdout[n + 1..];
    if bytes.len() > MAX_STDOUT_BYTES {
        return Err(WorkerError::OutputLimit);
    }
    Ok(Output {
        version: version.to_owned(),
        stdout: bytes.to_vec(),
    })
}

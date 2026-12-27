//! Drain the temporary launcher socket, ordinary diagnostics and module
//! report alongside the existing stdin/stdout pump. Bound each poll so a
//! noisy writer cannot starve the cancellation and timeout checks.
use super::{MAX_STDERR_BYTES, protocol::MAX_REPORT_BYTES, transport};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::io::{self, PipeReader, Read};
use std::os::unix::net::UnixStream;
use std::process::Command;

pub(super) struct Channels {
    launcher: Option<UnixStream>,
    stderr: Option<PipeReader>,
    events: Option<PipeReader>,
    diagnostics: usize,
    bytes: Vec<u8>,
}

impl Channels {
    pub(super) fn attach(command: &mut Command) -> io::Result<Self> {
        let (stderr, err) = io::pipe()?;
        let (events, send) = io::pipe()?;
        for fd in [&stderr, &events] {
            fcntl_setfl(fd, fcntl_getfl(fd)? | OFlags::NONBLOCK)?;
        }
        let launcher = transport::attach(command, err, send)?;
        Ok(Self {
            launcher: Some(launcher),
            stderr: Some(stderr),
            events: Some(events),
            diagnostics: 0,
            bytes: Vec::new(),
        })
    }

    pub(super) fn drained(&mut self) -> io::Result<bool> {
        let mut buffer = [0; 8192];
        self.diagnostics += receive(&mut self.launcher, &mut buffer)?;
        self.diagnostics += receive(&mut self.stderr, &mut buffer)?;
        if self.exceeded_limit() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // Retain at most one extra byte to make an overlong report
        // unmistakably invalid. A truncated prefix must never pass.
        let n = receive(&mut self.events, &mut buffer)?;
        let remaining = MAX_REPORT_BYTES + 1 - self.bytes.len();
        self.bytes.extend_from_slice(&buffer[..n.min(remaining)]);
        Ok(self.launcher.is_none() && self.stderr.is_none() && self.events.is_none())
    }

    pub(super) fn exceeded_limit(&self) -> bool {
        self.diagnostics > MAX_STDERR_BYTES
    }

    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

fn receive(reader: &mut Option<impl Read>, buffer: &mut [u8]) -> io::Result<usize> {
    let Some(pipe) = reader.as_mut() else {
        return Ok(0);
    };
    match pipe.read(buffer) {
        Ok(0) => {
            reader.take();
            Ok(0)
        }
        Ok(n) => Ok(n),
        Err(error) => match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(0),
            io::ErrorKind::ConnectionReset => {
                reader.take();
                Ok(0)
            }
            _ => Err(error),
        },
    }
}

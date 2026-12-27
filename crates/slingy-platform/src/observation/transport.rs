//! Give the trusted bootstrap a fourth pipe without unsetting close-on-exec
//! on arbitrary parent descriptors. The OS launcher only has to forward
//! stdin, stdout and stderr. No socket path or other rendezvous is exposed.
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use std::io::{self, IoSlice, PipeWriter};
use std::mem::MaybeUninit;
use std::net::Shutdown;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

/// Queue exactly two write ends on a one-use socket before spawning. The
/// kernel holds the copies until delivery or until the command is dropped.
/// Keep the returned read end until the launcher exits or changes stderr.
/// Its earliest diagnostics can arrive before the bootstrap adopts the
/// ordinary pipe. Include them in the same stderr budget.
pub(super) fn attach(
    command: &mut Command,
    stderr: PipeWriter,
    events: PipeWriter,
) -> io::Result<UnixStream> {
    let (parent, child) = UnixStream::pair()?;
    let channels = [stderr.as_fd(), events.as_fd()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(&channels))
        || sendmsg(
            &parent,
            &[IoSlice::new(b"1")],
            &mut control,
            SendFlags::empty(),
        )? != 1
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    parent.shutdown(Shutdown::Write)?;
    parent.set_nonblocking(true)?;
    command.stderr(Stdio::from(OwnedFd::from(child)));
    Ok(parent)
}

/// Call after closing unrelated inherited descriptors, before accepting
/// project code. CPython's low-level socket module avoids loading the much
/// larger network stack into the worker's baseline. The descriptor payload
/// consists of two native C integers, four bytes each on macOS and Linux.
/// A failed handoff aborts the bootstrap before the script can run.
pub(super) const HANDOFF: &str = r#"
def take_observation_fd():
    import _socket, os, sys
    channel = _socket.socket(_socket.AF_UNIX, _socket.SOCK_STREAM, 0, fileno=2)
    try:
        tag, messages, flags, _ = channel.recvmsg(1, _socket.CMSG_SPACE(8))
        if tag != b'1' or flags & _socket.MSG_CTRUNC or len(messages) != 1:
            raise SystemExit(1)
        level, kind, data = messages[0]
        if level != _socket.SOL_SOCKET or kind != _socket.SCM_RIGHTS or len(data) != 8:
            raise SystemExit(1)
        stderr = int.from_bytes(data[:4], sys.byteorder, signed=True)
        events = int.from_bytes(data[4:], sys.byteorder, signed=True)
        if min(stderr, events) < 3 or stderr == events:
            raise SystemExit(1)
        os.set_inheritable(events, False)
    finally:
        channel.close()
    os.dup2(stderr, 2)
    os.close(stderr)
    return events
"#;

#[cfg(test)]
mod tests;

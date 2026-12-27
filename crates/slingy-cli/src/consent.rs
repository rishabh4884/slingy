//! One decision at the developer's foreground terminal. The controller
//! owns the reviewed operation and must recheck it after an affirmative
//! response. A terminal controlled by an untrusted process is out of scope.
use rustix::fs::{FileType, Mode, OFlags, fstat, open};
use rustix::io::ioctl_fionread;
use rustix::process::{getpgrp, getsid};
use rustix::termios::{
    InputModes, LocalModes, OutputModes, QueueSelector, tcdrain, tcflush, tcgetattr, tcgetpgrp,
    tcgetsid,
};
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsFd;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Init,
    Draft,
    Adopt,
    Review,
    Install,
    Register,
    Run,
    Restore,
    Activate,
    CreateBag,
    CheckBag,
}

impl Action {
    // Never take the verb or explanation from project or registry text.
    fn prompt(self) -> (&'static str, &'static str) {
        match self {
            Self::Run => ("run", "prepare and run the trusted script"),
            Self::Restore => ("restore", "test the older environment with current files"),
            Self::Activate => ("activate", "select this verified checkpoint for Main"),
            Self::CreateBag => ("create", "copy the reviewed files into a private workspace"),
            Self::CheckBag => ("check", "run the trusted Bag script once"),
            Self::Init => ("init", "approve setup"),
            Self::Draft => ("write", "create only the reviewed .slingy file"),
            Self::Adopt => ("adopt", "register Main"),
            Self::Review => ("review", "inspect setup"),
            Self::Install => ("install", "create .slingy and register Main"),
            Self::Register => ("register", "finish registration"),
        }
    }
}

/// Render one trusted, terminal-safe review and ask for one exact line.
/// Use the same pinned output for both, never an arbitrary writer supplied
/// to the CLI. Any error, EOF or other response leaves setup unapproved.
pub(super) fn confirm(
    action: Action,
    render: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<bool> {
    let input = io::stdin().lock();
    let output = io::stdout().lock();
    if !input.is_terminal() || !output.is_terminal() {
        return Err(unavailable());
    }
    // Direct reads on the pinned descriptor bypass any buffered stdin.
    let mut input = File::from(input.as_fd().try_clone_to_owned()?);
    let mut output = File::from(output.as_fd().try_clone_to_owned()?);
    foreground(&input, &output)?;
    render(&mut output)?;
    output.flush()?;
    tcdrain(&output)?;
    foreground(&input, &output)?;
    // Discard typeahead, including a partial line, before the challenge.
    tcflush(&input, QueueSelector::IFlush)?;
    let (verb, description) = action.prompt();
    let phrase = challenge(verb)?;
    write!(
        output,
        "\nType {phrase} to {description}, or press Enter to cancel.\n> "
    )?;
    output.flush()?;
    tcdrain(&output)?;
    foreground(&input, &output)?;

    // One canonical read. Never join a partial line ending in Ctrl-D to
    // a second response. Extra complete lines do not count as consent.
    let mut bytes = [0u8; 256];
    let n = input.read(&mut bytes)?;
    foreground(&input, &output)?;
    let queued = ioctl_fionread(&input)?;
    if queued != 0 || n == bytes.len() {
        tcflush(&input, QueueSelector::IFlush)?;
        return Ok(false);
    }
    Ok(exact(&bytes[..n], &phrase))
}

/// Only the original foreground terminal may receive private task output.
pub(super) fn display(render: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
    let input = io::stdin().lock();
    let output = io::stdout().lock();
    let input = File::from(input.as_fd().try_clone_to_owned()?);
    let mut output = File::from(output.as_fd().try_clone_to_owned()?);
    foreground(&input, &output)?;
    render(&mut output)?;
    output.flush()?;
    tcdrain(&output)?;
    foreground(&input, &output)
}

fn unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "approval requires a foreground terminal",
    )
}

fn foreground(input: &File, output: &File) -> io::Result<()> {
    let a = fstat(input)?;
    let b = fstat(output)?;
    let group = getpgrp();
    let session = getsid(None)?;
    if (a.st_dev, a.st_ino, a.st_rdev) != (b.st_dev, b.st_ino, b.st_rdev)
        || tcgetpgrp(input)? != group
        || tcgetpgrp(output)? != group
        || tcgetsid(input)? != session
        || tcgetsid(output)? != session
    {
        return Err(unavailable());
    }
    let mode = tcgetattr(input)?;
    let required = LocalModes::ICANON | LocalModes::ISIG | LocalModes::ECHO | LocalModes::ECHOCTL;
    if !mode.local_modes.contains(required)
        || mode
            .local_modes
            .intersects(LocalModes::EXTPROC | LocalModes::FLUSHO)
        || mode
            .input_modes
            .intersects(InputModes::ISTRIP | InputModes::IGNCR | InputModes::INLCR)
        || !mode
            .output_modes
            .contains(OutputModes::OPOST | OutputModes::ONLCR)
    {
        return Err(unavailable());
    }
    Ok(())
}

fn challenge(verb: &str) -> io::Result<String> {
    let flags =
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let mut source = File::from(open("/dev/urandom", flags, Mode::empty())?);
    if FileType::from_raw_mode(fstat(&source)?.st_mode) != FileType::CharacterDevice {
        return Err(unavailable());
    }
    let mut bytes = [0; 4];
    source.read_exact(&mut bytes)?;
    Ok(format!("{verb} {:08x}", u32::from_be_bytes(bytes)))
}

fn exact(line: &[u8], phrase: &str) -> bool {
    line.strip_suffix(b"\n") == Some(phrase.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_foreground_prompt_requires_a_fresh_response() {
        const CHILD: &str = "SLINGY_TEST_TERMINAL_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let decision = confirm(Action::Init, |out| writeln!(out, "Fixture review"));
            std::process::exit(match decision {
                Ok(true) => 41,
                Ok(false) => 42,
                Err(_) => 43,
            });
        }

        // Python provides forkpty on both hosts. Only this test runs in
        // each new terminal. The child has no setup operation to approve.
        let script = r#"
import errno, os, re, signal, subprocess, sys, termios

argv = [sys.argv[1], sys.argv[2], '--exact']
env = {sys.argv[3]: '1'}
piped = subprocess.run(argv, env=env, input=b'yes\n', capture_output=True, timeout=10)
assert piped.returncode == 43 and b'Fixture review' not in piped.stdout

def timeout(*_):
    raise TimeoutError(f"no terminal response during {case}")

signal.signal(signal.SIGALRM, timeout)
for case, expected in [('stale', 41), ('blank', 42), ('extra', 42), ('noecho', 43)]:
    gate, release = os.pipe()
    pid, terminal = os.forkpty()
    if pid == 0:
        os.close(release)
        os.read(gate, 1)
        if case == 'noecho':
            mode = termios.tcgetattr(0)
            mode[3] &= ~termios.ECHO
            termios.tcsetattr(0, termios.TCSANOW, mode)
        os.execve(argv[0], argv, env)

    os.close(gate)
    signal.alarm(10)
    try:
        if case == 'stale':
            os.write(terminal, b'old response\n')
        os.close(release)
        if case != 'noecho':
            data = b''
            while not data.endswith(b'> '):
                chunk = os.read(terminal, 1024)
                assert chunk and len(data) < 4096, (case, data)
                data += chunk
            match = re.search(rb'Fixture review.*Type (init [0-9a-f]{8}) ', data, re.S)
            assert match, (case, data)
            answer = match.group(1)
            if case == 'blank':
                answer = b''
            elif case == 'extra':
                answer += b' extra'
            os.write(terminal, answer + b'\n')
        # Keep acting as the terminal until it closes. The child can
        # block on exit while echoed input or test output is still queued.
        try:
            while os.read(terminal, 1024):
                pass
        except OSError as error:
            if error.errno != errno.EIO:  # Linux reports slave closure as EIO.
                raise
        _, status = os.waitpid(pid, 0)
        pid = None
        assert os.waitstatus_to_exitcode(status) == expected, (case, status)
    finally:
        signal.alarm(0)
        if pid is not None:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(terminal)
"#;
        let result = std::process::Command::new("/usr/bin/python3")
            .env_clear()
            .args(["-I", "-S", "-c", script])
            .arg(std::env::current_exe().unwrap())
            .arg("consent::tests::the_foreground_prompt_requires_a_fresh_response")
            .arg(CHILD)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }

    #[test]
    fn only_the_single_complete_current_answer_counts() {
        let phrase = "init abc12345";
        assert!(exact(b"init abc12345\n", phrase));
        for line in [
            &b""[..],
            b"\n",
            b"y\n",
            b"yes\n",
            b"init\n",
            b"init abc12344\n",
            b"init ABC12345\n",
            b" init abc12345\n",
            b"init abc12345 \n",
            b"init abc12345",
            b"init abc12345\r\n",
            b"init abc12345\nnext\n",
            b"init abc12345\0\n",
            b"init abc12345\x1b[2J\n",
            b"init abc12345\xff\n",
        ] {
            assert!(!exact(line, phrase));
        }
    }

    #[test]
    fn a_challenge_uses_only_literal_ascii_and_eight_hex_digits() {
        for action in [
            Action::Init,
            Action::Adopt,
            Action::Review,
            Action::Install,
            Action::Register,
        ] {
            let (verb, _) = action.prompt();
            let phrase = challenge(verb).unwrap();
            let digits = phrase
                .strip_prefix(verb)
                .unwrap()
                .strip_prefix(' ')
                .unwrap();
            assert_eq!(digits.len(), 8);
            assert!(
                digits
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
        }
    }
}

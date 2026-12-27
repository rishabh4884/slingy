//! Exercise the installed binary with its own controlling terminal. No real
//! account, registration, script execution or terminal setting changes.
use std::process::Command;

#[test]
fn dashboard_requires_a_foreground_and_preserves_passive_usage() {
    let run = |args: &[&str], expected| {
        let result = Command::new(env!("CARGO_BIN_EXE_slingy"))
            .env_clear()
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(expected), "{result:?}");
        result
    };
    let help = run(&[], 0);
    assert_eq!(help.stdout, run(&["dashboard", "--help"], 0).stdout);
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("slingy dashboard")
    );
    let piped = run(&["dashboard"], 4);
    assert!(piped.stdout.is_empty());
    assert!(
        String::from_utf8(piped.stderr)
            .unwrap()
            .contains("foreground terminal")
    );
    for flag in [
        "--non-interactive",
        "--preview",
        "--version",
        "dashboard",
        "run",
    ] {
        run(&["dashboard", flag], 2);
    }
    for args in [
        &["dashboard", "--json"][..],
        &["dashboard", "private_canary", "--json"],
    ] {
        let output = run(args, 2);
        assert!(output.stderr.is_empty());
        let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(error["action"], "dashboard");
        assert_eq!(error["outcome"], "error");
        assert_eq!(error["changed"], false);
        assert_eq!(error["verified"], false);
        assert!(!error.to_string().contains("private_canary"));
    }
}

#[test]
fn navigate_private_views_in_an_isolated_terminal() {
    let script = r#"
import errno, fcntl, os, signal, struct, sys, tempfile, termios
from pathlib import Path

def timeout(*_):
    raise TimeoutError("dashboard did not respond")

def read_screen(key=None):
    if key is not None:
        os.write(fd, key + b'\n')
    data = b''
    while not data.endswith(b'> '):
        block = os.read(fd, 4096)
        assert block and len(data) < 16384, data
        data += block
    assert b'\x1b' not in data and b'\xe2\x80\xae' not in data, data
    return data

def menu(key=None):
    data = read_screen(key)
    assert b'Project dashboard' in data and b'Key + Enter' in data, data
    assert b'private_canary' not in data and b'Active H' not in data, data
    return data

def finish(key, code):
    os.write(fd, key)
    data = b''
    try:
        while True:
            block = os.read(fd, 4096)
            if not block:
                break
            data += block
    except OSError as error:
        if error.errno != errno.EIO:
            raise
    _, status = os.waitpid(pid, 0)
    assert os.waitstatus_to_exitcode(status) == code, (data, status)
    return data

signal.signal(signal.SIGALRM, timeout)
with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    root = home / 'test\x1b[2J\nfolder'
    root.mkdir(mode=0o700)
    env = dict(HOME=str(home), PATH=str(root), NO_COLOR='1', TERM='xterm')
    source = root / '.slingy'
    original = b'''slingy 1
project "private_canary"
runtime py { using "cpython" version "3" }
task main { run @py "job.py" }
check answer {
    for @main
    expect metric "stdout.number" { minimum 42 maximum 42 }
    timeout 10s
}
'''
    source.write_bytes(original)
    (root / 'job.py').write_text("open('executed', 'w').close()\nprint(42)\n")
    for command in ['slingy', 'python3', 'sh']:
        trap = root / command
        trap.write_bytes(b'#!/bin/sh\n: > executed\n')
        trap.chmod(0o700)
    before = {p.name: p.read_bytes() for p in root.iterdir()}
    for case in ['views', 'leave', 'moved']:
        pid, fd = os.forkpty()
        if pid == 0:
            os.chdir(root)
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 86, 0, 0))
            if case == 'leave':
                env['GIT_DIR'] = 'blocked'
            os.execve(sys.argv[1], [sys.argv[1], 'dashboard'], env)
        signal.alarm(12)
        try:
            first = menu()
            assert b'\\x1b[2J\\nfolder' in first and b'.slingy present' in first, first
            assert b'Registration and checkpoint unavailable' in first, first
            if case == 'leave':
                data = read_screen(b'A')
                assert b'Exit 5' in data, data
                assert b'Git settings may redirect' in data, data
                menu(b'b')
                finish(b'q\n', 0)
            elif case == 'moved':
                root = root.rename(home / 'moved')
                assert b'Project folder changed' in finish(b'd\n', 3)
            else:
                for bad in [b'dashboard', b'run', b'!sh', b'R', b'c', b'p;run', b'd'*75, b'd\nq']:
                    assert b'Choose a listed key' in menu(bad)
                for key, expected in [(b'?', b'Each approval'), (b't', b'declarations'),
                                      (b's', b'Inspect'), (b'v', b'Validate'),
                                      (b'p', b'Python preview'), (b'i', b'Setup preview'),
                                      (b'h', b'Exit')]:
                    detail = read_screen(key)
                    assert expected in detail and b'[b] Back' in detail, detail
                    menu(b'b')
                source.write_bytes(b'# \x1b[2J \xe2\x80\xae private_canary\n' + original + b'# data\n'*40)
                view = read_screen(b'd')
                assert b'private_canary' in view and b'Page 1 of' in view, view
                assert b'Page 2 of' in read_screen(b'n')
                assert b'Page 1 of' in read_screen(b'p')
                source.write_bytes(original)
                menu(b'b')
                finish(b'q\n', 0)
        finally:
            signal.alarm(0)
            os.close(fd)
            try:
                if os.waitpid(pid, os.WNOHANG)[0] == 0:
                    os.kill(pid, signal.SIGKILL)
                    os.waitpid(pid, 0)
            except ChildProcessError:
                pass
    assert {p.name: p.read_bytes() for p in root.iterdir()} == before
    assert list(home.iterdir()) == [root]
"#;
    let result = Command::new("/usr/bin/python3")
        .env_clear()
        .args(["-I", "-S", "-c", script])
        .arg(env!("CARGO_BIN_EXE_slingy"))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

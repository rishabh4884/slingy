//! Actual terminal behaviour, including escapes supplied by the project.
use std::process::Command;

#[test]
fn show_only_emits_its_own_styles_and_respects_plain_output_preferences() {
    let script = r#"
import os, pty, re, select, subprocess, sys, tempfile
from pathlib import Path

def render(root, args=(), **env):
    master, slave = pty.openpty()
    try:
        p = subprocess.run([sys.argv[1], 'show', *args], cwd=root, env=env,
                           stdin=subprocess.DEVNULL, stdout=slave, stderr=subprocess.PIPE, timeout=10)
        assert p.returncode == 0 and not p.stderr, (p.returncode, p.stderr)
        # Darwin can discard pending terminal output on last slave close.
        # The child has already exited and the fixture fits in one buffer.
        data = bytearray()
        while select.select([master], [], [], 0 if data else 1)[0]:
            chunk = os.read(master, 4096)
            assert chunk and len(data) < 4096
            data.extend(chunk)
        return data.replace(b'\r\n', b'\n')
    finally:
        os.close(slave)
        os.close(master)

with tempfile.TemporaryDirectory() as root:
    text = b'slingy 1 project "fixture" # \x1b]0;unsafe\x07\ntask job { run @py "x.py" }\n'
    Path(root, '.slingy').write_bytes(text)
    colour = render(root, TERM='xterm-256color')
    plain = render(root, TERM='xterm', NO_COLOR='1')
    assert b'\x1b[' in colour and b'\x1b' not in plain and b'\x07' not in plain
    assert re.sub(rb'\x1b\[[0-9;]+m', b'', colour) == plain
    assert render(root, TERM='dumb') == plain
    assert render(root, ['--raw'], TERM='xterm') == plain
    assert subprocess.check_output([sys.argv[1], 'show', '--raw'], cwd=root) == text
"#;
    let result = Command::new("/usr/bin/python3")
        .env_clear()
        .args(["-I", "-S", "-c", script])
        .arg(env!("CARGO_BIN_EXE_slingy"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

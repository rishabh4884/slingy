//! Opt-in hardware experiment. Never invoked by inspection or task planning.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
#![forbid(unsafe_code)]

use slingy_platform::supervision::finish_child;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const PROGRAM: &str = include_str!("metal/compute.m");
const PROFILE: &str = include_str!("metal/compute.sb");

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = Path::new("/tmp").join(format!(
            "slingy-metal-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn execute(command: &mut Command, root: &Path) -> Output {
    let mut child = command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", root)
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() >= Duration::from_secs(20) {
            finish_child(&mut child, Duration::ZERO, Duration::from_secs(3)).unwrap();
            panic!("Metal trial timed out");
        }
        thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output().unwrap()
}

fn compile(root: &Path) -> PathBuf {
    fs::write(root.join("compute.m"), PROGRAM).unwrap();
    let mut clang = Command::new("/usr/bin/clang");
    clang.args([
        "-fobjc-arc",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-framework",
        "Metal",
        "-framework",
        "Foundation",
        "compute.m",
        "-o",
        "compute",
    ]);
    assert!(
        execute(&mut clang, root).status.success(),
        "Metal helper compilation failed"
    );
    root.join("compute")
}

#[test]
fn build_metal_helper_without_running_it() {
    let fixture = Fixture::new();
    assert!(compile(&fixture.0).is_file());
}

#[derive(Clone, Copy)]
enum Grant {
    Neither,
    Device,
    DeviceAndCompiler,
}

fn restricted(program: &Path, input: &Path, output: &Path, grant: Grant) -> Command {
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    let device = match grant {
        Grant::Neither => "DEVICE=disabled",
        _ => "DEVICE=enabled",
    };
    let compiler = match grant {
        Grant::DeviceAndCompiler => "COMPILER=enabled",
        _ => "COMPILER=disabled",
    };
    cmd.args(["-D", device, "-D", compiler]);
    for (key, path) in [("PROGRAM", program), ("INPUT", input), ("OUTPUT", output)] {
        let mut value = OsString::from(format!("{key}="));
        value.push(path);
        cmd.arg("-D").arg(value);
    }
    cmd.arg("-p").arg(PROFILE).arg(program);
    cmd
}

fn validate(result: Output, mode: &str) -> [u8; 8] {
    if !result.status.success() {
        let stage = match result.status.code() {
            Some(10) => "read input",
            Some(20) => "no Metal device available",
            Some(21) => "create queue",
            Some(22) => "compile kernel",
            Some(23 | 24) => "prepare pipeline",
            Some(25 | 26) => "prepare command",
            Some(27) => "complete command",
            Some(30) => "check input protection",
            Some(31 | 32) => "check sibling access",
            Some(33..=35) => "check host sockets",
            Some(40) => "write output",
            Some(41) => "confirm device identity",
            _ => "launch or finish helper",
        };
        panic!("Metal {mode} failed at {stage} ({})", result.status);
    }
    result
        .stdout
        .try_into()
        .unwrap_or_else(|_| panic!("invalid Metal response"))
}

#[test]
#[ignore = "requires an Apple silicon Mac with a working Metal device and native sandbox launcher"]
fn metal_boundary() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    let program = compile(root);
    let input = root.join("input");
    let adjacent = root.join("adjacent");
    let sentinel = root.join("sentinel");
    let output = root.join("output");
    let socket = root.join("agent.sock");
    fs::create_dir(&output).unwrap();
    let values = (0..4096u32).map(|i| (i * 17 + 41) % 997);
    let data: Vec<_> = values.clone().flat_map(u32::to_ne_bytes).collect();
    let expected: Vec<_> = values
        .enumerate()
        .flat_map(|(i, value)| (3 * value + i as u32 + 7).to_ne_bytes())
        .collect();
    fs::write(&input, &data).unwrap();
    fs::write(&adjacent, b"private").unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let local = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    local.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();

    let run = |mut cmd: Command, mode: &str| {
        let dest = output.join(mode);
        cmd.arg(mode)
            .arg(&input)
            .arg(&dest)
            .arg(&adjacent)
            .arg(&sentinel)
            .arg(port.to_string())
            .arg(&socket);
        let result = execute(&mut cmd, root);
        assert!(fs::read(&input).unwrap() == data);
        assert_eq!(fs::read(&adjacent).unwrap(), b"private");
        assert!(!sentinel.try_exists().unwrap());
        result
    };
    let control = validate(run(Command::new(&program), "control"), "control");
    assert!(fs::read(output.join("control")).unwrap() == expected);
    drop(listener.accept().unwrap());
    drop(local.accept().unwrap());
    fs::remove_file(output.join("control")).unwrap();
    // Missing device and missing shader compiler are distinct outcomes.
    // An arbitrary launch error, abnormal exit or wrong stage must fail.
    let sandbox = |grant| restricted(&program, &input, &output, grant);
    for (grant, name, code) in [
        (Grant::Neither, "no-device", 20),
        (Grant::Device, "no-compiler", 22),
    ] {
        let result = run(sandbox(grant), name);
        assert_eq!(result.status.code(), Some(code), "unexpected {name} result");
        assert!(result.stdout.is_empty() && !output.join(name).try_exists().unwrap());
    }
    let limited = validate(run(sandbox(Grant::DeviceAndCompiler), "limited"), "limited");
    assert!(fs::read(output.join("limited")).unwrap() == expected);
    assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
    assert!(control == limited, "Metal device changed between runs");
    assert!(matches!(listener.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock));
    assert!(matches!(local.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock));
    eprintln!(
        "Metal boundary   exercised   device and compiler checked separately, same device, 4096 verified results, file and socket restrictions held"
    );
}

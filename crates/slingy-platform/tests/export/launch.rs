//! Fixed test profiles. The builder gets no project files. The Python job
//! sees one input, selected import sources and a fresh output directory.
//! In the split trial, the producer reads one extracted library and gets the
//! sample over stdin. Only the encoder sees the writable directory.
//! The two readers each get the resulting movie read-only.
use slingy_platform::supervision::finish_child;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

#[cfg(target_os = "macos")]
pub(super) const LAUNCHER: &str = "/usr/bin/sandbox-exec";
#[cfg(target_os = "linux")]
pub(super) const LAUNCHER: &str = "/usr/bin/bwrap";

pub(super) enum Role<'a> {
    Build(&'a Path),
    Producer {
        python: &'a Path,
        library: &'a Path,
    },
    Encoder(&'a Path),
    Export {
        python: &'a Path,
        encoder: Option<&'a Path>,
        wheel: &'a Path,
        shadow: bool,
    },
    Read(&'a Path),
    ReadStream(&'a Path),
}

#[cfg(target_os = "macos")]
pub(super) fn restricted(root: &Path, role: Role<'_>) -> Command {
    let mut cmd = Command::new(LAUNCHER);
    let mut profile = String::from(
        r#"
(version 1)
(deny default)
(import "dyld-support.sb")
(allow sysctl-read)
(allow file-read* file-map-executable (subpath "/usr/lib") (subpath "/System/Library"))
(allow file-read* (literal "/dev/null") (literal "/dev/urandom") (literal "/dev/random"))
"#,
    );
    let mut parameter = |key: &str, path: &Path| {
        cmd.arg("-D")
            .arg(format!("{key}={}", path.to_str().unwrap()));
    };
    if let Role::Build(python) | Role::Export { python, .. } | Role::Producer { python, .. } = &role
    {
        let framework = python
            .ancestors()
            .find(|p| p.ends_with("Python3.framework"))
            .unwrap();
        parameter("FRAMEWORK", framework);
        parameter("PYTHON", python);
        profile.push_str(
            r#"
(allow process-exec (literal (param "PYTHON")))
(allow file-read-metadata (path-ancestors (param "FRAMEWORK")))
(allow file-read* file-map-executable (subpath (param "FRAMEWORK")))
"#,
        );
    }
    if let Role::Producer { library, .. } = &role {
        parameter("LIBRARY", library);
        profile.push_str(
            r#"
(allow file-read-metadata (path-ancestors (param "LIBRARY")))
(allow file-read* (subpath (param "LIBRARY")))
"#,
        );
    }
    if let Role::Export { wheel, .. } = &role {
        parameter("WHEEL", wheel);
        parameter("INPUT", &root.join("sample.z"));
        profile.push_str(
            r#"
(allow file-read-metadata (path-ancestors (param "WHEEL")))
(allow file-read* (literal (param "WHEEL")))
(allow file-read-metadata (path-ancestors (param "INPUT")))
(allow file-read* (literal (param "INPUT")))
"#,
        );
    }
    if matches!(role, Role::Export { .. } | Role::Encoder(_)) {
        parameter("OUT", &root.join("out"));
        profile.push_str(
            r#"
(allow file-read* file-write* (subpath (param "OUT")))
"#,
        );
    }
    let executable = match role {
        Role::Build(python) | Role::Producer { python, .. } => python,
        Role::Encoder(tool) | Role::ReadStream(tool) => {
            super::homebrew::grant(&mut profile, &mut cmd, tool);
            tool
        }
        Role::Export {
            python,
            encoder,
            shadow,
            ..
        } => {
            parameter("APP", &root.join("app"));
            profile.push_str(
                r#"
(allow process-fork)
(allow file-read* (literal (param "APP")))
"#,
            );
            if shadow {
                parameter("LOCAL", &root.join("app/framelevels.py"));
                profile.push_str(
                    r#"
(allow file-read* (literal (param "LOCAL")))
"#,
                );
            }
            if let Some(tool) = encoder {
                super::homebrew::grant(&mut profile, &mut cmd, tool);
            }
            python
        }
        Role::Read(tool) => {
            parameter("MOVIE", &root.join(super::SUBJECT));
            profile.push_str(
                r#"
(allow file-read-metadata (path-ancestors (param "MOVIE")))
(allow file-read* (literal (param "MOVIE")))
"#,
            );
            super::homebrew::grant(&mut profile, &mut cmd, tool);
            tool
        }
    };
    cmd.arg("-p").arg(profile).arg(executable);
    cmd
}

#[cfg(target_os = "linux")]
pub(super) fn restricted(root: &Path, role: Role<'_>) -> Command {
    let mut cmd = Command::new(LAUNCHER);
    cmd.args([
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-net",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/usr/lib",
        "/usr/lib",
        "--ro-bind",
        "/lib",
        "/lib",
        "--ro-bind-try",
        "/lib64",
        "/lib64",
        "--dev",
        "/dev",
        "--chdir",
        "/",
    ]);
    // Ubuntu can route these two library names through its alternatives
    // directory. Grant just the resolved files, never the directory.
    let arch = std::env::consts::ARCH;
    for library in ["libblas", "liblapack"] {
        let alias = format!("/etc/alternatives/{library}.so.3-{arch}-linux-gnu");
        if let Ok(target) = Path::new(&alias).canonicalize() {
            assert!(target.starts_with("/usr/lib") && target.is_file());
            cmd.arg("--ro-bind").arg(target).arg(alias);
        }
    }
    if let Role::Producer { library, .. } = &role {
        cmd.arg("--ro-bind").arg(library).arg(library);
    }
    if let Role::Export { wheel, .. } = &role {
        cmd.arg("--ro-bind").arg(wheel).arg(wheel);
        let input = root.join("sample.z");
        cmd.arg("--ro-bind").arg(&input).arg(&input);
    }
    if matches!(role, Role::Export { .. } | Role::Encoder(_)) {
        let output = root.join("out");
        cmd.arg("--bind").arg(&output).arg(&output);
    }
    let executable = match role {
        Role::Build(python) | Role::Producer { python, .. } => {
            cmd.arg("--ro-bind").arg(python).arg("/usr/bin/python3");
            Path::new("/usr/bin/python3")
        }
        Role::Encoder(tool) => {
            cmd.arg("--ro-bind").arg(tool).arg("/usr/bin/ffmpeg");
            Path::new("/usr/bin/ffmpeg")
        }
        Role::Export {
            python,
            encoder,
            shadow,
            ..
        } => {
            if shadow {
                let local = root.join("app/framelevels.py");
                cmd.arg("--ro-bind").arg(&local).arg(&local);
            } else {
                cmd.arg("--dir").arg(root.join("app"));
            }
            if let Some(tool) = encoder {
                cmd.arg("--ro-bind").arg(tool).arg("/usr/bin/ffmpeg");
            }
            cmd.arg("--ro-bind").arg(python).arg("/usr/bin/python3");
            Path::new("/usr/bin/python3")
        }
        Role::Read(tool) | Role::ReadStream(tool) => {
            if matches!(role, Role::Read(_)) {
                let movie = root.join(super::SUBJECT);
                cmd.arg("--ro-bind").arg(&movie).arg(&movie);
            }
            cmd.arg("--ro-bind").arg(tool).arg(tool);
            tool
        }
    };
    cmd.arg("--").arg(executable);
    cmd
}

// Use a private file to keep output collection independent of pipe capacity.
// The test programs produce short, bounded reports. Never relay stderr or
// unexpected stdout to a developer terminal or CI.
pub(super) fn collect(cmd: Command, root: &Path, step: &str, exit: i32) -> String {
    collect_report(cmd, root, step, exit, Stdio::null())
}

pub(super) fn collect_reader(
    cmd: Command,
    root: &Path,
    step: &str,
    source: Option<&File>,
) -> String {
    let stdin = match source {
        Some(file) => {
            // The clone shares its offset with the original. Rewind for
            // each reader only after the previous reader has exited.
            let mut input = file.try_clone().unwrap();
            input.rewind().unwrap();
            Stdio::from(input)
        }
        None => Stdio::null(),
    };
    collect_report(cmd, root, step, 0, stdin)
}

fn collect_report(cmd: Command, root: &Path, step: &str, exit: i32, stdin: Stdio) -> String {
    String::from_utf8(capture(cmd, root, step, |code| code == exit, stdin))
        .unwrap_or_else(|_| panic!("invalid trial report"))
}

pub(super) fn collect_bytes(cmd: Command, root: &Path, step: &str, exit: i32) -> Vec<u8> {
    capture(cmd, root, step, |code| code == exit, Stdio::null())
}

// FFmpeg and FFprobe use different nonzero codes for a refused open.
// The caller must also verify the rejected path and the reason.
pub(super) fn expect_failure(cmd: Command, root: &Path, step: &str) {
    assert!(capture(cmd, root, step, |code| code != 0, Stdio::null()).is_empty());
}

fn capture(
    mut cmd: Command,
    root: &Path,
    step: &str,
    accept: impl FnOnce(i32) -> bool,
    stdin: Stdio,
) -> Vec<u8> {
    let mut log = File::create_new(root.join(step)).unwrap();
    let mut errors = File::create_new(root.join(format!("{step}.err"))).unwrap();
    let mut child = cmd
        .current_dir("/")
        .stdin(stdin)
        .stdout(log.try_clone().unwrap())
        .stderr(errors.try_clone().unwrap())
        .spawn()
        .expect("could not launch export trial");
    let done = finish_child(&mut child, Duration::from_secs(35), Duration::from_secs(3))
        .expect("export trial shutdown unconfirmed");
    assert!(!done.force_requested, "{step} exceeded its deadline");
    if !done.status.code().is_some_and(accept) {
        errors.rewind().unwrap();
        let mut text = String::new();
        let _ = errors.take(4096).read_to_string(&mut text);
        let reason = [
            "blocked by sandbox",
            "Library not loaded",
            "libblas.so",
            "liblapack.so",
            "error while loading shared libraries",
            "Unknown encoder",
            "Permission denied",
            "Operation not permitted",
            "TimeoutExpired",
            "CalledProcessError",
            "ModuleNotFoundError",
            "AssertionError",
            "ImportError",
        ]
        .into_iter()
        .find(|label| text.contains(label))
        .unwrap_or("unexpected exit");
        panic!("{step} failed ({}) {reason}", done.status);
    }
    log.rewind().unwrap();
    let mut bytes = Vec::new();
    log.take(16385).read_to_end(&mut bytes).unwrap();
    assert!(bytes.len() <= 16384, "excessive trial output");
    bytes
}

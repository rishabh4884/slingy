//! Fixed test profiles. The Python job sees one input and a fresh output
//! directory. The two readers each get the resulting movie read-only.
use slingy_platform::supervision::finish_child;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub(super) enum Role<'a> {
    Export {
        python: &'a Path,
        encoder: Option<&'a Path>,
    },
    Read(&'a Path),
}

#[cfg(target_os = "macos")]
pub(super) fn restricted(root: &Path, role: Role<'_>) -> Command {
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    let mut profile = String::from(
        r#"
(version 1)
(deny default)
(import "dyld-support.sb")
(allow sysctl-read)
(allow file-read* file-map-executable (subpath "/usr/lib") (subpath "/System/Library"))
(allow file-read* (literal "/dev/null") (literal "/dev/urandom") (literal "/dev/random"))
(allow file-read-metadata (path-ancestors (param "INPUT")))
(allow file-read* (literal (param "INPUT")))
"#,
    );
    let (executable, input) = match role {
        Role::Export { python, encoder } => {
            let framework = python
                .ancestors()
                .find(|p| p.ends_with("Python3.framework"))
                .unwrap();
            for (key, path) in [
                ("FRAMEWORK", framework),
                ("PYTHON", python),
                ("OUT", &root.join("out")),
            ] {
                cmd.arg("-D")
                    .arg(format!("{key}={}", path.to_str().unwrap()));
            }
            profile.push_str(
                r#"
(allow process-fork)
(allow process-exec (literal (param "PYTHON")))
(allow file-read-metadata (path-ancestors (param "FRAMEWORK")))
(allow file-read* file-map-executable (subpath (param "FRAMEWORK")))
(allow file-read* file-write* (subpath (param "OUT")))
"#,
            );
            if let Some(tool) = encoder {
                super::homebrew::grant(&mut profile, &mut cmd, tool);
            }
            (python, "sample.z")
        }
        Role::Read(tool) => {
            super::homebrew::grant(&mut profile, &mut cmd, tool);
            (tool, super::SUBJECT)
        }
    };
    cmd.arg("-D")
        .arg(format!("INPUT={}", root.join(input).to_str().unwrap()));
    cmd.arg("-p").arg(profile).arg(executable);
    cmd
}

#[cfg(target_os = "linux")]
pub(super) fn restricted(root: &Path, role: Role<'_>) -> Command {
    let mut cmd = Command::new("/usr/bin/bwrap");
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
    let executable = match role {
        Role::Export { python, encoder } => {
            if let Some(tool) = encoder {
                cmd.arg("--ro-bind").arg(tool).arg("/usr/bin/ffmpeg");
            }
            let input = root.join("sample.z");
            let output = root.join("out");
            cmd.arg("--ro-bind")
                .arg(&input)
                .arg(&input)
                .arg("--bind")
                .arg(&output)
                .arg(&output)
                .arg("--ro-bind")
                .arg(python)
                .arg("/usr/bin/python3");
            Path::new("/usr/bin/python3")
        }
        Role::Read(tool) => {
            let movie = root.join(super::SUBJECT);
            cmd.arg("--ro-bind")
                .arg(&movie)
                .arg(&movie)
                .arg("--ro-bind")
                .arg(tool)
                .arg(tool);
            tool
        }
    };
    cmd.arg("--").arg(executable);
    cmd
}

// Use a private file to keep output collection independent of pipe capacity.
// The test programs produce short, bounded reports. Never relay stderr or
// unexpected stdout to a developer terminal or CI.
pub(super) fn collect(mut cmd: Command, root: &Path, step: &str, exit: i32) -> String {
    let mut log = File::create_new(root.join(step)).unwrap();
    let mut errors = File::create_new(root.join(format!("{step}.err"))).unwrap();
    let mut child = cmd
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(errors.try_clone().unwrap())
        .spawn()
        .expect("could not launch export trial");
    let done = finish_child(&mut child, Duration::from_secs(35), Duration::from_secs(3))
        .expect("export trial shutdown unconfirmed");
    assert!(!done.force_requested, "{step} exceeded its deadline");
    if done.status.code() != Some(exit) {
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
        ]
        .into_iter()
        .find(|label| text.contains(label))
        .unwrap_or("unexpected exit");
        panic!("{step} failed ({}) {reason}", done.status);
    }
    log.rewind().unwrap();
    let mut text = String::new();
    log.take(16385).read_to_string(&mut text).unwrap();
    assert!(text.len() <= 16384, "excessive trial output");
    text
}

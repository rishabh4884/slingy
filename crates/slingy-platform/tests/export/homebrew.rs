//! The opt-in trial assumes a trusted, idle Homebrew installation. Follow
//! linked libraries only, never an entire Homebrew prefix or a search path.
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use slingy_platform::supervision::finish_child;
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const PREFIX: &str = "/opt/homebrew/";
const LIMIT: usize = 128;

fn parts(path: &str) -> Vec<&str> {
    let suffix = path
        .strip_prefix(PREFIX)
        .expect("unsupported Homebrew prefix");
    assert!(suffix.len() <= 256);
    let fields: Vec<_> = suffix.split('/').collect();
    for part in &fields {
        assert!(!matches!(*part, "" | "." | ".."));
        assert!(
            part.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-+.@".contains(&b))
        );
    }
    fields
}

fn formula(path: &str, alias: bool) -> &str {
    let fields = parts(path);
    let (package, name) = match fields.as_slice() {
        ["Cellar", package, _, "lib", name] => (*package, *name),
        ["opt", package, "lib", name] if alias => (*package, *name),
        _ => panic!("unsupported library layout"),
    };
    assert!(name.ends_with(".dylib"), "expected a dynamic library");
    package
}

// Read through EOF even after otool exits. Its last records can still be
// buffered in the pipe. A worker retaining the pipe cannot extend the scan.
fn drain(mut pipe: impl Read + AsFd, deadline: Instant) -> io::Result<Vec<u8>> {
    const MAX_BYTES: usize = 512 * 1024;
    fcntl_setfl(&pipe, fcntl_getfl(&pipe)? | OFlags::NONBLOCK)?;
    let mut data = Vec::new();
    let mut buf = [0; 8192];
    while Instant::now() < deadline {
        match pipe.read(&mut buf) {
            Ok(0) => return Ok(data),
            Ok(n) if data.len() + n <= MAX_BYTES => data.extend_from_slice(&buf[..n]),
            Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

#[test]
fn a_finished_writer_leaves_data_and_an_open_writer_cannot_stall_the_scan() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let (reader, mut writer) = UnixStream::pair().unwrap();
    writer.write_all(b"final line").unwrap();
    drop(writer);
    let bytes = drain(reader, Instant::now() + Duration::from_secs(1)).unwrap();
    assert_eq!(bytes, b"final line");

    let (reader, _writer) = UnixStream::pair().unwrap();
    let err = drain(reader, Instant::now() + Duration::from_millis(10)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
}

// Inspect one layer at a time. Ignore system libraries already covered by
// the base profile. Refuse unresolved loader tokens or an unexpected layout.
fn linked(files: &[PathBuf], deadline: Instant) -> BTreeSet<PathBuf> {
    assert!(Instant::now() < deadline, "library scan timed out");
    let mut child = Command::new("/usr/bin/otool")
        .env_clear()
        .current_dir("/")
        .arg("-L")
        .args(files)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("cannot start otool");
    let result = drain(child.stdout.take().unwrap(), deadline);
    let grace = if result.is_ok() {
        deadline.saturating_duration_since(Instant::now())
    } else {
        Duration::ZERO
    };
    let exit = finish_child(&mut child, grace, Duration::from_secs(1))
        .expect("otool shutdown unconfirmed");
    let data = result.expect("could not read bounded otool output");
    assert!(
        !exit.force_requested && exit.status.success(),
        "otool failed or timed out"
    );
    let text = std::str::from_utf8(&data).expect("invalid otool output");
    let mut links = BTreeSet::new();
    for line in text.lines().filter(|s| s.starts_with('\t')) {
        let (name, _) = line
            .trim_start()
            .split_once(" (compatibility version ")
            .expect("unexpected library record");
        if !name.starts_with("/System/Library/") && !name.starts_with("/usr/lib/") {
            links.insert(PathBuf::from(name));
            assert!(links.len() <= LIMIT, "too many linked libraries");
        }
    }
    links
}

pub(super) fn grant(profile: &mut String, cmd: &mut Command, executable: &Path) {
    // Seven seconds shared by every layer, plus one to confirm forced exit.
    let deadline = Instant::now() + Duration::from_secs(7);
    let fields = parts(executable.to_str().unwrap());
    let ["Cellar", "ffmpeg", _, "bin", name @ ("ffmpeg" | "ffprobe")] = fields.as_slice() else {
        panic!("unsupported encoder layout");
    };
    let alias = Path::new(PREFIX).join("bin").join(name);
    assert!(executable.is_file() && alias.canonicalize().unwrap() == executable);
    let mut names = BTreeSet::from([alias]);
    let mut mapped = BTreeSet::from([executable.to_owned()]);
    let mut pending = vec![executable.to_owned()];
    while !pending.is_empty() {
        let links = linked(&pending, deadline);
        pending.clear();
        for link in links {
            assert!(Instant::now() < deadline, "library scan timed out");
            let owner = formula(link.to_str().unwrap(), true);
            let file = link.canonicalize().expect("missing linked library");
            assert!(file.is_file() && formula(file.to_str().unwrap(), false) == owner);
            // A versioned dylib can itself be a symlink below the opt alias.
            // The loader traverses this intermediate name in the Cellar.
            let intermediate = file.with_file_name(link.file_name().unwrap());
            assert!(intermediate.canonicalize().unwrap() == file);
            names.insert(intermediate);
            names.insert(link);
            if mapped.insert(file.clone()) {
                pending.push(file);
            }
            assert!(mapped.len() <= LIMIT && names.len() <= LIMIT * 2);
        }
    }
    assert!(Instant::now() < deadline, "library scan timed out");
    names.extend(mapped.iter().cloned());
    for (index, path) in names.iter().enumerate() {
        // Only generated parameter names enter the profile source.
        let key = format!("BREW{index}");
        cmd.arg("-D")
            .arg(format!("{key}={}", path.to_str().unwrap()));
        let arg = format!("(param \"{key}\")");
        profile.push_str(&format!(
            "\n(allow file-read-metadata (path-ancestors {arg}))"
        ));
        profile.push_str(&format!("\n(allow file-read* (literal {arg}))"));
        if mapped.contains(path) {
            profile.push_str(&format!("\n(allow file-map-executable (literal {arg}))"));
        }
        if path == executable {
            profile.push_str(&format!("\n(allow process-exec (literal {arg}))"));
        }
    }
}

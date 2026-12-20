//! The opt-in trial assumes a trusted, idle Homebrew installation. Follow
//! linked libraries only, never an entire Homebrew prefix or a search path.
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

// Inspect one layer at a time. Ignore system libraries already covered by
// the base profile. Refuse unresolved loader tokens or an unexpected layout.
fn linked(files: &[PathBuf]) -> BTreeSet<PathBuf> {
    const MAX_BYTES: u64 = 512 * 1024;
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
    let mut text = String::new();
    let result = child
        .stdout
        .take()
        .unwrap()
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text);
    if result.is_err() || text.len() as u64 > MAX_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        panic!("invalid or excessive otool output");
    }
    assert!(child.wait().unwrap().success(), "otool failed");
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
        let links = linked(&pending);
        pending.clear();
        for link in links {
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

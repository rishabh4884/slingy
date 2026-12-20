#[cfg(target_os = "macos")]
use std::path::Path;
use std::path::PathBuf;

// Use only the system Python, never a binary found via the checkout or PATH.
#[cfg(target_os = "macos")]
pub(super) fn interpreter() -> Option<PathBuf> {
    [
        "/Library/Developer/CommandLineTools",
        "/Applications/Xcode.app/Contents/Developer",
    ]
    .into_iter()
    .find_map(|developer| {
        let framework = Path::new(developer)
            .join("Library/Frameworks/Python3.framework")
            .canonicalize()
            .ok()?;
        let binary = framework
            .join("Versions/Current/Resources/Python.app/Contents/MacOS/Python")
            .canonicalize()
            .ok()?;
        (binary.starts_with(&framework) && binary.is_file()).then_some(binary)
    })
}

#[cfg(target_os = "linux")]
pub(super) fn interpreter() -> Option<PathBuf> {
    Path::new("/usr/bin/python3").canonicalize().ok()
}

// In a dedicated non-root interpreter only. Preserve the restriction
// across exec, before importing anything from a fixture. All arguments
// come from the fixed trial harness, never from project files.
#[cfg(target_os = "macos")]
pub(super) const LIMIT_AND_EXEC: &str = r#"
import os, resource, sys
assert os.getuid() != 0 and os.geteuid() == os.getuid()
python, script, *args = sys.argv[1:]
resource.setrlimit(resource.RLIMIT_NPROC, (0, 0))
os.execve(python, [python, '-I', '-S', '-B', '-c', script, *args], {})
"#;

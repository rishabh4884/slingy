//! Trusted disposable fixtures only. Never run against a developer's project.
use slingy_core::git::ObjectFormat;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub(super) fn init(repo: &Path, format: ObjectFormat) {
    // Refuse to reuse any Git state. Keep HOME private to this one fixture,
    // even when the repository itself is directly under the temp directory.
    assert!(repo.is_absolute());
    fs::create_dir(repo.join(".git")).unwrap();
    fs::create_dir(repo.join(".git/home")).unwrap();
    git(
        repo,
        &[
            "init",
            "--quiet",
            "--template=",
            "--initial-branch=main",
            match format {
                ObjectFormat::Sha1 => "--object-format=sha1",
                ObjectFormat::Sha256 => "--object-format=sha256",
            },
        ],
    );
}

pub(super) fn feed(repo: &Path, args: &[&str], data: &[u8]) -> Vec<u8> {
    // Small, fixed inputs. No inherited repository, credentials, user
    // configuration, template hooks, transport or external filter setup.
    let mut child = Command::new("/usr/bin/git")
        .current_dir(repo)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", repo.join(".git/home"))
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CEILING_DIRECTORIES", repo.parent().unwrap())
        .env("GIT_DIR", repo.join(".git"))
        .env("GIT_WORK_TREE", repo)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.filemode=true",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the Git trial requires /usr/bin/git");
    child.stdin.take().unwrap().write_all(data).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

pub(super) fn git(repo: &Path, args: &[&str]) -> Vec<u8> {
    feed(repo, args, &[])
}

//! Resolve only a detached HEAD or a single local branch. Never follow an
//! arbitrary Git reference or read config. Check packed refs even when the
//! current tip is loose, since they may contain replacement refs.
use crate::{Entry, Project, ReadError};

mod packed;

const MAX_HEAD: usize = 1024;
const MAX_TIP: usize = 65;

pub(super) fn resolve(git: &Project) -> Result<Option<String>, ReadError> {
    quiet(git)?;
    let head = git.read("HEAD", MAX_HEAD)?.ok_or(ReadError::Blocked)?;
    let line = line(&head);
    let tip = match line.strip_prefix("ref: ") {
        Some(name) => branch(git, name)?,
        None => packed::resolve(git, None, Some(object_id(line)?))?,
    };
    quiet(git)?;
    Ok(tip)
}

fn quiet(git: &Project) -> Result<(), ReadError> {
    // A readable packed tip alone cannot establish a repository. Git
    // still requires both directories, including for detached HEADs.
    if git.probe("refs")? != Some(Entry::Directory)
        || git.probe("objects")? != Some(Entry::Directory)
    {
        return Err(ReadError::Blocked);
    }
    for name in [
        "HEAD.lock",
        "packed-refs.lock",
        "reftable",
        "commondir",
        "gitdir",
    ] {
        if git.probe(name)?.is_some() {
            return Err(ReadError::Blocked);
        }
    }
    Ok(())
}

fn line(value: &str) -> &str {
    value.strip_suffix('\n').unwrap_or(value)
}

fn object_id(value: &str) -> Result<&str, ReadError> {
    if !matches!(value.len(), 40 | 64)
        || !value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        || value.bytes().all(|b| b == b'0')
    {
        return Err(ReadError::Blocked);
    }
    Ok(value)
}

fn supported(short: &str) -> bool {
    !short.starts_with('-')
        && !short.contains("..")
        && short.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !part.to_ascii_lowercase().ends_with(".lock")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b))
        })
}

fn branch(git: &Project, name: &str) -> Result<Option<String>, ReadError> {
    // Accept a deliberately narrow subset before using any project-supplied
    // bytes as a path. Project::read also pins parents and refuses links.
    let short = name.strip_prefix("refs/heads/").ok_or(ReadError::Blocked)?;
    if !supported(short) {
        return Err(ReadError::Blocked);
    }
    let lock = format!("{name}.lock");
    if git.probe(&lock)?.is_some() {
        return Err(ReadError::Blocked);
    }
    let loose = git.read(name, MAX_TIP)?;
    let id = loose.as_deref().map(line).map(object_id).transpose()?;
    let tip = packed::resolve(git, Some(name), id)?;
    // Only a repository with no packed table and no indication of a
    // previous tip qualifies for the unborn branch case.
    if tip.is_none()
        && (git.probe("logs/HEAD")?.is_some()
            || git.probe(&format!("logs/{name}"))?.is_some()
            || git.probe("refs/heads")? != Some(Entry::Directory))
    {
        return Err(ReadError::Blocked);
    }
    if git.probe(&lock)?.is_some() {
        return Err(ReadError::Changed);
    }
    Ok(tip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_git::{git, init};
    use crate::tests::Fixture;
    use slingy_core::git::ObjectFormat;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn unborn_nested_branch_and_detached_head_match_git() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let fixture = Fixture::new();
            let repo = &fixture.0;
            init(repo, format);
            let metadata = Project::open(&repo.join(".git")).unwrap();
            assert_eq!(resolve(&metadata), Ok(None));
            git(
                repo,
                &["symbolic-ref", "HEAD", "refs/heads/work/first-pass"],
            );
            assert_eq!(resolve(&metadata), Ok(None));
            git(repo, &["commit", "--quiet", "--allow-empty", "-m", "first"]);
            let tip = String::from_utf8(git(repo, &["rev-parse", "HEAD"])).unwrap();
            let expected = Some(tip.trim_end().to_owned());
            assert_eq!(resolve(&metadata).unwrap(), expected);
            git(repo, &["pack-refs", "--all", "--prune"]);
            assert_eq!(resolve(&metadata).unwrap(), expected);
            git(repo, &["checkout", "--quiet", "--detach", "HEAD"]);
            assert_eq!(resolve(&metadata).unwrap(), expected);
        }
    }

    #[test]
    fn no_redirects_chains_invalid_ids_or_ambiguous_branches() {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, ObjectFormat::Sha1);
        let dir = repo.join(".git");
        let metadata = Project::open(&dir).unwrap();
        let head = dir.join("HEAD");
        let original = fs::read(&head).unwrap();
        fs::remove_file(&head).unwrap();
        assert!(resolve(&metadata).is_err());
        symlink("config", &head).unwrap();
        assert!(resolve(&metadata).is_err());
        fs::remove_file(&head).unwrap();
        for bad in [
            "",
            "ref: refs/tags/main",
            "ref: refs/heads/",
            "ref: refs/heads/../config",
            "ref: refs/heads/.hidden",
            "ref: refs/heads/foo.lock/x",
            "ref: refs/heads/a..b",
            "ref: refs/heads/a//b",
            "ref: refs/heads/name\nmore",
            "ref: refs/heads/a@{b",
            "ref: refs/heads/a\\b",
            "ref: refs/heads/a b",
            "ref: refs/heads//x",
            &"0".repeat(40),
            &"Z".repeat(40),
            &"a".repeat(41),
            &"b".repeat(MAX_HEAD + 1),
        ] {
            fs::write(&head, bad).unwrap();
            assert!(resolve(&metadata).is_err());
        }
        fs::write(&head, original).unwrap();
        let main = dir.join("refs/heads/main");
        for bad in [
            "ref: refs/heads/other",
            &"F".repeat(40),
            &"a".repeat(MAX_TIP + 1),
        ] {
            fs::write(&main, bad).unwrap();
            assert!(resolve(&metadata).is_err());
        }
        fs::remove_file(&main).unwrap();
        symlink("../../config", &main).unwrap();
        assert!(resolve(&metadata).is_err());
    }

    #[test]
    fn a_missing_tip_requires_quiet_intact_loose_storage() {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, ObjectFormat::Sha1);
        let dir = repo.join(".git");
        let metadata = Project::open(&dir).unwrap();
        for name in [
            "HEAD.lock",
            "refs/heads/main.lock",
            "packed-refs.lock",
            "packed-refs",
            "commondir",
            "gitdir",
        ] {
            fs::write(dir.join(name), b"private").unwrap();
            assert!(resolve(&metadata).is_err());
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::create_dir(dir.join("reftable")).unwrap();
        assert!(resolve(&metadata).is_err());
        fs::remove_dir(dir.join("reftable")).unwrap();
        for name in ["objects", "refs/heads"] {
            fs::rename(dir.join(name), dir.join("away")).unwrap();
            assert!(resolve(&metadata).is_err());
            fs::rename(dir.join("away"), dir.join(name)).unwrap();
        }
        assert_eq!(resolve(&metadata), Ok(None));
    }
}

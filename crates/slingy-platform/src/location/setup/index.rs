//! A working-tree deletion can leave a staged definition behind. A staged
//! deletion can leave it in HEAD. Only approved setup checks both. Require
//! an ordinary repository without Git overrides. No Git write lock is taken.
use super::Issue;
use crate::{Project, ProjectLocation, ReadError, check_unchanged, directory};
use rustix::fs::fstat;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;

mod objects;
mod refs;

const MAX_INDEX: u64 = 16 * 1024 * 1024;
const MAX_ENTRIES: u32 = 100_000;

#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod pack_tests;

/// Names only. The controller must still rule out redirects in Git config
/// and command-line overrides used by another process. Never enumerate the
/// environment, open supplied paths or inspect injected configuration values.
pub fn git_overrides() -> impl Iterator<Item = &'static str> {
    [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_REPLACE_REF_BASE",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
    ]
    .into_iter()
    .filter(|&name| {
        if name == "GIT_CONFIG_COUNT" {
            injected_layout()
        } else {
            std::env::var_os(name).is_some()
        }
    })
}

// Launchers also inject harmless settings such as a pager. Inspect only
// bounded key names. A key can itself contain a private URL, so report
// just the presence of the numbered configuration.
fn injected_layout() -> bool {
    let Some(raw) = std::env::var_os("GIT_CONFIG_COUNT") else {
        return false;
    };
    let Some(count) = raw.to_str().and_then(|n| n.parse::<usize>().ok()) else {
        return true;
    };
    count > 64
        || (0..count).any(|i| {
            let Ok(key) = std::env::var(format!("GIT_CONFIG_KEY_{i}")) else {
                return true;
            };
            if key.len() > 1024 || key.is_empty() {
                return true;
            }
            let key = key.to_ascii_lowercase();
            matches!(
                key.as_str(),
                "core.worktree" | "core.bare" | "core.repositoryformatversion" | "include.path"
            ) || key.starts_with("extensions.")
                || key.starts_with("includeif.")
        })
}

pub(super) fn check(checkout: &ProjectLocation) -> Result<(), Issue> {
    // A Git directory can be supplied entirely by the environment, even
    // where there is no .git marker. Recheck at every approval and recovery.
    if git_overrides().next().is_some() {
        return Err(Issue::Git);
    }
    inspect(checkout).map_err(|_| Issue::Git)
}

fn inspect(checkout: &ProjectLocation) -> Result<(), ReadError> {
    let Some(marker) = checkout.setup_git()? else {
        return Ok(());
    };
    // Pin the reviewed directory before looking up any metadata inside it.
    // Project readers still reject arbitrary paths through .git.
    let project = checkout.project();
    let root = directory(&project.root, OsStr::new(".git"))?.ok_or(ReadError::Changed)?;
    check_unchanged(&marker, &fstat(&root)?)?;
    let git = Project {
        root,
        device: project.device,
    };
    quiet(&git)?;
    let head = refs::resolve(&git)?;
    let mut bytes = Vec::new();
    let read = git.read_checked("index", MAX_INDEX, |chunk| bytes.extend_from_slice(chunk))?;
    // A new repository can have no index yet. An empty file is malformed.
    if read.is_some() {
        let width = index_width(&bytes).ok_or(ReadError::Blocked)?;
        if head.as_ref().is_some_and(|oid| oid.len() != width * 2) {
            return Err(ReadError::Blocked);
        }
    }
    if let Some(commit) = &head {
        objects::check(&git, commit)?;
    }
    if refs::resolve(&git)? != head {
        return Err(ReadError::Changed);
    }
    quiet(&git)?;
    match (read, git.lookup("index")?) {
        (Some((_, before)), Some(current)) => check_unchanged(&before, &current.info)?,
        (None, None) => {}
        _ => return Err(ReadError::Changed),
    }
    let current = checkout.setup_git()?.ok_or(ReadError::Changed)?;
    check_unchanged(&marker, &current)
}

fn quiet(git: &Project) -> Result<(), ReadError> {
    for name in [
        "index.lock",
        "info/sparse-checkout",
        "refs/replace",
        "objects/info/alternates",
        "objects/info/http-alternates",
    ] {
        if git.probe(name)?.is_some() {
            return Err(ReadError::Blocked);
        }
    }
    Ok(())
}

// See https://git-scm.com/docs/gitformat-index. A single unambiguous
// layout must account for the entire file without opening Git config.
fn index_width(bytes: &[u8]) -> Option<usize> {
    let width = match (layout(bytes, 20), layout(bytes, 32)) {
        (Some(true), None) => 20,
        (None, Some(true)) => 32,
        _ => return None,
    };
    let (data, trailer) = bytes.split_at(bytes.len() - width);
    matches_digest(data, trailer).then_some(width)
}

// Use the hash selected by Git's on-disk format. This detects damage.
// A matching digest is never evidence that a repository is trusted.
fn matches_digest(data: &[u8], expected: &[u8]) -> bool {
    match expected.len() {
        20 => Sha1::digest(data)[..] == *expected,
        32 => Sha256::digest(data)[..] == *expected,
        _ => false,
    }
}

// Case-insensitive APFS can resolve U+017F (long s) to the same directory
// entry as ASCII s. Apply the same conservative rule to both Git views.
fn definition_name(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b".slingy")
        || name
            .strip_prefix(".\u{017f}".as_bytes())
            .is_some_and(|tail| tail.eq_ignore_ascii_case(b"lingy"))
}

// None means the width did not yield a supported v2 record layout.
// Keep a parsed conflict distinct from a layout mismatch.
fn layout(bytes: &[u8], width: usize) -> Option<bool> {
    let data = bytes.get(..bytes.len().checked_sub(width)?)?;
    let (header, mut rest) = data.split_at_checked(12)?;
    if &header[..8] != b"DIRC\0\0\0\x02" {
        return None;
    }
    let count = u32::from_be_bytes(header[8..].try_into().ok()?);
    if count > MAX_ENTRIES {
        return None;
    }
    let mut allowed = true;
    let mut previous: &[u8] = &[];
    for _ in 0..count {
        // Ten stat fields, object ID and flags. Refuse extended entries,
        // merge stages, assume-valid, and the long name escape.
        let fixed = 40 + width + 2;
        let fields = rest.get(..fixed)?;
        let mode = u32::from_be_bytes(fields[24..28].try_into().ok()?);
        let flags = u16::from_be_bytes(fields[fixed - 2..].try_into().ok()?);
        if !matches!(mode, 0o100644 | 0o100755) || !(1..0xfff).contains(&flags) {
            return None;
        }
        let end = fixed + usize::from(flags);
        let (entry, next) = rest.split_at_checked((end + 1).next_multiple_of(8))?;
        let path = &entry[fixed..end];
        if path <= previous
            || path.contains(&0)
            || entry[end..].iter().any(|&b| b != 0)
            || path.split(|&b| b == b'/').any(|part| {
                matches!(part, b"" | b"." | b"..") || part.eq_ignore_ascii_case(b".git")
            })
        {
            return None;
        }
        let first = path.split(|&b| b == b'/').next()?;
        allowed &= !definition_name(first);
        previous = path;
        rest = next;
    }
    // Only the optional cached tree can follow ordinary entries. Never
    // infer absence from the partial entries of a split or sparse index.
    if !rest.is_empty() {
        let (size, tree) = rest.strip_prefix(b"TREE")?.split_at_checked(4)?;
        if tree.len() != u32::from_be_bytes(size.try_into().ok()?) as usize || tree.is_empty() {
            return None;
        }
    }
    Some(allowed)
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
    fn a_working_tree_deletion_does_not_free_a_staged_definition_name() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let fixture = Fixture::new();
            let repo = &fixture.0;
            let checkout = ProjectLocation::open(repo).unwrap();
            check(&checkout).unwrap();
            init(repo, format);
            check(&checkout).unwrap();
            fs::create_dir(repo.join("sub")).unwrap();
            fs::write(repo.join("sub/.slingy"), b"nested").unwrap();
            fs::write(repo.join("file"), b"staged").unwrap();
            git(repo, &["add", "--", "sub/.slingy", "file"]);
            check(&checkout).unwrap();
            git(repo, &["write-tree"]);
            check(&checkout).unwrap();
            fs::write(repo.join(".slingy"), b"mine").unwrap();
            git(repo, &["add", "--", ".slingy"]);
            fs::remove_file(repo.join(".slingy")).unwrap();
            let before = fs::read(repo.join(".git/index")).unwrap();
            assert!(matches!(check(&checkout), Err(Issue::Git)));
            assert_eq!(fs::read(repo.join(".git/index")).unwrap(), before);
            assert!(!repo.join(".slingy").exists());
        }
    }

    #[test]
    fn case_variants_and_descendants_block_the_name() {
        for name in [".SLINGY", ".\u{017f}lingy"] {
            let fixture = Fixture::new();
            let repo = &fixture.0;
            init(repo, ObjectFormat::Sha1);
            let path = repo.join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("file"), b"data").unwrap();
            git(repo, &["add", "--", name]);
            fs::remove_file(path.join("file")).unwrap();
            fs::remove_dir(&path).unwrap();
            assert!(
                check(&ProjectLocation::open(repo).unwrap()).is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn changed_formats_flags_and_incomplete_records_stay_blocked() {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, ObjectFormat::Sha1);
        fs::write(repo.join("file"), b"data").unwrap();
        git(repo, &["add", "--", "file"]);
        let index = fs::read(repo.join(".git/index")).unwrap();
        assert_eq!(index_width(&index), Some(20));
        for size in 0..index.len() {
            assert_eq!(index_width(&index[..size]), None);
        }
        for (offset, value) in [(0, 0), (7, 4), (72, 0x10), (72, 0x40), (72, 0x80), (73, 2)] {
            let mut changed = index.clone();
            changed[offset] = value;
            assert_ne!(layout(&changed, 20), Some(true));
            assert_eq!(index_width(&changed), None);
        }
        git(repo, &["update-index", "--split-index"]);
        assert!(check(&ProjectLocation::open(repo).unwrap()).is_err());
    }

    #[test]
    fn refuse_redirects_locks_sparse_patterns_and_unsafe_index_files() {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, ObjectFormat::Sha1);
        let checkout = ProjectLocation::open(repo).unwrap();
        let dir = repo.join(".git");
        fs::create_dir_all(dir.join("info")).unwrap();
        for name in ["index.lock", "gitdir", "commondir", "info/sparse-checkout"] {
            fs::write(dir.join(name), b"private").unwrap();
            assert!(check(&checkout).is_err());
            fs::remove_file(dir.join(name)).unwrap();
        }
        symlink("../missing", dir.join("index")).unwrap();
        assert!(check(&checkout).is_err());
        fs::remove_file(dir.join("index")).unwrap();
        fs::File::create(dir.join("index"))
            .unwrap()
            .set_len(MAX_INDEX + 1)
            .unwrap();
        assert!(check(&checkout).is_err());
    }
}

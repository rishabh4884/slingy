//! A working-tree deletion can leave a staged definition behind. Only
//! approved setup inspects the default index. The caller must establish
//! ordinary Git configuration and exclude external index or root overrides.
//! This checks neither HEAD nor the checksum, and takes no Git write lock.
use super::Issue;
use crate::{Project, ProjectLocation, ReadError, check_unchanged, directory};
use rustix::fs::fstat;
use std::ffi::OsStr;

const MAX_INDEX: u64 = 16 * 1024 * 1024;
const MAX_ENTRIES: u32 = 100_000;

pub(super) fn check(checkout: &ProjectLocation) -> Result<(), Issue> {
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
    let mut bytes = Vec::new();
    let read = git.read_checked("index", MAX_INDEX, |chunk| bytes.extend_from_slice(chunk))?;
    // A new repository can have no index yet. An empty file is malformed.
    if read.is_some() && !clear(&bytes) {
        return Err(ReadError::Blocked);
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
    for name in ["index.lock", "commondir", "gitdir", "info/sparse-checkout"] {
        if git.probe(name)?.is_some() {
            return Err(ReadError::Blocked);
        }
    }
    Ok(())
}

// See https://git-scm.com/docs/gitformat-index. A single unambiguous
// layout must account for the entire file without opening Git config.
fn clear(bytes: &[u8]) -> bool {
    matches!(
        (layout(bytes, 20), layout(bytes, 32)),
        (Some(true), None) | (None, Some(true))
    )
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
        allowed &= !first.eq_ignore_ascii_case(b".slingy");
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
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, ObjectFormat::Sha1);
        fs::create_dir(repo.join(".SLINGY")).unwrap();
        fs::write(repo.join(".SLINGY/file"), b"data").unwrap();
        git(repo, &["add", "--", ".SLINGY/file"]);
        fs::remove_file(repo.join(".SLINGY/file")).unwrap();
        fs::remove_dir(repo.join(".SLINGY")).unwrap();
        assert!(check(&ProjectLocation::open(repo).unwrap()).is_err());
    }

    #[test]
    fn changed_formats_flags_and_incomplete_records_stay_blocked() {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, ObjectFormat::Sha1);
        fs::write(repo.join("file"), b"data").unwrap();
        git(repo, &["add", "--", "file"]);
        let index = fs::read(repo.join(".git/index")).unwrap();
        assert!(clear(&index));
        for size in 0..index.len() {
            assert!(!clear(&index[..size]));
        }
        for (offset, value) in [(0, 0), (7, 4), (72, 0x10), (72, 0x40), (72, 0x80), (73, 2)] {
            let mut changed = index.clone();
            changed[offset] = value;
            assert!(!clear(&changed));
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

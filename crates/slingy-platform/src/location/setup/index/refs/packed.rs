//! Check the complete table before returning one tip. Names in the table
//! are compared in memory only and are never used to open a file.
use super::{MAX_HEAD, Project, ReadError, object_id, supported};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_REFS: usize = 32_768;
const HEADER: &str = "# pack-refs with: peeled fully-peeled sorted";

pub(super) fn resolve(
    git: &Project,
    branch: Option<&str>,
    loose: Option<&str>,
) -> Result<Option<String>, ReadError> {
    let Some(table) = git.read("packed-refs", MAX_BYTES)? else {
        return Ok(loose.map(str::to_owned));
    };
    // The loose tip takes precedence, including after a new commit. A
    // missing branch in a packed repository is never treated as unborn.
    let packed = lookup(&table, branch, loose.map(str::len))?;
    let tip = loose.or(packed).ok_or(ReadError::Blocked)?;
    Ok(Some(tip.to_owned()))
}

fn lookup<'a>(
    table: &'a str,
    branch: Option<&str>,
    mut width: Option<usize>,
) -> Result<Option<&'a str>, ReadError> {
    let mut lines = table
        .strip_suffix('\n')
        .ok_or(ReadError::Blocked)?
        .split('\n');
    let header = lines.next().ok_or(ReadError::Blocked)?;
    if header.strip_suffix(' ').unwrap_or(header) != HEADER {
        return Err(ReadError::Blocked);
    }
    let mut found = None;
    let mut previous = "";
    let mut names = Vec::new();
    let mut tag = false;
    for line in lines {
        if let Some(peeled) = line.strip_prefix('^') {
            if !tag || Some(object_id(peeled)?.len()) != width {
                return Err(ReadError::Blocked);
            }
            tag = false;
            continue;
        }
        let (id, name) = line.split_once(' ').ok_or(ReadError::Blocked)?;
        if names.len() == MAX_REFS
            || name.len() > MAX_HEAD
            || name <= previous
            || *width.get_or_insert(object_id(id)?.len()) != id.len()
        {
            return Err(ReadError::Blocked);
        }
        // No replacement refs or unsupported namespaces. Accept a single
        // optional peeled object ID immediately after an annotated tag.
        tag = name.starts_with("refs/tags/");
        let short = name
            .strip_prefix("refs/heads/")
            .or_else(|| name.strip_prefix("refs/remotes/"))
            .or_else(|| name.strip_prefix("refs/tags/"))
            .ok_or(ReadError::Blocked)?;
        if !supported(short) {
            return Err(ReadError::Blocked);
        }
        if Some(name) == branch {
            found = Some(id);
        }
        names.push(name.to_ascii_lowercase());
        previous = name;
    }
    if let Some(name) = branch
        && found.is_none()
    {
        names.push(name.to_ascii_lowercase());
    }
    // Sort by components so "a.txt" cannot separate "a" from "a/b".
    // Reject aliases even on a case-sensitive filesystem.
    names.sort_unstable_by(|left, right| left.split('/').cmp(right.split('/')));
    if names.windows(2).any(|pair| {
        pair[1]
            .strip_prefix(&pair[0])
            .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
    }) {
        return Err(ReadError::Blocked);
    }
    Ok(found)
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
    fn a_packed_branch_with_tags_and_remotes_yields_to_a_new_loose_commit() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let fixture = Fixture::new();
            let repo = &fixture.0;
            init(repo, format);
            let metadata = Project::open(&repo.join(".git")).unwrap();
            let read = || super::super::resolve(&metadata);
            let commit = || git(repo, &["commit", "-q", "--allow-empty", "-m", "work"]);
            commit();
            let first = read().unwrap().unwrap();
            git(repo, &["tag", "-a", "v1.0+test", "-m", "tag"]);
            git(repo, &["tag", "simple"]);
            git(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
            git(repo, &["pack-refs", "--all", "--prune"]);
            let packed = repo.join(".git/packed-refs");
            let original = fs::read_to_string(&packed).unwrap();
            assert!(original.contains(&format!("\n^{first}\n")));
            assert!(!repo.join(".git/refs/heads/main").exists());
            assert_eq!(read().unwrap().unwrap(), first);
            commit();
            let second = String::from_utf8(git(repo, &["rev-parse", "HEAD"])).unwrap();
            assert_ne!(second.trim(), first);
            assert_eq!(read().unwrap().unwrap(), second.trim());
            assert_eq!(fs::read_to_string(&packed).unwrap(), original);
        }
    }

    #[test]
    fn packed_replacements_are_rejected_even_with_a_loose_tip_or_detached_head() {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, ObjectFormat::Sha1);
        let metadata = Project::open(&repo.join(".git")).unwrap();
        git(repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let first = super::super::resolve(&metadata).unwrap().unwrap();
        git(repo, &["commit", "-q", "--allow-empty", "-m", "second"]);
        let second = super::super::resolve(&metadata).unwrap().unwrap();
        git(
            repo,
            &["update-ref", &format!("refs/replace/{first}"), &second],
        );
        git(repo, &["pack-refs", "--all", "--prune"]);
        let read = || super::super::resolve(&metadata);
        assert!(read().is_err());
        fs::write(repo.join(".git/refs/heads/main"), &second).unwrap();
        assert!(read().is_err());
        fs::write(repo.join(".git/HEAD"), &second).unwrap();
        assert!(read().is_err());
    }

    #[test]
    fn malformed_unsorted_or_ambiguous_tables_never_supply_a_tip() {
        let id = "a".repeat(40);
        let long = "b".repeat(64);
        let branch = "refs/heads/main";
        let row = format!("{id} {branch}");
        for bad in [
            format!("{row}\n{row}"),
            format!("{row}\n{id} refs/heads/aaa"),
            format!("{id} refs/heads/Main\n{row}"),
            format!("{row}\n{id} refs/heads/main.txt\n{id} refs/heads/main/other"),
            format!("{row}\n{id} refs/heads/../config"),
            format!("{row}\n{id} refs/replace/{id}"),
            format!("{row}\n{long} refs/tags/mixed"),
            format!("{row}\n{id} refs/tags/t\n^{long}"),
            format!("{row}\n{id} refs/tags/t\n^{id}\n^{id}"),
            format!("{row}\n^{id}"),
            format!("{row}\n"),
            format!("{row}\n{} refs/tags/bad", "0".repeat(40)),
            format!("{row}\n{id} refs/tags/{}", "a".repeat(MAX_HEAD)),
        ] {
            assert!(lookup(&format!("{HEADER}\n{bad}\n"), Some(branch), None).is_err());
        }
        assert!(lookup(&format!("{HEADER}\n{row}"), Some(branch), None).is_err());
        assert!(lookup(&format!("{row}\n"), Some(branch), None).is_err());
        assert!(lookup(&format!("{HEADER}\n{row}\n"), None, Some(64)).is_err());
    }

    #[test]
    fn absent_branch_in_a_packed_repository_redirect_or_oversized_table_blocks_setup() {
        let fixture = Fixture::new();
        let repo = &fixture.0;
        init(repo, ObjectFormat::Sha1);
        let metadata = Project::open(&repo.join(".git")).unwrap();
        let packed = repo.join(".git/packed-refs");
        let other = format!("{HEADER}\n{} refs/heads/other\n", "a".repeat(40));
        fs::write(&packed, other).unwrap();
        assert!(super::super::resolve(&metadata).is_err());
        fs::File::create(&packed)
            .unwrap()
            .set_len(MAX_BYTES as u64 + 1)
            .unwrap();
        assert!(super::super::resolve(&metadata).is_err());
        fs::remove_file(&packed).unwrap();
        symlink("HEAD", &packed).unwrap();
        assert!(super::super::resolve(&metadata).is_err());
    }
}

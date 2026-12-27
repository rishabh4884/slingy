//! Compare a flat worktree, ordinary index and loose root commit without
//! executing Git, following configuration or trusting the index stat cache.
use super::git_overrides;
use crate::{Project, ProjectLocation, ReadError, check_unchanged, directory};
use flate2::{Decompress, FlushDecompress, Status};
use rustix::fs::{Dir, Stat, fstat};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;

const FILES: usize = 32;
const BYTES: usize = 128 * 1024;
const BLOCKED: ReadError = ReadError::Blocked;
type Result<T> = std::result::Result<T, ReadError>;

/// A short-lived, read-only observation of a standalone SHA-1 checkout.
/// Requires prior permission to list the root and Git metadata, read all
/// ordinary root files (at most 32 of 128 KiB each), config, HEAD, tip,
/// index and their loose objects. Only a single initial commit on main,
/// template-free metadata, no extra objects and a matching v2 index
/// are supported. File names are restricted to short ASCII identifiers
/// with dots and hyphens. Commit identities and messages are opaque.
///
/// The caller must control mounts, exclude external Git overrides and keep
/// the checkout idle. This checks raw files and owner execute bits. It does
/// not model filters, ignores or global configuration, freeze the checkout,
/// authenticate objects or authorise copying or execution.
#[must_use]
pub struct GitReview<'a> {
    checkout: &'a ProjectLocation,
    git: Project,
    marker: Stat,
    metadata: Pins,
    work: Pins,
}

impl fmt::Debug for GitReview<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GitReview [private]")
    }
}

struct Pin {
    _file: File,
    info: Stat,
    digest: [u8; 32],
}

#[derive(Default)]
struct Pins(BTreeMap<String, Pin>);

impl Pins {
    fn read(&mut self, project: &Project, name: &str, limit: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let (file, info) = project
            .read_checked(name, limit as u64, |part| bytes.extend_from_slice(part))?
            .ok_or(BLOCKED)?;
        self.0.insert(
            name.to_owned(),
            Pin {
                _file: file,
                info,
                digest: Sha256::digest(&bytes).into(),
            },
        );
        Ok(bytes)
    }

    fn recheck(&self, project: &Project) -> Result<()> {
        for (name, pin) in &self.0 {
            let mut hash = Sha256::new();
            project
                .read_expected(name, pin.info.st_size as u64, Some(&pin.info), |part| {
                    hash.update(part)
                })?
                .ok_or(ReadError::Changed)?;
            if hash.finalize()[..] != pin.digest {
                return Err(ReadError::Changed);
            }
        }
        Ok(())
    }

    // Account for every fan-out directory and loose object. The only
    // other allowed entries are the empty info and pack checked by layout.
    fn check_objects(&self, git: &Project) -> Result<()> {
        let objects = child(git, "objects")?;
        let mut expected = BTreeMap::<_, Vec<_>>::new();
        for path in self.0.keys().filter_map(|key| key.strip_prefix("objects/")) {
            let (prefix, tail) = path.split_once('/').ok_or(BLOCKED)?;
            expected.entry(prefix).or_default().push(tail);
        }
        let entries = names(&objects, FILES + 4)?;
        if entries.len() != expected.len() + 2 {
            return Err(BLOCKED);
        }
        for (prefix, tails) in expected {
            if !entries.iter().any(|entry| entry == prefix)
                || names(&child(&objects, prefix)?, FILES + 2)? != tails
            {
                return Err(BLOCKED);
            }
        }
        Ok(())
    }

    fn object(&mut self, git: &Project, id: &str) -> Result<Vec<u8>> {
        if id.len() != 40 || !id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(BLOCKED);
        }
        let path = format!("objects/{}/{}", &id[..2], &id[2..]);
        let input = self.read(git, &path, BYTES + 1024)?;
        let mut data = vec![0; BYTES + 64];
        let mut decoder = Decompress::new(true);
        if decoder
            .decompress(&input, &mut data, FlushDecompress::Finish)
            .map_err(|_| BLOCKED)?
            != Status::StreamEnd
            || decoder.total_in() != input.len() as u64
        {
            return Err(BLOCKED);
        }
        data.truncate(decoder.total_out() as usize);
        if hex(&Sha1::digest(&data)) != id {
            return Err(BLOCKED);
        }
        Ok(data)
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        write!(&mut result, "{byte:02x}").unwrap();
    }
    result
}

fn child(parent: &Project, name: &str) -> Result<Project> {
    let root = directory(&parent.root, OsStr::new(name))?.ok_or(BLOCKED)?;
    parent.check_device(&fstat(&root)?)?;
    Ok(Project {
        root,
        device: parent.device,
    })
}

fn names(project: &Project, max: usize) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(&project.root).map_err(|_| BLOCKED)? {
        let entry = entry?;
        let name = entry.file_name().to_str().map_err(|_| BLOCKED)?;
        if matches!(name, "." | "..") {
            continue;
        }
        if names.len() == max
            || name.len() > 128
            || name.ends_with('.')
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return Err(BLOCKED);
        }
        names.push(name.to_owned());
    }
    names.sort_unstable();
    Ok(names)
}

fn files(root: &Project) -> Result<Vec<String>> {
    let mut list = names(root, FILES + 1)?;
    let git = list.iter().position(|name| name == ".git").ok_or(BLOCKED)?;
    list.remove(git);
    let mut folded = std::collections::BTreeSet::new();
    for name in &list {
        let key = name.to_ascii_lowercase();
        if key.starts_with(".git") || !folded.insert(key) {
            return Err(BLOCKED);
        }
    }
    Ok(list)
}

// Reject additional refs, redirects, operation files, hooks and locks.
// Do not read commit messages or reflogs left outside the object database.
fn layout(git: &Project) -> Result<()> {
    for name in names(git, 7)? {
        match name.as_str() {
            "HEAD" | "config" | "index" | "objects" | "refs" => {}
            "COMMIT_EDITMSG" if git.probe(&name)? == Some(crate::Entry::File) => {}
            "logs" => {
                let logs = child(git, "logs")?;
                let refs = child(&logs, "refs")?;
                if names(&logs, 2)? != ["HEAD", "refs"]
                    || names(&refs, 1)? != ["heads"]
                    || names(&child(&refs, "heads")?, 1)? != ["main"]
                    || logs.probe("HEAD")? != Some(crate::Entry::File)
                    || logs.probe("refs/heads/main")? != Some(crate::Entry::File)
                {
                    return Err(BLOCKED);
                }
            }
            _ => return Err(BLOCKED),
        }
    }
    let refs = child(git, "refs")?;
    let objects = child(git, "objects")?;
    if names(&refs, 2)? != ["heads", "tags"]
        || names(&child(&refs, "heads")?, 1)? != ["main"]
        || !names(&child(&refs, "tags")?, 0)?.is_empty()
        || !names(&child(&objects, "info")?, 0)?.is_empty()
        || !names(&child(&objects, "pack")?, 0)?.is_empty()
    {
        return Err(BLOCKED);
    }
    Ok(())
}

impl<'a> GitReview<'a> {
    /// Require an exact match before returning any evidence.
    pub fn read(checkout: &'a ProjectLocation) -> Result<Self> {
        checkout.recheck()?;
        if git_overrides().next().is_some() {
            return Err(BLOCKED);
        }
        let marker = checkout.setup_git()?.ok_or(BLOCKED)?;
        let root = checkout.project();
        let git = child(root, ".git")?;
        check_unchanged(&marker, &fstat(&git.root)?)?;
        layout(&git)?;
        let mut metadata = Pins::default();
        let mut work = Pins::default();
        // Match only Git's ordinary init output, including the optional
        // case-insensitive and macOS settings. Never evaluate includes.
        let config = metadata.read(&git, "config", 512)?;
        let core = b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\tlogallrefupdates = true\n";
        let rest = config.strip_prefix(core).ok_or(BLOCKED)?;
        let rest = rest.strip_prefix(b"\tignorecase = true\n").unwrap_or(rest);
        if !matches!(rest, b"" | b"\tprecomposeunicode = true\n")
            || metadata.read(&git, "HEAD", 64)? != b"ref: refs/heads/main\n"
        {
            return Err(BLOCKED);
        }
        let tip = metadata.read(&git, "refs/heads/main", 41)?;
        let id =
            std::str::from_utf8(tip.strip_suffix(b"\n").ok_or(BLOCKED)?).map_err(|_| BLOCKED)?;
        let commit = metadata.object(&git, id)?;
        let index = metadata.read(&git, "index", 8192)?;
        let tree = match_index(root, &files(root)?, &index, &mut work, &git, &mut metadata)?;
        let tree_id = hex(&Sha1::digest(&tree));
        if metadata.object(&git, &tree_id)? != tree {
            return Err(BLOCKED);
        }
        let end = commit.iter().position(|&b| b == 0).ok_or(BLOCKED)? + 1;
        let (header, body) = commit.split_at(end);
        let mut lines = body.split(|&b| b == b'\n');
        if header != format!("commit {}\0", body.len()).as_bytes()
            || lines.next() != Some(format!("tree {tree_id}").as_bytes())
            || !lines
                .next()
                .is_some_and(|line| line.starts_with(b"author "))
            || !lines
                .next()
                .is_some_and(|line| line.starts_with(b"committer "))
            || lines.next() != Some(b"")
            || lines.next().is_none()
        {
            return Err(BLOCKED);
        }
        let review = Self {
            checkout,
            git,
            marker,
            metadata,
            work,
        };
        review.recheck()?;
        Ok(review)
    }

    /// Number of ordinary files matching the index and committed tree.
    pub fn tracked_files(&self) -> usize {
        self.work.0.len()
    }

    /// Recheck only while the original read permission remains valid.
    pub fn recheck(&self) -> Result<()> {
        self.checkout.recheck()?;
        if git_overrides().next().is_some() {
            return Err(BLOCKED);
        }
        check_unchanged(
            &self.marker,
            &self.checkout.setup_git()?.ok_or(ReadError::Changed)?,
        )?;
        let root = self.checkout.project();
        self.metadata.recheck(&self.git)?;
        self.work.recheck(root)?;
        if files(root)?.iter().ne(self.work.0.keys()) {
            return Err(ReadError::Changed);
        }
        layout(&self.git)?;
        self.metadata.check_objects(&self.git)?;
        check_unchanged(
            &self.marker,
            &self.checkout.setup_git()?.ok_or(ReadError::Changed)?,
        )?;
        self.checkout.recheck()
    }
}

// Derive each record from the actual root names and bytes. Never use
// index-supplied paths for I/O. Only the stat cache may differ.
fn match_index(
    root: &Project,
    names: &[String],
    index: &[u8],
    work: &mut Pins,
    git: &Project,
    metadata: &mut Pins,
) -> Result<Vec<u8>> {
    let (data, checksum) = index
        .split_at_checked(index.len().checked_sub(20).ok_or(BLOCKED)?)
        .ok_or(BLOCKED)?;
    let mut entries = data
        .strip_prefix(b"DIRC\0\0\0\x02")
        .ok_or(BLOCKED)?
        .strip_prefix(&(names.len() as u32).to_be_bytes())
        .ok_or(BLOCKED)?;
    if Sha1::digest(data)[..] != *checksum {
        return Err(BLOCKED);
    }
    let mut tree = Vec::new();
    for name in names {
        let end = 62 + name.len();
        let (entry, rest) = entries
            .split_at_checked((end + 1).next_multiple_of(8))
            .ok_or(BLOCKED)?;
        if entry[60..62] != (name.len() as u16).to_be_bytes()
            || entry[62..end] != *name.as_bytes()
            || entry[end..].iter().any(|&b| b != 0)
        {
            return Err(BLOCKED);
        }
        let bytes = work.read(root, name, BYTES)?;
        let mode: u32 = if work.0[name].info.st_mode & 0o100 != 0 {
            0o100755
        } else {
            0o100644
        };
        let mut blob = format!("blob {}\0", bytes.len()).into_bytes();
        blob.extend(bytes);
        let id = Sha1::digest(&blob);
        if entry[24..28] != mode.to_be_bytes()
            || entry[40..60] != id[..]
            || metadata.object(git, &hex(&id))? != blob
        {
            return Err(BLOCKED);
        }
        tree.extend(format!("{mode:o} {name}\0").as_bytes());
        tree.extend(id);
        entries = rest;
    }
    let mut encoded = format!("tree {}\0", tree.len()).into_bytes();
    encoded.extend(tree);
    if !entries.is_empty() {
        let mut cached = format!("\0{} 0\n", names.len()).into_bytes();
        cached.extend(Sha1::digest(&encoded));
        let mut expected = b"TREE".to_vec();
        expected.extend((cached.len() as u32).to_be_bytes());
        expected.extend(cached);
        if entries != expected {
            return Err(BLOCKED);
        }
    }
    Ok(encoded)
}

#[cfg(test)]
mod tests;

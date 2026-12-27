//! The review owns a sorted, private manifest. All subsequent reads and
//! writes are limited to its exact names, identities and file lengths.
use super::{
    CaptureLimits, CaptureTransfers, Error, Result,
    cloning::{self, Destination, Key},
    disk::{self, Stamp},
    running,
};
use crate::staging::CopySpace;
use rustix::fs::{Dir, fstatvfs};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Write};
use std::sync::atomic::AtomicBool;

/// Counts exclude the root. The space estimate charges whole filesystem
/// accounting units per file plus the caller's reserve. Directory overhead,
/// quotas, competing writes and physical allocation can still affect fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureReport {
    pub files: usize,
    pub directories: usize,
    pub depth: usize,
    pub bytes: u64,
    pub unit_bytes: u64,
    pub space: CopySpace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureEntry {
    Directory,
    File { bytes: u64, executable: bool },
}

pub(super) struct Node {
    pub stamp: Stamp,
    pub(super) content: Content,
}

pub(super) enum Content {
    Directory(BTreeMap<String, Node>),
    File([u8; 32]),
}

fn names(dir: &File, limit: usize, cancel: &AtomicBool) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for entry in Dir::read_from(dir).map_err(|_| Error::Storage)? {
        running(cancel)?;
        let entry = entry.map_err(|_| Error::Storage)?;
        let name = entry.file_name().to_str().map_err(|_| Error::Unsupported)?;
        if matches!(name, "." | "..") {
            continue;
        }
        if names.len() >= limit {
            return Err(Error::Limit);
        }
        if name
            .trim_end_matches(['.', ' '])
            .eq_ignore_ascii_case(".git")
        {
            return Err(Error::Git);
        }
        if !name.is_ascii()
            || name.len() > 255
            || name.contains([':', '/'])
            || crate::validate_relative(name).is_err()
        {
            return Err(Error::Unsupported);
        }
        if !names.insert(name.to_owned()) {
            return Err(Error::Changed);
        }
    }
    // A bare repository can itself be the selected directory or a subtree.
    let has = |marker| names.iter().any(|name| name.eq_ignore_ascii_case(marker));
    if has("HEAD") && (has("objects") || has("commondir") || has("refs")) {
        return Err(Error::Git);
    }
    Ok(names)
}

struct Review<'a> {
    limits: CaptureLimits,
    remaining_entries: usize,
    report: CaptureReport,
    cancel: &'a AtomicBool,
}

fn unit(dir: &File) -> Result<u64> {
    let unit = fstatvfs(dir).map_err(|_| Error::Capacity)?.f_frsize;
    if unit == 0 {
        return Err(Error::Capacity);
    }
    Ok(unit)
}

pub(super) fn review(
    root: &File,
    parent: &File,
    limits: CaptureLimits,
    cancel: &AtomicBool,
) -> Result<(Node, CaptureReport)> {
    let mut scan = Review {
        limits,
        remaining_entries: limits.max_files + limits.max_directories,
        report: CaptureReport {
            files: 0,
            directories: 0,
            bytes: 0,
            depth: 0,
            unit_bytes: unit(parent)?,
            space: CopySpace::observe(parent, limits.reserve_bytes).map_err(|_| Error::Capacity)?,
        },
        cancel,
    };
    let tree = scan.read(root, Stamp::read(root)?, 0, 0)?;
    Ok((tree, scan.report))
}

impl Review<'_> {
    fn read(&mut self, file: &File, stamp: Stamp, depth: usize, length: usize) -> Result<Node> {
        running(self.cancel)?;
        self.report.depth = self.report.depth.max(depth);
        let content = if stamp.is_dir() {
            if depth > 0 {
                self.report.directories += 1;
                if self.report.directories > self.limits.max_directories {
                    return Err(Error::Limit);
                }
            }
            let listed = names(file, self.remaining_entries, self.cancel)?;
            self.remaining_entries -= listed.len();
            let mut children = BTreeMap::new();
            for name in listed {
                let path_len = length + usize::from(depth != 0) + name.len();
                if depth >= self.limits.max_depth || path_len > 4096 {
                    return Err(Error::Limit);
                }
                let (child, before) = disk::open(file, &name, None)?;
                let node = self.read(&child, before, depth + 1, path_len)?;
                node.stamp.named(file, &name)?;
                children.insert(name, node);
            }
            Content::Directory(children)
        } else {
            let report = &mut self.report;
            report.files += 1;
            if report.files > self.limits.max_files
                || stamp.size() > self.limits.max_bytes - report.bytes
            {
                return Err(Error::Limit);
            }
            report.bytes += stamp.size();
            let rounded = stamp
                .size()
                .div_ceil(report.unit_bytes)
                .checked_mul(report.unit_bytes)
                .ok_or(Error::Capacity)?;
            report.space.required_bytes = report
                .space
                .required_bytes
                .checked_add(rounded)
                .ok_or(Error::Capacity)?;
            Content::File(stream(file, stamp.size(), self.cancel, |_| Ok(()))?)
        };
        stamp.confirm(file)?;
        Ok(Node { stamp, content })
    }
}

// No whole-file clone on a mutable source. Even a growing file can write
// at most its reviewed length and consume at most one extra probe byte.
#[inline(never)]
fn stream(
    file: &File,
    size: u64,
    cancel: &AtomicBool,
    mut send: impl FnMut(&[u8]) -> Result<()>,
) -> Result<[u8; 32]> {
    let mut input = file.take(size + 1);
    let mut buffer = [0; 16384];
    let mut digest = Sha256::new();
    loop {
        running(cancel)?;
        let count = input.read(&mut buffer).map_err(|_| Error::Storage)?;
        if count == 0 {
            break;
        }
        if input.limit() == 0 {
            return Err(Error::Changed);
        }
        digest.update(&buffer[..count]);
        send(&buffer[..count])?;
    }
    if input.limit() != 1 {
        return Err(Error::Changed);
    }
    Ok(digest.finalize().into())
}

#[derive(Clone, Copy)]
pub(super) enum Check {
    Contents,
    Metadata,
}

pub(super) fn verify_pair(
    left: (&Node, &File),
    right: (&Node, &File),
    cancel: &AtomicBool,
) -> Result<()> {
    // An edit to an early file while reading a later one need not
    // disturb its directory. Check both trees again by name.
    for check in [Check::Contents, Check::Metadata] {
        for (node, root) in [left, right] {
            node.verify(root, check, cancel)?;
        }
    }
    Ok(())
}

impl Node {
    pub fn count_files(&self, plan: &mut cloning::Plan) {
        match &self.content {
            Content::Directory(children) => {
                for node in children.values() {
                    node.count_files(plan);
                }
            }
            Content::File(digest) => plan.count(Key::new(&self.stamp, *digest)),
        }
    }

    pub fn entry(&self) -> CaptureEntry {
        match self.content {
            Content::Directory(_) => CaptureEntry::Directory,
            Content::File(_) => CaptureEntry::File {
                bytes: self.stamp.size(),
                executable: self.stamp.executable(),
            },
        }
    }

    pub fn visit(&self, path: &mut String, visit: &mut impl FnMut(&str, CaptureEntry)) {
        if !path.is_empty() {
            visit(path, self.entry());
        }
        if let Content::Directory(children) = &self.content {
            let prefix = path.len();
            for (name, node) in children {
                if prefix != 0 {
                    path.push('/');
                }
                path.push_str(name);
                node.visit(path, visit);
                path.truncate(prefix);
            }
        }
    }

    pub fn verify(&self, file: &File, check: Check, cancel: &AtomicBool) -> Result<()> {
        running(cancel)?;
        self.stamp.confirm(file)?;
        match &self.content {
            Content::Directory(children) => {
                let listed = names(file, children.len(), cancel)?;
                if !listed.iter().eq(children.keys()) {
                    return Err(Error::Changed);
                }
                for (name, node) in children {
                    let (child, _) = disk::open(file, name, Some(&node.stamp))?;
                    node.verify(&child, check, cancel)?;
                    node.stamp.named(file, name)?;
                }
            }
            Content::File(expected) => {
                if matches!(check, Check::Contents)
                    && stream(file, self.stamp.size(), cancel, |_| Ok(()))? != *expected
                {
                    return Err(Error::Changed);
                }
            }
        }
        self.stamp.confirm(file)
    }
}

pub(super) struct Writer<'a> {
    sources: cloning::Sources<'a>,
    parent: &'a File,
    remaining: u64,
    unit: u64,
    cancel: &'a AtomicBool,
}

impl<'a> Writer<'a> {
    pub fn new(
        parent: &'a File,
        report: CaptureReport,
        cancel: &'a AtomicBool,
        plan: &'a cloning::Plan,
        backend: cloning::Backend,
    ) -> Result<Self> {
        let writer = Self {
            sources: cloning::Sources::new(plan, backend),
            parent,
            remaining: report.space.required_bytes,
            unit: report.unit_bytes,
            cancel,
        };
        writer.check_space()?;
        Ok(writer)
    }

    pub fn check_space(&self) -> Result<()> {
        running(self.cancel)?;
        if unit(self.parent)? != self.unit {
            return Err(Error::Capacity);
        }
        let space = CopySpace::observe(self.parent, self.remaining).map_err(|_| Error::Capacity)?;
        if !space.fits() {
            return Err(Error::Shortfall(space));
        }
        Ok(())
    }

    pub fn transfers(&self) -> CaptureTransfers {
        self.sources.transfers
    }

    fn charge(&mut self, before: u64, after: u64) -> Result<()> {
        let units = after.div_ceil(self.unit) - before.div_ceil(self.unit);
        let used = units.checked_mul(self.unit).ok_or(Error::Capacity)?;
        self.remaining = self.remaining.checked_sub(used).ok_or(Error::Capacity)?;
        Ok(())
    }

    fn stream_file(&mut self, source: &File, mut output: &File, key: Key) -> Result<()> {
        let mut window = 0;
        let mut written = 0u64;
        let digest = stream(source, key.bytes, self.cancel, |bytes| {
            if bytes.len() > window {
                self.check_space()?;
                window = 8 * 1024 * 1024;
            }
            output.write_all(bytes).map_err(|_| Error::Storage)?;
            window -= bytes.len();
            let before = written;
            written += bytes.len() as u64;
            self.charge(before, written)
        })?;
        if digest != key.digest {
            return Err(Error::Changed);
        }
        Ok(())
    }

    fn file(
        &mut self,
        node: &Node,
        source: &File,
        parent: &File,
        name: &str,
        digest: [u8; 32],
    ) -> Result<Node> {
        node.stamp.confirm(source)?;
        let key = Key::new(&node.stamp, digest);
        let target = self
            .sources
            .create(key, &node.stamp, parent, name, self.cancel)?;
        let file = match target {
            Destination::Empty(file) => {
                self.stream_file(source, &file, key)?;
                self.sources.transfers.copied_files += 1;
                file
            }
            Destination::Cloned(file) => {
                // Retain the full per-file space charge. The new inode
                // still has to match the expected digest on both readbacks.
                self.charge(0, node.stamp.size())?;
                self.sources.transfers.cloned_files += 1;
                file
            }
        };
        let stamp = node.stamp.finish(source, &file)?;
        drop(file);
        node.stamp.confirm(source)?;
        let result = Node {
            stamp,
            content: Content::File(digest),
        };
        if self.sources.needs_seed(key) {
            let (reader, pinned) = disk::open(parent, name, Some(&result.stamp))?;
            result.verify(&reader, Check::Contents, self.cancel)?;
            self.sources.pin(key, reader, pinned);
        }
        Ok(result)
    }

    // Record the objects actually created, including empty directories.
    // Readback then rejects even an identical replacement at the same name.
    pub fn copy(&mut self, node: &Node, source: &File, output: &File) -> Result<Node> {
        node.stamp.confirm(source)?;
        let Content::Directory(children) = &node.content else {
            return Err(Error::Changed);
        };
        let mut copied = BTreeMap::new();
        for (name, child) in children {
            self.check_space()?;
            let (input, _) = disk::open(source, name, Some(&child.stamp))?;
            let result = match &child.content {
                Content::Directory(_) => {
                    let new = disk::create_dir(output, name)?;
                    self.copy(child, &input, &new)?
                }
                Content::File(digest) => self.file(child, &input, output, name, *digest)?,
            };
            child.stamp.named(source, name)?;
            result.stamp.named(output, name)?;
            copied.insert(name.clone(), result);
        }
        let stamp = node.stamp.finish(source, output)?;
        node.stamp.confirm(source)?;
        Ok(Node {
            stamp,
            content: Content::Directory(copied),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;
    use std::sync::atomic::Ordering;

    #[test]
    fn cancellation_and_storage_errors_stop_at_the_first_failed_chunk() {
        let root = Fixture::new();
        let path = root.0.join("large");
        let bytes = 40_000;
        fs::write(&path, vec![1; bytes]).unwrap();
        let cancel = AtomicBool::new(false);
        let file = File::open(&path).unwrap();
        let mut sent = 0;
        let result = stream(&file, bytes as u64, &cancel, |chunk| {
            sent += chunk.len();
            cancel.store(true, Ordering::Release);
            Ok(())
        });
        assert_eq!(result, Err(Error::Cancelled));
        assert!((1..bytes).contains(&sent));
        cancel.store(false, Ordering::Release);
        let file = File::open(path).unwrap();
        let mut calls = 0;
        let result = stream(&file, bytes as u64, &cancel, |_| {
            calls += 1;
            Err(Error::Storage)
        });
        assert_eq!(result, Err(Error::Storage));
        assert_eq!(calls, 1);
    }

    #[test]
    fn neither_short_nor_growing_files_can_send_more_than_approved() {
        let root = Fixture::new();
        let path = root.0.join("source");
        fs::write(&path, [1; 20]).unwrap();
        for expected in [0, 19, 21] {
            let mut sent = 0;
            let result = stream(
                &File::open(&path).unwrap(),
                expected,
                &AtomicBool::new(false),
                |chunk| {
                    sent += chunk.len() as u64;
                    Ok(())
                },
            );
            assert_eq!(result, Err(Error::Changed));
            assert!(sent <= expected);
        }
    }
}

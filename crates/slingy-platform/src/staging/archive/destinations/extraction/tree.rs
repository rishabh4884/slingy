//! The same bounded tree drives exclusive creation and exact readback.
use super::{ArchiveError, Error, Member, Result, cancelled, disk};
use rustix::fs::Dir;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::fs::File;
use std::io::Read;
use std::sync::atomic::AtomicBool;

pub(super) struct Source {
    pub wheel: usize,
    pub member: Member,
    pub digest: [u8; 32],
}

pub(super) enum Node {
    Directory(Children),
    File(Source),
}

pub(super) type Children = BTreeMap<String, Node>;

pub(super) struct Tree {
    pub children: Children,
    pub directories: usize,
    pub files: usize,
    limit: usize,
}

impl Tree {
    pub fn new(limit: usize) -> Self {
        Self {
            children: Children::new(),
            directories: 0,
            files: 0,
            limit: limit.min(65536),
        }
    }

    // Match the spelling recorded during relocation, even on a volume
    // where the OS would normalise separators, dot components or case.
    pub(super) fn file_owner(&self, path: &str) -> Option<usize> {
        let mut children = &self.children;
        let mut parts = path.split('/');
        while let Some(part) = parts.next() {
            match children.get(part)? {
                Node::Directory(next) => children = next,
                Node::File(source) => return parts.next().is_none().then_some(source.wheel),
            }
        }
        None
    }

    // Called only with validated relative names. Apply the directory bound
    // before allocating each implicit parent, not after building the trie.
    pub fn insert(
        &mut self,
        path: &str,
        source: Option<Source>,
    ) -> std::result::Result<(), ArchiveError> {
        let mut children = &mut self.children;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            let slot = children.entry(part.to_owned());
            if parts.peek().is_none()
                && let Some(source) = source
            {
                let Entry::Vacant(slot) = slot else {
                    return Err(ArchiveError::Conflict);
                };
                if self.files >= 131072 {
                    return Err(ArchiveError::EntryLimit);
                }
                self.files += 1;
                slot.insert(Node::File(source));
                return Ok(());
            }
            let node = match slot {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => {
                    if self.directories >= self.limit {
                        return Err(ArchiveError::DirectoryLimit);
                    }
                    self.directories += 1;
                    e.insert(Node::Directory(Children::new()))
                }
            };
            let Node::Directory(next) = node else {
                return Err(ArchiveError::Conflict);
            };
            children = next;
        }
        Ok(())
    }
}

fn exact_names(dir: &File, expected: &Children, cancel: &AtomicBool) -> Result<()> {
    // Exact stored spellings matter even for case-insensitive volumes.
    // Drop this enumerator before descending to bound descriptor usage.
    let mut seen = BTreeSet::new();
    for item in Dir::read_from(dir).map_err(|_| Error::Storage)? {
        cancelled(cancel)?;
        let item = item.map_err(|_| Error::Storage)?;
        let name = item.file_name().to_str().map_err(|_| Error::Changed)?;
        if matches!(name, "." | "..") {
            continue;
        }
        let (key, _) = expected.get_key_value(name).ok_or(Error::Changed)?;
        if !seen.insert(key) {
            return Err(Error::Changed);
        }
    }
    if seen.len() != expected.len() {
        return Err(Error::Changed);
    }
    Ok(())
}

pub(super) fn verify(dir: &File, children: &Children, cancel: &AtomicBool) -> Result<()> {
    let before = disk::checked(dir, true)?;
    exact_names(dir, children, cancel)?;
    for (name, node) in children {
        cancelled(cancel)?;
        match node {
            Node::Directory(next) => {
                let sub = disk::directory(dir, name)?;
                verify(&sub, next, cancel)?;
                disk::confirm(dir, name, &sub)?;
            }
            Node::File(source) => verify_file(dir, name, source, cancel)?,
        }
    }
    disk::unchanged(&before, &disk::checked(dir, true)?)
}

#[inline(never)]
fn verify_file(dir: &File, name: &str, source: &Source, cancel: &AtomicBool) -> Result<()> {
    let expected = source.member.expanded;
    let file = disk::reader(dir, name, expected)?;
    let before = disk::checked(&file, false)?;
    let mut reader = (&file).take(expected + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0; 16384];
    loop {
        cancelled(cancel)?;
        let got = reader.read(&mut buffer).map_err(|_| Error::Storage)?;
        if got == 0 {
            break;
        }
        hash.update(&buffer[..got]);
    }
    let digest: [u8; 32] = hash.finalize().into();
    if reader.limit() != 1 || digest != source.digest {
        return Err(Error::Changed);
    }
    disk::unchanged(&before, &disk::checked(&file, false)?)?;
    disk::confirm(dir, name, &file)
}

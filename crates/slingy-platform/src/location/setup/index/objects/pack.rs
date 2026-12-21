//! Bounded fallback for a missing loose object. Read the pack indexes
//! once per check, then only the header, trailer and selected entries.
//! See <https://git-scm.com/docs/gitformat-pack>.
use super::{BLOCKED, Kind, Project, ReadError, decode_id, inflate, matches_digest};
use crate::{Entry, READ, check_unchanged, directory};
use rustix::fs::{Dir, Mode, Stat, fstat, openat};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::File;
use std::os::unix::fs::FileExt;

mod table;
use table::{Slot, Table};

const ROOT: &str = "objects/pack";
const MAX_PACKS: usize = 32;
const INDEX_BUDGET: u64 = 16 * 1024 * 1024;

pub(super) struct Catalog {
    root: Stat,
    packs: Vec<Pack>,
}

struct Pack {
    base: String,
    id: Vec<u8>,
    index: Stat,
    pack: Stat,
    table: Table,
}

impl Catalog {
    pub fn open(git: &Project, width: usize) -> Result<Self, ReadError> {
        let node = git.lookup(ROOT)?.ok_or(BLOCKED)?;
        let dir = directory(&node.parent, OsStr::new(node.name))?.ok_or(ReadError::Changed)?;
        check_unchanged(&node.info, &fstat(&dir)?)?;
        let mut indexes = BTreeSet::new();
        let mut names = BTreeSet::new();
        for (i, entry) in Dir::read_from(&dir)?.enumerate() {
            if i >= 4 * MAX_PACKS + 2 {
                return Err(ReadError::TooLarge);
            }
            let entry = entry?;
            let name = entry.file_name().to_str().map_err(|_| BLOCKED)?;
            if matches!(name, "." | "..") {
                continue;
            }
            let (base, extension) = name.rsplit_once('.').ok_or(BLOCKED)?;
            let hex = base.strip_prefix("pack-").ok_or(BLOCKED)?;
            if decode_id(hex)?.len() != width {
                return Err(BLOCKED);
            }
            match extension {
                "idx" => indexes.insert(base.to_owned()),
                "pack" => names.insert(base.to_owned()),
                // These optional sidecars are never opened.
                "rev" | "bitmap" | "keep" => continue,
                _ => return Err(BLOCKED),
            };
        }
        if indexes != names || names.is_empty() || names.len() > MAX_PACKS {
            return Err(BLOCKED);
        }
        let mut budget = INDEX_BUDGET;
        let mut packs = Vec::new();
        for name in names {
            let id = decode_id(&name[5..])?;
            let base = format!("{ROOT}/{name}");
            let mut bytes = Vec::new();
            let (_, index) = git
                .read_checked(&format!("{base}.idx"), budget, |chunk| {
                    bytes.extend_from_slice(chunk)
                })?
                .ok_or(ReadError::Changed)?;
            budget -= bytes.len() as u64;
            let path = format!("{base}.pack");
            let pack = git.lookup(&path)?.ok_or(ReadError::Changed)?;
            if pack.kind != Entry::File {
                return Err(BLOCKED);
            }
            let end = payload_end(&pack.info, width)?;
            let table = Table::parse(bytes, &id, end)?;
            packs.push(Pack {
                base,
                id,
                index,
                pack: pack.info,
                table,
            });
        }
        check_unchanged(&node.info, &fstat(&dir)?)?;
        Ok(Self {
            root: node.info,
            packs,
        })
    }

    pub fn read(&self, git: &Project, expected: &[u8], kind: Kind) -> Result<Vec<u8>, ReadError> {
        for pack in &self.packs {
            if let Some(slot) = pack.table.find(expected) {
                return pack.read(git, slot, kind);
            }
        }
        Err(BLOCKED)
    }

    pub fn recheck(&self, git: &Project) -> Result<(), ReadError> {
        let verify = |path: &str, before: &Stat| {
            let node = git.lookup(path)?.ok_or(ReadError::Changed)?;
            check_unchanged(before, &node.info)
        };
        for pack in &self.packs {
            verify(&format!("{}.idx", pack.base), &pack.index)?;
            verify(&format!("{}.pack", pack.base), &pack.pack)?;
        }
        verify(ROOT, &self.root)
    }
}

fn payload_end(info: &Stat, width: usize) -> Result<u64, ReadError> {
    u64::try_from(info.st_size)
        .map_err(|_| BLOCKED)?
        .checked_sub(width as u64)
        .ok_or(BLOCKED)
}

impl Pack {
    fn read(&self, git: &Project, slot: &Slot, kind: Kind) -> Result<Vec<u8>, ReadError> {
        let path = format!("{}.pack", self.base);
        let node = git.lookup(&path)?.ok_or(ReadError::Changed)?;
        check_unchanged(&self.pack, &node.info)?;
        let file = File::from(openat(&node.parent, node.name, READ, Mode::empty())?);
        check_unchanged(&self.pack, &fstat(&file)?)?;
        let read = |at, data: &mut [u8]| file.read_exact_at(data, at).map_err(|_| ReadError::Io);
        let mut header = [0; 12];
        read(0, &mut header)?;
        let mut trailer = vec![0; self.id.len()];
        read(payload_end(&self.pack, trailer.len())?, &mut trailer)?;
        if &header[..8] != b"PACK\0\0\0\x02"
            || header[8..] != self.table.count().to_be_bytes()
            || trailer != self.id
        {
            return Err(BLOCKED);
        }
        let size = slot.end - slot.start;
        if size > kind.limit() as u64 {
            return Err(ReadError::TooLarge);
        }
        // An index can point at a blob or a delta. Stop at its type byte.
        let mut first = [0];
        read(slot.start, &mut first)?;
        if (first[0] >> 4) & 7 != kind as u8 {
            return Err(BLOCKED);
        }
        let mut entry = vec![0; size as usize];
        entry[0] = first[0];
        read(slot.start + 1, &mut entry[1..])?;
        check_unchanged(&self.pack, &fstat(&file)?)?;
        let mut crc = flate2::Crc::new();
        crc.update(&entry);
        if crc.sum() != slot.crc {
            return Err(BLOCKED);
        }
        unpack(&entry, kind.limit())
    }
}

// Reject deltas before following a base reference. A direct packed object
// omits the prefix that participates in its Git object ID. Rebuild it for
// the same ID and type checks used on loose objects.
fn unpack(entry: &[u8], limit: usize) -> Result<Vec<u8>, ReadError> {
    let (&first, mut rest) = entry.split_first().ok_or(BLOCKED)?;
    let kind = match (first >> 4) & 7 {
        1 => "commit",
        2 => "tree",
        _ => return Err(BLOCKED),
    };
    let mut size = usize::from(first & 15);
    let mut more = first & 128 != 0;
    let mut shift = 4;
    while more {
        // The largest allowed tree (16 MiB) fits in 25 bits.
        if shift >= 25 {
            return Err(ReadError::TooLarge);
        }
        let (&byte, tail) = rest.split_first().ok_or(BLOCKED)?;
        rest = tail;
        size |= usize::from(byte & 127) << shift;
        shift += 7;
        more = byte & 128 != 0;
        if !more && byte == 0 {
            return Err(BLOCKED);
        }
    }
    let mut encoded = format!("{kind} {size}\0").into_bytes();
    if encoded.len() + size > limit {
        return Err(ReadError::TooLarge);
    }
    let data = inflate(rest, size)?;
    if data.len() != size {
        return Err(BLOCKED);
    }
    encoded.extend_from_slice(&data);
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    #[test]
    fn reject_deltas_non_tree_data_and_unbounded_or_inconsistent_sizes() {
        let mut stream = ZlibEncoder::new(Vec::new(), Compression::fast());
        stream.write_all(&[1; 16]).unwrap();
        let data = stream.finish().unwrap();
        let entry = |header: &[u8]| [header, &data].concat();
        let direct = entry(&[0xa0, 1]);
        assert_eq!(
            unpack(&direct, 24).unwrap(),
            [b"tree 16\0".as_slice(), &[1; 16]].concat()
        );
        assert_eq!(unpack(&direct, 23), Err(ReadError::TooLarge));
        for header in [
            &[0xe0, 1][..],
            &[0xf0, 1],
            &[0xb0, 1],
            &[0xa0, 0x81, 0],
            &[0xa0, 0x80, 0x80, 0x80, 1],
            &[0xa1, 1],
            &[0x2f],
        ] {
            assert!(unpack(&entry(header), 128).is_err());
        }
        for length in 0..direct.len() {
            assert!(unpack(&direct[..length], 128).is_err());
        }
    }
}

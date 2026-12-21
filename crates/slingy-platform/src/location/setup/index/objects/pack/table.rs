//! Version 2 pack indexes. Validate the complete index before trusting
//! any offset. Physical pack order is independent of object ID order.
use super::{BLOCKED, ReadError, matches_digest};

const NAMES: usize = 8 + 256 * 4;

pub(super) struct Table {
    bytes: Vec<u8>,
    width: usize,
    slots: Vec<Slot>,
}

pub(super) struct Slot {
    pub start: u64,
    pub end: u64,
    pub crc: u32,
}

impl Table {
    pub fn parse(bytes: Vec<u8>, pack_id: &[u8], end: u64) -> Result<Self, ReadError> {
        let width = pack_id.len();
        if !matches!(width, 20 | 32)
            || !bytes.starts_with(b"\xfftOc\0\0\0\x02")
            || bytes.len() < NAMES + 2 * width
        {
            return Err(BLOCKED);
        }
        let (signed, checksum) = bytes.split_at(bytes.len() - width);
        let data = signed.strip_suffix(pack_id).ok_or(BLOCKED)?;
        let count =
            u32::from_be_bytes(data[NAMES - 4..NAMES].try_into().map_err(|_| BLOCKED)?) as usize;
        // Bound all indexing and allocation by bytes actually read.
        if count == 0
            || count > (data.len() - NAMES) / (width + 8)
            || !matches_digest(signed, checksum)
        {
            return Err(BLOCKED);
        }
        let (names, rest) = data[NAMES..].split_at(count * width);
        let (crcs, rest) = rest.split_at(count * 4);
        let (offsets, large) = rest.split_at(count * 4);
        let mut fanout = [0u32; 256];
        let mut previous: &[u8] = &[];
        for name in names.chunks_exact(width) {
            if previous >= name || name.iter().all(|&b| b == 0) {
                return Err(BLOCKED);
            }
            fanout[name[0] as usize] += 1;
            previous = name;
        }
        let mut total = 0;
        for (n, encoded) in fanout.into_iter().zip(data[8..NAMES].as_chunks::<4>().0) {
            total += n;
            if u32::from_be_bytes(*encoded) != total {
                return Err(BLOCKED);
            }
        }

        let mut slots = Vec::with_capacity(count);
        let mut order = Vec::with_capacity(count);
        let mut wide = 0;
        let offsets = offsets.as_chunks::<4>().0;
        let crcs = crcs.as_chunks::<4>().0;
        for (i, (&encoded, &crc)) in offsets.iter().zip(crcs).enumerate() {
            let raw = u32::from_be_bytes(encoded);
            let start = if raw & 0x8000_0000 == 0 {
                u64::from(raw)
            } else {
                // Git numbers the large offsets in index order.
                if (raw & 0x7fff_ffff) as usize != wide {
                    return Err(BLOCKED);
                }
                let position = wide * 8;
                wide += 1;
                let value = large.get(position..position + 8).ok_or(BLOCKED)?;
                u64::from_be_bytes(value.try_into().map_err(|_| BLOCKED)?)
            };
            if start < 12 || start >= end {
                return Err(BLOCKED);
            }
            slots.push(Slot {
                start,
                end,
                crc: u32::from_be_bytes(crc),
            });
            order.push((start, i));
        }
        if large.len() != wide * 8 {
            return Err(BLOCKED);
        }
        order.sort_unstable();
        let mut next = end;
        for (start, i) in order.into_iter().rev() {
            if start == next {
                return Err(BLOCKED);
            }
            slots[i].end = next;
            next = start;
        }
        if next != 12 {
            return Err(BLOCKED);
        }
        Ok(Self {
            bytes,
            width,
            slots,
        })
    }

    pub fn count(&self) -> u32 {
        self.slots.len() as u32
    }

    pub fn find(&self, id: &[u8]) -> Option<&Slot> {
        let names = &self.bytes[NAMES..NAMES + self.slots.len() * self.width];
        let i = names.chunks_exact(self.width).position(|name| name == id)?;
        self.slots.get(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};

    const PACK: [u8; 20] = [7; 20];

    // Two IDs in the same bucket. The second entry in the table comes
    // first in the pack. No multi-gigabyte test file is needed.
    fn index() -> Vec<u8> {
        let mut bytes = b"\xfftOc\0\0\0\x02".to_vec();
        for i in 0..256 {
            bytes.extend_from_slice(&if i == 0 { 0u32 } else { 2u32 }.to_be_bytes());
        }
        bytes.extend_from_slice(&[1; 40]);
        bytes[NAMES + 39] = 2;
        bytes.extend_from_slice(&[0; 8]);
        bytes.extend_from_slice(&0x8000_0000u32.to_be_bytes());
        bytes.extend_from_slice(&12u32.to_be_bytes());
        bytes.extend_from_slice(&(1u64 << 33).to_be_bytes());
        bytes
    }

    fn parse(mut data: Vec<u8>) -> Result<Table, ReadError> {
        data.extend_from_slice(&PACK);
        data.extend_from_slice(&Sha1::digest(&data));
        Table::parse(data, &PACK, 1 << 34)
    }

    #[test]
    fn wide_offsets_respect_the_next_object_in_physical_order() {
        let table = parse(index()).unwrap();
        let mut id = [1; 20];
        let last = table.find(&id).unwrap();
        assert_eq!((last.start, last.end), (1 << 33, 1 << 34));
        id[19] = 2;
        let first = table.find(&id).unwrap();
        assert_eq!((first.start, first.end), (12, 1 << 33));
        assert!(table.find(&[3; 20]).is_none());
    }

    #[test]
    fn a_fresh_checksum_does_not_make_invalid_tables_usable() {
        let data = index();
        for length in 0..data.len() {
            assert!(parse(data[..length].to_vec()).is_err());
        }
        for (offset, value) in [
            (7, 3),
            (11, 1),
            (NAMES - 4, 255),
            (NAMES + 39, 1),
            (NAMES + 51, 1),
            (NAMES + 55, 11),
            (NAMES + 55, 13),
            (NAMES + 56, 255),
        ] {
            let mut bad = data.clone();
            bad[offset] = value;
            assert!(parse(bad).is_err(), "offset {offset}");
        }
        let mut duplicate = data;
        duplicate[NAMES + 56..].copy_from_slice(&12u64.to_be_bytes());
        assert!(parse(duplicate).is_err());
    }
}

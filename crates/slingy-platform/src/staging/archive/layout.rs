//! Strict single-disk ZIP32 subset. Field offsets follow PKWARE APPNOTE
//! sections 4.3.7, 4.3.12 and 4.3.16. Keep every lookup inside the regions
//! delimited by the trailer before any payload is decoded.
use super::{
    ArchiveError, ArchiveLimits, ArchiveReport, MAX_NAME, Member, NamedMember, paths::Paths,
};
use ArchiveError::*;
use std::fs::File;
use std::os::unix::fs::FileExt;

const END: u64 = 22;
const CENTRAL: u64 = 46;
const LOCAL: u64 = 30;
const MAX_DIRECTORY: u64 = 8 * 1024 * 1024;

// Only used at constant offsets in fully read fixed-size records.
fn short(header: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([header[at], header[at + 1]])
}

fn long(header: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
}

fn read(file: &File, start: u64, end: u64, buffer: &mut [u8]) -> Result<(), ArchiveError> {
    if buffer.len() as u64 > end.checked_sub(start).ok_or(Invalid)? {
        return Err(Invalid);
    }
    file.read_exact_at(buffer, start).map_err(|_| Storage)
}

struct Directory {
    count: usize,
    start: u64,
    end: u64,
}

impl Directory {
    fn open(file: &File, size: u64, limit: usize) -> Result<Self, ArchiveError> {
        let end = size.checked_sub(END).ok_or(Invalid)?;
        let mut trailer = [0; END as usize];
        read(file, end, size, &mut trailer)?;
        if !trailer.starts_with(b"PK\x05\x06") {
            return Err(Invalid);
        }
        let count = short(&trailer, 10);
        let bytes = long(&trailer, 12);
        let offset = long(&trailer, 16);
        if long(&trailer, 4) != 0
            || short(&trailer, 20) != 0
            || count == u16::MAX
            || bytes == u32::MAX
            || offset == u32::MAX
        {
            return Err(Unsupported);
        }
        if count == 0 || short(&trailer, 8) != count {
            return Err(Invalid);
        }
        let start = u64::from(offset);
        let bytes = u64::from(bytes);
        if start + bytes != end || bytes < u64::from(count) * CENTRAL {
            return Err(Invalid);
        }
        let count = usize::from(count);
        if count > limit {
            return Err(EntryLimit);
        }
        if bytes > MAX_DIRECTORY {
            return Err(MetadataLimit);
        }
        Ok(Self { count, start, end })
    }
}

pub(super) fn review(
    file: &File,
    size: u64,
    limits: ArchiveLimits,
) -> Result<(ArchiveReport, Vec<NamedMember>), ArchiveError> {
    let directory = Directory::open(file, size, limits.max_entries)?;
    let mut report = ArchiveReport {
        archive_bytes: size,
        files: 0,
        directories: 0,
        deflated_files: 0,
        expanded_bytes: 0,
        largest_file_bytes: 0,
    };
    let mut paths = Paths::default();
    let mut entries = Vec::with_capacity(directory.count);
    let mut cursor = directory.start;
    for _ in 0..directory.count {
        let mut header = [0; CENTRAL as usize];
        read(file, cursor, directory.end, &mut header)?;
        cursor += CENTRAL;
        if !header.starts_with(b"PK\x01\x02") {
            return Err(Invalid);
        }
        // Extra fields can override names or sizes. Also exclude entry
        // comments, split archives, encryption and trailing data descriptors.
        if header[30..36] != [0; 6] || short(&header, 6) > 20 {
            return Err(Unsupported);
        }
        let length = usize::from(short(&header, 28));
        let mut buffer = [0; MAX_NAME];
        let name = buffer.get_mut(..length).ok_or(UnsafePath)?;
        read(file, cursor, directory.end, name)?;
        cursor += length as u64;
        let folder = name.ends_with(b"/");
        attributes(&header, folder)?;
        let path = paths.add(name, folder)?;

        let start = u64::from(long(&header, 42));
        let member = local(file, start, directory.start, &header, name)?;
        if folder {
            if member.compressed != 0
                || member.expanded != 0
                || member.crc32 != 0
                || member.deflated
            {
                return Err(Invalid);
            }
            report.directories += 1;
        } else {
            if member.expanded > limits.max_file_bytes {
                return Err(MemberLimit);
            }
            report.expanded_bytes = report
                .expanded_bytes
                .checked_add(member.expanded)
                .filter(|&sum| sum <= limits.max_expanded_bytes)
                .ok_or(ExpansionLimit)?;
            report.largest_file_bytes = report.largest_file_bytes.max(member.expanded);
            report.files += 1;
            report.deflated_files += usize::from(member.deflated);
        }
        entries.push((
            start,
            NamedMember {
                path,
                directory: folder,
                data: member,
                digest: None,
            },
        ));
    }
    if cursor != directory.end || report.files == 0 {
        return Err(Invalid);
    }

    // A central directory can use a different order from the payloads.
    // Require exact coverage, excluding prefixes, gaps and shared regions.
    entries.sort_unstable_by_key(|(start, _)| *start);
    let mut next = 0;
    let mut members = Vec::with_capacity(entries.len());
    for (start, member) in entries {
        if start != next {
            return Err(Invalid);
        }
        next = member.data.offset + member.data.compressed;
        members.push(member);
    }
    if next != directory.start {
        return Err(Invalid);
    }
    Ok((report, members))
}

fn attributes(header: &[u8], directory: bool) -> Result<(), ArchiveError> {
    // Only the DOS and Unix attribute conventions. Many writers supply
    // permission bits with no explicit Unix type.
    if !matches!(header[5], 0 | 3) {
        return Err(Unsupported);
    }
    const DOS_VOLUME: u32 = 0x08;
    const DOS_DIRECTORY: u32 = 0x10;
    const REPARSE_POINT: u32 = 0x400;
    let attrs = long(header, 38);
    let mode = attrs >> 16;
    let kind = mode & 0o170000;
    let expected = if directory { 0o040000 } else { 0o100000 };
    if (kind != 0 && kind != expected)
        || mode & 0o7000 != 0
        || attrs & (DOS_VOLUME | REPARSE_POINT) != 0
        || (!directory && attrs & DOS_DIRECTORY != 0)
    {
        return Err(UnsafePath);
    }
    Ok(())
}

fn local(
    file: &File,
    start: u64,
    end: u64,
    central: &[u8],
    name: &[u8],
) -> Result<Member, ArchiveError> {
    let deflated = match short(central, 10) {
        0 => false,
        8 => true,
        _ => return Err(Unsupported),
    };
    // UTF-8 indicator and DEFLATE compression options only.
    let allowed = if deflated { 0x806 } else { 0x800 };
    if short(central, 8) & !allowed != 0 {
        return Err(Unsupported);
    }
    let compressed = long(central, 20);
    let expanded = long(central, 24);
    if compressed == u32::MAX || expanded == u32::MAX || start == u64::from(u32::MAX) {
        return Err(Unsupported);
    }
    let mut header = [0; LOCAL as usize];
    read(file, start, end, &mut header)?;
    // For this subset the version through extra-field length must be
    // byte-for-byte identical in both records, including the CRC and sizes.
    if !header.starts_with(b"PK\x03\x04") || header[4..] != central[6..32] {
        return Err(Invalid);
    }
    let mut buffer = [0; MAX_NAME];
    let local_name = &mut buffer[..name.len()];
    read(file, start + LOCAL, end, local_name)?;
    if name != local_name {
        return Err(Invalid);
    }
    // All operands originate in ZIP32 fields and are widened before adding.
    let offset = start + LOCAL + name.len() as u64;
    let compressed = u64::from(compressed);
    if offset + compressed > end {
        return Err(Invalid);
    }
    Ok(Member {
        offset,
        compressed,
        expanded: u64::from(expanded),
        crc32: long(central, 16),
        deflated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;

    #[test]
    fn an_oversized_directory_is_refused_before_loading_any_records() {
        let root = Fixture::new();
        let file = File::create_new(root.0.join("sparse")).unwrap();
        let mut trailer = [0; END as usize];
        trailer[..4].copy_from_slice(b"PK\x05\x06");
        trailer[8..12].copy_from_slice(&[1, 0, 1, 0]);
        let directory = MAX_DIRECTORY + 1;
        trailer[12..16].copy_from_slice(&(directory as u32).to_le_bytes());
        file.write_all_at(&trailer, directory).unwrap();
        assert!(matches!(
            Directory::open(&file, directory + END, 1),
            Err(MetadataLimit)
        ));
    }
}

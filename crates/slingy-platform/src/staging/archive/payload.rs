//! Verify one member inside its declared byte range, without moving the
//! staged stream's cursor or materialising the expanded file.
use super::{ArchiveError, Member};
use flate2::{Crc, Decompress, FlushDecompress, Status};
use std::fs::File;
use std::os::unix::fs::FileExt;

const CHUNK: usize = 16 * 1024;

pub(super) fn check(file: &File, member: &Member) -> Result<u64, ArchiveError> {
    let mut crc = Crc::new();
    let expanded = if member.deflated {
        inflate(file, member, &mut crc)?
    } else {
        if member.compressed != member.expanded {
            return Err(ArchiveError::Integrity);
        }
        let mut input = [0; CHUNK];
        let mut read = 0;
        while read < member.compressed {
            let len = refill(file, member, read, &mut input)?;
            crc.update(&input[..len]);
            read += len as u64;
        }
        read
    };
    if expanded != member.expanded || crc.sum() != member.crc32 {
        return Err(ArchiveError::Integrity);
    }
    Ok(expanded)
}

fn refill(
    file: &File,
    member: &Member,
    read: u64,
    buffer: &mut [u8; CHUNK],
) -> Result<usize, ArchiveError> {
    let len = (member.compressed - read).min(CHUNK as u64) as usize;
    let offset = member
        .offset
        .checked_add(read)
        .ok_or(ArchiveError::Invalid)?;
    file.read_exact_at(&mut buffer[..len], offset)
        .map_err(|_| ArchiveError::Storage)?;
    Ok(len)
}

fn inflate(file: &File, member: &Member, crc: &mut Crc) -> Result<u64, ArchiveError> {
    let mut decoder = Decompress::new(false);
    let mut input = [0; CHUNK];
    let mut output = [0; CHUNK];
    let mut unread = 0..0;
    loop {
        if unread.is_empty() {
            // At EOF the decoder can still have pending output.
            unread = 0..refill(file, member, decoder.total_in(), &mut input)?;
        }
        let before = decoder.total_in();
        let produced = decoder.total_out();
        // Even a member declaring zero bytes must end its stream. A single
        // extra output byte suffices to expose an understated length.
        let remaining = member.expanded - produced;
        let limit = remaining.saturating_add(1).min(CHUNK as u64) as usize;
        let status = decoder
            .decompress(
                &input[unread.clone()],
                &mut output[..limit],
                FlushDecompress::None,
            )
            .map_err(|_| ArchiveError::Integrity)?;
        if decoder.total_out() > member.expanded {
            return Err(ArchiveError::Integrity);
        }
        let consumed = (decoder.total_in() - before) as usize;
        let written = (decoder.total_out() - produced) as usize;
        crc.update(&output[..written]);
        if status == Status::StreamEnd {
            // StreamEnd can precede the end of the supplied input.
            return (decoder.total_in() == member.compressed)
                .then_some(decoder.total_out())
                .ok_or(ArchiveError::Integrity);
        }
        if consumed == 0 && written == 0 {
            return Err(ArchiveError::Integrity);
        }
        unread.start += consumed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::{Seek, Write};

    fn framed(payload: &[u8], expected: &[u8], deflated: bool) -> (File, Member) {
        let dir = Fixture::new();
        let mut file = File::create_new(dir.0.join("wheel")).unwrap();
        file.write_all(b"prefix").unwrap();
        let offset = file.stream_position().unwrap();
        file.write_all(payload).unwrap();
        file.write_all(b"suffix").unwrap();
        let mut crc = Crc::new();
        crc.update(expected);
        let member = Member {
            offset,
            compressed: payload.len() as u64,
            expanded: expected.len() as u64,
            crc32: crc.sum(),
            deflated,
        };
        (file, member)
    }

    #[test]
    fn an_empty_member_still_requires_one_complete_deflate_stream() {
        let (file, mut member) = framed(&[3, 0, 3, 0], &[], true);
        for len in 0..=4 {
            member.compressed = len;
            let expected = if len == 2 {
                Ok(0)
            } else {
                Err(ArchiveError::Integrity)
            };
            assert_eq!(check(&file, &member), expected);
        }
    }

    #[test]
    fn checks_across_chunks_leave_the_cursor_untouched() {
        let data = vec![17; 4 * CHUNK];
        let (mut stored, mut plain) = framed(&data, &data, false);
        let position = stored.stream_position().unwrap();
        assert_eq!(check(&stored, &plain), Ok(plain.expanded));
        plain.crc32 ^= 1;
        assert_eq!(check(&stored, &plain), Err(ArchiveError::Integrity));
        assert_eq!(stored.stream_position().unwrap(), position);

        // Exercise both many input chunks and many output chunks from
        // one small input, including an exact multiple of the buffer size.
        for level in [Compression::none(), Compression::default()] {
            let mut encoder = DeflateEncoder::new(Vec::new(), level);
            encoder.write_all(&data).unwrap();
            let (mut file, mut member) = framed(&encoder.finish().unwrap(), &data, true);
            let position = file.stream_position().unwrap();
            assert_eq!(check(&file, &member), Ok(data.len() as u64));
            for length in [0, 1, data.len() - 1, data.len() + 1] {
                member.expanded = length as u64;
                assert_eq!(check(&file, &member), Err(ArchiveError::Integrity));
            }
            member.expanded = data.len() as u64;
            member.compressed -= 1;
            assert_eq!(check(&file, &member), Err(ArchiveError::Integrity));
            member.compressed += 2;
            assert_eq!(check(&file, &member), Err(ArchiveError::Integrity));
            assert_eq!(file.stream_position().unwrap(), position);
        }
    }
}

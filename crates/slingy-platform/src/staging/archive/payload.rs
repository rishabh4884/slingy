//! Verify one member inside its declared byte range, without moving the
//! staged stream's cursor or materialising the expanded file.
use super::{ArchiveError, Member};
use flate2::{Crc, Decompress, FlushDecompress, Status};
use std::fs::File;
use std::os::unix::fs::FileExt;

const CHUNK: usize = 16 * 1024;

pub(super) fn check(file: &File, member: &Member) -> Result<u64, ArchiveError> {
    visit(file, member, |_| {})
}

/// Inspect bounded, nonempty chunks in order. Observations are provisional
/// until the complete stream, its length and its checksum have passed.
pub(super) fn visit(
    file: &File,
    member: &Member,
    mut consume: impl FnMut(&[u8]),
) -> Result<u64, ArchiveError> {
    try_visit(file, member, |chunk| {
        consume(chunk);
        Ok(())
    })
}

/// As with `visit`, discard any partial output on failure. A sink error
/// stops the stream immediately, including on the last output chunk.
pub(super) fn try_visit<E: From<ArchiveError>>(
    file: &File,
    member: &Member,
    mut consume: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<u64, E> {
    let mut crc = Crc::new();
    let mut inspect = |chunk: &[u8]| -> Result<(), E> {
        if !chunk.is_empty() {
            crc.update(chunk);
            consume(chunk)?;
        }
        Ok(())
    };
    let expanded = if member.deflated {
        inflate(file, member, inspect)?
    } else {
        if member.compressed != member.expanded {
            return Err(ArchiveError::Integrity.into());
        }
        let mut input = [0; CHUNK];
        let mut read = 0;
        while read < member.compressed {
            let len = refill(file, member, read, &mut input)?;
            inspect(&input[..len])?;
            read += len as u64;
        }
        read
    };
    if expanded != member.expanded || crc.sum() != member.crc32 {
        return Err(ArchiveError::Integrity.into());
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

fn inflate<E: From<ArchiveError>>(
    file: &File,
    member: &Member,
    mut inspect: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<u64, E> {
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
            return Err(ArchiveError::Integrity.into());
        }
        let consumed = (decoder.total_in() - before) as usize;
        let written = (decoder.total_out() - produced) as usize;
        inspect(&output[..written])?;
        if status == Status::StreamEnd {
            // StreamEnd can precede the end of the supplied input.
            return (decoder.total_in() == member.compressed)
                .then_some(decoder.total_out())
                .ok_or_else(|| ArchiveError::Integrity.into());
        }
        if consumed == 0 && written == 0 {
            return Err(ArchiveError::Integrity.into());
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
            assert_eq!(visit(&file, &member, |_| panic!("empty payload")), expected);
        }
    }

    #[test]
    fn visitors_see_only_bounded_chunks_and_must_still_wait_for_the_checksum() {
        let data: Vec<_> = (0..2 * CHUNK + 17).map(|n| (n % 251) as u8).collect();
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&data).unwrap();
        let compressed = encoder.finish().unwrap();
        for (file, mut member) in [
            framed(&data, &data, false),
            framed(&compressed, &data, true),
        ] {
            let observe = |member: &Member| {
                let mut seen = 0;
                let result = visit(&file, member, |part| {
                    assert!((1..=CHUNK).contains(&part.len()));
                    assert_eq!(part, &data[seen..seen + part.len()]);
                    seen += part.len();
                    assert!(seen as u64 <= member.expanded);
                });
                (result, seen)
            };
            assert_eq!(observe(&member), (Ok(data.len() as u64), data.len()));
            member.crc32 ^= 1;
            assert_eq!(observe(&member), (Err(ArchiveError::Integrity), data.len()));
            member.crc32 ^= 1;
            for length in [0, 1, CHUNK + 2, data.len() - 1] {
                member.expanded = length as u64;
                assert_eq!(observe(&member).0, Err(ArchiveError::Integrity));
            }
        }
    }

    #[test]
    fn a_sink_failure_stops_stored_and_deflated_streams_immediately() {
        #[derive(Debug, PartialEq, Eq)]
        enum Failure {
            Cancelled,
            Archive(ArchiveError),
        }
        impl From<ArchiveError> for Failure {
            fn from(error: ArchiveError) -> Self {
                Self::Archive(error)
            }
        }

        let data = vec![7; 3 * CHUNK + 1];
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&data).unwrap();
        let compressed = encoder.finish().unwrap();
        for (mut file, mut member) in [
            framed(&data, &data, false),
            framed(&compressed, &data, true),
        ] {
            let position = file.stream_position().unwrap();
            // The final checksum must never mask a sink error.
            member.crc32 ^= 1;
            for stop in [1, CHUNK + 1, data.len()] {
                let mut seen = 0;
                let result = try_visit(&file, &member, |chunk| {
                    assert!(seen < stop, "callback after cancellation");
                    seen += chunk.len();
                    if seen >= stop {
                        return Err(Failure::Cancelled);
                    }
                    Ok(())
                });
                assert_eq!(result, Err(Failure::Cancelled));
                assert_eq!(file.stream_position().unwrap(), position);
            }
            assert_eq!(
                try_visit(&file, &member, |_| Ok(())),
                Err(Failure::Archive(ArchiveError::Integrity))
            );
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

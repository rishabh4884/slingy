//! Strict readers for the fixed trial's metadata and decoded frame checksums.
use sha2::{Digest, Sha256};
use slingy_core::inspection::plan::Measurement;
use std::collections::BTreeMap;
use std::time::Duration;

fn unsigned(value: &str) -> Option<u64> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn seconds(value: &str) -> Option<Duration> {
    let (whole, nanos) = match value.split_once('.') {
        Some((whole, digits)) if (1..=9).contains(&digits.len()) => (
            whole,
            unsigned(digits)? as u32 * 10u32.pow(9 - digits.len() as u32),
        ),
        Some(_) => return None,
        None => (value, 0),
    };
    let duration = Duration::new(unsigned(whole)?, nanos);
    (!duration.is_zero()).then_some(duration)
}

pub(super) fn measurement(probe: &str, expected_frames: u64) -> Option<Measurement<'_>> {
    let mut fields = BTreeMap::new();
    for line in probe.lines() {
        let (key, value) = line.split_once('=')?;
        if fields.len() == 5 || fields.insert(key, value).is_some() {
            return None;
        }
    }
    let codec = *fields.get("codec_name")?;
    let width = unsigned(fields.get("width")?)?;
    let height = unsigned(fields.get("height")?)?;
    let duration = seconds(fields.get("duration")?)?;
    if expected_frames == 0
        || unsigned(fields.get("nb_read_frames")?)? != expected_frames
        || width == 0
        || height == 0
        || codec.is_empty()
        || !codec
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    Some(Measurement::Video {
        codec,
        width,
        height,
        duration,
    })
}

const WIDTH: usize = 1920;
const HEIGHT: usize = 1080;
const FRAME_BYTES: usize = WIDTH * HEIGHT * 3 / 2;

fn frame_matches(level: u8, hex: &str) -> bool {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let mut hash = Sha256::new();
    // YUV420p has a full luma plane and two quarter-sized chroma planes.
    // Feed whole rows, keeping memory independent of the frame count.
    for (byte, rows) in [(level, HEIGHT), (128, HEIGHT / 2)] {
        let row = [byte; WIDTH];
        for _ in 0..rows {
            hash.update(row.as_slice());
        }
    }
    hash.finalize()
        .iter()
        .enumerate()
        .all(|(i, &byte)| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16) == Ok(byte))
}

pub(super) fn pixels_match(framehash: &str, levels: &[u8]) -> bool {
    if levels.len() != 30 {
        return false;
    }
    let mut rows = framehash.lines().peekable();
    let mut algorithm = false;
    let mut timebase = false;
    while let Some(header) = rows.next_if(|line| line.starts_with('#')) {
        if header.starts_with("#hash:") {
            if algorithm || header != "#hash: SHA256" {
                return false;
            }
            algorithm = true;
        }
        if header.starts_with("#tb ") {
            if timebase || header != "#tb 0: 1/1" {
                return false;
            }
            timebase = true;
        }
    }
    if !algorithm || !timebase || rows.clone().count() != levels.len() {
        return false;
    }
    rows.zip(levels).enumerate().all(|(i, (row, &level))| {
        let mut fields = row.split(',').map(str::trim);
        fields.next() == Some("0")
            && fields.next().and_then(unsigned) == Some(i as u64)
            && fields.next().and_then(unsigned) == Some(i as u64)
            && fields.next() == Some("1")
            && fields.next().and_then(unsigned) == Some(FRAME_BYTES as u64)
            && fields.next().is_some_and(|hex| frame_matches(level, hex))
            && fields.next().is_none()
    })
}

#[test]
fn one_complete_stream_with_exact_duration_is_required() {
    let valid =
        "codec_name=h264\nwidth=1920\nheight=1080\nduration=30.000000001\nnb_read_frames=30\n";
    assert!(matches!(measurement(valid, 30), Some(Measurement::Video {
        codec: "h264", width: 1920, height: 1080, duration
    }) if duration == Duration::new(30, 1)));
    for invalid in [
        format!("{valid}width=1920\n"),
        format!("{valid}extra=1\n"),
        valid.replace("width=1920\n", ""),
        valid.replace("height=1080", "height=0"),
        valid.replace("nb_read_frames=30", "nb_read_frames=29"),
        valid.replace("30.000000001", "30.0000000001"),
        valid.replace("30.000000001", "18446744073709551616"),
        valid.replace("30.000000001", "N/A"),
    ] {
        assert!(measurement(&invalid, 30).is_none());
    }
    let partial = valid.replace("nb_read_frames=30", "nb_read_frames=12");
    assert!(measurement(&partial, 30).is_none());
    assert!(measurement(&partial, 12).is_some());
    assert!(measurement(&partial.replace("=12", "=0"), 0).is_none());
}

#[test]
fn an_incomplete_or_mistimed_frame_list_is_insufficient() {
    let header = "#hash: SHA256\n#tb 0: 1/1\n";
    let row = "0, 1, 0, 1, 3110400, bad\n";
    assert!(!pixels_match(header, &[16; 30]));
    assert!(!pixels_match(
        &format!("{header}{}", row.repeat(30)),
        &[16; 30]
    ));
    assert!(!pixels_match(
        &format!("{header}{}", row.repeat(30)),
        &[16; 29]
    ));
}

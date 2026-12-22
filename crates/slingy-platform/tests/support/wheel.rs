//! Synthetic wheels shared by archive trials and registration race tests.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use flate2::{Compression, Crc, write::DeflateEncoder};
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, io::Write as _};

pub(crate) fn make_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
    let mut zip = Vec::new();
    let mut directory = Vec::new();
    for &(name, plain, deflated) in entries {
        let compressed;
        let (method, payload) = if deflated {
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(plain).unwrap();
            compressed = encoder.finish().unwrap();
            (8, compressed.as_slice())
        } else {
            (0, plain)
        };
        let mut crc = Crc::new();
        crc.update(plain);
        let offset = zip.len() as u32;
        let mut shared = Vec::new();
        for value in [20u16, 0, method, 0, 33] {
            shared.extend(value.to_le_bytes());
        }
        for value in [crc.sum(), payload.len() as u32, plain.len() as u32] {
            shared.extend(value.to_le_bytes());
        }
        shared.extend((name.len() as u16).to_le_bytes());
        shared.extend(0u16.to_le_bytes());

        zip.extend(b"PK\x03\x04");
        zip.extend(&shared);
        zip.extend(name.as_bytes());
        zip.extend(payload);

        directory.extend(b"PK\x01\x02");
        directory.extend(0x0314u16.to_le_bytes());
        directory.extend(&shared);
        directory.extend([0; 6]);
        let mode = if name.ends_with('/') {
            0o040755u32
        } else {
            0o100644u32
        };
        directory.extend((mode << 16).to_le_bytes());
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let offset = zip.len() as u32;
    zip.extend(&directory);
    zip.extend(b"PK\x05\x06");
    zip.extend([0; 4]);
    let count = u16::try_from(entries.len()).unwrap();
    zip.extend(count.to_le_bytes());
    zip.extend(count.to_le_bytes());
    zip.extend((directory.len() as u32).to_le_bytes());
    zip.extend(offset.to_le_bytes());
    zip.extend([0; 2]);
    zip
}

pub(crate) fn build_release(
    name: &str,
    version: &str,
    paths: &[&str],
    pure: bool,
    tag: &str,
) -> Vec<u8> {
    let info = format!("{name}-{version}.dist-info");
    let meta = format!("{info}/METADATA");
    let tags = format!("{info}/WHEEL");
    let record = format!("{info}/RECORD");
    let metadata = format!("Metadata-Version: 2.1\nName: {name}\nVersion: {version}\n");
    let wheel = format!("Wheel-Version: 1.0\nRoot-Is-Purelib: {pure}\nTag: {tag}\n");
    let mut entries: Vec<(&str, &[u8], bool)> = vec![
        (&meta, metadata.as_bytes(), true),
        (&tags, wheel.as_bytes(), false),
    ];
    for &name in paths {
        let data = if name.ends_with('/') {
            &[][..]
        } else {
            &b"payload\n"[..]
        };
        entries.push((name, data, false));
    }
    let mut rows = String::new();
    for &(name, data, _) in &entries {
        if !name.ends_with('/') {
            let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(data));
            writeln!(rows, "{name},sha256={digest},{}", data.len()).unwrap();
        }
    }
    writeln!(rows, "{record},,").unwrap();
    entries.push((&record, rows.as_bytes(), true));
    make_zip(&entries)
}

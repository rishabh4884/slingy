//! A lock can pin a malformed archive. Review only the private staged copy.
use super::{DATA, File, Fixture, Read, StagedWheel, stage_wheel};
use flate2::{Compression, Crc, write::DeflateEncoder};
use sha2::{Digest, Sha256};
use slingy_platform::staging::{ArchiveError, ArchiveLimits};
use std::{fmt::Write as _, io::Write as _};

const FIRST: &str = "pkg/canary.txt";
const SECOND: &str = "pkg/helper.bin";
const EXPANDED: &[u8] = &[42; 4096];
const LOCAL_HEADER: usize = 30;
const DIRECTORY_HEADER: usize = 46;
const END_RECORD: usize = 22;

// Produce a small ZIP32 with independent local and central records. Its
// two payloads use different methods and have the same parent directory.
fn archive(first: &str, second: &str) -> Vec<u8> {
    let stored = if first.ends_with('/') { &[][..] } else { DATA };
    make_zip(&[(first, stored, false), (second, EXPANDED, true)])
}

pub(super) fn make_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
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

pub(super) fn staged(fixture: &Fixture, bytes: &[u8]) -> StagedWheel {
    let mut digest = String::new();
    for byte in Sha256::digest(bytes) {
        write!(&mut digest, "{byte:02x}").unwrap();
    }
    let size = bytes.len() as u64;
    let candidate = fixture.with_pin(Some(size), &digest);
    let dir = File::open(fixture.0.join("scratch")).unwrap();
    stage_wheel(&dir, &candidate, bytes, size).unwrap()
}

fn limits(bytes: &[u8]) -> ArchiveLimits {
    ArchiveLimits {
        max_archive_bytes: bytes.len() as u64,
        max_entries: 2,
        max_file_bytes: EXPANDED.len() as u64,
        max_expanded_bytes: (DATA.len() + EXPANDED.len()) as u64,
    }
}

#[test]
fn reviewing_a_partially_read_wheel_checks_each_budget_and_preserves_the_cursor() {
    let fixture = Fixture::new();
    let bytes = archive(FIRST, SECOND);
    let mut wheel = staged(&fixture, &bytes);
    let mut prefix = [0; 7];
    wheel.read_exact(&mut prefix).unwrap();
    assert_eq!(prefix, bytes[..7]);

    let exact = limits(&bytes);
    let report = wheel.review_expansion(exact).unwrap();
    assert_eq!(report.archive_bytes, bytes.len() as u64);
    assert_eq!(
        (report.files, report.directories, report.deflated_files),
        (2, 0, 1)
    );
    assert_eq!(report.expanded_bytes, exact.max_expanded_bytes);
    assert_eq!(report.largest_file_bytes, exact.max_file_bytes);
    assert!(report.expanded_bytes > report.archive_bytes);
    assert!(!format!("{report:?}").contains("canary"));
    fixture.check();

    let check = |budget, expected| {
        assert_eq!(wheel.review_expansion(budget), Err(expected));
        fixture.check();
    };
    check(
        ArchiveLimits {
            max_archive_bytes: exact.max_archive_bytes - 1,
            ..exact
        },
        ArchiveError::ArchiveLimit,
    );
    check(
        ArchiveLimits {
            max_entries: 1,
            ..exact
        },
        ArchiveError::EntryLimit,
    );
    check(
        ArchiveLimits {
            max_file_bytes: exact.max_file_bytes - 1,
            ..exact
        },
        ArchiveError::MemberLimit,
    );
    check(
        ArchiveLimits {
            max_expanded_bytes: exact.max_expanded_bytes - 1,
            ..exact
        },
        ArchiveError::ExpansionLimit,
    );
    let mut tail = Vec::new();
    wheel.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, bytes[7..]);
}

fn reject(bytes: &[u8], expected: ArchiveError) {
    let fixture = Fixture::new();
    let mut wheel = staged(&fixture, bytes);
    // Allow both entries their full per-file limit so a malformed layout
    // cannot be rejected solely for exceeding the fixture's exact size.
    let budget = limits(bytes);
    let error = wheel
        .review_expansion(ArchiveLimits {
            max_expanded_bytes: budget.max_file_bytes * budget.max_entries as u64,
            ..budget
        })
        .unwrap_err();
    assert_eq!(error, expected);
    assert!(!format!("{error:?} {error}").contains("canary"));
    let mut original = Vec::new();
    wheel.read_to_end(&mut original).unwrap();
    assert_eq!(original, bytes);
    fixture.check();
    assert!(!fixture.0.join("canary").exists());
}

#[test]
fn review_rejects_unsafe_destinations_even_when_the_lock_matches() {
    for name in ["../canary", "/canary", "pkg\\canary", "pkg/../canary"] {
        reject(&archive(name, SECOND), ArchiveError::UnsafePath);
    }
    for (first, second) in [
        (FIRST, FIRST),
        ("pkg", FIRST),
        (FIRST, "pkg"),
        (FIRST, "Pkg/helper.bin"),
    ] {
        reject(&archive(first, second), ArchiveError::Conflict);
    }
    let mut bytes = archive(FIRST, SECOND);
    let attributes = bytes.len() - END_RECORD - DIRECTORY_HEADER - SECOND.len() + 38;
    bytes[attributes..attributes + 4].copy_from_slice(&(0o120777u32 << 16).to_le_bytes());
    reject(&bytes, ArchiveError::UnsafePath);
}

#[test]
fn matching_outer_digests_cannot_hide_a_changed_local_name_or_damaged_payload() {
    let mut bytes = archive(FIRST, SECOND);
    bytes[LOCAL_HEADER] ^= 1;
    reject(&bytes, ArchiveError::Invalid);
    bytes[LOCAL_HEADER] ^= 1;
    bytes[LOCAL_HEADER + FIRST.len()] ^= 1;
    reject(&bytes, ArchiveError::Integrity);
}

#[test]
fn a_bad_destination_in_the_last_entry_stops_review_before_the_first_payload() {
    let mut bytes = archive(FIRST, "../canary");
    bytes[LOCAL_HEADER + FIRST.len()] ^= 1;
    reject(&bytes, ArchiveError::UnsafePath);
}

#[test]
fn agreeing_size_fields_do_not_authorise_more_deflated_output() {
    let mut bytes = archive(FIRST, SECOND);
    let second_local = LOCAL_HEADER + FIRST.len() + DATA.len();
    let second_central = bytes.len() - END_RECORD - DIRECTORY_HEADER - SECOND.len();
    for field in [second_local + 22, second_central + 24] {
        bytes[field..field + 4].copy_from_slice(&1u32.to_le_bytes());
    }
    reject(&bytes, ArchiveError::Integrity);
}

#[test]
fn directory_order_can_differ_from_physical_order_and_explicit_folders_count() {
    let fixture = Fixture::new();
    let mut bytes = archive("pkg/", SECOND);
    let end = bytes.len() - END_RECORD;
    let names = end - 2 * DIRECTORY_HEADER - 4 - SECOND.len();
    bytes[names..end].rotate_left(DIRECTORY_HEADER + 4);
    let wheel = staged(&fixture, &bytes);
    let report = wheel.review_expansion(limits(&bytes)).unwrap();
    assert_eq!((report.directories, report.files), (1, 1));
    assert_eq!(report.expanded_bytes, EXPANDED.len() as u64);
    assert_eq!(
        wheel.review_expansion(ArchiveLimits {
            max_entries: 1,
            ..limits(&bytes)
        }),
        Err(ArchiveError::EntryLimit)
    );
}

#[test]
fn require_exact_coverage_of_data_and_directory_even_when_both_headers_agree() {
    let original = archive(FIRST, SECOND);
    let end = original.len() - END_RECORD;
    let start = end - 2 * DIRECTORY_HEADER - FIRST.len() - SECOND.len();
    for extent in [DATA.len() - 1, DATA.len() + 1] {
        let mut bytes = original.clone();
        for at in [18, 22, start + 20, start + 24] {
            bytes[at..at + 4].copy_from_slice(&(extent as u32).to_le_bytes());
        }
        reject(&bytes, ArchiveError::Invalid);
    }
    let mut truncated_count = original.clone();
    truncated_count[end + 8..end + 12].copy_from_slice(&[1, 0, 1, 0]);
    reject(&truncated_count, ArchiveError::Invalid);
    reject(&original[..end], ArchiveError::Invalid);
    reject(&original[..END_RECORD - 1], ArchiveError::Invalid);
}

#[test]
fn unreviewed_zip_features_cannot_fall_back_to_ordinary_files() {
    let original = archive(FIRST, SECOND);
    let end = original.len() - END_RECORD;
    let start = end - 2 * DIRECTORY_HEADER - FIRST.len() - SECOND.len();
    // Encryption, data descriptor, unsupported method, extra field,
    // split directory and ZIP64 sentinel, respectively.
    for (at, value) in [
        (start + 8, 1u16),
        (start + 8, 8),
        (start + 10, 12),
        (start + 30, 1),
        (end + 4, 1),
        (end + 10, u16::MAX),
    ] {
        let mut bytes = original.clone();
        bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
        reject(&bytes, ArchiveError::Unsupported);
    }
}

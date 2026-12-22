//! ZIP checks and a fresh lock pin can both pass with a stale inner RECORD.
use super::archive::{make_zip, staged};
use super::{Fixture, Read};
use slingy_platform::staging::{ArchiveError, ArchiveLimits};

const RECORD: &str = "pkg-1.dist-info/RECORD";
type Entry<'a> = (&'a str, &'a [u8], bool);
const FILES: &[Entry<'_>] = &[
    ("pkg/", b"", false),
    ("pkg/canary.py", b"answer = 42\n", true),
    ("pkg/empty.py", b"", false),
    (
        "pkg-1.dist-info/WHEEL",
        b"Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n",
        false,
    ),
    (
        "pkg-1.dist-info/METADATA",
        b"Metadata-Version: 2.1\nName: pkg\nVersion: 1\n\n",
        true,
    ),
];
// Independent Python hashlib pins. Rows deliberately differ from ZIP order.
const ROWS: &str = concat!(
    "pkg/empty.py,sha256=47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU,0\n",
    "pkg-1.dist-info/METADATA,sha256=nc59k3yF4VYfEBwozq37VCqKTnDZv1X9uBN3KNwLnI4,44\n",
    "pkg-1.dist-info/WHEEL,sha256=JCVX9z8V-js2aV5qmQR2E3fiCs-Yu3vPO91cCBmO1JM,59\n",
    "pkg/canary.py,sha256=CndQInRPZMNShj8WXy4SWJhBmZm8V8gyBHcgNtDvay4,12\n",
    "pkg-1.dist-info/RECORD,,\n",
);
const LIMITS: ArchiveLimits = ArchiveLimits {
    max_archive_bytes: 4096,
    max_entries: 8,
    max_file_bytes: 1024,
    max_expanded_bytes: 2048,
};

fn wheel(files: &[Entry<'_>], rows: &str) -> Vec<u8> {
    let mut entries = files.to_vec();
    entries.insert(0, (RECORD, rows.as_bytes(), true));
    make_zip(&entries)
}

fn reject(bytes: &[u8], expected: ArchiveError) {
    let fixture = Fixture::new();
    let mut copy = staged(&fixture, bytes);
    copy.review_expansion(LIMITS).unwrap();
    let error = copy.verify_record(LIMITS).unwrap_err();
    assert_eq!(error, expected);
    let message = format!("{error:?} {error}");
    assert!(!message.contains("canary") && !message.contains("CndQInRP"));
    let mut original = vec![];
    copy.read_to_end(&mut original).unwrap();
    assert_eq!(original, bytes);
    fixture.check();
}

#[test]
fn verify_files_by_path_including_empty_files_and_leave_the_stream_untouched() {
    let fixture = Fixture::new();
    let bytes = wheel(FILES, &ROWS.replace('\n', "\r\n"));
    let mut copy = staged(&fixture, &bytes);
    copy.read_exact(&mut [0; 5]).unwrap();
    let report = copy.verify_record(LIMITS).unwrap();
    assert_eq!(report.archive, copy.review_expansion(LIMITS).unwrap());
    assert_eq!(report.hashed_files, 4);
    assert_eq!((report.archive.files, report.archive.directories), (5, 1));
    assert!(!format!("{report:?}").contains("canary"));
    let budget = ArchiveLimits {
        max_expanded_bytes: report.archive.expanded_bytes - 1,
        ..LIMITS
    };
    assert_eq!(
        copy.verify_record(budget).unwrap_err(),
        ArchiveError::ExpansionLimit
    );
    let mut rest = vec![];
    copy.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, bytes[5..]);
    fixture.check();
}

#[test]
fn fresh_outer_checks_cannot_hide_changed_contents_or_an_incorrect_record_size() {
    let mut changed = FILES.to_vec();
    changed[1].1 = b"answer = 41\n";
    reject(&wheel(&changed, ROWS), ArchiveError::RecordMismatch);
    reject(
        &wheel(FILES, &ROWS.replace(",12\n", ",13\n")),
        ArchiveError::RecordMismatch,
    );
}

#[test]
fn require_exactly_one_row_per_file_and_an_empty_self_row() {
    let first = ROWS.lines().next().unwrap();
    let second = ROWS.lines().nth(1).unwrap();
    for rows in [
        ROWS[first.len() + 1..].to_owned(),
        ROWS.replace(second, first),
        format!("{ROWS}{}\n", first.replace("empty", "extra")),
        ROWS.replace("canary.py", "CANARY.py"),
        ROWS.replace("sha256=", ""),
        // Reject padding, nonzero unused bits and the ordinary Base64 alphabet.
        ROWS.replace("NwLnI4,", "NwLnI4=,"),
        ROWS.replace("NwLnI4,", "NwLnI5,"),
        ROWS.replace("CndQInRP", "Cnd+InRP"),
        ROWS.replace(",12\n", ",012\n"),
        ROWS.replace("pkg-1.dist-info/RECORD,,\n", ""),
        ROWS.replace("RECORD,,", "RECORD,,1"),
    ] {
        reject(&wheel(FILES, &rows), ArchiveError::InvalidRecord);
    }
    for rows in [
        ROWS.replace("sha256=", "sha512="),
        ROWS.replace("pkg/canary.py", "\"pkg/canary.py\""),
    ] {
        reject(&wheel(FILES, &rows), ArchiveError::Unsupported);
    }
}

#[test]
fn all_required_metadata_must_share_one_root_even_when_the_rows_agree() {
    reject(&make_zip(FILES), ArchiveError::InvalidRecord);
    for index in [3, 4] {
        let mut files = FILES.to_vec();
        let (name, _, _) = files.remove(index);
        let rows = ROWS
            .lines()
            .filter(|row| !row.starts_with(name))
            .collect::<Vec<_>>()
            .join("\n");
        reject(&wheel(&files, &rows), ArchiveError::InvalidRecord);
    }
    let mut files = FILES.to_vec();
    let other = "other-1.dist-info/WHEEL";
    files.push((other, FILES[3].1, false));
    let row = ROWS
        .lines()
        .find(|row| row.starts_with(FILES[3].0))
        .unwrap();
    let rows = format!("{ROWS}{}\n", row.replace(FILES[3].0, other));
    reject(&wheel(&files, &rows), ArchiveError::InvalidRecord);
}

#[test]
fn bound_the_manifest_before_decoding_and_refuse_unhandled_sidecars() {
    let mut bytes = wheel(FILES, ROWS);
    // The first entry is RECORD. Put the same false expanded length in
    // both headers, within the caller's payload budget but over the stricter
    // manifest cap. MetadataLimit must precede an attempted decode.
    let offset = bytes.len() - 22 + 16;
    let directory = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
    for at in [22, directory + 24] {
        bytes[at..at + 4].copy_from_slice(&(4 * 1024 * 1024 + 1u32).to_le_bytes());
    }
    let fixture = Fixture::new();
    let copy = staged(&fixture, &bytes);
    let generous = ArchiveLimits {
        max_file_bytes: 8 * 1024 * 1024,
        max_expanded_bytes: 8 * 1024 * 1024,
        ..LIMITS
    };
    assert_eq!(
        copy.verify_record(generous),
        Err(ArchiveError::MetadataLimit)
    );
    for signature in ["pkg-1.dist-info/RECORD.jws", "pkg-1.dist-info/RECORD.p7s"] {
        let mut entries = FILES.to_vec();
        entries.push((signature, b"signature", false));
        reject(&wheel(&entries, ROWS), ArchiveError::Unsupported);
    }
}

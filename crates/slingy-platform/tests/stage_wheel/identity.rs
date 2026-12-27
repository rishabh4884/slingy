//! A complete RECORD can describe a different release than the lock selected.
use super::archive::{make_zip, staged};
use super::{Fixture, Read};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use slingy_platform::staging::{ArchiveError, ArchiveLimits, StagedWheel};
use std::fmt::Write;

const LIMITS: ArchiveLimits = ArchiveLimits {
    max_archive_bytes: 4096,
    max_entries: 4,
    max_file_bytes: 1024,
    max_expanded_bytes: 2048,
};
const RELEASE: &str = "pkg-1";
const METADATA: &str = "Metadata-Version: 2.1\nName: Pkg\nVersion: 1\n";
const WHEEL: &str = "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n";
const MODULE: &[u8] = b"answer = 42\n";

// Regenerate all metadata pins, even for wrong names or malformed headers.
// Only the module's contents can diverge from this manifest.
fn build(release: &str, metadata: &str, wheel: &str, module: &[u8]) -> Vec<u8> {
    let info = format!("{release}.dist-info");
    let meta = format!("{info}/METADATA");
    let tags = format!("{info}/WHEEL");
    let record = format!("{info}/RECORD");
    let mut rows = String::new();
    for (path, bytes) in [
        (meta.as_str(), metadata.as_bytes()),
        (tags.as_str(), wheel.as_bytes()),
        ("canary.py", MODULE),
    ] {
        let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(bytes));
        writeln!(rows, "{path},sha256={digest},{}", bytes.len()).unwrap();
    }
    writeln!(rows, "{record},,").unwrap();
    make_zip(&[
        (&meta, metadata.as_bytes(), true),
        (&tags, wheel.as_bytes(), false),
        ("canary.py", module, true),
        (&record, rows.as_bytes(), true),
    ])
}

pub(super) fn with_requirements(fields: &str) -> (Fixture, StagedWheel) {
    let fixture = Fixture::new();
    let metadata = format!("{METADATA}{fields}").replace('\n', "\r\n");
    // Only the METADATA file may contribute requirements.
    let wheel = format!("{WHEEL}Requires: canary\n");
    let copy = staged(&fixture, &build(RELEASE, &metadata, &wheel, MODULE));
    (fixture, copy)
}

fn reject(release: &str, metadata: &str, wheel: &str) -> ArchiveError {
    let fixture = Fixture::new();
    let copy = staged(&fixture, &build(release, metadata, wheel, MODULE));
    copy.verify_record(LIMITS).unwrap();
    let error = copy.verify_identity(LIMITS).unwrap_err();
    let message = format!("{error:?} {error}");
    for value in ["canary", ".dist-info/", "cp312", "py3-none-any"] {
        assert!(!message.contains(value));
    }
    fixture.check();
    error
}

#[test]
fn match_the_lock_and_ignore_header_lookalikes_in_the_description() {
    let metadata = format!("{METADATA}Summary: Sample\n\nName: canary\nVersion: 2\n");
    let bytes = build(
        RELEASE,
        &metadata.replace('\n', "\r\n"),
        &WHEEL.replace('\n', "\r\n"),
        MODULE,
    );
    let fixture = Fixture::new();
    let mut copy = staged(&fixture, &bytes);
    copy.read_exact(&mut [0; 7]).unwrap();
    let report = copy.verify_identity(LIMITS).unwrap();
    assert_eq!(report.record, copy.verify_record(LIMITS).unwrap());
    assert_eq!(report.record.hashed_files, 3);
    assert!(report.root_is_purelib);
    assert!(!format!("{report:?}").contains("canary"));
    let mut rest = vec![];
    copy.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, bytes[7..]);
    fixture.check();
}

#[test]
fn bind_both_release_labels_and_the_build_tag_to_the_original_candidate() {
    let other = METADATA.replace("Pkg", "canary");
    let newer = METADATA.replace("Version: 1", "Version: 2");
    for error in [
        reject("canary-1", &other, WHEEL),
        reject("pkg-2", &newer, WHEEL),
        reject("canary-1", METADATA, WHEEL),
        reject(RELEASE, &other, WHEEL),
        reject(RELEASE, &newer, WHEEL),
        reject(RELEASE, METADATA, &WHEEL.replace("py3", "cp312")),
        reject(RELEASE, METADATA, &format!("{WHEEL}Build: 2\n")),
    ] {
        assert_eq!(error, ArchiveError::IdentityMismatch);
    }
}

#[test]
fn reject_missing_duplicated_folded_or_ambiguous_fields() {
    for metadata in [
        METADATA.replace("Metadata-Version: 2.1\n", ""),
        METADATA.replace("2.1", "2.0"),
        METADATA.replace("Name:", "Name :"),
        METADATA.replace("Name:", "Unrelated: text\rName:"),
        METADATA.replace("Name:", "Unrelated: \0\nName:"),
        METADATA.replace("Name: Pkg\n", ""),
        METADATA.replace("Version: 1\n", ""),
        format!("{METADATA}nAmE: Pkg\n"),
        format!("{METADATA}Version: 1\n"),
        METADATA.replace("Name: Pkg", "Name: Pkg\n canary"),
        "Metadata-Version: 2.1\n\nName: Pkg\nVersion: 1\n".into(),
    ] {
        reject(RELEASE, &metadata, WHEEL);
    }
    for wheel in [
        WHEEL.replace("Wheel-Version: 1.0\n", ""),
        WHEEL.replace("1.0", "2.0"),
        WHEEL.replace("Root-Is-Purelib: true\n", ""),
        WHEEL.replace("true", "unknown"),
        format!("{WHEEL}Build: 1\nBuild: 1\n"),
        WHEEL.replace("Tag: py3-none-any\n", ""),
        WHEEL.replace("py3", "py2.py3"),
        format!("{WHEEL}tag: py3-none-any\n"),
        format!("{WHEEL}\tcanary\n"),
    ] {
        reject(RELEASE, METADATA, &wheel);
    }
}

#[test]
fn preserve_non_identity_headers_and_report_the_declared_placement_only() {
    let metadata = format!(
        "{METADATA}License: line one\n line two\nRequires-Dist: first\nRequires-Dist: second\n"
    );
    let wheel = WHEEL.replace("true", "false");
    let fixture = Fixture::new();
    let bytes = build(RELEASE, &metadata, &wheel, MODULE);
    let copy = staged(&fixture, &bytes);
    assert!(!copy.verify_identity(LIMITS).unwrap().root_is_purelib);
}

#[test]
fn bound_metadata_even_when_the_archive_and_record_are_valid() {
    fn pad(header: &str, length: usize) -> String {
        let mut text = format!("{header}Extra: ");
        text.push_str(&"x".repeat(length - text.len()));
        text
    }

    let limits = ArchiveLimits {
        max_archive_bytes: 2 * 1024 * 1024,
        max_file_bytes: 2 * 1024 * 1024,
        max_expanded_bytes: 2 * 1024 * 1024,
        ..LIMITS
    };
    for extra in [0, 1] {
        for (metadata, wheel) in [
            (pad(METADATA, 1024 * 1024 + extra), WHEEL.to_owned()),
            (METADATA.to_owned(), pad(WHEEL, 64 * 1024 + extra)),
        ] {
            let fixture = Fixture::new();
            let copy = staged(&fixture, &build(RELEASE, &metadata, &wheel, MODULE));
            let record = copy.verify_record(limits).unwrap();
            if extra == 0 {
                assert_eq!(copy.verify_identity(limits).unwrap().record, record);
            } else {
                assert_eq!(
                    copy.verify_identity(limits),
                    Err(ArchiveError::MetadataLimit)
                );
            }
        }
    }
}

#[test]
fn matching_metadata_cannot_hide_a_stale_module_pin() {
    let fixture = Fixture::new();
    let bytes = build(RELEASE, METADATA, WHEEL, b"answer = 41\n");
    let copy = staged(&fixture, &bytes);
    copy.review_expansion(LIMITS).unwrap();
    assert_eq!(
        copy.verify_identity(LIMITS).unwrap_err(),
        ArchiveError::RecordMismatch
    );
    fixture.check();
}

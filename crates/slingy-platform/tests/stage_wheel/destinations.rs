//! Distinct archive paths can claim the same file after wheel relocation.
use super::archive::{make_zip, staged};
use super::{Fixture, Read};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use slingy_platform::staging::{ArchiveError, ArchiveLimits, WheelScheme};
use std::fmt::Write;

#[path = "destinations/set.rs"]
mod set;

const LIMITS: ArchiveLimits = ArchiveLimits {
    max_archive_bytes: 16384,
    max_entries: 32,
    max_file_bytes: 4096,
    max_expanded_bytes: 8192,
};
const SHARED: WheelScheme<'static> = WheelScheme {
    purelib: "lib/site",
    platlib: "lib/site",
    scripts: "bin",
    headers: "include/pkg",
    data: "",
};

// Pin even the files that must be refused after mapping. Directory markers
// have no row, and otherwise identical file bytes still need distinct paths.
fn build(paths: &[&str], pure: bool, tag: &str) -> Vec<u8> {
    build_release("pkg", "1", paths, pure, tag)
}

fn build_release(name: &str, version: &str, paths: &[&str], pure: bool, tag: &str) -> Vec<u8> {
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

#[test]
fn map_each_section_and_leave_the_private_stream_untouched() {
    let paths = [
        "canary/",
        "canary/nested.data/module.py",
        "pkg-1.data/",
        "pkg-1.data/purelib/",
        "pkg-1.data/purelib/canary/helper.py",
        "pkg-1.data/platlib/",
        "pkg-1.data/platlib/canary/native.so",
        "pkg-1.data/scripts/",
        "pkg-1.data/scripts/tool",
        "pkg-1.data/headers/",
        "pkg-1.data/headers/api.h",
        "pkg-1.data/data/",
        "pkg-1.data/data/share/sample.txt",
    ];
    for pure in [false, true] {
        let fixture = Fixture::new();
        let bytes = build(&paths, pure, "py3-none-any");
        let mut copy = staged(&fixture, &bytes);
        copy.read_exact(&mut [0; 5]).unwrap();
        let report = copy.review_destinations(LIMITS, SHARED).unwrap();
        assert_eq!(report.identity, copy.verify_identity(LIMITS).unwrap());
        assert_eq!(report.identity.record.archive.files, 9);
        let libraries = (report.purelib_files, report.platlib_files);
        assert_eq!(libraries, if pure { (5, 1) } else { (1, 5) });
        assert_eq!(
            (report.script_files, report.header_files, report.data_files),
            (1, 1, 1)
        );
        assert_eq!(report.relocated_files, 5);
        assert!(!format!("{report:?}").contains("canary"));
        let mut rest = Vec::new();
        copy.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, bytes[5..]);
        fixture.check();
    }
}

#[test]
fn the_same_files_can_fit_separate_libraries_and_collide_in_a_shared_one() {
    let split = WheelScheme {
        platlib: "lib/native",
        ..SHARED
    };
    let fixture = Fixture::new();
    let bytes = build(
        &["canary.py", "pkg-1.data/platlib/canary.py"],
        true,
        "py3-none-any",
    );
    let copy = staged(&fixture, &bytes);
    let error = copy.review_destinations(LIMITS, SHARED).unwrap_err();
    assert_eq!(error, ArchiveError::Conflict);
    assert!(!format!("{error:?} {error}").contains("canary"));
    let report = copy.review_destinations(LIMITS, split).unwrap();
    assert_eq!((report.purelib_files, report.platlib_files), (4, 1));
    fixture.check();
}

fn reject(paths: &[&str]) {
    let fixture = Fixture::new();
    let copy = staged(&fixture, &build(paths, true, "py3-none-any"));
    copy.verify_identity(LIMITS).unwrap();
    assert!(
        copy.review_destinations(LIMITS, SHARED).is_err(),
        "{paths:?}"
    );
    fixture.check();
}

#[test]
fn aliases_and_file_ancestors_conflict_after_mapping_in_either_order() {
    for (a, b) in [
        ("pkg/lib.py", "pkg-1.data/purelib/Pkg/other.py"),
        ("pkg", "pkg-1.data/purelib/pkg/lib.py"),
        ("pkg/", "pkg-1.data/platlib/pkg"),
        ("pkg-1.data/purelib/pkg", "pkg-1.data/platlib/pkg/lib.py"),
    ] {
        reject(&[a, b]);
        reject(&[b, a]);
    }
}

#[test]
fn refuse_ambiguous_sections_and_attempts_to_bypass_the_destination_class() {
    for path in [
        "other-1.data/purelib/x",
        "pkg-2.data/purelib/x",
        "pkg-1.DATA/purelib/x",
        "pkg-1.data",
        "pkg-1.data/scripts",
        "pkg-1.data/unknown/",
        "pkg-1.data/Purelib/x",
        "pkg-1.data/scripts/nested/tool",
        "pkg-1.data/purelib/pkg-1.dist-info/extra",
        "pkg-1.data/platlib/other-1.dist-info/METADATA",
        "pkg-1.data/data/bin",
        "pkg-1.data/data/bin/tool",
        "pkg-1.data/data/lib/site/setup.py",
    ] {
        reject(&[path]);
    }
}

#[test]
fn check_unused_roots_and_the_full_joined_path() {
    let fixture = Fixture::new();
    let copy = staged(&fixture, &build(&["x.py"], true, "py3-none-any"));
    for headers in ["", "/private", "a/../b", "a//b", "a/.git", "Lib/headers"] {
        let scheme = WheelScheme { headers, ..SHARED };
        assert!(
            copy.review_destinations(LIMITS, scheme).is_err(),
            "{headers}"
        );
    }
    // The directory itself fits. Adding even the mandatory metadata files
    // pushes their final paths past the component limit.
    let deep = "x/".repeat(126) + "lib";
    let scheme = WheelScheme {
        purelib: &deep,
        ..SHARED
    };
    assert!(copy.review_destinations(LIMITS, scheme).is_err());
}

#[test]
fn valid_paths_cannot_bypass_the_original_candidate_identity() {
    let fixture = Fixture::new();
    let copy = staged(&fixture, &build(&["x.py"], true, "cp312-none-any"));
    copy.verify_record(LIMITS).unwrap();
    assert!(copy.review_destinations(LIMITS, SHARED).is_err());
}

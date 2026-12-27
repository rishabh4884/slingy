//! Independently verified wheels still have to fit in one prefix.
#[path = "set/extraction.rs"]
mod extraction;
#[path = "set/registered.rs"]
mod registered;
use super::{ArchiveError, ArchiveLimits, Fixture, LIMITS, SHARED, build_release};
use crate::identity::with_requirements;
use sha2::{Digest, Sha256};
use slingy_core::inspection::plan::{RequirementIssue, WheelRequirements};
use slingy_platform::staging::{StageError, StagedWheel, review_wheel_set, stage_wheel};
use std::{fmt::Write, fs::File, io::Read};

fn stage(name: &str, version: &str, paths: &[&str]) -> (Fixture, StagedWheel, Vec<u8>) {
    let fixture = Fixture::new();
    let bytes = build_release(name, version, paths, true, "py3-none-any");
    let size = bytes.len() as u64;
    let mut digest = String::new();
    for byte in Sha256::digest(&bytes) {
        write!(&mut digest, "{byte:02x}").unwrap();
    }
    let candidate = fixture.release(name, version, Some(size), &digest);
    let dir = File::open(fixture.0.join("scratch")).unwrap();
    let copy = stage_wheel(&dir, &candidate, &bytes[..], size).unwrap();
    (fixture, copy, bytes)
}

#[test]
fn verified_requirements_follow_selection_order_and_ignore_the_description() {
    let (_first, pkg) = with_requirements(
        "Requires-Python:\t>=3.9\nrEquires-Dist: canary==1.0\nLicense: first\n second\n\tthird\nRequires-Dist: other\n\nRequires: canary\nRequires-Dist: hidden\n",
    );
    let (_second, other, _) = stage("other", "1", &["other.py"]);
    for (pair, index) in [([&pkg, &other], 0), ([&other, &pkg], 1)] {
        let report = review_wheel_set(&pair, LIMITS, SHARED).unwrap();
        assert_eq!(report.requirements().len(), 2);
        assert_eq!(
            report.requirements()[1 - index],
            Ok(WheelRequirements::default())
        );
        let parsed = report.requirements()[index].as_ref().unwrap();
        let deps = [("canary", "1.0"), ("other", "1")];
        assert_eq!(parsed.check_base("3.12.1", deps), Ok(0));
        assert_eq!(
            parsed.check_base("3.8.1", deps),
            Err(RequirementIssue::Python)
        );
        assert_eq!(
            parsed.check_base("3.12.1", [("canary", "1.0")]),
            Err(RequirementIssue::Missing)
        );
        assert_eq!(
            parsed.check_base("3.12.1", [("canary", "2.0"), ("other", "1")]),
            Err(RequirementIssue::Version)
        );
        assert!(!format!("{report:?}").contains("canary"));
    }
}

#[test]
fn unsupported_requirements_leave_identity_and_destination_reviews_usable() {
    for fields in [
        "Requires-Python: >=3.9\nrequires-python: >=3.9\n",
        "Requires-Python: >=3.9\n <4\n",
        "Requires-Dist: canary\n\t==1\n",
        "rEqUiReS: canary\n",
        "Requires-Dist: canary\nRequires-Dist:\t\n",
        "Requires-Python: \n",
        "Requires-Dist: canary @ https://canary.invalid/secret\n",
    ] {
        let (_fixture, pkg) = with_requirements(fields);
        let identity = pkg.verify_identity(LIMITS).unwrap();
        let destinations = pkg.review_destinations(LIMITS, SHARED).unwrap();
        let report = review_wheel_set(&[&pkg], LIMITS, SHARED).unwrap();
        assert_eq!(destinations.identity, identity);
        assert_eq!(report.wheels, [destinations]);
        assert_eq!(report.requirements(), &[Err(RequirementIssue::Unsupported)]);
        assert!(!format!("{report:?}").contains("canary"));
    }
}

#[test]
fn share_directories_but_charge_every_archive_entry_and_byte() {
    let (_first, a, _) = stage("one", "1", &["shared/", "shared/a.py"]);
    for invalid in [&[][..], &[&a; 1025][..]] {
        let error = review_wheel_set(invalid, LIMITS, SHARED).unwrap_err();
        assert_eq!(error, ArchiveError::InvalidSet);
    }
    let (_second, b, _) = stage(
        "two",
        "1",
        &[
            "two-1.data/purelib/shared/",
            "two-1.data/purelib/shared/b.py",
        ],
    );
    let left = a.review_destinations(LIMITS, SHARED).unwrap();
    let right = b.review_destinations(LIMITS, SHARED).unwrap();
    let x = left.identity.record.archive;
    let y = right.identity.record.archive;
    let limits = ArchiveLimits {
        max_archive_bytes: x.archive_bytes + y.archive_bytes,
        max_entries: 10, // Eight regular files and two explicit directory entries.
        max_file_bytes: x.largest_file_bytes.max(y.largest_file_bytes),
        max_expanded_bytes: x.expanded_bytes + y.expanded_bytes,
    };
    let review = |budget| review_wheel_set(&[&a, &b], budget, SHARED);
    let report = review(limits).unwrap();
    assert_eq!(report.wheels, [left, right]);
    assert_eq!(report.files, 8);
    // lib, lib/site, bin, include, include/pkg, two metadata dirs and shared.
    assert_eq!(report.directories, 8);
    assert_eq!(report.archive_bytes, limits.max_archive_bytes);
    assert_eq!(report.expanded_bytes, limits.max_expanded_bytes);
    let mut short = limits;
    short.max_archive_bytes -= 1;
    assert_eq!(review(short).unwrap_err(), ArchiveError::ArchiveLimit);
    short = limits;
    short.max_entries -= 1;
    assert_eq!(review(short).unwrap_err(), ArchiveError::EntryLimit);
    short = limits;
    short.max_expanded_bytes -= 1;
    assert_eq!(review(short).unwrap_err(), ArchiveError::ExpansionLimit);
}

#[test]
fn two_versions_of_one_distribution_cannot_claim_disjoint_paths() {
    let (_first, a, _) = stage("team_tools", "1", &["first.py"]);
    let (_second, b, _) = stage("Team.Tools", "2", &["second.py"]);
    for copy in [&a, &b] {
        copy.review_destinations(LIMITS, SHARED).unwrap();
    }
    let error = review_wheel_set(&[&a, &b], LIMITS, SHARED).unwrap_err();
    assert_eq!(error, ArchiveError::Conflict);
}

#[test]
fn relocation_conflicts_in_both_orders_preserve_both_private_streams() {
    let (first, mut a, original_a) = stage("one", "1", &["canary.py"]);
    let (second, b, original_b) = stage("two", "1", &["two-1.data/platlib/canary.py"]);
    a.read_exact(&mut [0; 5]).unwrap();
    for pair in [[&a, &b], [&b, &a]] {
        let error = review_wheel_set(&pair, LIMITS, SHARED).unwrap_err();
        assert_eq!(error, ArchiveError::Conflict);
        assert!(!format!("{error:?} {error}").contains("canary"));
    }
    for (mut copy, expected) in [(a, &original_a[5..]), (b, &original_b[..])] {
        copy.review_destinations(LIMITS, SHARED).unwrap();
        let mut rest = Vec::new();
        copy.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, expected);
    }
    first.check();
    second.check();
}

#[test]
fn round_each_verified_file_independently_of_display_counts() {
    let (first, a, _) = stage("one", "1", &["shared/", "shared/a.py"]);
    let (_second, b, _) = stage("two", "1", &["shared/b.py"]);
    let report = review_wheel_set(&[&a, &b], LIMITS, SHARED).unwrap();
    let dir = File::open(first.0.join("scratch")).unwrap();
    let space = report.estimate_space(&dir, 0).unwrap();
    // Each wheel has three small metadata files and one nonempty module.
    if report
        .wheels
        .iter()
        .all(|w| w.identity.record.archive.largest_file_bytes <= space.unit_bytes)
    {
        assert_eq!(space.rounded_file_bytes, 8 * space.unit_bytes);
    }
    assert!(space.rounded_file_bytes >= report.expanded_bytes);
    assert!(space.rounded_file_bytes - report.expanded_bytes < 8 * space.unit_bytes);

    let mut edited = report.clone();
    edited.wheels.clear();
    edited.files = 0;
    edited.expanded_bytes = 0;
    let reserve = u64::MAX - space.rounded_file_bytes;
    let estimate = edited.estimate_space(&dir, reserve).unwrap();
    assert_eq!(estimate.rounded_file_bytes, space.rounded_file_bytes);
    assert_eq!(estimate.reserve_bytes, reserve);
    assert_eq!(
        estimate.shortfall_bytes(),
        u64::MAX - estimate.available_bytes
    );
    first.check();
}

#[test]
fn refuse_overflow_and_non_directory_space_probes() {
    let (fixture, copy, _) = stage("one", "1", &["canary.py"]);
    let report = review_wheel_set(&[&copy], LIMITS, SHARED).unwrap();
    let path = fixture.0.join("scratch");
    let dir = File::open(&path).unwrap();
    let file = File::open(path.join("keep")).unwrap();
    assert_eq!(
        report.estimate_space(&dir, u64::MAX).unwrap_err(),
        StageError::CapacityUnknown
    );
    assert_eq!(
        report.estimate_space(&file, 0).unwrap_err(),
        StageError::Directory
    );
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(
        report.estimate_space(&dir, 0).unwrap_err(),
        StageError::Directory
    );
    fixture.check();
}

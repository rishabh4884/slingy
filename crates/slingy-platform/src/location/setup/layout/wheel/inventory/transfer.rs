//! Count one pinned build per lock row, preferring a verified local copy.
use super::{Error, OfflineStatus, OfflineWheel, WheelPins};

/// Conditional transfer subtotal for one package set and runtime. A provider
/// still needs to resolve which releases and files the task can use. Both
/// bounds are absent on overflow or when no rows could be counted.
#[derive(Debug)]
pub struct OfflineTransfer {
    pub packages: String,
    pub runtime: String,
    pub reviewed_releases: usize,
    /// At least one pinned option verified locally. Count zero bytes.
    pub reusable_releases: usize,
    /// Every pinned option was absent. Count one of those files.
    pub missing_releases: usize,
    /// No verified option and at least one invalid or unchecked file.
    /// Excluded from both bounds.
    pub review_releases: usize,
    /// No screened file with a complete pin. Excluded from both bounds.
    pub unpinned_releases: usize,
    pub min_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
    pub overflow: bool,
}

pub(super) fn summarize(
    coverage: &[WheelPins],
    mut entries: &[OfflineWheel],
) -> Result<Vec<OfflineTransfer>, Error> {
    // Pins retain plan order. Consume each group exactly once, including
    // groups with no files and locks shared by different runtimes.
    let mut transfers = Vec::with_capacity(coverage.len());
    for group in coverage {
        let (files, rest) = entries
            .split_at_checked(group.pinned_files)
            .ok_or(Error::Changed)?;
        if files
            .iter()
            .any(|file| file.packages != group.packages || file.runtime != group.runtime)
        {
            return Err(Error::Changed);
        }
        transfers.push(estimate(group, files)?);
        entries = rest;
    }
    if !entries.is_empty() {
        return Err(Error::Changed);
    }
    Ok(transfers)
}

fn estimate(group: &WheelPins, files: &[OfflineWheel]) -> Result<OfflineTransfer, Error> {
    let mut reusable = 0;
    let mut missing = 0;
    let mut review = 0;
    let mut subtotal = Some((0u64, 0u64));
    for row in files.chunk_by(|a, b| a.row == b.row) {
        if row
            .iter()
            .any(|file| file.status == OfflineStatus::Verified)
        {
            reusable += 1;
            continue;
        }
        // An unchecked local option could still satisfy this release. An
        // invalid one needs review before planning any replacement.
        if row.iter().any(|file| file.status != OfflineStatus::Missing) {
            review += 1;
            continue;
        }
        missing += 1;
        let (min, max) = row.iter().fold((u64::MAX, 0), |(min, max), file| {
            (min.min(file.bytes), max.max(file.bytes))
        });
        subtotal = subtotal.and_then(|(lo, hi)| Some((lo.checked_add(min)?, hi.checked_add(max)?)));
    }
    if group.reviewed_releases.checked_sub(group.none_pinned) != Some(reusable + missing + review) {
        return Err(Error::Changed);
    }
    let (min_bytes, max_bytes) = subtotal.filter(|_| reusable + missing > 0).unzip();
    Ok(OfflineTransfer {
        packages: group.packages.clone(),
        runtime: group.runtime.clone(),
        reviewed_releases: group.reviewed_releases,
        reusable_releases: reusable,
        missing_releases: missing,
        review_releases: review,
        unpinned_releases: group.none_pinned,
        min_bytes,
        max_bytes,
        overflow: subtotal.is_none(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use OfflineStatus::{Invalid, Missing, OverBudget, Verified};

    fn group(packages: &str, rows: usize, pins: usize) -> WheelPins {
        WheelPins {
            packages: packages.into(),
            runtime: "py".into(),
            reviewed_releases: rows,
            pinned_files: pins,
            ..WheelPins::default()
        }
    }

    fn file(
        packages: &str,
        row: usize,
        wheel: usize,
        bytes: u64,
        status: OfflineStatus,
    ) -> OfflineWheel {
        OfflineWheel {
            packages: packages.into(),
            runtime: "py".into(),
            name: "lib".into(),
            version: "1".into(),
            row,
            wheel,
            bytes,
            status,
        }
    }

    #[test]
    fn a_verified_build_wins_but_an_unchecked_sibling_can_prevent_a_missing_estimate() {
        let files = [
            file("main", 1, 1, 1, Missing),
            file("main", 1, 2, 2, Invalid),
            file("main", 2, 1, 3, OverBudget),
            file("main", 2, 2, 4, Missing),
            file("main", 3, 1, 5, Invalid),
            file("main", 3, 2, 6, Verified),
            file("main", 3, 3, 7, Missing),
        ];
        let result = estimate(&group("main", 3, files.len()), &files).unwrap();
        assert_eq!(result.reusable_releases, 1);
        assert_eq!(result.review_releases, 2);
        assert_eq!(result.missing_releases, 0);
        assert_eq!((result.min_bytes, result.max_bytes), (Some(0), Some(0)));
        let pending = estimate(&group("main", 2, 4), &files[..4]).unwrap();
        assert_eq!((pending.min_bytes, pending.max_bytes), (None, None));
        assert!(!pending.overflow);
    }

    #[test]
    fn an_upper_bound_overflow_stays_with_its_own_package_set() {
        let groups = [
            group("main", 2, 3),
            WheelPins {
                none_pinned: 1,
                ..group("empty", 1, 0)
            },
            group("extra", 1, 1),
        ];
        let files = [
            file("main", 1, 1, u64::MAX, Missing),
            file("main", 1, 2, 1, Missing),
            file("main", 2, 1, 2, Missing),
            file("extra", 2, 1, u64::MAX, Missing),
        ];
        let result = summarize(&groups, &files).unwrap();
        assert!(result[0].overflow);
        assert_eq!((result[0].min_bytes, result[0].max_bytes), (None, None));
        assert_eq!(result[0].missing_releases, 2);
        assert_eq!(result[1].unpinned_releases, 1);
        assert_eq!((result[1].min_bytes, result[1].max_bytes), (None, None));
        assert!(!result[1].overflow);
        assert_eq!(result[2].packages, "extra");
        assert_eq!(result[2].max_bytes, Some(u64::MAX));
        assert!(!result[2].overflow);
        assert!(matches!(
            summarize(&groups, &files[..3]),
            Err(Error::Changed)
        ));
        assert!(matches!(
            summarize(&groups[..2], &files),
            Err(Error::Changed)
        ));
    }
}

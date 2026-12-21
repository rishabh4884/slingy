use super::WheelReview;
use serde::Serialize;

/// Subtotal for one possible wheel per sized lock entry. Entries may be
/// conditional or mutually exclusive. A provider still has to resolve the
/// environment and determine which bytes, if any, need to be fetched.
#[derive(Debug, Serialize)]
pub struct WheelEstimate {
    pub packages: String,
    pub runtime: String,
    pub reviewed_releases: usize,
    pub sized_releases: usize,
    /// Releases with a candidate of unknown size are excluded in full.
    pub missing_size: usize,
    pub no_candidate: usize,
    /// Unclassified files are outside the range, even in a sized release.
    pub unresolved_files: usize,
    pub min_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
    pub overflow: bool,
}

/// A lock row can have multiple alternatives. Count the rows separately
/// from their files. The file-level reasons can overlap.
#[derive(Debug, Serialize, Default)]
pub struct WheelPins {
    pub packages: String,
    pub runtime: String,
    pub reviewed_releases: usize,
    pub one_pinned: usize,
    pub multiple_pinned: usize,
    pub none_pinned: usize,
    pub pinned_files: usize,
    pub missing_digest: usize,
    pub missing_size: usize,
    pub empty_files: usize,
    pub unresolved_files: usize,
}

fn groups(reviews: &[WheelReview]) -> impl Iterator<Item = &[WheelReview]> {
    reviews.chunk_by(|a, b| a.packages == b.packages && a.runtime == b.runtime)
}

pub(super) fn pins(reviews: &[WheelReview]) -> Vec<WheelPins> {
    groups(reviews).map(coverage).collect()
}

fn coverage(rows: &[WheelReview]) -> WheelPins {
    let mut result = WheelPins {
        packages: rows[0].packages.clone(),
        runtime: rows[0].runtime.clone(),
        reviewed_releases: rows.len(),
        ..WheelPins::default()
    };
    for row in rows {
        result.unresolved_files += row.unresolved;
        let mut pinned = 0;
        for file in &row.candidates {
            pinned += usize::from(file.has_pin());
            result.missing_digest += usize::from(!file.sha256);
            result.missing_size += usize::from(file.bytes.is_none());
            result.empty_files += usize::from(file.bytes == Some(0));
        }
        result.pinned_files += pinned;
        match pinned {
            0 => result.none_pinned += 1,
            1 => result.one_pinned += 1,
            _ => result.multiple_pinned += 1,
        }
    }
    result
}

pub(super) fn summarize(reviews: &[WheelReview]) -> Vec<WheelEstimate> {
    // The review walks each package set once and emits one row per release.
    // Keep shared locks separate across package sets and interpreters.
    groups(reviews).map(estimate).collect()
}

fn estimate(rows: &[WheelReview]) -> WheelEstimate {
    let mut sized = 0;
    let mut missing_size = 0;
    let mut no_candidate = 0;
    let mut unresolved = 0;
    let mut subtotal = Some((0u64, 0u64));
    for row in rows {
        unresolved += row.unresolved;
        if row.candidates.is_empty() {
            no_candidate += 1;
            continue;
        }
        let range = row
            .candidates
            .iter()
            .try_fold((u64::MAX, 0u64), |(min, max), file| {
                let bytes = file.bytes?;
                Some((min.min(bytes), max.max(bytes)))
            });
        if let Some((min, max)) = range {
            sized += 1;
            subtotal = subtotal
                .and_then(|(low, high)| Some((low.checked_add(min)?, high.checked_add(max)?)));
        } else {
            missing_size += 1;
        }
    }
    let (min_bytes, max_bytes) = subtotal.filter(|_| sized > 0).unzip();
    WheelEstimate {
        packages: rows[0].packages.clone(),
        runtime: rows[0].runtime.clone(),
        reviewed_releases: rows.len(),
        sized_releases: sized,
        missing_size,
        no_candidate,
        unresolved_files: unresolved,
        min_bytes,
        max_bytes,
        overflow: subtotal.is_none(),
    }
}

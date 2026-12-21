//! Resolve one explicit package set, lock row and screened wheel position.
//! A selection carries neither permission nor an installability guarantee.
use super::{Candidate, Plan, Readiness, WheelReview};
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Debug, Clone, Copy)]
pub struct WheelKey<'a> {
    pub packages: &'a str,
    /// One-based package position in the selected lock.
    pub row: usize,
    /// One-based position in the original wheels array, including skipped files.
    pub wheel: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelChoiceError {
    Blocked,
    Incomplete,
    Unknown,
    Ambiguous,
    Changed,
    MissingDigest,
    MissingSize,
    Empty,
    LimitExceeded,
}

impl fmt::Display for WheelChoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Blocked => "resolve task blockers before selecting a wheel",
            Self::Incomplete => "some task inputs could not be checked",
            Self::Unknown => "no screened wheel matches this package set, entry and file",
            Self::Ambiguous => "the wheel selection is ambiguous",
            Self::Changed => "the wheel review changed, repeat planning",
            Self::MissingDigest => "the wheel has no usable locked SHA-256 digest",
            Self::MissingSize => "the wheel has no locked size",
            Self::Empty => "the locked wheel is empty",
            Self::LimitExceeded => "the wheel exceeds the supplied size limit",
        })
    }
}

impl std::error::Error for WheelChoiceError {}

// A borrowed review is public display data. Keep a compact private check
// against relabelling or swapping candidates, including a swap whose only
// difference is the hidden digest. Never export this as a plan identifier.
#[derive(PartialEq, Eq)]
pub(super) struct Evidence([u8; 32]);

impl fmt::Debug for Evidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Wheel evidence [private]")
    }
}

impl Evidence {
    pub(super) fn capture(
        task: &str,
        case: Option<&str>,
        target: Option<&str>,
        readiness: &Readiness,
        reviews: &[WheelReview],
    ) -> Self {
        let mut hash = Sha256::new();
        hash.update([u8::from(*readiness == Readiness::Blocked)]);
        for name in [Some(task), case, target] {
            hash.update([u8::from(name.is_some())]);
            if let Some(name) = name {
                field(&mut hash, name);
            }
        }
        for review in reviews {
            for name in [
                &review.packages,
                &review.runtime,
                &review.name,
                &review.version,
            ] {
                field(&mut hash, name);
            }
            for count in [
                review.row,
                review.total,
                review.platform_mismatch,
                review.python_mismatch,
                review.unresolved,
                review.candidates.len(),
            ] {
                hash.update(count.to_le_bytes());
            }
            for candidate in &review.candidates {
                hash.update(candidate.wheel.to_le_bytes());
                hash.update([
                    u8::from(candidate.pin.bytes.is_some()),
                    u8::from(candidate.pin.digest.is_some()),
                ]);
                if let Some(bytes) = candidate.pin.bytes {
                    hash.update(bytes.to_le_bytes());
                }
                if let Some(digest) = candidate.pin.digest {
                    digest.bind(&mut hash);
                }
            }
        }
        Self(hash.finalize().into())
    }
}

fn field(hash: &mut Sha256, value: &str) {
    hash.update(value.len().to_le_bytes());
    hash.update(value.as_bytes());
}

impl Plan {
    /// Choose one candidate from this live plan using its original size and
    /// digest. Compare fresh plans with [Plan::compare_inputs] across any
    /// delay. A byte match does not prove origin, compatibility or safety.
    pub fn select_wheel(
        &self,
        key: WheelKey<'_>,
        limit: u64,
    ) -> Result<(&WheelReview, &Candidate), WheelChoiceError> {
        use WheelChoiceError::*;
        if self.readiness == Readiness::Blocked || !self.blockers.is_empty() {
            return Err(Blocked);
        }
        if self.observations.failed {
            return Err(Incomplete);
        }
        let mut reviews = self
            .wheel_reviews
            .iter()
            .filter(|review| review.packages == key.packages && review.row == key.row);
        let review = reviews.next().ok_or(Unknown)?;
        if reviews.next().is_some() {
            return Err(Ambiguous);
        }
        let mut candidates = review
            .candidates
            .iter()
            .filter(|file| file.wheel == key.wheel);
        let file = candidates.next().ok_or(Unknown)?;
        if candidates.next().is_some() {
            return Err(Ambiguous);
        }
        if self.wheel_evidence
            != Evidence::capture(
                &self.task,
                self.case.as_deref(),
                self.target.as_deref(),
                &self.readiness,
                &self.wheel_reviews,
            )
            || file.sha256 != file.pin.digest.is_some()
            || file.bytes != file.pin.bytes
        {
            return Err(Changed);
        }
        file.pin.digest.ok_or(MissingDigest)?;
        match file.pin.bytes {
            None => Err(MissingSize),
            Some(0) => Err(Empty),
            Some(bytes) if bytes > limit => Err(LimitExceeded),
            Some(_) => Ok((review, file)),
        }
    }
}

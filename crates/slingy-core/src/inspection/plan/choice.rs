//! Resolve a screened wheel or inventory the pinned files of a live plan.
//! A selection carries neither permission nor an installability guarantee.
use super::{Area, Candidate, Plan, Readiness, WheelReview};
use crate::artifact::Expected;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;

#[derive(Debug, Clone, Copy)]
pub struct WheelKey<'a> {
    pub packages: &'a str,
    /// One-based package position in the selected lock.
    pub row: usize,
    /// One-based position in the original wheels array, including skipped files.
    pub wheel: usize,
}

/// Private lookup material for one screened file. Keep this separate from
/// the serialisable plan, even when no matching object exists.
pub struct WheelStorageEntry<'a> {
    pub review: &'a WheelReview,
    pub candidate: &'a Candidate,
    key: [u8; 32],
}

impl WheelStorageEntry<'_> {
    /// For storage lookup only. Never put this value in reports or logs.
    pub fn storage_key(&self) -> [u8; 32] {
        self.key
    }
}

impl fmt::Debug for WheelStorageEntry<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WheelStorageEntry [private]")
    }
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
// difference is the hidden digest or filename evidence. Never export this
// as a plan identifier.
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
            release(&mut hash, review);
            for count in [
                review.row,
                review.total,
                review.platform_mismatch,
                review.python_mismatch,
                review.unresolved,
                review.candidates.len(),
            ] {
                hash.update((count as u64).to_le_bytes());
            }
            for candidate in &review.candidates {
                hash.update((candidate.wheel as u64).to_le_bytes());
                candidate.identity.bind(&mut hash);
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
    hash.update((value.len() as u64).to_le_bytes());
    hash.update(value.as_bytes());
}

fn release(hash: &mut Sha256, review: &WheelReview) {
    for name in [
        &review.packages,
        &review.runtime,
        &review.name,
        &review.version,
    ] {
        field(hash, name);
    }
}

impl Candidate {
    fn matches_pin(&self) -> bool {
        self.sha256 == self.pin.digest.is_some() && self.bytes == self.pin.bytes
    }

    /// A positive locked size and a usable digest. This checks no bytes.
    pub(in crate::inspection) fn has_pin(&self) -> bool {
        self.locked_pin().is_ok()
    }

    fn locked_pin(&self) -> Result<(u64, Expected), WheelChoiceError> {
        use WheelChoiceError::*;
        if !self.matches_pin() {
            return Err(Changed);
        }
        let digest = self.pin.digest.ok_or(MissingDigest)?;
        match self.pin.bytes {
            None => Err(MissingSize),
            Some(0) => Err(Empty),
            Some(bytes) => Ok((bytes, digest)),
        }
    }
}

fn row_prefix(prefix: &Sha256, review: &WheelReview) -> Sha256 {
    let mut hash = prefix.clone();
    release(&mut hash, review);
    hash.update((review.row as u64).to_le_bytes());
    hash
}

fn storage_key(mut hash: Sha256, wheel: usize, (bytes, digest): (u64, Expected)) -> [u8; 32] {
    hash.update((wheel as u64).to_le_bytes());
    hash.update(bytes.to_le_bytes());
    digest.bind(&mut hash);
    hash.finalize().into()
}

impl Plan {
    pub(super) fn generation_wheels(&self) -> Option<&[u8; 32]> {
        self.check_wheel_inputs().ok()?;
        self.check_wheel_evidence().ok()?;
        // The evidence binds the private pins. Reject a changed public
        // summary too, including candidates whose pins were incomplete.
        for row in &self.wheel_reviews {
            for file in &row.candidates {
                if !file.matches_pin() {
                    return None;
                }
            }
        }
        Some(&self.wheel_evidence.0)
    }

    fn check_wheel_inputs(&self) -> Result<(), WheelChoiceError> {
        if self.readiness == Readiness::Blocked || !self.blockers.is_empty() {
            return Err(WheelChoiceError::Blocked);
        }
        if self.observations.failed {
            return Err(WheelChoiceError::Incomplete);
        }
        Ok(())
    }

    fn check_wheel_evidence(&self) -> Result<(), WheelChoiceError> {
        let current = Evidence::capture(
            &self.task,
            self.case.as_deref(),
            self.target.as_deref(),
            &self.readiness,
            &self.wheel_reviews,
        );
        if self.wheel_evidence != current {
            return Err(WheelChoiceError::Changed);
        }
        Ok(())
    }

    /// Choose one candidate from this live plan using its original size and
    /// digest. Compare fresh plans with [Plan::compare_inputs] across any
    /// delay. A byte match does not prove origin, compatibility or safety.
    pub fn select_wheel(
        &self,
        key: WheelKey<'_>,
        limit: u64,
    ) -> Result<(&WheelReview, &Candidate), WheelChoiceError> {
        use WheelChoiceError::*;
        self.check_wheel_inputs()?;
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
        self.check_wheel_evidence()?;
        if file.locked_pin()?.0 > limit {
            return Err(LimitExceeded);
        }
        Ok((review, file))
    }

    /// Derive a private lookup key for a trusted controller's access scope.
    /// Keep the key out of reports and logs. A match still requires current
    /// approval and verification of the stored bytes against the lock pin.
    ///
    /// Include the reviewed manifests so a source change invalidates reuse
    /// even with an identical pin. Task code and the caller's byte budget
    /// do not identify the artifact. Each lookup still checks the budget.
    pub fn wheel_storage_key(
        &self,
        key: WheelKey<'_>,
        limit: u64,
        scope: [u8; 32],
    ) -> Result<[u8; 32], WheelChoiceError> {
        let (review, file) = self.select_wheel(key, limit)?;
        let prefix = row_prefix(&self.storage_prefix(scope)?, review);
        Ok(storage_key(prefix, file.wheel, file.locked_pin()?))
    }

    /// List all screened files with complete pins in review order. These can
    /// include alternative builds of the same release. The caller still needs
    /// an approved access scope and a byte budget before opening any objects.
    pub fn wheel_storage_keys(
        &self,
        scope: [u8; 32],
    ) -> Result<Vec<WheelStorageEntry<'_>>, WheelChoiceError> {
        use WheelChoiceError::*;
        self.check_wheel_inputs()?;
        if self.wheel_reviews.is_empty() {
            self.check_wheel_evidence()?;
            return Ok(Vec::new());
        }
        let prefix = self.storage_prefix(scope)?;
        let mut rows = HashSet::new();
        let mut entries = Vec::new();
        for review in &self.wheel_reviews {
            if !rows.insert((&review.packages, review.row)) {
                return Err(Ambiguous);
            }
            let row = row_prefix(&prefix, review);
            let mut positions = HashSet::new();
            for file in &review.candidates {
                if !positions.insert(file.wheel) {
                    return Err(Ambiguous);
                }
                let pin = match file.locked_pin() {
                    Ok(pin) => pin,
                    Err(MissingDigest | MissingSize | Empty) => continue,
                    Err(error) => return Err(error),
                };
                entries.push(WheelStorageEntry {
                    review,
                    candidate: file,
                    key: storage_key(row.clone(), file.wheel, pin),
                });
            }
        }
        // Check the complete review once, including every omitted candidate.
        // Repeating select_wheel for each alternative would be quadratic.
        self.check_wheel_evidence()?;
        Ok(entries)
    }

    fn storage_prefix(&self, scope: [u8; 32]) -> Result<Sha256, WheelChoiceError> {
        let manifests = self
            .observations
            .observed
            .get(&Area::Manifests)
            .ok_or(WheelChoiceError::Incomplete)?;
        let mut hash = Sha256::new();
        hash.update(b"slingy-private-wheel-v1");
        hash.update(scope);
        hash.update(manifests);
        hash.update([u8::from(self.target.is_some())]);
        if let Some(target) = &self.target {
            field(&mut hash, target);
        }
        Ok(hash)
    }
}

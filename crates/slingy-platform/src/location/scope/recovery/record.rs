//! One fixed-size record per operation. The checksum catches corruption.
//! It cannot authenticate an attacker with write access to private storage.
use super::{Fingerprint, INTENT, Issue, Operation, Stat, access, add_identity, check_file};
use sha2::{Digest, Sha256};

const ORIGINAL: usize = 8 + 3 * 32 + 32;
const CURRENT: usize = ORIGINAL + 32;

#[derive(PartialEq, Eq)]
pub(super) struct Record {
    pub(super) roots: Fingerprint,
    pub(super) file: Fingerprint,
    pub(super) content: Fingerprint,
    pub(super) review: Option<Fingerprint>,
}

impl Record {
    pub(super) fn encode(&self, operation: u128, identity: &Stat) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(CURRENT);
        bytes.extend_from_slice(if self.review.is_some() {
            b"SLGYDEF2"
        } else {
            b"SLGYDEF1"
        });
        bytes.extend_from_slice(&self.roots);
        bytes.extend_from_slice(&self.file);
        bytes.extend_from_slice(&self.content);
        if let Some(review) = &self.review {
            bytes.extend_from_slice(review);
        }
        // A byte-for-byte copy must not silently replace the record.
        let mut hash = Sha256::new();
        add_identity(&mut hash, identity);
        let checksum = hash
            .chain_update(operation.to_le_bytes())
            .chain_update(&bytes)
            .finalize();
        bytes.extend_from_slice(&checksum);
        bytes
    }

    pub(super) fn load(operation: &Operation<'_>) -> Result<(Self, Stat), Issue> {
        let source = operation.staging.project();
        let entry = source
            .lookup(INTENT)
            .map_err(|_| Issue::InvalidRecord)?
            .ok_or(Issue::NoRecord)?;
        check_file(&entry.info).map_err(|_| Issue::InvalidRecord)?;
        let size = usize::try_from(entry.info.st_size).map_err(|_| Issue::InvalidRecord)?;
        if !matches!(size, ORIGINAL | CURRENT) {
            return Err(Issue::InvalidRecord);
        }
        let mut bytes = Vec::with_capacity(size);
        let (file, info) = source
            .read_expected(INTENT, size as u64, Some(&entry.info), |chunk| {
                bytes.extend_from_slice(chunk)
            })
            .map_err(|_| Issue::InvalidRecord)?
            .ok_or(Issue::InvalidRecord)?;
        if bytes.len() != size || !access::permits(&file, true) {
            return Err(Issue::InvalidRecord);
        }
        let record = Self {
            roots: bytes[8..40].try_into().unwrap(),
            file: bytes[40..72].try_into().unwrap(),
            content: bytes[72..104].try_into().unwrap(),
            review: (size == CURRENT).then(|| bytes[104..136].try_into().unwrap()),
        };
        if record.encode(operation.id, &info) != bytes {
            return Err(Issue::InvalidRecord);
        }
        Ok((record, info))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        InputStatus, Placement, SetupEvidence, recheck_definition, stage_definition,
    };
    use super::*;
    use crate::ProjectLocation;
    use crate::tests::Fixture;
    use std::fs;

    #[test]
    fn older_records_can_never_confirm_current_inputs() {
        let project = Fixture::new();
        let storage = Fixture::new();
        fs::write(
            project.0.join("Cargo.toml"),
            "[package]\nname='demo'\nrust-version='1.80'",
        )
        .unwrap();
        fs::write(
            project.0.join("Cargo.lock"),
            "[[package]]\nname='demo'\nversion='1.0.0'",
        )
        .unwrap();
        let checkout = ProjectLocation::open(&project.0).unwrap();
        let stage = ProjectLocation::open(&storage.0).unwrap();
        let review = checkout.review_adoption().unwrap();
        let id = 123;
        let prepared = stage_definition(&review, &stage, id).unwrap();
        assert_eq!(
            prepared.recheck_inputs().unwrap().inputs,
            InputStatus::Match
        );
        let (mut record, identity) = Record::load(&prepared.operation).unwrap();
        drop(prepared);
        record.review = None;
        let bytes = record.encode(id, &identity);
        assert_eq!(bytes.len(), ORIGINAL);
        assert!(bytes.starts_with(b"SLGYDEF1"));
        fs::write(storage.0.join(INTENT), &bytes).unwrap();
        assert_eq!(
            recheck_definition(&checkout, &stage, id),
            Ok(SetupEvidence {
                placement: Placement::Staged,
                inputs: InputStatus::NotRecorded
            })
        );
        assert_eq!(fs::read(storage.0.join(INTENT)).unwrap(), bytes);
    }
}

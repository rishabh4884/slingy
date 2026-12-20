//! One fixed-size record per operation. The checksum catches corruption.
//! It cannot authenticate an attacker with write access to private storage.
use super::{Fingerprint, INTENT, Issue, Operation, Stat, add_identity, check_file};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 8] = b"SLGYDEF1";
const LENGTH: usize = 8 + 3 * 32 + 32;

#[derive(PartialEq, Eq)]
pub(super) struct Record {
    pub(super) roots: Fingerprint,
    pub(super) file: Fingerprint,
    pub(super) content: Fingerprint,
}

impl Record {
    pub(super) fn encode(&self, operation: u128, identity: &Stat) -> [u8; LENGTH] {
        let mut bytes = [0; LENGTH];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..40].copy_from_slice(&self.roots);
        bytes[40..72].copy_from_slice(&self.file);
        bytes[72..104].copy_from_slice(&self.content);
        // A byte-for-byte copy must not silently replace the record.
        let mut hash = Sha256::new();
        add_identity(&mut hash, identity);
        let checksum = hash
            .chain_update(operation.to_le_bytes())
            .chain_update(&bytes[..104])
            .finalize();
        bytes[104..].copy_from_slice(&checksum);
        bytes
    }

    pub(super) fn load(operation: &Operation<'_>) -> Result<(Self, Stat), Issue> {
        let source = operation.staging.project();
        let entry = source
            .lookup(INTENT)
            .map_err(|_| Issue::InvalidRecord)?
            .ok_or(Issue::NoRecord)?;
        check_file(&entry.info).map_err(|_| Issue::InvalidRecord)?;
        if entry.info.st_size != LENGTH as i64 {
            return Err(Issue::InvalidRecord);
        }
        let mut bytes = Vec::with_capacity(LENGTH);
        let (_, info) = source
            .read_expected(INTENT, LENGTH as u64, Some(&entry.info), |chunk| {
                bytes.extend_from_slice(chunk)
            })
            .map_err(|_| Issue::InvalidRecord)?
            .ok_or(Issue::InvalidRecord)?;
        let bytes: [u8; LENGTH] = bytes.try_into().map_err(|_| Issue::InvalidRecord)?;
        let record = Self {
            roots: bytes[8..40].try_into().unwrap(),
            file: bytes[40..72].try_into().unwrap(),
            content: bytes[72..104].try_into().unwrap(),
        };
        if record.encode(operation.id, &info) != bytes {
            return Err(Issue::InvalidRecord);
        }
        Ok((record, info))
    }
}

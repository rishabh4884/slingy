//! Integrity of an explicitly supplied byte stream. This layer has no
//! authority to locate, retrieve, publish or execute an artifact.
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{self, Read, Write};

/// Safe to display even when the underlying reader has private error details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegrityError {
    MissingDigest,
    LimitExceeded,
    SizeMismatch,
    Read,
    Write,
    DigestMismatch,
}

impl fmt::Display for IntegrityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingDigest => "the lock entry has no usable SHA-256 digest",
            Self::LimitExceeded => "the artifact exceeds the supplied size limit",
            Self::SizeMismatch => "the artifact size differs from the lock entry",
            Self::Read => "the complete artifact could not be read",
            Self::Write => "the artifact could not be written to private storage",
            Self::DigestMismatch => "the artifact bytes differ from the lock entry",
        })
    }
}

impl std::error::Error for IntegrityError {}

#[derive(Clone, Copy)]
pub(crate) struct Expected([u8; 32]);

impl fmt::Debug for Expected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SHA-256 [withheld]")
    }
}

impl Expected {
    pub(crate) fn bind(&self, evidence: &mut Sha256) {
        evidence.update(self.0);
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        let hex = value.strip_prefix("sha256:")?;
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut bytes = [0; 32];
        for (offset, byte) in bytes.iter_mut().enumerate() {
            let start = offset * 2;
            *byte = u8::from_str_radix(&hex[start..start + 2], 16).ok()?;
        }
        Some(Self(bytes))
    }
}

/// This pair comes from a single file record, independent of mutable display
/// fields, file ordering, provider locations and package name matching.
#[derive(Debug)]
pub(crate) struct Pin {
    pub bytes: Option<u64>,
    pub digest: Option<Expected>,
}

impl Pin {
    pub(crate) fn checked(&self, limit: u64) -> Result<(Expected, Option<u64>), IntegrityError> {
        let expected = self.digest.ok_or(IntegrityError::MissingDigest)?;
        if self.bytes.is_some_and(|size| size > limit) {
            return Err(IntegrityError::LimitExceeded);
        }
        Ok((expected, self.bytes))
    }

    pub(crate) fn check(&self, input: impl Read, limit: u64) -> Result<u64, IntegrityError> {
        self.check_into(input, limit, io::sink())
    }

    pub(crate) fn check_into(
        &self,
        mut input: impl Read,
        limit: u64,
        mut scratch_file: impl Write,
    ) -> Result<u64, IntegrityError> {
        let (expected, size) = self.checked(limit)?;
        let bound = size.unwrap_or(limit);
        let mut hash = Sha256::new();
        let mut total = 0;
        let mut scratch = [0u8; 16 * 1024];
        loop {
            // Request at most one extra byte to distinguish an exact fit from
            // a valid prefix with trailing data. Never allocate from the lock.
            let remaining = bound - total;
            let request = remaining.saturating_add(1).min(scratch.len() as u64) as usize;
            let read = match input.read(&mut scratch[..request]) {
                Ok(n) if n <= request => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                _ => return Err(IntegrityError::Read),
            };
            if read == 0 {
                break;
            }
            if read as u64 > remaining {
                return Err(if self.bytes.is_some() {
                    IntegrityError::SizeMismatch
                } else {
                    IntegrityError::LimitExceeded
                });
            }
            scratch_file
                .write_all(&scratch[..read])
                .map_err(|_| IntegrityError::Write)?;
            hash.update(&scratch[..read]);
            total += read as u64;
        }
        if self.bytes.is_some_and(|size| size != total) {
            return Err(IntegrityError::SizeMismatch);
        }
        let actual: [u8; 32] = hash.finalize().into();
        if expected.0 != actual {
            return Err(IntegrityError::DigestMismatch);
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor};

    fn pin(data: &[u8], bytes: Option<u64>) -> Pin {
        Pin {
            bytes,
            digest: Some(Expected(Sha256::digest(data).into())),
        }
    }

    struct NoReads;
    impl Read for NoReads {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("a rejected request tried to consume bytes")
        }
    }

    #[test]
    fn require_a_well_formed_digest_and_enforce_the_limit_before_reading() {
        for value in [
            String::new(),
            format!("sha256:{}", "0".repeat(63)),
            format!("sha256:{}", "+0".repeat(32)),
            format!("sha256:{}", "é".repeat(32)),
            format!("sha512:{}", "0".repeat(64)),
            format!("sha256:{} ", "0".repeat(64)),
        ] {
            let pin = Pin {
                bytes: None,
                digest: Expected::parse(&value),
            };
            assert_eq!(pin.check(NoReads, 100), Err(IntegrityError::MissingDigest));
        }
        assert_eq!(
            pin(b"one", Some(3)).check(NoReads, 2),
            Err(IntegrityError::LimitExceeded)
        );
    }

    #[test]
    fn require_eof_at_the_bound_and_handle_empty_and_unknown_sizes() {
        let data: &[u8] = b"abc";
        for bytes in [Some(3), None] {
            let pin = pin(data, bytes);
            assert_eq!(pin.check(data, 3), Ok(3));
            assert_eq!(pin.check(data, u64::MAX), Ok(3));
            let mut trailing = Cursor::new(b"abc plus more");
            let error = if bytes.is_some() {
                IntegrityError::SizeMismatch
            } else {
                IntegrityError::LimitExceeded
            };
            assert_eq!(pin.check(&mut trailing, 3), Err(error));
            assert_eq!(trailing.position(), 4);
            assert_eq!(
                pin.check(&b"abd"[..], 3),
                Err(IntegrityError::DigestMismatch)
            );
        }
        assert_eq!(
            pin(data, Some(3)).check(&data[..2], 3),
            Err(IntegrityError::SizeMismatch)
        );
        assert_eq!(pin(b"", Some(0)).check(io::empty(), 0), Ok(0));
        assert_eq!(
            pin(b"", None).check(io::repeat(0), 0),
            Err(IntegrityError::LimitExceeded)
        );
    }

    #[test]
    fn never_copy_an_overflow_byte_or_hide_a_storage_failure() {
        let pin = pin(b"abc", Some(3));
        let mut bytes = vec![];
        let input = (&b"abc"[..]).chain(&b"more"[..]);
        assert_eq!(
            pin.check_into(input, 3, &mut bytes),
            Err(IntegrityError::SizeMismatch)
        );
        assert_eq!(bytes, b"abc");
        let mut short = [0u8; 2];
        assert_eq!(
            pin.check_into(&b"abc"[..], 3, &mut short[..]),
            Err(IntegrityError::Write)
        );
        let mut refused = vec![];
        assert_eq!(
            pin.check_into(NoReads, 2, &mut refused),
            Err(IntegrityError::LimitExceeded)
        );
        assert!(refused.is_empty());
    }

    #[test]
    fn digest_is_independent_of_read_boundaries_and_errors_stay_private() {
        struct Failing;
        impl Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("canary"))
            }
        }
        let data = vec![5; 65_537];
        let pin = pin(&data, Some(data.len() as u64));
        assert_eq!(pin.check(data[..7].chain(&data[7..]), u64::MAX), Ok(65_537));
        // Receiving all expected bytes does not excuse a failed EOF probe.
        let err = pin
            .check(data.as_slice().chain(Failing), u64::MAX)
            .unwrap_err();
        assert_eq!(err, IntegrityError::Read);
        assert!(!format!("{err:?} {err}").contains("canary"));
    }
}

//! Check the actual destination volume without resolving a second path.
//! A capacity observation is advisory. Keep the write and sync checks.
use super::StageError;
use rustix::fs::fstatvfs;
use slingy_core::artifact::IntegrityError;
use slingy_core::inspection::plan::Candidate;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;

/// Logical payload remaining and the bytes the filesystem reports available
/// to an ordinary user. Neither value accounts for future filesystem overhead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopySpace {
    pub required_bytes: u64,
    pub available_bytes: u64,
}

impl CopySpace {
    pub fn fits(&self) -> bool {
        self.required_bytes <= self.available_bytes
    }

    pub(crate) fn observe(fd: impl AsFd, required_bytes: u64) -> Result<Self, StageError> {
        let (_, available_bytes) = capacity(fd)?;
        Ok(Self {
            required_bytes,
            available_bytes,
        })
    }

    fn require(self) -> Result<u64, StageError> {
        if self.fits() {
            Ok(self.available_bytes)
        } else {
            Err(StageError::InsufficientSpace(self))
        }
    }
}

/// The filesystem's accounting unit and available bytes, observed together.
/// f_bfree can include blocks unavailable to an ordinary account.
pub(super) fn capacity(fd: impl AsFd) -> Result<(u64, u64), StageError> {
    let stat = fstatvfs(fd).map_err(|_| StageError::CapacityUnknown)?;
    Ok((stat.f_frsize, available(stat.f_bavail, stat.f_frsize)?))
}

fn available(blocks: u64, fragment: u64) -> Result<u64, StageError> {
    if fragment == 0 {
        return Err(StageError::CapacityUnknown);
    }
    blocks
        .checked_mul(fragment)
        .ok_or(StageError::CapacityUnknown)
}

/// Amortise filesystem queries across many 16 KiB chunks. Always recheck
/// before a write would exceed this interval or the observed free space.
const INTERVAL: u64 = 8 * 1024 * 1024;

pub(crate) struct WheelCopy<'a> {
    candidate: &'a Candidate,
    limit: u64,
    bytes: Option<u64>,
    available: u64,
}

impl<'a> WheelCopy<'a> {
    pub(crate) fn prepare(
        dir: impl AsFd,
        candidate: &'a Candidate,
        limit: u64,
    ) -> Result<Self, StageError> {
        let bytes = candidate
            .checked_size(limit)
            .map_err(StageError::Integrity)?;
        // Only the low-level stream API permits an unknown length. Its
        // caller's upper bound is not a claim about the actual file size.
        let available = CopySpace::observe(dir, bytes.unwrap_or(0))?.require()?;
        Ok(Self {
            candidate,
            limit,
            bytes,
            available,
        })
    }

    pub(crate) fn write(self, input: impl Read, file: &File) -> Result<u64, StageError> {
        let mut writer = CheckedWriter {
            output: file,
            remaining: self.bytes,
            until_check: self.available.min(INTERVAL),
            probe: |required| CopySpace::observe(file, required)?.require(),
            failure: None,
        };
        self.candidate
            .check_into(input, self.limit, &mut writer)
            .map_err(|cause| match cause {
                IntegrityError::Write => writer.failure.unwrap_or(StageError::Storage),
                other => StageError::Integrity(other),
            })
    }
}

struct CheckedWriter<W, F> {
    output: W,
    remaining: Option<u64>,
    until_check: u64,
    probe: F,
    failure: Option<StageError>,
}

impl<W: Write, F: FnMut(u64) -> Result<u64, StageError>> Write for CheckedWriter<W, F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // The integrity checker has already bounded this write by the
        // original locked size or by the caller's limit.
        let len = bytes.len() as u64;
        if len > self.until_check {
            match (self.probe)(self.remaining.unwrap_or(len)) {
                Ok(free) => self.until_check = free.min(INTERVAL),
                Err(error) => {
                    self.failure = Some(error);
                    return Err(io::Error::other(error));
                }
            }
        }
        // Even a future producer with buffers larger than INTERVAL must
        // return here for a fresh check before crossing the next boundary.
        let window = self.until_check.min(len) as usize;
        let written = self.output.write(&bytes[..window])?;
        self.until_check -= written as u64;
        if let Some(remaining) = &mut self.remaining {
            *remaining -= written as u64;
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_distinguishes_an_exact_fit_a_shortage_and_an_unusable_measurement() {
        assert_eq!(available(3, 4096), Ok(12288));
        assert_eq!(available(0, 4096), Ok(0));
        assert_eq!(available(3, 0), Err(StageError::CapacityUnknown));
        assert_eq!(available(u64::MAX, 4096), Err(StageError::CapacityUnknown));
        let exact = CopySpace {
            required_bytes: 12288,
            available_bytes: 12288,
        };
        assert_eq!(exact.require(), Ok(12288));
        let short = CopySpace {
            required_bytes: 12289,
            ..exact
        };
        assert_eq!(short.require(), Err(StageError::InsufficientSpace(short)));
    }

    #[test]
    fn a_shrinking_volume_stops_before_the_next_chunk_reaches_the_file() {
        let mut output = Vec::new();
        let shortage = CopySpace {
            required_bytes: 4,
            available_bytes: 3,
        };
        let mut writer = CheckedWriter {
            output: &mut output,
            remaining: Some(8),
            until_check: 4,
            probe: |required| {
                assert_eq!(required, 4);
                shortage.require()
            },
            failure: None,
        };
        writer.write_all(b"ab").unwrap();
        writer.write_all(b"cd").unwrap();
        // The next two bytes would fit, but the rest of the pin cannot.
        assert!(writer.write_all(b"ef").is_err());
        assert_eq!(
            writer.failure,
            Some(StageError::InsufficientSpace(shortage))
        );
        assert_eq!(output, b"abcd");
    }

    #[test]
    fn a_failed_recheck_cannot_be_treated_as_more_space() {
        let mut writer = CheckedWriter {
            output: Vec::new(),
            remaining: None,
            until_check: 2,
            probe: |required| {
                assert_eq!(required, 3);
                Err(StageError::CapacityUnknown)
            },
            failure: None,
        };
        assert!(writer.write_all(b"abc").is_err());
        assert_eq!(writer.failure, Some(StageError::CapacityUnknown));
        assert!(writer.output.is_empty());
    }
}

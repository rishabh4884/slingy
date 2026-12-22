//! Estimate the reviewed payload on a particular destination volume.
//! File lengths stay private. Public display totals never feed the estimate.
use super::WheelSetReport;
use crate::setup::access;
use crate::staging::{StageError, space};
use std::fmt;
use std::fs::File;

#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct FileSizes(pub(super) Vec<u64>);

impl fmt::Debug for FileSizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FileSizes [private]")
    }
}

/// Model each regular file independently in filesystem accounting units.
/// This is a planning estimate. It cannot predict physical allocation or
/// guarantee that an installation will fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WheelSpace {
    pub unit_bytes: u64,
    pub rounded_file_bytes: u64,
    /// Additional allowance supplied by the provider. No space is reserved.
    pub reserve_bytes: u64,
    pub available_bytes: u64,
}

impl WheelSpace {
    /// Estimated deficit at the time of the observation. A zero deficit
    /// still requires checking actual capacity before and during writes.
    pub fn shortfall_bytes(&self) -> u64 {
        self.rounded_file_bytes
            .saturating_add(self.reserve_bytes)
            .saturating_sub(self.available_bytes)
    }
}

impl WheelSetReport {
    /// After approval, inspect an open, private directory on the intended
    /// volume. No file creation, directory listing or reopening the wheels.
    /// Supply a separate allowance for directories, generated files,
    /// temporary work and other overhead. The prefix may change after review.
    pub fn estimate_space(
        &self,
        directory: &File,
        reserve_bytes: u64,
    ) -> Result<WheelSpace, StageError> {
        if !crate::private_directory(directory) || !access::permits(directory, true) {
            return Err(StageError::Directory);
        }
        let (unit, available) = space::capacity(directory)?;
        self.sizes.estimate(unit, available, reserve_bytes)
    }
}

impl FileSizes {
    fn estimate(
        &self,
        unit_bytes: u64,
        available_bytes: u64,
        reserve_bytes: u64,
    ) -> Result<WheelSpace, StageError> {
        if unit_bytes == 0 {
            return Err(StageError::CapacityUnknown);
        }
        let rounded_file_bytes = self
            .0
            .iter()
            .try_fold(0u64, |sum, &size| {
                let rounded = size.div_ceil(unit_bytes).checked_mul(unit_bytes)?;
                sum.checked_add(rounded)
            })
            .ok_or(StageError::CapacityUnknown)?;
        rounded_file_bytes
            .checked_add(reserve_bytes)
            .ok_or(StageError::CapacityUnknown)?;
        Ok(WheelSpace {
            unit_bytes,
            rounded_file_bytes,
            reserve_bytes,
            available_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_unit_belongs_to_just_one_file() {
        let sizes = FileSizes(vec![0, 1, 2, 4096, 4097]);
        let expected = 5 * 4096;
        let exact = sizes.estimate(4096, expected + 17, 17).unwrap();
        assert_eq!(exact.rounded_file_bytes, expected);
        assert_eq!(exact.shortfall_bytes(), 0);
        let short = sizes.estimate(4096, expected + 16, 17).unwrap();
        assert_eq!(short.shortfall_bytes(), 1);
        assert_eq!(sizes.estimate(1, 0, 0).unwrap().shortfall_bytes(), 8196);
        assert_eq!(sizes.estimate(3, 0, 0).unwrap().shortfall_bytes(), 8202);
        assert!(!format!("{sizes:?}").contains("4097"));
    }

    #[test]
    fn reject_unusable_units_and_overflow_in_rounding_totals_or_allowance() {
        for (sizes, unit, reserve) in [
            (vec![], 0, 0),
            (vec![u64::MAX], 2, 0),
            (vec![1, 1], u64::MAX, 0),
            (vec![u64::MAX], 1, 1),
        ] {
            assert_eq!(
                FileSizes(sizes).estimate(unit, 0, reserve),
                Err(StageError::CapacityUnknown)
            );
        }
    }
}

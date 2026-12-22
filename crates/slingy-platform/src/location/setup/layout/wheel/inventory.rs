//! A task-wide review of explicitly retained local wheels. Looking up a
//! candidate grants neither access to its publisher nor permission to run it.
use super::{
    Plan, ProjectLocation, RegisteredTask, Registration, Request, SetupStore,
    WheelPreparationError as Error, retained::object_name,
};
use slingy_core::inspection::plan::{WheelPins, WheelStorageEntry};
use std::fmt;
use std::io::Read;

mod transfer;
pub use transfer::OfflineTransfer;

/// These observations are local to one approved review. Even a fully
/// verified inventory does not establish that the task can run offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineStatus {
    Verified,
    Missing,
    /// The entry could not be safely opened or failed an integrity check.
    Invalid,
    /// The entry was present but its bytes did not fit the remaining budget.
    OverBudget,
}

#[derive(Debug)]
pub struct OfflineWheel {
    pub packages: String,
    pub runtime: String,
    pub name: String,
    pub version: String,
    pub row: usize,
    pub wheel: usize,
    pub bytes: u64,
    pub status: OfflineStatus,
}

/// A point-in-time inventory, never a reusable authorisation. The file totals
/// include all pinned alternatives. Only the conditional transfer estimates
/// count one build per release.
#[derive(Debug)]
pub struct OfflineInventory {
    pub task: String,
    pub case: Option<String>,
    pub target: Option<String>,
    pub byte_limit: u64,
    /// Budget reserved for attempted checks, including any failures.
    pub charged_bytes: u64,
    /// Some releases were skipped because planning hit its review limit.
    pub wheel_review_limited: bool,
    /// Includes gaps for releases without a single eligible file.
    pub coverage: Vec<WheelPins>,
    /// One estimate per coverage group, in the same order.
    pub transfers: Vec<OfflineTransfer>,
    pub entries: Vec<OfflineWheel>,
    pub verified_bytes: u64,
    /// Sum of all absent pinned files. None indicates arithmetic overflow.
    pub missing_bytes: Option<u64>,
}

/// Review the selected task, retained-file scope and aggregate byte limit
/// before deciding whether to verify anything.
#[must_use]
pub struct OfflineWheelProposal<'a> {
    task: RegisteredTask<'a>,
    limit: u64,
}

impl fmt::Debug for OfflineWheelProposal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OfflineWheelProposal [private]")
    }
}

impl SetupStore<'_> {
    /// Requires authority for checkout inspection and opening the existing
    /// registry, including possible SQLite journal recovery. No wheel is
    /// opened and the private directory is never enumerated.
    pub fn review_offline_wheels<'a>(
        &'a self,
        checkout: &'a ProjectLocation,
        request: Request<'a>,
        limit: u64,
    ) -> Result<OfflineWheelProposal<'a>, Error> {
        let task = self.registered_task(checkout, request)?;
        let scope = task.storage_scope();
        task.plan.wheel_storage_keys(scope).map_err(Error::Choice)?;
        task.recheck(|fresh| fresh.wheel_storage_keys(scope).is_ok())?;
        Ok(OfflineWheelProposal { task, limit })
    }
}

impl OfflineWheelProposal<'_> {
    pub fn registration(&self) -> &Registration {
        &self.task.receipt
    }

    pub fn plan(&self) -> &Plan {
        &self.task.plan
    }

    pub fn byte_limit(&self) -> u64 {
        self.limit
    }

    /// Check each screened, pinned file for this Main in review order.
    /// Requires permission to inspect all those retained entries. No
    /// package code, downloads, temporary copies or repairs are involved.
    /// A zero limit permits only metadata checks. Each file selected for
    /// hashing consumes its whole declared size from the read budget,
    /// even if validation fails. Smaller later files can still fit.
    pub fn verify_approved(self) -> Result<OfflineInventory, Error> {
        let scope = self.task.storage_scope();
        let valid = |fresh: &Plan| fresh.wheel_storage_keys(scope).is_ok();
        let _operation = self.task.begin_operation(valid)?;
        let mut remaining = self.limit;
        let mut verified_bytes = 0;
        let mut missing_bytes = Some(0u64);
        let pins = self
            .task
            .plan
            .wheel_storage_keys(scope)
            .map_err(Error::Choice)?;
        let mut entries = Vec::with_capacity(pins.len());
        let mut verified = Vec::new();
        for pin in pins {
            let bytes = pin.candidate.bytes.ok_or(Error::Changed)?;
            let name = object_name(pin.storage_key());
            let status = match self.task.retained(name, pin.candidate) {
                Ok(None) => {
                    missing_bytes = missing_bytes.and_then(|total| total.checked_add(bytes));
                    OfflineStatus::Missing
                }
                Err(Error::InvalidRetained) => OfflineStatus::Invalid,
                Err(other) => return Err(other),
                Ok(Some(_)) if bytes > remaining => OfflineStatus::OverBudget,
                Ok(Some(object)) => {
                    remaining -= bytes;
                    // The pinned file length is checked before and after
                    // reading. Limit the stream too so even a growing file
                    // cannot force an extra byte beyond the aggregate cap.
                    let result = object.read(|file| {
                        pin.candidate
                            .check_bytes(file.take(bytes), bytes)
                            .map_err(|_| Error::InvalidRetained)
                    });
                    match result {
                        Ok(_) => {
                            verified_bytes += bytes;
                            verified.push(object);
                            OfflineStatus::Verified
                        }
                        Err(Error::InvalidRetained) => OfflineStatus::Invalid,
                        Err(other) => return Err(other),
                    }
                }
            };
            entries.push(entry(pin, bytes, status));
        }
        let transfers = transfer::summarize(&self.task.plan.wheel_pins, &entries)?;
        self.task.recheck(valid)?;
        // An early file may have changed during a long pass. Discard the
        // report if a verified name has since stopped matching.
        for object in verified {
            object.confirm_name().map_err(|_| Error::Changed)?;
        }
        Ok(OfflineInventory {
            task: self.task.plan.task,
            case: self.task.plan.case,
            target: self.task.plan.target,
            byte_limit: self.limit,
            charged_bytes: self.limit - remaining,
            wheel_review_limited: self.task.plan.wheel_review_limited,
            coverage: self.task.plan.wheel_pins,
            transfers,
            entries,
            verified_bytes,
            missing_bytes,
        })
    }
}

fn entry(pin: WheelStorageEntry<'_>, bytes: u64, status: OfflineStatus) -> OfflineWheel {
    let review = pin.review;
    OfflineWheel {
        packages: review.packages.clone(),
        runtime: review.runtime.clone(),
        name: review.name.clone(),
        version: review.version.clone(),
        row: review.row,
        wheel: pin.candidate.wheel,
        bytes,
        status,
    }
}

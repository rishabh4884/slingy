//! Exclude cooperating readers and trials. The controller must separately
//! rule out other writers, including workers left behind by a lost supervisor.
use super::{Error, ProjectLocation, Result, registry};
use crate::{device, setup::access};
use rustix::fs::fstat;

// Match generation/lease.rs. Take the staging lock first to block new
// reservations and lease directory creation, even before the first switch.
const USERS: &str = "generation-users-v1";
const TRIAL: &str = "generation-trial-v1";

struct Held {
    location: ProjectLocation,
    _lock: registry::DirectoryLock,
}

pub(super) struct Idle {
    users: Option<Held>,
    trial: Option<Held>,
    _operation: registry::DirectoryLock,
}

fn lock(location: &ProjectLocation) -> Result<registry::DirectoryLock> {
    registry::DirectoryLock::acquire(location).map_err(|issue| match issue {
        registry::Issue::Busy => Error::Busy,
        registry::Issue::Location => Error::Changed,
        _ => Error::Storage,
    })
}

fn existing(staging: &ProjectLocation, name: &str) -> Result<Option<Held>> {
    match staging.project().probe(name) {
        Ok(None) => return Ok(None),
        Ok(Some(crate::Entry::Directory)) => {}
        _ => return Err(Error::Changed),
    }
    let location = super::super::child(staging, name).map_err(|_| Error::Changed)?;
    Ok(Some(Held {
        _lock: lock(&location)?,
        location,
    }))
}

impl Idle {
    pub(super) fn acquire(
        staging: &ProjectLocation,
        head: Option<registry::GenerationRecord>,
    ) -> Result<Self> {
        let _operation = lock(staging)?;
        let idle = Self {
            users: existing(staging, USERS)?,
            trial: existing(staging, TRIAL)?,
            _operation,
        };
        idle.recheck(staging)?;
        if let Some(head) = head {
            let users = idle.users.as_ref().ok_or(Error::Changed)?;
            let info = fstat(&users.location.project().root).map_err(|_| Error::Storage)?;
            if head.lease[..8] != device(&info).to_le_bytes()
                || head.lease[8..] != info.st_ino.to_le_bytes()
            {
                return Err(Error::Changed);
            }
        }
        Ok(idle)
    }

    pub(super) fn recheck(&self, staging: &ProjectLocation) -> Result<()> {
        for (name, held) in [(USERS, &self.users), (TRIAL, &self.trial)] {
            if let Some(held) = held {
                super::super::check_private(&held.location).map_err(|_| Error::Changed)?;
                if !access::local_volume(&held.location.project().root, true) {
                    return Err(Error::Changed);
                }
                // A released lock alone cannot clear an interrupted session.
                if !matches!(held.location.project().probe(".active"), Ok(None)) {
                    return Err(Error::Busy);
                }
            } else if !matches!(staging.project().probe(name), Ok(None)) {
                return Err(Error::Changed);
            }
        }
        Ok(())
    }
}

//! One shared lock per Main covers older pinned generations as well as
//! today's head. Serialise admission with a switch only for the final step.
use super::{Error, Result};
use crate::{READ, device, private_directory, setup::access};
use rustix::fs::{Mode, OFlags, fstat, fsync, mkdirat, openat};
use rustix::io::Errno;
use std::fs::{File, TryLockError};

const NAME: &str = "generation-users-v1";

pub(super) fn identity(dir: &File) -> Result<[u8; 16]> {
    let stat = fstat(dir).map_err(|_| Error::Storage)?;
    let mut id = [0; 16];
    id[..8].copy_from_slice(&device(&stat).to_le_bytes());
    id[8..].copy_from_slice(&stat.st_ino.to_le_bytes());
    Ok(id)
}

fn open(parent: &File) -> Result<File> {
    let dir = File::from(
        openat(parent, NAME, READ | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| Error::Changed)?,
    );
    if device(&fstat(parent).map_err(|_| Error::Storage)?)
        != device(&fstat(&dir).map_err(|_| Error::Storage)?)
        || !private_directory(&dir)
        || !access::permits(&dir, true)
        || !access::local_volume(&dir, true)
    {
        return Err(Error::Changed);
    }
    Ok(dir)
}

// The first preparation may have crashed after mkdir. Confirm both syncs
// before relying on the directory, including on a retry. No active Main
// may create a replacement for a missing lease directory.
pub(super) fn prepare(parent: &File, existing: Option<[u8; 16]>) -> Result<[u8; 16]> {
    if let Some(expected) = existing {
        confirm(parent, expected)?;
        return Ok(expected);
    }
    match mkdirat(parent, NAME, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(_) => return Err(Error::Storage),
    }
    let dir = open(parent)?;
    fsync(&dir)
        .and_then(|_| fsync(parent))
        .map_err(|_| Error::Storage)?;
    let id = identity(&dir)?;
    confirm(parent, id)?;
    Ok(id)
}

pub(super) fn confirm(parent: &File, expected: [u8; 16]) -> Result<()> {
    if identity(&open(parent)?)? != expected {
        return Err(Error::Changed);
    }
    Ok(())
}

pub(crate) struct Lease {
    directory: File,
    owner: u32,
}

impl Lease {
    pub(super) fn acquire(parent: &File, expected: [u8; 16], exclusive: bool) -> Result<Self> {
        let directory = open(parent)?;
        if identity(&directory)? != expected {
            return Err(Error::Changed);
        }
        if exclusive {
            directory.try_lock()
        } else {
            directory.try_lock_shared()
        }
        .map_err(|error| match error {
            TryLockError::WouldBlock => Error::InUse,
            TryLockError::Error(_) => Error::Storage,
        })?;
        let lease = Self {
            directory,
            owner: std::process::id(),
        };
        confirm(parent, expected)?;
        Ok(lease)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.owner == std::process::id() {
            let _ = self.directory.unlock();
        }
    }
}

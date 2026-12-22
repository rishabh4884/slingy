//! Explicit retention for a single registered Main. Nothing in the checkout
//! supplies a storage path, and no stored object supplies an approval.
use super::{
    Candidate, LocalWheelProposal, RegisteredTask, StageError, StagedWheel,
    WheelPreparationError as Error, WheelProposal, local, stage_wheel,
};
use crate::setup::access;
use crate::staging::WheelCopy;
use crate::{Entry, Project, READ, check_unchanged};
use rustix::fs::{
    AtFlags, Mode, OFlags, RenameFlags, Stat, fchmod, fstat, fsync, openat, renameat_with, unlinkat,
};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use slingy_core::artifact::IntegrityError;
use std::fmt::Write;
use std::fs::File;
use std::io::{Read, Take};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    Stored,
    AlreadyStored,
}

const STORAGE: Error = Error::Stage(StageError::Storage);

fn sync_directory(dir: &Project) -> rustix::io::Result<()> {
    fsync(&dir.root)
}

pub(super) fn object_name(key: [u8; 32]) -> String {
    let mut name = String::from("wheel-v1-");
    for byte in key {
        write!(&mut name, "{byte:02x}").expect("writing to a string cannot fail");
    }
    name
}

impl RegisteredTask<'_> {
    pub(super) fn storage_scope(&self) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"slingy-main-local-wheel-v1")
            .chain_update(self.receipt.project_id().to_le_bytes())
            .chain_update(self.receipt.main_id().to_le_bytes())
            .chain_update(self.claim.staging)
            .finalize()
            .into()
    }

    // Only observe metadata here. Inventory can classify missing and
    // over-budget objects without opening a file for reading.
    pub(super) fn retained(
        &self,
        name: String,
        pin: &Candidate,
    ) -> Result<Option<Object<'_>>, Error> {
        let dir = self.staging.project();
        let Some(info) = stored_info(dir, &name)? else {
            return Ok(None);
        };
        if u64::try_from(info.st_size).ok() != pin.bytes {
            return Err(Error::InvalidRetained);
        }
        Ok(Some(Object { dir, name, info }))
    }
}

pub(super) struct Object<'a> {
    dir: &'a Project,
    name: String,
    info: Stat,
}

impl Object<'_> {
    pub(super) fn stage(
        &self,
        dir: &File,
        candidate: &Candidate,
        limit: u64,
    ) -> Result<StagedWheel, Error> {
        self.read(|file| {
            stage_wheel(dir, candidate, file, limit).map_err(|error| match error {
                StageError::Integrity(_) => Error::InvalidRetained,
                other => Error::Stage(other),
            })
        })
    }

    pub(super) fn confirm_name(&self) -> Result<(), Error> {
        let current = stored_info(self.dir, &self.name)?.ok_or(Error::InvalidRetained)?;
        check_unchanged(&self.info, &current).map_err(|_| Error::InvalidRetained)
    }

    // The name is a lookup hint. Recheck the actual bytes and file identity
    // on every use, even when a caller is merely repeating a retention.
    pub(super) fn read<T>(
        &self,
        read: impl FnOnce(Take<&File>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let file = File::from(
            openat(&self.dir.root, self.name.as_str(), READ, Mode::empty())
                .map_err(|_| Error::InvalidRetained)?,
        );
        confirm(&file, &self.info)?;
        // The reviewed size already matches the lock. Even the verifier's
        // EOF probe must stay within that budget if the file grows mid-read.
        let size = u64::try_from(self.info.st_size).map_err(|_| Error::InvalidRetained)?;
        let result = read((&file).take(size))?;
        confirm(&file, &self.info)?;
        self.confirm_name()?;
        Ok(result)
    }
}

impl WheelProposal<'_> {
    fn object_name(&self) -> Result<String, Error> {
        let key = self
            .plan()
            .wheel_storage_key(self.key, self.limit, self.task.storage_scope())
            .map_err(Error::Choice)?;
        Ok(object_name(key))
    }

    /// After a fresh decision authorising use of this Main's retained local
    /// bytes, verify the object against the current lock and return a separate
    /// private stream. No local source, other checkout or network is consulted
    /// on a miss. The caller must still enforce current access policy.
    pub fn reuse_approved(self) -> Result<StagedWheel, Error> {
        self.with_staging(|dir, candidate, limit| {
            self.task
                .retained(self.object_name()?, candidate)?
                .ok_or(Error::NotRetained)?
                .stage(dir, candidate, limit)
        })
    }
}

impl LocalWheelProposal<'_, '_> {
    /// Retain a copy for offline use after approval of both the source read
    /// and persistent storage. Neither this action nor reuse installs a
    /// package or changes Main's verification status. The source is checked
    /// even when an identical object is already retained.
    pub fn retain_approved(self) -> Result<Retention, Error> {
        self.retain_with_sync(sync_directory)
    }

    pub(super) fn retain_with_sync(
        self,
        sync: fn(&Project) -> rustix::io::Result<()>,
    ) -> Result<Retention, Error> {
        let proposal = self.proposal();
        let _operation = proposal.begin_operation()?;
        let name = proposal.object_name()?;
        let (_, pin) = proposal.selected();
        let limit = proposal.limit;
        let dir = proposal.task.staging.project();
        if let Some(existing) = proposal.task.retained(name.clone(), pin)? {
            existing.read(|file| {
                pin.check_bytes(file, limit)
                    .map_err(|_| Error::InvalidRetained)?;
                self.with_source(|source| pin.check_bytes(source, limit).map_err(source_error))?;
                // An earlier writer may have exited after rename but before
                // directory sync. Confirm durability even on an idempotent retry.
                // Keep the retained descriptor pinned through both checks.
                proposal.recheck()?;
                sync(dir).map_err(|_| Error::RetentionUncertain)
            })?;
            proposal.recheck()?;
            return Ok(Retention::AlreadyStored);
        }

        // A repeat retention above needs no second copy.
        let copy = WheelCopy::prepare(&dir.root, pin, limit).map_err(Error::Stage)?;
        let mut draft = Draft::new(dir)?;
        self.with_source(|file| copy.write(file, &draft.file).map_err(Error::Stage))?;
        let info = draft.seal()?;
        pin.check_bytes(&draft.file, limit).map_err(|_| STORAGE)?;
        proposal.recheck()?;
        draft.publish(&name, &info, sync)?;
        proposal.recheck().map_err(|_| Error::RetentionUncertain)?;
        Ok(Retention::Stored)
    }
}

fn source_error(error: IntegrityError) -> Error {
    match error {
        IntegrityError::Write => STORAGE,
        other => Error::Stage(StageError::Integrity(other)),
    }
}

fn stored_info(dir: &Project, name: &str) -> Result<Option<Stat>, Error> {
    match dir.lookup(name).map_err(|_| Error::InvalidRetained)? {
        None => Ok(None),
        Some(node)
            if node.kind == Entry::File
                && local::eligible(&node.info)
                && node.info.st_mode & 0o7777 == 0o400 =>
        {
            Ok(Some(node.info))
        }
        _ => Err(Error::InvalidRetained),
    }
}

fn confirm(file: &File, info: &Stat) -> Result<(), Error> {
    let actual = fstat(file).map_err(|_| Error::InvalidRetained)?;
    if !local::eligible(&actual) || !access::permits(file, true) || actual.st_gid != info.st_gid {
        return Err(Error::InvalidRetained);
    }
    check_unchanged(info, &actual).map_err(|_| Error::InvalidRetained)
}

// Temporary names never qualify for lookup. An interrupted process may
// leave one behind. A retry neither adopts nor deletes another attempt.
struct Draft<'a> {
    dir: &'a Project,
    name: String,
    file: File,
    published: bool,
}

impl<'a> Draft<'a> {
    fn new(dir: &'a Project) -> Result<Self, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        for _ in 0..8 {
            let attempt = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!(".wheel-part-{}-{attempt}", std::process::id());
            let file = match openat(&dir.root, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
                Ok(fd) => File::from(fd),
                Err(Errno::EXIST) => continue,
                Err(_) => return Err(STORAGE),
            };
            let draft = Self {
                dir,
                name,
                file,
                published: false,
            };
            let info = fstat(&draft.file).map_err(|_| STORAGE)?;
            if info.st_mode & 0o7777 != 0o600 || info.st_nlink != 1 || info.st_size != 0 {
                return Err(STORAGE);
            }
            confirm(&draft.file, &info).map_err(|_| STORAGE)?;
            return Ok(draft);
        }
        Err(STORAGE)
    }

    fn seal(&mut self) -> Result<Stat, Error> {
        fchmod(&self.file, Mode::RUSR).map_err(|_| STORAGE)?;
        self.file.sync_all().map_err(|_| STORAGE)?;
        let info = stored_info(self.dir, &self.name)?.ok_or(STORAGE)?;
        confirm(&self.file, &info).map_err(|_| STORAGE)?;
        // chmod alone would leave the writer usable. Replace it with a
        // checked reader before readback and publication.
        let reader = File::from(
            openat(&self.dir.root, self.name.as_str(), READ, Mode::empty()).map_err(|_| STORAGE)?,
        );
        confirm(&reader, &info).map_err(|_| STORAGE)?;
        self.file = reader;
        Ok(info)
    }

    fn publish(
        mut self,
        name: &str,
        info: &Stat,
        sync: fn(&Project) -> rustix::io::Result<()>,
    ) -> Result<(), Error> {
        confirm(&self.file, info)?;
        let current = stored_info(self.dir, &self.name)?.ok_or(STORAGE)?;
        check_unchanged(info, &current).map_err(|_| Error::Changed)?;
        let root = &self.dir.root;
        renameat_with(root, self.name.as_str(), root, name, RenameFlags::NOREPLACE).map_err(
            |e| {
                if e == Errno::EXIST {
                    Error::Changed
                } else {
                    Error::RetentionUncertain
                }
            },
        )?;
        self.published = true;
        sync(self.dir).map_err(|_| Error::RetentionUncertain)?;
        let after = stored_info(self.dir, name)
            .ok()
            .flatten()
            .ok_or(Error::RetentionUncertain)?;
        if (after.st_dev, after.st_ino, after.st_size) != (info.st_dev, info.st_ino, info.st_size) {
            return Err(Error::RetentionUncertain);
        }
        confirm(&self.file, &after).map_err(|_| Error::RetentionUncertain)
    }
}

impl Drop for Draft<'_> {
    fn drop(&mut self) {
        if !self.published
            && let Ok(Some(node)) = self.dir.lookup(&self.name)
            && let Ok(info) = fstat(&self.file)
            && check_unchanged(&info, &node.info).is_ok()
        {
            let _ = unlinkat(&self.dir.root, self.name.as_str(), AtFlags::empty());
        }
    }
}

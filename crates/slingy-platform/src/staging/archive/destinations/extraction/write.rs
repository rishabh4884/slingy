//! Build only under the fresh draft. Recheck available space throughout,
//! then close each writer before the independent read-only traversal.
use super::{
    Children, Error, ExtractionProposal, Node, Result, Source, WheelSpace, cancelled, disk, payload,
};
use crate::staging::space;
use rustix::fs::{Mode, fchmod, fsync, mkdirat};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Write;
use std::sync::atomic::AtomicBool;

const WINDOW: u64 = 8 * 1024 * 1024;

pub(super) struct Writer<'a, 'w> {
    plan: &'a ExtractionProposal<'w>,
    cancel: &'a AtomicBool,
    unit: u64,
    remaining: u64,
}

impl<'a, 'w> Writer<'a, 'w> {
    pub fn new(
        plan: &'a ExtractionProposal<'w>,
        space: WheelSpace,
        cancel: &'a AtomicBool,
    ) -> Result<Self> {
        if space.shortfall_bytes() > 0 {
            return Err(Error::Shortfall);
        }
        Ok(Self {
            plan,
            cancel,
            unit: space.unit_bytes,
            remaining: space
                .rounded_file_bytes
                .checked_add(space.reserve_bytes)
                .ok_or(Error::Capacity)?,
        })
    }

    pub fn check_space(&self) -> Result<()> {
        cancelled(self.cancel)?;
        let (unit, available) = space::capacity(self.plan.target.parent)?;
        if unit != self.unit {
            return Err(Error::Capacity);
        }
        if available < self.remaining {
            return Err(Error::Shortfall);
        }
        Ok(())
    }

    pub fn populate(&mut self, dir: &File, children: &Children) -> Result<()> {
        for (name, node) in children {
            self.check_space()?;
            match node {
                Node::Directory(next) => {
                    mkdirat(dir, name.as_str(), Mode::RWXU).map_err(|_| Error::Storage)?;
                    let sub = disk::directory(dir, name)?;
                    self.populate(&sub, next)?;
                    disk::confirm(dir, name, &sub)?;
                }
                Node::File(source) => self.write_file(dir, name, source)?,
            }
        }
        fsync(dir).map_err(|_| Error::Storage)
    }

    fn write_file(&mut self, parent: &File, name: &str, source: &Source) -> Result<()> {
        let input = &self.plan.wheels[source.wheel].source;
        let mut file = disk::create(parent, name)?;
        let mut hash = Sha256::new();
        let mut window = WINDOW;
        let mut written = 0u64;
        payload::try_visit::<Error>(&input.file, &source.member, |chunk| {
            cancelled(self.cancel)?;
            let len = chunk.len() as u64;
            if len > window {
                self.check_space()?;
                window = WINDOW;
            }
            file.write_all(chunk).map_err(|_| Error::Storage)?;
            hash.update(chunk);
            window -= len;
            let previous = written.div_ceil(self.unit);
            written += len;
            // Charge an accounting unit only once across chunk boundaries.
            let used = (written.div_ceil(self.unit) - previous)
                .checked_mul(self.unit)
                .ok_or(Error::Capacity)?;
            self.remaining = self.remaining.checked_sub(used).ok_or(Error::Capacity)?;
            Ok(())
        })?;
        let digest: [u8; 32] = hash.finalize().into();
        if digest != source.digest {
            return Err(Error::Changed);
        }
        fchmod(&file, Mode::RUSR).map_err(|_| Error::Storage)?;
        file.sync_all().map_err(|_| Error::Storage)?;
        disk::checked(&file, false)?;
        disk::confirm(parent, name, &file)
    }
}

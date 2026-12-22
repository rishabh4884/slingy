//! Pin every lookup to its already-open parent. Only a successful exact
//! readback can cross the single no-replace rename boundary.
use super::{Error, Result, cancelled};
use crate::{READ, check_unchanged, setup::access};
use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, RenameFlags, Stat, fstat, fsync, mkdirat, openat,
    renameat_with, statat,
};
use rustix::io::Errno;
use rustix::process::geteuid;
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(test)]
mod tests;

pub(super) fn same(a: &Stat, b: &Stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

fn valid(info: &Stat, kind: FileType, mode: libc::mode_t) -> bool {
    // Do not open an evicted macOS placeholder and trigger a provider fetch.
    #[cfg(target_os = "macos")]
    if info.st_flags & 0x4000_0000 != 0 {
        return false;
    }
    FileType::from_raw_mode(info.st_mode) == kind
        && info.st_uid == geteuid().as_raw()
        && info.st_mode & 0o7777 == mode
        && if kind == FileType::Directory {
            info.st_nlink > 0
        } else {
            info.st_nlink == 1
        }
}

pub(super) fn checked(file: &File, directory: bool) -> Result<Stat> {
    let info = fstat(file).map_err(|_| Error::Storage)?;
    let ok = if directory {
        valid(&info, FileType::Directory, 0o700)
    } else {
        valid(&info, FileType::RegularFile, 0o400)
    };
    if !ok || !access::permits(file, true) {
        return Err(Error::Changed);
    }
    Ok(info)
}

pub(super) fn parent(file: &File) -> Result<Stat> {
    let info = checked(file, true).map_err(|_| Error::Target)?;
    if !access::local_volume(file, true) {
        return Err(Error::Target);
    }
    Ok(info)
}

fn named(parent: &File, name: &str) -> Result<Stat> {
    let info = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| Error::Changed)?;
    if info.st_dev != fstat(parent).map_err(|_| Error::Storage)?.st_dev {
        return Err(Error::Changed);
    }
    Ok(info)
}

pub(super) fn unchanged(before: &Stat, after: &Stat) -> Result<()> {
    if before.st_uid != after.st_uid || before.st_gid != after.st_gid {
        return Err(Error::Changed);
    }
    check_unchanged(before, after).map_err(|_| Error::Changed)
}

pub(super) fn confirm(parent: &File, name: &str, file: &File) -> Result<()> {
    let info = fstat(file).map_err(|_| Error::Storage)?;
    unchanged(&info, &named(parent, name)?)
}

pub(super) fn directory(parent: &File, name: &str) -> Result<File> {
    let before = named(parent, name)?;
    if !valid(&before, FileType::Directory, 0o700) {
        return Err(Error::Changed);
    }
    let dir = File::from(
        openat(parent, name, READ | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| Error::Changed)?,
    );
    unchanged(&before, &checked(&dir, true)?)?;
    Ok(dir)
}

pub(super) fn reader(parent: &File, name: &str, expected: u64) -> Result<File> {
    let before = named(parent, name)?;
    if !valid(&before, FileType::RegularFile, 0o400)
        || u64::try_from(before.st_size) != Ok(expected)
    {
        return Err(Error::Changed);
    }
    let file = File::from(openat(parent, name, READ, Mode::empty()).map_err(|_| Error::Changed)?);
    unchanged(&before, &checked(&file, false)?)?;
    Ok(file)
}

pub(super) fn create(parent: &File, name: &str) -> Result<File> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = File::from(
        openat(parent, name, flags, Mode::RUSR | Mode::WUSR).map_err(|_| Error::Storage)?,
    );
    let info = fstat(&file).map_err(|_| Error::Storage)?;
    if !valid(&info, FileType::RegularFile, 0o600)
        || info.st_size != 0
        || !access::permits(&file, true)
    {
        return Err(Error::Changed);
    }
    unchanged(&info, &named(parent, name)?)?;
    Ok(file)
}

pub(super) fn require_absent(parent: &File, name: &str) -> Result<()> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(()),
        Ok(_) => Err(Error::Occupied),
        Err(_) => Err(Error::Storage),
    }
}

pub(super) struct Draft<'a> {
    parent: &'a File,
    name: String,
    pub(super) root: File,
}

impl<'a> Draft<'a> {
    pub(super) fn new(parent: &'a File) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..16 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!(".slingy-unpack-{}-{id}", std::process::id());
            match mkdirat(parent, name.as_str(), Mode::RWXU) {
                Err(Errno::EXIST) => continue,
                Err(_) => return Err(Error::Storage),
                Ok(()) => (),
            }
            let root = directory(parent, &name)?;
            return Ok(Self { parent, name, root });
        }
        Err(Error::Storage)
    }

    pub(super) fn publish(self, name: &str, cancel: &AtomicBool) -> Result<()> {
        self.publish_with_sync(name, cancel, |parent| fsync(parent))
    }

    fn publish_with_sync(
        self,
        name: &str,
        cancel: &AtomicBool,
        sync: fn(&File) -> rustix::io::Result<()>,
    ) -> Result<()> {
        confirm(self.parent, &self.name, &self.root)?;
        cancelled(cancel)?;
        renameat_with(
            self.parent,
            self.name.as_str(),
            self.parent,
            name,
            RenameFlags::NOREPLACE,
        )
        .map_err(|e| {
            if e == Errno::EXIST {
                Error::Occupied
            } else {
                Error::Uncertain
            }
        })?;
        // The move can change ctime. Compare the fresh named and open
        // objects, not a pre-rename stamp. Never roll back an uncertain move.
        sync(self.parent).map_err(|_| Error::Uncertain)?;
        checked(&self.root, true).map_err(|_| Error::Uncertain)?;
        confirm(self.parent, name, &self.root).map_err(|_| Error::Uncertain)
    }
}

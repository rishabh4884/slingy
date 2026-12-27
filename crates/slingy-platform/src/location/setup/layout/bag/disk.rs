//! Descriptor-relative access to ordinary local files and directories only.
use super::{Error, Result};
use crate::{READ, check_unchanged, setup::access};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat, fstat, mkdirat, openat, statat};
use rustix::io::Errno;
use rustix::process::geteuid;
use std::fs::File;

// Refuse anything we cannot reproduce with owner-only access. In particular,
// preflight the named object before opening a FIFO, device or cloud placeholder.
fn eligible(info: &Stat) -> Result<()> {
    #[cfg(target_os = "macos")]
    if info.st_flags != 0 {
        return Err(Error::Metadata);
    }
    let mode = info.st_mode;
    let needed = match FileType::from_raw_mode(mode) {
        FileType::Directory if info.st_nlink > 0 => 0o700,
        FileType::RegularFile if info.st_nlink == 1 && info.st_size >= 0 => 0o600,
        _ => return Err(Error::Unsupported),
    };
    if info.st_uid != geteuid().as_raw() || mode & needed != needed || mode & 0o7022 != 0 {
        return Err(Error::Metadata);
    }
    Ok(())
}

// The OS can tag newly created objects. Accept only identical provenance on
// both sides, never manufacture it or silently lose another attribute.
#[cfg(target_os = "macos")]
fn attributes(file: &File) -> Result<Option<[u8; 11]>> {
    use rustix::fs::{fgetxattr, flistxattr};

    let mut names = [0; 32];
    let count = flistxattr(file, &mut names[..]).map_err(|_| Error::Metadata)?;
    if count == 0 {
        return Ok(None);
    }
    let mut tag = [0; 11];
    if &names[..count] != b"com.apple.provenance\0"
        || fgetxattr(file, "com.apple.provenance", &mut tag[..]) != Ok(tag.len())
    {
        return Err(Error::Metadata);
    }
    Ok(Some(tag))
}

#[cfg(target_os = "linux")]
fn attributes(file: &File) -> Result<()> {
    use rustix::fs::{StatxAttributes, StatxFlags, flistxattr_query, ioctl_getflags, statx};

    // statx also reports mount roots, including same-device bind mounts.
    let extended =
        statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID).map_err(|_| Error::Metadata)?;
    // Linux FS_INDEX_FL and FS_EXTENT_FL describe internal layout only.
    const LAYOUT: u32 = 0x1000 | 0x80000;
    if extended.stx_mask & StatxFlags::MNT_ID.bits() == 0
        || !extended
            .stx_attributes_mask
            .contains(StatxAttributes::MOUNT_ROOT)
        || !extended.stx_attributes.is_empty()
        || flistxattr_query(file) != Ok(0)
        || !ioctl_getflags(file).is_ok_and(|flags| flags.bits() & !LAYOUT == 0)
    {
        return Err(Error::Metadata);
    }
    Ok(())
}

#[test]
fn eligibility_rejects_special_modes_and_sockets_before_open() {
    let root = crate::tests::Fixture::new();
    let file = File::create_new(root.0.join("ordinary")).unwrap();
    let mut info = fstat(&file).unwrap();
    info.st_mode = FileType::RegularFile.as_raw_mode() | 0o600;
    assert_eq!(eligible(&info), Ok(()));
    for mode in [0o4600, 0o2600, 0o1600] {
        info.st_mode = FileType::RegularFile.as_raw_mode() | mode;
        assert_eq!(eligible(&info), Err(Error::Metadata));
    }
    info.st_mode = FileType::Socket.as_raw_mode() | 0o600;
    assert_eq!(eligible(&info), Err(Error::Unsupported));
}

fn unchanged(before: &Stat, after: &Stat) -> Result<()> {
    eligible(after)?;
    if before.st_gid != after.st_gid || before.st_uid != after.st_uid {
        return Err(Error::Changed);
    }
    check_unchanged(before, after).map_err(|_| Error::Changed)
}

pub(super) struct Stamp {
    info: Stat,
    #[cfg(target_os = "macos")]
    provenance: Option<[u8; 11]>,
}

impl Stamp {
    pub fn read(file: &File) -> Result<Self> {
        let info = fstat(file).map_err(|_| Error::Storage)?;
        eligible(&info)?;
        if !access::permits(file, true) {
            return Err(Error::Metadata);
        }
        #[cfg(target_os = "linux")]
        attributes(file)?;
        Ok(Self {
            info,
            #[cfg(target_os = "macos")]
            provenance: attributes(file)?,
        })
    }

    pub fn is_dir(&self) -> bool {
        FileType::from_raw_mode(self.info.st_mode) == FileType::Directory
    }

    pub fn size(&self) -> u64 {
        self.info.st_size as u64
    }

    pub fn executable(&self) -> bool {
        self.info.st_mode & 0o100 != 0
    }

    pub fn confirm(&self, file: &File) -> Result<()> {
        let fresh = Self::read(file)?;
        #[cfg(target_os = "macos")]
        if self.provenance != fresh.provenance {
            return Err(Error::Changed);
        }
        unchanged(&self.info, &fresh.info)
    }

    // Only the root's change time may differ after the exclusive move.
    pub fn renamed(&mut self, file: &File) -> Result<()> {
        let current = fstat(file).map_err(|_| Error::Storage)?;
        self.info.st_ctime = current.st_ctime;
        self.info.st_ctime_nsec = current.st_ctime_nsec;
        self.confirm(file)
    }

    pub fn named(&self, parent: &File, name: &str) -> Result<()> {
        let current =
            statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| Error::Changed)?;
        unchanged(&self.info, &current)
    }

    fn private_mode(&self) -> libc::mode_t {
        self.info.st_mode & 0o700
    }

    // In particular, do not adjust timestamps on a returned alias or an
    // unexpected object when a name-creating clone is opened for readback.
    pub fn check_clone(&self, input: &Self, seed: &Self) -> Result<()> {
        if self.is_dir()
            || self.info.st_dev != input.info.st_dev
            || self.info.st_dev != seed.info.st_dev
            || self.info.st_ino == input.info.st_ino
            || self.info.st_ino == seed.info.st_ino
            || self.info.st_gid != input.info.st_gid
            || self.info.st_mode & 0o7777 != input.private_mode()
            || self.size() != input.size()
        {
            return Err(Error::Changed);
        }
        Ok(())
    }

    // Only the fresh copy gets a new inode, change/creation times and
    // private mode. Preserve the reviewed modification time exactly.
    pub fn finish(&self, source: &File, output: &File) -> Result<Self> {
        let modified = source
            .metadata()
            .and_then(|m| m.modified())
            .map_err(|_| Error::Changed)?;
        output
            .set_modified(modified)
            .and_then(|()| output.sync_all())
            .map_err(|_| Error::Storage)?;
        let copy = Self::read(output)?;
        let a = &self.info;
        let b = &copy.info;
        if a.st_dev != b.st_dev
            || a.st_ino == b.st_ino
            || a.st_gid != b.st_gid
            || b.st_mode & 0o7777 != self.private_mode()
            || a.st_mtime != b.st_mtime
            || a.st_mtime_nsec != b.st_mtime_nsec
            || self.is_dir() != copy.is_dir()
            || (!self.is_dir() && self.size() != copy.size())
        {
            return Err(Error::Changed);
        }
        #[cfg(target_os = "macos")]
        if self.provenance != copy.provenance {
            return Err(Error::Metadata);
        }
        Ok(copy)
    }

    pub fn create(&self, parent: &File, name: &str) -> Result<File> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mode = Mode::from_raw_mode(self.private_mode());
        let output = File::from(openat(parent, name, flags, mode).map_err(create_error)?);
        let new = Self::read(&output)?;
        if new.info.st_mode & 0o7777 != self.private_mode() || new.size() != 0 {
            return Err(Error::Changed);
        }
        new.named(parent, name)?;
        Ok(output)
    }
}

pub(super) fn open(parent: &File, name: &str, expected: Option<&Stamp>) -> Result<(File, Stamp)> {
    let before = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| Error::Changed)?;
    eligible(&before)?;
    if before.st_dev != fstat(parent).map_err(|_| Error::Storage)?.st_dev {
        return Err(Error::Unsupported);
    }
    if let Some(expected) = expected {
        unchanged(&expected.info, &before)?;
    }
    let mut flags = READ;
    if FileType::from_raw_mode(before.st_mode) == FileType::Directory {
        flags |= OFlags::DIRECTORY;
    }
    let file = File::from(openat(parent, name, flags, Mode::empty()).map_err(|_| Error::Changed)?);
    let stamp = Stamp::read(&file)?;
    unchanged(&before, &stamp.info)?;
    Ok((file, stamp))
}

fn create_error(error: Errno) -> Error {
    if error == Errno::EXIST {
        Error::Occupied
    } else {
        Error::Storage
    }
}

pub(super) fn create_dir(parent: &File, name: &str) -> Result<File> {
    mkdirat(parent, name, Mode::RWXU).map_err(create_error)?;
    let (dir, stamp) = open(parent, name, None)?;
    if !stamp.is_dir() || stamp.info.st_mode & 0o7777 != 0o700 {
        return Err(Error::Changed);
    }
    Ok(dir)
}

pub(super) fn absent(parent: &File, name: &str) -> Result<()> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(()),
        Ok(_) => Err(Error::Occupied),
        Err(_) => Err(Error::Storage),
    }
}

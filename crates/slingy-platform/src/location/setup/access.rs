//! Check already opened objects. Permissions and volume type complement
//! the caller's ownership, mode, directory identity and separation checks.
use std::os::fd::AsFd;

#[cfg(target_os = "macos")]
pub(crate) fn permits(fd: impl AsFd, private: bool) -> bool {
    use calcifer_macos_acl::{FLAG_INHERITED, PERMISSION_DELETE, TAG_DENY, read_acl};

    read_acl(fd.as_fd()).is_ok_and(|acl| {
        // Standard Mac home folders can deny deletion of the folder
        // itself. This cannot grant access or propagate to new children.
        acl.is_empty()
            || (!private
                && acl.flags == 0
                && acl.entries.iter().all(|entry| {
                    entry.tag == TAG_DENY
                        && entry.flags & !FLAG_INHERITED == 0
                        && entry.permissions == PERMISSION_DELETE
                }))
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn permits(fd: impl AsFd, _private: bool) -> bool {
    use rustix::fs::fgetxattr_query;
    use rustix::io::Errno;

    // An access ACL can be masked by today's mode. A default ACL affects
    // future children even when this directory has no extra access grants.
    // Unsupported or inaccessible metadata cannot establish absence.
    ["system.posix_acl_access", "system.posix_acl_default"]
        .into_iter()
        .all(|name| fgetxattr_query(&fd, name) == Err(Errno::NODATA))
}

#[cfg(target_os = "macos")]
pub(crate) fn local_volume(fd: impl AsFd, writable: bool) -> bool {
    rustix::fs::fstatfs(fd).is_ok_and(|v| local_apfs(&v, writable))
}

#[cfg(target_os = "macos")]
fn local_apfs(volume: &rustix::fs::StatFs, writable: bool) -> bool {
    let name = volume.f_fstypename.map(|c| c as u8);
    let flags = volume.f_flags;
    name.starts_with(b"apfs\0")
        && flags & libc::MNT_LOCAL as u32 != 0
        && flags & libc::MNT_IGNORE_OWNERSHIP as u32 == 0
        && (!writable || flags & libc::MNT_RDONLY as u32 == 0)
}

#[cfg(target_os = "linux")]
pub(crate) fn local_volume(fd: impl AsFd, writable: bool) -> bool {
    use rustix::fs::{FsWord, StatVfsMountFlags, fstatfs, fstatvfs};

    // This identifies a filesystem family, not its backing storage.
    // ext2/3/4 share a magic number and an overlay can hide other mounts.
    // FsWord and the libc constants differ in signedness on some targets.
    #[allow(clippy::unnecessary_cast)]
    const FAMILIES: [FsWord; 5] = [
        libc::EXT4_SUPER_MAGIC as FsWord,
        libc::XFS_SUPER_MAGIC as FsWord,
        libc::TMPFS_MAGIC as FsWord,
        libc::BTRFS_SUPER_MAGIC as FsWord,
        libc::OVERLAYFS_SUPER_MAGIC as FsWord,
    ];
    fstatfs(&fd).is_ok_and(|volume| FAMILIES.contains(&volume.f_type))
        && (!writable || fstatvfs(fd).is_ok_and(|v| !v.f_flag.contains(StatVfsMountFlags::RDONLY)))
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn masked_acl(owner: u16) -> Vec<u8> {
    // Linux UAPI posix_acl_xattr.h version 2. The zero mask prevents
    // the extra named user entry from granting access to the fixture.
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, perms, id) in [
        (1u16, owner, u32::MAX),
        (2, 4, 1),         // named user
        (4, 0, u32::MAX),  // group
        (16, 0, u32::MAX), // mask
        (32, 0, u32::MAX), // other
    ] {
        acl.extend_from_slice(&tag.to_le_bytes());
        acl.extend_from_slice(&perms.to_le_bytes());
        acl.extend_from_slice(&id.to_le_bytes());
    }
    acl
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs::{self, File};

    #[test]
    fn a_plain_directory_and_file_pass_on_the_test_volume() {
        let root = Fixture::new();
        let directory = File::open(&root.0).unwrap();
        let file = File::create_new(root.0.join("record")).unwrap();
        for fd in [&directory, &file] {
            assert!(local_volume(fd, true));
            assert!(local_volume(fd, false));
            assert!(permits(fd, false));
            assert!(permits(fd, true));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_local_ownership_enforcing_mount_is_required_for_writes() {
        let root = Fixture::new();
        let mut volume = rustix::fs::fstatfs(File::open(&root.0).unwrap()).unwrap();
        let flags = volume.f_flags;
        for invalid in [
            flags & !(libc::MNT_LOCAL as u32),
            flags | libc::MNT_IGNORE_OWNERSHIP as u32,
        ] {
            volume.f_flags = invalid;
            assert!(!local_apfs(&volume, true));
            assert!(!local_apfs(&volume, false));
        }
        volume.f_flags = flags | libc::MNT_RDONLY as u32;
        assert!(local_apfs(&volume, false));
        assert!(!local_apfs(&volume, true));
        volume.f_flags = flags;
        volume.f_fstypename[4] = b'x' as libc::c_char;
        assert!(!local_apfs(&volume, true));
        assert!(!local_apfs(&volume, false));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_non_propagating_delete_denials_are_allowed_outside_private_state() {
        use std::process::Command;

        let root = Fixture::new();
        let path = root.0.join("candidate");
        fs::create_dir(&path).unwrap();
        let directory = File::open(&path).unwrap();
        for (rule, permitted) in [
            ("everyone deny delete", true),
            ("everyone deny delete,directory_inherit", false),
            ("everyone allow list", false),
            ("everyone allow list,directory_inherit", false),
        ] {
            let result = Command::new("/bin/chmod")
                .env_clear()
                .args(["+a", rule])
                .arg(&path)
                .output()
                .unwrap();
            assert!(result.status.success(), "{rule}: {result:?}");
            let observed = (permits(&directory, false), permits(&directory, true));
            // Remove the test rule from this disposable directory only.
            calcifer_macos_acl::clear_acl(directory.as_fd()).unwrap();
            assert_eq!(observed, (permitted, false), "{rule}");
            assert!(permits(&directory, true));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn even_an_owner_only_mode_can_hide_an_access_or_default_acl() {
        use rustix::fs::{XattrFlags, fremovexattr, fsetxattr};
        use std::os::unix::fs::MetadataExt;

        let root = Fixture::new();
        let directory = File::open(&root.0).unwrap();
        let acl = masked_acl(7);
        for name in ["system.posix_acl_access", "system.posix_acl_default"] {
            fsetxattr(&directory, name, &acl, XattrFlags::CREATE).unwrap();
            assert_eq!(fs::metadata(&root.0).unwrap().mode() & 0o777, 0o700);
            assert!(!permits(&directory, false));
            assert!(!permits(&directory, true));
            fremovexattr(&directory, name).unwrap();
            assert!(permits(&directory, true));
        }
    }
}

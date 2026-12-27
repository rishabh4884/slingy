//! Each unsupported entry invalidates a previously reviewable tree.
use super::*;
use std::os::unix::fs::symlink;

#[track_caller]
fn refuses(change: impl FnOnce(&Path)) {
    let root = Fixture::new();
    let (home, checkout) = setup(&root);
    let store = SetupStore::open(&home).unwrap();
    let cancel = AtomicBool::new(false);
    let review = || store.review_capture(&checkout, CaptureLimits::default(), &cancel);
    let dir = checkout.normalized_path();
    directory(&dir.join("nested"));
    drop(review().unwrap());
    change(&dir);
    assert!(review().is_err());
}

#[test]
fn neither_links_outside_main_nor_aliases_within_it_can_be_ignored() {
    refuses(|dir| symlink("..", dir.join("parent")).unwrap());
    refuses(|dir| symlink(".slingy", dir.join("alias")).unwrap());
    refuses(|dir| symlink("missing", dir.join("dangling")).unwrap());
    refuses(|dir| fs::hard_link(dir.join(".slingy"), dir.join("alias")).unwrap());
}

#[test]
fn special_files_stop_review_without_a_reader_or_writer() {
    refuses(|dir| {
        #[cfg(target_os = "linux")]
        rustix::fs::mkfifoat(File::open(dir).unwrap(), "pipe", rustix::fs::Mode::RUSR).unwrap();
        #[cfg(target_os = "macos")]
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .env_clear()
                .arg(dir.join("pipe"))
                .status()
                .unwrap()
                .success()
        );
    });
    refuses(|dir| drop(std::os::unix::net::UnixDatagram::bind(dir.join("s")).unwrap()));
}

#[test]
fn ambiguous_and_unrepresentable_names_stop_review() {
    for name in ["nested\\name", "new\nline", "C:external", "café"] {
        refuses(|dir| write(&dir.join(name), "private"));
    }
    // Linux permits non-UTF-8 filenames on the supported test volumes.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        refuses(|dir| write(&dir.join(std::ffi::OsStr::from_bytes(b"\xff")), "private"));
    }
}

#[test]
fn git_markers_at_any_depth_or_above_main_stop_review() {
    for marker in [".git", ".GiT", "nested/.git", "nested/.GiT"] {
        refuses(|dir| write(&dir.join(marker), "gitdir: ../elsewhere"));
        refuses(|dir| directory(&dir.join(marker)));
    }
    refuses(|dir| directory(&dir.parent().unwrap().join(".git")));
    for relative in [".", "nested", ".."] {
        refuses(|dir| {
            let bare = dir.join(relative);
            directory(&bare.join("objects"));
            directory(&bare.join("refs"));
            write(&bare.join("HEAD"), "ref: refs/heads/main\n");
        });
    }
}

#[test]
fn unsupported_attributes_on_files_and_directories_cannot_disappear_in_a_copy() {
    use rustix::fs::{XattrFlags, fsetxattr};

    for name in [".slingy", "nested", "."] {
        refuses(|dir| {
            let file = File::open(dir.join(name)).unwrap();
            fsetxattr(&file, "user.slingy-test", b"private", XattrFlags::CREATE).unwrap();
        });
    }
}

#[test]
fn shared_writes_and_special_mode_bits_stop_review() {
    for mode in [0o620, 0o602, 0o4600] {
        refuses(|dir| {
            fs::set_permissions(dir.join(".slingy"), fs::Permissions::from_mode(mode)).unwrap();
        });
    }
    for mode in [0o770, 0o1700] {
        refuses(|dir| {
            fs::set_permissions(dir.join("nested"), fs::Permissions::from_mode(mode)).unwrap();
        });
    }
}

//! Exercise ordinary file contents in a private, disposable directory.
//! These trials do not claim a coherent snapshot across files or writers.
use super::Fixture;
use rustix::io::Errno;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::Instant;

const LENGTH: usize = 1024 * 1024;
const DEST: &str = "child";

#[derive(Debug, PartialEq, Eq)]
enum Method {
    Clone,
    Copy,
}

fn fresh(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(target_os = "macos")]
fn try_clone(source: &File, directory: &Path) -> io::Result<()> {
    use rustix::fs::{CloneFlags, fclonefileat};
    let dir = File::open(directory)?;
    fclonefileat(
        source,
        &dir,
        DEST,
        CloneFlags::NOFOLLOW | CloneFlags::NOOWNERCOPY,
    )?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn try_clone(source: &File, directory: &Path) -> io::Result<()> {
    let path = directory.join(DEST);
    let dest = fresh(&path)?;
    if let Err(error) = rustix::fs::ioctl_ficlone(&dest, source) {
        // Only the new destination created in this private test directory.
        drop(dest);
        fs::remove_file(path)?;
        return Err(error.into());
    }
    Ok(())
}

fn unsupported(error: &io::Error) -> bool {
    let Some(number) = error.raw_os_error() else {
        return false;
    };
    let common = [Errno::XDEV, Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS];
    if common.iter().any(|e| e.raw_os_error() == number) {
        return true;
    }
    // This trial always uses two regular files and the whole-file ioctl.
    #[cfg(target_os = "linux")]
    if number == Errno::NOTTY.raw_os_error() || number == Errno::INVAL.raw_os_error() {
        return true;
    }
    false
}

fn duplicate(
    directory: &Path,
    attempt: impl FnOnce(&File, &Path) -> io::Result<()>,
) -> io::Result<Method> {
    let src = File::open(directory.join("original"))?;
    match attempt(&src, directory) {
        Ok(()) => Ok(Method::Clone),
        Err(error) if unsupported(&error) => {
            let mut dst = fresh(&directory.join(DEST))?;
            // Stream explicitly so a library copy optimisation cannot turn
            // this control case back into another filesystem clone.
            let mut bytes = [0; 8192];
            let mut input = src.take(LENGTH as u64 + 1);
            let mut total = 0;
            loop {
                let n = input.read(&mut bytes)?;
                if n == 0 {
                    break;
                }
                total += n;
                if total > LENGTH {
                    return Err(io::Error::other("source grew"));
                }
                dst.write_all(&bytes[..n])?;
            }
            if total != LENGTH {
                return Err(io::Error::other("source shortened"));
            }
            Ok(Method::Copy)
        }
        Err(error) => Err(error),
    }
}

fn exercise(label: &str, attempt: impl FnOnce(&File, &Path) -> io::Result<()>) -> Method {
    let root = Fixture::new();
    let original = root.0.join("original");
    let child = root.0.join(DEST);
    let mut expected = (0..LENGTH).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let mut copy = expected.clone();
    let parent = fresh(&original).unwrap();
    parent.write_all_at(&expected, 0).unwrap();
    parent.sync_all().unwrap();

    let started = Instant::now();
    let method = duplicate(&root.0, attempt).unwrap();
    let edit = OpenOptions::new().write(true).open(&child).unwrap();
    edit.sync_all().unwrap();
    let elapsed = started.elapsed();
    eprintln!("File preparation   {label}   {method:?}   {LENGTH} bytes   {elapsed:?}");
    let a = fs::metadata(&original).unwrap();
    let b = fs::metadata(&child).unwrap();
    assert_ne!((a.dev(), a.ino()), (b.dev(), b.ino()));
    assert_eq!((a.nlink(), b.nlink()), (1, 1));
    assert_eq!(fs::read(&child).unwrap(), copy);

    parent.write_all_at(b"main", 4094).unwrap();
    expected[4094..4098].copy_from_slice(b"main");
    assert_eq!(fs::read(&child).unwrap(), copy);
    edit.write_all_at(b"test", 4096).unwrap();
    copy[4096..4100].copy_from_slice(b"test");
    assert_eq!(fs::read(&original).unwrap(), expected);
    assert_eq!(fs::read(&child).unwrap(), copy);
    parent.set_len(7).unwrap();
    assert_eq!(fs::read(&child).unwrap(), copy);
    drop(parent);
    fs::remove_file(original).unwrap();
    assert_eq!(fs::read(&child).unwrap(), copy);
    method
}

#[test]
fn probe_independent_writes_on_the_current_filesystem() {
    exercise("current filesystem", try_clone);
}

#[test]
fn simulated_cross_device_copy_keeps_independent_bytes() {
    assert_eq!(
        exercise("simulated volume change", |_, _| Err(Errno::XDEV.into())),
        Method::Copy
    );
}

#[test]
fn existing_destination_and_permission_failures_never_trigger_fallback() {
    let root = Fixture::new();
    fs::write(root.0.join("original"), b"source").unwrap();
    let child = root.0.join(DEST);
    for code in [Errno::ACCESS, Errno::NOSPC, Errno::IO] {
        let err = duplicate(&root.0, |_, _| Err(code.into())).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(code.raw_os_error()));
        assert!(!child.try_exists().unwrap());
    }
    fs::write(&child, b"untouched").unwrap();
    assert_eq!(
        duplicate(&root.0, try_clone).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(child).unwrap(), b"untouched");
}

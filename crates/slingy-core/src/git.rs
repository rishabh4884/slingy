//! Passive decoding of a supplied `git ls-files --stage -z` stream for trials
//! with ordinary, resolved indexes. Nothing here invokes Git or opens a path.
//!
//! This listing omits index flags such as intent-to-add, skip-worktree and
//! assume-unchanged. It cannot prove object availability, a consistent snapshot
//! or safe materialisation on a destination filesystem. Do not use it alone to
//! copy, restore or update a live repository.
use std::fmt;

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
const MAX_PATH: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFormat {
    Sha1,
    Sha256,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Staged<'a> {
    /// Unquoted Unix filename bytes, without the record terminator.
    pub path: &'a [u8],
    pub oid: &'a str,
    pub executable: bool,
}

impl fmt::Debug for Staged<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Staged")
            .field("executable", &self.executable)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexError {
    TooLarge,
    TooManyEntries,
    PathTooLong,
    InvalidRecord,
    UnsupportedMode,
    InvalidObjectId,
    Unmerged,
    UnsafePath,
    DuplicatePath,
    PathConflict,
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "index listing exceeds 16 MiB",
            Self::TooManyEntries => "index listing exceeds 100,000 entries",
            Self::PathTooLong => "index path exceeds 4096 bytes",
            Self::InvalidRecord => "invalid or incomplete index record",
            Self::UnsupportedMode => "only ordinary and executable files are supported",
            Self::InvalidObjectId => "invalid object ID for the selected Git object format",
            Self::Unmerged => "index contains unresolved merge stages",
            Self::UnsafePath => "unsafe or ambiguous index path",
            Self::DuplicatePath => "duplicate index path",
            Self::PathConflict => "index uses the same path as a file and a directory",
        })
    }
}

impl std::error::Error for IndexError {}

/// Decode all records or reject the entire listing. Preserve the input order.
/// The caller must also bound the stream before buffering it in memory.
pub fn staged(input: &[u8], format: ObjectFormat) -> Result<Vec<Staged<'_>>, IndexError> {
    if input.len() > MAX_BYTES {
        return Err(IndexError::TooLarge);
    }
    let width = match format {
        ObjectFormat::Sha1 => 40,
        ObjectFormat::Sha256 => 64,
    };
    let mut entries = Vec::new();
    for record in input.split_inclusive(|&b| b == 0) {
        if entries.len() == MAX_ENTRIES {
            return Err(IndexError::TooManyEntries);
        }
        let record = record
            .strip_suffix(b"\0")
            .ok_or(IndexError::InvalidRecord)?;
        let tab = record
            .iter()
            .position(|&b| b == b'\t')
            .ok_or(IndexError::InvalidRecord)?;
        let path = &record[tab + 1..];
        let header = std::str::from_utf8(&record[..tab]).map_err(|_| IndexError::InvalidRecord)?;
        let (mode, rest) = header.split_once(' ').ok_or(IndexError::InvalidRecord)?;
        let (oid, stage) = rest.split_once(' ').ok_or(IndexError::InvalidRecord)?;
        let executable = match mode {
            "100644" => false,
            "100755" => true,
            _ => return Err(IndexError::UnsupportedMode),
        };
        if oid.len() != width
            || !oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            || oid.bytes().all(|b| b == b'0')
        {
            return Err(IndexError::InvalidObjectId);
        }
        match stage {
            "0" => {}
            "1" | "2" | "3" => return Err(IndexError::Unmerged),
            _ => return Err(IndexError::InvalidRecord),
        }
        validate(path)?;
        entries.push(Staged {
            path,
            oid,
            executable,
        });
    }

    // Compare components so a sibling like "a.txt" cannot separate "a" from
    // "a/file". A single scan after sorting catches collisions in either input
    // order, without allocating or hashing every directory prefix.
    let mut paths: Vec<_> = entries.iter().map(|entry| entry.path).collect();
    paths.sort_unstable_by(|a, b| components(a).cmp(components(b)));
    for pair in paths.windows(2) {
        if pair[0] == pair[1] {
            return Err(IndexError::DuplicatePath);
        }
        if pair[1]
            .strip_prefix(pair[0])
            .is_some_and(|tail| tail.starts_with(b"/"))
        {
            return Err(IndexError::PathConflict);
        }
    }
    Ok(entries)
}

fn components(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.split(|&b| b == b'/')
}

// Bytewise checks only. A destination still needs its own checks for case
// folding, Unicode normalisation, reserved names and filesystem aliases.
fn validate(path: &[u8]) -> Result<(), IndexError> {
    if path.len() > MAX_PATH {
        return Err(IndexError::PathTooLong);
    }
    if path.contains(&b'\\') || path.get(1) == Some(&b':') {
        return Err(IndexError::UnsafePath);
    }
    for part in components(path) {
        if matches!(part, b"" | b"." | b"..")
            || part.eq_ignore_ascii_case(b".git")
            || part.eq_ignore_ascii_case(b"git~1")
        {
            return Err(IndexError::UnsafePath);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ObjectFormat::*;

    const OID: &str = "0123456789abcdef0123456789abcdef01234567";

    fn listing(paths: &[&[u8]]) -> Vec<u8> {
        let header = format!("100644 {OID} 0\t");
        let mut bytes = Vec::new();
        for path in paths {
            bytes.extend_from_slice(header.as_bytes());
            bytes.extend_from_slice(path);
            bytes.push(0);
        }
        bytes
    }

    #[test]
    fn preserves_modes_order_and_unquoted_path_bytes() {
        assert!(staged(b"", Sha1).unwrap().is_empty());
        let mut bytes = listing(&[b"z/\xff\tname\n", b"a  b", b"a", b".gitignore"]);
        bytes.extend_from_slice(format!("100755 {OID} 0\t\tbin/tool\0").as_bytes());
        let files = staged(&bytes, Sha1).unwrap();
        assert_eq!(files.len(), 5);
        assert_eq!(files[0].path, b"z/\xff\tname\n");
        assert_eq!(files[1].path, b"a  b");
        assert_eq!(files[2].path, b"a");
        assert_eq!(files[3].path, b".gitignore");
        assert!(!files[0].executable);
        assert_eq!(files[4].path, b"\tbin/tool");
        assert!(files[4].executable);
        assert!(files.iter().all(|entry| entry.oid == OID));
    }

    #[test]
    fn enforces_the_explicit_object_format_and_full_lowercase_ids() {
        for (format, other, width) in [(Sha1, Sha256, 40), (Sha256, Sha1, 64)] {
            let record = |id: &str| format!("100644 {id} 0\tfile\0");
            let good = record(&"a".repeat(width));
            assert_eq!(staged(good.as_bytes(), format).unwrap()[0].oid.len(), width);
            assert_eq!(
                staged(good.as_bytes(), other),
                Err(IndexError::InvalidObjectId)
            );
            for id in [
                "0".repeat(width),
                "A".repeat(width),
                "g".repeat(width),
                "é".repeat(width / 2),
                "a".repeat(width - 1),
                "a".repeat(width + 1),
            ] {
                assert_eq!(
                    staged(record(&id).as_bytes(), format),
                    Err(IndexError::InvalidObjectId)
                );
            }
        }
    }

    #[test]
    fn rejects_partial_streams_unsupported_modes_and_unmerged_entries() {
        for mode in ["120000", "160000", "040000", "100664"] {
            let record = format!("{mode} {OID} 0\titem\0");
            assert_eq!(
                staged(record.as_bytes(), Sha1),
                Err(IndexError::UnsupportedMode)
            );
        }
        for stage in 1..=3 {
            let record = format!("100644 {OID} {stage}\titem\0");
            assert_eq!(staged(record.as_bytes(), Sha1), Err(IndexError::Unmerged));
        }
        for suffix in [
            "\0".to_owned(),
            format!("100644 {OID} 0\titem"),
            format!("100644 {OID} 0 item\0"),
            format!("100644 {OID}  0\titem\0"),
            format!("100644 {OID} 4\titem\0"),
            format!("100644 {OID} 00\titem\0"),
            format!("100644 {OID} 0 extra\titem\0"),
        ] {
            let mut input = listing(&[b"valid"]);
            input.extend_from_slice(suffix.as_bytes());
            assert!(staged(&input, Sha1).is_err());
        }
    }

    #[test]
    fn rejects_unsafe_names_and_file_directory_collisions_in_any_order() {
        for path in [
            "",
            "/absolute",
            "../up",
            "./file",
            "a/.",
            "a/..",
            "dir/",
            "dir//name",
            "C:/dir",
            "dir\\name",
            ".Git",
            "dir/.GIT/refs",
            "git~1/config",
        ] {
            assert_eq!(
                staged(&listing(&[path.as_bytes()]), Sha1),
                Err(IndexError::UnsafePath)
            );
        }
        assert_eq!(
            staged(&listing(&[b"file", b"other", b"file"]), Sha1),
            Err(IndexError::DuplicatePath)
        );
        for paths in [
            [b"a".as_slice(), b"a.txt", b"a/file"],
            [b"b/a/file", b"b/a-", b"b/a"],
        ] {
            assert_eq!(
                staged(&listing(&paths), Sha1),
                Err(IndexError::PathConflict)
            );
        }
    }

    #[test]
    fn enforces_limits_before_returning_any_records() {
        assert_eq!(
            staged(&vec![0; MAX_BYTES + 1], Sha1),
            Err(IndexError::TooLarge)
        );
        assert!(staged(&listing(&[&[b'a'; MAX_PATH]]), Sha1).is_ok());
        assert_eq!(
            staged(&listing(&[&[b'a'; MAX_PATH + 1]]), Sha1),
            Err(IndexError::PathTooLong)
        );
        let line = listing(&[b"a"]);
        let input = line.repeat(MAX_ENTRIES + 1);
        assert_eq!(staged(&input, Sha1), Err(IndexError::TooManyEntries));
    }

    #[test]
    fn diagnostics_and_debug_output_withhold_paths_and_object_ids() {
        let bytes = listing(&[b"private\tfilename"]);
        let files = staged(&bytes, Sha1).unwrap();
        let error = staged(&listing(&[b"private/../filename"]), Sha1).unwrap_err();
        for text in [
            format!("{files:?}"),
            format!("{error:?}"),
            error.to_string(),
        ] {
            assert!(!text.contains("private") && !text.contains("filename") && !text.contains(OID));
        }
    }
}

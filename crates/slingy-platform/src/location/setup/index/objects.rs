//! Check just the current commit and its root tree. A missing loose
//! object can be in a pack. A damaged or unsafe loose object stops setup.
use super::{MAX_ENTRIES, Project, ReadError, matches_digest};
use flate2::{Decompress, FlushDecompress, Status};

mod pack;

const BLOCKED: ReadError = ReadError::Blocked;

#[derive(Clone, Copy)]
enum Kind {
    Commit = 1,
    Tree = 2,
}

impl Kind {
    fn limit(self) -> usize {
        match self {
            Self::Commit => 1024 * 1024,
            Self::Tree => 16 * 1024 * 1024,
        }
    }
}

pub(super) fn check(git: &Project, commit: &str) -> Result<(), ReadError> {
    let mut packs = None;
    let encoded = object(git, &mut packs, commit, Kind::Commit)?;
    let body = payload(&encoded, "commit")?;
    let first = body.strip_prefix(b"tree ").ok_or(BLOCKED)?;
    let (id, rest) = first.split_at_checked(commit.len()).ok_or(BLOCKED)?;
    if !rest.starts_with(b"\n") {
        return Err(BLOCKED);
    }
    let tree = std::str::from_utf8(id).map_err(|_| BLOCKED)?;
    let encoded = object(git, &mut packs, tree, Kind::Tree)?;
    check_tree(payload(&encoded, "tree")?, commit.len() / 2)?;
    if let Some(catalog) = packs {
        catalog.recheck(git)?;
    }
    Ok(())
}

fn decode_id(oid: &str) -> Result<Vec<u8>, ReadError> {
    // Reject any noncanonical name before constructing an object path.
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(BLOCKED);
    }
    let mut expected = vec![0u8; oid.len() / 2];
    for (i, byte) in expected.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&oid[2 * i..2 * i + 2], 16).map_err(|_| BLOCKED)?;
    }
    Ok(expected)
}

fn object(
    git: &Project,
    packs: &mut Option<pack::Catalog>,
    oid: &str,
    kind: Kind,
) -> Result<Vec<u8>, ReadError> {
    let limit = kind.limit();
    let expected = decode_id(oid)?;
    let path = format!("objects/{}/{}", &oid[..2], &oid[2..]);
    let mut compressed = Vec::new();
    let loose = git.read_checked(&path, limit as u64, |part| {
        compressed.extend_from_slice(part)
    })?;
    let bytes = if loose.is_some() {
        inflate(&compressed, limit)?
    } else {
        if packs.is_none() {
            *packs = Some(pack::Catalog::open(git, expected.len())?);
        }
        packs.as_ref().ok_or(BLOCKED)?.read(git, &expected, kind)?
    };
    if !matches_digest(&bytes, &expected) {
        return Err(BLOCKED);
    }
    Ok(bytes)
}

fn inflate(input: &[u8], limit: usize) -> Result<Vec<u8>, ReadError> {
    // Grow only with actual output. Require the end of one complete zlib
    // stream, including its checksum, with no unaccounted trailing bytes.
    let mut reader = Decompress::new(true);
    let mut output = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let before = reader.total_in() as usize;
        let status = reader
            .decompress(&input[before..], &mut chunk, FlushDecompress::None)
            .map_err(|_| BLOCKED)?;
        let end = reader.total_out() as usize;
        if end > limit {
            return Err(ReadError::TooLarge);
        }
        let produced = end - output.len();
        output.extend_from_slice(&chunk[..produced]);
        if status == Status::StreamEnd {
            return (reader.total_in() as usize == input.len())
                .then_some(output)
                .ok_or(BLOCKED);
        }
        if produced == 0 && reader.total_in() as usize == before {
            return Err(BLOCKED);
        }
    }
}

fn payload<'a>(bytes: &'a [u8], kind: &str) -> Result<&'a [u8], ReadError> {
    let end = bytes.iter().position(|&b| b == 0).ok_or(BLOCKED)?;
    let body = &bytes[end + 1..];
    if &bytes[..end] != format!("{kind} {}", body.len()).as_bytes() {
        return Err(BLOCKED);
    }
    Ok(body)
}

fn check_tree(mut bytes: &[u8], width: usize) -> Result<(), ReadError> {
    for _ in 0..MAX_ENTRIES {
        if bytes.is_empty() {
            return Ok(());
        }
        let space = bytes.iter().position(|&b| b == b' ').ok_or(BLOCKED)?;
        if !matches!(
            &bytes[..space],
            b"40000" | b"100644" | b"100755" | b"120000" | b"160000"
        ) {
            return Err(BLOCKED);
        }
        let rest = &bytes[space + 1..];
        let nul = rest.iter().position(|&b| b == 0).ok_or(BLOCKED)?;
        let name = &rest[..nul];
        if matches!(name, b"" | b"." | b"..")
            || name.contains(&b'/')
            || name.eq_ignore_ascii_case(b".git")
            || super::definition_name(name)
        {
            return Err(BLOCKED);
        }
        let (oid, next) = rest[nul + 1..].split_at_checked(width).ok_or(BLOCKED)?;
        if oid.iter().all(|&b| b == 0) {
            return Err(BLOCKED);
        }
        bytes = next;
    }
    bytes.is_empty().then_some(()).ok_or(ReadError::TooLarge)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_git::{git, init};
    use crate::tests::Fixture;
    use flate2::{Compression, write::ZlibEncoder};
    use slingy_core::git::ObjectFormat;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::symlink;

    fn compressed(bytes: &[u8]) -> Vec<u8> {
        let mut stream = ZlibEncoder::new(Vec::new(), Compression::fast());
        stream.write_all(bytes).unwrap();
        stream.finish().unwrap()
    }

    #[test]
    fn bounded_output_needs_one_complete_stream() {
        let original = vec![b'x'; 384 * 1024];
        let mut encoded = compressed(&original);
        assert_eq!(inflate(&encoded, original.len()).unwrap(), original);
        assert_eq!(
            inflate(&encoded, original.len() - 1),
            Err(ReadError::TooLarge)
        );
        for end in [0, 1, encoded.len() / 2, encoded.len() - 1] {
            assert!(inflate(&encoded[..end], original.len()).is_err());
        }
        encoded.push(0);
        assert!(inflate(&encoded, original.len()).is_err());
    }

    #[test]
    fn malformed_objects_cannot_establish_absence() {
        assert_eq!(payload(b"tree 0\0", "tree"), Ok(&b""[..]));
        for value in [
            b"tree 00\0".as_slice(),
            b"commit 0\0",
            b"tree 1\0",
            b"tree 0",
        ] {
            assert!(payload(value, "tree").is_err());
        }
        for width in [20, 32] {
            for name in ["", ".", "..", ".GIT", "a/b", ".SLINGY", ".slingy"] {
                let mut raw = format!("100644 {name}\0").into_bytes();
                raw.extend(vec![1; width]);
                assert!(check_tree(&raw, width).is_err());
            }
            let mut entry = b"100644 root\0".to_vec();
            entry.extend(vec![1; width]);
            assert!(check_tree(&entry, width).is_ok());
            for i in 1..entry.len() {
                assert!(check_tree(&entry[..i], width).is_err());
            }
            entry.push(1);
            assert!(check_tree(&entry, width).is_err());
        }
    }

    #[test]
    fn a_replaced_commit_or_tree_cannot_silently_change_the_result() {
        let root = Fixture::new();
        init(&root.0, ObjectFormat::Sha256);
        fs::write(root.0.join("a"), "contents").unwrap();
        git(&root.0, &["add", "--", "a"]);
        git(&root.0, &["commit", "-qm", "Record the file"]);
        let dir = root.0.join(".git");
        let metadata = Project::open(&dir).unwrap();
        let oid = |name| {
            String::from_utf8(git(&root.0, &["rev-parse", name]))
                .unwrap()
                .trim()
                .to_owned()
        };
        let commit = oid("HEAD");
        let tree = oid("HEAD^{tree}");
        for id in [&commit, &tree] {
            let path = dir.join("objects").join(&id[..2]).join(&id[2..]);
            let saved = root.0.join("saved");
            fs::rename(&path, &saved).unwrap();
            assert!(check(&metadata, &commit).is_err());
            symlink(&saved, &path).unwrap();
            assert!(check(&metadata, &commit).is_err());
            fs::remove_file(&path).unwrap();
            fs::write(&path, compressed(b"tree 0\0")).unwrap();
            assert!(check(&metadata, &commit).is_err());
            fs::rename(&saved, path).unwrap();
            check(&metadata, &commit).unwrap();
        }
    }
}

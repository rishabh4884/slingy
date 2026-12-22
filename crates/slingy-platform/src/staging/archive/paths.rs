//! Check stored and proposed names without resolving paths on the host.
use super::ArchiveError;
use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Included, Unbounded};
use std::rc::Rc;

#[derive(Default)]
pub(super) struct Paths(BTreeMap<Vec<u8>, Entry>);

struct Entry {
    name: Rc<str>,
    directory: bool,
}

impl Paths {
    pub(super) fn add(&mut self, name: &[u8], directory: bool) -> Result<Rc<str>, ArchiveError> {
        let path = str::from_utf8(name).map_err(|_| ArchiveError::Unsupported)?;
        let path = if directory {
            path.strip_suffix('/').ok_or(ArchiveError::UnsafePath)?
        } else {
            path
        };
        self.insert(path, directory, false)
    }

    // A ZIP cannot repeat an entry. After relocation two subtrees can
    // legitimately share a directory, but never a file or a case alias.
    pub(super) fn place(&mut self, path: &str, directory: bool) -> Result<(), ArchiveError> {
        self.insert(path, directory, true).map(|_| ())
    }

    // Parents are contiguous in component order. Only directories past
    // the previous common prefix are new, including implicit parents.
    pub(super) fn directories(&self) -> usize {
        let mut previous = "";
        let mut count = 0;
        for entry in self.0.values() {
            let parent = if entry.directory {
                entry.name.as_ref()
            } else {
                entry.name.rsplit_once('/').map_or("", |(parent, _)| parent)
            };
            let parts = parent.split_terminator('/');
            let common = parts
                .clone()
                .zip(previous.split_terminator('/'))
                .take_while(|(a, b)| a == b)
                .count();
            count += parts.count() - common;
            previous = parent;
        }
        count
    }

    fn insert(
        &mut self,
        path: &str,
        directory: bool,
        share: bool,
    ) -> Result<Rc<str>, ArchiveError> {
        use ArchiveError::{Conflict, UnsafePath, Unsupported};
        if path.len() > super::MAX_NAME - usize::from(directory) {
            return Err(UnsafePath);
        }
        if !path.is_ascii() {
            return Err(Unsupported);
        }
        crate::validate_relative(path).map_err(|_| UnsafePath)?;
        if path.split('/').any(|part| {
            part.len() > 255
                || part.contains(':')
                || part.ends_with(['.', ' '])
                || part.eq_ignore_ascii_case(".git")
                || part.eq_ignore_ascii_case("git~1")
        }) {
            return Err(UnsafePath);
        }

        // Sort by folded components. NUL is excluded above and sorts before
        // every allowed byte, so "a.b" cannot separate "a" from "a/b".
        // Paths sharing a folded prefix are contiguous. Only the immediate
        // neighbours can introduce a new conflict, and no implicit parent
        // names need to be allocated for deep trees.
        let key: Vec<_> = path
            .bytes()
            .map(|b| if b == b'/' { 0 } else { b.to_ascii_lowercase() })
            .collect();
        let left = self
            .0
            .range::<[u8], _>((Unbounded, Excluded(key.as_slice())))
            .next_back();
        let right = self
            .0
            .range::<[u8], _>((Included(key.as_slice()), Unbounded))
            .next();
        if share
            && directory
            && let Some((_, existing)) = right
            && existing.directory
            && existing.name.as_ref() == path
        {
            return Ok(Rc::clone(&existing.name));
        }
        let entry = Entry {
            name: path.into(),
            directory,
        };
        if [left, right]
            .into_iter()
            .flatten()
            .any(|(_, other)| entry.conflicts(other))
        {
            return Err(Conflict);
        }
        let name = Rc::clone(&entry.name);
        self.0.insert(key, entry);
        Ok(name)
    }
}

impl Entry {
    fn conflicts(&self, other: &Self) -> bool {
        let mut a = self.name.split('/');
        let mut b = other.name.split('/');
        loop {
            match (a.next(), b.next()) {
                (Some(x), Some(y)) if x == y => continue,
                (Some(x), Some(y)) => return x.eq_ignore_ascii_case(y),
                (None, None) => return true,
                (None, _) => return !self.directory,
                (_, None) => return !other.directory,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ArchiveError::{Conflict, UnsafePath, Unsupported};

    #[test]
    fn reject_ambiguous_names_before_normalisation() {
        for path in [
            "",
            "/",
            "/absolute",
            "a//b",
            "a/./b",
            "../b",
            "a/..",
            "a/./",
            "a//",
            "a\\b",
            "C:/path",
            "a/name:stream",
            "a\0b",
            "a/\u{7f}",
            "a\nb",
            "name. ",
            "a./b",
            ".git",
            "pkg/.GiT/config",
            "GIT~1/x",
        ] {
            assert_eq!(
                Paths::default().add(path.as_bytes(), path.ends_with('/')),
                Err(UnsafePath),
                "{path:?}"
            );
        }
        for name in ["é.py".as_bytes(), b"\xff"] {
            assert_eq!(Paths::default().add(name, false), Err(Unsupported));
        }
        assert_eq!(Paths::default().add(b"name/", false), Err(UnsafePath));
        assert_eq!(Paths::default().add(b"name", true), Err(UnsafePath));
    }

    #[test]
    fn name_limit_includes_a_directory_slash() {
        let part = "a".repeat(255);
        let long = format!("{part}/").repeat(4);
        let mut paths = Paths::default();
        paths.add(long.as_bytes(), true).unwrap();
        assert_eq!(
            paths.add(format!("{long}b").as_bytes(), false),
            Err(UnsafePath)
        );
        assert_eq!(
            paths.add(format!("{part}b").as_bytes(), false),
            Err(UnsafePath)
        );
        assert_eq!(
            paths.add("p/".repeat(129).as_bytes(), true),
            Err(UnsafePath)
        );
    }

    fn add(paths: &mut Paths, path: &str) -> Result<(), ArchiveError> {
        paths.add(path.as_bytes(), path.ends_with('/')).map(|_| ())
    }

    #[test]
    fn duplicates_aliases_and_file_ancestors_conflict_in_either_order() {
        for (a, b) in [
            ("a", "a"),
            ("a/", "a/"),
            ("a/", "a"),
            ("a", "a/b/c"),
            ("a/b", "a/b/c"),
            ("a/X", "a/x"),
            ("a/x", "A/y"),
            ("a/b/", "a/B/c"),
            ("a/B/x", "a/b/z"),
        ] {
            for (first, second) in [(a, b), (b, a)] {
                let mut paths = Paths::default();
                for name in ["a.b", "a-b", "a0", first] {
                    add(&mut paths, name).unwrap();
                }
                assert_eq!(
                    add(&mut paths, second),
                    Err(Conflict),
                    "{first} then {second}"
                );
            }
        }
    }

    #[test]
    fn an_explicit_directory_can_precede_or_follow_its_children() {
        let mut paths = Paths::default();
        for name in [
            "pkg/lib/",
            "pkg/lib/test.py",
            "pkg/__init__.py",
            "pkg/",
            "pkg-1.dist-info/RECORD",
        ] {
            add(&mut paths, name).unwrap();
        }
        assert_eq!(add(&mut paths, "pkg/"), Err(Conflict));
    }

    #[test]
    fn count_shared_and_implicit_destinations_once_in_component_order() {
        let mut paths = Paths::default();
        for (name, dir) in [
            ("a.b", false),
            ("a/b/c/x", false),
            ("a/b/c/y", false),
            ("a/b/d/x", false),
            ("a/b", true),
            ("a/b", true),
            ("a/z", true),
            ("other/sub", false),
            ("empty", true),
        ] {
            paths.place(name, dir).unwrap();
        }
        // a, a/b, a/b/c, a/b/d, a/z, other, empty.
        assert_eq!(paths.directories(), 7);
        assert_eq!(paths.place("a/B", true), Err(Conflict));
        assert_eq!(paths.place("a/b", false), Err(Conflict));
    }
}

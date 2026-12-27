//! Model wheel relocation under one empty prefix. Reviews do not write it.
//! Different archive names can designate the same file after relocation.
use super::{
    ArchiveError, ArchiveLimits, IdentityReport, MAX_NAME, NamedMember, StagedWheel, paths::Paths,
};
use ArchiveError::{InvalidDestination, InvalidScheme, MetadataLimit, UnsafePath};

// A long scheme root repeated for thousands of tiny entries can dwarf
// the ZIP directory. Bound retained names independently of payload bytes.
const MAX_MAPPED_BYTES: usize = 8 * 1024 * 1024;

pub(in crate::staging) mod extraction;
mod set;
pub use set::{WheelSetReport, WheelSpace, review_wheel_set};

/// A trusted provider supplies all five paths relative to a hypothetical
/// private prefix. No leading or trailing slashes. Only `data` may be empty
/// (the prefix itself). The library roots can coincide.
#[derive(Clone, Copy)]
pub struct WheelScheme<'a> {
    pub purelib: &'a str,
    pub platlib: &'a str,
    pub scripts: &'a str,
    pub headers: &'a str,
    pub data: &'a str,
}

/// Regular file counts by declared area, even when library roots coincide.
/// Relocated files are a subset of these totals. The report includes RECORD
/// as stored and excludes any generated files and interpreter modifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DestinationReport {
    pub identity: IdentityReport,
    pub purelib_files: usize,
    pub platlib_files: usize,
    pub script_files: usize,
    pub header_files: usize,
    pub data_files: usize,
    pub relocated_files: usize,
}

impl StagedWheel {
    /// After approval, verify the staged wheel and check the proposed
    /// destinations in an empty prefix. This reads no target files and
    /// neither extracts the archive nor authorizes installation or imports.
    pub fn review_destinations(
        &self,
        limits: ArchiveLimits,
        scheme: WheelScheme<'_>,
    ) -> Result<DestinationReport, ArchiveError> {
        let mut index = Index::new(scheme)?;
        self.with_identity(limits, |identity, checked, entries| {
            index.review(identity, checked.release, entries, |_, _| Ok(()))
        })
    }
}

struct Index<'a> {
    scheme: WheelScheme<'a>,
    paths: Paths,
    remaining: usize,
}

fn at_or_below(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

impl<'a> WheelScheme<'a> {
    fn reserved(self) -> [&'a str; 4] {
        [self.purelib, self.platlib, self.scripts, self.headers]
    }
}

impl<'a> Index<'a> {
    fn new(scheme: WheelScheme<'a>) -> Result<Self, ArchiveError> {
        let mut paths = Paths::default();
        let roots = scheme.reserved();
        // Seed even unused roots. A data file cannot claim the name of an
        // empty scripts directory, or change the spelling of its parents.
        if !scheme.data.is_empty() {
            paths.place(scheme.data, true).map_err(|_| InvalidScheme)?;
        }
        for (i, root) in roots.into_iter().enumerate() {
            paths.place(root, true).map_err(|_| InvalidScheme)?;
            if at_or_below(scheme.data, root) {
                return Err(InvalidScheme);
            }
            for &other in &roots[..i] {
                if i == 1 && other == root {
                    continue;
                }
                if at_or_below(root, other) || at_or_below(other, root) {
                    return Err(InvalidScheme);
                }
            }
        }
        Ok(Self {
            scheme,
            paths,
            remaining: MAX_MAPPED_BYTES,
        })
    }

    fn review(
        &mut self,
        identity: IdentityReport,
        release: &str,
        entries: &[NamedMember],
        mut placed: impl FnMut(&str, &NamedMember) -> Result<(), ArchiveError>,
    ) -> Result<DestinationReport, ArchiveError> {
        let mut report = DestinationReport {
            identity,
            purelib_files: 0,
            platlib_files: 0,
            script_files: 0,
            header_files: 0,
            data_files: 0,
            relocated_files: 0,
        };
        let root = if identity.root_is_purelib {
            "purelib"
        } else {
            "platlib"
        };
        let data = format!("{release}.data");
        for entry in entries {
            let path = entry.path.as_ref();
            let directory = entry.directory;
            let (top, tail) = split(path);
            let (key, relative) = if top.to_ascii_lowercase().ends_with(".data") {
                if top != data {
                    return Err(InvalidDestination);
                }
                if tail.is_empty() && directory {
                    continue;
                }
                let (key, relative) = split(tail);
                if !directory {
                    report.relocated_files += 1;
                }
                // Never merge a relocated tree into package metadata.
                if matches!(key, "purelib" | "platlib") {
                    let first = split(relative).0.to_ascii_lowercase();
                    if first.ends_with(".dist-info") || first.ends_with(".data") {
                        return Err(InvalidDestination);
                    }
                }
                (key, relative)
            } else {
                (root, path)
            };
            let (base, count) = match key {
                "purelib" => (self.scheme.purelib, &mut report.purelib_files),
                "platlib" => (self.scheme.platlib, &mut report.platlib_files),
                "scripts" => (self.scheme.scripts, &mut report.script_files),
                "headers" => (self.scheme.headers, &mut report.header_files),
                "data" => (self.scheme.data, &mut report.data_files),
                _ => return Err(InvalidDestination),
            };
            if relative.is_empty() {
                if directory {
                    continue; // Explicit .data/<key>/ marker only.
                }
                return Err(InvalidDestination);
            }
            if key == "scripts" && (directory || relative.contains('/')) {
                return Err(InvalidDestination);
            }
            let path = self.place(base, relative, directory, key == "data")?;
            placed(&path, entry)?;
            *count += usize::from(!directory);
        }
        Ok(report)
    }

    fn place(
        &mut self,
        base: &str,
        relative: &str,
        directory: bool,
        data: bool,
    ) -> Result<String, ArchiveError> {
        let len = base.len() + usize::from(!base.is_empty()) + relative.len();
        if len > MAX_NAME {
            return Err(UnsafePath);
        }
        self.remaining = self.remaining.checked_sub(len).ok_or(MetadataLimit)?;
        let path = if base.is_empty() {
            relative.to_owned()
        } else {
            format!("{base}/{relative}")
        };
        self.paths.place(&path, directory)?;
        // The index has already rejected case aliases, so a component-wise
        // exact check also covers differently cased attempts to cross roots.
        if data
            && self
                .scheme
                .reserved()
                .iter()
                .any(|root| at_or_below(&path, root))
        {
            return Err(InvalidDestination);
        }
        Ok(path)
    }
}

fn split(path: &str) -> (&str, &str) {
    path.split_once('/').unwrap_or((path, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEME: WheelScheme<'static> = WheelScheme {
        purelib: "lib/site",
        platlib: "lib/site",
        scripts: "bin",
        headers: "include",
        data: "",
    };

    #[test]
    fn charge_the_full_prefix_each_time_and_reject_crossing_a_reserved_root() {
        let mut index = Index::new(SCHEME).unwrap();
        index.remaining = "lib/site/a".len() * 2 - 1;
        index.place("lib/site", "a", false, false).unwrap();
        assert_eq!(
            index.place("lib/site", "b", false, false),
            Err(MetadataLimit)
        );
        index.remaining += 1;
        index.place("lib/site", "b", false, false).unwrap();
        assert_eq!(index.remaining, 0);

        let mut index = Index::new(SCHEME).unwrap();
        index.place("", "binary/helper", false, true).unwrap();
        assert_eq!(
            index.place("", "bin/helper", false, true),
            Err(InvalidDestination)
        );
        assert_eq!(
            index.place("", "BIN/other", false, true),
            Err(ArchiveError::Conflict)
        );
    }

    #[test]
    fn a_data_root_can_contain_reserved_roots_but_cannot_sit_inside_one() {
        let with_data = |data| Index::new(WheelScheme { data, ..SCHEME });
        assert!(with_data("lib").is_ok());
        for root in ["bin", "bin/data", "LIB", "lib/site/sub"] {
            assert!(matches!(with_data(root), Err(InvalidScheme)));
        }
        for scripts in ["lib", "lib/site", "lib/site/bin", "include"] {
            assert!(matches!(
                Index::new(WheelScheme { scripts, ..SCHEME }),
                Err(InvalidScheme)
            ));
        }
    }
}

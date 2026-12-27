//! Relate source imports to files supplied by this exact set of wheels.
//! The interpreter can still prefer a built-in, skip a conditional import
//! or find a different module. These matches have no role in readiness.
mod failure;
use super::trial::LIBRARY;
pub(super) use failure::{Diagnostic, explain};
use slingy_platform::observation::{MAX_MODULES, Observation, Origin};
use slingy_platform::setup::StagedBuilds;
use slingy_platform::setup::generation::{GenerationError, GenerationProposal};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

pub(super) struct Match {
    path: String,
    name: String,
    version: String,
}

pub(super) fn match_files(
    modules: &[String],
    staged: &StagedBuilds<'_>,
    proposal: &GenerationProposal<'_>,
) -> Result<Vec<Match>, GenerationError> {
    let builds = staged.selection().selected();
    if builds.is_empty() {
        return Ok(Vec::new());
    }
    paths(modules, |path| proposal.file_owner(path))
        .into_iter()
        .map(|(path, position)| {
            let (package, _) = builds.get(position).ok_or(GenerationError::Changed)?;
            Ok(Match {
                path,
                name: package.name.clone(),
                version: package.version.clone(),
            })
        })
        .collect()
}

// For "import a.b" the wheel supplying a/__init__.py may differ from
// the one providing a/b.py. Do not assume a directory has a single owner.
// For "from a import b", b may just be an attribute, so check only a.
fn paths(modules: &[String], owner: impl Fn(&str) -> Option<usize>) -> BTreeMap<String, usize> {
    let mut files = BTreeMap::new();
    let mut check = |path: String| {
        if let Some(slot) = owner(&format!("{LIBRARY}/{path}")) {
            files.insert(path, slot);
        }
    };
    for module in modules {
        let stem = module.replace('.', "/");
        for (end, _) in stem.match_indices('/') {
            check(format!("{}/__init__.py", &stem[..end]));
        }
        check(format!("{stem}/__init__.py"));
        check(format!("{stem}.py"));
    }
    files
}

const MAX_ROWS: usize = 16;

pub(super) enum Runtime {
    Legacy,
    Unavailable,
    Snapshot {
        rows: Vec<Observation>,
        limited: bool,
    },
}

// Passive discovery already sorts and deduplicates these names. Prefer
// explicit imports, then package initialisers, without expanding thousands
// of deep paths into an unbounded set.
pub(super) fn sample(modules: &[String]) -> (Vec<String>, bool) {
    let mut names: Vec<_> = modules.iter().take(MAX_MODULES).cloned().collect();
    if modules.len() > MAX_MODULES {
        return (names, true);
    }
    let mut seen: BTreeSet<_> = modules.iter().map(String::as_str).collect();
    for module in modules {
        for (end, _) in module.match_indices('.') {
            let parent = &module[..end];
            if seen.insert(parent) {
                if names.len() == MAX_MODULES {
                    return (names, true);
                }
                names.push(parent.to_owned());
            }
        }
    }
    (names, false)
}

fn change(row: &Observation) -> &'static str {
    use Origin::{Absent, Unknown};
    match (row.before, row.after) {
        (Absent, Absent) => "absent both times",
        (Unknown, _) | (_, Unknown) => "uncertain",
        (Absent, _) => "appeared during run",
        (_, Absent) => "absent after run",
        (a, b) if a != b => "origin changed",
        _ => "already present",
    }
}

fn wheel_path(row: &Observation) -> Option<String> {
    let suffix = match row.after {
        Origin::WheelModule => ".py",
        Origin::WheelPackage => "/__init__.py",
        _ => return None,
    };
    Some(format!("{}{suffix}", row.module.replace('.', "/")))
}

pub(super) fn display(out: &mut dyn Write, matches: &[Match], runtime: &Runtime) -> io::Result<()> {
    let mut observed = BTreeSet::new();
    match runtime {
        Runtime::Legacy => {
            writeln!(
                out,
                "\n  This environment uses the original worker. Use slingy run --fresh for module observations."
            )?;
        }
        Runtime::Unavailable => {
            writeln!(out, "\n  Runtime modules   ·   observations unavailable")?;
        }
        Runtime::Snapshot { rows, limited } => {
            if rows.is_empty() {
                return Ok(());
            }
            writeln!(out, "\n  Runtime modules   ·   before and after the script")?;
            for row in rows.iter().take(MAX_ROWS) {
                let origin = match row.after {
                    Origin::Builtin => "   ·   built-in",
                    Origin::Frozen => "   ·   frozen",
                    Origin::Unknown => "   ·   unverified entry",
                    _ => "",
                };
                writeln!(
                    out,
                    "  {}   ·   {}{origin}",
                    row.module.as_bytes().escape_ascii(),
                    change(row)
                )?;
            }
            if rows.len() > MAX_ROWS {
                writeln!(out, "  {} more sampled names", rows.len() - MAX_ROWS)?;
            }
            if *limited {
                writeln!(
                    out,
                    "  Sampling stopped at {MAX_MODULES} names. Other names were not checked."
                )?;
            }
            observed.extend(rows.iter().filter_map(wheel_path));
        }
    }
    if matches.is_empty() {
        return Ok(());
    }
    writeln!(out, "\n  Wheel files matching imports")?;
    for file in matches.iter().take(MAX_ROWS) {
        let status = if observed.contains(&file.path) {
            "reported after run"
        } else {
            "loading unconfirmed"
        };
        writeln!(
            out,
            "  {}   ←   {} {}   ·   {status}",
            file.path.as_bytes().escape_ascii(),
            file.name.as_bytes().escape_ascii(),
            file.version.as_bytes().escape_ascii()
        )?;
    }
    if matches.len() > MAX_ROWS {
        writeln!(out, "  {} more matching files", matches.len() - MAX_ROWS)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;

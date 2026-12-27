//! Relate source imports to files supplied by this exact set of wheels.
//! The interpreter can still prefer a built-in, skip a conditional import
//! or find a different module. These matches have no role in readiness.
use super::trial::LIBRARY;
use slingy_platform::setup::StagedBuilds;
use slingy_platform::setup::generation::{GenerationError, GenerationProposal};
use std::collections::BTreeMap;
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

pub(super) fn display(out: &mut dyn Write, matches: &[Match]) -> io::Result<()> {
    const MAX_ROWS: usize = 16;
    if matches.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "\n  Wheel files matching imports   ·   runtime loading unconfirmed"
    )?;
    for file in matches.iter().take(MAX_ROWS) {
        writeln!(
            out,
            "  {}   ←   {} {}",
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
mod tests {
    use super::*;

    #[test]
    fn namespace_directories_never_identify_a_wheel_and_shared_files_appear_once() {
        let modules =
            ["ns.api", "ns.tools", "ns.Tools", "base.child", "base", "os"].map(String::from);
        let files = paths(&modules, |path| match path {
            "lib/site-packages/ns/api.py" => Some(0),
            "lib/site-packages/ns/tools/__init__.py" => Some(1),
            "lib/site-packages/base/__init__.py" => Some(2),
            "lib/site-packages/base/child.py" => Some(3),
            "lib/site-packages/ns.py" => panic!("parent module is not a package"),
            _ => None,
        });
        assert_eq!(
            files,
            BTreeMap::from([
                ("ns/api.py".into(), 0),
                ("ns/tools/__init__.py".into(), 1),
                ("base/__init__.py".into(), 2),
                ("base/child.py".into(), 3),
            ])
        );
    }

    #[test]
    fn absent_matches_are_silent_and_large_results_have_a_visible_limit() {
        let mut out = Vec::new();
        display(&mut out, &[]).unwrap();
        assert!(out.is_empty());
        let rows: Vec<_> = (0..18)
            .map(|i| Match {
                path: format!("part{i}.py"),
                name: "pkg".into(),
                version: "1".into(),
            })
            .collect();
        display(&mut out, &rows).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.matches("pkg 1").count(), 16);
        assert!(text.contains("2 more matching files") && text.contains("loading unconfirmed"));
    }
}

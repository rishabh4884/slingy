//! Propose only relationships supported by the inspected native files.
//! No extra file reads, host preferences or command guesses.
use super::{Report, Source};
use crate::definition;
use crate::inspection::{Comparison, runtime};
use serde::Serialize;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Draft {
    pub path: &'static str,
    pub text: String,
}

fn numeric_minimum(value: &str) -> bool {
    let mut parts = value.split('.');
    (2..=3).contains(&parts.clone().count())
        && parts.all(|s| {
            !s.is_empty()
                && s.bytes().all(|b| b.is_ascii_digit())
                && !(s.starts_with('0') && s.len() > 1)
                && s.parse::<u32>().is_ok()
        })
}

pub(super) fn propose(source: &dyn Source, report: &Report) -> Result<Draft, &'static str> {
    let manifest = match report.manifests.as_slice() {
        [] => return Err("No supported root manifest was found."),
        [one] if !one.metadata.workspace_declared => one,
        _ => {
            return Err(
                "Choose the scope of each package set before drafting a workspace definition.",
            );
        }
    };
    let meta = &manifest.metadata;
    let name = meta
        .name
        .as_deref()
        .ok_or("The manifest has no static project name.")?;
    let (provider, manager, version, lock) = match (
        manifest.path.as_str(),
        manifest.lock.as_deref(),
    ) {
        ("pyproject.toml", Some("uv.lock")) => {
            if meta.dynamic_dependencies {
                return Err(
                    "The build backend supplies dependencies that cannot be reviewed from the manifest alone.",
                );
            }
            // An unreadable alternative leaves ownership unresolved too.
            if meta.manager_ambiguous
                || ["poetry.lock", "pdm.lock", "Pipfile.lock", "pylock.toml"]
                    .iter()
                    .any(|file| !matches!(source.probe(file), Ok(None)))
            {
                return Err(
                    "Check which package manager owns this project before choosing a lock.",
                );
            }
            let required = meta.python_requirement.as_deref()
                .filter(|_| !meta.dynamic_python_requirement)
                .ok_or("The manifest needs a static requires-python range. A local preference cannot supply it.")?;
            match runtime::draft_compatible(required, meta.lock_python_requirement.as_deref()) {
                Comparison::Overlap => {}
                Comparison::Conflict => {
                    return Err(
                        "The Python requirements in the manifest and lock have no common version.",
                    );
                }
                Comparison::Unresolved => {
                    return Err("The Python version constraints need manual review.");
                }
            }
            ("python", "uv", required.to_owned(), "uv.lock")
        }
        ("Cargo.toml", Some("Cargo.lock")) => {
            let minimum = meta
                .rust_minimum
                .as_deref()
                .filter(|s| numeric_minimum(s))
                .ok_or(
                    "Cargo.toml needs a numeric package.rust-version to infer a Rust minimum.",
                )?;
            ("rust", "cargo", format!(">={minimum}"), "Cargo.lock")
        }
        _ => return Err("A draft needs a matching uv.lock or Cargo.lock beside the manifest."),
    };
    if !meta.lock_populated {
        return Err("The lock contains no versioned package records.");
    }
    // Optional groups and build tools can be resolved independently.
    // Name matches alone cannot establish lock freshness or compatibility.
    let mut direct = meta
        .dependencies
        .iter()
        .filter(|dependency| {
            matches!(
                dependency.group.as_str(),
                "project.dependencies" | "dependencies"
            )
        })
        .peekable();
    if direct.peek().is_none() && !meta.lock_names_project {
        return Err("The lock has no matching project or direct dependency name.");
    }
    if direct.any(|dependency| dependency.locked.is_empty()) {
        return Err(
            "The lock is missing a version for a direct dependency. Check the manifest and lock together.",
        );
    }

    // The grammar uses JSON string literals. Quote interpolated native
    // values independently of the metadata reader's own validation.
    let quote =
        |value: &str| serde_json::to_string(value).map_err(|_| "Cannot quote a draft value.");
    let name = quote(name)?;
    let version = quote(&version)?;
    let path = quote(&manifest.path)?;
    let text = format!(
        r#"slingy 1
project {name}

runtime app {{ using "{provider}" version {version} }}

packages core {{
    using "{manager}" into @app
    from {path} locked by "{lock}"
}}
"#
    );
    definition::parse(&text, false).map_err(|_| "The proposed definition failed syntax checks.")?;
    Ok(Draft {
        path: ".slingy",
        text,
    })
}

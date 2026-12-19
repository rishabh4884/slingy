use super::{Native, NativeError, decode, identifier, requirement};
use serde::{Deserialize, de::IgnoredAny};
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Manifest {
    project: Option<Project>,
    build_system: BuildSystem,
    dependency_groups: BTreeMap<String, Vec<GroupEntry>>,
    tool: Tools,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Project {
    name: Option<String>,
    requires_python: Option<String>,
    dynamic: Vec<String>,
    dependencies: Vec<String>,
    optional_dependencies: BTreeMap<String, Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BuildSystem {
    requires: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum GroupEntry {
    Package(String),
    Include {
        #[serde(rename = "include-group")]
        _name: String,
    },
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tools {
    uv: Uv,
    poetry: Option<IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Uv {
    workspace: Workspace,
    dev_dependencies: Vec<String>,
    sources: Option<IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Workspace {
    members: Vec<String>,
    exclude: Vec<String>,
}

pub(super) fn read(source: &str) -> Result<Native, NativeError> {
    let manifest: Manifest = decode(source, "pyproject.toml")?;
    let mut report = Native::default();
    if let Some(project) = manifest.project {
        if let Some(name) = project.name {
            report.name = Some(identifier(&name)?.into());
        }
        if let Some(version) = project.requires_python {
            report.runtime = Some(format!("Python {}", requirement(&version)?));
        }
        if !project.dynamic.is_empty() {
            report.note("Dynamic project metadata was left unresolved.");
        }
        for spec in project.dependencies {
            package(&mut report, "project.dependencies", &spec)?;
        }
        for (extra, specs) in project.optional_dependencies {
            let group = format!("project.optional-dependencies.{}", identifier(&extra)?);
            for spec in specs {
                package(&mut report, &group, &spec)?;
            }
        }
    } else {
        report.note("No [project] table. Only supported static declarations can be inspected.");
    }
    for spec in manifest.build_system.requires {
        package(&mut report, "build-system.requires", &spec)?;
    }
    for (name, entries) in manifest.dependency_groups {
        let group = format!("dependency-groups.{}", identifier(&name)?);
        for entry in entries {
            match entry {
                GroupEntry::Package(spec) => package(&mut report, &group, &spec)?,
                GroupEntry::Include { .. } => report.note("Group inclusions were left unexpanded."),
            }
        }
    }
    if manifest.tool.poetry.is_some() {
        report.note("Poetry-specific metadata was left uninspected.");
    }
    let uv = manifest.tool.uv;
    if uv.sources.is_some() {
        report.note("Custom uv package sources were left unresolved.");
    }
    for spec in uv.dev_dependencies {
        package(&mut report, "tool.uv.dev-dependencies", &spec)?;
    }
    report.workspace(uv.workspace.members, uv.workspace.exclude)?;
    Ok(report)
}

// Extract only the leading distribution name and a bounded version expression.
// Neither evaluating environment markers nor resolving URLs belongs in inspection.
fn package(report: &mut Native, group: &str, text: &str) -> Result<(), NativeError> {
    let text = text.trim();
    let end = text
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || b"-._".contains(b))
        .count();
    let (name, tail) = text.split_at(end);
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !name.ends_with(|c: char| c.is_ascii_alphanumeric())
    {
        return Err("Invalid Python distribution name".into());
    }
    let mut tail = tail.trim_start();
    if let Some(extras) = tail.strip_prefix('[') {
        let (_, rest) = extras
            .split_once(']')
            .ok_or("Unterminated dependency extras")?;
        report.note("Dependency extras were left unexpanded.");
        tail = rest.trim_start();
    }
    let version = if tail.starts_with('@') {
        report.note("Direct references are shown by distribution name only.");
        None
    } else {
        if let Some((spec, _)) = tail.split_once(';') {
            report.note("Environment markers were left unevaluated.");
            tail = spec.trim_end();
        }
        if tail.is_empty() {
            None
        } else if tail.starts_with(['<', '>', '=', '!', '~', '(']) {
            Some(requirement(tail)?)
        } else {
            return Err("Invalid or unsupported Python dependency".into());
        }
    };
    report.add(name, group, version)
}

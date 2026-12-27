use super::{Native, NativeError, decode, identifier, key, python_module, requirement};
use serde::{Deserialize, de::IgnoredAny};
use std::collections::BTreeMap;

const MAX_SCRIPTS: usize = 256;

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
    scripts: BTreeMap<String, Script>,
    gui_scripts: BTreeMap<String, Script>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Script {
    Target(String),
    Unsupported(IgnoredAny),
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
    workspace: Option<Workspace>,
    dev_dependencies: Vec<String>,
    sources: Option<toml::Value>,
}

// Bound the index by the declared dependencies. Keep only path presence
// across conditional alternatives. A workspace reference affects scope
// even when its distribution has no matching declaration.
fn source_hints(report: &mut Native, sources: &toml::Value) {
    let Some(entries) = sources.as_table() else {
        return;
    };
    let mut local: BTreeMap<_, _> = report
        .dependencies
        .iter()
        .map(|dep| (key(&dep.name, true), false))
        .collect();
    for (name, entry) in entries {
        let options = entry
            .as_array()
            .map_or(std::slice::from_ref(entry), Vec::as_slice);
        report.workspace_declared |= options
            .iter()
            .any(|source| source.get("workspace").is_some());
        if options.iter().any(|source| source.get("path").is_some())
            && identifier(name).is_ok()
            && let Some(found) = local.get_mut(&key(name, true))
        {
            *found = true;
        }
    }
    for dep in &mut report.dependencies {
        dep.local_source |= local[&key(&dep.name, true)];
    }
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
            let constraint = requirement(&version)?;
            report.runtime = Some(format!("Python {constraint}"));
            report.python_requirement = Some(constraint);
        }
        if !project.dynamic.is_empty() {
            report.dynamic_python_requirement = project
                .dynamic
                .iter()
                .any(|field| field == "requires-python");
            report.dynamic_dependencies =
                project.dynamic.iter().any(|field| field == "dependencies");
            report.note("Dynamic project metadata was left unresolved.");
        }
        if project.scripts.len() + project.gui_scripts.len() > MAX_SCRIPTS {
            report.note("Python script inspection was limited to 256 declarations.");
        }
        let targets = project
            .scripts
            .into_values()
            .chain(project.gui_scripts.into_values());
        for script in targets.take(MAX_SCRIPTS) {
            if let Script::Target(target) = script
                && let Some(module) = script_module(&target)
            {
                report.python_modules.push(module.to_owned());
            } else {
                report.note("Unsupported Python script targets were skipped.");
            }
        }
        report.python_modules.sort_unstable();
        report.python_modules.dedup();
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
                GroupEntry::Include { .. } => {
                    report.indirect_selection = true;
                    report.note("Group inclusions were left unexpanded.");
                }
            }
        }
    }
    if manifest.tool.poetry.is_some() {
        report.manager_ambiguous = true;
        report.note("Poetry-specific metadata was left uninspected.");
    }
    let uv = manifest.tool.uv;
    for spec in uv.dev_dependencies {
        package(&mut report, "tool.uv.dev-dependencies", &spec)?;
    }
    if let Some(sources) = uv.sources {
        report.indirect_selection = true;
        source_hints(&mut report, &sources);
        report.note("Custom uv package sources were left unresolved.");
    }
    if let Some(workspace) = uv.workspace {
        report.workspace(workspace.members, workspace.exclude)?;
    }
    Ok(report)
}

// Keep only the importable module, discarding script names and attributes.
fn script_module(target: &str) -> Option<&str> {
    if target.len() > 512 {
        return None;
    }
    let mut parts = target.splitn(2, ':').map(|s| s.trim_matches([' ', '\t']));
    let module = parts.next()?;
    if !python_module(module) || parts.next().is_some_and(|attr| !python_module(attr)) {
        return None;
    }
    Some(module)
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
        report.indirect_selection = true;
        let (_, rest) = extras
            .split_once(']')
            .ok_or("Unterminated dependency extras")?;
        report.note("Dependency extras were left unexpanded.");
        tail = rest.trim_start();
    }
    let mut local_source = false;
    let version = if let Some(locator) = tail.strip_prefix('@') {
        report.indirect_selection = true;
        local_source = locator
            .trim_start()
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"));
        report.note("Direct references are shown by distribution name only.");
        None
    } else {
        if let Some((spec, _)) = tail.split_once(';') {
            report.indirect_selection = true;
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
    report.add(name, group, version, local_source)
}

#[cfg(test)]
mod tests {
    use super::read;

    #[test]
    fn direct_references_check_only_the_scheme_after_extras() {
        let report = read(
            r#"
            [project]
            dependencies = [
                "first[dev] @ FiLE:///canary.whl ; python_version > '3.10'",
                "second@file:../canary.whl",
                "third @ https://example.invalid/canary?redirect=file:canary",
                "fourth ; sys_platform == 'file:canary'",
            ]
            [tool.uv.sources]
            first = { index = "canary" }
            "#,
        )
        .unwrap();
        let flags: Vec<_> = report.dependencies.iter().map(|d| d.local_source).collect();
        assert_eq!(flags, [true, true, false, false]);
        assert!(!format!("{report:?}").contains("canary"));
    }

    #[test]
    fn conditional_uv_paths_match_only_declared_distribution_names() {
        let report = read(
            r#"
            [project]
            dependencies = ["Read_Er", "other"]
            [tool.uv]
            dev-dependencies = ["read-er", "tester"]
            [tool.uv.sources]
            "read..er" = [{ index = "canary" }, { path = "../canary", marker = "canary" }]
            tester = { path = "canary" }
            other = { git = "https://example.invalid/canary" }
            unused_canary = [{ workspace = true }, { path = "canary" }]
            "#,
        )
        .unwrap();
        let flags: Vec<_> = report.dependencies.iter().map(|d| d.local_source).collect();
        assert_eq!(flags, [true, false, true, true]);
        assert!(report.workspace_declared);
        assert!(!format!("{report:?}").contains("canary"));
    }
}

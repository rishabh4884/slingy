//! Static declarations and local lock evidence. No provider, path or URL is opened here.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};

mod artifacts;
mod cargo;
mod links;
mod origin;
mod python;
pub(crate) mod wheel;
pub use artifacts::{ArtifactSummary, Counts};
pub use links::{LinkStatus, LockLink, LockRow};
pub use origin::SourceKind;
#[cfg(test)]
mod tests;

pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
pub const MAX_LOCK_BYTES: usize = 8 * MAX_MANIFEST_BYTES;
const MAX_DEPENDENCIES: usize = 4096;
const MAX_MEMBERS: usize = 1024;
const MAX_LOCK_PACKAGES: usize = 32_768;
// Repeated declarations across groups can otherwise multiply the size of lock evidence.
const MAX_MATCHES: usize = 16_384;

/// One-based source position, counting Unicode scalars. Errors without a
/// provider span point to the beginning of the file.
#[derive(Debug)]
pub struct NativeError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl From<&'static str> for NativeError {
    fn from(message: &'static str) -> Self {
        Self {
            line: 1,
            column: 1,
            message: message.into(),
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Native {
    pub name: Option<String>,
    pub runtime: Option<String>,
    /// Keep the native constraint separate from the human-readable caption.
    #[serde(skip_serializing)]
    pub python_requirement: Option<String>,
    /// The interpreter range recorded by uv can be narrower than one member's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_python_requirement: Option<String>,
    #[serde(skip_serializing)]
    pub dynamic_python_requirement: bool,
    /// A build backend can supply dependencies that passive review cannot see.
    #[serde(skip_serializing)]
    pub(crate) dynamic_dependencies: bool,
    /// A static name match would omit a reference, qualifier or alternative.
    #[serde(skip_serializing)]
    pub(crate) indirect_selection: bool,
    /// Drafts need the package's direct minimum, separate from workspace defaults.
    #[serde(skip_serializing)]
    pub(crate) rust_minimum: Option<String>,
    /// Empty and unexpanded workspaces still affect where a definition belongs.
    #[serde(skip_serializing)]
    pub(crate) workspace_declared: bool,
    #[serde(skip_serializing)]
    pub(crate) manager_ambiguous: bool,
    /// A matching lock lists versions. Their relevance and freshness are unknown.
    #[serde(skip_serializing)]
    pub(crate) lock_populated: bool,
    /// A project without ordinary dependencies needs a match of its own.
    #[serde(skip_serializing)]
    pub(crate) lock_names_project: bool,
    pub dependencies: Vec<Dependency>,
    /// Distinct matching release records from the Python lock. The installer
    /// still needs to choose a compatible artifact for the requested target.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub releases: Vec<Release>,
    /// Ordinary dependencies between candidate Python lock entries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lock_links: Vec<LockLink>,
    /// Source categories only. A local path may be unavailable to a teammate.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lock_sources: Vec<LockSource>,
    /// Exact, project-relative declarations. The caller must check actual file ownership.
    pub members: Vec<String>,
    /// Import roots from Python script declarations. Only inspection needs these.
    #[serde(skip_serializing)]
    pub python_modules: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Dependency {
    pub name: String,
    pub group: String,
    pub requirement: Option<String>,
    /// A manifest path or file reference can require separately supplied
    /// files. This says nothing about reachability, ownership or access.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub local_source: bool,
    /// Name matches in the lock. No claim about freshness, activation or availability.
    pub locked: Vec<String>,
}

#[derive(Debug)]
pub struct LockIndex {
    python: bool,
    python_requirement: Option<String>,
    conditional: bool,
    versions: BTreeMap<String, BTreeSet<String>>,
    graph: links::Graph,
}

#[derive(Clone, Debug, Serialize)]
pub struct Release {
    pub row: usize,
    pub name: String,
    pub version: String,
    pub artifacts: ArtifactSummary,
}

#[derive(Debug, Serialize)]
pub struct LockSource {
    pub row: usize,
    pub name: String,
    pub version: Option<String>,
    pub kind: SourceKind,
}

impl LockIndex {
    pub(crate) fn wheels(&self, row: usize) -> Option<&[artifacts::Wheel]> {
        self.graph.wheels(row)
    }

    pub(crate) fn python_versions(&self, name: &str) -> Option<&BTreeSet<String>> {
        if !self.python {
            return None;
        }
        self.versions.get(&key(name, true))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct UvLock {
    #[serde(rename = "requires-python")]
    python: Option<String>,
    resolution_markers: Option<serde::de::IgnoredAny>,
    supported_markers: Option<serde::de::IgnoredAny>,
    required_markers: Option<serde::de::IgnoredAny>,
    conflicts: Option<serde::de::IgnoredAny>,
    package: Vec<links::Package>,
}

#[derive(Deserialize)]
struct CargoLock {
    package: Vec<CargoSelection>,
}

#[derive(Deserialize)]
struct CargoSelection {
    name: String,
    version: String,
}

fn validate_version(version: &str) -> Result<(), NativeError> {
    if !version.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || version.len() > 128
        || !version
            .bytes()
            .all(|b| b".-+!_".contains(&b) || b.is_ascii_alphanumeric())
    {
        return Err("Invalid version in native lock".into());
    }
    Ok(())
}

fn decode<T: DeserializeOwned>(text: &str, file: &str) -> Result<T, NativeError> {
    toml::from_str(text).map_err(|e| {
        // Only retain the location. Provider messages can quote credentials.
        let prefix = e
            .span()
            .and_then(|span| text.get(..span.start))
            .unwrap_or("");
        let current = prefix.rsplit_once('\n').map_or(prefix, |(_, line)| line);
        NativeError {
            line: prefix.bytes().filter(|b| *b == b'\n').count() + 1,
            column: current.chars().count() + 1,
            message: format!("Invalid {file} metadata"),
        }
    })
}

fn python_manifest(name: &str) -> Result<bool, NativeError> {
    match name {
        "pyproject.toml" => Ok(true),
        "Cargo.toml" => Ok(false),
        _ => Err("Unsupported native manifest".into()),
    }
}

pub(crate) fn key(name: &str, python: bool) -> String {
    if python {
        // Python distribution names ignore case and runs of separators.
        name.to_ascii_lowercase()
            .split(['.', '_', '-'])
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-")
    } else {
        name.to_owned()
    }
}

/// Only follow simple, bounded dotted names. Python module names keep their
/// case and underscores, even when distribution names are normalized.
pub fn python_module(name: &str) -> bool {
    name.len() <= 256
        && name.split('.').count() <= 32
        && name.split('.').all(|part| {
            let mut bytes = part.bytes();
            bytes
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// Parse the lock once. Workspace members can share this index.
/// `manifest` is the manifest basename, either `Cargo.toml` or `pyproject.toml`.
pub fn parse_lock(manifest: &str, text: &str) -> Result<LockIndex, NativeError> {
    let python = python_manifest(manifest)?;
    if text.len() > MAX_LOCK_BYTES {
        return Err("Native lock exceeds the 8 MiB inspection limit".into());
    }
    let mut index = LockIndex {
        python,
        python_requirement: None,
        conditional: false,
        versions: BTreeMap::new(),
        graph: links::Graph::default(),
    };
    if python {
        let lock: UvLock = decode(text, "uv.lock")?;
        index.conditional = lock.resolution_markers.is_some()
            || lock.supported_markers.is_some()
            || lock.required_markers.is_some()
            || lock.conflicts.is_some();
        index.python_requirement = lock.python.as_deref().map(requirement).transpose()?;
        index.graph = links::Graph::build(lock.package, &mut index.versions)?;
    } else {
        let lock: CargoLock = decode(text, "Cargo.lock")?;
        if lock.package.len() > MAX_LOCK_PACKAGES {
            return Err("Too many packages in the native lock".into());
        }
        for package in lock.package {
            identifier(&package.name)?;
            validate_version(&package.version)?;
            index
                .versions
                .entry(package.name)
                .or_default()
                .insert(package.version);
        }
    }
    Ok(index)
}

/// Project native declarations into a report, without evaluating expressions or
/// choosing a package version. Providers still need to validate these constraints.
pub fn inspect_with_lock(
    manifest: &str,
    source: &str,
    lock: Option<&LockIndex>,
) -> Result<Native, NativeError> {
    let python = python_manifest(manifest)?;
    if source.len() > MAX_MANIFEST_BYTES {
        return Err("Native manifest exceeds the 1 MiB inspection limit".into());
    }
    let mut report = if python {
        python::read(source)?
    } else {
        cargo::read(source)?
    };
    if let Some(index) = lock {
        if index.python != python {
            return Err("Lock belongs to another package manager".into());
        }
        report.lock_populated = !index.versions.is_empty();
        report.lock_names_project = report
            .name
            .as_deref()
            .is_some_and(|name| index.versions.contains_key(&key(name, python)));
        let mut remaining = MAX_MATCHES;
        let mut matched = BTreeSet::new();
        for dep in &mut report.dependencies {
            let matches = if python {
                matched.insert(key(&dep.name, true));
                index.python_versions(&dep.name)
            } else {
                index.versions.get(&dep.name)
            };
            if let Some(versions) = matches {
                remaining = remaining
                    .checked_sub(versions.len())
                    .ok_or("Too many lock matches")?;
                dep.locked.extend(versions.iter().cloned());
            }
        }
        if python {
            if index.conditional {
                report.indirect_selection = true;
                report.note("Lock-wide environment markers or conflicts were left unresolved.");
            }
            report
                .lock_python_requirement
                .clone_from(&index.python_requirement);
            index.graph.trace(matched, &mut report, remaining)?;
        }
        if !report.releases.is_empty() {
            report.note("Artifact sizes and SHA-256 entries come from the lock. No file was selected, fetched or verified.");
        }
        if !report.dependencies.is_empty() {
            report.note("Lock versions match names only. Selection, freshness and installation are unverified.");
        }
    }
    Ok(report)
}

// Only display bounded identifiers and version expressions. Omit source locations,
// inline origin metadata, markers, credentials and arbitrary configuration strings.
fn identifier(value: &str) -> Result<&str, NativeError> {
    if value.len() > 128
        || !value.bytes().any(|b| b.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("Invalid or unsupported package or group name".into());
    }
    Ok(value)
}

fn requirement(value: &str) -> Result<String, NativeError> {
    let value = value.trim();
    let version = value.trim_start_matches(['(', ' ', '>', '<', '=', '!', '^', '~']);
    if value.len() > 256
        || !version.starts_with(|c: char| c.is_ascii_digit() || c == '*')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" .*<>=!^~_-,+()".contains(&b))
    {
        return Err("Invalid or unsupported version requirement".into());
    }
    Ok(value.to_owned())
}

impl Native {
    /// Reachable uv rows and declarations can describe the same dependency.
    /// Keep only validated package names. Never resolve the source itself.
    pub(crate) fn local_packages(&self) -> impl Iterator<Item = &str> {
        let declared = self
            .dependencies
            .iter()
            .filter(|d| d.local_source)
            .map(|d| d.name.as_str());
        let locked = self
            .lock_sources
            .iter()
            .filter(|s| s.kind.is_local())
            .map(|s| s.name.as_str());
        declared.chain(locked)
    }

    fn note(&mut self, message: &str) {
        if !self.notes.iter().any(|s| s == message) {
            self.notes.push(message.to_owned());
        }
    }

    fn add(
        &mut self,
        name: &str,
        group: &str,
        requirement: Option<String>,
        local_source: bool,
    ) -> Result<(), NativeError> {
        if self.dependencies.len() == MAX_DEPENDENCIES {
            return Err("Too many native dependency declarations".into());
        }
        self.dependencies.push(Dependency {
            name: identifier(name)?.to_owned(),
            group: group.into(),
            requirement,
            local_source,
            locked: Vec::new(),
        });
        Ok(())
    }

    fn workspace(&mut self, members: Vec<String>, exclude: Vec<String>) -> Result<(), NativeError> {
        self.workspace_declared = true;
        if members.len() + exclude.len() > MAX_MEMBERS {
            return Err("Too many workspace member declarations".into());
        }
        if exclude.iter().any(|s| s.contains(['*', '?', '[', '{'])) {
            self.note("Workspace exclusions contain patterns. Member inspection was skipped.");
            return Ok(());
        }
        fn clean(path: &str) -> &str {
            path.trim_start_matches("./").trim_end_matches('/')
        }
        let excluded: BTreeSet<_> = exclude.iter().map(|s| clean(s)).collect();
        let mut unique = BTreeSet::new();
        for member in members {
            let path = clean(&member);
            if path == "." || excluded.contains(path) {
                continue;
            }
            if path.len() > 512
                || path
                    .split('/')
                    .any(|part| part.starts_with('.') || identifier(part).is_err())
            {
                self.note("Only simple relative workspace members are listed. Patterns and unsupported paths were skipped.");
                continue;
            }
            unique.insert(path.to_owned());
        }
        self.members.extend(unique);
        Ok(())
    }
}

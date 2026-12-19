//! Static declarations and local lock evidence. No provider, path or URL is opened here.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};

mod artifacts;
mod cargo;
mod python;
pub use artifacts::{ArtifactSummary, Counts};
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
    #[serde(skip_serializing)]
    pub dynamic_python_requirement: bool,
    pub dependencies: Vec<Dependency>,
    /// Distinct matching release records from the Python lock. The installer
    /// still needs to choose a compatible artifact for the requested target.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub releases: Vec<Release>,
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
    /// Name matches in the lock. No claim about freshness, activation or availability.
    pub locked: Vec<String>,
}

#[derive(Debug)]
pub struct LockIndex {
    python: bool,
    versions: BTreeMap<String, BTreeSet<String>>,
    releases: BTreeMap<String, Vec<Release>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Release {
    pub name: String,
    pub version: String,
    pub artifacts: ArtifactSummary,
}

impl LockIndex {
    pub(crate) fn python_versions(&self, name: &str) -> Option<&BTreeSet<String>> {
        if !self.python {
            return None;
        }
        self.versions.get(&key(name, true))
    }
}

#[derive(Deserialize)]
struct Lock {
    package: Vec<Selection>,
}

#[derive(Deserialize)]
struct Selection {
    name: String,
    version: Option<String>,
    #[serde(default, deserialize_with = "artifacts::wheels")]
    wheels: Counts,
    #[serde(default, deserialize_with = "artifacts::source")]
    sdist: Counts,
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
pub(crate) fn python_module(name: &str) -> bool {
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
    let lock: Lock = decode(text, if python { "uv.lock" } else { "Cargo.lock" })?;
    if lock.package.len() > MAX_LOCK_PACKAGES {
        return Err("Too many packages in the native lock".into());
    }
    let mut versions = BTreeMap::<_, BTreeSet<_>>::new();
    let mut releases = BTreeMap::<_, Vec<_>>::new();
    for package in lock.package {
        let name = identifier(&package.name)?;
        let Some(version) = package.version else {
            if python {
                // A local uv workspace member can have no declared version.
                continue;
            }
            return Err("Missing version in Cargo.lock".into());
        };
        if !version.as_bytes().first().is_some_and(u8::is_ascii_digit)
            || version.len() > 128
            || !version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+!_".contains(&b))
        {
            return Err("Invalid version in native lock".into());
        }
        let normalized = key(name, python);
        if python && (package.wheels.files > 0 || package.sdist.files > 0) {
            releases
                .entry(normalized.clone())
                .or_default()
                .push(Release {
                    name: name.to_owned(),
                    version: version.clone(),
                    artifacts: ArtifactSummary {
                        wheels: package.wheels,
                        source: package.sdist,
                    },
                });
        }
        versions.entry(normalized).or_default().insert(version);
    }
    Ok(LockIndex {
        python,
        versions,
        releases,
    })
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
        // A dependency can be named by several groups. Show the lock's
        // alternatives once, retaining separate records for distinct sources.
        for name in matched {
            if let Some(releases) = index.releases.get(&name) {
                remaining = remaining
                    .checked_sub(releases.len())
                    .ok_or("Too many lock matches")?;
                report.releases.extend_from_slice(releases);
            }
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
    ) -> Result<(), NativeError> {
        if self.dependencies.len() == MAX_DEPENDENCIES {
            return Err("Too many native dependency declarations".into());
        }
        self.dependencies.push(Dependency {
            name: identifier(name)?.to_owned(),
            group: group.into(),
            requirement,
            locked: Vec::new(),
        });
        Ok(())
    }

    fn workspace(&mut self, members: Vec<String>, exclude: Vec<String>) -> Result<(), NativeError> {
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

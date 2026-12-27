//! Walk only candidate Python lock rows reachable from this manifest.
//! Index by row, since even a name and version can occur at two sources.
use super::{
    ArtifactSummary, Counts, MAX_LOCK_PACKAGES, Native, NativeError, Release, artifacts,
    identifier, key, validate_version,
};
use super::{LockSource, SourceKind};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_EDGES: usize = 65_536;

#[derive(Debug, Deserialize)]
pub(super) struct Package {
    name: String,
    version: Option<String>,
    source: Option<SourceKind>,
    #[serde(default, deserialize_with = "artifacts::wheels")]
    wheels: artifacts::Wheels,
    #[serde(default, deserialize_with = "artifacts::source")]
    sdist: Counts,
    #[serde(default)]
    dependencies: Vec<Edge>,
    #[serde(rename = "optional-dependencies")]
    optional: Option<IgnoredAny>,
    #[serde(rename = "dev-dependencies")]
    dev: Option<IgnoredAny>,
    #[serde(rename = "resolution-markers")]
    resolution_markers: Option<IgnoredAny>,
    marker: Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
struct Edge {
    name: String,
    version: Option<String>,
    marker: Option<IgnoredAny>,
    extra: Option<IgnoredAny>,
    source: Option<IgnoredAny>,
    #[serde(flatten, deserialize_with = "other_fields")]
    unsupported: bool,
}

// Keep passive inspection useful for newer lock formats without silently
// treating an unfamiliar condition as an unconditional dependency.
fn other_fields<'de, D: serde::Deserializer<'de>>(input: D) -> Result<bool, D::Error> {
    Ok(!BTreeMap::<String, IgnoredAny>::deserialize(input)?.is_empty())
}

#[derive(Debug, Serialize)]
pub struct LockRow {
    /// One-based position in this lock's package array, valid for this read only.
    pub row: usize,
    pub name: String,
    pub version: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LockLink {
    pub from: LockRow,
    pub name: String,
    /// The candidate version, or the requested pin for an unresolved edge.
    pub version: Option<String>,
    pub status: LinkStatus,
    pub row: Option<usize>,
    pub marker: bool,
    pub extra: bool,
    pub source: bool,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LinkStatus {
    Candidate,
    Ambiguous,
    Missing,
}

#[derive(Debug, Default)]
pub(super) struct Graph {
    packages: Vec<Package>,
    by_name: BTreeMap<String, Vec<usize>>,
    by_version: BTreeMap<(String, String), Vec<usize>>,
}

fn distribution(name: &str) -> Result<(), NativeError> {
    identifier(name)?;
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !name.ends_with(|c: char| c.is_ascii_alphanumeric())
    {
        return Err("Invalid Python distribution name".into());
    }
    Ok(())
}

impl Graph {
    pub(super) fn build(
        mut packages: Vec<Package>,
        versions: &mut BTreeMap<String, BTreeSet<String>>,
    ) -> Result<Self, NativeError> {
        if packages.len() > MAX_LOCK_PACKAGES {
            return Err("Too many packages in the native lock".into());
        }
        let mut graph = Self::default();
        let mut budget = MAX_EDGES;
        for (index, package) in packages.iter_mut().enumerate() {
            distribution(&package.name)?;
            // Do not use a filename for a different release as evidence.
            package.wheels.entries.retain(|entry| {
                package.version.as_ref().is_some_and(|version| {
                    entry.tags.identity.matches_release(&package.name, version)
                })
            });
            let name = key(&package.name, true);
            graph.by_name.entry(name.clone()).or_default().push(index);
            if let Some(version) = &package.version {
                validate_version(version)?;
                versions
                    .entry(name.clone())
                    .or_default()
                    .insert(version.clone());
                graph
                    .by_version
                    .entry((name, version.clone()))
                    .or_default()
                    .push(index);
            }
            budget = budget
                .checked_sub(package.dependencies.len())
                .ok_or("Too many Python lock dependencies")?;
            for edge in &package.dependencies {
                distribution(&edge.name)?;
                if let Some(version) = &edge.version {
                    validate_version(version)?;
                }
            }
        }
        graph.packages = packages;
        Ok(graph)
    }

    pub(crate) fn wheels(&self, row: usize) -> Option<&[artifacts::Wheel]> {
        let package = self.packages.get(row.checked_sub(1)?)?;
        Some(&package.wheels.entries)
    }

    fn destination(&self, edge: &Edge) -> (LinkStatus, Option<usize>) {
        let name = key(&edge.name, true);
        let matches = match &edge.version {
            Some(pin) => self.by_version.get(&(name, pin.clone())),
            None => self.by_name.get(&name),
        };
        match matches.map(Vec::as_slice) {
            Some([index]) => (LinkStatus::Candidate, Some(*index)),
            Some(_) => (LinkStatus::Ambiguous, None),
            None => (LinkStatus::Missing, None),
        }
    }

    pub(super) fn trace(
        &self,
        roots: BTreeSet<String>,
        report: &mut Native,
        mut remaining: usize,
    ) -> Result<(), NativeError> {
        let mut pending = VecDeque::new();
        let mut visited = BTreeSet::new();
        let mut shown = BTreeSet::new();
        for name in roots {
            if let Some(rows) = self.by_name.get(&name) {
                // Keep all direct artifact alternatives visible, even when
                // there is insufficient evidence to follow a particular row.
                shown.extend(rows.iter().copied());
                if let [index] = rows.as_slice() {
                    pending.push_back(*index);
                } else {
                    report.indirect_selection = true;
                    report.note("Some direct dependencies match multiple lock entries. Their branches need a specific entry before tracing.");
                }
            }
        }
        while let Some(index) = pending.pop_front() {
            if !visited.insert(index) {
                continue;
            }
            shown.insert(index);
            let package = &self.packages[index];
            if package.resolution_markers.is_some() || package.marker.is_some() {
                report.indirect_selection = true;
                report.note("Environment markers on lock entries were left unevaluated.");
            }
            if package.optional.is_some() || package.dev.is_some() {
                report.indirect_selection = true;
                report
                    .note("Optional and development tables on lock entries were left unexpanded.");
            }
            remaining = remaining
                .checked_sub(package.dependencies.len())
                .ok_or("Too many lock matches")?;
            for edge in &package.dependencies {
                if edge.unsupported {
                    report.indirect_selection = true;
                    report.note("Some dependency links have unsupported fields.");
                }
                let (status, target) = self.destination(edge);
                if let Some(next) = target {
                    pending.push_back(next);
                }
                report.lock_links.push(LockLink {
                    from: LockRow {
                        row: index + 1,
                        name: package.name.clone(),
                        version: package.version.clone(),
                    },
                    name: edge.name.clone(),
                    version: target.map_or_else(
                        || edge.version.clone(),
                        |i| self.packages[i].version.clone(),
                    ),
                    status,
                    row: target.map(|i| i + 1),
                    marker: edge.marker.is_some(),
                    extra: edge.extra.is_some(),
                    source: edge.source.is_some(),
                });
            }
        }
        if !report.lock_links.is_empty() {
            report.note("Lock paths use names and explicit version pins. Markers, extras and sources remain unchecked. Missing or ambiguous links stop that branch.");
        }
        for index in shown {
            let package = &self.packages[index];
            if let Some(kind) = package.source {
                remaining = remaining.checked_sub(1).ok_or("Too many lock matches")?;
                report.lock_sources.push(LockSource {
                    row: index + 1,
                    name: package.name.clone(),
                    version: package.version.clone(),
                    kind,
                });
            }
            let Some(version) = &package.version else {
                continue;
            };
            if package.wheels.counts.files > 0 || package.sdist.files > 0 {
                remaining = remaining.checked_sub(1).ok_or("Too many lock matches")?;
                report.releases.push(Release {
                    row: index + 1,
                    name: package.name.clone(),
                    version: version.clone(),
                    artifacts: ArtifactSummary {
                        wheels: package.wheels.counts.clone(),
                        source: package.sdist.clone(),
                    },
                });
            }
        }
        if !report.lock_sources.is_empty() {
            report.note("Package sources are listed by kind. Locations, ownership and access remain unverified.");
        }
        Ok(())
    }
}

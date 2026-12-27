//! Python selectors are hints. Only declarations sharing an interpreter can
//! contradict each other, and only the supported numeric subset is compared.
mod range;

use super::inputs::Scope;
use super::{Declaration, Origin, Report, Source};
use range::Range;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

const VERSION: &str = ".python-version";
const MAX_SELECTOR: usize = 4096;

// Unlike local interpreter hints, every wheel constraint needs an explicit
// comparator. Restrict whitespace before the general parser trims clauses.
fn wheel_constraint(spec: &str) -> Option<Range> {
    let spec = spec.trim_start_matches([' ', '\t']);
    if !spec.starts_with(['=', '<', '>'])
        || !spec
            .bytes()
            .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\t'))
    {
        return None;
    }
    range::parse(spec)
}

/// A contradictory set of supported comparisons still has valid syntax.
pub(super) fn valid_wheel_constraint(spec: &str) -> bool {
    wheel_constraint(spec).is_some()
}

/// Compare a locked release as a single zero-padded version. Unknown
/// syntax on either side prevents a conclusion, even for an empty range.
pub(super) fn matches_wheel_constraint(spec: &str, actual: &str) -> Option<bool> {
    wheel_constraint(spec)?.contains_release(actual)
}

/// Compare explicit interpreter constraints when drafting a definition.
/// Bare versions are useful as local selectors but cannot supply a
/// manifest's missing comparison operator.
pub(super) fn draft_compatible(required: &str, locked: Option<&str>) -> Comparison {
    let mut common: Option<Range> = None;
    for value in std::iter::once(required).chain(locked) {
        if !value.starts_with(['=', '<', '>']) {
            return Comparison::Unresolved;
        }
        let Some(range) = range::parse(value) else {
            return Comparison::Unresolved;
        };
        common = Some(common.map_or(range, |other| range.intersection(other)));
    }
    if common.is_some_and(Range::is_empty) {
        Comparison::Conflict
    } else {
        Comparison::Overlap
    }
}

#[derive(Debug, Serialize)]
pub struct RuntimeCheck {
    pub runtime: String,
    pub constraints: Vec<Constraint>,
    pub result: Comparison,
    /// Local selectors inconsistent with at least one known requirement.
    pub mismatches: Vec<String>,
    #[serde(skip)]
    numeric: Option<Range>,
}

impl RuntimeCheck {
    /// Check an observed stable Python 3 patch release against all selected
    /// interpreter, manifest and lock constraints. Local selectors stay hints.
    pub fn accepts_python(&self, actual: &str) -> bool {
        actual.starts_with("3.")
            && actual.split('.').count() == 3
            && actual.bytes().all(|b| b == b'.' || b.is_ascii_digit())
            && self.overlaps(actual) == Some(true)
    }

    /// Ignore local hints when testing a tag against required Python versions.
    pub(super) fn overlaps(&self, requirement: &str) -> Option<bool> {
        let range = self.numeric?;
        if range.is_empty() {
            return None;
        }
        let overlap = !range.intersection(range::parse(requirement)?).is_empty();
        (self.result == Comparison::Overlap || !overlap).then_some(overlap)
    }
}

#[derive(Debug, Serialize)]
pub struct Constraint {
    pub component: String,
    pub file: String,
    pub requirement: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    Conflict,
    Overlap,
    Unresolved,
}

fn python(item: &Declaration) -> bool {
    item.kind == "runtime" && matches!(item.provider.as_deref(), Some("python" | "cpython"))
}

fn beside(path: &str) -> String {
    path.rsplit_once('/')
        .map_or_else(|| VERSION.to_owned(), |(dir, _)| format!("{dir}/{VERSION}"))
}

pub(super) fn selectors(source: &dyn Source, report: &mut Report) {
    let mut paths: BTreeSet<_> = report
        .manifests
        .iter()
        .filter(|m| m.path.rsplit('/').next() == Some("pyproject.toml"))
        .map(|m| beside(&m.path))
        .collect();
    if paths.is_empty() && report.python.is_empty() && !report.declarations.iter().any(python) {
        return;
    }
    paths.insert(VERSION.to_owned());
    let mut scope = match Scope::new(source, report) {
        Ok(scope) => scope,
        Err(reason) => {
            report.gap("selector_scope", Origin::start(".slingy"), reason);
            return;
        }
    };
    let mut remaining = 256 * 1024;
    for path in paths {
        let at = Origin::start(&path);
        match scope.read(&path, MAX_SELECTOR, &mut remaining) {
            Ok(None) => {}
            Ok(Some(text)) => {
                // Ignore comments and withhold raw lines. A selector could
                // contain a private path, a tool-specific alias or a URL.
                let mut lines = text
                    .lines()
                    .map(|line| line.split('#').next().unwrap_or_default().trim())
                    .filter(|line| !line.is_empty());
                if let Some(value) = lines.next()
                    && lines.next().is_none()
                    && value.len() <= 32
                    && value.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    && range::parse(value).is_some()
                {
                    report.python_versions.insert(path, value.into());
                } else {
                    report.gap(
                        "python_selector",
                        at,
                        "Expected one numeric Python version. The selector was left unresolved",
                    );
                }
            }
            Err(reason) => report.gap("python_selector", at, reason.message()),
        }
    }
}

#[derive(Default)]
struct Requirements {
    constraints: Vec<Constraint>,
    hints: BTreeSet<String>,
    incomplete: bool,
}

/// Call after task selection. An unrelated tool may have a completely different
/// interpreter, even when both declarations use the same Python provider.
pub(super) fn compare(report: &Report) -> Vec<RuntimeCheck> {
    let mut groups = BTreeMap::new();
    for item in report.declarations.iter().filter(|d| python(d)) {
        let mut group = Requirements::default();
        if let Some(version) = &item.version {
            group.constraints.push(Constraint {
                component: item.name.clone(),
                file: item.origin.file.clone(),
                requirement: version.clone(),
            });
        }
        groups.insert(item.name.as_str(), group);
    }
    let manifests: BTreeMap<_, _> = report.manifests.iter().map(|m| (&m.path, m)).collect();
    for item in &report.declarations {
        for edge in &item.references {
            let Some(group) = groups.get_mut(edge.name.as_str()) else {
                continue;
            };
            if item.kind == "task" && edge.relation == "run" {
                group.hints.insert(VERSION.to_owned());
            }
            if item.kind != "packages" || edge.relation != "into" {
                continue;
            }
            let Some(file) = item.files.iter().find(|f| f.role == "from") else {
                continue;
            };
            let Some(manifest) = manifests.get(&file.path) else {
                group.incomplete = true;
                continue;
            };
            if file.path.rsplit('/').next() != Some("pyproject.toml") {
                group.incomplete = true;
                continue;
            }
            let meta = &manifest.metadata;
            group.hints.insert(beside(&file.path));
            group.incomplete |= meta.dynamic_python_requirement;
            if let Some(version) = &meta.python_requirement {
                group.constraints.push(Constraint {
                    component: item.name.clone(),
                    file: file.path.clone(),
                    requirement: version.clone(),
                });
            }
            // An adjacent uv lock may have been discovered even when this
            // task uses a different package manager.
            if item.provider.as_deref() == Some("uv")
                && let (Some(path), Some(version)) = (&manifest.lock, &meta.lock_python_requirement)
            {
                group.constraints.push(Constraint {
                    component: item.name.clone(),
                    file: path.clone(),
                    requirement: version.clone(),
                });
            }
        }
    }
    groups
        .into_iter()
        .map(|(name, group)| group.compare(name, &report.python_versions))
        .collect()
}

impl Requirements {
    fn compare(self, name: &str, selectors: &BTreeMap<String, String>) -> RuntimeCheck {
        let mut common: Option<Range> = None;
        let mut unknown = self.incomplete;
        for constraint in &self.constraints {
            if let Some(range) = range::parse(&constraint.requirement) {
                common = Some(common.map_or(range, |current| current.intersection(range)));
            } else {
                unknown = true;
            }
        }
        let mut mismatches = vec![];
        let result = match common {
            Some(range) if range.is_empty() => Comparison::Conflict,
            Some(common) => {
                for path in self.hints {
                    if let Some(preferred) = selectors.get(&path).and_then(|s| range::parse(s))
                        && common.intersection(preferred).is_empty()
                    {
                        mismatches.push(path);
                    }
                }
                if unknown {
                    Comparison::Unresolved
                } else {
                    Comparison::Overlap
                }
            }
            None => Comparison::Unresolved,
        };
        RuntimeCheck {
            runtime: name.to_owned(),
            constraints: self.constraints,
            result,
            mismatches,
            numeric: common,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_releases_are_exact_even_when_minor_or_patch_is_omitted() {
        for (spec, actual, expected) in [
            ("==1", "1.0.0", true),
            ("==1.0.0", "1", true),
            (">1", "1", false),
            (">1.2", "1.2", false),
            (">1.2", "1.2.1", true),
            ("==1.2", "1.2.1", false),
            ("==1.2.*", "1.2", true),
            ("==1.2.*", "1.2.11", true),
            ("==1.2.*", "1.3", false),
            ("\t>= 1.9, <\t2.0 \t", "1.10", true),
            (">=1.9, <2.0", "2", false),
            (">=1.9, <=2.0", "2", true),
            (">=1.9, <=2.0", "2.0.1", false),
            (">=2,<2", "2", false),
            ("<0", "0", false),
        ] {
            assert!(valid_wheel_constraint(spec), "{spec}");
            assert_eq!(
                matches_wheel_constraint(spec, actual),
                Some(expected),
                "{spec} against {actual}"
            );
        }
    }

    #[test]
    fn unsupported_wheel_constraints_and_releases_remain_unknown() {
        for spec in [
            "",
            " ",
            " 1.2",
            "1.2.*",
            "(>=1)",
            "!=2",
            "~=1.2",
            "==1.*",
            ">=1.2.*",
            "==1.2.3.*",
            ">=1.2rc1",
            ">=1,2",
            ">=1,",
            ">=2,<2,!=3",
            ">=1\n",
            ">\r1",
            ">=\u{a0}1",
            "==01",
            "==1.2.3.4",
            "==4294967296",
            ">1.2.4294967295",
        ] {
            assert!(!valid_wheel_constraint(spec), "{spec:?}");
            assert_eq!(matches_wheel_constraint(spec, "1"), None, "{spec:?}");
        }
        for actual in [
            "",
            " 1",
            "1\t",
            "1..2",
            "01",
            "1.2.",
            "1.2.*",
            "==1",
            ">=1",
            "1.2rc1",
            "1.0+local",
            "1.2.3.4",
            "4294967296",
        ] {
            assert_eq!(matches_wheel_constraint(">=0", actual), None, "{actual:?}");
            assert_eq!(matches_wheel_constraint("<0", actual), None, "{actual:?}");
        }
    }

    fn compare(values: &[&str], selector: &str) -> RuntimeCheck {
        let mut group = Requirements::default();
        for value in values {
            group.constraints.push(Constraint {
                component: "py".into(),
                file: ".slingy".into(),
                requirement: (*value).into(),
            });
        }
        group.hints.insert(VERSION.to_owned());
        group.compare(
            "py",
            &BTreeMap::from([(VERSION.to_owned(), selector.into())]),
        )
    }

    #[test]
    fn incompatibility_requires_a_proven_empty_intersection() {
        let partial = compare(&[">=3.9", "!=3.12"], "3.12");
        assert_eq!(partial.result, Comparison::Unresolved);
        assert!(partial.mismatches.is_empty());
        let conflict = compare(&[">=3.9", "<3.12", ">=3.12"], "3.13");
        assert_eq!(conflict.result, Comparison::Conflict);
        assert!(conflict.mismatches.is_empty());
    }

    #[test]
    fn hints_cannot_turn_overlap_into_a_conflict() {
        let hint = compare(&[">=3.12", "<3.13"], "3.13");
        assert_eq!(hint.result, Comparison::Overlap);
        assert_eq!(hint.mismatches, [VERSION]);
        assert!(compare(&[">=3.12.1"], "3.12").mismatches.is_empty());
    }
}

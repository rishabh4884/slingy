//! Match absolute import names to the importing file's own package context.
//! A name match does not establish which distribution supplied a module.
use super::Import;
use crate::inspection::{Origin, Report};
use crate::native::{Dependency, LockIndex, Native, key};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

// One large lock can be shared across many files and workspace members.
const MAX_MATCHES: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageMatch {
    DeclaredName,
    LockOnly,
    Local,
    PossibleShadow,
    NoNameMatch,
}

#[derive(Debug, Serialize)]
pub struct PackageEvidence {
    pub kind: PackageMatch,
    pub project_name: bool,
    pub declarations: Vec<PackageDeclaration>,
    pub locked: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct PackageDeclaration {
    pub name: String,
    pub group: String,
    pub requirement: Option<String>,
}

#[derive(Default)]
struct Scope<'a> {
    project: Option<String>,
    declarations: BTreeMap<String, Vec<&'a Dependency>>,
    lock: Option<&'a LockIndex>,
}

impl<'a> Scope<'a> {
    fn new(metadata: &'a Native, lock: Option<&'a LockIndex>) -> Self {
        let mut declarations = BTreeMap::<_, Vec<_>>::new();
        for dep in &metadata.dependencies {
            declarations
                .entry(key(&dep.name, true))
                .or_default()
                .push(dep);
        }
        Self {
            project: metadata.name.as_deref().map(|name| key(name, true)),
            declarations,
            lock,
        }
    }

    fn evidence(&self, name: &str, local: bool, remaining: &mut usize) -> Option<PackageEvidence> {
        // Internal separators can differ between import and distribution
        // names. Never turn e.g. _helper into a match for helper.
        let normalized = (!name.starts_with('_') && !name.ends_with('_')).then(|| key(name, true));
        let project_name = normalized.is_some() && normalized == self.project;
        let declarations = normalized
            .as_ref()
            .and_then(|k| self.declarations.get(k))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let versions = normalized
            .as_ref()
            .and_then(|_| self.lock?.python_versions(name));
        let count = declarations.len() + versions.map_or(0, BTreeSet::len);
        *remaining = remaining.checked_sub(count)?;

        // Workspace locks commonly contain the project itself. A local import
        // of that name alone does not suggest a missing dependency or shadow.
        let kind = if local && count > 0 && !project_name {
            PackageMatch::PossibleShadow
        } else if local {
            PackageMatch::Local
        } else if project_name || !declarations.is_empty() {
            PackageMatch::DeclaredName
        } else if versions.is_some() {
            PackageMatch::LockOnly
        } else {
            PackageMatch::NoNameMatch
        };
        Some(PackageEvidence {
            kind,
            project_name,
            declarations: declarations
                .iter()
                .map(|dep| PackageDeclaration {
                    name: dep.name.clone(),
                    group: dep.group.clone(),
                    requirement: dep.requirement.clone(),
                })
                .collect(),
            locked: versions.into_iter().flatten().cloned().collect(),
        })
    }
}

// Prefer the first occurrence with local evidence for the diagnostic. Different
// submodules of the same top-level name can have different local candidates.
fn roots(imports: &[Import]) -> BTreeMap<&str, &Import> {
    let mut roots = BTreeMap::new();
    for import in imports {
        let Some(module) = &import.module else {
            continue;
        };
        let Some(name) = module.split('.').next().filter(|name| !name.is_empty()) else {
            continue;
        };
        let first = roots.entry(name).or_insert(import);
        if first.local.is_empty() && !import.local.is_empty() {
            *first = import;
        }
    }
    roots
}

pub(crate) fn connect(report: &mut Report, locks: Option<&BTreeMap<String, Option<LockIndex>>>) {
    let mut scopes = BTreeMap::new();
    for manifest in &report.manifests {
        if manifest.path.rsplit('/').next() != Some("pyproject.toml") {
            continue;
        }
        let index = manifest
            .lock
            .as_ref()
            .and_then(|path| locks?.get(path)?.as_ref());
        scopes.insert(&manifest.path, Scope::new(&manifest.metadata, index));
    }

    let empty = Scope::default();
    let mut remaining = MAX_MATCHES;
    let mut gaps = Vec::new();
    let mut limited = false;
    for file in &mut report.python {
        let scope = file
            .manifest
            .as_ref()
            .and_then(|path| scopes.get(path))
            .unwrap_or(&empty);
        for (name, import) in roots(&file.imports) {
            let at = || Origin {
                file: file.path.clone(),
                line: import.line,
                column: import.column,
            };
            let Some(evidence) = scope.evidence(name, !import.local.is_empty(), &mut remaining)
            else {
                if !limited {
                    gaps.push((
                        "python_package_limit",
                        at(),
                        "Some Python package matches exceeded the inspection budget".into(),
                    ));
                    limited = true;
                }
                continue;
            };
            match evidence.kind {
                PackageMatch::PossibleShadow => gaps.push((
                    "possible_shadow",
                    at(),
                    format!(
                        "Local code may shadow a package for {name}. The loaded module is unknown"
                    ),
                )),
                PackageMatch::LockOnly => gaps.push((
                    "lock_only",
                    at(),
                    format!("{name} matches the lock but no direct declaration in this manifest"),
                )),
                _ => {}
            }
            file.packages.insert(name.to_owned(), evidence);
        }
    }
    for (code, origin, message) in gaps {
        report.gap(code, origin, message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{inspect_with_lock, parse_lock};

    #[test]
    fn groups_share_lock_evidence_and_only_complete_matches_spend_the_budget() {
        let lock = parse_lock(
            "pyproject.toml",
            r#"
            package = [{name="sample-lib",version="1.0"}, {name="sample-lib",version="2.0"}]
        "#,
        )
        .unwrap();
        let metadata = inspect_with_lock(
            "pyproject.toml",
            r#"
            project.dependencies = ["Sample.Lib>=1"]
            dependency-groups.dev = ["sample-lib==2"]
        "#,
            Some(&lock),
        )
        .unwrap();
        let scope = Scope::new(&metadata, Some(&lock));
        let mut remaining = 7;
        let hit = scope.evidence("sample__lib", true, &mut remaining).unwrap();
        assert_eq!(hit.kind, PackageMatch::PossibleShadow);
        assert_eq!(hit.declarations.len(), 2);
        assert_eq!(hit.declarations[0].name, "Sample.Lib");
        assert_eq!(hit.declarations[1].group, "dependency-groups.dev");
        assert_eq!(hit.declarations[1].requirement.as_deref(), Some("==2"));
        assert_eq!(hit.locked, ["1.0", "2.0"]);
        assert!(
            scope
                .evidence("sample_lib", false, &mut remaining)
                .is_none()
        );
        assert_eq!(remaining, 3);
        for name in ["_sample_lib", "sample_lib_"] {
            let miss = scope.evidence(name, false, &mut remaining).unwrap();
            assert_eq!(miss.kind, PackageMatch::NoNameMatch);
            assert!(miss.locked.is_empty() && miss.declarations.is_empty());
        }
    }

    #[test]
    fn a_shared_lock_does_not_merge_workspace_manifest_scopes() {
        let lock = parse_lock(
            "pyproject.toml",
            r#"
            package = [{name="my-lib",version="1.0"}, {name="helper",version="3"}]
        "#,
        )
        .unwrap();
        let first = inspect_with_lock(
            "pyproject.toml",
            r#"
            project.name = "My.Lib"
            project.dependencies = ["helper"]
        "#,
            Some(&lock),
        )
        .unwrap();
        let other = Native::default();
        let a = Scope::new(&first, Some(&lock));
        let b = Scope::new(&other, Some(&lock));
        let mut remaining = MAX_MATCHES;
        let own = a.evidence("my_lib", true, &mut remaining).unwrap();
        assert_eq!(own.kind, PackageMatch::Local);
        assert!(own.project_name);
        assert_eq!(own.locked, ["1.0"]);
        assert_eq!(
            a.evidence("my_lib", false, &mut remaining).unwrap().kind,
            PackageMatch::DeclaredName
        );
        assert_eq!(
            a.evidence("helper", false, &mut remaining).unwrap().kind,
            PackageMatch::DeclaredName
        );
        assert_eq!(
            b.evidence("helper", false, &mut remaining).unwrap().kind,
            PackageMatch::LockOnly
        );
    }
}

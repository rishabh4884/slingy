//! Select only invocations the local Python worker can represent in full.
//! The caller must still obtain consent, check the actual interpreter, stage
//! selected bytes and enforce the worker's protections.
use super::{Declaration, Entry, Plan, Report, Request, Source, WheelKey, review_task};
use crate::native::{LinkStatus, SourceKind, key, python_module};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub struct PythonRun {
    pub script: String,
    pub input: Option<String>,
    pub input_env: Option<String>,
    pub version: String,
    /// Absolute module names from this script, including conditional and
    /// deferred imports. No claim that execution reached those statements.
    pub import_modules: Vec<String>,
    // Script positions from the same reviewed syntax tree as the names.
    // Retain only indices, never the imported member or alias text.
    import_sites: Vec<(usize, usize)>,
    /// Ordered by one-based package position in the selected lock.
    pub wheels: Vec<PythonWheel>,
}

pub struct PythonWheel {
    pub packages: String,
    pub row: usize,
    pub wheel: usize,
    /// The project names this distribution in its ordinary dependencies.
    pub direct: bool,
    /// Distinct immediate parents, in one-based lock order. A distribution
    /// can be both directly requested and required by another package.
    pub required_by: Vec<usize>,
}

impl PythonWheel {
    pub fn key(&self) -> WheelKey<'_> {
        WheelKey {
            packages: &self.packages,
            row: self.row,
            wheel: self.wheel,
        }
    }
}

impl PythonRun {
    /// Is this a reviewed import of the module or one of its children?
    /// A worker-supplied line must match the selected source before display.
    pub fn imports_at(&self, module: &str, line: usize) -> bool {
        self.import_sites.iter().any(|&(row, index)| {
            row == line
                && self.import_modules.get(index).is_some_and(|name| {
                    name == module
                        || name
                            .strip_prefix(module)
                            .is_some_and(|s| s.starts_with('.'))
                })
        })
    }

    pub fn keys(&self) -> Vec<WheelKey<'_>> {
        self.wheels.iter().map(PythonWheel::key).collect()
    }
}

impl fmt::Debug for PythonRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PythonRun [private]")
    }
}

impl fmt::Debug for PythonWheel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PythonWheel [private]")
    }
}

/// An input path may never replace a worker or interpreter control variable.
/// Use the same test at planning time and at the process boundary.
pub fn valid_input_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.as_bytes()[0].is_ascii_digit()
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
        && !matches!(
            name,
            "PATH"
                | "HOME"
                | "SHELL"
                | "PWD"
                | "TEMP"
                | "ENV"
                | "BASH_ENV"
                | "IFS"
                | "LANG"
                | "TZ"
                | "TERM"
                | "USER"
                | "LOGNAME"
                | "VIRTUAL_ENV"
        )
        && !["LD_", "DYLD_", "PYTHON", "TMP", "LC_", "XDG_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// Return private launch details from the very same read as the plan.
/// Input contents are never read by this operation.
pub fn python_run(
    source: &dyn Source,
    request: Request<'_>,
    os: &str,
    arch: &str,
) -> Result<(Plan, PythonRun), &'static str> {
    let mut script = None;
    let mut input_env = None;
    let (report, plan) = review_task(source, request, |docs, selection| {
        script = docs.script_only(&selection.task).map(str::to_owned);
        if let Some(case) = &selection.case {
            input_env = docs.launch_names(case).next().map(str::to_owned);
        }
    })
    .map_err(|_| "Choose one task, input case and target with slingy plan")?;
    let plan = plan.ok_or("Resolve the definition errors in slingy plan first")?;
    let script = script.ok_or("Run requires a single .py script without flags or arguments")?;
    if plan.verification.is_empty()
        || plan
            .verification
            .iter()
            .any(|v| v.stdout_metric().is_none())
    {
        return Err(
            "Run requires one or more checks, all measuring stdout.bytes, stdout.lines or stdout.number",
        );
    }
    let [runtime] = plan.python_runtimes.as_slice() else {
        return Err("Run requires one CPython runtime");
    };
    if runtime.overlaps("3") != Some(true) {
        return Err("Run requires supported and compatible Python 3 constraints");
    }
    let mut input = None;
    let mut packages = None;
    for item in &report.declarations {
        match item.kind.as_str() {
            "task" | "check" | "runtime"
                if item.kind != "runtime" || item.name == runtime.runtime => {}
            "input" => {
                let [file] = item.files.as_slice() else {
                    return Err("Run requires a project file for the selected input");
                };
                if !input_env.as_deref().is_some_and(valid_input_name) {
                    return Err("Use an uppercase, unreserved environment name for the input");
                }
                if !file.present || !matches!(source.probe(&file.path), Ok(Some(Entry::File))) {
                    return Err("Run requires an available regular file for the selected input");
                }
                input = Some(file.path.clone());
            }
            "target" => {
                if item.abi.is_some()
                    || item.target.as_deref().and_then(|v| v.split_once('/')) != Some((os, arch))
                {
                    return Err(
                        "Select a target matching this host OS and architecture without an ABI override",
                    );
                }
            }
            "packages" if packages.is_none() => packages = Some(item),
            _ => {
                return Err(
                    "Run supports only one Python runtime, one optional package set and one optional input",
                );
            }
        }
    }
    let [file] = report.python.as_slice() else {
        return Err("Run requires one readable script without additional project modules");
    };
    if file.path != script
        || !file.entry_point
        || !file.tools.is_empty()
        || file
            .imports
            .iter()
            .any(|i| i.module.is_none() || !i.local.is_empty())
    {
        return Err(
            "Run requires one script without local imports, dynamic imports or subprocesses",
        );
    }
    if plan.generation_evidence().is_none() || !report.diagnostics.is_empty() {
        return Err("Resolve the blockers and incomplete observations in slingy plan first");
    }
    let wheels = match packages {
        Some(packages) => select_wheels(&report, &plan, packages)?,
        None => Vec::new(),
    };
    let mut import_modules: Vec<_> = file
        .imports
        .iter()
        .filter_map(|import| import.module.as_ref())
        .filter(|module| python_module(module))
        .cloned()
        .collect();
    import_modules.sort_unstable();
    import_modules.dedup();
    let import_sites = file
        .imports
        .iter()
        .filter_map(|import| {
            let index = import_modules.binary_search(import.module.as_ref()?).ok()?;
            Some((import.line, index))
        })
        .collect();
    let version = runtime.constraints[0].requirement.clone();
    Ok((
        plan,
        PythonRun {
            script,
            input,
            input_env,
            import_modules,
            import_sites,
            version,
            wheels,
        },
    ))
}

struct Needed<'a> {
    version: &'a str,
    direct: bool,
    row: Option<usize>,
    parents: BTreeSet<usize>,
}

fn select_wheels(
    report: &Report,
    plan: &Plan,
    packages: &Declaration,
) -> Result<Vec<PythonWheel>, &'static str> {
    const LOCK: &str =
        "Run requires one uv package set with an explicit pyproject.toml and uv.lock";
    const SIMPLE: &str =
        "Run requires unconditional Python dependencies with unambiguous locked versions";
    const LINK: &str = "A dependency link is missing, ambiguous or conditional. Review the lock paths with slingy plan";
    const CONFLICT: &str = "Dependency paths select different builds of the same package. Review the lock paths with slingy plan";
    const WHEEL: &str =
        "Each dependency needs exactly one py3-none-any wheel with a locked size and SHA-256";
    let [manifest] = report.manifests.as_slice() else {
        return Err(LOCK);
    };
    if packages.provider.as_deref() != Some("uv")
        || !packages
            .files
            .iter()
            .any(|f| f.role == "locked by" && Some(&f.path) == manifest.lock.as_ref())
    {
        return Err(LOCK);
    }
    let meta = &manifest.metadata;
    if meta.workspace_declared
        || meta.manager_ambiguous
        || meta.dynamic_dependencies
        || meta.indirect_selection
        || meta.dependencies.is_empty()
        || meta
            .lock_sources
            .iter()
            .any(|s| !matches!(s.kind, SourceKind::RemoteIndex | SourceKind::LocalIndex))
    {
        return Err(SIMPLE);
    }
    let mut expected = BTreeMap::new();
    for dep in &meta.dependencies {
        let [version] = dep.locked.as_slice() else {
            return Err(SIMPLE);
        };
        let needed = Needed {
            version,
            direct: true,
            row: None,
            parents: BTreeSet::new(),
        };
        if dep.group != "project.dependencies"
            || dep.local_source
            || dep
                .requirement
                .as_deref()
                .is_some_and(|v| v.strip_prefix("==").map(str::trim) != Some(version))
            || expected.insert(key(&dep.name, true), needed).is_some()
        {
            return Err(SIMPLE);
        }
    }
    // Graph::trace already walked every reachable row once. Check *all*
    // incoming links here, including repeat visits and back edges. A good
    // path to a wheel cannot make a conditional or conflicting path safe.
    for link in &meta.lock_links {
        if link.status != LinkStatus::Candidate || link.marker || link.extra || link.source {
            return Err(LINK);
        }
        let (Some(row), Some(version)) = (link.row, link.version.as_deref()) else {
            return Err(LINK);
        };
        let needed = expected
            .entry(key(&link.name, true))
            .or_insert_with(|| Needed {
                version,
                direct: false,
                row: Some(row),
                parents: BTreeSet::new(),
            });
        if needed.version != version || needed.row.is_some_and(|r| r != row) {
            return Err(CONFLICT);
        }
        needed.row = Some(row);
        needed.parents.insert(link.from.row);
    }
    let mut selected = Vec::new();
    for row in &plan.wheel_reviews {
        let needed = expected.remove(&key(&row.name, true)).ok_or(WHEEL)?;
        let [candidate] = row.candidates.as_slice() else {
            return Err(WHEEL);
        };
        if row.total != 1
            || !candidate.has_pin()
            || !candidate.identity.matches_tag("py3-none-any", None)
            || needed.version != row.version
            || needed.row.is_some_and(|position| position != row.row)
        {
            return Err(WHEEL);
        }
        selected.push(PythonWheel {
            packages: row.packages.clone(),
            row: row.row,
            wheel: candidate.wheel,
            direct: needed.direct,
            required_by: needed.parents.into_iter().collect(),
        });
    }
    if !expected.is_empty() {
        return Err(WHEEL);
    }
    Ok(selected)
}

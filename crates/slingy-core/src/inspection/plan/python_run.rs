//! Select only invocations the local Python worker can represent in full.
//! The caller must still obtain consent, check the actual interpreter, stage
//! selected bytes and enforce the worker's protections.
use super::{
    Candidate, Declaration, Entry, Plan, Report, Request, Source, WheelKey, WheelReview,
    review_task,
};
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
    /// Like [python_run], with the original one-based package and wheel
    /// positions shown by `slingy plan` when a lock entry prevents selection.
    /// A failed selection has no complete run preview to number.
    pub fn review(
        source: &dyn Source,
        request: Request<'_>,
        os: &str,
        arch: &str,
    ) -> Result<(Plan, Self), String> {
        select(source, request, os, arch).map_err(RunIssue::message)
    }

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
    select(source, request, os, arch).map_err(|issue| issue.reason)
}

// Keep diagnostics independent of private package names, version strings,
// filenames, locators and hashes. Only positions can come from the lock.
struct RunIssue {
    reason: &'static str,
    position: Option<Position>,
}

enum Position {
    Dependency(usize),
    Package(usize),
    Wheel(usize, usize),
}

impl RunIssue {
    fn message(self) -> String {
        let position = match self.position {
            Some(Position::Dependency(i)) => format!("Entry #{i} in project.dependencies"),
            Some(Position::Package(row)) => format!("Lock package #{row}"),
            Some(Position::Wheel(row, wheel)) => format!("Lock package #{row}, wheel #{wheel}"),
            None => return self.reason.to_owned(),
        };
        format!(
            "{position}   ·   {} Inspect the dependency with slingy plan.",
            self.reason
        )
    }
}

impl From<&'static str> for RunIssue {
    fn from(reason: &'static str) -> Self {
        Self {
            reason,
            position: None,
        }
    }
}

fn select(
    source: &dyn Source,
    request: Request<'_>,
    os: &str,
    arch: &str,
) -> Result<(Plan, PythonRun), RunIssue> {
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
            "Run requires one or more checks, all measuring stdout.bytes, stdout.lines or stdout.number".into(),
        );
    }
    let [runtime] = plan.python_runtimes.as_slice() else {
        return Err("Run requires one CPython runtime".into());
    };
    if runtime.overlaps("3") != Some(true) {
        return Err("Run requires supported and compatible Python 3 constraints".into());
    }
    let mut input = None;
    let mut packages = None;
    for item in &report.declarations {
        match item.kind.as_str() {
            "task" | "check" | "runtime"
                if item.kind != "runtime" || item.name == runtime.runtime => {}
            "input" => {
                let [file] = item.files.as_slice() else {
                    return Err("Run requires a project file for the selected input".into());
                };
                if !input_env.as_deref().is_some_and(valid_input_name) {
                    return Err(
                        "Use an uppercase, unreserved environment name for the input".into(),
                    );
                }
                if !file.present || !matches!(source.probe(&file.path), Ok(Some(Entry::File))) {
                    return Err(
                        "Run requires an available regular file for the selected input".into(),
                    );
                }
                input = Some(file.path.clone());
            }
            "target" => {
                if item.abi.is_some()
                    || item.target.as_deref().and_then(|v| v.split_once('/')) != Some((os, arch))
                {
                    return Err(
                        "Select a target matching this host OS and architecture without an ABI override".into(),
                    );
                }
            }
            "packages" if packages.is_none() => packages = Some(item),
            _ => {
                return Err(
                    "Run supports only one Python runtime, one optional package set and one optional input".into(),
                );
            }
        }
    }
    let [file] = report.python.as_slice() else {
        return Err("Run requires one readable script without additional project modules".into());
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
            "Run requires one script without local imports, dynamic imports or subprocesses".into(),
        );
    }
    if plan.generation_evidence().is_none() || !report.diagnostics.is_empty() {
        return Err("Resolve the blockers and incomplete observations in slingy plan first".into());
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
    direct: Option<usize>,
    row: Option<usize>,
    parents: BTreeSet<usize>,
}

fn select_wheels(
    report: &Report,
    plan: &Plan,
    packages: &Declaration,
) -> Result<Vec<PythonWheel>, RunIssue> {
    const LOCK: &str =
        "Run requires one uv package set with an explicit pyproject.toml and uv.lock";
    const SIMPLE: &str =
        "Run requires unconditional Python dependencies with unambiguous locked versions";
    const LINK: &str = "A dependency link is missing, ambiguous or conditional. Review the lock paths with slingy plan";
    const CONFLICT: &str = "Dependency paths select different builds of the same package. Review the lock paths with slingy plan";
    let [manifest] = report.manifests.as_slice() else {
        return Err(LOCK.into());
    };
    if packages.provider.as_deref() != Some("uv")
        || !packages
            .files
            .iter()
            .any(|f| f.role == "locked by" && Some(&f.path) == manifest.lock.as_ref())
    {
        return Err(LOCK.into());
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
        return Err(SIMPLE.into());
    }
    let mut expected = BTreeMap::new();
    for (index, dep) in meta.dependencies.iter().enumerate() {
        let [version] = dep.locked.as_slice() else {
            return Err(SIMPLE.into());
        };
        let needed = Needed {
            version,
            direct: Some(index + 1),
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
            return Err(SIMPLE.into());
        }
    }
    // Graph::trace already walked every reachable row once. Check *all*
    // incoming links here, including repeat visits and back edges. A good
    // path to a wheel cannot make a conditional or conflicting path safe.
    for link in &meta.lock_links {
        if link.status != LinkStatus::Candidate || link.marker || link.extra || link.source {
            return Err(LINK.into());
        }
        let (Some(row), Some(version)) = (link.row, link.version.as_deref()) else {
            return Err(LINK.into());
        };
        let needed = expected
            .entry(key(&link.name, true))
            .or_insert_with(|| Needed {
                version,
                direct: None,
                row: Some(row),
                parents: BTreeSet::new(),
            });
        if needed.version != version || needed.row.is_some_and(|r| r != row) {
            return Err(CONFLICT.into());
        }
        needed.row = Some(row);
        needed.parents.insert(link.from.row);
    }
    let mut selected = Vec::new();
    for row in &plan.wheel_reviews {
        let needed = expected
            .remove(&key(&row.name, true))
            .filter(|needed| {
                needed.version == row.version && needed.row.is_none_or(|position| position == row.row)
            })
            .ok_or(RunIssue {
                reason: "The release does not match the selected dependency. Check the locked version and dependency links.",
                position: Some(Position::Package(row.row)),
            })?;
        let candidate = select_wheel(row)?;
        selected.push(PythonWheel {
            packages: row.packages.clone(),
            row: row.row,
            wheel: candidate.wheel,
            direct: needed.direct.is_some(),
            required_by: needed.parents.into_iter().collect(),
        });
    }
    // A release without any recorded artifacts is absent from wheel_reviews.
    // A transitive link still identifies its row. Direct dependencies alone
    // provide no such number, so never guess one from the manifest order.
    if let Some(needed) = expected.values().next() {
        return Err(RunIssue {
            reason: "No wheel was recorded for this dependency. Run requires one py3-none-any wheel.",
            position: needed
                .row
                .map(Position::Package)
                .or_else(|| needed.direct.map(Position::Dependency)),
        });
    }
    Ok(selected)
}

fn select_wheel(row: &WheelReview) -> Result<&Candidate, RunIssue> {
    let issue = |wheel, reason| RunIssue {
        position: Some(match wheel {
            Some(number) => Position::Wheel(row.row, number),
            None => Position::Package(row.row),
        }),
        reason,
    };
    // Count all records, including ones screening could not classify. One
    // surviving candidate does not establish that the lock lists only one.
    if row.total == 0 {
        return Err(issue(
            None,
            "Only a source archive is listed. Run requires a py3-none-any wheel.",
        ));
    }
    if row.total > 1 {
        return Err(issue(
            None,
            "The lock lists multiple wheel entries. Run requires exactly one wheel entry, tagged py3-none-any.",
        ));
    }
    let [file] = row.candidates.as_slice() else {
        let reason = if row.platform_mismatch != 0 {
            "The wheel targets another platform. Run requires a py3-none-any wheel."
        } else if row.python_mismatch != 0 {
            "The wheel does not match the selected Python. Run requires a py3-none-any wheel."
        } else {
            "Slingy could not identify a usable wheel. Check the release and filename for a py3-none-any wheel."
        };
        return Err(issue(None, reason));
    };
    if !file.identity.matches_tag("py3-none-any", None) {
        return Err(issue(
            Some(file.wheel),
            "Run requires the exact py3-none-any tag without a build number.",
        ));
    }
    if !file.has_pin() {
        let reason = match (file.bytes, file.sha256) {
            (None | Some(0), false) => {
                "The lock needs a positive size and a valid SHA-256 digest for this wheel."
            }
            (_, false) => "The lock needs a valid SHA-256 digest for this wheel.",
            (Some(0), true) => {
                "The locked size is zero. Check the wheel's size against a trusted source."
            }
            (None, true) => "The lock needs a positive size in bytes for this wheel.",
            _ => "The wheel evidence is inconsistent. Check the locked size and SHA-256 digest.",
        };
        return Err(issue(Some(file.wheel), reason));
    }
    Ok(file)
}

//! A task review is a projection of one definition and its local evidence.
//! It confers no authority to provision an environment or launch a process.
mod access;
mod capabilities;
mod choice;
mod estimates;
mod observations;
mod providers;
mod python_run;
mod requirements;
mod select;
mod verification;
mod wheels;
pub use crate::native::wheel::WheelIdentity;
pub use access::{Access, Basis, Stage};
pub use capabilities::{Capability, CapabilityKind, Requirement};
pub use choice::{WheelChoiceError, WheelKey, WheelStorageEntry};
pub use estimates::{WheelEstimate, WheelPins};
pub use observations::{Area, InputComparison};
pub use providers::{ManagerReview, PackageMetadata, Provider, ProviderRole};
pub use python_run::{PythonRun, PythonWheel, python_run, valid_input_name};
pub use requirements::{RequirementIssue, WheelRequirements};
pub use verification::{CheckOutcome, Measurement, Verification};
pub use wheels::{Candidate, WheelReview};

use super::{
    Comparison, Declaration, Entry, Pass, Report, RuntimeCheck, Source, graph, manifests, python,
    runtime,
};
use select::Selection;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Default, Debug, Clone, Copy)]
pub struct Request<'a> {
    pub task: Option<&'a str>,
    pub case: Option<&'a str>,
    pub target: Option<&'a str>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Readiness {
    Blocked,
    ReviewRequired,
}

#[derive(Debug, Serialize)]
pub struct Plan {
    pub task: String,
    pub case: Option<String>,
    pub target: Option<String>,
    pub checks: Vec<String>,
    pub verification: Vec<Verification>,
    pub readiness: Readiness,
    pub blockers: Vec<Blocker>,
    pub review: Vec<Review>,
    /// Task-scoped requirements. No provider has been launched or installed.
    pub providers: Vec<Provider>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub manager_reviews: Vec<ManagerReview>,
    /// Selected hardware and tool capabilities. Nothing has been probed.
    pub capabilities: Vec<Capability>,
    /// Hypothetical operations only. No access has been granted.
    pub access: Vec<Access>,
    pub python_runtimes: Vec<RuntimeCheck>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub wheel_reviews: Vec<WheelReview>,
    /// The screening budget ran out before every release could be reviewed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wheel_review_limited: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub wheel_estimates: Vec<WheelEstimate>,
    /// Coverage of screened wheels by lock evidence. No local storage
    /// or artifact has been opened, and no particular build is selected.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub wheel_pins: Vec<WheelPins>,
    #[serde(skip)]
    observations: super::observations::Observations<Area>,
    #[serde(skip)]
    wheel_evidence: choice::Evidence,
    #[serde(skip)]
    generation_checks: Option<verification::Evidence>,
}

#[derive(Debug, Serialize)]
pub struct Blocker {
    pub code: &'static str,
    pub component: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicts_with: Option<String>,
    pub path: Option<String>,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct Review {
    pub kind: &'static str,
    pub components: Vec<String>,
    pub detail: &'static str,
}

/// Invalid definitions yield diagnostics without a plan. Invalid selectors
/// return a context error. A successfully reviewed task can still be blocked.
pub fn plan(source: &dyn Source, request: Request<'_>) -> Result<(Report, Option<Plan>), String> {
    review_task(source, request, |_, _| {})
}

// Only an explicit run request retains a script path and input binding.
// Obtain these before consuming the same graph used to plan the task.
fn review_task(
    source: &dyn Source,
    request: Request<'_>,
    capture: impl FnOnce(&graph::Documents, &Selection),
) -> Result<(Report, Option<Plan>), String> {
    let mut report = Report::default();
    let mut observed = super::observations::Observer::new(source, Area::Definitions);
    let mut docs = graph::analyze(&observed, &mut report, Pass::Plan);
    if !report.is_valid() {
        // The graph did not resolve and no file statuses have been checked.
        report.declarations.clear();
        return Ok((report, None));
    }
    let selection = select::select(&report.declarations, request)?;
    capture(&docs, &selection);
    let verification = verification::selected(&mut docs, &selection.checks);
    let mut blockers = scope(observed.stage(Area::Paths), &mut report, &selection);
    check_names(&docs, &report.declarations, &selection, &mut blockers);
    let locks = manifests::discover(observed.stage(Area::Manifests), &mut report, Pass::Plan);
    let (providers, manager_reviews) = providers::inventory(&report, &docs);
    if report.is_valid() {
        let source = observed.stage(Area::Python);
        let tasks = docs.python_tasks(Some(&selection.task));
        for task in &tasks {
            if let graph::PythonEntry::Script(path) = &task.entry
                && matches!(source.probe(path), Ok(None))
            {
                // Keep a missing argument private. A module passed to -m,
                // in contrast, could still be supplied by an installation.
                blockers.push(Blocker {
                    code: "missing_script",
                    component: task.task.clone(),
                    conflicts_with: None,
                    path: None,
                    reason: "The Python script named by this task is missing".into(),
                });
            }
        }
        // A plan follows one entry point. Another runtime in the same task
        // may use uv with this very manifest without supplying these imports.
        let import_locks = matches!(tasks.as_slice(), [task] if task.uses_uv).then_some(&locks);
        python::discover(source, &mut report, tasks, Pass::Plan);
        python::connect(&mut report, import_locks);
        runtime::selectors(observed.stage(Area::Preferences), &mut report);
    }
    report
        .declarations
        .retain(|d| selection.active.contains(&d.name));
    if !report.is_valid() {
        return Ok((report, None));
    }
    let python_runtimes = runtime::compare(&report);
    let screening = wheels::review(&mut report, &locks, &python_runtimes);
    let wheel_reviews = screening.rows;
    for check in &python_runtimes {
        if check.result == Comparison::Conflict {
            blockers.push(Blocker {
                code: "runtime_conflict",
                component: check.runtime.clone(),
                conflicts_with: None,
                path: None,
                reason: "No stable numeric Python version satisfies these requirements together"
                    .into(),
            });
        }
    }
    let readiness = if blockers.is_empty() {
        Readiness::ReviewRequired
    } else {
        Readiness::Blocked
    };
    let capabilities = capabilities::inventory(&mut report, &selection.task);
    let review = review(&report.declarations, &selection, &capabilities);
    let access = access::inventory(&report, &selection, &capabilities);
    let wheel_evidence = choice::Evidence::capture(
        &selection.task,
        selection.case.as_deref(),
        selection.target.as_deref(),
        &readiness,
        &wheel_reviews,
    );
    let generation_checks =
        (!screening.limited).then(|| verification::Evidence::capture(&verification));
    let plan = Plan {
        observations: observations::finish(observed, &selection),
        task: selection.task,
        case: selection.case,
        target: selection.target,
        checks: selection.checks,
        verification,
        readiness,
        blockers,
        review,
        providers,
        manager_reviews,
        capabilities,
        access,
        python_runtimes,
        wheel_estimates: estimates::summarize(&wheel_reviews),
        wheel_pins: estimates::pins(&wheel_reviews),
        wheel_review_limited: screening.limited,
        wheel_evidence,
        generation_checks,
        wheel_reviews,
    };
    Ok((report, Some(plan)))
}

fn scope(source: &dyn Source, report: &mut Report, selection: &Selection) -> Vec<Blocker> {
    // Inactive inputs still protect data from both discovery passes. Remove
    // them from the projection only after all source reads are complete.
    report
        .declarations
        .retain(|d| d.kind == "input" || selection.active.contains(&d.name));
    let mut blockers = vec![];
    for item in &mut report.declarations {
        if !selection.active.contains(&item.name) {
            continue;
        }
        item.referenced_by_tasks
            .retain(|name| name == &selection.task);
        item.references
            .retain(|edge| selection.active.contains(&edge.name));
        for file in &mut item.files {
            let reason = match source.probe(&file.path) {
                Ok(Some(kind)) if kind == Entry::File || item.kind == "input" => {
                    file.present = true;
                    continue;
                }
                Ok(Some(_)) => "Expected a regular file".to_owned(),
                Ok(None) => "The selected task requires a missing path".to_owned(),
                Err(reason) => reason,
            };
            blockers.push(Blocker {
                code: "unavailable_path",
                component: item.name.clone(),
                conflicts_with: None,
                path: Some(file.path.clone()),
                reason,
            });
        }
    }
    blockers
}

// Check only names that would coexist in the selected task. An unused input
// may intentionally expose the same name as the chosen case. Runtime provider
// labels do not necessarily identify executable names in the task's PATH.
fn check_names(
    docs: &graph::Documents,
    items: &[Declaration],
    selection: &Selection,
    blockers: &mut Vec<Blocker>,
) {
    let mut variables = BTreeMap::new();
    let mut tools = BTreeMap::new();
    for item in items.iter().filter(|d| selection.active.contains(&d.name)) {
        let tool = item.kind == "tool";
        let owners = if tool { &mut tools } else { &mut variables };
        let mut invalid = false;
        for name in docs.launch_names(&item.name) {
            if !tool && name.contains('=') {
                if !invalid {
                    blockers.push(Blocker {
                        code: "invalid_launch_name",
                        component: item.name.clone(),
                        conflicts_with: None,
                        path: None,
                        reason: "An environment variable name contains an equals sign".into(),
                    });
                    invalid = true;
                }
                continue;
            }
            let owner = owners.entry(name).or_insert(item.name.as_str());
            if *owner != item.name {
                let (code, subject) = if tool {
                    ("executable_collision", "executable")
                } else {
                    ("variable_collision", "environment variable")
                };
                blockers.push(Blocker {
                    code,
                    component: item.name.clone(),
                    conflicts_with: Some((*owner).to_owned()),
                    path: None,
                    reason: format!(
                        "Also provides the {subject} named by @{owner}. Choose one owner"
                    ),
                });
            }
        }
    }
}

fn review(
    items: &[Declaration],
    selection: &Selection,
    capabilities: &[Capability],
) -> Vec<Review> {
    let mut groups = BTreeMap::<&str, Vec<String>>::new();
    for item in items {
        let group = match item.kind.as_str() {
            "input" if item.private => "private_input",
            "hardware" => continue,
            kind => kind,
        };
        groups.entry(group).or_default().push(item.name.clone());
    }
    for (relation, component) in capabilities::hardware(capabilities) {
        groups
            .entry(relation)
            .or_default()
            .push(component.to_owned());
    }
    let mut result = vec![];
    let mut add = |kind, detail, always| {
        let components = groups.remove(kind).unwrap_or_default();
        if always || !components.is_empty() {
            result.push(Review {
                kind,
                components,
                detail,
            });
        }
    };
    if selection.target.is_none() {
        add(
            "target",
            "No target declared. Platform compatibility remains open.",
            true,
        );
    } else {
        add(
            "target",
            "Check the selected platform and binary compatibility before preparing it.",
            true,
        );
    }
    add(
        "runtime",
        "Check interpreter and runtime availability on the target.",
        false,
    );
    add(
        "packages",
        "Preparation may download packages, run build scripts or change a lock. Review the exact changes first.",
        false,
    );
    add(
        "tool",
        "Check executable identity, version and required capabilities.",
        false,
    );
    add(
        "service",
        "Starting services can open ports and write to storage. Check access and lifetime.",
        false,
    );
    add(
        "input",
        "The task requests read access. Only presence was checked.",
        false,
    );
    add(
        "private_input",
        "A local read-only binding is required. Access remains unchecked.",
        false,
    );
    add(
        "secret",
        "The task requests private credentials. No values were retrieved.",
        false,
    );
    add(
        "settings",
        "Review the task's settings before use. Values are withheld.",
        false,
    );
    add(
        "requires",
        "These hardware capabilities are mandatory and unverified.",
        false,
    );
    add(
        "prefers",
        "These hardware capabilities are preferred. Assess any performance impact of a substitute.",
        false,
    );
    add(
        "task",
        "Review the command and its file, process and network access. Actual effects remain unknown.",
        true,
    );
    if selection.checks.is_empty() {
        add(
            "check",
            "No check covers this task and input. Success has no declared test.",
            true,
        );
    } else {
        add(
            "check",
            "These checks apply to this input. None have run.",
            true,
        );
    }
    result
}

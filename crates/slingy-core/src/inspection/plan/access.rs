//! Proposed access for one workload. These records explain scope and
//! consequences. They are never executable steps or permission grants.
use super::{Report, Selection};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Prepare,
    Run,
    Verify,
}

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    Requested,
    Possible,
    Unknown,
}

#[derive(Debug, Serialize)]
pub struct Access {
    pub stage: Stage,
    pub basis: Basis,
    pub kind: &'static str,
    pub owners: Vec<String>,
    pub effect: &'static str,
    pub if_declined: &'static str,
}

pub(super) fn inventory(report: &Report, selection: &Selection) -> Vec<Access> {
    use Basis::{Possible, Requested, Unknown};
    use Stage::{Prepare, Run, Verify};
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for item in &report.declarations {
        let subject = match item.kind.as_str() {
            "input" if item.private => "private_input",
            "service" if item.storage.as_deref() == Some("temporary") => "temporary_service",
            "service" => "private_service",
            "task" => {
                for edge in &item.references {
                    if matches!(edge.relation.as_str(), "requires" | "prefers") {
                        groups
                            .entry(edge.relation.as_str())
                            .or_default()
                            .push(edge.name.as_str());
                    }
                }
                "task"
            }
            kind => kind,
        };
        groups.entry(subject).or_default().push(&item.name);
    }

    let mut access = Vec::new();
    let mut add = |stage, basis, kind, subjects: &[&str], effect, if_declined| {
        let owners: Vec<_> = subjects
            .iter()
            .filter_map(|subject| groups.get(subject))
            .flatten()
            .map(|s| (*s).to_owned())
            .collect();
        if !owners.is_empty() {
            access.push(Access {
                stage,
                basis,
                kind,
                owners,
                effect,
                if_declined,
            });
        }
    };

    add(
        Prepare,
        Possible,
        "fetch",
        &[
            "runtime",
            "packages",
            "tool",
            "temporary_service",
            "private_service",
        ],
        "Fetch missing artifacts. Sources, sizes and local availability are unresolved.",
        "Use only verified local artifacts or leave preparation incomplete.",
    );
    add(
        Prepare,
        Possible,
        "private_install",
        &["runtime", "packages", "tool"],
        "Install into a private candidate environment. Storage requirements are unknown.",
        "Leave the current setup unchanged.",
    );
    add(
        Prepare,
        Possible,
        "build",
        &["packages"],
        "Run package build code in isolation if a suitable prebuilt artifact is unavailable.",
        "Keep packages requiring a build unprepared.",
    );

    add(
        Run,
        Requested,
        "service_port",
        &["temporary_service", "private_service"],
        "Start services and allocate ports. Network visibility still needs review.",
        "Leave service-dependent work unverified.",
    );
    add(
        Run,
        Requested,
        "temporary_storage",
        &["temporary_service"],
        "Use temporary service storage. Its contents are disposable.",
        "Leave the temporary service stopped.",
    );
    add(
        Run,
        Requested,
        "private_storage",
        &["private_service"],
        "Use private service storage. Writes may persist after shutdown.",
        "Leave the private service stopped.",
    );
    add(
        Run,
        Requested,
        "read_input",
        &["input"],
        "Read the selected project input.",
        "Skip this input case.",
    );
    add(
        Run,
        Requested,
        "read_private_input",
        &["private_input"],
        "Read the selected private input through a local binding. The location is unresolved.",
        "Leave this private input unbound.",
    );
    add(
        Run,
        Requested,
        "expose_secret",
        &["secret"],
        "Expose private values to the selected task. Child processes could inherit them.",
        "Keep the credentials unavailable to this task.",
    );
    add(
        Run,
        Requested,
        "required_device",
        &["requires"],
        "Use required hardware if device access can be isolated.",
        "Block the task until its requirement is met.",
    );
    add(
        Run,
        Requested,
        "preferred_device",
        &["prefers"],
        "Use preferred hardware when available and permitted.",
        "Review alternatives and any performance impact.",
    );
    add(
        Run,
        Requested,
        "execute",
        &["task"],
        "Start the selected command inside a protected workspace.",
        "Keep the task unexecuted.",
    );
    if report.python.iter().any(|file| !file.tools.is_empty()) {
        add(
            Run,
            Possible,
            "child_process",
            &["task"],
            "Launch external programs at the detected Python call sites.",
            "Code paths that need a child process may fail.",
        );
    }
    add(
        Run,
        Unknown,
        "runtime_io",
        &["task"],
        "Output paths, remote access and shared writes cannot be determined from declarations alone.",
        "Keep unreviewed access outside the workspace closed.",
    );
    if !selection.checks.is_empty() {
        add(
            Verify,
            Requested,
            "check_result",
            &["check"],
            "Evaluate this case's output with an approved checker. Its access needs remain unverified.",
            "Leave the corresponding result unverified.",
        );
    }
    access
}

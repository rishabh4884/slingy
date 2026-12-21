//! Focus a passive task plan on problems the developer can investigate.
//! The caller supplies the local system view. No command or provider probe
//! can be inferred from a matching operating system and architecture.
use super::Report;
use super::plan::{CapabilityKind, Plan, ProviderRole, Requirement, WheelReview};
use serde::Serialize;

const FINDINGS: usize = 48;

#[derive(Debug, Serialize)]
pub struct Machine {
    pub os: &'static str,
    pub arch: &'static str,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformMatch {
    SameFamily,
    Different,
    Unknown,
}

#[derive(Debug, Serialize)]
pub struct Diagnosis {
    pub machine: Machine,
    pub target: Option<String>,
    pub platform_match: PlatformMatch,
    pub execution: &'static str,
    pub findings: Vec<Finding>,
    pub omitted: usize,
}

#[derive(Debug, Serialize)]
pub struct Finding {
    pub code: &'static str,
    pub component: String,
    pub detail: String,
    pub next: &'static str,
}

fn arch(name: &str) -> Option<&'static str> {
    match name {
        "aarch64" | "arm64" => Some("aarch64"),
        "x86_64" | "amd64" => Some("x86_64"),
        _ => None,
    }
}

fn compare(machine: &Machine, target: Option<&str>) -> PlatformMatch {
    let Some((os, cpu)) = target.and_then(|s| s.split_once('/')) else {
        return PlatformMatch::Unknown;
    };
    if !matches!(os, "macos" | "linux" | "windows") || !matches!(machine.os, "macos" | "linux") {
        return PlatformMatch::Unknown;
    }
    if os != machine.os {
        return PlatformMatch::Different;
    }
    match (arch(machine.arch), arch(cpu)) {
        (Some(a), Some(b)) if a == b => PlatformMatch::SameFamily,
        (Some(_), Some(_)) => PlatformMatch::Different,
        _ => PlatformMatch::Unknown,
    }
}

impl Diagnosis {
    fn add(
        &mut self,
        code: &'static str,
        component: &str,
        detail: impl Into<String>,
        next: &'static str,
    ) {
        if self.findings.len() == FINDINGS {
            self.omitted += 1;
            return;
        }
        self.findings.push(Finding {
            code,
            component: component.to_owned(),
            detail: detail.into(),
            next,
        });
    }

    fn child_processes(&mut self, report: &Report, task: &str) {
        // Tool links collapse repeated names and omit calls with no known
        // executable. Count the inspected calls, never inferred processes.
        let mut calls = report
            .python
            .iter()
            .filter(|file| file.tasks.iter().any(|name| name == task))
            .flat_map(|file| file.tools.iter().map(|call| (&file.path, call)))
            .peekable();
        let Some(&(path, first)) = calls.peek() else {
            return;
        };
        let (count, unknown) = calls.fold((0, 0), |(total, unknown), (_, call)| {
            (total + 1, unknown + usize::from(call.executable.is_none()))
        });
        let plural = if count == 1 { "" } else { "s" };
        let mut detail = format!(
            "Found {count} possible subprocess call{plural} in Python (first at {path}:{}:{}).",
            first.line, first.column
        );
        if unknown > 0 {
            let plural = if unknown == 1 { "" } else { "s" };
            detail.push_str(&format!(" {unknown} unresolved program name{plural}."));
        }
        self.add(
            "child_process_supervision_unverified",
            task,
            detail,
            "A helper can keep writing after Python exits. Check which calls run for this input and confirm all helpers stop before trusting the output or restarting.",
        );
    }

    fn wheel(&mut self, wheel: &WheelReview) {
        let files = &wheel.candidates;
        // One complete alternative suffices here. The coverage summary
        // keeps gaps in other candidates visible.
        if files.iter().any(|c| c.has_pin()) {
            return;
        }
        let (code, problem, next) = if files.is_empty() && wheel.unresolved > 0 {
            (
                "wheel_unresolved",
                "has unclassified files and no known wheel candidate",
                "Check the remaining tags and interpreter build before considering a source build.",
            )
        } else if files.is_empty() {
            (
                "no_matching_wheel",
                "has no listed wheel matching these requirements",
                "Confirm the release and target. Review source build requirements separately.",
            )
        } else if files.iter().all(|c| !c.sha256) {
            (
                "wheel_digest_missing",
                "has no candidate wheel with a usable SHA-256 digest",
                "Obtain a trusted digest for the intended file before using it.",
            )
        } else if files.iter().any(|c| matches!(c.bytes, Some(1..))) {
            (
                "wheel_pin_split",
                "lists a positive size and a SHA-256 digest on different wheels",
                "Check the intended build against a trusted source. Its size and digest must belong to the same file.",
            )
        } else if files.iter().any(|c| c.sha256 && c.bytes == Some(0)) {
            (
                "wheel_empty",
                "lists a wheel with a SHA-256 digest but a size of zero bytes",
                "Check the release metadata. A wheel must have a positive size before Slingy can verify it.",
            )
        } else {
            (
                "wheel_size_missing",
                "has no recorded size for any candidate with a SHA-256 digest",
                "Confirm the file size with a trusted source and review the lock entry for that build.",
            )
        };
        self.add(
            code,
            &wheel.packages,
            format!("{} {} #{} {problem}.", wheel.name, wheel.version, wheel.row),
            next,
        );
    }
}

/// Explain one selected task. A completed diagnosis is independent of
/// whether that task is ready, authorised or supported by an execution backend.
pub fn diagnose(report: &Report, plan: &Plan, machine: Machine) -> Diagnosis {
    let target = report
        .declarations
        .iter()
        .find(|d| d.kind == "target")
        .and_then(|d| d.target.clone());
    let mut result = Diagnosis {
        platform_match: compare(&machine, target.as_deref()),
        machine,
        target,
        execution: "inspection_only",
        findings: Vec::new(),
        omitted: report.diagnostics_omitted,
    };
    result.add(
        "isolation_unavailable",
        &plan.task,
        "This build can inspect a task but cannot run it in isolation.",
        "Use slingy plan to review what the task would need.",
    );
    if result.platform_match == PlatformMatch::Different {
        result.add(
            "different_platform",
            &plan.task,
            "The requested platform differs from the local system view.",
            "Check native dependencies on the requested target before relying on local results.",
        );
    } else if result.platform_match == PlatformMatch::Unknown {
        result.add(
            "unknown_platform",
            &plan.task,
            "The local system and requested target could not be compared.",
            "Check the operating system and architecture in the target definition.",
        );
    }
    if plan.checks.is_empty() {
        result.add(
            "missing_check",
            &plan.task,
            "No declared check covers this task and input.",
            "Define the output or behaviour that would prove this task worked.",
        );
    }

    for issue in &plan.blockers {
        let next = match issue.code {
            "runtime_conflict" => {
                "Compare the interpreter constraints in slingy plan. Check which packages must share Python."
            }
            "unavailable_path" => {
                "Check the declared path, its type and access from the project root."
            }
            "missing_script" => {
                "Check the task's script path and the files present in this checkout."
            }
            "invalid_launch_name" => "Use an environment variable name without an equals sign.",
            "variable_collision" | "executable_collision" => {
                "Choose a single owner or separate the affected tasks."
            }
            _ => "Review the affected declaration and its requirements.",
        };
        let detail = if let Some(path) = &issue.path {
            format!("{} ({path})", issue.reason)
        } else {
            issue.reason.clone()
        };
        result.add(issue.code, &issue.component, detail, next);
    }
    // Surface local prerequisites before a long list of individual imports
    // or wheels can exhaust the finding budget. Never resolve a binding here.
    for access in &plan.access {
        let (code, detail, next) = match access.kind {
            "child_process" => {
                result.child_processes(report, &plan.task);
                continue;
            }
            "read_private_input" => (
                "private_input_unverified",
                "This case needs private data. The definition alone cannot give collaborators access.",
                "Confirm access separately or choose a shareable input if the task offers one.",
            ),
            "expose_secret" => (
                "secret_binding_unverified",
                "This task requests a secret. Each machine needs an authorised local binding.",
                "Check which child processes could inherit it. Keep the value out of the project.",
            ),
            "local_package" => (
                "local_package",
                "The manifest or lock refers to a local package source.",
                "Check whether a clean checkout includes that source or needs a separate binding.",
            ),
            _ => continue,
        };
        for owner in &access.owners {
            result.add(code, owner, detail, next);
        }
    }
    for item in &plan.capabilities {
        let (code, subject, next) = match (item.kind, item.requirement) {
            (CapabilityKind::Hardware, Requirement::Required) => (
                "required_device_unverified",
                "Required hardware",
                "Verify this capability and permission to use it inside the target environment. Any alternative must meet the same requirement.",
            ),
            (CapabilityKind::Hardware, Requirement::Preferred) => (
                "preferred_device_unverified",
                "Preferred hardware",
                "Check device access on the target. Verify any alternative and get approval before a significant slowdown.",
            ),
            (CapabilityKind::Tool, _) => (
                "tool_capability_unverified",
                "Tool capability",
                "Check that the selected executable provides this feature in the target environment.",
            ),
        };
        result.add(
            code,
            &item.component,
            format!("{subject} ({}) is unverified.", item.capability),
            next,
        );
    }
    for review in &plan.manager_reviews {
        result.add(
            "mixed_managers",
            &review.runtime,
            format!("Different package managers target this runtime across {} package sets.", review.packages.len()),
            "Check which directories each manager would write. Choose one owner for any shared installation.",
        );
    }
    for provider in &plan.providers {
        if let ProviderRole::Tool {
            source: "withheld", ..
        } = provider.role
        {
            result.add(
                "unclassified_tool_source",
                &provider.component,
                "The declared tool source could not be classified. Its value stays private.",
                "Check the source in the tool declaration before trusting a binary from it.",
            );
        }
    }
    for gap in &report.diagnostics {
        let at = &gap.origin;
        let next = match gap.code {
            "device_priority_overlap" => {
                "Use either 'requires' or 'prefers' for this hardware in the task."
            }
            "undeclared_tool" => {
                "Check whether this case launches the program. If required, declare the tool and link it to the task."
            }
            "possible_shadow" => {
                "Check the module's origin during an approved run. A local copy can report the same version as the locked package."
            }
            "lock_only" => {
                "Trace the package through the lock. Declare it directly if the task relies on it."
            }
            _ => "Review the source location and the limits of this inspection.",
        };
        result.add(
            gap.code,
            &plan.task,
            format!("{} ({}:{}:{})", gap.message, at.file, at.line, at.column),
            next,
        );
    }
    for runtime in &plan.python_runtimes {
        for path in &runtime.mismatches {
            result.add(
                "python_hint_mismatch",
                &runtime.runtime,
                format!("{path} suggests a version outside the interpreter requirements."),
                "Compare the local preference with the required range before choosing Python.",
            );
        }
    }
    for wheel in &plan.wheel_reviews {
        result.wheel(wheel);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_comparison_recognizes_aliases_without_guessing_unknowns() {
        use PlatformMatch::*;
        let machine = Machine {
            os: "macos",
            arch: "aarch64",
        };
        for (target, expected) in [
            (Some("macos/arm64"), SameFamily),
            (Some("macos/aarch64"), SameFamily),
            (Some("macos/x86_64"), Different),
            (Some("linux/arm64"), Different),
            (Some("macos/unknown"), Unknown),
            (Some("custom/arm64"), Unknown),
            (None, Unknown),
        ] {
            assert_eq!(compare(&machine, target), expected);
        }
    }
}

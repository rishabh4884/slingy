//! A passive review of one candidate for Main. No path, registration
//! authority or executable setup plan is carried in this result.
use super::Report;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerKind {
    File,
    Directory,
    /// A link, unsupported type or failed metadata check.
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ParentMarker {
    pub levels_up: usize,
    pub kind: MarkerKind,
}

/// The selected directory and nearest enclosing markers on the same device.
/// Absence of a marker does not establish a checkout boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Scope {
    pub git: Option<MarkerKind>,
    pub definition: Option<MarkerKind>,
    pub enclosing_git: Option<ParentMarker>,
    pub enclosing_definition: Option<ParentMarker>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DefinitionAction {
    Preserve,
    Missing,
    ReviewScope,
    ResolveErrors,
}

#[derive(Debug, Serialize)]
pub struct Bindings {
    pub private_inputs: usize,
    pub secrets: usize,
}

#[derive(Debug, Serialize)]
pub struct Adoption {
    pub scope: Scope,
    pub definition_action: DefinitionAction,
    pub bindings: Option<Bindings>,
}

/// Never infer that a definition can be created from a failure to read it.
/// An existing definition should be preserved even in a nested checkout.
pub fn review(report: &Report, scope: Scope) -> Adoption {
    let definition_action = match scope.definition {
        _ if !report.is_valid() => DefinitionAction::ResolveErrors,
        Some(MarkerKind::File) if !report.definitions.is_empty() => DefinitionAction::Preserve,
        Some(_) => DefinitionAction::ResolveErrors,
        None if scope.enclosing_git.is_some()
            || scope.enclosing_definition.is_some()
            || matches!(scope.git, Some(MarkerKind::File | MarkerKind::Unavailable)) =>
        {
            DefinitionAction::ReviewScope
        }
        None => DefinitionAction::Missing,
    };
    let bindings = report.is_valid().then(|| Bindings {
        private_inputs: report
            .declarations
            .iter()
            .filter(|d| d.kind == "input" && d.private)
            .count(),
        secrets: report
            .declarations
            .iter()
            .filter(|d| d.kind == "secret")
            .count(),
    });
    Adoption {
        scope,
        definition_action,
        bindings,
    }
}

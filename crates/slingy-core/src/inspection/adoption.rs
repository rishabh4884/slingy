//! A passive review of one candidate for Main. No path, registration
//! authority or executable setup plan is carried in this result.
use super::observations::{Observations, Observer};
use super::{Action, Report, Source, inspect};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

mod draft;
pub use draft::Draft;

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
    pub local_packages: Vec<LocalPackages>,
}

#[derive(Debug, Serialize)]
pub struct LocalPackages {
    pub manifest: String,
    pub names: Vec<String>,
}

/// Proposed effects of registering one new definition. This is a public
/// description only. It carries no storage selection, index evidence,
/// fingerprint or approval that a controller could reuse.
#[derive(Debug, Serialize)]
pub struct SetupPreview {
    pub definition: DefinitionCreation,
    pub git_index: IndexReview,
    pub git_head: IndexReview,
    pub git_packed_metadata: IndexReview,
    private_writes: [&'static str; 2],
    main: &'static str,
    git_writes: bool,
    network: bool,
    installs: bool,
    runs_project_code: bool,
    storage_selected: bool,
    approved: bool,
}

#[derive(Debug, Serialize)]
pub struct DefinitionCreation {
    pub create: &'static str,
    pub bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexReview {
    NoMarker,
    CheckAfterApproval,
}

/// A host observation, separate from the portable draft. No location,
/// storage authority or private registration data is exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StoragePreview {
    pub source: StorageSource,
    pub status: StorageStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageSource {
    MacosApplicationSupport,
    XdgStateHome,
    LinuxHome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageStatus {
    NeedsCreation,
    Existing,
    Overlap,
    Unsafe,
    Incomplete,
    Unavailable,
    DifferentVolume,
    PathLimit,
    Changed,
}

impl SetupPreview {
    fn for_draft(draft: &Draft, scope: Scope) -> Self {
        let git = if scope.git == Some(MarkerKind::Directory) {
            IndexReview::CheckAfterApproval
        } else {
            IndexReview::NoMarker
        };
        Self {
            definition: DefinitionCreation {
                create: draft.path,
                bytes: draft.text.len(),
            },
            git_index: git,
            git_head: git,
            git_packed_metadata: git,
            private_writes: ["registry", "staging"],
            main: "register_in_place_unverified",
            git_writes: false,
            network: false,
            installs: false,
            runs_project_code: false,
            storage_selected: false,
            approved: false,
        }
    }
}

fn local_packages(report: &Report) -> Vec<LocalPackages> {
    report
        .manifests
        .iter()
        .filter_map(|manifest| {
            let python = super::manifests::native_lock(&manifest.path)
                .is_some_and(|(manager, _)| manager == "uv");
            let mut names = BTreeMap::new();
            for name in manifest.metadata.local_packages() {
                // Prefer the spelling in the manifest to that in the lock.
                names
                    .entry(crate::native::key(name, python))
                    .or_insert(name);
            }
            (!names.is_empty()).then(|| LocalPackages {
                manifest: manifest.path.clone(),
                names: names.into_values().map(str::to_owned).collect(),
            })
        })
        .collect()
}

#[derive(Debug, Serialize)]
pub struct Adoption {
    pub scope: Scope,
    pub definition_action: DefinitionAction,
    pub bindings: Option<Bindings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<Draft>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<SetupPreview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft_reason: Option<&'static str>,
    #[serde(skip)]
    inputs: Observations<()>,
}

impl Adoption {
    /// Bind the observed project inputs and exact proposed text to one
    /// local operation. Keep the result in protected storage. It can carry
    /// information about private sources, so never print it or share it.
    /// A match confers no permission and covers only the observed inputs.
    pub fn draft_fingerprint(&self, operation: u128) -> Option<[u8; 32]> {
        let draft = self.draft.as_ref()?;
        if operation == 0
            || self.inputs.failed
            || self.definition_action != DefinitionAction::Missing
        {
            return None;
        }
        Some(
            Sha256::new()
                .chain_update(b"slingy-local-draft-v1")
                .chain_update(operation.to_le_bytes())
                .chain_update(self.inputs.observed.get(&())?)
                .chain_update(draft.text.as_bytes())
                .finalize()
                .into(),
        )
    }

    /// Compare only the observations from two complete passes. This also
    /// checks private bytes withheld from both reports. The platform must
    /// independently establish that both reviews concern the same location.
    pub fn same_inputs(&self, other: &Self) -> bool {
        self.definition_action != DefinitionAction::ResolveErrors
            && self.definition_action == other.definition_action
            && self.scope == other.scope
            && self.draft == other.draft
            && !self.inputs.failed
            && !other.inputs.failed
            && self.inputs.observed == other.inputs.observed
    }
}

/// Never infer that a definition can be created from a failure to read it.
/// An existing definition should be preserved even in a nested checkout.
/// Start from the current declarations on every pass. A previous source
/// candidate may now be a data input that must stay unread.
pub fn review(source: &dyn Source, scope: Scope) -> (Report, Adoption) {
    let observed = Observer::new(source, ());
    let report = inspect(&observed, Action::Inspect);
    let definition_action = match scope.definition {
        _ if !report.is_valid() => DefinitionAction::ResolveErrors,
        Some(MarkerKind::File) if !report.definitions.is_empty() => DefinitionAction::Preserve,
        Some(_) => DefinitionAction::ResolveErrors,
        None if !report.definitions.is_empty() => DefinitionAction::ResolveErrors,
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
        local_packages: local_packages(&report),
    });
    let (mut draft, mut draft_reason) = if definition_action == DefinitionAction::Missing {
        match draft::propose(&observed, &report) {
            Ok(draft) => (Some(draft), None),
            Err(reason) => (None, Some(reason)),
        }
    } else {
        (None, None)
    };
    let inputs = observed.finish();
    if inputs.failed && draft.is_some() {
        draft = None;
        draft_reason = Some(
            "Some project files could not be checked. Resolve the inspection gaps and try again.",
        );
    }
    // Only describe changes for the final draft, after every reason to
    // withhold it has been applied. No further inspection is needed.
    let setup = draft
        .as_ref()
        .map(|draft| SetupPreview::for_draft(draft, scope));
    let adoption = Adoption {
        scope,
        definition_action,
        bindings,
        draft,
        setup,
        draft_reason,
        inputs,
    };
    (report, adoption)
}

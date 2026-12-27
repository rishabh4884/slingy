//! A task-scoped, read-only Python payload generation for a registered Main.
//! The registry selects a generation. A directory on disk is never a decision.
//! Only trusted controllers with independent authority for the selected tools,
//! inputs, runtime, isolation policy and workers may use this API.
use super::super::{ProjectLocation, Registry, SetupStore, WheelPreparationError};
use super::{
    ExtractionError, ExtractionProposal, ExtractionTarget, RetainedBuildProposal, StagedBuilds,
    WheelScheme, WheelSetReport, WheelSpace,
};
use crate::GenerationBindings;
use crate::registry::{self, GenerationRecord};
use crate::staging::ArchiveLimits;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod history;
mod lease;
mod trial;
pub use super::super::local::{WheelDirectory, WheelDirectoryError};
pub use history::{GenerationChange, GenerationHistory, HistoryEntry};
pub(crate) use lease::Lease;
pub use trial::{CheckedGeneration, GenerationTrial};

type Result<T> = std::result::Result<T, GenerationError>;
use GenerationError as Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationError {
    Preparation(WheelPreparationError),
    Reservation(crate::supervision::ReserveError),
    Registry(registry::Issue),
    Extraction(ExtractionError),
    NoActiveGeneration,
    InvalidPage,
    UnknownCheckpoint,
    NoChecks,
    Bindings,
    Workers,
    CheckFailed,
    InUse,
    Changed,
    Cancelled,
    Storage,
    Uncertain,
}

impl fmt::Display for GenerationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Reservation(error) => return error.fmt(f),
            Self::Preparation(error) => return error.fmt(f),
            Self::Registry(error) => return error.fmt(f),
            Self::Extraction(error) => return error.fmt(f),
            Self::NoActiveGeneration => "this Main has no selected environment generation",
            Self::InvalidPage => "use a positive checkpoint number and a page size from 1 to 128",
            Self::UnknownCheckpoint => "this Main has no checkpoint at the requested revision",
            Self::NoChecks => "the selected task needs at least one applicable readiness check",
            Self::Bindings => "could not verify the approved tools, inputs or provider",
            Self::Workers => "readiness needs a fresh session and a confirmed clean exit",
            Self::CheckFailed => "a required generation check failed or was incomplete",
            Self::InUse => {
                "a generation is in use. Wait for the affected work or arrange a restart"
            }
            Self::Changed => "the generation or its reviewed inputs changed. Review again",
            Self::Cancelled => "generation preparation or activation was cancelled",
            Self::Storage => "could not access the private generation directory",
            Self::Uncertain => {
                "check the proposed checkpoint in the registry before retrying activation"
            }
        })
    }
}

impl std::error::Error for GenerationError {}

impl From<registry::Issue> for GenerationError {
    fn from(error: registry::Issue) -> Self {
        Self::Registry(error)
    }
}

impl From<WheelPreparationError> for GenerationError {
    fn from(error: WheelPreparationError) -> Self {
        match error {
            WheelPreparationError::Changed => Self::Changed,
            _ => Self::Preparation(error),
        }
    }
}

impl From<ExtractionError> for GenerationError {
    fn from(error: ExtractionError) -> Self {
        match error {
            ExtractionError::Cancelled => Self::Cancelled,
            _ => Self::Extraction(error),
        }
    }
}

fn running(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    Ok(())
}

/// The caller controls the layout and limits. Only Slingy chooses the
/// generation ID, parent directory and final prefix name.
#[derive(Clone, Copy)]
pub struct GenerationLayout<'a> {
    pub limits: ArchiveLimits,
    pub scheme: WheelScheme<'a>,
    pub reserved: &'a [&'a str],
    pub max_directories: usize,
    pub reserve_bytes: u64,
}

/// An environment checkpoint is local to one Main. It does not rewrite
/// registration history or certify different tasks on the same checkout.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GenerationCheckpoint(GenerationRecord);

impl GenerationCheckpoint {
    pub fn id(self) -> u128 {
        self.0.id
    }
    pub fn revision(self) -> u64 {
        self.0.revision
    }
    pub fn previous(self) -> Option<u128> {
        self.0.previous
    }
}

impl fmt::Debug for GenerationCheckpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GenerationCheckpoint")
            .field("revision", &self.0.revision)
            .finish_non_exhaustive()
    }
}

impl SetupStore<'_> {
    /// Read an exact historical checkpoint or the current one (None).
    /// Requires registry access, including possible journal recovery. This
    /// lookup provides no permission to open a prefix or reuse a result.
    pub fn generation_checkpoint(
        &self,
        checkout: &ProjectLocation,
        revision: Option<u64>,
    ) -> Result<Option<GenerationCheckpoint>> {
        self.check(checkout).map_err(WheelPreparationError::from)?;
        let registry = Registry::open(&self.state, checkout)?;
        let (_, claim) = registry
            .registered_claim()?
            .ok_or(WheelPreparationError::Unregistered)?;
        self.bound_staging(checkout, &claim)
            .map_err(WheelPreparationError::from)?;
        Ok(registry
            .generation(&claim, revision)?
            .map(GenerationCheckpoint))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coexistence {
    /// Block while any generation of this Main has a managed reader.
    RequireIdle,
    /// The controller verified that resources can safely coexist. Existing
    /// jobs keep their own pins and are never retargeted or terminated.
    Compatible,
}

#[must_use]
pub struct GenerationProposal<'s> {
    selection: &'s RetainedBuildProposal<'s>,
    extraction: ExtractionProposal<'s>,
    expected: Option<GenerationRecord>,
    existing: Option<GenerationRecord>,
    id: u128,
    path: PathBuf,
    layout: [u8; 32],
}

/// A private prefix that still requires an independent readiness trial.
/// A retry shares the same files and immutable starting review. Each
/// approval still needs fresh observations and a new worker session.
#[must_use]
pub struct GenerationCandidate<'s> {
    proposal: Rc<GenerationProposal<'s>>,
    directory: Arc<File>,
    payload: [u8; 32],
    lease: [u8; 16],
}

enum Source {
    Fresh,
    Active,
    Restore(GenerationRecord),
}

#[derive(PartialEq, Eq)]
struct Proof {
    content: [u8; 32],
    evidence: [u8; 32],
}

impl Proof {
    fn matches(&self, record: GenerationRecord) -> bool {
        self.content == record.content && self.evidence == record.evidence
    }
}

/// Keep this pin in the owning supervisor until the job and all its
/// readers have stopped. The path stays on the original generation.
#[must_use]
pub struct GenerationPin {
    checkpoint: GenerationCheckpoint,
    path: PathBuf,
    _directory: Arc<File>,
    lease: Arc<Lease>,
}

impl GenerationPin {
    pub fn checkpoint(&self) -> GenerationCheckpoint {
        self.checkpoint
    }

    /// For the trusted launcher to derive narrower read-only grants.
    pub fn prefix(&self) -> &Path {
        &self.path
    }

    /// Keep the lease in a fresh session through collection, even if the
    /// caller drops this pin early. Keep the pin separately for any other
    /// readers outside the direct worker scope.
    pub fn attach(&self, session: &mut crate::supervision::DirectSession) -> Result<()> {
        session
            .hold_generation(Arc::clone(&self.lease))
            .ok_or(Error::Workers)?;
        Ok(())
    }
}

macro_rules! private_debug {
    ($($ty:ty),+) => {$(
        impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($ty), " [private]"))
            }
        }
    )+};
}
private_debug!(
    GenerationProposal<'_>,
    GenerationCandidate<'_>,
    CheckedGeneration<'_>,
    GenerationPin
);

impl StagedBuilds<'_> {
    /// Inspect staged bytes and estimate the new prefix without writing it.
    /// The original active checkpoint is part of this one-use review.
    pub fn review_generation(
        &self,
        layout: GenerationLayout<'_>,
    ) -> Result<GenerationProposal<'_>> {
        self.propose(layout, Source::Fresh)
    }

    /// Reuse the active prefix for a fresh trial after a change to the
    /// inputs or checks. A different runtime requires a new generation.
    pub fn review_recheck(&self, layout: GenerationLayout<'_>) -> Result<GenerationProposal<'_>> {
        self.propose(layout, Source::Active)
    }

    /// A return creates a new checkpoint for the old directory. It requires
    /// the matching builds, a fresh trial and separate activation approval.
    pub fn review_restore(
        &self,
        layout: GenerationLayout<'_>,
        checkpoint: GenerationCheckpoint,
    ) -> Result<GenerationProposal<'_>> {
        self.propose(layout, Source::Restore(checkpoint.0))
    }

    fn propose(
        &self,
        layout: GenerationLayout<'_>,
        source: Source,
    ) -> Result<GenerationProposal<'_>> {
        let selection = self.selection();
        selection.recheck()?;
        let plan = selection.plan();
        if plan.verification.is_empty() {
            return Err(Error::NoChecks);
        }
        plan.generation_evidence().ok_or(Error::Changed)?;
        let task = &selection.review.task;
        let expected = task.registry.generation(&task.claim, None)?;
        let existing = match source {
            Source::Fresh => None,
            Source::Active => Some(expected.ok_or(Error::NoActiveGeneration)?),
            Source::Restore(record) => {
                if expected.is_some_and(|head| head.id == record.id)
                    || task
                        .registry
                        .generation(&task.claim, Some(record.revision))?
                        != Some(record)
                {
                    return Err(Error::Changed);
                }
                Some(record)
            }
        };
        let id = match existing {
            Some(record) => record.id,
            None => task.registry.generation_id()?,
        };
        let name = format!("env-v1-{id:032x}");
        let path = task.staging.normalized_path().join(&name);
        let parent = task.directory()?;
        let extraction = self.review_payload(
            layout.limits,
            layout.scheme,
            ExtractionTarget {
                parent: &parent,
                name: &name,
                reserved: layout.reserved,
                max_directories: layout.max_directories,
                reserve_bytes: layout.reserve_bytes,
            },
        )?;
        let proposal = GenerationProposal {
            selection,
            extraction,
            expected,
            existing,
            id,
            path,
            layout: layout_identity(selection, layout),
        };
        proposal.current()?;
        Ok(proposal)
    }

    /// With approval, recheck the exact plan, runtime, input revisions and
    /// contents from fresh staged builds before admitting a new reader.
    pub fn pin_active_approved(
        &self,
        layout: GenerationLayout<'_>,
        bindings: GenerationBindings<'_>,
        cancel: &AtomicBool,
    ) -> Result<GenerationPin> {
        running(cancel)?;
        let proposal = self.review_recheck(layout)?;
        let head = proposal.expected.ok_or(Error::NoActiveGeneration)?;
        let candidate = proposal.open(head.lease, cancel)?;
        if !candidate.evidence(bindings)?.matches(head) {
            return Err(Error::Changed);
        }
        let task = &self.selection.review.task;
        let _operation = task.begin_operation(|fresh| self.selection.pins(fresh).is_ok())?;
        let lease = Lease::acquire(&task.directory()?, head.lease, false)?;
        candidate.proposal.current()?;
        running(cancel)?;
        Ok(GenerationPin {
            checkpoint: GenerationCheckpoint(head),
            path: candidate.proposal.path.clone(),
            _directory: candidate.directory,
            lease: Arc::new(lease),
        })
    }
}

// The selected builds and destination semantics identify the payload.
// Capacity estimates and review budgets are not part of its identity.
fn layout_identity(
    selection: &RetainedBuildProposal<'_>,
    layout: GenerationLayout<'_>,
) -> [u8; 32] {
    let mut hash = Sha256::new()
        .chain_update(b"slingy-generation-layout-v1")
        .chain_update(selection.review.task.storage_scope())
        .chain_update((selection.builds.len() as u64).to_le_bytes());
    for build in &selection.builds {
        hash.update(build.key);
    }
    let scheme = layout.scheme;
    for part in [
        scheme.purelib,
        scheme.platlib,
        scheme.scripts,
        scheme.headers,
        scheme.data,
    ]
    .into_iter()
    .chain(layout.reserved.iter().copied())
    {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().into()
}

impl<'s> GenerationProposal<'s> {
    pub fn id(&self) -> u128 {
        self.id
    }
    pub fn previous(&self) -> Option<GenerationCheckpoint> {
        self.expected.map(GenerationCheckpoint)
    }
    pub fn report(&self) -> &WheelSetReport {
        self.extraction.report()
    }
    /// Return the zero-based index in the selected wheel order for one
    /// regular file at its proposed destination. Supply the exact path
    /// after relocation, relative to the prefix and separated by slashes.
    /// Directories, reserved paths and missing files have no owner.
    ///
    /// This queries the in-memory proposal only. Confirm the prepared tree
    /// before relying on it. File ownership cannot establish what a worker
    /// imported at runtime.
    pub fn file_owner(&self, relative_path: &str) -> Option<usize> {
        self.extraction.file_owner(relative_path)
    }
    /// Additional space for the prefix. Rechecks and restores read the
    /// existing tree. The staged wheel streams have their own budget.
    pub fn space(&self) -> Option<WheelSpace> {
        self.existing.is_none().then(|| self.extraction.space())
    }

    fn current(&self) -> Result<()> {
        self.selection.recheck()?;
        let task = &self.selection.review.task;
        if task.registry.generation(&task.claim, None)? != self.expected {
            return Err(Error::Changed);
        }
        Ok(())
    }

    /// After approval prepare beside the selected prefix, or reverify an
    /// existing one for restore. Partial and stale candidates stay inactive.
    pub fn prepare_approved(self, cancel: &AtomicBool) -> Result<GenerationCandidate<'s>> {
        running(cancel)?;
        let task = &self.selection.review.task;
        let parent = task.directory()?;
        let lease = {
            let _operation = task.begin_operation(|fresh| self.selection.pins(fresh).is_ok())?;
            self.current()?;
            lease::prepare(&parent, self.expected.map(|record| record.lease))?
        };
        if self.existing.is_none() {
            self.extraction.write_if_current(cancel, || {
                self.current().map_err(|_| ExtractionError::Changed)?;
                lease::confirm(&parent, lease).map_err(|_| ExtractionError::Changed)
            })?;
        }
        self.open(lease, cancel)
    }

    fn open(self, lease: [u8; 16], cancel: &AtomicBool) -> Result<GenerationCandidate<'s>> {
        let directory = self.extraction.verified_directory(cancel)?;
        let payload = Sha256::new()
            .chain_update(b"slingy-generation-content-v1")
            .chain_update(self.id.to_le_bytes())
            .chain_update(self.layout)
            .chain_update(lease::identity(&directory)?)
            .finalize()
            .into();
        if self.existing.is_some_and(|source| source.lease != lease) {
            return Err(Error::Changed);
        }
        lease::confirm(&self.selection.review.task.directory()?, lease)?;
        self.current()?;
        Ok(GenerationCandidate {
            proposal: Rc::new(self),
            directory: Arc::new(directory),
            lease,
            payload,
        })
    }
}

impl GenerationCandidate<'_> {
    /// Choose a matching approved worker for a recheck or restore. This
    /// compares the prepared runtime with the selected checkpoint, even
    /// when newer input revisions require a fresh result. It grants no
    /// authority to run or activate a generation. Errors must stop selection.
    pub fn matches_runtime_approved(&self, bindings: GenerationBindings<'_>) -> Result<bool> {
        Ok(self
            .matching_provider_approved(bindings, &[bindings.provider])?
            .is_some())
    }

    /// Compare one to 32 distinct, nonzero approved provider fingerprints
    /// with the selected checkpoint in a single pass over the tools and inputs.
    /// Only the listed providers are considered. The returned index is in
    /// that list, or None when the checkpoint matches none of them.
    ///
    /// This does not verify readiness. Set the chosen provider in the
    /// bindings and call [Self::verify_approved] before running the trial.
    pub fn matching_provider_approved(
        &self,
        bindings: GenerationBindings<'_>,
        providers: &[[u8; 32]],
    ) -> Result<Option<usize>> {
        let source = self.proposal.existing.ok_or(Error::NoActiveGeneration)?;
        self.proposal.current()?;
        self.check_inputs(bindings)?;
        let selected = bindings
            .matching_provider(providers, |runtime| self.content(runtime) == source.content)
            .map_err(|_| Error::Bindings)?;
        self.proposal.current()?;
        Ok(selected)
    }

    fn check_inputs(&self, bindings: GenerationBindings<'_>) -> Result<()> {
        let plan = self.proposal.selection.plan();
        if plan.case.is_some() && bindings.inputs.is_empty() {
            return Err(Error::Bindings);
        }
        Ok(())
    }

    fn content(&self, runtime: [u8; 32]) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"slingy-generation-runtime-v1")
            .chain_update(self.payload)
            .chain_update(runtime)
            .finalize()
            .into()
    }

    fn evidence(&self, bindings: GenerationBindings<'_>) -> Result<Proof> {
        self.check_inputs(bindings)?;
        let (runtime, inputs) = bindings.evidence().map_err(|_| Error::Bindings)?;
        let content = self.content(runtime);
        if self
            .proposal
            .existing
            .is_some_and(|source| source.content != content)
        {
            return Err(Error::Changed);
        }
        let plan = self.proposal.selection.plan();
        let evidence = Sha256::new()
            .chain_update(b"slingy-generation-readiness-v1")
            .chain_update(content)
            .chain_update(plan.generation_evidence().ok_or(Error::Changed)?)
            .chain_update(inputs)
            .finalize()
            .into();
        Ok(Proof { content, evidence })
    }

    fn inspect(&self, bindings: GenerationBindings<'_>, cancel: &AtomicBool) -> Result<Proof> {
        running(cancel)?;
        self.proposal.current()?;
        let directory = self.proposal.extraction.verified_directory(cancel)?;
        if lease::identity(&directory)? != lease::identity(&self.directory)? {
            return Err(Error::Changed);
        }
        let evidence = self.evidence(bindings)?;
        lease::confirm(
            &self.proposal.selection.review.task.directory()?,
            self.lease,
        )?;
        self.proposal.current()?;
        running(cancel)?;
        Ok(evidence)
    }
}

impl CheckedGeneration<'_> {
    /// Recheck under current authority. Only the short registry transaction
    /// switches the head. A lost response can be reconciled by comparing the
    /// exact proposed checkpoint against its revision before retrying.
    pub fn activate_approved(
        &self,
        bindings: GenerationBindings<'_>,
        coexistence: Coexistence,
        cancel: &AtomicBool,
    ) -> Result<GenerationCheckpoint> {
        if !self
            .candidate
            .inspect(bindings, cancel)?
            .matches(self.record)
        {
            return Err(Error::Changed);
        }
        let proposal = &self.candidate.proposal;
        let selection = proposal.selection;
        let task = &selection.review.task;
        let _operation = task.begin_operation(|fresh| selection.pins(fresh).is_ok())?;
        let _lease = Lease::acquire(
            &task.directory()?,
            self.record.lease,
            coexistence == Coexistence::RequireIdle,
        )?;
        proposal.current()?;
        running(cancel)?;
        if proposal.expected == Some(self.record) {
            return Ok(GenerationCheckpoint(self.record));
        }
        match task
            .registry
            .switch_generation(&task.claim, proposal.expected, self.record)
        {
            Ok(record) => Ok(GenerationCheckpoint(record)),
            Err(registry::Issue::Conflict) => Err(Error::Changed),
            Err(registry::Issue::Busy) => Err(Error::Registry(registry::Issue::Busy)),
            Err(_) => Err(Error::Uncertain),
        }
    }
}

//! Register an unverified Main with a new or existing definition.
//!
//! For trusted controllers only. The caller must control both private
//! directories, their ancestors, ACLs and mounts. Use [FirstSetup] for a
//! new store, [SetupStore] for known storage, or supply an independent
//! staging directory on the checkout volume. Establish an ordinary checkout
//! with no Git overrides, replacement objects, external index or redirect.
//! Repeated checks of the index and HEAD cannot exclude concurrent edits.
//! The Git check requires permission to read the index, HEAD, the current
//! branch, packed refs, pack indexes, and the current commit and root tree.
//! It does not invoke Git, walk history or follow deltas to other objects.
//!
//! [adopt_local] records an existing definition without installing a draft
//! or opening the Git index and object database. [register_local] and
//! [resume_local] handle creation. Approval is a one-use decision
//! supplied by the controller after an interactive review. A database row,
//! serialised preview or previous invocation can never supply that decision.
//! [local_history] reads an existing registry without journal recovery.
use super::registry::{self, Claim, Registry, Target};
use super::{AdoptionReview, ProjectLocation, RootRelationship, recovery};
use crate::private_directory;
use recovery::{InputStatus, Placement, PreparedDefinition, SetupEvidence};
use rustix::fs::{RenameFlags, fsync, renameat_with};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use slingy_core::inspection::adoption::Draft;
use std::fmt;
use std::fs::File;

pub(crate) mod access;
mod git_review;
mod index;
mod layout;
mod new_definition;
mod resume;
mod state;
pub use git_review::GitReview;
pub use index::git_overrides;
pub use layout::bag;
pub use layout::generation;
pub use layout::{
    ExistingProposal, LocalWheelProposal, OfflineInventory, OfflineStatus, OfflineTransfer,
    OfflineWheel, OfflineWheelProposal, PendingSetup, RecoveryReview, RegisteredExtraction,
    RetainedBuildProposal, Retention, SetupStore, StagedBuilds, StoreProposal,
    WheelPreparationError, WheelProposal,
};
pub use new_definition::{NewDefinitionError, NewDefinitionProposal};
pub use resume::{InstallationReview, RegistrationReview};
pub use state::{
    FirstSetup, HistoryIssue, LocalAdoption, LocalIssue, LocalMain, LocalRecovery, LocalReview,
    RecoveryStep, ResumeOutcome, adopt_local, local_history, preview_storage, register_local,
    resume_local,
};
#[cfg(test)]
mod tests;
pub use registry::Registration;

/// Adopting the working files can never complete another operation or
/// replace a registration. Existing receipts only describe initial setup.
#[derive(Debug, PartialEq, Eq)]
pub enum AdoptOutcome {
    Registered(Registration),
    AlreadyRegistered(Registration),
    Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue {
    Location,
    Changed,
    Git,
    Occupied,
    Registry(registry::Issue),
    Staging(recovery::Issue),
    /// The rename or commit may have taken effect. Look up the result
    /// before doing anything else. Never repeat a move or remove a file.
    Reconcile,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Location => "setup needs separate, stable private directories",
            Self::Changed => "the draft or its inputs changed, review setup again",
            Self::Git => "cannot confirm the definition name is free in the Git index and HEAD",
            Self::Occupied => "the definition or a private setup location is already occupied",
            Self::Registry(issue) => return issue.fmt(f),
            Self::Staging(issue) => return issue.fmt(f),
            Self::Reconcile => "setup may have taken effect, check registration and both file locations before continuing",
        })
    }
}

impl std::error::Error for Issue {}

/// A proposal holds the exact draft, live directory guards and the expected
/// presence or absence of the registry. Dropping it has no side effects.
#[must_use]
pub struct Proposal<'a> {
    home: Option<&'a ProjectLocation>,
    state: &'a ProjectLocation,
    staging: &'a ProjectLocation,
    review: &'a AdoptionReview<'a>,
    draft: &'a Draft,
    target: Target,
    staging_id: [u8; 32],
    process: u32,
}

/// Consumed by staging. Dropping before staging creates nothing.
#[must_use]
pub struct Approved<'a>(Proposal<'a>);

/// Holds the operation lock until registration or drop. Unfinished work
/// stays pending. The registry itself is unlocked between short transactions.
#[must_use]
pub struct Staged<'a> {
    proposal: Proposal<'a>,
    registry: Registry<'a>,
    claim: Claim,
    prepared: PreparedDefinition<'a>,
}

impl fmt::Debug for Proposal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Proposal [private]")
    }
}
impl fmt::Debug for Approved<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Approved [private]")
    }
}
impl fmt::Debug for Staged<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Staged [private]")
    }
}

fn staging_identity(
    state: &ProjectLocation,
    staging: &ProjectLocation,
    checkout: &ProjectLocation,
) -> Result<[u8; 32], Issue> {
    let handle = staging
        .project()
        .root
        .try_clone()
        .map_err(|_| Issue::Location)?;
    let directory = File::from(handle);
    if !private_directory(&directory)
        || !access::permits(&directory, true)
        || !staging.outside_project_markers()
        || staging.project().device != checkout.project().device
        || staging.relationship(state) != Ok(RootRelationship::Separate)
        || staging.relationship(checkout) != Ok(RootRelationship::Separate)
    {
        return Err(Issue::Location);
    }
    Ok(registry::chain(staging)
        .map_err(Issue::Registry)?
        .finalize()
        .into())
}

impl<'a> Proposal<'a> {
    /// Only a newly inferred single-file definition qualifies. This does
    /// not connect to SQLite, inspect Git metadata or create any files.
    pub fn new(
        state: &'a ProjectLocation,
        staging: &'a ProjectLocation,
        review: &'a AdoptionReview<'a>,
    ) -> Result<Self, Issue> {
        let draft = review.recheck_draft().map_err(|_| Issue::Changed)?;
        let checkout = review.location;
        let proposal = Self {
            home: None,
            state,
            staging,
            review,
            draft,
            target: Target::inspect(state, checkout).map_err(Issue::Registry)?,
            staging_id: staging_identity(state, staging, checkout)?,
            process: std::process::id(),
        };
        check_empty(staging)?;
        Ok(proposal)
    }

    pub fn draft(&self) -> &Draft {
        self.draft
    }

    pub fn creates_registry(&self) -> bool {
        self.target.creates_database()
    }

    /// The controller must obtain explicit permission for the Git check
    /// described in the module documentation and to write
    /// private state, create this exact definition and register the original
    /// folder. No Git writes, installs or execution are included.
    pub fn approve(self) -> Approved<'a> {
        Approved(self)
    }

    fn check_locations(&self) -> Result<(), Issue> {
        if let Some(home) = self.home {
            layout::check_home(home, self.review.location)?;
        }
        if self.process != std::process::id()
            || staging_identity(self.state, self.staging, self.review.location)? != self.staging_id
        {
            return Err(Issue::Location);
        }
        Ok(())
    }

    fn bind(
        &self,
        operation: u128,
        project: [u8; 16],
        main: [u8; 16],
    ) -> Result<Claim, registry::Issue> {
        let report = self.review.report();
        let [manifest] = report.manifests.as_slice() else {
            return Err(registry::Issue::Conflict);
        };
        let mut claim = Claim {
            operation,
            project,
            main,
            name: manifest
                .metadata
                .name
                .clone()
                .ok_or(registry::Issue::Conflict)?,
            staging: self.staging_id,
            staging_tree: registry::DirectoryTree::read(self.staging)?,
            created_registry: self.creates_registry(),
            fingerprint: [0; 32],
            gaps: u32::try_from(report.diagnostics.len() + report.diagnostics_omitted)
                .map_err(|_| registry::Issue::Invalid)?,
        };
        let inputs = self
            .review
            .adoption()
            .draft_fingerprint(operation)
            .ok_or(registry::Issue::Conflict)?;
        claim.fingerprint = fingerprint(
            &claim,
            inputs,
            [self.state, self.staging, self.review.location],
        );
        Ok(claim)
    }
}

fn check_empty(staging: &ProjectLocation) -> Result<(), Issue> {
    let entries =
        rustix::fs::Dir::read_from(&staging.project().root).map_err(|_| Issue::Location)?;
    for entry in entries {
        let entry = entry.map_err(|_| Issue::Location)?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            return Err(Issue::Occupied);
        }
    }
    Ok(())
}

// Bind the private review and all three verified paths to exactly these
// effects. Names and timestamps cannot authorise execution.
fn fingerprint(claim: &Claim, inputs: [u8; 32], locations: [&ProjectLocation; 3]) -> [u8; 32] {
    bind_effects(
        b"slingy-setup-create-definition-register-main-v1",
        claim,
        inputs,
        locations,
    )
}

fn bind_effects(
    domain: &[u8],
    claim: &Claim,
    inputs: [u8; 32],
    locations: [&ProjectLocation; 3],
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update([claim.created_registry as u8]);
    digest.update(claim.operation.to_le_bytes());
    digest.update(claim.project);
    digest.update(claim.main);
    digest.update(claim.staging);
    digest.update(claim.gaps.to_le_bytes());
    digest.update((claim.name.len() as u64).to_le_bytes());
    digest.update(claim.name.as_bytes());
    digest.update(inputs);
    for location in locations {
        let path = location.normalized_path();
        let bytes = path.as_os_str().as_encoded_bytes();
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    digest.finalize().into()
}

impl<'a> Approved<'a> {
    /// Recheck before reserving and again before writing the draft privately.
    /// A failure after reservation leaves evidence for independent inspection.
    pub fn stage(self) -> Result<Staged<'a>, Issue> {
        let proposal = self.0;
        proposal.check_locations()?;
        check_empty(proposal.staging)?;
        let review = proposal.review;
        review.recheck_draft().map_err(|_| Issue::Changed)?;
        index::check(review.location)?;
        let mut registry = proposal
            .target
            .connect(proposal.state, review.location)
            .map_err(Issue::Registry)?;
        let claim = registry
            .claim(&proposal.target, |id, project, main| {
                proposal.bind(id, project, main)
            })
            .map_err(Issue::Registry)?;
        proposal.check_locations()?;
        let prepared = recovery::stage_definition(review, proposal.staging, claim.operation)
            .map_err(Issue::Staging)?;
        Ok(Staged {
            proposal,
            registry,
            claim,
            prepared,
        })
    }
}

impl Staged<'_> {
    /// Install only if the name is still absent. Any uncertainty after
    /// attempting the move preserves both the checkout and private evidence.
    /// A successful registration carries no execution or verification grant.
    pub fn register(mut self) -> Result<Registration, Issue> {
        self.install()?;
        self.finish()
    }

    fn install(&self) -> Result<(), Issue> {
        let review = self.proposal.review;
        let checkout = review.location;
        self.proposal.check_locations()?;
        review.recheck_draft().map_err(|_| Issue::Changed)?;
        index::check(checkout)?;
        self.registry
            .confirm(&self.claim)
            .map_err(Issue::Registry)?;
        if self.prepared.placement().map_err(Issue::Staging)? != Placement::Staged {
            return Err(Issue::Reconcile);
        }
        install_definition(self.proposal.staging, checkout)
    }

    fn finish(&mut self) -> Result<Registration, Issue> {
        self.proposal
            .check_locations()
            .map_err(|_| Issue::Reconcile)?;
        index::check(self.proposal.review.location).map_err(|_| Issue::Reconcile)?;
        if self.prepared.recheck_inputs()
            != Ok(SetupEvidence {
                placement: Placement::InCheckout,
                inputs: InputStatus::Match,
            })
        {
            return Err(Issue::Reconcile);
        }
        self.registry
            .publish(&self.claim)
            .map_err(|_| Issue::Reconcile)
    }
}

// Keep initial setup and recovery on exactly the same exclusive move.
fn install_definition(staging: &ProjectLocation, checkout: &ProjectLocation) -> Result<(), Issue> {
    let source = &staging.project().root;
    let destination = &checkout.project().root;
    renameat_with(
        source,
        "pending",
        destination,
        ".slingy",
        RenameFlags::NOREPLACE,
    )
    .map_err(|e| {
        if e == Errno::EXIST {
            Issue::Occupied
        } else {
            Issue::Reconcile
        }
    })?;
    sync_directories(staging, checkout)
}

fn sync_directories(staging: &ProjectLocation, checkout: &ProjectLocation) -> Result<(), Issue> {
    fsync(&checkout.project().root)
        .and_then(|()| fsync(&staging.project().root))
        .map_err(|_| Issue::Reconcile)?;
    Ok(())
}

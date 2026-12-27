//! One current setup per checkout under an independently trusted home.
//! Derive one opaque child name, never enumerate candidates or follow a
//! path supplied by the checkout, database or interrupted operation.
use super::{
    AdoptOutcome, AdoptionReview, Claim, Draft, InstallationReview, Issue, ProjectLocation,
    Proposal, Registration, RegistrationReview, Registry, RootRelationship, Target, index,
    private_directory, recovery, registry, staging_identity,
};
use rustix::fs::{Mode, fsync, mkdirat};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::fs::File;

pub mod bag;
#[cfg(test)]
mod tests;
mod wheel;
pub use wheel::generation;
pub use wheel::{
    LocalWheelProposal, OfflineInventory, OfflineStatus, OfflineTransfer, OfflineWheel,
    OfflineWheelProposal, RegisteredExtraction, RetainedBuildProposal, Retention, StagedBuilds,
    WheelPreparationError, WheelProposal,
};

/// A trusted, dedicated 0700 installation directory with a fixed private
/// `registry` child. The caller must establish ownership of this home and
/// protect its ancestors, ACLs and mount points throughout use. Never select
/// this directory from a project's settings. This API creates neither root.
pub struct SetupStore<'a> {
    home: &'a ProjectLocation,
    state: ProjectLocation,
}

/// No directory, registry or file has been created. The live review holds
/// the private binding warnings and the exact definition the caller displays.
#[must_use]
pub struct StoreProposal<'a> {
    store: &'a SetupStore<'a>,
    review: &'a AdoptionReview<'a>,
    draft: &'a Draft,
    target: Target,
    name: String,
    process: u32,
}

/// A trusted controller's proposal for a project with existing definitions.
/// As with [StoreProposal], this only inspects metadata and the checkout.
#[must_use]
pub struct ExistingProposal<'a> {
    store: &'a SetupStore<'a>,
    review: &'a AdoptionReview<'a>,
    target: Target,
    process: u32,
}

impl ExistingProposal<'_> {
    pub fn creates_registry(&self) -> bool {
        self.target.creates_database()
    }

    /// Requires approval for the observed inputs, the existing or new
    /// registry and a dedicated private folder. Never installs anything.
    pub fn approve_registration(self) -> Result<AdoptOutcome, Issue> {
        if self.process != std::process::id() {
            return Err(Issue::Location);
        }
        self.review.recheck_existing().map_err(|_| Issue::Changed)?;
        self.store.adopt(self.review, self.target)
    }
}

/// The directory was located independently. Its contents still need review.
pub struct PendingSetup<'a> {
    store: &'a SetupStore<'a>,
    checkout: &'a ProjectLocation,
    staging: ProjectLocation,
    claim: Claim,
}

/// Fresh, mutually exclusive decisions. Neither restores an old approval.
#[must_use]
pub enum RecoveryReview<'a> {
    Install(InstallationReview<'a>),
    Register(RegistrationReview<'a>),
}

fn check_private(location: &ProjectLocation) -> Result<(), Issue> {
    location.recheck().map_err(|_| Issue::Location)?;
    let dir = location
        .project()
        .root
        .try_clone()
        .map_err(|_| Issue::Location)?;
    if !private_directory(&File::from(dir))
        || !super::access::permits(&location.project().root, true)
        || !location.outside_project_markers()
    {
        return Err(Issue::Location);
    }
    Ok(())
}

pub(super) fn check_home(home: &ProjectLocation, checkout: &ProjectLocation) -> Result<(), Issue> {
    check_private(home)?;
    if home.project().device != checkout.project().device
        || home.relationship(checkout) != Ok(RootRelationship::Separate)
    {
        return Err(Issue::Location);
    }
    Ok(())
}

fn child(home: &ProjectLocation, name: &str) -> Result<ProjectLocation, Issue> {
    let selected =
        ProjectLocation::open(&home.normalized_path().join(name)).map_err(|_| Issue::Location)?;
    check_private(&selected)?;
    // Require the child reached through the pinned parent to be this
    // selection, including when opening the home through a normalised path.
    let entry = home
        .project()
        .lookup(name)
        .map_err(|_| Issue::Location)?
        .ok_or(Issue::Location)?;
    let actual = rustix::fs::fstat(&selected.project().root).map_err(|_| Issue::Location)?;
    if entry.info.st_ino != actual.st_ino
        || selected.project().device != home.project().device
        || home.relationship(&selected) != Ok(RootRelationship::Ancestor)
    {
        return Err(Issue::Location);
    }
    Ok(selected)
}

// Only internal, fixed single components and opaque derived names. Keep
// the parent pinned through exclusive creation, sync and identity checks.
pub(super) fn create_child(home: &ProjectLocation, name: &str) -> Result<ProjectLocation, Issue> {
    if name.is_empty() || name.contains('/') || matches!(name, "." | "..") {
        return Err(Issue::Location);
    }
    home.recheck().map_err(|_| Issue::Location)?;
    let parent = &home.project().root;
    if !super::access::permits(parent, false) {
        return Err(Issue::Location);
    }
    mkdirat(parent, name, Mode::RWXU).map_err(|error| match error {
        Errno::EXIST => Issue::Occupied,
        _ => Issue::Registry(registry::Issue::Storage),
    })?;
    fsync(parent).map_err(|_| Issue::Reconcile)?;
    child(home, name)
}

impl<'a> SetupStore<'a> {
    /// Pin both directories without opening a database or creating anything.
    pub fn open(home: &'a ProjectLocation) -> Result<Self, Issue> {
        check_private(home)?;
        Ok(Self {
            home,
            state: child(home, "registry")?,
        })
    }

    pub(super) fn create(home: &'a ProjectLocation) -> Result<Self, Issue> {
        check_private(home)?;
        Ok(Self {
            home,
            state: create_child(home, "registry")?,
        })
    }

    fn check(&self, checkout: &ProjectLocation) -> Result<(), Issue> {
        check_home(self.home, checkout)?;
        check_private(&self.state)
    }

    // The hint only finds a candidate. Both the registry and the separate
    // intent must still agree on the actual file, directory and operation.
    fn name(&self, checkout: &ProjectLocation) -> Result<String, Issue> {
        self.check(checkout)?;
        let digest = Sha256::new()
            .chain_update(b"slingy-private-stage-v1")
            .chain_update(
                registry::chain(self.home)
                    .map_err(Issue::Registry)?
                    .finalize(),
            )
            .chain_update(
                registry::chain(checkout)
                    .map_err(Issue::Registry)?
                    .finalize(),
            )
            .finalize();
        let mut name = String::from("setup-");
        for byte in digest {
            write!(&mut name, "{byte:02x}").expect("writing to a string cannot fail");
        }
        Ok(name)
    }

    /// Review a fresh setup. Even an empty, unclaimed child needs separate
    /// investigation. Never adopt it based on its name alone.
    pub fn propose<'b>(
        &'b self,
        review: &'b AdoptionReview<'b>,
    ) -> Result<StoreProposal<'b>, Issue> {
        let name = self.name(review.location)?;
        let draft = review.recheck_draft().map_err(|_| Issue::Changed)?;
        let target = Target::inspect(&self.state, review.location).map_err(Issue::Registry)?;
        if !matches!(self.home.project().lookup(&name), Ok(None)) {
            return Err(Issue::Occupied);
        }
        Ok(StoreProposal {
            store: self,
            review,
            draft,
            target,
            name,
            process: std::process::id(),
        })
    }

    /// Look up the receipt in an existing registry. No staging directory or
    /// current definition is needed. SQLite may recover a rollback journal.
    pub fn registered(&self, checkout: &ProjectLocation) -> Result<Option<Registration>, Issue> {
        self.check(checkout)?;
        Registry::open(&self.state, checkout)
            .and_then(|r| r.registered())
            .map_err(Issue::Registry)
    }

    /// Propose adopting a live definition in a known installation. Check
    /// [ExistingProposal::creates_registry] against the installation's
    /// expected state before approval. A missing database is only valid
    /// for a newly provisioned store.
    pub fn propose_existing<'b>(
        &'b self,
        review: &'b AdoptionReview<'b>,
    ) -> Result<ExistingProposal<'b>, Issue> {
        self.check(review.location)?;
        review.recheck_existing().map_err(|_| Issue::Changed)?;
        let target = Target::inspect(&self.state, review.location).map_err(Issue::Registry)?;
        Ok(ExistingProposal {
            store: self,
            review,
            target,
            process: std::process::id(),
        })
    }

    // A live proposal pins the database or its absence in a fresh store.
    fn adopt(&self, review: &AdoptionReview<'_>, expected: Target) -> Result<AdoptOutcome, Issue> {
        let checkout = review.location;
        self.check(checkout)?;
        let _writer = registry::DirectoryLock::acquire(self.home).map_err(Issue::Registry)?;
        let target = Target::inspect(&self.state, checkout).map_err(Issue::Registry)?;
        if expected != target {
            return Err(Issue::Changed);
        }
        let mut registry = target
            .connect(&self.state, checkout)
            .map_err(Issue::Registry)?;
        if let Some(receipt) = registry.registered().map_err(Issue::Registry)? {
            return Ok(AdoptOutcome::AlreadyRegistered(receipt));
        }
        if registry.pending().map_err(Issue::Registry)?.is_some() {
            return Ok(AdoptOutcome::Pending);
        }
        registry.check_available().map_err(Issue::Registry)?;
        let name = self.name(checkout)?;
        review.recheck_existing().map_err(|_| Issue::Changed)?;
        // Reserve a separate directory for this checkout, just as for
        // first-time creation. Never borrow another setup's old directory.
        let staging = create_child(self.home, &name)?;
        self.check(checkout)?;
        let staging_id = staging_identity(&self.state, &staging, checkout)?;
        let staging_tree = registry::DirectoryTree::read(&staging).map_err(Issue::Registry)?;
        super::check_empty(&staging)?;
        let report = review.report();
        let gaps = u32::try_from(report.diagnostics.len() + report.diagnostics_omitted)
            .map_err(|_| Issue::Changed)?;
        let existing = review.recheck_existing().map_err(|_| Issue::Changed)?;
        registry
            .adopt(&target, |operation, project, main| {
                let inputs = review
                    .adoption()
                    .existing_fingerprint(operation)
                    .ok_or(registry::Issue::Conflict)?;
                let mut claim = Claim {
                    operation,
                    project,
                    main,
                    name: existing.project.clone(),
                    staging: staging_id,
                    staging_tree,
                    created_registry: target.creates_database(),
                    fingerprint: [0; 32],
                    gaps,
                };
                claim.fingerprint = super::bind_effects(
                    b"slingy-setup-preserve-definitions-register-main-v1",
                    &claim,
                    inputs,
                    [&self.state, &staging, checkout],
                );
                Ok(claim)
            })
            .map(AdoptOutcome::Registered)
            .map_err(|_| Issue::Reconcile)
    }

    /// Locate a bound pending operation in an existing registry. Never
    /// allocate a replacement for a missing or ambiguous directory.
    pub fn pending<'b>(&'b self, checkout: &'b ProjectLocation) -> Result<PendingSetup<'b>, Issue> {
        self.check(checkout)?;
        let registry = Registry::open(&self.state, checkout).map_err(Issue::Registry)?;
        self.pending_in(checkout, &registry)
    }

    pub(super) fn pending_in<'b>(
        &'b self,
        checkout: &'b ProjectLocation,
        registry: &Registry<'_>,
    ) -> Result<PendingSetup<'b>, Issue> {
        let claim = registry.pending_claim().map_err(Issue::Registry)?;
        let staging = self.bound_staging(checkout, &claim)?;
        Ok(PendingSetup {
            store: self,
            checkout,
            staging,
            claim,
        })
    }

    fn bound_staging(
        &self,
        checkout: &ProjectLocation,
        claim: &Claim,
    ) -> Result<ProjectLocation, Issue> {
        let staging = child(self.home, &self.name(checkout)?)?;
        if staging_identity(&self.state, &staging, checkout)? != claim.staging
            || registry::DirectoryTree::read(&staging).map_err(Issue::Registry)?
                != claim.staging_tree
        {
            return Err(Issue::Location);
        }
        Ok(staging)
    }
}

impl StoreProposal<'_> {
    pub fn draft(&self) -> &Draft {
        self.draft
    }

    pub fn creates_registry(&self) -> bool {
        self.target.creates_database()
    }

    /// Only after approval of the proposed child, registry, Git check,
    /// displayed file and Main registration. A failure can leave an empty
    /// child or pending setup. Never remove either automatically.
    pub fn approve_installation(self) -> Result<Registration, Issue> {
        // Two different first projects could both see a missing registry
        // and create private children before either reserves its checkout.
        // Serialize local setup only after approval. Never wait for a lock.
        self.store.check(self.review.location)?;
        let _writer = registry::DirectoryLock::acquire(self.store.home).map_err(Issue::Registry)?;
        let staging = self.allocate()?;
        self.proposal(&staging)?.approve().stage()?.register()
    }

    fn allocate(&self) -> Result<ProjectLocation, Issue> {
        let checkout = self.review.location;
        let store = self.store;
        if self.process != std::process::id() || store.name(checkout)? != self.name {
            return Err(Issue::Location);
        }
        self.review.recheck_draft().map_err(|_| Issue::Changed)?;
        index::check(checkout)?;
        if !self.creates_registry() {
            self.target
                .connect(&store.state, checkout)
                .and_then(|r| r.check_available())
                .map_err(Issue::Registry)?;
        }
        store.check(checkout)?;
        if Target::inspect(&store.state, checkout).map_err(Issue::Registry)? != self.target {
            return Err(Issue::Changed);
        }
        create_child(store.home, &self.name)
    }

    fn proposal<'a>(&'a self, staging: &'a ProjectLocation) -> Result<Proposal<'a>, Issue> {
        self.store.check(self.review.location)?;
        let mut proposal = Proposal::new(&self.store.state, staging, self.review)?;
        if proposal.target != self.target {
            return Err(Issue::Changed);
        }
        proposal.home = Some(self.store.home);
        Ok(proposal)
    }
}

impl PendingSetup<'_> {
    /// Requires current permission to inspect the private operation,
    /// checkout and Git metadata including packed refs and pack indexes. A concurrent move
    /// invalidates this attempt.
    pub fn review(&self) -> Result<RecoveryReview<'_>, Issue> {
        self.store.check(self.checkout)?;
        let registry = Registry::open(&self.store.state, self.checkout).map_err(Issue::Registry)?;
        self.review_in(registry)
    }

    pub(super) fn review_in<'a>(
        &'a self,
        registry: Registry<'a>,
    ) -> Result<RecoveryReview<'a>, Issue> {
        self.store.check(self.checkout)?;
        let placement =
            recovery::observe_definition(self.checkout, &self.staging, self.claim.operation)
                .map_err(Issue::Staging)?;
        super::resume::for_store(
            self.store.home,
            &self.store.state,
            &self.staging,
            self.checkout,
            &self.claim,
            placement,
            registry,
        )
    }

    pub(super) fn inspection_gaps(&self) -> u32 {
        self.claim.gaps
    }
}

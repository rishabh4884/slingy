//! Restore the interrupted operation's evidence, never its permission.
//! Each approval covers exactly one observed placement. A late move
//! invalidates the decision instead of silently changing its scope.
use super::{
    Claim, Draft, Issue, Placement, ProjectLocation, Registration, Registry, fingerprint, index,
    install_definition, staging_identity, sync_directories,
};
use crate::recovery::{Checked, Reopened};
use slingy_core::inspection::adoption::Bindings;
use std::fmt;

/// A new decision to record Main for an already installed file.
/// This approval can never move a definition into the checkout.
#[must_use]
pub struct RegistrationReview<'a>(Review<'a>);

/// A new decision to create the reviewed definition and record Main.
/// The file must still be private, and the destination must remain absent.
#[must_use]
pub struct InstallationReview<'a>(Review<'a>);

pub(super) fn for_store<'a>(
    home: &'a ProjectLocation,
    state: &'a ProjectLocation,
    staging: &'a ProjectLocation,
    checkout: &'a ProjectLocation,
    claim: &Claim,
    expected: Placement,
    registry: Registry<'a>,
) -> Result<super::RecoveryReview<'a>, Issue> {
    let mut review = Review::with_registry(state, staging, checkout, expected, registry)?;
    if review.source.claim != *claim {
        return Err(Issue::Changed);
    }
    review.source.home = Some(home);
    review.source.check_locations()?;
    Ok(match expected {
        Placement::Staged => super::RecoveryReview::Install(InstallationReview(review)),
        Placement::InCheckout => super::RecoveryReview::Register(RegistrationReview(review)),
    })
}

struct Review<'a> {
    source: Source<'a>,
    checked: Checked,
    registry: Registry<'a>,
}

struct Source<'a> {
    home: Option<&'a ProjectLocation>,
    state: &'a ProjectLocation,
    staging: &'a ProjectLocation,
    checkout: &'a ProjectLocation,
    claim: Claim,
    process: u32,
    expected: Placement,
}

impl fmt::Debug for RegistrationReview<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RegistrationReview [private]")
    }
}

impl fmt::Debug for InstallationReview<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InstallationReview [private]")
    }
}

impl<'a> RegistrationReview<'a> {
    /// The caller needs current permission to inspect the checkout, Git metadata
    /// including packed refs and pack indexes, and private setup state under the restrictions
    /// of a new proposal. SQLite may recover its journal. No setup step is replayed.
    pub fn new(
        state: &'a ProjectLocation,
        staging: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
    ) -> Result<Self, Issue> {
        Review::new(state, staging, checkout, Placement::InCheckout).map(Self)
    }

    pub fn draft(&self) -> &Draft {
        &self.0.checked.draft
    }
    pub fn bindings(&self) -> &Bindings {
        &self.0.checked.bindings
    }

    /// Call only after fresh approval. Reacquire ownership, sync both
    /// directories in case the original process died during the move, then
    /// recheck the exact files and inputs before recording the original IDs.
    /// After an uncertain result, look up the receipt before retrying.
    pub fn approve_registration(self) -> Result<Registration, Issue> {
        let mut review = self.0;
        let source = &review.source;
        let installed = source.acquire()?;
        review
            .registry
            .confirm(&source.claim)
            .map_err(Issue::Registry)?;
        sync_directories(source.staging, source.checkout)?;
        installed
            .check(Some(&review.checked))
            .map_err(Issue::Staging)?;
        review.publish()
    }
}

impl<'a> InstallationReview<'a> {
    /// Inspect a still-private draft under the same caller requirements as
    /// [RegistrationReview::new]. Drop the review to leave setup pending.
    pub fn new(
        state: &'a ProjectLocation,
        staging: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
    ) -> Result<Self, Issue> {
        Review::new(state, staging, checkout, Placement::Staged).map(Self)
    }

    pub fn draft(&self) -> &Draft {
        &self.0.checked.draft
    }
    pub fn bindings(&self) -> &Bindings {
        &self.0.checked.bindings
    }

    /// Only after fresh approval to create the displayed file and register
    /// Main. No move is retried on error. Always inspect uncertain results.
    pub fn approve_installation(self) -> Result<Registration, Issue> {
        let mut review = self.0;
        let source = &review.source;
        let mut staged = source.acquire()?;
        staged
            .check(Some(&review.checked))
            .map_err(Issue::Staging)?;
        review
            .registry
            .confirm(&source.claim)
            .map_err(Issue::Registry)?;
        source.check_locations()?;
        index::check(source.checkout)?;
        install_definition(source.staging, source.checkout)?;
        source.check_locations().map_err(|_| Issue::Reconcile)?;
        index::check(source.checkout).map_err(|_| Issue::Reconcile)?;
        staged.after_install().map_err(|_| Issue::Reconcile)?;
        review.publish()
    }
}

impl<'a> Review<'a> {
    fn new(
        state: &'a ProjectLocation,
        staging: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
        expected: Placement,
    ) -> Result<Self, Issue> {
        let registry = Registry::open(state, checkout).map_err(Issue::Registry)?;
        Self::with_registry(state, staging, checkout, expected, registry)
    }

    fn with_registry(
        state: &'a ProjectLocation,
        staging: &'a ProjectLocation,
        checkout: &'a ProjectLocation,
        expected: Placement,
        registry: Registry<'a>,
    ) -> Result<Self, Issue> {
        let source = Source {
            home: None,
            state,
            staging,
            checkout,
            expected,
            claim: registry.pending_claim().map_err(Issue::Registry)?,
            process: std::process::id(),
        };
        // No operation lock or transaction survives this review.
        let checked = source.acquire()?.check(None).map_err(Issue::Staging)?;
        registry.confirm(&source.claim).map_err(Issue::Registry)?;
        Ok(Self {
            source,
            checked,
            registry,
        })
    }

    fn publish(&mut self) -> Result<Registration, Issue> {
        self.registry
            .publish(&self.source.claim)
            .map_err(|_| Issue::Reconcile)
    }
}

impl<'a> Source<'a> {
    fn check_locations(&self) -> Result<(), Issue> {
        if let Some(home) = self.home {
            super::layout::check_home(home, self.checkout)?;
        }
        if self.process != std::process::id()
            || staging_identity(self.state, self.staging, self.checkout)? != self.claim.staging
            || super::registry::DirectoryTree::read(self.staging).map_err(Issue::Registry)?
                != self.claim.staging_tree
        {
            return Err(Issue::Location);
        }
        Ok(())
    }

    fn acquire(&self) -> Result<Reopened<'a>, Issue> {
        self.check_locations()?;
        let guard = Reopened::acquire(
            self.checkout,
            self.staging,
            self.claim.operation,
            self.expected,
        )
        .map_err(Issue::Staging)?;
        // Verify the plan against the independent intent record before
        // setting aside the installed definition for a fresh discovery.
        if fingerprint(
            &self.claim,
            guard.inputs().map_err(Issue::Staging)?,
            [self.state, self.staging, self.checkout],
        ) != self.claim.fingerprint
        {
            return Err(Issue::Changed);
        }
        index::check(self.checkout)?;
        Ok(guard)
    }
}

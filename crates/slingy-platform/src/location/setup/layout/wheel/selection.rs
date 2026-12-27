//! Keep one provider's explicitly selected builds on the same task review.
//! No automatic dependency resolution, download, activation or worker launch.
use super::{
    Candidate, CopySpace, OfflineWheelProposal, Plan, ProjectLocation, Registration, StageError,
    StagedWheel, WheelChoiceError, WheelKey, WheelPreparationError as Error, WheelReview,
    retained::object_name, state,
};
use crate::RootRelationship;
use crate::staging::{
    ArchiveLimits, ExtractionError, ExtractionProposal, ExtractionTarget, WheelScheme,
    WheelSetReport, WheelSpace, review_extraction,
};
use slingy_core::inspection::plan::{ProviderRole, WheelStorageEntry};
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::sync::atomic::AtomicBool;

pub mod generation;

/// An explicit subset of one runtime's screened builds. Selecting a subset
/// does not establish completeness or authority to read the stored objects.
#[must_use]
pub struct RetainedBuildProposal<'a> {
    review: OfflineWheelProposal<'a>,
    builds: Vec<Build>,
    bytes: u64,
}

// Position in the verified inventory, never a caller-supplied index. Also
// keep the scoped key so even a different build at that position is stale.
struct Build {
    position: usize,
    key: [u8; 32],
}

impl fmt::Debug for RetainedBuildProposal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RetainedBuildProposal [private]")
    }
}

impl<'a> OfflineWheelProposal<'a> {
    /// Explicitly request a generation without installed packages. This
    /// checks the task's declared providers, never infers package freedom
    /// from missing lock entries or an empty retained inventory. The runner
    /// still has to verify the interpreter and any project input.
    pub fn select_standard_library(self) -> Result<RetainedBuildProposal<'a>, Error> {
        let proposal = RetainedBuildProposal {
            review: self,
            builds: Vec::new(),
            bytes: 0,
        };
        proposal.pins(proposal.plan())?;
        proposal.recheck()?;
        Ok(proposal)
    }

    /// Narrow the review before reading any wheel. Keep provider order and
    /// require a single interpreter, distinct distributions and one total
    /// byte budget. No alternatives are chosen on the provider's behalf.
    pub fn select_builds(self, keys: &[WheelKey<'_>]) -> Result<RetainedBuildProposal<'a>, Error> {
        if !(1..=1024).contains(&keys.len()) {
            return Err(Error::InvalidBuildSet);
        }
        let pins = self
            .plan()
            .wheel_storage_keys(self.task.storage_scope())
            .map_err(Error::Choice)?;
        let positions: HashMap<_, _> = pins
            .iter()
            .enumerate()
            .map(|(i, pin)| {
                (
                    (
                        pin.review.packages.as_str(),
                        pin.review.row,
                        pin.candidate.wheel,
                    ),
                    i,
                )
            })
            .collect();
        let mut builds = Vec::with_capacity(keys.len());
        let mut runtime = None;
        let mut identities = Vec::with_capacity(keys.len());
        let mut bytes = 0u64;
        for key in keys {
            let Some(&position) = positions.get(&(key.packages, key.row, key.wheel)) else {
                // Distinguish a missing pin from an unknown lock position.
                self.plan()
                    .select_wheel(*key, self.limit)
                    .map_err(Error::Choice)?;
                return Err(Error::Changed);
            };
            let pin = &pins[position];
            let identity = pin.candidate.identity();
            let selected = pin.review.runtime.as_str();
            if runtime.is_some_and(|earlier| earlier != selected)
                || identities
                    .iter()
                    .any(|other| identity.same_distribution(other))
            {
                return Err(Error::InvalidBuildSet);
            }
            runtime = Some(selected);
            identities.push(identity);
            bytes = bytes
                .checked_add(pin.candidate.bytes.ok_or(Error::Changed)?)
                .filter(|total| *total <= self.limit)
                .ok_or(Error::Choice(WheelChoiceError::LimitExceeded))?;
            builds.push(Build {
                position,
                key: pin.storage_key(),
            });
        }
        let proposal = RetainedBuildProposal {
            review: self,
            builds,
            bytes,
        };
        proposal.recheck()?;
        Ok(proposal)
    }
}

impl<'a> RetainedBuildProposal<'a> {
    pub fn registration(&self) -> &Registration {
        self.review.registration()
    }

    pub fn plan(&self) -> &Plan {
        self.review.plan()
    }

    pub fn required_bytes(&self) -> u64 {
        self.bytes
    }

    /// Space for the full set of temporary streams, separate from the
    /// extracted files. No retained object is opened by this observation.
    pub fn copy_space(&self) -> Result<CopySpace, Error> {
        self.recheck()?;
        CopySpace::observe(&self.review.task.staging.project().root, self.bytes)
            .map_err(Error::Stage)
    }

    fn pins<'p>(&self, plan: &'p Plan) -> Result<Vec<WheelStorageEntry<'p>>, Error> {
        if self.builds.is_empty() {
            // Reconfirm the package-free scope on every fresh review. An
            // empty selection would otherwise match any inventory below.
            if !matches!(plan.providers.as_slice(), [runtime]
                if matches!(runtime.role, ProviderRole::Runtime)
                    && matches!(runtime.name.as_str(), "cpython" | "python"))
                || !plan.wheel_reviews.is_empty()
                || !plan.manager_reviews.is_empty()
                || !plan.capabilities.is_empty()
                || plan.access.iter().any(|access| {
                    matches!(access.kind, "read_private_input" | "expose_secret")
                        || (access.kind == "read_input" && access.owners.len() > 1)
                })
                || plan.generation_evidence().is_none()
            {
                return Err(Error::InvalidBuildSet);
            }
            return Ok(Vec::new());
        }
        let pins = plan
            .wheel_storage_keys(self.review.task.storage_scope())
            .map_err(Error::Choice)?;
        if !self.builds.iter().all(|build| {
            pins.get(build.position)
                .is_some_and(|pin| pin.storage_key() == build.key)
        }) {
            return Err(Error::Changed);
        }
        Ok(pins)
    }

    fn recheck(&self) -> Result<(), Error> {
        self.review.task.recheck(|fresh| self.pins(fresh).is_ok())
    }

    /// Exact builds to display before approval, in provider order.
    pub fn selected(&self) -> Vec<(&WheelReview, &Candidate)> {
        let pins = self.pins(self.plan()).expect("immutable reviewed builds");
        self.builds
            .iter()
            .map(|build| {
                let pin = &pins[build.position];
                (pin.review, pin.candidate)
            })
            .collect()
    }

    /// After approval to copy these retained objects, verify each against
    /// its pin. No partial set escapes if a later object fails. Dropping
    /// the result closes every temporary copy.
    pub fn stage_approved(self) -> Result<StagedBuilds<'a>, Error> {
        self.stage(&mut None)
    }

    /// Like [Self::stage_approved], with the one-based position in
    /// [Self::selected] of the first missing copy. All other failures,
    /// including a corrupt copy, leave the position unset.
    pub fn stage_approved_with_missing(self) -> Result<StagedBuilds<'a>, (Error, Option<usize>)> {
        let mut missing = None;
        self.stage(&mut missing).map_err(|issue| (issue, missing))
    }

    fn stage(self, missing: &mut Option<usize>) -> Result<StagedBuilds<'a>, Error> {
        let task = &self.review.task;
        let _operation = task.begin_operation(|fresh| self.pins(fresh).is_ok())?;
        let directory = task.directory()?;
        let space = CopySpace::observe(&directory, self.bytes).map_err(Error::Stage)?;
        if !space.fits() {
            return Err(Error::Stage(StageError::InsufficientSpace(space)));
        }
        let mut staged = Vec::with_capacity(self.builds.len());
        let mut objects = Vec::with_capacity(self.builds.len());
        for (build, (_, candidate)) in self.builds.iter().zip(self.selected()) {
            let Some(object) = task.retained(object_name(build.key), candidate)? else {
                *missing = Some(staged.len() + 1);
                return Err(Error::NotRetained);
            };
            staged.push(object.stage(
                &directory,
                candidate,
                candidate.bytes.ok_or(Error::Changed)?,
            )?);
            objects.push(object);
        }
        self.recheck()?;
        for object in objects {
            object.confirm_name().map_err(|_| Error::Changed)?;
        }
        Ok(StagedBuilds {
            selection: self,
            staged,
        })
    }
}

/// Private copies tied to their original plan. They are only available to
/// the extraction review, never to a worker or an unreviewed selection.
#[must_use]
pub struct StagedBuilds<'a> {
    selection: RetainedBuildProposal<'a>,
    staged: Vec<StagedWheel>,
}

impl fmt::Debug for StagedBuilds<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StagedBuilds [private]")
    }
}

fn check_parent(
    selection: &RetainedBuildProposal<'_>,
    parent: &ProjectLocation,
) -> Result<(), Error> {
    let task = &selection.review.task;
    state::check_candidate_parent(parent)?;
    if !parent.outside_project_markers()
        || [task.checkout, task.store.home]
            .iter()
            .any(|other| parent.relationship(other) != Ok(RootRelationship::Separate))
    {
        return Err(Error::Extraction(ExtractionError::Target));
    }
    Ok(())
}

impl<'a> StagedBuilds<'a> {
    // Only a registered generation can request the package-free layout.
    // Both public archive-review entry points still require actual wheels.
    fn review_payload(
        &self,
        limits: ArchiveLimits,
        scheme: WheelScheme<'_>,
        target: ExtractionTarget<'_>,
    ) -> Result<ExtractionProposal<'_>, ExtractionError> {
        if self.selection.builds.is_empty() && self.staged.is_empty() {
            return ExtractionProposal::review_standard_library(limits, scheme, target);
        }
        let wheels = self.staged.iter().collect::<Vec<_>>();
        review_extraction(&wheels, limits, scheme, target)
    }

    /// Keep the exact task and selected builds available for the separate
    /// decision to inspect or extract the staged files.
    pub fn selection(&self) -> &RetainedBuildProposal<'a> {
        &self.selection
    }

    /// Inspect the staged archives and a controller-owned private destination
    /// separate from this checkout and its registry. The controller must
    /// exclude other writers, mounts, active environments and other projects.
    pub fn review_extraction<'s>(
        &'s self,
        limits: ArchiveLimits,
        scheme: WheelScheme<'_>,
        target: ExtractionTarget<'s, ProjectLocation>,
    ) -> Result<RegisteredExtraction<'s>, Error> {
        self.selection.recheck()?;
        check_parent(&self.selection, target.parent)?;
        let directory = File::from(
            target
                .parent
                .project()
                .root
                .try_clone()
                .map_err(|_| Error::Extraction(ExtractionError::Target))?,
        );
        let wheels = self.staged.iter().collect::<Vec<_>>();
        let proposal = review_extraction(
            &wheels,
            limits,
            scheme,
            ExtractionTarget {
                parent: &directory,
                name: target.name,
                reserved: target.reserved,
                max_directories: target.max_directories,
                reserve_bytes: target.reserve_bytes,
            },
        )
        .map_err(Error::Extraction)?;
        check_parent(&self.selection, target.parent)?;
        self.selection.recheck()?;
        Ok(RegisteredExtraction {
            selection: &self.selection,
            parent: target.parent,
            proposal,
        })
    }
}

/// One separately approved operation on the reviewed private tree.
/// A successful result never changes the registration or activates a prefix.
#[must_use]
pub struct RegisteredExtraction<'s> {
    selection: &'s RetainedBuildProposal<'s>,
    parent: &'s ProjectLocation,
    proposal: ExtractionProposal<'s>,
}

impl fmt::Debug for RegisteredExtraction<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RegisteredExtraction [private]")
    }
}

impl RegisteredExtraction<'_> {
    pub fn report(&self) -> &WheelSetReport {
        self.proposal.report()
    }

    pub fn space(&self) -> WheelSpace {
        self.proposal.space()
    }

    /// Recheck after readback, before the exclusive rename and again after
    /// publication. A stale final observation leaves an inactive candidate.
    pub fn extract_approved(self, cancel: &AtomicBool) -> Result<WheelSetReport, Error> {
        self.extract_with(cancel, || {}, || {})
    }

    // Separate hooks keep timing out of tests of the two publication
    // outcomes. Neither hook can waive a live review.
    pub(super) fn extract_with(
        self,
        cancel: &AtomicBool,
        before_rename: impl FnOnce(),
        after_rename: impl FnOnce(),
    ) -> Result<WheelSetReport, Error> {
        let selection = self.selection;
        let _operation = selection
            .review
            .task
            .begin_operation(|fresh| selection.pins(fresh).is_ok())?;
        check_parent(selection, self.parent)?;
        let current = || {
            check_parent(selection, self.parent)?;
            selection.recheck()
        };
        let report = self
            .proposal
            .extract_if_current(cancel, || {
                before_rename();
                current().map_err(|_| ExtractionError::Changed)
            })
            .map_err(Error::Extraction)?;
        after_rename();
        current().map_err(|_| Error::PublishedStale)?;
        Ok(report)
    }

    /// With approval, check the named candidate against the selected builds
    /// and confirm the task is still current. Never adopt or repair the tree.
    pub fn verify_existing_approved(self) -> Result<WheelSetReport, Error> {
        let selection = self.selection;
        let _operation = selection
            .review
            .task
            .begin_operation(|fresh| selection.pins(fresh).is_ok())?;
        check_parent(selection, self.parent)?;
        let report = self
            .proposal
            .verify_existing_approved()
            .map_err(Error::Extraction)?;
        check_parent(selection, self.parent)?;
        selection.recheck()?;
        Ok(report)
    }
}

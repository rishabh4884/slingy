//! Bind one offline trial to the exact review, source snapshots and private
//! store. The approval callback never receives a live session or a lease.
use super::imports::{self, Runtime};
use super::metrics;
use super::worker::Provider;
use super::{
    Checkpoint, GenerationError, LOCK_LIMIT, MIB, PythonWorker, Result, Review, Selection,
    SetupStore,
};
use slingy_core::inspection::plan::RequirementIssue;
use slingy_platform::python_worker::{Job, MAX_INPUT_BYTES, MAX_SCRIPT_BYTES, Output};
use slingy_platform::setup::WheelPreparationError;
use slingy_platform::setup::generation::{Coexistence, GenerationLayout};
use slingy_platform::staging::{ArchiveLimits, WheelScheme, WheelSetReport};
use slingy_platform::supervision::{DirectOutcome, DirectSession};
use slingy_platform::{GenerationBindings, ProjectLocation};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub(super) const LIBRARY: &str = "lib/site-packages";
pub(super) const LAYOUT: GenerationLayout<'static> = GenerationLayout {
    limits: ArchiveLimits {
        max_archive_bytes: LOCK_LIMIT,
        max_entries: 4096,
        max_file_bytes: 32 * MIB,
        max_expanded_bytes: 128 * MIB,
    },
    scheme: WheelScheme {
        purelib: LIBRARY,
        platlib: LIBRARY,
        scripts: "bin",
        headers: "include",
        data: "",
    },
    reserved: &["bin/python", "bin/python3"],
    max_directories: 8192,
    reserve_bytes: 16 * MIB,
};

pub(super) struct Passed<'a> {
    pub(super) proposed: Checkpoint,
    pub(super) output: Output,
    pub(super) review: &'a Review<'a>,
    pub(super) imports: Vec<imports::Match>,
    pub(super) runtime: Runtime,
    pub(super) inactive_requirements: usize,
}

// Refer to a position in the foreground review. Never put an archive's
// requirement strings, package names or URLs into redirected diagnostics.
fn requirement_error(wheel: usize, issue: RequirementIssue) -> String {
    let reason = match issue {
        RequirementIssue::Unsupported => "has a requirement Slingy cannot verify",
        RequirementIssue::Python => "requires a different Python version",
        RequirementIssue::Missing => "declares a dependency missing from its lock entry",
        RequirementIssue::Version => "requires a different version of a locked dependency",
    };
    format!(
        "Wheel {wheel} {reason}. Check its metadata against uv.lock and the selected Python. The script did not run."
    )
}

impl Review<'_> {
    // The selected builds, their verified headers and the preview share one
    // order. Only immediate children in the reviewed lock can satisfy a
    // requirement. Another package happening to bring it in is insufficient.
    fn check_requirements(&self, python: &str, report: &WheelSetReport) -> Result<usize> {
        let wheels = &self.job.wheels;
        let builds = &self.plan.wheel_reviews;
        if report.requirements().len() != wheels.len()
            || builds.len() != wheels.len()
            || builds
                .iter()
                .zip(wheels)
                .any(|(build, wheel)| build.row != wheel.row)
        {
            return Err(GenerationError::Changed.into());
        }
        let mut inactive = 0;
        for (index, fields) in report.requirements().iter().enumerate() {
            let owner = wheels[index].row;
            let linked = wheels
                .iter()
                .zip(builds)
                .filter(|(child, _)| child.required_by.contains(&owner))
                .map(|(_, build)| (build.name.as_str(), build.version.as_str()));
            // python_run rejects selected extras in both manifest and lock.
            inactive += fields
                .as_ref()
                .map_err(|&issue| issue)
                .and_then(|fields| fields.check_base(python, linked))
                .map_err(|issue| requirement_error(index + 1, issue))?;
        }
        Ok(inactive)
    }

    fn retain(&self, store: &SetupStore<'_>) -> Result<()> {
        if let Some(directory) = &self.wheel_directory {
            directory.recheck(store)?;
            for (i, wheel) in self.job.wheels.iter().enumerate() {
                let selected =
                    store.review_wheel(self.checkout, self.request, wheel.key(), LOCK_LIMIT)?;
                self.confirm_plan(selected.plan())?;
                directory
                    .bind(i, selected)?
                    .retain_approved()
                    .map_err(|issue| format!("Wheel {}   ·   {issue}", i + 1))?;
            }
            directory.recheck(store)?;
            return Ok(());
        }
        for (path, wheel) in self.options.wheels.iter().zip(&self.job.wheels) {
            let parent = path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let library = ProjectLocation::open(parent)?;
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or(WheelPreparationError::Source)?;
            let selected =
                store.review_wheel(self.checkout, self.request, wheel.key(), LOCK_LIMIT)?;
            self.confirm_plan(selected.plan())?;
            selected
                .review_local_file(&library, name)?
                .retain_approved()?;
        }
        Ok(())
    }

    pub(super) fn run_approved(
        &self,
        store: &SetupStore<'_>,
        selection: Selection,
        worker: &PythonWorker,
        cancel: &AtomicBool,
        recheck: impl Fn() -> Result<()>,
        approve: impl FnOnce(&Passed<'_>) -> Result<bool>,
    ) -> Result<Checkpoint> {
        recheck()?;
        let current = Selection::read(store, self)?;
        if current.active != selection.active || current.restore != selection.restore {
            return Err(GenerationError::Changed.into());
        }
        if let Some(directory) = &self.wheel_directory {
            directory.recheck(store)?;
        }
        let version = worker.version()?;
        if !self.plan.python_runtimes[0].accepts_python(&version) {
            return Err(format!(
                "System CPython {version} does not satisfy all declared runtime requirements"
            )
            .into());
        }
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(GenerationError::Cancelled.into());
        }
        let offline = store.review_offline_wheels(self.checkout, self.request, LOCK_LIMIT)?;
        self.confirm_plan(offline.plan())?;
        let script = self
            .checkout
            .snapshot(&self.job.script, MAX_SCRIPT_BYTES)?
            .ok_or(GenerationError::Changed)?;
        let input = self
            .job
            .input
            .as_deref()
            .map(|path| {
                self.checkout
                    .snapshot(path, MAX_INPUT_BYTES)?
                    .ok_or(slingy_platform::ReadError::Changed)
            })
            .transpose()?;
        let mut inputs = vec![&script];
        inputs.extend(input.iter());
        let executables = worker.executables();
        let original = GenerationBindings {
            executables: &executables,
            max_executable_bytes: LOCK_LIMIT,
            inputs: &inputs,
            provider: worker.provider(),
        };
        recheck()?;
        self.retain(store)?;
        let builds = if self.job.wheels.is_empty() {
            offline.select_standard_library()?
        } else {
            offline.select_builds(&self.job.keys())?
        };
        let staged = match builds.stage_approved_with_missing() {
            Ok(staged) => staged,
            Err((WheelPreparationError::NotRetained, Some(number)))
                if selection.restore.is_none()
                    && self.wheel_directory.is_none()
                    && self.options.wheels.is_empty() =>
            {
                return Err(format!(
                    "Wheel {number} has no retained copy for this Main. \
                     Preview all wheels with slingy run --preview --wheel-dir DIR, then use \
                     slingy run --wheel-dir DIR or supply one --wheel PATH per package in preview order."
                ).into());
            }
            Err((issue, _)) => return Err(issue.into()),
        };
        let proposal = match selection.restore {
            Some(target) => staged.review_restore(LAYOUT, target)?,
            None if selection.active.is_none() || self.options.fresh => {
                staged.review_generation(LAYOUT)?
            }
            None => staged.review_recheck(LAYOUT)?,
        };
        if proposal.previous() != selection.active {
            return Err(GenerationError::Changed.into());
        }
        let inactive_requirements = self.check_requirements(&version, proposal.report())?;
        // The proposal owns the exact destination map. Keep matches local
        // until readback, worker collection and all checks have passed.
        let imports = imports::match_files(&self.job.import_modules, &staged, &proposal)?;
        let candidate = proposal.prepare_approved(cancel)?;
        recheck()?;
        let reuse =
            selection.restore.is_some() || (selection.active.is_some() && !self.options.fresh);
        let (provider, bindings) = Provider::select(worker, &candidate, original, reuse)?;
        let reservation = candidate.reserve_trial_approved()?;
        let mut session = DirectSession::new(reservation, Duration::from_secs(3));
        let mut result = None;
        let mut failed_check = None;
        let verified =
            candidate.verify_approved(bindings, &mut session, cancel, |trial, session| {
                let library = trial.prefix().join(LIBRARY);
                let job = Job {
                    script: script.bytes(),
                    input: self
                        .job
                        .input_env
                        .as_deref()
                        .zip(input.as_ref().map(|file| file.bytes())),
                    library: (!self.job.wheels.is_empty()).then_some(library.as_path()),
                    version: &version,
                    timeout: self.timeout,
                };
                let attempt = provider.run(worker, session, job, &self.job, &imports, cancel);
                let (output, _) = result
                    .insert(attempt)
                    .as_ref()
                    .map_err(|_| GenerationError::Workers)?;
                for check in &self.plan.verification {
                    if let Err(message) = metrics::submit(trial, check, &output.stdout) {
                        failed_check = Some(message);
                        return Err(GenerationError::CheckFailed);
                    }
                }
                Ok(())
            });
        // This also covers a refused trial that never reached the launch
        // callback. Never remove a marker while an exit is unconfirmed.
        if matches!(
            session.outcome(),
            DirectOutcome::Open | DirectOutcome::Pending
        ) {
            let _ = session.cancel(Duration::ZERO);
        }
        session
            .into_reservation()
            .map_err(|_| GenerationError::Workers)?
            .release_after_cleanup()?;
        if let Some(message) = failed_check {
            return Err(message.into());
        }
        let output = result.transpose()?;
        let checked = verified?;
        let (output, runtime) = output.ok_or(GenerationError::Workers)?;
        let passed = Passed {
            proposed: checked.proposed_checkpoint(),
            output,
            runtime,
            review: self,
            imports,
            inactive_requirements,
        };
        recheck()?;
        if !approve(&passed)? {
            return Err("Cancelled after verification. Main was not switched".into());
        }
        recheck()?;
        Ok(checked.activate_approved(bindings, Coexistence::RequireIdle, cancel)?)
    }
}

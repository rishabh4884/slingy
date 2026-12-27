//! Bind one offline trial to the exact review, source snapshots and private
//! store. The approval callback never receives a live session or a lease.
use super::imports::{self, Runtime};
use super::{
    Checkpoint, GenerationError, LOCK_LIMIT, MIB, PythonWorker, Result, Review, Selection,
    SetupStore,
};
use slingy_core::inspection::plan::Measurement;
use slingy_platform::observation;
use slingy_platform::python_worker::{Job, MAX_INPUT_BYTES, MAX_SCRIPT_BYTES, Output};
use slingy_platform::setup::WheelPreparationError;
use slingy_platform::setup::generation::{Coexistence, GenerationLayout};
use slingy_platform::staging::{ArchiveLimits, WheelScheme};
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
}

// Count LF-delimited records, including a final nonempty unterminated
// record. Binary output never needs UTF-8 decoding or numeric parsing.
pub(super) fn count(bytes: &[u8], subject: &str) -> Option<usize> {
    match subject {
        "stdout.bytes" => Some(bytes.len()),
        "stdout.lines" => Some(
            bytes.iter().filter(|&&byte| byte == b'\n').count()
                + usize::from(bytes.last().is_some_and(|&byte| byte != b'\n')),
        ),
        _ => None,
    }
}

impl Review<'_> {
    fn retain(&self, store: &SetupStore<'_>) -> Result<()> {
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
        let staged = builds.stage_approved()?;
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
        // The proposal owns the exact destination map. Keep matches local
        // until readback, worker collection and all checks have passed.
        let imports = imports::match_files(&self.job.import_modules, &staged, &proposal)?;
        let candidate = proposal.prepare_approved(cancel)?;
        recheck()?;
        // Old checkpoints bind the original worker, including its exact
        // bootstrap. Never substitute a different worker after a failed run.
        // verify_approved still requires an exact match before launch.
        let reuse =
            selection.restore.is_some() || (selection.active.is_some() && !self.options.fresh);
        let legacy = reuse && candidate.matches_runtime_approved(original)?;
        let bindings = if legacy {
            original
        } else {
            GenerationBindings {
                provider: observation::provider(worker),
                ..original
            }
        };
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
                let attempt = if legacy {
                    worker
                        .run(session, job, cancel)
                        .map(|out| (out, Runtime::Legacy))
                } else {
                    let (names, limited) = imports::sample(&self.job.import_modules);
                    observation::run(worker, session, job, &names, cancel).map(|(out, report)| {
                        let runtime = match report {
                            Some(rows) => Runtime::Snapshot { rows, limited },
                            None => Runtime::Unavailable,
                        };
                        (out, runtime)
                    })
                };
                let (output, _) = result
                    .insert(attempt)
                    .as_ref()
                    .map_err(|_| GenerationError::Workers)?;
                for check in &self.plan.verification {
                    let subject = check.stdout_metric().ok_or(GenerationError::CheckFailed)?;
                    let value =
                        count(&output.stdout, subject).ok_or(GenerationError::CheckFailed)?;
                    if let Err(issue) = trial.measure(
                        check.check(),
                        subject,
                        Measurement::Metric(&value.to_string()),
                    ) {
                        failed_check = Some((check.check(), subject, value));
                        return Err(issue);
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
        if let Some((name, subject, value)) = failed_check {
            return Err(format!("Check @{name} failed. Measured {subject} = {value}. Review the limits and timeout. Main was not switched").into());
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
        };
        recheck()?;
        if !approve(&passed)? {
            return Err("Cancelled after verification. Main was not switched".into());
        }
        recheck()?;
        Ok(checked.activate_approved(bindings, Coexistence::RequireIdle, cancel)?)
    }
}

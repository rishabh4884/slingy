//! Select the exact approved worker before launch. A trial never retries
//! a failed script on a different interpreter or provider.
use super::imports::{self, Match, Runtime};
use super::{GenerationError, PythonRun, PythonWorker, Result};
use slingy_platform::GenerationBindings;
use slingy_platform::python_worker::Job;
use slingy_platform::setup::generation::GenerationCandidate;
use slingy_platform::supervision::DirectSession;
use slingy_platform::{diagnostics, observation};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy)]
pub(super) enum Provider {
    Original,
    Observing,
    Diagnostic,
}

impl Provider {
    fn identity(self, worker: &PythonWorker) -> [u8; 32] {
        match self {
            Self::Original => worker.provider(),
            Self::Observing => observation::provider(worker),
            Self::Diagnostic => diagnostics::provider(worker),
        }
    }

    pub(super) fn select<'a>(
        worker: &PythonWorker,
        candidate: &GenerationCandidate<'_>,
        mut bindings: GenerationBindings<'a>,
        reuse: bool,
    ) -> Result<(Self, GenerationBindings<'a>)> {
        if !reuse {
            bindings.provider = Self::Diagnostic.identity(worker);
            return Ok((Self::Diagnostic, bindings));
        }
        let supported = [Self::Diagnostic, Self::Observing, Self::Original];
        let ids = supported.map(|version| version.identity(worker));
        let index = candidate
            .matching_provider_approved(bindings, &ids)?
            .ok_or(GenerationError::Changed)?;
        bindings.provider = ids[index];
        Ok((supported[index], bindings))
    }

    pub(super) fn run(
        self,
        worker: &PythonWorker,
        session: &mut DirectSession,
        job: Job<'_>,
        plan: &PythonRun,
        files: &[Match],
        cancel: &AtomicBool,
    ) -> Result<(slingy_platform::python_worker::Output, Runtime)> {
        let (names, limited) = imports::sample(&plan.import_modules);
        let (output, report) = match self {
            Self::Original => return Ok((worker.run(session, job, cancel)?, Runtime::Legacy)),
            Self::Observing => observation::run(worker, session, job, &names, cancel)?,
            Self::Diagnostic => match diagnostics::run(worker, session, job, &names, cancel) {
                Ok(result) => result,
                Err(failure) => {
                    if let Some(hint) = failure.import
                        && let Some(message) = imports::explain(hint, &names, plan, files)
                    {
                        return Err(message.into());
                    }
                    return Err(failure.cause.into());
                }
            },
        };
        let runtime = match report {
            Some(rows) => Runtime::Snapshot { rows, limited },
            None => Runtime::Unavailable,
        };
        Ok((output, runtime))
    }
}

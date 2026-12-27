//! Two distinct grants. Only the first may prepare and run a task. A new
//! head also needs a decision over the checked result, with no worker live.
mod display;
mod imports;
pub(super) mod interrupt;
mod metrics;
pub(crate) use metrics::check_output;
#[cfg(test)]
mod tests;
mod trial;
mod worker;

use super::Options;
use super::consent::{self, Action};
use slingy_core::inspection::plan::{Plan, PythonRun, Request};
use slingy_platform::python_worker::{MAX_TIMEOUT, PythonWorker};
use slingy_platform::setup::generation::{
    GenerationCheckpoint as Checkpoint, GenerationError, WheelDirectory,
};
use slingy_platform::setup::{HistoryIssue, LocalMain, SetupStore, local_history};
use slingy_platform::{ProjectLocation, machine};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MIB: u64 = 1024 * 1024;
const LOCK_LIMIT: u64 = 64 * MIB;
const FOREGROUND: &str =
    "Use a foreground terminal for approval or add --preview for a read-only review";
const INIT: &str = "Register this project with slingy init before running a task";

struct Review<'a> {
    options: &'a Options,
    checkout: &'a ProjectLocation,
    request: Request<'a>,
    plan: Plan,
    job: PythonRun,
    timeout: Duration,
    locked_bytes: u64,
    wheel_directory: Option<WheelDirectory<'a>>,
}

#[derive(Clone, Copy)]
struct Selection {
    active: Option<Checkpoint>,
    restore: Option<Checkpoint>,
}

impl Selection {
    fn read(store: &SetupStore<'_>, review: &Review<'_>) -> Result<Self> {
        let revision = review.options.checkpoint;
        let page = store
            .generation_history(review.checkout, revision, 1)
            .map_err(HistoryIssue::from)
            .map_err(registration_issue)?;
        let active = page.active();
        let restore = if let Some(number) = revision {
            let checkpoint = page
                .entries()
                .first()
                .map(|entry| entry.checkpoint())
                .filter(|checkpoint| checkpoint.revision() == number)
                .ok_or(GenerationError::UnknownCheckpoint)?;
            if active.is_some_and(|head| head.id() == checkpoint.id()) {
                return Err(
                    "Main already uses this environment. Use slingy run to recheck it".into(),
                );
            }
            Some(checkpoint)
        } else {
            None
        };
        Ok(Self { active, restore })
    }
}

fn registration_issue(issue: HistoryIssue) -> Box<dyn std::error::Error> {
    match issue {
        HistoryIssue::Unregistered => INIT.into(),
        _ => issue.into(),
    }
}

impl<'a> Review<'a> {
    fn new(checkout: &'a ProjectLocation, options: &'a Options) -> Result<Self> {
        let request = Request {
            task: options.task.as_deref(),
            case: options.case.as_deref(),
            target: options.target.as_deref(),
        };
        let (os, arch) = machine();
        let (plan, job) = PythonRun::review(checkout.project(), request, os, arch)?;
        let timeout = plan
            .verification
            .iter()
            .map(|check| check.timeout())
            .min()
            .ok_or(GenerationError::NoChecks)?
            .min(MAX_TIMEOUT);
        if job.wheels.len() > 16 {
            return Err("Run supports up to 16 locked wheels".into());
        }
        if !options.wheels.is_empty() && options.wheels.len() != job.wheels.len() {
            return Err("Supply one --wheel PATH per package in preview order, or omit all to reuse retained wheels".into());
        }
        let (wheel_directory, locked_bytes) = if let Some(path) = &options.wheel_dir {
            if job.wheels.is_empty() {
                return Err("Omit --wheel-dir for a standard library task".into());
            }
            let directory = WheelDirectory::review(checkout, path, &plan, &job.keys(), LOCK_LIMIT)?;
            let bytes = directory.required_bytes();
            (Some(directory), bytes)
        } else {
            let mut bytes = 0;
            for wheel in &job.wheels {
                let (_, candidate) = plan.select_wheel(wheel.key(), LOCK_LIMIT - bytes)?;
                bytes += candidate.bytes.ok_or("Missing locked wheel size")?;
            }
            (None, bytes)
        };
        checkout.recheck()?;
        Ok(Self {
            options,
            checkout,
            request,
            plan,
            job,
            timeout,
            locked_bytes,
            wheel_directory,
        })
    }

    fn confirm_plan(&self, current: &Plan) -> Result<()> {
        let expected = self
            .plan
            .generation_evidence()
            .ok_or(GenerationError::Changed)?;
        if current.generation_evidence() != Some(expected) {
            return Err(GenerationError::Changed.into());
        }
        Ok(())
    }

    fn interactive(&self) -> Result<Checkpoint> {
        let main = LocalMain::open(self.checkout).map_err(registration_issue)?;
        let store = main.store()?;
        let selection = Selection::read(&store, self)?;
        let worker = PythonWorker::discover()?;
        main.recheck()?;
        if let Some(directory) = &self.wheel_directory {
            directory.recheck(&store)?;
        }
        let action = if selection.restore.is_some() {
            Action::Restore
        } else {
            Action::Run
        };
        if !consent::confirm(action, |out| self.describe(out, &main, selection, &worker))
            .map_err(|_| FOREGROUND)?
        {
            return Err("Cancelled before preparation. No code ran".into());
        }
        let interrupt = interrupt::Interrupt::install()?;
        self.run_approved(
            &store,
            selection,
            &worker,
            &interrupt.cancelled,
            || Ok(main.recheck()?),
            |result| {
                interrupt.resume_default();
                if interrupt
                    .cancelled
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    return Err(GenerationError::Cancelled.into());
                }
                if selection.active == Some(result.proposed) {
                    consent::display(|out| result.show(out)).map_err(|_| FOREGROUND)?;
                    return Ok(true);
                }
                consent::confirm(Action::Activate, |out| {
                    result.show(out)?;
                    writeln!(
                        out,
                        "\nSelect H{} for Main and keep earlier checkpoints?",
                        result.proposed.revision()
                    )?;
                    writeln!(
                        out,
                        "Cancelling leaves prepared files inactive. No project files change."
                    )
                })
                .map_err(|_| FOREGROUND.into())
            },
        )
    }
}

pub(super) fn execute(
    options: &Options,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    let mut attempt = || -> Result<u8> {
        let checkout = ProjectLocation::open(Path::new("."))?;
        let review = Review::new(&checkout, options)?;
        if options.preview {
            // A normal preview works even before registration. Only a named
            // checkpoint needs an account lookup, always read-only.
            if let Some(rev) = options.checkpoint {
                let page = local_history(&checkout, Some(rev), 1).map_err(registration_issue)?;
                let entry = page
                    .entries()
                    .first()
                    .ok_or(GenerationError::UnknownCheckpoint)?;
                if page
                    .active()
                    .is_some_and(|head| head.id() == entry.checkpoint().id())
                {
                    return Err(
                        "Main already uses this environment. Use slingy run to recheck it".into(),
                    );
                }
            }
            review.preview(out)?;
        } else {
            let checkpoint = review.interactive()?;
            writeln!(out, "Main   H{}   ·   verified", checkpoint.revision())?;
        }
        Ok(0)
    };
    match attempt() {
        Ok(code) => Ok(code),
        Err(issue) if issue.is::<imports::Diagnostic>() => {
            // stderr may have been redirected to a log. Only the verified
            // foreground terminal may receive reviewed module names.
            if consent::display(|out| writeln!(out, "\n  {issue}")).is_err() {
                return options.respond(
                    out,
                    err,
                    7,
                    Some("Python import failed. Main was not switched."),
                    None,
                    None,
                );
            }
            Ok(7)
        }
        Err(issue) => match issue.downcast::<io::Error>() {
            Ok(error) => Err(*error),
            Err(issue) => options.respond(out, err, 7, Some(&issue.to_string()), None, None),
        },
    }
}

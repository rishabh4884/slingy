//! One trusted script from an editable workspace. No checkpoint, wheel,
//! registration, shell or project directory is passed to the worker.
use super::{Action, FOREGROUND, LocalMain, Options, ResultBox, consent, visible};
use crate::workflow::{check_output, interrupt::Interrupt};
use serde_json::json;
use slingy_core::inspection::plan::{InputComparison, Plan, PythonRun, Request};
use slingy_platform::python_worker::{
    Job, MAX_INPUT_BYTES, MAX_SCRIPT_BYTES, MAX_TIMEOUT, Output, PythonWorker,
};
use slingy_platform::setup::bag::WorkspaceCheck;
use slingy_platform::supervision::{DirectOutcome, DirectSession};
use slingy_platform::{GenerationBindings, ProjectLocation, machine};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const CHANGED: &str = "The Bag or its selected files changed. Review the check again";
const UNSUPPORTED: &str = "Bag checks need one supported standalone CPython task with output checks and no third-party packages";

struct Review {
    plan: Plan,
    job: PythonRun,
    timeout: Duration,
}

impl Review {
    fn new(root: &ProjectLocation) -> ResultBox<Self> {
        let (os, arch) = machine();
        let (plan, job) = PythonRun::review(root.project(), Request::default(), os, arch)
            .map_err(|_| UNSUPPORTED)?;
        if !job.wheels.is_empty() || plan.generation_evidence().is_none() {
            return Err(UNSUPPORTED.into());
        }
        let timeout = plan
            .verification
            .iter()
            .map(|v| v.timeout())
            .min()
            .ok_or(UNSUPPORTED)?
            .min(MAX_TIMEOUT);
        root.recheck()?;
        Ok(Self { plan, job, timeout })
    }

    fn recheck(&self, root: &ProjectLocation) -> ResultBox<()> {
        let current = Self::new(root).map_err(|_| CHANGED)?;
        if self.plan.compare_inputs(&current.plan) != InputComparison::SameObservations
            || self.plan.generation_evidence() != current.plan.generation_evidence()
        {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    fn summary(&self, out: &mut dyn Write) -> io::Result<()> {
        writeln!(
            out,
            "  Runtime   CPython {}   ·   standard library",
            self.job.version.as_bytes().escape_ascii()
        )?;
        writeln!(
            out,
            "  Input     {}",
            if self.job.input.is_some() {
                "One local stream"
            } else {
                "None"
            }
        )?;
        for check in &self.plan.verification {
            writeln!(
                out,
                "  Check     {}",
                check.stdout_metric().ok_or(io::ErrorKind::InvalidData)?
            )?;
        }
        writeln!(
            out,
            "  Limit     {} ms, 64 KiB stdout, 16 KiB stderr",
            self.timeout.as_millis()
        )
    }

    fn preview(&self, options: &Options, out: &mut dyn Write) -> io::Result<()> {
        if options.json {
            serde_json::to_writer(
                &mut *out,
                &json!({
                    "schema":1, "action":"bag", "outcome":"ok", "preview":true,
                    "changed":false, "verified":false, "checks":self.plan.verification.len(),
                    "has_input":self.job.input.is_some(), "timeout_ms":self.timeout.as_millis(),
                }),
            )?;
            return writeln!(out);
        }
        writeln!(out, "Slingy   ·   Bag check preview\n")?;
        self.summary(out)?;
        writeln!(
            out,
            "\nNo Python launch, input read or checkpoint change. Run without --preview to review the files."
        )
    }

    fn run(
        &self,
        workspace: &WorkspaceCheck<'_>,
        worker: &PythonWorker,
        cancel: &AtomicBool,
        account: impl Fn() -> ResultBox<()>,
    ) -> ResultBox<Output> {
        let root = workspace.checkout();
        let check = || -> ResultBox<()> {
            account()?;
            workspace.recheck()?;
            self.recheck(root)?;
            if cancel.load(Ordering::Acquire) {
                return Err("Bag check cancelled".into());
            }
            Ok(())
        };
        check()?;
        let script = root
            .snapshot(&self.job.script, MAX_SCRIPT_BYTES)?
            .ok_or(CHANGED)?;
        let input = self
            .job
            .input
            .as_deref()
            .map(|path| {
                root.snapshot(path, MAX_INPUT_BYTES)?
                    .ok_or(slingy_platform::ReadError::Changed)
            })
            .transpose()?;
        let mut inputs = vec![&script];
        inputs.extend(input.iter());
        let tools = worker.executables();
        let bindings = GenerationBindings {
            executables: &tools,
            max_executable_bytes: 64 << 20,
            inputs: &inputs,
            provider: worker.provider(),
        };
        let confirm = bindings.guard_approved()?;
        check()?;
        let version = worker.version()?;
        if !self.plan.python_runtimes[0].accepts_python(&version) {
            return Err("System CPython does not satisfy this Bag's runtime requirements".into());
        }
        confirm()?;
        check()?;
        let job = Job {
            script: script.bytes(),
            input: self
                .job
                .input_env
                .as_deref()
                .zip(input.as_ref().map(|s| s.bytes())),
            library: None,
            version: &version,
            timeout: self.timeout,
        };
        let lease = workspace.reserve_approved()?;
        let mut session = DirectSession::new(lease, Duration::from_secs(3));
        let attempt = (|| -> ResultBox<Output> {
            check()?;
            confirm()?;
            let started = Instant::now();
            let output = worker.run(&mut session, job, cancel)?;
            let elapsed = started.elapsed();
            check()?;
            confirm()?;
            check_output(&self.plan.verification, &output.stdout, elapsed)?;
            Ok(output)
        })();
        if matches!(
            session.outcome(),
            DirectOutcome::Open | DirectOutcome::Pending
        ) {
            let _ = session.cancel(Duration::ZERO);
        }
        let reservation = session
            .into_reservation()
            .map_err(|_| "Bag worker exit is unconfirmed. The reservation was preserved")?;
        // Do not remove an unrecognised marker. A changed task or failed
        // check still releases our own reservation after worker collection.
        workspace.recheck()?;
        reservation.release_after_cleanup()?;
        account()?;
        attempt
    }
}

pub(super) fn execute(
    options: &Options,
    main: &LocalMain<'_>,
    workspace: &WorkspaceCheck<'_>,
    name: &str,
    out: &mut dyn Write,
) -> ResultBox<u8> {
    let review = Review::new(workspace.checkout())?;
    main.recheck()?;
    workspace.recheck()?;
    if options.preview {
        review.preview(options, out)?;
        return Ok(0);
    }
    let worker = PythonWorker::discover()?;
    if !consent::confirm(Action::CheckBag, |term| {
        writeln!(term, "Slingy   ·   Check {name} once\n")?;
        writeln!(term, "  Bag       \"{}\"", visible(&workspace.path()))?;
        writeln!(
            term,
            "  Script    \"{}\"",
            review.job.script.as_bytes().escape_ascii()
        )?;
        if let (Some(file), Some(var)) = (&review.job.input, &review.job.input_env) {
            writeln!(
                term,
                "  Read      \"{}\" via {var}=/dev/stdin",
                file.as_bytes().escape_ascii()
            )?;
        }
        for tool in worker.executables() {
            writeln!(term, "  Tool      \"{}\"", visible(tool))?;
        }
        review.summary(term)?;
        writeln!(
            term,
            "\nOnly run trusted code. Keep Main and the Bag idle. Restrictions are experimental."
        )?;
        writeln!(
            term,
            "Probe Python and run with the selected script and current input (up to 1 MiB each)."
        )?;
        writeln!(
            term,
            "No network, project writes, package install or checkpoint switch."
        )?;
        writeln!(
            term,
            "Private session records can remain. Passing output appears here, escaped."
        )
    })
    .map_err(|_| FOREGROUND)?
    {
        writeln!(out, "Cancelled before launch.")?;
        return Ok(4);
    }
    let interrupt = Interrupt::install()?;
    let result = review.run(workspace, &worker, &interrupt.cancelled, || {
        Ok(main.recheck()?)
    })?;
    drop(interrupt);
    consent::display(|term| {
        let shown = result.stdout.len().min(4096);
        writeln!(
            term,
            "  Script output (escaped, {shown} of {} bytes)",
            result.stdout.len()
        )?;
        writeln!(term, "  \"{}\"", result.stdout[..shown].escape_ascii())?;
        writeln!(
            term,
            "Bag check passed   ·   {name} on CPython {}. Main is unchanged.",
            result.version
        )
    })
    .map_err(|_| FOREGROUND)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use slingy_platform::setup::bag::{CaptureLimits, CaptureMethod};
    use slingy_platform::setup::{AdoptOutcome, SetupStore};
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[ignore = "requires a supported system Python and native restriction launcher"]
    fn workflow_check_runs_only_edited_bag_and_can_retry_after_failure() -> ResultBox<()> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("slingy-bag-run-{}", std::process::id()));
        let mut private = fs::DirBuilder::new();
        private.mode(0o700).create(&root)?;
        let root = Fixture(root);
        for dir in ["project", "state", "state/registry"] {
            private.create(root.0.join(dir))?;
        }
        let folder = root.0.join("project");
        fs::write(
            folder.join(".slingy"),
            r#"slingy 1 project "trial"
runtime py { using "cpython" version "3" }
input rows { from "data" expose as "DATA" access "read" }
task sum { reading @rows run @py "job.py" }
check answer { for @sum expect metric "stdout.number" { minimum 42 maximum 42 } timeout 10s }"#,
        )?;
        fs::write(folder.join("job.py"), "print(0)\n")?;
        fs::write(folder.join("data"), "100")?;
        let state = ProjectLocation::open(&root.0.join("state"))?;
        let main = ProjectLocation::open(&folder)?;
        let store = SetupStore::open(&state)?;
        let adoption = main.review_adoption()?;
        assert!(matches!(
            store.propose_existing(&adoption)?.approve_registration()?,
            AdoptOutcome::Registered(_)
        ));
        let cancel = AtomicBool::new(false);
        let workspace = store
            .review_workspace(
                &main,
                "trial",
                CaptureLimits::default(),
                CaptureMethod::CloneOrCopy,
                &cancel,
            )?
            .copy_approved(&cancel)?;
        let script = workspace.path().join("job.py");
        let input = workspace.path().join("data");
        let worker = PythonWorker::discover()?;
        let run = || -> ResultBox<Output> {
            let trial = store.review_workspace_check(&main, "trial")?;
            let task = Review::new(trial.checkout())?;
            task.run(&trial, &worker, &cancel, || Ok(()))
        };
        {
            let trial = store.review_workspace_check(&main, "trial")?;
            let task = Review::new(trial.checkout())?;
            fs::write(
                &script,
                "import os\nwith open(os.environ['DATA']) as rows:\n    print(int(rows.read()) * 2)\n",
            )?;
            assert!(task.run(&trial, &worker, &cancel, || Ok(())).is_err());
        }
        fs::write(&input, "21")?;
        assert_eq!(run()?.stdout, b"42\n");
        fs::write(&input, "20")?;
        assert_eq!(run().unwrap_err().to_string(), "stdout.number check failed");
        fs::write(&input, "21")?;
        assert_eq!(run()?.stdout, b"42\n");
        assert_eq!(fs::read(folder.join("job.py"))?, b"print(0)\n");
        assert_eq!(fs::read(folder.join("data"))?, b"100");
        assert!(store.generation_history(&main, None, 1)?.active().is_none());
        Ok(())
    }
}

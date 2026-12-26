//! Evidence is accepted only inside the trusted adapter's one live trial.
//! Do not hold a registry transaction or staging lock across the adapter.
use super::{
    Error, GenerationBindings, GenerationCandidate, GenerationCheckpoint, GenerationRecord, Result,
    running,
};
use crate::supervision::DirectSession;
use slingy_core::inspection::plan::{CheckOutcome, Measurement, Verification};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// A trusted controller grants its worker only the required subdirectories
/// read-only. Never give a worker access to the parent or the registry.
pub struct GenerationTrial<'a> {
    prefix: &'a Path,
    checks: &'a [Verification],
    started: Instant,
    passed: Vec<bool>,
    rejected: bool,
}

impl GenerationTrial<'_> {
    fn complete(&self) -> bool {
        // A slower, separately timed check cannot invalidate an earlier
        // measurement that met its own deadline when it was submitted.
        !self.rejected && !self.passed.is_empty() && self.passed.iter().all(|passed| *passed)
    }

    pub fn prefix(&self) -> &Path {
        self.prefix
    }

    /// Submit one fresh independent measurement per declared check.
    /// Unknown, duplicate, late and mismatched measurements invalidate the
    /// entire attempt, even if the adapter ignores the returned error.
    pub fn measure(&mut self, check: &str, subject: &str, value: Measurement<'_>) -> Result<()> {
        if self.rejected {
            return Err(Error::CheckFailed);
        }
        self.rejected = true;
        let position = self
            .checks
            .iter()
            .position(|v| v.check() == check)
            .ok_or(Error::CheckFailed)?;
        if self.passed[position]
            || self.checks[position].compare(subject, self.started.elapsed(), &[value])
                != CheckOutcome::Matched
        {
            return Err(Error::CheckFailed);
        }
        self.passed[position] = true;
        self.rejected = false;
        Ok(())
    }
}

impl<'s> GenerationCandidate<'s> {
    fn checked(&self, record: GenerationRecord) -> CheckedGeneration<'s> {
        CheckedGeneration {
            candidate: GenerationCandidate {
                proposal: Rc::clone(&self.proposal),
                directory: Arc::clone(&self.directory),
                lease: self.lease,
                payload: self.payload,
            },
            record,
        }
    }

    /// After separate approval for the tools, input snapshots and protected
    /// trial, use a fresh reserved session. The adapter owns containment,
    /// executable selection, independent readers and wider process cleanup.
    /// A successful callback or a zero exit code alone cannot pass this gate.
    pub fn verify_approved(
        &self,
        bindings: GenerationBindings<'_>,
        session: &mut DirectSession,
        cancel: &AtomicBool,
        run: impl FnOnce(&mut GenerationTrial<'_>, &mut DirectSession) -> Result<()>,
    ) -> Result<CheckedGeneration<'s>> {
        let checks = &self.proposal.selection.plan().verification;
        if checks.is_empty() {
            return Err(Error::NoChecks);
        }
        // A trial is itself a live reader. Compatible work can proceed,
        // but another controller's idle-only switch must wait for it.
        let lease = Arc::new(super::Lease::acquire(
            &self.proposal.selection.review.task.directory()?,
            self.lease,
            false,
        )?);
        let proof = self.inspect(bindings, cancel)?;
        let mut trial = GenerationTrial {
            prefix: &self.proposal.path,
            checks,
            passed: vec![false; checks.len()],
            rejected: false,
            started: Instant::now(),
        };
        running(cancel)?;
        // The callback can fail before reaping its workers. The session
        // owns a second reference until their exit is actually observed.
        let identity = session
            .hold_generation(Arc::clone(&lease))
            .ok_or(Error::Workers)?;
        run(&mut trial, session)?;
        running(cancel)?;
        if !session.completed_readiness(&identity) {
            return Err(Error::Workers);
        }
        if !trial.complete() {
            return Err(Error::CheckFailed);
        }
        if self.inspect(bindings, cancel)? != proof {
            return Err(Error::Changed);
        }
        let previous = self.proposal.expected;
        // A fresh trial over identical inputs can confirm the active
        // checkpoint without adding a duplicate to the history.
        if let Some(record) =
            previous.filter(|head| head.id == self.proposal.id && proof.matches(*head))
        {
            return Ok(self.checked(record));
        }
        let record = GenerationRecord {
            id: self.proposal.id,
            revision: previous
                .map_or(0, |head| head.revision)
                .checked_add(1)
                .filter(|&n| n <= i64::MAX as u64)
                .ok_or(Error::Changed)?,
            previous: previous.map(|head| head.id),
            content: proof.content,
            evidence: proof.evidence,
            lease: self.lease,
        };
        Ok(self.checked(record))
    }
}

/// A checked inactive prefix. Dropping it leaves the previous head intact.
#[must_use]
pub struct CheckedGeneration<'s> {
    pub(super) candidate: GenerationCandidate<'s>,
    pub(super) record: GenerationRecord,
}

impl CheckedGeneration<'_> {
    /// Retain this proposed receipt to reconcile an uncertain commit. It
    /// denotes a switch only once the registry confirms the same record.
    pub fn proposed_checkpoint(&self) -> GenerationCheckpoint {
        GenerationCheckpoint(self.record)
    }
}

#[test]
fn each_required_measurement_has_its_own_deadline() {
    use crate::{Project, tests::Fixture};
    use slingy_core::inspection::plan::{Request, plan};
    use std::{fs, time::Duration};

    let root = Fixture::new();
    fs::write(
        root.0.join(".slingy"),
        r#"slingy 1 project "test"
runtime py { using "cpython" version "3.12" }
task job { run @py "job.py" }
check early { for @job expect metric "first" { minimum 1 } timeout 5s }
check later { for @job expect metric "second" { minimum 1 } timeout 1m }"#,
    )
    .unwrap();
    fs::write(root.0.join("job.py"), "pass").unwrap();
    let project = Project::open(&root.0).unwrap();
    let (_, Some(plan)) = plan(&project, Request::default()).unwrap() else {
        panic!("expected a task with two checks");
    };
    let mut trial = GenerationTrial {
        prefix: &root.0,
        checks: &plan.verification,
        started: Instant::now(),
        passed: vec![false; 2],
        rejected: false,
    };
    let value = Measurement::Metric("1");
    trial.measure("early", "first", value).unwrap();
    assert!(!trial.complete());
    trial.started -= Duration::from_secs(10);
    trial.measure("later", "second", value).unwrap();
    assert!(trial.complete());
    trial.passed.fill(false);
    assert_eq!(
        trial.measure("early", "first", value),
        Err(Error::CheckFailed)
    );
    assert!(!trial.complete());
}

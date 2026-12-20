//! Separately authorised project inspection after a setup interruption.
use super::{Issue, NAME, Operation, Placement, ProjectLocation, Record, Stat};
use crate::{Entry, Project, check_unchanged};
use sha2::{Digest, Sha256};
use slingy_core::inspection::Source;
use slingy_core::inspection::adoption::{self, Adoption, Bindings, Draft, Scope};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputStatus {
    /// Two fresh reviews matched the original observations and draft.
    Match,
    /// Different observations, a different draft, or incomplete discovery.
    ChangedOrUnavailable,
    /// Earlier records only establish placement. Never infer a match.
    NotRecorded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupEvidence {
    pub placement: Placement,
    pub inputs: InputStatus,
}

/// Repeat passive project discovery only with current authority to inspect
/// the checkout. The same storage and owner requirements apply as for
/// [super::observe_definition]. Neither a match nor a previous operation ID
/// permits a retry, cleanup or activation.
pub fn recheck_definition(
    checkout: &ProjectLocation,
    staging: &ProjectLocation,
    operation_id: u128,
) -> Result<SetupEvidence, Issue> {
    let operation = Operation::acquire(checkout, staging, operation_id)?;
    let (record, _) = Record::load(&operation)?;
    operation.recheck_inputs(&record)
}

impl Operation<'_> {
    pub(super) fn recheck_inputs(&self, record: &Record) -> Result<SetupEvidence, Issue> {
        self.repeat_review(record).map(|(evidence, _)| evidence)
    }

    fn repeat_review(&self, record: &Record) -> Result<(SetupEvidence, Option<Adoption>), Issue> {
        let (placement, checked) = self.observe(Some(record))?;
        let evidence = |inputs| SetupEvidence { placement, inputs };
        let Some(expected) = record.review else {
            return Ok((evidence(InputStatus::NotRecorded), None));
        };
        let source = OriginalLayout {
            project: self.checkout.project(),
            installed: (placement == Placement::InCheckout).then_some(checked),
        };
        let scope = Scope {
            git: self.checkout.boundary(".git").here.map(|git| git.kind),
            definition: None,
            enclosing_git: None,
            enclosing_definition: None,
        };
        let mut review = None;
        for _ in 0..2 {
            let (_, fresh) = adoption::review(&source, scope);
            if self.observe(Some(record))?.0 != placement || source.confirm().is_err() {
                return Err(Issue::Conflict);
            }
            if fresh.draft_fingerprint(self.id) != Some(expected) {
                return Ok((evidence(InputStatus::ChangedOrUnavailable), None));
            }
            // The approved text and the bytes actually installed must
            // independently agree with the re-derived definition.
            let draft = fresh.draft.as_ref().ok_or(Issue::Changed)?;
            if Sha256::digest(draft.text.as_bytes())[..] != record.content {
                return Err(Issue::Conflict);
            }
            review = Some(fresh);
        }
        Ok((evidence(InputStatus::Match), review))
    }
}

// A short-lived guard, never held while asking for a recovery decision.
pub(in crate::location) struct Reopened<'a> {
    operation: Operation<'a>,
    expected: Placement,
    record: Record,
    intent: Stat,
    definition: Stat,
}

/// The physical observations that must survive the decision interval.
pub(in crate::location) struct Checked {
    intent: Stat,
    definition: Stat,
    pub(in crate::location) draft: Draft,
    pub(in crate::location) bindings: Bindings,
}

impl<'a> Reopened<'a> {
    pub(in crate::location) fn acquire(
        checkout: &'a ProjectLocation,
        staging: &'a ProjectLocation,
        id: u128,
        expected: Placement,
    ) -> Result<Self, Issue> {
        let operation = Operation::acquire(checkout, staging, id)?;
        let (record, intent) = Record::load(&operation)?;
        let (placement, definition) = operation.observe(Some(&record))?;
        if placement != expected {
            return Err(Issue::Conflict);
        }
        Ok(Self {
            operation,
            expected,
            record,
            intent,
            definition,
        })
    }

    // Continue under the same operation lock. A successful rename may
    // update ctime, so obtain a new baseline only for the moved file.
    // observe() still requires the original inode, content and permissions.
    pub(in crate::location) fn after_install(&mut self) -> Result<(), Issue> {
        let (placement, definition) = self.operation.observe(Some(&self.record))?;
        if self.expected != Placement::Staged || placement != Placement::InCheckout {
            return Err(Issue::Conflict);
        }
        self.expected = placement;
        self.definition = definition;
        self.check(None)?;
        Ok(())
    }

    pub(in crate::location) fn inputs(&self) -> Result<[u8; 32], Issue> {
        self.record.review.ok_or(Issue::InvalidRecord)
    }

    pub(in crate::location) fn check(&self, prior: Option<&Checked>) -> Result<Checked, Issue> {
        if let Some(previous) = prior {
            check_unchanged(&previous.intent, &self.intent).map_err(|_| Issue::Conflict)?;
            check_unchanged(&previous.definition, &self.definition).map_err(|_| Issue::Conflict)?;
        }
        let (_, review) = self.operation.repeat_review(&self.record)?;
        let review = review.ok_or(Issue::Changed)?;
        let (record, intent) = Record::load(&self.operation)?;
        let (placement, definition) = self.operation.observe(Some(&record))?;
        if record != self.record || placement != self.expected {
            return Err(Issue::Conflict);
        }
        check_unchanged(&self.intent, &intent).map_err(|_| Issue::Conflict)?;
        check_unchanged(&self.definition, &definition).map_err(|_| Issue::Conflict)?;
        Ok(Checked {
            intent,
            definition,
            draft: review.draft.ok_or(Issue::Changed)?,
            bindings: review.bindings.ok_or(Issue::Changed)?,
        })
    }
}

// An installed definition normally changes discovery. For example, the
// default main.py entry point no longer applies. Reproduce the initial
// selection only for the very file we staged. Never hide an editor's file.
struct OriginalLayout<'a> {
    project: &'a Project,
    installed: Option<Stat>,
}

impl OriginalLayout<'_> {
    fn confirm(&self) -> Result<(), String> {
        match (&self.installed, self.project.lookup(NAME)) {
            (None, Ok(None)) => Ok(()),
            (Some(checked), Ok(Some(node))) if check_unchanged(checked, &node.info).is_ok() => {
                Ok(())
            }
            _ => Err(Issue::Conflict.to_string()),
        }
    }
}

impl Source for OriginalLayout<'_> {
    fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
        self.confirm()?;
        if path == NAME {
            return Ok(None);
        }
        Source::identity(self.project, path)
    }

    fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
        self.confirm()?;
        if path == NAME {
            return Ok(None);
        }
        Source::probe(self.project, path)
    }

    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
        self.confirm()?;
        if path == NAME {
            return Ok(None);
        }
        Source::read(self.project, path, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::fs;

    #[test]
    fn a_new_data_declaration_interrupts_further_source_reads() {
        let root = Fixture::new();
        let project = Project::open(&root.0).unwrap();
        let input = root.0.join("main.py");
        fs::write(&input, "import helper").unwrap();
        for installed in [false, true] {
            let name = root.0.join(NAME);
            if installed {
                fs::write(&name, "slingy 1 project \"test\"").unwrap();
            }
            let source = OriginalLayout {
                project: &project,
                installed: project.lookup(NAME).unwrap().map(|node| node.info),
            };
            assert!(source.identity(NAME).unwrap().is_none());
            assert!(source.read("main.py", 64).unwrap().is_some());
            fs::write(
                name,
                r#"slingy 1 project "test"
                input data { from "main.py" expose as "DATA" }"#,
            )
            .unwrap();
            for path in [NAME, "main.py"] {
                assert!(source.identity(path).is_err());
                assert!(source.probe(path).is_err());
                assert!(source.read(path, 128).is_err());
            }
        }
    }
}

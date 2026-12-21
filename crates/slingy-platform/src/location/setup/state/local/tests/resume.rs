//! Exercise the same two decisions as the CLI, using an isolated account.
use super::super::recovery::resume;
use super::*;

struct Interrupted {
    _fixture: Fixture,
    home: PathBuf,
    state: PathBuf,
    repo: PathBuf,
    checkout: ProjectLocation,
    draft: String,
}

impl Interrupted {
    fn new(placement: Placement) -> Self {
        let fixture = Fixture::new();
        let home = fixture.0.canonicalize().unwrap();
        let state = home.join(STATE);
        private(&state.join("registry"));
        let checkout = project(&home, "repo");
        let repo = home.join("repo");
        let draft = {
            let base = ProjectLocation::open(&state).unwrap();
            let store = SetupStore::open(&base).unwrap();
            let review = checkout.review_adoption().unwrap();
            let proposal = store.propose(&review).unwrap();
            let draft = proposal.draft().text.clone();
            proposal.interrupt_at(placement, || {});
            draft
        };
        Self {
            _fixture: fixture,
            home,
            state,
            repo,
            checkout,
            draft,
        }
    }

    fn resume(
        &self,
        confirm: impl FnMut(&LocalRecovery<'_>) -> bool,
    ) -> Result<Option<ResumeOutcome>, LocalIssue> {
        resume(&self.checkout, || Ok(settings(&self.home)), confirm)
    }

    fn database(&self) -> PathBuf {
        self.state.join("registry/registry.sqlite3")
    }

    fn definition(&self) -> PathBuf {
        self.repo.join(".slingy")
    }
}

#[test]
fn both_placements_need_separate_inspection_and_completion_decisions() {
    for placement in [Placement::Staged, Placement::InCheckout] {
        let op = Interrupted::new(placement);
        let database = op.database();
        let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
        fs::File::open(&database).unwrap().set_times(times).unwrap();
        let declined = op.resume(|shown| {
            assert_eq!(shown.checkout, op.repo);
            assert_eq!(shown.state, op.state);
            assert!(matches!(shown.step, RecoveryStep::Inspect));
            false
        });
        assert_eq!(declined, Ok(None));
        assert_eq!(
            fs::metadata(&database).unwrap().accessed().unwrap(),
            std::time::UNIX_EPOCH
        );

        let installed = placement == Placement::InCheckout;
        let inode = || fs::metadata(op.definition()).ok().map(|m| m.ino());
        let prior = inode();
        assert_eq!(prior.is_some(), installed);
        for allow in [false, true] {
            let mut decisions = 0;
            let result = op
                .resume(|shown| {
                    decisions += 1;
                    assert_eq!(shown.checkout, op.repo);
                    assert_eq!(shown.state, op.state);
                    match shown.step {
                        RecoveryStep::Inspect => {
                            assert_eq!(decisions, 1);
                            true
                        }
                        RecoveryStep::Finish {
                            placement: actual,
                            draft,
                            ..
                        } => {
                            assert_eq!(decisions, 2);
                            assert_eq!(actual, placement);
                            assert_eq!(draft.text, op.draft);
                            assert_eq!(inode(), prior);
                            allow
                        }
                    }
                })
                .unwrap();
            assert_eq!(decisions, 2);
            if !allow {
                assert_eq!(result, None);
                assert_eq!(inode(), prior);
                continue;
            }
            let receipt = match result.unwrap() {
                ResumeOutcome::Installed(r) if !installed => r,
                ResumeOutcome::Registered(r) if installed => {
                    assert_eq!(inode(), prior);
                    r
                }
                _ => panic!("wrong effect"),
            };
            assert_eq!(fs::read_to_string(op.definition()).unwrap(), op.draft);
            // Someone may later move the file. The receipt must never
            // prompt for a reinstall or claim to verify today's contents.
            fs::rename(op.definition(), op.repo.join("saved")).unwrap();
            let lookup = op.resume(|shown| {
                assert!(matches!(shown.step, RecoveryStep::Inspect));
                true
            });
            assert_eq!(lookup, Ok(Some(ResumeOutcome::AlreadyRegistered(receipt))));
            assert_eq!(inode(), None);
        }
    }
}

#[test]
fn absent_storage_and_unknown_checkouts_do_not_start_a_new_operation() {
    let root = Fixture::new();
    let home = root.0.canonicalize().unwrap();
    let checkout = project(&home, "new");
    let lookup = || {
        resume(
            &checkout,
            || Ok(settings(&home)),
            |_| panic!("nothing to inspect"),
        )
    };
    assert_eq!(lookup(), Ok(Some(ResumeOutcome::NoRecord)));
    let state = home.join(STATE);
    assert!(!state.try_exists().unwrap());
    private(&state.join("registry"));
    assert_eq!(lookup(), Err(LocalIssue::Incomplete));
    assert_eq!(fs::read_dir(state.join("registry")).unwrap().count(), 0);

    let op = Interrupted::new(Placement::Staged);
    let other = project(&op.home, "other");
    let result = resume(
        &other,
        || Ok(settings(&op.home)),
        |shown| {
            assert!(matches!(shown.step, RecoveryStep::Inspect));
            true
        },
    );
    assert_eq!(result, Ok(Some(ResumeOutcome::NoRecord)));
    assert_eq!(fs::read_dir(&op.state).unwrap().count(), 2);
    assert!(matches!(
        op.resume(|_| true),
        Ok(Some(ResumeOutcome::Installed(_)))
    ));
}

#[test]
fn switching_database_during_inspection_never_opens_the_substitute() {
    let op = Interrupted::new(Placement::Staged);
    let database = op.database();
    let result = op.resume(|shown| {
        assert!(matches!(shown.step, RecoveryStep::Inspect));
        let prior = op.home.join("saved");
        fs::rename(&database, &prior).unwrap();
        fs::copy(prior, &database).unwrap();
        let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
        fs::File::open(&database).unwrap().set_times(times).unwrap();
        true
    });
    assert_eq!(
        result,
        Err(LocalIssue::Setup(Issue::Registry(
            crate::registry::Issue::Conflict
        )))
    );
    assert_eq!(
        fs::metadata(&database).unwrap().accessed().unwrap(),
        std::time::UNIX_EPOCH
    );
    assert!(!op.definition().try_exists().unwrap());
}

#[test]
fn an_account_change_or_new_write_permission_cancels_the_final_decision() {
    for placement in [Placement::Staged, Placement::InCheckout] {
        let op = Interrupted::new(placement);
        let installed = placement == Placement::InCheckout;
        let changed = Cell::new(false);
        let result = resume(
            &op.checkout,
            || {
                let mut current = settings(&op.home);
                if changed.get() {
                    current.home = op.home.join("new");
                }
                Ok(current)
            },
            |shown| {
                changed.set(matches!(shown.step, RecoveryStep::Finish { .. }));
                true
            },
        );
        assert_eq!(result, Err(LocalIssue::Setup(Issue::Changed)));
        assert_eq!(op.definition().try_exists().unwrap(), installed);
        let result = op.resume(|shown| {
            if matches!(shown.step, RecoveryStep::Finish { .. }) {
                fs::set_permissions(&op.repo, fs::Permissions::from_mode(0o770)).unwrap();
            }
            true
        });
        assert!(matches!(result, Err(LocalIssue::Permissions { .. })));
        assert_eq!(op.definition().try_exists().unwrap(), installed);
        let state = ProjectLocation::open(&op.state).unwrap();
        let store = SetupStore::open(&state).unwrap();
        assert_eq!(store.registered(&op.checkout), Ok(None));
        assert!(store.pending(&op.checkout).is_ok());
    }
}

#[test]
fn a_second_terminal_can_finish_while_the_first_is_deciding() {
    for placement in [Placement::Staged, Placement::InCheckout] {
        let op = Interrupted::new(placement);
        let mut receipt = None;
        let result = op.resume(|shown| {
            if matches!(shown.step, RecoveryStep::Finish { .. }) {
                let completed = op.resume(|_| true).unwrap().unwrap();
                receipt = Some(match completed {
                    ResumeOutcome::Registered(r) | ResumeOutcome::Installed(r) => r,
                    _ => panic!("second decision did not complete setup"),
                });
            }
            true
        });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(op.definition()).unwrap(), op.draft);
        assert_eq!(
            op.resume(|shown| matches!(shown.step, RecoveryStep::Inspect)),
            Ok(Some(ResumeOutcome::AlreadyRegistered(receipt.unwrap())))
        );
    }
}

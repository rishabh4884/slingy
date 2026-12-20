//! Only synthetic inputs, disposable private directories and fixed commands.
use slingy_platform::supervision::{DirectOutcome, DirectSession, OutputError, Reservation};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const SUBJECT: &str = "out/movie";
const DATA: &[u8] = b"clip";
const WAIT: Duration = Duration::from_secs(3);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "slingy-output-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let fixture = Self(path);
        fixture.mkdir("session");
        fixture.mkdir("results");
        fixture
    }

    fn mkdir(&self, path: &str) {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(self.0.join(path))
            .unwrap();
    }

    fn session(&self) -> DirectSession {
        let directory = File::open(self.0.join("session")).unwrap();
        DirectSession::new(Reservation::acquire(&directory).unwrap(), WAIT)
    }

    fn root(&self) -> File {
        File::open(self.0.join("results")).unwrap()
    }

    fn output(&self) -> PathBuf {
        self.0.join("results").join(SUBJECT)
    }

    fn prepared(&self) -> DirectSession {
        let mut session = self.session();
        session
            .prepare_output(&self.root(), SUBJECT, DATA.len() as u64)
            .unwrap();
        session
    }

    fn refuse(&self, subject: &str) {
        let mut session = self.session();
        assert!(session.prepare_output(&self.root(), subject, 4).is_err());
        assert!(session.spawn(command("/bin/cat")).is_err());
    }

    fn run(&self, cancel: bool) -> DirectSession {
        let mut session = self.prepared();
        let input = self.0.join("source");
        fs::write(&input, DATA).unwrap();
        let mut copy = command("/bin/cp");
        copy.arg(input).arg(self.output());
        session.spawn(copy).unwrap();
        rejected(&session);
        let exits = if cancel {
            session.cancel(WAIT)
        } else {
            session.shutdown(WAIT)
        };
        assert!(exits[0].as_ref().unwrap().status.success());
        assert_eq!(fs::read(self.output()).unwrap(), DATA);
        session
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn rejected(session: &DirectSession) {
    assert!(
        session
            .inspect_output(|_| panic!("unexpected inspection"))
            .is_err()
    );
}

#[test]
fn only_an_uncancelled_run_offers_the_exact_output_read_only() {
    for cancel in [false, true] {
        let fixture = Fixture::new();
        let session = fixture.run(cancel);
        if cancel {
            assert_eq!(session.outcome(), DirectOutcome::Cancelled);
            rejected(&session);
        } else {
            assert_eq!(session.outcome(), DirectOutcome::ExitedCleanly);
            let bytes = session
                .inspect_output(|mut file| {
                    assert!(file.write_all(b"no").is_err());
                    let mut bytes = Vec::new();
                    file.read_to_end(&mut bytes).unwrap();
                    bytes
                })
                .unwrap();
            assert_eq!(bytes, DATA);
        }
        assert_eq!(fs::read(fixture.output()).unwrap(), DATA);
    }
}

#[test]
fn invalid_subjects_and_occupied_destinations_are_left_alone() {
    for subject in [
        "movie",
        "out/sub/movie",
        ".git/movie",
        "out/.Git",
        "out/../movie",
        "out//movie",
        "./movie",
        "out/",
        "out/.",
        "out/..",
    ] {
        let fixture = Fixture::new();
        fixture.refuse(subject);
        assert_eq!(fs::read_dir(fixture.0.join("results")).unwrap().count(), 0);
    }
    for existing in ["empty", "full", "file", "link"] {
        let fixture = Fixture::new();
        let path = fixture.0.join("results/out");
        fixture.mkdir("other");
        match existing {
            "file" => fs::write(&path, DATA).unwrap(),
            "link" => symlink(fixture.0.join("other"), &path).unwrap(),
            _ => {
                fixture.mkdir("results/out");
                if existing == "full" {
                    fs::write(fixture.output(), DATA).unwrap();
                }
            }
        }
        fixture.refuse(SUBJECT);
        match existing {
            "file" => assert_eq!(fs::read(path).unwrap(), DATA),
            "link" => assert_eq!(fs::read_link(path).unwrap(), fixture.0.join("other")),
            "full" => assert_eq!(fs::read(fixture.output()).unwrap(), DATA),
            _ => assert_eq!(fs::read_dir(path).unwrap().count(), 0),
        }
    }
}

#[test]
fn a_result_planted_before_the_first_launch_blocks_admission() {
    let fixture = Fixture::new();
    let mut session = fixture.prepared();
    fs::write(fixture.output(), DATA).unwrap();
    assert!(session.spawn(command("/bin/cat")).is_err());
    assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
    rejected(&session);
    assert_eq!(fs::read(fixture.output()).unwrap(), DATA);
}

#[test]
fn a_second_worker_can_join_a_writer_only_in_the_same_directory() {
    for swap in [false, true] {
        let fixture = Fixture::new();
        let mut session = fixture.prepared();
        session.spawn(command("/bin/cat")).unwrap();
        fs::write(fixture.output(), DATA).unwrap();
        let old = fixture.0.join("old");
        if swap {
            fs::rename(fixture.0.join("results/out"), &old).unwrap();
            fixture.mkdir("results/out");
        }
        let second = session.spawn(command("/bin/cat"));
        let exits = session.shutdown(WAIT);
        if swap {
            assert!(second.is_err());
            assert_eq!(exits.len(), 1);
            assert_eq!(session.outcome(), DirectOutcome::LaunchFailed);
            assert_eq!(fs::read(old.join("movie")).unwrap(), DATA);
            assert!(!fixture.output().try_exists().unwrap());
        } else {
            assert_eq!(second.unwrap().position(), 1);
            assert_eq!(exits.len(), 2);
            assert_eq!(session.outcome(), DirectOutcome::ExitedCleanly);
        }
    }
}

#[test]
fn losing_the_reservation_discards_an_otherwise_stable_inspection() {
    let fixture = Fixture::new();
    let session = fixture.run(false);
    let marker = fixture.0.join("session/.active");
    let result = session.inspect_output(|_| fs::write(&marker, b"unexpected").unwrap());
    assert_eq!(result, Err(OutputError::Session));
    rejected(&session);
    drop(session);
    assert_eq!(fs::read(marker).unwrap(), b"unexpected");
    assert_eq!(fs::read(fixture.output()).unwrap(), DATA);
}

#[test]
fn missing_linked_and_oversized_files_never_reach_the_reader() {
    for case in ["missing", "symbolic", "hard", "oversize"] {
        let fixture = Fixture::new();
        let mut session = fixture.prepared();
        session.spawn(command("/bin/cat")).unwrap();
        let source = fixture.0.join("other");
        fs::write(&source, DATA).unwrap();
        let output = fixture.output();
        match case {
            "missing" => {}
            "symbolic" => symlink(&source, &output).unwrap(),
            "hard" => fs::hard_link(&source, &output).unwrap(),
            _ => fs::write(&output, b"clips").unwrap(),
        }
        assert!(session.shutdown(WAIT)[0].as_ref().unwrap().status.success());
        rejected(&session);
        assert_eq!(fs::read(source).unwrap(), DATA);
        match case {
            "missing" => assert!(!output.try_exists().unwrap()),
            "oversize" => assert_eq!(fs::read(output).unwrap(), b"clips"),
            _ => assert_eq!(fs::read(output).unwrap(), DATA),
        }
    }
}

#[test]
fn identical_replacements_do_not_reuse_inspection_evidence() {
    for case in ["before", "during", "file"] {
        let fixture = Fixture::new();
        let session = fixture.run(false);
        let old = fixture.0.join("old");
        let replace = || {
            if case == "file" {
                fs::rename(fixture.output(), &old).unwrap();
            } else {
                fs::rename(fixture.0.join("results/out"), &old).unwrap();
                fixture.mkdir("results/out");
            }
            fs::write(fixture.output(), DATA).unwrap();
        };
        if case == "before" {
            replace();
            rejected(&session);
        } else {
            assert!(session.inspect_output(|_| replace()).is_err());
        }
        let original = if case == "file" {
            old
        } else {
            old.join("movie")
        };
        assert_eq!(fs::read(original).unwrap(), DATA);
        assert_eq!(fs::read(fixture.output()).unwrap(), DATA);
    }
}

#[test]
fn changing_the_open_file_invalidates_the_result() {
    let fixture = Fixture::new();
    let session = fixture.run(false);
    let result = session.inspect_output(|_| fs::write(fixture.output(), b"edit").unwrap());
    assert!(result.is_err());
    assert_eq!(fs::read(fixture.output()).unwrap(), b"edit");
}

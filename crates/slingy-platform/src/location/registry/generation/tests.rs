use super::*;
use crate::registry::{DATABASE, DirectoryTree, ProjectLocation, Target, chain};
use crate::tests::Fixture;
use std::fs;

fn register<'a>(
    state: &'a ProjectLocation,
    checkout: &'a ProjectLocation,
    staging: &ProjectLocation,
) -> (Registry<'a>, Claim) {
    let target = Target::inspect(state, checkout).unwrap();
    let mut registry = target.connect(state, checkout).unwrap();
    registry
        .adopt(&target, |operation, project, main| {
            Ok(Claim {
                operation,
                project,
                main,
                name: "generation-test".to_owned(),
                staging: chain(staging)?.finalize().into(),
                staging_tree: DirectoryTree::read(staging)?,
                created_registry: target.creates_database(),
                fingerprint: [1; 32],
                gaps: 0,
            })
        })
        .unwrap();
    let (_, claim) = registry.registered_claim().unwrap().unwrap();
    (registry, claim)
}

fn record(id: u128, prior: Option<GenerationRecord>) -> GenerationRecord {
    let revision = prior.map_or(1, |old| old.revision + 1);
    GenerationRecord {
        id,
        previous: prior.map(|old| old.id),
        revision,
        content: [id as u8; 32],
        evidence: [revision as u8; 32],
        lease: [5; 16],
    }
}

fn roots<const N: usize>() -> ([Fixture; N], [ProjectLocation; N]) {
    let dirs = std::array::from_fn(|_| Fixture::new());
    let handles = dirs
        .each_ref()
        .map(|root| ProjectLocation::open(&root.0).unwrap());
    (dirs, handles)
}

#[test]
fn history_reader_is_read_only_and_never_creates_a_registry_or_sidecars() {
    let (dirs, [state, checkout, staging]) = roots();
    let folder = &dirs[0].0;
    let path = folder.join(DATABASE);
    assert_eq!(
        Registry::open_read_only(&state, &checkout).unwrap_err(),
        Issue::Missing
    );
    assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
    let (writer, claim) = register(&state, &checkout, &staging);
    let a = record(1, None);
    writer.switch_generation(&claim, None, a).unwrap();
    drop(writer);
    let before = fs::read(&path).unwrap();
    let reader = Registry::open_read_only(&state, &checkout).unwrap();
    assert!(reader.connection.is_readonly("main").unwrap());
    assert_eq!(reader.generation_page(&claim, None, 1).unwrap().0, Some(a));
    assert_eq!(
        reader.switch_generation(&claim, Some(a), record(2, Some(a))),
        Err(Issue::Storage)
    );
    let error = reader
        .connection
        .execute("DELETE FROM generation_head", [])
        .unwrap_err();
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::ReadOnly)
    );
    drop(reader);
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
}

#[test]
fn a_live_history_reader_and_new_opens_refuse_all_sidecars_without_cleanup() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    for suffix in ["journal", "wal", "shm"] {
        let (dirs, [state, checkout, staging]) = roots();
        let folder = &dirs[0].0;
        let (writer, claim) = register(&state, &checkout, &staging);
        drop(writer);
        let reader = Registry::open_read_only(&state, &checkout).unwrap();
        let before = fs::read(folder.join(DATABASE)).unwrap();
        let sidecar = folder.join(format!("{DATABASE}-{suffix}"));
        fs::File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&sidecar)
            .unwrap()
            .write_all(b"preserve")
            .unwrap();
        assert_eq!(
            reader.generation_page(&claim, None, 1),
            Err(Issue::Conflict)
        );
        drop(reader);
        assert_eq!(
            Registry::open_read_only(&state, &checkout).unwrap_err(),
            Issue::Conflict
        );
        assert_eq!(fs::read(&sidecar).unwrap(), b"preserve");
        assert_eq!(fs::read(folder.join(DATABASE)).unwrap(), before);
        assert_eq!(fs::read_dir(folder).unwrap().count(), 2);
    }
}

#[test]
fn wal_header_with_no_sidecars_is_refused_before_sqlite_can_create_them() {
    let (dirs, [state, checkout, staging]) = roots();
    let (writer, _) = register(&state, &checkout, &staging);
    let mode: String = writer
        .connection
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    drop(writer);
    let folder = &dirs[0].0;
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
    let before = fs::read(folder.join(DATABASE)).unwrap();
    assert_eq!(&before[18..20], &[2, 2]);
    assert_eq!(
        Registry::open_read_only(&state, &checkout).unwrap_err(),
        Issue::Invalid
    );
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
    assert_eq!(fs::read(folder.join(DATABASE)).unwrap(), before);
}

#[test]
fn history_pages_keep_the_tip_and_original_creation_across_rechecks_and_returns() {
    let (_dirs, [state, checkout, staging]) = roots();
    let (writer, claim) = register(&state, &checkout, &staging);
    let reader = Registry::open_read_only(&state, &checkout).unwrap();
    for (through, limit) in [(Some(0), 1), (None, 0), (None, 129), (None, usize::MAX)] {
        assert_eq!(
            reader.generation_page(&claim, through, limit),
            Err(Issue::Conflict)
        );
    }
    assert_eq!(
        reader.generation_page(&claim, None, 128),
        Ok((None, vec![]))
    );
    assert_eq!(
        reader.generation_page(&claim, Some(1), 1),
        Ok((None, vec![]))
    );
    let mut tip = None;
    // First 128 are new. The final two recheck 128 and then restore 1.
    writer
        .write(|_, db, _| {
            for id in (1..=128).chain([128, 1]) {
                tip = Some(append(db, &claim, tip, record(id, tip))?);
            }
            Ok(())
        })
        .unwrap();
    let (active, page) = reader.generation_page(&claim, None, 128).unwrap();
    assert_eq!(active, tip);
    assert_eq!(page.len(), 128);
    assert_eq!(format!("{:?}", page[0]), "GenerationEntry [private]");
    assert_eq!(page[0].first_revision, 1);
    assert_eq!(page[1].first_revision, 128);
    assert_eq!(page[2].first_revision, 128);
    assert!(
        page.iter()
            .map(|row| row.record.revision)
            .eq((3..=130).rev())
    );
    let (active, first) = reader.generation_page(&claim, Some(2), 128).unwrap();
    assert_eq!(active, tip);
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].record.revision, 2);
    assert_eq!(first[1].record.revision, 1);
    let stored: i64 = reader
        .connection
        .query_row(
            "SELECT published_at FROM generation_checkpoint WHERE revision=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(first[1].published_at, stored);
    for through in [131, u64::MAX] {
        assert_eq!(
            reader.generation_page(&claim, Some(through), 1),
            Ok((tip, vec![]))
        );
    }
}

#[test]
fn recover_a_lost_reply_after_another_switch_and_reselect_an_older_environment() {
    let (_dirs, [state, checkout, staging]) = roots();
    let (writer, claim) = register(&state, &checkout, &staging);
    let reader = Registry::open(&state, &checkout).unwrap();
    let registration = reader.registered().unwrap();
    assert_eq!(reader.generation(&claim, None), Ok(None));
    let a = record(writer.generation_id().unwrap(), None);
    assert_eq!(format!("{a:?}"), "GenerationRecord [private]");
    assert_eq!(writer.switch_generation(&claim, None, a), Ok(a));
    let b = record(writer.generation_id().unwrap(), Some(a));
    assert_eq!(
        reader.switch_generation(&claim, None, record(b.id, None)),
        Err(Issue::Conflict)
    );
    assert_eq!(reader.switch_generation(&claim, Some(a), b), Ok(b));
    drop(writer);
    drop(reader);

    let fresh = Registry::open(&state, &checkout).unwrap();
    assert_eq!(fresh.generation(&claim, Some(1)), Ok(Some(a)));
    assert_eq!(fresh.generation(&claim, None), Ok(Some(b)));
    let restored = record(a.id, Some(b));
    assert_ne!(restored.evidence, a.evidence);
    assert_eq!(
        fresh.switch_generation(&claim, Some(b), restored),
        Ok(restored)
    );
    assert_eq!(fresh.generation(&claim, None), Ok(Some(restored)));
    assert_eq!(fresh.generation(&claim, Some(2)), Ok(Some(b)));
    assert_eq!(fresh.generation(&claim, Some(4)), Ok(None));
    assert_eq!(fresh.registered().unwrap(), registration);
    // Matching the current ID alone would admit a stale A -> B request.
    assert_eq!(
        fresh.switch_generation(&claim, Some(a), b),
        Err(Issue::Conflict)
    );
}

#[test]
fn stale_record_content_owner_and_lease_never_replace_a_head() {
    let (_dirs, [state, checkout, stage, neighbor, second]) = roots();
    let (registry, claim) = register(&state, &checkout, &stage);
    let (other, theirs) = register(&state, &neighbor, &second);
    let a = record(1, None);
    let b = record(2, Some(a));
    let c = record(3, Some(b));
    registry.switch_generation(&claim, None, a).unwrap();
    registry.switch_generation(&claim, Some(a), b).unwrap();
    for invalid in [
        GenerationRecord { revision: 4, ..c },
        GenerationRecord {
            previous: Some(a.id),
            ..c
        },
        GenerationRecord { id: 0, ..c },
        GenerationRecord {
            lease: [9; 16],
            ..c
        },
        GenerationRecord { id: a.id, ..c }, // wrong content for a previous ID
        GenerationRecord {
            evidence: b.evidence,
            ..record(b.id, Some(b))
        },
    ] {
        assert_eq!(
            registry.switch_generation(&claim, Some(b), invalid),
            Err(Issue::Conflict)
        );
    }
    let stale = GenerationRecord {
        evidence: [8; 32],
        ..b
    };
    assert_eq!(
        registry.switch_generation(&claim, Some(stale), c),
        Err(Issue::Conflict)
    );
    assert_eq!(other.generation(&claim, None), Err(Issue::Conflict));
    assert_eq!(other.generation_page(&claim, None, 1), Err(Issue::Conflict));
    assert_eq!(other.generation(&theirs, None), Ok(None));
    let independent = GenerationRecord {
        lease: [7; 16],
        ..record(3, None)
    };
    for invalid in [
        record(3, None), // same lease as the other Main
        GenerationRecord {
            lease: [0; 16],
            ..independent
        },
        GenerationRecord {
            lease: independent.lease,
            ..a
        }, // same ID and content, wrong owner
    ] {
        assert_eq!(
            other.switch_generation(&theirs, None, invalid),
            Err(Issue::Conflict)
        );
    }
    other.switch_generation(&theirs, None, independent).unwrap();
    assert_eq!(registry.generation(&claim, None), Ok(Some(b)));
    assert_eq!(other.generation(&theirs, None), Ok(Some(independent)));
}

#[test]
fn a_failed_head_update_rolls_back_both_the_checkpoint_and_new_generation() {
    let (_dirs, [state, checkout, staging]) = roots();
    let (registry, claim) = register(&state, &checkout, &staging);
    let a = record(1, None);
    let b = record(2, Some(a));
    registry.switch_generation(&claim, None, a).unwrap();
    // Inject a local failure only after both inserts, without changing
    // the persistent schema or exposing a production failure hook.
    registry
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER abort_switch BEFORE UPDATE ON main.generation_head
         WHEN (SELECT count(*) FROM generation_checkpoint)=2
          AND (SELECT count(*) FROM environment_generation)=2
         BEGIN SELECT RAISE(ABORT,'injected failure'); END;",
        )
        .unwrap();
    assert_eq!(
        registry.switch_generation(&claim, Some(a), b),
        Err(Issue::Storage)
    );
    drop(registry);
    let fresh = Registry::open(&state, &checkout).unwrap();
    assert_eq!(fresh.generation(&claim, None), Ok(Some(a)));
    assert_eq!(fresh.generation(&claim, Some(2)), Ok(None));
    assert_eq!(fresh.switch_generation(&claim, Some(a), b), Ok(b));
}

#[test]
fn detect_history_damage_on_a_live_handle_and_on_reopen() {
    for edit in [
        "UPDATE generation_head SET revision=1",
        "DELETE FROM generation_head",
        "UPDATE generation_checkpoint SET evidence=zeroblob(32) WHERE revision=1",
        "UPDATE generation_checkpoint SET previous=zeroblob(16) WHERE revision=2",
        "UPDATE environment_generation SET first_revision=1 WHERE first_revision=2",
        "DELETE FROM generation_checkpoint WHERE revision=1",
    ] {
        let (_dirs, [state, checkout, staging]) = roots();
        let (registry, claim) = register(&state, &checkout, &staging);
        let a = record(1, None);
        let b = record(2, Some(a));
        registry.switch_generation(&claim, None, a).unwrap();
        registry.switch_generation(&claim, Some(a), b).unwrap();
        assert_eq!(registry.connection.execute(edit, []).unwrap(), 1);
        assert_eq!(registry.generation(&claim, None), Err(Issue::Invalid));
        assert_eq!(
            registry.generation_page(&claim, Some(1), 1),
            Err(Issue::Invalid)
        );
        assert_eq!(
            registry.generation_page(&claim, None, 1),
            Err(Issue::Invalid)
        );
        assert_eq!(
            registry.switch_generation(&claim, Some(b), record(3, Some(b))),
            Err(Issue::Invalid)
        );
        drop(registry);
        assert_eq!(
            Registry::open_read_only(&state, &checkout).unwrap_err(),
            Issue::Invalid
        );
        assert_eq!(
            Registry::open(&state, &checkout).unwrap_err(),
            Issue::Invalid
        );
    }
}

#[test]
fn v3_keeps_setup_and_staging_without_any_implicit_upgrade() {
    let (dirs, [state, checkout, staging, neighbor, second]) = roots();
    let (registry, claim) = register(&state, &checkout, &staging);
    let original = registry.registered().unwrap();
    registry
        .connection
        .execute_batch(
            "BEGIN IMMEDIATE;
         DROP TABLE generation_head;
         DROP TABLE generation_checkpoint;
         DROP TABLE environment_generation;
         PRAGMA user_version=3;
         COMMIT;",
        )
        .unwrap();
    drop(registry);
    let path = dirs[0].0.join(DATABASE);
    let before = fs::read(&path).unwrap();
    let reader = Registry::open_read_only(&state, &checkout).unwrap();
    assert_eq!(reader.generation_page(&claim, None, 1), Err(Issue::Legacy));
    drop(reader);
    let registry = Registry::open(&state, &checkout).unwrap();
    assert_eq!(registry.registered().unwrap(), original);
    assert!(registry.registered_claim().unwrap().unwrap().1 == claim);
    assert_eq!(registry.generation_id(), Err(Issue::Legacy));
    assert_eq!(registry.generation(&claim, None), Err(Issue::Legacy));
    assert_eq!(
        registry.switch_generation(&claim, None, record(1, None)),
        Err(Issue::Legacy)
    );
    drop(registry);
    assert_eq!(fs::read(path).unwrap(), before);
    let (another, _) = register(&state, &neighbor, &second);
    assert!(another.registered_claim().unwrap().is_some());
    assert_eq!(another.generation_id(), Err(Issue::Legacy));
}

#[test]
fn process_loss_before_commit_keeps_the_old_checkpoint_active() {
    use std::os::unix::fs::DirBuilderExt;
    use std::process::{self, Command};

    const CHILD: &str = "SLINGY_TEST_GENERATION_INTERRUPTION";
    let a = record(1, None);
    let b = record(2, Some(a));
    if let Some(expected) = std::env::var_os(CHILD) {
        let root = std::env::current_dir().unwrap();
        assert_eq!(root.as_os_str(), expected);
        let [state, checkout, stage] = ["state", "checkout", "stage"].map(|name| {
            let dir = root.join(name);
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            ProjectLocation::open(&dir).unwrap()
        });
        let (registry, claim) = register(&state, &checkout, &stage);
        registry.switch_generation(&claim, None, a).unwrap();
        registry
            .write::<()>(|identity, db, schema| {
                owner(db, identity, schema, &claim)?;
                append(db, &claim, Some(a), b)?;
                assert_eq!(history(db, &claim, |_| {})?.active, Some(b));
                // Spill dirty pages, then leave SQLite no opportunity to
                // roll the transaction back before the next process opens it.
                db.cache_flush()?;
                process::exit(86);
            })
            .unwrap();
        panic!("interruption was not reached");
    }
    let fixture = Fixture::new();
    let root = fixture.0.canonicalize().unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .current_dir(&root)
        .env_clear()
        .env(CHILD, &root)
        .args(["--exact", "location::registry::generation::tests::process_loss_before_commit_keeps_the_old_checkpoint_active"])
        .output().unwrap();
    assert_eq!(child.status.code(), Some(86), "{child:?}");
    assert!(root.join("state/registry.sqlite3-journal").is_file());
    let state = ProjectLocation::open(&root.join("state")).unwrap();
    let checkout = ProjectLocation::open(&root.join("checkout")).unwrap();
    let journal = root.join("state/registry.sqlite3-journal");
    let database = root.join("state/registry.sqlite3");
    let before = (fs::read(&journal).unwrap(), fs::read(&database).unwrap());
    assert_eq!(
        Registry::open_read_only(&state, &checkout).unwrap_err(),
        Issue::Conflict
    );
    assert_eq!(fs::read(journal).unwrap(), before.0);
    assert_eq!(fs::read(database).unwrap(), before.1);
    let recovered = Registry::open(&state, &checkout).unwrap();
    let (_, claim) = recovered.registered_claim().unwrap().unwrap();
    assert_eq!(recovered.generation(&claim, None), Ok(Some(a)));
    assert_eq!(recovered.generation(&claim, Some(2)), Ok(None));
    assert_eq!(recovered.switch_generation(&claim, Some(a), b), Ok(b));
}

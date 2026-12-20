//! A process dies after SQLite spills an uncommitted change to disk.
use super::*;
use rusqlite::{Connection, OpenFlags};
use std::io::Write;
use std::process::{self, Command};

const WRITER: &str = "SLINGY_TEST_REGISTRY_WRITER";
const INTERRUPTED: i32 = 83;

fn interrupt_writer() -> ! {
    let cwd = std::env::current_dir().unwrap();
    let state_path = cwd.join("state");
    let checkout_path = cwd.join("checkout");
    // Even a direct invocation must never open a pre-existing registry.
    directory(&state_path);
    directory(&checkout_path);
    let state = ProjectLocation::open(&state_path).unwrap();
    let checkout = ProjectLocation::open(&checkout_path).unwrap();
    let mut registry = Registry::create(&state, &checkout).unwrap();
    let id = reserve_new(&mut registry);
    drop(registry);

    let db = Connection::open_with_flags(
        state_path.join(DATABASE),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(db.execute("DELETE FROM checkout_setup", []).unwrap(), 1);
    db.cache_flush().unwrap();
    // Send the committed ID over a separate pipe from the test harness output.
    std::io::stderr().write_all(&id.to_be_bytes()).unwrap();
    process::exit(INTERRUPTED);
}

#[test]
fn reopening_rolls_back_an_interrupted_delete() {
    if let Some(expected) = std::env::var_os(WRITER) {
        assert_eq!(std::env::current_dir().unwrap(), PathBuf::from(expected));
        interrupt_writer();
    }

    let root = Fixture::new();
    let cwd = root.0.canonicalize().unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .current_dir(&cwd)
        .env_clear()
        .env(WRITER, &cwd)
        .args([
            "--exact",
            "interruption::reopening_rolls_back_an_interrupted_delete",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(INTERRUPTED), "{result:?}");
    let id = u128::from_be_bytes(result.stderr.try_into().unwrap());
    let journal = cwd.join("state").join(format!("{DATABASE}-journal"));
    assert!(fs::metadata(&journal).unwrap().len() > 0);

    let state = root.select("state");
    let checkout = root.select("checkout");
    let registry = Registry::open(&state, &checkout).unwrap();
    assert_eq!(registry.pending(), Ok(Some(id)));
    drop(registry);
    let mut reopened = Registry::open(&state, &checkout).unwrap();
    assert_eq!(reopened.reserve(), Ok(Reservation::Existing(id)));
}

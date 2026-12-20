use super::{Fingerprint, Identity, Issue, Key};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, config::DbConfig, params};
use std::path::Path;
use std::time::Duration;

const APPLICATION: u32 = u32::from_be_bytes(*b"SLGY");
const VERSION: u32 = 1;
const STORAGE: &str = "CREATE TABLE storage (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    origin BLOB NOT NULL CHECK(length(origin) = 32)
) STRICT";
const PENDING: &str = "CREATE TABLE pending_setup (
    operation BLOB PRIMARY KEY CHECK(length(operation) = 16 AND operation != zeroblob(16)),
    root BLOB UNIQUE NOT NULL CHECK(length(root) = 16),
    path BLOB UNIQUE NOT NULL CHECK(length(path) = 32),
    evidence BLOB NOT NULL CHECK(length(evidence) = 32)
) STRICT";

pub(super) fn connect(path: &Path) -> Result<Connection, Issue> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NOFOLLOW
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE;
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::ZERO)?;
    if !db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?
        || db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?
        || !db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FKEY, true)?
        || db.is_readonly("main")?
    {
        return Err(Issue::Storage);
    }
    db.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA synchronous=EXTRA; PRAGMA fullfsync=ON;")?;
    if db.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, u32>(0))? != 1
        || db.query_row("PRAGMA synchronous", [], |r| r.get::<_, u32>(0))? != 3
        || db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))? != "delete"
    {
        return Err(Issue::Invalid);
    }
    Ok(db)
}

pub(super) fn initialize(db: &mut Connection, origin: &Fingerprint) -> Result<(), Issue> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.pragma_update(None, "application_id", APPLICATION)?;
    tx.pragma_update(None, "user_version", VERSION)?;
    tx.execute(STORAGE, [])?;
    tx.execute(PENDING, [])?;
    tx.execute("INSERT INTO storage VALUES (1, ?1)", [origin])?;
    tx.commit()?;
    Ok(())
}

pub(super) fn validate(db: &Connection, origin: &Fingerprint) -> Result<(), Issue> {
    let tx = db.unchecked_transaction()?;
    check_schema(&tx, origin)?;
    if tx.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))? != "ok"
        || tx.prepare("PRAGMA foreign_key_check")?.exists([])?
    {
        return Err(Issue::Invalid);
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn check_schema(db: &Connection, origin: &Fingerprint) -> Result<(), Issue> {
    if db.query_row("PRAGMA application_id", [], |r| r.get::<_, u32>(0))? != APPLICATION
        || db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? != VERSION
    {
        return Err(Issue::Invalid);
    }
    let mut schema =
        db.prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name LIMIT 3")?;
    let mut rows = schema.query([])?;
    for expected in [PENDING, STORAGE] {
        let row = rows.next()?.ok_or(Issue::Invalid)?;
        if row.get_ref(0)?.as_str().ok() != Some(expected) {
            return Err(Issue::Invalid);
        }
    }
    if rows.next()?.is_some() {
        return Err(Issue::Invalid);
    }
    let saved: Fingerprint =
        db.query_row("SELECT origin FROM storage WHERE singleton=1", [], |r| {
            r.get(0)
        })?;
    if &saved != origin {
        return Err(Issue::Conflict);
    }
    Ok(())
}

impl Identity {
    // Matching only the old path would accept a replacement. Matching only
    // the directory number would follow a move or a reused file number.
    pub(super) fn find(&self, db: &Connection) -> Result<Option<u128>, Issue> {
        let mut stmt = db.prepare(
            "SELECT operation, root, path, evidence FROM pending_setup WHERE root=?1 OR path=?2",
        )?;
        let mut rows = stmt.query(params![self.root, self.path])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let operation = u128::from_le_bytes(row.get(0)?);
        let saved = Self {
            root: row.get(1)?,
            path: row.get(2)?,
            evidence: row.get(3)?,
        };
        if saved != *self || rows.next()?.is_some() {
            return Err(Issue::Conflict);
        }
        if operation == 0 {
            return Err(Issue::Invalid);
        }
        Ok(Some(operation))
    }

    pub(super) fn insert(&self, db: &Connection) -> Result<u128, Issue> {
        let id: Key = db.query_row(
            "INSERT INTO pending_setup(operation, root, path, evidence)
             VALUES(randomblob(16), ?1, ?2, ?3) RETURNING operation",
            params![self.root, self.path, self.evidence],
            |r| r.get(0),
        )?;
        Ok(u128::from_le_bytes(id))
    }
}

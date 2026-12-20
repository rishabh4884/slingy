use super::{Claim, Fingerprint, Identity, Issue, Key, Registration};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, config::DbConfig, params};
use std::path::Path;
use std::time::Duration;

const APPLICATION: u32 = u32::from_be_bytes(*b"SLGY");
const VERSION: u32 = 2;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Schema {
    Legacy,
    Current,
}
const STORAGE: &str = "CREATE TABLE storage (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    origin BLOB NOT NULL CHECK(length(origin) = 32)
) STRICT";
const LEGACY: &str = "CREATE TABLE pending_setup (
    operation BLOB PRIMARY KEY CHECK(length(operation) = 16 AND operation != zeroblob(16)),
    root BLOB UNIQUE NOT NULL CHECK(length(root) = 16),
    path BLOB UNIQUE NOT NULL CHECK(length(path) = 32),
    evidence BLOB NOT NULL CHECK(length(evidence) = 32)
) STRICT";

// The checkout row outlives its setup. Publication adds one receipt
// rather than transferring ownership through a delete / insert gap.
const CHECKOUT: &str = "CREATE TABLE checkout_setup (
    operation BLOB PRIMARY KEY CHECK(length(operation) = 16 AND operation != zeroblob(16)),
    ancestor_count INTEGER NOT NULL CHECK(ancestor_count BETWEEN 1 AND 64),
    root BLOB UNIQUE NOT NULL CHECK(length(root) = 16),
    path BLOB UNIQUE NOT NULL CHECK(length(path) = 32),
    evidence BLOB NOT NULL CHECK(length(evidence) = 32)
) STRICT";
const ANCESTOR: &str = "CREATE TABLE checkout_ancestor (
    ancestor BLOB NOT NULL CHECK(length(ancestor) = 16),
    operation BLOB NOT NULL REFERENCES checkout_setup(operation) ON DELETE CASCADE,
    PRIMARY KEY(operation, ancestor)
) STRICT";
const PLAN: &str = "CREATE TABLE setup_plan (
    operation BLOB PRIMARY KEY REFERENCES checkout_setup(operation),
    project BLOB UNIQUE NOT NULL CHECK(length(project)=16 AND project!=zeroblob(16) AND project!=operation),
    main BLOB UNIQUE NOT NULL CHECK(length(main)=16 AND main!=zeroblob(16) AND main!=project AND main!=operation),
    name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 128),
    staging BLOB UNIQUE NOT NULL CHECK(length(staging)=32),
    fingerprint BLOB NOT NULL CHECK(length(fingerprint)=32),
    gaps INTEGER NOT NULL CHECK(gaps BETWEEN 0 AND 4294967295),
    created_registry INTEGER NOT NULL CHECK(created_registry IN (0,1)),
    reserved_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT";
const REGISTRATION: &str = "CREATE TABLE main_registration (
    operation BLOB PRIMARY KEY REFERENCES setup_plan(operation),
    revision INTEGER NOT NULL CHECK(revision=1),
    status TEXT NOT NULL CHECK(status='unverified'),
    registered_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT";
const CURRENT_SCHEMA: [&str; 5] = [ANCESTOR, CHECKOUT, REGISTRATION, PLAN, STORAGE];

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
    for sql in [STORAGE, CHECKOUT, ANCESTOR, PLAN, REGISTRATION] {
        tx.execute(sql, [])?;
    }
    tx.execute("INSERT INTO storage VALUES (1, ?1)", [origin])?;
    tx.commit()?;
    Ok(())
}

pub(super) fn validate(db: &Connection, origin: &Fingerprint) -> Result<(), Issue> {
    let tx = db.unchecked_transaction()?;
    let schema = check_schema(&tx, origin)?;
    if tx.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))? != "ok"
        || tx.prepare("PRAGMA foreign_key_check")?.exists([])?
    {
        return Err(Issue::Invalid);
    }
    if schema == Schema::Current {
        check_ancestry(&tx)?;
    }
    tx.commit()?;
    Ok(())
}

// A foreign key protects against orphaned ancestors, but cannot detect
// a missing ancestor. Don't accept an apparently free parent in that case.
fn check_ancestry(db: &Connection) -> Result<(), Issue> {
    if db
        .prepare(
            "SELECT 1 FROM checkout_setup s WHERE ancestor_count !=
        (SELECT count(*) FROM checkout_ancestor a WHERE a.operation=s.operation)",
        )?
        .exists([])?
    {
        return Err(Issue::Invalid);
    }
    Ok(())
}

pub(super) fn check_schema(db: &Connection, origin: &Fingerprint) -> Result<Schema, Issue> {
    if db.query_row("PRAGMA application_id", [], |r| r.get::<_, u32>(0))? != APPLICATION {
        return Err(Issue::Invalid);
    }
    // Legacy reservations remain inspectable. Upgrading a live registry
    // needs its own backup, validation and migration protocol.
    let (version, expected): (_, &[&str]) =
        match db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? {
            1 => (Schema::Legacy, &[LEGACY, STORAGE]),
            VERSION => (Schema::Current, &CURRENT_SCHEMA),
            _ => return Err(Issue::Invalid),
        };
    let mut schema =
        db.prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")?;
    let mut rows = schema.query([])?;
    for &sql in expected {
        let row = rows.next()?.ok_or(Issue::Invalid)?;
        if row.get_ref(0)?.as_str().ok() != Some(sql) {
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
    Ok(version)
}

impl Identity {
    // Matching only the old path would accept a replacement. Matching only
    // the directory number would follow a move or a reused file number.
    pub(super) fn find(&self, db: &Connection, schema: Schema) -> Result<Option<u128>, Issue> {
        let mut stmt = db.prepare(match schema {
            Schema::Legacy => "SELECT operation, root, path, evidence FROM pending_setup WHERE root=?1 OR path=?2",
            Schema::Current => "SELECT operation, root, path, evidence, ancestor_count FROM checkout_setup WHERE root=?1 OR path=?2",
        })?;
        let mut rows = stmt.query(params![self.root, self.path])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let operation = u128::from_le_bytes(row.get(0)?);
        if schema == Schema::Current && row.get::<_, u32>(4)? as usize != self.ancestors.len() {
            return Err(Issue::Invalid);
        }
        if row.get::<_, Key>(1)? != self.root
            || row.get::<_, Fingerprint>(2)? != self.path
            || row.get::<_, Fingerprint>(3)? != self.evidence
            || rows.next()?.is_some()
        {
            return Err(Issue::Conflict);
        }
        if operation == 0 {
            return Err(Issue::Invalid);
        }
        if schema == Schema::Current {
            let mut stmt = db.prepare(
                "SELECT ancestor FROM checkout_ancestor WHERE operation=?1 ORDER BY ancestor",
            )?;
            let mut rows = stmt.query([operation.to_le_bytes()])?;
            for expected in &self.ancestors {
                if rows.next()?.ok_or(Issue::Invalid)?.get::<_, Key>(0)? != *expected {
                    return Err(Issue::Conflict);
                }
            }
            if rows.next()?.is_some() {
                return Err(Issue::Conflict);
            }
        }
        Ok(Some(operation))
    }

    pub(super) fn insert(&self, db: &Connection) -> Result<u128, Issue> {
        check_ancestry(db)?;
        // Check both directions without enumerating a checkout or trusting
        // a path prefix. Two siblings can still share a parent.
        if db
            .prepare("SELECT 1 FROM checkout_ancestor WHERE ancestor=?1")?
            .exists([self.root])?
        {
            return Err(Issue::Conflict);
        }
        let mut parent = db.prepare("SELECT 1 FROM checkout_setup WHERE root=?1")?;
        for id in &self.ancestors {
            if parent.exists([id])? {
                return Err(Issue::Conflict);
            }
        }
        let id: Key = db.query_row(
            "INSERT INTO checkout_setup(operation, root, path, evidence, ancestor_count)
             VALUES(randomblob(16), ?1, ?2, ?3, ?4) RETURNING operation",
            params![
                self.root,
                self.path,
                self.evidence,
                self.ancestors.len() as u32
            ],
            |r| r.get(0),
        )?;
        let mut add =
            db.prepare("INSERT INTO checkout_ancestor(ancestor,operation) VALUES(?1,?2)")?;
        for ancestor in &self.ancestors {
            add.execute(params![ancestor, id])?;
        }
        Ok(u128::from_le_bytes(id))
    }
}

pub(super) fn registration(
    db: &Connection,
    operation: u128,
) -> Result<Option<Registration>, Issue> {
    let mut stmt = db.prepare(
        "SELECT p.project,p.main,p.name,r.revision,p.gaps,r.status
         FROM main_registration r LEFT JOIN setup_plan p USING(operation) WHERE r.operation=?1",
    )?;
    let mut rows = stmt.query([operation.to_le_bytes()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let result = Registration {
        project: u128::from_le_bytes(row.get(0)?),
        main: u128::from_le_bytes(row.get(1)?),
        name: row.get(2)?,
        revision: row.get(3)?,
        gaps: row.get(4)?,
    };
    if result.project == 0
        || result.main == 0
        || result.project == result.main
        || result.revision != 1
        || !result.name.bytes().any(|c| c.is_ascii_alphanumeric())
        || !result
            .name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        || row.get_ref(5)?.as_str().ok() != Some("unverified")
    {
        return Err(Issue::Invalid);
    }
    Ok(Some(result))
}

impl Claim {
    pub(super) fn save(&self, db: &Connection) -> Result<(), Issue> {
        if db
            .prepare("SELECT 1 FROM setup_plan WHERE staging=?1")?
            .exists([self.staging])?
        {
            return Err(Issue::Occupied);
        }
        db.execute(
            "INSERT INTO setup_plan(operation,project,main,name,staging,fingerprint,gaps,created_registry)
                    VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                self.operation.to_le_bytes(),
                self.project,
                self.main,
                self.name,
                self.staging,
                self.fingerprint,
                self.gaps,
                self.created_registry
            ],
        )?;
        Ok(())
    }

    pub(super) fn load(db: &Connection, operation: u128) -> Result<Self, Issue> {
        let mut query = db.prepare(
            "SELECT project,main,name,staging,fingerprint,gaps,created_registry
               FROM setup_plan WHERE operation=?1",
        )?;
        let mut rows = query.query([operation.to_le_bytes()])?;
        let row = rows.next()?.ok_or(Issue::Conflict)?;
        Ok(Self {
            operation,
            project: row.get(0)?,
            main: row.get(1)?,
            name: row.get(2)?,
            staging: row.get(3)?,
            fingerprint: row.get(4)?,
            gaps: row.get(5)?,
            created_registry: match row.get::<_, u32>(6)? {
                0 => false,
                1 => true,
                _ => return Err(Issue::Invalid),
            },
        })
    }

    pub(super) fn confirm(&self, db: &Connection) -> Result<(), Issue> {
        if Self::load(db, self.operation)? != *self {
            return Err(Issue::Conflict);
        }
        Ok(())
    }
}

pub(super) fn publish(db: &Connection, operation: u128) -> Result<Registration, Issue> {
    db.execute(
        "INSERT INTO main_registration(operation,revision,status) VALUES (?1,1,'unverified')",
        [operation.to_le_bytes()],
    )?;
    registration(db, operation)?.ok_or(Issue::Invalid)
}

use super::{Claim, DirectoryTree, Fingerprint, Identity, Issue, Key, Registration, generation};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, config::DbConfig, params};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;

const APPLICATION: u32 = u32::from_be_bytes(*b"SLGY");
const VERSION: u32 = 4;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Schema {
    Reservations,
    Registrations,
    Staging,
    Current,
}

impl Schema {
    pub(super) fn supports_setup(self) -> bool {
        matches!(self, Self::Staging | Self::Current)
    }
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
const STAGING: &str = "CREATE TABLE staging_root (
    operation BLOB PRIMARY KEY REFERENCES setup_plan(operation),
    ancestor_count INTEGER NOT NULL CHECK(ancestor_count BETWEEN 1 AND 64),
    root BLOB UNIQUE NOT NULL CHECK(length(root) = 16)
) STRICT";
const STAGING_ANCESTOR: &str = "CREATE TABLE staging_ancestor (
    ancestor BLOB NOT NULL CHECK(length(ancestor) = 16),
    operation BLOB NOT NULL REFERENCES staging_root(operation) ON DELETE CASCADE,
    PRIMARY KEY(operation, ancestor)
) STRICT";
const TREE_CHECK: &str = "CREATE TABLE tree_check (
    operation BLOB PRIMARY KEY REFERENCES checkout_setup(operation) ON DELETE CASCADE,
    checkout BLOB NOT NULL CHECK(length(checkout)=32),
    staging BLOB CHECK(length(staging)=32)
) STRICT";
const REGISTRATION_SCHEMA: [&str; 5] = [ANCESTOR, CHECKOUT, REGISTRATION, PLAN, STORAGE];
const STAGING_SCHEMA: [&str; 8] = [
    ANCESTOR,
    CHECKOUT,
    REGISTRATION,
    PLAN,
    STAGING_ANCESTOR,
    STAGING,
    STORAGE,
    TREE_CHECK,
];
const CURRENT_SCHEMA: [&str; 11] = [
    ANCESTOR,
    CHECKOUT,
    generation::ENVIRONMENT,
    generation::CHECKPOINT,
    generation::HEAD,
    REGISTRATION,
    PLAN,
    STAGING_ANCESTOR,
    STAGING,
    STORAGE,
    TREE_CHECK,
];

pub(super) fn connect(path: &Path, read_only: bool) -> Result<Connection, Issue> {
    let access = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let flags = access
        | OpenFlags::SQLITE_OPEN_NOFOLLOW
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE;
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::ZERO)?;
    if !db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?
        || db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?
        || !db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FKEY, true)?
        || db.is_readonly("main")? != read_only
    {
        return Err(Issue::Storage);
    }
    if read_only {
        db.execute_batch("PRAGMA query_only=ON;")?;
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
    for sql in [
        STORAGE,
        CHECKOUT,
        ANCESTOR,
        PLAN,
        REGISTRATION,
        STAGING,
        STAGING_ANCESTOR,
        TREE_CHECK,
        generation::ENVIRONMENT,
        generation::CHECKPOINT,
        generation::HEAD,
    ] {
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
    if schema != Schema::Reservations {
        check_ancestry(&tx, schema)?;
    }
    if schema == Schema::Current {
        generation::validate(&tx)?;
    }
    tx.commit()?;
    Ok(())
}

// Before using the absence of a root as evidence, validate the containment
// index. A foreign key cannot catch a missing or substituted ancestor.
fn check_ancestry(db: &Connection, schema: Schema) -> Result<(), Issue> {
    if schema == Schema::Registrations {
        // The previous format recorded counts but no independent checksum.
        if db
            .prepare(
                "SELECT 1 FROM checkout_setup s WHERE ancestor_count !=
             (SELECT count(*) FROM checkout_ancestor a WHERE a.operation=s.operation)",
            )?
            .exists([])?
        {
            return Err(Issue::Invalid);
        }
        return Ok(());
    }
    let mut operations = db.prepare(
        "SELECT c.operation, c.root, c.ancestor_count, t.checkout,
                p.operation IS NOT NULL, s.root, s.ancestor_count, t.staging
         FROM checkout_setup c LEFT JOIN tree_check t USING(operation)
         LEFT JOIN setup_plan p USING(operation) LEFT JOIN staging_root s USING(operation)",
    )?;
    let mut checkout = db.prepare(CHECKOUT_PARENTS)?;
    let mut staging = db.prepare(STAGING_PARENTS)?;
    let mut rows = operations.query([])?;
    while let Some(row) = rows.next()? {
        let operation = row.get::<_, Key>(0)?;
        let tree = DirectoryTree::load(&mut checkout, operation, row.get(1)?, row.get(2)?)?;
        if tree.checksum(operation) != row.get::<_, Fingerprint>(3)? {
            return Err(Issue::Invalid);
        }
        if row.get::<_, bool>(4)? {
            let tree = DirectoryTree::load(&mut staging, operation, row.get(5)?, row.get(6)?)?;
            if tree.checksum(operation) != row.get::<_, Fingerprint>(7)? {
                return Err(Issue::Invalid);
            }
        } else if row.get::<_, Option<Key>>(5)?.is_some()
            || row.get::<_, Option<Fingerprint>>(7)?.is_some()
        {
            return Err(Issue::Invalid);
        }
    }
    Ok(())
}

pub(super) fn check_schema(db: &Connection, origin: &Fingerprint) -> Result<Schema, Issue> {
    if db.query_row("PRAGMA application_id", [], |r| r.get::<_, u32>(0))? != APPLICATION {
        return Err(Issue::Invalid);
    }
    // V1 and v2 remain inspectable. V3 keeps all existing setup operations.
    // Upgrading requires separate backup, validation and migration.
    let (version, expected): (_, &[&str]) =
        match db.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? {
            1 => (Schema::Reservations, &[LEGACY, STORAGE]),
            2 => (Schema::Registrations, &REGISTRATION_SCHEMA),
            3 => (Schema::Staging, &STAGING_SCHEMA),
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
            Schema::Reservations => "SELECT operation, root, path, evidence FROM pending_setup WHERE root=?1 OR path=?2",
            Schema::Registrations | Schema::Staging | Schema::Current => "SELECT operation, root, path, evidence, ancestor_count FROM checkout_setup WHERE root=?1 OR path=?2",
        })?;
        let mut rows = stmt.query(params![self.tree.root, self.path])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let operation = u128::from_le_bytes(row.get(0)?);
        if schema != Schema::Reservations
            && row.get::<_, u32>(4)? as usize != self.tree.ancestors.len()
        {
            return Err(Issue::Invalid);
        }
        if row.get::<_, Key>(1)? != self.tree.root
            || row.get::<_, Fingerprint>(2)? != self.path
            || row.get::<_, Fingerprint>(3)? != self.evidence
            || rows.next()?.is_some()
        {
            return Err(Issue::Conflict);
        }
        if operation == 0 {
            return Err(Issue::Invalid);
        }
        // A controller can keep its connection while waiting for approval.
        // Recheck this checkout's evidence even on an already open handle.
        if schema.supports_setup() {
            let id = operation.to_le_bytes();
            let checksum: Fingerprint = db.query_row(
                "SELECT checkout FROM tree_check WHERE operation=?1",
                [id],
                |row| row.get(0),
            )?;
            if checksum != self.tree.checksum(id) {
                return Err(Issue::Invalid);
            }
        }
        if schema != Schema::Reservations {
            let mut stmt = db.prepare(CHECKOUT_PARENTS)?;
            let mut rows = stmt.query([operation.to_le_bytes()])?;
            for expected in &self.tree.ancestors {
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
        check_ancestry(db, Schema::Current)?;
        self.tree.require_separation(db)?;
        let id: Key = db.query_row(
            "INSERT INTO checkout_setup(operation, root, path, evidence, ancestor_count)
             VALUES(randomblob(16), ?1, ?2, ?3, ?4) RETURNING operation",
            params![
                self.tree.root,
                self.path,
                self.evidence,
                self.tree.ancestors.len() as u32
            ],
            |r| r.get(0),
        )?;
        let mut add =
            db.prepare("INSERT INTO checkout_ancestor(ancestor,operation) VALUES(?1,?2)")?;
        for ancestor in &self.tree.ancestors {
            add.execute(params![ancestor, id])?;
        }
        db.execute(
            "INSERT INTO tree_check(operation,checkout) VALUES(?1,?2)",
            params![id, self.tree.checksum(id)],
        )?;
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

const CHECKOUT_PARENTS: &str =
    "SELECT ancestor FROM checkout_ancestor WHERE operation=?1 ORDER BY ancestor LIMIT 65";
const STAGING_PARENTS: &str =
    "SELECT ancestor FROM staging_ancestor WHERE operation=?1 ORDER BY ancestor LIMIT 65";

impl DirectoryTree {
    // Detect accidental damage to the directory index. This cannot make
    // an untrusted registry authoritative or substitute for live handles.
    fn checksum(&self, operation: Key) -> Fingerprint {
        let mut digest = Sha256::new()
            .chain_update(b"slingy-directory-tree-v1")
            .chain_update(operation)
            .chain_update(self.root);
        for ancestor in &self.ancestors {
            digest.update(ancestor);
        }
        digest.finalize().into()
    }

    // Called within the same write transaction as the reservation. The
    // candidate may be neither a parent nor a child of an existing root.
    // Sharing a parent with another checkout or stage is fine.
    pub(super) fn require_separation(&self, db: &Connection) -> Result<(), Issue> {
        if db
            .prepare(
                "SELECT 1 FROM checkout_ancestor WHERE ancestor=?1
             UNION ALL SELECT 1 FROM staging_ancestor WHERE ancestor=?1",
            )?
            .exists([self.root])?
        {
            return Err(Issue::Conflict);
        }
        let mut occupied = db.prepare(
            "SELECT 1 FROM checkout_setup WHERE root=?1
             UNION ALL SELECT 1 FROM staging_root WHERE root=?1",
        )?;
        for id in self.ancestors.iter().chain([&self.root]) {
            if occupied.exists([id])? {
                return Err(Issue::Conflict);
            }
        }
        Ok(())
    }

    fn save_staging(&self, db: &Connection, operation: Key) -> Result<(), Issue> {
        self.require_separation(db)?;
        db.execute(
            "INSERT INTO staging_root(operation, root, ancestor_count) VALUES(?1, ?2, ?3)",
            params![operation, self.root, self.ancestors.len() as u32],
        )?;
        let mut add =
            db.prepare("INSERT INTO staging_ancestor(ancestor,operation) VALUES(?1,?2)")?;
        for ancestor in &self.ancestors {
            add.execute(params![ancestor, operation])?;
        }
        if db.execute(
            "UPDATE tree_check SET staging=?1 WHERE operation=?2 AND staging IS NULL",
            params![self.checksum(operation), operation],
        )? != 1
        {
            return Err(Issue::Invalid);
        }
        Ok(())
    }

    fn load_staging(db: &Connection, operation: Key) -> Result<Self, Issue> {
        let (root, count, expected): (Key, u32, Fingerprint) = db.query_row(
            "SELECT root,ancestor_count,t.staging FROM staging_root JOIN tree_check t USING(operation) WHERE operation=?1",
            [operation],
            |row| Ok((row.get(0)?, row.get(1)?,row.get(2)?)),
        )?;
        let tree = Self::load(&mut db.prepare(STAGING_PARENTS)?, operation, root, count)?;
        if tree.checksum(operation) != expected {
            return Err(Issue::Invalid);
        }
        Ok(tree)
    }

    fn load(
        stmt: &mut rusqlite::Statement<'_>,
        operation: Key,
        root: Key,
        count: u32,
    ) -> Result<Self, Issue> {
        let ancestors = stmt
            .query_map([operation], |row| row.get(0))?
            .collect::<Result<Vec<Key>, _>>()?;
        if !(1..=64).contains(&count)
            || ancestors.len() != count as usize
            || ancestors.contains(&root)
        {
            return Err(Issue::Invalid);
        }
        Ok(Self { root, ancestors })
    }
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
        self.staging_tree
            .save_staging(db, self.operation.to_le_bytes())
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
            staging_tree: DirectoryTree::load_staging(db, operation.to_le_bytes())?,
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

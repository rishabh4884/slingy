//! An immutable environment identity can be selected more than once.
//! Each switch adds a fresh checkpoint and advances the same Main's head
//! in one transaction. No paths, executable commands or approvals are stored.
use super::{Claim, Fingerprint, Identity, Issue, Key, Registry, Schema, database};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fmt;

#[cfg(test)]
mod tests;

pub(super) const ENVIRONMENT: &str = "CREATE TABLE environment_generation (
    generation BLOB PRIMARY KEY CHECK(length(generation)=16 AND generation!=zeroblob(16)),
    operation BLOB NOT NULL REFERENCES main_registration(operation),
    content BLOB NOT NULL CHECK(length(content)=32),
    first_revision INTEGER NOT NULL CHECK(first_revision>0),
    UNIQUE(operation, generation)
) STRICT";
pub(super) const CHECKPOINT: &str = "CREATE TABLE generation_checkpoint (
    operation BLOB NOT NULL,
    revision INTEGER NOT NULL CHECK(revision>0),
    generation BLOB NOT NULL,
    previous BLOB,
    evidence BLOB NOT NULL CHECK(length(evidence)=32),
    lease BLOB NOT NULL CHECK(length(lease)=16 AND lease!=zeroblob(16)),
    published_at INTEGER NOT NULL,
    checksum BLOB NOT NULL CHECK(length(checksum)=32),
    PRIMARY KEY(operation, revision),
    FOREIGN KEY(operation, generation) REFERENCES environment_generation(operation, generation),
    CHECK((revision=1 AND previous IS NULL) OR
          (revision>1 AND previous IS NOT NULL AND length(previous)=16))
) STRICT";
pub(super) const HEAD: &str = "CREATE TABLE generation_head (
    operation BLOB PRIMARY KEY,
    revision INTEGER NOT NULL,
    lease BLOB UNIQUE NOT NULL CHECK(length(lease)=16 AND lease!=zeroblob(16)),
    FOREIGN KEY(operation, revision) REFERENCES generation_checkpoint(operation, revision)
) STRICT";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct GenerationRecord {
    pub(crate) id: u128,
    pub(crate) revision: u64,
    pub(crate) previous: Option<u128>,
    pub(crate) content: Fingerprint,
    pub(crate) evidence: Fingerprint,
    pub(crate) lease: Key,
}

impl fmt::Debug for GenerationRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GenerationRecord [private]")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct GenerationEntry {
    pub(crate) record: GenerationRecord,
    pub(crate) first_revision: u64,
    pub(crate) published_at: i64,
}

impl fmt::Debug for GenerationEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GenerationEntry [private]")
    }
}

impl GenerationRecord {
    fn follows(self, prior: Option<Self>) -> bool {
        self.id != 0
            && self.lease != [0; 16]
            && prior.is_none_or(|entry| entry.lease == self.lease)
            && self.previous == prior.map(|record| record.id)
            // Fresh results can supersede earlier evidence on an unchanged
            // environment. Do not append a second copy of the same result.
            && prior.is_none_or(|entry| self.id != entry.id || self.evidence != entry.evidence)
            && self.revision <= i64::MAX as u64
            && self.revision.checked_sub(1) == Some(prior.map_or(0, |record| record.revision))
    }

    // Detect accidental damage, including an older entry being substituted.
    // The caller must still protect the registry and verify the actual tree.
    fn checksum(self, prior: Fingerprint, published_at: i64) -> Fingerprint {
        Sha256::new()
            .chain_update(b"slingy-generation-checkpoint-v1")
            .chain_update(prior)
            .chain_update(self.revision.to_le_bytes())
            .chain_update(self.previous.unwrap_or_default().to_le_bytes())
            .chain_update(self.id.to_le_bytes())
            .chain_update(self.content)
            .chain_update(self.evidence)
            .chain_update(self.lease)
            .chain_update(published_at.to_le_bytes())
            .finalize()
            .into()
    }
}

struct History {
    active: Option<GenerationRecord>,
    checksum: Fingerprint,
}

// Stream one owner's history in revision order. Missing links, a detached
// environment or a head pointing anywhere but the tip invalidate the lookup.
// Retain no unbounded list of historical entries.
fn history(
    db: &Connection,
    claim: &Claim,
    mut collect: impl FnMut(GenerationEntry),
) -> Result<History, Issue> {
    let operation = claim.operation.to_le_bytes();
    let mut checksum = Sha256::new()
        .chain_update(b"slingy-generation-owner-v1")
        .chain_update(operation)
        .chain_update(claim.project)
        .chain_update(claim.main)
        .chain_update(claim.staging)
        .chain_update(claim.fingerprint)
        .finalize()
        .into();
    let mut entries = db.prepare(
        "SELECT c.revision,c.generation,c.previous,g.content,c.evidence,
                c.published_at,c.checksum,g.first_revision,c.lease
         FROM generation_checkpoint c LEFT JOIN environment_generation g USING(operation,generation)
         WHERE c.operation=?1 ORDER BY c.revision",
    )?;
    let mut rows = entries.query([operation])?;
    let mut active = None;
    let mut creations = 0i64;
    while let Some(row) = rows.next()? {
        let record = GenerationRecord {
            revision: u64::try_from(row.get::<_, i64>(0)?).map_err(|_| Issue::Invalid)?,
            id: u128::from_le_bytes(row.get(1)?),
            previous: row.get::<_, Option<Key>>(2)?.map(u128::from_le_bytes),
            content: row.get(3)?,
            evidence: row.get(4)?,
            lease: row.get(8)?,
        };
        let published_at = row.get(5)?;
        checksum = record.checksum(checksum, published_at);
        let first = u64::try_from(row.get::<_, i64>(7)?).map_err(|_| Issue::Invalid)?;
        if !record.follows(active)
            || row.get::<_, Fingerprint>(6)? != checksum
            || first == 0
            || first > record.revision
        {
            return Err(Issue::Invalid);
        }
        // Each identity must contribute exactly one creation, even if
        // the same generation is selected again in later checkpoints.
        creations += i64::from(first == record.revision);
        collect(GenerationEntry {
            record,
            first_revision: first,
            published_at,
        });
        active = Some(record);
    }
    let head: Option<(i64, Key)> = db
        .query_row(
            "SELECT revision,lease FROM generation_head WHERE operation=?1",
            [operation],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let count: i64 = db.query_row(
        "SELECT count(*) FROM environment_generation WHERE operation=?1",
        [operation],
        |r| r.get(0),
    )?;
    if head != active.map(|entry| (entry.revision as i64, entry.lease)) || count != creations {
        return Err(Issue::Invalid);
    }
    Ok(History { active, checksum })
}

// Called after checking all foreign keys, so every head and checkpoint
// must already reference an existing generation with a registered owner.
pub(super) fn validate(db: &Connection) -> Result<(), Issue> {
    let mut owners = db.prepare("SELECT DISTINCT operation FROM environment_generation")?;
    let mut rows = owners.query([])?;
    while let Some(row) = rows.next()? {
        let operation = u128::from_le_bytes(row.get(0)?);
        let claim = Claim::load(db, operation)?;
        database::registration(db, operation)?.ok_or(Issue::Invalid)?;
        history(db, &claim, |_| {})?;
    }
    Ok(())
}

fn owner(db: &Connection, identity: &Identity, schema: Schema, claim: &Claim) -> Result<(), Issue> {
    if schema != Schema::Current {
        return Err(Issue::Legacy);
    }
    if identity.find(db, schema)? != Some(claim.operation)
        || database::registration(db, claim.operation)?.is_none()
    {
        return Err(Issue::Conflict);
    }
    claim.confirm(db)
}

impl Registry<'_> {
    // This is an opaque candidate name only. Publication rechecks ownership.
    pub(in crate::location) fn generation_id(&self) -> Result<u128, Issue> {
        self.read(|_, db, schema| {
            if schema != Schema::Current {
                return Err(Issue::Legacy);
            }
            let key: Key = db.query_row("SELECT randomblob(16)", [], |row| row.get(0))?;
            if key == [0; 16]
                || db
                    .prepare("SELECT 1 FROM environment_generation WHERE generation=?1")?
                    .exists([key])?
            {
                return Err(Issue::Conflict);
            }
            Ok(u128::from_le_bytes(key))
        })
    }

    // Reconcile a lost response by querying its exact revision. A newer
    // switch may already have won another revision on the same Main.
    pub(in crate::location) fn generation(
        &self,
        claim: &Claim,
        revision: Option<u64>,
    ) -> Result<Option<GenerationRecord>, Issue> {
        self.read(|identity, db, schema| {
            owner(db, identity, schema, claim)?;
            let mut requested = None;
            let log = history(db, claim, |entry| {
                if revision == Some(entry.record.revision) {
                    requested = Some(entry.record);
                }
            })?;
            Ok(if revision.is_some() {
                requested
            } else {
                log.active
            })
        })
    }

    // Validate the entire chain even when displaying an older page. Keep
    // just the requested window in memory and return its tip in the same
    // snapshot. An absent revision must never silently select a neighbour.
    pub(in crate::location) fn generation_page(
        &self,
        claim: &Claim,
        through: Option<u64>,
        limit: usize,
    ) -> Result<(Option<GenerationRecord>, Vec<GenerationEntry>), Issue> {
        if !(1..=128).contains(&limit) || through == Some(0) {
            return Err(Issue::Conflict);
        }
        self.read(|identity, db, schema| {
            owner(db, identity, schema, claim)?;
            let mut page = VecDeque::with_capacity(limit);
            let log = history(db, claim, |entry| {
                if through.is_none_or(|last| entry.record.revision <= last) {
                    if page.len() == limit {
                        page.pop_back();
                    }
                    page.push_front(entry);
                }
            })?;
            if through.is_some_and(|end| page.front().is_none_or(|row| row.record.revision != end))
            {
                page.clear();
            }
            Ok((log.active, page.into()))
        })
    }

    pub(in crate::location) fn switch_generation(
        &self,
        claim: &Claim,
        expected: Option<GenerationRecord>,
        next: GenerationRecord,
    ) -> Result<GenerationRecord, Issue> {
        self.write(|identity, db, schema| {
            owner(db, identity, schema, claim)?;
            append(db, claim, expected, next)
        })
    }
}

// The caller owns the immediate write transaction through the final
// registry and checkout checks. Nothing publishes until that commit.
fn append(
    db: &Connection,
    claim: &Claim,
    expected: Option<GenerationRecord>,
    next: GenerationRecord,
) -> Result<GenerationRecord, Issue> {
    let log = history(db, claim, |_| {})?;
    if expected != log.active || !next.follows(log.active) {
        return Err(Issue::Conflict);
    }
    let operation = claim.operation.to_le_bytes();
    let id = next.id.to_le_bytes();
    let revision = i64::try_from(next.revision).map_err(|_| Issue::Conflict)?;
    if db
        .prepare("SELECT 1 FROM generation_head WHERE lease=?1 AND operation!=?2")?
        .exists(params![next.lease, operation])?
    {
        return Err(Issue::Conflict);
    }
    let prior: Option<(Key, Fingerprint)> = db
        .query_row(
            "SELECT operation,content FROM environment_generation WHERE generation=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some(existing) = prior {
        if existing != (operation, next.content) {
            return Err(Issue::Conflict);
        }
    } else {
        db.execute(
            "INSERT INTO environment_generation(operation,generation,content,first_revision)
             VALUES(?1,?2,?3,?4)",
            params![operation, id, next.content, revision],
        )?;
    }
    let now: i64 = db.query_row("SELECT unixepoch()", [], |row| row.get(0))?;
    let sum = next.checksum(log.checksum, now);
    db.execute(
        "INSERT INTO generation_checkpoint(
            operation,revision,generation,previous,evidence,lease,published_at,checksum)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            operation,
            revision,
            id,
            next.previous.map(u128::to_le_bytes),
            next.evidence,
            next.lease,
            now,
            sum
        ],
    )?;
    if db.execute(
        "INSERT INTO generation_head(operation,revision,lease) VALUES(?1,?2,?3)
         ON CONFLICT(operation) DO UPDATE SET revision=excluded.revision
         WHERE generation_head.revision=excluded.revision-1",
        params![operation, revision, next.lease],
    )? != 1
    {
        return Err(Issue::Conflict);
    }
    Ok(next)
}

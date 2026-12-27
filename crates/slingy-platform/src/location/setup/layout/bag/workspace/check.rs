//! Per-workspace trial reservations. Keep the editable directory and its
//! completed binding unchanged. Two new staging siblings form a pair, so
//! losing either one cannot silently reset an interrupted reservation.
use super::super::Idle;
use super::{
    Error, FILES, File, Main, PREFIX, PathBuf, ProjectLocation, RECORD, Result, SetupStore, Stamp,
    Validated, binding, directory, disk, names, valid, validate,
};
use crate::setup::{access, state};
use crate::supervision::{RecoveryWatch, Reservation, ReserveError};
use rustix::fs::{Dir, Mode, OFlags, fsync, openat};
use sha2::{Digest, Sha256};
use std::cell::{Cell, OnceCell};
use std::fmt;
use std::io::{Read, Write};
use std::sync::atomic::AtomicBool;

const ACTIVE: &str = ".active";

pub(super) struct Session {
    dir: File,
    stamp: Stamp,
    owner: Stamp,
}

struct Active {
    idle: Idle,
    parent: Stamp,
    session: Session,
    marker: Stamp,
}

/// A process-bound location review for one restricted trial. The caller
/// must protect the storage, exclude external writers and separately review
/// and revalidate the task, all inputs and the worker's restrictions.
#[must_use = "keep the check alive through trial cleanup"]
pub struct WorkspaceCheck<'a> {
    main: Main<'a>,
    name: String,
    parent: File,
    before: Stamp,
    folder: File,
    pinned: Stamp,
    selected: Validated,
    checkout: ProjectLocation,
    prior: Option<Session>,
    attempted: Cell<bool>,
    active: OnceCell<Active>,
}

impl fmt::Debug for WorkspaceCheck<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WorkspaceCheck [private]")
    }
}

fn trial_name(name: &str) -> String {
    format!("bag-trial-v1-{name}")
}

fn owner_name(name: &str) -> String {
    format!("bag-owner-v1-{name}")
}

pub(super) fn unused(parent: &File, name: &str) -> Result<()> {
    disk::absent(parent, &trial_name(name))?;
    disk::absent(parent, &owner_name(name))
}

impl Session {
    pub(super) fn confirm(&self, parent: &File, name: &str) -> Result<()> {
        self.stamp.confirm(&self.dir)?;
        self.stamp.named(parent, &trial_name(name))?;
        self.owner.named(parent, &owner_name(name))
    }
}

// Bind the dedicated session directory and its private owner record to
// this exact registered workspace, including its original editable root.
// As with workspace publication, storage itself must be trusted.
fn owner_digest(
    main: &Main<'_>,
    name: &str,
    folder: &File,
    digest: [u8; 32],
    dir: &File,
    owner: &File,
) -> Result<[u8; 32]> {
    Ok(Sha256::new()
        .chain_update(b"slingy-bag-trial-v1")
        .chain_update(digest)
        .chain_update(binding(main, name, folder, dir, owner)?)
        .finalize()
        .into())
}

fn members(dir: &File, live: bool) -> Result<()> {
    let mut found = false;
    for (i, entry) in Dir::read_from(dir).map_err(|_| Error::Storage)?.enumerate() {
        if i >= 3 {
            return Err(Error::Changed);
        }
        let entry = entry.map_err(|_| Error::Storage)?;
        match entry.file_name().to_str() {
            Ok("." | "..") => continue,
            Ok(ACTIVE) if !live => return Err(Error::Reservation(ReserveError::RecoveryRequired)),
            Ok(ACTIVE) if !found => found = true,
            _ => return Err(Error::Changed),
        }
    }
    if live != found {
        return Err(Error::Changed);
    }
    Ok(())
}

pub(super) fn require_idle(
    main: &Main<'_>,
    parent: &File,
    name: &str,
    folder: &File,
    digest: [u8; 32],
) -> Result<Option<Session>> {
    match disk::absent(parent, &trial_name(name)) {
        Ok(()) => {
            disk::absent(parent, &owner_name(name))?;
            Ok(None)
        }
        Err(Error::Occupied) => open_session(main, parent, name, folder, digest, false).map(Some),
        Err(error) => Err(error),
    }
}

fn open_session(
    main: &Main<'_>,
    parent: &File,
    name: &str,
    folder: &File,
    digest: [u8; 32],
    live: bool,
) -> Result<Session> {
    let (dir, stamp) = disk::open(parent, &trial_name(name), None)?;
    if !crate::private_directory(&dir) || !access::local_volume(&dir, true) {
        return Err(Error::Metadata);
    }
    members(&dir, live)?;
    let (mut file, owner) = disk::open(parent, &owner_name(name), None)?;
    if owner.is_dir() || owner.size() != 32 {
        return Err(Error::Changed);
    }
    let expected = owner_digest(main, name, folder, digest, &dir, &file)?;
    let mut actual = [0; 32];
    file.read_exact(&mut actual).map_err(|_| Error::Storage)?;
    if actual != expected {
        return Err(Error::Changed);
    }
    owner.named(parent, &owner_name(name))?;
    stamp.named(parent, &trial_name(name))?;
    Ok(Session { dir, stamp, owner })
}

impl SetupStore<'_> {
    /// Inspect only the selected private binding, reservation and location
    /// metadata, plus Main's registration and idle state. No workspace file
    /// contents, input snapshots, new directories or long-lived locks.
    pub fn review_workspace_check<'a>(
        &'a self,
        checkout: &'a ProjectLocation,
        name: &str,
    ) -> Result<WorkspaceCheck<'a>> {
        if !valid(name) {
            return Err(Error::InvalidName);
        }
        let main = Main::open(self, checkout)?;
        let idle = main.lock()?;
        main.check(&idle)?;
        let parent = directory(&main.staging)?;
        let before = Stamp::read(&parent)?;
        let (available, remaining) = names(&parent, false, &AtomicBool::new(false))?;
        if !available.contains(name) {
            return Err(Error::UnknownWorkspace);
        }
        let slot = format!("{PREFIX}{name}");
        let (folder, pinned) = disk::open(&parent, &slot, None)?;
        let selected = validate(&main, name, &folder, RECORD)?;
        let prior = require_idle(&main, &parent, name, &folder, selected.digest)?;
        if prior.is_none() && remaining < 2 {
            return Err(Error::Limit);
        }
        let path = main.staging.normalized_path().join(slot).join(FILES);
        let checkout = ProjectLocation::open(&path).map_err(|_| Error::Changed)?;
        let review = WorkspaceCheck {
            main,
            name: name.to_owned(),
            parent,
            before,
            folder,
            pinned,
            selected,
            checkout,
            prior,
            attempted: Cell::new(false),
            active: OnceCell::new(),
        };
        review.ready(&idle)?;
        Ok(review)
    }
}

impl WorkspaceCheck<'_> {
    /// Pinned editable root for a trusted task reviewer. Grant the worker
    /// only the separately approved snapshots, never this storage handle.
    pub fn checkout(&self) -> &ProjectLocation {
        &self.checkout
    }

    /// Private foreground display only.
    pub fn path(&self) -> PathBuf {
        self.checkout.normalized_path()
    }

    fn binding(&self, idle: &Idle) -> Result<()> {
        self.main.check(idle)?;
        let store = self.main.store;
        state::check_preparation(
            &self.checkout,
            store.home,
            &store.state,
            Some(&self.main.staging),
        )
        .map_err(Error::Local)?;
        let present = |name| !matches!(self.checkout.project().probe(name), Ok(None));
        if !matches!(self.checkout.setup_git(), Ok(None))
            || (present("HEAD") && (present("objects") || present("refs") || present("commondir")))
        {
            return Err(Error::Git);
        }
        self.selected.tree.confirm(&directory(&self.checkout)?)?;
        self.selected.tree.named(&self.folder, FILES)?;
        self.selected.record.named(&self.folder, RECORD)?;
        self.pinned.confirm(&self.folder)?;
        self.pinned
            .named(&self.parent, &format!("{PREFIX}{}", self.name))?;
        validate(&self.main, &self.name, &self.folder, RECORD)?;
        Ok(())
    }

    fn ready(&self, idle: &Idle) -> Result<()> {
        self.binding(idle)?;
        if let Some(session) = &self.prior {
            session.confirm(&self.parent, &self.name)?;
        }
        require_idle(
            &self.main,
            &self.parent,
            &self.name,
            &self.folder,
            self.selected.digest,
        )?;
        self.before.confirm(&self.parent)
    }

    /// Revalidate before approval and while this trial's reservation is
    /// live. After cleanup, start over with a new review. This verifies the
    /// location and reservation only. File contents need independent checks.
    pub fn recheck(&self) -> Result<()> {
        let Some(active) = self.active.get() else {
            if self.attempted.get() {
                return Err(Error::Changed);
            }
            return self.ready(&self.main.lock()?);
        };
        self.binding(&active.idle)?;
        let session = open_session(
            &self.main,
            &self.parent,
            &self.name,
            &self.folder,
            self.selected.digest,
            true,
        )?;
        active
            .session
            .owner
            .named(&self.parent, &owner_name(&self.name))?;
        active.session.stamp.confirm(&session.dir)?;
        active.marker.named(&session.dir, ACTIVE)?;
        drop(RecoveryWatch::attach(&session.dir).map_err(Error::Reservation)?);
        active.parent.confirm(&self.parent)
    }

    fn create_session(&self) -> Result<Session> {
        let dir = disk::create_dir(&self.parent, &trial_name(&self.name))?;
        if !access::local_volume(&dir, true) {
            return Err(Error::Metadata);
        }
        let name = owner_name(&self.name);
        let flags =
            OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::WRONLY;
        let mut file = File::from(
            openat(&self.parent, name.as_str(), flags, Mode::RUSR | Mode::WUSR)
                .map_err(|_| Error::Storage)?,
        );
        let empty = Stamp::read(&file)?;
        if empty.is_dir() || empty.size() != 0 {
            return Err(Error::Changed);
        }
        empty.named(&self.parent, &name)?;
        let bytes = owner_digest(
            &self.main,
            &self.name,
            &self.folder,
            self.selected.digest,
            &dir,
            &file,
        )?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| Error::Storage)?;
        open_session(
            &self.main,
            &self.parent,
            &self.name,
            &self.folder,
            self.selected.digest,
            false,
        )
    }

    /// Only after explicit approval of the restricted task and private
    /// session state. Hold this review through cleanup. On any doubt drop
    /// the reservation, preserving its marker. Only the trusted supervisor
    /// can confirm cleanup and explicitly release it. Never retry a failure
    /// against the same review or automatically remove a partial pair.
    pub fn reserve_approved(&self) -> Result<Reservation> {
        if self.attempted.replace(true) {
            return Err(Error::Busy);
        }
        let idle = self.main.lock()?;
        self.ready(&idle)?;
        let created;
        let session = match &self.prior {
            Some(session) => session,
            None => {
                created = self.create_session()?;
                &created
            }
        };
        let parent = Stamp::read(&self.parent)?;
        fsync(&session.dir)
            .and_then(|()| fsync(&self.parent))
            .map_err(|_| Error::Storage)?;
        self.binding(&idle)?;
        session.owner.named(&self.parent, &owner_name(&self.name))?;
        session.stamp.named(&self.parent, &trial_name(&self.name))?;
        parent.confirm(&self.parent)?;
        let reservation = Reservation::acquire(&session.dir).map_err(Error::Reservation)?;
        let session = open_session(
            &self.main,
            &self.parent,
            &self.name,
            &self.folder,
            self.selected.digest,
            true,
        )?;
        let (_, marker) = disk::open(&session.dir, ACTIVE, None)?;
        self.active
            .set(Active {
                idle,
                parent,
                session,
                marker,
            })
            .map_err(|_| Error::Changed)?;
        self.recheck()?;
        Ok(reservation)
    }
}

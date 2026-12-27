//! Read only the current account's registry. A failed selection must never
//! start setup, try another home, recover a journal or create a database.
use super::{Issue, LocalIssue, ProjectLocation, Selection, Settings, SetupStore, index};
use crate::registry;
use crate::setup::WheelPreparationError;
use crate::setup::generation::{GenerationError, GenerationHistory};
use std::fmt;

/// Fixed diagnostics keep account names, project paths and private records
/// out of both terminal and machine-readable errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryIssue {
    Local(LocalIssue),
    Unregistered,
    Unsupported,
    InvalidPage,
    UnknownCheckpoint,
    Busy,
    Unavailable,
}

impl fmt::Display for HistoryIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(LocalIssue::Setup(Issue::Git)) => f.write_str(
                "Git settings may redirect this checkout. Check the overrides in slingy init --preview",
            ),
            Self::Local(issue) => issue.fmt(f),
            Self::Unregistered => f.write_str(
                "no completed Main registration was found. Check the selected folder and account",
            ),
            Self::Unsupported => f.write_str(
                "this registry predates environment history. Preserve it for a supported migration",
            ),
            Self::InvalidPage => GenerationError::InvalidPage.fmt(f),
            Self::UnknownCheckpoint => GenerationError::UnknownCheckpoint.fmt(f),
            Self::Busy => f.write_str("the registry is busy. Try reading history again later"),
            Self::Unavailable => f.write_str(
                "could not verify history in read-only mode. Preserve the registry and check for interrupted work",
            ),
        }
    }
}

impl std::error::Error for HistoryIssue {}

impl From<LocalIssue> for HistoryIssue {
    fn from(issue: LocalIssue) -> Self {
        match issue {
            LocalIssue::Setup(Issue::Registry(issue)) => match issue {
                registry::Issue::Missing => Self::Local(LocalIssue::Incomplete),
                registry::Issue::Legacy => Self::Unsupported,
                registry::Issue::Busy => Self::Busy,
                _ => Self::Unavailable,
            },
            _ => Self::Local(issue),
        }
    }
}

impl From<GenerationError> for HistoryIssue {
    fn from(error: GenerationError) -> Self {
        use GenerationError::{Preparation, Registry};
        use WheelPreparationError::{Local, Unregistered};
        match error {
            GenerationError::InvalidPage => Self::InvalidPage,
            GenerationError::UnknownCheckpoint => Self::UnknownCheckpoint,
            Preparation(Unregistered) => Self::Unregistered,
            Registry(issue) => LocalIssue::Setup(Issue::Registry(issue)).into(),
            Preparation(Local(issue)) => issue.into(),
            _ => Self::Unavailable,
        }
    }
}

/// Read the selected Main's history, newest first, starting at the specified
/// revision (inclusive) or the active one. As for registration, this queries
/// the OS account record. No prompt, project execution or recovery is needed.
/// A result describes recorded changes only. It cannot establish readiness.
pub fn local_history(
    checkout: &ProjectLocation,
    through: Option<u64>,
    limit: usize,
) -> Result<GenerationHistory, HistoryIssue> {
    read(checkout, through, limit, Settings::current)
}

pub(super) fn read(
    checkout: &ProjectLocation,
    through: Option<u64>,
    limit: usize,
    settings: impl Fn() -> Result<Settings, LocalIssue>,
) -> Result<GenerationHistory, HistoryIssue> {
    let main = LocalMain::select(checkout, settings()?)?;
    let history = main.store()?.generation_history(checkout, through, limit)?;
    main.0.recheck(settings()?)?;
    Ok(history)
}

/// Keep the same checkout and private account location across a foreground
/// review. Selection alone grants no authority to modify or recover a store.
pub struct LocalMain<'a>(Selection<'a>);

impl<'a> LocalMain<'a> {
    pub fn open(checkout: &'a ProjectLocation) -> Result<Self, HistoryIssue> {
        Self::select(checkout, Settings::current()?)
    }

    fn select(checkout: &'a ProjectLocation, settings: Settings) -> Result<Self, HistoryIssue> {
        if index::git_overrides().next().is_some() {
            return Err(HistoryIssue::Local(Issue::Git.into()));
        }
        let selection = Selection::new(checkout, settings)?;
        if selection.observed.registry.is_none() {
            return Err(HistoryIssue::Unregistered);
        }
        Ok(Self(selection))
    }

    /// Exact local paths for a foreground review only.
    pub fn checkout_path(&self) -> std::path::PathBuf {
        self.0.checkout.normalized_path()
    }

    pub fn state_path(&self) -> &std::path::Path {
        &self.0.state
    }

    pub fn recheck(&self) -> Result<(), LocalIssue> {
        self.0.recheck(Settings::current()?)
    }

    pub fn store(&self) -> Result<SetupStore<'_>, LocalIssue> {
        SetupStore::open(&self.0.observed.base).map_err(LocalIssue::from)
    }
}

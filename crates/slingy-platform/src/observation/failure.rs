//! Failed runs have a separate, exact-length message. Indices reference
//! the approved request. Never accept a path, module name or exception
//! string from a running project.
use crate::python_worker::WorkerError;

/// Only the caller can associate an index with a reviewed name. For a
/// dependency, check the exact module or package file owner separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFailure {
    Missing {
        index: usize,
        line: usize,
    },
    Member {
        index: usize,
        line: usize,
    },
    Dependency {
        index: usize,
        package: bool,
        missing: Option<usize>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub cause: WorkerError,
    pub import: Option<ImportFailure>,
}

impl From<WorkerError> for Failure {
    fn from(cause: WorkerError) -> Self {
        Self {
            cause,
            import: None,
        }
    }
}

impl Failure {
    pub(super) fn from_report(
        cause: WorkerError,
        code: Option<i32>,
        bytes: &[u8],
        names: usize,
        library: bool,
    ) -> Self {
        // A signal, failed launch, timeout, cancellation, or output limit
        // must not be mistaken for an uncaught Python exception.
        let import = if cause == WorkerError::Failed && code == Some(1) {
            decode(bytes, names, library)
        } else {
            None
        };
        Self { cause, import }
    }
}

fn decode(bytes: &[u8], names: usize, library: bool) -> Option<ImportFailure> {
    let [b'I', b'M', b'P', b'1', kind, hi, lo, a, b, c, d] = *bytes else {
        return None;
    };
    let index = u16::from_be_bytes([hi, lo]) as usize;
    if index >= names {
        return None;
    }
    let detail = u32::from_be_bytes([a, b, c, d]) as usize;
    match kind {
        1 | 2 if (1..=crate::python_worker::MAX_SCRIPT_BYTES).contains(&detail) => {
            Some(if kind == 1 {
                ImportFailure::Missing {
                    index,
                    line: detail,
                }
            } else {
                ImportFailure::Member {
                    index,
                    line: detail,
                }
            })
        }
        3 | 4 if library && detail <= names => Some(ImportFailure::Dependency {
            index,
            package: kind == 4,
            missing: detail.checked_sub(1),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests;

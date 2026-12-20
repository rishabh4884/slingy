//! A passive review names the properties to measure. Subject strings, limits
//! and expected values stay with the local comparison and out of reports.
use super::graph::Documents;
use crate::definition::{Assertions, Expectation, compare_decimal, milliseconds};
use serde::Serialize;
use std::fmt;
use std::time::Duration;

/// An adapter's observation of a single subject. No project output is
/// interpreted as a measurement by the planner.
#[derive(Clone, Copy)]
pub enum Measurement<'a> {
    Video {
        codec: &'a str,
        width: u64,
        height: u64,
        duration: Duration,
    },
    Http {
        status: u16,
        response: Duration,
    },
    Metric(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    Matched,
    Mismatch(Vec<&'static str>),
    Missing,
    Duplicate,
    DifferentSubject,
    DifferentKind,
    InvalidMeasurement,
    TimedOut,
}

#[derive(Serialize)]
pub struct Verification {
    check: String,
    kind: &'static str,
    assertions: Vec<&'static str>,
    timeout_ms: u64,
    status: &'static str,
    #[serde(skip)]
    timeout_label: String,
    #[serde(skip)]
    expected: Expectation,
}

impl fmt::Debug for Verification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Verification")
            .field("check", &self.check)
            .field("kind", &self.kind)
            .field("assertions", &self.assertions)
            .field("timeout_ms", &self.timeout_ms)
            .finish_non_exhaustive()
    }
}

impl Verification {
    pub fn check(&self) -> &str {
        &self.check
    }

    pub fn kind(&self) -> &'static str {
        self.kind
    }

    pub fn assertions(&self) -> &[&'static str] {
        &self.assertions
    }

    pub fn timeout_label(&self) -> &str {
        &self.timeout_label
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    /// Compare a trusted adapter's measurements against this one declaration.
    /// The caller must bind the adapter, actual subject, input revision and
    /// fresh output to the same run, and enforce the deadline independently.
    /// A match alone never verifies a task or changes this passive plan.
    pub fn compare(
        &self,
        subject: &str,
        elapsed: Duration,
        measurements: &[Measurement<'_>],
    ) -> CheckOutcome {
        use CheckOutcome::*;
        if elapsed > self.timeout() {
            return TimedOut;
        }
        if self.expected.subject != subject {
            return DifferentSubject;
        }
        let observed = match measurements {
            [] => return Missing,
            [only] => *only,
            _ => return Duplicate,
        };
        let mut failed = Vec::new();
        match (&self.expected.assertions, observed) {
            (
                Assertions::Video {
                    codec,
                    resolution,
                    duration,
                },
                Measurement::Video {
                    codec: actual,
                    width,
                    height,
                    duration: length,
                },
            ) => {
                if actual.trim().is_empty() || width == 0 || height == 0 || length.is_zero() {
                    return InvalidMeasurement;
                }
                if codec.as_deref().is_some_and(|name| name != actual) {
                    failed.push("codec");
                }
                if resolution.is_some_and(|size| size != (width, height)) {
                    failed.push("resolution");
                }
                if let Some((expected, margin)) = *duration
                    && length.abs_diff(Duration::from_millis(expected))
                        > Duration::from_millis(margin)
                {
                    failed.push("duration");
                }
            }
            (
                Assertions::Http {
                    status,
                    response_ms,
                },
                Measurement::Http {
                    status: actual,
                    response,
                },
            ) => {
                if !(100..=599).contains(&actual) || response > elapsed {
                    return InvalidMeasurement;
                }
                if status.is_some_and(|code| code != actual) {
                    failed.push("status");
                }
                if response_ms.is_some_and(|limit| response > Duration::from_millis(limit)) {
                    failed.push("response");
                }
            }
            (Assertions::Metric { minimum, maximum }, Measurement::Metric(actual)) => {
                for (name, bound, outside) in [
                    ("minimum", minimum, std::cmp::Ordering::Less),
                    ("maximum", maximum, std::cmp::Ordering::Greater),
                ] {
                    if let Some(bound) = bound {
                        match compare_decimal(actual, bound) {
                            None => return InvalidMeasurement,
                            Some(order) if order == outside => failed.push(name),
                            _ => {}
                        }
                    }
                }
            }
            _ => return DifferentKind,
        }
        if failed.is_empty() {
            Matched
        } else {
            Mismatch(failed)
        }
    }
}

pub(super) fn selected(docs: &mut Documents, checks: &[String]) -> Vec<Verification> {
    checks
        .iter()
        .map(|name| {
            let (expected, timeout_label) = docs.take_check(name);
            let mut assertions = Vec::new();
            let mut include = |field, present| {
                if present {
                    assertions.push(field);
                }
            };
            let kind = match &expected.assertions {
                Assertions::Video {
                    codec,
                    resolution,
                    duration,
                } => {
                    include("codec", codec.is_some());
                    include("resolution", resolution.is_some());
                    include("duration", duration.is_some());
                    "video"
                }
                Assertions::Http {
                    status,
                    response_ms,
                } => {
                    include("status", status.is_some());
                    include("response", response_ms.is_some());
                    "http"
                }
                Assertions::Metric { minimum, maximum } => {
                    include("minimum", minimum.is_some());
                    include("maximum", maximum.is_some());
                    "metric"
                }
            };
            Verification {
                check: name.clone(),
                kind,
                assertions,
                timeout_ms: milliseconds(&timeout_label).expect("validated timeout"),
                status: "unverified",
                timeout_label,
                expected,
            }
        })
        .collect()
}

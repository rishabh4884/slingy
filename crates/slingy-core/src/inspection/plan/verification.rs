//! A passive review names the properties to measure. Subject strings, limits
//! and expected values stay with the local comparison and out of reports.
use super::graph::Documents;
use crate::definition::{Assertions, Expectation, compare_decimal, milliseconds};
use serde::Serialize;
use sha2::{Digest, Sha256};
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

impl<'a> Measurement<'a> {
    /// Interpret the entire captured stream as one exact Slingy decimal.
    /// Accept the line ending of a single print, without trimming other
    /// whitespace, accepting a numeric prefix or converting through a float.
    pub fn stdout_number(bytes: &'a [u8]) -> Option<Self> {
        let bytes = bytes
            .strip_suffix(b"\r\n")
            .or_else(|| bytes.strip_suffix(b"\n"))
            .unwrap_or(bytes);
        let number = std::str::from_utf8(bytes).ok()?;
        crate::definition::valid_decimal(number).then_some(Self::Metric(number))
    }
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

// A public vector can be replaced with checks from a different review
// whose names and visible fields match but whose private expectations differ.
#[derive(PartialEq, Eq)]
pub(super) struct Evidence([u8; 32]);

impl fmt::Debug for Evidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Verification evidence [private]")
    }
}

impl Evidence {
    pub(super) fn bind(&self, hash: &mut Sha256) {
        hash.update(self.0);
    }

    pub(super) fn capture(checks: &[Verification]) -> Self {
        fn field(hash: &mut Sha256, value: &str) {
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(value.as_bytes());
        }

        let mut hash = Sha256::new().chain_update(b"slingy-generation-checks-v1");
        for rule in checks {
            field(&mut hash, &rule.check);
            field(&mut hash, rule.kind);
            field(&mut hash, &rule.expected.subject);
            hash.update(rule.timeout_ms.to_le_bytes());
            match &rule.expected.assertions {
                Assertions::Video {
                    codec,
                    resolution,
                    duration,
                } => {
                    hash.update([u8::from(codec.is_some())]);
                    if let Some(codec) = codec {
                        field(&mut hash, codec);
                    }
                    for pair in [resolution, duration] {
                        hash.update([u8::from(pair.is_some())]);
                        if let Some((a, b)) = pair {
                            hash.update(a.to_le_bytes());
                            hash.update(b.to_le_bytes());
                        }
                    }
                }
                Assertions::Http {
                    status,
                    response_ms,
                } => {
                    hash.update([u8::from(status.is_some()), u8::from(response_ms.is_some())]);
                    if let Some(code) = status {
                        hash.update(code.to_le_bytes());
                    }
                    if let Some(limit) = response_ms {
                        hash.update(limit.to_le_bytes());
                    }
                }
                Assertions::Metric { minimum, maximum } => {
                    for bound in [minimum, maximum] {
                        hash.update([u8::from(bound.is_some())]);
                        if let Some(value) = bound {
                            field(&mut hash, value);
                        }
                    }
                }
            }
        }
        Self(hash.finalize().into())
    }
}

impl Verification {
    /// Only these subjects can be measured directly from captured stdout.
    /// Unknown subjects stay private, even when they are also metric checks.
    pub fn stdout_metric(&self) -> Option<&'static str> {
        match (&self.expected.assertions, self.expected.subject.as_str()) {
            (Assertions::Metric { .. }, "stdout.bytes") => Some("stdout.bytes"),
            (Assertions::Metric { .. }, "stdout.lines") => Some("stdout.lines"),
            (Assertions::Metric { .. }, "stdout.number") => Some("stdout.number"),
            _ => None,
        }
    }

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

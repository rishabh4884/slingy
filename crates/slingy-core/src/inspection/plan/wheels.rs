//! Screen the tags on each file in its own lock, release and interpreter.
//! Only a provider can establish actual installability on a selected machine.
use super::{Report, RuntimeCheck};
use crate::artifact::{IntegrityError, Pin};
use crate::inspection::{Declaration, Origin};
use crate::native::wheel::{Language, Libc, Platform, WheelIdentity};
use crate::native::{LockIndex, Release};
use serde::Serialize;
use std::collections::BTreeMap;

// A shared lock can feed many environments. Count each review and each tag
// comparison, including repeated comparisons for a different interpreter.
const MAX_EVIDENCE: usize = 16_384;

#[derive(Debug, Serialize)]
pub struct WheelReview {
    pub packages: String,
    pub runtime: String,
    pub name: String,
    pub version: String,
    pub row: usize,
    pub total: usize,
    pub platform_mismatch: usize,
    pub python_mismatch: usize,
    pub unresolved: usize,
    pub candidates: Vec<Candidate>,
}

#[derive(Debug, Serialize)]
pub struct Candidate {
    /// One-based position in this package's wheels array.
    pub wheel: usize,
    pub bytes: Option<u64>,
    pub sha256: bool,
    #[serde(skip)]
    pub(super) pin: Pin,
    #[serde(skip)]
    pub(super) identity: WheelIdentity,
}

impl Candidate {
    /// Keep the original lock filename evidence with the staged bytes,
    /// independently of the review's editable display fields.
    pub fn identity(&self) -> WheelIdentity {
        self.identity.clone()
    }

    /// Check the original digest's presence and the caller's limit before
    /// allocating private storage. None means the lock omitted the size.
    /// Even a known size still requires checking the actual stream.
    pub fn checked_size(&self, limit: u64) -> Result<Option<u64>, IntegrityError> {
        self.pin.checked(limit).map(|(_, size)| size)
    }

    /// Check the supplied stream against this candidate's original lock entry.
    /// Returns the matching byte count. The reader must delimit one artifact.
    /// Detecting overflow can consume one extra byte beyond the smaller of the
    /// recorded size and the caller's limit. A match leaves origin, safety and
    /// compatibility unverified. The caller still owns all access decisions.
    pub fn check_bytes(
        &self,
        input: impl std::io::Read,
        limit: u64,
    ) -> Result<u64, IntegrityError> {
        self.pin.check(input, limit)
    }

    /// Stream the same bounded chunks to a caller-owned private scratch sink.
    /// Bytes are unverified until the complete input, including EOF, passes.
    /// Use an empty, disposable sink, discard it on any error and check storage
    /// separately before use. This operation never flushes or publishes it.
    pub fn check_into(
        &self,
        input: impl std::io::Read,
        limit: u64,
        scratch: impl std::io::Write,
    ) -> Result<u64, IntegrityError> {
        self.pin.check_into(input, limit, scratch)
    }
}

pub(super) struct Screening {
    pub rows: Vec<WheelReview>,
    pub limited: bool,
}

pub(super) fn review(
    report: &mut Report,
    locks: &BTreeMap<String, Option<LockIndex>>,
    checks: &[RuntimeCheck],
) -> Screening {
    let target = report.declarations.iter().find(|d| d.kind == "target");
    let runtimes: BTreeMap<_, _> = checks.iter().map(|r| (&r.runtime, r)).collect();
    let manifests: BTreeMap<_, _> = report.manifests.iter().map(|m| (&m.path, m)).collect();
    let mut reviews = Vec::new();
    let mut budget = MAX_EVIDENCE;
    for item in &report.declarations {
        if item.kind != "packages" || item.provider.as_deref() != Some("uv") {
            continue;
        }
        let Some(runtime) = item
            .references
            .iter()
            .find(|r| r.relation == "into")
            .and_then(|r| runtimes.get(&r.name))
        else {
            continue;
        };
        let Some(manifest) = item
            .files
            .iter()
            .find(|f| f.role == "from" && f.present)
            .and_then(|f| manifests.get(&f.path))
        else {
            continue;
        };
        let Some(index) = manifest.lock.as_ref().and_then(|p| locks.get(p)?.as_ref()) else {
            continue;
        };
        for release in &manifest.metadata.releases {
            let Some(review) = screen(index, release, &item.name, runtime, target, &mut budget)
            else {
                report.gap(
                    "wheel_limit",
                    Origin::start(&manifest.path),
                    "Wheel review reached its limit. Some releases remain unchecked",
                );
                return Screening {
                    rows: reviews,
                    limited: true,
                };
            };
            reviews.push(review);
        }
    }
    Screening {
        rows: reviews,
        limited: false,
    }
}

fn screen(
    index: &LockIndex,
    release: &Release,
    packages: &str,
    runtime: &RuntimeCheck,
    target: Option<&Declaration>,
    budget: &mut usize,
) -> Option<WheelReview> {
    let files = index.wheels(release.row)?;
    *budget = budget.checked_sub(1 + files.len())?;
    let total = release.artifacts.wheels.files;
    let mut review = WheelReview {
        packages: packages.into(),
        runtime: runtime.runtime.clone(),
        name: release.name.clone(),
        version: release.version.clone(),
        row: release.row,
        total,
        platform_mismatch: 0,
        python_mismatch: 0,
        unresolved: total - files.len(),
        candidates: Vec::new(),
    };
    for file in files {
        let mut platform =
            platform_match(file.tags.platform, target.and_then(|t| t.target.as_deref()));
        if matches!(
            (file.tags.libc, target.and_then(|t| t.abi.as_deref())),
            (Some(Libc::Musl), Some("gnu" | "glibc")) | (Some(Libc::Glibc), Some("musl"))
        ) && platform == Some(true)
        {
            platform = Some(false);
        }
        let python = match file.tags.language {
            Language::Python3 => runtime.overlaps("3"),
            Language::CPython(minor) => runtime.overlaps(&format!("3.{minor}")),
            Language::Stable(minor) => runtime.overlaps(&format!(">=3.{minor},<4")),
            Language::Unknown => None,
        };
        match (platform, python) {
            (Some(false), _) => review.platform_mismatch += 1,
            (_, Some(false)) => review.python_mismatch += 1,
            (Some(true), Some(true)) => review.candidates.push(Candidate {
                wheel: file.position,
                bytes: file.bytes,
                sha256: file.sha256.is_some(),
                identity: file.tags.identity.clone(),
                pin: Pin {
                    bytes: file.bytes,
                    digest: file.sha256,
                },
            }),
            _ => review.unresolved += 1,
        }
    }
    Some(review)
}

fn platform_match(platform: Platform, target: Option<&str>) -> Option<bool> {
    use Platform::*;
    if platform == Any {
        return Some(true);
    }
    if platform == Unknown {
        return None;
    }
    let (os, arch) = target?.split_once('/')?;
    let arm = match arch {
        "aarch64" | "arm64" => true,
        "x86_64" | "amd64" => false,
        _ => return None,
    };
    Some(match os {
        "macos" => platform == MacUniversal2 || platform == if arm { MacArm64 } else { MacX86_64 },
        "linux" => platform == if arm { LinuxArm64 } else { LinuxX86_64 },
        "windows" => platform == if arm { WindowsArm64 } else { WindowsX86_64 },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Platform::*;

    #[test]
    fn recognize_architecture_aliases_and_keep_unknown_targets_open() {
        assert_eq!(platform_match(Any, None), Some(true));
        assert_eq!(
            platform_match(MacUniversal2, Some("macos/arm64")),
            Some(true)
        );
        assert_eq!(
            platform_match(MacUniversal2, Some("macos/amd64")),
            Some(true)
        );
        assert_eq!(
            platform_match(MacUniversal2, Some("linux/x86_64")),
            Some(false)
        );
        assert_eq!(
            platform_match(LinuxArm64, Some("linux/aarch64")),
            Some(true)
        );
        assert_eq!(
            platform_match(WindowsX86_64, Some("windows/amd64")),
            Some(true)
        );
        for target in [None, Some("linux/s390x"), Some("other/arm64")] {
            assert_eq!(platform_match(LinuxArm64, target), None);
        }
        assert_eq!(platform_match(Unknown, Some("linux/arm64")), None);
    }
}

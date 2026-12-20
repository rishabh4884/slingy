//! Follow explicit project and workspace declarations. Never crawl directories
//! or infer that a matching name in a lock proves that a package is installed.
use super::inputs::{Failure, Scope};
use super::{Manifest, Origin, Pass, Report, Source, relative};
use crate::native::{self, LockIndex, MAX_LOCK_BYTES, MAX_MANIFEST_BYTES};
use std::collections::BTreeMap;

const FILES: usize = 256;
const BYTES: usize = 32 * 1024 * 1024;
const EVIDENCE: usize = 32_768;

#[derive(Default)]
struct Job {
    lock: Option<String>,
    // A workspace lock can be relevant to a member without being relevant
    // to the package set selected for the parent manifest, and vice versa.
    lock_selected: bool,
    required: bool,
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn sibling(path: &str, filename: &str) -> String {
    match path.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/{filename}"),
        None => filename.into(),
    }
}

/// The native manager and lock format understood for this manifest.
pub(super) fn native_lock(path: &str) -> Option<(&'static str, &'static str)> {
    match basename(path) {
        "Cargo.toml" => Some(("cargo", "Cargo.lock")),
        "pyproject.toml" => Some(("uv", "uv.lock")),
        _ => None,
    }
}

pub(super) fn discover(
    source: &dyn Source,
    report: &mut Report,
    pass: Pass,
) -> BTreeMap<String, Option<LockIndex>> {
    let mut locks = BTreeMap::new();
    // Parents always precede their members, even when a module also names a
    // nested manifest. One path has one job. Explicit locks win over inherited
    // locks, and only a standalone job infers a sibling lock.
    let mut queue = BTreeMap::<(usize, String), Job>::new();
    let key = |path: String| (path.matches('/').count(), path);
    for item in &report.declarations {
        if item.kind != "packages" {
            continue;
        }
        let Some(file) = item.files.iter().find(|f| f.role == "from" && f.present) else {
            continue;
        };
        let job = queue.entry(key(file.path.clone())).or_default();
        job.required = true;
        // Several selected managers may use the same manifest. Any one
        // matching owner can bring the inferred lock into the task's scope.
        job.lock_selected |= native_lock(&file.path)
            .is_some_and(|(manager, _)| item.provider.as_deref() == Some(manager));
        if let Some(lock) = item.files.iter().find(|f| f.role == "locked by") {
            if job.lock.as_ref().is_some_and(|prior| prior != &lock.path) {
                report.error(
                    "conflicting_locks",
                    Origin::start(&file.path),
                    "This manifest has multiple explicit locks. No single lock can be inferred",
                );
                return locks;
            }
            if pass == Pass::Plan && !lock.present {
                // The planner has recorded a blocker. Preserve lock ownership
                // for this job and its members without retrying the read.
                locks.insert(lock.path.clone(), None);
            }
            job.lock = Some(lock.path.clone());
            job.lock_selected = true;
        }
        if queue.len() > FILES {
            report.error(
                "manifest_limit",
                Origin::start(".slingy"),
                "Too many package declarations to inspect",
            );
            return locks;
        }
    }
    if pass == Pass::Inspect {
        for path in ["pyproject.toml", "Cargo.toml"] {
            queue.entry(key(path.into())).or_default();
        }
    }

    if queue.is_empty() {
        return locks;
    }
    let mut scope = match Scope::new(source, report) {
        Ok(scope) => scope,
        Err(reason) => {
            report.gap("metadata_scope", Origin::start(".slingy"), reason);
            return locks;
        }
    };
    let mut inspected = 0;
    let mut bytes = BYTES;
    let mut evidence = EVIDENCE;
    while let Some(((_, path), job)) = queue.pop_first() {
        let name = basename(&path);
        let Some((_, default_lock)) = native_lock(&path) else {
            report.gap(
                "unknown_manifest",
                Origin::start(&path),
                "Only presence was checked for this manifest format",
            );
            continue;
        };
        let lock = job.lock.unwrap_or_else(|| sibling(&path, default_lock));
        inspected += 1;
        if inspected > FILES || bytes == 0 {
            report.error(
                "manifest_limit",
                Origin::start(&path),
                "Exceeded the project metadata inspection budget",
            );
            break;
        }
        let Some(text) = read(
            &mut scope,
            report,
            &path,
            job.required,
            MAX_MANIFEST_BYTES,
            &mut bytes,
        ) else {
            continue;
        };
        let index = if pass == Pass::Plan && !job.lock_selected {
            None
        } else if basename(&lock) != default_lock {
            report.gap(
                "unknown_lock",
                Origin::start(&lock),
                "Only presence was checked for this lock format",
            );
            None
        } else {
            locks
                .entry(lock.clone())
                .or_insert_with(|| {
                    let data = read(&mut scope, report, &lock, false, MAX_LOCK_BYTES, &mut bytes)?;
                    native::parse_lock(name, &data)
                        .map_err(|err| {
                            report.error(
                                "lock_syntax",
                                Origin {
                                    file: lock.clone(),
                                    line: err.line,
                                    column: err.column,
                                },
                                err.message,
                            );
                        })
                        .ok()
                })
                .as_ref()
        };
        let metadata = match native::inspect_with_lock(name, &text, index) {
            Ok(metadata) => metadata,
            Err(reason) => {
                report.error(
                    "manifest_syntax",
                    Origin {
                        file: path.clone(),
                        line: reason.line,
                        column: reason.column,
                    },
                    reason.message,
                );
                continue;
            }
        };
        let count = metadata
            .dependencies
            .iter()
            .map(|d| 1 + d.locked.len())
            .sum::<usize>()
            + metadata.members.len()
            + metadata.releases.len()
            + metadata.lock_links.len()
            + metadata.lock_sources.len();
        if count > evidence {
            report.error(
                "evidence_limit",
                Origin::start(&path),
                "Too many dependency and lock records",
            );
            break;
        }
        evidence -= count;
        for member in &metadata.members {
            let child = sibling(&path, &format!("{member}/{name}"));
            if pass == Pass::Plan {
                // Share the lock with selected members without admitting
                // unrelated manifests into this task's read scope.
                if let Some(job) = queue.get_mut(&key(child)) {
                    job.lock.get_or_insert_with(|| lock.clone());
                }
            } else if !relative(&child) {
                report.error(
                    "member_path",
                    Origin::start(&path),
                    "Invalid workspace member path",
                );
            } else if queue.len() >= FILES {
                report.error(
                    "member_limit",
                    Origin::start(&path),
                    "Too many workspace members to inspect",
                );
                break;
            } else {
                let job = queue.entry(key(child)).or_default();
                job.required = true;
                job.lock.get_or_insert_with(|| lock.clone());
            }
        }
        report.manifests.push(Manifest {
            path,
            lock: index.map(|_| lock),
            metadata,
        });
    }
    locks
}

fn read(
    scope: &mut Scope<'_>,
    report: &mut Report,
    path: &str,
    required: bool,
    limit: usize,
    remaining: &mut usize,
) -> Option<String> {
    match scope.read(path, limit, remaining) {
        Ok(Some(text)) => Some(text),
        Ok(None) => {
            if required {
                report.error(
                    "missing_manifest",
                    Origin::start(path),
                    "The declared manifest is missing",
                );
            }
            None
        }
        Err(Failure::Input) => {
            report.gap(
                "metadata_input",
                Origin::start(path),
                Failure::Input.message(),
            );
            None
        }
        Err(Failure::Read(reason)) => {
            report.error("metadata_read", Origin::start(path), reason);
            None
        }
    }
}

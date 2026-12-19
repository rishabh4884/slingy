//! Static import evidence from a bounded set of project entry points. Neither
//! Python nor a package manager participates in discovery.
mod files;
mod syntax;

use super::graph::{PythonEntry, PythonTask};
use super::{Origin, Report, Source};
use files::Files;
use serde::Serialize;
use std::collections::BTreeMap;
pub use syntax::Import;

pub(super) const MAX_ENTRIES: usize = 256;
const MAX_IMPORTS: usize = 4096;

#[derive(Debug, Serialize)]
pub struct PythonFile {
    pub path: String,
    pub manifest: Option<String>,
    pub tasks: Vec<String>,
    pub imports: Vec<Import>,
}

struct Entry {
    origin: Origin,
    task: Option<String>,
    manifest: Option<String>,
    candidates: Vec<String>,
    optional: bool,
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(base, _)| base)
}

fn join(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_owned()
    } else {
        format!("{base}/{name}")
    }
}

fn module_paths(manifest: Option<&str>, module: &str, executable: bool) -> Vec<String> {
    let base = manifest.map_or("", directory);
    let mut roots = vec![base.to_owned(), join(base, "src")];
    if executable && !base.is_empty() {
        roots.push(String::new());
    }
    let stem = module.replace('.', "/");
    let file = if executable { "__main__" } else { "__init__" };
    roots
        .into_iter()
        .flat_map(|root| {
            [
                join(&root, &format!("{stem}.py")),
                join(&root, &format!("{stem}/{file}.py")),
            ]
        })
        .collect()
}

fn entries(report: &Report, tasks: Vec<PythonTask>) -> Vec<Entry> {
    let mut entries: Vec<_> = tasks
        .into_iter()
        .take(MAX_ENTRIES + 1)
        .map(|task| {
            let candidates = match task.entry {
                PythonEntry::Module(module) => {
                    module_paths(task.manifest.as_deref(), &module, true)
                }
                PythonEntry::Script(path) => vec![path],
                PythonEntry::Opaque => vec![],
            };
            Entry {
                origin: task.origin,
                task: Some(task.task),
                manifest: task.manifest,
                candidates,
                optional: false,
            }
        })
        .collect();
    for manifest in &report.manifests {
        for module in &manifest.metadata.python_modules {
            if entries.len() > MAX_ENTRIES {
                return entries;
            }
            entries.push(Entry {
                origin: Origin::start(&manifest.path),
                task: None,
                manifest: Some(manifest.path.clone()),
                candidates: module_paths(Some(&manifest.path), module, false),
                optional: false,
            });
        }
    }
    // A small script often predates both a package declaration and Slingy.
    // Never enumerate files looking for a plausible application.
    if entries.is_empty() && report.definitions.is_empty() {
        let root = report.manifests.iter().find(|m| m.path == "pyproject.toml");
        if root.is_some() || report.manifests.is_empty() {
            entries.push(Entry {
                origin: Origin::start("main.py"),
                task: None,
                manifest: root.map(|m| m.path.clone()),
                candidates: vec!["main.py".into()],
                optional: true,
            });
        }
    }
    entries
}

impl Entry {
    fn resolve(&self, files: &mut Files<'_>) -> Result<Option<String>, String> {
        if self.candidates.is_empty() {
            return Err(
                "Cannot identify a literal Python script or -m module for this task".into(),
            );
        }
        let mut found = None;
        for candidate in &self.candidates {
            if files.present(candidate)? && found.replace(candidate.clone()).is_some() {
                return Err("Several local files could provide this Python entry point".into());
            }
        }
        if found.is_none() && !self.optional {
            return Err("No local source found for this Python entry point".into());
        }
        Ok(found)
    }
}

pub(super) fn discover(source: &dyn Source, report: &mut Report, tasks: Vec<PythonTask>) {
    let roots = entries(report, tasks);
    if roots.is_empty() {
        return;
    }
    if roots.len() > MAX_ENTRIES {
        report.gap(
            "python_limit",
            Origin::start("."),
            "Only the first 256 Python entry points were inspected",
        );
    }
    let mut files = match Files::new(source, report) {
        Ok(files) => files,
        Err(reason) => {
            report.gap("python_scope", Origin::start(".slingy"), reason);
            return;
        }
    };
    // A module can serve multiple tasks. Keep distinct package contexts apart.
    let mut jobs = BTreeMap::<_, Vec<String>>::new();
    for entry in roots.into_iter().take(MAX_ENTRIES) {
        match entry.resolve(&mut files) {
            Ok(Some(path)) => {
                let tasks = jobs.entry((path, entry.manifest)).or_default();
                tasks.extend(entry.task);
            }
            Ok(None) => {}
            Err(reason) => report.gap("python_entry", entry.origin, reason),
        }
    }
    let mut remaining = MAX_IMPORTS;
    for ((path, manifest), tasks) in jobs {
        let text = match files.read(&path) {
            Ok(text) => text,
            Err(reason) => {
                report.gap("python_read", Origin::start(&path), reason);
                continue;
            }
        };
        let imports = match syntax::parse(&text, remaining) {
            Ok(imports) => imports,
            Err(reason) => {
                report.gap("python_parse", Origin::start(&path), reason);
                continue;
            }
        };
        remaining -= imports.len();
        for item in imports.iter().filter(|i| i.module.is_none()) {
            report.gap(
                "dynamic_import",
                Origin {
                    file: path.clone(),
                    line: item.line,
                    column: item.column,
                },
                "Dynamic Python import. The loaded module is unknown",
            );
        }
        report.python.push(PythonFile {
            path,
            manifest,
            tasks,
            imports,
        });
    }
}

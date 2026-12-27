//! Load only explicitly included modules. Resolve names after composition so
//! forward references and diamond imports have the same semantics as a single file.
use super::{
    Declaration, Entry, FileRequirement, Origin, Pass, Reference, Report, Source, relative,
};
use crate::definition::{self, Item, Located};
use crate::native::python_module;
use std::collections::{BTreeMap, BTreeSet};

pub mod definitions;

const ROOT: &str = ".slingy";
const TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_FILES: usize = 256;
const MAX_DEPTH: usize = 16;
const MAX_ITEMS: usize = 100_000;
const MAX_REFERENCES: usize = 100_000;

pub(super) struct PythonTask {
    pub(super) task: String,
    pub(super) origin: Origin,
    pub(super) manifest: Option<String>,
    pub(super) uses_uv: bool,
    pub(super) entry: PythonEntry,
}

pub(super) enum PythonEntry {
    Module(String),
    Script(String),
    Opaque,
}

impl PythonEntry {
    // Match only literal Python invocations. In particular, never scan later
    // arguments looking for a filename after -c, an unknown flag or a wrapper.
    fn candidate(first: &str, second: Option<&str>) -> Option<Self> {
        if first == "-m" {
            return second
                .filter(|s| python_module(s))
                .map(|s| Self::Module(s.into()));
        }
        let path = first.strip_prefix("./").unwrap_or(first);
        let stem = path.strip_suffix(".py")?;
        if !relative(path)
            || stem.split('/').count() > 32
            || !stem.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('-')
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
        {
            return None;
        }
        Some(Self::Script(path.into()))
    }
}

#[derive(Default)]
pub(super) struct Documents {
    sources: Option<definitions::Sources>,
    visiting: Vec<String>,
    seen: BTreeSet<String>,
    identities: BTreeMap<(u64, u64), String>,
    declarations: BTreeMap<String, (String, Item)>,
    entries: BTreeMap<String, PythonEntry>,
    extra_args: BTreeSet<String>,
    settings: BTreeMap<String, BTreeSet<String>>,
    expectations: BTreeMap<String, definition::Expectation>,
    bytes: usize,
    items: usize,
    references: usize,
}

pub(super) fn analyze(source: &dyn Source, report: &mut Report, pass: Pass) -> Documents {
    let mut docs = Documents::default();
    docs.load(
        source,
        report,
        ROOT,
        Origin::start(ROOT),
        pass != Pass::Inspect,
    );
    docs.resolve((pass != Pass::Plan).then_some(source), report);
    docs
}

impl Documents {
    // Never project free-form tool sources into a plan. Even a short name
    // can carry a private binding or part of a repository location.
    pub(super) fn tool_source(&self, id: &str) -> &'static str {
        match self.declarations[id].1.fields["from"][0].value.as_str() {
            "catalog" => "catalog",
            "system" => "system",
            "uv-tool" => "uv-tool",
            _ => "withheld",
        }
    }

    // The display labels of two distinct managers may both be withheld.
    pub(super) fn same_manager(&self, first: &str, second: &str) -> bool {
        self.declarations[first].1.fields["using"][0].value
            == self.declarations[second].1.fields["using"][0].value
    }

    fn parse(
        &mut self,
        text: &str,
        module: bool,
        index: Option<&mut definition::SourceIndex>,
    ) -> Result<definition::Document, definition::ParseError> {
        definition::parse_indexed(
            text,
            module,
            |name, hint| match hint {
                definition::Hint::Run(first, second) => {
                    if let Some(entry) = PythonEntry::candidate(first, second) {
                        if second.is_some() {
                            self.extra_args.insert(name.into());
                        }
                        self.entries.insert(name.into(), entry);
                    }
                }
                definition::Hint::Settings(keys) => {
                    self.settings.insert(name.into(), keys);
                }
                definition::Hint::Check(expected) => {
                    self.expectations.insert(name.into(), expected);
                }
            },
            index,
        )
    }

    // Discovery can still follow a script with arguments. A runner which
    // cannot forward every argument must decline the whole invocation.
    pub(super) fn script_only(&self, task: &str) -> Option<&str> {
        match self.entries.get(task)? {
            PythonEntry::Script(path) if !self.extra_args.contains(task) => Some(path),
            _ => None,
        }
    }

    // Only move private criteria into the plan after validating the whole
    // graph and selecting the checks for this task and input.
    pub(super) fn take_check(&mut self, name: &str) -> (definition::Expectation, String) {
        let expected = self.expectations.remove(name).expect("validated check");
        let timeout = &self.declarations[name].1.fields["timeout"][0];
        (expected, timeout.value.clone())
    }

    /// Names stay private to the planning pass. Only the declaration IDs of
    /// conflicting owners may be retained in a report.
    pub(super) fn launch_names(&self, id: &str) -> impl Iterator<Item = &str> {
        let item = &self.declarations[id].1;
        let field = match item.kind.as_str() {
            "tool" => item.fields.get("using"),
            "input" | "secret" => item.fields.get("expose as"),
            _ => None,
        };
        field
            .into_iter()
            .flatten()
            .map(|value| value.value.as_str())
            .chain(
                self.settings
                    .get(id)
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            )
    }

    pub(super) fn python_tasks(mut self, selected: Option<&str>) -> Vec<PythonTask> {
        let mut tasks = Vec::new();
        for (path, task) in self.declarations.values().filter(|(_, item)| {
            item.kind == "task" && selected.is_none_or(|id| item.name.value == id)
        }) {
            let executable = &task.fields["run"][0].value;
            let runtime = &self.declarations[executable].1;
            if runtime.kind != "runtime"
                || !matches!(
                    runtime.fields["using"][0].value.as_str(),
                    "python" | "cpython"
                )
            {
                continue;
            }

            // Only associate a package set that this task uses in the same
            // runtime. Multiple sets can point at a single shared manifest.
            let mut manifests =
                task.fields
                    .get("using")
                    .into_iter()
                    .flatten()
                    .filter_map(|reference| {
                        let item = &self.declarations[&reference.value].1;
                        if item.kind != "packages" || &item.fields["into"][0].value != executable {
                            return None;
                        }
                        let path = &item.fields["from"][0].value;
                        let uv = item.fields["using"][0].value == "uv";
                        (path.rsplit('/').next() == Some("pyproject.toml")).then_some((path, uv))
                    });
            let context = manifests.next().and_then(|(first, mut uv)| {
                for (path, manager_is_uv) in manifests {
                    if first != path {
                        return None;
                    }
                    uv |= manager_is_uv;
                }
                Some((first.clone(), uv))
            });
            tasks.push(PythonTask {
                task: task.name.value.clone(),
                origin: Origin::at(path, &task.fields["run"][0]),
                uses_uv: context.as_ref().is_some_and(|(_, uv)| *uv),
                manifest: context.map(|(path, _)| path),
                entry: self
                    .entries
                    .remove(&task.name.value)
                    .unwrap_or(PythonEntry::Opaque),
            });
            // Keep one extra entry so discovery can report the limit.
            if tasks.len() > super::python::MAX_ENTRIES {
                break;
            }
        }
        tasks
    }

    fn load(
        &mut self,
        source: &dyn Source,
        report: &mut Report,
        path: &str,
        at: Origin,
        required: bool,
    ) {
        if !relative(path) || !path.ends_with(".slingy") {
            report.error(
                "include_path",
                at,
                "Expected a project-relative .slingy file",
            );
            return;
        }
        if self.visiting.iter().any(|p| p == path) {
            let chain = self.visiting.join(" -> ");
            report.error(
                "include_cycle",
                at,
                format!("Include cycle through {chain} -> {path}"),
            );
            return;
        }
        if self.visiting.len() > MAX_DEPTH
            || self.seen.len() >= MAX_FILES && !self.seen.contains(path)
        {
            report.error(
                "include_limit",
                at,
                "Exceeded 16 include levels or 256 definition files",
            );
            return;
        }
        if !self.seen.insert(path.into()) {
            return;
        }
        let identity = match source.identity(path) {
            Ok(Some(id)) => id,
            Ok(None) => {
                if required {
                    report.error("missing_definition", at, format!("Cannot find {path}"));
                }
                return;
            }
            Err(reason) => {
                report.error(
                    "definition_access",
                    at,
                    format!("Cannot inspect {path}. {reason}"),
                );
                return;
            }
        };
        if let Some(first) = self.identities.insert(identity, path.to_string()) {
            report.error(
                "include_alias",
                at,
                format!("{path} and {first} refer to the same file"),
            );
            return;
        }
        let text = match source.read(path, TOTAL_BYTES - self.bytes) {
            Ok(Some(text)) if source.identity(path) == Ok(Some(identity)) => text,
            Ok(_) => {
                report.error(
                    "definition_changed",
                    at,
                    format!("{path} changed during inspection"),
                );
                return;
            }
            Err(reason) => {
                report.error(
                    "definition_read",
                    at,
                    format!("Cannot read {path}. {reason}"),
                );
                return;
            }
        };
        self.bytes += text.len();
        report.definitions.push(path.into());
        let mut index = self
            .sources
            .as_ref()
            .map(|_| definition::SourceIndex::default());
        let document = match self.parse(&text, path != ROOT, index.as_mut()) {
            Ok(doc) => doc,
            Err(e) => {
                let loc = Origin {
                    file: path.into(),
                    line: e.line,
                    column: e.column,
                };
                report.error("definition_syntax", loc, e.message);
                return;
            }
        };
        if let (Some(sources), Some(index)) = (&mut self.sources, index) {
            sources.insert(path.to_owned(), (text, index));
        } else {
            drop(text);
        }
        if let Some(project) = document.project {
            report.project = Some(label(&project));
        }
        self.items += document.items.len();
        self.references += document.includes.len()
            + document
                .items
                .iter()
                .flat_map(|item| {
                    item.fields
                        .iter()
                        .filter(|(k, _)| target_types(&item.kind, k).is_some())
                })
                .map(|(_, v)| v.len())
                .sum::<usize>();
        if self.items > MAX_ITEMS || self.references > MAX_REFERENCES {
            report.error(
                "graph_limit",
                at,
                "Too many project declarations or references",
            );
            return;
        }
        for item in document.items {
            if let Some((file, prior)) = self.declarations.get(&item.name.value) {
                report.error(
                    "duplicate_name",
                    Origin::at(path, &item.name),
                    format!(
                        "@{} was already declared at {file}:{}:{}",
                        item.name.value, prior.name.line, prior.name.column
                    ),
                );
                continue;
            }
            self.declarations
                .insert(item.name.value.clone(), (path.into(), item));
        }
        self.visiting.push(path.into());
        for include in document.includes {
            self.load(
                source,
                report,
                &include.value,
                Origin::at(path, &include),
                true,
            );
        }
        self.visiting.pop();
    }

    fn resolve(&self, source: Option<&dyn Source>, report: &mut Report) {
        // Build the reverse edges once, so even a project with many checks on
        // the same task never rescans its inputs for every check.
        let mut consumers = BTreeMap::<&str, BTreeSet<&str>>::new();
        let mut cases = BTreeSet::new();
        for (_, task) in self
            .declarations
            .values()
            .filter(|(_, item)| item.kind == "task")
        {
            for (relation, values) in &task.fields {
                for value in values {
                    consumers
                        .entry(&value.value)
                        .or_default()
                        .insert(&task.name.value);
                    if relation == "reading" {
                        cases.insert((&task.name.value, &value.value));
                    }
                }
            }
        }

        for (path, item) in self.declarations.values() {
            let field = |name: &str| item.fields.get(name).and_then(|v| v.first());
            let mut references = vec![];
            for (key, values) in &item.fields {
                let Some(expected) = target_types(&item.kind, key) else {
                    continue;
                };
                let mut seen = BTreeSet::new();
                for value in values {
                    if !seen.insert(&value.value) {
                        report.error(
                            "duplicate_reference",
                            Origin::at(path, value),
                            format!("Repeated @{} in '{key}'", value.value),
                        );
                        continue;
                    }
                    self.resolve_ref(report, path, key, value, expected);
                    references.push(Reference {
                        relation: key.clone(),
                        name: value.value.clone(),
                        line: value.line,
                        column: value.column,
                    });
                }
            }
            if let Some(task) = field("for")
                && let Some((_, target)) = self.declarations.get(&task.value)
                && target.kind == "task"
            {
                if let Some(input) = field("with") {
                    if self
                        .declarations
                        .get(&input.value)
                        .is_some_and(|(_, i)| i.kind == "input")
                        && !cases.contains(&(&task.value, &input.value))
                    {
                        report.error(
                            "invalid_case",
                            Origin::at(path, input),
                            format!("Task @{} does not read @{}", task.value, input.value),
                        );
                    }
                } else if target
                    .fields
                    .get("reading")
                    .is_some_and(|inputs| inputs.len() > 1)
                {
                    report.error(
                        "missing_case",
                        Origin::at(path, task),
                        format!("Use 'with' to select one input for @{}", task.value),
                    );
                }
            }

            let referenced_by_tasks: Vec<_> = consumers
                .remove(item.name.value.as_str())
                .into_iter()
                .flatten()
                .map(String::from)
                .collect();
            let mut files = vec![];
            if matches!(item.kind.as_str(), "packages" | "input") {
                for role in ["from", "locked by"] {
                    if let Some(loc) = field(role)
                        && let Some(file) =
                            check_file(source, report, path, loc, role, item, &referenced_by_tasks)
                    {
                        files.push(file);
                    }
                }
            }
            if let Some(status) = field("status") {
                report.gap(
                    "recording_outdated",
                    Origin::at(path, status),
                    format!(
                        "Environment recording is {}. Recheck affected selections",
                        status.value
                    ),
                );
            }
            let literal = |key: &str| {
                field(key)
                    .filter(|_| target_types(&item.kind, key).is_none())
                    .map(|v| label(&v.value))
            };
            report.declarations.push(Declaration {
                kind: item.kind.clone(),
                name: item.name.value.clone(),
                origin: Origin::at(path, &item.name),
                provider: literal("using"),
                version: literal("version"),
                capability: literal("requires"),
                references,
                referenced_by_tasks,
                files,
                private: item.fields.contains_key("from private"),
                target: literal("os")
                    .zip(literal("arch"))
                    .map(|(os, arch)| format!("{os}/{arch}")),
                abi: literal("abi"),
                storage: literal("storage"),
                timeout: literal("timeout"),
                check: literal("expect"),
            });
        }
    }

    fn resolve_ref(
        &self,
        report: &mut Report,
        path: &str,
        key: &str,
        value: &Located,
        expected: &[&str],
    ) {
        let at = Origin::at(path, value);
        match self.declarations.get(&value.value) {
            None => report.error(
                "unknown_reference",
                at,
                format!(
                    "Unknown @{} in '{key}'. Declare it or include its module",
                    value.value
                ),
            ),
            Some((file, item)) if !expected.contains(&item.kind.as_str()) => {
                report.error(
                    "reference_type",
                    at,
                    format!(
                        "'{key}' expects {}. @{} is a {} at {file}:{}:{}",
                        expected.join(" or "),
                        value.value,
                        item.kind,
                        item.name.line,
                        item.name.column
                    ),
                );
            }
            _ => {}
        }
    }
}

fn target_types(kind: &str, field: &str) -> Option<&'static [&'static str]> {
    Some(match (kind, field) {
        ("task", "using") => &["packages", "runtime", "tool"],
        ("task", "run") => &["runtime", "tool"],
        ("task", "reading") | ("check", "with") => &["input"],
        ("task", "requires" | "prefers") => &["hardware"],
        ("task", "connecting") => &["service"],
        ("task", "requesting") => &["secret"],
        ("task", "configured by") => &["settings"],
        ("packages", "into") | ("tool", "runtime") => &["runtime"],
        ("check", "for") => &["task"],
        ("recording", "outdated") => &[
            "runtime", "packages", "tool", "input", "hardware", "task", "service", "secret",
            "settings", "check", "target",
        ],
        _ => return None,
    })
}

fn check_file(
    source: Option<&dyn Source>,
    report: &mut Report,
    path: &str,
    loc: &Located,
    role: &'static str,
    item: &Item,
    tasks: &[String],
) -> Option<FileRequirement> {
    let file = &loc.value;
    let origin = Origin::at(path, loc);
    if !relative(file) {
        report.error(
            "file_path",
            origin,
            "Expected a project-relative path. Use a private binding for external data",
        );
        return None;
    }
    let Some(source) = source else {
        return Some(FileRequirement {
            role,
            path: file.to_owned(),
            present: false,
        });
    };
    let present = match source.probe(file) {
        Ok(Some(Entry::File)) => true,
        Ok(Some(Entry::Directory)) if item.kind == "input" => true,
        Ok(Some(Entry::Directory)) => {
            report.error(
                "file_type",
                origin,
                format!("{file} must be a regular file"),
            );
            false
        }
        Ok(None) => {
            let mut msg = format!("@{} references missing {file}", item.name.value);
            if let Some((first, rest)) = tasks.split_first() {
                msg.push_str(&format!(". Referenced by task @{first}"));
                if !rest.is_empty() {
                    msg.push_str(&format!(" and {} more", rest.len()));
                }
            }
            if item.kind == "input" {
                report.gap("missing_input", origin, msg);
            } else {
                report.error("missing_file", origin, msg);
            }
            false
        }
        Err(err) => {
            report.error(
                "file_access",
                origin,
                format!("Cannot inspect {file}. {err}"),
            );
            false
        }
    };
    Some(FileRequirement {
        role,
        path: file.to_owned(),
        present,
    })
}

fn label(value: &str) -> String {
    if value.len() > 160 || value.chars().any(|ch| {
        ch.is_control()
            || matches!(ch,'@'|'/'|'\\'|':'|'?'|'#'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    }) {
        return "[withheld]".into();
    }
    value.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_only_direct_python_runs_and_unambiguous_package_sets() {
        let mut docs = Documents::default();
        let module = docs
            .parse(
                r#"module 1
            task command { run @py "-c" "private.py" }
            task many { using @one, @two run @py "tools/build-all.py" }
            task single { using @one, @other run @py "-m" "app.server" "private" }
            task wrapped { run @wrapper "private.py" }
            runtime py { using "cpython" version "3" }
            runtime aux { using "python" version "3" }
            tool wrapper { using "python" from "tools" version "3" runtime @py }
            packages one { using "uv" into @py from "a/pyproject.toml" }
            packages two { using "uv" into @py from "b/pyproject.toml" }
            packages other { using "uv" into @aux from "b/pyproject.toml" }"#,
                true,
                None,
            )
            .unwrap();
        let redacted = format!("{module:?}");
        for arg in ["private", "build-all.py", "app.server"] {
            assert!(!redacted.contains(arg));
        }
        for item in module.items {
            docs.declarations
                .insert(item.name.value.clone(), ("part.slingy".into(), item));
        }
        let tasks = docs.python_tasks(None);
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0].task, "command");
        assert!(matches!(tasks[0].entry, PythonEntry::Opaque));
        assert!(matches!(&tasks[1].entry, PythonEntry::Script(s) if s == "tools/build-all.py"));
        assert!(tasks[1].manifest.is_none());
        assert!(matches!(&tasks[2].entry, PythonEntry::Module(s) if s == "app.server"));
        assert_eq!(tasks[2].manifest.as_deref(), Some("a/pyproject.toml"));
        assert_eq!(tasks[2].origin.file, "part.slingy");
        assert_eq!(tasks[2].origin.line, 4);
    }

    #[test]
    fn never_uses_hidden_paths_expansions_or_unrecognised_flags_as_entries() {
        for arg in [
            "",
            "-c",
            "-I",
            "--run.py",
            "../x.py",
            "a/../x.py",
            "/a.py",
            ".env.py",
            "a/.git/x.py",
            "$HOME/a.py",
            "a//b.py",
            "x.py?key",
            "a\\b.py",
            ".py",
        ] {
            assert!(PythonEntry::candidate(arg, Some("other.py")).is_none());
        }
        for arg in [None, Some(""), Some(".local"), Some("../x"), Some("a/b")] {
            assert!(PythonEntry::candidate("-m", arg).is_none());
        }
        assert!(
            matches!(PythonEntry::candidate("./job.py", None), Some(PythonEntry::Script(s)) if s == "job.py")
        );
    }
}

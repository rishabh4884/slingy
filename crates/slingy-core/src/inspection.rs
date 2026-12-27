//! Passive inspection of a caller-selected project. No host discovery, execution,
//! persistent state, or transport belongs in this layer.
pub mod adoption;
pub mod doctor;
mod graph;
pub use graph::definitions;
mod inputs;
mod manifests;
mod observations;
pub mod plan;
mod python;
mod runtime;
pub use runtime::{Comparison, Constraint, RuntimeCheck};

pub use python::{
    Import, PackageDeclaration, PackageEvidence, PackageMatch, PythonFile, ToolCall, ToolLink,
};

use crate::definition::Located;
use crate::native::Native;
use serde::Serialize;

/// The reader must confine every path to its selected directory. Its errors are
/// shown to the user and must contain neither file contents nor private paths.
pub trait Source {
    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String>;
    fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String>;
    fn probe(&self, path: &str) -> Result<Option<Entry>, String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Entry {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Inspect,
    Validate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    Inspect,
    Validate,
    Plan,
}

#[derive(Default, Debug, Serialize)]
pub struct Report {
    pub project: Option<String>,
    pub definitions: Vec<String>,
    pub declarations: Vec<Declaration>,
    pub manifests: Vec<Manifest>,
    pub python: Vec<PythonFile>,
    pub python_versions: std::collections::BTreeMap<String, String>,
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostics_omitted: usize,
    pub git_marker: Option<Entry>,
    invalid: bool,
}

#[derive(Debug, Serialize)]
pub struct Manifest {
    pub path: String,
    pub lock: Option<String>,
    pub metadata: Native,
}

/// A redacted projection of an item. In particular, omit command arguments,
/// endpoint values, settings, credentials and private binding identifiers.
#[derive(Debug, Serialize)]
pub struct Declaration {
    pub kind: String,
    pub name: String,
    pub origin: Origin,
    pub provider: Option<String>,
    pub version: Option<String>,
    pub capability: Option<String>,
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    pub check: Option<String>,
    pub references: Vec<Reference>,
    /// Direct consumers only. A task may have other input choices.
    pub referenced_by_tasks: Vec<String>,
    pub files: Vec<FileRequirement>,
    pub private: bool,
}

#[derive(Debug, Serialize)]
pub struct FileRequirement {
    pub role: &'static str,
    pub path: String,
    pub present: bool,
}

#[derive(Debug, Serialize)]
pub struct Reference {
    pub relation: String,
    pub name: String,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Serialize)]
pub struct Origin {
    pub file: String,
    pub line: usize,
    pub column: usize,
}

impl Origin {
    fn at(path: &str, loc: &Located) -> Self {
        Self {
            file: path.into(),
            line: loc.line,
            column: loc.column,
        }
    }

    fn start(path: &str) -> Self {
        Self {
            file: path.into(),
            line: 1,
            column: 1,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: &'static str,
    pub origin: Origin,
    pub message: String,
}

impl Report {
    pub fn is_valid(&self) -> bool {
        !self.invalid
    }

    fn error(&mut self, code: &'static str, at: Origin, message: impl Into<String>) {
        self.invalid = true;
        self.diagnostic("error", code, at, message);
    }

    fn gap(&mut self, code: &'static str, at: Origin, message: impl Into<String>) {
        self.diagnostic("gap", code, at, message);
    }

    fn diagnostic(
        &mut self,
        severity: &'static str,
        code: &'static str,
        origin: Origin,
        message: impl Into<String>,
    ) {
        if self.diagnostics.len() < 100 {
            self.diagnostics.push(Diagnostic {
                severity,
                code,
                origin,
                message: message.into(),
            });
        } else {
            self.diagnostics_omitted += 1;
        }
    }
}

/// Validate only the explicitly declared project on `validate`. On `inspect`
/// also discover native manifests in projects that have never used Slingy.
pub fn inspect(source: &dyn Source, action: Action) -> Report {
    let mut report = Report::default();
    if action == Action::Inspect {
        match source.probe(".git") {
            Ok(entry) => report.git_marker = entry,
            Err(err) => report.gap("git_marker", Origin::start(".git"), err),
        }
    }
    let pass = match action {
        Action::Inspect => Pass::Inspect,
        Action::Validate => Pass::Validate,
    };
    let docs = graph::analyze(source, &mut report, pass);
    // A broken module or a duplicate name can hide an input declaration.
    // Even a conventional manifest or lock might be protected data.
    if !report.is_valid() {
        report.gap(
            "metadata_scope",
            Origin::start(".slingy"),
            "Skipped native metadata until the definition errors are fixed and input files can be excluded",
        );
        return report;
    }
    let locks = manifests::discover(source, &mut report, pass);
    if action == Action::Inspect && report.is_valid() {
        python::discover(source, &mut report, docs.python_tasks(None), pass);
        python::connect(&mut report, Some(&locks));
        runtime::selectors(source, &mut report);
    }
    report
}

// Keep raw URLs, environment file paths and terminal controls out of reports.
// The platform reader independently enforces containment at the point of use.
fn relative(path: &str) -> bool {
    path.len() <= 512
        && !path.contains(['\\', ':', '?', '#', '@'])
        && !path.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && path
            .split('/')
            .all(|p| !matches!(p, "" | "." | "..") && !p.eq_ignore_ascii_case(".git"))
}

//! Local source is intentionally richer than any automatic report. Only
//! the explicit source views print text such as arguments and settings.
mod highlight;
mod tree;

use super::Options;
use serde::Serialize;
use slingy_core::inspection::{Origin, Reference, Report, definitions};
use slingy_platform::Project;
use std::io::{self, IsTerminal, Write};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Raw,
    Expanded,
    Tree,
}

pub(super) fn execute(
    options: &Options,
    path: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    let problem = |out: &mut dyn Write, err: &mut dyn Write, code, message: &str| {
        options.respond(out, err, code, Some(message), None, None)
    };
    let project = match Project::open(path) {
        Ok(project) => project,
        Err(issue) => return problem(out, err, 3, &issue.to_string()),
    };
    let focus = options.focus.as_deref();
    let terminal = io::stdout().is_terminal();
    let color = terminal
        && !std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
        && std::env::var_os("TERM").is_none_or(|v| v != "dumb");
    let raw = options.view == Some(Mode::Raw);
    let source = |out: &mut dyn Write, text: &str| -> io::Result<u8> {
        if raw && !terminal {
            out.write_all(text.as_bytes())?;
        } else {
            highlight::source(out, text, color && !raw)?;
            if !text.ends_with('\n') && !text.is_empty() && (terminal || focus.is_some()) {
                writeln!(out)?;
            }
        }
        Ok(0)
    };

    // An unfinished edit and an inaccessible include must never prevent
    // someone reading the root to fix the problem.
    if !options.json && focus.is_none() && matches!(options.view, None | Some(Mode::Raw)) {
        return match definitions::root(&project) {
            Ok(text) => source(out, &text),
            Err(message) => problem(out, err, 3, &message),
        };
    }
    let view = match definitions::read(&project) {
        Ok(view) => view,
        Err(report) => {
            let Some(error) = report
                .diagnostics
                .iter()
                .find(|item| item.severity == "error")
            else {
                return problem(
                    out,
                    err,
                    6,
                    "Cannot resolve definitions. See slingy validate",
                );
            };
            let at = &error.origin;
            let reason = if options.json {
                error.code
            } else {
                &error.message
            };
            return problem(
                out,
                err,
                6,
                &format!(
                    "{}:{}:{}  {}",
                    highlight::visible(&at.file),
                    at.line,
                    at.column,
                    highlight::visible(reason)
                ),
            );
        }
    };
    let selected = focus.and_then(|name| view.declaration(name));
    if focus.is_some() && selected.is_none() {
        return problem(
            out,
            err,
            6,
            "No declaration by that name. See slingy show --tree",
        );
    }
    let report = view.report();
    if options.json {
        structure(out, report, focus)?;
        return Ok(0);
    }
    if options.view == Some(Mode::Tree) {
        let name = report.project.as_deref().unwrap_or("Project");
        writeln!(
            out,
            "{}   ·   {} declarations\n",
            highlight::visible(name),
            report.declarations.len()
        )?;
        tree::render(out, &report.declarations, focus, color)?;
        return Ok(0);
    }
    if let Some((at, text)) = selected {
        if !raw {
            writeln!(
                out,
                "# {}:{}:{}",
                highlight::visible(&at.file),
                at.line,
                at.column
            )?;
        }
        return source(out, text);
    }
    source(out, &view.expanded())
}

// Keep JSON structural even when users select a single declaration. The
// source buffer and arbitrary field values are deliberately absent.
fn structure(out: &mut dyn Write, report: &Report, focus: Option<&str>) -> io::Result<()> {
    #[derive(Serialize)]
    struct Row<'a> {
        kind: &'a str,
        name: &'a str,
        origin: &'a Origin,
        references: &'a [Reference],
    }
    #[derive(Serialize)]
    struct Structure<'a> {
        schema: u8,
        action: &'static str,
        outcome: &'static str,
        changed: bool,
        verified: bool,
        project: Option<&'a str>,
        definitions: &'a [String],
        declarations: Vec<Row<'a>>,
    }
    let response = Structure {
        schema: 1,
        action: "show",
        outcome: "ok",
        changed: false,
        verified: false,
        project: report.project.as_deref(),
        definitions: &report.definitions,
        declarations: report
            .declarations
            .iter()
            .filter(|item| focus.is_none_or(|name| name == item.name))
            .map(|item| Row {
                kind: &item.kind,
                name: &item.name,
                origin: &item.origin,
                references: &item.references,
            })
            .collect(),
    };
    serde_json::to_writer(&mut *out, &response)?;
    writeln!(out)
}

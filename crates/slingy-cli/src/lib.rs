//! Thin command adapter. All static checks are performed by the same core,
//! regardless of the requested presentation.
#![forbid(unsafe_code)]

mod render;

use serde::Serialize;
use slingy_core::inspection::{self, Action, Report};
use slingy_platform::Project;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

const HELP: &str = "\
Slingy   Inspect a project before running it

  slingy inspect  [DIRECTORY]    Inspect definitions, packages and Python imports
  slingy validate [DIRECTORY]    Check .slingy, included modules and references

  --json                Write a single machine-readable result
  --offline             No network access (always enabled)
  --non-interactive     No prompts (always enabled)
  --preview             No writes (always enabled)
  -h, --help            Show this help
  -V, --version         Show the version

The directory defaults to the current directory. Use -- before a directory
whose name starts with a dash. Neither command runs project code.";

#[derive(Default)]
struct Options {
    action: Option<Action>,
    directory: Option<PathBuf>,
    json: bool,
    help: bool,
    version: bool,
}

impl Options {
    fn parse(&mut self, args: impl IntoIterator<Item = OsString>) -> Result<(), &'static str> {
        let mut literal = false;
        let mut problem = None;
        for arg in args {
            if !literal {
                match arg.to_str() {
                    Some("--") => {
                        literal = true;
                        continue;
                    }
                    Some("--json") => {
                        self.json = true;
                        continue;
                    }
                    Some("--help" | "-h") => {
                        self.help = true;
                        continue;
                    }
                    Some("--version" | "-V") => {
                        self.version = true;
                        continue;
                    }
                    Some("--offline" | "--non-interactive" | "--preview") => continue,
                    _ if arg.as_encoded_bytes().starts_with(b"-") => {
                        problem = Some("Unknown option. See slingy --help");
                        continue;
                    }
                    _ => {}
                }
            }
            if self.action.is_none() {
                match arg.to_str() {
                    Some("inspect") => self.action = Some(Action::Inspect),
                    Some("validate") => self.action = Some(Action::Validate),
                    _ => problem = Some("Expected inspect or validate. See slingy --help"),
                }
            } else if self.directory.replace(arg.into()).is_some() {
                problem = Some("Choose one project directory");
            }
        }
        if self.version && (self.action.is_some() || self.help) {
            problem = Some("Use --version on its own");
        }
        problem.map_or(Ok(()), Err)
    }
}

#[derive(Serialize)]
struct Response<'a> {
    schema: u8,
    action: &'a str,
    outcome: &'a str,
    changed: bool,
    verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<&'a Report>,
}

impl Options {
    fn respond(
        &self,
        out: &mut dyn Write,
        err: &mut dyn Write,
        code: u8,
        message: Option<&str>,
        report: Option<&Report>,
    ) -> io::Result<u8> {
        if self.json {
            let response = Response {
                schema: 1,
                action: match self.action {
                    _ if self.version => "version",
                    _ if self.help => "help",
                    Some(Action::Inspect) => "inspect",
                    Some(Action::Validate) => "validate",
                    None if code == 0 => "help",
                    None => "usage",
                },
                outcome: match code {
                    0 => "ok",
                    6 => "invalid",
                    _ => "error",
                },
                changed: false,
                verified: false,
                message,
                report,
            };
            serde_json::to_writer(&mut *out, &response)?;
            writeln!(out)?;
        } else if let Some(report) = report {
            render::report(report, self.action == Some(Action::Validate), out, err)?;
        } else if let Some(message) = message {
            if code == 0 {
                writeln!(out, "{message}")?;
            } else {
                writeln!(err, "slingy: {message}")?;
            }
        }
        Ok(code)
    }
}

pub fn run(
    args: impl IntoIterator<Item = OsString>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    let mut options = Options::default();
    if let Err(message) = options.parse(args) {
        return options.respond(out, err, 2, Some(message), None);
    }
    if options.version {
        return options.respond(
            out,
            err,
            0,
            Some(concat!("slingy ", env!("CARGO_PKG_VERSION"))),
            None,
        );
    }
    let Some(action) = options.action.filter(|_| !options.help) else {
        return options.respond(out, err, 0, Some(HELP), None);
    };
    let path = options
        .directory
        .as_deref()
        .unwrap_or(std::path::Path::new("."));
    let project = match Project::open(path) {
        Ok(project) => project,
        Err(e) => return options.respond(out, err, 3, Some(&e.to_string()), None),
    };
    let report = inspection::inspect(&project, action);
    let code = if report.is_valid() { 0 } else { 6 };
    options.respond(out, err, code, None, Some(&report))
}

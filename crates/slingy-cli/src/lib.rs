//! Thin command adapter. All static checks are performed by the same core,
//! regardless of the requested presentation.
#![forbid(unsafe_code)]

mod options;
mod render;

use options::{Command, Options};
use serde::Serialize;
use slingy_core::inspection::doctor::{Diagnosis, Machine, diagnose};
use slingy_core::inspection::plan::{Plan, Request, plan};
use slingy_core::inspection::{self, Action, Report};
use slingy_platform::Project;
use std::ffi::OsString;
use std::io::{self, Write};

const HELP: &str = "\
Slingy   Inspect a project before running it

  slingy inspect  [DIRECTORY]    Inspect definitions, packages and Python imports
  slingy validate [DIRECTORY]    Check .slingy, included modules and references
  slingy plan [TASK]             Review one task in the current project
  slingy doctor [TASK]           Diagnose task and platform gaps

  --case INPUT          Choose an input for plan or doctor
  --target TARGET       Choose a platform for plan or doctor

  --json                Write a single machine-readable result
  --offline             No network access (always enabled)
  --non-interactive     No prompts (always enabled)
  --preview             No writes (always enabled)
  -h, --help            Show this help
  -V, --version         Show the version

The directory defaults to the current directory. Use -- before a directory
whose name starts with a dash. No command runs project code.";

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
    #[serde(flatten)]
    plan: Option<&'a Plan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnosis: Option<&'a Diagnosis>,
}

impl Options {
    fn respond(
        &self,
        out: &mut dyn Write,
        err: &mut dyn Write,
        code: u8,
        message: Option<&str>,
        report: Option<&Report>,
        plan: Option<&Plan>,
    ) -> io::Result<u8> {
        let diagnosis = match (self.action, report, plan) {
            (Some(Command::Doctor), Some(report), Some(plan)) => {
                let (os, arch) = slingy_platform::machine();
                Some(diagnose(report, plan, Machine { os, arch }))
            }
            _ => None,
        };
        if self.json {
            let response = Response {
                schema: 1,
                action: match self.action {
                    _ if self.version => "version",
                    _ if self.help => "help",
                    Some(Command::Inspect) => "inspect",
                    Some(Command::Validate) => "validate",
                    Some(Command::Plan) => "plan",
                    Some(Command::Doctor) => "doctor",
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
                plan,
                diagnosis: diagnosis.as_ref(),
            };
            serde_json::to_writer(&mut *out, &response)?;
            writeln!(out)?;
        } else if let (Some(diagnosis), Some(plan)) = (diagnosis, plan) {
            render::doctor(&diagnosis, plan, out)?;
        } else if let Some(report) = report {
            render::report(
                report,
                self.action.unwrap_or(Command::Inspect),
                plan,
                out,
                err,
            )?;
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
        return options.respond(out, err, 2, Some(message), None, None);
    }
    if options.version {
        return options.respond(
            out,
            err,
            0,
            Some(concat!("slingy ", env!("CARGO_PKG_VERSION"))),
            None,
            None,
        );
    }
    let Some(action) = options.action.filter(|_| !options.help) else {
        return options.respond(out, err, 0, Some(HELP), None, None);
    };
    let path = options
        .directory
        .as_deref()
        .unwrap_or(std::path::Path::new("."));
    let project = match Project::open(path) {
        Ok(project) => project,
        Err(e) => return options.respond(out, err, 3, Some(&e.to_string()), None, None),
    };
    let (report, summary) = match action {
        Command::Inspect => (inspection::inspect(&project, Action::Inspect), None),
        Command::Validate => (inspection::inspect(&project, Action::Validate), None),
        Command::Plan | Command::Doctor => {
            let request = Request {
                task: options.task.as_deref(),
                case: options.case.as_deref(),
                target: options.target.as_deref(),
            };
            match plan(&project, request) {
                Ok(result) => result,
                Err(message) => return options.respond(out, err, 3, Some(&message), None, None),
            }
        }
    };
    let code = if report.is_valid() { 0 } else { 6 };
    options.respond(out, err, code, None, Some(&report), summary.as_ref())
}

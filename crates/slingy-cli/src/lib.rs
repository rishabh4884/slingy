//! Thin command adapter. All static checks are performed by the same core,
//! regardless of the requested presentation.
#![forbid(unsafe_code)]

mod bag;
mod consent;
mod dashboard;
mod draft;
mod history;
mod init;
mod options;
mod render;
mod show;
mod workflow;

use options::{Command, Options};
use serde::Serialize;
use slingy_core::inspection::adoption::{Adoption, StoragePreview};
use slingy_core::inspection::doctor::{Diagnosis, Machine, diagnose};
use slingy_core::inspection::plan::{Plan, Request, plan};
use slingy_core::inspection::{self, Action, Report};
use slingy_platform::{Project, ProjectLocation, ReadError};
use std::ffi::OsString;
use std::io::{self, Write};

const HELP: &str = "\
Slingy   Inspect a project and verify a trusted Python task

  slingy dashboard                    Open the project dashboard in a foreground terminal
  slingy inspect [DIRECTORY]          Trace dependencies and Python imports
  slingy show [@NAME] [DIRECTORY]     Read the root definition or a declaration
  slingy show --raw                   Print the original source without styling
  slingy show --expanded              Inline included modules once
  slingy show --tree [@NAME]          Explore declaration relationships
  slingy draft SCRIPT.py --expect N   Print a definition that checks the exact number
  --expect-lines N                    Replace --expect with an exact stdout line count
  --input FILE --as NAME              Use a local file for either draft check
                                      NAME points to /dev/stdin at run time
  --write                             Review and create the first .slingy with draft
  slingy init [DIRECTORY]             Register Main with an existing or new definition
  slingy init --preview [DIRECTORY]   Review scope, private inputs and writes
  slingy init --resume [DIRECTORY]    Review and resume an interrupted setup
  slingy validate [DIRECTORY]         Check definitions, modules and references
  slingy plan [TASK]                  Review one task in the current project
  slingy doctor [TASK]                Diagnose task and platform gaps
  slingy run [TASK]                   Verify a trusted Python script in Main
  slingy restore H4 [TASK]            Verify an older environment with current inputs
  slingy history [--expand]           List Main's environment checkpoints
  slingy history show H4              Inspect one recorded checkpoint
  slingy history diff H3 H4           Compare recorded generations and reviews
  slingy bag list                     List Main and editable file workspaces
  slingy bag create NAME [--preview]  Review all saved files in an idle non-Git Main
  --from SOURCE                       Start the new Bag from a saved experiment
  slingy bag diff NAME                Compare the saved files in Main and a workspace
  slingy bag check NAME [--preview]   Check one trusted standard-library Python task in a Bag
  slingy bag path NAME                Show a workspace path on the foreground terminal

  --case INPUT          Choose an input for a task
  --target TARGET       Choose a platform for a task
  --wheel PATH          Supply one local wheel per locked dependency in run order
  --wheel-dir DIR       Match locked wheels in one private directory instead of --wheel
                        Run only, up to 1,024 entries, no subdirectories searched
  --fresh               Prepare a separate environment for this run
  --through H4          List older history starting with H4

  --json                Write one result. Source text and private paths stay separate
  --offline             No network requests by Slingy
  --non-interactive     Disable prompts. Add --preview to init, run, restore, bag create or bag check
  --preview             Read only. Omit --write when printing a draft
  -h, --help            Show this help
  -V, --version         Show the version

The directory defaults to the current directory. Use -- before a directory
whose name starts with a dash. Writes require foreground approval.
Run, restore and bag check require trusted code. Bag creation copies files only.";

enum Review<'a> {
    Task(&'a Plan),
    Adoption(&'a Adoption, Option<StoragePreview>),
}

#[derive(Serialize)]
struct Response<'a> {
    schema: u8,
    action: &'a str,
    outcome: &'a str,
    changed: bool,
    verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<&'a Report>,
    #[serde(flatten)]
    plan: Option<&'a Plan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnosis: Option<&'a Diagnosis>,
    #[serde(skip_serializing_if = "Option::is_none")]
    adoption: Option<&'a Adoption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage: Option<StoragePreview>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    git_overrides: &'a [&'static str],
}

impl Options {
    fn respond(
        &self,
        out: &mut dyn Write,
        err: &mut dyn Write,
        code: u8,
        message: Option<&str>,
        report: Option<&Report>,
        review: Option<Review<'_>>,
    ) -> io::Result<u8> {
        let (plan, adoption, storage) = match review {
            Some(Review::Task(plan)) => (Some(plan), None, None),
            Some(Review::Adoption(adoption, storage)) => (None, Some(adoption), storage),
            None => (None, None, None),
        };
        let git_overrides: Vec<_> = if adoption.is_some() {
            slingy_platform::setup::git_overrides().collect()
        } else {
            Vec::new()
        };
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
                    _ if self.dashboard => "dashboard",
                    Some(Command::Inspect) => "inspect",
                    Some(Command::Show) => "show",
                    Some(Command::Init) => "init",
                    Some(Command::Draft) => "draft",
                    Some(Command::Bag) => "bag",
                    Some(Command::Validate) => "validate",
                    Some(Command::Plan) => "plan",
                    Some(Command::Doctor) => "doctor",
                    Some(Command::History) => "history",
                    Some(Command::Run) => "run",
                    Some(Command::Restore) => "restore",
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
                preview: adoption.map(|_| true),
                message,
                report,
                plan,
                diagnosis: diagnosis.as_ref(),
                adoption,
                storage,
                git_overrides: &git_overrides,
            };
            serde_json::to_writer(&mut *out, &response)?;
            writeln!(out)?;
        } else if let (Some(diagnosis), Some(plan)) = (diagnosis, plan) {
            render::doctor(&diagnosis, plan, out)?;
        } else if let (Some(adoption), Some(report)) = (adoption, report) {
            render::adoption(adoption, storage, &git_overrides, report, out, err)?;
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
    if options.dashboard && !options.help {
        return dashboard::execute(err);
    }
    dispatch(options, out, err)
}

// The dashboard uses the same parsed commands, without re-entering itself.
fn dispatch(options: Options, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let Some(action) = options.action.filter(|_| !options.help) else {
        return options.respond(out, err, 0, Some(HELP), None, None);
    };
    let path = options
        .directory
        .as_deref()
        .unwrap_or(std::path::Path::new("."));
    if matches!(action, Command::Run | Command::Restore) {
        return workflow::execute(&options, out, err);
    }
    if action == Command::Show {
        return show::execute(&options, path, out, err);
    }
    if action == Command::History {
        return history::run(&options, out, err);
    }
    if action == Command::Draft {
        return draft::execute(&options, out, err);
    }
    if action == Command::Bag {
        return bag::execute(&options, out, err);
    }
    if action == Command::Init {
        if options.resume {
            return init::resume(path, out, err);
        }
        if !options.preview {
            return init::interactive(path, out, err);
        }
        let location = match ProjectLocation::open(path) {
            Ok(location) => location,
            Err(error) => {
                return options.respond(out, err, 3, Some(&error.to_string()), None, None);
            }
        };
        let (report, adoption) = match location.preview_adoption() {
            Ok(result) => result,
            Err(error) => {
                let message = match error {
                    ReadError::Changed | ReadError::MissingRoot => {
                        "The folder, project markers or reviewed files changed or became unavailable. Repeat the preview."
                    }
                    _ => "Cannot recheck the selected folder. Review its location and access.",
                };
                return options.respond(out, err, 7, Some(message), None, None);
            }
        };
        let code = if report.is_valid() { 0 } else { 6 };
        let storage = (adoption.setup.is_some() || adoption.existing.is_some())
            .then(|| slingy_platform::setup::preview_storage(&location));
        return options.respond(
            out,
            err,
            code,
            None,
            Some(&report),
            Some(Review::Adoption(&adoption, storage)),
        );
    }
    let project = match Project::open(path) {
        Ok(project) => project,
        Err(e) => return options.respond(out, err, 3, Some(&e.to_string()), None, None),
    };
    let (report, summary) = match action {
        Command::Init
        | Command::Bag
        | Command::Draft
        | Command::Show
        | Command::History
        | Command::Run
        | Command::Restore => {
            unreachable!("these use pinned locations")
        }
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
    options.respond(
        out,
        err,
        code,
        None,
        Some(&report),
        summary.as_ref().map(Review::Task),
    )
}

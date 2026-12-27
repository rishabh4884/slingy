//! Managed file workspaces. Only an approved check can run a task.
mod check;
use super::Options;
use super::consent::{self, Action};
use super::init::visible;
use super::workflow::interrupt::Interrupt;
use serde_json::json;
use slingy_platform::ProjectLocation;
use slingy_platform::setup::LocalMain;
use slingy_platform::setup::bag::{
    CaptureEntry, CaptureLimits, CaptureMethod, CaptureProposal, WorkspaceChange, WorkspaceDiff,
};
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub(super) const USAGE: &str =
    "Use slingy bag list, bag create NAME, bag check NAME, bag diff NAME or bag path NAME";
const NAME: &str = "Use 1 to 48 lowercase letters, digits, underscores or hyphens, starting with a letter. Main is reserved";
const FOREGROUND: &str = "Use a foreground terminal for private paths and approval. Add --preview to bag create or bag check for a read-only review";
const CANCELLED: &str = "Cancelled before copying files";

pub(super) enum Query<'a> {
    List,
    Path(&'a str),
    Create(&'a str),
    Diff(&'a str),
    Check(&'a str),
}

fn valid_name(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

pub(super) fn query(options: &Options) -> Result<Query<'_>, &'static str> {
    let interactive = !options.json && !options.non_interactive;
    let (action, name) = match options.bag.as_slice() {
        [action] if action == "list" => return Ok(Query::List),
        [action, name] if matches!(action.as_str(), "create" | "path" | "diff" | "check") => {
            (action, name)
        }
        _ => return Err(USAGE),
    };
    if !valid_name(name) {
        return Err(NAME);
    }
    if let Some(source) = &options.bag_source {
        if !valid_name(source) {
            return Err(NAME);
        }
        if source == name {
            return Err("Choose a new Bag name different from the source");
        }
    }
    if action == "path" {
        return if interactive && !options.preview {
            Ok(Query::Path(name))
        } else {
            Err(FOREGROUND)
        };
    }
    if name == "main" {
        return Err(NAME);
    }
    if action == "diff" {
        return Ok(Query::Diff(name));
    }
    if !interactive && !options.preview {
        return Err(FOREGROUND);
    }
    Ok(if action == "check" {
        Query::Check(name)
    } else {
        Query::Create(name)
    })
}

fn summary(out: &mut dyn Write, capture: &CaptureProposal<'_>) -> io::Result<()> {
    let report = capture.report();
    writeln!(
        out,
        "  Saved work  {} files, {} directories, {} bytes",
        report.files, report.directories, report.bytes
    )?;
    writeln!(
        out,
        "  Copy cost   {} bytes plus filesystem overhead",
        report.space.required_bytes
    )?;
    writeln!(
        out,
        "  Cloning     Up to {} duplicates. Budget for a full copy.",
        capture.clone_candidates()
    )?;
    if !report.space.fits() {
        writeln!(out, "  Blocked     Insufficient free space for the copy.")?;
    }
    writeln!(
        out,
        "\nIncludes all saved files, even hidden files and local secrets."
    )?;
    writeln!(
        out,
        "Keep Main and the source idle. Pause editors, databases and other writers until the copy finishes."
    )?;
    writeln!(
        out,
        "Only files are copied. No shell, environment, checkpoints or promotion."
    )
}

fn manifest(out: &mut dyn Write, capture: &CaptureProposal<'_>) -> io::Result<()> {
    writeln!(out, "\nFiles to copy into private storage")?;
    let mut result = Ok(());
    capture.visit_entries(|name, entry| {
        if result.is_err() {
            return;
        }
        let shown = name.as_bytes().escape_ascii();
        result = match entry {
            CaptureEntry::Directory => writeln!(out, "  {shown}/"),
            CaptureEntry::File { bytes, executable } => {
                let suffix = if executable { ", executable" } else { "" };
                writeln!(out, "  {shown}   ({bytes} bytes{suffix})")
            }
        };
    });
    result?;
    writeln!(
        out,
        "\nThe copy keeps owner permissions only. An interrupted attempt may leave private files."
    )
}

type ResultBox<T> = Result<T, Box<dyn std::error::Error>>;

fn describe_change(change: WorkspaceChange) -> &'static str {
    use WorkspaceChange::*;
    match change {
        Added(CaptureEntry::Directory) => "+ directory",
        Added(_) => "+ file",
        Removed(CaptureEntry::Directory) => "- directory",
        Removed(_) => "- file",
        Modified {
            content: true,
            executable: true,
        } => "~ contents and execute permission",
        Modified {
            executable: true, ..
        } => "~ execute permission",
        Modified { .. } => "~ contents",
        TypeChanged {
            main: CaptureEntry::Directory,
            ..
        } => "~ directory to file",
        TypeChanged { .. } => "~ file to directory",
    }
}

fn comparison(
    options: &Options,
    diff: &WorkspaceDiff,
    name: &str,
    out: &mut dyn Write,
) -> io::Result<()> {
    let counts = diff.counts();
    let (added, removed) = (counts.added, counts.removed);
    let modified = counts.modified + counts.type_changed;
    if options.json {
        serde_json::to_writer(
            &mut *out,
            &json!({
                "schema":1, "action":"bag", "outcome":"ok", "changed":false, "verified":false,
                "diff":{"added":added, "removed":removed, "modified":modified},
            }),
        )?;
        return writeln!(out);
    }
    let summary = |term: &mut dyn Write| {
        writeln!(
            term,
            "Current Main → {name}   ·   {added} added, {removed} removed, {modified} modified"
        )
    };
    if added + removed + modified == 0 {
        summary(out)?;
        return writeln!(
            out,
            "Saved paths, file contents and execute permissions match."
        );
    }
    // Names may include private inputs. Output redirection, even just
    // redirected stdin, must never silently opt the caller into paths.
    if !options.non_interactive && io::stdin().is_terminal() && io::stdout().is_terminal() {
        return consent::display(|term| {
            summary(term)?;
            writeln!(
                term,
                "Compared with Main as it is now. Either folder may have changed.\n"
            )?;
            let mut result = Ok(());
            diff.visit_entries(|path, change| {
                if result.is_ok() {
                    result = writeln!(
                        term,
                        "  {}   {}",
                        describe_change(change),
                        path.as_bytes().escape_ascii()
                    );
                }
            });
            result
        });
    }
    summary(out)?;
    writeln!(
        out,
        "Run slingy bag diff {name} in a foreground terminal to see paths."
    )
}

fn process(options: &Options, query: Query<'_>, out: &mut dyn Write) -> ResultBox<u8> {
    let checkout = ProjectLocation::open(Path::new("."))?;
    let main = LocalMain::open(&checkout)?;
    let store = main.store()?;
    if let Query::Check(name) = query {
        let trial = store.review_workspace_check(&checkout, name)?;
        return check::execute(options, &main, &trial, name, out);
    }
    if let Query::Diff(name) = query {
        let diff = store.diff_workspace(
            &checkout,
            name,
            CaptureLimits::default(),
            &AtomicBool::new(false),
        )?;
        main.recheck()?;
        comparison(options, &diff, name, out)?;
        return Ok(0);
    }
    let Query::Create(name) = query else {
        let workspaces = store.workspaces(&checkout)?;
        main.recheck()?;
        if let Query::Path(name) = query {
            let path = if name == "main" {
                main.checkout_path()
            } else {
                workspaces
                    .iter()
                    .find(|w| w.name() == name)
                    .ok_or("No such workspace under this Main. Try slingy bag list")?
                    .path()
                    .to_owned()
            };
            consent::display(|term| writeln!(term, "  Workspace   \"{}\"", visible(&path)))
                .map_err(|_| FOREGROUND)?;
        } else if options.json {
            let names: Vec<_> = std::iter::once("main")
                .chain(workspaces.iter().map(|w| w.name()))
                .collect();
            serde_json::to_writer(
                &mut *out,
                &json!({
                    "schema":1, "action":"bag", "outcome":"ok", "changed":false, "verified":false,
                    "bags":names,
                }),
            )?;
            writeln!(out)?;
        } else {
            writeln!(out, "  main   ·   original project")?;
            for workspace in &workspaces {
                writeln!(out, "  {}   ·   editable files", workspace.name())?;
            }
            if !workspaces.is_empty() {
                writeln!(out, "\nUse slingy bag path NAME to see the folder.")?;
            }
        }
        return Ok(0);
    };

    let source = options.bag_source.as_deref().unwrap_or("main");
    let limits = CaptureLimits::default();
    let method = CaptureMethod::CloneOrCopy;
    let cancel = AtomicBool::new(false);
    let proposal = if source == "main" {
        store.review_workspace(&checkout, name, limits, method, &cancel)?
    } else {
        store.review_workspace_from(&checkout, source, name, limits, method, &cancel)?
    };
    main.recheck()?;
    let capture = proposal.capture();
    let report = capture.report();
    if options.preview {
        if options.json {
            serde_json::to_writer(
                &mut *out,
                &json!({
                    "schema":1, "action":"bag", "outcome":"ok", "preview":true,
                    "changed":false, "verified":false, "capture":{
                        "files":report.files, "directories":report.directories, "bytes":report.bytes,
                        "clone_candidates":capture.clone_candidates(), "required_bytes":report.space.required_bytes,
                        "fits":report.space.fits(),
                    },
                }),
            )?;
            writeln!(out)?;
        } else {
            writeln!(
                out,
                "Slingy   ·   Workspace preview   ·   {source} → {name}\n"
            )?;
            summary(out, capture)?;
            writeln!(
                out,
                "\nNo files copied. Run slingy bag create {name} --from {source} to review each path."
            )?;
        }
        return Ok(0);
    }
    if !report.space.fits() {
        return Err("Insufficient free space for a full copy".into());
    }
    if !consent::confirm(Action::CreateBag, |term| {
        writeln!(
            term,
            "Slingy   ·   Create file workspace {name} from {source}\n"
        )?;
        writeln!(term, "  Main        \"{}\"", visible(&main.checkout_path()))?;
        writeln!(term, "  Storage     \"{}\"", visible(main.state_path()))?;
        summary(term, capture)?;
        manifest(term, capture)
    })
    .map_err(|_| FOREGROUND)?
    {
        writeln!(out, "{CANCELLED}.")?;
        return Ok(4);
    }
    main.recheck()?;
    let interrupt = Interrupt::install()?;
    let workspace = proposal.copy_approved(&interrupt.cancelled)?;
    drop(interrupt);
    if main.recheck().is_err() {
        return Err("The copy finished but the account location changed. Inspect the original Main before retrying".into());
    }
    if consent::display(|term| {
        writeln!(
            term,
            "Created {name} from {source}. The source files are unchanged."
        )?;
        writeln!(term, "  Workspace   \"{}\"", visible(workspace.path()))?;
        if let Some(t) = workspace.transfers() {
            writeln!(
                term,
                "  Files       {} copied, {} cloned",
                t.copied_files, t.cloned_files
            )?;
        }
        writeln!(
            term,
            "Edit this copy independently. Use slingy bag list from Main to find it again."
        )
    })
    .is_err()
    {
        writeln!(
            out,
            "Copy complete. Use slingy bag list from Main to find it again."
        )?;
    }
    Ok(0)
}

pub(super) fn execute(
    options: &Options,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    let query = match query(options) {
        Ok(q) => q,
        Err(message) => return options.respond(out, err, 2, Some(message), None, None),
    };
    if matches!(query, Query::Path(_) | Query::Create(_) | Query::Check(_))
        && !options.preview
        && !(io::stdin().is_terminal() && io::stdout().is_terminal())
    {
        return options.respond(out, err, 4, Some(FOREGROUND), None, None);
    }
    match process(options, query, out) {
        Ok(code) => Ok(code),
        Err(issue) => match issue.downcast::<io::Error>() {
            Ok(io) => Err(*io),
            Err(message) => options.respond(out, err, 7, Some(&message.to_string()), None, None),
        },
    }
}

//! Foreground navigation only. The same CLI parser and handlers own every
//! view and grant. A selection never changes the process working directory.
mod terminal;
#[cfg(test)]
mod tests;

use super::{Options, dispatch, init::visible};
use slingy_platform::setup::{HistoryIssue, LocalMain};
use slingy_platform::{Entry, ProjectLocation};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use terminal::{Capture, ask, pages};

pub(super) const USAGE: &str = "Use slingy dashboard on its own in a foreground terminal";
const FILES: &str = "  [s] Status    [t] Tree    [d] Definition (private)    [v] Validate";
const NAV: &str = "  [.] Refresh   [?] Help    [q] Quit";
const HELP: &str = "\
Type one key and press Enter. Press b to leave a view or a Bag.
Use n and p to page through details. Enter advances or returns.
Use a number on the current list to inspect a Bag's saved files.

Status inspects dependencies and Python imports. Definition shows
the root source, which may include secrets. Paths, diffs and source
stay in your terminal scrollback. Use a private terminal.

An active checkpoint records a past verification. A preview does
not run a script or verify current files. Use the CLI directly to
select a task, supply wheels or restore an older environment.

Uppercase actions open a fresh CLI review. Press b after a result.
Each approval applies only to its own prompt. Run trusted code only.
Selecting a Bag never changes Main or activates a checkpoint.";
const PER_PAGE: usize = 5;

struct Main {
    active: Option<u64>,
    bags: Option<Vec<String>>,
}

impl Main {
    fn read(checkout: &ProjectLocation) -> Result<Self, HistoryIssue> {
        let main = LocalMain::open(checkout)?;
        let store = main.store()?;
        let history = store.generation_history(checkout, None, 1)?;
        // An unavailable workspace listing (e.g. Git) says nothing about
        // the last verified checkpoint or whether there are zero Bags.
        let bags = store
            .workspaces(checkout)
            .ok()
            .map(|items| items.iter().map(|w| w.name().to_owned()).collect());
        main.recheck()?;
        Ok(Self {
            active: history.active().map(|v| v.revision()),
            bags,
        })
    }
}

// Resolve a fresh path only for read-only file views. Diff and check go
// through the named Bag commands, which own their own binding checks.
fn files(checkout: &ProjectLocation, name: &str) -> Option<PathBuf> {
    let main = LocalMain::open(checkout).ok()?;
    let bags = main.store().ok()?.workspaces(checkout).ok()?;
    main.recheck().ok()?;
    Some(bags.iter().find(|w| w.name() == name)?.path().to_owned())
}

fn listed(names: &[String], page: usize) -> &[String] {
    names.chunks(PER_PAGE).nth(page).unwrap_or_default()
}

fn project_menu(
    folder: &str,
    definition: &str,
    main: &Result<Main, HistoryIssue>,
    page: usize,
) -> String {
    let mut body = format!("  Folder      \"{folder}\"    ·    .slingy {definition}\n");
    let next = match main {
        Ok(state) => {
            body.push_str("  Main        Registered");
            match state.active {
                Some(n) => body.push_str(&format!(
                    "    ·    Active H{n} verified previously\n  Current files have not been rechecked."
                )),
                None => body.push_str("    ·    No verified checkpoint"),
            }
            if definition == "present" {
                "Preview a run with [p]."
            } else {
                "Inspect the project with [s]."
            }
        }
        Err(HistoryIssue::Unregistered) => {
            body.push_str("  Main        Unregistered    ·    No active checkpoint");
            "Review registration with [i]."
        }
        Err(_) => {
            body.push_str("  Main        Registration and checkpoint unavailable");
            "See [h] for the history diagnostic."
        }
    };
    body.push_str(&format!(
        "\n  Next        {next}\n\n{FILES}\n  [h] History   [i] Setup preview    [p] Run preview\n\n"
    ));
    match main.as_ref().ok().and_then(|m| m.bags.as_ref()) {
        Some(names) => {
            body.push_str(&format!(
                "  Bags ({})    [c] Preview a new Bag",
                names.len()
            ));
            if names.len() > PER_PAGE {
                body.push_str(&format!(
                    "    {}/{}  [n] Next  [u] Previous",
                    page + 1,
                    names.len().div_ceil(PER_PAGE)
                ));
            }
            for (i, name) in listed(names, page).iter().enumerate() {
                body.push_str(&format!("\n    [{}] {}", i + 1, name.escape_default()));
            }
            body.push_str("\n\n  Review    [C] Create Bag    [R] Run");
        }
        None => {
            body.push_str("  Bags        Unavailable. Requires an idle registered non-Git Main.");
            body.push_str(if main.is_ok() {
                "\n\n  Review    [R] Run"
            } else {
                "\n\n  Review    [A] Set up Main"
            });
        }
    }
    format!("{body}\n{NAV}")
}

fn bag_menu(name: &str) -> String {
    let mut body = format!(
        "  Bag         {}\n  Viewing saved files. Main's checkpoint stays unchanged.\n  Next        Compare the saved files with Main using [f].\n\n{FILES}\n  [f] Diff against Main    [w] Private path",
        name.escape_default()
    );
    body.push_str("\n  [p] Check preview        [R] Review a check\n  [c] Preview a copy       [C] Create a Bag from this one");
    format!("{body}\n\n{NAV}    [b] Back to Main")
}

fn parse(args: &[&str]) -> Result<Options, &'static str> {
    let mut options = Options::default();
    options.parse(args.iter().map(OsString::from))?;
    Ok(options)
}

enum Target {
    Files(&'static str),
    Report(&'static str),
    Approval,
}

// A Bag never inherits Main-only keys. The only free text is a proposed
// name, passed as a literal positional argument to the normal validator.
fn route(
    key: &str,
    bag: Option<&str>,
    registered: bool,
    new_bag: &str,
) -> Result<(Target, Options), &'static str> {
    use Target::*;
    Ok(match (bag, key) {
        (_, "s") => (Files("Status"), parse(&["inspect"])?),
        (_, "t") => (Files("Tree"), parse(&["show", "--tree"])?),
        (_, "d") => (Files("Definition"), parse(&["show", "--raw"])?),
        (_, "v") => (Files("Validate"), parse(&["validate"])?),
        (None, "h") => (Report("History"), parse(&["history", "--expand"])?),
        (None, "i") => (Report("Setup preview"), parse(&["init", "--preview"])?),
        (None, "p") => (Report("Run preview"), parse(&["run", "--preview"])?),
        (None, "A") if !registered => (Approval, parse(&["init"])?),
        (None, "R") if registered => (Approval, parse(&["run"])?),
        (_, "c") if !new_bag.is_empty() => (
            Report("Bag preview"),
            parse(&[
                "bag",
                "create",
                "--preview",
                "--from",
                bag.unwrap_or("main"),
                "--",
                new_bag,
            ])?,
        ),
        (_, "C") if !new_bag.is_empty() => (
            Approval,
            parse(&[
                "bag",
                "create",
                "--from",
                bag.unwrap_or("main"),
                "--",
                new_bag,
            ])?,
        ),
        (Some(name), "f") => (Report("Diff"), parse(&["bag", "diff", name])?),
        (Some(name), "w") => (Report("Workspace"), parse(&["bag", "path", name])?),
        (Some(name), "p") => (
            Report("Check preview"),
            parse(&["bag", "check", name, "--preview"])?,
        ),
        (Some(name), "R") => (Approval, parse(&["bag", "check", name])?),
        _ => return Err("Choose a listed key. Press ? for help."),
    })
}

fn detail(options: Options, title: &str) -> io::Result<bool> {
    let mut out = Capture::default();
    let mut err = Capture::default();
    let tree = options.view == Some(super::show::Mode::Tree);
    let code = dispatch(options, &mut out, &mut err)?;
    let mut text = out.text(tree);
    text.push_str(&err.text(false));
    // Some private paths and comparisons go straight to the pinned terminal.
    if text.is_empty() && code == 0 {
        text.push_str("See the foreground output above.");
    }
    let title = if code == 0 {
        title.into()
    } else {
        format!("{title}   ·   Exit {code}")
    };
    pages(&title, &text)
}

pub(super) fn execute(err: &mut dyn Write) -> io::Result<u8> {
    if terminal::check().is_err() {
        writeln!(err, "slingy: {USAGE}")?;
        return Ok(4);
    }
    let Ok(checkout) = ProjectLocation::open(Path::new(".")) else {
        writeln!(err, "slingy: Cannot open the current project folder")?;
        return Ok(3);
    };
    let folder = std::env::current_dir()?;
    let mut folder = visible(Path::new(folder.file_name().unwrap_or_default()));
    // The escaped label is ASCII. Keep the menu legible for long names.
    if folder.len() > 40 {
        folder.truncate(37);
        folder.push_str("...");
    }
    let mut page = 0;
    let mut selected: Option<String> = None;
    let mut notice = "";
    loop {
        if checkout.recheck().is_err() {
            break;
        }
        let main = Main::read(&checkout);
        let bags = main.as_ref().ok().and_then(|m| m.bags.as_ref());
        let names = bags.map_or(&[][..], Vec::as_slice);
        page = page.min(names.len().saturating_sub(1) / PER_PAGE);
        if selected.as_ref().is_some_and(|name| !names.contains(name)) {
            selected = None;
            notice = "The selected Bag is unavailable. Returned to Main.";
        }
        let bag = selected.as_deref();

        let (title, mut body) = if let Some(name) = bag {
            ("Bag control room", bag_menu(name))
        } else {
            let definition = match checkout.project().probe(".slingy") {
                Ok(Some(Entry::File)) => "present",
                Ok(None) => "missing",
                _ => "unavailable",
            };
            (
                "Project dashboard",
                project_menu(&folder, definition, &main, page),
            )
        };
        if !notice.is_empty() {
            body.push_str(&format!("\n  {notice}"));
            notice = "";
        }
        let Some(key) = ask(title, &body, "Key + Enter")? else {
            return Ok(0);
        };
        if checkout.recheck().is_err() {
            break;
        }
        let key = key.as_str();
        let mut new_bag = String::new();
        match (bag, key) {
            (_, "q") => return Ok(0),
            (_, "." | "") => continue,
            (_, "?") => {
                if !pages("Help", HELP)? {
                    return Ok(0);
                }
                continue;
            }
            (Some(_), "b") => {
                selected = None;
                continue;
            }
            (None, "n") if (page + 1) * PER_PAGE < names.len() => {
                page += 1;
                continue;
            }
            (None, "u") if page > 0 => {
                page -= 1;
                continue;
            }
            (None, _) if matches!(key.as_bytes(), [b'1'..=b'9']) => {
                let index = usize::from(key.as_bytes()[0] - b'1');
                selected = listed(names, page).get(index).cloned();
                if selected.is_none() {
                    notice = "Choose a number from this page.";
                }
                continue;
            }
            (_, "c" | "C") if bags.is_some() => {
                let Some(name) = ask(
                    "New Bag",
                    "  Use a lowercase name starting with a letter. Enter cancels.",
                    "Name",
                )?
                else {
                    return Ok(0);
                };
                if name.is_empty() {
                    continue;
                }
                new_bag = name;
            }
            _ => {}
        }
        let (target, mut options) = match route(key, bag, main.is_ok(), &new_bag) {
            Ok(options) => options,
            Err(message) => {
                notice = message;
                continue;
            }
        };
        if checkout.recheck().is_err() {
            break;
        }
        terminal::check()?;
        // The normal CLI handlers pin the real foreground terminal for
        // every grant. Capture only the final report for navigation.
        let label = match target {
            Target::Approval => "Result",
            Target::Files(label) => {
                if let Some(name) = bag {
                    let Some(path) = files(&checkout, name) else {
                        notice = "Cannot reopen this Bag. Refresh and try again.";
                        continue;
                    };
                    options.directory = Some(path);
                }
                label
            }
            Target::Report(label) => label,
        };
        let context = bag.map_or_else(
            || "Main".to_owned(),
            |name| format!("Bag {}", name.escape_default()),
        );
        if !detail(options, &format!("{context}   /   {label}"))? {
            return Ok(0);
        }
    }
    writeln!(err, "slingy: Project folder changed. Reopen the dashboard.")?;
    Ok(3)
}

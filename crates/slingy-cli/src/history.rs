//! Show only local sequence numbers and recorded transitions. Reading
//! history cannot verify current inputs or prove a restore is possible.
use super::Options;
use serde::Serialize;
use slingy_platform::ProjectLocation;
use slingy_platform::setup::generation::{GenerationChange, HistoryEntry};
use slingy_platform::setup::{HistoryIssue, local_history};
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE: &str = "Use slingy history, slingy history show H4 or slingy history diff H3 H4";
const PAGE: usize = 50;

#[derive(Default)]
pub(super) struct Arguments {
    pub(super) expand: bool,
    pub(super) through: Option<u64>,
    words: Vec<OsString>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Query {
    List,
    Show(u64),
    Diff(u64, u64),
}

pub(super) fn number(word: &OsStr) -> Result<u64, &'static str> {
    word.to_str()
        .and_then(|s| s.strip_prefix('H'))
        .filter(|s| !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0 && n <= i64::MAX as u64)
        .ok_or("Use a positive checkpoint number such as H4")
}

impl Arguments {
    pub(super) fn push(&mut self, arg: OsString) -> Result<(), &'static str> {
        if self.words.len() >= 3 {
            return Err(USAGE);
        }
        self.words.push(arg);
        Ok(())
    }

    pub(super) fn set_through(&mut self, value: Option<&OsStr>) -> Result<(), &'static str> {
        if self.through.is_some() {
            return Err("Specify --through at most once");
        }
        self.through = Some(number(
            value.ok_or("Expected a checkpoint after --through")?,
        )?);
        Ok(())
    }

    pub(super) fn query(&self) -> Result<Query, &'static str> {
        match self.words.as_slice() {
            [] => Ok(Query::List),
            _ if self.expand || self.through.is_some() => {
                Err("Use --expand and --through only when listing history")
            }
            [op, id] if op == "show" => Ok(Query::Show(number(id)?)),
            [op, left, right] if op == "diff" => Ok(Query::Diff(number(left)?, number(right)?)),
            _ => Err(USAGE),
        }
    }
}

#[derive(Serialize)]
struct Row {
    checkpoint: String,
    #[serde(serialize_with = "write_change")]
    change: GenerationChange,
    first_selected: String,
    published_at_unix: i64,
}

fn write_change<S: serde::Serializer>(
    change: &GenerationChange,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(match change {
        GenerationChange::Initial => "initial",
        GenerationChange::Switch => "switch",
        GenerationChange::Recheck => "recheck",
        GenerationChange::Restore => "restore",
    })
}

fn label(revision: u64) -> String {
    format!("H{revision}")
}

impl From<&HistoryEntry> for Row {
    fn from(entry: &HistoryEntry) -> Self {
        Self {
            checkpoint: label(entry.checkpoint().revision()),
            change: entry.change(),
            first_selected: label(entry.first_revision()),
            published_at_unix: entry.published_at(),
        }
    }
}

#[derive(Serialize)]
struct Comparison {
    same_generation: bool,
    same_review: bool,
}

#[derive(Serialize)]
struct History {
    active: Option<String>,
    entries: Vec<Row>,
    next_through: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    comparison: Option<Comparison>,
}

fn read(
    checkout: &ProjectLocation,
    args: &Arguments,
    query: Query,
) -> Result<History, HistoryIssue> {
    let (through, count) = match query {
        Query::List => (args.through, PAGE),
        Query::Show(id) | Query::Diff(id, _) => (Some(id), 1),
    };
    let page = local_history(checkout, through, count)?;
    let mut history = History {
        active: page.active().map(|active| label(active.revision())),
        entries: page.entries().iter().map(Row::from).collect(),
        next_through: None,
        comparison: None,
    };
    match query {
        Query::List => history.next_through = page.next_through().map(label),
        Query::Show(_) => {}
        Query::Diff(_, right) => {
            let other = local_history(checkout, Some(right), 1)?;
            // Do not combine observations across a concurrent switch.
            if page.active() != other.active() {
                return Err(HistoryIssue::Busy);
            }
            let [a] = page.entries() else {
                return Err(HistoryIssue::UnknownCheckpoint);
            };
            let [b] = other.entries() else {
                return Err(HistoryIssue::UnknownCheckpoint);
            };
            history.entries.push(Row::from(b));
            history.comparison = Some(Comparison {
                same_generation: a.checkpoint().id() == b.checkpoint().id(),
                same_review: a.same_review(*b),
            });
        }
    }
    Ok(history)
}

fn age(recorded: i64, now: Option<u64>) -> String {
    let Some(seconds) = u64::try_from(recorded)
        .ok()
        .and_then(|time| now?.checked_sub(time))
    else {
        return format!("Unix time {recorded}");
    };
    for (unit, size) in [("day", 86400), ("hour", 3600), ("minute", 60)] {
        let count = seconds / size;
        if count > 0 {
            let plural = if count == 1 { "" } else { "s" };
            return format!("{count} {unit}{plural} ago");
        }
    }
    "less than a minute ago".to_owned()
}

impl History {
    fn render(&self, out: &mut dyn Write, detail: bool) -> io::Result<()> {
        writeln!(out, "Slingy   Main   ·   environment history")?;
        let Some(active) = &self.active else {
            return writeln!(
                out,
                "\nMain is registered. No environment checkpoints yet.\nRegistration alone leaves the environment unverified."
            );
        };
        writeln!(out, "\nActive checkpoint   {active}\n")?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|age| age.as_secs());
        let mut grouped = false;
        let mut rows = self.entries.as_slice();
        while let Some(row) = rows.first() {
            let count = if detail {
                1
            } else {
                rows.iter()
                    .take_while(|r| r.first_selected == row.first_selected)
                    .count()
            };
            if count > 1 {
                grouped = true;
                writeln!(
                    out,
                    "{}–{}   {} checkpoints on the environment from {}",
                    row.checkpoint,
                    rows[count - 1].checkpoint,
                    count,
                    row.first_selected
                )?;
            } else {
                let first = &row.first_selected;
                let change = match row.change {
                    GenerationChange::Initial => "Selected the first environment".to_owned(),
                    GenerationChange::Switch => "Switched to a new environment".to_owned(),
                    GenerationChange::Recheck => format!("Rechecked the environment from {first}"),
                    GenerationChange::Restore => {
                        format!("Returned to the environment from {first}")
                    }
                };
                writeln!(
                    out,
                    "{}   {change}   ·   {}",
                    row.checkpoint,
                    age(row.published_at_unix, now)
                )?;
            }
            rows = &rows[count..];
        }
        if let Some(diff) = &self.comparison {
            writeln!(
                out,
                "\nEnvironment   {}",
                if diff.same_generation {
                    "same generation"
                } else {
                    "different generations"
                }
            )?;
            writeln!(
                out,
                "Recorded environment, task and inputs   {}",
                if diff.same_review { "match" } else { "differ" }
            )?;
        } else if grouped {
            writeln!(
                out,
                "\nUse slingy history --expand to see individual checkpoints."
            )?;
        }
        if let Some(next) = &self.next_through {
            writeln!(out, "Older entries   slingy history --through {next}")?;
        }
        writeln!(
            out,
            "\nCurrent readiness and restore availability remain unchecked."
        )
    }
}

pub(super) fn run(options: &Options, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let query = options
        .history
        .query()
        .expect("validated history arguments");
    let Ok(checkout) = ProjectLocation::open(Path::new(".")) else {
        return options.respond(
            out,
            err,
            3,
            Some("Cannot open the current folder"),
            None,
            None,
        );
    };
    let history = match read(&checkout, &options.history, query) {
        Ok(history) => history,
        Err(issue) => {
            let code = match issue {
                HistoryIssue::InvalidPage => 2,
                HistoryIssue::Local(_) | HistoryIssue::Unsupported => 5,
                HistoryIssue::UnknownCheckpoint | HistoryIssue::Unregistered => 6,
                HistoryIssue::Busy | HistoryIssue::Unavailable => 7,
            };
            return options.respond(out, err, code, Some(&issue.to_string()), None, None);
        }
    };
    if options.json {
        serde_json::to_writer(
            &mut *out,
            &serde_json::json!({
                "schema": 1, "action": "history", "outcome": "ok", "changed": false,
                "verified": false, "history": history
            }),
        )?;
        writeln!(out)?;
    } else {
        history.render(out, query != Query::List || options.history.expand)?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: u64, change: GenerationChange, first: u64) -> Row {
        Row {
            checkpoint: label(id),
            change,
            first_selected: label(first),
            published_at_unix: 1_700_000_000,
        }
    }

    fn text(history: &History, expanded: bool) -> String {
        let mut out = Vec::new();
        history.render(&mut out, expanded).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_return_stays_separate_from_consecutive_checks_on_the_old_generation() {
        use GenerationChange::*;
        let history = History {
            active: Some(label(4)),
            entries: vec![
                row(4, Restore, 1),
                row(3, Switch, 3),
                row(2, Recheck, 1),
                row(1, Initial, 1),
            ],
            next_through: None,
            comparison: None,
        };
        let short = text(&history, false);
        assert!(short.contains("H4   Returned to the environment from H1"));
        assert!(short.contains("H2–H1   2 checkpoints"));
        let all = text(&history, true);
        assert!(all.contains("H2   Rechecked the environment from H1"));
        assert!(all.contains("H1   Selected the first environment"));
        assert!(!all.contains("--expand"));
        let json = serde_json::to_value(history).unwrap();
        assert_eq!(json["entries"].as_array().unwrap().len(), 4);
        assert_eq!(json["entries"][0]["change"], "restore");
        assert_eq!(json["entries"][2]["first_selected"], "H1");
        assert!(json["next_through"].is_null());
    }

    #[test]
    fn comparing_two_checks_does_not_group_them_or_imply_current_readiness() {
        let mut history = History {
            active: Some(label(8)),
            entries: vec![
                row(3, GenerationChange::Switch, 3),
                row(4, GenerationChange::Recheck, 3),
            ],
            next_through: None,
            comparison: Some(Comparison {
                same_generation: true,
                same_review: false,
            }),
        };
        let diff = text(&history, true);
        assert!(diff.contains("Active checkpoint   H8"));
        assert!(diff.contains("same generation") && diff.contains("differ"));
        assert!(diff.contains("remain unchecked"));
        let json = serde_json::to_value(&history).unwrap();
        assert_eq!(json["comparison"]["same_review"], false);
        history.comparison = None;
        history.next_through = Some(label(2));
        assert!(text(&history, true).contains("slingy history --through H2"));
    }

    #[test]
    fn timestamps_never_reorder_events_or_assume_a_monotonic_clock() {
        assert_eq!(age(0, Some(59)), "less than a minute ago");
        assert_eq!(age(0, Some(60)), "1 minute ago");
        assert_eq!(age(0, Some(7200)), "2 hours ago");
        assert_eq!(age(9, Some(8)), "Unix time 9");
        assert_eq!(age(i64::MIN, None), format!("Unix time {}", i64::MIN));
    }
}

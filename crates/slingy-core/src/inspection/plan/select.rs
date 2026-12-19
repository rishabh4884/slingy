//! Choose one task and follow only the references needed for its input case.
use super::Request;
use crate::inspection::Declaration;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub(super) struct Selection {
    pub task: String,
    pub case: Option<String>,
    pub target: Option<String>,
    pub active: BTreeSet<String>,
    pub checks: Vec<String>,
}

// Return a name from the definition. An invalid command-line value never
// becomes part of the plan or the diagnostic.
fn choose<'a>(
    requested: Option<&str>,
    names: impl Iterator<Item = &'a str>,
    label: &str,
    empty: &str,
) -> Result<Option<&'a str>, String> {
    const SHOW: usize = 5;
    let mut shown = Vec::new();
    let mut count = 0;
    for name in names {
        if requested == Some(name) {
            return Ok(Some(name));
        }
        if shown.len() < SHOW {
            shown.push(name);
        }
        count += 1;
    }
    if requested.is_none() && count <= 1 {
        return Ok(shown.first().copied());
    }
    if count == 0 {
        return Err(empty.into());
    }
    let mut message = format!("Choose {label} from @{}", shown.join(", @"));
    if count > SHOW {
        message.push_str(&format!(" and {} more", count - SHOW));
    }
    Err(message)
}

pub(super) fn select(items: &[Declaration], request: Request<'_>) -> Result<Selection, String> {
    const NO_TASK: &str = "Declare a task in .slingy before planning";
    let index: BTreeMap<_, _> = items
        .iter()
        .map(|item| (item.name.as_str(), item))
        .collect();
    let names = |kind: &'static str| {
        index
            .values()
            .filter(move |item| item.kind == kind)
            .map(|item| item.name.as_str())
    };
    let task = choose(request.task, names("task"), "a task", NO_TASK)?.ok_or(NO_TASK)?;
    let cases = index[task]
        .references
        .iter()
        .filter(|edge| edge.relation == "reading")
        .map(|edge| edge.name.as_str());
    let case = choose(
        request.case,
        cases,
        "--case",
        "This task declares no inputs. Omit --case",
    )?;
    let target = choose(
        request.target,
        names("target"),
        "--target",
        "This project declares no targets. Omit --target",
    )?;

    // Checks point to tasks, so find the applicable checks before walking
    // forward. A check without a case applies to the whole task.
    let checks: Vec<_> = names("check")
        .filter(|name| {
            let edges = &index[name].references;
            edges
                .iter()
                .any(|edge| edge.relation == "for" && edge.name == task)
                && edges
                    .iter()
                    .all(|edge| edge.relation != "with" || Some(edge.name.as_str()) == case)
        })
        .collect();

    // The validated graph already bounds items and edges. Expand each item
    // once, even if several package sets and tools share the same runtime.
    let mut pending = vec![task];
    pending.extend(target);
    pending.extend(checks.iter().copied());
    let mut active = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if !active.insert(name.to_owned()) {
            continue;
        }
        for edge in &index[name].references {
            if edge.relation != "reading" || Some(edge.name.as_str()) == case {
                pending.push(&edge.name);
            }
        }
    }

    Ok(Selection {
        task: task.to_owned(),
        case: case.map(str::to_owned),
        target: target.map(str::to_owned),
        active,
        checks: checks.into_iter().map(str::to_owned).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::choose;

    #[test]
    fn limit_the_hint_without_limiting_selection_or_echoing_bad_arguments() {
        let candidates = ["one", "two", "three", "four", "five", "six", "seven"];
        let select = |requested| choose(requested, candidates.into_iter(), "--case", "No inputs");
        let hint = select(None).unwrap_err();
        assert_eq!(
            hint,
            "Choose --case from @one, @two, @three, @four, @five and 2 more"
        );
        assert_eq!(select(Some("private")).unwrap_err(), hint);
        assert_eq!(select(Some("seven")).unwrap(), Some("seven"));
    }
}

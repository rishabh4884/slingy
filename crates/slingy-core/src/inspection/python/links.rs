//! Keep executable requirements scoped to each task's own tool references.
use super::{Origin, Report};
use serde::Serialize;
use std::collections::BTreeMap;

const MAX_LINKS: usize = 8192;

#[derive(Debug, Serialize)]
pub struct ToolLink {
    pub task: String,
    pub declarations: Vec<String>,
}

pub(super) fn connect(report: &mut Report) {
    let mut index = BTreeMap::<_, Vec<_>>::new();
    for tool in report
        .declarations
        .iter()
        .filter(|item| item.kind == "tool")
    {
        let Some(name) = tool.provider.as_deref() else {
            continue;
        };
        for task in &tool.referenced_by_tasks {
            index
                .entry((task.as_str(), name))
                .or_default()
                .push(&tool.name);
        }
    }
    let mut remaining = MAX_LINKS;
    let mut gaps = vec![];
    'files: for file in &mut report.python {
        for call in &file.tools {
            let at = || Origin {
                file: file.path.clone(),
                line: call.line,
                column: call.column,
            };
            let Some(name) = &call.executable else {
                gaps.push((
                    "opaque_tool",
                    at(),
                    call.reason.unwrap_or("Unknown executable").to_owned(),
                ));
                continue;
            };
            if file.tool_links.contains_key(name) {
                continue;
            }
            let mut links = vec![];
            for task in &file.tasks {
                let matches = index
                    .get(&(task.as_str(), name.as_str()))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let Some(next) = remaining.checked_sub(1 + matches.len()) else {
                    gaps.push((
                        "python_tool_limit",
                        at(),
                        "Too many task and tool matches to display".to_owned(),
                    ));
                    break 'files;
                };
                remaining = next;
                match matches.len() {
                    0 => gaps.push((
                        "undeclared_tool",
                        at(),
                        format!("Task @{task} may call {name} without a matching tool declaration"),
                    )),
                    1 => {}
                    _ => gaps.push((
                        "ambiguous_tool",
                        at(),
                        format!("Task @{task} names several tools for {name}"),
                    )),
                }
                links.push(ToolLink {
                    task: task.clone(),
                    declarations: matches.iter().map(|s| (*s).clone()).collect(),
                });
            }
            file.tool_links.insert(name.clone(), links);
        }
    }
    for (code, origin, message) in gaps {
        report.gap(code, origin, message);
    }
}

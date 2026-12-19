//! Queue every entry before its helpers. Compute reachability after parsing so
//! a shared dependency, even in a cycle, gets all of its importing tasks.
use super::{Files, MAX_IMPORTS, Origin, PythonFile, Report, local, syntax};
use std::collections::BTreeMap;

const MAX_FILES: usize = 256;
const MAX_LINKS: usize = 8192;
const MAX_TOOLS: usize = 2048;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key {
    pub path: String,
    pub manifest: Option<String>,
    // A direct script adds its directory to the search path of the whole
    // process. A module launch can instead load enclosing package initializers.
    pub script_dir: Option<String>,
}

struct Budget {
    imports: usize,
    tools: usize,
    links: usize,
}

pub(super) fn trace(
    files: &mut Files<'_>,
    report: &mut Report,
    starts: BTreeMap<Key, Vec<String>>,
) {
    let mut queue: Vec<_> = starts.keys().cloned().collect();
    let mut seen: BTreeMap<_, _> = queue.iter().cloned().zip(0..).collect();
    let mut edges = vec![vec![]; MAX_FILES];
    let mut results = vec![];
    let mut budget = Budget {
        imports: MAX_IMPORTS,
        tools: MAX_TOOLS,
        links: MAX_LINKS,
    };
    let mut limited = false;

    while results.len() < queue.len() {
        let i = results.len();
        let entry_point = i < starts.len();
        let result = read(files, report, queue[i].clone(), entry_point, &mut budget);
        if let Some(file) = &result {
            for path in file
                .initializers
                .iter()
                .chain(file.imports.iter().flat_map(|item| &item.local))
            {
                let key = Key {
                    path: path.clone(),
                    manifest: file.manifest.clone(),
                    script_dir: queue[i].script_dir.clone(),
                };
                if let Some(&index) = seen.get(&key) {
                    edges[i].push(index);
                } else if queue.len() < MAX_FILES {
                    edges[i].push(queue.len());
                    seen.insert(key.clone(), queue.len());
                    queue.push(key);
                } else {
                    limited = true;
                }
            }
            edges[i].sort_unstable();
            edges[i].dedup();
        }
        results.push(result);
    }
    if limited {
        report.gap(
            "python_limit",
            Origin::start("."),
            "Python inspection stopped at 256 source files",
        );
    }

    for (i, tasks) in starts.values().enumerate() {
        if tasks.is_empty() {
            continue;
        }
        let mut visited = vec![false; results.len()];
        let mut pending = vec![i];
        while let Some(node) = pending.pop() {
            if !visited[node] {
                visited[node] = true;
                if let Some(file) = &mut results[node] {
                    file.tasks.extend(tasks.iter().cloned());
                    pending.extend(&edges[node]);
                }
            }
        }
    }
    // Merge rows only after reachability has been established per launch.
    for file in results.into_iter().flatten() {
        if let Some(same) = report.python.iter_mut().find(|other| {
            other.path == file.path
                && other.manifest == file.manifest
                && other.initializers == file.initializers
                && other.imports == file.imports
                && other.tools == file.tools
        }) {
            same.entry_point |= file.entry_point;
            same.tasks.extend(file.tasks);
        } else {
            report.python.push(file);
        }
    }
    for file in &mut report.python {
        file.tasks.sort_unstable();
        file.tasks.dedup();
    }
}

fn read(
    files: &mut Files<'_>,
    report: &mut Report,
    key: Key,
    entry_point: bool,
    budget: &mut Budget,
) -> Option<PythonFile> {
    let Key {
        path,
        manifest,
        script_dir,
    } = key;
    let text = files
        .read(&path)
        .map_err(|reason| {
            report.gap("python_read", Origin::start(&path), reason);
        })
        .ok()?;
    let parsed = syntax::parse(&text, budget.imports, budget.tools)
        .map_err(|reason| {
            report.gap("python_parse", Origin::start(&path), reason);
        })
        .ok()?;
    let mut imports = parsed.imports;
    budget.imports -= imports.len();
    let mut tools = parsed.tools.unwrap_or_else(|reason| {
        report.gap("python_tool_limit", Origin::start(&path), reason);
        vec![]
    });
    budget.tools -= tools.len();
    let links = &mut budget.links;

    let mut initializers = vec![];
    let scope = manifest.as_deref();
    if entry_point && script_dir.is_none() {
        match local::initializers(files, &path, scope) {
            Ok(paths) if paths.len() <= *links => {
                *links -= paths.len();
                initializers = paths;
            }
            Ok(_) => report.gap(
                "python_limit",
                Origin::start(&path),
                "Too many local Python references",
            ),
            Err(reason) => report.gap("python_package", Origin::start(&path), reason),
        }
    }
    let mut uncertain_subprocess = false;
    for item in &mut imports {
        let at = Origin {
            file: path.clone(),
            line: item.line,
            column: item.column,
        };
        if item.module.is_none() {
            report.gap(
                "dynamic_import",
                at,
                "Dynamic Python import. The loaded module is unknown",
            );
            continue;
        }
        let candidates = local::candidates(files, &path, scope, script_dir.as_deref(), item);
        if item.module.as_deref() == Some("subprocess")
            && !matches!(&candidates, Ok(paths) if paths.is_empty())
        {
            uncertain_subprocess = true;
        }
        match candidates {
            Ok(paths) if paths.len() <= *links => {
                *links -= paths.len();
                item.local = paths;
            }
            Ok(_) => report.gap("python_limit", at, "Too many local Python references"),
            Err(reason) => report.gap("python_local", at, reason),
        }
    }
    if uncertain_subprocess {
        for tool in &mut tools {
            tool.executable = None;
            tool.reason = Some("A local or inaccessible module could replace subprocess");
        }
    }
    Some(PythonFile {
        path,
        manifest,
        tasks: vec![],
        imports,
        tools,
        tool_links: BTreeMap::new(),
        packages: BTreeMap::new(),
        initializers,
        entry_point,
    })
}

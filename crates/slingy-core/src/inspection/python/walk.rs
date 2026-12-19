//! Queue every entry before its helpers. Compute reachability after parsing so
//! a shared dependency, even in a cycle, gets all of its importing tasks.
use super::{Files, MAX_IMPORTS, Origin, PythonFile, Report, local, syntax};
use std::collections::BTreeMap;

const MAX_FILES: usize = 256;
const MAX_LINKS: usize = 8192;
type Key = (String, Option<String>);

#[derive(Default)]
pub(super) struct Start {
    pub tasks: Vec<String>,
    pub module: bool,
    pub script: bool,
}

pub(super) fn trace(files: &mut Files<'_>, report: &mut Report, starts: BTreeMap<Key, Start>) {
    let mut queue: Vec<_> = starts.keys().cloned().collect();
    let mut seen: BTreeMap<_, _> = queue.iter().cloned().zip(0..).collect();
    let mut edges = vec![vec![]; MAX_FILES];
    let mut results = vec![];
    let mut imports = MAX_IMPORTS;
    let mut links = MAX_LINKS;
    let mut limited = false;

    while results.len() < queue.len() {
        let i = results.len();
        let start = starts.get(&queue[i]);
        let (path, manifest) = queue[i].clone();
        let result = read(
            files,
            report,
            path,
            manifest,
            start,
            &mut imports,
            &mut links,
        );
        if let Some(file) = &result {
            for path in file
                .initializers
                .iter()
                .chain(file.imports.iter().flat_map(|item| &item.local))
            {
                let key = (path.clone(), file.manifest.clone());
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

    for (i, start) in starts.values().enumerate() {
        if start.tasks.is_empty() {
            continue;
        }
        let mut visited = vec![false; results.len()];
        let mut pending = vec![i];
        while let Some(node) = pending.pop() {
            if !visited[node] {
                visited[node] = true;
                if let Some(file) = &mut results[node] {
                    file.tasks.extend(start.tasks.iter().cloned());
                    pending.extend(&edges[node]);
                }
            }
        }
    }
    for mut file in results.into_iter().flatten() {
        file.tasks.sort_unstable();
        report.python.push(file);
    }
}

fn read(
    files: &mut Files<'_>,
    report: &mut Report,
    path: String,
    manifest: Option<String>,
    start: Option<&Start>,
    remaining: &mut usize,
    links: &mut usize,
) -> Option<PythonFile> {
    let text = files
        .read(&path)
        .map_err(|reason| {
            report.gap("python_read", Origin::start(&path), reason);
        })
        .ok()?;
    let mut imports = syntax::parse(&text, *remaining)
        .map_err(|reason| {
            report.gap("python_parse", Origin::start(&path), reason);
        })
        .ok()?;
    *remaining -= imports.len();

    let mut initializers = vec![];
    let scope = manifest.as_deref();
    if start.is_some_and(|s| s.module) {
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
    let script = start.is_some_and(|s| s.script);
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
        match local::candidates(files, &path, scope, script, item) {
            Ok(paths) if paths.len() <= *links => {
                *links -= paths.len();
                item.local = paths;
            }
            Ok(_) => report.gap("python_limit", at, "Too many local Python references"),
            Err(reason) => report.gap("python_local", at, reason),
        }
    }
    Some(PythonFile {
        path,
        manifest,
        tasks: vec![],
        imports,
        packages: BTreeMap::new(),
        initializers,
        entry_point: start.is_some(),
    })
}

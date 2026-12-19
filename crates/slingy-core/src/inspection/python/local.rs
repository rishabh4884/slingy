//! Find project-local candidates. Python's actual search order depends on the
//! launch context. When several locations fit, refuse to pick one.
use super::{Files, Import, directory, join};
use std::collections::BTreeSet;

fn roots(manifest: Option<&str>) -> [String; 2] {
    let base = manifest.map_or("", directory);
    [base.to_owned(), join(base, "src")]
}

fn within(path: &str, root: &str) -> bool {
    root.is_empty() || path == root || path.strip_prefix(root).is_some_and(|s| s.starts_with('/'))
}

/// A module entry point can also import its enclosing packages on startup.
pub(super) fn initializers(
    files: &mut Files<'_>,
    path: &str,
    manifest: Option<&str>,
) -> Result<Vec<String>, String> {
    let roots = roots(manifest);
    let mut dir = directory(path);
    let mut result = vec![];
    while !dir.is_empty() && !roots.iter().any(|root| root == dir) {
        let init = join(dir, "__init__.py");
        if init != path && files.present(&init)? {
            result.push(init);
        }
        dir = directory(dir);
    }
    result.reverse();
    Ok(result)
}

pub(super) fn candidates(
    files: &mut Files<'_>,
    path: &str,
    manifest: Option<&str>,
    script_dir: Option<&str>,
    import: &Import,
) -> Result<Vec<String>, String> {
    let Some(module) = &import.module else {
        return Ok(vec![]);
    };
    let suffix = module.trim_start_matches('.');
    let dots = module.len() - suffix.len();
    let dir = directory(path);
    let roots = roots(manifest);
    let member = import.member.as_deref().filter(|&s| s != "*");
    if dots > 0 {
        // Resolve leading dots against package directories only. Never build
        // a path containing '..' or climb out of the package search root.
        let mut base = dir;
        for level in 0..dots {
            if level > 0 {
                base = directory(base);
            }
            if base.is_empty() || roots.iter().any(|root| root == base) || Some(base) == script_dir
            {
                return Err("Relative import goes beyond the local package".into());
            }
        }
        let mut found = chain(files, base, suffix, member)?;
        if suffix.is_empty() {
            let init = join(base, "__init__.py");
            if init != path && files.present(&init)? {
                found.insert(0, init);
            }
        }
        if found.is_empty() {
            return Err("No local source found for this relative import".into());
        }
        return Ok(found);
    }

    let mut search: BTreeSet<_> = roots.iter().map(String::as_str).collect();
    search.extend(script_dir);
    if !within(path, &roots[0]) {
        search.insert("");
    }
    let mut result = vec![];
    for root in search {
        let found = chain(files, root, module, member)?;
        if !found.is_empty() {
            if !result.is_empty() {
                return Err("Several local source roots match this import".into());
            }
            result = found;
        }
    }
    Ok(result)
}

// A name in a from-import can denote either an attribute or a submodule.
// If the submodule exists, keep it as a candidate without claiming it ran.
fn chain(
    files: &mut Files<'_>,
    root: &str,
    module: &str,
    member: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut base = root.to_owned();
    let mut found = vec![];
    for part in module.split('.').filter(|s| !s.is_empty()).chain(member) {
        base = join(&base, part);
        let file = format!("{base}.py");
        let package = join(&base, "__init__.py");
        match (files.present(&file)?, files.present(&package)?) {
            (true, true) => return Err("Both a local file and a package match this import".into()),
            (true, false) => {
                found.push(file);
                break;
            }
            (false, true) => found.push(package),
            (false, false) => {}
        }
    }
    Ok(found)
}

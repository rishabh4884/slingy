//! Render the resolved declaration graph. The only printed fields are
//! grammar keywords and validated names, never paths, settings or arguments.
use super::highlight::{DECLARATION, FIELD, REFERENCE, RESET};
use slingy_core::inspection::Declaration;
use std::collections::HashMap;
use std::io::{self, Write};

struct Edge<'a> {
    relation: &'a str,
    target: usize,
}

pub(super) fn render(
    out: &mut dyn Write,
    declarations: &[Declaration],
    focus: Option<&str>,
    color: bool,
) -> io::Result<()> {
    let index: HashMap<_, _> = declarations
        .iter()
        .enumerate()
        .map(|(id, item)| (item.name.as_str(), id))
        .collect();
    let lookup = |name: &str| index.get(name).copied().ok_or(io::ErrorKind::InvalidData);
    let focus = focus.map(lookup).transpose()?;
    if declarations.is_empty() {
        return writeln!(out, "  No declarations.");
    }

    // A check points at its task in source. Present that edge in reverse
    // under the task, unless we are exploring a check itself.
    let task_first = focus.is_none_or(|id| declarations[id].kind != "check");
    let mut children: Vec<Vec<Edge<'_>>> = (0..declarations.len()).map(|_| Vec::new()).collect();
    let mut referenced = vec![false; declarations.len()];
    let mut consumers = Vec::new();
    let mut checks = Vec::new();
    for (id, item) in declarations.iter().enumerate() {
        let mut refs: Vec<_> = item.references.iter().collect();
        refs.sort_unstable_by_key(|r| (r.line, r.column));
        for reference in refs {
            let target = lookup(&reference.name)?;
            let relation = reference.relation.as_str();
            if task_first && item.kind == "check" && relation == "for" {
                checks.push((target, id));
                referenced[id] = true;
                continue;
            }
            if focus == Some(target) {
                consumers.push(Edge {
                    relation,
                    target: id,
                });
            }
            // "runtime runtime @py" would repeat the field's kind.
            let relation = if relation == "runtime" {
                "runs on"
            } else {
                relation
            };
            children[id].push(Edge { relation, target });
            if item.kind != "recording" {
                referenced[target] = true;
            }
        }
    }
    for (task, check) in checks {
        children[task].push(Edge {
            relation: "checked by",
            target: check,
        });
    }

    let mut tree = Tree {
        declarations,
        children,
        expanded: vec![false; declarations.len()],
        color,
    };
    if let Some(id) = focus {
        tree.root(out, id)?;
        if !consumers.is_empty() {
            writeln!(out, "\n  Referenced by")?;
            let width = width(&consumers);
            for (i, edge) in consumers.iter().enumerate() {
                write!(out, "  ")?;
                tree.edge(out, edge, width, i + 1 == consumers.len())?;
                writeln!(out)?;
            }
        }
        return Ok(());
    }

    // Keep standalone declarations visible. A recording can point to any
    // of the above, but should never become the root of the whole project.
    let roots = (0..declarations.len()).filter(|&id| !referenced[id]);
    let tasks = roots.clone().filter(|&id| declarations[id].kind == "task");
    let standalone = roots
        .clone()
        .filter(|&id| !matches!(declarations[id].kind.as_str(), "task" | "recording"));
    let recordings = roots.filter(|&id| declarations[id].kind == "recording");
    for (n, id) in tasks.chain(standalone).chain(recordings).enumerate() {
        if n > 0 {
            writeln!(out)?;
        }
        tree.root(out, id)?;
    }
    Ok(())
}

fn width(edges: &[Edge<'_>]) -> usize {
    edges
        .iter()
        .map(|edge| edge.relation.len())
        .max()
        .unwrap_or(0)
}

struct Tree<'a> {
    declarations: &'a [Declaration],
    children: Vec<Vec<Edge<'a>>>,
    expanded: Vec<bool>,
    color: bool,
}

impl Tree<'_> {
    fn label(&self, out: &mut dyn Write, id: usize) -> io::Result<()> {
        let item = &self.declarations[id];
        if self.color {
            write!(
                out,
                "{DECLARATION}{}{RESET} {REFERENCE}@{}{RESET}",
                item.kind, item.name
            )
        } else {
            write!(out, "{} @{}", item.kind, item.name)
        }
    }

    fn edge(
        &self,
        out: &mut dyn Write,
        edge: &Edge<'_>,
        width: usize,
        last: bool,
    ) -> io::Result<()> {
        write!(out, "{}", if last { "└─ " } else { "├─ " })?;
        if self.color {
            write!(out, "{FIELD}{:<width$}{RESET}  ", edge.relation)?;
        } else {
            write!(out, "{:<width$}  ", edge.relation)?;
        }
        self.label(out, edge.target)
    }

    fn root(&mut self, out: &mut dyn Write, id: usize) -> io::Result<()> {
        write!(out, "  ")?;
        self.label(out, id)?;
        writeln!(out)?;
        self.expanded[id] = true;
        let branch = |id: usize| {
            let edges = self.children[id].as_slice();
            (edges, width(edges))
        };
        // Expand every declaration at most once. Keep only the remaining
        // siblings at each level and cap indentation even for future grammars.
        let mut stack = vec![branch(id)];
        while let Some((remaining, width)) = stack.last_mut() {
            let Some((edge, rest)) = remaining.split_first() else {
                stack.pop();
                continue;
            };
            *remaining = rest;
            let width = *width;
            write!(out, "  ")?;
            for (siblings, _) in &stack[..stack.len() - 1] {
                write!(out, "{}", if siblings.is_empty() { "   " } else { "│  " })?;
            }
            self.edge(out, edge, width, rest.is_empty())?;
            if self.children[edge.target].is_empty() {
                writeln!(out)?;
            } else if self.expanded[edge.target] {
                writeln!(out, "  (shown above)")?;
            } else if stack.len() >= 16 {
                writeln!(out, "  (depth limit)")?;
            } else {
                writeln!(out)?;
                self.expanded[edge.target] = true;
                stack.push(branch(edge.target));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slingy_core::inspection::{Entry, Source, definitions};

    struct Definition(&'static str);

    impl Source for Definition {
        fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
            Ok((path == ".slingy").then_some((1, 1)))
        }
        fn read(&self, path: &str, _limit: usize) -> Result<Option<String>, String> {
            Ok((path == ".slingy").then(|| self.0.to_owned()))
        }
        fn probe(&self, _path: &str) -> Result<Option<Entry>, String> {
            panic!("tree must not probe data, tools or manifests")
        }
    }

    fn draw(focus: Option<&str>, color: bool) -> String {
        let definition = Definition(
            r#"slingy 1 project "sample"
            runtime py { using "cpython" version "3" }
            tool convert { using "tool" from "private-source" version "1" runtime @py }
            input rows { from private "hidden-input" expose as "DATA" }
            task build { run @convert "hidden-arg" reading @rows }
            task compare { run @convert }
            check result { for @build with @rows expect metric "hidden-metric" { minimum 1 } timeout 2s }
            target host { os "linux" arch "x86_64" }
            recording current { status "partial" reason "hidden-reason" outdated @build }
        "#,
        );
        let view = definitions::read(&definition).unwrap();
        let mut output = Vec::new();
        render(&mut output, &view.report().declarations, focus, color).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn tasks_lead_shared_subtrees_expand_once_and_literals_stay_private() {
        let full = draw(None, false);
        assert!(full.starts_with("  task @build\n"));
        assert!(full.contains("├─ run         tool @convert\n  │  └─ runs on  runtime @py"));
        assert!(full.contains("└─ checked by  check @result\n     └─ with  input @rows"));
        assert_eq!(full.matches("@py").count(), 1);
        assert!(full.contains("tool @convert  (shown above)"));
        assert!(full.contains("target @host\n\n  recording @current"));
        assert!(full.ends_with("└─ outdated  task @build  (shown above)\n"));
        for private in ["private-source", "hidden-", "DATA", "\x1b"] {
            assert!(!full.contains(private));
        }
    }

    #[test]
    fn focus_is_local_and_preserves_the_correct_direction_of_checks() {
        let task = draw(Some("build"), false);
        assert!(task.contains("checked by  check @result"));
        assert!(!task.contains("@compare"));
        let check = draw(Some("result"), false);
        assert!(check.starts_with("  check @result\n  ├─ for   task @build\n"));
        assert_eq!(check.matches("@result").count(), 1);
        assert_eq!(
            draw(Some("py"), false),
            "  runtime @py\n\n  Referenced by\n  └─ runtime  tool @convert\n"
        );
        assert!(draw(Some("convert"), true).contains(&format!("{REFERENCE}@convert{RESET}")));
    }

    #[test]
    fn empty_projects_and_missing_selectors_are_distinct() {
        let mut out = Vec::new();
        render(&mut out, &[], None, false).unwrap();
        assert_eq!(out, b"  No declarations.\n");
        assert!(render(&mut out, &[], Some("unknown"), false).is_err());
    }
}

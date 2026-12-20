//! Extract evidence from syntax alone. Discard a file on parse errors, since
//! recovery can turn fragments of strings or comments into apparent imports.
use super::parser::{INVALID, LIMIT};
use super::tools::{Collector, ToolCall};
use crate::native::python_module;
use serde::Serialize;
use tree_sitter::Node;

const UNSUPPORTED: &str = "Unsupported Python import name";
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Import {
    /// Leading dots are significant. A dynamic call has no static module.
    pub module: Option<String>,
    pub member: Option<String>,
    pub alias: Option<String>,
    /// One-based position of the imported name or dynamic call.
    pub line: usize,
    pub column: usize,
    pub conditional: bool,
    pub deferred: bool,
    /// Local files that may participate in this import, in package order.
    pub local: Vec<String>,
}

#[derive(Clone, Copy, Default)]
struct Context {
    conditional: bool,
    deferred: bool,
}

pub(super) struct Parsed {
    pub imports: Vec<Import>,
    pub tools: Result<Vec<ToolCall>, &'static str>,
}

pub(super) fn parse(text: &str, limit: usize, tool_limit: usize) -> Result<Parsed, &'static str> {
    let tree = super::parser::parse(text)?;
    let mut tools = Collector::new(text, tool_limit);
    let mut output = Imports {
        text,
        limit,
        items: Vec::new(),
        last_byte: 0,
    };
    let mut cursor = tree.walk();
    let mut ancestors = Vec::<(&str, Context)>::new();
    loop {
        let node = cursor.node();
        let (parent, mut context) = ancestors.last().copied().unwrap_or_default();
        if matches!(parent, "function_definition" | "lambda") && cursor.field_name() == Some("body")
        {
            context.deferred = true;
        }
        tools.visit(node, context.conditional, context.deferred);
        match node.kind() {
            "import_statement" | "import_from_statement" => output.statement(node, context)?,
            "call" if dynamic(node, text) => output.push(node, context, None, None, None)?,
            "if_statement"
            | "for_statement"
            | "while_statement"
            | "try_statement"
            | "match_statement"
            | "conditional_expression"
            | "boolean_operator" => {
                context.conditional = true;
            }
            _ => {}
        }
        if cursor.goto_first_child() {
            if ancestors.len() >= 256 {
                return Err(LIMIT);
            }
            ancestors.push((node.kind(), context));
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Ok(Parsed {
                    imports: output.items,
                    tools: tools.finish(),
                });
            }
            ancestors.pop();
        }
    }
}

fn dynamic(call: Node<'_>, text: &str) -> bool {
    let Some(function) = call.child_by_field_name("function") else {
        return false;
    };
    let is = |node: Node<'_>, name: &str| {
        node.kind() == "identifier" && text.get(node.byte_range()) == Some(name)
    };
    is(function, "__import__")
        || function.kind() == "attribute"
            && function
                .child_by_field_name("object")
                .is_some_and(|n| is(n, "importlib"))
            && function
                .child_by_field_name("attribute")
                .is_some_and(|n| is(n, "import_module"))
}

fn name(text: &str, node: Node<'_>) -> Result<String, &'static str> {
    // Dots may be separated by whitespace and explicit line continuations.
    let value: String = text
        .get(node.byte_range())
        .ok_or(INVALID)?
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '\\')
        .take(257)
        .collect();
    let suffix = value.trim_start_matches('.');
    let level = value.len() - suffix.len();
    if level > 32 || value.len() > 256 || !(python_module(suffix) || level > 0 && suffix.is_empty())
    {
        return Err(UNSUPPORTED);
    }
    Ok(value)
}

struct Imports<'a> {
    text: &'a str,
    limit: usize,
    items: Vec<Import>,
    last_byte: usize,
}

impl Imports<'_> {
    fn statement(&mut self, node: Node<'_>, context: Context) -> Result<(), &'static str> {
        let base = node.child_by_field_name("module_name");
        let from = base.map(|n| name(self.text, n)).transpose()?;
        let mut trailing_comma = false;
        for child in node.children(&mut node.walk()) {
            if child.is_extra() {
                continue;
            }
            trailing_comma = child.kind() == ",";
            if !child.is_named() || Some(child) == base {
                continue;
            }
            let alias = child
                .child_by_field_name("alias")
                .map(|n| name(self.text, n))
                .transpose()?;
            let target = child.child_by_field_name("name").unwrap_or(child);
            let imported = if target.kind() == "wildcard_import" {
                "*".to_owned()
            } else {
                name(self.text, target)?
            };
            if let Some(module) = &from {
                if imported.contains('.') {
                    return Err(UNSUPPORTED);
                }
                self.push(target, context, Some(module.clone()), Some(imported), alias)?;
            } else {
                self.push(target, context, Some(imported), None, alias)?;
            }
        }
        // The grammar also accepts a trailing comma outside parentheses.
        if trailing_comma {
            return Err(INVALID);
        }
        Ok(())
    }

    fn push(
        &mut self,
        node: Node<'_>,
        context: Context,
        module: Option<String>,
        member: Option<String>,
        alias: Option<String>,
    ) -> Result<(), &'static str> {
        if self.items.len() >= self.limit {
            return Err("Too many Python imports to inspect");
        }
        let position = node.start_position();
        let line = position.row + 1;
        // Visit each span only once, even for long comma-separated lists.
        let (start, offset) = match self.items.last() {
            Some(last) if last.line == line => (self.last_byte, last.column),
            _ => (
                node.start_byte()
                    .checked_sub(position.column)
                    .ok_or(INVALID)?,
                1,
            ),
        };
        let span = self.text.get(start..node.start_byte()).ok_or(INVALID)?;
        self.last_byte = node.start_byte();
        self.items.push(Import {
            module,
            member,
            alias,
            line,
            column: offset + span.chars().count(),
            conditional: context.conditional,
            deferred: context.deferred,
            local: vec![],
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str, limit: usize) -> Result<Vec<Import>, &'static str> {
        super::parse(text, limit, 32).map(|p| p.imports)
    }

    #[test]
    fn a_long_run_preserves_later_imports_and_subprocess_context() {
        let text = format!(
            "import subprocess as sp\r\ndef job():\r\n    if condition:\r\n{}        import inner\r\n        sp.run(['encoder'])\r\nimport outer\r\n",
            "        # import ignored 🌏\r\n".repeat(9000)
        );
        let parsed = super::parse(&text, 3, 1).unwrap();
        let imports = parsed.imports;
        assert_eq!(imports.len(), 3);
        assert_eq!(imports[1].module.as_deref(), Some("inner"));
        assert_eq!((imports[1].line, imports[1].column), (9004, 16));
        assert!(imports[1].conditional && imports[1].deferred);
        assert_eq!(imports[2].module.as_deref(), Some("outer"));
        assert_eq!((imports[2].line, imports[2].column), (9006, 8));
        assert!(!imports[2].conditional && !imports[2].deferred);
        let calls = parsed.tools.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].executable.as_deref(), Some("encoder"));
        assert_eq!((calls[0].line, calls[0].column), (9005, 9));
        assert!(calls[0].conditional && calls[0].deferred);
    }

    #[test]
    fn repeated_lookahead_discards_even_a_valid_prefix() {
        let text = format!(
            "import early\n{}import late\n",
            "# comment\n\n".repeat(2000)
        );
        assert_eq!(parse(&text, 2).unwrap_err(), LIMIT);
    }

    #[test]
    fn long_strings_and_ordinary_statements_keep_their_imports() {
        let text = format!(
            "data = \"\"\"{}\n\"\"\"\n{}import late\n",
            "# import ignored\n".repeat(3000),
            "x = 3\n".repeat(9000)
        );
        let imports = parse(&text, 1).unwrap();
        assert_eq!(imports[0].module.as_deref(), Some("late"));
    }

    #[test]
    fn extracts_each_binding_and_skips_comments_strings_and_future_directives() {
        let imports = parse(
            r#"from __future__ import annotations
# import ignored
"""from ignored import x"""
import a.b as c, d
from ..pkg import (
    x as y,  # comment
    z,
)
from . import local
from pkg import *
"#,
            6,
        )
        .unwrap();
        let rows: Vec<_> = imports
            .iter()
            .map(|i| {
                (
                    i.module.as_deref().unwrap(),
                    i.member.as_deref(),
                    i.alias.as_deref(),
                    i.line,
                    i.column,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("a.b", None, Some("c"), 4, 8),
                ("d", None, None, 4, 18),
                ("..pkg", Some("x"), Some("y"), 6, 5),
                ("..pkg", Some("z"), None, 7, 5),
                (".", Some("local"), None, 9, 15),
                ("pkg", Some("*"), None, 10, 17)
            ]
        );
    }

    #[test]
    fn keeps_explicit_line_continuations_and_spaced_dots() {
        let imports = parse("import a . b as k, \\\n    c\r\nfrom . . c import d\n", 3).unwrap();
        assert_eq!(imports[0].module.as_deref(), Some("a.b"));
        assert_eq!(imports[0].alias.as_deref(), Some("k"));
        assert_eq!((imports[1].line, imports[1].column), (2, 5));
        assert_eq!(imports[2].module.as_deref(), Some("..c"));
    }

    #[test]
    fn flags_conditional_and_deferred_scopes_independently() {
        let imports = parse(
            "def load(x=__import__('arg')):
    if x:
        import a
    import b
try:
    import c
except ImportError:
    import d
import e
",
            6,
        )
        .unwrap();
        let flags: Vec<_> = imports
            .iter()
            .map(|i| (i.conditional, i.deferred))
            .collect();
        assert_eq!(
            flags,
            [
                (false, false),
                (true, true),
                (false, true),
                (true, false),
                (true, false),
                (false, false)
            ]
        );
    }

    #[test]
    fn preserves_unicode_columns_without_revealing_dynamic_arguments() {
        let imports = parse(
            "'λ'; import a, b
__import__('private')
importlib . import_module(private)
other.import_module('private')
",
            4,
        )
        .unwrap();
        assert_eq!((imports[0].column, imports[1].column), (13, 16));
        assert_eq!(imports.len(), 4);
        assert!(imports[2..].iter().all(|i| i.module.is_none()));
        assert!(!serde_json::to_string(&imports).unwrap().contains("private"));
    }

    #[test]
    fn rejects_recovered_syntax_unsupported_names_and_excess_work() {
        assert_eq!(
            parse("import a\nfrom secret import (", 2).unwrap_err(),
            INVALID
        );
        assert_eq!(parse("import λ", 1).unwrap_err(), UNSUPPORTED);
        assert_eq!(
            parse("import a, # missing second name\n", 2).unwrap_err(),
            INVALID
        );
        assert!(parse("import a, b", 1).is_err());
        assert!(parse("pass", 0).unwrap().is_empty());
        let nested = format!("{}x{}", "(".repeat(300), ")".repeat(300));
        assert_eq!(parse(&nested, 1).unwrap_err(), LIMIT);
    }
}

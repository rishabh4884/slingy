//! Recognise direct uses of the subprocess API. Only a literal program name
//! can leave this module. Never expand arguments or consult the host's PATH.
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

const BINDING: &str = "The subprocess binding may have changed";
const ARGUMENTS: &str = "Cannot identify a literal executable from this argument list";
const OVERRIDE: &str = "Options may change which program runs";
const WRAPPER: &str = "A shell or wrapper may choose the program at runtime";
const WRAPPERS: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "ksh",
    "csh",
    "tcsh",
    "zsh",
    "fish",
    "cmd",
    "powershell",
    "pwsh",
    "env",
    "sudo",
    "su",
    "doas",
    "xargs",
    "xcrun",
    "nohup",
    "time",
    "timeout",
    "nice",
    "busybox",
];

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ToolCall {
    pub executable: Option<String>,
    pub reason: Option<&'static str>,
    pub line: usize,
    pub column: usize,
    pub conditional: bool,
    pub deferred: bool,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Binding {
    Module,
    Function,
}

fn supported(name: &str) -> bool {
    matches!(
        name,
        "run" | "Popen" | "call" | "check_call" | "check_output"
    )
}

pub(crate) struct Collector<'a> {
    text: &'a str,
    limit: usize,
    bindings: HashMap<&'a str, Binding>,
    shadowed: HashSet<&'a str>,
    wildcard: bool,
    target_end: usize,
    class_end: usize,
    calls: Vec<(&'a str, ToolCall)>,
    last_byte: usize,
}

impl<'a> Collector<'a> {
    pub(crate) fn new(text: &'a str, limit: usize) -> Self {
        Self {
            text,
            limit,
            bindings: HashMap::new(),
            shadowed: HashSet::new(),
            wildcard: false,
            target_end: 0,
            class_end: 0,
            calls: Vec::new(),
            last_byte: 0,
        }
    }

    /// The shared syntax walk visits nodes in source order. Record potential
    /// writes anywhere in the file, even those after a deferred function body.
    pub(crate) fn visit(&mut self, node: Node<'_>, conditional: bool, deferred: bool) {
        if self.calls.len() > self.limit {
            return;
        }
        let target = match node.kind() {
            "import_statement" | "import_from_statement" => {
                self.import(
                    node,
                    conditional || deferred || node.start_byte() < self.class_end,
                );
                return;
            }
            "call" => {
                self.call(node, conditional, deferred);
                return;
            }
            "class_definition" => {
                self.class_end = self.class_end.max(node.end_byte());
                node.child_by_field_name("name")
            }
            "function_definition" | "named_expression" => node.child_by_field_name("name"),
            "assignment"
            | "augmented_assignment"
            | "for_statement"
            | "for_in_clause"
            | "type_alias_statement" => node.child_by_field_name("left"),
            "parameters" | "lambda_parameters" | "as_pattern_target" | "case_pattern"
            | "delete_statement" => Some(node),
            "identifier" if node.start_byte() < self.target_end => {
                self.shadowed.insert(&self.text[node.byte_range()]);
                return;
            }
            _ => return,
        };
        if let Some(target) = target {
            self.target_end = self.target_end.max(target.end_byte());
        }
    }

    fn import(&mut self, node: Node<'_>, uncertain: bool) {
        let base = node.child_by_field_name("module_name");
        let from = base.map(|n| &self.text[n.byte_range()]);
        for child in node.named_children(&mut node.walk()) {
            if child.is_extra() || Some(child) == base {
                continue;
            }
            if child.kind() == "wildcard_import" {
                self.wildcard = true;
                continue;
            }
            let name = child.child_by_field_name("name").unwrap_or(child);
            let name = &self.text[name.byte_range()];
            let alias = child
                .child_by_field_name("alias")
                .map(|n| &self.text[n.byte_range()])
                .unwrap_or_else(|| name.split('.').next().unwrap_or(name).trim());
            let binding = match (from, name) {
                (None, "subprocess") => Binding::Module,
                (Some("subprocess"), name) if supported(name) => Binding::Function,
                _ => {
                    self.shadowed.insert(alias);
                    continue;
                }
            };
            if self.bindings.insert(alias, binding).is_some() || uncertain {
                self.shadowed.insert(alias);
            }
        }
    }

    fn call(&mut self, node: Node<'_>, conditional: bool, deferred: bool) {
        let Some(function) = node.child_by_field_name("function") else {
            return;
        };
        let (alias, expected) = match function.kind() {
            "identifier" => (function, Binding::Function),
            "attribute" => {
                let Some(object) = function.child_by_field_name("object") else {
                    return;
                };
                if object.kind() != "identifier"
                    || !function
                        .child_by_field_name("attribute")
                        .is_some_and(|n| supported(&self.text[n.byte_range()]))
                {
                    return;
                }
                (object, Binding::Module)
            }
            _ => return,
        };
        let alias = &self.text[alias.byte_range()];
        if self.bindings.get(alias) != Some(&expected) {
            return;
        }
        let position = node.start_position();
        let line = position.row + 1;
        let (start, offset) = match self.calls.last() {
            Some((_, last)) if last.line == line => (self.last_byte, last.column),
            _ => (node.start_byte() - position.column, 1),
        };
        self.last_byte = node.start_byte();
        let column = offset + self.text[start..self.last_byte].chars().count();
        let (executable, reason) = match executable(self.text, node) {
            Ok(name) => (Some(name.to_owned()), None),
            Err(reason) => (None, Some(reason)),
        };
        self.calls.push((
            alias,
            ToolCall {
                executable,
                reason,
                line,
                column,
                conditional,
                deferred,
            },
        ));
    }

    pub(crate) fn finish(self) -> Result<Vec<ToolCall>, &'static str> {
        if self.calls.len() > self.limit {
            return Err("Too many subprocess calls to inspect");
        }
        Ok(self
            .calls
            .into_iter()
            .map(|(alias, mut call)| {
                if self.wildcard || self.shadowed.contains(alias) {
                    call.executable = None;
                    call.reason = Some(BINDING);
                }
                call
            })
            .collect())
    }
}

fn executable<'a>(text: &'a str, call: Node<'_>) -> Result<&'a str, &'static str> {
    let args = call.child_by_field_name("arguments").ok_or(ARGUMENTS)?;
    let mut argv = None;
    for arg in args
        .named_children(&mut args.walk())
        .filter(|n| !n.is_extra())
    {
        let value = match arg.kind() {
            "list_splat" | "dictionary_splat" => return Err(OVERRIDE),
            "keyword_argument" => {
                let key = arg.child_by_field_name("name").ok_or(OVERRIDE)?;
                let value = arg.child_by_field_name("value").ok_or(OVERRIDE)?;
                match &text[key.byte_range()] {
                    "args" => value,
                    "shell" if value.kind() != "false" => return Err(WRAPPER),
                    "executable" | "preexec_fn" => return Err(OVERRIDE),
                    // Python can normalise Unicode identifiers to ASCII keywords.
                    other if !other.is_ascii() => return Err(OVERRIDE),
                    _ => continue,
                }
            }
            _ => arg,
        };
        if argv.replace(value).is_some() {
            return Err(OVERRIDE);
        }
    }
    let argv = argv
        .filter(|n| matches!(n.kind(), "list" | "tuple"))
        .ok_or(ARGUMENTS)?;
    let first = argv
        .named_children(&mut argv.walk())
        .find(|n| !n.is_extra())
        .ok_or(ARGUMENTS)?;
    if first.kind() != "string" {
        return Err(ARGUMENTS);
    }
    let literal = &text[first.byte_range()];
    let name = literal
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            literal
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .ok_or(ARGUMENTS)?;
    if name.len() > 128
        || !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    {
        return Err(ARGUMENTS);
    }
    let lower = name.to_ascii_lowercase();
    if WRAPPERS.contains(&lower.strip_suffix(".exe").unwrap_or(&lower)) {
        return Err(WRAPPER);
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tree_sitter::Parser;

    fn collect(text: &str, limit: usize) -> Result<Vec<ToolCall>, &'static str> {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(text, None).unwrap();
        assert!(!tree.root_node().has_error());
        let mut output = Collector::new(text, limit);
        let mut cursor = tree.walk();
        loop {
            let node = cursor.node();
            output.visit(node, false, false);
            if !cursor.goto_first_child() {
                while !cursor.goto_next_sibling() {
                    if !cursor.goto_parent() {
                        return output.finish();
                    }
                }
            }
        }
    }

    #[test]
    fn finds_aliased_module_and_function_calls_only() {
        let calls = collect(
            r#"import os, subprocess as p
from subprocess import (Popen, check_output as capture)
'λ'; p.run(["tool", secret], check=True); p.call(("a-1",))
Popen(args=["c++"], shell=False, env=private)
capture(["git", "private"])
p.check_call([ # comment
    'tool.exe'])
other.run(["ignored"])
run(["ignored"])
p.unknown(["ignored"])
"#,
            5,
        )
        .unwrap();
        let names: Vec<_> = calls
            .iter()
            .map(|call| call.executable.as_deref().unwrap())
            .collect();
        assert_eq!(names, ["tool", "a-1", "c++", "git", "tool.exe"]);
        assert_eq!(
            (calls[0].line, calls[0].column, calls[1].column),
            (3, 6, 43)
        );
        let report = serde_json::to_string(&calls).unwrap();
        assert!(!report.contains("secret"));
        assert!(!report.contains("private"));
    }

    #[test]
    fn keeps_paths_shells_dynamic_arguments_and_overrides_private() {
        let calls = collect(
            r#"from subprocess import run
run(["private"], shell=True)
run(["private"], shell=choice)
run(["private"], executable="other")
run(["private"], **options)
run(["private"], *options)
run(["private"], 1)
run(["private"], args=["ignored"])
run(["/path/private"])
run(["private name"])
run(["private" + extension])
run(['private\x20'])
run("private")
run([f"private{value}"])
run([*private])
run(argv)
run([])
run(["bash", "-c", "private"])
run(["env", "private"])
"#,
            18,
        )
        .unwrap();
        assert_eq!(calls.len(), 18);
        assert!(
            calls
                .iter()
                .all(|call| call.executable.is_none() && call.reason.is_some())
        );
        assert!(!serde_json::to_string(&calls).unwrap().contains("private"));
    }

    #[test]
    fn possible_rebinding_anywhere_keeps_the_executable_unknown() {
        for binding in [
            "p = other",
            "def f(p): pass",
            "def p(): pass",
            "import unrelated as p",
            "from module import *",
            "for p in values: pass",
            "with context as p: pass",
            "p.run = other",
            "del p",
        ] {
            let text =
                format!("import subprocess as p\ndef invoke(): p.run(['hidden'])\n{binding}\n");
            let calls = collect(&text, 1).unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].reason, Some(BINDING), "{binding}");
            assert!(calls[0].executable.is_none());
        }
    }

    #[test]
    fn counts_only_possible_tool_calls_against_the_limit() {
        let source = "import subprocess\nother.run([])\nsubprocess.run(['helper'])";
        assert!(collect(source, 0).is_err());
        assert_eq!(collect(source, 1).unwrap().len(), 1);
        assert!(
            collect("import other as subprocess\nsubprocess.run(['helper'])", 0)
                .unwrap()
                .is_empty()
        );
    }
}

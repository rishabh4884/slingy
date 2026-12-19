//! Passive, single-document reader for Slingy 1.
//!
//! Only the declarations needed for inspection are retained. The result is
//! neither an editable source tree nor an execution plan. In particular, run
//! arguments, private binding labels and settings values stay out of this model.

mod cursor;
#[cfg(test)]
mod tests;

use cursor::{Cursor, Position};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub struct ParseError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

#[derive(Debug)]
pub struct Document {
    pub project: Option<String>,
    pub includes: Vec<Located>,
    pub items: Vec<Item>,
}

/// One-based line and Unicode scalar column of a token, including its opening
/// quote or `@` where applicable. Reference values exclude the leading `@`.
#[derive(Clone, Debug)]
pub struct Located {
    pub value: String,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug)]
pub struct Item {
    pub kind: String,
    pub name: Located,
    pub fields: BTreeMap<String, Vec<Located>>,
}

type Result<T> = std::result::Result<T, ParseError>;
type Fields = BTreeMap<String, Vec<Located>>;
const MAX_TEXT: usize = 16 * 1024 * 1024;
const MAX_INCLUDES: usize = 256;
const MAX_ENTRIES: usize = 100_000;

/// Read one root or module. Composition and reference resolution happen only
/// after the caller has collected the declarations from all included files.
pub fn parse(source: &str, module: bool) -> Result<Document> {
    parse_with_hints(source, module, |_, _| {})
}

/// Pass entry point arguments and settings keys to the inspection engine
/// without adding command lines or settings values to the public document.
pub(crate) enum Hint<'a> {
    Run(&'a str, Option<&'a str>),
    Settings(BTreeSet<String>),
}

pub(crate) fn parse_with_hints(
    source: &str,
    module: bool,
    mut visit: impl FnMut(&str, Hint<'_>),
) -> Result<Document> {
    if source.len() > MAX_TEXT {
        return Err(Position::START.error("definition exceeds 16 MiB"));
    }
    let mut p = Cursor::new(source)?;
    p.expect(if module { "module" } else { "slingy" })?;
    let version = p.pos;
    if p.atom()? != "1" {
        return Err(version.error("unsupported language version, expected 1"));
    }
    let project = if module {
        None
    } else {
        p.expect("project")?;
        Some(p.text()?.value)
    };
    let mut includes = Vec::new();
    while p.take("include")? {
        if includes.len() == MAX_INCLUDES {
            return Err(p.pos.error("too many include directives"));
        }
        includes.push(p.text()?);
    }
    let mut items = Vec::new();
    while !p.done() {
        if items.len() == MAX_ENTRIES {
            return Err(p.pos.error("too many declarations"));
        }
        let item = p.declaration(module, &mut visit)?;
        if item.kind == "recording" && !p.done() {
            return Err(p
                .pos
                .error("recording must come last in the root definition"));
        }
        items.push(item);
    }
    Ok(Document {
        project,
        includes,
        items,
    })
}

impl<'s> Cursor<'s> {
    fn declaration(
        &mut self,
        module: bool,
        visit: &mut impl FnMut(&str, Hint<'_>),
    ) -> Result<Item> {
        let pos = self.pos;
        let kind = self.atom()?;
        let required: &[&str] = match kind {
            "target" => &["os", "arch"],
            "runtime" => &["using", "version"],
            "packages" => &["using", "into", "from"],
            "tool" => &["using", "from", "version"],
            "input" => &["from", "expose as"],
            "hardware" => &["requires"],
            "task" => &["run"],
            "check" => &["for", "expect", "timeout"],
            "service" => &["using", "version", "storage", "port", "ready within"],
            "secret" => &["from private", "expose as"],
            "settings" => &[],
            "recording" if !module => &["status", "reason"],
            "recording" => return Err(pos.error("recording belongs in the root definition")),
            "selection" | "pin" => {
                return Err(pos.error("generated selections and pins are not supported yet"));
            }
            "include" => return Err(pos.error("place includes before declarations")),
            _ => return Err(pos.error("unknown declaration kind")),
        };
        let name = self.name(false)?;
        if kind == "recording" && name.value != "current" {
            return Err(pos.error("expected 'recording current'"));
        }
        self.expect("{")?;
        let mut fields = Fields::new();
        if kind == "settings" {
            visit(&name.value, Hint::Settings(self.settings()?));
        } else {
            while !self.take("}")? {
                if self.done() {
                    return Err(self.pos.error("missing '}' at end of declaration"));
                }
                let at = self.pos;
                let (key, values) =
                    self.field(kind, |arg, next| visit(&name.value, Hint::Run(arg, next)))?;
                if fields.contains_key(key)
                    || (key == "from" && fields.contains_key("from private"))
                    || (key == "from private" && fields.contains_key("from"))
                {
                    return Err(at.error(format!("duplicate '{key}' field")));
                }
                fields.insert(key.to_owned(), values);
            }
        }
        for key in required {
            if !fields.contains_key(*key)
                && !(*key == "from" && fields.contains_key("from private"))
            {
                return Err(pos.error(format!("missing '{key}' in {kind} declaration")));
            }
        }
        if kind == "recording"
            && (fields["status"][0].value == "partial") != fields.contains_key("outdated")
        {
            return Err(pos.error("list 'outdated' references for partial recordings only"));
        }
        Ok(Item {
            kind: kind.to_owned(),
            name,
            fields,
        })
    }

    fn field(
        &mut self,
        kind: &str,
        mut run: impl FnMut(&str, Option<&str>),
    ) -> Result<(&'s str, Vec<Located>)> {
        let start = self.pos;
        let mut key = self.atom()?;
        let values = match (kind, key) {
            ("target", "os" | "arch" | "abi")
            | ("runtime" | "tool" | "service", "using" | "version")
            | ("packages", "using" | "from")
            | ("tool", "from" | "requires")
            | ("hardware", "requires")
            | ("recording", "reason") => vec![self.text()?],
            ("packages", "locked") => {
                self.expect("by")?;
                key = "locked by";
                vec![self.text()?]
            }
            ("input" | "secret", "from") => {
                if self.take("private")? {
                    key = "from private";
                    let at = self.pos;
                    self.text()?;
                    vec![at.locate(String::new())]
                } else if kind == "input" {
                    vec![self.text()?]
                } else {
                    return Err(self.pos.error("a secret requires a private binding"));
                }
            }
            ("input" | "secret", "expose") => {
                self.expect("as")?;
                key = "expose as";
                vec![self.text()?]
            }
            ("input", "access") => {
                let access = self.text()?;
                if access.value != "read" {
                    return Err(start.error("only 'read' access is supported for inputs"));
                }
                vec![access]
            }
            ("task", "using" | "connecting" | "requesting" | "requires" | "prefers")
            | ("recording", "outdated") => self.refs(",")?,
            ("task", "reading") => self.refs("or")?,
            ("task", "configured") => {
                self.expect("by")?;
                key = "configured by";
                vec![self.name(true)?]
            }
            ("task", "run") => {
                let executable = self.name(true)?;
                if self.quoted() {
                    let first = self.string()?;
                    let second = self.quoted().then(|| self.string()).transpose()?;
                    run(&first.value, second.as_ref().map(|s| s.value.as_str()));
                }
                while self.quoted() {
                    self.string()?;
                }
                vec![executable]
            }
            ("tool", "runtime") | ("packages", "into") | ("check", "for" | "with") => {
                vec![self.name(true)?]
            }
            ("check", "expect") => vec![self.assertions()?],
            ("check", "timeout") => vec![self.duration()?],
            ("service", "storage") => {
                let at = self.pos;
                let mode = self.atom()?;
                if !matches!(mode, "private" | "temporary") {
                    return Err(at.error("expected 'private' or 'temporary' storage"));
                }
                vec![at.locate(mode)]
            }
            ("service", "port") => {
                let at = self.pos;
                self.expect("auto")?;
                vec![at.locate("auto")]
            }
            ("service", "ready") => {
                self.expect("within")?;
                key = "ready within";
                vec![self.duration()?]
            }
            ("recording", "status") => {
                let status = self.text()?;
                if !matches!(status.value.as_str(), "partial" | "stale") {
                    return Err(start.error("expected a partial or stale recording"));
                }
                vec![status]
            }
            ("recording", "last-recorded-commit") => {
                let id = self.text()?;
                if !matches!(id.value.len(), 40 | 64)
                    || !id.value.bytes().all(|c| c.is_ascii_hexdigit())
                {
                    return Err(start.error("expected a full hexadecimal commit ID"));
                }
                vec![id]
            }
            _ => return Err(start.error(format!("unknown field in {kind} declaration"))),
        };
        Ok((key, values))
    }

    fn refs(&mut self, separator: &str) -> Result<Vec<Located>> {
        let mut values = Vec::new();
        loop {
            values.push(self.name(true)?);
            if !self.take(separator)? {
                return Ok(values);
            }
        }
    }

    fn settings(&mut self) -> Result<BTreeSet<String>> {
        let mut keys = BTreeSet::new();
        while !self.take("}")? {
            if self.done() {
                return Err(self.pos.error("missing '}' at end of settings"));
            }
            let pos = self.pos;
            let key = self.text()?;
            if !keys.insert(key.value) {
                return Err(pos.error("duplicate setting"));
            }
            if keys.len() > MAX_ENTRIES {
                return Err(pos.error("too many settings"));
            }
            self.expect("=")?;
            if self.quoted() {
                self.string()?;
            } else if !self.take("true")? && !self.take("false")? {
                self.number()?;
            }
        }
        Ok(keys)
    }

    fn assertions(&mut self) -> Result<Located> {
        let pos = self.pos;
        let kind = self.atom()?;
        if !matches!(kind, "video" | "http" | "metric") {
            return Err(pos.error("unsupported check kind"));
        }
        self.text()?;
        self.expect("{")?;
        let mut seen = BTreeSet::new();
        while !self.take("}")? {
            if self.done() {
                return Err(self.pos.error("missing '}' at end of assertions"));
            }
            let at = self.pos;
            let assertion = self.atom()?;
            if !seen.insert(assertion) {
                return Err(at.error("duplicate assertion"));
            }
            match (kind, assertion) {
                ("video", "codec") => {
                    self.text()?;
                }
                ("video", "resolution") => {
                    self.positive()?;
                    self.expect("x")?;
                    self.positive()?;
                }
                ("video", "duration") => {
                    self.duration()?;
                    if self.take("within")? {
                        self.duration()?;
                    }
                }
                ("http", "status") => {
                    if !(100..=599).contains(&self.positive()?) {
                        return Err(at.error("HTTP status must be between 100 and 599"));
                    }
                }
                ("http", "response") => {
                    self.expect("within")?;
                    self.duration()?;
                }
                ("metric", "minimum" | "maximum") => self.number()?,
                _ => return Err(at.error(format!("unknown assertion for {kind}"))),
            }
        }
        if seen.is_empty() {
            return Err(pos.error("expected at least one assertion"));
        }
        Ok(pos.locate(kind))
    }
}

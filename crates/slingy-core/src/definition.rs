//! Passive, single-document reader for Slingy 1.
//!
//! Only the declarations needed for inspection are retained. The result is
//! neither an editable source tree nor an execution plan. In particular, run
//! arguments, private binding labels and settings values stay out of this model.

mod cursor;
#[cfg(test)]
mod tests;

use cursor::{Cursor, Position};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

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

/// Pass private details to the inspection engine without adding command
/// lines, settings or assertion values to the public document.
pub(crate) enum Hint<'a> {
    Run(&'a str, Option<&'a str>),
    Settings(BTreeSet<String>),
    Check(Expectation),
}

pub(crate) struct Expectation {
    pub subject: String,
    pub assertions: Assertions,
}

impl std::fmt::Debug for Expectation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Expectation [private]")
    }
}

pub(crate) enum Assertions {
    Video {
        codec: Option<String>,
        resolution: Option<(u64, u64)>,
        /// Expected length and allowed deviation, both in milliseconds.
        duration: Option<(u64, u64)>,
    },
    Http {
        status: Option<u16>,
        response_ms: Option<u64>,
    },
    Metric {
        minimum: Option<String>,
        maximum: Option<String>,
    },
}

pub(crate) fn milliseconds(value: &str) -> Option<u64> {
    cursor::parse_duration(value).ok()
}

pub(crate) fn valid_decimal(value: &str) -> bool {
    cursor::decimal(value).is_ok()
}

/// Both bounds and measured values follow the same decimal grammar. After
/// trimming trailing zeroes the fractional digits compare lexicographically,
/// even for a difference much smaller than floating point can represent.
pub(crate) fn compare_decimal(left: &str, right: &str) -> Option<Ordering> {
    let (a_neg, a, a_frac) = cursor::decimal(left).ok()?;
    let (b_neg, b, b_frac) = cursor::decimal(right).ok()?;
    Some(match (a_neg, b_neg) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => (a, a_frac).cmp(&(b, b_frac)),
        (true, true) => (b, b_frac).cmp(&(a, a_frac)),
    })
}

pub(crate) fn parse_with_hints(
    source: &str,
    module: bool,
    visit: impl FnMut(&str, Hint<'_>),
) -> Result<Document> {
    parse_indexed(source, module, visit, None)
}

/// Optional byte ranges for the source reader. Ordinary analysis discards
/// source text and never needs to retain a parallel index.
#[derive(Default)]
pub(crate) struct SourceIndex {
    pub module: Option<Range<usize>>,
    pub includes: Vec<(Range<usize>, String)>,
    pub declarations: BTreeMap<String, Range<usize>>,
}

pub(crate) fn parse_indexed(
    source: &str,
    module: bool,
    mut visit: impl FnMut(&str, Hint<'_>),
    mut index: Option<&mut SourceIndex>,
) -> Result<Document> {
    if source.len() > MAX_TEXT {
        return Err(Position::START.error("definition exceeds 16 MiB"));
    }
    let mut p = Cursor::new(source)?;
    let header = source.len() - p.remaining();
    p.expect(if module { "module" } else { "slingy" })?;
    let version = p.pos;
    if p.atom()? != "1" {
        return Err(version.error("unsupported language version, expected 1"));
    }
    let project = if module {
        if let Some(index) = &mut index {
            index.module = Some(header..source.len() - p.after_token);
        }
        None
    } else {
        p.expect("project")?;
        Some(p.text()?.value)
    };
    let mut includes = Vec::new();
    loop {
        let start = source.len() - p.remaining();
        if !p.take("include")? {
            break;
        }
        if includes.len() == MAX_INCLUDES {
            return Err(p.pos.error("too many include directives"));
        }
        let path = p.text()?;
        if let Some(index) = &mut index {
            index
                .includes
                .push((start..source.len() - p.after_token, path.value.clone()));
        }
        includes.push(path);
    }
    let mut items = Vec::new();
    while !p.done() {
        if items.len() == MAX_ENTRIES {
            return Err(p.pos.error("too many declarations"));
        }
        let start = source.len() - p.remaining();
        let item = p.declaration(module, &mut visit)?;
        if let Some(index) = &mut index {
            index
                .declarations
                .insert(item.name.value.clone(), start..source.len() - p.after_token);
        }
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
                let (key, values) = self.field(kind, |hint| visit(&name.value, hint))?;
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
        mut visit: impl FnMut(Hint<'_>),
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
                    visit(Hint::Run(
                        &first.value,
                        second.as_ref().map(|s| s.value.as_str()),
                    ));
                }
                while self.quoted() {
                    self.string()?;
                }
                vec![executable]
            }
            ("tool", "runtime") | ("packages", "into") | ("check", "for" | "with") => {
                vec![self.name(true)?]
            }
            ("check", "expect") => {
                let (kind, check) = self.assertions()?;
                visit(Hint::Check(check));
                vec![kind]
            }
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

    fn assertions(&mut self) -> Result<(Located, Expectation)> {
        let pos = self.pos;
        let kind = self.atom()?;
        let mut assertions = match kind {
            "video" => Assertions::Video {
                codec: None,
                resolution: None,
                duration: None,
            },
            "http" => Assertions::Http {
                status: None,
                response_ms: None,
            },
            "metric" => Assertions::Metric {
                minimum: None,
                maximum: None,
            },
            _ => return Err(pos.error("unsupported check kind")),
        };
        let subject = self.text()?.value;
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
            match (&mut assertions, assertion) {
                (Assertions::Video { codec, .. }, "codec") => {
                    *codec = Some(self.text()?.value);
                }
                (Assertions::Video { resolution, .. }, "resolution") => {
                    let width = self.positive()?;
                    self.expect("x")?;
                    *resolution = Some((width, self.positive()?));
                }
                (Assertions::Video { duration, .. }, "duration") => {
                    let length = self.duration_ms()?;
                    let tolerance = if self.take("within")? {
                        self.duration_ms()?
                    } else {
                        0
                    };
                    *duration = Some((length, tolerance));
                }
                (Assertions::Http { status, .. }, "status") => {
                    let code = self.positive()?;
                    if !(100..=599).contains(&code) {
                        return Err(at.error("HTTP status must be between 100 and 599"));
                    }
                    *status = Some(code as u16);
                }
                (Assertions::Http { response_ms, .. }, "response") => {
                    self.expect("within")?;
                    *response_ms = Some(self.duration_ms()?);
                }
                (Assertions::Metric { minimum, maximum }, "minimum" | "maximum") => {
                    let number = self.number()?.to_owned();
                    if assertion == "minimum" {
                        *minimum = Some(number);
                    } else {
                        *maximum = Some(number);
                    }
                    if let (Some(low), Some(high)) = (minimum, maximum)
                        && compare_decimal(low, high) == Some(Ordering::Greater)
                    {
                        return Err(at.error("metric minimum exceeds maximum"));
                    }
                }
                _ => return Err(at.error(format!("unknown assertion for {kind}"))),
            }
        }
        if seen.is_empty() {
            return Err(pos.error("expected at least one assertion"));
        }
        Ok((
            pos.locate(kind),
            Expectation {
                subject,
                assertions,
            },
        ))
    }
}

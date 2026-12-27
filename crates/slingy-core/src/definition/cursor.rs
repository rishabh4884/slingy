use super::{Located, MAX_ENTRIES, ParseError, Result};

const MAX_UNSIGNED: u64 = 9_007_199_254_740_991;
const MAX_LITERAL: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Position {
    line: usize,
    column: usize,
}

impl Position {
    pub const START: Self = Self { line: 1, column: 1 };

    pub fn error(self, message: impl Into<String>) -> ParseError {
        ParseError {
            line: self.line,
            column: self.column,
            message: message.into(),
        }
    }

    pub fn locate(self, value: impl Into<String>) -> Located {
        Located {
            line: self.line,
            column: self.column,
            value: value.into(),
        }
    }
}

/// A single forward pass. Keep the remaining input borrowed, without allocating
/// a second copy of every token. The grammar has no recursive productions.
pub(super) struct Cursor<'s> {
    rest: &'s str,
    // Bytes left immediately after the last token, before skipping trivia.
    pub after_token: usize,
    pub pos: Position,
    references: usize,
}

fn boundary(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b'#' | b'{' | b'}' | b',' | b'='
    )
}

fn unsigned(s: &str) -> Option<u64> {
    if s.len() > 1 && s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|n| *n <= MAX_UNSIGNED)
}

pub(super) fn parse_duration(value: &str) -> std::result::Result<u64, &'static str> {
    let (number, unit) = value.split_at(value.bytes().take_while(u8::is_ascii_digit).count());
    let factor = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        _ => return Err("expected a duration in ms, s or m"),
    };
    unsigned(number)
        .and_then(|n| n.checked_mul(factor))
        .filter(|ms| (1..=MAX_UNSIGNED).contains(ms))
        .ok_or("expected a positive duration within range")
}

pub(super) fn decimal(literal: &str) -> std::result::Result<(bool, u64, &str), &'static str> {
    const INVALID: &str = "expected an integer or decimal number";
    if literal.len() > MAX_LITERAL {
        return Err("number literal exceeds 64 KiB");
    }
    let value = literal.strip_prefix('-').unwrap_or(literal);
    let (integer, fraction) = match value.split_once('.') {
        None => (value, ""),
        Some((i, f)) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
            (i, f.trim_end_matches('0'))
        }
        _ => return Err(INVALID),
    };
    let whole = unsigned(integer).ok_or(INVALID)?;
    let negative = literal.starts_with('-') && (whole != 0 || !fraction.is_empty());
    Ok((negative, whole, fraction))
}

impl<'s> Cursor<'s> {
    pub fn new(source: &'s str) -> Result<Self> {
        let mut cursor = Self {
            rest: source,
            after_token: source.len(),
            pos: Position::START,
            references: 0,
        };
        cursor.skip_trivia()?;
        Ok(cursor)
    }

    pub fn remaining(&self) -> usize {
        self.rest.len()
    }

    pub fn done(&self) -> bool {
        self.rest.is_empty()
    }

    fn skip_trivia(&mut self) -> Result<()> {
        while let Some(first) = self.rest.as_bytes().first() {
            match first {
                b' ' | b'\t' => {
                    self.rest = &self.rest[1..];
                    self.pos.column += 1;
                }
                b'#' => {
                    let len = self.rest.find(['\r', '\n']).unwrap_or(self.rest.len());
                    self.pos.column += self.rest[..len].chars().count();
                    self.rest = &self.rest[len..];
                }
                b'\r' | b'\n' => {
                    self.rest = self
                        .rest
                        .strip_prefix("\r\n")
                        .or_else(|| self.rest.strip_prefix('\n'))
                        .ok_or_else(|| self.pos.error("expected LF or CRLF line ending"))?;
                    self.pos.line += 1;
                    self.pos.column = 1;
                }
                _ => break,
            }
        }
        Ok(())
    }

    fn advance(&mut self, bytes: usize) -> Result<()> {
        self.pos.column += self.rest[..bytes].chars().count();
        self.rest = &self.rest[bytes..];
        self.after_token = self.rest.len();
        self.skip_trivia()
    }

    /// Match a grammar keyword or a punctuation token, never a prefix of a word.
    pub fn take(&mut self, word: &str) -> Result<bool> {
        if let Some(rest) = self.rest.strip_prefix(word)
            && (boundary(word.as_bytes()[0]) || rest.bytes().next().is_none_or(boundary))
        {
            self.advance(word.len())?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn expect(&mut self, word: &str) -> Result<()> {
        if !self.take(word)? {
            return Err(self.pos.error(format!("expected '{word}'")));
        }
        Ok(())
    }

    pub fn atom(&mut self) -> Result<&'s str> {
        let end = self
            .rest
            .bytes()
            .position(boundary)
            .unwrap_or(self.rest.len());
        if end == 0 || self.quoted() {
            return Err(self.pos.error("expected a word"));
        }
        let word = &self.rest[..end];
        self.advance(end)?;
        Ok(word)
    }

    pub fn name(&mut self, reference: bool) -> Result<Located> {
        let pos = self.pos;
        if reference && !self.rest.starts_with('@') {
            return Err(pos.error("expected a reference, prefix the name with '@'"));
        }
        let token = self.atom()?;
        let name = if reference {
            self.references += 1;
            if self.references > MAX_ENTRIES {
                return Err(pos.error("too many references"));
            }
            &token[1..]
        } else {
            token
        };
        if !(1..=64).contains(&name.len())
            || !name.as_bytes()[0].is_ascii_lowercase()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            return Err(pos.error("expected a lowercase name matching [a-z][a-z0-9_-]{0,63}"));
        }
        Ok(pos.locate(name))
    }

    pub fn quoted(&self) -> bool {
        self.rest.starts_with('"')
    }

    pub fn string(&mut self) -> Result<Located> {
        if !self.quoted() {
            return Err(self.pos.error("expected a quoted string"));
        }
        let pos = self.pos;
        // Limit the decoder itself. A single unterminated string must not
        // allocate a scratch buffer the size of the entire document.
        let bytes = self.rest.as_bytes();
        let window = &bytes[..MAX_LITERAL.min(bytes.len())];
        let mut stream = serde_json::Deserializer::from_slice(window).into_iter::<String>();
        let value = match stream.next() {
            Some(Ok(value)) => value,
            Some(Err(e)) if e.is_eof() && bytes.len() > MAX_LITERAL => {
                return Err(pos.error("string literal exceeds 64 KiB"));
            }
            _ => return Err(pos.error("invalid or unterminated JSON string")),
        };
        let end = stream.byte_offset();
        if value.contains('\0') {
            return Err(pos.error("string cannot contain NUL"));
        }
        if self.rest[end..]
            .bytes()
            .next()
            .is_some_and(|b| !boundary(b))
        {
            return Err(pos.error("expected a separator after string"));
        }
        self.advance(end)?;
        Ok(pos.locate(value))
    }

    pub fn text(&mut self) -> Result<Located> {
        let pos = self.pos;
        let text = self.string()?;
        if text.value.trim().is_empty() {
            return Err(pos.error("expected a nonempty string"));
        }
        Ok(text)
    }

    pub fn positive(&mut self) -> Result<u64> {
        let pos = self.pos;
        unsigned(self.atom()?)
            .filter(|v| *v > 0)
            .ok_or_else(|| pos.error("expected a positive integer up to 9007199254740991"))
    }

    pub fn number(&mut self) -> Result<&'s str> {
        let pos = self.pos;
        let literal = self.atom()?;
        decimal(literal).map_err(|e| pos.error(e))?;
        Ok(literal)
    }

    pub fn duration(&mut self) -> Result<Located> {
        let pos = self.pos;
        let value = self.atom()?;
        parse_duration(value).map_err(|e| pos.error(e))?;
        Ok(pos.locate(value))
    }

    pub fn duration_ms(&mut self) -> Result<u64> {
        let pos = self.pos;
        parse_duration(self.atom()?).map_err(|e| pos.error(e))
    }
}

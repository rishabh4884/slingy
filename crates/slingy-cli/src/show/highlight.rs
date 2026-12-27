//! Source display stays useful during editing, even with unfinished syntax.
//! Only the colour sequences chosen here can reach the terminal unescaped.
use std::fmt;
use std::io::{self, Write};

pub(super) const DECLARATION: &str = "\x1b[1;36m";
pub(super) const FIELD: &str = "\x1b[36m";
pub(super) const REFERENCE: &str = "\x1b[1;35m";
const STRING: &str = "\x1b[32m";
const LITERAL: &str = "\x1b[33m";
const COMMENT: &str = "\x1b[2m";
pub(super) const RESET: &str = "\x1b[0m";

// Write runs of ordinary text intact, with no second document-sized buffer.
struct DisplayText<'a> {
    text: &'a str,
    multiline: bool,
}

impl fmt::Display for DisplayText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut start = 0;
        for (i, ch) in self.text.char_indices() {
            if self.multiline && matches!(ch, '\n' | '\t') {
                continue;
            }
            if !hidden(ch) && (self.multiline || ch != '\\') {
                continue;
            }
            f.write_str(&self.text[start..i])?;
            start = i + ch.len_utf8();
            if self.multiline && ch == '\r' && self.text[start..].starts_with('\n') {
                continue;
            }
            write!(f, "{}", ch.escape_default())?;
        }
        f.write_str(&self.text[start..])
    }
}

// Control bytes, bidi overrides, line separators and invisible formatting
// characters can change the apparent order or boundaries of tokens.
fn hidden(ch: char) -> bool {
    ch.is_control()
        || (ch != ' ' && ch.is_whitespace())
        || matches!(ch,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
            | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e007f}'
        )
}

pub(super) fn visible(text: &str) -> String {
    DisplayText {
        text,
        multiline: false,
    }
    .to_string()
}

fn style(word: &str) -> &'static str {
    match word {
        "slingy" | "module" | "project" | "include" | "target" | "runtime" | "packages"
        | "tool" | "service" | "input" | "secret" | "settings" | "hardware" | "task" | "check"
        | "recording" => DECLARATION,
        "os" | "arch" | "abi" | "using" | "version" | "into" | "from" | "locked" | "by" => FIELD,
        "requires" | "storage" | "port" | "ready" | "within" | "expose" | "as" | "access" => FIELD,
        "run" | "connecting" | "requesting" | "configured" | "reading" | "or" | "prefers" => FIELD,
        "for" | "with" | "expect" | "timeout" | "video" | "http" | "metric" => FIELD,
        "codec" | "resolution" | "duration" | "status" | "response" | "minimum" | "maximum" => {
            FIELD
        }
        "reason" | "outdated" | "last-recorded-commit" => FIELD,
        "true" | "false" | "private" | "temporary" | "auto" | "partial" | "stale" => LITERAL,
        _ if word.starts_with('@') => REFERENCE,
        _ if numeric(word) => LITERAL,
        _ => "",
    }
}

// Colour numbers and durations by shape. Range checks belong to validation.
fn numeric(word: &str) -> bool {
    fn digits(s: &str) -> bool {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
    }
    if !word.starts_with('-') && !word.as_bytes()[0].is_ascii_digit() {
        return false;
    }
    if let Some(duration) = word
        .strip_suffix("ms")
        .or_else(|| word.strip_suffix(['s', 'm']))
    {
        return digits(duration);
    }
    let number = word.strip_prefix('-').unwrap_or(word);
    match number.split_once('.') {
        Some((integer, fraction)) => digits(integer) && digits(fraction),
        None => digits(number),
    }
}

fn quoted_len(text: &str) -> usize {
    let mut escaped = false;
    for (i, byte) in text.bytes().enumerate().skip(1) {
        match byte {
            b'\n' | b'\r' => return i,
            b'"' if !escaped => return i + 1,
            _ => escaped = byte == b'\\' && !escaped,
        }
    }
    text.len()
}

fn token(text: &str) -> (&'static str, usize) {
    fn separator(b: u8) -> bool {
        matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b',' | b'=')
    }

    match text.as_bytes()[0] {
        b'#' => (COMMENT, text.find(['\r', '\n']).unwrap_or(text.len())),
        b'"' => (STRING, quoted_len(text)),
        b if separator(b) => ("", text.bytes().take_while(|b| separator(*b)).count()),
        _ => {
            let len = text
                .bytes()
                .position(|b| separator(b) || b == b'#')
                .unwrap_or(text.len());
            (style(&text[..len]), len)
        }
    }
}

pub(super) fn source(out: &mut dyn Write, mut text: &str, color: bool) -> io::Result<()> {
    while !text.is_empty() {
        let (style, len) = if color { token(text) } else { ("", text.len()) };
        let (part, rest) = text.split_at(len);
        let display = DisplayText {
            text: part,
            multiline: true,
        };
        let reset = if style.is_empty() { "" } else { RESET };
        write!(out, "{style}{display}{reset}")?;
        text = rest;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(text: &str, color: bool) -> String {
        let mut out = Vec::new();
        source(&mut out, text, color).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn uncolor(mut text: String) -> String {
        for style in [
            DECLARATION,
            FIELD,
            REFERENCE,
            STRING,
            LITERAL,
            COMMENT,
            RESET,
        ] {
            text = text.replace(style, "");
        }
        text
    }

    #[test]
    fn quoted_syntax_and_comments_keep_their_spelling() {
        let input = r##"task test { run @py "say \"#hello\" @fake" "x\\" }# "@ignored"
check score { for @test expect metric "値" { minimum -3.5 } timeout 22ms }"##;
        let colored = render(input, true);
        assert!(colored.contains(&format!("{DECLARATION}task{RESET}")));
        assert!(colored.contains(&format!("{FIELD}run{RESET} {REFERENCE}@py{RESET}")));
        assert!(colored.contains(&format!(r##"{STRING}"say \"#hello\" @fake"{RESET}"##)));
        assert!(colored.contains(&format!(r##"{COMMENT}# "@ignored"{RESET}"##)));
        assert_eq!(colored.matches(REFERENCE).count(), 2);
        for literal in ["-3.5", "22ms"] {
            assert!(colored.contains(&format!("{LITERAL}{literal}{RESET}")));
        }
        assert_eq!(uncolor(colored), input);
        assert_eq!(render(input, false), input);
    }

    #[test]
    fn unfinished_strings_stop_at_the_line_boundary() {
        let text = "project \"まだ\\\r\n\ttask demo { run @py # 続き";
        let colored = render(text, true);
        assert!(colored.contains(&format!("\n\t{DECLARATION}task{RESET}")));
        assert_eq!(uncolor(colored), text.replace("\r\n", "\n"));
        assert_eq!(render("", true), "");
    }

    #[test]
    fn controls_cannot_move_the_cursor_or_hide_the_next_token() {
        let input = "# \x1b]0;hi\x07\r!\t\u{9b}A\u{202e}abc\u{2066}\u{200b}\u{2028}\n";
        let expected =
            "# \\u{1b}]0;hi\\u{7}\\r!\t\\u{9b}A\\u{202e}abc\\u{2066}\\u{200b}\\u{2028}\n";
        assert_eq!(render(input, false), expected);
        assert_eq!(uncolor(render(input, true)), expected);
        assert_eq!(visible("é/\n\t\\n\u{feff}"), r"é/\n\t\\n\u{feff}");
    }
}

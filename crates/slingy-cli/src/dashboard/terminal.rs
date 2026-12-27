//! Stay in canonical mode. Never leave a terminal in raw mode, even on an
//! interrupt. Use the same foreground checks as the approval prompts.
use crate::consent;
use rustix::io::ioctl_fionread;
use rustix::termios::{QueueSelector, tcflush, tcgetwinsize};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;

fn size() -> (usize, usize) {
    let size = tcgetwinsize(io::stdout()).ok();
    let dim = |v: Option<u16>, fallback| v.filter(|&n| n > 0).map(usize::from).unwrap_or(fallback);
    (
        dim(size.map(|s| s.ws_col), 80).clamp(32, 100),
        dim(size.map(|s| s.ws_row), 24).clamp(10, 80),
    )
}

pub(super) fn check() -> io::Result<()> {
    consent::display(|_| Ok(()))
}

// Reject pasted batches and incomplete or oversized lines. Navigation
// cannot supply an approval response to a subsequent foreground command.
pub(super) fn ask(title: &str, body: &str, prompt: &str) -> io::Result<Option<String>> {
    let mut input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    consent::display(|term| {
        let color = std::env::var_os("NO_COLOR").is_none_or(|s| s.is_empty())
            && std::env::var_os("TERM").is_some_and(|s| s != "dumb");
        let (accent, reset) = if color {
            ("\x1b[1;36m", "\x1b[0m")
        } else {
            ("", "")
        };
        let width = size().0.saturating_sub(2).min(76);
        writeln!(term, "\n{accent}  Slingy   /   {title}{reset}")?;
        writeln!(term, "  {}", "─".repeat(width))?;
        writeln!(term, "{body}")?;
        term.flush()?;
        tcflush(&input, QueueSelector::IFlush)?;
        write!(term, "  {accent}{prompt}{reset} > ")
    })?;
    let mut buf = [0u8; 64];
    let n = input.read(&mut buf)?;
    check()?;
    if n == 0 {
        return Ok(None);
    }
    if n == buf.len()
        || buf[n - 1] != b'\n'
        || ioctl_fionread(&input)? != 0
        || !buf[..n - 1].iter().all(u8::is_ascii_graphic)
    {
        return Ok(Some("!".into()));
    }
    Ok(Some(String::from_utf8_lossy(&buf[..n - 1]).into_owned()))
}

// A command can emit a large manifest or a whole source file. Bound the
// displayed excerpt, including diagnostics, without interrupting an action.
#[derive(Default)]
pub(super) struct Capture {
    bytes: Vec<u8>,
    clipped: bool,
}

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(64 * 1024 - self.bytes.len());
        self.bytes.extend_from_slice(&bytes[..n]);
        self.clipped |= n < bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Capture {
    pub(super) fn text(&self, tree: bool) -> String {
        let mut result = String::new();
        let mut text = String::from_utf8_lossy(&self.bytes).into_owned();
        // Drop the tree renderer's fixed colour codes before wrapping.
        if tree {
            for code in ["\x1b[1;36m", "\x1b[36m", "\x1b[1;35m", "\x1b[0m"] {
                text = text.replace(code, "");
            }
        }
        for c in text.chars() {
            match c {
                ' '..='~' | '\n' | '·' | '─' | '├' | '│' | '└' | '→' | '–' => {
                    result.push(c)
                }
                '\t' => result.push_str("    "),
                _ => result.extend(c.escape_default()),
            }
        }
        if self.clipped {
            result.push_str("\n[View limited to 64 KiB. Use the CLI for the full result.]");
        }
        result
    }
}

// Prefix every line of command output, including blank lines. Raw text
// and diagnostics cannot produce terminal control sequences or key prompts.
pub(super) fn pages(title: &str, text: &str) -> io::Result<bool> {
    let (width, height) = size();
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut row = String::from("  │ ");
        for (i, ch) in line.chars().enumerate() {
            if i > 0 && i % (width - 5) == 0 {
                lines.push(row);
                row = String::from("  │ ");
            }
            row.push(ch);
        }
        lines.push(row);
    }
    let rows = height - 7;
    let last = lines.len().saturating_sub(1) / rows;
    let mut page = 0;
    loop {
        let start = rows * page;
        let mut body = lines[start..lines.len().min(start + rows)].join("\n");
        if last > 0 {
            body.push_str(&format!(
                "\n\n  Page {} of {}    [n] Next   [p] Previous",
                page + 1,
                last + 1
            ));
        }
        body.push_str("\n  [b] Back   [q] Quit");
        match ask(title, &body, "View")?.as_deref() {
            None | Some("q") => return Ok(false),
            Some("n" | "") if page < last => page += 1,
            Some("p") if page > 0 => page -= 1,
            Some("b" | "") => return Ok(true),
            _ => {}
        }
    }
}

//! Bound the Python grammar's work without returning partial syntax trees.
use std::ops::ControlFlow;
use tree_sitter::{ParseOptions, Parser, Tree};

pub(super) const LIMIT: &str = "Python syntax exceeds the inspection budget";
pub(super) const INVALID: &str = "Could not parse Python source";
const WINDOW: usize = 1024;

// The Python scanner may look ahead to the end of a comment block for
// indentation at every line. That work happens between parser checkpoints.
// Charge even repeated requests for the same source bytes. The allowance
// includes short files, lookahead across windows and ordinary backtracking.
struct Windows<'a> {
    text: &'a str,
    remaining: usize,
    exhausted: bool,
}

impl<'a> Windows<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            remaining: 1024 * 1024 + 32 * text.len(),
            exhausted: false,
        }
    }

    fn read(&mut self, start: usize) -> &'a [u8] {
        if start >= self.text.len() || self.exhausted {
            return &[];
        }
        // Keep complete UTF-8 characters together, including the last one
        // before a budget stop. Never return part of an oversized window.
        let end = self.text.floor_char_boundary(start + WINDOW);
        let Some(left) = self.remaining.checked_sub(end - start) else {
            self.exhausted = true;
            return &[];
        };
        self.remaining = left;
        &self.text.as_bytes()[start..end]
    }
}

// A run of equally indented, whole-line comments only needs its first
// token for indentation. Preserve that line, all byte offsets and line
// endings. This is a *candidate* until the grammar confirms the first
// marker of every run actually starts a comment in an error-free tree.
fn comment_candidate(text: &str) -> Option<Tree> {
    let mut lines = text.split_inclusive('\n').peekable();
    let mut start = 0;
    let mut markers = Vec::new();
    let mut copy = None;
    while let Some(first) = lines.next() {
        let offset = start;
        start += first.len();
        let rest = first.trim_start_matches([' ', '\t']);
        if !rest.starts_with('#') {
            continue;
        }
        let prefix = &first[..first.len() - rest.len() + 1];
        let body = start;
        let mut count = 1;
        while let Some(line) = lines.next_if(|line| line.starts_with(prefix)) {
            start += line.len();
            count += 1;
        }
        if count < 64 {
            continue;
        }
        if markers.len() == 64
            || text[offset..start].contains('\0')
            || first.trim_end_matches("\r\n").contains('\r')
        {
            return None;
        }
        markers.push(offset + prefix.len() - 1);
        let bytes = copy.get_or_insert_with(|| text.as_bytes().to_vec());
        for line in bytes[body..start].split_mut(|byte| *byte == b'\n') {
            let n = line.len() - usize::from(line.ends_with(b"\r"));
            if line[..n].contains(&b'\r') {
                return None;
            }
            line[..n].fill(b' ');
        }
    }
    let candidate = String::from_utf8(copy?).ok()?;
    let tree = bounded(&candidate).ok()?;
    for start in markers {
        let node = tree
            .root_node()
            .descendant_for_byte_range(start, start + 1)?;
        if node.kind() != "comment" || node.start_byte() != start {
            return None;
        }
    }
    Some(tree)
}

pub(super) fn parse(text: &str) -> Result<Tree, &'static str> {
    // A multiline string may contain arbitrary lines beginning with '#'.
    // On any ambiguity, use the complete, unmodified input.
    if text.len() > WINDOW
        && text.contains('#')
        && let Some(tree) = comment_candidate(text)
    {
        return Ok(tree);
    }
    bounded(text)
}

fn bounded(text: &str) -> Result<Tree, &'static str> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .map_err(|_| "Cannot load the Python grammar")?;

    // Limit parser work even when error recovery repeatedly visits the same
    // bytes. Use checkpoints so slow hosts and fast hosts get the same budget.
    let mut checkpoints = 2_000 + text.len() / 10;
    let mut progress = |_: &tree_sitter::ParseState| {
        if checkpoints == 0 {
            return ControlFlow::Break(());
        }
        checkpoints -= 1;
        ControlFlow::Continue(())
    };
    let options = ParseOptions::new().progress_callback(&mut progress);
    let mut windows = Windows::new(text);
    let tree = parser
        .parse_with_options(&mut |i, _| windows.read(i), None, Some(options))
        .ok_or(LIMIT)?;
    // Artificial EOF can yield a perfectly valid tree for a prefix.
    // Nothing from that file may enter the report.
    if windows.exhausted {
        return Err(LIMIT);
    }
    if tree.root_node().has_error() {
        return Err(INVALID);
    }

    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_run_must_start_with_a_real_comment() {
        let block = "# marker\n".repeat(80);
        let text = format!("{block}text = r\"\"\"\n{block}\"\"\"\nimport real\n");
        assert!(comment_candidate(&text).is_none());
        let valid = format!(
            "{block}def run():\n{}    import inner\nimport outer\n",
            "    # ignored λ\r\n".repeat(80)
        );
        assert!(comment_candidate(&valid).is_some());
    }

    #[test]
    fn malformed_text_cannot_be_repaired_by_skipping_a_string_terminator() {
        // The candidate alone would parse cleanly. In the original, the
        // second hash belongs to string data and the last quote is unpaired.
        let text = format!(
            "x = \"\"\"\n# marker\n# \"\"\"\n{}import real\n\"\"\"\n",
            "# note\n".repeat(200)
        );
        assert!(comment_candidate(&text).is_none());
        assert_eq!(parse(&text).unwrap_err(), INVALID);
    }

    #[test]
    fn keeps_multibyte_text_crlf_and_source_positions_across_windows() {
        for split in 1..=3 {
            let text = format!(
                "'{}🪐'; import orbit\r\nimport other\r\n",
                "x".repeat(WINDOW - split - 1)
            );
            let mut windows = Windows::new(&text);
            let first = windows.read(0);
            assert_eq!(first.len(), WINDOW - split);
            let last = windows.read(first.len());
            assert_eq!([first, last].concat(), text.as_bytes());
            let imports = super::super::syntax::parse(&text, 2, 1).unwrap().imports;
            assert_eq!(imports.len(), 2);
            assert_eq!(
                imports[0].column,
                text.split_once("orbit").unwrap().0.chars().count() + 1
            );
            assert_eq!((imports[1].line, imports[1].column), (2, 8));
        }
    }

    #[test]
    fn exact_window_budget_allows_real_eof_and_rejects_a_rewind() {
        let mut windows = Windows::new("import star");
        windows.remaining = windows.text.len();
        assert_eq!(windows.read(0), b"import star");
        assert!(windows.read(windows.text.len()).is_empty());
        assert!(!windows.exhausted);
        assert!(windows.read(0).is_empty());
        assert!(windows.exhausted);
    }
}

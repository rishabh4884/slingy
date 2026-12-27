//! Explicit source views for local readers. Source may contain private
//! values. Never attach it to an inspection report, log or JSON response.
use super::{BTreeMap, BTreeSet, Documents, Origin, ROOT, Report, Source, TOTAL_BYTES};
use crate::definition::SourceIndex;
use std::fmt::Write;

pub(super) type Sources = BTreeMap<String, (String, SourceIndex)>;

/// Approved source and resolved names come from the same parser pass.
/// This view deliberately implements neither Debug nor Serialize.
pub struct View {
    report: Report,
    sources: Sources,
}

/// Read only the root, even when the text is unfinished or an included
/// module is missing. Follow the same byte budget as composed definitions.
pub fn root(source: &dyn Source) -> Result<String, String> {
    let id = source.identity(ROOT)?.ok_or("Cannot find .slingy")?;
    let text = source
        .read(ROOT, TOTAL_BYTES)?
        .ok_or("Cannot read .slingy")?;
    if source.identity(ROOT)? != Some(id) {
        return Err("The root definition changed during inspection".into());
    }
    Ok(text)
}

/// Load and resolve definitions without probing data, tools or manifests.
/// A broken graph has no authoritative expanded view or declaration lookup.
pub fn read(source: &dyn Source) -> Result<View, Box<Report>> {
    let mut report = Report::default();
    let mut docs = Documents {
        sources: Some(BTreeMap::new()),
        ..Documents::default()
    };
    docs.load(source, &mut report, ROOT, Origin::start(ROOT), true);
    docs.resolve(None, &mut report);
    if !report.is_valid() {
        return Err(Box::new(report));
    }
    Ok(View {
        report,
        sources: docs.sources.expect("source capture enabled"),
    })
}

impl View {
    /// The graph is resolved, but the presence of non-definition files is
    /// deliberately unverified. Use normal validation for that question.
    pub fn report(&self) -> &Report {
        &self.report
    }

    pub fn declaration(&self, name: &str) -> Option<(&Origin, &str)> {
        let item = self
            .report
            .declarations
            .iter()
            .find(|item| item.name == name)?;
        let (text, index) = self.sources.get(&item.origin.file)?;
        Some((
            &item.origin,
            text.get(index.declarations.get(name)?.clone())?,
        ))
    }

    /// Inline the first occurrence of each module at its include directive.
    /// Preserve comments, quoted values and original declaration order. A
    /// newline on both sides of a boundary keeps inline comments local.
    pub fn expanded(&self) -> String {
        let mut output = String::new();
        self.expand(ROOT, &mut BTreeSet::new(), &mut output);
        output
    }

    fn expand<'a>(&'a self, path: &str, seen: &mut BTreeSet<&'a str>, output: &mut String) {
        let (text, index) = &self.sources[path];
        let mut cursor = 0;
        if let Some(header) = &index.module {
            output.push_str(&text[..header.start]);
            cursor = header.end;
        }
        for (span, child) in &index.includes {
            output.push_str(&text[cursor..span.start]);
            if seen.insert(child) {
                if !output.ends_with('\n') {
                    output.push('\n');
                }
                writeln!(output, "# begin {child}").unwrap();
                self.expand(child, seen, output);
                if !output.ends_with('\n') {
                    output.push('\n');
                }
                writeln!(output, "# end {child}").unwrap();
            } else {
                output.push('\n');
            }
            cursor = span.end;
        }
        output.push_str(&text[cursor..]);
    }
}

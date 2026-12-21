//! The only path from the CLI to registration. Keep passive output and
//! terminal-only paths separate. Approval cannot come from an argument.
use super::consent;
use slingy_core::inspection::adoption::{Adoption, DefinitionAction};
use slingy_platform::setup::{self, LocalIssue, LocalReview};
use slingy_platform::{AdoptionReview, ProjectLocation};
use std::io::{self, IsTerminal, Write};
use std::path::Path;

const TERMINAL: &str = "Use a foreground terminal for registration, or slingy init --preview for read-only inspection.";

pub(super) fn interactive(path: &Path, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        writeln!(err, "{TERMINAL}")?;
        return Ok(4);
    }
    let checkout = match ProjectLocation::open(path) {
        Ok(location) => location,
        Err(error) => {
            writeln!(err, "Cannot open the selected folder ({error}).")?;
            return Ok(3);
        }
    };
    let review = match checkout.review_adoption() {
        Ok(review) => review,
        Err(_) => {
            writeln!(
                err,
                "The project changed during inspection. Repeat the review."
            )?;
            return Ok(7);
        }
    };
    let adoption = review.adoption();
    if adoption.draft.is_none() {
        writeln!(err, "{}", no_draft(adoption))?;
        writeln!(
            err,
            "Use slingy init --preview to inspect the folder. No files changed."
        )?;
        return Ok(6);
    }
    if setup::git_overrides().next().is_some() {
        writeln!(
            err,
            "Git settings may redirect this checkout. Check slingy init --preview before registering."
        )?;
        return Ok(5);
    }

    let mut decision = None;
    let result = setup::register_local(&review, |proposal| {
        decision = consent::confirm(|terminal| render(&review, proposal, terminal)).ok();
        decision == Some(true)
    });
    match result {
        Ok(Some(_)) => {
            writeln!(out, "Registered this folder as Main and created .slingy.")?;
            writeln!(
                out,
                "The environment is unverified. Run slingy validate to check the definition."
            )?;
            Ok(0)
        }
        Ok(None) => {
            if decision.is_some() {
                writeln!(out, "Setup cancelled. No files changed.")?;
            } else {
                writeln!(err, "{TERMINAL}")?;
            }
            Ok(4)
        }
        Err(issue) => {
            writeln!(err, "Setup stopped because {issue}.")?;
            if decision == Some(true) {
                writeln!(
                    err,
                    "Preserve any new files and private state. Check the folder with slingy init --preview before retrying."
                )?;
            }
            Ok(match issue {
                LocalIssue::Setup(setup::Issue::Reconcile) => 10,
                LocalIssue::Setup(setup::Issue::Changed) => 7,
                _ if decision == Some(true) => 7,
                _ => 5,
            })
        }
    }
}

fn no_draft(adoption: &Adoption) -> &str {
    match adoption.definition_action {
        DefinitionAction::Preserve => {
            "An existing .slingy stays in place. Adoption of existing definitions is unavailable."
        }
        DefinitionAction::ReviewScope => {
            "Resolve the project boundary before registering this folder."
        }
        DefinitionAction::ResolveErrors => "Resolve the inspection errors before setup.",
        DefinitionAction::Missing => adoption
            .draft_reason
            .unwrap_or("Slingy could not draft a definition."),
    }
}

// Escape even well-formed Unicode in paths. Newlines, terminal controls
// and directional marks must not be able to alter the approval question.
fn visible(path: &Path) -> String {
    path.as_os_str()
        .as_encoded_bytes()
        .escape_ascii()
        .to_string()
}

fn render(
    review: &AdoptionReview<'_>,
    proposal: &LocalReview<'_>,
    out: &mut dyn Write,
) -> io::Result<()> {
    let adoption = review.adoption();
    let draft = &proposal.draft.text;
    if !draft
        .bytes()
        .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\n'))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    writeln!(out, "Slingy   ·   Register Main\n")?;
    writeln!(out, "  Project   \"{}\"", visible(proposal.checkout))?;
    writeln!(out, "  State     \"{}\"", visible(proposal.state))?;
    if let Some(parent) = proposal.create_below {
        writeln!(
            out,
            "  Create missing state folders below \"{}\".",
            visible(parent)
        )?;
        writeln!(
            out,
            "  Create a private registry and a staging folder for this project."
        )?;
    } else {
        writeln!(
            out,
            "  Use the existing private registry and create a project staging folder."
        )?;
        writeln!(
            out,
            "  Opening the registry may recover an interrupted database transaction."
        )?;
    }
    writeln!(
        out,
        "\nCreate .slingy   ·   {} bytes\n\n{draft}",
        draft.len()
    )?;
    if adoption.scope.git.is_some() {
        writeln!(
            out,
            "Check the Git index, refs, current commit and top-level file names."
        )?;
        writeln!(
            out,
            "This may read packed refs and pack indexes. Git staging stays untouched."
        )?;
    }
    if let Some(bindings) = &adoption.bindings {
        for group in &bindings.local_packages {
            writeln!(
                out,
                "Local package sources in {}   {}",
                visible(Path::new(&group.manifest)),
                group.names.len()
            )?;
            for name in group.names.iter().take(5) {
                writeln!(out, "  {}", name.as_bytes().escape_ascii())?;
            }
            if group.names.len() > 5 {
                writeln!(out, "  See slingy init --preview --json for the full list.")?;
            }
        }
        if !bindings.local_packages.is_empty() {
            writeln!(
                out,
                "Collaborators may need separate access to these sources."
            )?;
        }
    }
    let report = review.report();
    let gaps = report.diagnostics.len() + report.diagnostics_omitted;
    if gaps != 0 {
        writeln!(
            out,
            "Inspection findings   {gaps}. See slingy init --preview for details."
        )?;
    }
    writeln!(
        out,
        "Keep the original folder in place. Never replace an existing .slingy."
    )?;
    writeln!(
        out,
        "Record Main as unverified. No package installs, hooks or project code will run."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn a_path_cannot_insert_a_prompt_or_hide_another_path() {
        let path = Path::new(OsStr::from_bytes(b"folder/\x1b[2J\n> \xff\\\""));
        assert_eq!(visible(path), r#"folder/\x1b[2J\n> \xff\\\""#);
        assert_eq!(visible(Path::new("a\u{202e}b")), r"a\xe2\x80\xaeb");
    }
}

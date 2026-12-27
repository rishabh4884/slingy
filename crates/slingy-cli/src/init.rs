//! The only path from the CLI to registration. Keep passive output and
//! terminal-only paths separate. Approval cannot come from an argument.
use super::consent::{self, Action};
use slingy_core::inspection::Report;
use slingy_core::inspection::adoption::{Adoption, Bindings, DefinitionAction};
use slingy_platform::recovery::Placement;
use slingy_platform::setup::{
    self, AdoptOutcome, LocalAdoption, LocalIssue, LocalRecovery, LocalReview, RecoveryStep,
    ResumeOutcome,
};
use slingy_platform::{AdoptionReview, ProjectLocation};
use std::io::{self, IsTerminal, Write};
use std::path::Path;

const TERMINAL: &str = "Use a foreground terminal for registration, or slingy init --preview for read-only inspection.";

pub(super) fn interactive(path: &Path, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    start(path, out, err, register)
}

pub(super) fn resume(path: &Path, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    start(path, out, err, recover)
}

fn start(
    path: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
    run: impl FnOnce(&ProjectLocation, &mut dyn Write, &mut dyn Write) -> io::Result<u8>,
) -> io::Result<u8> {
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
    if setup::git_overrides().next().is_some() {
        writeln!(
            err,
            "Git settings may redirect this checkout. Check slingy init --preview before registering."
        )?;
        return Ok(5);
    }

    run(&checkout, out, err)
}

fn register(
    checkout: &ProjectLocation,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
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
    if adoption.existing.is_some() {
        return adopt(&review, out, err);
    }
    if adoption.draft.is_none() {
        writeln!(err, "{}", no_draft(adoption))?;
        writeln!(
            err,
            "Use slingy init --preview to inspect the folder. No files changed."
        )?;
        return Ok(6);
    }
    let mut decision = None;
    let result = setup::register_local(&review, |proposal| {
        decision =
            consent::confirm(Action::Init, |terminal| render(&review, proposal, terminal)).ok();
        decision == Some(true)
    });
    match result {
        Ok(Some(_)) => {
            writeln!(out, "Registered this folder as Main and created .slingy.")?;
            unverified(out)
        }
        Ok(None) => cancelled(out, err, decision),
        Err(issue) => stopped(err, issue, (decision == Some(true)).then_some(Action::Init)),
    }
}

fn adopt(review: &AdoptionReview<'_>, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let mut decision = None;
    let result = setup::adopt_local(review, |proposal| {
        decision = consent::confirm(Action::Adopt, |terminal| {
            let bindings = review
                .adoption()
                .bindings
                .as_ref()
                .ok_or(io::ErrorKind::InvalidData)?;
            render_existing(review.report(), bindings, proposal, terminal)
        })
        .ok();
        decision == Some(true)
    });
    match result {
        Ok(Some(AdoptOutcome::Registered(_))) => {
            writeln!(
                out,
                "Registered this folder as Main. All project files stayed in place."
            )?;
            unverified(out)
        }
        Ok(Some(AdoptOutcome::AlreadyRegistered(_))) => {
            writeln!(
                out,
                "This folder is already registered as Main. The original registration is unchanged."
            )?;
            unverified(out)
        }
        Ok(Some(AdoptOutcome::Pending)) => {
            writeln!(
                err,
                "This folder has an unfinished setup. Use slingy init --resume to review it. Project files stayed unchanged."
            )?;
            Ok(7)
        }
        Ok(None) => cancelled(out, err, decision),
        Err(issue) => stopped(
            err,
            issue,
            (decision == Some(true)).then_some(Action::Adopt),
        ),
    }
}

fn cancelled(out: &mut dyn Write, err: &mut dyn Write, decision: Option<bool>) -> io::Result<u8> {
    if decision.is_some() {
        writeln!(out, "Setup cancelled. No files changed.")?;
    } else {
        writeln!(err, "{TERMINAL}")?;
    }
    Ok(4)
}

fn recover(checkout: &ProjectLocation, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let mut inspected = false;
    let mut decision = None;
    let result = setup::resume_local(checkout, |proposal| {
        let action = match proposal.step {
            RecoveryStep::Inspect => Action::Review,
            RecoveryStep::Finish {
                placement: Placement::Staged,
                ..
            } => Action::Install,
            RecoveryStep::Finish {
                placement: Placement::InCheckout,
                ..
            } => Action::Register,
        };
        decision = consent::confirm(action, |terminal| render_recovery(proposal, terminal)).ok();
        if matches!(action, Action::Review) && decision == Some(true) {
            inspected = true;
        }
        decision == Some(true)
    });
    match result {
        Ok(Some(ResumeOutcome::NoRecord)) => {
            writeln!(
                err,
                "No matching setup record was found here. Keep any existing files and check the selected project and state location."
            )?;
            Ok(6)
        }
        Ok(Some(ResumeOutcome::AlreadyRegistered(_))) => {
            writeln!(
                out,
                "This folder is already registered as Main. No setup step was repeated."
            )?;
            writeln!(
                out,
                "The receipt records the original registration. Current files and the environment were not checked."
            )?;
            Ok(0)
        }
        Ok(Some(ResumeOutcome::Installed(_))) => {
            writeln!(
                out,
                "Registered this folder as Main and installed the original .slingy draft."
            )?;
            unverified(out)
        }
        Ok(Some(ResumeOutcome::Registered(_))) => {
            writeln!(
                out,
                "Registered this folder as Main. The existing .slingy stayed in place."
            )?;
            unverified(out)
        }
        Ok(None) => {
            if decision.is_none() {
                writeln!(err, "{TERMINAL}")?;
            } else if inspected {
                writeln!(out, "Stopped after inspection. No setup step was repeated.")?;
            } else {
                writeln!(out, "Inspection cancelled. The registry stayed closed.")?;
            }
            Ok(4)
        }
        Err(issue) => stopped(err, issue, inspected.then_some(Action::Review)),
    }
}

fn unverified(out: &mut dyn Write) -> io::Result<u8> {
    writeln!(
        out,
        "The environment is unverified. Run slingy validate to check the definition."
    )?;
    Ok(0)
}

fn stopped(err: &mut dyn Write, issue: LocalIssue, approved: Option<Action>) -> io::Result<u8> {
    let mut reason = issue.to_string();
    if let Some(first) = reason.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    writeln!(err, "Setup stopped. {reason}.")?;
    if matches!(approved, Some(Action::Review))
        || (matches!(approved, Some(Action::Adopt))
            && !matches!(issue, LocalIssue::Setup(setup::Issue::Reconcile)))
    {
        writeln!(
            err,
            "Keep the project files and private state in place. Check what changed before another review."
        )?;
    } else if approved.is_some() || matches!(issue, LocalIssue::Setup(setup::Issue::Occupied)) {
        writeln!(
            err,
            "Preserve the project files and private state. Use slingy init --resume in the original folder to check interrupted setup."
        )?;
    }
    Ok(match issue {
        LocalIssue::Setup(setup::Issue::Reconcile) => 10,
        LocalIssue::Setup(setup::Issue::Changed) => 7,
        _ if approved.is_some() => 7,
        _ => 5,
    })
}

fn no_draft(adoption: &Adoption) -> &str {
    match adoption.definition_action {
        DefinitionAction::Preserve => adoption
            .existing_reason
            .unwrap_or("Keep the existing .slingy and check the project boundary before setup."),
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
pub(super) fn visible(path: &Path) -> String {
    path.as_os_str()
        .as_encoded_bytes()
        .escape_ascii()
        .to_string()
}

// A received definition stays in place. Present only the reviewed names
// and counts. The file itself may contain private arguments or settings.
fn render_existing(
    report: &Report,
    bindings: &Bindings,
    proposal: &LocalAdoption<'_>,
    out: &mut dyn Write,
) -> io::Result<()> {
    let name = report.project.as_ref().ok_or(io::ErrorKind::InvalidData)?;
    writeln!(out, "Slingy   ·   Register Main from .slingy\n")?;
    writeln!(out, "  Name      \"{}\"", name.as_bytes().escape_ascii())?;
    writeln!(out, "  Project   \"{}\"", visible(proposal.checkout))?;
    writeln!(out, "  State     \"{}\"\n", visible(proposal.state))?;
    writeln!(
        out,
        "Keep existing definitions   ·   {}",
        report.definitions.len()
    )?;
    for path in &report.definitions {
        writeln!(out, "  \"{}\"", visible(Path::new(path)))?;
    }
    writeln!(
        out,
        "\nPrivate inputs  {}   Secrets  {}",
        bindings.private_inputs, bindings.secrets
    )?;
    if bindings.private_inputs != 0 || bindings.secrets != 0 {
        writeln!(
            out,
            "Each collaborator needs separate access. Private bindings stay unresolved."
        )?;
    }
    local_sources(out, bindings)?;
    show_gaps(out, report.diagnostics.len() + report.diagnostics_omitted)?;
    if let Some(parent) = proposal.create_below {
        writeln!(
            out,
            "\nCreate missing state folders below \"{}\" and a private registry.",
            visible(parent)
        )?;
    } else {
        writeln!(
            out,
            "\nCheck the private registry for this folder. Opening it may recover an interrupted database transaction."
        )?;
        writeln!(out, "Keep any existing registration or unfinished setup.")?;
    }
    writeln!(
        out,
        "For a new registration, record Main as unverified and create an empty private folder for this project."
    )?;
    writeln!(
        out,
        "Leave all project files and Git unchanged. The Git index and objects stay unread."
    )?;
    writeln!(
        out,
        "Slingy makes no network requests, installs no packages and runs no hooks or project code."
    )
}

fn render(
    review: &AdoptionReview<'_>,
    proposal: &LocalReview<'_>,
    out: &mut dyn Write,
) -> io::Result<()> {
    let adoption = review.adoption();
    let draft = &proposal.draft.text;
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
    show_draft(out, "Create .slingy", draft)?;
    if adoption.scope.git.is_some() {
        git_review(out)?;
    }
    if let Some(bindings) = &adoption.bindings {
        local_sources(out, bindings)?;
    }
    let report = review.report();
    show_gaps(out, report.diagnostics.len() + report.diagnostics_omitted)?;
    registration_effects(out)
}

fn render_recovery(proposal: &LocalRecovery<'_>, out: &mut dyn Write) -> io::Result<()> {
    writeln!(out, "Slingy   ·   Resume setup\n")?;
    writeln!(out, "  Project   \"{}\"", visible(proposal.checkout))?;
    writeln!(out, "  State     \"{}\"\n", visible(proposal.state))?;
    match proposal.step {
        RecoveryStep::Inspect => {
            writeln!(
                out,
                "Look up this folder in the private registry. Opening it may recover an interrupted database transaction."
            )?;
            writeln!(
                out,
                "If setup is pending, inspect the original draft and recheck the project inputs and Git metadata."
            )?;
            git_review(out)?;
            writeln!(
                out,
                "Slingy will ask again before creating .slingy or registering Main."
            )
        }
        RecoveryStep::Finish {
            placement,
            draft,
            bindings,
            inspection_gaps,
        } => {
            match placement {
                Placement::Staged => {
                    writeln!(
                        out,
                        "The original draft is still private. Move it into the project only if the name is still free."
                    )?;
                    show_draft(out, "Create .slingy", &draft.text)?;
                }
                Placement::InCheckout => {
                    writeln!(
                        out,
                        "The original file is already in place. Finish registration without writing the project file again."
                    )?;
                    show_draft(out, "Keep .slingy in place", &draft.text)?;
                }
            }
            local_sources(out, bindings)?;
            show_gaps(out, inspection_gaps as usize)?;
            writeln!(
                out,
                "Recheck the original setup and Git state. Keep the original project and Main IDs."
            )?;
            registration_effects(out)
        }
    }
}

fn show_draft(out: &mut dyn Write, label: &str, draft: &str) -> io::Result<()> {
    if !draft
        .bytes()
        .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\n'))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    writeln!(out, "\n{label}   ·   {} bytes\n\n{draft}", draft.len())
}

fn git_review(out: &mut dyn Write) -> io::Result<()> {
    writeln!(
        out,
        "For Git projects, check the index, refs, current commit and top-level file names."
    )?;
    writeln!(
        out,
        "This may read packed refs and pack indexes. Git staging stays untouched."
    )?;
    Ok(())
}

fn local_sources(out: &mut dyn Write, bindings: &Bindings) -> io::Result<()> {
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
    Ok(())
}

fn show_gaps(out: &mut dyn Write, gaps: usize) -> io::Result<()> {
    writeln!(out, "Inspection findings   {gaps}")?;
    if gaps != 0 {
        writeln!(out, "See slingy init --preview for details.")?;
    }
    Ok(())
}

fn registration_effects(out: &mut dyn Write) -> io::Result<()> {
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

    #[test]
    fn a_stale_adoption_needs_a_new_review_but_a_lost_receipt_needs_lookup() {
        for (issue, code) in [(setup::Issue::Changed, 7), (setup::Issue::Reconcile, 10)] {
            let mut out = Vec::new();
            assert_eq!(
                stopped(&mut out, LocalIssue::Setup(issue), Some(Action::Adopt)).unwrap(),
                code
            );
            let message = String::from_utf8(out).unwrap();
            assert_eq!(message.contains("slingy init --resume"), code == 10);
            assert_eq!(message.contains("another review"), code == 7);
        }
    }

    #[test]
    fn adoption_shows_the_working_files_and_access_warnings_without_raw_definitions() {
        use slingy_core::inspection::adoption::LocalPackages;

        let mut report = Report::default();
        report.project = Some("reader".into());
        report.definitions = vec![".slingy".into(), "config/inputs.slingy".into()];
        report.diagnostics_omitted = 3;
        let bindings = Bindings {
            private_inputs: 1,
            secrets: 2,
            local_packages: vec![LocalPackages {
                manifest: "tools/Cargo.toml".into(),
                names: vec!["codec".into()],
            }],
        };
        for create_below in [None, Some(Path::new("/home/owner"))] {
            let mut out = Vec::new();
            render_existing(
                &report,
                &bindings,
                &LocalAdoption {
                    checkout: Path::new("/repo\n> "),
                    state: Path::new("/home/owner/\x1b[2Jstate"),
                    create_below,
                },
                &mut out,
            )
            .unwrap();
            let output = String::from_utf8(out).unwrap();
            assert!(!output.contains("\n> ") && !output.contains('\x1b'));
            assert!(!output.contains("Create .slingy") && !output.contains("Check the Git index"));
            for expected in [
                "\"reader\"",
                "\".slingy\"",
                "\"config/inputs.slingy\"",
                "Private inputs  1   Secrets  2",
                "Private bindings stay unresolved",
                "tools/Cargo.toml",
                "codec",
                "Inspection findings   3",
                "empty private folder",
                "unverified",
            ] {
                assert!(output.contains(expected), "{output}");
            }
            assert_eq!(
                output.contains("Create missing state folders"),
                create_below.is_some()
            );
            assert_eq!(
                output.contains("interrupted database transaction"),
                create_below.is_none()
            );
        }
    }

    #[test]
    fn inspection_and_each_remaining_action_show_only_their_own_effects() {
        use slingy_core::inspection::adoption::{Draft, LocalPackages};

        let draft = Draft {
            path: ".slingy",
            text: "project reader\n".into(),
        };
        let bindings = Bindings {
            private_inputs: 0,
            secrets: 0,
            local_packages: vec![LocalPackages {
                manifest: "Cargo.toml".into(),
                names: vec!["local-codec".into()],
            }],
        };
        let render = |step| {
            let mut out = Vec::new();
            render_recovery(
                &LocalRecovery {
                    checkout: Path::new("/repo\n> "),
                    state: Path::new("/local"),
                    step,
                },
                &mut out,
            )
            .unwrap();
            let output = String::from_utf8(out).unwrap();
            assert!(!output.contains("\n> "));
            output
        };
        let lookup = render(RecoveryStep::Inspect);
        assert!(lookup.contains("interrupted database transaction"));
        assert!(lookup.contains("ask again"));
        assert!(!lookup.contains(&draft.text));
        for placement in [Placement::Staged, Placement::InCheckout] {
            let output = render(RecoveryStep::Finish {
                placement,
                draft: &draft,
                bindings: &bindings,
                inspection_gaps: 2,
            });
            assert_eq!(
                output.contains("Create .slingy"),
                placement == Placement::Staged
            );
            assert_eq!(
                output.contains("Keep .slingy in place"),
                placement == Placement::InCheckout
            );
            assert!(output.contains(&draft.text));
            assert!(output.contains("local-codec") && output.contains("separate access"));
            assert!(output.contains("Inspection findings   2") && output.contains("unverified"));
        }
    }
}

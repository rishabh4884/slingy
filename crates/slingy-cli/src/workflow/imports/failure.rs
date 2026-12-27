//! A hint is advisory and lives only for the failed foreground attempt.
//! All displayed names come from the reviewed source or verified file map.
use super::Match;
use slingy_core::inspection::plan::PythonRun;
use slingy_platform::diagnostics::ImportFailure;
use std::fmt;

/// Keep reviewed import names on the foreground terminal. Generic error
/// handling can still return the worker failure if the terminal is gone.
pub(in crate::workflow) struct Diagnostic(String);

impl fmt::Debug for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Import diagnostic [private]")
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Diagnostic {}

pub(in crate::workflow) fn explain(
    hint: ImportFailure,
    names: &[String],
    plan: &PythonRun,
    files: &[Match],
) -> Option<Diagnostic> {
    let reviewed = |index| names.get(index).map(String::as_str);
    let message = match hint {
        ImportFailure::Missing { index, line } | ImportFailure::Member { index, line } => {
            let module = reviewed(index)?;
            if !plan.imports_at(module, line) {
                return None;
            }
            let name = module.as_bytes().escape_ascii();
            if matches!(hint, ImportFailure::Member { .. }) {
                format!(
                    "Python could not import a name from '{name}' on line {line}. Check the exported name and the selected version."
                )
            } else {
                format!(
                    "Python could not find module '{name}' on line {line}. Check the spelling and run slingy inspect to review the project's dependencies."
                )
            }
        }
        ImportFailure::Dependency {
            index,
            package,
            missing,
        } => {
            let module = reviewed(index)?;
            let suffix = if package { "/__init__.py" } else { ".py" };
            let path = format!("{}{suffix}", module.replace('.', "/"));
            let file = files.iter().find(|file| file.path == path)?;
            let dependency = match missing {
                Some(slot) if slot != index => {
                    format!("dependency '{}'", reviewed(slot)?.as_bytes().escape_ascii())
                }
                _ => "a dependency".to_owned(),
            };
            format!(
                "Python could not find {dependency} while running '{}' from {} {}. Check the package's requirements and the selected lock.",
                module.as_bytes().escape_ascii(),
                file.name.as_bytes().escape_ascii(),
                file.version.as_bytes().escape_ascii()
            )
        }
    };
    Some(Diagnostic(format!("{message} Main was not switched.")))
}

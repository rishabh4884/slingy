use slingy_core::inspection::{Action, Entry, Source, inspect};

// The package declaration allows a presence check during graph resolution.
// An incomplete graph cannot establish that this file is safe to read.
struct Project {
    module: &'static str,
}

impl Source for Project {
    fn read(&self, path: &str, _: usize) -> Result<Option<String>, String> {
        let text = match path {
            ".slingy" => {
                r#"slingy 1 project "demo"
                include "inputs.slingy"
                runtime py { using "python" version "3" }
                packages deps { using "uv" into @py from "pyproject.toml" }"#
            }
            "inputs.slingy" => self.module,
            _ => panic!("unexpected content read of {path}"),
        };
        Ok(Some(text.into()))
    }

    fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
        Ok(match path {
            ".slingy" => Some((1, 1)),
            "inputs.slingy" => Some((1, 2)),
            "pyproject.toml" => Some((1, 3)),
            _ => None,
        })
    }

    fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
        Ok(self.identity(path)?.map(|_| Entry::File))
    }
}

#[test]
fn a_broken_or_duplicate_input_declaration_blocks_metadata_reads() {
    for (module, code) in [
        (
            r#"module 1 input data { from "pyproject.toml" expose as "DATA" } unfinished"#,
            "definition_syntax",
        ),
        (
            r#"module 1 input py { from "pyproject.toml" expose as "DATA" }"#,
            "duplicate_name",
        ),
    ] {
        for action in [Action::Inspect, Action::Validate] {
            let report = inspect(&Project { module }, action);
            assert!(!report.is_valid());
            assert!(report.diagnostics.iter().any(|d| d.code == code));
            assert!(report.manifests.is_empty());
        }
    }
}

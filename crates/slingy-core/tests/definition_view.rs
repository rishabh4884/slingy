use slingy_core::definition;
use slingy_core::inspection::{Entry, Source, definitions};
use std::cell::RefCell;

struct Files<'a> {
    files: &'a [(&'a str, &'a str)],
    reads: RefCell<Vec<String>>,
}

impl Source for Files<'_> {
    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
        let (_, text) = self
            .files
            .iter()
            .find(|(name, _)| *name == path)
            .expect("unexpected file read");
        assert!(text.len() <= limit);
        self.reads.borrow_mut().push(path.into());
        Ok(Some((*text).into()))
    }

    fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
        assert!(path.ends_with(".slingy"), "queried data or code");
        Ok(self
            .files
            .iter()
            .position(|(name, _)| *name == path)
            .map(|n| (1, n as u64)))
    }

    fn probe(&self, _: &str) -> Result<Option<Entry>, String> {
        panic!("show must never probe data or code")
    }
}

#[test]
fn inline_headers_and_diamonds_expand_into_one_valid_root_without_probing_inputs() {
    let files = Files {
        files: &[
            (
                ".slingy",
                r#"# top
slingy 1 project "demo" include "a.slingy" include "b.slingy" task job { reading @source using @pkgs run @py "job.py" }
check output { for @job expect metric "stdout.lines" { minimum 1 } timeout 2s }"#,
            ),
            (
                "a.slingy",
                r#"module 1 include "shared.slingy" packages pkgs { using "uv" into @py from "pyproject.toml" } # no newline"#,
            ),
            (
                "b.slingy",
                r#"# preamble
module 1 include "shared.slingy" input source { from "unknown.bin" expose as "SOURCE" }"#,
            ),
            (
                "shared.slingy",
                "module 1 runtime py { using \"python\" version \"3\" }",
            ),
        ],
        reads: RefCell::default(),
    };
    let view = definitions::read(&files).unwrap();
    assert_eq!(
        *files.reads.borrow(),
        [".slingy", "a.slingy", "shared.slingy", "b.slingy"]
    );
    let text = view.expanded();
    let root = definition::parse(&text, false).unwrap();
    assert!(root.includes.is_empty());
    assert!(text.contains("# no newline\n") && text.contains("# preamble"));
    assert_eq!(
        root.items
            .iter()
            .map(|item| item.name.value.as_str())
            .collect::<Vec<_>>(),
        ["py", "pkgs", "source", "job", "output"]
    );
    assert_eq!(view.declaration("py").unwrap().0.file, "shared.slingy");
    assert!(view.declaration("missing").is_none());
    assert_eq!(files.reads.borrow().len(), 4);
}

#[test]
fn original_ranges_include_nested_braces_and_internal_trivia_but_exclude_neighbours() {
    let settings = "settings flags { \"clé\" = \"{ # }\" }";
    let check =
        "check answer { for @job # }\r\n expect metric \"size}\" { minimum 0 } timeout 1s }";
    let text = format!(
        r#"slingy 1 project "é" {settings} # before
runtime py {{ using "python" version "3" }} task job {{ run @py "x.py" }} {check} # after"#
    );
    let files = Files {
        files: &[(".slingy", &text)],
        reads: RefCell::default(),
    };
    let view = definitions::read(&files).unwrap();
    assert_eq!(view.declaration("flags").unwrap().1, settings);
    assert_eq!(view.declaration("answer").unwrap().1, check);
    assert_eq!(view.expanded(), text);
}

#[test]
fn plain_read_never_follows_includes_and_broken_graphs_do_not_return_partial_text() {
    let root = "slingy 1 project \"demo\" include \"a.slingy\"";
    let files = Files {
        files: &[
            (".slingy", root),
            ("a.slingy", "module 1 include \".slingy\""),
        ],
        reads: RefCell::default(),
    };
    assert_eq!(definitions::root(&files).unwrap(), root);
    assert_eq!(*files.reads.borrow(), [".slingy"]);
    assert_eq!(
        definitions::read(&files).err().unwrap().diagnostics[0].code,
        "include_cycle"
    );
}

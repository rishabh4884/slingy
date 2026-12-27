//! Validate the proposed text in memory. Only an explicit, interactive
//! --write can create a definition. No registration or Python launch.
use super::Options;
use super::consent::{self, Action};
use super::init::visible;
use slingy_core::inspection::Source;
use slingy_core::inspection::plan::{Measurement, Request, python_run, valid_input_name};
use slingy_platform::python_worker::{MAX_SCRIPT_BYTES, MAX_STDOUT_BYTES};
use slingy_platform::{Entry, Project, ProjectLocation, machine};
use std::io::{self, IsTerminal, Write};

const NAME: &str = "Choose a .py file in the project root. Use ASCII letters, digits, underscores or hyphens, without a leading hyphen";
const NUMBER: &str = "Supply one exact decimal for stdout.number without spaces or an exponent";
const LINES: &str = "Supply a whole line count from 0 through 65536 without leading zeros";
const INPUT: &str = "Choose an existing regular input file in the project root, separate from the script. Use ASCII letters, digits, underscores, hyphens and dots between name parts";
const ENV: &str = "Use an uppercase, unreserved environment name after --as";
const SCRIPT: &str = "Choose a readable standalone Python script within the inspection limits";
const OCCUPIED: &str = "Cannot confirm that .slingy is absent. Check the project before drafting";
const CHANGED: &str = "The selected project is unavailable or changed. Review it again";

pub(super) const USAGE: &str = "Use slingy draft SCRIPT.py (--expect NUMBER | --expect-lines N) [--input FILE --as NAME] [--write]";
const TERMINAL: &str = "Use a foreground terminal for --write. Omit it to print the draft";

pub(super) enum Expected {
    Number(String),
    Lines(String),
}

struct Task<'a> {
    script: &'a str,
    expected: &'a Expected,
    input: Option<(&'a str, &'a str)>,
}

pub(super) fn execute(
    options: &Options,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<u8> {
    let (Some(script), Some(expected)) = (&options.script, &options.expected) else {
        return options.respond(out, err, 2, Some(USAGE), None, None);
    };
    let task = Task {
        script,
        expected,
        input: options.input.as_deref().zip(options.input_env.as_deref()),
    };
    if options.write && !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return options.respond(out, err, 4, Some(TERMINAL), None, None);
    }
    let root = match std::env::current_dir() {
        Ok(path) => path,
        Err(_) => return options.respond(out, err, 3, Some(CHANGED), None, None),
    };
    let checkout = match ProjectLocation::open(&root) {
        Ok(checkout) => checkout,
        Err(_) => return options.respond(out, err, 3, Some(CHANGED), None, None),
    };
    let text = match generate(&checkout, &task) {
        Ok(text) => text,
        Err(issue) => return options.respond(out, err, 6, Some(issue), None, None),
    };
    if options.write {
        return match write_reviewed(&checkout, &task, &text) {
            Ok(true) => {
                writeln!(
                    out,
                    "Created .slingy. Run slingy init to register Main, then slingy run --preview."
                )?;
                Ok(0)
            }
            Ok(false) => {
                writeln!(out, "Cancelled. No files written.")?;
                Ok(4)
            }
            Err(message) => options.respond(out, err, 7, Some(&message.to_string()), None, None),
        };
    }
    out.write_all(text.as_bytes())?;
    Ok(0)
}

fn write_reviewed(
    checkout: &ProjectLocation,
    task: &Task<'_>,
    text: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    // Validate the script name before any snapshot. Hold both source
    // identity and the exact bytes of the proposal across approval.
    let source = checkout
        .snapshot(task.script, MAX_SCRIPT_BYTES)?
        .ok_or(CHANGED)?;
    let proposal = checkout.review_new_definition(text)?;
    if !consent::confirm(Action::Draft, |term| {
        writeln!(term, "Slingy   ·   Create .slingy\n")?;
        writeln!(term, "  Write   \"{}\"\n", visible(&proposal.destination()))?;
        writeln!(term, "{text}")?;
        writeln!(
            term,
            "This saves the expected result in the project. Review it before sharing."
        )?;
        if task.input.is_some() {
            writeln!(
                term,
                "The definition records the input filename and environment name. Each run needs the local file (up to 1 MiB). Its contents can change."
            )?;
        }
        writeln!(
            term,
            "Keep this folder idle. Slingy checks for Git conflicts and writes a temporary .slingy-draft-* file here."
        )?;
        writeln!(
            term,
            "No overwriting, Git staging, registration, package installation or script execution."
        )
    })
    .map_err(|_| TERMINAL)?
    {
        return Ok(false);
    }
    if generate(checkout, task).as_deref() != Ok(text) || source.recheck().is_err() {
        return Err(CHANGED.into());
    }
    proposal.write_approved()?;
    Ok(true)
}

fn name_part(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('-')
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn number(expected: &str) -> Result<&str, &'static str> {
    // The worker accepts a print's final newline. A literal must consume
    // the entire argument, including the last byte.
    if expected.len() > MAX_STDOUT_BYTES
        || !matches!(Measurement::stdout_number(expected.as_bytes()), Some(Measurement::Metric(n)) if n == expected)
    {
        return Err(NUMBER);
    }
    // Canonicalize equivalent bounds without rounding through a float.
    let number = if expected.contains('.') {
        expected.trim_end_matches('0').trim_end_matches('.')
    } else {
        expected
    };
    Ok(if number == "-0" { "0" } else { number })
}

fn generate(checkout: &ProjectLocation, task: &Task<'_>) -> Result<String, &'static str> {
    let script = task.script;
    if script.len() > 255 || !script.strip_suffix(".py").is_some_and(name_part) {
        return Err(NAME);
    }
    let (metric, bound) = match task.expected {
        Expected::Number(value) => ("stdout.number", number(value)?),
        Expected::Lines(value) => {
            // Each line consumes at least one byte, including a final
            // unterminated line. Zero is valid for empty output.
            if !value
                .parse::<usize>()
                .is_ok_and(|n| n <= MAX_STDOUT_BYTES && n.to_string() == *value)
            {
                return Err(LINES);
            }
            ("stdout.lines", value.as_str())
        }
    };

    let project = checkout.project();
    let check_root = || {
        checkout.recheck().map_err(|_| CHANGED)?;
        match project.probe(".slingy") {
            Ok(None) => Ok(()),
            _ => Err(OCCUPIED),
        }
    };
    check_root()?;
    if project.probe(script) != Ok(Some(Entry::File)) {
        return Err(SCRIPT);
    }
    let (input, reading, case) = if let Some((path, env)) = task.input {
        if !valid_input_name(env) {
            return Err(ENV);
        }
        // Never open a declared input, even as the script under an alias.
        if path.len() > 255
            || !path.split('.').all(name_part)
            || path.eq_ignore_ascii_case(script)
            || project.probe(path) != Ok(Some(Entry::File))
        {
            return Err(INPUT);
        }
        let id = project.identity(path).map_err(|_| INPUT)?.ok_or(INPUT)?;
        if !matches!(project.identity(script), Ok(Some(other)) if other != id) {
            return Err(INPUT);
        }
        let declaration = format!(
            r#"# Keep this file locally. Each approved run supplies its current contents via /dev/stdin.
input data {{ from "{path}" expose as "{env}" access "read" }}

"#
        );
        (declaration, "reading @data ", " with @data")
    } else {
        (String::new(), "", "")
    };
    let text = format!(
        r#"slingy 1
project "standalone"

runtime py {{ using "cpython" version "3" }}

{input}task main {{ {reading}run @py "{script}" }}

check answer {{
    for @main{case}
    expect metric "{metric}" {{ minimum {bound} maximum {bound} }}
    timeout 10s
}}
"#
    );
    let draft = Draft {
        project,
        script,
        text: &text,
    };
    let (os, arch) = machine();
    python_run(&draft, Request::default(), os, arch).map_err(|_| SCRIPT)?;
    check_root()?;
    Ok(text)
}

// Only the definition is virtual. Keep the checkout's real metadata so
// import discovery can refuse local modules without reading their contents.
struct Draft<'a> {
    project: &'a Project,
    script: &'a str,
    text: &'a str,
}

impl Source for Draft<'_> {
    fn identity(&self, path: &str) -> Result<Option<(u64, u64)>, String> {
        if path == ".slingy" {
            return Ok(Some((0, 0)));
        }
        Source::identity(self.project, path)
    }

    fn probe(&self, path: &str) -> Result<Option<Entry>, String> {
        if path == ".slingy" {
            return Ok(Some(Entry::File));
        }
        Source::probe(self.project, path)
    }

    fn read(&self, path: &str, limit: usize) -> Result<Option<String>, String> {
        match path {
            ".slingy" if self.text.len() <= limit => Ok(Some(self.text.to_owned())),
            ".python-version" => Source::read(self.project, path, limit),
            name if name == self.script => {
                let text = Source::read(self.project, path, limit.min(MAX_SCRIPT_BYTES))?;
                if text
                    .as_ref()
                    .is_some_and(|s| s.trim().is_empty() || s.contains('\0'))
                {
                    return Err(SCRIPT.into());
                }
                Ok(text)
            }
            _ => Err(SCRIPT.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slingy_core::inspection::plan::{CheckOutcome, Readiness};
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, symlink};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static ID: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "private-draft-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }

        fn open(&self) -> ProjectLocation {
            ProjectLocation::open(&self.0).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn generate(
        checkout: &ProjectLocation,
        script: &str,
        value: &str,
    ) -> Result<String, &'static str> {
        super::generate(
            checkout,
            &Task {
                script,
                expected: &Expected::Number(value.into()),
                input: None,
            },
        )
    }

    #[test]
    fn draft_is_reproducible_private_and_requires_the_supplied_exact_answer() {
        let root = Fixture::new();
        let name = "total_1-v2.py";
        let source = "import math\nprivate_canary = math.sqrt(4)\nprint(private_canary)\n";
        fs::write(root.0.join(name), source).unwrap();
        let checkout = root.open();
        let expected = "-1.123456789012345678901";
        let text = generate(&checkout, name, expected).unwrap();
        assert_eq!(
            text,
            generate(&checkout, name, &format!("{expected}00")).unwrap()
        );
        assert_eq!(
            text,
            format!(
                r#"slingy 1
project "standalone"

runtime py {{ using "cpython" version "3" }}

task main {{ run @py "{name}" }}

check answer {{
    for @main
    expect metric "stdout.number" {{ minimum {expected} maximum {expected} }}
    timeout 10s
}}
"#
            )
        );
        assert_eq!(
            generate(&checkout, name, "-0.00").unwrap(),
            generate(&checkout, name, "0").unwrap()
        );
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(root.0.join(name)).unwrap(), source);

        // Exercise the returned bytes through the real project reader as well.
        fs::write(root.0.join(".slingy"), text).unwrap();
        let (os, arch) = machine();
        let (plan, run) = python_run(checkout.project(), Request::default(), os, arch).unwrap();
        assert_eq!(run.script, name);
        assert_eq!(run.version, "3");
        assert!(run.wheels.is_empty() && run.input.is_none());
        assert_eq!(plan.readiness, Readiness::ReviewRequired);
        assert_eq!(plan.checks, ["answer"]);
        let check = &plan.verification[0];
        let compare = |n| check.compare("stdout.number", Duration::ZERO, &[Measurement::Metric(n)]);
        assert_eq!(compare(expected), CheckOutcome::Matched);
        for wrong in ["-1.123456789012345678902", "-1.123456789012345678900", "2"] {
            assert!(matches!(compare(wrong), CheckOutcome::Mismatch(_)));
        }
    }

    #[test]
    fn arguments_must_be_literal_root_scripts_and_complete_decimal_tokens() {
        let root = Fixture::new();
        fs::write(root.0.join("main.py"), "print(42)").unwrap();
        let checkout = root.open();
        for name in [
            "",
            ".py",
            ".hidden.py",
            "-c.py",
            "a.b.py",
            "main.PY",
            "not.pyc",
            "two words.py",
            "../main.py",
            "./main.py",
            "dir/main.py",
            "/main.py",
            "dir\\main.py",
            "a\u{202e}.py",
            "a\n.py",
            "a\0.py",
            "foo\" }\ntask injected { run @py \"evil.py",
            &format!("{}.py", "a".repeat(253)),
        ] {
            assert_eq!(generate(&checkout, name, "42"), Err(NAME));
        }
        for number in [
            "",
            "-",
            "00",
            "1.",
            ".1",
            "+1",
            "42 ",
            " 42",
            "42\n",
            "42\r\n",
            "1e3",
            "NaN",
            "inf",
            "٤",
            "9007199254740992",
            "1 } timeout 1s } #canary",
            "1\0",
            &format!("0.{}", "1".repeat(MAX_STDOUT_BYTES)),
        ] {
            assert_eq!(generate(&checkout, "main.py", number), Err(NUMBER));
        }
        assert!(generate(&checkout, "main.py", "9007199254740991").is_ok());
        assert!(
            generate(&checkout, "main.py", "42")
                .unwrap()
                .contains("minimum 42 maximum 42")
        );
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn require_one_readable_regular_script_within_the_passive_run_budget() {
        let root = Fixture::new();
        let checkout = root.open();
        let path = root.0.join("main.py");
        let reject = |name| assert_eq!(generate(&checkout, name, "1"), Err(SCRIPT));
        reject("main.py");
        fs::create_dir(root.0.join("folder.py")).unwrap();
        reject("folder.py");
        fs::write(root.0.join("helper.py"), "print(1)").unwrap();
        symlink("helper.py", root.0.join("link.py")).unwrap();
        reject("link.py");
        for bytes in [
            b"".as_slice(),
            b" \n",
            b"\xff",
            b"# \0",
            b"print(",
            b"import helper",
            b"import subprocess\nsubprocess.run(['private'])",
        ] {
            fs::write(&path, bytes).unwrap();
            reject("main.py");
        }
        let mut script = b"print(1)\n#".to_vec();
        script.resize(512 * 1024, b' ');
        fs::write(&path, &script).unwrap();
        assert!(generate(&checkout, "main.py", "1").is_ok());
        script.push(b' ');
        fs::write(&path, script).unwrap();
        reject("main.py");
        fs::write(&path, "print(1)").unwrap();
        fs::hard_link(&path, root.0.join("alias.py")).unwrap();
        reject("main.py");
        assert!(!root.0.join(".slingy").exists());
    }

    #[test]
    fn a_replaced_checkout_cannot_supply_the_draft() {
        let root = Fixture::new();
        let folder = root.0.join("project");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("main.py"), "print(1)").unwrap();
        let checkout = ProjectLocation::open(&folder).unwrap();
        fs::rename(&folder, root.0.join("original")).unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("main.py"), "print(2)").unwrap();
        assert_eq!(generate(&checkout, "main.py", "1"), Err(CHANGED));
    }

    #[test]
    fn any_existing_definition_or_uncertain_slot_blocks_drafting() {
        for kind in ["file", "directory", "dangling"] {
            let root = Fixture::new();
            fs::write(root.0.join("main.py"), "print(42)").unwrap();
            let path = root.0.join(".slingy");
            match kind {
                "file" => fs::write(&path, "private definition").unwrap(),
                "directory" => fs::create_dir(&path).unwrap(),
                _ => symlink("private_missing", &path).unwrap(),
            }
            assert_eq!(generate(&root.open(), "main.py", "42"), Err(OCCUPIED));
            match kind {
                "file" => assert_eq!(fs::read_to_string(path).unwrap(), "private definition"),
                "directory" => assert!(path.is_dir()),
                _ => assert!(path.is_symlink()),
            }
        }
    }
}

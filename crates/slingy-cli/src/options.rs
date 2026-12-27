use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    Init,
    Draft,
    Bag,
    Inspect,
    Show,
    Validate,
    Plan,
    Doctor,
    Run,
    Restore,
    History,
}

#[derive(Default)]
pub(super) struct Options {
    pub(super) action: Option<Command>,
    pub(super) dashboard: bool,
    pub(super) directory: Option<PathBuf>,
    pub(super) json: bool,
    pub(super) preview: bool,
    pub(super) resume: bool,
    pub(super) non_interactive: bool,
    pub(super) help: bool,
    pub(super) version: bool,
    pub(super) task: Option<String>,
    pub(super) case: Option<String>,
    pub(super) target: Option<String>,
    pub(super) wheels: Vec<PathBuf>,
    pub(super) wheel_dir: Option<PathBuf>,
    pub(super) fresh: bool,
    pub(super) checkpoint: Option<u64>,
    pub(super) view: Option<super::show::Mode>,
    pub(super) focus: Option<String>,
    pub(super) history: super::history::Arguments,
    pub(super) bag: Vec<String>,
    pub(super) bag_source: Option<String>,
    pub(super) script: Option<String>,
    pub(super) expected: Option<super::draft::Expected>,
    pub(super) input: Option<String>,
    pub(super) input_env: Option<String>,
    pub(super) write: bool,
}

impl Options {
    pub(super) fn parse(
        &mut self,
        args: impl IntoIterator<Item = OsString>,
    ) -> Result<(), &'static str> {
        let mut args = args.into_iter().peekable();
        let mut literal = false;
        let mut problem = None;
        // Keep looking for --json after a bad argument so callers always get
        // the requested error format. After --, every argument is positional.
        while let Some(arg) = args.next() {
            if !literal {
                match arg.to_str() {
                    Some("--") => {
                        literal = true;
                        continue;
                    }
                    Some("--json") => {
                        self.json = true;
                        continue;
                    }
                    Some("--help" | "-h") => {
                        self.help = true;
                        continue;
                    }
                    Some("--version" | "-V") => {
                        self.version = true;
                        continue;
                    }
                    Some("--preview") => {
                        self.preview = true;
                        continue;
                    }
                    Some("--resume") => {
                        self.resume = true;
                        continue;
                    }
                    Some("--fresh") => {
                        self.fresh = true;
                        continue;
                    }
                    Some("--write") => {
                        if std::mem::replace(&mut self.write, true) {
                            problem.get_or_insert("Specify --write only once");
                        }
                        continue;
                    }
                    Some(flag @ ("--expect" | "--expect-lines")) => {
                        use super::draft::Expected;
                        // A leading minus belongs to a decimal, but an option
                        // such as --json must still be parsed on a usage error.
                        let value = args.next_if(|v| {
                            let b = v.as_encoded_bytes();
                            !b.starts_with(b"-") || b.get(1).is_some_and(u8::is_ascii_digit)
                        });
                        match value.and_then(|v| v.into_string().ok()) {
                            Some(number) if self.expected.is_none() && !number.is_empty() => {
                                self.expected = Some(if flag == "--expect" {
                                    Expected::Number(number)
                                } else {
                                    Expected::Lines(number)
                                });
                            }
                            _ => {
                                problem.get_or_insert(super::draft::USAGE);
                            }
                        }
                        continue;
                    }
                    Some(flag @ ("--input" | "--as")) => {
                        let field = if flag == "--input" {
                            &mut self.input
                        } else {
                            &mut self.input_env
                        };
                        let value = args.next_if(|v| !v.as_encoded_bytes().starts_with(b"-"));
                        match value.and_then(|v| v.into_string().ok()) {
                            Some(value) if field.is_none() && !value.is_empty() => {
                                *field = Some(value)
                            }
                            _ => {
                                problem.get_or_insert(super::draft::USAGE);
                            }
                        }
                        continue;
                    }
                    Some("--from") => {
                        let source = args.next_if(|v| !v.as_encoded_bytes().starts_with(b"-"));
                        match source.and_then(|value| value.into_string().ok()) {
                            Some(value) if self.bag_source.is_none() => {
                                self.bag_source = Some(value)
                            }
                            _ => {
                                problem
                                    .get_or_insert("Specify --from once with the source Bag name");
                            }
                        }
                        continue;
                    }
                    Some("--wheel-dir") => {
                        let path = args.next_if(|v| !v.as_encoded_bytes().starts_with(b"-"));
                        match path.filter(|v| !v.is_empty()) {
                            Some(path) if self.wheel_dir.is_none() => {
                                self.wheel_dir = Some(path.into())
                            }
                            Some(_) => {
                                problem.get_or_insert("Specify --wheel-dir only once");
                            }
                            None => {
                                problem.get_or_insert("Expected a directory after --wheel-dir");
                            }
                        }
                        continue;
                    }
                    Some("--wheel") => {
                        let path = args.next_if(|v| !v.as_encoded_bytes().starts_with(b"-"));
                        match path.filter(|v| !v.is_empty()) {
                            Some(path) if self.wheels.len() < 16 => self.wheels.push(path.into()),
                            Some(_) => {
                                problem.get_or_insert("Specify at most 16 local wheels");
                            }
                            None => {
                                problem.get_or_insert("Expected a local file path after --wheel");
                            }
                        }
                        continue;
                    }
                    Some("--non-interactive") => {
                        self.non_interactive = true;
                        continue;
                    }
                    Some("--offline") => continue,
                    Some(flag @ ("--raw" | "--expanded" | "--tree")) => {
                        use super::show::Mode;
                        let view = match flag {
                            "--raw" => Mode::Raw,
                            "--expanded" => Mode::Expanded,
                            _ => Mode::Tree,
                        };
                        if self.view.replace(view).is_some() {
                            problem.get_or_insert("Choose one of --raw, --expanded or --tree");
                        }
                        continue;
                    }
                    Some("--expand") => {
                        self.history.expand = true;
                        continue;
                    }
                    Some("--through") => {
                        let value = args.next_if(|v| !v.as_encoded_bytes().starts_with(b"-"));
                        if let Err(message) = self.history.set_through(value.as_deref()) {
                            problem.get_or_insert(message);
                        }
                        continue;
                    }
                    Some(flag @ ("--case" | "--target")) => {
                        let field = if flag == "--case" {
                            &mut self.case
                        } else {
                            &mut self.target
                        };
                        let value = args.next_if(|v| !v.as_encoded_bytes().starts_with(b"-"));
                        if let Err(message) = set_name(field, value.as_deref()) {
                            problem.get_or_insert(message);
                        }
                        continue;
                    }
                    _ if arg.as_encoded_bytes().starts_with(b"-") => {
                        problem.get_or_insert("Unknown option. See slingy --help");
                        continue;
                    }
                    _ => {}
                }
            }
            if let Err(message) = self.positional(arg, literal) {
                problem.get_or_insert(message);
            }
        }
        if let Some(message) = problem {
            return Err(message);
        }
        self.validate()
    }

    fn validate(&self) -> Result<(), &'static str> {
        use super::show::Mode;
        if self.bag_source.is_some()
            && (self.action != Some(Command::Bag)
                || !self.bag.first().is_some_and(|s| s == "create"))
        {
            return Err("Use --from only with slingy bag create NAME");
        }
        if self.dashboard && (self.version || self.preview || self.json || self.non_interactive) {
            return Err(super::dashboard::USAGE);
        }
        if self.action == Some(Command::Bag) && !self.help {
            super::bag::query(self)?;
        }
        if self.action == Some(Command::Draft) {
            if self.write && (self.preview || self.non_interactive || self.json) {
                return Err(
                    "Use --write in a foreground terminal without --preview, --non-interactive or --json",
                );
            }
            if !self.help && (self.script.is_none() || self.expected.is_none()) {
                return Err(super::draft::USAGE);
            }
            if !self.help && self.input.is_some() != self.input_env.is_some() {
                return Err("Use --input FILE and --as NAME together to declare a local input");
            }
            if self.json && !self.help {
                return Err("A draft contains source text. Omit --json to print it");
            }
        } else if self.expected.is_some()
            || self.input.is_some()
            || self.input_env.is_some()
            || self.write
        {
            return Err(
                "Use --expect, --expect-lines, --input, --as and --write only with slingy draft",
            );
        }
        if self.view.is_some() && self.action != Some(Command::Show) {
            return Err("Use --raw, --expanded and --tree only with slingy show");
        }
        if self.action == Some(Command::Show) && !self.help {
            if self.view == Some(Mode::Expanded) && self.focus.is_some() {
                return Err(
                    "Use --expanded for the whole definition or show @name for a declaration",
                );
            }
            if self.json && matches!(self.view, Some(Mode::Raw | Mode::Expanded)) {
                return Err("Use slingy show --json for structure. Omit --json for source text");
            }
        }
        if self.action == Some(Command::History) {
            self.history.query()?;
        } else if self.history.expand || self.history.through.is_some() {
            return Err("Use --expand and --through only with slingy history");
        }
        if !matches!(
            self.action,
            Some(Command::Plan | Command::Doctor | Command::Run | Command::Restore)
        ) && (self.case.is_some() || self.target.is_some())
        {
            return Err("Use --case and --target only with plan, doctor, run or restore");
        }
        if self.action != Some(Command::Run)
            && (self.fresh || !self.wheels.is_empty() || self.wheel_dir.is_some())
        {
            return Err("Use --fresh, --wheel and --wheel-dir only with slingy run");
        }
        if self.wheel_dir.is_some() && !self.wheels.is_empty() {
            return Err("Choose either --wheel-dir DIR or one --wheel PATH per locked package");
        }
        if self.action == Some(Command::Restore) && self.checkpoint.is_none() && !self.help {
            return Err("Choose a checkpoint to restore, such as slingy restore H4");
        }
        if self.version && (self.action.is_some() || self.help) {
            return Err("Use --version on its own");
        }
        if self.resume && self.action != Some(Command::Init) {
            return Err("Use --resume only with slingy init");
        }
        if self.resume && self.preview {
            return Err("Choose either slingy init --preview or slingy init --resume");
        }
        if matches!(self.action, Some(Command::Run | Command::Restore))
            && !self.preview
            && !self.help
            && (self.json || self.non_interactive)
        {
            return Err(
                "Running or restoring needs an interactive review. Add --preview for JSON or unattended inspection",
            );
        }
        if self.action == Some(Command::Init)
            && !self.preview
            && !self.help
            && (self.json || self.non_interactive)
        {
            if self.resume {
                return Err(
                    "Run slingy init --resume [DIRECTORY] in a foreground terminal without --json or --non-interactive",
                );
            }
            return Err(
                "Registration needs an interactive review. Use slingy init --preview [DIRECTORY] for JSON or unattended inspection",
            );
        }
        Ok(())
    }

    fn positional(&mut self, arg: OsString, literal: bool) -> Result<(), &'static str> {
        match self.action {
            None if self.dashboard => return Err(super::dashboard::USAGE),
            None if arg == "dashboard" => self.dashboard = true,
            None => {
                self.action = Some(match arg.to_str() {
                    Some("init") => Command::Init,
                    Some("draft") => Command::Draft,
                    Some("bag") => Command::Bag,
                    Some("show") => Command::Show,
                    Some("inspect") => Command::Inspect,
                    Some("validate") => Command::Validate,
                    Some("plan") => Command::Plan,
                    Some("doctor") => Command::Doctor,
                    Some("run") => Command::Run,
                    Some("restore") => Command::Restore,
                    Some("history") => Command::History,
                    _ => {
                        return Err(
                            "Expected dashboard, init, draft, inspect, show, validate, plan, doctor, run, restore, bag or history. See slingy --help",
                        );
                    }
                });
            }
            Some(Command::Restore) if self.checkpoint.is_none() => {
                self.checkpoint = Some(super::history::number(&arg)?);
            }
            Some(Command::Plan | Command::Doctor | Command::Run | Command::Restore) => {
                set_name(&mut self.task, Some(&arg))?;
            }
            Some(Command::History) => self.history.push(arg)?,
            Some(Command::Bag) => {
                if self.bag.len() >= 2 {
                    return Err(super::bag::USAGE);
                }
                self.bag
                    .push(arg.into_string().map_err(|_| super::bag::USAGE)?);
            }
            Some(Command::Draft) => {
                if self.script.is_some() {
                    return Err(super::draft::USAGE);
                }
                self.script = Some(arg.into_string().map_err(|_| super::draft::USAGE)?);
            }
            Some(Command::Show) if !literal && arg.as_encoded_bytes().starts_with(b"@") => {
                if self.focus.is_some() {
                    return Err("Choose one declaration with slingy show @name");
                }
                set_name(&mut self.focus, Some(&arg))?;
            }
            Some(Command::Init | Command::Inspect | Command::Validate | Command::Show) => {
                if self.directory.is_some() {
                    return Err("Choose one project directory");
                }
                self.directory = Some(arg.into());
            }
        }
        Ok(())
    }
}

fn set_name(field: &mut Option<String>, arg: Option<&OsStr>) -> Result<(), &'static str> {
    if field.is_some() {
        return Err("Specify the task, case and target at most once each");
    }
    let arg = arg.ok_or("Expected a name after --case or --target")?;
    let raw = arg.to_str().ok_or("Expected a UTF-8 name")?;
    let name = raw.strip_prefix('@').unwrap_or(raw);
    if !(1..=64).contains(&name.len())
        || !name.as_bytes()[0].is_ascii_lowercase()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err("Expected a Slingy name matching [a-z][a-z0-9_-]{0,63}");
    }
    *field = Some(name.to_owned());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Options, &'static str> {
        let mut options = Options::default();
        options.parse(args.iter().map(OsString::from))?;
        Ok(options)
    }

    #[test]
    fn show_distinguishes_a_named_item_from_a_literal_directory() {
        use crate::show::Mode;
        let selected = parse(&["--tree", "show", "demo", "@build"]).unwrap();
        assert_eq!(selected.action, Some(Command::Show));
        assert_eq!(selected.view, Some(Mode::Tree));
        assert_eq!(selected.directory.unwrap(), PathBuf::from("demo"));
        assert_eq!(selected.focus.as_deref(), Some("build"));
        let literal = parse(&["show", "@build", "--", "@folder"]).unwrap();
        assert_eq!(literal.focus.as_deref(), Some("build"));
        assert_eq!(literal.directory.unwrap(), PathBuf::from("@folder"));
        assert!(parse(&["show", "--", "--raw"]).unwrap().view.is_none());
        for bad in [
            &["show", "--expanded", "--expanded"][..],
            &["show", "--raw", "--tree"],
            &["show", "--json", "--expanded"],
            &["show", "@a", "@b"],
            &["show", "--case", "a"],
            &["show", "--through", "H1"],
            &["inspect", "--raw"],
            &["history", "--tree"],
            &["init", "--expanded"],
        ] {
            assert!(parse(bad).is_err());
        }
    }

    #[test]
    fn unattended_init_requires_preview_and_never_treats_a_literal_path_as_a_flag() {
        for args in [
            &["init"][..],
            &["init", "private-path"],
            &["init", "--offline", "--non-interactive"],
        ] {
            let mut options = Options::default();
            let args = args.iter().copied().chain(["--json"]).map(OsString::from);
            let error = options.parse(args).unwrap_err();
            assert!(error.contains("slingy init --preview"));
            assert!(!error.contains("private-path"));
            assert!(options.json && !options.preview);
        }
        assert!(parse(&["init", "--help"]).unwrap().help);
        assert!(parse(&["-h", "init"]).unwrap().help);
        let literal = parse(&["init", "--", "--preview"]).unwrap();
        assert!(!literal.preview);
        assert_eq!(literal.directory, Some(PathBuf::from("--preview")));
        assert!(parse(&["init", "--non-interactive"]).is_err());
        assert!(!parse(&["init", "--offline"]).unwrap().preview);
    }

    #[test]
    fn init_preview_accepts_one_literal_directory_and_no_task_selectors() {
        let current = parse(&["init", "--preview"]).unwrap();
        assert_eq!(current.action, Some(Command::Init));
        assert!(current.preview && current.directory.is_none());
        let options = parse(&["--preview", "init", "--json", "--", "--target"]).unwrap();
        assert_eq!(options.directory, Some(PathBuf::from("--target")));
        assert!(options.preview && options.json && options.target.is_none());
        let named = parse(&[
            "init",
            "folder",
            "--offline",
            "--preview",
            "--non-interactive",
        ])
        .unwrap();
        assert_eq!(named.directory, Some(PathBuf::from("folder")));
        for args in [
            ["init", "--preview", "one", "private-path"],
            ["init", "--preview", "--target", "private-name"],
            ["--case", "private-name", "init", "--preview"],
        ] {
            assert!(!parse(&args).err().unwrap().contains("private"));
        }
    }

    #[test]
    fn resume_only_accepts_interactive_init_or_help() {
        let current = parse(&["init", "--resume"]).unwrap();
        assert_eq!(current.action, Some(Command::Init));
        assert!(current.resume && !current.preview && current.directory.is_none());
        let named = parse(&["--resume", "init", "--offline", "--", "--preview"]).unwrap();
        assert!(named.resume && !named.preview);
        assert_eq!(named.directory, Some(PathBuf::from("--preview")));
        let literal = parse(&["init", "--preview", "--", "--resume"]).unwrap();
        assert!(literal.preview && !literal.resume);
        assert_eq!(literal.directory, Some(PathBuf::from("--resume")));
        assert!(parse(&["init", "--resume", "-h", "--json"]).unwrap().help);
        for args in [
            &["--resume"][..],
            &["--resume", "inspect"],
            &["validate", "--resume"],
            &["plan", "--resume"],
            &["doctor", "--resume"],
            &["init", "--preview", "--resume"],
            &["init", "--resume", "--non-interactive"],
            &["--json", "init", "--resume"],
            &["init", "--resume", "--case", "private"],
            &["init", "--resume", ".", "private"],
        ] {
            assert!(!parse(args).err().unwrap().contains("private"));
        }
    }

    #[test]
    fn plan_accepts_task_references_and_interleaved_flags() {
        let options = parse(&[
            "--preview",
            "plan",
            "--case",
            "@small",
            "--json",
            "@run_1",
            "--offline",
            "--target",
            "linux-arm64",
            "--non-interactive",
        ])
        .unwrap();
        assert_eq!(options.action, Some(Command::Plan));
        assert_eq!(options.task.as_deref(), Some("run_1"));
        assert_eq!(options.case.as_deref(), Some("small"));
        assert_eq!(options.target.as_deref(), Some("linux-arm64"));
        assert!(options.json && options.preview && options.directory.is_none());
        assert!(parse(&["plan"]).unwrap().task.is_none());
        assert!(parse(&["plan", "--help"]).unwrap().help);
    }

    #[test]
    fn run_and_restore_share_task_selectors_but_only_run_can_build_fresh_or_supply_wheels() {
        let run = parse(&[
            "run",
            "--wheel",
            "one.whl",
            "--case",
            "@tiny",
            "@job",
            "--target",
            "mac",
            "--wheel",
            "./two files/pkg.whl",
            "--fresh",
        ])
        .unwrap();
        assert_eq!(run.action, Some(Command::Run));
        assert_eq!(run.task.as_deref(), Some("job"));
        assert_eq!(run.case.as_deref(), Some("tiny"));
        assert_eq!(run.target.as_deref(), Some("mac"));
        assert_eq!(
            run.wheels,
            [
                PathBuf::from("one.whl"),
                PathBuf::from("./two files/pkg.whl")
            ]
        );
        assert!(run.fresh && run.checkpoint.is_none() && !run.preview);
        let restore = parse(&[
            "restore",
            "--case",
            "tiny",
            "H4",
            "job",
            "--target",
            "@mac",
            "--preview",
            "--json",
        ])
        .unwrap();
        assert_eq!(restore.action, Some(Command::Restore));
        assert_eq!(restore.checkpoint, Some(4));
        assert_eq!(restore.task, run.task);
        assert_eq!(restore.case, run.case);
        assert_eq!(restore.target, run.target);
        assert!(restore.preview && restore.json && !restore.fresh && restore.wheels.is_empty());
        assert!(parse(&["restore", "H1"]).unwrap().task.is_none());
        assert!(parse(&["run"]).unwrap().task.is_none());
    }

    #[test]
    fn run_and_restore_require_interactive_review_except_for_preview_and_help() {
        for flag in ["--json", "--non-interactive"] {
            for args in [vec!["run", flag], vec!["restore", "H3", flag]] {
                assert!(parse(&args).err().unwrap().contains("--preview"));
                let mut preview = args;
                preview.push("--preview");
                assert!(parse(&preview).unwrap().preview);
            }
            for action in ["run", "restore"] {
                assert!(parse(&[flag, action, "--help"]).unwrap().help);
            }
        }
    }

    #[test]
    fn checkpoint_syntax_and_local_wheel_limits_fail_closed_without_echoing_paths() {
        let mut paths = vec!["run"];
        for _ in 0..16 {
            paths.extend(["--wheel", "private.whl"]);
        }
        assert_eq!(parse(&paths).unwrap().wheels.len(), 16);
        paths.extend(["--wheel", "private.whl"]);
        for args in [
            paths.as_slice(),
            &["run", "--wheel"],
            &["run", "--wheel", ""],
            &["run", "--wheel", "--fresh"],
            &["run", "--resume"],
            &["run", "job", "other"],
            &["restore"],
            &["restore", "job", "H4"],
            &["restore", "H01"],
            &["restore", "H0"],
            &["restore", "H9223372036854775808"],
            &["restore", "H1", "H2"],
            &["restore", "H1", "--fresh"],
            &["restore", "H1", "--wheel", "private.whl"],
            &["plan", "--fresh"],
            &["--wheel", "private.whl", "init"],
        ] {
            let mut options = Options::default();
            let args = args
                .iter()
                .copied()
                .chain(["--json", "--preview"])
                .map(OsString::from);
            let message = options.parse(args).unwrap_err();
            assert!(options.json);
            assert!(!message.contains("private"));
        }
    }

    #[test]
    fn rejects_repeated_missing_and_incompatible_selectors() {
        for args in [
            &["plan", "a", "b"][..],
            &["plan", "--case", "a", "--case", "@a"],
            &["plan", "--target", "a", "--target", "b"],
            &["plan", "--case"],
            &["plan", "--target", "--case", "a"],
            &["inspect", "--target", "a"],
            &["--case", "a", "validate"],
            &["--target", "a"],
            &["plan", "--version"],
        ] {
            let mut options = Options::default();
            let args = args.iter().copied().chain(["--json"]).map(OsString::from);
            assert!(options.parse(args).is_err());
            assert!(options.json);
        }
    }

    #[test]
    fn names_follow_definition_limits_and_bad_arguments_stay_private() {
        assert!(parse(&["plan", &format!("@{}", "a".repeat(64))]).is_ok());
        for name in [
            "",
            "@",
            "@@x",
            "1x",
            "x.y",
            "A",
            "_x",
            "a/secret",
            "é",
            &"a".repeat(65),
        ] {
            for args in [
                &["plan", name][..],
                &["plan", "a", "--case", name],
                &["plan", "a", "--target", name],
            ] {
                assert!(!parse(args).err().unwrap().contains("secret"));
            }
        }
    }

    #[test]
    fn literal_directories_can_have_option_names() {
        let options = parse(&["inspect", "--", "--json"]).unwrap();
        assert_eq!(options.directory, Some(PathBuf::from("--json")));
        assert!(!options.json);
        let options = parse(&["--json", "validate", "--", "--target"]).unwrap();
        assert_eq!(options.directory, Some(PathBuf::from("--target")));
        assert!(options.json);
        assert!(parse(&["plan", "--", "--case"]).is_err());
    }
}

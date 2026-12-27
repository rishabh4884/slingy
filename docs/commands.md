# Command line and Control Rooms

## Available today

Install the experimental CLI from the [official Homebrew tap](https://github.com/rishabh4884/homebrew-tap) with `brew install rishabh4884/tap/slingy`. Check the installed version with `slingy --version`. Use `brew update` and `brew upgrade rishabh4884/tap/slingy` to pick up a newer release. This guide tracks the development branch, which can be ahead of the tap.

To build the current branch and inspect Slingy itself, run

```sh
cargo build --locked --bin slingy
./target/debug/slingy inspect .
```

Cargo may download build dependencies. Building bundled SQLite, Tree-sitter and the Python grammar requires a C compiler. Inspection and previews leave project code idle. For JSON or unattended use, add `--preview` to `init`, `run`, `restore`, `bag create` and `bag check`. Only `run`, `restore` and `bag check` can execute a task.

| Command | What it checks |
| --- | --- |
| `slingy dashboard` | [Explore Main and your experiments](#use-the-dashboard) in a foreground terminal. |
| `slingy inspect [DIRECTORY]` | Looks for a Git marker, a [Slingy definition](language.md), `pyproject.toml`, `Cargo.toml` and Python imports. Works before a project has a `.slingy` file. |
| `slingy show [@NAME] [DIRECTORY]` | [Read the definition](#read-a-slingy-definition) or find a declaration across included modules. |
| `slingy draft SCRIPT.py --expect NUMBER [--write]` | [Propose a check](#start-with-one-python-file) for a standalone script. Add `--write` to review and save a new file. |
| `slingy draft SCRIPT.py --expect-lines N [--input FILE --as NAME]` | Count output lines. Either kind of check can use one local input. |
| `slingy init --preview [DIRECTORY]` | Reviews the selected folder as a candidate for Main, flags enclosing project markers and identifies local package sources, private inputs and secrets. |
| `slingy init [DIRECTORY]` | Asks for [local approval](#register-the-folder-as-main) to register the original folder with existing definitions or one new draft. |
| `slingy init --resume [DIRECTORY]` | [Check interrupted setup](#resume-interrupted-setup) and review any remaining action in a foreground terminal. |
| `slingy validate [DIRECTORY]` | Requires `.slingy`. Checks its syntax, included modules, typed references and declared files. Reads supported native metadata linked by the definition. |
| `slingy plan [TASK] [--case INPUT] [--target TARGET]` | Reviews one workload in the current project. Shows the selected requirements, checks, known blockers and effects to review before a run. |
| `slingy doctor [TASK] [--case INPUT] [--target TARGET]` | Diagnoses the selected task, compares the local platform with the requested target and suggests what to investigate. |
| `slingy run [TASK] [--fresh] [--wheel-dir DIR]` | [Test a trusted Python task](#verify-a-python-task) offline. You can also [supply individual wheels](#where-do-packages-come-from). Choose whether to activate a passing checkpoint. |
| `slingy restore H1 [TASK]` | Test a previous environment with current files before switching. |
| `slingy history [--expand] [--through H4]` | [Lists local environment checkpoints](#inspect-environment-history) for the current Main. |
| `slingy history show H4` | Shows one recorded change and when this environment was first selected. |
| `slingy history diff H3 H4` | Compares two recorded environments and their verification inputs. |
| `slingy bag create NAME [--from SOURCE] [--preview]` | [Review and copy saved files](#try-a-change-in-a-bag) from an idle Main or experiment outside Git. |
| `slingy bag list` | Lists Main and the names of its editable copies. |
| `slingy bag path NAME` | Displays the folder in the foreground terminal. Use `main` for the original. |
| `slingy bag diff NAME` | Compare the current files in Main and a named workspace. |
| `slingy bag check NAME [--preview]` | [Run a trusted experiment](#check-an-experiment) once without selecting a checkpoint. |

All commands default to the current directory. Use `--` before a directory name that starts with a dash. Bare `slingy` shows help. Use `--version` to identify the build.

### Use the dashboard

Run `slingy dashboard` in the project folder. Type one key and press Enter. The first screen shows registration, the last selected checkpoint and available Bags. A checkpoint records a past result. Preview or run the current files before relying on that result.

| Key | From Main | Inside a numbered Bag |
| --- | --- | --- |
| `s`, `t`, `d`, `v` | Inspect dependencies, follow the tree, read the root source or validate Main | The same views for the experiment |
| `p` | Preview a run | Preview a one-off check |
| `R` | Review a trusted run in registered Main | Review a trusted Bag check |
| `i`, `A` | Preview setup or review registration | Unavailable |
| `h` | View expanded checkpoint history | Unavailable |
| `f`, `w` | Unavailable | Compare with Main or show the private path |
| `c`, `C` | Preview or review a new copy from Main | Preview or review a copy of this experiment |

Use `b` to go back, `.` to refresh and `q` to quit. Type `?` for help. A capital letter opens the same review as the corresponding CLI command. The menu selection alone never grants approval. An empty answer at an approval prompt cancels that operation. The dashboard leaves terminal settings intact and keeps paths and source in your terminal scrollback. Use a private terminal. The current control room has no shell tabs.

### Start with one Python file

Run `slingy draft job.py --expect 42` in the folder containing your script. Slingy prints a complete definition for one CPython 3 task with a ten-second timeout. The check accepts exactly the number you supplied. Slingy validates the proposal without running Python. Use an ordinary decimal such as `-3.25` without an exponent. Choose a root-level `.py` filename containing ASCII letters, digits, underscores or hyphens, with no leading hyphen.

Add `--write` to see the destination and full text. Press Enter to cancel. After approval Slingy rechecks the script, looks for a [competing Git definition](architecture.md#what-if-git-still-has-the-definition) and creates `.slingy` only if the name is free. Keep the project idle. If interrupted, preserve any `.slingy-draft-*` and check the files before retrying. Avoid redirecting output into `.slingy` because the shell can truncate the file before Slingy starts.

The definition includes your expected value. Check it before sharing. Nothing is staged in Git or registered. Continue with `slingy init` and `slingy run --preview`. Drafts have no JSON form. Saving requires a foreground terminal without `--preview` or `--non-interactive`.

For a script that prints one line per record, try `slingy draft job.py --expect-lines 2 --input records.bin --as DATA`. A line count from 0 through 65,536 checks the shape of the output. Use `--expect` instead if the value matters. Either can include `--write`.

The local input must be a separate, existing file in the same folder. Choose an unreserved uppercase variable name such as `DATA`. In the script, open `os.environ["DATA"]` for sequential reading. Drafting records the filename and variable name without reading the contents. Every approved run supplies the current bytes through `/dev/stdin`, up to 1 MiB. Anyone recreating this setup needs their own access to the file.

### Try a change in a Bag

Work from the original, registered Main. Keep it idle throughout the review and copy, including editors, databases and background writers. **Preview reads all saved files**, including hidden files and local secrets. It reports counts and the space needed without displaying filenames or copying anything.

```sh
slingy bag create experiment --preview
slingy bag create experiment
slingy bag list
slingy bag path experiment
slingy bag diff experiment
```

The second command reviews each path and asks for a one-time phrase. Press Enter to cancel. After approval Slingy rechecks the source and the selected checkpoint before publishing the copy. You can edit either folder without changing the other. Open only the reported workspace folder in your editor. Its parent holds private records. External tools still run with your normal account permissions.

- Choose 1–48 lowercase ASCII letters, digits, hyphens or underscores. Start with a letter. `main` is reserved.
- This release supports ordinary files outside Git, on one volume, up to 4,096 files, 1,024 subdirectories, 16 levels and 256 MiB. Links, special files and [unsupported metadata](architecture.md#what-can-slingy-copy-from-main-today) block copying. Budget for a full copy plus filesystem overhead.
- `bag list --json` includes names. `bag create NAME --preview --json` includes counts and space estimates. Creation and path display require a foreground terminal. Invalid arguments return 2, cancellation or a missing terminal returns 4, and a blocked copy returns 7.
- Copies survive closing the terminal. An interruption can leave private files. If a binding is incomplete or damaged, Slingy stops listing and creating workspaces. Preserve both folders for inspection. There is no automatic cleanup.

**Trying another variation.** To keep exploring an experiment while preserving your first approach, run `slingy bag create variation --from experiment --preview` from Main. Omit `--preview` to review and copy the experiment’s current files, including edits made after creation. Keep both folders idle. You can edit all three folders independently. Omitting `--from` starts from Main.

**Comparing the two folders.** Run `slingy bag diff experiment` from Main while both folders are idle. It reads both trees, including hidden files. Added means present only in the experiment. Removed means present only in Main. Modified covers different bytes, owner execute permission or a change between file and directory. Empty directories count. Timestamps do not. Either folder could have changed since creation. This comparison always uses Main, even when you created the Bag from another experiment.

The foreground terminal shows escaped relative paths. JSON, unattended and redirected output give counts only. In JSON, `diff.added`, `diff.removed` and `diff.modified` describe the differences. `changed: false` means the command left both folders untouched.

### Check an experiment

From Main run `slingy bag check experiment --preview`. This reads the experiment’s definition and script. It leaves the input contents unread, Python idle and session storage untouched. JSON reports the number of checks, input presence and time limit.

Run `slingy bag check experiment` to see the paths and review a one-off trial. Keep both folders idle. Only approve scripts you trust. The worker uses the [restricted system Python](#what-can-run) with the standard library, one unambiguous task and at most one local input stream. The experiment’s own checks decide whether it passes. If you edited the definition, review that change too.

One approval covers the interpreter probe, reading the selected files, private session records and the run. Passing output appears escaped in the foreground terminal, up to 4 KiB. A failed check leaves the task output private. Main keeps its files, active checkpoint and history. No environment is activated in the experiment. An interrupted session can block new checks and comparisons. Preserve the files for recovery.

Separate package environments, Git state, promotion and managed deletion are still planned. Use `run`, `restore` and `history` from Main.

### Read a Slingy definition

Use `slingy show` from the project root or give a directory, as in `slingy show --tree ./project`. This works before registration, with no account lookup, package manager or task launch. Only the root and explicitly included definition files are needed.

| Command | What you see |
| --- | --- |
| `slingy show` | The root `.slingy`, with syntax highlighting on a colour terminal. Works while you are editing incomplete syntax. |
| `slingy show --raw` | Unstyled root text. Pipe or redirect it for the exact UTF-8 bytes, including the original line endings and final newline if present. |
| `slingy show --expanded` | One view with each include replaced by its module’s contents. Comment markers identify file boundaries. Shared modules appear once at first use. |
| `slingy show --tree` | Tasks, the declarations they use and their checks. Shared branches expand once. Standalone declarations remain visible. |
| `slingy show @compare` | The defining file, line and column of the name, followed by the declaration. Substitute any name you see in the tree. |
| `slingy show --tree @compare` | Just that branch and its direct consumers. For example, focus on a runtime to see which tasks need it. |
| `slingy show --raw @compare` | Just the declaration from its keyword through its closing brace, without the location banner. |

The root view works even when a module is missing. Named, expanded and structural views need a valid definition graph. They can resolve names before the referenced scripts, data and manifests arrive. Use `slingy validate` to check those files separately. A directory beginning with `@` or `-` can follow `--`.

**Source views can reveal private text**, including settings, command arguments and binding labels. They never resolve a secret or open the declared input data. For a structural listing, `slingy show --json` returns the project label, definition paths and each declaration’s kind, name, origin and references. Add `@NAME` to select a single row. Review names and paths before sharing. JSON excludes source values and cannot be combined with `--raw` or `--expanded`.

Pipes, `TERM=dumb` and a nonempty `NO_COLOR` disable highlighting. Terminal output escapes control and invisible formatting characters, including with `--raw`. Normal display also converts CRLF to LF. A redirected raw stream is unescaped, so treat it like the original file.

### Preview a project folder

In a workspace, one service can own its dependencies while the whole checkout shares Git history. Compare the two scopes from Slingy's own checkout.

```sh
./target/debug/slingy init --preview .
./target/debug/slingy init --preview crates/slingy-core
```

The second command inspects the selected crate. It also checks parent directories on the same device for the nearest `.git` and `.slingy` entries. It reports their types and distance without listing the directories, reading parent files or expanding the project. A `.git` file can point elsewhere. Slingy leaves it unopened and makes no claim about the full checkout. Ordinary `inspect` stays inside the selected folder.

The preview reads the working files on disk, including unstaged edits. It leaves the Git index and hooks alone. Git ignore rules do not exclude a file from [passive inspection](#scope-and-privacy). Existing definitions stay in place. Private inputs and secrets are counted by declaration, without resolving their values. An invalid review withholds those counts.

In JSON, `preview` is true and `adoption` accompanies the inspection `report`. Check `adoption.scope` for marker evidence and `definition_action` for the recommendation. A missing definition, an uncertain project boundary and an unreadable definition have distinct outcomes. The preview creates no registration or files, stages nothing and grants no permissions.

The preview groups [local package sources](#can-a-teammate-obtain-the-same-package) by manifest. It shows up to five names per group. In JSON, `adoption.bindings.local_packages` contains all the groups found, each with `manifest` and `names`. A local source alone never suppresses a draft.

### Review a proposed definition

When the selected folder has no `.slingy` and one clear package set, `init --preview` can show the first lines of a [Slingy definition](language.md). It uses the project name and runtime requirement from the manifest and links the package set to its native lock. It leaves dependencies in their original files. A task command and a check still need evidence from the developer.

| Files | Evidence for the draft |
| --- | --- |
| `pyproject.toml` and `uv.lock` | A static, supported numeric `requires-python` constraint that overlaps the lock's range if present. A local `.python-version` cannot supply it. |
| `Cargo.toml` and `Cargo.lock` | A direct numeric `package.rust-version`, used as a minimum. A workspace default cannot supply it. |

The preview checks for versioned lock entries by name for ordinary direct dependencies. Without those dependencies it looks for the project's own name. Matches cannot establish freshness or compatibility. Review the lock before relying on it.

Slingy withholds a draft for existing definitions, uncertain folder boundaries, workspace declarations and multiple manifests. A single package can still depend on a workspace through inherited Cargo fields or a uv source. A Python build backend can also supply dependencies dynamically. These cases need review before Slingy can propose a standalone definition.

Before suggesting uv, Slingy checks for Poetry configuration and the presence of `poetry.lock`, `pdm.lock`, `Pipfile.lock` or `pylock.toml`. It never opens those competing locks. These checks cannot identify every package manager.

Before showing a draft, Slingy repeats the review. A changed package source can invalidate it even when the package names and proposed text stay identical. If a read fails on the first pass, check the diagnostics. If the two passes disagree, repeat the preview after your edits settle.

In JSON, `adoption.draft.path` names the proposed file and `adoption.draft.text` contains its complete text. If `definition_action` is `missing` and inference stops, `adoption.draft_reason` explains why.

### What would setup change?

When Slingy can draft a definition, **If approved** shows the proposed writes. The original folder would become Main. Only the displayed `.slingy` would be added there, provided the name is still free. The registry and draft staging area would live outside the project.

For example, you might have staged the removal of `.slingy`. The preview can still show a draft because it leaves Git metadata unopened. A [separate check after approval](architecture.md#what-if-git-still-has-the-definition) would see the file in the last commit and stop creation. Setup leaves Git staging and hooks alone.

**Setup blocked** can appear even without a local `.git` directory. For example, a terminal with [`GIT_INDEX_FILE`](https://git-scm.com/docs/git) set may use a different staging file. Slingy lists the relevant variable names in `git_overrides`, leaves their values private and never follows the supplied paths. Check which checkout and staging file you meant to use before repeating the preview. A successful preview can still describe a blocked setup.

In JSON, `adoption.setup` appears only with a draft. `definition.bytes` counts the UTF-8 bytes of the proposed text. It excludes private storage. The fields `git_index`, `git_head` and `git_packed_metadata` are `check_after_approval` for a local Git directory and `no_marker` otherwise. A fresh clone can keep branch names and object locations in shared tables. The check may need to read those tables to find the current commit and its top-level directory listing. Both `storage_selected` and `approved` are false.

### Register the folder as Main

Use a terminal you control and an idle, ordinary local checkout. Start with a standalone Python or Rust project that qualifies for a draft, or [a project that already has definitions](#register-a-project-that-already-has-definitions). Keep other tools from changing Git or the project layout during registration.

```sh
slingy init --preview
slingy init
slingy validate
```

The second command makes a fresh review. Check both absolute paths on the terminal, the proposed draft or existing definition list, and any local package warnings. **Press Enter to cancel** or type the one-time phrase shown to approve. Piped replies, a previous preview and a plain `yes` cannot approve setup. The phrase helps prevent accidental input. Anyone who controls the terminal can answer it.

For a new draft, Slingy checks after approval that the review still applies and that Git has no competing definition. It stages the draft privately, adds the file without overwriting anything and registers the original folder as Main. The new file stays untracked in an ordinary Git checkout. Slingy leaves your Git staging alone. **The environment stays unverified.** Validation checks the definition. Tasks, packages and services still need separate preparation and checks.

Registration has stricter [local storage checks](architecture.md#who-can-create-the-first-state-folder) than a preview. Run it without elevated privileges. Your home must agree with your OS account. An absolute Linux `XDG_STATE_HOME` must already exist within that home. Slingy makes no network requests, including with `--offline`. Interactive setup and `history` ask the OS about the signed-in account, which can involve your organisation's directory service. Project inspection and setup preview skip that lookup.

If a folder fails a permissions check, Slingy identifies the folder by its role and explains which rule failed. For example, a project under a group-writable parent can be moved or replaced by another user. Choose a private checkout on a supported local volume. Slingy leaves existing permissions alone.

If setup stops **after approval**, preserve any new files and private state. A definition on disk alone cannot confirm registration.

### Register a project that already has definitions

Use the same commands in a checkout with a valid root `.slingy`. Slingy follows its explicit includes and reviews the working files, including unstaged edits. The terminal shows the declared project name, definition filenames, counts of private inputs and secrets, and local package warnings. Private bindings remain unresolved. Registration needs a clear project boundary and a name the local registry can store. Nested projects and redirected Git markers need separate review.

Approval lets Slingy check the private registry and, for a new checkout, record Main and reserve an empty private folder outside the project. It leaves project files untouched. No Git index, commit or object reads are needed. If an included module changes during review, even a change to a private binding that stays hidden in the terminal, the approval expires.

Running `slingy init` again can confirm the original registration without creating another Main. Another checkout of the same project gets its own registration. If Slingy finds an unfinished draft installation, use [`slingy init --resume`](#resume-interrupted-setup).

In JSON, `adoption.existing` describes the declared project, definition count and proposed effects. A `preserve` decision alone means the files stay in place. If registration is unavailable, `adoption.existing_reason` explains the restriction.

### Resume interrupted setup

Run `slingy init --resume` in the original folder using the same account and state location. The command first shows both locations and asks to inspect this setup. Opening the registry may let SQLite recover an interrupted transaction. If setup is pending, Slingy also checks the private draft, project inputs and Git metadata. Press Enter at this first prompt to leave the database closed.

| What Slingy finds | What happens next |
| --- | --- |
| The draft is still private | Review the exact draft and local package warnings. Approve moving that file into the project and registering Main, or press Enter to leave it pending. |
| The original `.slingy` is already in place | Review the file and approve registration alone. The existing file stays in place. |
| Registration already finished | Slingy reports the original registration and stops. Run `slingy validate` to check today's definition. |
| The evidence is missing, ambiguous or has changed | Slingy stops. Keep both locations intact and investigate the change. |

For example, if you edit `uv.lock` while the second prompt is open, your approval cannot apply to those new inputs. Slingy leaves your edit in place. You can use `slingy init --preview` to inspect the current working files. The preview never opens the registry or resumes an operation.

The inspection and completion prompts have different one-time phrases. Neither accepts piped input. Recovery cannot be combined with `--preview`, `--json` or `--non-interactive`.

| Exit | Meaning for interactive setup |
| --- | --- |
| `0` | Registered Main or confirmed a previous registration. |
| `2`, `3` | Invalid request or inaccessible folder. |
| `4`, `5` | Declined, no suitable terminal, or setup blocked before approval. |
| `6`, `7` | No eligible draft or matching record, changed inputs or an operation that could not finish. |
| `10` | The move or registration may have taken effect. Inspect before retrying. |

### Where would Slingy keep private state?

**State folder** shows the default location without printing your account name or the value of an environment variable. For example, a project in `~/work` can share a home directory with Slingy. If the project is itself your home directory, the default would put private state inside the project. The preview flags that overlap.

| System | Candidate for the registry and setup records | JSON `storage.source` |
| --- | --- | --- |
| [macOS](https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/FileSystemProgrammingGuide/FileSystemOverview/FileSystemOverview.html) | `~/Library/Application Support/Slingy/state` | `macos_application_support` |
| [Linux with an absolute XDG state directory](https://specifications.freedesktop.org/basedir/latest/) | `$XDG_STATE_HOME/slingy` | `xdg_state_home` |
| Linux with an unset, empty or relative XDG setting | `~/.local/state/slingy` | `linux_home` |

When registration can be proposed, the preview checks directory metadata along one candidate path, including the private `registry` subfolder and project markers. It leaves the database unopened. Storage issues leave the proposal available for review. No directory is created, selected for use or repaired.

Check `storage.status` in the top-level JSON response.

| Status | Meaning |
| --- | --- |
| `needs_creation` | The base directory exists. Creating the missing folders beneath it would need approval. |
| `existing` | Both private directories are present. Their contents and ownership history remain unchecked. |
| `incomplete` | The state folder exists and its registry folder is missing. Investigate before creating anything. |
| `overlap`, `different_volume` | Setup needs separate storage on the checkout volume for the exclusive move. |
| `unavailable` | Check that your home directory or the absolute `XDG_STATE_HOME` you set exists and is accessible. Slingy cannot create that base directory. |
| `unsafe`, `path_limit`, `changed` | Check the location, permissions and path length. Repeat the preview after resolving the issue. |

### Verify a Python task

**Experimental, trusted code only.** Work in the root of a project you control. Run `slingy run --preview` before registration to see whether your task fits. Add a task name, `--case INPUT` or `--target TARGET` to resolve a choice. The same selectors work with `restore`. A preview leaves the interpreter idle and the input contents unread. A restore preview also looks up the checkpoint, without opening the old environment.

1. Register the folder once with [`slingy init`](#register-the-folder-as-main). Review the script, input and any wheels yourself.
2. Run `slingy run`. Check the project and state paths, selected Python, data access, package sources and limits. Press Enter to cancel or type the one-time phrase to approve preparation and execution.
3. Slingy checks the system interpreter against the declared constraints and tests the script in a restricted worker. After a pass the foreground terminal shows the first 4 KiB of escaped stdout and the measurements over **all** stdout. This can reveal data the script prints. Worker error streams stay private. New environments also show [module observations](#which-modules-appeared-during-the-run) separately from the measured output.
4. Approve a new checkpoint only if the result looks right. Cancelling at this point can leave private prepared files. A failed check, a stale approval or a declined switch preserves the previous selection. Identical evidence reuses the current checkpoint without another switch.

#### What can run?

- One CPython 3 script with no arguments, extra project modules, subprocesses, services, hardware requests, secrets or settings. Use a standard library task or the limited wheel path below. A declared target must match this host.
- An optional single local data file up to 1 MiB. Open the path in its declared uppercase environment variable for sequential reading. It points to `/dev/stdin`. The worker gets a stream of approved bytes. It has no grant to browse the project or edit the data.
- One or more [metric checks](language.md) on `stdout.bytes`, `stdout.lines` or [`stdout.number`](#how-can-i-check-the-answer). The line count includes LF characters plus any nonempty final unterminated line. The shortest applicable timeout or 120 seconds, whichever comes first, bounds the trial. More than 64 KiB of stdout or 16 KiB of stderr stops the run.
- A supported system Python and a working OS launcher. On macOS Slingy looks for Apple's Command Line Tools or Xcode Python framework and uses the deprecated `sandbox-exec` launcher. Linux needs `/usr/bin/python3`, Bubblewrap and permission to create isolated namespaces. Slingy stops if the restricted launch fails. There is no unrestricted retry. See the [worker limitations](architecture.md#how-does-the-cli-check-a-python-script).

#### How can I check the answer?

A task that prints `41` instead of `42` still produces one line of the right length. Check the value directly. For a task named `total`, add a check like this to your definition.

```text
check answer {
    for @total
    expect metric "stdout.number" { minimum 42 maximum 42 }
    timeout 10s
}
```

Equal bounds require an exact answer. Different bounds allow a range that includes both endpoints. `42.000` passes this check. `42.000000000000000001` fails. The comparison uses the [decimal digits](language.md#what-can-a-check-expect) the script printed. It cannot recover precision lost inside the calculation.

Print just the number on stdout. Send diagnostics to stderr. Slingy accepts a final LF or CRLF. Extra lines, labels, spaces, scientific notation and non-finite values fail the check. You can combine a numeric check with byte and line counts. The counts include the original line ending.

On failure the terminal identifies the check and withholds the output. A failed recheck or restore leaves Main on its current checkpoint. On success the escaped script output can reveal the number, just as it can reveal any other printed data.

#### Where do packages come from?

A supported `uv` task declares one `pyproject.toml` and one `uv.lock`. Slingy starts with names or matching exact pins in `project.dependencies` and follows unconditional dependencies in the lock. Each selected package needs one `py3-none-any` wheel with a locked SHA-256 and positive size. Some local indexes omit the size. In that case the preview stops before opening an archive.

If selection stops at `Lock package #2, wheel #1`, inspect the first wheel under the second package in `uv.lock`. These positions start at one and include unrelated packages. Use `slingy plan` to see the dependency path. Once selection succeeds, the run preview numbers only the builds the task needs.

Suppose your script uses two libraries that both need `common`. The text preview shows the order to use for `--wheel`. Each selected package counts once, even if it appears on several paths.

```text
1. alpha 1.0   ·   928 bytes   ·   direct
2. beta 1.0   ·   915 bytes   ·   direct
3. common 1.0   ·   886 bytes   ·   required by alpha, beta
```

With `--json`, each entry in `wheel_reasons` corresponds to a wheel in that same order. The third entry here is `{"direct":false,"required_by":[1,2]}`. Numbers refer to the preview, starting at one. A directly declared package can also have parents.

Missing or ambiguous links, conflicting versions, extras, environment markers and source builds can all prevent a run. Use `slingy plan` to inspect the paths. The selection describes the lock. It cannot tell you whether the publisher declared every dependency or which libraries will load at runtime.

If you already have the wheels, put them directly inside a private folder you own, separate from the project and Slingy's storage. Use an owner-only directory (mode `0700` works) and regular files you own, with no links or shared write access.

```sh
slingy run --preview --wheel-dir "$HOME/wheels"
slingy run --wheel-dir "$HOME/wheels"
```

Slingy looks at up to 1,024 entries, including hidden files. It skips subdirectories. For each locked build it needs one matching filename and the expected size. If wheel 3 is missing or ambiguous, run `slingy run --preview` without the directory to identify the package. In this example, check the files for `common 1.0`.

Preview checks metadata only. JSON adds `"wheel_directory":{"matched":3,"verified":false}` and keeps the folder and filenames private. The approval prompt shows the proposed files in lock order. A replacement during approval stops the run even if the bytes are identical.

To choose files individually, supply one `--wheel PATH` per package in preview order instead of `--wheel-dir`. Omit both options to use retained copies. After approval Slingy checks the supplied bytes against the lock and can retain them privately. A damaged file stops the run even if Slingy already has a good copy.

A fresh clone starts with no retained wheels or checkpoints, even on the same computer. If a run reports that **wheel 3** has no retained copy, look up number 3 in the preview. Here it is `common 1.0`. Supply the complete set with one of the options above. The first approved result starts that checkout's own history at `H1`.

No downloads or package manager commands run. The combined limits are 16 wheels, 64 MiB of archives, 4,096 archive entries, 32 MiB per file and 128 MiB unpacked.

#### Why did a wheel pass preview but stop the run?

Preview reads the lock. After approval, Slingy also reads the requirements inside each verified archive. It checks `Requires-Python` against the measured interpreter and `Requires-Dist` against that package's own links in the lock.

Suppose `alpha` says it needs `common>=2`. If the lock links `alpha` to `common 1.0`, Slingy stops before running the script. It also stops if only `beta` lists `common` as a dependency. The error identifies the wheel by its preview number and keeps the private header contents out of logs.

These checks also apply to retained wheels and restores. They accept bare distribution names and stable numeric comparisons using `==`, `<`, `<=`, `>` and `>=`, including comma-separated bounds and patterns like `==1.2.*`.

The current workflow selects no extras. A wheel can still list `charts>=1; extra == "plots"`. That requirement applies only to the optional plotting feature. Slingy counts it as inactive and shows the count after a successful run. A separate unconditional requirement for `charts` still applies.

Unsupported declarations, including compound conditions, direct URLs and prerelease comparisons, can prevent a previously accepted task from running. The active checkpoint stays selected. Review the wheel metadata and lock together before trying another build.

#### What does restore change?

| Command | Effect after successful approval |
| --- | --- |
| `slingy run` | Creates the first environment or rechecks the active one. A changed script or sample can add a checkpoint on the same installed files. |
| `slingy run --fresh` | Prepares a separate environment. Use this for a supported change of builds or runtime. Earlier checkpoints stay available. |
| `slingy restore H1 --preview` | Checks the task scope and recorded selection. Availability and compatibility still need a live trial. |
| `slingy restore H1` | Tests H1's environment against today's files and records a new selection if approved. If that environment is already active, use `slingy run`. |

Restore leaves your code, data, definitions, locks and Git staging untouched. It needs the matching package selection, retained wheels and system runtime. It cannot recreate a deleted interpreter or recover an earlier data file. A change to the worker policy can also require a fresh environment.

Use Ctrl-C to cancel running work. If the controller is forcibly killed, cleanup may remain unconfirmed. Keep the private state intact. Restarting cannot clear an unresolved session automatically. Execution requires a foreground terminal. A declined or unsuccessful run returns 7. An uncertain switch requires checking `slingy history` before another attempt.

### Inspect environment history

Run `slingy history` at the root of a registered Main. Registration alone leaves the history empty. The [generation engine](architecture.md#when-can-a-task-switch-environments) records the environment selected for a verified task. Other tasks can still need their own checks.

Each checkpoint has a local number such as `H4`. The latest selection stays visible even when you inspect an earlier checkpoint. The list groups consecutive checkpoints on one generation. Use `--expand` to see every entry. A page covers up to 50 checkpoints. For older entries, follow the printed `--through` command. It includes the checkpoint you name.

Suppose the sample changed after a successful export. `slingy history diff H1 H2` can show that both checks used the same generation while the combined review changed. The comparison covers the environment, task, checks and input revisions. It cannot attribute a difference to an individual file or prove that the environment still works. `slingy history show H4` can identify a return to the generation first selected at H1.

With `--json`, `history.entries` always contains individual checkpoints. `first_selected` points to the first use of that generation. `published_at_unix` is the recorded time in seconds. Order by checkpoint number even if the clock changed. `next_through` is the next page's starting point or `null`. A comparison adds `same_generation` and `same_review` under `history.comparison`.

History opens the [version 4 registry read-only](architecture.md#how-does-history-stay-read-only). An unregistered folder or missing checkpoint returns exit code 6. A location or registry version problem returns 5. A busy registry or an interrupted write can stop the read with 7. Preserve the existing state for recovery. History never creates a new registry or retries a failed switch.

### Diagnose a task

Run `slingy doctor` in a project with a task definition. It uses the same selection rules as `plan`. If an export works on one machine and fails on another, start with `slingy doctor export --case sample --target linux` using the names in your definition.

Look for an undeclared program, a source only available locally, a missing check, conflicting requirements or a package with no matching wheel. Each finding names a component and suggests a next step. Unknown wheel tags and missing digests have separate findings because they need different remedies.

If a Python export starts an encoder, the encoder could keep writing after Python exits. Declaring the encoder tells Slingy which tool to expect. It still needs to establish when that tool stops. `child_process_supervision_unverified` points to the first possible subprocess call in the selected task and counts the calls found, including those with unresolved program names. A call inside a function or a conditional might never run for this input. An empty result cannot rule out other ways of starting a process.

If a task accepts a public sample and a private dataset, selecting the private case adds `private_input_unverified`. A collaborator can have the same commit and still need separate access to that data. Each secret the task requests gets its own `secret_binding_unverified` finding, whichever case you choose. These findings name the declarations without reading credentials or printing binding names. They leave availability open and do not block the plan.

The local view shows the OS and architecture visible to this process. Translation can affect that view. Even an exact match of these labels leaves libraries, device access and isolation unverified. This build always reports `inspection_only` and never starts project programs or checks host tools by launching them.

With `--json`, the plan and report remain available alongside `diagnosis`. The diagnosis lists up to 48 findings and counts omissions. Exit code 0 means the diagnosis completed. Check `readiness` for task blockers and `diagnosis.execution` for execution support.

### Review a task before running it

Run `slingy plan` from the directory containing `.slingy`. A single task, input or target is selected automatically. When there are several choices, Slingy lists names to choose from. Use names with or without a leading `@`.

For a task named `export` with two possible inputs, you can review the smaller case on one target first.

```sh
slingy plan export --case sample --target linux
slingy plan export --case sample --target linux --json
```

The planner checks definition syntax and references across the project. It then follows the chosen task through its package sets, runtimes, tools, services, private bindings, hardware and checks. It reads only linked native metadata and follows the selected Python entry point. Other input declarations still protect their data. A missing alternative input leaves the selected case unaffected.

In JSON, `outcome` describes the planning command. Check `readiness` separately.

| Readiness | Meaning |
| --- | --- |
| `blocked` | A required path is unavailable, Python requirements conflict or names collide at launch. Inspect `blockers` for the component and reason. |
| `review_required` | Review the declared effects and remaining gaps before any future preparation or run. |

A successful plan can explain a blocked task and exit with code 0. Both states leave `verified` false. The selected target describes the intended platform. Slingy has yet to measure compatibility, resolve private bindings or establish what a command actually changes. This review grants no permission and creates no saved plan to apply.

The selected input, requested secrets and settings share one environment. If two provide the same variable, the plan identifies both owners and withholds the variable name and values. Alternative inputs can reuse a name because only one is active. The same check applies to distinct tools that claim the same executable. Comparisons use exact names. Platform aliases and search order remain unverified.

### What would count as a successful result?

The **Verification** section of `slingy plan` lists the checks that apply to the selected task and input. For a video export you might see `@preview   video   codec, resolution, duration   timeout 2m`. A successful process exit alone would leave all three properties unchecked. Selecting another input can change which checks apply.

Both `plan --json` and `doctor --json` keep the names in `checks` and list the properties, deadline in milliseconds and status in `verification`. Subjects and expected values stay private. Passive review leaves each check `unverified`.

### Who would prepare this task?

The preparation section links runtimes, package managers, executables and services to the selected task. It shows which interpreter a manager targets and which interpreter a tool requires. Tool sources appear as `catalog`, `system`, `uv-tool` or `withheld`. Slingy never looks up the executable during planning.

If pip and uv both target the app's Python, check whether they could overwrite each other's packages. `doctor` flags this as `mixed_managers`. The plan names the affected package sets under `manager_reviews`. Sharing an interpreter alone cannot establish a write conflict. A separate interpreter for a helper keeps its manager out of this review.

In `plan --json` and `doctor --json`, each package set in `providers` reports how far inspection got.

| Evidence | What Slingy established |
| --- | --- |
| `declared` | The definition names a manifest. Its contents remain unchecked. |
| `manifest_read` | Slingy parsed the manifest. No supported lock was read for this manager. |
| `lock_read` | Slingy also parsed the named lock for the matching manager. |

These records leave tool availability, lock freshness and the installed versions unverified.

### Does the task need a GPU?

Read the capabilities section in `slingy plan`. A task that `requires @gpu` needs proof that the chosen environment provides the declared capability and can grant access safely. A task that `prefers @gpu` leaves room for another way to run. A significant slowdown would need approval. Neither declaration alone establishes that a device is present.

The same rule applies to other hardware. If one task both requires and prefers the same declaration, Slingy reports `device_priority_overlap` and treats it as required. Two different hardware declarations stay separate even if their labels match. A tool feature such as video encoding needs its own check and grants no device access.

Both `plan --json` and `doctor --json` report these requests under `capabilities`. Each record identifies the component, kind, capability, requirement and status. Status stays `unverified` during passive review. `doctor` explains what evidence is missing without launching a hardware probe.

### What access would this task need?

The access review separates preparation, execution and verification. Each entry names the components involved and describes the consequence of declining. In JSON, use `access[].stage`, `basis`, `owners`, `effect` and `if_declined`.

| Basis | What Slingy knows |
| --- | --- |
| `requested` | The selected workload asks for this access. For example, a private service can retain writes after shutdown. |
| `possible` | Preparation might require a download or a build. A conditional branch might launch a child process. |
| `unknown` | Static inspection cannot determine all output paths, remote destinations or shared writes. |

An input or secret requested for the run gives a build script no permission to use it. A check that names an output cannot establish which files the program will write. The review is available even when the task is blocked. Nothing is approved or executed.

### Can these packages share Python?

`plan` compares each Python runtime's declared version with `requires-python` from the package sets that use that interpreter. If the app needs Python 3.13 or later and a plug-in sharing its interpreter requires a version below 3.13, the plan identifies both sources and blocks the task. A formatter with its own runtime gets a separate comparison.

For package sets using `uv`, the comparison also includes the Python range in the applicable `uv.lock`. A workspace lock can narrow the versions available to an individual member. A conflict blocks preparation with that lock. The report shows the file behind each constraint. These checks leave the lock untouched and its freshness unverified.

The current comparison covers stable numeric versions. A bare `3.12` or `==3.12.*` selects the series. Explicit comparisons use zeroes for omitted components, so `==3.12` means `3.12.0`. Comma-separated bounds support `<`, `<=`, `>`, `>=` and `==`. Other expressions stay unresolved. Overlapping numeric ranges leave actual builds and package compatibility unverified.

`inspect` and `plan` also read a single numeric preference from `.python-version` at the root of a Python project and beside the Python manifests in scope. Each file is limited to 4 KiB. An incompatible preference is a warning, since another interpreter could satisfy the requirements. JSON separates `report.python_versions` from the plan's `python_runtimes`.

### Read the result

Slingy follows explicit workspace members and compares declared dependencies with names in `uv.lock` or `Cargo.lock`. A declared lock takes precedence over a discovered workspace lock. Otherwise Slingy looks beside the manifest. A match leaves compatibility and installation unverified. The report flags limits such as unexpanded patterns and unevaluated conditions.

For `plan` and `doctor`, an inferred lock needs a matching package manager in the selected task. A pip task can use `pyproject.toml` even when an unrelated `uv.lock` beside it is broken. If a helper uses uv with the same manifest, its lock still appears in the report. The pip interpreter's imports get no versions from that helper. An explicit `locked by` always requests a check of the named file.

Text reports go to standard output and diagnostics to standard error. Add `--json` for a single JSON object on standard output. Schema 1 includes the action, outcome and a report or message. Both `changed` and `verified` are false. A successful inspection can include gaps. Check `report.diagnostics` and `report.diagnostics_omitted` for coverage.

| Exit | Meaning |
| --- | --- |
| 0 | Command completed without static errors. |
| 1 | Output failed. |
| 2 | Invalid command or arguments. |
| 3 | Could not open the selected directory or identify a unique task, input or target. |
| 6 | Static checks failed. This includes a missing root definition during validation. |
| 7 | The folder, project markers or draft inputs changed or could not be rechecked during the preview. Repeat the review. |

### What does this Python task import?

`inspect` reads Python source once the definitions and manifests pass static checks. `plan` limits source discovery to the chosen task. `validate` skips source analysis. Python itself can be absent from the machine.

| Starting point | Where Slingy looks |
| --- | --- |
| A task running a `python` or `cpython` runtime | A simple project-relative `.py` path or a literal `-m` module. The task's package references can identify a single `pyproject.toml` for that runtime. |
| Console or GUI scripts in `pyproject.toml` | The module named in `[project.scripts]` or `[project.gui-scripts]`, beside the manifest or under `src/`. |
| No definition or declared entry point | A root `main.py` in a Python project or a directory without a recognised manifest. |

The report groups imports by source file, task and manifest. Each occurrence includes its line and column, alias and whether it appears inside a conditional path or function body. `report.python` contains the same evidence in JSON. A source reference alone leaves the loaded version unknown.

From those entry points Slingy follows local imports and package initializers. It considers the manifest directory and its `src/` layout. A direct script adds its directory throughout the import chain. A module launch can load the enclosing package's startup code. Slingy reports the two separately when they lead to different evidence.

Relative imports stay within the package. A name imported from a package might be an attribute or a submodule, so local paths are candidates. If multiple roots match, Slingy reports the ambiguity. Shared modules list all the tasks that can reach them, even through circular imports.

Discovery accepts simple ASCII module names and reports unsupported syntax as a gap. Direct calls to `__import__` and `importlib.import_module` appear as dynamic imports with their arguments withheld. Aliased loaders, generated code and changes to the interpreter search path can hide dependencies.

### Which package supplies the import?

For each absolute import, Slingy compares its first component with distribution names in the linked manifest and lock. In JSON, look under `report.python[].packages`. Each name carries the matching dependency groups, requested versions and all matching lock versions. A task without a single linked Python manifest gets no package assignment from other tasks.

| Finding | How to interpret it |
| --- | --- |
| `declared_name` | The name matches a declaration or the project itself. Its group or platform condition might be inactive. |
| `lock_only` | The lock contains this name without a direct declaration here. A transitive dependency or another workspace member could explain it. |
| `local` | A local module may supply this import. |
| `possible_shadow` | Local code and a package share the name. Even if the versions match, check [where Python loaded the module from](architecture.md#which-copy-of-the-library-ran). |
| `no_name_match` | The module might belong to the standard library, come from a differently named package or have no declaration. |

For example, if `import numpy` can find a local `numpy.py` alongside a locked NumPy dependency, Slingy shows both candidates. It leaves the lock untouched. [The export trial](architecture.md#which-copy-of-the-library-ran) shows how a local file can even report the expected version while providing different code. Offline inspection cannot tell whether a newer release exists.

A successful [offline run](#verify-a-python-task) can go further. Suppose a wheel named `slingytrial` supplies `localwidget.py`. If the script says `import localwidget as widget`, the terminal can now show `localwidget.py ← slingytrial 1.0`. The file and package version come from the verified installation. The local alias has no effect on that match.

Slingy checks exact `.py` paths and package initialisers, including parents of dotted imports. Different wheels can provide files under the same directory. A conditional import may never execute, and Python can prefer a built-in module. The runtime view helps distinguish those cases.

### Which modules appeared during the run?

After a passing `slingy run` or `slingy restore`, look for **Runtime modules**. For the example above, the script might import a library, refer to a second one only inside an unused function and read a module Python loaded at startup.

```text
Runtime modules   ·   before and after the script
localwidget   ·   appeared during run
optional   ·   absent both times
sys   ·   already present   ·   built-in

Wheel files matching imports
localwidget.py   ←   slingytrial 1.0   ·   reported after run
```

The worker samples Python's module table immediately before and after the script. An import inside another library can also make a module appear. A module that loads and disappears between samples can be missed. An uncertain entry, an unexpected location or a missing report leaves the corresponding wheel load unconfirmed. A script can change its own module table. Only the declared checks determine whether verification passes.

Slingy samples up to 512 names, starting with the script's explicit imports and then their parent packages. For `from a import b`, it samples `a` because `b` could be an attribute. Each list shows up to 16 rows with a count of the remainder. Dynamic imports and dependencies with no matching source reference can go unseen. The observations appear only in this terminal review.

An older checkpoint keeps its original worker. Use `slingy run --fresh` to try observations in a separate environment. You can still restore the earlier one if its runtime and builds match.

### Why did the import fail?

Suppose line 3 reads `import localwidget as widget`. These failures call for different fixes.

| What Slingy reports | What to check |
| --- | --- |
| Python could not find module `localwidget` on line 3 | Check the spelling and use `slingy inspect` to review the dependencies. An import name can differ from its distribution name. For `import localwidget.tools`, Python might be missing the parent package itself. |
| Python could not find a dependency while running `localwidget` from `slingytrial 1.0` | The selected wheel supplied the file where the import failed. Check that release's requirements and the lock. Slingy names the missing dependency only if its name was also in the reviewed set. |
| Python could not import a name from `localwidget` | For a statement like `from localwidget import reader`, check which names that version exports. A circular import can also cause this error. |

New environments provide these hints on the foreground terminal, including when you redirect stderr. The worker sends no exception text or filenames in the report. Slingy withholds failed script output and tracebacks. Older checkpoints, unrecognised failures and reports that cannot be tied to reviewed source or wheel files can give a general failure instead. Use `slingy run --fresh` to try the current worker beside an older environment.

A failed import stops that attempt before activation. Slingy never retries the script automatically, installs a guessed package or changes Main in response to a hint. A script that catches an optional import failure can still complete and pass its checks.

### Why is another package in the lock?

Slingy starts with the selected manifest's declarations and follows ordinary dependency links in `uv.lock`. A line like `reader 2 #4 → codec 1 #7` means the fourth package entry names a dependency that matches the seventh. These numbers identify entries in this read of the lock and can change when the lock is rewritten.

The walk considers declared groups even when they may be inactive. It follows a unique name match, narrowed by a version when the link specifies one. It stops a branch on multiple matches or a missing entry. Source restrictions and conditions remain unchecked. Optional and development tables inside lock entries stay unexpanded. JSON exposes the links under `report.manifests[].metadata.lock_links`.

### Can a teammate obtain the same package?

Suppose a package comes from a remote index but depends on an editable library on one developer's computer. A list of versions hides that second requirement. Slingy shows both source types and the link between the two packages, even when the editable library has no version.

Slingy recognises Cargo dependency paths, Python `file:` references and matching path overrides in `tool.uv.sources`. The inspection report marks those declarations with `local_source: true`. A conditional alternative may never be selected. For a selected Cargo or uv package set, `plan` and `doctor` flag possible local access even without a lock.

For reachable `uv.lock` entries with source metadata, `metadata.lock_sources` identifies local files, directories, editable packages, virtual projects, local or remote indexes, remote archives and Git repositories. Ambiguous records stay unknown. The preparation review groups possible access by package set. Raw locations and credentials stay private.

A path can point into the checkout, outside it or onto a mounted volume. The report leaves that distinction open. It never follows a source path or contacts a server. A remote listing leaves access and future availability unverified too.

### What files does the Python lock list?

For direct matches and reachable dependencies in `uv.lock`, the report separates wheels (prebuilt packages) from source archives. It shows the range of known file sizes, how many entries lack size information and how many list a well-formed SHA-256 digest. Locations, credentials, filenames and raw hashes stay out of the report. JSON groups these counts under `report.manifests[].metadata.releases`. Each matching release appears once per manifest even if several paths lead to it.

One release can include several wheels for different systems. Adding their sizes would overstate the transfer for a single target. Slingy leaves the choice of file open until compatibility and availability are known. The counts describe lock entries only. No artifact has been fetched or verified.

### Which wheels could work on this target?

`plan` screens those files for each selected `uv` package set and its Python runtime. For example, a CPython 3.11 wheel built for macOS on Arm can be ruled out for a Linux task. For a matching platform, a Python 3.12 requirement can still rule out that wheel. The same package in a separate Python 3.11 environment gets its own review.

Slingy recognises a subset of [Python wheel tags](https://packaging.python.org/en/latest/specifications/platform-compatibility-tags/). It checks simple Python 3, CPython minor and stable ABI tags, operating system and architecture, and explicit Linux `gnu` or `glibc` versus `musl` requirements. It leaves ambiguous names, unsupported tag combinations and missing evidence unresolved. Platform exclusions are counted first, so each file contributes once.

In JSON, `wheel_reviews` lists possible files by package entry and position in its wheels array, both numbered from one. Each candidate carries only its own size and SHA-256 availability. The text view shows up to five candidates per release. The planner examines up to 1,024 parseable filenames per release and budgets 16,384 release reviews and file comparisons in total.

A candidate still needs an interpreter build, compatible system libraries and a suitable OS version. A source archive may require a build. Finding no matching wheel leaves that decision open. Slingy has neither chosen a download nor authorised a build.

### How large are the candidate wheels?

Suppose one locked library has two possible wheels of 12 and 24 MiB. Its helper has one 2 MiB wheel. The **Wheel sizes** section of `slingy plan` shows 14–26 MiB. It counts one candidate per reviewed lock entry, even if several dependency paths lead to the helper.

Read the coverage beside the range. If any candidate lacks a size, Slingy excludes that entire entry from the subtotal. It counts entries with no candidate separately. Files with unresolved compatibility stay outside the range. A source build, a cached file or a conditional dependency can change the actual download. Each package set gets its own subtotal, so two sets can include the same file.

In `plan --json` and `doctor --json`, `wheel_estimates` gives exact byte bounds and counts for each reviewed package set and runtime. Both bounds are `null` when no entry can be counted or the subtotal overflows. The `overflow` field distinguishes those cases. A lock entry with a recorded size of zero still counts.

### Which wheels could Slingy verify?

**Wheel pins** in `slingy plan` and `slingy doctor` shows which candidate files have both a positive size and a SHA-256 digest in the lock. Slingy needs both on the **same file** to check its contents later.

Suppose both builds of a library have complete pins. Its helper lists a size for one build and a digest for another. The review shows two pinned files, one release with several pins and one with none. `doctor` names the helper and its lock entry under `wheel_pin_split`. These commands leave [private storage](architecture.md#which-wheels-are-already-here) unopened.

When no candidate has a complete pin, `doctor` also distinguishes missing digests (`wheel_digest_missing`), missing sizes (`wheel_size_missing`) and a recorded size of zero (`wheel_empty`). Check the intended build against a trusted source. If one candidate has a complete pin, the other files still contribute to the gap counts.

In JSON, `wheel_pins` groups the counts by package set and runtime. The three counts `one_pinned`, `multiple_pinned` and `none_pinned` add up to `reviewed_releases`. A single file can contribute to both `missing_size` and `missing_digest`. Zero-byte candidates and files with unresolved compatibility have their own counts. If screening stops at the review limit, `wheel_review_limited` is true and the totals cover only the reviewed entries.

### Which external programs could the task call?

An import can lead to a second dependency outside Python. When a helper calls `subprocess.run` with a list starting with a literal program name, `inspect` shows that name and the call site. It compares the name with each task's own `tool` declarations. Two tasks can share the helper while only one declares the required tool.

This check recognises explicit imports and aliases for `run`, `Popen`, `call`, `check_call` and `check_output`. It accepts a simple executable name in a list or tuple. Shell commands, paths, executable overrides, dynamic arguments that select the program and uncertain bindings appear as unresolved calls. Other ways to start a process can go undetected.

JSON includes `tools` and `tool_links` on each Python file. Slingy leaves other command arguments out, never searches the machine for an executable and never launches the command. A declaration match leaves availability, version and capabilities unchecked.

### Scope and privacy

A broken definition can hide a declaration that marks a file as data. If Slingy cannot resolve the definition and its modules, it skips native metadata and Python discovery. Fix the definition errors and repeat the review.

Slingy limits native metadata to 1 MiB per manifest, 8 MiB per lock and 32 MiB in total. Python discovery considers up to 256 entry points, 256 file and launch combinations, 8,192 candidate paths, 512 KiB per file, 4 MiB of source, 4,096 imports, 8,192 local references and 2,048 subprocess calls. It skips declared input data and refuses symlinks, multiply linked files and special files within the project.

Python parsing also limits repeated reads of the same source. If a file exceeds the parser's budget, Slingy reports a `python_parse` gap and discards the file's imports and tool calls. Dependencies reached only through that file remain unknown.

Review reports before sharing them. They can include project names, dependencies, import identifiers and relative paths of source files identified from a command. Private binding labels, source lines and complete command lines stay out of the report.

## Planned workflow

The following commands and Control Rooms are design targets. They will share one engine for permissions, checks and results.

| Entry point | What it controls |
| --- | --- |
| Command line | Inspect a project, plan changes, run tasks and retrieve results from scripts. |
| Project Control Room | Compare Bags, view incoming changes, inspect history and open an independent workspace. |
| Bag Control Room | Work inside a single Bag, review proposed changes and manage its shells and processes. |

### From checkout to workspace

`slingy inspect` reads project files without running project code. `slingy init` reviews registration, initial preparation and requested access. Approved preparation can continue while you edit. New input invalidates affected work.

The planned dashboard will open on bare `slingy`. Selecting a Bag leaves Main unchanged. `slingy bag create NAME` starts from the initiating Bag’s saved work and opens a new terminal. If a writer prevents a consistent copy, the operation must explain what needs to finish first.

### Explore definitions in a Control Room

The planned interactive explorer will open the same [definition views](#read-a-slingy-definition) from the project dashboard or an individual Bag. Follow a reference to its declaration, return to the previous location, switch between source and tree, and inspect which tasks use a runtime. The explorer should keep the selected Bag and source location visible and report stale or broken definitions without launching project code.

### Inside a Bag

The first tab is always the Control Room. Use `/shell new` to open a normal shell in another tab. A program name can follow the command to launch it directly. Run ordinary Git commands in a shell. The Control Room accepts Slingy commands and keeps approvals separate from program output.

Open several shells, reorder them and name them independently. A recognised application displays its own locked title while active. When it exits back to a named shell, the shell gets its name back.

Closing a Bag stops its processes and keeps saved work. Only explicitly approved preparation can continue after the terminal closes. It pauses if it needs a decision.

### Try an incoming revision before pulling

| Form | Scope |
| --- | --- |
| `slingy try REF --standalone` | Open the remote revision in a new, clean Bag. |
| `slingy try REF --against BAG` | Compare it with an independent copy of a chosen Bag. Use `@main` or `@current` to select by role or context. |
| `slingy try REF --here` | Use the current additional Bag after review. Refuse this operation in Main. |

`--name` labels a new Bag. `--committed-only` excludes uncommitted work from a comparison. `--preview` shows the intended effects. Record the tested commit ID and check it again before relying on a result after a pull.

### Keep or retire the work

`slingy bag promote NAME` previews the transfer into the original project folder. Review open editors, local commits and unique work before confirming. Keeping the previous Main as a separate Bag preserves a way back.

Promotion never pushes. Review the branch, outgoing commits and destination in Main, then publish through Git. `slingy uninit` stops project management and leaves the original directory and its `.slingy` files in place.

See the [architecture](architecture.md) for the ownership rules behind these actions.

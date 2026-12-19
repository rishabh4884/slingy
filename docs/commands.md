# Command line and Control Rooms

## Available today

Build from the Slingy repository, then point the binary at the directory you want to inspect. To inspect Slingy itself, run

```sh
cargo build --locked --bin slingy
./target/debug/slingy inspect .
```

Cargo may download build dependencies. The resulting binary reads local metadata without invoking Git, package managers, hooks or project code. Both `inspect` and `validate` run offline, without prompts or project writes. The flags `--offline`, `--non-interactive` and `--preview` make those defaults explicit.

| Command | What it checks |
| --- | --- |
| `slingy inspect [DIRECTORY]` | Looks for a Git marker, a [Slingy definition](language.md), `pyproject.toml` and `Cargo.toml`. Works before a project has a `.slingy` file. |
| `slingy validate [DIRECTORY]` | Requires `.slingy`. Checks its syntax, included modules, typed references and declared files. Reads supported native metadata linked by the definition. |

Both commands default to the current directory. Use `--` before a directory name that starts with a dash. Bare `slingy` shows help. Use `--version` to identify the build.

### Read the result

Slingy follows explicit workspace members and compares declared dependencies with names in `uv.lock` or `Cargo.lock`. A declared lock takes precedence over a discovered workspace lock. Otherwise Slingy looks beside the manifest. A match leaves compatibility and installation unverified. The report flags limits such as unexpanded patterns and unevaluated conditions.

Text reports go to standard output and diagnostics to standard error. Add `--json` for a single JSON object on standard output. Schema 1 includes the action, outcome and a report or message. Both `changed` and `verified` are false. A successful inspection can include gaps. Check `report.diagnostics` and `report.diagnostics_omitted` for coverage.

| Exit | Meaning |
| --- | --- |
| 0 | Command completed without static errors. |
| 1 | Output failed. |
| 2 | Invalid command or arguments. |
| 3 | Could not open the selected directory. |
| 6 | Static checks failed. This includes a missing root definition during validation. |

### Scope and privacy

Slingy limits native metadata to 1 MiB per manifest, 8 MiB per lock and 32 MiB in total. It refuses symlinks, multiply linked files and special files within the project. Review reports before sharing them. Project names, dependency names and relative paths can reveal details even when private binding labels and command arguments are omitted.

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

# Command line and Control Rooms

The planned interface has three entry points. Each uses the same engine, permissions and checks. The workspace has no executable yet.

| Entry point | What it controls |
| --- | --- |
| Command line | Inspect a project, plan changes, run tasks and retrieve results from scripts. |
| Project Control Room | Compare Bags, view incoming changes, inspect history and open an independent workspace. |
| Bag Control Room | Work inside a single Bag, review proposed changes and manage its shells and processes. |

## From checkout to workspace

`slingy inspect` reads project files without running project code. `slingy init` reviews registration, initial preparation and requested access. Approved preparation can continue while you edit. New input invalidates affected work.

Bare `slingy` opens the dashboard. Selecting a Bag leaves Main unchanged. `slingy bag create NAME` starts from the initiating Bag’s saved work and opens a new terminal. If a writer prevents a consistent copy, the operation must explain what needs to finish first.

## Inside a Bag

The first tab is always the Control Room. Use `/shell new` to open a normal shell in another tab. A program name can follow the command to launch it directly. Run ordinary Git commands in a shell. The Control Room accepts Slingy commands and keeps approvals separate from program output.

Open several shells, reorder them and name them independently. A recognised application displays its own locked title while active. When it exits back to a named shell, the shell gets its name back.

Closing a Bag stops its processes and keeps saved work. Only explicitly approved preparation can continue after the terminal closes. It pauses if it needs a decision.

## Try an incoming revision before pulling

| Form | Scope |
| --- | --- |
| `slingy try REF --standalone` | Open the remote revision in a new, clean Bag. |
| `slingy try REF --against BAG` | Compare it with an independent copy of a chosen Bag. Use `@main` or `@current` to select by role or context. |
| `slingy try REF --here` | Use the current additional Bag after review. Refuse this operation in Main. |

`--name` labels a new Bag. `--committed-only` excludes uncommitted work from a comparison. `--preview` shows the intended effects. Record the tested commit ID and check it again before relying on a result after a pull.

## Keep or retire the work

`slingy bag promote NAME` previews the transfer into the original project folder. Review open editors, local commits and unique work before confirming. Keeping the previous Main as a separate Bag preserves a way back.

Promotion never pushes. Review the branch, outgoing commits and destination in Main, then publish through Git. `slingy uninit` stops project management and leaves the original directory and its `.slingy` files in place.

See the [architecture](architecture.md) for the ownership rules behind these actions.

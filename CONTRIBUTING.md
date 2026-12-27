# Contributing to Slingy

Start with a development failure you can reproduce. Describe what worked on the first machine, what changed on the second and the smallest check that distinguishes the two.

Use synthetic data. Remove credentials, private paths and proprietary code from reports and fixtures.

## Check the workspace

Use current stable Rust with rustfmt and Clippy on macOS or Linux, plus a C compiler for bundled SQLite, Tree-sitter and its Python grammar. The terminal and module observation tests use `/usr/bin/python3`. The Git transfer tests use `/usr/bin/git` with SHA-1 and SHA-256 repository support. Fetch the locked dependencies once before running the offline checks. From the repository root, run

```sh
cargo fetch --locked
cargo fmt --all --check
cargo check --workspace --all-targets --locked --offline
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
cargo doc --workspace --no-deps --locked --offline
```

The tests cover the language reader, module resolution, native metadata, filesystem boundaries and CLI behaviour. Use small, disposable inputs to exercise both success and failure. Keep the checkout unchanged during inspection. A test that runs a project hook or package manager during inspection has found a bug.

### Linux distribution checks

The [Linux user space workflow](.github/workflows/linux.yml) builds the same revision in Debian, Linux Mint, Fedora and Arch Linux on x86-64. It runs on pushes to `main` and on pull requests. You can also select **Run workflow** in Actions to check for package updates against an unchanged revision.

Each job [installs system tools](.github/containers/linux.Dockerfile) before the source is mounted. The [test process](.github/scripts/linux-checks.sh) runs as an unprivileged user without network access. The source, stable Rust toolchain and locked crate sources are read-only. Each distribution builds Slingy, runs the standard workspace tests and exercises registration, interruption, recovery and adoption through a terminal.

The image digests pin the starting filesystems. System packages can change, especially on Arch. Check the job's image reference and tool versions when investigating differences. Each job verifies the installed distribution before compiling. The [build image used by Linux Mint](https://github.com/linuxmint/github-actions/blob/master/.github/workflows/do-builds.yml) starts with Ubuntu's base files, so the Mint job installs and verifies the Adrien version of `base-files`. This exercises a minimal build environment. Desktop integration needs a separate test.

All four jobs share the runner's kernel. The native isolation and video trials run separately in [Workspace checks](.github/workflows/checks.yml).

Run `cargo test --frozen -p slingy-platform --test git_transfer` to repeat the independent repository trial. It creates temporary repositories with fixed test data, disables Git transports and ignores user configuration. It never operates on the developer's repository.

Run `cargo test --frozen -p slingy-platform --test registry` for [setup reservations](docs/architecture.md#which-setup-belongs-to-this-checkout). The tests use disposable SQLite files. They include simultaneous callers, a replacement checkout and a process that exits during an uncommitted change.

Run `cargo test --frozen -p slingy-platform --lib location::scope::creation` to repeat the [definition creation trial](docs/architecture.md#what-if-someone-creates-the-definition-first) and the [process interruption checks](docs/architecture.md#where-did-setup-stop). The temporary filesystem must support exclusive rename. Use `cargo test --frozen -p slingy-platform --test definition_recovery` for private staging and read-only recovery checks.

Run `cargo test --frozen -p slingy-platform --test setup` for the [Main registration sequence](docs/architecture.md#when-does-a-folder-become-main) and competing recovery approvals before and after the move. Use `cargo test --frozen -p slingy-platform --lib location::setup` for the index checks, process exits and a [second interruption during recovery](docs/architecture.md#what-if-the-draft-is-still-private). The tests supply approval only for disposable checkouts and private directories.

Run `cargo test --frozen -p slingy-cli --lib consent::` to check the terminal prompt in isolation. This needs `/usr/bin/python3` with pseudoterminal support. The [end-to-end registration test](.github/scripts/check-init.py) is restricted to disposable GitHub-hosted runners. It checks cancellation, competing writes, registration and independent edits in a named workspace. Native jobs also exercise the full path from a standalone Python draft through a verified checkpoint and a separate copy.

To isolate [storage discovery](docs/architecture.md#how-does-a-new-process-find-the-right-draft), run `cargo test --frozen -p slingy-platform --lib --test setup layout::`. One test starts two identical projects and exits at a different step for each. The returning process receives no staging paths or operation IDs.

Run `cargo test --frozen -p slingy-cli --test passive storage::` for the default state folder preview. Use `cargo test --frozen -p slingy-platform --lib --test setup first_use::` for [first-use approval](docs/architecture.md#who-can-create-the-first-state-folder), competing creators and interruption before registry creation.

Run `cargo test --frozen -p slingy-platform --lib location::setup::index` for [Git name conflicts](docs/architecture.md#what-if-git-still-has-the-definition). The tests use Git to prepare disposable repositories with both object formats and [clone them locally](docs/architecture.md#what-changes-in-a-fresh-clone) without sharing files. The reader checks the index and current commit without launching Git.

Run `cargo test --frozen -p slingy-platform --lib storage:: -- --show-output` to see which file duplication method the temporary filesystem supported. The second case simulates a volume change to exercise the byte-copy fallback. Timings include a destination sync. They describe a small fixture on one filesystem and cannot predict storage savings for a full project.

For [private capture from an idle Main](docs/architecture.md#what-can-slingy-copy-from-main-today), run both checks on disposable fixtures.

```sh
cargo test --frozen -p slingy-platform --lib layout::bag
cargo test --frozen -p slingy-platform --test stage_wheel generations::capture
```

The first suite checks the manifest, copy limits, independent writes, interrupted publication and refusals. The second holds a real environment reader, interrupts a trial and switches checkpoints between review and approval. Capture must leave Main's history and the recovery marker alone.

On hosts that allow Unix socket binding and preserve set-ID permission bits, run `cargo test --frozen -p slingy-platform --lib native_capture_refuses -- --ignored`. CI checks both refusals against real filesystem entries. The ordinary tests also check the same metadata without requiring these host capabilities.

## Repeat the Python isolation trial

The ordinary test suite skips the isolation and shutdown trials. To run them, use

```sh
cargo test --frozen -p slingy-platform --test python_boundary -- --ignored --test-threads=1 --show-output
```

The Python trials use the developer tools Python and the legacy sandbox launcher on macOS, or system Python and rootless Bubblewrap with working user namespaces on Linux. Leave host restrictions in place if a prerequisite is unavailable.

The first trial runs a fixed program with a temporary directory, a cooperative child and two test-owned listeners. Both CI jobs require `Python boundary   exercised` and `Python inheritance   exercised`. These confirm the [specific effects under test](docs/architecture.md#what-the-python-trial-proves), including exclusion of a synthetic token and a temporary file supplied as standard input. No project code, package installation, developer agent or external network service is involved.

The trial reports the OS, architecture, Python version, first pair of timings and the median and range of five further pairs. Each pair uses fresh data and runs the control first to check both listeners and file permissions. Timing starts before process creation and ends when the program exits and its output has been collected. It includes the parent, worker, checks and shutdown, with roughly millisecond polling. System caches and other workloads can affect both runs. Use these numbers to investigate the trial itself. They cannot predict Bag startup or application throughput.

The second trial starts two restricted jobs. One acknowledges a shutdown request and stays alive. The test ends the direct worker through its own child handle and requires the other job to answer a new request. CI requires `Python shutdown   exercised` and `Python recovery   observed` after [independent checks of worker locks](docs/architecture.md#how-the-shutdown-trial-checks-for-surviving-workers). On macOS the test specifically checks for a surviving descendant and closes a separate channel to stop it. A passing test here documents a limitation of the launcher.

On Linux, `Linux supervisor loss   exercised` requires a [separate controller crash](docs/architecture.md#what-if-the-linux-supervisor-disappears) with and without a surviving watch. Both jobs must release the target locks before their safety alarms while their neighbours remain responsive. Only the case with a watch can reopen the session.

On macOS, `Mac managed   exercised` confirms that [two directly supervised workers](docs/architecture.md#who-owns-the-workers-when-a-terminal-disappears) could neither fork nor spawn another Python process. The supervisor stops both after a simulated client crash and verifies the neighbour is still responsive.

Run the Mac trials as a regular user. `Mac worker limit   exercised` checks a second constraint. Each disposable worker lowers only its own process limit before loading the fixed program. The controller checks its own limits afterwards and the neighbouring job must still launch children.

The Mac job also compiles a [fixed C experiment](crates/slingy-platform/tests/python_boundary/detached.c) with the installed SDK. `Mac detached   exercised` requires a registered worker to exit after its launcher is gone. `Mac recovery   exercised` covers lost connections and loss of both supervising processes. The helper only addresses processes it created for the test.

Look for `Mac reclaim   exercised` after a [registered observer](docs/architecture.md#when-a-session-can-reopen) confirms the controller and worker exits and reopens the session. Losing the initial handshake must leave recovery pending even if the helper reports a successful stop.

`Mac witness   exercised` compares the loss of both supervisors with and without independent exit evidence. A third case checks that a fork before exit keeps the session blocked.

`Mac takeover   exercised` requires a [separate recovery process](docs/architecture.md#how-the-mac-recovery-experiment-distinguishes-two-identical-jobs) to stop one registered worker while an identical neighbour stays live. It also checks refusal after a changed marker and a fork. Three cases across the suite deliberately wait for a seven-second safety alarm.

`Mac late fork   exercised` compares two workers asked to [fork after the final check](docs/architecture.md#can-a-child-start-after-the-final-check). The first leaves a live child holding the lock. The second must receive `EAGAIN` under its own process limit. The harness checks that its own limits stay unchanged.

## Repeat the video export trial

The [export trial](docs/architecture.md#how-the-export-trial-checks-a-real-result) uses the same system Python and isolation prerequisites as the Python trial. It also requires a trusted, idle FFmpeg installation with FFprobe and the libx264 encoder. On Linux the pair must be in `/usr/bin`. On Apple silicon the test supports a Homebrew pair under `/opt/homebrew` with resolvable library paths.

```sh
cargo test --frozen -p slingy-platform --test export -- --ignored --test-threads=1 --show-output
```

The test never installs tools or runs a checkout's scripts. It builds one synthetic Python wheel offline. The Ubuntu CI job prepares FFmpeg from the runner's package sources if absent, before starting the trial. The Mac hardware and Homebrew trials are opt-in. Look for `Video export   exercised` after both movies pass their frame checks and `Python import   exercised` after the local module takes precedence.

The [Ubuntu setup step](.github/scripts/ubuntu-tools.py) checks for Bubblewrap, FFmpeg and FFprobe before asking for packages. It limits the time spent waiting for mirrors and installs from the downloaded archives. Run `python3 -I -S .github/scripts/test-ubuntu-tools.py` to exercise timeouts, retries and incomplete installations without calling a package manager. CI reports a setup failure separately from a failed Slingy trial.

Look for `Registered preparation   exercised` to confirm that each checkout registered its own Main, rejected a damaged wheel and accepted the intact copy after a fresh review. The sender's registry and wheel storage must be gone before the recipient starts.

`Offline source   exercised` confirms the source file stayed unchanged and the prepared copy worked after the trial removed its source library. Run `cargo test --frozen -p slingy-platform --lib layout::wheel` to test permission changes, source replacement and stale approvals without video tools.

`Offline reuse   exercised` means both checkouts started without the wheel, rejected damaged bytes, retained a single copy across two approvals and reverified it after reopening the store. Run `cargo test --frozen -p slingy-platform --lib layout::wheel::tests::retained` to test a [fresh process without the original file](docs/architecture.md#what-survives-an-offline-restart).

`Offline inventory   exercised` confirms the [task inventory](docs/architecture.md#which-wheels-are-already-here) found the wheel missing after a rejected transfer. Both checkouts must verify the retained copy after the source library disappears and report zero further transfer bytes for that wheel. Run `cargo test --frozen -p slingy-platform --lib wheel::` for [transfer estimates](docs/architecture.md#how-much-still-needs-to-transfer), shared read limits and stale approvals.

Use `cargo test --frozen -p slingy-platform --test stage_wheel` for a real copy across the [space check](docs/architecture.md#will-a-private-wheel-copy-fit) interval. The `staging::space` library tests simulate a shrinking volume without filling a disk.

Look for `Wheel expansion   exercised` when both checkouts reject a 500-byte expansion limit and then measure 501 bytes across four files before import. The [archive integration tests](crates/slingy-platform/tests/stage_wheel/archive.rs) also stage malformed wheels with matching outer digests. Run `cargo test --frozen -p slingy-platform --lib staging::archive` for the individual layout, path and decoder checks.

`Wheel RECORD   exercised` means the receiver and sender each matched the module and two metadata files to [the wheel manifest](docs/architecture.md#do-the-files-match-the-wheel-manifest). Run `cargo test --frozen -p slingy-platform --test stage_wheel record::` to exercise stale hashes, duplicate rows and missing metadata.

`Wheel identity   exercised` confirms that both checkouts compared the release and build labels with the selected lock entry before import. Run `cargo test --frozen -p slingy-platform --test stage_wheel identity::` to try [internally consistent wheels for the wrong release](docs/architecture.md#is-this-the-build-the-lock-selected) and check the metadata limits.

`Wheel destinations   exercised` confirms that both checkouts mapped four files into a proposed empty environment without installing them. Run `cargo test --frozen -p slingy-platform --test stage_wheel destinations::` to check [collisions across packages](docs/architecture.md#would-two-wheels-write-the-same-file), shared directories and combined size limits.

`Wheel space   exercised` checks the [per-file estimate](docs/architecture.md#how-much-space-might-those-files-need) on the disposable volume. A deliberately large allowance exercises the shortfall calculation without filling the disk.

Run `cargo test --frozen -p slingy-platform --lib --test stage_wheel extraction::` to exercise [private extraction](docs/architecture.md#how-does-slingy-extract-a-private-candidate). The tests use disposable roots and include a process exit with a partial file, cancellation, a competing destination, a failed parent sync and verification of changed files.

Run `cargo test --frozen -p slingy-platform --lib wheel::tests::selection` for [registered selections](docs/architecture.md#can-a-task-prepare-several-packages-together), including task edits on either side of publication. Use `cargo test --frozen -p slingy-platform --test stage_wheel registered::` to extract two retained builds after removing their original library and check a same-size edit to one module.

Run `cargo test --frozen -p slingy-platform --lib --test stage_wheel generation` for [environment switches](docs/architecture.md#when-can-a-task-switch-environments). The tests interrupt a registry transaction, hold a worker open after a failed trial, restore a previous generation and verify that a new sample reuses the same installed file. The ordinary tests use fixed system commands with synthetic measurements.

For the [interactive Python workflow](docs/commands.md#verify-a-python-task), run these opt-in tests as an ordinary user on a supported machine. They execute fixed scripts and create private, disposable stores. The observation tests cover binary input, stdout and stderr limits, malformed reports, tracing and descriptor reuse. The diagnostic tests check failed import instructions, forged exceptions, private metadata and a caught optional import.

The CLI tests recheck checkpoints from both previous workers, create a fresh environment and restore the earlier one with changed data. The numeric trial changes the last fractional digit while keeping the output length fixed. The wheel trials exercise a shared dependency, offline restore and [incompatible replacements](crates/slingy-cli/src/workflow/tests/requirements.rs) whose archive hashes and module code are valid.

The hosted terminal test exercises both approval prompts, script and data edits during review, failed output checks, checkpoint reuse and restore. It requires the same incorrect sum to fail on both recheck and restore. It redirects stderr during failed imports to verify that module names stay on the foreground terminal.

The same test builds two small wheels offline. The script imports a module whose distribution has a different name and needs the other wheel. It checks both directory and individual selection. Replacing a reviewed file with an identical copy during approval must stop the run. A damaged replacement must also fail even with a good copy in storage. Look for `Interactive wheels passed` after the test removes the original library, rechecks the first checkpoint, prepares another environment and restores the first.

`Interactive checkout passed` covers [a local Git clone](docs/architecture.md#what-survives-a-fresh-checkout) of the four committed files. The clone must report wheel 1 missing at first, then wheel 2 after only the first archive verifies. Its history must stay empty until the full set passes. The two histories must remain independent after it runs. Only the disposable hosted runner exercises account registration.

```sh
cargo test --frozen -p slingy-platform --lib python_worker -- --ignored --test-threads=1
cargo test --frozen -p slingy-platform --lib observation -- --ignored --test-threads=1
cargo test --frozen -p slingy-platform --lib diagnostics -- --ignored --test-threads=1
cargo test --frozen -p slingy-cli --lib workflow -- --ignored --test-threads=1
```

Run `cargo test --frozen --workspace history` for [history inspection](docs/commands.md#inspect-environment-history). The hosted CLI check also tries an unregistered checkout and an empty Main, then compares the project and registry snapshots. Look for `Read-only history passed`.

`Wheel extraction   exercised` confirms both checkouts built their own private candidate. A separate worker must [load the extracted source](docs/architecture.md#which-copy-of-the-library-ran), match its metadata and fail to read the archive or create a file in the library. Look for `Extracted import   exercised` after the supervised producer repeats those checks across all twelve attempts.

Look for `Git replay   exercised` after a third movie passes in a [fresh checkout](docs/architecture.md#what-survives-a-fresh-checkout). The ordinary suite also transfers the five files without running Python or FFmpeg. The Git tree ID in [the transfer test](crates/slingy-platform/tests/export/transfer.rs) pins the same inputs on both platforms. If you change a shared input intentionally, review the five paths and their new contents before updating the pin.

A separate [two-worker experiment](docs/architecture.md#can-an-interrupted-export-look-successful) starts with an invalid reply from Python. Look for `Worker startup   exercised` to confirm the supervisor stopped both workers and set aside the output.

The next six attempts produce `Supervised pipeline   exercised` after the test rejects three short movies and two complete movies from failed or cancelled work. The fresh retry must match every decoded frame and leave the earlier outputs untouched. The original export script and Git tree stay unchanged.

`Video descriptor   exercised` confirms that both readers failed to open the retry movie by name and then inspected it through [the same open file](docs/architecture.md#which-file-did-the-readers-inspect). The ordinary suite exercises replacements during inspection without requiring either video tool.

The next two attempts change the input during a run and then repeat the task using the edited sample. Look for `Input snapshot   exercised` after the first movie matches the old sample and the second matches the [changed final frame](docs/architecture.md#what-if-the-sample-changes-during-export). `Generation recheck   exercised` confirms the new result used the original package directory.

The final three attempts [change the library location and return](docs/architecture.md#can-the-export-switch-package-directories-and-return). Look for `Generation switch   exercised` after a rejected replacement, a successful switch with the original directory pinned and a fresh export on the restored generation. `Generation replay   exercised` confirms that all twelve attempts left the five-file Git index intact and only the deliberate sample edit in the checkout.

To see the four recorded checkpoints for that trial alone, run

```sh
cargo test --frozen -p slingy-platform --test export supervised_pipeline -- --ignored --show-output
```

`Generation history   exercised` confirms that the read-only history reader found the original selection, input recheck, switch and return in the disposable registry. The fixture removes its private state when the test finishes.

## Repeat the Metal trial

On an Apple silicon Mac with a working Metal device, developer tools and the legacy sandbox launcher, run

```sh
cargo test --frozen -p slingy-platform --test metal_boundary -- --ignored --exact metal_boundary --show-output
```

Only `Metal boundary   exercised` confirms that all [four launches](docs/architecture.md#can-a-restricted-program-still-use-the-gpu) passed. The ordinary suite compiles and links the fixed Objective-C helper on Apple silicon. Running it requires an explicit hardware trial. A hosted build, a skipped test or a missing default device supplies no GPU result.

The program works on generated integers and two test-owned listeners. It loads no project code. If the controls behave differently on another OS or device, record the failing stage and leave the host's restrictions in place.

## Propose a change

- Explain the user-visible result and the failure it prevents. Include what should stay untouched if the operation fails halfway.
- Keep [project semantics](docs/architecture.md) consistent across the CLI, Control Rooms and automated clients.
- For language changes, show the smallest useful diff to a project definition and a diagnostic for an invalid edit.
- For platform work, identify the actual host, target and backend tested. Include an unsupported case and the expected refusal.
- Distinguish design proposals from tested behaviour. Keep the [roadmap](docs/roadmap.md) aligned with that evidence.

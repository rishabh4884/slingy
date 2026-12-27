# Roadmap

The first milestone is a task that works on a clean machine using the published project and its approved inputs.

## 1. Explain a missing dependency

**Available now.** [Read-only inspection and validation](commands.md) cover Slingy declarations, explicit modules and native metadata for Python and Rust. They detect unresolved names, unsafe paths and missing declared files.

`inspect` follows Python imports from entry points through local modules. It links names to declarations and lock versions, reports possible local shadowing and marks dynamic imports it cannot resolve.

It also finds literal program names in supported Python subprocess calls and checks which tasks declare those tools.

`plan` reviews one task's requirements, selected input, target and [properties to verify](commands.md#what-would-count-as-a-successful-result). It identifies conflicting Python version ranges for packages that share an interpreter and distinguishes local version preferences from requirements.

The plan separates requested access, possible side effects and unknowns for preparation, execution and verification. It follows Python lock entries from declared packages to their dependencies, shows where a path becomes ambiguous and reports file sizes and SHA-256 coverage.

For a selected target, `plan` narrows the wheel candidates for each Python runtime and [estimates their sizes](commands.md#how-large-are-the-candidate-wheels). It keeps files with unknown compatibility visible. The preparation review identifies possible local and remote package access from the relevant Python lock entries.

For a registered Main, the platform can [prepare one locked wheel](architecture.md#when-can-a-registered-project-prepare-a-wheel) from a stream or [one explicitly selected local file](architecture.md#how-does-slingy-read-an-offline-wheel). It rechecks the task and registration before and after the read. With separate approval the platform can [retain a local wheel and reuse it after restart](architecture.md#what-survives-an-offline-restart). Remote sources, user-facing transfer approval, retained storage cleanup and installation remain open.

`plan` and `doctor` show [which candidate wheels have complete pins](commands.md#which-wheels-could-slingy-verify). With approval the platform can [check retained wheels for a whole task](architecture.md#which-wheels-are-already-here) within one read budget. A full offline reconstruction still needs the selected builds, interpreter, tools, data and a verified run.

The approved inventory [estimates remaining transfers](architecture.md#how-much-still-needs-to-transfer) assuming reuse of verified local builds. Slingy also [checks available space](architecture.md#will-a-private-wheel-copy-fit) before and during private wheel copies.

For a subset of staged wheels the platform can [measure expansion](architecture.md#how-much-would-the-wheel-expand), [verify file hashes against RECORD](architecture.md#do-the-files-match-the-wheel-manifest) and [match package and build labels to the lock](architecture.md#is-this-the-build-the-lock-selected) without extracting files.

For a set of selected builds, the platform can [check proposed installation paths](architecture.md#would-two-wheels-write-the-same-file) in one empty environment and [estimate space per file](architecture.md#how-much-space-might-those-files-need) on the destination volume. With separate approval it can [extract a fresh private candidate](architecture.md#how-does-slingy-extract-a-private-candidate), protect reserved interpreter and launcher paths and [verify a named candidate after interruption](architecture.md#what-if-extraction-stops-halfway).

For one registered task, a provider can [select retained builds for a single runtime](architecture.md#can-a-task-prepare-several-packages-together). The platform stages the whole selection under one budget, checks the plan before and after publication and leaves a stale candidate inactive.

For a registered Main, the platform can [switch a checked package generation](architecture.md#when-can-a-task-switch-environments), [keep existing jobs on their original version](architecture.md#what-keeps-an-existing-job-on-its-generation) and [recheck changed inputs without extracting another copy](architecture.md#does-a-new-sample-require-new-packages). This requires a trusted controller and a version 4 registry.

[Interactive Python verification](commands.md#verify-a-python-task) now covers one trusted script, an optional local input and measured stdout checks. It can activate a standard library environment or a small set of locked wheels, recheck changed inputs and restore an earlier generation. Dependency resolution, publisher trust, broader runtime compatibility, launcher generation, the installed manifest, abandoned draft cleanup and registry migration remain open.

`plan` identifies the [providers needed for preparation](commands.md#who-would-prepare-this-task). It ties lock evidence to the appropriate manager and shows which package sets need review when several managers target one interpreter.

`doctor` compares the local system view with the selected target. It flags [private data and credentials](commands.md#diagnose-a-task) a collaborator may need, task blockers, missing checks and possible package or tool problems. The [capability review](commands.md#does-the-task-need-a-gpu) separates mandatory hardware, preferences and features of individual tools. Each still needs verification on the intended target.

An [approved Python trial](commands.md#which-package-supplies-the-import) can match imports in the script to exact files and versions supplied by verified wheels, including packages that use a different import name.

New Python environments [sample named modules](commands.md#which-modules-appeared-during-the-run) before and after the script, separately from its output. Earlier checkpoints keep their original worker. Dynamic imports and modules removed between samples remain open.

An approved trial can [check a numeric result](commands.md#how-can-i-check-the-answer) even when a wrong answer would have the same byte and line counts. Invalid output or a missed bound leaves the active checkpoint alone.

[Import diagnostics](commands.md#why-did-the-import-fail) can distinguish a missing module, a name import failure and a missing dependency inside a verified wheel. Earlier workers remain available for their own checkpoints.

The [Python preview](commands.md#where-do-packages-come-from) follows simple dependency chains in a `uv.lock`, shows which packages need a shared wheel and counts it once. Incomplete or conditional selections stop before preparation.

The [approved trial](commands.md#why-did-a-wheel-pass-preview-but-stop-the-run) checks supported requirements inside each wheel against the interpreter and its own locked dependencies before the script runs. These checks cover fresh environments, rechecks and restores. A requirement for a single unselected extra stays inactive.

`slingy run --wheel-dir DIR` matches [locked builds in a private folder](commands.md#where-do-packages-come-from). Preview reports missing or conflicting candidates by number. Approval covers the selected files, with a fresh review required if a file changes while the developer decides.

The [local clone test](architecture.md#what-survives-a-fresh-checkout) checks that the same committed Python task can pass in two independent registrations. A missing retained build points back to the numbered preview. The recipient must supply its own wheels and approve its first checkpoint.

## 2. Prove a protected run

The [video export trial](architecture.md#how-the-export-trial-checks-a-real-result) connects a missing executable to a Python task. It tests the same sample with, without and again with access to the encoder. Both successful runs require a decoded H.264 result and [unchanged input evidence](architecture.md#why-an-unchanged-plan-can-need-a-new-check). The trial runs a fixed program with preinstalled tools.

The same trial [rebuilds from a five-file Git tree](architecture.md#what-survives-a-fresh-checkout) after removing the sender's working files and prepared wheel. A successful sample leaves the private dataset unverified.

Each checkout [checks two import routes](architecture.md#which-copy-of-the-library-ran). The original program loads the archive and detects a local replacement. A separate worker loads the extracted module while access to the archive is blocked. The supervised producer uses that module for the video checks.

The [Python trial](architecture.md#what-the-python-trial-proves) checks a single-file grant, a permitted output, a compiled module and denial of host loopback and Unix socket access. It repeats the checks in a child process and verifies cooperative shutdown. [Run it separately](../CONTRIBUTING.md#repeat-the-python-isolation-trial) to check a specific host.

The [shutdown trial](architecture.md#how-the-shutdown-trial-checks-for-surviving-workers) exercises forced shutdown of a fixed worker while another job continues. On macOS a descendant survived the direct worker and needed separate cooperative cleanup. Full process tree containment and recovery after losing the supervisor remain open.

The [Linux supervisor loss trial](architecture.md#what-if-the-linux-supervisor-disappears) tests whether two fixed workers release their locks after the controller dies. Reopening requires a surviving observer and independent cleanup evidence. A lost watch keeps the reservation blocked.

A [second Mac trial](architecture.md#who-owns-the-workers-when-a-terminal-disappears) keeps both workers under a surviving supervisor and prevents them from launching more processes. It checks forced cleanup after client loss and confirms a neighbouring job stays responsive.

The [supervised export experiment](architecture.md#can-an-interrupted-export-look-successful) catches a short movie even when both workers exit successfully. It also rejects complete movies after a worker failure or cancellation. In a fresh Git checkout the controller [switches package directories and returns to the original](architecture.md#can-the-export-switch-package-directories-and-return) after verifying a new export.

The [output inspection trial](architecture.md#which-file-did-the-readers-inspect) gives two readers the same open file while withholding access by name. It covers one file in private staging. Publishing verified output to a user-selected destination and recovering from an interrupted move remain open.

The [input snapshot trial](architecture.md#what-if-the-sample-changes-during-export) changes a small sample during export. It preserves the original run, detects that the result is stale for the edited input and verifies the changed frame on a fresh run. Larger and live inputs still need separate strategies.

A [Mac recovery experiment](architecture.md#how-the-mac-recovery-experiment-distinguishes-two-identical-jobs) stops one previously registered worker after both supervisors disappear while an identical job stays live. A changed reservation or a detected fork blocks recovery. This uses private interfaces and covers only a fixed process family. Containment of arbitrary programs remains open.

The [late fork trial](architecture.md#can-a-child-start-after-the-final-check) reproduces a surviving child created between the last check and the stop. A worker-only process limit prevents the same fork for this fixed program. General shell and build workloads still need a backend that can own the entire process tree.

The platform can [reserve a session](architecture.md#when-a-session-can-reopen) in private storage. Concurrent opens and attempts to reuse an interrupted session are blocked in tests.

For a [coordinated job](architecture.md#if-the-second-worker-never-starts), a failed launch or startup check triggers shutdown of its direct workers. A reopened session rejects old worker handles. Independent jobs and arbitrary descendants still need separate, enforceable ownership.

The [Metal trial](architecture.md#can-a-restricted-program-still-use-the-gpu) checks device access and shader compilation separately for one Apple silicon workload. Linux accelerator access, GPU memory isolation and sustained performance remain open.

The Python timings cover the first and repeated launches. Measuring a cold start and a warm reopen for a real Bag still requires a supported backend. Verify a project task on a clean target. Evaluate macOS and Linux separately and disclose the actual execution target.

## 3. Preserve the working setup

[`init --preview`](commands.md#preview-a-project-folder) reviews a candidate for Main and reports nearby Git and definition markers without registering the project. It can [draft a runtime and package set](commands.md#review-a-proposed-definition) from a single supported manifest and lock.

The [definition creation trial](architecture.md#what-if-someone-creates-the-definition-first) installs the reviewed bytes in a disposable checkout. It checks that a competing writer keeps its file and that Git staging stays intact.

The platform can [register Main after an approved, single-file installation](architecture.md#when-does-a-folder-become-main) in a controlled checkout. It can [recover a pending setup ID](architecture.md#which-setup-belongs-to-this-checkout), [locate a staged or moved definition after interruption](architecture.md#where-did-setup-stop) and separately [recheck the original inputs](architecture.md#does-the-original-review-still-apply). With fresh approval it can [install a private draft](architecture.md#what-if-the-draft-is-still-private) or [finish registration after the move](architecture.md#can-registration-finish-without-moving-the-file-again).

The registry [keeps private staging separate from reserved checkouts](architecture.md#can-another-project-use-this-folder-for-private-storage). A new process can [locate the right draft](architecture.md#how-does-a-new-process-find-the-right-draft) from a trusted storage folder and the checkout.

The CLI can [check the default state folder](commands.md#where-would-slingy-keep-private-state) without opening the database. Interactive [`slingy init`](commands.md#register-the-folder-as-main) can [create the first state folder](architecture.md#who-can-create-the-first-state-folder) or use an existing registry after a local account check and terminal approval. It checks for [staged removals](architecture.md#what-if-git-still-has-the-definition) even in a [fresh clone with packed objects](architecture.md#what-changes-in-a-fresh-clone). [Interactive recovery](commands.md#resume-interrupted-setup) can finish an interrupted registration when the original evidence still matches. Slingy can also [register an existing root and its included modules](commands.md#register-a-project-that-already-has-definitions) without changing the working tree. Additional Git layouts, restructuring existing definitions and automatic preparation during setup remain open.

[`slingy bag create`](commands.md#try-a-change-in-a-bag) can [copy a small, idle, registered Main](architecture.md#what-can-slingy-copy-from-main-today) outside Git. Review every saved path and the copy cost. Edit the copy independently, compare it against Main with `bag diff` and [check a trusted script](commands.md#check-an-experiment) using the standard library. Independent environment histories, interrupted creation recovery, retirement and promotion remain open.

The [independent repository trial](architecture.md#what-the-git-trial-proves) preserves staged and unstaged edits in disposable repositories. Extend this to idle Bag capture with explicit handling for unsupported Git states.

The [file duplication trial](../crates/slingy-platform/src/tests/storage.rs) exercises filesystem cloning and independent writes. A capture can now [clone verified duplicate files within its own draft](architecture.md#what-can-slingy-copy-from-main-today) with approval for the full copy cost. Unique files still require a byte copy. Physical storage growth, actual cross-volume transfers and consistency across active writers still need measurement.

The [generation tests](../crates/slingy-platform/tests/stage_wheel/destinations/set/registered/generations.rs) restore an earlier package directory after a fresh trial and keep the later checkpoint available. [`slingy history`](commands.md#inspect-environment-history) lists, expands and compares these records read-only. Extend the Python restore preview to full Bag environments and live tabs. Interrupt promotion and cleanup at each durable step. Check for loss, leaks between Bags and unexpected storage growth.

### Definition explorer for the TUI

[`slingy show`](commands.md#read-a-slingy-definition) provides the source, expanded, named and tree views today. Build the [interactive explorer](commands.md#explore-definitions-in-a-control-room) with the Control Rooms. Reuse the same parser and resolved names for keyboard navigation between declarations, references, consumers and task checks. Preserve back navigation and the selected Bag. Keep raw values out of automatic summaries.

## 4. Carry the right change through Git

Exercise partial commits, multiple definitions, bypassed hooks, failed recording and a dependency conflict after a clean textual merge. Test incoming revisions without moving Main. Verify that supported experimental sessions cannot push. Confirm the published tree contains only intended changes.

## 5. Qualify a release

The [Homebrew tap](https://github.com/rishabh4884/homebrew-tap) distributes experimental builds from checksum-pinned source tags. Its installation tests check the CLI version, exact source display and validation. Broader release qualification still needs independent installation and workflow coverage on each supported host.

The [Linux distribution checks](../CONTRIBUTING.md#linux-distribution-checks) exercise builds, dependencies and CLI behaviour under Debian, Linux Mint, Fedora and Arch Linux. These containers share an Ubuntu host kernel. Record the exact distribution, architecture, filesystem and execution backend before advertising support for a task.

Compare the same work through the CLI, dashboard and Bag tabs. Test interrupted updates, accessible output and offline operation. Verify artifacts independently of the installed binary. Publish a support matrix backed by measured results. The [upstream repository](https://github.com/rishabh4884/slingy) is the intended source of official releases.

## Later work

| Topic | When to revisit it |
| --- | --- |
| Full Linux virtual machines | Before claiming native isolation on a distribution, boot its own kernel with default security policies. Exercise network denial, descendant cleanup, interrupted recovery, and cloning or safe fallback on ext4, Btrfs and XFS. Check labelled files under Fedora's default SELinux policy. Include a host missing required containment. |
| Physical Linux hardware | Before hardware support claims, test native x86-64 and ARM64, real NVIDIA and AMD GPU workloads, and storage growth and latency under sustained writes. Record device and driver versions and verify that file and network restrictions hold. |
| Discovery from IDEs and outside terminals | Opt-in attribution to an initialised project without collecting unrelated activity. |
| Broader search for equivalent environments | Task checks that can reject a misleading alternative, with a clear cost limit. |
| Fine-grained reuse in large mutable files | Measured storage savings beyond filesystem cloning and whole-object reuse. |
| Duplicating a running Bag | A coherent point across active writers, databases and Git state, with safe cancellation. |
| An integrated conversational assistant | A specific benefit beyond documented syntax and validated commands. The engine must work independently. |
| Complete sample project | After the core workflow works, publish a self-contained project with tested commands, expected results and a reproducible failure. |

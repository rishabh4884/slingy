# The .slingy language

A `.slingy` file describes what a project needs to do useful work. Start at a task and follow its references to the runtime, package set, tools, services, data and hardware it uses. Finish at the check that defines a successful result.

This document describes the language design. The parser is still to be built.

## What belongs in a definition?

| Declaration | Responsibility |
| --- | --- |
| `target` and `runtime` | Identify a supported execution target and the runtime constraints. |
| `packages` | Connect the existing package manager, manifest and lock to a runtime. |
| `tool` and `service` | Name required executables, capabilities and services, including readiness and storage needs. |
| `input` and `secret` | Identify an input the task can request. Resolve private bindings locally. |
| `hardware` | Describe a capability the execution environment must demonstrate. |
| `task` | Connect those declarations to an executable and its literal arguments. |
| `check` | Define the input case, expected result and time limit. |

## Read the relationships

References start with `@`. A task names components with `using`, data with `reading` and services with `connecting`. A `requires` condition must hold. A `prefers` condition allows a visible alternative when the task permits it.

The distinction matters on another machine. If a required capability is missing, explain which tasks are blocked. If a permitted alternative works, record what changed and what passed. Keep that local choice separate from the project’s shared requirements.

## Keep ownership clear

The package manager owns its lock. Slingy owns the relationships that cross tools and runtimes. Distinguish the requirements a developer writes from exact selections for a target and evidence from a particular run. A declaration can request access. Only local policy and the developer can grant it.

Start with one file. Split it when separate parts of the project have clear owners. Keep shared requirements in one place. Show the proposed moves and ask before reorganising existing files.

## Keep changes reviewable

Preserve comments, ordering and unrelated edits. Report a bad reference at its use and a conflict at both declarations. Apply the same validation to human and automated edits. Reading a definition must never start a program.

See [Architecture](architecture.md) for the relationship between the tracked definition, private bindings and local checkpoints.

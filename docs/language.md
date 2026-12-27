# The .slingy language

A `.slingy` file describes what a project needs to do useful work. Start at a task and follow its references to the runtime, package set, tools, services, data and hardware it uses. Finish at the check that defines a successful result.

[Inspect and validate](commands.md) read the following subset of Slingy 1. They check structure and relationships. They never run tasks, test hardware, resolve private bindings or verify an output.

## Files and names

- Start the root `.slingy` with `slingy 1`, then `project` and a quoted name. An included file starts with `module 1` and has no project header.
- Put `include` directives before declarations. Each takes a quoted path ending in `.slingy`, relative to the project root even inside a module. Only explicitly included modules are loaded.
- Write a declaration as a kind, a unique name and fields in braces. Names start with a lowercase ASCII letter and allow lowercase letters, digits, hyphens and underscores, up to 64 characters. Prefix references with `@`. Forward references work across modules.
- Use UTF-8, LF or CRLF, double-quoted strings with JSON escapes and `#` for comments outside strings. Strings are literal. Durations are positive integers followed by `ms`, `s` or `m`.

## Supported declarations

| Kind | Fields |
| --- | --- |
| `target` | `os`, `arch` and optional `abi`. |
| `runtime` | Provider in `using` and a `version` constraint. |
| `packages` | Manager in `using`, runtime reference in `into`, manifest path in `from` and optional lock path in `locked by`. |
| `tool` | `using`, `from` and `version`. Optional `runtime` reference and `requires` capability string. |
| `service` | `using`, `version`, `storage private` or `storage temporary`, `port auto` and `ready within` a duration. |
| `input` | A project path in `from` or a binding in `from private`, plus `expose as`. Only read access is supported. |
| `secret` | A binding name in `from private` and variable name in `expose as`. Keep credentials out of the file. |
| `settings` | Quoted keys assigned with `=` to strings, numbers or booleans. |
| `hardware` | Capability string in `requires`. |
| `task` | `run` with a runtime or tool reference and optional quoted arguments. Other relationships are optional. |
| `check` | Task reference in `for`, optional input in `with`, one `expect` block and a `timeout`. |

Tasks can name dependencies with `using`, services with `connecting`, secrets with `requesting` and settings with `configured by`. Separate multiple references with commas. For `reading`, separate alternative inputs with `or`. Use `requires` for mandatory hardware and `prefers` for a preference.

When the same hardware reference appears in both lists, [task review](commands.md#does-the-task-need-a-gpu) flags the overlap and treats the device as required. A tool's `requires` field describes a feature of the executable. It does not request hardware access.

### What can a check expect?

An `expect` block takes a kind, a quoted subject and at least one assertion. Supported assertions cover `video` codec, resolution and duration, `http` status and response time, and `metric` minimum and maximum. If the task reads alternative inputs, select one with `with`. Validation checks that it belongs to the referenced task.

| Check | Comparison rule |
| --- | --- |
| `video` | Match the codec name and pixel dimensions exactly when requested. `duration 30s within 100ms` includes both 29.900 and 30.100 seconds. Omitting `within` requires exact duration. |
| `http` | Match the requested status and keep the response time at or below the declared limit. The overall check has its own timeout. |
| `metric` | Compare decimal values exactly, including both endpoints. A minimum above the maximum is an error. |

The core can compare one supplied measurement with the applicable assertions. It distinguishes missing, duplicate, invalid and late results from a measured mismatch. A trusted reader must still establish which run produced the result and which input it used. [Planning](commands.md#what-would-count-as-a-successful-result) performs no measurement.

The [offline Python runner](commands.md#verify-a-python-task) can measure `expect metric "stdout.lines" { minimum 1 }` and `expect metric "stdout.bytes" { maximum 4096 }`. Both refer to the actual byte stream. The limits apply before escaping or shortening output for display.

Use [`expect metric "stdout.number" { minimum -0.01 maximum 0.01 }`](commands.md#how-can-i-check-the-answer) for a script that prints a single decimal. The syntax matches Slingy's metric bounds. Use an optional minus sign, one or more ASCII digits and an optional decimal point followed by at least one digit. Include the zero in values such as `0.5`. The integer part can range from 0 through 9007199254740991, with no leading zeroes. Trailing fractional zeroes do not affect equality. The 64 KiB stdout limit includes any final LF or CRLF.

## Where validation stops

Duplicate names, repeated fields, cycles, missing references, wrong reference types and missing declared manifests or locks are errors. Missing local inputs and a final root `recording current` marked `partial` or `stale` appear as gaps. Generated `selection` and `pin` blocks are unsupported.

The reader allows up to 16 include levels, 256 files, 16 MiB of definition text, 100,000 declarations and 100,000 references including includes. String literals can use up to 64 KiB including quotes.

## Planned editing and execution

The [setup preview](commands.md#review-a-proposed-definition) can already propose a project header, a runtime and a package set in memory. The language reader parses the generated text before display. Existing definitions are preserved.

Native package managers will continue to own their locks. Slingy will connect requirements across tools, keep local substitutions separate from shared requirements and request approval before reorganising existing definitions. Edits should preserve comments, order and unrelated work. A declaration can request access. Only local policy and the developer can grant it.

See [Architecture](architecture.md) for the relationship between the tracked definition, private bindings and local checkpoints.

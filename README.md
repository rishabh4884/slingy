# Slingy

**Git remembers how your code changed. Slingy remembers what made it work.**

You can check out the exact commit you shipped a year ago. Can you open it and get back to work?

Part of that project lives outside the repository. A compiler your shell happens to find. A service you configured once and left running. A library the app downloads the first time you use a particular feature. The longer everything works, the easier it is to forget how much your machine is doing for you.

We’re building Slingy to give that working world a history of its own. Start from a project that works, take it in several directions at once, and share the version you trust through ordinary Git.

> **Early development.** You can [run a trusted Python task offline](docs/commands.md#verify-a-python-task), check its output and return to a previous environment with today's files intact. You can also [make an editable copy](docs/commands.md#try-a-change-in-a-bag) of a small project outside Git. Independent Bag environments, promotion and automatic recording at commit time are still ahead.

## Install the alpha

```sh
brew install rishabh4884/tap/slingy
slingy --version
slingy inspect .
```

Run the last command in a Python or Rust project. You can see where its dependencies come from before changing a file or running project code.

Prefer a terminal menu? Run `slingy dashboard` in the project folder. Check the active checkpoint, follow declarations with **t**, or choose a numbered Bag to compare and test your edits. Press **?** for help or **q** to quit. Confirm each key with Enter.

The [Homebrew tap](https://github.com/rishabh4884/homebrew-tap) builds a tagged version of this repository from source. The first install can take several minutes. If Homebrew asks for trust, review the [formula](https://github.com/rishabh4884/homebrew-tap/blob/main/Formula/slingy.rb) and run `brew trust --formula rishabh4884/tap/slingy`, then repeat the install.

## From a Python file to a working checkpoint

Start in a new, empty folder outside Git. Use a project you trust and a [supported system Python](docs/commands.md#what-can-run). These commands need alpha.2 or later.

```sh
printf 'print(6 * 7)\n' > job.py
slingy draft job.py --expect 42 --write
slingy init
slingy run --preview
slingy run
slingy history
```

Review the proposed `.slingy`, register the folder as **Main**, then approve the run. If Python prints `42`, you can select **H1** as your first working environment. Change the calculation to `6 * 8` and run again. The script succeeds, but the answer is wrong. Check `slingy history` to see that H1 is still selected. Your edit stays in the file.

### Test an edit away from Main

Keep the folder idle. The preview reads **every saved file, including hidden files**. Review the full list and approve an independent copy.

```sh
slingy bag create experiment --preview
slingy bag create experiment
slingy bag path experiment
```

Edit `job.py` in the reported folder to print `40 + 2`. Back in Main, compare the two folders and check the experiment against its own definition.

```sh
slingy bag diff experiment
slingy bag check experiment --preview
slingy bag check experiment
```

The [Bag check](docs/commands.md#check-an-experiment) runs the saved script once with the system Python standard library. Your original script and Main’s checkpoint stay in place. To explore a second idea from the first experiment’s latest edits, use `slingy bag create variation --from experiment`.

## Try Slingy on its own source

From this checkout with stable Rust and a C compiler installed, run

```sh
cargo build --locked --bin slingy
./target/debug/slingy inspect .
```

You’ll see how the three crates share a lockfile and which dependencies each declares. Point the same binary at a Python project to [follow imports](docs/commands.md#what-does-this-python-task-import) through local modules. If a local file could take the place of a locked library, Slingy shows you the file, the import and the matching lock versions. No package installation or project setup is required.

Try [`slingy init --preview crates/slingy-core`](docs/commands.md#preview-a-project-folder) from the same checkout. The crate has its own manifest, but the Git marker sits two levels up. Slingy flags that difference before you choose which folder to make Main. The preview leaves your files and Git staging untouched.

On a standalone Python or Rust project, the same command can [draft the start of a `.slingy` file](docs/commands.md#review-a-proposed-definition) from the manifest and lock. The draft connects the runtime to the package manager you already use without copying the dependency list. Alongside it, you can see [what setup would change](docs/commands.md#what-would-setup-change) in your project and what Slingy would keep private.

When the draft looks right, run [`slingy init`](docs/commands.md#register-the-folder-as-main) in that project. The terminal shows the exact file and the location of Slingy's private records. Approve it to make the current folder **Main**, with your staged and unstaged work intact. Press Enter to leave everything alone. Registration leaves the environment unverified.

**Cloned a project that already uses Slingy?** Run [`slingy init --preview`](docs/commands.md#register-a-project-that-already-has-definitions) at the root. Review the definition files, private inputs and local libraries a teammate might need. Then `slingy init` can register your checkout without rewriting a single project file. The definitions travel with Git. Your registration stays on your machine.

If your terminal closes halfway through setup, run [`slingy init --resume`](docs/commands.md#resume-interrupted-setup) in the same folder. Slingy can confirm a completed registration or check where a new draft landed. If the draft is already in place, you can finish registration without writing it again.

**Want to understand a project before you run it?** [`slingy show`](docs/commands.md#read-a-slingy-definition) opens the definition in your terminal. Use `slingy show --tree` to follow a task to its runtime, inputs and checks. Pick a name from that tree and run `slingy show @name` to read its exact declaration, even if it lives in an included module.

[`slingy validate`](docs/commands.md) checks declarations and references. Use [`slingy plan`](docs/commands.md#review-a-task-before-running-it) to follow one task from its input to its checks. [`slingy doctor`](docs/commands.md#diagnose-a-task) points you to the file and line where a task might call a program it never declared.

The preview also flags [local libraries a teammate might be missing](docs/commands.md#can-a-teammate-obtain-the-same-package). With a Python `uv.lock`, you can trace which dependency brought a library in and [compare the available wheels](docs/commands.md#which-wheels-could-work-on-this-target) with the Python version and platform the task needs before downloading a single file.

### Give a working environment a history

Run `slingy run --preview` to see what Slingy can check for a [supported task](docs/commands.md#verify-a-python-task). If two packages need the same library, the preview [lists it once and shows both reasons](docs/commands.md#where-do-packages-come-from). After registration, `slingy run` asks to prepare and test the environment. You see the measurements before deciding whether to make the result active.

Already have the wheels for a locked Python project? Point `slingy run --preview --wheel-dir DIR` at a private folder. Slingy matches the builds, flags gaps and waits for approval before reading any archive. Once it has verified and retained the wheels, you can run the task again offline without the folder.

If a calculation should print `42`, a line count would also accept `41`. Use [`stdout.number`](docs/commands.md#how-can-i-check-the-answer) to check the answer down to the last decimal place. You can also see [which modules appeared during the run](docs/commands.md#which-modules-appeared-during-the-run) and which verified wheel supplied a matching file.

When an [import fails](docs/commands.md#why-did-the-import-fail), the distinction matters. Did Python fail to find the module on line 3 of your script? Or did it reach a library whose own dependency was missing? Slingy can point to the script line or the exact wheel and version involved.

If the first run selects H1, `slingy run --fresh` can test a second environment beside it. Compare them with `slingy history diff H1 H2`. To try the first one again, use `slingy restore H1`. Slingy checks that the older environment still matches the required builds and runtime, then tests it against your **current** code and input. A failed trial leaves the active selection alone.

This experimental path needs a trusted, single-file CPython task with supported output checks. Keep unfamiliar projects in preview.

## Where we’re headed

### Experiment without giving up the setup you rely on

You’re halfway through a change. Some of it is staged. You’ve edited the same files again. You want to try a new runtime, and you still need the current setup this afternoon.

A **Bag** is an isolated, editable workspace that starts from your saved work. It has its own files, tools, settings and local Git state. What you staged stays staged. Your later edits come along too.

Try the upgrade in one Bag while you keep working in the other. See two ways forward? Start another Bag from the experiment itself. Each gets its own [Control Room](docs/commands.md) with shell tabs, running tasks and environment history.

When you’re ready, review the changes and promote the Bag you want to **Main**. Your original project folder stays in place. You can keep the previous Main as a separate Bag.

### Change the code and the environment independently

The last time your build passed might be three dependency changes ago, all on the same commit. Slingy keeps a checkpoint for each managed environment change, so you can go back to that setup while keeping today’s code.

| Question | How to investigate |
| --- | --- |
| Did the runtime upgrade break the build? | Run today’s code against yesterday’s environment. Keep your edits and staging intact. |
| Will a teammate’s changes work with my setup? | Try their revision in a local Bag before pulling it into Main. |
| Why is the same task slower on another machine? | Compare which tools and hardware each run used. Test the suspected difference in isolation. |

### What travels with a commit?

Slingy reads the manifests and lockfiles you already use. With your approval, it follows a task as it runs to discover what else it depends on. A readable [`.slingy` file](docs/language.md) connects those requirements to the task and the checks that show it works.

An ordinary Git commit is where the two histories meet. With integration enabled, Slingy checks the exact changes Git will record and updates the relevant parts of the definition. Credentials, private paths and local checkpoints stay on your machine.

On the next machine, Slingy checks what’s available, prepares the approved setup in isolation and runs the same checks. If the hardware or software differs, your teammate can see what changed, which tasks passed and what still needs attention.

**The next person to open your project should be able to pick up where you left off.** Even if that person is you, a year from now.

[Architecture](docs/architecture.md) · [Roadmap](docs/roadmap.md) · [Contributing](CONTRIBUTING.md) · [MIT License](LICENSE)

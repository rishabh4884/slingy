# How Slingy should work

The design starts with a distinction that shows up on almost every developer’s laptop. **The setup I have, the setup I intend to share and the setup someone else has verified are three different things.**

A local fix can make a task pass while the committed project still fails on a clean machine. A new Bag should preserve that fix. An unrelated commit should leave the shared requirements alone. A teammate needs fresh evidence for the revision they actually received.

## The records behind a task

| Record | Where it belongs | What it answers |
| --- | --- | --- |
| Definition | Project `.slingy` files and native manifests | What does the task require? |
| Resolution | Portable selections and native locks | Which artifacts were chosen for a target? |
| Binding | Private local state | Where can this Bag access an approved private input? |
| Checkpoint | One Bag’s local history | Which managed environment could I restore? |
| Evidence | A specific run | Which source, inputs, environment and checks produced this result? |

Only the first two belong in the portable environment description. Evidence can expire independently. When a tool changes, recheck the tasks that depend on it. Reuse other results only while all of their inputs still match.

## From a file to a verified run

1. **Inspect passively.** Read bounded project files. Report declared dependencies, imports, external tools and unknowns. Opening an unfamiliar checkout must leave its code, hooks and installers idle.
2. **Review effects.** Show the commands, providers, paths, network access and costs the plan can identify. A project can request authority. Only local policy and the developer can grant it.
3. **Prepare privately.** Build a candidate environment alongside the working one. Use the existing package manager. A change to its lockfile is a visible project edit. Recheck affected inputs if the developer keeps editing.
4. **Run within the approved boundary.** Test the actual capability, including access to any required device. If the boundary cannot be enforced, explain which operation is blocked. Keep inspection available.
5. **Check the result.** Record the target, input case, substitutions and measured output. Report precisely which checks passed and which tasks remain unverified.
6. **Preserve the working state.** Keep the previous environment available through preparation and recovery. On interruption, first determine which changes took effect. Preserve conflicting edits for the developer.

### What the Python trial proves

Granting access to a sample should leave the rest of its directory private. The [Python trial](../crates/slingy-platform/tests/python_boundary.rs) gives a fixed program one input file and a writable output directory. It uses the compiled `zlib` module to compute a known checksum. The parent verifies the output independently.

A control run first reads two other files, opens the input for writing, creates a file outside the output directory and contacts two listeners on the host. One listens on the loopback network. The other uses a Unix socket, the kind a local developer agent might use. Both belong to the test. The restricted run must fail at each operation while still producing the same checksum. A missing control file or an unreachable listener fails the trial.

A disposable launcher starts with a synthetic token in its environment and a temporary file on standard input. The control confirms it inherited both. The restricted launch clears the environment and replaces standard input with a null device. Both Python processes check the file identity without reading the stream. This tests two routes by which a program could inherit private information. It leaves other open handles, credential stores and operating system services unverified.

The Python parent and one child each perform these checks. After writing its own output the child signals that it is ready, then waits for the parent to close a private pipe. The parent checks the worker is still alive, closes the pipe and collects its exit status.

Linux uses a private filesystem view and isolated network namespace through Bubblewrap. The macOS experiment uses a deprecated launcher with a private profile format. Neither trial establishes complete process supervision, credential protection, device isolation or a supported backend for running arbitrary projects. The [interactive Python path](#how-does-the-cli-check-a-python-script) has a smaller scope. It accepts only trusted scripts.

### How the export trial checks a real result

The [export trial](../crates/slingy-platform/tests/export.rs) starts with a Python task that calls FFmpeg. Slingy finds the call and reports the undeclared tool. The harness adds the declaration and holds the reviewed task and sample fixed for three runs. With access to the encoder, the export must pass. Without it, the task must fail at encoder lookup and leave no output. Restoring access must produce a second passing result. This tests the dependency on this execution path. Other encoders might also work.

Two read-only launches inspect the movie. FFprobe supplies stream metadata and counts decoded frames. The [core comparison](../crates/slingy-core/src/inspection/plan/verification.rs) applies the selected check for H.264, 1920 × 1080 pixels and 30 seconds within 100 ms, under a two-minute deadline. A separate decode gives a checksum for every frame. Rust independently reconstructs the expected pixels at one frame per second and rejects even a single changed brightness level.

The harness creates a fresh output directory per run and keeps previous results out of reach. It runs only its embedded program and assumes trusted, stable system tools. The Mac profile follows the encoder's linked Homebrew libraries individually. Tool acquisition, general workload supervision and reproducibility for a developer's own project are still open. See the [trial instructions](../CONTRIBUTING.md#repeat-the-video-export-trial).

### Which copy of the library ran?

The export uses a [small Python wheel](../crates/slingy-platform/tests/export/wheel.rs) to unpack the sample. The harness builds it offline and tests it against a size and SHA-256 value fixed in advance. Changing one byte must fail before Python can import the package. The intact archive passes through private staging and a second check of the read-only copy.

The application directory comes first on the import path. In the clean run, the fixed program checks the module's origin against the archive and its distribution metadata. The harness then places a local module with the **same name and version** in that directory. Passive review flags a possible shadow. The running program identifies the local file and stops before export. The lockfile and wheel stay unchanged.

The sender and receiver each [extract a private candidate](#how-does-slingy-extract-a-private-candidate) as well. A second Python worker gets read access to just the extracted library and its runtime. It knows the archive's exact name and must fail to open it. It checks the source loader, module path, release metadata and file list. Creating a file beside the module must fail even though the controller owns the directory.

The [supervised producer](#can-an-interrupted-export-look-successful) uses this extracted module to decode the sample. Both import routes use a cooperative program and a fixed pure Python wheel. A package manager installation, a compiled wheel and update discovery remain open. An untrusted program's own account of what it loaded would need independent confirmation.

### What survives a fresh checkout?

The [transfer test](../crates/slingy-platform/tests/export/transfer.rs) gives Git exactly five files from the working export. They are the definition, Python script, manifest, lockfile and compressed sample. The previous movies, logs, neighbouring file and local Python replacement are still present when Git stages those files. Both platforms require the same Git tree ID. The definition lists multiple targets so the recipient can select its own without rewriting the file.

The harness packs that tree into memory and removes the sender's project, private registry and wheel storage. It reconstructs the tree in an empty repository, verifies every staged path and checks for extra files. The recipient [registers its own Main and prepares the wheel](#when-can-a-registered-project-prepare-a-wheel) offline. The two checkouts must have different project and Main IDs. The recipient confirms the script matches the embedded program and repeats all 30 frame checks. The private case must still report an unresolved binding and no applicable check.

Each host repeats the transfer locally with a trusted test harness and preinstalled tools. The five files alone cannot supply Python, the wheel builder or FFmpeg.

The [terminal test](../.github/scripts/check-init.py) also exercises a real Git commit and local clone for a smaller Python calculation. It commits only the definition, manifest, lock and script. The first checkout reaches `H3` and keeps its verified wheels. With the same files and a separate registration, the second checkout must report a missing wheel. Once supplied with both original archives, it must independently produce `42`, activate its own `H1` and leave the first checkout at `H3`. Both checkouts use the same host interpreter. Remote exchange and clean-machine provisioning still need their own tests.

### Why an unchanged plan can need a new check

Editing a dataset in place can leave its name, size and every declared dependency unchanged. Passive planning deliberately leaves dataset contents unread. The trial takes a separate [local revision](../crates/slingy-platform/src/revision.rs) of the approved sample before and after each run, and checks the movie before and after both readers. The other, private input stays unbound.

The caller supplies one approved path and a byte limit. Slingy reads it in bounded chunks, compares the opened file with the path again and keeps its content digest private. The same bytes in a replacement file can be distinguished from the same local revision. Matching observations cannot rule out intervening writes. A workload with concurrent writers still needs a stable snapshot.

### How the shutdown trial checks for surviving workers

Closing a terminal tab must leave work in other tabs running. The [shutdown trial](../crates/slingy-platform/tests/python_boundary/shutdown.rs) starts two restricted jobs in separate sessions. Both hold exclusive locks on their own test files. The harness first confirms it cannot take those locks.

One job acknowledges the stop request and keeps running. After a short test grace period, the [platform helper](../crates/slingy-platform/src/supervision.rs) requests termination through the direct child handle and collects its exit status. The harness must then acquire each lock previously held by that job. The other job must still hold its lock, answer a fresh request and exit normally when asked.

The unresponsive job also starts a descendant in a separate session. On Linux the test requires both locks to become available after stopping the launcher in its private process namespace.

On macOS the descendant **outlived its parent**. It reported the loss of its parent over a pipe, and the test confirmed its lock was still held after collecting the parent's exit status. The harness then closed an independent channel. This fixed descendant cooperated and released the lock. A program that ignores that channel could still be running.

These observations cover specific workers and launchers. A Bag needs independent evidence that its whole process scope is empty before releasing resources or starting a replacement session. If ownership is uncertain, retain the files and require recovery.

### What if the Linux supervisor disappears?

The [supervisor loss trial](../crates/slingy-platform/tests/python_boundary/supervisor_loss.rs) starts a separate controller in a disposable fixture. A live observer attaches to its [session reservation](#when-a-session-can-reopen) before launch. The controller starts a fixed Python worker in a private Bubblewrap PID namespace. The worker starts a descendant in a separate session. Each process holds a different file lock.

The observer waits until both locks are held and the worker acknowledges that it will ignore a closed input pipe. Then it terminates the controller through its own child handle, leaving the control channel open. Both locks must become available before the workers' safety alarms. A neighbouring job must still hold its own lock and respond.

The trial repeats with and without the original observer's watch. With the watch, confirmed cleanup allows a fresh reservation. Without it, the interrupted session must stay blocked even after both locks become available. The test covers these two known workers. Arbitrary project processes can release files while still running, so this evidence cannot authorise general process recovery.

### Who owns the workers when a terminal disappears?

In the [managed Mac trial](../crates/slingy-platform/tests/python_boundary/managed.rs), a supervisor launches two workers itself. Each enters its own session. Both try to create another process by forking and by spawning the same permitted Python executable. The restricted launches must receive a permission error for each attempt. A neighbouring job proves both operations work with the extra permission.

The test terminates a disposable client while all three workers are live. The supervisor detects the closed connection. Its workers acknowledge a stop request but stay alive. [Shared shutdown](../crates/slingy-platform/src/supervision.rs) closes all their input streams, waits one grace period, requests termination through each remaining child handle and collects individual results under one confirmation deadline. The test checks both exit statuses and both independent locks before releasing the reservation. The neighbour must still answer a new request.

This arrangement works for the fixed workers because the supervisor already owns every launch. A shell, a build system and the Python export that starts FFmpeg directly still need wider supervision.

The trial repeats the shutdown with the same fork permission as the neighbour. A [disposable interpreter](../crates/slingy-platform/tests/support/limit.rs) sets its own soft and hard `RLIMIT_NPROC` to zero before loading the fixed worker with `exec`. The worker checks the limit survived, tries to raise it and requires both process creation attempts to fail with `EAGAIN`. The controller's limits must stay unchanged. This tests an unprivileged worker on macOS. It cannot prevent another service from launching a process on the worker's behalf or supply file and network isolation.

### Can an interrupted export look successful?

Yes. In a [separate pipeline experiment](../crates/slingy-platform/tests/export/pipeline.rs), the supervisor launches Python and FFmpeg independently. Only Python gets the sample and package. It sends raw frames over a pipe. Only FFmpeg gets the output directory. Neither Mac profile grants permission to fork. The Mac producer also checks its process limit before importing the package. The experiment uses the same data and output checks as the Git replay with a different producer written for this test.

The first attempt checks [startup failure](#if-the-second-worker-never-starts). Python sends an invalid reply after feeding the first frames to FFmpeg. The supervisor waits until the encoder has created the file, rejects the reply and stops both workers. The file stays out of verification even if the encoder had time to write a playable movie.

FFmpeg reports success on each of the next six attempts. The supervisor records the outcome of the whole group of workers. An independent reader checks the movie without knowing how the workers exited.

| What happened | Worker outcome | Movie check |
| --- | --- | --- |
| Cancel after 12 frames | Cancelled | Too short |
| Force the producer to stop after 12 frames | Forced | Too short |
| Producer stops early and reports success | Both exited cleanly | Too short |
| Producer fails after sending all 30 frames | Failed | Passed |
| Cancel after the last frame, both workers exit successfully | Cancelled | Passed |
| Fresh retry | Both exited cleanly | Passed |

**Only the retry passes both tests.** The three short movies decode and have the right codec and resolution. Their duration is 12 seconds instead of 30. The two rejected full movies pass even the decoded pixel comparison. Neither can stand in for the retry.

The trial starts from a fresh checkout of the same [five-file tree](#what-survives-a-fresh-checkout). Each attempt gets a new worker session, empty output directory and independent measurements. A retry can reuse the prepared package directory after rechecking its contents, the tools and the task. The controller keeps rejected outputs separate. The first successful retry activates the first generation and must leave all six rejected outputs untouched.

### What if the sample changes during export?

The next two attempts keep the same task, package and video checks. Before each launch, the controller captures a [small input snapshot](../crates/slingy-platform/src/revision.rs) and checks its revision against the selected sample. It sends the 39 bytes through the producer's input pipe. The producer must fail to open the live file by name.

After frame 12, the test edits the source without changing its size. The running export finishes with all 30 original frames. Both workers succeed and the checks pass. The input recheck still catches the edit. **The movie is valid for the old sample and stale for the new one.** The environment stays unchanged.

The test then selects the new sample and runs again. The final frame's brightness changes from 206 to 207. The new movie passes the same codec, resolution and duration checks, matches the updated pixels and fails comparison with the old pixels.

This method keeps one explicitly approved input in memory under a byte limit. It preserves the bytes read during capture. It cannot guarantee a consistent point across concurrent writers, freeze a database or make a large dataset cheap to copy.

### Can the export switch package directories and return?

The changed sample earns a second checkpoint on the original generation. The controller then prepares the same locked wheel in a different layout. The producer must import the module from the new location. The trial binds the launcher, Python, FFmpeg, FFprobe and the fixed controller code. It assumes the host libraries stay stable.

The producer first fails after sending all 30 frames. Even though the movie passes inspection, the original directory remains active. A fresh run succeeds. With a pin still open, an idle-only switch is refused. The two directories are read-only for these workers and have independent outputs, so the controller allows a compatible switch. The old pin still reaches the original module.

The controller then selects the first checkpoint and repeats the export against the **edited** sample. This fourth checkpoint uses the original package directory. Git still reports the same staged tree, the sample is the only changed file and the private dataset remains unverified. This tests a layout change under a single interpreter. It does not establish compatibility across Python versions.

### Which file did the readers inspect?

A path can name a different movie by the time the second reader opens it. The [direct session](../crates/slingy-platform/src/supervision/session/output.rs) creates a fresh directory under a private staging root and keeps the directory open. It checks the directory before each launch and refuses an existing result before the first worker starts.

After clean exits, the controller must confirm that all writers have stopped. Slingy opens one regular file read-only, measures its contents within the approved size limit and rewinds it for inspection. The controller checks the file again afterwards, including its identity and digest. A changed file, replaced directory or lost reservation invalidates the observation. The [replacement tests](../crates/slingy-platform/tests/session_output.rs) include a different file containing exactly the same bytes.

In the supervised retry, FFprobe and FFmpeg both fail to open the movie by name. They then read the same open file through standard input, rewound between launches. The encoder puts the MP4 index first for sequential reading. Only the test harness measures movies from failed and cancelled jobs, using separate read permissions to illustrate what the worker checks caught.

This first API handles one approved `directory/file` under a stable private root. It relies on exclusive control over that root and the workers' grants. Matching observations cannot prove who produced the bytes or rule out every intervening change. Publication, recovery and cleanup require separate decisions.

### Can a registered worker be stopped after its parent dies?

The [macOS experiment](../crates/slingy-platform/tests/python_boundary/detached.c) starts a trusted launcher and one worker. The worker enters its own session and takes a file lock. While the launcher is alive, an independent helper checks the worker's parent, user and session against the launcher's fork result. It obtains a process identity from the kernel over a private socket and requires a match before and after registering an exit notification. The same checks must reject a different member of the family.

The launcher exits. The worker closes its communication channels and ignores an ordinary termination request. The helper requests forced termination with the captured identity. It never falls back to signalling a saved process number. The [test harness](../crates/slingy-platform/tests/python_boundary/detached.rs) requires both a kernel exit notification and release of the lock before the worker's own timer could expire.

| Interruption | Required outcome |
| --- | --- |
| Launcher exits | The controller can request cleanup, confirm it and reopen the session. |
| Controller disappears after registration | The helper stops the worker. A trusted observer checks the controller exit, the helper's confirmation and the original worker lock before allowing a new session. |
| Status channel fails before registration is confirmed | The helper stops the worker. The observer lacks the initial handshake and keeps the session blocked. |
| Both controller and helper disappear without an independent exit record | The worker can survive. The session stays blocked even after the worker's own timer releases its lock. |
| Both disappear with a passive observer watching the worker | Reopening waits for the kernel exit event and the original worker lock. |
| Both disappear with a recovery process authorised to stop this worker | The registered worker must stop before its safety alarm. An identical neighbouring job must keep its lock until its own controller requests shutdown. |
| The marker changes while the recovery process waits | The controller withholds permission to stop the worker. Reuse stays blocked. |
| The registered worker forks while permission is pending | The observer detects the fork before force. Even after the worker exits, the session stays blocked. |

### How the Mac recovery experiment distinguishes two identical jobs

Before the launcher leaves, an independent process checks the parent relationships and registers for fork, execution and exit events. A passive observer can wait for exit. The test worker has a seven-second safety alarm, while an ordinary program could continue indefinitely.

In the active trial, the recovery process also obtains its own kernel identity token directly from the worker over a second private socket. It checks that identity on both sides of event registration. The worker then closes the sockets. No token is saved to disk.

After losing both supervisors, the harness claims the original reservation for cleanup and rechecks the marker. Only then can it give permission over a separate pipe. The recovery process checks for outstanding events before signalling the registered worker by token. It must observe the exit and the harness must reclaim the original worker lock. A change of marker or an unexpected fork during the exchange prevents the stop.

This is a process lifetime experiment with a trusted, fixed program. The macOS SDK marks the `libproc` interfaces used here private. Registration cannot establish containment of arbitrary descendants. The CLI has no process signalling interface.

### Can a child start after the final check?

Yes. The [Mac trial](../crates/slingy-platform/tests/python_boundary/detached.c) pauses after the observer sees an empty event queue and before it signals the registered worker. It asks the worker to fork at that precise point. Two runs use the same ordering.

| Worker | Observed result |
| --- | --- |
| Ordinary process limit | The worker exits. Its child still answers a fresh request and holds the original lock. Recovery stays pending even after the test releases the child. |
| Zero process limit set on the worker before registration | The fork fails with `EAGAIN`. The observer confirms the worker exit and the harness reclaims its lock before reopening. |

The trial records whether macOS delivered a fork notification. A live reply from the child and a held lock already establish that the scope is occupied. The second case applies to a non-root worker that can do its work without starting another process. A shell or build tool needs a wider solution.

### When a session can reopen

Two terminals can ask to open the same Bag at once. A crash can also leave a worker running after the controller disappears. The [platform reservation](../crates/slingy-platform/src/supervision/reservation.rs) distinguishes these cases using a private directory outside the checkout.

- **Busy** means a controller or a recovery observer holds the directory lock.
- **Recovery required** means the lock is free but a marker remains from an unconfirmed shutdown. The controller leaves it in place and refuses to start.
- **Available** means the controller took the lock and created a fresh, empty marker. It syncs the marker and directory before returning permission to start.

The owner normally releases the reservation after independently checking cleanup. To handle a crash, a trusted observer can register during the startup handshake, before launching any workers. It opens the session marker independently and checks for the owner's exclusive lock on that file. A busy directory alone is ambiguous. Another controller might just be checking an abandoned session.

The original controller must answer the observer on the same private channel while it still holds the reservation. This prevents an old readiness message from being used to register against a newer session. If the exchange breaks, the observer discards the watch.

After the owner disappears, the observer can claim the directory lock for cleanup. This gives it no launch rights. It checks that the marker still names the file held open since registration. An old observer cannot clear a later session's marker, even when both files are empty and have identical permissions. The [concurrency tests](../crates/slingy-platform/tests/reservation.rs) race two observers and check that an undecided observer can drop its claim while leaving the marker in place.

The trusted controller must verify the entire worker scope and account for interrupted writes before releasing the marker. A fresh opener cannot register against a leftover marker. If the last observer dies, its open file and evidence are lost and the session stays blocked.

This requires cooperating controllers and a stable local directory inaccessible to workloads. The reservation cannot identify or reclaim surviving workers. The CLI uses a separate reservation for each Main during a Python trial. An unconfirmed exit prevents another trial.

### If the second worker never starts

The [direct session](../crates/slingy-platform/src/supervision/session.rs) owns the reservation and the child handles for one coordinated job. It rechecks the marker before each launch. A missing executable or changed marker stops further launches and triggers cleanup of workers already started for this job. Independent jobs need separate scopes.

A worker can also launch and exit successfully before the job is ready. The controller can [wait for a startup reply](../crates/slingy-platform/src/supervision/session/readiness.rs) while requiring specific workers to stay alive. A finite step that legitimately finishes early can be left off this list. The session checks the required workers, the reservation, the prepared output directory and the deadline again after the reply.

An early exit, invalid reply or timeout stops the coordinated job and keeps its output ineligible for verification. The controller supplies a nonblocking check. Slingy can reject a late answer but cannot interrupt a blocked check. A successful reply cannot establish that a worker will stay alive or that its descendants are contained.

Each worker handle belongs to one session. After reopening, an old handle cannot write to a new worker, take its output, query its status or stop it, even when both occupied the same position. A targeted stop leaves the other workers running. Shutting down the whole job closes admission permanently. An unconfirmed exit keeps the handles available for another shutdown attempt.

The worker outcome stays pending until the controller collects every exit. Repeating shutdown preserves the original cancellation or launch failure. A force request counts even if the worker exits successfully just as the request arrives. A clean outcome requires at least one worker. It covers only the direct workers and says nothing about later cancellation during verification or publication.

Once all direct exits are confirmed, the controller can recover the still-locked reservation. It retains that lock while checking the wider scope and handling interrupted output. In the supervised export trial this includes moving the short movie aside before the next attempt. Dropping the session attempts shutdown and leaves the recovery marker. An abrupt process death can bypass that cleanup.

If a worker exits just after the deadline, the controller can retry shutdown. If the session is dropped first, a temporary waiter collects late exit statuses while the controller lives. It has no authority to signal workers or reopen the session. If the system cannot start the waiter, the controller makes one last bounded attempt and leaves recovery required.

### Can a restricted program still use the GPU?

The [Apple silicon trial](../crates/slingy-platform/tests/metal_boundary.rs) asks a small [Metal compute program](../crates/slingy-platform/tests/metal/compute.m) to transform 4,096 integers. The control must complete a GPU command and match every result calculated independently in Rust. It also proves that the neighbouring file and two test listeners can be reached.

Three launches then use the same [test profile](../crates/slingy-platform/tests/metal/compute.sb) with different permissions.

| Graphics access | Required observation |
| --- | --- |
| Neither permission | Metal returns no default device. |
| Device only | The device and queue are available, but compiling the kernel fails. |
| Device and compiler service | The same device as the control completes the command. All 4,096 values match. |

The last launch must also fail to write its input, read the neighbouring file, create a file outside the output directory or reach either host listener. The device identifier stays out of the log.

This is evidence for one fixed workload on the tested Mac. The experiment uses a deprecated launcher and private interfaces. It cannot guarantee isolation of GPU memory between workloads, unchanged performance, support for a particular machine learning library or equivalent access inside a guest. See the [hardware trial instructions](../CONTRIBUTING.md#repeat-the-metal-trial).

## A Bag has two histories

Git owns the source tree, index, refs and commits. Slingy owns the managed environment and its checkpoints. A restore can therefore put yesterday’s interpreter under today’s source. Show the mismatch and recheck the affected tasks.

A child needs an independent writable tree and local Git state. Capture at a consistent point. Pause if a writer prevents a coherent copy. Share immutable content where safe. A read-only path to a file that Main can still change gives a child no stable snapshot. Use a protected version, make the cost of copying explicit or report that the input is live.

A service with persistent data needs its own writable storage and endpoint. Preserve a consistent version of the data when copying a Bag. Restoring an environment checkpoint cannot reverse a database migration.

**Main** is the Bag at the original project path. Promotion needs a recoverable transfer of the selected Bag’s contents, including local Git state. Check for open processes, stale editors, unique work and changes since review. Offer to keep the previous Main as a separate Bag. Verify the result before removing the promoted Bag’s old managed folder. Preserve the original directory throughout.

### What can Slingy copy from Main today?

The [capture API](../crates/slingy-platform/src/location/setup/layout/bag.rs) gives a trusted controller a private, independently writable copy of the saved files in one idle, registered Main. It supports a bounded tree outside Git. [`slingy bag create`](commands.md#try-a-change-in-a-bag) gives that copy a name. It has no running processes, independent environment, history entry or promotion command.

1. **Review the whole tree.** With permission to inspect it, `review_capture` reads file contents, including hidden files, without running project code. An ignored file such as `.env` can contain secrets. The controller can show every relative name locally with `visit_entries`, together with the file count, byte count and space estimate. Dropping the review creates no copy.
2. **Check that Main is idle.** A managed reader, pending setup, live trial or unresolved session marker blocks capture. A [checkpoint change](../crates/slingy-platform/tests/stage_wheel/destinations/set/registered/generations/capture.rs) invalidates approval even when the saved files are identical. The controller must keep outside writers and mounts stable. Rechecking cannot turn a live database into a consistent snapshot.
3. **Copy after approval.** `copy_approved` reacquires the locks and checks the registration, active checkpoint, destination and source. It builds a private draft, checks both trees, moves the draft without replacing an existing name and verifies them again. The locks stay held through publication. An interrupted attempt may leave private files. If the move cannot be confirmed, preserve both trees for review.

**Finding an edited workspace.** A [completion record](../crates/slingy-platform/src/location/setup/layout/bag/workspace.rs) binds the name to this registration, the private directory, its editable child and the record itself. The filesystem must report creation times to help distinguish reused file IDs. Lookups validate all bindings, up to 256 names, without reading the edited contents. A broken or incomplete binding blocks lookup and new copies. This detects accidental replacement. A writer with access to private storage could forge a record.

The CLI enables [cloning](../crates/slingy-platform/src/location/setup/layout/bag/cloning.rs). Slingy writes and reads back the first occurrence of a repeated file. It can then ask the filesystem for an independent copy of that verified private file. Later edits can allocate more blocks as the copies diverge. The source must be private because a whole-file clone of a growing file in Main could exceed the approved byte limit.

Slingy considers up to 32 groups of repeated nonempty files, ranked by repeated bytes. Size, digest and owner execute permission must match. If cloning is unsupported, the approved fallback is a bounded copy. Ambiguous results, storage errors and permission failures stop the operation. The receipt counts cloned and copied files. Actual disk savings depend on the filesystem and later writes.

Default limits are 4,096 files, 1,024 subdirectories, 16 levels and 256 MiB. A controller can raise them to 16,384 files, 4,096 subdirectories, 32 levels and 1 GiB. The space estimate rounds each file up to a filesystem allocation unit. Sparse files can expand. Allow for metadata and four more reads of the source plus two readbacks of the copy after review.

The first implementation requires a single volume, supported ASCII paths and ordinary writable files and directories owned by the user. It preserves owner permissions and modification times, removes access for other users and refuses links, special files, shared writes and unsupported metadata. Linux needs mount and inode flag information and rejects extended attributes, including SELinux labels. On macOS the OS-managed provenance tag must match when present.

## At the Git boundary

For a supported commit, keep a local checkpoint of the working environment. Separately, examine the tree Git intends to record. Include only a safe, relevant portable change. Preserve the user’s staging choices. If capture fails, pause. An explicit decision to continue requires a marker in the same commit’s `.slingy` file identifying which information is stale. Reconcile missed integrations honestly.

In managed sessions, only Main can push. An experiment must be promoted before publishing through ordinary Git. External clients have their own permissions. Importing a remote revision for a test is a separate, read-only operation.

### What the Git trial proves

The [standalone Git reader](../crates/slingy-platform/src/location/setup/git_review.rs) checks a small, idle, flat SHA-1 checkout against its ordinary version 2 index and a single loose root commit on `main`. It compares bytes and owner execute permission, pins the reviewed files and rechecks them without invoking Git. It supports up to 32 working files of 128 KiB each and rejects extra refs, hooks, unsupported configuration and packed layouts. This is a platform trial. CLI Bag creation still requires a project outside Git.

One file can have three versions at once. You commit A, stage B and save C. In a [disposable transfer test](../crates/slingy-platform/tests/git_transfer.rs), an independent repository receives the commit history, every staged file object and a separate copy of the working files. After the original directory moves away, committing in the copy records B and leaves C on disk. The original still has all three versions.

A control test transfers just the history. It loses the contents of a staged addition that was deleted from disk before the transfer. That is why Slingy must preserve the index and the objects it references.

The trial exercises an ordinary resolved index, both Git object formats, the same branch name and a detached commit. It uses known files and idle repositories. Live capture, unusual index flags, concurrent edits, stashes and enforcement against an explicit push remain separate work. The CLI can check Git metadata during approved setup. It never invokes Git or updates Git files.

### What if someone creates the definition first?

The [definition creation trial](../crates/slingy-platform/src/location/scope/creation.rs) starts with one manifest in Git's index and a different version on disk. The test simulates approval of the working version. It writes the proposed definition in a separate private directory on the same filesystem, syncs the file, checks its bytes and repeats the live review. A change to a private package source stops the move even when the visible proposal stays identical.

The test asks the filesystem to rename the complete file into place only if `.slingy` is still absent. Two writers can both pass the last check. Only one can create the definition. A file or symbolic link that arrives first stays untouched. The successful case checks the original index bytes, working manifest, ignored input and executable hook. The new definition remains untracked.

A rename protects one name. The rest of the checkout can still change. If the original directory moves at the last instant, its open handle keeps the write out of the replacement folder. The file can land in the moved directory. The trial detects this, a changed lock and an editor replacing the definition with identical bytes. It preserves the files for review.

The [setup coordinator](../crates/slingy-platform/src/location/setup.rs) can install one reviewed definition and register the original directory as Main. The [interactive command](commands.md#register-the-folder-as-main) uses a live review. The preview carries no authority to install a file.

### When does a folder become Main?

For a new definition the caller supplies a live review, a private registry directory and a fresh staging directory. The three locations must be separate. Reviewing a proposal opens no database. Declining creates no registration or draft. [Existing definitions](#what-happens-when-a-checkout-already-has-definitions) need only a private registration.

After approval, Slingy checks the original inputs and reserves the checkout, project ID and Main ID together. A second proposal cannot take over that reservation. The controller stages the reviewed bytes privately, checks again and installs the file without replacing an existing entry. After syncing both directories it repeats discovery against the original inputs. Only then can a short database transaction record Main at revision one. The initial registration is **unverified**. It grants no permission to install dependencies or run project code.

If setup stops after the move, the file can exist while registration is still pending. If the reply is lost after the commit, a new controller can return the existing registration without installing anything again. The [process interruption tests](../crates/slingy-platform/src/location/setup/tests.rs) distinguish those outcomes. A later edit cannot turn the historical receipt into evidence about today's files.

### What if Git still has the definition?

Deleting `.slingy` in an editor can leave a staged copy behind. Running `git rm .slingy` can remove both copies while the last commit still contains the file. Recreating it then could undo a deliberate removal. The [setup tests](../crates/slingy-platform/src/location/setup/index/history_tests.rs) cover deletions, renames, directory conflicts, case variants and unrelated edits.

After permission to read Git metadata, the controller checks two places without invoking Git.

1. The [index reader](../crates/slingy-platform/src/location/setup/index.rs) checks staged names and verifies the [index checksum](https://git-scm.com/docs/gitformat-index). It supports an absent index or ordinary version 2 entries in the default index, up to 16 MiB and 100,000 entries, with an optional cached tree.
2. The [HEAD reader](../crates/slingy-platform/src/location/setup/index/refs.rs) resolves a direct local branch or detached commit. For a repository with a commit, it requests [two Git objects](../crates/slingy-platform/src/location/setup/index/objects.rs), the commit and its top-level directory listing. It checks the expected type, size and object ID for each and resolves HEAD again. The limits before and after decompression are 1 MiB for a commit and 16 MiB for the root tree.

Either view can block creation. A staged deletion that becomes a committed deletion can pass a new review. A definition inside a subfolder leaves the root name available.

The preview and the setup coordinator also [check inherited Git settings](../crates/slingy-platform/src/location/setup/index.rs). A redirected index, work tree, repository, object store, namespace or replacement base can change what Git sees. These stop setup even without a local Git marker. For [numbered configuration](https://git-scm.com/docs/git-config), Slingy checks up to 64 key names for repository layout changes and includes. It withholds the keys and values. Opaque configuration parameters and missing or oversized keys also stop setup. Git configuration files and another process's command-line options remain outside this check.

### What changes in a fresh clone?

Git can store branch names in one table and many compressed objects in a single file. Permission for the Git check includes reading [packed refs](../crates/slingy-platform/src/location/setup/index/refs/packed.rs) and pack indexes. These tables can include names and object IDs unrelated to the current branch. The reader keeps them private. It accepts a sorted table of up to 32,768 local branches, remote branches and tags within 4 MiB. A newer loose branch takes precedence. Ambiguous names, replacements or a missing tip in a packed repository stop setup.

When a [loose object](https://git-scm.com/book/en/v2/Git-Internals-Git-Objects) is absent, the [pack reader](../crates/slingy-platform/src/location/setup/index/objects/pack.rs) looks up its ID in [version 2 pack indexes](https://git-scm.com/docs/gitformat-pack). It allows up to 32 packs and 16 MiB of indexes in total per check. It reads the selected pack's header, trailer and the ranges for the requested objects. It verifies the index checksum, each selected entry's CRC and the reconstructed object IDs. It does not scan the whole pack to recompute its checksum.

If Git stores a required object as a difference from another object, reading it would require another lookup. Setup stops there. It also stops on unsupported names, a missing HEAD, hard links to files it needs, damage to a loose copy or an unsupported index. The [clone tests](../crates/slingy-platform/src/location/setup/index/pack_tests.rs) exercise both SHA-1 and SHA-256 and compare Git files before and after registration. The caller must rule out Git overrides, replacements and redirects. Repeated checks cannot prevent a later Git write.

### Which setup belongs to this checkout?

Suppose two terminals start setup for the same folder. The [local registry](../crates/slingy-platform/src/location/registry.rs) can reserve one pending operation. The first caller gets a fresh ID. The second can retry if the registry is busy, then recover that same ID. A reservation gives neither terminal permission to run code. It cannot establish that the other terminal has stopped or that setup succeeded.

The caller supplies private local storage outside the checkout. Slingy checks the directory and its parents, the spelling of the path after a verified walk, the Git directory and the checkout's creation time where available. The registry stores fingerprints and directory numbers. A separate checkout with the same name gets its own reservation. Moving a folder, replacing its parent or putting another checkout at the old location stops reuse. File numbers can be recycled, so a returning caller must still check the independent staging record and review the project.

The [SQLite implementation](../crates/slingy-platform/src/location/registry/database.rs) uses short transactions and a rollback journal. Opening a registry can recover that journal. The [interruption test](../crates/slingy-platform/tests/registry/interruption.rs) exits after flushing an uncommitted deletion to disk. The next process must recover the original reservation. A missing, copied or unsupported registry stops setup. Only an explicit creation request can start a new database.

### What happens when a checkout already has definitions?

The [adoption controller](../crates/slingy-platform/src/location/setup/state/local/existing.rs) reviews the root and its included modules. It rechecks observed inputs after approval, including bytes omitted from the terminal. The project name comes from the definition. Two checkouts can use the same name and have independent local identities. The review checks the Git directory marker but needs no index or object reads since it never installs a file.

After approval, the controller checks for an earlier receipt or pending operation. Only a new registration needs a fresh private directory. The current registry format records that directory for each project, even when there is no draft to stage. It stays empty for adoption. A separate [transaction](../crates/slingy-platform/src/location/registry.rs) records the checkout, its private directory, the reviewed input fingerprint and the unverified Main receipt together. A failed publication rolls back the reservation too. The [rollback test](../crates/slingy-platform/src/location/registry/tests.rs) forces a failure after the receipt insert and checks the reopened database.

The database transaction cannot undo directory creation. An interruption before commit can leave an unclaimed private directory. Slingy preserves it for investigation. If the commit succeeded but its reply was lost, the next approved lookup returns the saved receipt.

### Can another project use this folder for private storage?

An empty project can look like an empty staging directory, especially before the first definition exists. Since version 3 the registry reserves the checkout and the private staging directory in one transaction before writing a draft. It compares directory identities with the roots and parents already recorded in the same registry. [Overlapping selections](../crates/slingy-platform/tests/setup/separation.rs) are refused in either order. Siblings can share a parent.

The registry retains both reservations after registration. Before accepting a new root it checks the counts and checksums of the recorded parent lists, including the root identities. This detects missing or substituted entries without scanning project folders. It still depends on protected storage and cannot discover directories moved elsewhere or reservations held by a different registry.

New registries use version 4, which adds [environment checkpoints](#when-can-a-task-switch-environments). Version 3 still supports setup and staging. Versions 1 and 2 support lookup only. Version 1 can report pending reservations. Version 2 can also return completed registrations. Slingy leaves existing databases in their original format.

The CLI can [resume interrupted setup](commands.md#resume-interrupted-setup) in the original checkout. Relinking a moved project remains open.

### Who can create the first state folder?

The [preview](commands.md#where-would-slingy-keep-private-state) consults the user's environment for a candidate. Creating private state requires an independent decision. The [first-use controller](../crates/slingy-platform/src/location/setup/state/first_use.rs) starts with a trusted home directory or an existing Linux XDG state base supplied by the caller. It uses the same placement rules and lists the missing directories for review. The [local controller](../crates/slingy-platform/src/location/setup/state/local.rs) compares the absolute home with the [OS account record](https://man7.org/linux/man-pages/man3/getpwuid.3.html). It refuses root, mismatched real and effective IDs and a different home. An absolute Linux XDG state base must be an existing directory within that home.

The controller checks ownership and permissions along the path and [inspects access lists on open directories](../crates/slingy-platform/src/location/setup/access.rs). An ordinary Mac rule that only denies deleting an ancestor is acceptable. Private directories require owner-only access and no extra ACL. Setup checks for writable local APFS on macOS and an ext-family, XFS, Btrfs, tmpfs or overlay filesystem on Linux. A filesystem type alone cannot establish what backs a mount. Use a trusted account, terminal and local storage with no untrusted writers or mount changes.

The [terminal prompt](../crates/slingy-cli/src/consent.rs) checks that input and output refer to the same foreground terminal. It displays the exact draft or the list of existing definitions and escaped locations, discards pending input and requests a fresh phrase. Declining the initial review leaves even an existing registry database unopened. If the state directory exists but the registry folder or database is missing, interactive setup stops. It never creates an empty replacement.

After approval the controller rechecks the project, Git and the existing parents. It creates each missing directory with owner-only permissions and syncs its parent. If another writer already took the name, setup stops. Existing parent permissions never change. The same approval covers the reviewed draft and initial Main registration.

If the process exits after creating the state directory but before creating its registry folder, the next preview reports `incomplete`. The controller leaves the directory in place. The [first-use tests](../crates/slingy-platform/tests/setup/first_use.rs) also race two projects starting with no store. Only one creates the store. The other can use it after a new review.

### How does a new process find the right draft?

The [setup store](../crates/slingy-platform/src/location/setup/layout.rs) takes a trusted private folder and the checkout. In this trial the private folder and its `registry` child already exist. Both must belong to the current user with mode `0700`. The entire private folder must be separate from the checkout and on the same volume.

Slingy derives one directory name from the identities of the private folder, the checkout and their parents. Two projects with identical manifests get different names. A new process can open the one candidate directly, without scanning the private folder or trusting a path from the project. Before offering recovery, it checks that directory against the reservation and the separate record of the intended move.

The [restart test](../crates/slingy-platform/src/location/setup/layout/tests.rs) interrupts two projects in one process. The first draft is private. The second has reached the checkout. The returning controller finishes registration for the second, checks that the first project is untouched and then requests the separate installation decision for the first.

[Reviewing a new proposal](../crates/slingy-platform/tests/setup/layout.rs) creates nothing. Approved setup takes a nonblocking lock on the private folder so two projects cannot both create the first registry. A busy caller can retry with a fresh review. A crash between directory creation and reservation can leave an empty directory. It requires investigation. Slingy never reuses that directory automatically or recreates a missing one during recovery.

### Where did setup stop?

The [platform staging API](../crates/slingy-platform/src/location/scope/recovery.rs) can hold an approved draft privately. It syncs the pending file and its directory, verifies the stored bytes and rechecks the project. It then creates and syncs a fixed-size intent record. The caller supplies an independent operation ID and a dedicated, protected directory outside the checkout on the same volume. An exclusive lock keeps another cooperating controller from interpreting work in progress as an interruption.

After a restart the caller supplies both locations again. The record contains fingerprints, with no path strings to follow. The reader checks both directory chains, the Git marker and the identities, permissions and contents of the relevant files. A matching file can be in private staging or at `.slingy`. Both names, neither name, a third version or an incomplete record require investigation. Observation never moves, removes or repairs a file.

The [interruption trial](../crates/slingy-platform/src/location/scope/creation/restart.rs) exits just after reservation, before the rename, immediately afterwards and after syncing both directories. Two new processes independently look up the operation and inspect each case in turn. The test also introduces an editor's changes, a missing file, a replacement checkout and incomplete records. It checks the bytes and file identities after each inspection.

These are process exits. Power loss, compromised storage and reused file identities need separate guarantees. A placement match cannot prove continuous ownership or renew consent.

The [recovery controller](../crates/slingy-platform/src/location/setup/state/local/recovery.rs) checks the same account and folder identities as a new registration. It identifies the existing database from metadata and asks to inspect setup before opening it. The lookup, review and completion use one connection. SQLite can recover a rollback journal during that lookup. An existing registration ends the review, even if someone later removed the definition. The receipt only describes the original registration.

### Does the original review still apply?

Imagine setup stops just after moving `.slingy` into place. Another editor then changes the private registry in `uv.lock`. The file is exactly where Slingy expected it, yet setup relied on a different package source. The [input recheck](../crates/slingy-platform/src/location/scope/recovery/inputs.rs) reports these two facts separately. It requires current permission to inspect the project.

An installed definition normally changes which files Slingy examines. For example, automatic discovery of `main.py` might stop. To repeat the original review, Slingy first checks the installed definition against the private record. Only that exact file can be set aside during discovery, and only in the reader's view. A new or changed definition interrupts the check. The reader keeps checking its status while inspecting the project.

Two fresh passes must match the private fingerprint of the original observations and proposed text. Changed or unavailable inputs require review. Earlier records with no input evidence report that limitation. Even a match covers only the inputs observed during the original preview.

### Can registration finish without moving the file again?

Yes, when the exact definition is already installed and the original registry still has the corresponding setup plan. The [registration review](../crates/slingy-platform/src/location/setup/resume.rs) compares the plan with the separate intent record and the current checkout. It reconstructs the draft and local access warnings for the decision. The operation lock and database transaction are released before waiting for approval.

With fresh approval, the controller reacquires the lock, syncs both directories and rechecks the files, original inputs and reservation. It can record the original project and Main IDs. It has no operation for moving or replacing a definition. If two controllers review the same interruption, [only one can complete registration](../crates/slingy-platform/tests/setup/recovery.rs). The other can look up the receipt.

### What if the draft is still private?

Moving the file into the checkout requires a separate [installation review](../crates/slingy-platform/src/location/setup/resume.rs). The developer can see the draft and local access warnings again. Declining leaves the private draft pending. If the original owner still holds the lock or the evidence disagrees, the review stops.

After approval the controller rechecks the project, the private draft, the reservation and Git. It uses the same exclusive move as initial setup. A file created by an editor keeps its place. If another controller already moved the draft, the old approval expires. The [installation tests](../crates/slingy-platform/tests/setup/installation.rs) cover both cases and two simultaneous approvals.

Recovery can itself be interrupted. If the move succeeds but the database is busy, the next [`slingy init --resume`](commands.md#resume-interrupted-setup) review can only finish registration. The file stays in place and the original project and Main IDs survive.

The [hosted terminal test](../.github/scripts/check-init.py) exits a test process with the draft in each location. The ordinary CLI then handles cancellation, a changed dependency source, a Git index lock and a fresh approval. It checks the identity of the file and registration, the Git index and every file in the fixture. Only the test executable can trigger those planned exits.

### When can a registered project prepare a wheel?

Registration establishes which checkout owns a private directory. A developer can add a task tomorrow without registering again. The [preparation review](../crates/slingy-platform/src/location/setup/layout/wheel.rs) plans that task from the current files. It checks the Main receipt, the directory recorded for that checkout and the live folder. An interrupted registration or a replacement directory stops the review.

A trusted controller supplies a task, case, target and byte limit. It [selects one screened wheel](../crates/slingy-core/src/inspection/plan/choice.rs) by package set, lock entry and file position. Selection requires a complete inspection, no task blockers, a SHA-256 digest and a positive locked size within the limit. The controller needs permission to inspect the registry, which can involve SQLite journal recovery. It still needs separate approval for the source and the transfer.

Imagine someone changes the package registry in `uv.lock` while the review is open. Even if the file size and digest stay identical, the reviewed source has changed. Slingy repeats the inspection before reading the first byte and before handing back the private copy. A mismatch at either check invalidates the approval. [The tests](../crates/slingy-platform/src/location/setup/layout/wheel/tests.rs) also change permissions, replace storage and withdraw a registration during a read.

Only the project's staging directory is locked during the transfer. No database transaction spans the source read. The controller can supply a stream or [select an offline file](#how-does-slingy-read-an-offline-wheel). The returned copy lasts only as long as its reader. This step installs nothing and leaves Main unverified. The CLI accepts approved local files and retained copies. Remote downloads remain outside this workflow.

### Will a private wheel copy fit?

A trusted controller can call `WheelProposal::copy_space` to compare one additional copy with the bytes available to an ordinary account. Slingy checks the open destination directory, so the answer concerns the volume that holds this Main's private files. This preview leaves the retained files unopened and reserves no space.

The [copy check](../crates/slingy-platform/src/staging/space.rs) runs again before creating a new temporary or retained file. It uses the original locked size. Reusing a retained file needs space for a separate temporary copy. Approving retention of an existing, verified file needs no second copy.

During a long copy Slingy checks the remaining payload at intervals of at most 8 MiB. It stops if the measurement fails or shows too little room. Concurrent writes, quotas and filesystem overhead can still cause a later write or sync to fail. The [staging tests](../crates/slingy-platform/tests/stage_wheel.rs) cover an oversized request before the first read and a stream that crosses the recheck interval. [Extraction](#how-does-slingy-extract-a-private-candidate) has its own space budget.

### How much would the wheel expand?

A 1,049-byte download can contain 501 bytes of files once ZIP headers are removed. A compressed wheel can also expand to many times its download size. Before installation, a trusted controller can use [`StagedWheel::review_expansion`](../crates/slingy-platform/src/staging/archive.rs) on an approved private copy. The controller sets limits for the archive length, entry count, largest file and total expanded bytes.

1. [Check the layout](../crates/slingy-platform/src/staging/archive/layout.rs) against the [ZIP records](https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT). Each directory entry must agree with its local header. Together their file regions must cover the area before the central directory exactly once. Slingy checks all declared sizes and [path conflicts](../crates/slingy-platform/src/staging/archive/paths.rs) before decoding anything.
2. [Stream each payload](../crates/slingy-platform/src/staging/archive/payload.rs) through fixed buffers. Count actual output, require a complete stream and check the ZIP checksum. A decoder may inspect one additional output byte to detect a false size. Any mismatch stops the review.
3. Return the file count, explicit directory count, number of compressed files, largest file and total payload bytes. The review leaves the caller's read position unchanged and writes no extracted files. The report and errors omit entry names.

The current reader covers single-disk ZIP32 wheels with stored or DEFLATE files and ASCII paths. It limits the central directory to 8 MiB and paths to 1,024 bytes, 128 components and 255 bytes per component. It rejects links, file and directory collisions, case aliases, extra fields, comments, encryption, data descriptors and ZIP64. Some valid wheels therefore need a different reader. The [export trial](../crates/slingy-platform/tests/export/wheel.rs) checks both the original and the fresh checkout with a budget one byte short and then with the exact amount.

This measures file contents. Installation needs additional space for allocation overhead and generated files. A successful review grants no permission to extract or run anything.

### Do the files match the wheel manifest?

A package can be rebuilt with an edited module and an old `RECORD`. Even if the ZIP checksum and the lock digest both match the new archive, its internal list of files can still describe the old module. The [staged wheel tests](../crates/slingy-platform/tests/stage_wheel/record.rs) reproduce that disagreement with a one-byte edit.

With approval, [`StagedWheel::verify_record`](../crates/slingy-platform/src/staging/archive/record.rs) checks the same expansion limits and looks for a single top-level `.dist-info` directory containing `METADATA`, `WHEEL` and `RECORD`. Each regular file must have exactly one row under its original path. Slingy compares the size and SHA-256 digest of each decoded file with its row. The manifest's own row must leave the digest and size empty. Directory entries need no rows.

This first reader accepts a subset of the [wheel format](https://packaging.python.org/en/latest/specifications/binary-distribution-format/). It handles unquoted rows, decimal sizes and unpadded URL-safe SHA-256 values. The manifest is limited to 4 MiB. Other hash algorithms, quoted fields and signature sidecars stop verification. Only the manifest is held in memory alongside the bounded ZIP index and working buffers. No package code runs.

### Is this the build the lock selected?

Suppose a lock lists version 1 of a package but pins the bytes of version 2. Every file can agree with the manifest inside version 2. [The identity check](../crates/slingy-platform/tests/stage_wheel/identity.rs) catches this even when the `.dist-info` directory and its metadata both describe version 2.

Slingy keeps the [original release and build labels](../crates/slingy-core/src/native/wheel.rs) with the staged bytes. It omits this private evidence from JSON and debug output. Swapping candidates with identical hashes but different build labels invalidates the review.

With approval, [`StagedWheel::verify_identity`](../crates/slingy-platform/src/staging/archive/identity.rs) verifies the archive and `RECORD` in one pass over the payloads. It keeps two additional files in memory and reads their headers only after all hashes match.

* The top-level `.dist-info` directory and [`METADATA`](https://packaging.python.org/en/latest/specifications/core-metadata/) must agree with the locked distribution name and version. Names follow [Python name normalization](https://packaging.python.org/en/latest/specifications/name-normalization/). Versions must match exactly, including local suffixes. The reader accepts metadata versions 1.1, 1.2 and 2.1 through 2.6 up to 1 MiB.
* `WHEEL` must declare format 1.0, a single tag such as `py3-none-any` and the same optional build number as the filename. Slingy also reports whether the package declares a pure library root. The file limit is 64 KiB. Duplicate or folded identity fields and compressed tag sets stop verification.

The result establishes agreement with the lock. It cannot establish who published the package, whether the code runs on this interpreter or where every file will land after installation. The [export trial](../crates/slingy-platform/tests/export/wheel.rs) checks the labels before importing its fixed module in both checkouts.

### Would two wheels write the same file?

One wheel supplies `tools/read.py`. Another supplies `helper-1.data/platlib/tools/read.py`. Both archives can pass every integrity check. If the interpreter puts pure Python and platform-specific libraries in the same directory, the second file would replace the first.

After approval, a trusted provider can call [`review_wheel_set`](../crates/slingy-platform/src/staging/archive/destinations/set.rs) with the selected builds and a proposed layout for an empty private environment. The provider supplies relative destinations for both libraries, scripts, headers and data. Only the data destination can be the environment root. The check never opens a destination or runs the interpreter.

1. Check the archive, manifest and identity of each staged wheel. One distribution can contribute only one build, even if two versions would have disjoint paths.
2. [Map the files](../crates/slingy-platform/src/staging/archive/destinations.rs) using the wheel's library declaration and [the wheel placement rules](https://packaging.python.org/en/latest/specifications/binary-distribution-format/). The `.data` directory must match the release. Scripts must be direct files. Data cannot write into reserved directories, and relocated library files cannot add package metadata.
3. Check the combined paths. Two packages can share an exactly spelled directory. Duplicate files, case aliases and files that block a directory fail the review in either order. A failed review returns no partial tree.

Each set supports 1 to 1,024 wheels under a single layout. Input bytes, archive entries and expanded bytes share a budget. The per-file limit still applies. Mapped names have a separate 8 MiB budget because even a short archive name can acquire a long prefix. The [result](../crates/slingy-platform/tests/stage_wheel/destinations/set.rs) counts regular files, distinct directories including reserved roots and implicit parents, and payload bytes before any installer edits.

The [extractor](#how-does-slingy-extract-a-private-candidate) uses the same layout check before writing to a fresh directory. Existing interpreter files, generated launchers, rewritten manifests and startup hooks still need separate handling.

### How much space might those files need?

The export wheel contains 501 bytes in four nonempty files. On a volume that accounts for space in 4,096-byte units, rounding the total once would suggest 4,096 bytes. Rounding each file separately gives **16,384 bytes**.

After approval, [`WheelSetReport::estimate_space`](../crates/slingy-platform/src/staging/archive/destinations/set/allocation.rs) reads the [accounting unit and available space](https://man7.org/linux/man-pages/man3/statvfs.3.html) from an open private directory on the intended volume. It uses the verified file sizes behind the report. A new estimate requires no archive reads, file creation or directory listing.

The caller supplies a separate allowance for temporary work, generated files, directories and other overhead. The result shows the rounded payload, allowance, available bytes and estimated shortfall. No space is reserved. Compression, sharing and filesystem metadata can change the final footprint.

### Can a task prepare several packages together?

Suppose the export requires a decoder and a helper. The lock offers two builds of the decoder. After inspecting [the inventory](#which-wheels-are-already-here), the provider must select one decoder build and the helper explicitly. If the chosen decoder is missing, Slingy stops even if another build is on disk.

The [registered selection](../crates/slingy-platform/src/location/setup/layout/wheel/selection.rs) starts with a fresh review of one Main, task, case and target. It accepts 1 to 1,024 pinned builds for one runtime, at most one per distribution. It preserves the requested order and checks their combined size against the review budget. The controller can show the selections and check space for all temporary copies before seeking approval.

After approval, Slingy locks this Main's staging directory and checks every selected object against its pin. It confirms the names again after the last copy. If any check fails, the controller receives no partial set. These private copies can only feed a separate extraction review. The provider still needs to establish that the selection covers the task and fits the actual interpreter.

Local and retained files have a known length. Slingy caps each reader at that length and checks the file again afterward. If a file [grows during the read](../crates/slingy-platform/src/location/setup/layout/wheel/retained/tests.rs), the extra bytes stay unread and the file fails verification.

The controller supplies a private parent outside this checkout and the registry. Slingy checks the directory chain, registration, task and selection again before extraction, after reading back the draft and after publication. If the task changes before the rename, the draft stays private. If the final check fails after the rename, Slingy reports `PublishedStale` and leaves the candidate inactive for a fresh review. The [boundary tests](../crates/slingy-platform/src/location/setup/layout/wheel/tests/selection.rs) change the task at both points. These observations cannot freeze the checkout or replace a check at launch.

The [two-package trial](../crates/slingy-platform/tests/stage_wheel/destinations/set/registered.rs) removes the original wheel library, prepares a shared module directory from two retained builds, then verifies it from fresh copies. A same-size edit to one module fails verification and stays untouched.

### How does Slingy extract a private candidate?

Suppose a wheel supplies a script named `python`. A provider can reserve `bin/python` for the interpreter, along with paths it needs for generated launchers. The [extraction review](../crates/slingy-platform/src/staging/archive/destinations/extraction.rs) rejects a wheel claiming any of those paths, even through a case alias or a file blocking a parent directory. It also checks the destination layout, file hashes and available space before creating anything.

The trusted controller supplies an open, private local directory outside the checkout and running environments. It must exclude other writers and mount changes, including processes with the same user identity. A review stays bound to one process and the original open files. After separate approval, `extract_approved` does the following.

1. Recheck the inputs, parent permissions and space. Refuse any occupied candidate name. Create a fresh private draft alongside the proposed destination.
2. [Write the verified members](../crates/slingy-platform/src/staging/archive/destinations/extraction/write.rs) one component at a time from open directories. Files are created exclusively, streamed through bounded buffers, checked against their digests, synced and closed. The writer checks capacity between entries and at intervals of at most 8 MiB within a file.
3. [Read the tree back](../crates/slingy-platform/src/staging/archive/destinations/extraction/tree.rs). Require exact names, contents, owners, permissions and link counts. Even the original `RECORD` must match its reviewed bytes. Files are owner-readable only, including scripts. Directories are private to the owner.
4. Recheck the sources and space, then [rename without replacing](../crates/slingy-platform/src/staging/archive/destinations/extraction/disk.rs) the candidate name and sync its parent. Cancellation can stop publication up to the rename. The previous environment stays untouched.

The first extractor accepts up to 4,096 reserved paths, 65,536 directories including implicit parents, and 131,072 regular files. The caller can lower the directory and archive limits. The result is a private copy of the original payloads. It still needs provider-specific installation work such as rewriting launchers and the installed manifest. Only a separate decision can authorize execution or activation.

### What if extraction stops halfway?

An [interrupted draft](../crates/slingy-platform/src/staging/archive/destinations/extraction/disk/tests.rs) can remain under a hidden name. A retry uses a fresh draft and never adopts or deletes a previous attempt. If the rename may have completed but the directory sync failed, Slingy reports uncertainty. A fresh review can use [`verify_existing_approved`](../crates/slingy-platform/tests/stage_wheel/destinations/set/extraction.rs) to check the named candidate against the staged wheels. It leaves unexpected files, changed bytes and links untouched. Cleanup and switching the active environment remain separate operations.

### When can a task switch environments?

Suppose a long export is still using yesterday's packages. A developer wants to try an upgrade and keep that export running. The platform can prepare a second private package directory beside the first. We call each prepared version a **generation**. A **checkpoint** records which generation passed a particular task review and became active for that Main.

1. A trusted controller [selects the builds and layout](../crates/slingy-platform/src/location/setup/layout/wheel/selection/generation.rs). Slingy records the checkpoint it started from and checks the entire new directory against the selected wheels. Creating a directory changes nothing for existing jobs.
2. After approval the controller runs a [fresh supervised trial](../crates/slingy-platform/src/location/setup/layout/wheel/selection/generation/trial.rs). Each required check needs one independent measurement of the right subject within its deadline. All direct workers must exit cleanly in the same session. A failed launch, cancellation or missing measurement leaves the current checkpoint alone.
3. Before an approved switch, Slingy rechecks the directory, plan, tools and inputs. A [single registry transaction](../crates/slingy-platform/src/location/registry/generation.rs) confirms the starting checkpoint, appends the new checkpoint and moves the active selection. Even a switch away and back changes the revision. A stale review cannot overwrite it.

If confirmation is lost, compare the proposed checkpoint with the entry at that exact revision. A newer switch may already have occurred. The [interruption test](../crates/slingy-platform/src/location/registry/generation/tests.rs) flushes database changes and exits before commit. Reopening must recover the old selection with no partial checkpoint.

### How does history stay read-only?

The [history reader](../crates/slingy-platform/src/location/setup/layout/wheel/selection/generation/history.rs) confirms the account's storage location, the checkout registration and its private staging directory. It opens SQLite read-only with write queries disabled. The [registry guard](../crates/slingy-platform/src/location/registry.rs) refuses pending journals and unsupported storage modes before reading pages. A separate authorised recovery can reconcile an interrupted transaction.

Every page checks the chain of checkpoints through the current selection. The reader keeps a bounded window in memory, so asking for older entries still takes time proportional to the history. Paging uses revision numbers. A new switch cannot shift old records onto a different page. A comparison stops if the active checkpoint changes between its two reads.

The [CLI](commands.md#inspect-environment-history) exposes local checkpoint numbers, times and the first selection of each generation. Paths, executable identities, input digests and private directory IDs stay out of the report. A recorded return to an old generation does not imply its original data was restored.

### What keeps an existing job on its generation?

The supervisor holds a pin to the original directory. It can attach the pin to a fresh direct session so workers retain it through collection, even when a trial fails early. A switch that requires an idle Main stops while any managed reader holds a pin. Only a controller that has checked for conflicts such as a shared port or incompatible database may allow a compatible switch. Existing jobs keep their paths. Slingy leaves the decision to wait or restart affected work to the developer.

Returning to a [previous checkpoint](../crates/slingy-platform/tests/stage_wheel/destinations/set/registered/generations.rs) requires its matching builds, directory and runtime, a fresh trial and approval. The return appends a checkpoint. It preserves later history and leaves the checkout alone.

### Does a new sample require new packages?

The [runtime observation](../crates/slingy-platform/src/revision/bindings.rs) covers the selected package tree, executable files, machine labels and the provider's policy and runtime fingerprint. The result also depends on the [reviewed task and checks](../crates/slingy-core/src/inspection/plan/observations.rs) and the approved input revisions. A changed sample invalidates the result. Slingy can rerun the checks in the same directory, record the new evidence and reuse the installed files. An identical successful recheck returns the existing checkpoint.

This path covers one task and a read-only Python package directory. The controller must select and contain the actual tools, supply all relevant bindings, keep the private storage protected and account for workers outside direct supervision. Use a location-bound snapshot for an external input whose directory could be replaced. A pin cannot detect untracked processes after supervisor loss. Registration stays unverified for the project as a whole. Automatic cleanup, general installation and support for concurrent interactive sessions remain open.

### How does the CLI check a Python script?

[`run` and `restore`](commands.md#verify-a-python-task) select a single script from the [same planning pass](../crates/slingy-core/src/inspection/plan/python_run.rs) that selected the runtime, optional data stream, builds and checks. The foreground review names the files and tools. Only after approval can the controller probe Python, read the input bytes, stage wheels and prepare the private directory. A standard library task gets an empty generation only after confirming there is no declared package set.

For `uv`, the [lock reader](../crates/slingy-core/src/native/links.rs) visits each reachable row once. It keeps every incoming dependency link, including those that return to a row it already visited. The controller checks that all paths to a distribution agree on one row and version, then matches the complete set against the reviewed wheels in lock order. A missing wheel, a conditional link or two conflicting choices stop the selection. A second path cannot hide a broken first path.

The [shared wheel trial](../crates/slingy-cli/src/workflow/tests/chain.rs) checks that two packages use the same imported module, removes the three original archives and restores the earlier environment from retained files. Changing just one link during approval blocks activation even when the same builds would still suffice.

After approval, the [archive reader](../crates/slingy-platform/src/staging/archive/identity.rs) reuses the verified `METADATA` buffer. It reads the headers above the first blank line. The destination report keeps a [bounded set of requirements](../crates/slingy-core/src/inspection/plan/requirements.rs) or an unsupported result for each build, in order. Each wheel can declare one `Requires-Python` and up to 128 single-line `Requires-Dist` fields, each value limited to 256 ASCII bytes. A description cannot add a requirement. Header contents stay out of debug output.

Before preparing or launching the candidate, the CLI compares each active bound against an exact release. A locked `1.2` compares as `1.2.0`. The controller checks only the dependencies linked directly from the declaring wheel, so a different package cannot satisfy a missing lock entry by accident.

The planner rejects requested extras. Under that condition, a single `extra == "name"` marker on a supported wheel requirement makes it inactive. The entire field still has to parse and counts toward the limit. The [replacement trials](../crates/slingy-cli/src/workflow/tests/requirements.rs) include a compound marker that could still apply to a base install. A mismatch or unsupported requirement stops the trial. Generic archive and destination reviews remain available. An archive can still omit a dependency or contain code that fails on the host.

The [restricted worker](../crates/slingy-platform/src/python_worker/launch.rs) starts with a cleared environment, isolated Python options and a fixed bootstrap. The controller supplies script bytes over a pipe. The optional data follows them as a sequential stream. A candidate with packages adds only the verified import directory. A separate version probe and the real launch must agree. The controller measures stdout outside the interpreter, checks deadlines, limits both output streams and collects the worker before a second decision.

The [controller](../crates/slingy-cli/src/workflow/trial.rs) binds the worker policy, launcher and interpreter files, selected packages, task observations and input snapshots to the trial. It checks the selected head before preparing and again at activation. A new head requires an idle generation and explicit approval. A clean repeated trial of the same evidence keeps the existing number. An interrupted trial can leave files that need later cleanup.

These experiments assume a trusted host, interpreter installation, system libraries, script and wheels. The provider does not fingerprint the complete OS or standard library. The macOS profile uses a deprecated launcher. Linux needs Bubblewrap and working user, network and PID namespaces. The controller never falls back to an ordinary shell. Multi-process workloads, hostile code, background sessions, general package resolution and automatic recovery of a lost controller remain outside this path.

### How does the worker report modules?

The [observing worker](../crates/slingy-platform/src/observation.rs) reuses the original sandbox and stream handling. A checkpoint binds the worker fingerprint as well as the selected builds and executable files. For rechecks and restores, the [worker selector](../crates/slingy-cli/src/workflow/worker.rs) compares the selected checkpoint against the original, observing and diagnostic workers. It reads each executable once for this comparison, using the same measured bytes to compute the candidate fingerprints. The normal verification still checks the full binding before launch. A failed launch or check ends the attempt without retrying through a different worker.

A [one-use local socket](../crates/slingy-platform/src/observation/transport.rs) carries two pipe writers through the launcher's standard error descriptor. The bootstrap restores stderr and closes the socket before admitting project code. The controller counts early launcher diagnostics against the same stderr budget. The other pipe carries a [bounded report](../crates/slingy-platform/src/observation/protocol.rs) of two tags per requested name. No paths or free-form text come back on this channel. Neither stdout nor stderr is parsed for observations.

The worker samples ordinary entries in `sys.modules` immediately before and after executing the approved source, before interpreter shutdown. It compares the module's declared origin and file with the expected path in the held library. The [controller](../crates/slingy-cli/src/workflow/imports.rs) associates that relative path with the verified wheel file owner. This cannot establish which statement ran, whether a module was removed between samples or whether the script replaced an entry. Unusual metadata, active tracing or an incomplete message can leave observations unavailable. A report has no role in a passing measurement or checkpoint identity.

### What can a failed import reveal?

The [diagnostic worker](../crates/slingy-platform/src/observation/diagnostics.rs) shares the previous sandbox, pipe readers and observation format. Its [bootstrap](../crates/slingy-platform/src/observation/diagnostics.py) checks the type and failing instruction of an uncaught import exception. It can recognise a missing module, a failed name import or a missing dependency inside a reviewed wheel file. Selection happens before launch. The script runs once and its exception still propagates.

Only a failed process with exit code 1 can supply an [import hint](../crates/slingy-platform/src/observation/failure.rs). The separate channel carries an 11-byte record with a tag, a kind, a name index and either a script line or an optional second index. The [controller](../crates/slingy-cli/src/workflow/imports/failure.rs) checks the line against the reviewed syntax or looks up the exact module or package file in the verified wheel map. It displays details on the foreground terminal. Cancellation, a signal, an output limit, a damaged record or an unconfirmed exit cannot become an import hint.

The script controls its interpreter and can mislead this diagnostic. The report cannot pass a check, trigger a download or switch a checkpoint. The worker inspects at most 64 traceback frames. A missing dependency deep inside an unreviewed submodule may remain unidentified.

### How does Slingy read an offline wheel?

A trusted controller can pick one file directly inside a separate, owner-only library. The [local review](../crates/slingy-platform/src/location/setup/layout/wheel/local.rs) checks its name, type, size and permissions without opening the wheel or listing its neighbours. The folder can be read-only.

Only an explicit [directory selection](../crates/slingy-platform/src/location/setup/layout/wheel/local/directory.rs) asks Slingy to list that folder. It counts up to 1,024 direct entries and matches each build by normalized distribution name, exact version, build label and tags. Two matching names are ambiguous even if only one file has the right size. Neither project metadata nor a lockfile URL can direct the search.

The review keeps the original directory open across approval. Slingy checks the set again, binds each file to its exact position in the reviewed lock and checks the set after retention. These checks protect the choice of source. The archive still has to pass independent verification.

After approval, Slingy checks the directory chain again and opens the selected name relative to the original directory. It checks the open file and the name around the copy. A replacement needs fresh approval even if its contents match. The original lock digest still decides whether the bytes qualify. The [export trial](../crates/slingy-platform/tests/export/wheel.rs) removes its disposable source library before using the copy.

This assumes a trusted local filesystem. On macOS Slingy rejects files marked as dataless to avoid opening a known cloud placeholder. A filesystem label or metadata check alone cannot guarantee that a provider will never use the network. The controller must enforce any required network isolation separately.

### What survives an offline restart?

Ordinary staging ends when the reader closes. With separate approval, a trusted controller can [retain one local wheel](../crates/slingy-platform/src/location/setup/layout/wheel/retained.rs) for this Main. On the next launch the controller needs a fresh plan and permission to use the retained bytes. Slingy can then supply the dependency even if its original library is gone.

The private lookup uses the registration, selected target name, package set, runtime, release, file position, size, digest and observed manifest evidence. After editing a script, a developer can review the changed task and still reuse the wheel. Changing the registry in the lockfile causes a miss even if the file digest stays identical. This first implementation is conservative. Other changes in the observed manifests can also cause misses. A second checkout starts with its own empty store.

Slingy verifies the source while copying, closes the writer and checks the stored bytes through a read-only handle. It rechecks the plan and registration before moving the file into place. The move refuses to replace an existing entry. A failed transfer cleans up its own temporary name when it can confirm the file identity. A process exit can leave a partial file. [A retry](../crates/slingy-platform/src/location/setup/layout/wheel/retained/tests.rs) ignores those names and preserves them for recovery. An uncertain result after the move requires another review.

Reusing a wheel checks the stored file and its contents again. The consumer receives a separate temporary stream. Corrupt objects, links and unexpected permissions block reuse. Slingy leaves a rejected object untouched and never searches another project or contacts a network service. The [restart tests](../crates/slingy-platform/src/location/setup/layout/wheel/tests/retained.rs) exercise this with a fresh process. Retention does not establish publisher trust or permission to install or run the package.

### Which wheels are already here?

A [lock review](commands.md#which-wheels-could-slingy-verify) can tell you which files have enough information for verification. Checking the actual files requires access to one registered Main. A trusted controller calls [`review_offline_wheels`](../crates/slingy-platform/src/location/setup/layout/wheel/inventory.rs) with the task selection and a total read limit. Opening the registry needs permission because SQLite may recover a journal. The proposal shows the registration, plan and limit before any retained wheel is opened.

After approval, `verify_approved` looks up each pinned candidate directly in review order. It never lists the storage directory, contacts a source or makes a working copy. Each result identifies the package set, runtime, release, lock entry and wheel position.

| Result | What Slingy observed |
| --- | --- |
| Verified | The private file passed identity, access, size and SHA-256 checks. |
| Missing | This Main has no retained entry for that pin and its reviewed source evidence. |
| Invalid | A file or its metadata failed a check. Slingy leaves it untouched. |
| Over budget | The file passed the initial metadata checks. Its contents remain unchecked. |

With 10 MiB available, Slingy skips a 12 MiB file and can still check a later 2 MiB file. Attempting a check reserves the entire declared size even if it fails. A zero budget allows only metadata checks on the retained files. The report separates the budget charged from verified bytes. The missing total includes alternative builds, so it can exceed the eventual download. If the sum overflows, [the individual entries remain available](../crates/slingy-platform/src/location/setup/layout/wheel/tests/inventory.rs).

Slingy rechecks the registration and task around the operation and checks verified files again by name before returning. The result describes that review only. Reuse still needs approval and a fresh check. An empty list of missing files can coexist with incomplete pins, a partial review, unresolved builds or an unavailable interpreter. Running the task offline remains a separate test.

### How much still needs to transfer?

Suppose a release offers pinned builds of 12 and 24 MiB and its helper needs 2 MiB. With all three files absent, the inventory lists 38 MiB of missing files. The [transfer estimate](../crates/slingy-platform/src/location/setup/layout/wheel/inventory/transfer.rs) counts one build per release and gives a range of **14–26 MiB**. If the 24 MiB build verifies locally and the provider can reuse it, only the 2 MiB helper remains in that estimate.

Each package set and runtime gets a separate subtotal. When a release has no verified option and a retained file is invalid or still unchecked, the release needs review. It stays outside the subtotal alongside releases with no complete pin. Both bounds are absent if there are no countable releases or if a bound overflows. A zero subtotal can still have exclusions. Check the counts and screening limits alongside the range.

The estimate assumes the provider can use a verified local build first and that each counted release is required. A provider still has to select compatible files and establish access to missing ones. This calculation grants no permission to download or replace anything.

## Code boundaries

| Crate | Responsibility |
| --- | --- |
| [slingy-core](../crates/slingy-core/src/lib.rs) | Interpret definitions, calculate effects and decide which evidence still applies from explicit inputs. |
| [slingy-platform](../crates/slingy-platform/src/lib.rs) | Inspect a host and implement scoped operations over processes, files, storage, Git and providers. |
| [slingy-cli](../crates/slingy-cli/src/lib.rs) | Present the same decisions through commands, scripts and Control Rooms. |

For passive inspection the CLI asks the core to inspect a source. The platform reader holds an open directory descriptor and resolves each project path from it. It checks files before and after bounded reads and refuses symbolic links inside the project. Reading a Git marker never invokes Git.

If a developer moves a project aside and creates another folder at its old path, the open descriptor still reads the original. The [setup preview](commands.md#preview-a-project-folder) needs to catch that change. It [holds the selected directory and its parents open](../crates/slingy-platform/src/location.rs) and compares them with a fresh walk before and after inspection. Replacing a parent also invalidates the review, even if the original child is moved back. The walk accepts at most 64 components below the filesystem root and refuses the root itself, symbolic links and paths through `.git`. The standard macOS `/tmp` and `/var` spellings map to their physical locations.

The preview also rechecks [marker metadata](../crates/slingy-platform/src/location/scope.rs). These observations last for one operation. They cannot establish persistent identity across restarts, prove that two mounts share no data or authorise future writes. A [disposable Git test](../crates/slingy-platform/tests/git_transfer.rs) checks the exact index bytes and the unstaged manifest separately.

When the preview can propose a definition it performs a second bounded inspection before returning the draft. The [shared reader](../crates/slingy-core/src/inspection/observations.rs) compares the bytes read, observed file identities and presence checks without saving a list of paths to open again. Each pass starts from the current input declarations. An unrelated file outside discovery can change freely. Agreement between the passes still leaves a window for edits, so any future write needs a fresh check.

The core can also check a supplied byte stream against a wheel candidate from the same in-memory plan. It keeps the original SHA-256 digest and size together and omits the digest from JSON and debug output. A missing digest or an excessive declared size stops the check before reading. The checker reads at most one extra byte to detect trailing data. A match establishes agreement with that one lock entry. The source of the lock, publisher identity and runtime compatibility still need independent review. The CLI never fetches or opens a wheel during inspection or planning.

Reopening a path after verification risks reading a different file. The [staging API](../crates/slingy-platform/src/staging.rs) keeps a private copy of the exact bytes it checked. It removes any temporary name while the file is still empty, checks each incoming chunk against the size limit, then syncs and verifies the stored copy against the same lock entry. Only a successful check exposes a readable stream. Dropping that stream releases the file.

The caller supplies an open, exclusively controlled scratch directory outside the project. File modes alone cannot guarantee that exclusivity. The caller must also control extra access grants and processes running under the same account. There is no persistent cache, download or installation in this step.

Native metadata and Python source readers share the same rule for input data. If a declared input doubles as a manifest, a lock or a source file, Slingy leaves its contents unread. It checks directory ancestors and file identities too, so a workspace member or an alternative spelling cannot silently turn a dataset into source code. Failed reads count against the byte budget even when the reader cannot return text.

The core can compare two in-memory task plans. It records private fingerprints of what each review observed while selecting the task, reading definitions, checking paths, inspecting package metadata, following Python code and reading interpreter preferences. Changing a hidden argument can therefore invalidate a review even when both public reports look identical. The fingerprints stay out of JSON and debug output. Comparison makes no filesystem calls.

Each new plan applies its own input exclusions first. If a former source file becomes a protected dataset, Slingy leaves its contents alone. A failed read makes the comparison incomplete. Matching observations cover only what the planner inspected. They say nothing about unread data, tool availability or permission to run.

These checks assume a local filesystem that reports file identities and metadata accurately. They cannot guarantee a consistent snapshot across multiple files being edited concurrently. Retry the inspection once edits have settled. The [roadmap](roadmap.md) describes the separate work required before running project code.

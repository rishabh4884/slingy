"""Exercise the installed CLI only on a disposable GitHub-hosted runner."""
import base64
import errno
import hashlib
import json
import os
from pathlib import Path
import pty
import pwd
import re
import signal
import sqlite3
import subprocess
import sys
import tempfile
import zipfile
from contextlib import closing


def require_absent(path):
    try:
        path.lstat()  # A dangling symlink also occupies the name.
    except FileNotFoundError:
        return
    raise SystemExit("Refusing to use pre-existing Slingy storage")


def snapshot(root):
    return {
        p.relative_to(root): (p.stat().st_ino, p.stat().st_mode, p.read_bytes() if p.is_file() else None)
        for p in root.rglob("*")
    }


def without_definition(files):
    return {path: row for path, row in files.items() if path != Path(".slingy")}


def fixture_git(repo, env, *args, protocol=""):
    subprocess.run(
        ["/usr/bin/git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
         "-c", "core.hooksPath=/dev/null", *args],
        cwd=repo, check=True, timeout=15,
        env=dict(env, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1", GIT_ALLOW_PROTOCOL=protocol),
    )


def project(repo, env, packed=False, definitions=None):
    repo.mkdir(mode=0o700)
    manifest = repo / "pyproject.toml"
    manifest.write_text(f"[project]\nname='{repo.name}'\nrequires-python='>=3.11'\n")
    (repo / "uv.lock").write_text("[[package]]\nname='widget'\nversion='1'\nsource={registry='https://one.invalid'}\n")
    if not packed:
        manifest.write_text(manifest.read_text() + "dependencies=['widget']\n")
        return

    def git(*args):
        fixture_git(repo, env, *args)

    (repo / ".gitignore").write_text("/private.bin\n")
    git("init", "-q", "--template=", "-b", "main")
    git("add", "--", ".gitignore", "pyproject.toml", "uv.lock")
    if definitions:
        for name, contents in definitions.items():
            (repo / name).write_text(contents)
        git("add", "--", *definitions)
    git("commit", "-qm", "Initial files")
    git("repack", "-adf", "--window=0")
    git("pack-refs", "--all", "--prune")
    (repo / "app.py").write_text("print(1)\n")
    git("add", "--", "app.py")
    manifest.write_text(manifest.read_text() + "dependencies=['widget']\n")
    (repo / "private.bin").write_bytes(b"local\x00\xff")
    hook = repo / ".git/hooks/post-index-change"
    hook.parent.mkdir(exist_ok=True)
    hook.write_text("#!/bin/sh\ntouch hook-ran\n")
    hook.chmod(0o700)


def timeout(*_):
    raise TimeoutError("Slingy terminal operation did not finish")


PROMPTS = {
    "draft": rb"Type (write [0-9a-f]{8}) to create only the reviewed \.slingy file",
    "init": rb"Type (init [0-9a-f]{8}) to approve setup",
    "adopt": rb"Type (adopt [0-9a-f]{8}) to register Main",
    "bag": rb"Type (create [0-9a-f]{8}) to copy the reviewed files into a private workspace",
    "check": rb"Type (check [0-9a-f]{8}) to ",
    "review": rb"Type (review [0-9a-f]{8}) to inspect setup",
    "install": rb"Type (install [0-9a-f]{8}) to create \.slingy and register Main",
    "register": rb"Type (register [0-9a-f]{8}) to finish registration",
    "run": rb"Type (run [0-9a-f]{8}) to prepare and run the trusted script",
    "restore": rb"Type (restore [0-9a-f]{8}) to test the older environment with current files",
    "activate": rb"Type (activate [0-9a-f]{8}) to select this verified checkpoint for Main",
}


def interact(binary, env, repo, draft, action, expected, prompts=("init",), *, command=None,
             before_answer=None):
    argv = [binary, *(command or ("init",))]
    if prompts and prompts[0] == "review":
        argv.append("--resume")
    pid, terminal = pty.fork()
    if pid == 0:
        try:
            os.chdir(repo)
            if action == "import-error":
                # Force details to use the foreground terminal. Captured
                # diagnostics must never contain a reviewed module name.
                with open(repo.parent / "import.stderr", "wb") as log:
                    os.dup2(log.fileno(), 2)
            os.execve(binary, argv, env)
        finally:
            os._exit(127)

    data = b""
    answered = 0
    start = 0
    signal.alarm(45 if command else 20)
    try:
        while True:
            try:
                chunk = os.read(terminal, 4096)
            except OSError as error:
                if error.errno == errno.EIO:  # Linux reports a closed slave this way.
                    break
                raise
            if not chunk:
                break
            data += chunk
            assert len(data) < 65536
            if not data.endswith(b"\n> "):
                continue
            assert answered < len(prompts), (action, "unexpected prompt")
            step = prompts[answered]
            screen = data[start:].replace(b"\r\n", b"\n")
            prompt = re.search(PROMPTS[step], screen)
            assert prompt, (action, step, screen.splitlines()[-2:])
            if command is None:
                assert (draft in screen) == (step not in {"review", "adopt"}), (step, "unexpected draft")
            start = len(data)
            answered += 1
            last = answered == len(prompts)
            if last and before_answer is not None:
                before_answer(screen)
            if last and action == "edit":
                lock = repo / "uv.lock"
                lock.write_text(lock.read_text().replace("one.invalid", "two.invalid"))
            if last and action == "edit-module":
                module = repo / "inputs.slingy"
                module.write_bytes(module.read_bytes().replace(b"canary-data", b"canary-edit"))
            if last and action == "git-busy":
                with (repo / ".git/index.lock").open("xb") as lock:
                    lock.write(b"other writer")
            if last and action == "change-data":
                path = repo / "records.bin"
                path.write_bytes(path.read_bytes().replace(b"A", b"B"))
            if last and action == "change-script":
                path = repo / "job.py"
                path.write_bytes(path.read_bytes().replace(b"row-size", b"new-size"))
            answer = b"" if last and action == "cancel" else prompt[1]
            os.write(terminal, answer + b"\n")
        _, status = os.waitpid(pid, 0)
        pid = None
    finally:
        signal.alarm(0)
        if pid is not None:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(terminal)
    code = os.waitstatus_to_exitcode(status)
    assert b"canary" not in data.lower(), "private binding or task argument printed"
    assert answered == len(prompts) and code == expected, (action, prompts, code, data.splitlines()[-2:])
    if command is not None:
        return data
    if action == "unsafe":
        assert b"The project folder allows group or other users to write" in data, data
        assert os.fsencode(repo) not in data
    elif action == "registered":
        assert b"already registered as Main" in data
    elif action == "pending":
        assert b"slingy init --resume" in data
    elif expected == 0:
        assert b"Registered this folder as Main" in data and b"environment is unverified" in data
        assert (repo / ".slingy").read_bytes() == draft
    return data


def preview(binary, env, repo):
    data = subprocess.check_output([binary, "init", "--preview", "--json"], cwd=repo, env=env, timeout=10)
    return json.loads(data)["adoption"]["draft"]["text"].encode()


def restore_lock(repo, before):
    lock = repo / "uv.lock"
    original = before[Path("uv.lock")][2]
    assert b"one.invalid" in original
    assert lock.read_bytes() == original.replace(b"one.invalid", b"two.invalid")
    lock.write_bytes(original)


def records(database):
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        return db.execute("SELECT name, revision, status, project, main, operation FROM setup_plan "
                          "LEFT JOIN main_registration USING(operation) ORDER BY name").fetchall()


def history(binary, env, repo, expected, *args):
    result = subprocess.run([binary, "history", *args, "--non-interactive"], cwd=repo, env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=10)
    assert result.returncode == expected, (args, result.returncode)
    assert not result.stderr
    assert b"canary" not in result.stdout.lower() and os.fsencode(env["HOME"]) not in result.stdout
    if "--json" not in args:
        return result.stdout
    response = json.loads(result.stdout)
    assert response["action"] == "history"
    assert response["changed"] is False and response["verified"] is False
    if expected:
        assert "history" not in response and response["message"]
    else:
        assert response["outcome"] == "ok"
        return response["history"]


def check_empty_history(binary, env, repo, store):
    before = snapshot(repo), snapshot(store)
    assert b"No environment checkpoints yet" in history(binary, env, repo, 0)
    assert history(binary, env, repo, 0, "--expand", "--json") == {
        "active": None, "entries": [], "next_through": None,
    }
    for args in [("show", "H1"), ("diff", "H1", "H2"), ("--through", "H1")]:
        history(binary, env, repo, 6, *args, "--json")
    history(binary, dict(env, GIT_DIR="canary-override"), repo, 5, "--json")
    assert before == (snapshot(repo), snapshot(store))


def check_standalone_draft(binary, env, repo):
    repo.mkdir(mode=0o700)
    script = repo / "job.py"
    original = b"print(6 * 7)\n"
    script.write_bytes(original)
    script.chmod(0o600)
    command = ("draft", "job.py", "--expect", "42")
    before = snapshot(repo)
    text = subprocess.check_output([binary, *command], cwd=repo, env=env, timeout=10)
    assert b'stdout.number' in text and b'minimum 42 maximum 42' in text
    assert snapshot(repo) == before

    write = (*command, "--write")
    def review(screen):
        assert text in screen

    def change_script(screen):
        review(screen)
        script.write_bytes(b"print(6 * 8)\n")

    def competing_definition(screen):
        review(screen)
        (repo / ".slingy").write_bytes(b"other writer\n")

    for action, code, callback in [
        ("cancel", 4, review), ("script-edit", 7, change_script),
        ("other-writer", 7, competing_definition), ("approve", 0, review)
    ]:
        interact(binary, env, repo, None, action, code, ("draft",), command=write,
                 before_answer=callback)
        if action == "script-edit":
            assert script.read_bytes() == b"print(6 * 8)\n"
            script.write_bytes(original)
        if action == "other-writer":
            definition = repo / ".slingy"
            assert definition.read_bytes() == b"other writer\n"
            definition.unlink()
        if action != "approve":
            assert snapshot(repo) == before
    assert (repo / ".slingy").read_bytes() == text
    assert without_definition(snapshot(repo)) == before
    assert subprocess.check_output([binary, "show", "--raw"], cwd=repo, env=env, timeout=10) == text
    subprocess.run([binary, "validate"], cwd=repo, env=env, check=True, timeout=10,
                   stdout=subprocess.DEVNULL)
    return text


def created_workspace(screen, repo, store, previous):
    # Treat the terminal path as untrusted. Check membership lexically
    # first, then reject links at every step below this fixture's store.
    [raw] = re.findall(rb'^  Workspace   "(/[^"\\\r\n]+)"\r?$', screen, re.MULTILINE)
    reported = Path(raw.decode("ascii"))
    assert store in reported.parents and ".." not in reported.parts
    relative = reported.relative_to(store)
    assert relative not in previous
    assert store.resolve(strict=True) == store
    workspace = store
    for part in relative.parts:
        workspace /= part
        assert not workspace.is_symlink() and workspace.is_dir()
    assert workspace.stat().st_ino != repo.stat().st_ino
    for path in workspace.rglob("*"):
        assert not path.is_symlink()
        assert path.is_dir() or (path.is_file() and path.stat().st_nlink == 1)
    return workspace, raw


def check_bag_workspace(binary, env, repo, store):
    repo.mkdir(mode=0o700)
    for name in ("notes", "notes/empty", "unused"):
        (repo / name).mkdir(mode=0o700)
    files = {
        ".slingy": b'slingy 1\nproject "bag-fixture"\n',
        "job.py": b"print(1)\n",
        ".private-note": b"canary-hidden\n",
        "notes/sample.txt": b"original\n",
    }
    for name, contents in files.items():
        (repo / name).write_bytes(contents)
        (repo / name).chmod(0o600)
    before = snapshot(repo)
    interact(binary, env, repo, files[".slingy"], "approve", 0, ("adopt",))
    assert snapshot(repo) == before
    initial = history(binary, env, repo, 0, "--expand", "--json")
    assert initial == {"active": None, "entries": [], "next_through": None}

    def inspect(*args):
        previous = snapshot(repo), snapshot(store)
        result = subprocess.run([binary, "bag", *args, "--json"], cwd=repo, env=env,
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
        assert result.returncode == 0 and not result.stderr
        assert previous == (snapshot(repo), snapshot(store))
        response = json.loads(result.stdout)
        assert response["schema"] == 1 and response["action"] == "bag"
        assert response["changed"] is False and response["verified"] is False
        summary = json.dumps(response)
        assert "/" not in summary and "canary" not in summary.lower()
        assert repo.name not in summary and "bag-fixture" not in summary
        assert all(path.name not in summary for path in before)
        return response

    create = ("bag", "create", "experiment")
    assert inspect("list")["bags"] == ["main"]
    capture = inspect("create", "experiment", "--preview")["capture"]
    assert set(capture) == {"files", "directories", "bytes", "clone_candidates", "required_bytes", "fits"}
    assert all(type(value) is int for key, value in capture.items() if key != "fits")
    assert capture["files"] == len(files) and capture["directories"] == 3
    assert capture["bytes"] == sum(map(len, files.values())) and capture["clone_candidates"] == 0
    assert capture["required_bytes"] >= capture["bytes"] and capture["fits"] is True

    previous = snapshot(store)
    interact(binary, env, repo, None, "cancel", 4, ("bag",), command=create)
    assert snapshot(repo) == before and snapshot(store) == previous

    # A same-length edit after the prompt invalidates this approval. The
    # next review must capture the edit, without undoing it in Main.
    script = repo / "job.py"
    edited = b"print(2)\n"
    interact(binary, env, repo, None, "edit-bag", 7, ("bag",), command=create,
             before_answer=lambda _: script.write_bytes(edited))
    job = Path("job.py")
    reviewed = {**before, job: (*before[job][:2], edited)}
    assert snapshot(repo) == reviewed and snapshot(store) == previous
    assert inspect("list")["bags"] == ["main"]

    screen = interact(binary, env, repo, None, "approve", 0, ("bag",), command=create)
    assert snapshot(repo) == reviewed
    workspace, raw = created_workspace(screen, repo, store, previous)
    copied = snapshot(workspace)
    assert copied.keys() == reviewed.keys()
    for path, (inode, mode, contents) in reviewed.items():
        assert copied[path][0] != inode and copied[path][1:] == (mode, contents)
    assert inspect("list")["bags"] == ["main", "experiment"]

    def diff(*, added=0, removed=0, modified=0):
        counts = inspect("diff", "experiment")["diff"]
        assert counts == {"added": added, "removed": removed, "modified": modified}
        assert all(type(value) is int for value in counts.values())

    diff()
    (workspace / job).write_bytes(b"print(3)\n")
    assert snapshot(repo) == reviewed
    script.write_bytes(b"print(4)\n")
    assert (workspace / job).read_bytes() == b"print(3)\n" and script.read_bytes() == b"print(4)\n"
    diff(modified=1)
    before_diff = snapshot(repo), snapshot(store)
    paths = interact(binary, env, repo, None, "diff", 0, (), command=("bag", "diff", "experiment"))
    assert b"~ contents   job.py" in paths and b".private-note" not in paths
    assert b"print(3)" not in paths and b"print(4)" not in paths
    assert before_diff == (snapshot(repo), snapshot(store))
    extra = workspace / "canary-added.txt"
    extra.write_bytes(b"workspace only\n")
    extra.chmod(0o600)
    diff(added=1, modified=1)
    (workspace / "notes/sample.txt").unlink()
    diff(added=1, removed=1, modified=1)
    # A change in Main alone must affect the comparison. Replacing an
    # empty directory with a file at the same path counts as one edit.
    main_entry = repo / "unused"
    main_entry.rmdir()
    main_entry.write_bytes(b"now a file\n")
    main_entry.chmod(0o600)
    diff(added=1, removed=1, modified=2)
    summary = subprocess.check_output([binary, "bag", "diff", "experiment"], cwd=repo, env=env,
                                      stdin=subprocess.DEVNULL, timeout=10)
    assert b"1 added, 1 removed, 2 modified" in summary
    assert b"canary" not in summary and b"job.py" not in summary and b"sample.txt" not in summary

    saved = snapshot(repo), snapshot(store)
    lookup = interact(binary, env, repo, None, "lookup", 0, (), command=("bag", "path", "experiment"))
    assert b'  Workspace   "' + raw + b'"' in lookup
    assert saved == (snapshot(repo), snapshot(store))
    interact(binary, env, repo, None, "duplicate-bag", 7, (), command=create)
    assert saved == (snapshot(repo), snapshot(store))
    assert inspect("list")["bags"] == ["main", "experiment"]
    assert history(binary, env, repo, 0, "--expand", "--json") == initial

    # A second experiment starts from the first one's current saved work.
    # The filenames in that workspace include a privacy canary checked
    # by interact(), so remove the test-only addition before foreground review.
    extra.unlink()
    original = snapshot(workspace)
    current = snapshot(repo)
    branch = ("bag", "create", "variation", "--from", "experiment")
    preview = inspect(*branch[1:], "--preview")["capture"]
    assert preview["files"] == len(files) - 1
    before_branch = snapshot(store)
    interact(binary, env, repo, None, "cancel", 4, ("bag",), command=branch)
    assert before_branch == snapshot(store)
    copy = interact(binary, env, repo, None, "approve", 0, ("bag",), command=branch)
    variation, _ = created_workspace(copy, repo, store, before_branch)
    branch_files = snapshot(variation)
    assert branch_files.keys() == original.keys()
    for path, (inode, mode, contents) in original.items():
        assert branch_files[path][0] != inode and branch_files[path][1:] == (mode, contents)
    assert (variation / job).read_bytes() == b"print(3)\n"
    (variation / job).write_bytes(b"print(5)\n")
    assert snapshot(workspace) == original and snapshot(repo) == current
    assert inspect("list")["bags"] == ["main", "experiment", "variation"]
    assert history(binary, env, repo, 0, "--expand", "--json") == initial


def drain_dashboard(terminal):
    # On macOS the foreground check can wait in tcdrain until the
    # controller reads the echo of the final key. Drain before waitpid.
    pending = b""
    while True:
        try:
            chunk = os.read(terminal, 4096)
        except OSError as error:
            if error.errno == errno.EIO:  # Linux reports a closed slave.
                break
            raise
        if not chunk:
            break
        pending += chunk
        assert len(pending) < 4096
    assert pending.strip() in (b"", b"q")


def check_dashboard(binary, env, repo, store):
    # Exercise the registered view with a real Bag. No command typed for
    # navigation doubles as approval. A cancelled check returns to the Bag.
    before = snapshot(repo), snapshot(store)
    pid, terminal = pty.fork()
    if pid == 0:
        try:
            os.chdir(repo)
            os.execve(binary, [binary, "dashboard"], dict(env, NO_COLOR="1", TERM="dumb"))
        finally:
            os._exit(127)

    def read_until(end=b" > "):
        screen = b""
        while not screen.endswith(end):
            chunk = os.read(terminal, 4096)
            assert chunk and len(screen) < 65536
            screen += chunk
        assert b"canary" not in screen.lower()
        return screen

    def key(value, end=b" > "):
        os.write(terminal, value + b"\n")
        return read_until(end)

    signal.alarm(35)
    try:
        first = read_until()
        assert b"Active H1" in first and b"[1] trial" in first
        assert b"Bag control room" in key(b"1")
        assert b"Bag check preview" in key(b"p")
        assert b"Bag control room" in key(b"b")
        prompt = key(b"R", b"\n> ")
        assert re.search(PROMPTS["check"], prompt)
        assert b"Cancelled before launch" in key(b"")
        assert b"Bag control room" in key(b"b")
        assert b"Active H1" in key(b"b")
        os.write(terminal, b"q\n")
        drain_dashboard(terminal)
        _, status = os.waitpid(pid, 0)
        pid = None
        assert os.waitstatus_to_exitcode(status) == 0
    finally:
        signal.alarm(0)
        if pid is not None:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(terminal)
    assert before == (snapshot(repo), snapshot(store))


def check_trial_bag(binary, env, repo, store, first_run):
    main, previous = snapshot(repo), snapshot(store)
    created = interact(binary, env, repo, None, "approve", 0, ("bag",), command=("bag", "create", "trial"))
    workspace, _ = created_workspace(created, repo, store, previous)
    job = Path("job.py")
    copied = snapshot(workspace)
    assert copied.keys() == main.keys()
    for path, (inode, _, contents) in main.items():
        assert copied[path][0] != inode and copied[path][2] == contents

    def unchanged(source):
        expected = {**copied, job: (*copied[job][:2], source)}
        assert snapshot(repo) == main and snapshot(workspace) == expected
        assert history(binary, env, repo, 0, "--expand", "--json") == first_run

    original = copied[job][2]
    unchanged(original)
    check_dashboard(binary, env, repo, store)
    print("Dashboard passed Main, experiment, check preview, cancelled grant and return to Main")
    command = ("bag", "check", "trial")
    before = snapshot(store)
    result = subprocess.run([binary, *command, "--preview", "--json"], cwd=repo, env=env,
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
    assert result.returncode == 0 and not result.stderr
    preview = json.loads(result.stdout)
    assert preview["schema"] == 1 and preview["action"] == "bag" and preview["preview"] is True
    assert preview["verified"] is False and preview["changed"] is False
    summary = json.dumps(preview)
    assert "job.py" not in summary and "/" not in summary and "canary" not in summary.lower()
    assert snapshot(store) == before
    unchanged(original)

    def check(action, code, before_answer=None):
        # One foreground approval. A request to activate would be a second prompt.
        screen = interact(binary, env, repo, None, action, code, ("check",),
                          command=command, before_answer=before_answer)
        assert (b"Bag check passed" in screen) == (code == 0)
        return screen

    check("cancel", 4)
    unchanged(original)

    def edit(source):
        # Recheck the private path and original script before writing.
        assert created_workspace(created, repo, store, previous)[0] == workspace
        with (workspace / job).open("r+b") as script:
            info = os.fstat(script.fileno())
            assert info.st_ino == copied[job][0] and info.st_nlink == 1
            script.write(source)
            script.truncate()

    # Both expressions produce 42. Only the stale approval should fail.
    updated = b"print(40 + 2)\n"
    check("stale-check", 7, lambda _: edit(updated))
    unchanged(updated)
    check("approve", 0)
    unchanged(updated)

    wrong = b'import sys\nsys.stderr.write("canary-private")\nprint(807314529)\n'
    edit(wrong)
    failure = check("mismatch", 7)
    assert b"807314529" not in failure and b"Script output" not in failure
    unchanged(wrong)


def check_input_draft(binary, env, repo, store):
    repo.mkdir(mode=0o700)
    script = repo / "job.py"
    script.write_text('''import os
assert os.environ["DATA"] == "/dev/stdin"
with open(os.environ["DATA"], encoding="ascii") as records:
    for row in records:
        print(row, end="")
''')
    data = repo / "records.bin"
    data.write_bytes(b"north-row\nsouth-row\n")
    script.chmod(0o600)
    data.chmod(0o600)
    before, previous = snapshot(repo), snapshot(store)
    command = ("draft", "job.py", "--expect-lines", "2", "--input", "records.bin", "--as", "DATA", "--write")
    screen = interact(binary, env, repo, None, "approve", 0, ("draft",), command=command)
    definition = (repo / ".slingy").read_bytes()
    assert definition in screen.replace(b"\r\n", b"\n")
    assert b'"records.bin"' in definition and b'"DATA"' in definition and b'"stdout.lines"' in definition
    drafted = snapshot(repo)
    assert without_definition(drafted) == before and snapshot(store) == previous

    interact(binary, env, repo, definition, "approve", 0, ("adopt",))
    screen = interact(binary, env, repo, None, "approve", 0, ("run", "activate"), command=("run",))
    assert b'"records.bin" via DATA=/dev/stdin' in screen and re.search(rb"stdout\.lines = 2\b", screen)
    assert rb"north-row\nsouth-row\n" in screen and snapshot(repo) == drafted
    first = history(binary, env, repo, 0, "--expand", "--json")
    assert first["active"] == "H1" and len(first["entries"]) == 1

    data.write_bytes(b"single-row\n")
    changed = snapshot(repo)
    failure = interact(binary, env, repo, None, "mismatch", 7, ("run",), command=("run",))
    assert re.search(rb"stdout\.lines = 1\b", failure) and b"Main was not switched" in failure
    assert b"Script output" not in failure and b"single-row" not in failure
    assert history(binary, env, repo, 0, "--expand", "--json") == first
    assert snapshot(repo) == changed


def check_python_workflow(binary, env, repo, store):
    # Keep the script and metadata fixed. Only the supplied input bytes change.
    # A restored environment must run them again, even when a past check passed.
    repo.mkdir(mode=0o700)
    definition = b'''slingy 1
project "rows"
runtime py { using "cpython" version "3" }
input data { from "records.bin" expose as "DATA" access "read" }
task job { reading @data run @py "job.py" }
check count { for @job expect metric "stdout.lines" { minimum 1 maximum 1 } timeout 10s }
'''
    (repo / ".slingy").write_bytes(definition)
    (repo / "job.py").write_text('''import os
import statistics
if False:
    import never_loaded
with open(os.environ["DATA"], "rb") as records:
    for row in records:
        print("row-size=" + str(len(row)))
''')
    data = repo / "records.bin"
    original = b"canary-A\n"
    updated = b"canary-AAAA\n"
    data.write_bytes(original)
    before = snapshot(repo)
    interact(binary, env, repo, definition, "approve", 0, ("adopt",))
    assert snapshot(repo) == before
    check_empty_history(binary, env, repo, store)

    def inspect(*command):
        previous = snapshot(repo), snapshot(store)
        output = subprocess.check_output(
            [binary, *command, "--preview", "--json", "--non-interactive"],
            cwd=repo, env=env, stdin=subprocess.DEVNULL, timeout=15,
        )
        assert b"canary" not in output.lower() and b"row-size=" not in output
        preview = json.loads(output)
        assert preview["action"] == command[0] and preview["task"] == "job"
        assert preview["preview"] is True and preview["verified"] is False and preview["changed"] is False
        assert previous == (snapshot(repo), snapshot(store))

    def exercise(command, prompts, action="approve", head=None):
        previous = snapshot(repo)
        output = interact(binary, env, repo, None, action, 0 if head else 7, prompts, command=command)
        if action == "change-data":
            old = previous[Path("records.bin")][2]
            assert old != data.read_bytes() == old.replace(b"A", b"B")
            data.write_bytes(old)
        if action == "change-script":
            old = previous[Path("job.py")][2]
            assert old != (repo / "job.py").read_bytes() == old.replace(b"row-size", b"new-size")
            (repo / "job.py").write_bytes(old)
        assert previous == snapshot(repo)
        if head:
            assert re.search(rb"Main\s+" + head + rb"\b", output)
            assert b"row-size=" + str(len(data.read_bytes())).encode() in output
            assert b"Runtime modules" in output
            assert "os   ·   already present".encode() in output
            assert "statistics   ·   appeared during run".encode() in output
            assert "never_loaded   ·   absent both times".encode() in output
        elif action == "mismatch":
            assert b"stdout.lines = 2" in output and b"row-size=" not in output
            assert b"Runtime modules" not in output

    def checkpoints(*expected):
        listing = history(binary, env, repo, 0, "--expand", "--json")
        active = expected[-1][0] if expected else None
        assert listing["active"] == active and listing["next_through"] is None
        rows = [(row["checkpoint"], row["change"], row["first_selected"]) for row in listing["entries"]]
        assert rows == list(reversed(expected)), (rows, expected)

    run = ("run", "job")
    choose = ("run", "activate")
    inspect(*run)
    exercise(run, ("run",), "cancel")
    exercise(run, ("run",), "change-script")
    exercise(run, choose, "cancel")
    exercise(run, choose, "change-data")
    checkpoints()
    exercise(run, choose, head=b"H1")
    first = ("H1", "initial", "H1")
    exercise(run, ("run",), head=b"H1")
    checkpoints(first)

    data.write_bytes(original + updated)
    exercise(run, ("run",), "mismatch")
    checkpoints(first)
    data.write_bytes(updated)
    exercise(run, choose, head=b"H2")
    second = ("H2", "recheck", "H1")
    checkpoints(first, second)
    exercise((*run, "--fresh"), choose, head=b"H3")
    third = ("H3", "switch", "H3")
    checkpoints(first, second, third)

    restore = ("restore", "H1", "job")
    inspect(*restore)
    exercise(restore, ("restore",), "cancel")
    exercise(restore, ("restore", "activate"), "cancel")
    checkpoints(first, second, third)
    exercise(restore, ("restore", "activate"), head=b"H4")
    checkpoints(first, second, third, ("H4", "restore", "H1"))
    # The review also binds the immutable generation. H3 was freshly built.
    for other, same_generation, same_review in [("H1", True, False), ("H2", True, True), ("H3", False, False)]:
        diff = history(binary, env, repo, 0, "diff", other, "H4", "--json")
        assert diff["comparison"] == {"same_generation": same_generation, "same_review": same_review}
    data.write_bytes(original)
    assert snapshot(repo) == before

    # The script can print a perfectly valid line before an import fails.
    # Both the output and the interpreter's traceback must stay private.
    script = repo / "job.py"
    for command, statement, expected in [
        (run, "import slingy_unavailable.child as test", b"could not find module 'slingy_unavailable' on line 3"),
        (("restore", "H3", "job"), "from sys import canary_private_member", b"could not import a name from 'sys' on line 3"),
    ]:
        script.write_text('import sys\nprint("canary_output")\n' + statement + '\n')
        changed = snapshot(repo)
        failure = interact(binary, env, repo, None, "import-error", 7, (command[0],), command=command)
        assert expected in failure and b"Main was not switched" in failure
        assert b"Traceback" not in failure and b"Script output" not in failure
        assert (repo.parent / "import.stderr").read_bytes() == b""
        assert snapshot(repo) == changed
        checkpoints(first, second, third, ("H4", "restore", "H1"))
    print("Interactive imports passed missing parent, missing member and redirected stderr privacy")


def check_numeric_workflow(binary, env, repo):
    # Keep output length and line count fixed. Only the number can
    # distinguish the failing calculation from the passing one.
    repo.mkdir(mode=0o700)
    definition = b"""slingy 1
project "calculation"
runtime py { using "cpython" version "3" }
input data { from "values.txt" expose as "DATA" access "read" }
task total { reading @data run @py "total.py" }
check amount { for @total expect metric "stdout.number" { minimum 52004 maximum 52004 } timeout 10s }
"""
    (repo / ".slingy").write_bytes(definition)
    (repo / "total.py").write_text("""import os
with open(os.environ["DATA"]) as values:
    print(sum(int(row) for row in values))
""")
    source = repo / "values.txt"
    source.write_bytes(b"50000\n2004\n")
    before = snapshot(repo)
    interact(binary, env, repo, definition, "approve", 0, ("adopt",))
    for command in [("run",), ("run", "--fresh")]:
        result = interact(binary, env, repo, None, "approve", 0, ("run", "activate"), command=command)
        assert b"stdout.number within range" in result and b"52004" in result
    assert snapshot(repo) == before
    source.write_bytes(b"50000\n2005\n")
    changed = snapshot(repo)
    for command in [("run",), ("restore", "H1")]:
        failure = interact(binary, env, repo, None, "mismatch", 7, (command[0],), command=command)
        assert b"@amount failed for stdout.number" in failure
        diagnostic = failure.split(b"@amount failed for stdout.number", 1)[1]
        assert b"Script output" not in failure and b"52005" not in diagnostic
        assert b"Runtime modules" not in failure
        listing = history(binary, env, repo, 0, "--expand", "--json")
        assert listing["active"] == "H2" and len(listing["entries"]) == 2
        assert snapshot(repo) == changed


def wheel_fixture(library, name, module, source, requires=None):
    """Build only fixed Python files. No installer, network or project hooks."""
    info = name + "-1.0.dist-info/"
    metadata = f"Metadata-Version: 2.1\nName: {name}\nVersion: 1.0\nRequires-Python: >=3.8\n"
    if requires:
        metadata += f"Requires-Dist: {requires}==1.0\n"
    files = {
        module + ".py": source,
        info + "METADATA": (metadata + "\n").encode(),
        info + "WHEEL": b"Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n\n",
    }
    rows = []
    for member, payload in files.items():
        digest = base64.urlsafe_b64encode(hashlib.sha256(payload).digest()).rstrip(b"=")
        rows.append(f"{member},sha256={digest.decode()},{len(payload)}\n")
    files[info + "RECORD"] = ("".join(rows) + info + "RECORD,,\n").encode()
    path = library / f"{name}-1.0-py3-none-any.whl"
    with zipfile.ZipFile(path, "x") as archive:
        for member, payload in files.items():
            entry = zipfile.ZipInfo(member)
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            archive.writestr(entry, payload)
    path.chmod(0o600)
    data = path.read_bytes()
    lock = f'[[package]]\nname="{name}"\nversion="1.0"\n'
    if requires:
        lock += f'dependencies=[{{name="{requires}"}}]\n'
    lock += (f'wheels=[{{filename="{path.name}",size={len(data)},'
             f'hash="sha256:{hashlib.sha256(data).hexdigest()}"}}]\n')
    return path, lock


WHEEL_PROJECT = (".slingy", "pyproject.toml", "uv.lock", "job.py")


def clean_checkout(env, repo):
    recipient = repo.parent / "recipient"
    recipient.mkdir(mode=0o700)
    # Fetch the committed tree over local file transport, without object
    # sharing. No account configuration, templates, hooks or network.
    fixture_git(repo.parent, env, "clone", "-q", "--template=", "--no-local", "--",
                str(repo), str(recipient), protocol="file")
    assert {p.name for p in recipient.iterdir()} == {".git", *WHEEL_PROJECT}
    for name in WHEEL_PROJECT:
        original, copy = repo / name, recipient / name
        assert not original.samefile(copy) and original.read_bytes() == copy.read_bytes()
    return recipient


def damage_wheel(path):
    """Preserve the file length so metadata alone cannot catch the change."""
    data = path.read_bytes()
    path.write_bytes(bytes([data[0] ^ 1]) + data[1:])
    return data


def check_wheel_recipient(binary, env, repo, store, wheels):
    recipient = clean_checkout(env, repo)
    before = snapshot(recipient)
    history(binary, env, recipient, 6, "--json")
    definition = (recipient / ".slingy").read_bytes()
    interact(binary, env, recipient, definition, "approve", 0, ("adopt",))
    # The sender has a verified copy of each build. Its private files and
    # checkpoints must still be unavailable to this separate registration.
    def expect_missing(number):
        missing = interact(binary, env, recipient, None, "missing-wheels", 7, ("run",), command=("run",))
        assert f"Wheel {number} has no retained copy".encode() in missing
        assert b"slingy run --preview --wheel-dir DIR" in missing
        assert b"Script output" not in missing and b".whl" not in missing
        check_empty_history(binary, env, recipient, store)
        assert snapshot(recipient) == before

    expect_missing(1)
    library = repo.parent / "recipient-wheels"
    library.mkdir(mode=0o700)
    for name, data in wheels:
        (library / name).write_bytes(data)
        (library / name).chmod(0o600)
    sources = snapshot(library)
    # The first archive can be retained even when verification of the second
    # fails. No checkpoint may be activated for that partial set.
    command = ("run", "--wheel-dir", str(library))
    second = library / wheels[1][0]
    original = damage_wheel(second)
    bad = interact(binary, env, recipient, None, "partial", 7, ("run",), command=command)
    assert b"bytes differ from the lock entry" in bad and b"Script output" not in bad
    expect_missing(2)
    second.write_bytes(original)
    screen = interact(binary, env, recipient, None, "approve", 0, ("run", "activate"),
                      command=command)
    assert b"Wheel requirements checked" in screen and b"stdout.number within range" in screen
    assert "summary.py   ←   reportengine 1.0".encode() in screen
    listing = history(binary, env, recipient, 0, "--expand", "--json")
    assert listing["active"] == "H1" and len(listing["entries"]) == 1
    assert listing["entries"][0]["change"] == "initial"
    assert snapshot(recipient) == before and snapshot(library) == sources


def check_wheel_workflow(binary, env, work, store):
    repo, library = work / "wheel-project", work / "wheel-library"
    repo.mkdir(mode=0o700)
    library.mkdir(mode=0o700)
    # The dependency sorts first by name, but the lock puts its parent first.
    base, base_lock = wheel_fixture(library, "basevalue", "row_value", b"value = 21\n")
    main, main_lock = wheel_fixture(
        library, "reportengine", "summary", b"import row_value\nanswer = 2 * row_value.value\n",
        requires="basevalue",
    )
    definition = b'''slingy 1
project "reports"
runtime py { using "cpython" version "3" }
packages deps { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
task report { using @deps run @py "job.py" }
check answer { for @report expect metric "stdout.number" { minimum 42 maximum 42 } timeout 10s }
'''
    (repo / ".slingy").write_bytes(definition)
    (repo / "pyproject.toml").write_text('project.dependencies=["reportengine==1.0"]\n')
    (repo / "uv.lock").write_text(main_lock + base_lock)
    (repo / "job.py").write_text("import summary\nprint(summary.answer)\n")
    fixture_git(repo, env, "init", "-q", "--template=", "-b", "main")
    fixture_git(repo, env, "add", "--", *WHEEL_PROJECT)
    fixture_git(repo, env, "commit", "-qm", "Record the four portable inputs")
    before = snapshot(repo)
    supplied = ("run", "--wheel", str(main), "--wheel", str(base))
    directory = ("run", "--wheel-dir", str(library))
    previous = snapshot(library), snapshot(store)
    raw = subprocess.check_output(
        [binary, *directory, "--preview", "--json", "--non-interactive"],
        cwd=repo, env=env, stdin=subprocess.DEVNULL, timeout=15,
    )
    assert os.fsencode(library) not in raw and b".whl" not in raw
    review = json.loads(raw)
    assert review["wheel_directory"] == {"matched": 2, "verified": False}
    assert review["wheels"] == 2 and review["locked_bytes"] == main.stat().st_size + base.stat().st_size
    assert review["wheel_reasons"] == [
        {"direct": True, "required_by": []}, {"direct": False, "required_by": [1]},
    ]
    assert previous == (snapshot(library), snapshot(store)) and before == snapshot(repo)
    interact(binary, env, repo, definition, "approve", 0, ("adopt",))

    def verify(command, prompts, revision):
        screen = interact(binary, env, repo, None, "approve", 0, prompts, command=command)
        assert b"Wheel requirements checked" in screen and b"stdout.number within range" in screen
        assert "summary.py   ←   reportengine 1.0".encode() in screen
        listing = history(binary, env, repo, 0, "--expand", "--json")
        assert listing["active"] == f"H{revision}" and len(listing["entries"]) == revision
        assert snapshot(repo) == before
        return listing

    first = verify(directory, ("run", "activate"), 1)
    assert snapshot(library) == previous[0]
    assert verify(supplied, ("run",), 1) == first
    # The recipient gets these same two original archives separately from Git.
    wheels = [(path.name, path.read_bytes()) for path in (main, base)]

    def replace_reviewed_wheel(screen):
        # Identical bytes and name, different file after the prompt appeared.
        assert screen.index(main.name.encode()) < screen.index(base.name.encode())
        replacement = work / "replacement.whl"
        replacement.write_bytes(base.read_bytes())
        replacement.replace(base)

    error = interact(binary, env, repo, None, "swap-wheel", 7, ("run",), command=directory,
                     before_answer=replace_reviewed_wheel)
    assert b"directory or a selected file changed" in error and b"Script output" not in error
    assert history(binary, env, repo, 0, "--expand", "--json") == first
    # Damage only the second archive, keeping its size.
    # A retained copy must never stand in for a failed verification.
    damage_wheel(base)
    error = interact(binary, env, repo, None, "bad-wheel", 7, ("run",), command=directory)
    assert b"bytes differ from the lock entry" in error and b"Script output" not in error
    assert history(binary, env, repo, 0, "--expand", "--json") == first
    base.unlink()
    main.unlink()
    library.rmdir()
    verify(("run",), ("run",), 1)
    verify(("run", "--fresh"), ("run", "activate"), 2)
    restored = verify(("restore", "H1"), ("restore", "activate"), 3)
    assert [(e["change"], e["first_selected"]) for e in restored["entries"]] == [
        ("restore", "H1"), ("switch", "H2"), ("initial", "H1"),
    ]
    require_absent(library)
    check_wheel_recipient(binary, env, repo, store, wheels)
    assert history(binary, env, repo, 0, "--expand", "--json") == restored
    assert snapshot(repo) == before


def check_adoption(binary, env, repo, database):
    # The declared name intentionally differs from both the folder and the
    # manifest. Only the private binding changes during the stale review.
    project(repo, env, packed=True, definitions={
        ".slingy": '''slingy 1
project "orchard"
include "inputs.slingy"
runtime py { using "python" version ">=3.11" }
packages libs { using "uv" into @py from "pyproject.toml" locked by "uv.lock" }
task runjob { using @libs reading @full requesting @token run @py "app.py" "canary-arg" }
''',
        "inputs.slingy": '''module 1
input full { from private "canary-data" expose as "DATA" }
secret token { from private "canary-token" expose as "ORCHARD_TOKEN" }
''',
    })
    before = snapshot(repo)
    earlier = records(database)
    definition = before[Path(".slingy")][2]
    data = subprocess.check_output([binary, "init", "--preview", "--json"], cwd=repo, env=env, timeout=10)
    assert b"canary" not in data.lower()
    review = json.loads(data)["adoption"]
    assert review["definition_action"] == "preserve" and "draft" not in review
    existing = review["existing"]
    assert existing["project"] == "orchard" and existing["definitions"] == 2
    assert existing["definition_writes"] is False and existing["git_writes"] is False
    assert review["bindings"]["private_inputs"] == 1 and review["bindings"]["secrets"] == 1
    assert snapshot(repo) == before and records(database) == earlier

    screen = interact(binary, env, repo, definition, "cancel", 4, ("adopt",))
    assert b"orchard" in screen and b"inputs.slingy" in screen
    assert re.search(rb"Private inputs\s+1\s+Secrets\s+1", screen)
    assert snapshot(repo) == before and records(database) == earlier
    interact(binary, env, repo, definition, "edit-module", 7, ("adopt",))
    module = Path("inputs.slingy")
    inode, mode, contents = before[module]
    edited = contents.replace(b"canary-data", b"canary-edit")
    working = {**before, module: (inode, mode, edited)}
    assert edited != contents and snapshot(repo) == working
    assert records(database) == earlier

    # Approve the edited working tree. The module must remain unstaged.
    interact(binary, env, repo, definition, "approve", 0, ("adopt",))
    registered = records(database)
    [receipt] = [row for row in registered if row[0] == "orchard"]
    assert receipt[1:3] == (1, "unverified") and registered == sorted(earlier + [receipt])
    assert snapshot(repo) == working
    interact(binary, env, repo, definition, "registered", 0, ("adopt",))
    assert records(database) == registered and snapshot(repo) == working
    assert b"canary" not in database.read_bytes().lower()


def check_resume(binary, helper, env, repo, state, database, step):
    project(repo, env, packed=True)
    before = snapshot(repo)
    draft = preview(binary, env, repo)
    earlier = records(database)
    helper_env = dict(env, SLINGY_TEST_INTERRUPT=repo.name, GITHUB_ACTIONS=os.environ["GITHUB_ACTIONS"],
                      RUNNER_ENVIRONMENT=os.environ["RUNNER_ENVIRONMENT"])
    result = subprocess.run([helper, "--include-ignored", "--exact",
                             "location::setup::state::local::tests::interrupt_hosted_setup"],
                            cwd=repo, env=helper_env, timeout=15)
    assert result.returncode == 86, (repo.name, result.returncode)

    # One pending operation with the original project and Main IDs. The
    # existing file must survive both paths, even if it needs to move.
    pending = records(database)
    [claim] = [row for row in pending if row[0] == repo.name]
    assert claim[1:3] == (None, None) and pending == sorted(earlier + [claim])
    definition = repo / ".slingy"
    source = definition
    if step == "install":
        [source] = state.glob("setup-*/pending")
        require_absent(definition)
    assert source.read_bytes() == draft
    identity = source.stat()
    interrupted = snapshot(repo)
    assert without_definition(interrupted) == before
    if step == "register":
        # An installed draft looks like an existing definition. Its original
        # pending claim must survive an ordinary init for explicit recovery.
        interact(binary, env, repo, draft, "pending", 7, ("adopt",))
        assert snapshot(repo) == interrupted and records(database) == pending

    for action, prompts, code in [
        ("cancel", ("review",), 4),
        ("cancel", ("review", step), 4),
        ("edit", ("review", step), 7),
        ("git-busy", ("review", step), 7),
    ]:
        interact(binary, env, repo, draft, action, code, prompts)
        if action == "edit":
            restore_lock(repo, before)
        if action == "git-busy":
            lock = repo / ".git/index.lock"
            assert lock.read_bytes() == b"other writer"
            lock.unlink()
        assert snapshot(repo) == interrupted and records(database) == pending
        assert os.path.samestat(source.stat(), identity) and source.read_bytes() == draft

    interact(binary, env, repo, draft, "approve", 0, ("review", step))
    assert os.path.samestat(definition.stat(), identity)
    if step == "install":
        require_absent(source)
    receipt = (repo.name, 1, "unverified", *claim[3:])
    finished = sorted(earlier + [receipt])
    assert records(database) == finished
    after = snapshot(repo)
    assert without_definition(after) == before
    interact(binary, env, repo, draft, "registered", 0, ("review",))
    assert snapshot(repo) == after and records(database) == finished


def check(binary, helper, home, work, python_workflow):
    env = {"HOME": str(home), "PATH": "/usr/bin:/bin", "LC_ALL": "C"}
    if sys.platform == "darwin":
        # Never clean up this registry. The runner is discarded after the job.
        store = home / "Library/Application Support/Slingy"
        state = store / "state"
    else:
        env["XDG_STATE_HOME"] = str(work)
        store = state = work / "slingy"
    require_absent(store)
    database = state / "registry/registry.sqlite3"
    first = work / "first"
    for repo in [first, work / "second"]:
        project(repo, env, packed=repo == first)
        before = snapshot(repo)
        draft = preview(binary, env, repo)
        if repo == first:
            require_absent(store)
            history(binary, env, repo, 6, "--json")
            assert snapshot(repo) == before
            require_absent(store)
            repo.chmod(0o770)
            interact(binary, env, repo, draft, "unsafe", 5, ())
            repo.chmod(0o700)
            assert snapshot(repo) == before
            require_absent(store)
            interact(binary, env, repo, draft, "cancel", 4)
            assert snapshot(repo) == before
            require_absent(store)
            interact(binary, env, repo, draft, "edit", 7)
            restore_lock(repo, before)
            assert snapshot(repo) == before
            require_absent(store)
        interact(binary, env, repo, draft, "approve", 0)
        assert without_definition(snapshot(repo)) == before
        rows = records(database)
        if repo == first:
            saved = snapshot(first)
            assert len(rows) == 1 and rows[0][:3] == ("first", 1, "unverified")
            original_registration = rows[0]
        else:
            assert len(rows) == 2 and rows[0] == original_registration
            assert rows[1][:3] == ("second", 1, "unverified")
            assert snapshot(first) == saved
    print("Interactive init passed unsafe permissions, cancellation, changed inputs and two registrations")
    check_resume(binary, helper, env, work / "staged", state, database, "install")
    check_resume(binary, helper, env, work / "installed", state, database, "register")
    assert snapshot(first) == saved
    print("Interactive resume passed both interruptions, cancellation, changed inputs, Git locks and receipt checks")
    check_adoption(binary, env, work / "checkout", database)
    assert snapshot(first) == saved
    print("Interactive adoption passed module edits, privacy, Git preservation and repeat registration")
    check_empty_history(binary, env, work / "checkout", store)
    print("Read-only history passed missing registration, empty Main, absent checkpoints and Git overrides")
    check_bag_workspace(binary, env, work / "bag-main", store)
    assert snapshot(first) == saved
    print("Interactive Bag passed cancellation, stale review, independent edits and duplicate refusal")
    print("Read-only Bag diff passed edits, additions, removals and a type change against current Main")
    standalone = work / "standalone"
    previous = snapshot(store)
    draft = check_standalone_draft(binary, env, standalone)
    assert previous == snapshot(store)
    print("Interactive draft passed exact source, cancellation, stale edits and competing definitions")
    if python_workflow:
        interact(binary, env, standalone, draft, "approve", 0, ("adopt",))
        screen = interact(binary, env, standalone, None, "approve", 0, ("run", "activate"), command=("run",))
        assert b"stdout.number within range" in screen
        first_run = history(binary, env, standalone, 0, "--expand", "--json")
        assert first_run["active"] == "H1"
        check_trial_bag(binary, env, standalone, store, first_run)
        print("Interactive first run passed standalone draft, registration, numeric check, activation and Bag copy")
        print("Interactive Bag check passed preview, cancellation, stale review and mismatch with H1 unchanged")
        check_input_draft(binary, env, work / "input-draft", store)
        print("Interactive input draft passed two lines and kept H1 after a one-line mismatch")
        check_python_workflow(binary, env, work / "rows", store)
        assert snapshot(first) == saved
        print("Interactive Python passed consent, input drift, failed checks, recheck, fresh run and restore")
        check_numeric_workflow(binary, env, work / "numeric")
        assert snapshot(first) == saved
        print("Interactive numeric passed exact sum and refused a wrong sum on recheck and restore")
        check_wheel_workflow(binary, env, work, store)
        assert snapshot(first) == saved
        print("Interactive wheels passed directory and file approval, swap and damage refusal, offline reuse and restore")
        print("Interactive checkout passed independent registration, missing wheels, approved replay and separate history")


if __name__ == "__main__":
    if (not __debug__ or os.getenv("GITHUB_ACTIONS") != "true"
            or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted"
            or sys.platform not in {"linux", "darwin"}
            or os.getuid() == 0 or os.getuid() != os.geteuid()):
        raise SystemExit("Requires an unprivileged account on a disposable GitHub-hosted runner")
    home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    if (not home.is_absolute() or home == Path("/") or home.resolve(strict=True) != home
            or os.getenv("HOME") != str(home) or home.stat().st_uid != os.getuid()):
        raise SystemExit("Unexpected runner home")
    if (len(sys.argv) < 3 or sys.argv[3:] not in ([], ["--python-workflow"])
            or not all(Path(arg).is_absolute() for arg in sys.argv[1:3])):
        raise SystemExit("Supply absolute paths to the built Slingy and platform test binaries")
    signal.signal(signal.SIGALRM, timeout)
    with tempfile.TemporaryDirectory(dir=home) as directory:
        check(sys.argv[1], sys.argv[2], home, Path(directory), bool(sys.argv[3:]))

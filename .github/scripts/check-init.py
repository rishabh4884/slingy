"""Exercise the installed CLI only on a disposable GitHub-hosted runner."""
import errno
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


def project(repo, env, packed=False):
    repo.mkdir(mode=0o700)
    manifest = repo / "pyproject.toml"
    manifest.write_text(f"[project]\nname='{repo.name}'\nrequires-python='>=3.11'\n")
    (repo / "uv.lock").write_text("[[package]]\nname='widget'\nversion='1'\nsource={registry='https://one.invalid'}\n")
    if not packed:
        manifest.write_text(manifest.read_text() + "dependencies=['widget']\n")
        return

    def git(*args):
        subprocess.run(
            ["/usr/bin/git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
             "-c", "core.hooksPath=/dev/null", *args],
            cwd=repo, check=True, timeout=15,
            env=dict(env, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1", GIT_ALLOW_PROTOCOL=""),
        )

    (repo / ".gitignore").write_text("/private.bin\n")
    git("init", "-q", "--template=", "-b", "main")
    git("add", "--", ".gitignore", "pyproject.toml", "uv.lock")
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
    raise TimeoutError("slingy init did not finish")


PROMPTS = {
    "init": rb"Type (init [0-9a-f]{8}) to approve setup",
    "review": rb"Type (review [0-9a-f]{8}) to inspect setup",
    "install": rb"Type (install [0-9a-f]{8}) to create \.slingy and register Main",
    "register": rb"Type (register [0-9a-f]{8}) to finish registration",
}


def interact(binary, env, repo, draft, action, expected, prompts=("init",)):
    argv = [binary, "init"]
    if prompts and prompts[0] == "review":
        argv.append("--resume")
    pid, terminal = pty.fork()
    if pid == 0:
        try:
            os.chdir(repo)
            os.execve(binary, argv, env)
        finally:
            os._exit(127)

    data = b""
    answered = 0
    start = 0
    signal.alarm(20)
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
            assert (draft in screen) == (step != "review"), (step, "unexpected draft")
            start = len(data)
            answered += 1
            last = answered == len(prompts)
            if last and action == "edit":
                lock = repo / "uv.lock"
                lock.write_text(lock.read_text().replace("one.invalid", "two.invalid"))
            if last and action == "git-busy":
                with (repo / ".git/index.lock").open("xb") as lock:
                    lock.write(b"other writer")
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
    assert answered == len(prompts) and code == expected, (action, prompts, code, data.splitlines()[-2:])
    if action == "unsafe":
        assert b"The project folder allows group or other users to write" in data, data
        assert os.fsencode(repo) not in data
    elif action == "registered":
        assert b"already registered as Main" in data
    elif expected == 0:
        assert b"Registered this folder as Main" in data and b"environment is unverified" in data
        assert (repo / ".slingy").read_bytes() == draft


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


def check(binary, helper, home, work):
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
    if len(sys.argv) != 3 or not all(Path(arg).is_absolute() for arg in sys.argv[1:]):
        raise SystemExit("Supply absolute paths to the built Slingy and platform test binaries")
    signal.signal(signal.SIGALRM, timeout)
    with tempfile.TemporaryDirectory(dir=home) as directory:
        check(sys.argv[1], sys.argv[2], home, Path(directory))

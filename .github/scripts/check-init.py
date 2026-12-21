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


def interact(binary, env, repo, draft, action, expected):
    pid, terminal = pty.fork()
    if pid == 0:
        try:
            os.chdir(repo)
            os.execve(binary, [binary, "init"], env)
        finally:
            os._exit(127)

    data = b""
    answered = False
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
            if not answered and data.endswith(b"> "):
                assert action != "unsafe", "unsafe project reached the approval prompt"
                assert draft in data.replace(b"\r\n", b"\n")
                prompt = re.search(rb"Type (init [0-9a-f]{8}) to approve setup", data)
                assert prompt
                if action == "edit":
                    lock = repo / "uv.lock"
                    lock.write_text(lock.read_text().replace("one.invalid", "two.invalid"))
                answer = b"" if action == "cancel" else prompt[1]
                os.write(terminal, answer + b"\n")
                answered = True
        _, status = os.waitpid(pid, 0)
        pid = None
    finally:
        signal.alarm(0)
        if pid is not None:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(terminal)
    code = os.waitstatus_to_exitcode(status)
    if action == "unsafe":
        assert not answered and code == expected, (action, code)
        assert b"the project folder allows group or other users to write" in data, data
        assert os.fsencode(repo) not in data
        return
    assert answered and code == expected, (action, code, data.splitlines()[-2:])
    if expected == 0:
        assert b"Registered this folder as Main" in data and b"environment is unverified" in data
        assert (repo / ".slingy").read_bytes() == draft


def check(binary, home, work):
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
        preview = subprocess.check_output([binary, "init", "--preview", "--json"],
                                          cwd=repo, env=env, timeout=10)
        draft = json.loads(preview)["adoption"]["draft"]["text"].encode()
        if repo == first:
            require_absent(store)
            repo.chmod(0o770)
            interact(binary, env, repo, draft, "unsafe", 5)
            repo.chmod(0o700)
            assert snapshot(repo) == before
            require_absent(store)
            interact(binary, env, repo, draft, "cancel", 4)
            assert snapshot(repo) == before
            require_absent(store)
            interact(binary, env, repo, draft, "edit", 7)
            lock = repo / "uv.lock"
            original = before[Path("uv.lock")][2]
            assert lock.read_bytes() == original.replace(b"one.invalid", b"two.invalid")
            lock.write_bytes(original)
            assert snapshot(repo) == before
            require_absent(store)
        interact(binary, env, repo, draft, "approve", 0)
        after = snapshot(repo)
        del after[Path(".slingy")]
        assert after == before
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
            rows = db.execute("SELECT name, revision, status, project, main FROM setup_plan "
                              "JOIN main_registration USING(operation) ORDER BY name").fetchall()
        if repo == first:
            saved = snapshot(first)
            assert len(rows) == 1 and rows[0][:3] == ("first", 1, "unverified")
            original_registration = rows[0]
        else:
            assert len(rows) == 2 and rows[0] == original_registration
            assert rows[1][:3] == ("second", 1, "unverified")
            assert snapshot(first) == saved
    print("Interactive init passed unsafe permissions, cancellation, changed inputs and two registrations")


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
    if len(sys.argv) != 2 or not Path(sys.argv[1]).is_absolute():
        raise SystemExit("Supply an absolute path to the built Slingy binary")
    signal.signal(signal.SIGALRM, timeout)
    with tempfile.TemporaryDirectory(dir=home) as directory:
        check(sys.argv[1], home, Path(directory))

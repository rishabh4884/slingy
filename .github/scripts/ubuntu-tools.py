"""Prepare only the missing native test tools on a disposable Ubuntu runner."""
import os
from pathlib import Path
import subprocess
import sys


TOOLS = {
    "bubblewrap": ("/usr/bin/bwrap",),
    "ffmpeg": ("/usr/bin/ffmpeg", "/usr/bin/ffprobe"),
}
APT = ["/usr/bin/sudo", "-n", "/usr/bin/apt-get"]


def fail(message):
    print(f"::error title=Ubuntu runner prerequisites::{message}", file=sys.stderr)
    raise SystemExit(1)


def run(phase, command):
    try:
        return subprocess.run(command, stdin=subprocess.DEVNULL).returncode
    except OSError:
        fail(f"Could not start {phase}")


def fetch(phase, seconds, *args):
    # APT retries failed files. A mirror that keeps sending a trickle can
    # evade idle timeouts, so also bound each entire network phase.
    command = [
        "/usr/bin/timeout", "--kill-after=5s", f"{seconds}s", *APT,
        "-o", "Acquire::Retries=2",
        "-o", "Acquire::http::Timeout=15",
        "-o", "Acquire::https::Timeout=15",
        *args,
    ]
    for attempt in (1, 2):
        status = run(phase, command)
        if status == 0:
            return
        if status != 124:
            fail(f"{phase} failed with exit status {status}")
        if attempt == 1:
            print(f"::warning::{phase} exceeded {seconds}s. Retrying once.", flush=True)
    fail(f"{phase} exceeded {seconds}s twice")


def executable(path):
    return Path(path).is_file() and os.access(path, os.X_OK)


def main():
    if (sys.platform != "linux" or os.getenv("GITHUB_ACTIONS") != "true"
            or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.getenv("RUNNER_OS") != "Linux" or os.geteuid() == 0):
        fail("Requires an unprivileged account on a disposable GitHub-hosted Linux runner")

    missing = [name for name, paths in TOOLS.items() if not all(map(executable, paths))]
    if missing:
        print("Missing Ubuntu prerequisites:", *missing, flush=True)
        fetch("Ubuntu package index update", 45, "-o", "APT::Update::Error-Mode=any", "update")
        install = ["install", "-y", "--no-install-recommends", "--no-remove"]
        fetch("Ubuntu package download", 90, *install, "--download-only", *missing)
        # Never interrupt and replay dpkg as a network retry.
        status = run("Ubuntu package installation", [*APT, *install, "--no-download", *missing])
        if status:
            fail(f"Ubuntu package installation failed with exit status {status}")

    for paths in TOOLS.values():
        for path in paths:
            if not executable(path):
                fail(f"Missing or non-executable runner prerequisite {path}")


if __name__ == "__main__":
    main()

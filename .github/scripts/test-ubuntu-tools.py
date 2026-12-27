"""Exercise the runner setup with no host tools, package manager or network."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import os
from pathlib import Path
import runpy
import subprocess
import unittest
from unittest.mock import patch


SCRIPT = str(Path(__file__).with_name("ubuntu-tools.py"))
HOSTED = {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted", "RUNNER_OS": "Linux"}
BWRAP, FFMPEG, FFPROBE = "/usr/bin/bwrap", "/usr/bin/ffmpeg", "/usr/bin/ffprobe"


class UbuntuTools(unittest.TestCase):
    def simulate(self, missing=(), statuses=(), *, error=None, broken=None, directory=None, env=HOSTED):
        absent = set(missing)
        results = iter(statuses)
        calls = []

        def run(command, *, stdin):
            self.assertEqual(stdin, subprocess.DEVNULL)
            calls.append(command)
            status = next(results)
            if isinstance(status, OSError):
                raise status
            if status == 0 and "--no-download" in command:
                absent.clear()
                if broken:
                    absent.add(broken)
            return subprocess.CompletedProcess(command, status)

        log = StringIO()
        with patch.dict(os.environ, env, clear=True), patch("sys.platform", "linux"), \
                patch("os.geteuid", return_value=1000), patch.object(Path, "is_file", lambda p: str(p) != directory), \
                patch("os.access", side_effect=lambda path, mode: mode == os.X_OK and path not in absent), \
                patch("subprocess.run", run), redirect_stdout(log), redirect_stderr(log):
            prepare = runpy.run_path(SCRIPT)["main"]
            if error:
                with self.assertRaises(SystemExit) as result:
                    prepare()
                self.assertEqual(result.exception.code, 1)
                self.assertIn("::error title=Ubuntu runner prerequisites::", log.getvalue())
                self.assertIn(error, log.getvalue())
            else:
                prepare()
        self.assertEqual(len(calls), len(statuses))
        return calls

    def test_no_unnecessary_installs(self):
        self.simulate()
        self.simulate([BWRAP], env={}, error="GitHub-hosted")
        for absent, packages in [
            ([BWRAP], ["bubblewrap"]),
            ([FFMPEG], ["ffmpeg"]),
            ([FFPROBE], ["ffmpeg"]),
            ([FFMPEG, FFPROBE], ["ffmpeg"]),
            ([BWRAP, FFMPEG, FFPROBE], ["bubblewrap", "ffmpeg"]),
        ]:
            with self.subTest(absent=absent):
                update, download, install = self.simulate(absent, [0, 0, 0])
                for command, limit in [(update, "45s"), (download, "90s")]:
                    self.assertEqual(command[:3], ["/usr/bin/timeout", "--kill-after=5s", limit])
                    self.assertEqual(command[3:6], ["/usr/bin/sudo", "-n", "/usr/bin/apt-get"])
                    self.assertIn("Acquire::Retries=2", command)
                    self.assertIn("Acquire::http::Timeout=15", command)
                    self.assertIn("Acquire::https::Timeout=15", command)
                self.assertIn("APT::Update::Error-Mode=any", update)
                self.assertEqual(update[-1], "update")
                self.assertEqual(download[download.index("install"):], [
                    "install", "-y", "--no-install-recommends", "--no-remove", "--download-only", *packages,
                ])
                self.assertEqual(install, [
                    "/usr/bin/sudo", "-n", "/usr/bin/apt-get", "install", "-y",
                    "--no-install-recommends", "--no-remove", "--no-download", *packages,
                ])

    def test_only_network_timeouts_repeat(self):
        calls = self.simulate([FFMPEG], [124, 0, 124, 0, 0])
        self.assertEqual(calls[0], calls[1])
        self.assertEqual(calls[2], calls[3])
        self.simulate([FFMPEG], [124, 124], error="index update exceeded")
        self.simulate([FFMPEG], [0, 124, 124], error="download exceeded")
        self.simulate([FFMPEG], [FileNotFoundError()], error="Could not start Ubuntu package index update")
        self.simulate([FFMPEG], [100], error="index update failed")
        self.simulate([FFMPEG], [0, 100], error="download failed")
        self.simulate([FFMPEG], [0, 137], error="download failed")
        self.simulate([FFMPEG], [0, 0, 124], error="installation failed")

    def test_successful_install_still_requires_all_three_executables(self):
        for path in (BWRAP, FFMPEG, FFPROBE):
            self.simulate([FFMPEG], [0, 0, 0], broken=path, error=path)
        self.simulate([], [0, 0, 0], directory=BWRAP, error=BWRAP)


if __name__ == "__main__":
    unittest.main()

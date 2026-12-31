#!/usr/bin/env python3
"""Host-only C regression tests for `src/video_plane.c` (ACB per-handle sink pinning)."""
from __future__ import annotations

import os
import shlex
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CASES = ("repeat-bind", "first-bind-isolation", "errors-fail-closed", "log-lines")


class VideoPlaneAcbTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls._tmp = tempfile.TemporaryDirectory(prefix="plx-video-plane-test.")
        cls.binary = Path(cls._tmp.name) / "video-plane-acb-test"
        cc = shlex.split(os.environ.get("HOST_CC") or "cc")
        cmd = [
            *cc, "-std=c11", "-O1", "-Wall", "-Wextra", "-Werror",
            "-Isrc", str(ROOT / "ci/test_video_plane_acb.c"),
            "-o", str(cls.binary),
        ]
        res = subprocess.run(cmd, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        if res.returncode != 0:
            cls._tmp.cleanup()
            raise AssertionError(f"compile failed ({res.returncode}):\n{res.stdout}")

    @classmethod
    def tearDownClass(cls) -> None:
        cls._tmp.cleanup()

    def test_cases(self) -> None:
        for case in CASES:
            with self.subTest(case=case):
                res = subprocess.run(
                    [str(self.binary), case],
                    cwd=ROOT,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                )
                self.assertEqual(res.returncode, 0, f"case {case!r} failed:\n{res.stdout}")


if __name__ == "__main__":
    unittest.main()

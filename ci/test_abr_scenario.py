#!/usr/bin/env python3
"""Offline regression test for `tools/abr-scenario.sh`.

Pins:
  * the run creates a private 0700 `abr-sim.XXXXXX` directory under `TMPDIR` (even when `TMPDIR`
    has a trailing slash or `NAME` contains `../` traversal), never under `/tmp/abr-sim-*` or
    `/tmp/netcond-*`;
  * `tools/abr-scenario.sh` does not pre-create `netcond.mode` before invoking `tools/netcond.py`
    (which exclusively creates `netcond.mode` at 0600);
  * `plxnative-token` is created private (`0600`) inside the run dir even under inherited `umask 000`
    or `777`, is removed on normal exit and `SIGTERM`, while `plxnative-events.log` stays inspectable
    inside the `TMPDIR` run dir.
"""
import os
import shutil
import signal
import socket
import stat
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def free_loopback_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def write_exe(path, text):
    path.write_text(text)
    path.chmod(0o755)


def prepare_fake_repo(base_path, *, sim_script=None, sim_sleep=1.5):
    repo = base_path / "repo"
    (repo / "tools").mkdir(parents=True)
    (repo / "tests").mkdir()
    (repo / "src").mkdir()
    (repo / "pkg").mkdir()
    shutil.copy2(ROOT / "tools" / "abr-scenario.sh", repo / "tools" / "abr-scenario.sh")
    shutil.copy2(ROOT / "tools" / "netcond.py", repo / "tools" / "netcond.py")
    (repo / "tests" / "manifest.local.json").write_text('{"items": {"clip": "12345"}}\n')
    (repo / "src" / "config.local.h").write_text(
        '#define PMS_TOKEN "test-fake-token"\n'
        '#define PMS_HOST "127.0.0.1"\n'
        '#define PMS_PORT 32400\n'
    )

    tmp_root = base_path / "tmp"
    tmp_root.mkdir(mode=0o700)

    bin_dir = base_path / "bin"
    bin_dir.mkdir()
    fake_sim = bin_dir / "plxnative-sim"
    if sim_script is None:
        sim_script = f"""#!/usr/bin/env python3
import os, pathlib, stat, time
rdir = pathlib.Path(os.environ["PLXNATIVE_RUNTIME_DIR"])
expected_tmp = pathlib.Path({str(tmp_root)!r}).resolve()
assert expected_tmp in rdir.resolve().parents, f"runtime dir escaped TMPDIR: {{rdir}}"
mode = stat.S_IMODE(os.stat(rdir).st_mode)
assert mode == 0o700, f"expected 0700 runtime dir, got {{oct(mode)}}"
tok = rdir / "plxnative-token"
assert tok.read_text() == "test-fake-token"
tok_mode = stat.S_IMODE(os.stat(tok).st_mode)
assert tok_mode == 0o600, f"expected 0600 token, got {{oct(tok_mode)}}"
(rdir / "plxnative-events.log").write_text("abr: steady\\n")
time.sleep({sim_sleep})
"""
    write_exe(fake_sim, sim_script)
    write_exe(bin_dir / "make", f"""#!/bin/sh
if [ "${{2:-}}" = "print-simbin" ] || [ "${{1:-}}" = "print-simbin" ]; then
  printf '%s\\n' {str(fake_sim)!r}
  exit 0
fi
exit 1
""")
    write_exe(bin_dir / "curl", """#!/bin/sh
printf '%s\\n' '{"MediaContainer":{"Metadata":[{"Media":[{"bitrate":4000}]}]}}'
""")
    return repo, tmp_root, bin_dir


class AbrScenarioTests(unittest.TestCase):
    def test_private_run_dir_traversal_safe_and_cleans_token(self):
        with tempfile.TemporaryDirectory(prefix="abr-test-") as base:
            base_path = Path(base)
            repo, tmp_root, bin_dir = prepare_fake_repo(base_path)

            victim_dir = tmp_root / "victim"
            victim_dir.mkdir()
            victim_sentinel = victim_dir / "keep.txt"
            victim_sentinel.write_text("intact")
            # Also plant a canary outside TMPDIR matching the traversal tail `abr-sim-../victim`.
            outside_victim = base_path / "victim"
            outside_victim.mkdir()
            (outside_victim / "keep.txt").write_text("intact")

            env = dict(os.environ)
            env["PATH"] = f"{bin_dir}:{env['PATH']}"
            env["TMPDIR"] = f"{tmp_root}/"  # include trailing slash as on macOS
            env["RUN_SECS"] = "2"
            env["PROXY_PORT"] = str(free_loopback_port())
            name = f"../victim-{os.getpid()}"
            proc = subprocess.run(
                ["bash", str(repo / "tools" / "abr-scenario.sh"), name, "clip", "0:pass"],
                cwd=repo, env=env, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + "\n" + proc.stderr)
            self.assertTrue(victim_sentinel.exists())
            self.assertTrue((outside_victim / "keep.txt").exists())

            run_dirs = [p for p in tmp_root.iterdir() if p.name.startswith("abr-sim.")]
            self.assertEqual(len(run_dirs), 1, list(tmp_root.iterdir()))
            run_dir = run_dirs[0]
            self.assertEqual(stat.S_IMODE(run_dir.stat().st_mode), 0o700)
            self.assertFalse((run_dir / "plxnative-token").exists(), "plxnative-token must be removed on exit")
            self.assertTrue((run_dir / "plxnative-events.log").is_file())
            self.assertEqual(stat.S_IMODE((run_dir / "netcond.mode").stat().st_mode), 0o600)
            self.assertIn(f"log: {run_dir / 'plxnative-events.log'}", proc.stdout)
            self.assertNotIn("//abr-sim.", proc.stdout)
            self.assertFalse(Path(f"/tmp/abr-sim-{os.path.basename(name)}").exists())
            self.assertFalse(Path(f"/tmp/netcond-{os.path.basename(name)}.log").exists())

    def test_token_permissions_under_extreme_umasks(self):
        for mask in (0o000, 0o777):
            with self.subTest(umask=oct(mask)):
                with tempfile.TemporaryDirectory(prefix="abr-umask-") as base:
                    repo, tmp_root, bin_dir = prepare_fake_repo(Path(base))
                    env = dict(os.environ)
                    env["PATH"] = f"{bin_dir}:{env['PATH']}"
                    env["TMPDIR"] = str(tmp_root)
                    env["RUN_SECS"] = "2"
                    env["PROXY_PORT"] = str(free_loopback_port())
                    proc = subprocess.run(
                        ["bash", "-c", f"umask {mask:03o} && exec bash tools/abr-scenario.sh umask clip 0:pass"],
                        cwd=repo, env=env, capture_output=True, text=True, timeout=30,
                    )
                    self.assertEqual(proc.returncode, 0, proc.stdout + "\n" + proc.stderr)
                    run_dirs = [p for p in tmp_root.iterdir() if p.name.startswith("abr-sim.")]
                    self.assertEqual(len(run_dirs), 1)
                    self.assertFalse((run_dirs[0] / "plxnative-token").exists())
                    self.assertTrue((run_dirs[0] / "plxnative-events.log").is_file())

    def test_sigterm_removes_token_and_cleans_children(self):
        with tempfile.TemporaryDirectory(prefix="abr-term-") as base:
            base_path = Path(base)
            pid_file = base_path / "sim.pid"
            sim_script = f"""#!/usr/bin/env python3
import os, pathlib, time
pathlib.Path({str(pid_file)!r}).write_text(str(os.getpid()))
rdir = pathlib.Path(os.environ["PLXNATIVE_RUNTIME_DIR"])
(rdir / "plxnative-events.log").write_text("abr: steady\\n")
time.sleep(30)
"""
            repo, tmp_root, bin_dir = prepare_fake_repo(base_path, sim_script=sim_script)
            env = dict(os.environ)
            env["PATH"] = f"{bin_dir}:{env['PATH']}"
            env["TMPDIR"] = str(tmp_root)
            env["RUN_SECS"] = "30"
            env["PROXY_PORT"] = str(free_loopback_port())
            proc = subprocess.Popen(
                ["bash", str(repo / "tools" / "abr-scenario.sh"), "term", "clip", "0:pass"],
                cwd=repo, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            )
            try:
                deadline = time.monotonic() + 15.0
                run_dir = None
                while time.monotonic() < deadline:
                    dirs = [p for p in tmp_root.iterdir() if p.name.startswith("abr-sim.")]
                    if dirs and (dirs[0] / "plxnative-events.log").is_file() and pid_file.is_file():
                        run_dir = dirs[0]
                        break
                    self.assertIsNone(proc.poll(), "abr-scenario exited before starting sim")
                    time.sleep(0.1)
                self.assertIsNotNone(run_dir, "timed out waiting for abr-scenario to start sim")
                self.assertTrue((run_dir / "plxnative-token").is_file())
                sim_pid = int(pid_file.read_text())

                proc.send_signal(signal.SIGTERM)
                proc.communicate(timeout=15)
                self.assertEqual(proc.returncode, 143)
                self.assertFalse((run_dir / "plxnative-token").exists(), "plxnative-token must be removed on SIGTERM")
                self.assertTrue((run_dir / "plxnative-events.log").is_file())
                with self.assertRaises(ProcessLookupError):
                    os.kill(sim_pid, 0)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.communicate(timeout=5)


if __name__ == "__main__":
    unittest.main(verbosity=2)

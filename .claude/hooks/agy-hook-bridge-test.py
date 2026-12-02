#!/usr/bin/env python3
"""Unit and integration tests for `.claude/hooks/agy-hook-bridge.py` and `.agents/hooks.json`."""
import importlib.util
import json
import os
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
BRIDGE_PATH = HERE / "agy-hook-bridge.py"
HOOKS_JSON_PATH = ROOT / ".agents" / "hooks.json"

_SPEC = importlib.util.spec_from_file_location("agy_hook_bridge", BRIDGE_PATH)
bridge = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(bridge)


def run_cli(mode, stdin_text, env):
    data = stdin_text if isinstance(stdin_text, bytes) else stdin_text.encode("utf-8")
    proc = subprocess.run(
        [sys.executable, str(BRIDGE_PATH), mode],
        input=data,
        capture_output=True,
        env=env,
        timeout=30,
    )
    return proc.returncode, proc.stdout.decode("utf-8", "replace"), proc.stderr.decode("utf-8", "replace")


class BridgeTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory(prefix="plx-agy-bridge-test-")
        self.tmp = Path(self._tmp.name)
        self.notes_dir = self.tmp / "notes"
        self.disk_state = self.tmp / "disk-state"
        self.lock_state = self.tmp / "lock-state"
        self.gc_log = self.tmp / "gc.log"
        self.stub_gc = self.tmp / "stub-gc.sh"
        self.stub_gc.write_text("#!/bin/sh\nexit 0\n")
        self.stub_gc.chmod(0o755)
        self.work_cwd = self.tmp / "cwd"
        self.work_cwd.mkdir()

        self.env = {
            k: v for k, v in os.environ.items()
            if not k.startswith(("PLX_", "CLAUDE_", "ANTIGRAVITY_"))
        }
        self.env.update({
            "TMPDIR": str(self.tmp),
            "PLX_AGY_HOOK_NOTES_DIR": str(self.notes_dir),
            "PLX_DISK_NOTIFY_STATE": str(self.disk_state),
            "PLX_TV_LOCK_STATE": str(self.lock_state),
            "PLX_GC_LOG": str(self.gc_log),
            "PLX_DISK_NOTIFY_LAUNCH": str(self.stub_gc),
            "PLX_GC_MIN_FREE_GIB": "0",
            "PLX_MIN_FREE_MB": "0",
            "CLAUDE_PROJECT_DIR": str(self.work_cwd),
        })

    def tearDown(self):
        self._tmp.cleanup()

    def test_hooks_json_schema_and_executables(self):
        self.assertTrue(HOOKS_JSON_PATH.is_file(), ".agents/hooks.json missing")
        self.assertTrue(os.access(BRIDGE_PATH, os.X_OK), "agy-hook-bridge.py must be executable")
        cfg = json.loads(HOOKS_JSON_PATH.read_text(encoding="utf-8"))
        self.assertEqual(set(cfg.keys()), {"plx-pre-bash", "plx-post-edit", "plx-post-bash", "plx-inject-notes"})

        pre_bash = cfg["plx-pre-bash"]["PreToolUse"]
        self.assertEqual(len(pre_bash), 1)
        self.assertEqual(pre_bash[0]["matcher"], "run_command")
        self.assertEqual(pre_bash[0]["hooks"][0]["timeout"], 20)
        self.assertEqual(pre_bash[0]["hooks"][0]["type"], "command")

        post_edit = cfg["plx-post-edit"]["PostToolUse"]
        self.assertEqual(len(post_edit), 1)
        self.assertEqual(post_edit[0]["matcher"], "edit_file|write_file")
        self.assertEqual(post_edit[0]["hooks"][0]["timeout"], 120)

        post_bash = cfg["plx-post-bash"]["PostToolUse"]
        self.assertEqual(len(post_bash), 1)
        self.assertEqual(post_bash[0]["matcher"], "run_command")
        self.assertEqual(post_bash[0]["hooks"][0]["timeout"], 20)

        # PreInvocation is a flat list of handler objects (no matcher/hooks wrapper)
        pre_inv = cfg["plx-inject-notes"]["PreInvocation"]
        self.assertIsInstance(pre_inv, list)
        self.assertEqual(len(pre_inv), 1)
        self.assertNotIn("matcher", pre_inv[0])
        self.assertNotIn("hooks", pre_inv[0])
        self.assertEqual(pre_inv[0]["type"], "command")
        self.assertEqual(pre_inv[0]["timeout"], 5)

        agents_dir = HOOKS_JSON_PATH.parent
        for hook_name, spec in cfg.items():
            for event_name, entries in spec.items():
                handlers = entries if event_name == "PreInvocation" else [
                    h for group in entries for h in group["hooks"]
                ]
                for h in handlers:
                    tokens = h["command"].split()
                    script_rel = next((t for t in tokens if t.endswith(".py")), None)
                    self.assertIsNotNone(script_rel, f"{hook_name} missing python script")
                    resolved = (agents_dir / script_rel).resolve()
                    self.assertEqual(resolved, BRIDGE_PATH.resolve(), f"{hook_name} resolves to {resolved}")
                    self.assertTrue(os.access(resolved, os.X_OK))

    def _run_pre_bash(self, cmd, conv_id="conv-1", cwd=None):
        payload = {
            "conversationId": conv_id,
            "cwd": str(cwd or self.work_cwd),
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "call-1",
                "name": "run_command",
                "args": {"CommandLine": cmd},
            },
        }
        rc, out, err = run_cli("pre-bash", json.dumps(payload), self.env)
        self.assertEqual(rc, 0, err)
        self.assertEqual(err, "")
        return json.loads(out)

    def test_pre_bash_blocks_manual_merge_watchlist_and_unlocked_tv(self):
        res = self._run_pre_bash("gh pr merge 123")
        self.assertEqual(res.get("decision"), "deny")
        self.assertIn("pull request merged by hand", res.get("reason", ""))

        res = self._run_pre_bash("touch /tmp/com.beb.plxnative.debug/plxnative-watchlist-live")
        self.assertEqual(res.get("decision"), "deny")
        self.assertIn("plxnative-watchlist-live", res.get("reason", ""))

        res = self._run_pre_bash("PLX_TV_LOCK_BYPASS=1 tools/tv-session.sh up --arm watchlist-live")
        self.assertEqual(res.get("decision"), "deny")
        self.assertIn("plxnative-watchlist-live", res.get("reason", ""))

        res = self._run_pre_bash("make deploy")
        self.assertEqual(res.get("decision"), "deny")
        self.assertIn("does not hold the television's lock", res.get("reason", ""))

        # With a live lease held for work_cwd, tv-lock-guard allows tv-session.sh so watchlist-live-guard fires.
        self.lock_state.mkdir(parents=True, exist_ok=True)
        expires = int(time.time()) + 600
        (self.lock_state / "cwd.lease").write_text(
            f"TOKEN='tok-cwd'\nEXPIRES={expires}\nACQUIRED={expires - 600}\n"
            f"VERIFIED={expires - 600}\nTV='192.0.2.10'\nLANE='{self.work_cwd.resolve()}'\n"
        )
        res = self._run_pre_bash("tools/tv-session.sh up --arm watchlist-live")
        self.assertEqual(res.get("decision"), "deny")
        self.assertIn("plxnative-watchlist-live", res.get("reason", ""))

    def test_pre_bash_blocks_private_secret_from_tv_host(self):
        fake_repo = self.tmp / "fake-repo"
        fake_repo.mkdir()
        git_env = dict(self.env, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull)
        subprocess.run(["git", "-C", str(fake_repo), "init", "-q"], check=True, env=git_env, capture_output=True)
        (fake_repo / "README.md").write_text("public\n")
        subprocess.run(["git", "-C", str(fake_repo), "add", "README.md"], check=True, env=git_env, capture_output=True)
        subprocess.run(
            ["git", "-C", str(fake_repo), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
             "-c", "commit.gpgsign=false", "commit", "-qm", "init"],
            check=True, env=git_env, capture_output=True,
        )
        (fake_repo / ".tv-host").write_text("secret-host-9999\n")

        res = self._run_pre_bash("gh pr create --title t --body 'target is secret-host-9999'", cwd=fake_repo)
        self.assertEqual(res.get("decision"), "deny")
        self.assertIn("private value", res.get("reason", ""))
        self.assertNotIn("secret-host-9999", res.get("reason", ""))

    def test_pre_bash_tv_lock_cross_checkout_session_check(self):
        lane_a = self.tmp / "lane-a"
        lane_b = self.tmp / "lane-b"
        lane_a.mkdir()
        lane_b.mkdir()
        self.lock_state.mkdir(parents=True, exist_ok=True)
        expires = int(time.time()) + 600
        (self.lock_state / "lane-b.lease").write_text(
            f"TOKEN='tok-b'\nEXPIRES={expires}\nACQUIRED={expires - 600}\n"
            f"VERIFIED={expires - 600}\nTV='192.0.2.10'\nLANE='{lane_b.resolve()}'\n"
            f"SESSIONS='conv-123'\n"
        )

        allow_res = self._run_pre_bash(f"cd {lane_b} && make deploy", conv_id="conv-123", cwd=lane_a)
        self.assertEqual(allow_res, {"decision": "allow"})

        deny_res = self._run_pre_bash(f"cd {lane_b} && make deploy", conv_id="conv-other", cwd=lane_a)
        self.assertEqual(deny_res.get("decision"), "deny")
        self.assertIn("not taken by this session", deny_res.get("reason", ""))

    def test_pre_bash_allows_safe_commands_and_fails_open(self):
        self.assertEqual(self._run_pre_bash("make check"), {"decision": "allow"})
        self.assertEqual(self._run_pre_bash("git status"), {"decision": "allow"})

        for bad in ("", "{not-json", "[]", json.dumps({"toolCall": {"name": "run_command", "args": {}}}) ):
            rc, out, _ = run_cli("pre-bash", bad, self.env)
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(out), {"decision": "allow"})

    def _drain_cli(self, conv_id="conv-1"):
        rc, out, err = run_cli("drain", json.dumps({"conversationId": conv_id}), self.env)
        self.assertEqual(rc, 0, err)
        return json.loads(out)

    def test_post_edit_fast_skip_and_stub_queue_and_drain(self):
        # Fast-skip non-.rs and errored edits
        for payload in (
            {"conversationId": "conv-edit", "toolCall": {"name": "edit_file", "args": {"Path": "AGENTS.md"}}},
            {"conversationId": "conv-edit", "toolCall": {"name": "write_file", "args": {"Path": "foo.py"}}},
            {
                "conversationId": "conv-edit",
                "error": "edit failed",
                "toolCall": {"name": "edit_file", "args": {"Path": "rust-modules/src/lib.rs"}},
            },
        ):
            rc, out, _ = run_cli("post-edit", json.dumps(payload), self.env)
            self.assertEqual(rc, 0)
            self.assertEqual(json.loads(out), {})
        self.assertEqual(self._drain_cli("conv-edit"), {})

        # Stub release-config-check.py emitting exit 2 with UTF-8 diagnostic
        stub_hooks = self.tmp / "stub-hooks"
        stub_hooks.mkdir()
        stub_check = stub_hooks / "release-config-check.py"
        stub_check.write_text(
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            "p = json.loads(sys.stdin.read())\n"
            "assert p['tool_name'] == 'Edit'\n"
            "assert p['tool_input']['file_path'] == 'rust-modules/src/main.rs'\n"
            "sys.stderr.write('RELEASE-CONFIG BREAK: missing cfg — test\\n')\n"
            "sys.exit(2)\n",
            encoding="utf-8",
        )
        out = bridge.handle_post_edit(
            {
                "conversationId": "conv-edit",
                "cwd": str(self.work_cwd),
                "toolCall": {"name": "edit_file", "args": {"Path": "rust-modules/src/main.rs"}},
            },
            env=self.env,
            hook_dir=str(stub_hooks),
            repo_root=str(self.work_cwd),
        )
        self.assertEqual(out, {})

        drained = self._drain_cli("conv-edit")
        steps = drained.get("injectSteps", [])
        self.assertEqual(len(steps), 1)
        msg = steps[0]["systemMessage"]["systemMessage"]
        self.assertIn("RELEASE-CONFIG BREAK: missing cfg — test", msg)

        # Second drain is empty (fast path)
        self.assertEqual(self._drain_cli("conv-edit"), {})

    def test_drain_prunes_old_notes(self):
        self.notes_dir.mkdir(parents=True, exist_ok=True)
        stale = self.notes_dir / "old-conv.jsonl"
        stale.write_text('{"text": "old"}\n', encoding="utf-8")
        old_ts = time.time() - 4 * 86400
        os.utime(stale, (old_ts, old_ts))

        bridge.enqueue_note("fresh-conv", "fresh note", env=self.env)
        out = bridge.handle_drain({"conversationId": "fresh-conv"}, env=self.env)
        self.assertEqual(out, {"injectSteps": [{"systemMessage": {"systemMessage": "fresh note"}}]})
        self.assertFalse(stale.exists())

    def test_post_bash_disk_low_and_enospc_forwarding(self):
        # 1. Low disk space below comfort line
        low_env = dict(self.env, PLX_GC_MIN_FREE_GIB="100000000")
        rc, out, _ = run_cli("post-bash", json.dumps({
            "conversationId": "conv-low",
            "cwd": str(self.work_cwd),
            "toolCall": {"name": "run_command", "args": {"CommandLine": "echo hi"}},
        }), low_env)
        self.assertEqual((rc, json.loads(out)), (0, {}))
        drained = self._drain_cli("conv-low")
        self.assertIn("comfort line", drained["injectSteps"][0]["systemMessage"]["systemMessage"])

        # 2. ENOSPC in Antigravity `error` field while volume above comfort line ("elsewhere")
        rc, out, _ = run_cli("post-bash", json.dumps({
            "conversationId": "conv-err",
            "cwd": str(self.work_cwd),
            "error": "exit status 1: No space left on device",
            "toolCall": {"name": "run_command", "args": {"CommandLine": "make"}},
        }), self.env)
        self.assertEqual((rc, json.loads(out)), (0, {}))
        drained = self._drain_cli("conv-err")
        self.assertIn("another volume", drained["injectSteps"][0]["systemMessage"]["systemMessage"])

        # 3. ENOSPC in synthetic transcriptPath with generic error: "exit status 1" AND with error: ""
        for idx, err_val in enumerate(("exit status 1", ""), start=10):
            transcript = self.tmp / f"transcript-{idx}.jsonl"
            transcript.write_text(json.dumps({
                "step_index": idx,
                "content": "Created At: x\nCommand exited with code 1.\n\nCommand output:\nwrite error: No space left on device\n",
            }) + "\n", encoding="utf-8")
            cid = f"conv-tr-{idx}"
            rc, out, _ = run_cli("post-bash", json.dumps({
                "conversationId": cid,
                "cwd": str(self.work_cwd),
                "error": err_val,
                "transcriptPath": str(transcript),
                "stepIdx": idx,
                "toolCall": {"name": "run_command", "args": {"CommandLine": "cargo check"}},
            }), self.env)
            self.assertEqual((rc, json.loads(out)), (0, {}))
            drained = self._drain_cli(cid)
            self.assertIn("another volume", drained["injectSteps"][0]["systemMessage"]["systemMessage"])

        # 4. Exit 0 command with "No space left on device" (even alongside "Command exited with code 1.") in stdout stays silent
        tr_ok = self.tmp / "transcript-ok.jsonl"
        tr_ok.write_text(json.dumps({
            "step_index": 3,
            "content": "Created At: x\nCommand exited with code 0.\n\nCommand output:\nCommand exited with code 1.\nNo space left on device\n",
        }) + "\n", encoding="utf-8")
        rc, out, _ = run_cli("post-bash", json.dumps({
            "conversationId": "conv-grep",
            "cwd": str(self.work_cwd),
            "transcriptPath": str(tr_ok),
            "stepIdx": 3,
            "toolCall": {"name": "run_command", "args": {"CommandLine": "grep ENOSPC src/"}},
        }), self.env)
        self.assertEqual((rc, json.loads(out)), (0, {}))
        self.assertEqual(self._drain_cli("conv-grep"), {})

    def test_post_bash_tv_lock_notify_transcript_and_truncation_fallback(self):
        tdir = self.tmp / "logs"
        tdir.mkdir()
        transcript = tdir / "transcript.jsonl"
        transcript_full = tdir / "transcript_full.jsonl"

        # Case A: HEADS-UP with CRLF in transcript.jsonl
        transcript.write_text(json.dumps({
            "step_index": 4,
            "content": "Created At: x\r\nCommand exited with code 0.\r\n\r\nCommand output:\r\nHEADS-UP: verify hud, lease 15 min\r\n",
        }) + "\n", encoding="utf-8")
        rc, out, _ = run_cli("post-bash", json.dumps({
            "conversationId": "conv-lock-1",
            "cwd": str(self.work_cwd),
            "transcriptPath": str(transcript),
            "stepIdx": 4,
            "toolCall": {"name": "run_command", "args": {"CommandLine": "tools/tv-lock.sh acquire --why 'verify hud'"}},
        }), self.env)
        self.assertEqual((rc, json.loads(out)), (0, {}))
        drained = self._drain_cli("conv-lock-1")
        msg = drained["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn("HEADS-UP: verify hud, lease 15 min", msg)

        # Case B: truncated content in transcript.jsonl falling back to transcript_full.jsonl with IN USE
        transcript.write_text(json.dumps({
            "step_index": 7,
            "content": "Created At: x\nCommand exited with code 0.\n<truncated>\n",
            "truncated_fields": ["content"],
        }) + "\n", encoding="utf-8")
        transcript_full.write_text(json.dumps({
            "step_index": 7,
            "content": "Created At: x\nCommand exited with code 0.\n\nCommand output:\nIN USE: com.beb.plxnative: stop and tell the owner\n",
        }) + "\n", encoding="utf-8")
        rc, out, _ = run_cli("post-bash", json.dumps({
            "conversationId": "conv-lock-2",
            "cwd": str(self.work_cwd),
            "transcriptPath": str(transcript),
            "stepIdx": 7,
            "toolCall": {"name": "run_command", "args": {"CommandLine": "tools/tv-lock.sh status"}},
        }), self.env)
        self.assertEqual((rc, json.loads(out)), (0, {}))
        drained = self._drain_cli("conv-lock-2")
        msg = drained["injectSteps"][0]["systemMessage"]["systemMessage"]
        self.assertIn("IN USE: com.beb.plxnative: stop and tell the owner", msg)

        # Case C: failed tv-lock.sh or non-tv-lock.sh command stays silent
        transcript.write_text(json.dumps({
            "step_index": 9,
            "content": "Created At: x\nCommand exited with code 1.\n\nCommand output:\nHEADS-UP: should not notify\n",
        }) + "\n", encoding="utf-8")
        rc, _, _ = run_cli("post-bash", json.dumps({
            "conversationId": "conv-lock-fail",
            "cwd": str(self.work_cwd),
            "error": "exit status 1",
            "transcriptPath": str(transcript),
            "stepIdx": 9,
            "toolCall": {"name": "run_command", "args": {"CommandLine": "tools/tv-lock.sh acquire"}},
        }), self.env)
        self.assertEqual(rc, 0)
        self.assertEqual(self._drain_cli("conv-lock-fail"), {})

        transcript.write_text(json.dumps({
            "step_index": 11,
            "content": "Created At: x\nCommand exited with code 0.\n\nCommand output:\nHEADS-UP: prose from echo\n",
        }) + "\n", encoding="utf-8")
        rc, _, _ = run_cli("post-bash", json.dumps({
            "conversationId": "conv-not-lock",
            "cwd": str(self.work_cwd),
            "transcriptPath": str(transcript),
            "stepIdx": 11,
            "toolCall": {"name": "run_command", "args": {"CommandLine": "echo HEADS-UP: prose"}},
        }), self.env)
        self.assertEqual(rc, 0)
        self.assertEqual(self._drain_cli("conv-not-lock"), {})

        # Case D: exit-0 tv-lock.sh whose stdout prints "Command exited with code 1." before HEADS-UP still notifies
        transcript.write_text(json.dumps({
            "step_index": 12,
            "content": "Created At: x\nCommand exited with code 0.\n\nCommand output:\nCommand exited with code 1.\nHEADS-UP: lease ok, lease 10 min\n",
        }) + "\n", encoding="utf-8")
        rc, out, _ = run_cli("post-bash", json.dumps({
            "conversationId": "conv-lock-stdout-code",
            "cwd": str(self.work_cwd),
            "transcriptPath": str(transcript),
            "stepIdx": 12,
            "toolCall": {"name": "run_command", "args": {"CommandLine": "tools/tv-lock.sh acquire --why 'lease ok'"}},
        }), self.env)
        self.assertEqual((rc, json.loads(out)), (0, {}))
        drained = self._drain_cli("conv-lock-stdout-code")
        self.assertIn("HEADS-UP: lease ok, lease 10 min", drained["injectSteps"][0]["systemMessage"]["systemMessage"])

    def test_post_handlers_and_drain_fail_open_on_bad_stdin(self):
        for mode in ("post-edit", "post-bash", "drain"):
            for bad in ("", "{bad", "null", "[]"):
                rc, out, err = run_cli(mode, bad, self.env)
                self.assertEqual(rc, 0, f"{mode} {bad!r} {err}")
                self.assertEqual(json.loads(out), {})


if __name__ == "__main__":
    unittest.main()

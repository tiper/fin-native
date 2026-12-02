#!/usr/bin/env python3
"""Antigravity lifecycle hook bridge for `.claude/hooks/*.py`.

Translates Antigravity `hooks.json` payloads (`PreToolUse`, `PostToolUse`, `PreInvocation`)
to and from the Claude Code hook protocol expected by this repository's existing scripts,
leaving `.claude/hooks/*.py` unchanged for Claude Code and its CI tests.

Subcommands:
  pre-bash   `PreToolUse` (`run_command`) -> `tv-lock-guard.py`, `outbound-guard.py`,
             `watchlist-live-guard.py`. Returns `{"decision": "deny", "reason": ...}`
             on exit 2, else `{"decision": "allow"}` (fail-open; Antigravity fails closed
             on empty stdout or `{}`).
  post-edit  `PostToolUse` (`edit_file|write_file`) -> `release-config-check.py` (for
             `.rs` paths only). Queues exit-2 reports for `drain` and prints `{}`.
  post-bash  `PostToolUse` (`run_command`) -> `disk-low-notify.py` and (when the command
             names `tv-lock.sh` and succeeded) `tv-lock-notify.py`, reading command output
             and exit status from `transcriptPath` at `stepIdx`. Queues notes and prints `{}`.
  drain      `PreInvocation` -> injects any queued notes via `injectSteps` (`systemMessage`)
             and clears the queue; prints `{}` immediately when no queue file exists.
"""
import fcntl
import json
import os
import re
import subprocess
import sys
import time

for _stream in (sys.stdout, sys.stderr):
    try:
        _stream.reconfigure(encoding="utf-8", errors="replace")
    except Exception:
        pass

HOOK_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(os.path.dirname(HOOK_DIR))
NOTES_DIR_ENV = "PLX_AGY_HOOK_NOTES_DIR"
NOTE_MAX_AGE_SECONDS = 3 * 24 * 3600
PRE_BASH_GUARDS = ("tv-lock-guard.py", "outbound-guard.py", "watchlist-live-guard.py")
PRE_BASH_BUDGET_SECS = 18.0
POST_EDIT_TIMEOUT_SECS = 115.0
POST_BASH_TIMEOUT_SECS = 15.0
EDIT_TOOL_MAP = {"edit_file": "Edit", "write_file": "Write"}
_EXIT_FAIL_RE = re.compile(r"^Command exited with code ([1-9]\d*)\.\r?$", re.M)
_CMD_OUTPUT_RE = re.compile(r"(?:^|\r?\n)Command output:\r?\n")


def child_env(env=None, repo_root=REPO_ROOT):
    """Copy `env` (default `os.environ`) with `CLAUDE_PROJECT_DIR` defaulted to `repo_root`."""
    merged = dict(os.environ if env is None else env)
    if not merged.get("CLAUDE_PROJECT_DIR"):
        merged["CLAUDE_PROJECT_DIR"] = repo_root
    return merged


def notes_dir(env=None):
    src = os.environ if env is None else env
    explicit = (src.get(NOTES_DIR_ENV) or "").strip()
    if explicit:
        return explicit
    return os.path.join((src.get("TMPDIR") or "/tmp").strip() or "/tmp", "plxnative-agy-hook-notes")


def conv_key(conv_id):
    text = str(conv_id or "nosession")
    cleaned = "".join(c if c.isalnum() or c in "._-" else "_" for c in text)[:120]
    return cleaned or "nosession"


def queue_path(conv_id, env=None):
    return os.path.join(notes_dir(env), conv_key(conv_id) + ".jsonl")


def enqueue_note(conv_id, text, env=None):
    """Best-effort atomic JSONL append of one pending context note."""
    if not isinstance(text, str):
        return
    cleaned = text.strip()
    if not cleaned:
        return
    path = queue_path(conv_id, env)
    directory = os.path.dirname(path)
    line = (json.dumps({"text": cleaned}, ensure_ascii=False) + "\n").encode("utf-8")
    fd = None
    try:
        os.makedirs(directory, exist_ok=True)
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
        except OSError:
            pass
        view = memoryview(line)
        written = 0
        while written < len(view):
            written += os.write(fd, view[written:])
    except OSError:
        pass
    finally:
        if fd is not None:
            try:
                fcntl.flock(fd, fcntl.LOCK_UN)
            except OSError:
                pass
            try:
                os.close(fd)
            except OSError:
                pass


def _prune_old_notes(directory, now):
    cutoff = now - NOTE_MAX_AGE_SECONDS
    try:
        names = os.listdir(directory)
    except OSError:
        return
    for name in names:
        if not (name.endswith(".jsonl") or ".jsonl.draining." in name):
            continue
        candidate = os.path.join(directory, name)
        try:
            if os.path.isfile(candidate) and os.path.getmtime(candidate) < cutoff:
                os.unlink(candidate)
        except OSError:
            pass


def drain_notes(conv_id, env=None, now=None):
    """Return and clear pending notes for `conv_id` in order, deduplicated."""
    path = queue_path(conv_id, env)
    if not os.path.exists(path):
        return []
    tmp_path = f"{path}.draining.{os.getpid()}.{time.time_ns()}"
    try:
        os.replace(path, tmp_path)
    except FileNotFoundError:
        return []
    except OSError:
        return []

    notes = []
    seen = set()
    try:
        with open(tmp_path, "r", encoding="utf-8", errors="replace") as f:
            try:
                fcntl.flock(f.fileno(), fcntl.LOCK_EX)
            except OSError:
                pass
            try:
                for raw in f:
                    line = raw.strip()
                    if not line:
                        continue
                    try:
                        obj = json.loads(line)
                    except ValueError:
                        continue
                    text = obj.get("text") if isinstance(obj, dict) else None
                    if isinstance(text, str):
                        text = text.strip()
                        if text and text not in seen:
                            seen.add(text)
                            notes.append(text)
            finally:
                try:
                    fcntl.flock(f.fileno(), fcntl.LOCK_UN)
                except OSError:
                    pass
    except OSError:
        pass
    finally:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        _prune_old_notes(os.path.dirname(path), time.time() if now is None else now)
    return notes


def _scan_lines(handle, step_idx):
    for raw in handle:
        line = raw.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        if isinstance(obj, dict) and obj.get("step_index") == step_idx:
            return obj
    return None


def _find_entry(path, step_idx):
    try:
        size = os.path.getsize(path)
        offset = max(0, size - 65536)
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            if offset > 0:
                f.seek(offset)
                f.readline()
            entry = _scan_lines(f, step_idx)
            if entry is not None or offset == 0:
                return entry
            f.seek(0)
            return _scan_lines(f, step_idx)
    except OSError:
        return None


def read_step_content(transcript_path, step_idx):
    """Read `content` for `step_idx` from Antigravity's transcript (or `transcript_full.jsonl`)."""
    if (not isinstance(transcript_path, str) or not transcript_path
            or isinstance(step_idx, bool) or not isinstance(step_idx, int)
            or not os.path.isfile(transcript_path)):
        return None
    entry = _find_entry(transcript_path, step_idx)
    if not isinstance(entry, dict):
        return None
    truncated = entry.get("truncated_fields")
    if isinstance(truncated, list) and "content" in truncated:
        full_path = os.path.join(os.path.dirname(transcript_path), "transcript_full.jsonl")
        if os.path.isfile(full_path):
            full_entry = _find_entry(full_path, step_idx)
            if isinstance(full_entry, dict) and isinstance(full_entry.get("content"), str):
                return full_entry["content"]
    content = entry.get("content")
    return content if isinstance(content, str) else None


def command_failed(error, step_content):
    if isinstance(error, str) and error.strip():
        return True
    if isinstance(step_content, str):
        match = _CMD_OUTPUT_RE.search(step_content)
        header = step_content[:match.start()] if match else step_content
        if _EXIT_FAIL_RE.search(header):
            return True
    return False


def extract_command_output(step_content):
    if not isinstance(step_content, str):
        return ""
    match = _CMD_OUTPUT_RE.search(step_content)
    return step_content[match.end():] if match else step_content


def _run_hook(script_path, payload, timeout, env):
    try:
        return subprocess.run(
            [sys.executable, script_path],
            input=json.dumps(payload),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            env=env,
        )
    except (OSError, subprocess.SubprocessError):
        return None


def _resolved_cwd(payload, repo_root):
    cwd = payload.get("cwd")
    return cwd if isinstance(cwd, str) and cwd else repo_root


def handle_pre_bash(payload, env=None, hook_dir=HOOK_DIR, repo_root=REPO_ROOT):
    if not isinstance(payload, dict):
        return {"decision": "allow"}
    tc = payload.get("toolCall")
    if not isinstance(tc, dict) or tc.get("name") != "run_command":
        return {"decision": "allow"}
    args = tc.get("args")
    cmd = args.get("CommandLine") if isinstance(args, dict) else None
    if not isinstance(cmd, str) or not cmd.strip():
        return {"decision": "allow"}

    claude_payload = {
        "tool_name": "Bash",
        "tool_input": {"command": cmd},
        "cwd": _resolved_cwd(payload, repo_root),
        "session_id": payload.get("conversationId"),
    }
    sub_env = child_env(env, repo_root=repo_root)
    deadline = time.monotonic() + PRE_BASH_BUDGET_SECS
    for name in PRE_BASH_GUARDS:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        script_path = os.path.join(hook_dir, name)
        if not os.path.isfile(script_path):
            continue
        res = _run_hook(script_path, claude_payload, max(2.0, remaining), sub_env)
        if res is not None and res.returncode == 2:
            reason = (res.stderr or "").strip() or f"Blocked by {name}"
            return {"decision": "deny", "reason": reason}
    return {"decision": "allow"}


def handle_post_edit(payload, env=None, hook_dir=HOOK_DIR, repo_root=REPO_ROOT):
    if not isinstance(payload, dict):
        return {}
    err = payload.get("error")
    if isinstance(err, str) and err.strip():
        return {}
    tc = payload.get("toolCall")
    if not isinstance(tc, dict):
        return {}
    claude_tool = EDIT_TOOL_MAP.get(tc.get("name"))
    if not claude_tool:
        return {}
    args = tc.get("args")
    path = args.get("Path") if isinstance(args, dict) else None
    if not isinstance(path, str) or not path.strip().endswith(".rs"):
        return {}

    script_path = os.path.join(hook_dir, "release-config-check.py")
    if not os.path.isfile(script_path):
        return {}
    conv_id = payload.get("conversationId")
    claude_payload = {
        "tool_name": claude_tool,
        "tool_input": {"file_path": path.strip()},
        "cwd": _resolved_cwd(payload, repo_root),
        "session_id": conv_id,
    }
    res = _run_hook(script_path, claude_payload, POST_EDIT_TIMEOUT_SECS, child_env(env, repo_root=repo_root))
    if res is not None and res.returncode == 2:
        msg = (res.stderr or "").strip()
        if msg:
            enqueue_note(conv_id, msg, env=env)
    return {}


def _parse_hook_note(stdout_text, prefer_system=False):
    if not stdout_text or not stdout_text.strip():
        return None
    try:
        out = json.loads(stdout_text)
    except ValueError:
        return None
    if not isinstance(out, dict):
        return None
    hso = out.get("hookSpecificOutput")
    ctx = hso.get("additionalContext") if isinstance(hso, dict) else None
    sys_msg = out.get("systemMessage")
    note = (sys_msg or ctx) if prefer_system else (ctx or sys_msg)
    return note.strip() if isinstance(note, str) and note.strip() else None


def handle_post_bash(payload, env=None, hook_dir=HOOK_DIR, repo_root=REPO_ROOT):
    if not isinstance(payload, dict):
        return {}
    tc = payload.get("toolCall")
    if not isinstance(tc, dict) or tc.get("name") != "run_command":
        return {}
    args = tc.get("args")
    cmd = args.get("CommandLine") if isinstance(args, dict) else None
    if not isinstance(cmd, str):
        cmd = ""

    cwd = _resolved_cwd(payload, repo_root)
    conv_id = payload.get("conversationId")
    raw_error = payload.get("error")
    error_str = raw_error if isinstance(raw_error, str) else ""
    transcript_path = payload.get("transcriptPath")
    step_idx = payload.get("stepIdx")
    agent_id = payload.get("agentId")

    step_content = None
    if isinstance(transcript_path, str) and transcript_path and step_idx is not None:
        step_content = read_step_content(transcript_path, step_idx)

    failed = command_failed(error_str, step_content)
    sub_env = child_env(env, repo_root=repo_root)

    disk_script = os.path.join(hook_dir, "disk-low-notify.py")
    if os.path.isfile(disk_script):
        disk_payload = {
            "tool_name": "Bash",
            "tool_input": {"command": cmd},
            "cwd": cwd,
            "session_id": conv_id,
        }
        if agent_id:
            disk_payload["agent_id"] = agent_id
        if failed:
            disk_payload["hook_event_name"] = "PostToolUseFailure"
            disk_payload["error"] = "\n".join(x for x in (error_str.strip(), step_content or "") if x)
        else:
            disk_payload["hook_event_name"] = "PostToolUse"
            disk_payload["tool_response"] = {"stdout": ""}
        res = _run_hook(disk_script, disk_payload, POST_BASH_TIMEOUT_SECS, sub_env)
        if res is not None and res.returncode == 0:
            note = _parse_hook_note(res.stdout)
            if note:
                enqueue_note(conv_id, note, env=env)

    if "tv-lock.sh" in cmd and not failed and step_content:
        lock_script = os.path.join(hook_dir, "tv-lock-notify.py")
        if os.path.isfile(lock_script):
            lock_payload = {
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": cmd},
                "tool_response": {"stdout": extract_command_output(step_content)},
                "cwd": cwd,
                "session_id": conv_id,
            }
            if agent_id:
                lock_payload["agent_id"] = agent_id
            res = _run_hook(lock_script, lock_payload, POST_BASH_TIMEOUT_SECS, sub_env)
            if res is not None and res.returncode == 0:
                note = _parse_hook_note(res.stdout)
                if note:
                    enqueue_note(conv_id, note, env=env)

    return {}


def handle_drain(payload, env=None, now=None):
    conv_id = payload.get("conversationId") if isinstance(payload, dict) else None
    notes = drain_notes(conv_id, env=env, now=now)
    if not notes:
        return {}
    return {"injectSteps": [{"systemMessage": {"systemMessage": n}} for n in notes]}


def dispatch(mode, raw_stdin, env=None, hook_dir=HOOK_DIR, repo_root=REPO_ROOT):
    try:
        payload = json.loads(raw_stdin)
    except Exception:
        payload = None
    if mode == "pre-bash":
        return handle_pre_bash(payload, env=env, hook_dir=hook_dir, repo_root=repo_root)
    if mode == "post-edit":
        return handle_post_edit(payload, env=env, hook_dir=hook_dir, repo_root=repo_root)
    if mode == "post-bash":
        return handle_post_bash(payload, env=env, hook_dir=hook_dir, repo_root=repo_root)
    if mode == "drain":
        return handle_drain(payload, env=env)
    return {}


def main(argv=None):
    args = sys.argv[1:] if argv is None else argv
    mode = args[0] if args else ""
    try:
        raw = sys.stdin.buffer.read().decode("utf-8", "replace")
        out = dispatch(mode, raw)
    except Exception:
        out = {"decision": "allow"} if mode == "pre-bash" else {}
    sys.stdout.write(json.dumps(out, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())

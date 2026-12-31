#!/usr/bin/env python3
"""Verify every non-test Luna/LS2 call in the repo against webOS 26 ACG rules and `mkipk.STORE_ACG`.

Grounded in webOS 26 (11.2.0) `/usr/share/luna-service2/{allowed_groups.json,api-permissions.d/public.api.json,
api-permissions.d/default.permission.api.json}`:
  1. Every group declared in `mkipk.STORE_ACG` must be a `public` ACG group (never `partner`/`platform`).
  2. Every non-test `luna://` or `palm://` URI in Rust/C source must map to a declared `STORE_ACG` group,
     `default.permission`, the app's own `.storage` service, or be explicitly gated out of release/store builds.
  3. Every group in `STORE_ACG` must be justified by a live code call or a documented platform-library call
     (`libSDL2-2.0.so.0`), preventing over-requested unused permissions.
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import mkipk  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent

# Verified against webOS 26 (11.2.0) `/usr/share/luna-service2/allowed_groups.json` ("public").
WEBOS26_PUBLIC_GROUPS: frozenset[str] = frozenset({
    "activity.operation",
    "application.launcher",
    "application.query",
    "arc.query",
    "audio.operation",
    "audio.query",
    "ble.operation",
    "blegatt.operation",
    "blegatt.query",
    "camera.query",
    "contentminer.operation",
    "database.operation",
    "deviceinfo.query",
    "displaypanel.query",
    "drm.operation",
    "drm.query",
    "externalinput.query",
    "factory.query",
    "lunabus.query",
    "mediadatabase.operation",
    "mrcu.operation",
    "mrcu.query",
    "network.query",
    "privacy.operation",
    "securitykey.operation",
    "settings.query",
    "systemconfig.query",
    "systeminfo.query",
    "swinfo.query",
    "time.query",
    "tts.operation",
    "tts.query",
    "wifi.query",
})

# Verified against webOS 26 (11.2.0) `api-permissions.d/public.api.json`.
METHOD_TO_PUBLIC_GROUP: dict[str, str] = {
    "com.webos.applicationManager/launch": "application.launcher",
    "com.palm.db/del": "database.operation",
    "com.palm.db/get": "database.operation",
    "com.palm.db/put": "database.operation",
    "com.palm.db/putKind": "database.operation",
    "com.webos.service.sm/deviceid/getIDs": "deviceinfo.query",
    "com.webos.service.panelcontroller/getPanelResolution": "displaypanel.query",
    "com.webos.service.keymanager3": "securitykey.operation",
    "com.webos.service.keymanager3/abort": "securitykey.operation",
    "com.webos.service.keymanager3/begin": "securitykey.operation",
    "com.webos.service.keymanager3/finish": "securitykey.operation",
    "com.webos.service.keymanager3/generateKey": "securitykey.operation",
    "com.webos.service.keymanager3/removeKey": "securitykey.operation",
    "com.webos.settingsservice/getSystemSettings": "settings.query",
    "com.webos.service.config/getConfigs": "systemconfig.query",
}

# Verified against webOS 26 (11.2.0) `api-permissions.d/default.permission.api.json`.
DEFAULT_PERMISSION_METHODS: frozenset[str] = frozenset({
    "com.palm.keymanager/remove",
    "com.webos.notification/createToast",
    "com.webos.media/load",
    "com.webos.media/notifyForeground",
    "com.webos.media/pause",
    "com.webos.media/play",
    "com.webos.media/seek",
    "com.webos.media/selectTrack",
    "com.webos.media/setSubtitleEnable",
    "com.webos.media/setWindowId",
    "com.webos.media/subscribe",
    "com.webos.media/unload",
})

# Platform-library calls made inside our process under our role (LG `libSDL2-2.0.so.0`).
LIBRARY_REQUIRED_GROUPS: frozenset[str] = frozenset({
    "displaypanel.query",
})

# Dynamic URI templates handled by explicit rules:
# - `luna://{service}/wake` (own package `.storage` service)
# - `luna://com.webos.media/{method}` (validated against `DEFAULT_PERMISSION_METHODS`)
DYNAMIC_ALLOWED: frozenset[str] = frozenset({
    "{service}/wake",
    "com.webos.media/{method}",
})

DEV_ONLY_METHODS: frozenset[str] = frozenset({
    "com.webos.applicationManager/getForegroundAppInfo",
})

COMMUNITY_ONLY_METHODS: dict[str, str] = {
    "org.webosbrew.hbchannel.service/exec": '#[cfg(not(feature = "hosted-entry"))]\npub mod jail_repair;',
    "com.webos.service.audio/getSoundOutput": '#[cfg(not(feature = "hosted-entry"))]\npub mod sound_watch;',
    "com.webos.applicationManager/launchDefaultApp": '#[cfg(all(not(test), not(feature = "hosted-entry")))]\nfn launch_default_app() -> bool {',
}

LUNA_URI_RE = re.compile(r'"(?:luna|palm)://([^"]+)"')
TEST_MOD_RE = re.compile(r"^\s*#\[cfg\(\s*(?:test\s*\)|all\(\s*test\b)")
URI_METHOD_FN_RE = re.compile(r"pub\s+fn\s+method\s*\(\s*&self\s*\)\s*->\s*&'static\s+str\s*\{(.*?)\n\s*\}", re.S)
URI_METHOD_ARM_RE = re.compile(r"=>\s*\"([A-Za-z0-9_/-]+)\"")


def _strip_comments_from_line(line: str, in_block_comment: bool) -> tuple[str, bool]:
    """Strip C/Rust block and line comments from one line without eating strings."""
    s = line
    if in_block_comment:
        end = s.find("*/")
        if end == -1:
            return "", True
        s = s[end + 2:]
        in_block_comment = False
    while "/*" in s:
        start = s.find("/*")
        end = s.find("*/", start + 2)
        if end == -1:
            s = s[:start]
            in_block_comment = True
            break
        s = s[:start] + s[end + 2:]
    code: list[str] = []
    in_str = False
    j = 0
    while j < len(s):
        ch = s[j]
        if ch == '"' and (j == 0 or s[j - 1] != "\\"):
            in_str = not in_str
        if not in_str and s[j:j + 2] == "//":
            break
        code.append(ch)
        j += 1
    return "".join(code), in_block_comment


def _brace_delta(code_line: str) -> tuple[int, bool]:
    """Return (net_brace_delta, saw_open_brace) ignoring braces inside string/char literals."""
    delta = 0
    saw_open = False
    in_str = False
    j = 0
    while j < len(code_line):
        ch = code_line[j]
        if ch == '"' and (j == 0 or code_line[j - 1] != "\\"):
            in_str = not in_str
        elif not in_str:
            if ch == "{":
                delta += 1
                saw_open = True
            elif ch == "}":
                delta -= 1
        j += 1
    return delta, saw_open


def _strip_comments_and_tests(text: str) -> str:
    """Keep only non-test, non-comment source lines (skipping only each `#[cfg(test)] mod ...` block)."""
    out: list[str] = []
    in_block_comment = False
    skip_test_mod = False
    seen_open_brace = False
    brace_depth = 0
    lines = text.splitlines()
    for i, line in enumerate(lines):
        code, in_block_comment = _strip_comments_from_line(line, in_block_comment)
        if not skip_test_mod:
            if TEST_MOD_RE.match(line) and i + 1 < len(lines) and re.match(r"^\s*(?:pub\s+)?mod\s+", lines[i + 1]):
                skip_test_mod = True
                seen_open_brace = False
                brace_depth = 0
                continue
            out.append(code)
            continue

        # Inside a `#[cfg(test)] mod ...` declaration/body: skip only until it ends.
        delta, saw_open = _brace_delta(code)
        if not seen_open_brace:
            if saw_open:
                seen_open_brace = True
                brace_depth = delta
                if brace_depth <= 0:
                    skip_test_mod = False
            elif ";" in code:
                skip_test_mod = False
        else:
            brace_depth += delta
            if brace_depth <= 0:
                skip_test_mod = False
    return "\n".join(out)


def parse_uri_protocol_methods(text: str) -> list[str]:
    """Extract the `com.webos.media/<method>` names from `UriCall::method()`."""
    body = _strip_comments_and_tests(text)
    m = URI_METHOD_FN_RE.search(body)
    if not m:
        return []
    return URI_METHOD_ARM_RE.findall(m.group(1))


def scan_source_uris(root: Path) -> list[tuple[str, str]]:
    """Return sorted (relative_path, uri_without_scheme) pairs from non-test Rust/C sources."""
    hits: list[tuple[str, str]] = []
    for base in (root / "rust-modules", root / "src", root / "store"):
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("*")):
            if not path.is_file() or path.suffix not in {".rs", ".c", ".h"}:
                continue
            rel = path.relative_to(root).as_posix()
            if "/target" in rel or rel.endswith("_tests.rs") or "/tests/" in rel:
                continue
            body = _strip_comments_and_tests(path.read_text(encoding="utf-8", errors="ignore"))
            for m in LUNA_URI_RE.finditer(body):
                hits.append((rel, m.group(1)))
    return hits


def check_repo(root: Path = ROOT, store_acg: list[str] | None = None) -> list[str]:
    acg = list(mkipk.STORE_ACG if store_acg is None else store_acg)
    errors: list[str] = []

    if len(acg) != len(set(acg)):
        errors.append(f"STORE_ACG contains duplicate groups: {acg}")
    non_public = sorted(g for g in acg if g not in WEBOS26_PUBLIC_GROUPS)
    if non_public:
        errors.append(f"STORE_ACG contains non-public webOS 26 groups: {non_public}")
    missing_lib = sorted(g for g in LIBRARY_REQUIRED_GROUPS if g not in acg)
    if missing_lib:
        errors.append(f"STORE_ACG is missing required platform-library groups: {missing_lib}")

    used_groups: set[str] = set(LIBRARY_REQUIRED_GROUPS)
    uris = scan_source_uris(root)
    # Expand `luna://com.webos.media/{method}` from `play-uri/src/uri_protocol.rs` so every
    # dynamically dispatched media method is graded against the permission tables.
    uri_proto = root / "rust-modules/play-uri/src/uri_protocol.rs"
    if uri_proto.is_file():
        methods = parse_uri_protocol_methods(uri_proto.read_text(encoding="utf-8", errors="ignore"))
        if not methods:
            errors.append("rust-modules/play-uri/src/uri_protocol.rs: failed to parse UriCall::method() entries")
        else:
            for method in methods:
                uris.append(("rust-modules/play-uri/src/uri_protocol.rs", f"com.webos.media/{method}"))

    for rel, target in uris:
        if target in DYNAMIC_ALLOWED or target in DEFAULT_PERMISSION_METHODS:
            continue
        if target in METHOD_TO_PUBLIC_GROUP:
            grp = METHOD_TO_PUBLIC_GROUP[target]
            used_groups.add(grp)
            if grp not in acg:
                errors.append(f"{rel}: luna://{target} requires public ACG group {grp!r}, missing from STORE_ACG")
            continue
        if target in DEV_ONLY_METHODS:
            text = (root / rel).read_text(encoding="utf-8", errors="ignore")
            if 'feature = "devtriggers"' not in text:
                errors.append(f"{rel}: dev-only luna://{target} is not gated on devtriggers")
            continue
        if target in COMMUNITY_ONLY_METHODS:
            webos_rs = (root / "rust-modules/platform-webos/src/webos.rs").read_text(encoding="utf-8", errors="ignore")
            gate = COMMUNITY_ONLY_METHODS[target]
            if gate not in webos_rs:
                errors.append(f"{rel}: community-only luna://{target} is not gated out of hosted-entry/store builds")
            continue
        errors.append(f"{rel}: unmapped LS2 URI luna://{target} — classify it in ci/check-ls2-acg.py")

    unused = sorted(g for g in acg if g not in used_groups)
    if unused:
        errors.append(f"STORE_ACG declares unused groups (no code or library caller): {unused}")

    return errors


def main() -> int:
    errors = check_repo(ROOT)
    if errors:
        for e in errors:
            print(f"FAIL: {e}")
        return 1
    print(f"ok — LS2/ACG check passed ({len(mkipk.STORE_ACG)} public groups in STORE_ACG)")
    return 0


if __name__ == "__main__":
    sys.exit(main())

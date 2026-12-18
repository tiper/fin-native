#!/usr/bin/env python3
"""Static stable-release feed generator for `https://plyn.tv/releases/latest.json`.

Stdlib only; shells out only to `gh api` when fetching releases for `latest-json`.
Pure functions (`parse_stable_tag`, `parse_paginated_json`, `pick_latest_stable`,
`latest_json_payload`) are covered offline by `--selftest`.
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys

#: Strict stable release tag shape: `vX.Y.Z` with decimal parts and no leading zeros.
STABLE_TAG_RE = re.compile(r"^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")


def parse_stable_tag(tag: str) -> "tuple[int, int, int] | None":
    """Return `(major, minor, patch)` for a strict `vX.Y.Z` tag, else `None`."""
    m = STABLE_TAG_RE.fullmatch(tag)
    if m is None:
        return None
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)))


def parse_paginated_json(text: str) -> "list[dict]":
    """Parse `gh api --paginate` output across single-page, concatenated, or slurped arrays."""
    decoder = json.JSONDecoder()
    idx = 0
    n = len(text)
    items: list[dict] = []
    while idx < n:
        while idx < n and text[idx].isspace():
            idx += 1
        if idx >= n:
            break
        chunk, next_idx = decoder.raw_decode(text, idx)
        idx = next_idx
        if not isinstance(chunk, list):
            raise ValueError(f"expected JSON array chunk, got {type(chunk).__name__}")
        for elem in chunk:
            if isinstance(elem, list):
                for inner in elem:
                    if not isinstance(inner, dict):
                        raise ValueError(f"expected release object, got {type(inner).__name__}")
                    items.append(inner)
            elif isinstance(elem, dict):
                items.append(elem)
            else:
                raise ValueError(f"expected release object or page array, got {type(elem).__name__}")
    return items


def pick_latest_stable(releases: "list[dict]") -> "dict | None":
    """Select the highest published non-draft, non-prerelease `vX.Y.Z` by numeric triple.

    Deliberately avoids GitHub's `releases/latest` endpoint (ordered by publish date) so a
    maintenance-line patch published after a newer minor never replaces that newer minor.
    """
    candidates: list[tuple[tuple[int, int, int], dict]] = []
    for rel in releases:
        if rel.get("draft") or rel.get("prerelease"):
            continue
        triple = parse_stable_tag(rel.get("tag_name") or "")
        if triple is not None:
            candidates.append((triple, rel))
    if not candidates:
        return None
    return max(candidates, key=lambda item: item[0])[1]


def latest_json_payload(release: "dict | None") -> dict:
    """Build the schema v1 JSON object for `/releases/latest.json`."""
    if release is None:
        return {"schema": 1, "available": False}
    tag = release["tag_name"]
    return {
        "schema": 1,
        "channel": "stable",
        "version": tag[1:],
        "tag": tag,
        "published_at": release.get("published_at") or "",
        "release_url": release["html_url"],
    }


def cmd_latest_json(repo: str) -> int:
    """Print the schema v1 JSON payload for `repo`'s highest published stable release."""
    out = subprocess.run(
        ["gh", "api", f"repos/{repo}/releases?per_page=100", "--paginate"],
        stdout=subprocess.PIPE,
        text=True,
        check=True,
    ).stdout
    releases = parse_paginated_json(out)
    print(json.dumps(latest_json_payload(pick_latest_stable(releases))))
    return 0


# ---------------------------------------------------------------------------------------------
# --selftest — offline verification of the pure logic above.
# ---------------------------------------------------------------------------------------------


def _rel(tag: str, *, draft: bool = False, prerelease: bool = False, published_at: str = "2026-12-01T00:00:00Z") -> dict:
    return {
        "tag_name": tag,
        "draft": draft,
        "prerelease": prerelease,
        "published_at": published_at,
        "html_url": f"https://github.com/plyn-tv/plyn/releases/tag/{tag}",
    }


def _selftest() -> int:
    fails: list[str] = []

    def check(cond: bool, msg: str) -> None:
        print(f"  {'ok  ' if cond else 'FAIL'} — {msg}")
        if not cond:
            fails.append(msg)

    # 1. Older-line patch published later must not beat newer minor.
    picked = pick_latest_stable([
        _rel("v0.11.0", published_at="2026-11-01T00:00:00Z"),
        _rel("v0.10.2", published_at="2026-12-15T00:00:00Z"),
    ])
    check(picked is not None and picked["tag_name"] == "v0.11.0",
          "older-line patch published later never overrides newer minor")

    # 2. Prereleases (RC tags or stable-shaped prerelease flag) are ignored.
    picked = pick_latest_stable([
        _rel("v0.11.0"),
        _rel("v0.12.0-rc.1", prerelease=True),
        _rel("v0.12.0", prerelease=True),
    ])
    check(picked is not None and picked["tag_name"] == "v0.11.0",
          "prereleases are ignored")

    # 3. Drafts are ignored.
    picked = pick_latest_stable([
        _rel("v0.11.0"),
        _rel("v0.13.0", draft=True),
    ])
    check(picked is not None and picked["tag_name"] == "v0.11.0",
          "drafts are ignored")

    # 4. Malformed tags are ignored.
    picked = pick_latest_stable([
        _rel("v0.10.0"),
        _rel("v0.12.0-nightly-20261215"),
        _rel("nightly/v0.12.0-nightly-20261215"),
        _rel("0.12.0"),
        _rel("v0.012.0"),
        _rel("v0.12"),
    ])
    check(picked is not None and picked["tag_name"] == "v0.10.0",
          "malformed, nightly, unprefixed, leading-zero, and two-part tags are ignored")

    # 5. Numeric semver comparison (v0.10.0 > v0.9.9, not lexicographical).
    picked = pick_latest_stable([
        _rel("v0.9.9"),
        _rel("v0.10.0"),
        _rel("v0.2.0"),
    ])
    check(picked is not None and picked["tag_name"] == "v0.10.0",
          "numeric triple ordering beats lexicographical ordering")

    # 6. Empty or all-filtered releases -> available: false.
    check(pick_latest_stable([]) is None, "empty release list returns None")
    check(pick_latest_stable([_rel("v0.12.0", draft=True), _rel("v0.12.0-rc.1", prerelease=True)]) is None,
          "all-filtered releases return None")
    check(latest_json_payload(None) == {"schema": 1, "available": False},
          "None payload matches schema v1 unavailable object")

    # 7. Payload shape for an available release.
    payload = latest_json_payload(_rel("v0.11.0", published_at="2026-12-10T12:34:56Z"))
    check(payload == {
        "schema": 1,
        "channel": "stable",
        "version": "0.11.0",
        "tag": "v0.11.0",
        "published_at": "2026-12-10T12:34:56Z",
        "release_url": "https://github.com/plyn-tv/plyn/releases/tag/v0.11.0",
    }, "available release payload carries exact schema v1 fields")

    # 8. parse_paginated_json handles empty, single-page, concatenated multi-page, and slurped arrays.
    check(parse_paginated_json("   \n ") == [], "parse_paginated_json handles empty input")
    check(len(parse_paginated_json(json.dumps([_rel("v0.10.0")]))) == 1,
          "parse_paginated_json handles single array")
    concat = json.dumps([_rel("v0.10.0")]) + "\n" + json.dumps([_rel("v0.11.0")])
    parsed_concat = parse_paginated_json(concat)
    check([r["tag_name"] for r in parsed_concat] == ["v0.10.0", "v0.11.0"],
          "parse_paginated_json handles concatenated gh api --paginate arrays")
    slurped = json.dumps([[_rel("v0.9.9")], [_rel("v0.10.0")]])
    parsed_slurped = parse_paginated_json(slurped)
    check([r["tag_name"] for r in parsed_slurped] == ["v0.9.9", "v0.10.0"],
          "parse_paginated_json flattens slurped page arrays")

    return 1 if fails else 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Generate static /releases/latest.json from published GitHub releases.")
    sub = ap.add_subparsers(dest="cmd")

    p_latest = sub.add_parser("latest-json")
    p_latest.add_argument("--repo", required=True)

    ap.add_argument("--selftest", action="store_true")

    args = ap.parse_args()

    if args.selftest:
        print("== ci/release_latest.py ==")
        return _selftest()

    if args.cmd == "latest-json":
        return cmd_latest_json(args.repo)

    ap.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())

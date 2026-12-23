#!/usr/bin/env python3
"""Render one of docs/{install-and-verify,troubleshooting,nightly-builds,samsung-nightly,formats-and-audio}.md
into a standalone HTML page for plyn.tv, wrapped in the site's own header/footer and styled with site/styles.css.

Used by `.github/workflows/pages.yml` ("Stage _site") and locally:

    python3 tools/render-doc-page.py docs/install-and-verify.md > /tmp/x.html
    python3 tools/render-doc-page.py --selftest

Dependency: markdown-it-py, pinned in tools/requirements-docs.txt.
    pip install -r tools/requirements-docs.txt

Markdown -> HTML uses the "gfm-like" preset (tables, strikethrough, autolink literals — but
linkify is disabled: neither doc leans on bare-URL autolinking, and turning it on needs the
separate, unpinned linkify-it-py dependency for no benefit here). Fenced code blocks are core
CommonMark and need no preset.

Heading ids replicate GitHub's own slugger — lowercase, drop everything that isn't a word
character, hyphen or space, then turn each REMAINING space into its own hyphen (a run of spaces
becomes a run of hyphens, not one hyphen: that is what pins the algorithm down, verified against
two anchors — docs/install-and-verify.md's "## Important: Developer Mode expires" is linked from
README.md as "#important-developer-mode-expires", and PlxNative's version of that guide had an
"### Option A — install PlxNative directly" linked internally as
"#option-a--install-plxnative-directly", double hyphen and all, where the em dash used to be).

Link rewriting: The guides in PAGES are the only docs
rendered as site pages (see PAGES below), so a relative link from one to another becomes a site path,
fragment kept. Every other repo-relative link — a link to README.md, to a sibling doc that isn't
rendered (native-video-sandbox.md), to an image — becomes an absolute GitHub blob URL, since
nothing else under docs/ is staged into _site/. Absolute http(s) links and bare `#fragment`
in-page anchors are left alone.

Declarative pipeline diagrams: a doc may wrap a GitHub-readable Markdown fallback table in
`<!-- pipeline:<id>:start --> ... <!-- pipeline:<id>:end -->`. When rendering for plyn.tv, those
blocks are replaced with escaped pure-HTML/CSS diagrams generated from the sibling
`<stem>.pipeline.json` file.
"""

from __future__ import annotations

import html
import json
import re
import sys
from pathlib import Path
from urllib.parse import urlsplit

try:
    from markdown_it import MarkdownIt
    from markdown_it.token import Token
except ImportError:  # pragma: no cover - operator-facing message, not exercised by tests
    sys.exit(
        "render-doc-page.py needs markdown-it-py.\n"
        "    pip install -r tools/requirements-docs.txt"
    )

REPO = "plyn-tv/plyn"
GITHUB_BLOB = f"https://github.com/{REPO}/blob/main"
SITE_ORIGIN = "https://plyn.tv"

# Same card every other page reuses for link previews (site/media/og-card.jpg, staged to
# _site/media/og-card.jpg by pages.yml); these docs have no screenshot of their own.
OG_IMAGE = f"{SITE_ORIGIN}/media/og-card.jpg"
OG_IMAGE_ALT = "Płyń home screen on an LG TV, next to the headline: Plex that feels fast on LG TVs."

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent

# The only docs rendered as site pages. Adding another page means adding it here.
PAGES = {
    "samsung-nightly.md": {
        "route": "/nightly/samsung/",
        "title": "Płyń for Samsung TVs: SUPER ALPHA Nightly",
        "name": "Samsung nightly",
        "description": "Install the Płyń Tizen nightly with Apps2Samsung and capture a log.",
    },
    "install-and-verify.md": {
        "route": "/install/",
        "title": "Install Plex on LG webOS TV: Unofficial Płyń App (formerly PlxNative), No Root",
        # Short, sensible label for the breadcrumb rich result (not derived from the SEO
        # title above by splitting on " — ": that title no longer ends in "Płyń").
        "name": "Install",
        "description": (
            "How to get Plex on an LG webOS TV: step-by-step guide to installing Płyń (formerly PlxNative), an unofficial "
            "third-party Plex client, with Developer Mode or Homebrew Channel. No root required."
        ),
    },
    "troubleshooting.md": {
        "route": "/troubleshooting/",
        "title": "Plex on LG webOS Not Working? Unofficial Płyń Troubleshooting",
        "name": "Troubleshooting",
        "description": (
            "Fixes for common problems with Płyń (formerly PlxNative), an unofficial Plex client for LG webOS TVs: the app tile doing nothing, "
            "an expired Developer Mode session, sign-in, and playback failures."
        ),
    },
    "nightly-builds.md": {
        "route": "/nightly/",
        "title": "Płyń Nightly Builds: Install and Update with Homebrew Channel",
        "name": "Nightly builds",
        "description": (
            "Try the newest Płyń build from main on an LG webOS TV: add the nightly repository to Homebrew Channel, "
            "install Plyn Nightly beside the regular app, and get each new build as an update."
        ),
    },
    "formats-and-audio.md": {
        "route": "/formats/",
        "title": "Formats & Audio on LG webOS TVs: Płyń Direct Play, Dolby Vision & eARC",
        "name": "Formats & audio",
        "description": (
            "How Płyń routes audio, video, Dolby Vision, subtitles, and receiver passthrough "
            "(DTS 5.1 core and High-bitrate eARC for TrueHD Atmos and DTS-HD MA) on LG webOS TVs."
        ),
        "wide": True,
        "copy_buttons": True,
    },
}

_PIPELINE_BLOCK = re.compile(
    r"<!--\s*pipeline:([a-z0-9_]+):start\s*-->.*?<!--\s*pipeline:\1:end\s*-->",
    re.DOTALL,
)
_NOWRAP_TOKENS = re.compile(
    r"\b(?:E-AC-3|AC-3|DTS-HD MA|DTS-HD|48/44\.1 kHz|192 kHz|48 kHz|30 Mbps|os error 2|2 ch|8 ch|webOS\s+\d+(?:\.\d+)*(?:–\d+(?:\.\d+)*|\+)?)(?![\w.+])"
)
_ALLOWED_NODE_CLS = {"", "tv", "pms", "app", "pt", "warn", "neutral"}
_ALLOWED_PILL_CLS = {"auto", "force", "dts", "hbr", "dv", "exp"}
_ALLOWED_CAP_CLS = {"noroot", "root", "hw", "muted"}


_INLINE_CODE = re.compile(r"`([^`]+)`")


def _esc(text: str) -> str:
    return _NOWRAP_TOKENS.sub(r'<span class="pipe-nw">\g<0></span>', html.escape(text))


def _esc_rich(text: str) -> str:
    out: list[str] = []
    pos = 0
    for m in _INLINE_CODE.finditer(text):
        out.append(_esc(text[pos:m.start()]))
        out.append(f"<code>{html.escape(m.group(1))}</code>")
        pos = m.end()
    out.append(_esc(text[pos:]))
    return "".join(out)


def _render_caps(caps: list[list[str]]) -> str:
    if not caps:
        return ""
    parts = []
    for label, kind in caps:
        if kind not in _ALLOWED_CAP_CLS:
            raise ValueError(f"unknown capability badge kind: {kind!r}")
        parts.append(f'<span class="pipe-cap pipe-cap--{kind}">{_esc(label)}</span>')
    return '<div class="pipe-cap-row">' + "".join(parts) + "</div>"


def _render_pills(pills: list[list[str]]) -> str:
    parts = []
    for label, kind in pills:
        if kind not in _ALLOWED_PILL_CLS:
            raise ValueError(f"unknown setting pill kind: {kind!r}")
        parts.append(f'<span class="pipe-pill pipe-pill--{kind}">{_esc(label)}</span>')
    return "".join(parts)


def _node_cls(tone: str) -> str:
    if tone not in _ALLOWED_NODE_CLS:
        raise ValueError(f"unknown node tone: {tone!r}")
    return f" pipe-node--{tone}" if tone and tone != "neutral" else ""


def _render_node(title: str, sub: str = "", tone: str = "", *, arrow: bool = False, extra_cls: str = "", caps_html: str = "") -> str:
    cls = "pipe-node" + _node_cls(tone) + (" pipe-has-arrow" if arrow else "") + (f" {extra_cls}" if extra_cls else "")
    inner = f'<div class="pipe-t">{_esc(title)}</div>'
    if sub:
        inner += f'<div class="pipe-s">{_esc(sub)}</div>'
    if caps_html:
        inner += caps_html
    return f'<div class="{cls}">{inner}</div>'


def _render_legend(include_passthrough: bool = False) -> str:
    items = [
        ("tv", "TV hardware decodes"),
        ("pms", "Plex server converts"),
        ("app", "Płyń decodes or draws"),
    ]
    if include_passthrough:
        items.append(("pt", "Receiver passthrough / DV"))
    items.append(("warn", "Not played"))
    swatches = "".join(
        f'<span class="pipe-legend-item"><span class="pipe-swatch pipe-swatch--{k}" aria-hidden="true"></span>{_esc(lbl)}</span>'
        for k, lbl in items
    )
    caps = (
        '<span class="pipe-legend-sep" aria-hidden="true"></span>'
        '<span class="pipe-legend-item"><span class="pipe-cap pipe-cap--noroot">No root / Dev Mode</span></span>'
        '<span class="pipe-legend-item"><span class="pipe-cap pipe-cap--hw">TV hardware</span></span>'
        '<span class="pipe-legend-item"><span class="pipe-cap pipe-cap--root">Root required</span></span>'
    )
    return f'<div class="pipe-legend" aria-label="Diagram color key">{swatches}{caps}</div>'


def _render_audio_pipeline(spec_id: str, spec: dict) -> str:
    headers = spec["headers"]
    rows = spec["rows"]
    sound_out = spec.get("sound_out", [])
    notes = spec.get("notes", [])
    is_pt = spec_id == "audio_passthrough"

    normal_count = sum(1 for r in rows if "warn_span" not in r)

    # Desktop 7-column grid
    grid_parts = [f'<div class="pipe-col-hdr">{_esc(h)}</div>' for h in headers]
    placed_sound_out = False
    for row in rows:
        in_title, in_sub = row["in"]
        caps_html = _render_caps(row.get("caps", []))
        pills_html = _render_pills(row["pills"])

        grid_parts.append(_render_node(in_title, in_sub, caps_html=caps_html))
        grid_parts.append(f'<div class="pipe-setting pipe-has-arrow">{pills_html}</div>')

        if "warn_span" in row:
            grid_parts.append(
                f'<div class="pipe-node pipe-node--warn pipe-warn-span">'
                f'<div class="pipe-t">{_esc(row["warn_span"])}</div>'
                f"</div>"
            )
            continue

        pms_t, pms_s, pms_c = row["pms"]
        app_t, app_s, app_c = row["app"]
        sent_t, sent_s = row["sent"]
        tv_t, tv_s, tv_c = row["tv"]
        grid_parts.append(_render_node(pms_t, pms_s, pms_c, arrow=True))
        grid_parts.append(_render_node(app_t, app_s, app_c, arrow=True))
        grid_parts.append(_render_node(sent_t, sent_s, "pt" if is_pt else "", arrow=True))
        grid_parts.append(_render_node(tv_t, tv_s, tv_c, arrow=True))

        if not placed_sound_out and sound_out:
            so_cls = "pipe-sound-out pipe-sound-out--avr" if is_pt else "pipe-sound-out"
            so_blocks = "".join(
                f'<div><h4>{_esc(b["heading"])}</h4><p>{_esc(b["body"])}</p></div>'
                for b in sound_out
            )
            grid_parts.append(
                f'<div class="{so_cls}" style="grid-row: 2 / span {normal_count};">{so_blocks}</div>'
            )
            placed_sound_out = True

    desktop_html = (
        '<div class="pipe-wrap pipe-desktop">'
        '<div class="pipe-grid-7">'
        + "".join(grid_parts)
        + "</div></div>"
    )

    # Mobile full-detail cards (same order, zero dropped steps)
    mob_cards = []
    for row in rows:
        in_title, in_sub = row["in"]
        caps_html = _render_caps(row.get("caps", []))
        pills_html = _render_pills(row["pills"])
        head = (
            '<div class="pipe-mcard-head">'
            f'<div><div class="pipe-t">{_esc(in_title)}</div>'
            + (f'<div class="pipe-s">{_esc(in_sub)}</div>' if in_sub else "")
            + caps_html
            + f'</div><div class="pipe-mcard-pills">{pills_html}</div>'
            + "</div>"
        )
        if "warn_span" in row:
            body = f'<div class="pipe-mstep pipe-mstep--warn pipe-mstep--span">{_esc(row["warn_span"])}</div>'
        else:
            steps = [
                (headers[2], row["pms"][0], row["pms"][1], row["pms"][2]),
                (headers[3], row["app"][0], row["app"][1], row["app"][2]),
                (headers[4], row["sent"][0], row["sent"][1], "pt" if is_pt else ""),
                (headers[5], row["tv"][0], row["tv"][1], row["tv"][2]),
            ]
            step_rows = []
            for lbl, val, sub, tone in steps:
                tone_cls = f" pipe-mstep--{tone}" if tone and tone != "neutral" else ""
                sub_html = f' <span class="pipe-mstep-sub">({_esc(sub)})</span>' if sub else ""
                step_rows.append(
                    f'<div class="pipe-mstep{tone_cls}">'
                    f'<span class="pipe-mstep-lbl">{_esc(lbl)}</span>'
                    f'<span class="pipe-mstep-val">{_esc(val)}{sub_html}</span>'
                    f"</div>"
                )
            body = '<div class="pipe-msteps">' + "".join(step_rows) + "</div>"
        mob_cards.append(f'<div class="pipe-mcard">{head}{body}</div>')

    if sound_out:
        so_cls = "pipe-sound-out pipe-sound-out--avr pipe-sound-out--mobile" if is_pt else "pipe-sound-out pipe-sound-out--mobile"
        so_blocks = "".join(
            f'<div><h4>{_esc(b["heading"])}</h4><p>{_esc(b["body"])}</p></div>'
            for b in sound_out
        )
        mob_cards.append(f'<div class="{so_cls}">{so_blocks}</div>')

    mobile_html = '<div class="pipe-mobile">' + "".join(mob_cards) + "</div>"

    notes_html = ""
    if notes:
        items = "".join(
            f'<div class="pipe-note-card"><strong>{_esc(n["label"])}:</strong> {_esc_rich(n["text"])}</div>'
            for n in notes
        )
        notes_html = f'<div class="pipe-notes">{items}</div>'

    legend_html = _render_legend(include_passthrough=True) if spec_id == "audio_standard" else ""
    return f'<div class="doc-wide pipe-section">{legend_html}{desktop_html}{mobile_html}{notes_html}</div>'


def _render_five_col_pipeline(spec: dict) -> str:
    headers = spec["headers"]
    rows = spec["rows"]

    grid_parts = [f'<div class="pipe-col-hdr">{_esc(h)}</div>' for h in headers]
    mob_cards = []
    for row in rows:
        in_title, in_sub = row["in"]
        caps_html = _render_caps(row.get("caps", []))
        pills_html = _render_pills(row["pills"])
        pms_t, pms_s, pms_c = row["pms"]
        app_t, app_s, app_c = row["app"]
        out_t, out_s, out_c = row["out"]

        grid_parts.append(_render_node(in_title, in_sub, caps_html=caps_html))
        grid_parts.append(f'<div class="pipe-setting pipe-has-arrow">{pills_html}</div>')
        grid_parts.append(_render_node(pms_t, pms_s, pms_c, arrow=True))
        grid_parts.append(_render_node(app_t, app_s, app_c, arrow=True))
        grid_parts.append(_render_node(out_t, out_s, out_c))

        head = (
            '<div class="pipe-mcard-head">'
            f'<div><div class="pipe-t">{_esc(in_title)}</div>'
            + (f'<div class="pipe-s">{_esc(in_sub)}</div>' if in_sub else "")
            + caps_html
            + f'</div><div class="pipe-mcard-pills">{pills_html}</div>'
            + "</div>"
        )
        steps = [
            (headers[2], pms_t, pms_s, pms_c),
            (headers[3], app_t, app_s, app_c),
            (headers[4], out_t, out_s, out_c),
        ]
        step_rows = []
        for lbl, val, sub, tone in steps:
            tone_cls = f" pipe-mstep--{tone}" if tone and tone != "neutral" else ""
            sub_html = f' <span class="pipe-mstep-sub">({_esc(sub)})</span>' if sub else ""
            step_rows.append(
                f'<div class="pipe-mstep{tone_cls}">'
                f'<span class="pipe-mstep-lbl">{_esc(lbl)}</span>'
                f'<span class="pipe-mstep-val">{_esc(val)}{sub_html}</span>'
                f"</div>"
            )
        mob_cards.append(f'<div class="pipe-mcard">{head}<div class="pipe-msteps">{"".join(step_rows)}</div></div>')

    notes = spec.get("notes", [])
    notes_html = ""
    if notes:
        items = "".join(
            f'<div class="pipe-note-card"><strong>{_esc(n["label"])}:</strong> {_esc_rich(n["text"])}</div>'
            for n in notes
        )
        notes_html = f'<div class="pipe-notes">{items}</div>'

    desktop_html = '<div class="pipe-wrap pipe-desktop"><div class="pipe-grid-5">' + "".join(grid_parts) + "</div></div>"
    mobile_html = '<div class="pipe-mobile">' + "".join(mob_cards) + "</div>"
    return f'<div class="doc-wide pipe-section">{desktop_html}{mobile_html}{notes_html}</div>'


def _render_leaf(leaf: dict) -> str:
    tone = leaf.get("cls", "")
    if tone not in _ALLOWED_NODE_CLS:
        raise ValueError(f"unknown tree leaf tone: {tone!r}")
    tone_cls = f" pipe-tree-leaf--{tone}" if tone and tone != "neutral" else ""
    return f'<div class="pipe-tree-leaf{tone_cls}"><strong>{_esc(leaf["strong"])}:</strong> {_esc(leaf["text"])}</div>'


def _render_fallback_trees(trees: list[dict]) -> str:
    cards = []
    for tree in trees:
        root_cls = tree.get("root_cls", "warn")
        if root_cls not in _ALLOWED_NODE_CLS:
            raise ValueError(f"unknown tree root tone: {root_cls!r}")
        root_tone = f" pipe-tree-root--{root_cls}" if root_cls and root_cls != "neutral" else ""
        pill_html = ""
        if "root_pill" in tree:
            pill_html = _render_pills([tree["root_pill"]]) + " "
        root_html = (
            f'<div class="pipe-tree-root{root_tone}">'
            f'<div class="pipe-t">{pill_html}{_esc(tree["root_title"])}</div>'
            + (f'<div class="pipe-s">{_esc(tree["root_sub"])}</div>' if tree.get("root_sub") else "")
            + "</div>"
        )

        branch_items = []
        for branch in tree["branches"]:
            if "leaf" in branch:
                branch_items.append(f'<li class="pipe-tree-branch">{_render_leaf(branch["leaf"])}</li>')
            else:
                bpill = _render_pills([branch["pill"]]) if "pill" in branch else ""
                cond_html = f'<div class="pipe-tree-cond">{bpill}<span>{_esc(branch["cond"])}</span></div>'
                child_items = "".join(
                    f'<li class="pipe-tree-branch">{_render_leaf(ch)}</li>'
                    for ch in branch["children"]
                )
                branch_items.append(
                    f'<li class="pipe-tree-branch">{cond_html}<ul class="pipe-tree-children">{child_items}</ul></li>'
                )

        note_html = ""
        if tree.get("note_text"):
            note_html = (
                f'<div class="pipe-tree-note"><strong>{_esc(tree.get("note_strong", "Note:"))}</strong> '
                f'{_esc(tree["note_text"])}</div>'
            )

        cards.append(
            f'<div class="pipe-tree-card">{root_html}'
            f'<ul class="pipe-tree-children">{"".join(branch_items)}</ul>'
            f"{note_html}</div>"
        )
    return '<div class="doc-wide pipe-section"><div class="pipe-tree-grid">' + "".join(cards) + "</div></div>"


def render_pipeline_block(spec_id: str, spec_data: dict) -> str:
    if spec_id not in spec_data:
        raise ValueError(f"pipeline spec {spec_id!r} not found in pipeline JSON")
    entry = spec_data[spec_id]
    if spec_id in ("audio_standard", "audio_passthrough"):
        return _render_audio_pipeline(spec_id, entry)
    if spec_id == "audio_fallbacks":
        return _render_fallback_trees(entry)
    return _render_five_col_pipeline(entry)


def _add_copy_buttons(body: str) -> str:
    return re.sub(
        r"(<pre><code\b[^>]*>.*?</code></pre>)",
        r'<div class="doc-code-wrap"><div class="doc-code-bar"><span class="doc-code-label">Shell</span><button class="doc-copy-btn" type="button" aria-label="Copy code">Copy</button></div>\1</div>',
        body,
        flags=re.DOTALL,
    )


COPY_SCRIPT = """    <script>
      document.addEventListener("click", function (e) {
        var btn = e.target.closest(".doc-copy-btn");
        if (!btn) return;
        var wrap = btn.closest(".doc-code-wrap");
        var code = wrap && wrap.querySelector("pre code");
        if (!code) return;
        var text = code.textContent || "";
        function done() {
          btn.textContent = "Copied";
          btn.classList.add("is-copied");
          clearTimeout(btn._t);
          btn._t = setTimeout(function () {
            btn.textContent = "Copy";
            btn.classList.remove("is-copied");
          }, 1600);
        }
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(text).then(done, function () {});
        } else {
          var ta = document.createElement("textarea");
          ta.value = text;
          ta.style.position = "fixed";
          ta.style.opacity = "0";
          document.body.appendChild(ta);
          ta.select();
          var ok = false;
          try {
            ok = document.execCommand("copy");
          } catch (_) {}
          document.body.removeChild(ta);
          if (ok) done();
        }
      });
    </script>
"""


def github_slug(text: str) -> str:
    """GitHub's heading-anchor algorithm: lowercase, strip anything that isn't a word
    character, hyphen or space, then map each remaining space to a hyphen one-for-one."""
    text = text.lower()
    text = re.sub(r"[^\w\- ]", "", text, flags=re.UNICODE)
    return text.replace(" ", "-")


def assign_heading_ids(tokens: list[Token]) -> tuple[str | None, list[tuple[int, str, str]]]:
    """Walk the top-level token stream, giving every heading_open token a GitHub-compatible
    `id`, deduplicated the same way GitHub does (a repeat gets -1, -2, ...). Returns the id
    assigned to the first heading (the page's own <h1>), or None if there isn't one, plus every
    heading as (level, id, text) in document order — the level-2 ones are how the HowTo JSON-LD
    below finds install-and-verify.md's numbered steps without hard-coding their text twice."""
    seen: dict[str, int] = {}
    first_id: str | None = None
    headings: list[tuple[int, str, str]] = []
    for i, tok in enumerate(tokens):
        if tok.type != "heading_open":
            continue
        inline = tokens[i + 1]
        assert inline.type == "inline"
        base = github_slug(inline.content)
        count = seen.get(base, 0)
        seen[base] = count + 1
        slug = base if count == 0 else f"{base}-{count}"
        tok.attrSet("id", slug)
        if first_id is None:
            first_id = slug
        headings.append((int(tok.tag[1:]), slug, inline.content))
    return first_id, headings


def resolve_repo_path(doc_dir: Path, href_path: str) -> str:
    """Resolve a link's path component against the rendered doc's own directory (both
    posix-style, both relative to the repo root) and return the repo-relative result."""
    combined = (doc_dir / href_path) if href_path else doc_dir
    # normalize "docs/../README.md" -> "README.md" without touching the filesystem
    parts: list[str] = []
    for part in combined.as_posix().split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            if parts:
                parts.pop()
            continue
        parts.append(part)
    return "/".join(parts)


def rewrite_href(href: str, doc_dir: Path) -> str:
    href = href.strip()
    if not href or href.startswith("#"):
        return href
    scheme = urlsplit(href).scheme
    if scheme in ("http", "https", "mailto", "tel"):
        return href
    path, _, frag = href.partition("#")
    repo_path = resolve_repo_path(doc_dir, path)
    basename = repo_path.rsplit("/", 1)[-1]
    page = PAGES.get(basename)
    if page is not None and repo_path == f"docs/{basename}":
        target = page["route"]
    else:
        target = f"{GITHUB_BLOB}/{repo_path}"
    return f"{target}#{frag}" if frag else target


def rewrite_links(tokens: list[Token], doc_dir: Path) -> None:
    """Rewrite href/src attributes on link_open and image tokens, recursing into inline
    token children (that's where markdown-it actually puts them)."""
    for tok in tokens:
        if tok.type in ("link_open", "image"):
            href = tok.attrGet("href" if tok.type == "link_open" else "src")
            if href is not None:
                tok.attrSet(
                    "href" if tok.type == "link_open" else "src",
                    rewrite_href(href, doc_dir),
                )
        if tok.children:
            rewrite_links(tok.children, doc_dir)


def render_markdown(
    doc_path: Path,
    doc_repo_rel: str,
    *,
    copy_buttons: bool = False,
) -> tuple[str, str | None, list[tuple[int, str, str]]]:
    # "gfm-like" for GFM tables + fenced code; linkify off (neither doc needs bare-URL
    # autolinking, and it would pull in the separate linkify-it-py dependency); raw HTML
    # off (nothing in these docs needs it, and it should stay that way without review).
    md = MarkdownIt("gfm-like", {"html": False}).disable("linkify")
    src = doc_path.read_text(encoding="utf-8")

    replacements: list[tuple[str, str]] = []
    if _PIPELINE_BLOCK.search(src):
        spec_path = doc_path.with_suffix(".pipeline.json")
        if not spec_path.is_file():
            sys.exit(f"render-doc-page.py: {doc_path.name} uses pipeline markers but {spec_path.name} is missing")
        spec_data = json.loads(spec_path.read_text(encoding="utf-8"))

        def _stash_pipeline(match: re.Match[str]) -> str:
            spec_id = match.group(1)
            token = f"PLYNPIPELINEPLACEHOLDER{len(replacements)}END"
            replacements.append((f"<p>{token}</p>", render_pipeline_block(spec_id, spec_data)))
            return f"\n\n{token}\n\n"

        src = _PIPELINE_BLOCK.sub(_stash_pipeline, src)

    tokens = md.parse(src)
    doc_dir = Path(doc_repo_rel).parent
    rewrite_links(tokens, doc_dir)
    first_heading_id, headings = assign_heading_ids(tokens)
    body = md.renderer.render(tokens, md.options, {})
    # Table wrapper for horizontal scroll on narrow viewports — plain string
    # substitution is safe here because we render our own docs, not arbitrary input.
    body = body.replace("<table>", '<div class="doc-table-wrap">\n<table>').replace(
        "</table>", "</table>\n</div>"
    )
    if copy_buttons:
        body = _add_copy_buttons(body)
    for placeholder, html_block in replacements:
        if placeholder not in body:
            sys.exit(f"render-doc-page.py: failed to substitute pipeline placeholder {placeholder}")
        body = body.replace(placeholder, html_block, 1)
    return body, first_heading_id, headings


PAGE_TEMPLATE = """<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <meta name="description" content="{description}" />
    <meta name="robots" content="index,follow,max-image-preview:large" />
    <title>{title}</title>
    <link rel="canonical" href="{canonical}" />
    <link rel="icon" type="image/png" sizes="32x32" href="{root}icons/favicon-32.png" />
    <link rel="icon" type="image/png" sizes="48x48" href="{root}icons/favicon-48.png" />
    <link rel="apple-touch-icon" sizes="180x180" href="{root}icons/apple-touch-icon.png" />
    <meta name="theme-color" content="#202022" />
    <meta property="og:type" content="article" />
    <meta property="og:site_name" content="Płyń" />
    <meta property="og:url" content="{canonical}" />
    <meta property="og:title" content="{title}" />
    <meta property="og:description" content="{description}" />
    <meta property="og:image" content="{og_image}" />
    <meta property="og:image:type" content="image/jpeg" />
    <meta property="og:image:width" content="1200" />
    <meta property="og:image:height" content="630" />
    <meta property="og:image:alt" content="{og_image_alt}" />
    <meta property="og:locale" content="en_US" />
    <meta name="twitter:card" content="summary_large_image" />
    <meta name="twitter:title" content="{title}" />
    <meta name="twitter:description" content="{description}" />
    <meta name="twitter:image" content="{og_image}" />
    <meta name="twitter:image:alt" content="{og_image_alt}" />
    <link rel="stylesheet" href="{root}styles.css" />
    <script type="application/ld+json">
{schema_json}
    </script>
    <script type="application/ld+json">
{breadcrumb_json}
    </script>
  </head>
  <body>
    <div class="page-shell">
      <div class="ambient-ground" aria-hidden="true"></div>
      <main class="page-root">
        <header class="site-header">
          <div class="header-bar">
            <a class="brand" href="{root}" aria-label="Back to Płyń">
              <span class="brand-mark"><img src="{root}icons/brand-mark.png" alt="" width="22" height="22" /></span>
              <span class="brand-name"><span class="back-arrow" aria-hidden="true">&larr;</span> Płyń</span>
            </a>
            <nav class="site-nav" aria-label="Primary navigation">
              <a href="{root}#features">Features</a>
              <a href="{root}#approach">Approach</a>
              <a href="{root}#faq">FAQ</a>
            </nav>
            <div class="header-actions">
              <a class="header-github" href="https://github.com/plyn-tv/plyn" aria-label="Płyń on GitHub">
                <svg class="gh-icon" viewBox="0 0 24 24" width="21" height="21" fill="currentColor" aria-hidden="true"><path d="M12 1.5a10.5 10.5 0 0 0-3.32 20.46c.53.1.72-.23.72-.5v-1.76c-2.92.64-3.54-1.4-3.54-1.4-.48-1.22-1.17-1.55-1.17-1.55-.95-.65.07-.64.07-.64 1.06.08 1.61 1.09 1.61 1.09.94 1.6 2.46 1.14 3.06.87.1-.68.37-1.14.67-1.4-2.33-.27-4.78-1.17-4.78-5.2 0-1.15.41-2.09 1.08-2.83-.11-.27-.47-1.34.1-2.79 0 0 .88-.28 2.88 1.08a9.98 9.98 0 0 1 5.24 0c2-1.36 2.88-1.08 2.88-1.08.57 1.45.21 2.52.1 2.79.67.74 1.08 1.68 1.08 2.83 0 4.04-2.46 4.93-4.8 5.19.38.33.72.97.72 1.96v2.9c0 .28.19.62.73.51A10.5 10.5 0 0 0 12 1.5Z"></path></svg>
              </a>
              <a class="header-kofi" href="https://ko-fi.com/0xbeb" aria-label="Support the project on Ko-fi" title="Support the project on Ko-fi">
                <svg class="kofi-icon" viewBox="-1 0 242 194" width="25" height="20" fill="currentColor" aria-hidden="true"><mask id="kofi-cut" maskUnits="userSpaceOnUse" x="-1" y="0" width="242" height="194"><rect x="-1" y="0" width="242" height="194" fill="white"></rect><path d="M15.1975 67.7674C15.1975 37.5285 33.3866 21.164 54.7559 18.4334C70.8987 16.387 90.906 16.1589 114.544 16.1589C151.372 16.1589 160.919 16.6151 174.559 17.9772C206.617 21.1576 225.255 40.937 225.255 69.3577V72.9941C225.255 99.3687 205.932 120.966 179.786 123.234C177.74 130.058 174.559 136.874 170.238 143.698C160.235 159.156 140.228 178.707 103.4 178.707H96.1264C66.1155 178.707 42.9277 165.751 29.0595 142.107C16.7814 121.422 15.1912 98.4563 15.1912 67.7674" fill="black"></path><path d="M32.2469 67.9899C32.2469 97.3168 34.0654 116.184 43.6127 133.689C54.5225 153.924 74.3018 161.653 96.8117 161.653H103.857C133.411 161.653 147.736 147.329 155.693 134.829C159.558 128.462 162.966 121.417 164.784 112.547L166.147 106.864H174.332C192.521 106.864 208.208 92.09 208.208 73.2166V69.8082C208.208 48.6669 195.024 37.5228 172.058 34.7987C159.102 33.6646 151.372 33.2084 114.538 33.2084C89.7602 33.2084 72.0272 33.4364 58.6152 35.4828C39.7483 38.2134 32.2407 48.8951 32.2407 67.9899" fill="white"></path><path d="M166.158 83.6801C166.158 86.4107 168.204 88.4572 171.841 88.4572C183.435 88.4572 189.802 81.8619 189.802 70.9523C189.802 60.0427 183.435 53.2195 171.841 53.2195C168.204 53.2195 166.158 55.2657 166.158 57.9963V83.6866V83.6801Z" fill="black"></path><path d="M54.5321 82.3198C54.5321 95.732 62.0332 107.326 71.5807 116.424C77.9478 122.562 87.9515 128.93 94.7685 133.022C96.8147 134.157 98.8611 134.841 101.136 134.841C103.866 134.841 106.134 134.157 107.959 133.022C114.782 128.93 124.779 122.562 130.919 116.424C140.694 107.332 148.195 95.7383 148.195 82.3198C148.195 67.7673 137.286 54.8115 121.599 54.8115C112.28 54.8115 105.912 59.5882 101.136 66.1772C96.8147 59.582 90.2259 54.8115 80.9001 54.8115C64.9855 54.8115 54.5256 67.7673 54.5256 82.3198" fill="black"></path></mask><path d="M96.1344 193.911C61.1312 193.911 32.6597 178.256 15.9721 149.829C1.19788 124.912 -0.00585938 97.9229 -0.00585938 67.7662C-0.00585938 49.8876 5.37293 34.3215 15.5413 22.7466C24.8861 12.1157 38.1271 5.22907 52.8317 3.35378C70.2858 1.14271 91.9848 0.958984 114.545 0.958984C151.259 0.958984 161.63 1.4088 176.075 2.85328C195.29 4.76026 211.458 11.932 222.824 23.5955C234.368 35.4428 240.469 51.2624 240.469 69.3627V72.9994C240.469 103.885 219.821 129.733 191.046 136.759C188.898 141.827 186.237 146.871 183.089 151.837L183.006 151.964C172.869 167.632 149.042 193.918 103.401 193.918H96.1281L96.1344 193.911Z" mask="url(#kofi-cut)"></path></svg>
              </a>
              <a class="header-cta" href="{root}#install">Install</a>
            </div>
          </div>
        </header>

        <section class="{doc_page_class}"{aria_labelledby}>
          <div class="doc-body">
{body}
          </div>
        </section>

        <footer class="site-footer credits-footer">
          <p class="footer-meta">
            <span>Płyń (formerly PlxNative) is an independent, unofficial client for Plex Media Server.</span>
            <span class="sep" aria-hidden="true">&middot;</span>
            <span><a href="{edit_url}">Edit this page on GitHub</a></span>
          </p>
        </footer>
      </main>
    </div>
{extra_script}  </body>
</html>
"""


def breadcrumb_json(page: dict, canonical: str) -> str:
    """Home -> this page, for the rich-result breadcrumb trail. `name` is the page's own
    short label (PAGES[...]["name"]), not derived from the longer SEO `title`."""
    name = page["name"]
    data = {
        "@context": "https://schema.org",
        "@type": "BreadcrumbList",
        "itemListElement": [
            {"@type": "ListItem", "position": 1, "name": "Home", "item": f"{SITE_ORIGIN}/"},
            {"@type": "ListItem", "position": 2, "name": name, "item": canonical},
        ],
    }
    return json.dumps(data, indent=2)


_STEP_HEADING = re.compile(r"^\d+\.\s*(.+)$")


def article_json(basename: str, page: dict, canonical: str, headings: list[tuple[int, str, str]]) -> str:
    """TechArticle for most docs; install-and-verify.md really is a numbered walkthrough (its
    own top-level headings are "1. ...", "2. ..."), so it gets HowTo with those as steps instead
    — Google's own guidance is HowTo only for content that is actually sequential steps."""
    name = page["title"]
    steps = [
        {"@type": "HowToStep", "name": m.group(1), "url": f"{canonical}#{slug}"}
        for level, slug, text in headings
        if level == 2
        for m in [_STEP_HEADING.match(text)]
        if m
    ]
    if basename == "install-and-verify.md" and steps:
        data = {
            "@context": "https://schema.org",
            "@type": "HowTo",
            "name": name,
            "description": page["description"],
            "url": canonical,
            "image": OG_IMAGE,
            "step": steps,
        }
    else:
        data = {
            "@context": "https://schema.org",
            "@type": "TechArticle",
            "headline": name,
            "description": page["description"],
            "url": canonical,
            "mainEntityOfPage": canonical,
            "image": OG_IMAGE,
            "author": {"@type": "Person", "name": "Gleb Linnik"},
        }
    return json.dumps(data, indent=2)


def render_page(md_path: str) -> str:
    doc_path = Path(md_path).resolve()
    doc_repo_rel = doc_path.relative_to(REPO_ROOT).as_posix()
    basename = doc_path.name
    page = PAGES.get(basename)
    if page is None:
        sys.exit(
            f"render-doc-page.py doesn't know how to render {basename!r}. "
            f"Add it to PAGES in {Path(__file__).name} first (route, title, description)."
        )

    copy_buttons = bool(page.get("copy_buttons", False))
    body, first_heading_id, headings = render_markdown(
        doc_path,
        doc_repo_rel,
        copy_buttons=copy_buttons,
    )
    aria_labelledby = f' aria-labelledby="{first_heading_id}"' if first_heading_id else ""
    canonical = f"{SITE_ORIGIN}{page['route']}"
    doc_page_class = "doc-page doc-page--wide" if page.get("wide") else "doc-page"
    extra_script = COPY_SCRIPT if (copy_buttons and "doc-copy-btn" in body) else ""

    return PAGE_TEMPLATE.format(
        description=html.escape(page["description"], quote=True),
        title=html.escape(page["title"]),
        canonical=canonical,
        root="/",
        og_image=OG_IMAGE,
        og_image_alt=html.escape(OG_IMAGE_ALT, quote=True),
        schema_json=article_json(basename, page, canonical, headings),
        breadcrumb_json=breadcrumb_json(page, canonical),
        doc_page_class=doc_page_class,
        aria_labelledby=aria_labelledby,
        body=body.rstrip("\n"),
        edit_url=f"{GITHUB_BLOB}/{doc_repo_rel}",
        extra_script=extra_script,
    )


def _selftest() -> int:
    # 1. Existing non-wide page stays narrow and emits no copy script.
    install_html = render_page(str(REPO_ROOT / "docs/install-and-verify.md"))
    assert '<section class="doc-page" ' in install_html, "install page must remain narrow"
    assert "doc-copy-btn" not in install_html, "install page must not emit copy buttons"
    assert "<script>\n" not in install_html, "install page must not emit inline copy script"

    # 2. Formats & audio renders all declarative pipelines, mobile cards, trees, copy button, and rewrites links.
    fmt_html = render_page(str(REPO_ROOT / "docs/formats-and-audio.md"))
    assert '<section class="doc-page doc-page--wide" ' in fmt_html
    assert "PLYNPIPELINEPLACEHOLDER" not in fmt_html
    assert "<!-- pipeline:" not in fmt_html
    assert fmt_html.count('class="pipe-grid-7"') == 2, "expected 2 seven-column audio grids"
    assert fmt_html.count('class="pipe-grid-5"') == 4, "expected 4 five-column video/DV/sub/engine grids"
    assert fmt_html.count('class="pipe-tree-grid"') == 1, "expected 1 branching fallback tree grid"
    assert 'class="pipe-pill pipe-pill--exp"' in fmt_html
    assert "<code>uri: original declined (&lt;reason&gt;)</code>" in fmt_html
    assert "&amp;lt;reason&amp;gt;" not in fmt_html
    assert ">DTS 5.1 core<" in fmt_html and ">High-bitrate eARC<" in fmt_html
    assert '<span class="pipe-nw">webOS 5.5.0</span>' in fmt_html
    assert '<span class="pipe-nw">webOS 10.3+</span>' in fmt_html
    assert 'class="pipe-mobile"' in fmt_html and 'class="pipe-sound-out pipe-sound-out--mobile"' in fmt_html
    assert 'class="doc-copy-btn"' in fmt_html and 'execCommand("copy")' in fmt_html
    assert 'href="/troubleshooting/#audio-is-slow-deep-or-drifting-out-of-sync-on-a-soundbar"' in fmt_html
    assert f'href="{GITHUB_BLOB}/docs/playback-routing.md"' in fmt_html
    assert f'href="{GITHUB_BLOB}/docs/dolby-vision.md"' in fmt_html

    # 3. Escaping and validation of pipeline spec entries.
    evil = {
        "video_codecs": {
            "headers": ["A", "B", "C", "D", "E"],
            "rows": [
                {
                    "in": ["<script>x</script>", "sub"],
                    "caps": [["<b>cap</b>", "noroot"]],
                    "pills": [["Auto", "auto"]],
                    "pms": ["a & b", "", ""],
                    "app": ["c", "", "app"],
                    "out": ["d", "", "tv"],
                }
            ],
            "notes": [{"label": "Note", "text": "check `<tag>` and <raw>"}],
        }
    }
    rendered = render_pipeline_block("video_codecs", evil)
    assert "<script>x</script>" not in rendered and "&lt;script&gt;x&lt;/script&gt;" in rendered
    assert "<b>cap</b>" not in rendered and "&lt;b&gt;cap&lt;/b&gt;" in rendered
    assert "<code>&lt;tag&gt;</code>" in rendered and "&amp;lt;tag&amp;gt;" not in rendered
    assert "&lt;raw&gt;" in rendered and "<raw>" not in rendered

    try:
        render_pipeline_block("missing_id", evil)
    except ValueError:
        pass
    else:
        raise AssertionError("missing pipeline ID must raise ValueError")

    print("render-doc-page.py selftest: OK")
    return 0


def main(argv: list[str]) -> int:
    if len(argv) == 2 and argv[1] == "--selftest":
        return _selftest()
    if len(argv) != 2:
        print(f"usage: {argv[0]} [--selftest | docs/<file>.md]", file=sys.stderr)
        return 2
    sys.stdout.write(render_page(argv[1]))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

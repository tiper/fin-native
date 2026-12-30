#!/usr/bin/env python3
"""Every face the text chain opens is shipped, staged and bundled wherever the others are.

`rust-modules/gfx/src/text.rs` names the faces it opens out of the app directory (`appfont*.ttf`).
Each list below copies files into some install or bundle by name, so a face added to the chain but
not to one of them is missing exactly there: on the television (the .ipk payload, and the package
gate that grades it; the Tizen .tpk payload), in a simulator bundle, in the GPL source bundle, or in the inputs that decide
when a documentation still is stale. A missing face draws no error; its script just becomes boxes.
"""
import importlib.util
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FACE = r"appfont[\w-]*\.ttf"

WEBOS_ONLY_PKG_FILES = {"appinfo.json", "icon.png", "largeIcon.png", "splash.png"}
# THIRD-PARTY-NOTICES.md §2.8: "2.7 Public CA root certificates: does not apply. `le-roots.pem` is not staged."
TIZEN_OMITTED_PKG_FILES = {"le-roots.pem"}


def chain_faces():
    return set(re.findall(r'"(' + FACE + r')"', (ROOT / "rust-modules/gfx/src/text.rs").read_text()))


def block(path, start, end):
    """The text of `path` from the first match of `start` up to the next match of `end`."""
    text = (ROOT / path).read_text()
    m = re.search(start, text, re.M)
    if not m:
        raise AssertionError(f"{path}: no {start!r}")
    e = re.compile(end, re.M).search(text, m.end())
    return text[m.start():e.start() if e else len(text)]


def make_print(target, flavor="stable"):
    out = subprocess.run(
        ["make", "-s", target, f"FLAVOR={flavor}", "LAB="],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout
    return out.split()


def stable_pkg_app_files():
    generated = {
        "pkg/plxnative",
        "pkg/libass-plx.so.0",
        "pkg/libgstdovifel.so",
        *make_print("print-sentry-handler", "stable"),
        *make_print("print-ffmpeg-staged", "stable"),
    }
    names = set()
    for path in make_print("print-app-files", "stable"):
        if path in generated or not path.startswith("pkg/"):
            continue
        parts = Path(path).parts
        if len(parts) != 2:
            raise AssertionError(f"APP_FILES pkg/ entry must be top-level for flat copy: {path}")
        names.add(parts[1])
    return names


def load_module(name, rel_path):
    path = ROOT / rel_path
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    added = str(path.parent)
    restore = added not in sys.path
    if restore:
        sys.path.insert(0, added)
    try:
        spec.loader.exec_module(module)
    finally:
        if restore and added in sys.path:
            sys.path.remove(added)
    return module


# (what it is, file, where its list starts, where it ends)
LISTS = [
    ("the .ipk payload (Makefile APP_FILES)", "Makefile", r"^APP_FILES = ", r"^\s*$"),
    ("the package gate's expected payload", "ci/check-package.py", r"^expected = \{", r"^\}"),
    ("the package gate's font licence check", "ci/check-package.py", r'^for f in \("pkg/appfont', r":$"),
    ("the macOS simulator bundle", "ci/mkmacapp.py", r"^BUNDLE_PKG_FILES = \(", r"^\)"),
    ("the Windows/WSL simulator staging", "tools/sim.ps1", r"for file in appfont", r"; do$"),
    ("the GPL source bundle's pkg/ files", "ci/source_bundle.py", r"^PKG_FILES = \{", r"\}"),
    ("the documentation stills' inputs", "tools/site_stills.py", r"^TREE_PATHS = \(", r"^\)"),
    ("the Tizen package payload (tizen/package.py PAYLOAD)", "tizen/package.py", r"^PAYLOAD = \(", r"^\)"),
]


class ShippedFaces(unittest.TestCase):
    def test_the_chain_is_read(self):
        self.assertIn("appfont-cjk.ttf", chain_faces())

    def test_every_list_names_every_face_the_chain_opens(self):
        faces = chain_faces()
        for what, path, start, end in LISTS:
            with self.subTest(what):
                listed = set(re.findall(FACE, block(path, start, end)))
                self.assertEqual(sorted(faces - listed), [], f"{what} ({path}) lacks these faces")


class ShippedPkgAssets(unittest.TestCase):
    """Every runtime `pkg/` asset in `APP_FILES` must reach the GPL source bundle and every target packager."""

    def test_rust_declared_bundled_assets_are_in_makefile_app_files(self):
        runtime_assets = stable_pkg_app_files() - WEBOS_ONLY_PKG_FILES
        rtm = load_module("_shipped_pkg_rust_test_modules", "ci/rust_test_modules.py")
        plex_req = load_module("_shipped_pkg_check_plex_requests", "ci/check-plex-requests.py")

        def prod_tokens(path):
            return plex_req.without_test_items(rtm.lex(path.read_text(errors="replace")))

        ts_tokens = prod_tokens(ROOT / "rust-modules/media/src/player/text_style.rs")
        bundled_fonts = set()
        for i in range(len(ts_tokens) - 6):
            if ts_tokens[i:i + 6] == [
                ("code", "FaceFiles"), ("code", ":"), ("code", ":"),
                ("code", "Bundled"), ("code", "("), ("code", "&"),
            ] and ts_tokens[i + 6] == ("code", "["):
                j = i + 7
                while j < len(ts_tokens) and ts_tokens[j] != ("code", "]"):
                    if ts_tokens[j][0] == "string":
                        bundled_fonts.add(ts_tokens[j][1])
                    j += 1
        self.assertIn("subfont-arimo-bold.ttf", bundled_fonts)
        self.assertEqual(sorted(bundled_fonts - runtime_assets), [], "FaceFiles::Bundled face missing from APP_FILES")

        bundled_scenes = set()
        for folder, dirs, files in os.walk(ROOT / "rust-modules"):
            dirs[:] = [d for d in dirs if not d.startswith("target") and d != "tests"]
            for name in files:
                if not name.endswith(".rs") or name == "tests.rs" or name.endswith("_tests.rs"):
                    continue
                path = Path(folder, name)
                if "/plx/bundled/" not in path.read_text(errors="replace"):
                    continue
                for kind, value in prod_tokens(path):
                    if kind == "string":
                        m = re.fullmatch(r"/plx/bundled/([a-z0-9-]+\.(?:jpg|png))", value)
                        if m:
                            bundled_scenes.add(m.group(1))
        self.assertTrue(
            {"subscene-day.jpg", "subscene-night.jpg", "subscene-dusk.jpg"} <= bundled_scenes,
            f"expected subtitle scenes in rust-modules/, saw {sorted(bundled_scenes)}",
        )
        self.assertEqual(sorted(bundled_scenes - runtime_assets), [], "/plx/bundled/ picture missing from APP_FILES")

        net_tokens = prod_tokens(ROOT / "rust-modules/net/src/net.rs")
        roots_files = [
            net_tokens[i + 5][1]
            for i in range(len(net_tokens) - 5)
            if net_tokens[i:i + 5] == [
                ("code", "ROOTS_FILE"), ("code", ":"), ("code", "&"), ("code", "str"), ("code", "="),
            ] and net_tokens[i + 5][0] == "string"
        ]
        self.assertEqual(len(roots_files), 1, roots_files)
        self.assertIn(roots_files[0], runtime_assets)

    def test_every_packager_and_source_bundle_carries_every_shipped_pkg_asset(self):
        all_pkg = stable_pkg_app_files()
        runtime = all_pkg - WEBOS_ONLY_PKG_FILES

        with self.subTest("ci/source_bundle.py"):
            source_bundle = load_module("_shipped_pkg_source_bundle", "ci/source_bundle.py")
            self.assertEqual(
                sorted(all_pkg - source_bundle.PKG_FILES), [],
                "ci/source_bundle.py PKG_FILES lacks APP_FILES entries",
            )

        with self.subTest("ci/check-package.py"):
            expected_quoted = set(re.findall(r'"([^"]+)"', block("ci/check-package.py", r"^expected = \{", r"^\}")))
            self.assertEqual(
                sorted(all_pkg - expected_quoted), [],
                "ci/check-package.py expected payload lacks APP_FILES entries",
            )

        with self.subTest("tizen/package.py"):
            tizen_pkg = load_module("_shipped_pkg_tizen_package", "tizen/package.py")
            staged_res = {
                Path(src).name for src, dst in tizen_pkg.PAYLOAD
                if src.startswith("pkg/") and dst.startswith("res/")
            }
            expected_tizen = runtime - TIZEN_OMITTED_PKG_FILES
            self.assertEqual(
                sorted(expected_tizen - staged_res), [],
                "tizen/package.py PAYLOAD lacks runtime pkg/ assets",
            )
            self.assertEqual(sorted(TIZEN_OMITTED_PKG_FILES & staged_res), [])
            for name in sorted(expected_tizen):
                self.assertIn(f"res/{name}", tizen_pkg.REQUIRED_IN_TPK)

        with self.subTest("ci/mkmacapp.py"):
            mkmacapp = load_module("_shipped_pkg_mkmacapp", "ci/mkmacapp.py")
            self.assertEqual(
                sorted(runtime - set(mkmacapp.BUNDLE_PKG_FILES)), [],
                "ci/mkmacapp.py BUNDLE_PKG_FILES lacks runtime pkg/ assets",
            )

        with self.subTest("tools/sim.ps1"):
            sim_block = block("tools/sim.ps1", r"for file in appfont", r"; do$")
            sim_tokens = set(sim_block.removeprefix("for file in").removesuffix("; do").split())
            self.assertEqual(
                sorted(runtime - sim_tokens), [],
                "tools/sim.ps1 asset loop lacks runtime pkg/ assets",
            )

        with self.subTest("tools/hud_bundle.py"):
            hud_bundle = load_module("_shipped_pkg_hud_bundle", "tools/hud_bundle.py")
            missing_hud = sorted(name for name in runtime if not hud_bundle.include_pkg_file(f"pkg/{name}"))
            self.assertEqual(missing_hud, [], "tools/hud_bundle.py lacks runtime pkg/ assets")
            for excluded in sorted(WEBOS_ONLY_PKG_FILES | {"lab.json", "auth.json", "telemetry.local.json"}):
                self.assertFalse(hud_bundle.include_pkg_file(f"pkg/{excluded}"), excluded)


if __name__ == "__main__":
    unittest.main()

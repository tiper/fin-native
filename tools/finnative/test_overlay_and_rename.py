#!/usr/bin/env python3
"""Unit tests for locale-overlay.py and rename-fork-paths.py on fixture trees in a temporary directory."""
import contextlib
import importlib.util
import io
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, HERE / file)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


lo = load('locale_overlay', 'locale-overlay.py')
rn = load('rename_fork_paths', 'rename-fork-paths.py')
CFG = json.loads((HERE / 'locale-overlay.json').read_text(encoding='utf-8'))


def put(root, rel, text):
    p = Path(root) / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text if isinstance(text, str) else json.dumps(text, indent=2, ensure_ascii=False) + '\n', encoding='utf-8')


def quiet(fn, *a):
    with contextlib.redirect_stdout(io.StringIO()):
        return fn(*a)


def en(value, desc='d'):
    return {'value': value, 'description': desc}


class LocaleOverlay(unittest.TestCase):
    def tree(self, langs=('en', 'de')):
        d = tempfile.mkdtemp()
        put(d, 'locales/languages.json', [{'tag': t} for t in langs])
        return d

    def test_missing_brand_string_is_derived_per_language(self):
        d = self.tree()
        put(d, 'locales/en/a.json', {'a.k': en('Made for a newer PlxNative'), 'a.plain': en('No brand')})
        put(d, 'locales/de/a.json', {'a.k': 'Für ein neueres PlxNative', 'a.plain': 'Keine Marke'})
        self.assertEqual(quiet(lo.run, lo.Repo(d), CFG, None, False, 0), 1)  # derivable, nothing written
        self.assertEqual(quiet(lo.run, lo.Repo(d), CFG, None, True, 0), 0)
        self.assertEqual(json.loads((Path(d) / 'locales-finnative/en/a.json').read_text())['a.k']['value'], 'Made for a newer FinNative')
        self.assertEqual(json.loads((Path(d) / 'locales-finnative/de/a.json').read_text()), {'a.k': 'Für ein neueres FinNative'})
        self.assertEqual(quiet(lo.run, lo.Repo(d), CFG, None, False, 0), 0)  # now clean

    def test_dead_entry_is_deleted_and_empty_file_removed(self):
        d = self.tree(('en',))
        put(d, 'locales/en/a.json', {'a.k': en('Same')})
        put(d, 'locales-finnative/en/a.json', {'a.k': en('Same', 'mine')})
        self.assertEqual(quiet(lo.run, lo.Repo(d), CFG, None, True, 0), 0)
        self.assertFalse((Path(d) / 'locales-finnative/en/a.json').exists())

    def test_new_language_gets_brand_swaps_and_a_human_list(self):
        d = self.tree(('en', 'hr'))
        put(d, 'locales/en/a.json', {'a.b': en('PlxNative here'), 'a.h': en('Sign in to Plex')})
        put(d, 'locales/hr/a.json', {'a.b': 'PlxNative ovdje', 'a.h': 'Prijava na Plex'})
        put(d, 'locales-finnative/en/a.json', {'a.b': en('FinNative here'), 'a.h': en('Sign in to Jellyfin')})
        self.assertEqual(quiet(lo.run, lo.Repo(d), CFG, None, True, 0), 3)  # a.h stays for a human
        self.assertEqual(json.loads((Path(d) / 'locales-finnative/hr/a.json').read_text()), {'a.b': 'FinNative ovdje'})
        # with --server-swap the plain swap is derived as well
        d2 = self.tree(('en', 'hr'))
        for rel in ('locales/en/a.json', 'locales/hr/a.json', 'locales-finnative/en/a.json'):
            put(d2, rel, (Path(d) / rel).read_text())
        self.assertEqual(quiet(lo.run, lo.Repo(d2), CFG, None, True, 0, True), 0)
        self.assertEqual(json.loads((Path(d2) / 'locales-finnative/hr/a.json').read_text())['a.h'], 'Prijava na Jellyfin')

    def test_new_language_never_brand_swaps_a_hand_worded_entry(self):
        d = self.tree(('en', 'hr'))
        put(d, 'locales/en/a.json', {'a.about': en('PlxNative by its author')})
        put(d, 'locales/hr/a.json', {'a.about': 'PlxNative od autora'})
        put(d, 'locales-finnative/en/a.json', {'a.about': en('FinNative, built on PlxNative by its author')})
        self.assertEqual(quiet(lo.run, lo.Repo(d), CFG, None, True, 0), 3)
        self.assertFalse((Path(d) / 'locales-finnative/hr/a.json').exists())
        self.assertEqual(quiet(lo.run, lo.Repo(d), CFG, None, True, 0), 3)  # still for a human on the next run

    def test_existing_language_never_brand_swaps_a_hand_worded_entry(self):
        d = self.tree()
        put(d, 'locales/en/a.json', {'a.about': en('PlxNative by its author')})
        put(d, 'locales/de/a.json', {'a.about': 'PlxNative von seinem Autor'})
        put(d, 'locales-finnative/en/a.json', {'a.about': en('FinNative, built on PlxNative by its author')})
        put(d, 'locales-finnative/de/a.json', {'a.other': 'x'})
        self.assertEqual(quiet(lo.run, lo.Repo(d), CFG, None, True, 0), 3)
        self.assertNotIn('a.about', json.loads((Path(d) / 'locales-finnative/de/a.json').read_text()))

    def test_fork_only_key_missing_in_a_language_is_for_a_human(self):
        d = self.tree()
        put(d, 'locales/en/a.json', {})
        put(d, 'locales/de/a.json', {})
        put(d, 'locales-finnative/en/a.json', {'a.only': en('Only here')})
        self.assertEqual(quiet(lo.run, lo.Repo(d), CFG, None, True, 0), 3)

    def test_plural_strings_are_swapped_form_by_form(self):
        self.assertEqual(lo.swap({'one': 'PlxNative a', 'other': 'PlxNative b'}, [('PlxNative', 'FinNative')]),
                         {'one': 'FinNative a', 'other': 'FinNative b'})


class RenameForkPaths(unittest.TestCase):
    def test_rewrites_the_listed_files_and_names_the_leftovers(self):
        d = tempfile.mkdtemp()
        put(d, 'ci/module-layers.ini', '[base]\n[os]\n')
        put(d, 'rust-modules/jellyfin/Cargo.toml', 'plx_platform = { path = "../platform", features = ["x"] }\n')
        put(d, 'rust-modules/jellyfin/src/lib.rs', 'use plx_platform::tv;\n//! uses `base`, `platform`, `net`\nlet plx_platformer = 1;\n')
        put(d, 'rust-modules/new.rs', 'plx_platform::x\n')
        put(d, 'rust-modules/Cargo.lock', 'name = "plx_platform"\n')
        put(d, 'tools/finnative/fork-owned.json', {'owned': ['rust-modules/jellyfin'], 'edited_upstream': [], 'ignore_leftovers': ['rust-modules/Cargo.lock']})
        subprocess.run(['git', '-C', d, 'init', '-q'], check=True)
        subprocess.run(['git', '-C', d, 'add', '-A'], check=True)
        argv = ['--repo', d, '--data', f'{d}/tools/finnative/fork-owned.json', '--crate', 'plx_platform=plx_os', '--module', 'platform=os', '--layer', 'platform=os']
        self.assertEqual(quiet(rn.main, argv + ['--dry-run']), 3)  # new.rs is outside the list
        self.assertIn('plx_platform = {', (Path(d) / 'rust-modules/jellyfin/Cargo.toml').read_text())  # dry run wrote nothing
        self.assertEqual(quiet(rn.main, argv), 3)
        self.assertEqual((Path(d) / 'rust-modules/jellyfin/Cargo.toml').read_text(), 'plx_os = { path = "../os", features = ["x"] }\n')
        lib = (Path(d) / 'rust-modules/jellyfin/src/lib.rs').read_text()
        self.assertEqual(lib, 'use plx_os::tv;\n//! uses `base`, `os`, `net`\nlet plx_platformer = 1;\n')  # whole words only
        self.assertIn('plx_platform', (Path(d) / 'rust-modules/new.rs').read_text())  # the leftover is not rewritten


if __name__ == '__main__':
    unittest.main()

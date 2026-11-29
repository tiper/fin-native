#!/usr/bin/env python3
"""Unit tests for merge-ci-files.py's reapply steps, on fixture files in a temporary directory."""
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('merge_ci_files', HERE / 'merge-ci-files.py')
mcf = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mcf)
CFG = json.loads((HERE / 'fork-ci.json').read_text(encoding='utf-8'))

LAYERS = """[plex]
uses = base net
members = plex

[session]
uses = base plex net

[screens]
uses = base plex ui

[app]
uses = base plex screens

[telemetry]
uses = base
"""


class Reapply(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self.tmp.name)
        (self.repo / 'ci').mkdir()

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, rel, text):
        (self.repo / rel).write_text(text, encoding='utf-8')

    def read(self, rel):
        return (self.repo / rel).read_text(encoding='utf-8')

    def test_module_layers_adds_section_and_uses_once(self):
        self.write('ci/module-layers.ini', LAYERS)
        mcf.module_layers(self.repo, CFG['module_layers'])
        once = self.read('ci/module-layers.ini')
        mcf.module_layers(self.repo, CFG['module_layers'])
        self.assertEqual(self.read('ci/module-layers.ini'), once)
        self.assertLess(once.index('[jellyfin]'), once.index('[telemetry]'))
        for line in ('uses = base plex jellyfin net', 'uses = base plex jellyfin ui', 'uses = base plex jellyfin screens'):
            self.assertIn(line, once)

    def test_module_layers_missing_anchor_needs_a_human(self):
        self.write('ci/module-layers.ini', LAYERS.replace('[telemetry]', '[metrics]'))
        with self.assertRaises(mcf.Human):
            mcf.module_layers(self.repo, CFG['module_layers'])

    def test_staticlib_test_inserts_after_anchor(self):
        self.write('ci/test_no_host_staticlib.py',
                   'LAYER_CRATES = ("plx_base", "plx_plex", "plx_ui")\nWORKSPACE_FILES = ("base", "plex", "owp")\n')
        mcf.staticlib_test(self.repo, CFG['staticlib_test'])
        mcf.staticlib_test(self.repo, CFG['staticlib_test'])
        self.assertEqual(self.read('ci/test_no_host_staticlib.py'),
                         'LAYER_CRATES = ("plx_base", "plx_plex", "plx_jellyfin", "plx_ui")\n'
                         'WORKSPACE_FILES = ("base", "plex", "jellyfin", "owp")\n')

    def test_budget_override_applies_only_above_upstream(self):
        over = {'binary_bytes': {'limit': 200, 'measured': 150, 'measured_on': 'd', 'headroom': 'h'}}
        self.write('ci/build-budgets.json', json.dumps({'budgets': {'binary_bytes': {'limit': 100, 'unit': 'bytes'}}}))
        self.assertEqual(mcf.budgets(self.repo, over), [])
        self.assertEqual(json.loads(self.read('ci/build-budgets.json'))['budgets']['binary_bytes'],
                         {'limit': 200, 'unit': 'bytes', 'measured': 150, 'measured_on': 'd', 'headroom': 'h'})
        self.write('ci/build-budgets.json', json.dumps({'budgets': {'binary_bytes': {'limit': 300}}}))
        self.assertEqual(len(mcf.budgets(self.repo, over)), 1)
        self.assertEqual(json.loads(self.read('ci/build-budgets.json'))['budgets']['binary_bytes'], {'limit': 300})

    def test_budget_missing_upstream_needs_a_human(self):
        self.write('ci/build-budgets.json', json.dumps({'budgets': {'other': {'limit': 1}}}))
        with self.assertRaises(mcf.Human):
            mcf.budgets(self.repo, {'binary_bytes': {'limit': 2}})

    def test_conflicted_generated_source_blocks(self):
        def git(*a):
            subprocess.run(['git', '-C', str(self.repo), '-c', 'user.name=t', '-c', 'user.email=t@t', *a],
                           check=True, capture_output=True)
        src = self.repo / 'rust-modules/build_support/install_identities.rs'
        src.parent.mkdir(parents=True)
        self.write('ci/readonly_generated.py', "SOURCES = ['os/src/lib.rs', 'build_support/install_identities.rs']\n")
        src.write_text('base\n')
        git('init', '-q', '-b', 'main')
        git('add', '-A')
        git('commit', '-qm', 'base')
        git('checkout', '-qb', 'up')
        src.write_text('upstream\n')
        git('commit', '-qam', 'up')
        git('checkout', '-q', 'main')
        src.write_text('fork\n')
        git('commit', '-qam', 'fork')
        subprocess.run(['git', '-C', str(self.repo), 'merge', '--no-commit', 'up'], capture_output=True)
        self.assertEqual(mcf.unmerged_inputs(self.repo), ['rust-modules/build_support/install_identities.rs'])

    def test_outside_a_merge_exits_2(self):
        subprocess.run(['git', 'init', '-q', str(self.repo)], check=True)
        r = subprocess.run([sys.executable, str(HERE / 'merge-ci-files.py'), '--repo', str(self.repo)],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 2, r.stderr)


if __name__ == '__main__':
    unittest.main()

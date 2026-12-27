#!/usr/bin/env python3
"""Unit tests for merge-fork-tokens.py: each conflict shape it settles, and the ones it leaves."""
import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('merge_fork_tokens', HERE / 'merge-fork-tokens.py')
mft = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mft)


resolve = mft.resolve_text


class Settles(unittest.TestCase):
    def test_a_word_in_a_one_line_list_follows_upstreams_new_line(self):
        base = 'use s::{A, B, C};\n'
        ours = 'use s::{A, B, Fork, C};\n'
        theirs = 'use s::{New, A, B, C};\n'
        self.assertEqual(resolve(ours, base, theirs), ('use s::{New, A, B, Fork, C};\n', 0))

    def test_words_both_sides_added_at_one_spot_put_the_forks_first(self):
        base = 'let s = HeroSet { watchlist: false,\n    alt: true };\n'
        ours = 'let s = HeroSet { favorite: None, watchlist: false,\n    alt: true };\n'
        theirs = 'let s = HeroSet { delete: false, watchlist: false,\n    alt: true };\n'
        self.assertEqual(resolve(ours, base, theirs),
                         ('let s = HeroSet { favorite: None, delete: false, watchlist: false,\n    alt: true };\n', 0))

    def test_a_count_written_as_upstreams_plus_the_forks_follows_upstreams_number(self):
        base = 'assert_eq!(rows.len(), 20, "msg");\n'
        ours = 'assert_eq!(rows.len(), 20 + 1, "msg");\n'
        theirs = 'assert_eq!(rows.len(), 21, "msg");\n'
        self.assertEqual(resolve(ours, base, theirs), ('assert_eq!(rows.len(), 21 + 1, "msg");\n', 0))

    def test_a_fork_line_kept_where_upstream_removed_its_neighbour(self):
        base = 'enum R {\n    Delete,\n}\n'
        ours = 'enum R {\n    Fin(F),\n    Delete,\n}\n'
        theirs = 'enum R {\n}\n'
        self.assertEqual(resolve(ours, base, theirs), ('enum R {\n    Fin(F),\n}\n', 0))

    def test_a_carriage_return_inside_a_line_survives(self):
        base = "x => 'a: {\rlet y = 1;\nz(A, B);\n"
        ours = "x => 'a: {\rlet y = 1;\nz(A, Fork, B);\n"
        theirs = "x => 'a: {\rlet y = 1;\nz(New, A, B);\n"
        self.assertEqual(resolve(ours, base, theirs), ("x => 'a: {\rlet y = 1;\nz(New, A, Fork, B);\n", 0))

    def test_a_crlf_file_settles_and_counts_what_it_leaves(self):
        self.assertEqual(resolve('use s::{A, Fork, B};\r\n', 'use s::{A, B};\r\n', 'use s::{New, A, B};\r\n'),
                         ('use s::{New, A, Fork, B};\r\n', 0))
        self.assertEqual(resolve('f(3)\r\n', 'f(1)\r\n', 'f(2)\r\n')[1], 1)

    def test_a_clean_merge_is_untouched(self):
        self.assertEqual(resolve('a\nb\nX\n', 'a\nb\n', 'Y\na\nb\n'), ('Y\na\nb\nX\n', 0))


class Leaves(unittest.TestCase):
    def assert_left(self, ours, base, theirs):
        text, left = resolve(ours, base, theirs)
        self.assertEqual(left, 1)
        self.assertIn('<<<<<<< ours', text)
        self.assertIn('||||||| base', text)

    def test_a_fork_side_that_changed_upstreams_words(self):
        self.assert_left('x(A, Z, C)\n', 'x(A, B, C)\n', 'x(A, B, D)\n')

    def test_a_count_the_fork_rewrote(self):
        self.assert_left('n(21)\n', 'n(20)\n', 'n(22)\n')

    def test_a_suffix_that_matches_only_part_of_a_token_line(self):
        # base's part is a newline token then `y`; ours's ends in the same text but as `x`, `y`.
        merged = '<<<<<<< ours\nx\ny\n||||||| base\n\ny\n=======\nz\n>>>>>>> theirs\n'
        self.assertIsNone(mft._settle(merged))

    def test_a_fork_word_inside_what_upstream_rewrote(self):
        self.assert_left('f(a, Fork, b)\n', 'f(a, b)\n', 'g(c)\n')


class InAMerge(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.dir = d.name

    def git(self, *args, check=True):
        return subprocess.run(['git', '-C', self.dir, *args], check=check, capture_output=True, text=True).stdout

    def test_a_settled_file_is_staged_and_a_left_one_is_named(self):
        self.git('init', '-q', '-b', 'main')
        for key, value in (('user.name', 't'), ('user.email', 't@t'), ('commit.gpgsign', 'false')):
            self.git('config', key, value)
        p, q, c, m = (Path(self.dir, n) for n in ('a.rs', 'b.rs', 'c.py', 'Makefile'))
        m.write_text('RUST_INPUTS := $(shell find rust-modules/src rust-modules/plex -type f)\n')
        p.write_text('use s::{A, B};\n')
        q.write_text('f(1)\n')
        c.write_text('LIMITS = {"globals": 19}\n')
        self.git('add', '.')
        self.git('commit', '-qm', 'base')
        self.git('checkout', '-qb', 'up')
        m.write_text('RUST_INPUTS := $(shell find rust-modules/src rust-modules/acb rust-modules/plex -type f)\n')
        p.write_text('use s::{New, A, B};\n')
        q.write_text('f(2)\n')
        c.write_text('LIMITS = {"globals": 20}\n')
        self.git('commit', '-qam', 'up')
        self.git('checkout', '-q', 'main')
        m.write_text('RUST_INPUTS := $(shell find rust-modules/src rust-modules/plex rust-modules/jellyfin -type f)\n')
        p.write_text('use s::{A, Fork, B};\n')
        q.write_text('f(3)\n')
        c.write_text('LIMITS = {"globals": 19 + 1}\n')
        self.git('commit', '-qam', 'fork')
        self.git('merge', '-q', 'up', check=False)
        Path(self.dir, 'sub').mkdir()
        r = subprocess.run([sys.executable, str(HERE / 'merge-fork-tokens.py'), '--repo', str(Path(self.dir, 'sub'))],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 1)
        self.assertIn('b.rs: 1 conflict(s) left', r.stderr)
        self.assertEqual(p.read_text(), 'use s::{New, A, Fork, B};\n')
        self.assertEqual(c.read_text(), 'LIMITS = {"globals": 20 + 1}\n')
        self.assertEqual(m.read_text(), 'RUST_INPUTS := $(shell find rust-modules/src rust-modules/acb rust-modules/plex '
                                        'rust-modules/jellyfin -type f)\n')
        unmerged = self.git('ls-files', '-u')
        self.assertNotIn('a.rs', unmerged)
        self.assertNotIn('c.py', unmerged)
        self.assertNotIn('Makefile', unmerged)
        self.assertIn('b.rs', unmerged)

    def test_outside_a_merge_it_refuses(self):
        self.git('init', '-q')
        r = subprocess.run([sys.executable, str(HERE / 'merge-fork-tokens.py'), '--repo', self.dir],
                           capture_output=True, text=True)
        self.assertEqual((r.returncode, r.stderr.strip()), (2, 'not in a merge'))


if __name__ == '__main__':
    unittest.main()

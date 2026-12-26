#!/usr/bin/env python3
"""Resolve the upstream-merge conflicts that FinNative's token insertions cause in upstream lines.

FinNative adds a word here and there inside upstream's one-line lists (`AudioConversion` in a `use`
list, a match arm or a picker list) and a field at the start of upstream's struct literals
(`HeroSet { favorite: None,`). When upstream edits the same line, git sees two edits of one line and
stops. This tool merges each such conflict again word by word: where FinNative's side only ADDED
words to the common base (and changed nothing upstream wrote), it takes upstream's line and puts the
added words back at the same place. Where both sides added words at one spot, FinNative's come first.
A count FinNative raises is written as upstream's number plus its own (`assert_eq!(rows.len(), 20 + 1,
...`), so it is an insertion too and follows upstream's number. The Makefile's one such line is the
crate directory FinNative adds to `RUST_INPUTS`, a list upstream extends with every new crate.

Every other conflict is left as it was, markers and all, for a human. A file whose conflicts are all
resolved is staged.

usage: merge-fork-tokens.py [--repo DIR] [--no-add] [PATH...]       inside a merge (default: every
                                                                    unmerged .rs or .py file and the Makefile;
                                                                    PATHs from the top)
       merge-fork-tokens.py --files OURS BASE THEIRS [-o OUT]       three files, outside a merge
Exit: 0 every conflict resolved, 1 some left (named on stderr), 2 not in a merge, 3 a git command failed.
"""
import argparse
import difflib
import re
import subprocess
import sys
import tempfile
from pathlib import Path

TOKEN = re.compile(r'\n|[^\S\n]+|\w+|[^\w\s]')
# A diff3 conflict: ours, base, theirs. The marker lines end in `\r\n` in a CRLF file.
HUNK = re.compile(r'^<<<<<<< [^\n]*\n(.*?)^\|\|\|\|\|\|\| [^\n]*\n(.*?)^=======\r?\n(.*?)^>>>>>>> [^\n]*\n',
                  re.M | re.S)
CONFLICT = re.compile(r'^<<<<<<< ', re.M)
LINE = re.compile(r'[^\n]*\n')


def merge_file(ours, base, theirs):
    """`git merge-file --diff3` over three strings: the merged text, conflicts marked."""
    with tempfile.TemporaryDirectory() as d:
        paths = []
        for name, text in (('ours', ours), ('base', base), ('theirs', theirs)):
            path = Path(d, name)
            path.write_bytes(text.encode('utf-8'))
            paths.append(str(path))
        # Bytes, not text mode: a carriage return inside a line stays where it is.
        r = subprocess.run(['git', 'merge-file', '-p', '--diff3', '-L', 'ours', '-L', 'base', '-L', 'theirs', *paths],
                           capture_output=True)
        if not 0 <= r.returncode <= 127:
            raise RuntimeError(r.stderr.decode(errors='replace'))
        return r.stdout.decode('utf-8')


def _settle(merged):
    """A word-level merge whose conflicts are all FinNative's words added at an edge of what upstream
    changed: kept before or after upstream's new words, as they stood before or after base's. Words
    both sides added at one spot: FinNative's first. None when any conflict is another shape."""
    unsettled = False

    def one(m):
        nonlocal unsettled
        ours, base, theirs = (LINE.findall(side) for side in m.groups())  # whole token lines, never part of one
        n = len(base)
        if n and ours[:n] == base:
            return ''.join(theirs + ours[n:])
        if ours[len(ours) - n:] == base:
            return ''.join(ours[:len(ours) - n] + theirs)
        unsettled = True
        return m[0]

    text = HUNK.sub(one, merged)
    return None if unsettled else text


def _as_lines(toks):
    """One token per line. Only the newline token holds a newline (a token is never empty), so it is
    the empty line and every other token is itself plus the line's end."""
    return ''.join(tok if tok == '\n' else tok + '\n' for tok in toks)


def word_merge(ours, base, theirs):
    """One conflict, merged word by word. The text, or None when it still needs a human."""
    b, o, t = TOKEN.findall(base), TOKEN.findall(ours), TOKEN.findall(theirs)
    ops = difflib.SequenceMatcher(None, b, o, autojunk=False).get_opcodes()
    if any(op not in ('equal', 'insert') for op, *_ in ops):
        return None  # FinNative's side changed or removed upstream's words: a human's call
    settled = _settle(merge_file(_as_lines(o), _as_lines(b), _as_lines(t)))
    if settled is None:
        return None
    return ''.join(line[:-1] or '\n' for line in LINE.findall(settled))


def resolve_text(ours, base, theirs):
    """The whole file: (text, conflicts left). Unresolved conflicts keep their diff3 markers."""
    def one(m):
        merged = word_merge(*m.groups())
        return m[0] if merged is None else merged

    text = HUNK.sub(one, merge_file(ours, base, theirs))
    return text, len(CONFLICT.findall(text))


def git(repo, *args, check=True):
    """A git command's output, or None when it failed and `check` is off. A failure with `check` on
    exits 3."""
    r = subprocess.run(['git', '-C', str(repo), *args], capture_output=True)
    if r.returncode == 0:
        return r.stdout.decode('utf-8')
    if check:
        print(f'git {" ".join(args)}: {r.stderr.decode(errors="replace").strip()[:300]}', file=sys.stderr)
        sys.exit(3)
    return None


def main():
    ap = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    ap.add_argument('--repo', default='.')
    ap.add_argument('--no-add', action='store_true')
    ap.add_argument('--files', nargs=3, metavar=('OURS', 'BASE', 'THEIRS'))
    ap.add_argument('-o', '--out')
    ap.add_argument('paths', nargs='*')
    a = ap.parse_args()

    if a.files:
        text, left = resolve_text(*(Path(p).read_bytes().decode('utf-8') for p in a.files))
        if a.out:
            Path(a.out).write_bytes(text.encode('utf-8'))
        else:
            sys.stdout.write(text)
        return 1 if left else 0

    repo = Path(git(a.repo, 'rev-parse', '--show-toplevel').strip())  # git names paths from the top
    if git(repo, 'rev-parse', '-q', '--verify', 'MERGE_HEAD', check=False) is None:
        print('not in a merge', file=sys.stderr)
        return 2
    paths = a.paths or git(repo, 'diff', '--name-only', '--diff-filter=U', '--', '*.rs', '*.py', 'Makefile').splitlines()
    failed, resolved = [], []
    for p in paths:
        # Index stages: 1 the common base, 2 ours, 3 theirs.
        base, ours, theirs = (git(repo, 'show', f':{n}:{p}', check=False) for n in (1, 2, 3))
        if None in (ours, base, theirs):
            failed.append(f'{p}: not a three-way text conflict')
            continue
        text, left = resolve_text(ours, base, theirs)
        if left:
            failed.append(f'{p}: {left} conflict(s) left')
            continue
        (repo / p).write_bytes(text.encode('utf-8'))
        resolved.append(p)
        print(f'resolved {p}')
    if resolved and not a.no_add:
        git(repo, 'add', '--', *resolved)
    for f in failed:
        print(f, file=sys.stderr)
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())

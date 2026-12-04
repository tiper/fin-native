#!/usr/bin/env python3
"""Resolve the upstream-merge conflicts that FinNative's token insertions cause in upstream lines.

FinNative adds a word here and there inside upstream's one-line lists (`AudioConversion` in a `use`
list, a match arm or a picker list) and a field at the start of upstream's struct literals
(`HeroSet { favorite: None,`). When upstream edits the same line, git sees two edits of one line and
stops. This tool merges each such conflict again word by word: where FinNative's side only ADDED
words to the common base (and changed nothing upstream wrote), it takes upstream's line and puts the
added words back at the same place. Where both sides added words at one spot, FinNative's come first.
A count FinNative raises is written as upstream's number plus its own (`assert_eq!(rows.len(), 20 + 1,
...`), so it is an insertion too and follows upstream's number.

Every other conflict is left as it was, markers and all, for a human. A file whose conflicts are all
resolved is staged.

usage: merge-fork-tokens.py [--repo DIR] [--no-add] [PATH...]       inside a merge (default: every
                                                                    unmerged .rs file)
       merge-fork-tokens.py --files OURS BASE THEIRS [-o OUT]       three files, outside a merge
Exit: 0 every conflict resolved, 1 some left (named on stderr), 2 not in a merge.
"""
import argparse
import difflib
import re
import subprocess
import sys
import tempfile
from pathlib import Path

TOKEN = re.compile(r'\n|[^\S\n]+|\w+|[^\w\s]')


def tokens(text):
    return TOKEN.findall(text)


def _line(tok):
    """A token as one line of the token-level merge. Only the newline token holds a newline (a token
    is never empty), so it is the empty line."""
    return '\n' if tok == '\n' else tok + '\n'


def _lines(text):
    """Lines split at '\\n' only, ends kept (`str.splitlines` also splits at a carriage return)."""
    return re.findall(r'[^\n]*\n|[^\n]+$', text)


def merge_file(ours, base, theirs, diff3=False):
    """git merge-file over three strings: (clean, merged text)."""
    with tempfile.TemporaryDirectory() as d:
        paths = []
        for name, text in (('ours', ours), ('base', base), ('theirs', theirs)):
            p = Path(d) / name
            p.write_bytes(text.encode('utf-8'))
            paths.append(str(p))
        args = ['git', 'merge-file', '-p', '-L', 'ours', '-L', 'base', '-L', 'theirs'] + (['--diff3'] if diff3 else []) + paths
        r = subprocess.run(args, capture_output=True)  # bytes: a carriage return inside a line stays one
        if r.returncode < 0 or r.returncode > 127:
            raise RuntimeError(r.stderr.decode(errors='replace'))
        return r.returncode == 0, r.stdout.decode('utf-8')


def _settle(merged):
    """The token lines of a word-level merge whose conflicts are all FinNative's words added at an
    edge of what upstream changed: kept before or after upstream's new words, as they stood before
    or after base's. Words both sides added at one spot: FinNative's first. None otherwise."""
    out, lines, i = [], _lines(merged), 0
    while i < len(lines):
        if not lines[i].startswith('<<<<<<< '):
            out.append(lines[i])
            i += 1
            continue
        part, sides = [], []
        i += 1
        for stop in ('||||||| ', '=======', '>>>>>>> '):
            while not lines[i].startswith(stop):
                part.append(lines[i])
                i += 1
            sides.append(part)
            part = []
            i += 1
        ours, base, theirs = sides
        n = len(base)
        if n and ours[:n] == base:
            out += theirs + ours[n:]
        elif ours[len(ours) - n:] == base:
            out += ours[:len(ours) - n] + theirs
        else:
            return None
    return out


def word_merge(ours, base, theirs):
    """One conflict, merged word by word. The text, or None when it still needs a human."""
    b, o, t = tokens(base), tokens(ours), tokens(theirs)
    ops = difflib.SequenceMatcher(None, b, o, autojunk=False).get_opcodes()
    if any(op not in ('equal', 'insert') for op, *_ in ops):
        return None  # FinNative's side changed or removed upstream's words: a human's call
    _, merged = merge_file(''.join(map(_line, o)), ''.join(map(_line, b)), ''.join(map(_line, t)), diff3=True)
    lines = _settle(merged)
    if lines is None:
        return None
    return ''.join('\n' if line == '\n' else line[:-1] for line in lines)


HUNK = re.compile(r'^<<<<<<< [^\n]*\n(.*?)^\|\|\|\|\|\|\| [^\n]*\n(.*?)^=======\n(.*?)^>>>>>>> [^\n]*\n', re.M | re.S)


def resolve_text(ours, base, theirs):
    """The whole file: (text, conflicts left). Unresolved conflicts keep diff3 markers."""
    _, merged = merge_file(ours, base, theirs, diff3=True)
    left = 0

    def one(m):
        nonlocal left
        text = word_merge(m.group(1), m.group(2), m.group(3))
        if text is None:
            left += 1
            return m.group(0)
        return text

    return HUNK.sub(one, merged), left


def git(repo, *a, check=True):
    r = subprocess.run(['git', '-C', str(repo), *a], capture_output=True, text=True)
    if check and r.returncode:
        sys.exit(f'git {" ".join(a)}: {r.stderr.strip()[:300]}')
    return r.stdout


def stage(repo, n, path):
    r = subprocess.run(['git', '-C', str(repo), 'show', f':{n}:{path}'], capture_output=True)
    return r.stdout.decode('utf-8') if r.returncode == 0 else None


def main():
    ap = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    ap.add_argument('--repo', default='.')
    ap.add_argument('--no-add', action='store_true')
    ap.add_argument('--files', nargs=3, metavar=('OURS', 'BASE', 'THEIRS'))
    ap.add_argument('-o', '--out')
    ap.add_argument('paths', nargs='*')
    a = ap.parse_args()

    if a.files:
        o, b, t = (Path(p).read_bytes().decode('utf-8') for p in a.files)
        text, left = resolve_text(o, b, t)
        if a.out:
            Path(a.out).write_bytes(text.encode('utf-8'))
        else:
            sys.stdout.write(text)
        return 1 if left else 0

    repo = Path(a.repo).resolve()
    if git(repo, 'rev-parse', '-q', '--verify', 'MERGE_HEAD', check=False).strip() == '':
        print('not in a merge', file=sys.stderr)
        return 2
    unmerged = sorted({line.split('\t', 1)[1] for line in git(repo, 'ls-files', '-u').splitlines()})
    paths = a.paths or [p for p in unmerged if p.endswith('.rs')]
    failed, resolved = [], []
    for p in paths:
        o, b, t = stage(repo, 2, p), stage(repo, 1, p), stage(repo, 3, p)
        if None in (o, b, t):
            failed.append(f'{p}: not a three-way text conflict')
            continue
        text, left = resolve_text(o, b, t)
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

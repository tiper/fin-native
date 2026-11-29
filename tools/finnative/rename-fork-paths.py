#!/usr/bin/env python3
"""Apply an upstream crate or module rename to FinNative's own files in one step.

When upstream renames a crate (plx_platform to plx_os) or its directory (rust-modules/platform to
rust-modules/os), git moves upstream's files, but every FinNative file upstream never had still
names the old crate. This rewrites them: the files listed in fork-owned.json (`owned` and
`edited_upstream`), with these rules:

  --crate OLD=NEW    the crate identifier: `plx_platform` becomes `plx_os` (whole words)
  --module OLD=NEW   the directory: `rust-modules/platform/`, `../platform"` and `../platform/` become
                     the new name (Cargo `path =` lines, workflow path filters)
  --layer OLD=NEW    the layer name in prose: `platform` in backticks, on a line that names another
                     layer of ci/module-layers.ini in backticks (a doc comment listing what a layer uses)

Always run it with --dry-run --diff first: it prints each file and the lines it would change. Then it names
the LEFTOVERS: tracked files outside the list that still carry the old name (a new FinNative file, a
README), which it never rewrites on its own; add them to fork-owned.json, or --all to rewrite them too.
Paths under fork-owned.json's ignore_leftovers (Cargo.lock, docs/) are neither listed nor rewritten:
`git grep` docs/ for the old name by hand.
Cargo.lock is never touched: cargo regenerates it (the merge's existing lock step).

usage: rename-fork-paths.py --crate OLD=NEW [--module OLD=NEW] [--layer OLD=NEW] [--repo DIR]
                            [--data fork-owned.json] [--dry-run] [--diff] [--all]
Exit: 0 done (or nothing to do), 2 bad input, 3 leftovers a human must decide on (named).
"""
import argparse
import difflib
import json
import re
import subprocess
import sys
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent


def pair(s):
    old, _, new = s.partition('=')
    if not old or not new:
        raise argparse.ArgumentTypeError('expected OLD=NEW')
    return old, new


def tracked(root):
    out = subprocess.run(['git', '-C', str(root), 'ls-files', '-z'], capture_output=True, text=True)
    if out.returncode:
        print(f'git ls-files: {out.stderr.strip()}', file=sys.stderr)
        sys.exit(2)
    return [p for p in out.stdout.split('\0') if p and not (root / p).is_symlink()]  # a link is read through its target


def select(files, patterns):
    """Tracked files a pattern names: an exact file, a directory (whole), or a glob (`**` crosses directories)."""
    chosen = set()
    for pat in patterns:
        rx = re.compile('^' + re.escape(pat).replace(r'\*\*', '\0').replace(r'\*', '[^/]*').replace('\0', '.*') + '(/.*)?$')
        chosen.update(f for f in files if rx.match(f))
    return sorted(chosen)


def layer_names(root):
    p = root / 'ci/module-layers.ini'
    return set(re.findall(r'^\[([a-z0-9_-]+)\]', p.read_text(encoding='utf-8'), re.M)) if p.is_file() else set()


def rewrite(text, crate, module, layer, layers):
    n = text
    if crate:
        n = re.sub(rf'\b{re.escape(crate[0])}\b', crate[1], n)
    if module:
        o, w = module
        n = n.replace(f'rust-modules/{o}/', f'rust-modules/{w}/').replace(f'../{o}"', f'../{w}"').replace(f'../{o}/', f'../{w}/')
    if layer:
        o, w = layer
        out = []
        for line in n.split('\n'):
            if f'`{o}`' in line and any(f'`{l}`' in line for l in layers if l != o):
                line = line.replace(f'`{o}`', f'`{w}`')
            out.append(line)
        n = '\n'.join(out)
    return n


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('--crate', type=pair)
    ap.add_argument('--module', type=pair)
    ap.add_argument('--layer', type=pair)
    ap.add_argument('--repo', default=str(HERE.parent.parent))
    ap.add_argument('--data', default=str(HERE / 'fork-owned.json'))
    ap.add_argument('--dry-run', action='store_true')
    ap.add_argument('--diff', action='store_true')
    ap.add_argument('--all', action='store_true', help='also rewrite the leftovers')
    a = ap.parse_args(argv)
    if not (a.crate or a.module or a.layer):
        print('name a rename: --crate OLD=NEW, --module OLD=NEW and/or --layer OLD=NEW', file=sys.stderr)
        return 2
    root = Path(a.repo)
    cfg = json.loads(Path(a.data).read_text(encoding='utf-8'))
    files = tracked(root)
    scope = select(files, cfg['owned'] + cfg['edited_upstream'])
    layers = layer_names(root)
    changed = 0
    left = []
    in_scope = set(scope)
    for rel in files:
        owned = rel in in_scope
        if not owned and any(rel.startswith(i) for i in cfg['ignore_leftovers']):
            continue
        p = root / rel
        try:
            text = p.read_text(encoding='utf-8')
        except (OSError, UnicodeDecodeError):
            continue
        new = rewrite(text, a.crate, a.module, a.layer, layers)
        if new == text:
            continue
        if owned:
            n = sum(1 for x, y in zip(text.split('\n'), new.split('\n')) if x != y)
            changed += 1
            print(f'{"would change" if a.dry_run else "changed"} {rel}: {n} line(s)')
            if a.diff:
                sys.stdout.writelines(difflib.unified_diff(text.splitlines(True), new.splitlines(True), rel, rel, n=0))
        else:
            left.append(rel)
        if not a.dry_run and (owned or a.all):
            p.write_text(new, encoding='utf-8')
    print(f'{changed} file(s) {"would change" if a.dry_run else "changed"} in the fork-owned list')
    if left:
        print(f'LEFTOVERS: {len(left)} file(s) outside the list still carry the old name:')
        for rel in left[:40]:
            print('  ' + rel)
        if len(left) > 40:
            print(f'  ... {len(left) - 40} more')
        return 0 if a.all else 3
    return 0


if __name__ == '__main__':
    sys.exit(main())

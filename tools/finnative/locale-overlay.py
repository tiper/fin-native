#!/usr/bin/env python3
"""Check FinNative's locale overlay (locales-finnative/) against upstream's catalog (locales/).

The overlay lays FinNative's wording over upstream's strings (AGENTS.md, "Strings"). After an
upstream merge it goes out of step in a few mechanical ways, and this script finds them and, where
the right value is derivable, writes it:

  derived (written with --write)
    - an upstream string that names PlxNative and has no overlay entry: upstream's text with the
      brand swapped (data: locale-overlay.json), in every language the string exists in
    - a language upstream added (locales/languages.json) with no overlay directory: the brand
      swaps; with --server-swap also the strings the English overlay words as a plain
      Plex-to-Jellyfin swap (marked "review": about a third of them were reworded by hand in Croatian)
    - an overlay entry whose value now equals upstream's (the entry is dead: AGENTS.md says delete it)
    - with --base REV (the merge's first parent): an overlay entry that was upstream's text with the
      brand swapped, whose upstream text changed in the merge: re-derived from the new text
  for a human (listed, never written)
    - FinNative-only keys (English overlay) missing in another language, and hand-worded entries
      (English overlay differs from upstream by more than the swaps) another language needs
    - an overlay entry whose upstream text changed in the merge and that is not a plain brand swap
    - an overlay key nothing declares (not upstream's, not a FinNative-only English key)

usage: locale-overlay.py [--repo DIR] [--data locale-overlay.json] [--base REV] [--write] [--server-swap] [--limit N]
Exit: 0 nothing to do, 1 derivable changes pending (without --write), 2 bad input, 3 a human is needed.
Proof after --write: `cargo check -p plx_os` in rust-modules/ (its build script reads the merged catalog and fails on
any key a language lacks).
"""
import argparse
import json
import subprocess
import sys
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent


def text_of(entry):
    """The message of a catalog entry: English entries are {value, description, ..}, the rest bare."""
    return entry['value'] if isinstance(entry, dict) and 'value' in entry else entry


def swap(x, pairs):
    if isinstance(x, dict):
        return {k: swap(v, pairs) for k, v in x.items()}
    for a, b in pairs:
        x = x.replace(a, b)
    return x


def names(x, word):
    return any(word in s for s in (x.values() if isinstance(x, dict) else [x]))


def dumps(d):
    return json.dumps(d, indent=2, ensure_ascii=False) + '\n'


class Repo:
    def __init__(self, root):
        self.root = Path(root)

    def git(self, *a):
        r = subprocess.run(['git', '-C', str(self.root), *a], capture_output=True, text=True)
        if r.returncode:
            print(f'git {" ".join(a)}: {r.stderr.strip()[:200]}', file=sys.stderr)
            raise SystemExit(2)
        return r.stdout

    def tags(self):
        return [l['tag'] for l in json.loads((self.root / 'locales/languages.json').read_text(encoding='utf-8'))]

    def read(self, base, tag, rev=None):
        """{file name: {key: entry}} for locales/<tag> (or locales-finnative/<tag>), working tree or rev."""
        out = {}
        if rev is None:
            d = self.root / base / tag
            for f in sorted(d.glob('*.json')) if d.is_dir() else []:
                out[f.name] = json.loads(f.read_text(encoding='utf-8'))
        else:
            for p in self.git('ls-tree', '--name-only', rev, f'{base}/{tag}/').split():
                if p.endswith('.json'):
                    out[Path(p).name] = json.loads(self.git('show', f'{rev}:{p}'))
        return out


def flat(files):
    """{key: (file, entry)}."""
    return {k: (f, e) for f, d in files.items() for k, e in d.items()}


def run(repo, cfg, base, write, limit, server_swap=False):
    brand = list(cfg['brand'].items())
    server = list(cfg['server_words'].items())
    tags = repo.tags()
    up = {t: flat(repo.read('locales', t)) for t in tags}
    ov = {t: repo.read('locales-finnative', t) for t in tags}
    ovf = {t: flat(ov[t]) for t in tags}
    old = {t: flat(repo.read('locales', t, base)) for t in tags} if base else {}
    adds = {t: {} for t in tags}  # tag -> {file: {key: entry}} to write
    drops = {t: [] for t in tags}  # tag -> [(file, key)] to delete
    notes = {'derived': [], 'review': [], 'human': []}

    def fork_only(t, f, k, oe):
        notes['human'].append(f'{t} {f} {k}: FinNative-only key has no {t} text (English: {str(text_of(oe))[:60]!r})')

    def add(t, f, k, entry, kind, why):
        adds[t].setdefault(f, {})[k] = entry
        notes[kind].append(f'{t} {f} {k}: {why}')

    def derived(t, k, new_text):
        e = up[t][k][1]
        if isinstance(e, dict) and 'value' in e:
            return dict(e, value=new_text, description=swap(e.get('description', ''), brand))
        return new_text

    en_over = ovf.get('en', {})
    for t in tags:
        if not ov[t]:
            # a language upstream added: no overlay directory at all
            for k, (f, oe) in en_over.items():
                if k not in up[t]:
                    fork_only(t, f, k, oe)
                    continue
                uf, ue = up[t][k]
                ut, en_ut, ot = text_of(ue), text_of(up['en'][k][1]), text_of(oe)
                plain = swap(en_ut, brand + server) == ot
                if swap(en_ut, brand) == ot:
                    add(t, uf, k, derived(t, k, swap(ut, brand)), 'review', 'new language: brand swap, check the grammar')
                elif server_swap and plain:
                    add(t, uf, k, derived(t, k, swap(ut, brand + server)), 'review', 'Plex-to-Jellyfin swap, check the inflection')
                elif not isinstance(ot, str):
                    notes['human'].append(f'{t} {uf} {k}: hand-worded plural in English')
                elif plain:
                    notes['human'].append(f'{t} {uf} {k}: plain Plex-to-Jellyfin swap in English (--server-swap derives it) ({ot[:70]!r})')
                else:
                    notes['human'].append(f'{t} {uf} {k}: hand-worded in English ({ot[:70]!r})')
        for k, (f, ue) in up[t].items():
            if k in ovf[t] or not any(names(text_of(ue), w) for w in cfg['brand']):
                continue
            if k in en_over:
                if not ov[t]:
                    continue  # a new language took the English overlay's keys in the loop above
                if k in up['en'] and swap(text_of(up['en'][k][1]), brand) != text_of(en_over[k][1]):
                    notes['human'].append(f'{t} {f} {k}: hand-worded in English, needs its own {t} wording')
                    continue
            add(t, f, k, derived(t, k, swap(text_of(ue), brand)), 'derived', 'brand swap')
        for k, (f, oe) in ovf[t].items():
            ot = text_of(oe)
            if k in up[t]:
                ut = text_of(up[t][k][1])
                if ot == ut:
                    drops[t].append((f, k))
                    notes['derived'].append(f'{t} {f} {k}: dead entry, same as upstream: delete')
                    continue
                if k in old.get(t, {}):
                    was = text_of(old[t][k][1])
                    if was != ut:
                        if swap(was, brand) == ot:
                            e = derived(t, k, swap(ut, brand))
                            if isinstance(e, dict) and isinstance(oe, dict):
                                e = dict(e, description=oe.get('description', e.get('description')))
                            add(t, f, k, e, 'derived', 'upstream changed, brand swap re-derived')
                        else:
                            notes['human'].append(f'{t} {f} {k}: upstream changed, refresh the hand-worded entry')
            elif k not in en_over:
                notes['human'].append(f'{t} {f} {k}: overlay key neither upstream nor FinNative-only in English')
        if ov[t]:
            for k, (f, oe) in en_over.items():
                if k not in up['en'] and k not in ovf[t] and k not in up[t]:
                    fork_only(t, f, k, oe)

    pending = sum(len(v) for a in adds.values() for v in a.values()) + sum(len(v) for v in drops.values())
    if write:
        en_order = {k: i for i, k in enumerate(en_over)}
        for t in tags:
            new_language = not ov[t]
            for f, ents in adds[t].items():
                cur = {**ov[t].get(f, {}), **ents}
                if new_language:
                    cur = dict(sorted(cur.items(), key=lambda kv: en_order.get(kv[0], 10**6)))
                ov[t][f] = cur
            for f, k in drops[t]:
                ov[t][f].pop(k, None)
            for f in set(adds[t]) | {f for f, _ in drops[t]}:
                path = repo.root / 'locales-finnative' / t / f
                if ov[t][f]:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text(dumps(ov[t][f]), encoding='utf-8')
                else:
                    path.unlink()
    for kind in ('derived', 'review', 'human'):
        rows = notes[kind]
        if not rows:
            continue
        head = {'derived': 'written' if write else 'derivable (rerun with --write)',
                'review': 'written, review the wording' if write else 'derivable, review the wording',
                'human': 'needs a human'}[kind]
        print(f'== {head}: {len(rows)}')
        for r in (rows if not limit else rows[:limit]):
            print('  ' + r)
        if limit and len(rows) > limit:
            print(f'  ... {len(rows) - limit} more (--limit 0 lists all)')
    if notes['human']:
        return 3
    return 0 if write or not pending else 1


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('--repo', default=str(HERE.parent.parent))
    ap.add_argument('--data', default=str(HERE / 'locale-overlay.json'))
    ap.add_argument('--base', help='the merge\'s first parent (or any rev): also look at upstream strings that changed since it')
    ap.add_argument('--write', action='store_true')
    ap.add_argument('--server-swap', action='store_true', help='new language only: also derive the strings the English overlay words as a plain Plex-to-Jellyfin swap (about a third need rewording, so they are marked review)')
    ap.add_argument('--limit', type=int, default=40)
    a = ap.parse_args(argv)
    repo = Repo(a.repo)
    if not (repo.root / 'locales/languages.json').is_file():
        print('not a FinNative checkout: locales/languages.json missing', file=sys.stderr)
        return 2
    cfg = json.loads(Path(a.data).read_text(encoding='utf-8'))
    return run(repo, cfg, a.base, a.write, a.limit, a.server_swap)


if __name__ == '__main__':
    sys.exit(main())

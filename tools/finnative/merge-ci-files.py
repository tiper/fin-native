#!/usr/bin/env python3
"""Resolve FinNative's generated and pinned CI files in the middle of an upstream merge.

Run it inside the merge (after `git merge --no-commit upstream/main`, with every OTHER conflict
that feeds the certificates already resolved: Cargo.toml files, Cargo.lock, .cargo/config.toml,
lib.rs and the os/machine sources). It never hand-merges a file: for each one it takes upstream's
version (MERGE_HEAD) and puts back only FinNative's part, which lives in fork-ci.json.

  ci/proofs/*.json, ci/readonly_*.py     upstream's, certificates regenerated, pins rewritten
  ci/build-budgets.json                  upstream's, fork limits from budget_overrides
  ci/module-layers.ini                   upstream's + the [jellyfin] layer + `jellyfin` in `uses`
  ci/test_no_host_staticlib.py           upstream's + the two crate names
  keep_ours (splash, icons)              ours, always

--refresh needs no merge: it only regenerates the two certificates and their pins over the
current tree, for when a fork-side change to a pinned source left them stale.

usage: merge-ci-files.py [--repo DIR] [--data fork-ci.json] [--crate-cache DIR] [--no-add] [--refresh]
Exit: 0 done, 2 not in a merge or an input still conflicted, 3 needs a human (named on stderr).
Stdlib only. Needs network once per serde_json version (static.crates.io, checksum-verified).
"""
import argparse
import hashlib
import importlib
import json
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

sys.dont_write_bytecode = True  # the pins are rewritten in place: a same-size, same-second .pyc would go stale

TAKE_UPSTREAM = ['ci/proofs/platform-generated-enums.json', 'ci/proofs/serde-json-immutable.json',
                 'ci/readonly_generated.py', 'ci/readonly_dependencies.py', 'ci/build-budgets.json',
                 'ci/module-layers.ini', 'ci/test_no_host_staticlib.py']
CERTIFICATES = ['ci/proofs/platform-generated-enums.json', 'ci/proofs/serde-json-immutable.json',
                'ci/readonly_generated.py', 'ci/readonly_dependencies.py']


class Human(Exception):
    pass


def git(repo, *a, check=True):
    r = subprocess.run(['git', '-C', str(repo), *a], capture_output=True, text=True)
    if check and r.returncode:
        raise Human(f'git {" ".join(a)}: {r.stderr.strip()[:300]}')
    return r.stdout


def unmerged_inputs(repo):
    """Unmerged paths that the certificates read; they must be resolved first."""
    bad = set()
    for line in git(repo, 'ls-files', '-u').splitlines():
        p = line.split('\t', 1)[1]
        if p in TAKE_UPSTREAM or not p.startswith('rust-modules/'):
            continue
        if (p.endswith(('Cargo.toml', 'Cargo.lock', 'lib.rs'))
                or p.startswith(('rust-modules/.cargo/', 'rust-modules/os/', 'rust-modules/machine/'))):
            bad.add(p)
    return sorted(bad)


def ci_modules(repo):
    """The repo's own certificate producers, freshly imported from this tree."""
    ci = str(repo / 'ci')
    if ci not in sys.path:
        sys.path.insert(0, ci)
    for pyc in (repo / 'ci' / '__pycache__').glob('readonly_*.pyc'):
        pyc.unlink()
    for m in ('readonly_dependencies', 'readonly_generated'):
        sys.modules.pop(m, None)
    return importlib.import_module('readonly_dependencies'), importlib.import_module('readonly_generated')


def module_layers(repo, cfg):
    path = repo / 'ci/module-layers.ini'
    text = path.read_text(encoding='utf-8')
    for sec in cfg['new_sections']:
        anchor = f'\n[{sec["before"]}]'
        if anchor not in text:
            raise Human(f'module-layers.ini: no [{sec["before"]}] section to put the FinNative layer before')
        if sec['text'].split('\n', 1)[0] in text:
            continue
        text = text.replace(anchor, '\n' + sec['text'].rstrip('\n') + '\n' + anchor, 1)
    add = cfg['add_use']
    out, section, done = [], None, set()
    for line in text.split('\n'):
        m = re.match(r'\[([^\]]+)\]', line)
        if m:
            section = m.group(1)
        if section in add['sections'] and re.match(r'uses\s*=', line):
            toks = line.split('=', 1)[1].split()
            if add['after'] not in toks:
                raise Human(f'module-layers.ini [{section}]: `uses` has no {add["after"]} to anchor {add["token"]}')
            if add['token'] not in toks:
                toks.insert(toks.index(add['after']) + 1, add['token'])
                line = 'uses = ' + ' '.join(toks)
            done.add(section)
        out.append(line)
    if done != set(add['sections']):
        raise Human(f'module-layers.ini: no `uses` line in {sorted(set(add["sections"]) - done)}')
    path.write_text('\n'.join(out), encoding='utf-8')


def staticlib_test(repo, cfg):
    path = repo / cfg['file']
    text = path.read_text(encoding='utf-8')
    for ins in cfg['inserts']:
        m = re.search(r'(?m)^(%s = \()(.*)(\))$' % re.escape(ins['name']), text)
        if not m:
            raise Human(f'{cfg["file"]}: tuple {ins["name"]} not found')
        body = m.group(2)
        tok, after = f'"{ins["token"]}"', f'"{ins["after"]}"'
        if tok in body:
            continue
        if after + ',' not in body:
            raise Human(f'{cfg["file"]}: {ins["name"]} has no {after} to anchor {tok}')
        body = body.replace(after + ',', after + ', ' + tok + ',', 1)
        text = text[:m.start(2)] + body + text[m.end(2):]
    path.write_text(text, encoding='utf-8')


def budgets(repo, over):
    path = repo / 'ci/build-budgets.json'
    d = json.loads(path.read_text(encoding='utf-8'))
    notes = []
    for name, o in over.items():
        b = d['budgets'][name]
        if b['limit'] >= o['limit']:
            notes.append(f'budget {name}: upstream limit {b["limit"]:,} >= fork {o["limit"]:,}; upstream\'s kept, drop the override')
            continue
        b.update(o)
    path.write_text(json.dumps(d, indent=2, ensure_ascii=False) + '\n', encoding='utf-8')
    return notes


def reviewed_sources(repo, items, sha):
    """Add the fork's own variant of a reviewed source to the list that pins it, if upstream's list lacks it."""
    path = repo / 'ci/readonly_generated.py'
    text = path.read_text(encoding='utf-8')
    for it in items:
        digest = sha((repo / 'rust-modules' / it['file']).read_bytes())
        m = re.search(r'(?ms)^%s = \[(.*?)\]$' % it['list'], text)
        if not m:
            raise Human(f'readonly_generated.py: list {it["list"]} not found')
        if digest in m.group(1):
            continue
        body = m.group(1).rstrip()
        indent = re.search(r'\n( +)\'', body).group(1)
        new = body + f',\n{indent}# {it["comment"]}\n{indent}\'{digest}\''
        text = text[:m.start(1)] + new + text[m.end(1):]
    path.write_text(text, encoding='utf-8')


def crate(cache, package):
    cache.mkdir(parents=True, exist_ok=True)
    f = cache / f'{package["name"]}-{package["version"]}.crate'
    if not f.is_file() or hashlib.sha256(f.read_bytes()).hexdigest() != package['checksum']:
        url = f'https://static.crates.io/crates/{package["name"]}/{package["name"]}-{package["version"]}.crate'
        f.write_bytes(urllib.request.urlopen(url, timeout=60).read())
    if hashlib.sha256(f.read_bytes()).hexdigest() != package['checksum']:
        raise Human(f'{package["name"]} archive does not match Cargo.lock checksum')
    return f


def regenerate(repo, cache):
    dep, gen = ci_modules(repo)
    root = (repo / 'rust-modules').resolve()
    try:
        package, _ = dep._locked(root)
        proofs = ((dep, dep.produce_certificate(root, crate(cache, package)), 'ci/proofs/serde-json-immutable.json'),
                  (gen, gen.produce_certificate(root), 'ci/proofs/platform-generated-enums.json'))
    except ValueError as e:
        raise Human(f'certificate producer refused: {e} (upstream changed a pinned source: review it, then extend the reviewed lists)')
    for mod, proof, rel in proofs:
        (repo / rel).write_text(json.dumps(proof, indent=2, sort_keys=True) + '\n', encoding='utf-8')
        pyf = repo / 'ci' / Path(mod.__file__).name
        t, n = re.subn(r"(?m)^CERTIFICATE_SHA256 = '[0-9a-f]{64}'$",
                       "CERTIFICATE_SHA256 = '%s'" % mod._sha(mod._json(proof)), pyf.read_text(encoding='utf-8'))
        if n != 1:
            raise Human(f'{pyf.name}: CERTIFICATE_SHA256 line not found')
        pyf.write_text(t, encoding='utf-8')


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--repo', default='.')
    ap.add_argument('--data', default=str(Path(__file__).with_name('fork-ci.json')))
    ap.add_argument('--crate-cache', default='/tmp/merge-ci-files-crates')
    ap.add_argument('--no-add', action='store_true', help='leave results unstaged')
    ap.add_argument('--refresh', action='store_true', help='no merge: only regenerate the certificates and pins')
    a = ap.parse_args()
    repo = Path(a.repo).resolve()
    cfg = json.loads(Path(a.data).read_text(encoding='utf-8'))
    notes = []
    try:
        if a.refresh:
            paths = CERTIFICATES
        else:
            if not git(repo, 'rev-parse', '-q', '--verify', 'MERGE_HEAD', check=False).strip():
                print('not in a merge (no MERGE_HEAD); --refresh regenerates the certificates alone', file=sys.stderr)
                return 2
            bad = unmerged_inputs(repo)
            if bad:
                print('resolve these first, the certificates read them:\n  ' + '\n  '.join(bad), file=sys.stderr)
                return 2
            git(repo, 'checkout', 'MERGE_HEAD', '--', *TAKE_UPSTREAM)
            for p in cfg['keep_ours']:
                if git(repo, 'ls-tree', 'HEAD', '--', p).strip():
                    git(repo, 'checkout', 'HEAD', '--', p)
            module_layers(repo, cfg['module_layers'])
            staticlib_test(repo, cfg['staticlib_test'])
            notes = budgets(repo, cfg['budget_overrides'])
            paths = TAKE_UPSTREAM + cfg['keep_ours']
        reviewed_sources(repo, cfg['reviewed_sources'], ci_modules(repo)[0]._local_sha)
        regenerate(repo, Path(a.crate_cache))
        if not a.no_add:
            git(repo, 'add', '--', *[p for p in paths if (repo / p).exists()])
        for n in notes:
            print('NOTE', n)
        print('ok:', len(paths), 'files resolved')
        return 0
    except Human as e:
        print('NEEDS A HUMAN:', e, file=sys.stderr)
        return 3


if __name__ == '__main__':
    sys.exit(main())

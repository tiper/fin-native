# FinNative tools

Fork-owned tooling. Nothing here exists upstream, so these files never conflict in an upstream merge.

## merge-ci-files.py: the generated CI files at an upstream merge

Resolves the generated and pinned CI files in the middle of an upstream merge. It never merges
them: it takes upstream's version of each file (`MERGE_HEAD`) and puts back only FinNative's part,
which is data in `fork-ci.json`.

```
git merge --no-commit upstream/main
# resolve every other conflict first (Cargo.toml files, Cargo.lock, lib.rs, os/ and machine/ sources)
python3 tools/finnative/merge-ci-files.py
git commit
```

Exit 0 done (results are staged), 2 not in a merge or an input is still conflicted (named), 3 a
human is needed (named). Python stdlib and curl; it downloads the locked serde_json crate once and checks it
against `Cargo.lock`.

`--refresh` needs no merge: it regenerates the two certificates and their pins over the current
tree, for when a fork-side change to a pinned source (a `lib.rs`, an `os/` source) left them stale.

| File | How |
|---|---|
| `ci/proofs/platform-generated-enums.json`, `ci/proofs/serde-json-immutable.json` | regenerated with the repo's own producers over the resolved tree |
| `ci/readonly_generated.py`, `ci/readonly_dependencies.py` | upstream's; `CERTIFICATE_SHA256` rewritten; the fork's `os/src/i18n/mod.rs` hash appended to `I18N_SOURCES` if missing |
| `ci/build-budgets.json` | upstream's; the fork's rows from `budget_overrides`, only while above upstream's limit |
| `ci/module-layers.ini` | upstream's; the `[jellyfin]` section before `[telemetry]`, `jellyfin` after `plex` in `uses` of session, screens, app |
| `ci/test_no_host_staticlib.py` | upstream's; `plx_jellyfin` after `plx_plex`, `jellyfin` after `plex` |
| FinNative's artwork (`keep_ours`: splash, icons, and the idle screen saver's wordmarks, which keep upstream's `plyn-*` names) | ours, always |

### fork-ci.json

Edit it, never the CI files. When CI says the ARM debug binary outgrew its limit, raise
`budget_overrides.binary_bytes` here and rerun the script; it drops the override with a NOTE once
upstream's own limit catches up. A new fork crate is a new entry in `module_layers` and
`staticlib_test`; a new fork-replaced binary goes in `keep_ours`.

### Needs a human (exit 3)

- A certificate producer refuses (`unreviewed machine source`, `unreviewed include namespace`):
  upstream changed a pinned source. Review it as upstream's own PR did, then extend the reviewed list.
- An anchor is missing (`[telemetry]`, a `uses` line, a tuple): upstream restructured the file;
  update `fork-ci.json`.

### Tests

```
python3 tools/finnative/test_merge_ci_files.py
```

## merge-fork-tokens.py: FinNative's words inside upstream's lines

FinNative adds words to some upstream lines: `AudioConversion` in a one-line list or match arm,
`favorite: None` at the start of a `HeroSet` literal, `+ 1` after a count. When upstream edits the same
line, git stops. This merges each such conflict again word by word: where FinNative's side only added
words to the common base, it takes upstream's line and puts the words back at the same place (before
upstream's own new words where both added at one spot). Anything else stays a conflict for a human.

```
git merge --no-commit upstream/main
python3 tools/finnative/merge-fork-tokens.py      # every unmerged .rs or .py file and the Makefile; or name paths
# resolve what it names, then the CI files step above
```

Exit 0 every conflict settled (files staged), 1 some left (named on stderr), 2 not in a merge, 3 a
git command failed. PATHs are relative to the top of the repository.
`--files OURS BASE THEIRS [-o OUT]` does the same for three files outside a merge.

To keep a fork edit in its reach, add words rather than change upstream's: give the fork its own
line where the language allows (a `use` line, a match arm), and write a count FinNative raises as
upstream's number plus its own (`assert_eq!(rows.len(), 20 + 1, ...)`), with upstream's message.
A new upstream struct literal still needs the fork's field by hand: that is a compile error, not a
conflict.

Tests: `python3 tools/finnative/test_merge_fork_tokens.py`.

## locale-overlay.py: the locale overlay after a merge

`locales-finnative/` lays FinNative's wording over upstream's `locales/`. After a merge it drifts in
mechanical ways; this lists them and writes what can be derived (upstream's text with the brand
swapped, data in `locale-overlay.json`).

```
python3 tools/finnative/locale-overlay.py --base HEAD            # in the merge: report only
python3 tools/finnative/locale-overlay.py --base HEAD --write    # write the derivable entries
(cd rust-modules && cargo check -p plx_os)                       # the build script proves every key is in every language
```

`--base` is the merge's first parent (`HEAD` before the commit): it also catches upstream strings that
changed under an overlay entry. Exit 0 nothing to do, 1 derivable work pending, 3 a human is needed.

| Finding | What it does |
|---|---|
| upstream string names PlxNative, no overlay entry | writes the brand-swapped entry in every language (English keeps `{value, description}`) |
| overlay entry equals upstream's text | deletes it (the entry is dead) |
| `--base`: upstream text changed under a brand-swap entry | re-derives it; any other overlay entry is listed |
| language with no overlay directory | writes the brand swaps (marked review); `--server-swap` also writes strings the English overlay words as a plain Plex-to-Jellyfin swap |
| FinNative-only key missing in a language, hand-worded entries a new language needs | listed for a translator, never written |

Derived entries in a new language are a head start, not a translation: on Croatian about a third of
them needed rewording. A German, Italian or pt-PT entry is written properly by hand.

## rename-fork-paths.py: an upstream crate or module rename

Git moves upstream's files when upstream renames a crate, but not the FinNative files upstream never
had. This rewrites them in one step, over the paths in `fork-owned.json`.

```
python3 tools/finnative/rename-fork-paths.py --crate plx_platform=plx_os --module platform=os --layer platform=os --dry-run --diff
python3 tools/finnative/rename-fork-paths.py --crate plx_platform=plx_os --module platform=os --layer platform=os
```

`--crate` rewrites the identifier (whole words), `--module` the directory in `path =` lines and
workflow filters, `--layer` the layer name in backticks on a line that names another layer. It names
the leftovers (tracked files outside the list that still carry the old name, apart from
`ignore_leftovers`: `Cargo.lock` and `docs/`, which you `git grep` by hand) and exits 3: add them to
`fork-owned.json` or pass `--all`. It never touches `Cargo.lock`; cargo regenerates it. Prose that says
the old name without backticks stays manual.

## bless-hud-golden.sh: the player HUD golden

`tools/finnative/bless-hud-golden.sh` rewrites `failure_readout.golden` from a FinNative build (the
overlay supplies the wording) and runs the pin again. Run it after the overlay is complete.

### Tests

```
python3 tools/finnative/test_overlay_and_rename.py
```

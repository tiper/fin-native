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
| splash and icon PNGs (`keep_ours`) | ours, always |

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

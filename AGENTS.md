# Project instructions

## FinNative: read this first

This repository is **FinNative**, a native Jellyfin client for LG webOS televisions built on
Płyń, formerly PlxNative (upstream: `plyn-tv/plyn`). Everything after this section is PlxNative's own
guidance and still applies, with the differences below; where they disagree, this section wins.

- **What is FinNative's.** The Jellyfin layer is the `plx_jellyfin` crate (`rust-modules/jellyfin`):
  the typed API, translated into PlxNative's item model, answering the alt-backend hook in
  `rust-modules/plex/src/plex/backend.rs`. Hook methods stay Plex-neutral: they name what the app
  needs, never a Jellyfin endpoint. What FinNative adds to machinery upstream's guides describe is in
  `rust-modules/jellyfin/src/jellyfin/CLAUDE.md`; those guides stay upstream's word for word. The app crate always builds the `finnative` feature (screens and
  session); `#[cfg(feature = "finnative")]` marks the few places where FinNative's screens differ.
  App ids: `io.github.tiper.finnative` (stable) and `io.github.tiper.finnative.debug`; both install
  beside PlxNative (`com.beb.plxnative`), and every FinNative install keeps its runtime files under
  `/tmp/<app id>` (`make -s print-rundir`).
- **Read "Plex" below as "the server" when the work is FinNative's.** The Plex-only machinery is
  still Plex-only: `tests/mock_pms.py`, `tools/mock-guest.py`, `./tests/run.py --server`, and
  `tools/tv-session.sh`'s `--guest`, `--mock` and `--mock-plextv` drive a Plex server and plex.tv.
  The Jellyfin layer is proven by its own unit tests (`cargo test --lib -p plx_jellyfin`, which
  `make check` does NOT run; CI runs it in a workflow of its own, `jellyfin.yml`), by
  `tests/mock_jellyfin.py`, a synthetic Jellyfin server those tests read over HTTP
  (`client::mock_server_tests`) and the simulator can sign in to (`python3 -I
  tests/mock_jellyfin.py --discovery`: the sign-in lists it and its Quick Connect code approves
  itself; the password is `mock` / `mock`), and on the television against the development server.
  There is no Jellyfin harness suite.
- **Jellyfin sign-in.** A FinNative build signs in with Quick Connect (a code approved from another
  Jellyfin client) or with a server address, a username and a password; servers on the network are
  found by Jellyfin's discovery. The sign-in is saved on the set under the install's own records,
  so a debug and a stable install sign in separately. Never put a server address, username,
  password or access token in a tracked file, a commit message or a PR.
- **The development server** is the maintainer's own Jellyfin, running on a small Android
  device and serving media from external USB storage. It is slow: a stall, a slow transcode or a timeout can be the server, so read its logs (reachable
  over adb; Jellyfin logs in UTC) before blaming the client, and prove a client cause from the
  app's own event log (`docs/agent-reference.md`, and the `profile-tv` skill for frame drops).
  Its address lives with the maintainer, never in the repository.
- **Never change the Jellyfin watch state behind the maintainer's back.** The users on the
  development server are real people's viewing records, exactly as "Never write to a real
  person's Plex account" below says of Plex. A FinNative build writes to the server when it plays
  (`/Sessions/Playing`, `/Progress`, `/Stopped`: the resume point, and played at the end), marks
  played or unplayed (`/UserPlayedItems`), removes from Continue Watching (which resets the play
  state), toggles a favourite (`/UserFavoriteItems`), downloads a subtitle through the server's
  providers (a file the server stores with the item) and edits playlists: creates one, adds to it,
  renames it, reorders or removes its entries (`/Playlists…`) and deletes one (`DELETE /Items/{id}`).
  A session does any of these only on items the maintainer named in that session, never by walking
  Home and pressing OK on whatever is focused, and it reports what it changed so the maintainer can
  put it back. A deleted playlist cannot be put back, so a session never deletes one the maintainer
  did not name. Watch Party runs on the server's SyncPlay (`/SyncPlay/…`), and it writes to other
  people too: a title started in a room plays on every member's television and moves their resume
  points. A session never creates or joins a room on the development server unless the maintainer
  named that room in the session; `tests/mock_jellyfin.py --syncplay-room` stands in for it.
- **Fork tests live in fork files.** Where an upstream test or list names PlxNative's controls,
  FinNative's additions sit beside it, not in it: the favourite toggle's and the playlist screens'
  subject-bearing ids are `SUBJECT_BEARING_FINNATIVE` in `tools/a11y.py` (and the second case line of
  `a11y_subject_bearing` in `tools/tv-session.sh`), so read "`SUBJECT_BEARING`, the one list" in
  the guides below as both lists. Its hero tests are `detail/finnative_hero_tests.rs`, its
  preference rows `session/prefs_tests/finnative_tests.rs`, its a11y checks
  `tests/test_finnative_a11y.py`. A new fork assertion goes there too.
- **Upstream is merged in.** `main` is FinNative's only long-lived branch. PlxNative's `main` is
  merged into it (a merge commit, the one exception to "squash merges only" below; FinNative's own
  changes still land as squash merges). Generic fixes, ones PlxNative would want, go upstream as one
  commit on a branch of the fork cut from upstream's `main`, and come back with the next merge.
  Fork edits inside upstream lines are added words, never changed ones (an own `use` line or match
  arm where the language allows, a count written as upstream's number `+ 1`), so
  `tools/finnative/merge-fork-tokens.py` settles their conflicts at a merge (`tools/finnative/README.md`).
  At each merge keep FinNative's version in the four version files, move `PLXNATIVE_BASE` and the
  release note's base (the `cut-release` skill), give any new upstream string its FinNative
  wording, and give a new upstream `HeroSet` literal FinNative's `favorite` field. PlxNative's `v*` tags must never reach a FinNative repository: set
  `git config remote.upstream.tagOpt --no-tags`.
- **CI is the gate.** Work on a `fix/<topic>` or `feat/<topic>` branch from an up-to-date `main`,
  run the changed crate's tests while iterating, push, `gh workflow run ci.yml --ref <branch>`, and
  take the debug ipk from that run (`gh run download <run> -n plxnative-<full sha>`). Build on the
  Mac only for the simulator or the television. The rest of "Build and verification" below still
  says what a gate proves.
- **Strings.** `locales/` is upstream's catalog plus the generic (upstream-bound) commits `main`
  carries; a generic string goes there, in every language, as in PlxNative. A string only FinNative
  has, or one it rewords (Plex to Jellyfin, PlxNative to FinNative), lives in the overlay
  `locales-finnative/<tag>/<file>.json`, which the platform build script lays over `locales/` (an
  entry there replaces or adds to the key of the same name; the merged result must still carry
  every key in every language, so a new overlay key goes into every overlay directory, one per language in `locales/`). At an
  upstream merge, delete an overlay entry whose key upstream now carries with the same value, and
  give a language upstream added (Dutch, `nl`, came in #1160) an overlay directory of its own.
  European Portuguese (pt-PT, never Brazilian), Italian and German are written properly; es, fr, be, hu,
  pl, ru and nl need their keys too. For a reworded string keep upstream's translation and terminology in
  each language and change only the names; when upstream changes such a string, refresh the overlay
  entry.
- **Releases** follow the `cut-release` skill, whose "FinNative: read this first" section is the
  plan: FinNative's own version line from 0.1.0, no telemetry, three workflows kept (CI, Release,
  Release candidate) and the others disabled in the Actions tab rather than edited.

## Project

PlxNative is a production-quality native Plex client for rooted LG webOS 4.5 TVs. Most of the
application is Rust under `rust-modules/` (the application in `src/`, the layers in their own crates); `src/main.c` is the boot/crash shim,
`src/starfish.c` is the Feed-only StarfishMediaAPIs seam (compiled only with `PLAYBACK_HAS_FEED`),
`src/video_plane.c` is the ACB / exported-window display binding both backends share, and `src/svg.c` rasterizes SVGs. Keep changes
properly factored and finished; "only a demo" is never a reason to leave a shortcut behind.

The target is a cross-compiled 32-bit ARM application with a hardware video plane. Host tests and
the macOS simulator are valuable, but they cannot prove every device behavior.

## Load the right context

- `docs/agent-reference.md` is the detailed architecture, build, portability, and verification
  reference. Read the relevant section before changing a subsystem; do not load the whole file
  when a narrower section is enough.
- Before playback work, read `rust-modules/media/src/player/AGENTS.md`.
- Before Plex data-layer work, read `rust-modules/plex/src/plex/AGENTS.md` and `docs/pms-api.md`.
- Before adding or changing a `data/` store, read `rust-modules/data/src/AGENTS.md` (the store, runner and
  Bridge split, and the Sans-IO recipe for it).
- Before UI work, read `rust-modules/ui/src/AGENTS.md` and use the shared theme, layout, and widget
  systems instead of adding screen-local visual primitives. Before touching a screen, also read
  `rust-modules/screens/src/AGENTS.md`; the restructure's design record is
  `docs/ui-restructure-spec-v4.md`, which `rust-modules/ui/src/lib.rs` cites by section number.
- Repository skills live in `.agents/skills/`. Use the matching skill whenever its description
  fits the task; the TV, simulator, FFI, release, and verification workflows have non-obvious
  constraints that generic commands miss.

## Working rules

- **Never write an ad-hoc mechanism when a shared one exists.** Before building any behaviour, find
  the mechanism the codebase already has for it and use it: focus travel and key routing, motion
  and springs, glass and materials, scrolling and chrome, captions, menus and popovers, data
  fetching. If the shared one almost fits, extend it in place for every caller. If it truly cannot
  do the job, stop and say why before writing a new one, and the new one lands in the shared layer,
  never in a screen. PR #843's library redesign routed the Up key by hand, so Up from the
  Recommended page's breadcrumb could not reach the top navigation, and its new header pills had
  no transitions, while the shared `FocusEngine` and the nav pill's animated `TabStrip` already
  existed. `rust-modules/ui/src/AGENTS.md` (rule 4) names the ready-made ones for UI work.
  Fix reported bugs in the shared mechanism and migrate every consumer, not only one call site.
- **Trunk-based development, and `main` takes SQUASH merges only.** Work happens on short-lived
  branches or worktrees cut from `main`. Commit as often as is useful on a branch — there is no
  limit on how many commits a branch carries and no need to tidy them. When the work is verified it
  lands on `main` as ONE squash commit whose message is the change's own account: the PR's squash
  merge on GitHub, never a squash made locally and pushed, never a fast-forward of a working
  branch's history and never a merge commit. To bring a moving `main` in, merge it into the branch. A fleet of lanes
  integrates into its integration branch however it likes; what reaches `main` is the squash of the
  whole. The reason is the history itself: `main` is read by `git log`, by the release audit and by
  `git bisect`, and a trunk of "fix typo" / "wip" / merge commits pollutes all three. Push `main`
  only when the user asked for it.
- **Releases are cut from release lines, and fixes reach a line from `main`.** `main` never holds
  a PR back for a release: `cut-line.yml` branches `release/vX.Y` off `main` and moves `main` on,
  and the release and its candidates ship from that line (the `cut-release` skill). A fix the line
  needs lands on `main` first with the `backport release/vX.Y` label, and `backport.yml`
  cherry-picks it into a PR against the line; a line takes squash merges only, like `main`. Never
  fix only on the line: that is how `release/v0.6` once carried 37 fixes `main` never had.
- **A diff stat is not a measure of change.** `dec32f2e` ran rustfmt over all of `ui/`, so
  `detail.rs` read +2416 lines for +113 characters of content. `git diff -w` does not rescue it —
  that ignores whitespace *within* a line, not one line split into three. Size a change by content
  (`git show <rev>:<path> | tr -d '[:space:]' | wc -c`, before and after); a near-zero delta means
  reflow. Then diff the symbol sets to find what actually moved.
- **New module references only point down, and only the webOS port names webOS.**
  `ci/module-layers.ini` declares the crates `rust-modules/src` is being split into, and
  `ci/check-module-layers.py` (in `make check`) fails on a reference that names a layer its own
  layer may not use, on a module placed in no layer, and on a reference from outside
  `[platform webos]` to `webos`, `keymanager`, `system` or `port`. Fix the reference
  (`docs/module-layers.md` says where code belongs and how to cut an upward name) instead of
  adding a (file, member) pair to `ci/allow/layers.txt`, which is empty and only shrinks.
- **Logic never performs IO.** A machine (a screen, a `data/` store, the session owner, the player's
  foreground lifecycle, a route planner) starts no worker, reads no process-global registry and has
  no `cfg(test)` fork: its work leaves as a typed effect the app's runners execute, and every result
  returns as one addressed event. `ci/check-deps.sh` freezes today's sites in the ledgers under
  `ci/allow/{workers,globals,forks,fxlanes}/`, which only shrink: a new site fails `make check`,
  a migration lands by deleting lines (`docs/sans-io.md`), and CI also fails a PR whose ledger counts
  rise above its base's (`ci/check-ledger-ratchet.py`), whatever its `# count:` headers and pins say.
  Before writing or changing a machine's code (a store, a screen, the session owner, the player
  lifecycle or a route planner), read `docs/sans-io-guide.md`: it says what counts as IO and how each
  move is done. A ledger line is never the fix; if a step seems to need IO, stop and say why.
  Route cross-cutting state changes as typed events on the owning machine, and model multi-flag/`Option`
  flows as `ci/machines.ini` machines with data in state variants.
- **Landing a PR, and re-basing a stacked one after the PR below it squashes, go through
  `tools/pr-land.py`** (gate, wait, merge, restack; the `land-pr` skill has the commands, exit codes,
  the four-merge restack and the head-oid race). It grants no merge authority: an owner's
  authorization is still needed. In Claude and Antigravity sessions outbound-guard refuses a raw `gh pr merge`, a
  write to `.../pulls/N/merge` and a GraphQL `mergePullRequest` written on the command line or in a
  heredoc (not one read from a query file); the owner's own manual merge takes the
  `PLX_MERGE_BYPASS=1` prefix.
- **Never mutate a pull request's lifecycle or push placeholder commits to work around a failed push.**
  Do not retarget an existing PR's `base` branch, close/reopen it, open a duplicate "recovery" PR,
  or push temporary/dummy commits (`TEMP: ...`) to bypass a GitHub API or push rejection. On a
  fork PR whose push is rejected because `main` touched `.github/workflows/` or because fork
  permissions are missing, stop immediately and report the blocker in a comment (in #1850,
  retargeting a fork PR's base to the orphan `ci-metrics` branch auto-closed the PR in an
  unreopenable state and revoked maintainer push access to the contributor's fork).
- Link existing issues in PR bodies with `Closes #N`/`Fixes #N` (never bare `Refs #N` or dummy issues).
- Preserve unrelated user changes and generated artifacts. Never clean or reset a dirty tree to
  make a task easier.
- This repository is public. Never publish values from gitignored private files such as `.tv-host`,
  `.tv-mac`, `src/config.local.h`, `tests/manifest.local.json`, `pkg/auth.json`, `pkg/lab.json`, or
  the other paths enumerated by `.claude/hooks/outbound-guard.py` — including the per-user copies of
  the TV address and MAC, `~/.config/plxnative/tv-host` and `tv-mac` (the files a worktree reads;
  see `docs/agent-reference.md`). Use the documented placeholders.
- webOS native behavior is under-documented. When an answer depends on platform behavior, verify it
  from primary documentation, vendored source, firmware inventories, or the device binaries; do not
  infer behavior from a symbol name or from a webOS web-app example.
- Fixing a reported bug starts with a regression test or reproducible artifact that fails against
  the broken behavior. Observe the failure, implement the fix, then observe it pass.
- Do not use `make -p` or `make -pn`; recursive variables such as `TV` are misleading there. Use
  the `make -s print-*` query targets documented in `docs/agent-reference.md`.
- Edition 2021 keeps a `while let`/`match` scrutinee's temporaries alive for the whole body:
  `while let Some(x) = m.lock().next() { io(x) }` holds the lock across `io`. Bind first
  (`let next = m.lock().next();`) whenever the body blocks (#908).

## Build and verification

- **A gate result is evidence about the exact tree it ran on, and that is not automatically the
  tree you hand over.** Gates run on the COMMITTED tree: commit, confirm `git status --short` is
  empty, run the gates, confirm it is empty again (restoring `make check`'s own self-test debris),
  then push. A lane once reported `make check` 3686/0, a clean `--no-default-features` and a real
  ARM link for fixes that were sitting on disk and never committed; CI failed to compile it in 89
  seconds. Report the `test result:` line itself rather than a summary — `| tail -n 25` eats it
  when several stages run.
- `make check` runs the fast host unit suite and lint gate. Use it for ordinary Rust changes.
  `make check` is bounded machine-wide by `tools/check-lock.py` (default two concurrent `flock`
  slots on hosts with at least 8 cores and 14 GiB RAM, else one; `PLX_CHECK_SLOTS=1` restores one,
  `PLX_CHECK_LOCK=off` bypasses it): another invocation beyond the cap waits and prints every
  holder's pid/worktree/start time every 60 s so concurrent builds do not thrash or swap the host.
  Runs in the SAME checkout always serialize (they share one cargo target dir and scratch files),
  and `make build-bench*` takes all slots (`--exclusive`), blocking new checks once requested.
  Never launch `make check` in the foreground with a short tool timeout — a queued run can wait a
  long time before it starts building.
- Two `make check` traps: `ci/check-deps.sh`'s libm lint reads any `.log(` call as `f64::ln`, so
  don't name a method `log`; every new `MAX_*` / `*_MAX_*` constant needs a classification in
  `ci/list-caps.ini`. Never cap user-reachable content (episodes, shelves, tabs, history); bound
  memory/per-frame work via windowing or paging.
- **Certificate-pinned files (`ci/proofs/*.json`):** make no byte change (even comments) to
  `*/Cargo.toml`, `Cargo.lock`, `.cargo/*`, or pinned sources (e.g. `*/src/lib.rs`,
  `storage/src/main.rs`, `os/src/i18n/mod.rs`, `os/build.rs`, `machine/src/machine.rs`; JSON keys
  are relative to `rust-modules/`) without re-sealing; run
  `python3 ci/test_readonly_generated.py && python3 ci/test_readonly_dependencies.py`.
- **V13 replay anchors:** when an intended UI change or `SCREEN_SHAPES_PIN` move causes the two live
  anchors (`v13-owned-input-content`, `13-by-id-filmography`) to diverge/refuse, re-record them
  in the same PR with attribution and run `make check-replay` (pre-V13 fixtures stay untouched).
- While iterating on one crate, `make test-crate C=plx_ui [T=filter] [DEPS=1]` builds and runs only
  that crate's lib tests in `make test-fast`'s incremental tree. It is a loop, not a gate.
- `make test-crate` does NOT enable `sim`: tests under `#[cfg(all(test, feature = "sim"))]`
  (the application crate's `app/run.rs` `lifecycle_regression_tests`, the player-return rig)
  run as `make test-hostsim
  [C=<crate>] [T=filter]`. `plx_media`'s player and route tests (the engine, pump and
  `route/decision.rs` ones that drive the host sink) are plain `cfg(test)` since W8c-1 and run in `make test-crate`.
  `C` defaults to the application crate; `C=plx_media` (or `C=media`)
  runs that crate's tests with `sim` on (the Cargo feature is `sim`; the target, its tree and CI job keep the name
  `hostsim`), the same ones `make check`'s hostsim pass runs for it. It runs
  `cargo test --lib -p <crate> --features sim` on the pinned
  toolchain with a throwaway `PLXNATIVE_RUNTIME_DIR` (removed afterwards), incrementally in its own
  gitignored `rust-modules/target-hostsim`: inside the checkout, so `make disk` and
  `tools/build-gc.sh` see it and it goes with the worktree, like `target-fast`. A `T=` that matches
  no test FAILS (libtest reports `0 passed` and exits 0 for a mistyped name), which includes a
  correctly spelled test that lives in another crate than `C`. Do not hand-roll a
  cargo run whose `CARGO_TARGET_DIR` points into `/tmp`: nothing tracks those trees, and 28 of them
  (45.6 GiB) had piled up there when this target replaced the recipe. The "matches nothing, exits 0" trap
  still applies to `make test-crate T=` and `make test-fast T=`. `git add` explicit paths: an
  untracked `rust-modules/target-*` that is not listed in `.gitignore` is not ignored, and
  `git add -A rust-modules` commits it.
- `make sim-macos` / `make` fail with `make: cargo: No such file` from a non-login shell: prefix
  `PATH="$HOME/.cargo/bin:$PATH"`. Test builds deny warnings, so a new `App` field must be read
  (`dead-code`) and initialised at BOTH construction sites (`app/boot.rs` and the `app/run.rs` tests).
- A PR that touches `Makefile`, `Cargo.toml`, `Cargo.lock`, `build.rs`, `.cargo/` config,
  `.github/workflows/` or the module layout pastes a before/after `make build-bench` table in its
  body (`docs/agent-reference.md`, build section); the tool takes the `make check` lock exclusively
  (every slot), so it waits for running checks and nothing else builds while it measures.
  Dependabot PRs (`.github/dependabot.yml`) are exempt: a bot cannot run it, so whoever merges a grouped
  bump measures first when it changes the toolchain or the dependency set the build compiles.
- `make` performs the ARM cross-build. Do not assume a host-only green result proves the target
  still builds.
- A plain local `make` / `make deploy` compiles the ARM library with the fast `tvdev` cargo profile
  (no LTO); CI, `RELEASE=1`, `SYMBOLS=1` and `FLAVOR=stable|nightly` keep the fat-LTO `release`
  profile. That binary is larger and slower in per-frame code, so a size-budget check needs
  `ARM_PROFILE=release`. Timing runs enforce it themselves: `tests/run.py --fps*` builds with it
  under `--build` and, like `tools/profile-graphics` and `tools/tv-sched-trace.sh`, refuses a deployed
  `tvdev` binary (`make deploy` records the profile on the set); build with `make ARM_PROFILE=release
  deploy` before any other FPS or smoothness measurement (`docs/agent-reference.md`, "ARM_PROFILE").
- After editing `rust-modules/src/**/*.rs` or a layer crate's `rust-modules/*/src/**/*.rs`, also check the shipping feature set with
  `make check-nodef` (`cargo check --lib --no-default-features --features play-uri,play-feed`, non-incremental, in the checkout's
  own `target/`: it shares the third-party units `make lint` built and adds no tree), whether or not the
  `release-config-check.py` hook ran: that hook type-checks the bare `--no-default-features`, which drops
  `play-uri` and `play-feed` too, so it catches an unpaired `devtriggers` cfg but never a backend's gated code. Keep the `CARGO_INCREMENTAL=0` prefix on every other direct
  `cargo` call: they bypass `make`,
  so the Makefile's linked-worktree setting cannot reach them, and a one-shot gate has no use for
  a multi-gigabyte incremental cache. `tools/build-gc.sh` also installs
  `.claude/worktrees/.cargo/config.toml` (`plx-build-gc-policy`) with `incremental = false`,
  `[profile.dev] debug = "line-tables-only"` and `debug = false` for third-party packages as a
  backstop; the env var outranks that file and states the intent where a reader can see it.
- **`make disk` before and after a fleet.** Build trees are per-checkout; the cargo
  **incremental cache** is most of the bulk (`docs/agent-reference.md`).
  `tools/build-gc.sh --incremental|--lanes|--stale|--all` removes only rebuildable output. After a
  fleet, run `--worktrees` (`-n` lists non-build ignored files like `src/config.local.h` that would
  go with a finished lane) and `--orphans` (`$PLX_FLEET_DIR` dirs whose worktree is gone).
  Normally `tools/build-gc.sh --auto` reclaims automatically when free space drops below
  `PLX_GC_MIN_FREE_GIB` (20 GiB; from Claude's `SessionEnd` hook or the hourly `make disk-watch`
  launchd agent), using `--orphans`, idle-guarded `--worktrees` (skipping lanes with non-build
  ignored files), and the planner (`tools/disk-budget.py`, `docs/disk-budget.md`) + `build-gc.sh
  --evict PLAN` (which re-checks liveness, never evicts the cargo seed, and does not stop for a
  held FFmpeg lock; an opt-in `cold-store` config moves idle trees via `--park` ahead of deletion).
  Preview a plan with `python3 tools/disk-budget.py reclaim --to GIB --emit > plan; tools/build-gc.sh --evict plan -n`;
  never run `--evict` for real outside a fixture. Cargo-running targets (`make -s print-disk-entries`)
  also run `disk-preflight` (`python3 tools/disk-budget.py preflight`), which checks `statvfs` and
  evicts idle trees if below comfort (refusing below `PLX_MIN_FREE_MB` reserve); a new cargo target
  must join `DISK_ENTRIES` (`ci/test_disk_preflight.py`) and nested `$(MAKE)` calls pass
  `PLX_DISK_BUDGET_DONE=1`. Read `make disk` before intervening. In Claude and Antigravity sessions,
  `.claude/hooks/disk-low-notify.py` adds a note when space is low or critical (and starts
  `build-gc.sh --auto` in the background) or on ENOSPC elsewhere: relief goes through `build-gc.sh`
  and `make disk`, never `rm -rf` of build trees or `git clean`, and a volume still under reserve
  goes to the owner.
- Use the `which-tier` skill to choose between host checks, `ui-sim`, and real-device verification.
  Pixel output, LG text rasterization, video-plane composition, performance, and native playback
  generally need the TV before being called verified.
- **Drive simulator and TV UI sessions by accessibility ID, not arrow-key walks.** Debug
  (`devtriggers`) builds accept `focus:<id>`, `press:<id>` (and `press:<id>@<subject>` for
  title-bearing controls) plus `state:<nonce>` (`plxnative-a11y.json`) through `tools/a11y.py`
  (`.agents/skills/ui-sim/SKILL.md`). Prefer `tools/a11y.py` over brittle `up`/`down`/`left`/`right`/`ok`
  sequences unless the test is specifically verifying focus travel or held-key behavior, and wire
  `a11y` / `a11y_elems` on every new screen (including `ExtensionScreen` implementations).
- **A frame drop is diagnosed with the tools that point at it, not guessed at.** Any late frame, fps
  dip or "I see it stutter" on the TV goes straight to the `profile-tv` skill: Mali HWCNT, the
  every-frame legs and `tools/tv-sched-trace.sh`, attributing the late frames' time before any cause
  is named. A count of late frames, an A/B between two builds, or a reading of the heartbeat line
  is not a diagnosis, and "probably the upload" is not a finding. State a cause only with the
  counter or trace evidence behind it; what was not measured is reported as not determined.
- A main-thread stall (one long `navcommit=`/`results=` leg on a `FRAMEDROP` line, `--arm
  framedrop=N`) is attributed by wrapping that leg's calls in temporary
  `plx_base::diag::spans::span("label", || …)` on a scratch branch: the labels print in that
  frame's `spans=` field, so one deploy names the call.
- FFI, linkage, `dynlib!`, Starfish, ACB, curl, or bundled-FFmpeg changes require the
  `fw-compat-reviewer` custom agent (`fw_compat_reviewer` in Codex), or the equivalent manual
  review, before push.
- After behavior changes, use the `doc-claim-auditor` custom agent (`doc_claim_auditor` in
  Codex), or perform the same audit, to find prose that the change made false. It reports
  contradictions, not missing documentation.
- Before opening or merging a PR, review its combined `base...head` diff once with the
  `pr-reviewer` custom agent (`pr_reviewer` in Codex): it returns findings only and never edits,
  comments or merges. It reads its rules from the base, and the review is recorded on the commit it
  read (`tools/pr-land.py reviewed`, the `land-pr` skill); a push after it needs a new review.
  `tools/review-eval.py` grades the reviewer against past pull requests whose bugs are known; run it
  before and after changing the reviewer's prompt.

## Television and release safety

- There is one physical television. Before any command that deploys, runs, drives, captures, or
  tests it, use the `tv-lock` skill and acquire the repository TV lock. Prefer `ui-sim` when the
  device is unnecessary or busy. Read-only status/log collection is the documented exception.
- **Never write to a real person's Plex account.** Boot with `--guest` and verify the identity
  line in the log before sending any key; never press `ok` on a card whose `ratingKey` you have not
  read from the log; reopen a screen by relaunching with `--screen` rather than walking Home. A
  Continue Watching tile resumes playback on OK whenever Settings > Playback > Continue Watching
  is "Play" (the default, "Open details", opens the page) — and the setting is saved on the set
  PER PROFILE (a profile that never chose reads the install's older value), so never assume which
  one a given install, or a given profile on it, has. In the default the card's hold menu opens ON a
  Play/Resume row, so hold-then-OK plays too. That press is how two separate sessions started
  real playback on the owner's account. Seeding, scrobbling, unscrobbling, marking watched and
  "Remove from Deck" are all writes to a household's actual viewing record — the managed and Guest profiles
  are real users too. For tests, fps scenes, screenshots, or demos, prefer `tests/mock_pms.py` over a real server.
  So is the plex.tv Watchlist: a debug build refuses every add/remove unless the mock's discover
  stand-in is armed or `plxnative-watchlist-live` exists in the install's runtime root. **Never
  create that file unless the owner asks for it in that same session** — with it, a debug build
  writes to the owner's real Watchlist. `.claude/hooks/watchlist-live-guard.py` refuses a command
  that would (`docs/watchlist.md`, "The live switch").
- Hold the TV lock around the device commands themselves and release as soon as the device work
  pauses. Do not hold a lease while building, reading screenshots or writing Markdown; other lanes
  queue behind it.
- A dev-token boot (`--guest --mock`) registers its server undescribed, so `owned` is false and
  owned-only features (the PMS notification feed) stay dark. Test them with `tools/tv-session.sh up
  --mock-plextv=PORT --screen login`, which signs in through the mock's plex.tv; never vouch the
  rule in code.
- `tools/mock-guest.py` can refuse a freshly started LAN mock ("configured PMS must answer as
  tests/mock_pms.py") for a few minutes while loopback already answers; retry rather than debugging
  the app.
- The tracked default is `FLAVOR=debug`. Any stable install, package, deploy, or release action
  must name `FLAVOR=stable` explicitly and follow the `cut-release` skill. Do not bypass the stable
  guard or the TV lock unless the user explicitly directs the exceptional action.
- `RELEASE=1` must be present on every make invocation that builds or ships the release artifact;
  it is not persistent between commands.

## Harness-specific files

- `.agents/skills/` and `.agents/agents/` are canonical shared content.
- `.agents/hooks.json` configures Antigravity lifecycle hooks via `.claude/hooks/agy-hook-bridge.py`.
- `.claude/skills` and `.claude/agents/*.md` are compatibility symlinks. Hook scripts and
  Claude-specific settings remain under `.claude/`.
- `.codex/agents/*.toml` are thin Codex wrappers around the canonical prompts. They inherit the
  parent model and reasoning effort unless a future task deliberately changes that policy.
- Antigravity does not auto-discover `.agents/agents/*.md`: before invoking `pr-reviewer`,
  `fw-compat-reviewer`, or `doc-claim-auditor` there, read `.agents/agents/<name>.md` and register
  it with `define_subagent` (read-only: `EnableWriteTools: false`).

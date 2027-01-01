# Owned-input V13 replay anchor

`tests/fixtures/replay/v13-owned-input-content` is a new synthetic recording, not a rewrite of an older golden. The actual simulator's `--write-synthetic-initial` producer and product recorder captured Filmography → Detail → Back → Back. The official `tools/plxnative-rec check` and `import` accepted the unchanged capture. The imported manifest adds only `anchor: true`; its recorded initial state, hash, fingerprint and segment bytes remain the producer's.

Targets and Resolve each replay every recorded frame (the count per fixture is in the newest re-record paragraph below and in `tests/test_replay_fixtures.py`) with raw exit 0, `verdict=SAME`, and all eight difference counters zero. Current V13 recordings must continue to replay; an unsupported current or unknown profile is never an expected refusal.

The four pre-V13 recordings remain byte-for-byte unchanged, including the historical fixture whose directory ends in `-current`. `tests/replay-historical-profiles.json` binds the reviewed schema-3 fingerprints 4239819007634745513 and 13512213413816145485 to their exact manifest and segment SHA-256 values. Only these fully parsed immutable artifacts receive the typed early refusal `incompatible owner-input/presentation state; requires V13 capture`. The diagnostic grants no old-profile replay authority. Unknown, modified, malformed, truncated and extra-field artifacts cannot earn an expected refusal.

The shared CI replay driver executes all six recordings in both modes: four current SAME outcomes (this anchor and `13-by-id-filmography`, two modes each) and eight separately counted historical expected refusals. Generic errors, crashes, late bootstrap output, incomplete grades and nonzero difference counters remain failures.

**Re-recorded 2026-11-17** (route pages share one anatomy: every route title, Filmography's
included, is the 48 Settings title instead of the 72 hero). The recorded behaviour changed without
moving the shape (`state_fp` 16894190109976774341): the committed anchor was observed being refused
in both modes (`replay: REFUSED — replay measurement table miss`, the title measured at a rung the
recording never measured). The flow's keys are unchanged. The anchor was recorded afresh
(`tests/focusfp.sh --rec --only 12`, the old fixture removed, `plxnative-rec import`, `anchor: true`
restored; the manifest differs only in the initial-state hash and the mock's port), and the CI driver
(`tests/replay_fixtures.py`, all five recordings) replayed it SAME in Targets and Resolve on three
consecutive runs, 1,172 frames graded, every difference counter zero. The pinned digests in
`tests/test_harness.py` follow the new bytes.

**Re-recorded again 2026-11-17, with the by-id family** (the runtime half of the accessibility
identifiers, #1432). `InputKind::ById` and its `Id` resolution row moved the recorded shape
(`state_fp` 16894190109976774341 `0xea74_3865_5115_46c5` -> 9159521251572352515
`0x7f1d_280c_909c_8603`): the committed anchor was observed being refused (`replay: REFUSED --
invalid or incompatible recording`), so it was recorded afresh the same way (`tests/focusfp.sh
--rec --only 12`, `plxnative-rec import`, `anchor: true` restored; the manifest differs only in the
fingerprint, the initial-state hash and the mock's port), and the CI driver replayed it SAME in
Targets and Resolve, 922 frames graded, every difference counter zero. The outbound guard's and the
tool's `CURRENT_FP` moved with it, and the pinned digests in `tests/test_harness.py` follow the new
bytes. No frame hash was edited by hand.

`tests/fixtures/replay/13-by-id-filmography` is the one fixture that drives the by-id tokens
(`tests/focusfp.sh` flow 13: Flow 12's Filmography page, then `focus:nav.watchlist`,
`focus:filmography.row.3` and `press:filmography.row.0`, no `@subject`, four BACK keys down to Home,
and `focus:nav.watchlist` again). It is an anchor and replays SAME in both modes, 1,209 frames, on
three consecutive runs. The first `focus:nav.watchlist` is REFUSED on purpose: the Filmography page
owns input and has no tab strip, so `a11y: refused focus nav.watchlist unknown owner=filmography` is
recorded, and it is the one by-id refusal `ALPHABET.json` lists, literally (`refusal` 1 on its `Id`
row). `focus:filmography.row.3` and the press resolve (`refusal` 0; the press is the ordinary OK
Down/Up on the first credit row and opens Detail exactly as Flow 12's `down ok` does), and the last
`focus:nav.watchlist` resolves on Home to the strip's Watchlist tab. The unwinding to Home records the
Person store's `close`, which `ALPHABET.json` lists as the `PersonCmd::Close` encoding.

Pressing a Home element (`press:nav.profile`, `press:nav.movies`, `press:home.hero.info`) aborts the
controlled recording with `replay: REFUSED -- unsupported Home application effect`, so no press is
recorded on Home. The recording is also kept short, one second between the BACKs: the loader's
decoded-recording budget (`rec/strict_json.rs`, `Budget`) refused a 1.5 MB take at load
(`record JSON/budget`, line 13918 of 15444 -- the replay's generic `invalid or incompatible
recording`), because Home frames cost about 100 KB per 100 frames.

**Re-recorded for Filmography Watchlist (#1418).** The item-menu argument adds a catalog ID,
moving the V13 census to `16067387704449319837`. Both current anchors were recorded with the
synthetic simulator using `tests/focusfp.sh --rec --only 12,13` and installed with
`plxnative-rec rerecord`. Targets and Resolve each grade 614 frames for
`v13-owned-input-content` and 792 for `13-by-id-filmography`, with all difference counters at zero.
The four historical fixtures still receive their expected refusal in both modes.

**Re-recorded for Live TV (#993) with Filmography Watchlist.** The current V13 producer fingerprint is `8363262880582770195`. The synthetic flows from `tests/focusfp.sh --rec --only 12,13` have 609 and 785 frames, respectively. The historical fixture bytes and their refusal allowlist are preserved.

**Re-recorded for the Live TV What's on page.** The Live TV screen's shape now lists its Recent channels, so the screen census moved (`SCREEN_SHAPES_PIN` `0x17bd_9205_2e59_cd6e` -> `0x6353_575b_3c41_8806`) and the current V13 producer fingerprint is `2884821880834123965`. Both current anchors were observed refused on the old bytes and recorded afresh (`tests/focusfp.sh --rec --only 12,13`, installed with `plxnative-rec rerecord`, `anchor: true` kept; the manifests differ only in the fingerprint and the mock's port). Targets and Resolve each grade 925 frames for `v13-owned-input-content` and 1210 for `13-by-id-filmography`, with every difference counter at zero. The four historical fixtures are untouched and still receive their expected refusal; `tools/plxnative-rec`, the outbound guard and `tests/test_harness.py` carry the new fingerprint and digests.

**Re-recorded for the What's on page's Channels shelf.** The Live TV screen's stack now has a third shelf (the lineup channels with no programme on that are not in Recent, so every channel stays reachable until the Guide and Browse pages), so the screen census moved (`SCREEN_SHAPES_PIN` `0x6353_575b_3c41_8806` -> `0x16f9_ab79_9300_dc0a`) and the current V13 producer fingerprint is `13368307521658900119` (`0xb985_c4dc_d4a9_4e97`). Both current anchors were observed refused on the old bytes (`replay: REFUSED -- invalid or incompatible recording`, `tests/replay_fixtures.py`) and recorded afresh (`tests/focusfp.sh --rec --only 12,13`, installed with `plxnative-rec rerecord`, `anchor: true` kept; the manifests differ only in the fingerprint). The CI driver replayed them SAME in Targets and Resolve on three consecutive runs, 919 frames for `v13-owned-input-content` and 1138 for `13-by-id-filmography`, every difference counter zero; the four historical fixtures are untouched and still receive their expected refusal. `tools/plxnative-rec`, the outbound guard and `tests/test_harness.py` carry the new fingerprint and digests.

**Re-recorded for the hero row (PR #1553, owner-approved design VER · FINAL; merged with main's Live TV pages).** The current V13 producer fingerprint is `12734002143041661619` (census `0xb0b8_437b_410f_aab3`, `SCREEN_SHAPES_PIN` `0xa2bc_fa1b_e96e_0118`): the item menu's `Action::Hero(HeroCtl)` replaced `Action::ChooseTracks` (canon tag 14 and its `SHAPE` string changed), the screen shapes gained the Audio & Subtitles panel (`PreplayPanel`) and the item menu's hero overflow (`HeroOverflow{rows:len}`), and main's What's on page and Channels shelf moved the Live TV shapes before this branch merged them in. The synthetic flows from `tests/focusfp.sh --rec --only 12,13` have 907 and 1204 frames, respectively. Both anchors replay `verdict=SAME` in Targets and Resolve with every difference counter zero (`tests/replay_fixtures.py`); the old fixtures are refused at the shape gate (census mismatch), so no divergence record could exist for them: this is `rerecord`, not a rebaseline (`anchor: true` kept). The tool's `CURRENT_FP`, the outbound guard's and the pinned digests in `tests/test_harness.py` moved with it.

**Re-recorded for the shelf's recorded library on top of the hero row (2026-11-26).** Two changes met in one merge, and each alone moved the shape. Main's hero row (#1553, above) had moved the current V13 producer fingerprint to `12734002143041661619` (`0xb0b8_437b_410f_aab3`). This PR's `record::SHAPE` then gained `library:Option<Mixed|{One:i64}>`, so a recorded shelf carries the library its row was decided for (the frozen session-codec census keeps the record shape it was graded under, `PRE_LIBRARY_RECORD_SHAPE`), and the merged code computes `15567541324829359259` (`0xd80b_045a_c4aa_fc9b`). Separately, with the shape unmoved, the Home roster's key (`BrowseScope::cache_key`) now folds Browse's household verdicts even before a pin table exists, so the verdict landing republishes Home's catalog once more than before; that is a behaviour change with no shape change, which `rebaseline` would refuse for an anchor, and the shape bump is what makes `plxnative-rec rerecord` the right verb. Both anchors were recorded on the merged tree with `tests/focusfp.sh --rec --only 12,13` and installed with `plxnative-rec rerecord` (`anchor: true` kept). Targets and Resolve each grade 892 frames for `v13-owned-input-content` and 1304 for `13-by-id-filmography` (the counts follow the recording host's tick pace, not the flow), every difference counter zero. The earlier fingerprints stay as refused entries in `tests/test_harness.py`; the pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py`, `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it, and `ALPHABET.json` admits the one new string, the enum variant `Mixed`.

**Re-recorded for the Library order Settings page (#1554, 2026-11-26).** The page is a new `SettingsPage::LibraryOrder` (`ScreenId` 122), and the screen half of the shape moved for two reasons: the variant joins the Settings family's recorded argument shape, and the page's reorder gave `TableView` a lift and per-row glide springs, so `TableView::MOTION_SHAPE` (`glide:[Spring]`, `lift:Spring`, `lift_row:i32`, written as a settled spring and row -1 for a table at rest) grew, which two `SCREEN_SHAPES` entries (`library::menu::SHAPE[1]` and `alt_sources::SHAPE[1]`) carry. No wire shape moved. On top of #1552's `15567541324829359259` that moved the current V13 producer fingerprint to `14642991569603421247` (`SCREEN_SHAPES_PIN` `0x86ab_da53_b2fd_6524`; the app census pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`, now `0xcb36_5b40_2b40_643f`). Both anchors were recorded afresh on the restacked tree with `MOCK_PORT=32685 tests/focusfp.sh --rec --only 12,13` and installed with `plxnative-rec rerecord`, anchors kept. `ALPHABET.json`'s owner-word pattern gained `library-order` (the page's owner word, `registry::LIBRARY_ORDER`); no other string was new. Targets and Resolve each grade 977 frames for `v13-owned-input-content` and 1328 for `13-by-id-filmography` (the counts follow the recording host's tick pace, not the flow), every difference counter zero. The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py`, `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it.

**Re-recorded for the live player's banner, zap and art phases (Live TV PR4, 2026-11-26).** The Player and Live TV screens' canonical state now carries the zap, art and banner phases and the page's seated channel, so the screen census moved (`SCREEN_SHAPES_PIN` `0x86ab_da53_b2fd_6524` -> `0xeb60_634f_6b5f_c9ac`) and the current V13 producer fingerprint is `5605084147580227429` (`0x4dc9_4255_d0b1_4f65`, pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both current anchors were observed refused on the old bytes, recorded afresh on the restacked tree (`tests/focusfp.sh --rec --only 12,13`) and installed with `plxnative-rec rerecord`, anchors kept. Targets and Resolve each grade 902 frames for `v13-owned-input-content` and 1204 for `13-by-id-filmography`, every difference counter zero. The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py`, `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it.

**Re-recorded for number entry (Live TV PR5, 2026-11-26).** Number entry is a new registered surface, `AppArg::ChannelEntry` (canon tag 16, `ScreenId` 33 in the page-id table) with its own `channel_entry_panel::SHAPE`, so the screen census moved (`SCREEN_SHAPES_PIN` `0xeb60_634f_6b5f_c9ac` -> `0x62a1_9fdc_6c66_d317`) and the current V13 producer fingerprint is `8097297399644097420` (`0x705f_6115_6a7b_0b8c`, pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both current anchors were recorded afresh (`tests/focusfp.sh --rec --only 12,13`) and installed with `plxnative-rec rerecord`, anchors kept. Targets and Resolve each grade 908 frames for `v13-owned-input-content` and 1204 for `13-by-id-filmography`, every difference counter zero. `ALPHABET.json`'s owner-word pattern gained `channel_entry` (the surface's owner word). The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py`, `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it.

**Re-recorded for the hero menus' morph and pages (an intended UI change the owner asked for; one entry for this branch, on top of main's Library order, live player and number-entry changes, 2026-11-26).** The Detail hero's `...` menu, Select Version and Audio & Subtitles now grow out of the control that opened them (the droplet the header menus use), and Select Version and Audio & Subtitles, opened from the `...` menu, push as pages INTO the menu's own glass (the page stack the standalone Audio & Subtitles panel stands on; BACK pops to the row that opened the page, a version pick closes the menu). The screen arguments gained the opener (`VersionsPanel` and `PreplayPanel` carry `opener:Option<{entry:u32,elem:u32}>`), the item menu's `Action` gained `Pick(PickRow)` (canon tag 15) and its screen shape the page stack's `depth:u32`, so the screen census moved (`SCREEN_SHAPES_PIN` `0x62a1_9fdc_6c66_d317` -> `0x1990_0160_ac8b_0137`) and the current V13 producer fingerprint is `2336713463621764868` (`0x206d_ac83_c50c_4704`, main's was `8097297399644097420`, `0x705f_6115_6a7b_0b8c`). Both anchors were observed refused on the old bytes (`tests/replay_fixtures.py`) and recorded afresh on the merged tree (`tests/focusfp.sh --rec --only 12,13`, installed with `plxnative-rec rerecord`, `anchor: true` kept). The CI driver replays them `verdict=SAME` in Targets and Resolve, 925 frames for `v13-owned-input-content` and 1205 for `13-by-id-filmography`, every difference counter zero; the four historical fixtures are untouched and still receive their expected refusal. These are the first anchors recorded after the TopBar clock (#1577): a page that wears the bar records one Width metric for the clock face (the time of day, "01:42"), which a replay never asks for (it has no wall clock), so the closed alphabet gained the `[0-9]{1,2}:[0-9]{2}( [AP]M)?` clock-face pattern (`clock_face` in its `_sources`). `tools/plxnative-rec`, the outbound guard, `rust-modules/src/app/recorder.rs`, `tests/test_harness.py` and `tests/test_replay_fixtures.py` carry the new fingerprint, digests and counts.

**Re-recorded for the Live TV Guide (Live TV PR6, 2026-11-27).** The Live TV screen's canonical state now carries the page's scope (What's on or Guide) and, on the Guide, the board's page, the half hour its window starts at and whether the reader holds that window ahead of the live one, so the screen census moved (`SCREEN_SHAPES_PIN` `0x1990_0160_ac8b_0137` -> `0xd1ed_8cb4_ad5b_5093`) and the current V13 producer fingerprint is `18326723613369063426` (`0xfe55_9a06_f7a0_5802`, was `0x206d_ac83_c50c_4704`; pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both anchors were recorded afresh on the combined tree (`tests/focusfp.sh --rec --only 12,13`) and installed with `plxnative-rec rerecord`, anchors kept. Targets and Resolve each grade 911 frames for `v13-owned-input-content` and 1192 for `13-by-id-filmography`, every difference counter zero. A controlled recording now publishes no wall clock (`app::clock::hold_no_wall`, called where the recorder opens in Record mode), as its replay publishes none, so these recordings carry no Width metric for the bar's clock face (the closed alphabet keeps its `clock_face` pattern, now unused by a fresh recording) and the time of day at which an anchor is re-recorded can no longer reach it. The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py`, `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it.

**Re-recorded for Live TV Browse (Live TV PR7, 2026-11-27).** The Live TV screen's canonical state now carries the scope's filter (`Scope::Browse(Filter)`, written as the scope's code and the filter's code) and an empty-filter mode, its stack gained Browse's grid, and the filter menu is a new registered surface, `AppArg::LiveTvFilter` (canon tag 17, `ScreenId` 34 in the page-id table) with its own `livetv::filter_menu::SHAPE`, so the screen census moved (`SCREEN_SHAPES_PIN` `0xd1ed_8cb4_ad5b_5093` -> `0x0c73_d7b2_0b49_1548`; the filter menu's shape carries its checked filter, since it is the shared `plx_ui::menu::Menu` that stays up with the check moved) and the current V13 producer fingerprint is `9368468189897822625` (`0x8203_7c2e_b468_11a1`, was `0xfe55_9a06_f7a0_5802`; pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both anchors were recorded afresh (`tests/focusfp.sh --rec --only 12,13`) and installed with `plxnative-rec rerecord`, anchors kept. Targets and Resolve each grade 885 frames for `v13-owned-input-content` and 1136 for `13-by-id-filmography`, every difference counter zero. `ALPHABET.json`'s owner-word pattern gained `livetv_filter`. The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py` (its `CURRENT_FP`), `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it.

**Re-recorded for Media deletion (#1407, 2026-12-01).** The item menu's canonical state now carries the confirmation's `deletion` state (`Action::Delete`, canon tag 16) and the hero overflow's argument carries `delete: Option<HeroDelete>` for the page's own item, so the screen census moved (`SCREEN_SHAPES_PIN` `0x0c73_d7b2_0b49_1548` -> `0x22dd_4185_44a1_1e06`) and the current V13 producer fingerprint is `1138700787614915019` (`0x0fcd_7a55_4f3e_99cb`, was `0x8203_7c2e_b468_11a1`; pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both anchors were recorded afresh (`tests/focusfp.sh --rec --only 12,13`) and installed with `plxnative-rec rerecord`, anchors kept. Targets and Resolve each grade 962 frames for `v13-owned-input-content` and 1292 for `13-by-id-filmography`, every difference counter zero. The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py` (its `CURRENT_FP`), `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it.

**Re-recorded for the Watch Party panel (2026-12-08).** The player's panels gain `OverlayKind::WatchParty`, so `ARG_SHAPE`'s `PlayerOverlay` lists `WatchParty` and the screen census moved (`SCREEN_SHAPES_PIN` `0x22dd_4185_44a1_1e06` -> `0x4987_1f2b_9eb5_3126`); the current V13 producer fingerprint is `11714339149481455717` (`0xa291_b164_274b_3065`, was `0x0fcd_7a55_4f3e_99cb`; pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both anchors were recorded afresh under Xvfb on WSL with `SDL_VIDEODRIVER=x11 tests/focusfp.sh --rec --only 12,13`, so the desktop pacer holds the simulator at 60 Hz (without it the loop runs unpaced, records about three times the frames, and `13-by-id-filmography` outgrows the loader's decoding budget), and installed with `plxnative-rec rerecord`, anchors kept. Targets and Resolve each grade 897 frames for `v13-owned-input-content` and 1159 for `13-by-id-filmography`, every difference counter zero, on three consecutive runs of `tests/replay_fixtures.py`. `ALPHABET.json`'s owner-word pattern gained `watch_party` (the panel's owner word). The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py` (its `CURRENT_FP`), `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it.

**Re-recorded for ProductExtension (`AppArg::Extension(u32)`, 2026-12-14).** `ARG_SHAPE` adds `Extension(u32)` and `SCREEN_SHAPES` adds `"Extension{kind:u32}"`, so the screen census moved (`SCREEN_SHAPES_PIN` `0x4987_1f2b_9eb5_3126` -> `0x7170_e872_96a3_c48a`) and the current V13 producer fingerprint is `1498487601443044761` (`0x14cb_b288_c056_fd99`, was `0xa291_b164_274b_3065`; pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both anchors were recorded afresh (`tests/focusfp.sh --rec --only 12,13`) and installed with `plxnative-rec rerecord`, anchors kept. Targets and Resolve each grade 961 frames for `v13-owned-input-content` and 1312 for `13-by-id-filmography`, every difference counter zero. The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py`, `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it.

**Re-recorded for in-app update fallback sheet (`AppArg::UpdatePanel`, #1607, 2026-12-17).** `ARG_SHAPE` adds `UpdatePanel` (canon tag 18, `ScreenId` 35) and `SCREEN_SHAPES` adds `account_menu::update_panel::SHAPE` (`"UpdatePanel{}"`), so the screen census moved (`SCREEN_SHAPES_PIN` `0x7170_e872_96a3_c48a` -> `0x93aa_44dc_567d_ab42`) and the current V13 producer fingerprint is `3772608885829533727` (`0x345a_ffcb_245a_001f`, was `0x14cb_b288_c056_fd99`; pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both anchors were recorded afresh (`tests/focusfp.sh --rec --only 12,13`) and installed with `plxnative-rec rerecord`, anchors kept. Targets and Resolve each grade 975 frames for `v13-owned-input-content` and 1315 for `13-by-id-filmography`, every difference counter zero. `ALPHABET.json`'s owner-word pattern gained `update_panel`. The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py` (its `CURRENT_FP`), `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it.

**Card expansion and return to Cast (#1903).** Card presses now commit 48 ms into the rebound. The
previous recordings refused at frame 358 (Flow 12) and 427 (Flow 13) when focus resolution followed
the earlier push. Flow 13 also revealed that a saved Cast cursor can have no placement while Detail
reloads. Only the same seated, saved key and group can wait for geometry. A pointer hit still requires
placement. The new capture returns to Cast after the metadata lands.

The shape stayed at 3772608885829533727. Following the route anatomy precedent, we captured both
flows with `tests/focusfp.sh --rec --only 12,13`, checked the synthetic input with `tools/plxnative-rec
check`, imported the new takes and preserved `anchor: true`. The public alphabet adds the Portrait
shelf enum and the measured fragments of the English closed captions explanation. Targets and Resolve
each graded 914 and 1193 frames with zero differences. The four historical fixtures are unchanged.

**Detail hero layout (#1894, 2026-12-29).** Narrowing the detail hero reading column from 943 px to
850 px (`theme::hero::TEXT_W`, `detail_layout::COL_W`) and adjusting the detail hero vertical rhythm
and credits alignment changed the measured text-wrap width on Detail, so both previous V13 recordings
were observed refused in Targets and Resolve (`replay: REFUSED — replay measurement table miss`).
The shape stayed at `3772608885829533727`. Following the route anatomy and #1903 precedent, both flows
were captured afresh under Xvfb (`SDL_VIDEODRIVER=x11 tests/focusfp.sh --rec --only 12,13`), verified
with `tools/plxnative-rec check`, imported with `tools/plxnative-rec import`, and kept `anchor: true`.
No alphabet changes were needed. Targets and Resolve each grade 738 frames for
`v13-owned-input-content` and 985 frames for `13-by-id-filmography` with every difference counter
zero. The four historical fixtures remain untouched and keep their expected refusal. The pinned
digests in `tests/test_harness.py` and frame counts in `tests/test_replay_fixtures.py` follow the new
bytes.

**Re-recorded for the unified catalog Detail (#1659, 2026-12-30).** A title no server holds now opens the
regular `DetailScreen` (`ContentArg::Catalog` mounts it as a catalog page) and `CatalogScreen` is retired,
so `CatalogScreen::SHAPE` left `SCREEN_SHAPES`: the screen census moved (`SCREEN_SHAPES_PIN`
`0x93aa_44dc_567d_ab42` -> `0x31be_2252_de31_3b7b`; `ARG_SHAPE` is unchanged) and the current V13 producer
fingerprint is `16580793186604896088` (`0xe61a_cf8d_edcd_4f58`, was `0x345a_ffcb_245a_001f`; pinned by
`the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both anchors were observed refused (`replay: REFUSED --
invalid or incompatible recording`), recorded afresh on the 120 Hz macOS display (`tests/focusfp.sh --rec
--only 12,13`, flow 13 at `FOCUS_STEP=0.35 FOCUS_SETTLE=0.6 FOCUS_BOOT_SETTLE=0.6`: the default settle
produced a take the loader's decoded-recording budget refused, "record JSON/budget"), checked with
`tools/plxnative-rec check` and installed with `plxnative-rec rerecord`, anchors kept. Targets and Resolve
each grade 1285 frames for `v13-owned-input-content` and 1434 for `13-by-id-filmography`, every difference
counter zero. No alphabet change was needed. The pins (`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py`
(its `CURRENT_FP`), `tests/test_harness.py`, `tests/test_replay_fixtures.py`) and the SHA-256 digests moved
with it. No frame hash was edited by hand.

**Re-recorded for a catalog title's About sheet (#1952 review, 2026-12-31).** The About card on a catalog
page opened the Detail sheet, which reads `metadata::current()` (another title's under that page), so it now
opens `AppArg::CatalogAbout`, the same panel over the catalog store's record. The new variant joined
`ARG_SHAPE`: the screen census moved (`SCREEN_SHAPES_PIN` `0x31be_2252_de31_3b7b` -> `0x073a_75cd_cf49_f0fc`)
and the current V13 producer fingerprint is `16142053997024491485` (`0xe004_1896_05d1_b7dd`, was
`0xe61a_cf8d_edcd_4f58`; pinned by `the_init_probe_is_synthetic_and_the_shape_is_pinned`). Both anchors were
observed refused (`replay: REFUSED -- invalid or incompatible recording`), recorded afresh on the 120 Hz macOS
display (`tests/focusfp.sh --rec`, flows 12 and 13 both at `FOCUS_STEP=0.35 FOCUS_SETTLE=0.6
FOCUS_BOOT_SETTLE=0.6`: flow 12's default-cadence take, 1843 frames, was refused at load), checked with
`tools/plxnative-rec check` (after `CURRENT_FP` moved, without which the tool reads a new-fingerprint manifest
as non-current and reports its enum strings outside the alphabet) and installed with `plxnative-rec rerecord`,
anchors kept. Targets and Resolve each grade 1127 frames for `v13-owned-input-content` and 1431 for
`13-by-id-filmography`, every difference counter zero. No alphabet change was needed. The pins
(`tools/plxnative-rec`, `.claude/hooks/outbound-guard.py` (its `CURRENT_FP`), `tests/test_harness.py`,
`tests/test_replay_fixtures.py`) and the SHA-256 digests moved with it. No frame hash was edited by hand.

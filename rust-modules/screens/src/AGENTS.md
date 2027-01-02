# screens/ — the application's owned screens (read before adding or changing one)

Every `Screen` impl the dispatcher mounts, steps, focuses and draws lives here, across
this directory and the `detail/`, `home/`, `item_menu/`, `library/`, `player/`, `search/` and `watchlist/` families. This is
the APPLICATION half of the restructure; the library half is `../ui/`, whose
[`AGENTS.md`](../../ui/src/AGENTS.md) carries the token rules, the architecture and the rendering
policy. Read that one first — its four rules bind here too.

**`lib.rs` (the crate root, `mod.rs` before Split 13) and `registry.rs` already document themselves.** Both carry substantial `//!` docs and
they are the authority on the module list and the application bundle. This guide holds only what
they do not: the rules that span screens.

## Sans-IO

A screen is a machine: it starts no worker, reads no process-global registry and carries no
`cfg(test)` fork. It asks for work by pushing an `AppFx` and reads what the stores publish.

@../../../docs/sans-io-guide.md

## The layer rule is the thing that will bite you

A screen may name `ui/`, `appkit/` (the widgets several screens share — `player_hud`,
`track_menu`, `source_list` and the rest of the player's panels), `stores/`, the data crates and
this directory's `registry` — **never `app/`, and never a sibling screen module**. `ci/check-deps.sh`'s `layer` and `sibling` gates have
held this since restructure phase 10, so a violation fails CI rather than review. Since Split 13
this directory is the crate `plx_screens`, which cannot name the application at all (cargo has no
edge from it to `plxnative-modules`, and the application depends on it); the `layer` gate still
greps for the spelling `crate::app::`, and the `sibling` gate reads a sibling as `crate::<screen>`
because the crate root is the module `screens`. What the screens crate needs from the build
(`PLX_BUILD_SHA`, for About and Source) the application hands in at boot
(`legal::set_build_sha`, the way `plex::identity::set_version` is handed the version).

Two consequences worth stating, because both look like the obvious thing to do:

- **Reaching another screen is a message, not a call.** *Also available* reports its destination
  rather than navigating: it delivers `AppMsg::AltSourceOpen` to the Detail instance named on its
  argument, and the mounted `DetailScreen` turns that into a `ContentReq::Present`.
- **A screen keeps no focus of its own.** The `FocusEngine` in `Input` holds THE current focus and
  every group's remembered cursor (spec §7.3). There is no per-screen `move_focus`, `top_focus` or
  `key(sym)` ladder any more, and adding one back is how the old twelve-ladder tangle started.

No `static mut` here either: a screen's state is a field of the instance the container owns (§6.1).

## Adding a screen

The spec's done-criterion 5 is a measured claim, not an aspiration: *a new screen touches its own
`screens/<name>.rs`, `screens/registry.rs`, `dev/scenarios.rs` and `tests/manifest.json` and
nothing else.* Two conversions were run to prove it, and
[`docs/ui-system-migration.md` §(E)](../../../docs/ui-system-migration.md) records what
`git diff --name-only` actually said for each — the real answer is those four plus `screens/lib.rs`
(`screens/mod.rs` before the crate split), `rust-modules/ui/src/lib.rs` and `ci/allow/statics-migration.txt`.

If your change is reaching further than that list, the design says stop and ask why: the variant,
the screen id, the `mount` arm and the recorded shape (`SCREEN_SHAPES`) all live in `registry.rs`
precisely so they do not spread.

A screen composes the shared mechanisms and never invents one: it does not hand-route direction
keys between regions (the `FocusEngine` does, from the groups and edges the screen declares) and
does not hand-roll a transition or a menu. The ready-made ones, and what to do when none fits, are
rule 4 of [`../../ui/src/AGENTS.md`](../../ui/src/AGENTS.md).

A screen mounted as a modal surface is the same trait with a different `Style`; the Settings family
instantiates the same screens a second time for its own inner stack, which is how one
`OnboardScreen` mounts twice (§6.2).

## A page reports what it draws that changed under a cover

A glass menu or Sheet freezes the page under it, and the host retakes that snapshot on typed page
damage (`Present::page_damaged()`, read by `popover::host::begin_frame`; page motion also does once
every surface is fading), the close's first frame included: a page that returns from under a cover (`Uncover`, `Enter(Restored)`, a focus
restored onto the key it already holds) should raise none of its own, and one that does it
unconditionally costs the close a dropped frame. So a page draws from a user setting only if it keeps the value it
last drew from and compares it at the head of `step`, on whichever event comes first
(`registry::moved(&mut self.field, now)`, then `fx.invalidate(Provenance::Nav)`): Home, Library,
Recommended, the collection, person, Search, Detail and Watchlist pages do so for the Under posters
policy (and Library's sort value line, the Continue Watching press the deck draws). A page that
reads the catalog or a store compares its revision the same way (Home's `sync_catalog_changed`, the
Watchlist's `rev`). The collection and person pages are not narrowed yet: both still damage on every
`Uncover`/`Enter` (over-damage, safe: the host may retake their page when nothing changed).

## A landing must not move ground somebody is looking at

The Library's seven reported bugs in 2026-09 had one cause, and the shape recurs on every screen
that mixes async content with a live cursor:

- **Stage, never self-commit.** `browse::section_hubs`' `land_ok` ALWAYS stages. The first paint
  used to self-commit "because there is no layout yet to protect" — but the window is four
  SECONDS, and two presses reach the grid inside it.
- **A reloading control is not a missing control.** `browse::requery` empties the store
  synchronously on the press, so for the length of the fade the heading, the Sort/Filter row and
  the rail are all controls acting on nothing, and the async focus clamp *correctly* moved focus
  off an undrawn zone. The clamp cannot tell "this control is gone" from "the thing it acts on is
  reloading" — so `Layout::grid_head` stays true while a grid-scoped transition is in flight.
- **A seat nobody chose follows the head.** A page that seats its own focus on its document's
  first block must re-seat when a landing changes what that block is, until the user moves. The
  Library's grid was prepared before its hub shelves landed (they have since moved to the
  Recommended page), so its first seat was the grid's heading; the shelves then committed above it
  and the first DOWN went on into the grid (`LibraryScreen::provisional` keeps the rule for any
  block that lands late). A restore is only what the reader chose: the engine remembers
  the page's own seats too, so the page keeps their provenance (`LibraryScreen::placed`). Home already has this shape (the hero seats when its action row
  arrives, while focus is still on the strip); Search seats its field, which never arrives async,
  and Person keeps no self-seat for a landing to strand. Detail keeps none while a playback driver
  is composed (Play is its first seat and the landing does not move it); with none composed its
  first seat, before the item lands, is the watched toggle, which writes to the account once the
  item is there. The page owns that seat the way the Library owns its grid's
  (`DetailScreen::provisional`, set by a fresh open's `Enter`): every frame's `reconcile` answers
  `DetailScreen::default_elem` until the viewer acts at it: a key that moves focus, the pointer
  moving it, an activation (`activate`: OK or a click) on a landed page, a hold that opens the item
  menu, or, once the item has landed and the page has placed its seat (focus is on `default_elem`),
  any key-down, pointer, click, drag or wheel (the Library's rule, since a wheel or a hover on the
  focused control moves no focus for a `FocusMoved` to report). The item's
  landing, a later Also available landing and a restore that waits on a season or retires all move the
  seat by that one rule, so account safety never depends on a restore firing in the landing frame.
  Before the item lands, and in the landing frame before `reconcile` has moved focus off the toggle,
  only a focus move ends it: an OK there would let its press commit on the watched toggle, so an OK,
  a key that moves nothing, a wheel, a drag and a hover on the control already focused leave it the
  page's. **A fetch that settles with no item is its own page** (`DetailSlot::Failed`,
  `detail/failed.rs`): the page-placed `Failed` read-out with *Try again*, the hero row not drawn and
  none of its controls valid, so `reconcile` answers *Try again* before it asks `provisional` anything
  and an OK that reaches a hero control in the frame the failure landed on presses nothing. *Try again*
  re-sends the page's `RequestDetail` and re-arms `provisional` as a fresh open does, so the retry's
  landing does not leave focus on the watched toggle either.
- **The grid absorbs an index landing, the page shifts its scroll.** The Library's grid is a
  `cards::Grid` in `ScrollMode::External`: when the focused element's index changes with no
  `FocusMoved` (an insert or reorder before it) the grid moves its pop with the element and
  `Grid::landed_shift()` is the document shift that keeps the tile where it was on screen;
  `LibraryScreen` adds it to BOTH `scroll` and `scroll_target` on that tick, so the spring has
  nothing to chase. The publication of the landing (`GridPart::refresh`, staging, commit) stays
  the Library's.
- **Derive re-entry position, don't store it.** `Layout::seat_for_scroll` derives the focus seat
  from the restored SCROLL rather than a saved grid index: the server's hubs change subject
  between requests, so a stored shelf index can name a different shelf on return.

A press cancels on hover in the engine, not in a screen: `Input` cancels an armed pointer press
whose `hit` leaves its arm (`input_tests.rs`, `a_pointer_press_is_cancelled_when_the_hit_leaves_its_arm`),
so a screen reports nothing about its focus stop moving and none keeps a path for it.

A screen that builds a `TableView` ships a `fit_report` test over its REAL builder (extract a pure
builder that takes its inputs as arguments, as `preferences::field_form` and
`settings::root_form` do) across `i18n::SHIPPED`, asserting `TableView::app_fit_failures` is empty.
Text that comes from a server or a user is marked with the `server_*` builders so it is exempt;
never mark the app's own fallback strings. See `rust-modules/ui/src/AGENTS.md`, "Localization and shared reading
layout", for what to do when a string does not fit.

A page on a `ui::form::FormTable` (the Settings root, Playback / Audio & Subtitles, Language, the Legal index, Privacy & data and the item / account / more / track menus, the source list, the Alternate-sources panel and the Library menu)
focuses by IDENTITY: the element the engine holds, the `Fx::Remember` seat and the page's canon are
the row's `RowKey`, never its table index, so reordering the form moves no focus key. Such a page
answers `FocusMoved` with `family::form_focus` and draws through `TableScreen::keyed`; no screen keeps a parallel rows/actions vector beside its `TableView` any more (the Alternate-sources panel keys its rows by position, which is a dynamic list's documented key). A menu outside the Settings family has no `Dest` (an
uninhabited `Infallible`) and activates with `FormTable::activate`; it rebuilds with `set_or_open`, so a
vanished focused row reopens on the safe opening row instead of sliding onto a destructive neighbour.

Every Settings drill-down is a family-stack push through `family::form_activate` (a `Nav` row emits
`NavOp::Push`); a page never owns a private submenu or a `RoutePush` (grep-gated in
`settings_nav_structure_tests.rs`). A picker is its own page, `SettingsPage::Picker(PickerKind)`.

## The Watch Party pages (`watch_party.rs`, `watch_party/room.rs`, `watch_party/facts.rs`)

`docs/owp-session.md`, "The interface", is the map; these are the rules that bind a screen here.

- **A screen reads the view, never the protocol.** The pages read `ScreenInputs::watch_party`
  (`plx_appkit::watch_party::PartyView`) and nothing else about the room; `owp` is `[app]`'s alone. A press is
  `AppFx::WatchParty(WatchPartyReq)`, or `LoopReq::WatchWithRoom` for the copy it opens.
- **The page is a root of the Settings family** (`SettingsPage::WatchParty`, `WatchPartyJoin`): the family's
  surface, stack, crumbs and form helpers, presented by `LoopReq::OpenSettings`.
- **Inert rows take no focus**: a joining person's, the Now playing row's while it has no action. Rows that move (people) keep
  ordinal accessibility ids; every other row names itself.
- **A row's detail is one line in every language**: what does not fit goes to the page's sentence
  (`FollowCopy`), which the fit test in `watch_party_tests.rs` holds for all fourteen catalogs.
- **A typed address is an `AddressField`** (`address_field.rs`, shared with the Player HUD page): the field owns the
  text, the caret and the keyboard's raise and close; the page decides what an accepted or refused address does.
- **A new sentence goes into `sentences`**: the left column hangs under the longest one the page can show, and
  `every_sentence_the_page_can_show_is_one_the_left_column_hangs_under` fails for one left out.

## The Watchlist surfaces (page, catalog page, disc, menu rows)

`docs/watchlist.md` is the map; these are the rules that bind a screen here.

- **A screen asks, the application writes and pulses.** The Watchlist page, the Detail bookmark disc,
  the item menu and the catalog page name no store: a press is an `Action` / `AppFx`
  (`WatchlistAdd { hex }`, `WatchlistRemove(guid)`, `GoToCatalog(guid)`, `CatalogOut`) and
  `app::input::apply_item_action` queues the write on the Watchlist store and pulses the strip's
  bookmark tab. A screen flips nothing itself: the store's intent ledger flips the face and puts it
  back when plex.tv refuses, and the app hands the screen its new view-model either way. Never call
  `ChromeSnapshot::pulse` from here.
- **The catalog page is the regular Detail page of a title no server holds** (discussion #1659:
  `ContentArg::Catalog { hex }` mounts `detail::DetailScreen::catalog_page`; `catalog.rs` keeps only the
  rules it shares with the item menu and the app). It reads its title through `detail::Page` from the
  catalog store and never `metadata::current()` (a source test asserts it), and has no Play, Restart,
  Also available, Mark watched, extras or seasons: its hero row is the Watchlist pill (`Add to
  Watchlist` outline / `On Watchlist` filled). Its Cast & Crew are the catalog record's, and its two
  Related shelves (the collection and Related) the catalog store's related read: a title a server
  holds is that server's own card, with its real watch state, and opens its server Detail; any other
  is a catalog card (no server, its catalog id as key, no mark, no item menu) and opens its own catalog
  page. The collection's heading there is a plain shelf heading, not a link (`detail::collection::linked`).
  The Trailer button the board DetailNotOnServer draws is **omitted in v1**, an owner default (Q4).
- **Unknown membership draws the Add face.** Detail, the item menu and the catalog page all treat
  `Membership::Unknown` (list unread, plex.tv unreachable) as Off, because the add is idempotent; an
  item-menu card with no `Face` offers no Watchlist row at all, and neither does an
  `ItemMenuKind::Catalog` menu opened with none (Search's Plex Catalog row, while plex.tv's list
  cannot be read): a Watchlist tile's menu always carries its `On` face.
- **The menu captures identity at open.** `item_menu/watchlist.rs` builds a `Face { hex, member,
  kind, from_episode }` when the menu opens, so a membership flip behind it cannot change which title
  a row acts on. `ItemMenuKind::Catalog` rows are `Go to ...`, then Add or Remove; the menu opens on
  the go row, and Remove is `destructive(true)`. `Action::has_subject()` (not `!rk().is_empty()`) is
  the activation guard, because `WatchlistAdd` has no ratingKey.
- **The hero disc is second and unlabelled** (`detail/hero.rs`: `ELEM_WATCHLIST`, `HeroCtl::Watchlist`;
  the face, glyphs, `flip_frame` and the `Disc` that owns the membership, flip spring and press flag are
  `plx_appkit::watchlist_disc`, shared with Home's hero). There is one element id for both faces so focus survives a flip,
  it is always the circle width so it never unfurls, and it is not a focus anchor in full-trailer
  mode. Its guid must be `plex://movie|show/<24 hex>` or it is absent: `HeroSet::watchlist` is
  set from `catalog_hex_of_guid` and `hero_ctls` omits the disc otherwise. When the fill snaps and
  when it flips is `Disc::set`'s one rule (the first answer snaps; a change from a known face, or one
  answering the user's own press, plays the flip); a screen never copies it.
- **Home's hero carries the same disc** (`home/mod.rs`: `HERO_WATCHLIST_ELEM`, `HeroDisc`). A hero
  control's SLOT (`Located::Hero(slot)`: 0 Play, 1 Info, 2 disc, the `CtlPop` index) is not its
  POSITION in the row (`hero_slots`: Play, disc, Info); neighbours, the focus extent and the hit
  stops all go through `hero_slots` / `hero_rects`. The disc exists only for a hero row with a known
  catalog id; the application feeds `set_watchlist(hex, membership)` for the title shown, and `HeroDisc`
  keeps only which title the shared `Disc` is for: a rotation `reset`s it onto the new face, and the
  same title's change is `Disc::set`'s rule.
- **New widths, rungs and ids come from the existing systems.** The catalog page's 36 px board line
  is drawn at `HEADLINE` because the type ladder has no 36 rung; where a board and the shipped
  tokens disagree the tokens win and the difference is reported, not patched in with a literal.

## Building a card page

A new screen that shows media cards is a `plx_ui::cards::Stack` page; `collection.rs` is the
smallest worked example.

- Implement `CardSource<H>` (`len`, `elem`, `index_of`, `art`, `label`; the rest default) once per
  section's content, over a borrowed view of the store.
- Implement `StackPage<H>` on the page's content type. Required: `type Key`, `type Cards<'a>`,
  `revision` (a counter that moves whenever anything the sections read moves), `sections` (the
  `SectionSpec`s, in order), `fallback` (the order focus falls back through when a section empties)
  and `cards` (a section's `CardSource`, `None` while it has no content). Optional hooks: `pending`,
  `recover`, `card_has_menu`, `elem_of`, `plain_len`, `plain_elem`, `plain_name`, `plain_a11y`, `plain_step`, `focus_rect`,
  `element_rect`, `seat_override`, `reveal_margin`, `shelf_foot`, `shelf_foot_open`, `reveal_foot`, `wide_extent`, `plain_group`,
  `reveal_with`, `draw_heading`, `custom_draw`. Stacked shelves are adjacent sections and the air
  under one is its `shelf_foot` (Search, Person, Live TV), never a `Custom` gap section between two: a shelf's
  caption stops short of the next shelf's lifted heading, which `Stack` reads off the section that follows.
- Hold the `Stack` in the screen, feed it every event with `stack.on(&page, ev, cx, fx)` and draw
  through `stack.view(&page)`. Get `Focusable` from `plx_ui::focusable_via_view!`
  (`focusable_via_view!(Screen, H: [Bounds], view)` for a screen generic over its host).
- Opt into the hold hint with `Stack::hold_hint()`; `card_has_menu` says which cards a hold
  actually opens a menu on. The hint is once per INSTALL per surface (`plx_ui::hold_hint::Surface`: a card, and Detail's season pill, which takes a shorter dwell); the screen only names the surface and focus in `HintInput`, and the application persists what was taught (`app/hint_taught.rs`, the `hold_hint_taught` Install preference).
- Register a conformance mount: a `cards_harness.rs` child module of the screen exposing
  `mount` (see `collection/cards_harness.rs`), and a row for it in `table()` of
  `cards_conformance_tests.rs`; the shared drivers live in `ui/src/cards/conformance.rs`.
- A screen never names L0 (`CardRow`, `GridPop`, `GridBands`, `cards::paint_visible`, ...): the
  `cards` gate in `ci/check-deps.sh` fails it. Everything a layout needs is re-exported from
  `plx_ui::cards`; which cards the grid actually paints (the Library's poster lookahead needs the
  rows it does NOT) is `Grid::painted`.

## Verifying a screen change

Captures are the check — see the `ui-sim` and `which-tier` skills, and `../../ui/src/AGENTS.md`'s
"When you're done". **Never add unrequested visible UI elements** (labels, captions, hints, glyphs)
without owner approval or design-spec backing. Two traps specific to this directory:

- A screen's `name()` is the heartbeat word and must stay byte-identical to the route word the
  test manifest selects on (spec §15.3). Renaming it silently unselects every fps scene for that
  screen.
- The person page's bio provider 401s on an injected token, so a headless boot cannot reach it —
  sign in, or drive that leg a different way.
- When an intended UI change or `SCREEN_SHAPES_PIN` move causes the two live V13 replay anchors
  (`v13-owned-input-content`, `13-by-id-filmography`) to diverge or refuse, re-record them in the
  same PR (`tests/focusfp.sh --rec --only 12,13`, documenting attribution) and run `make check-replay`.

## Under posters settings page (library redesign)

`SettingsPage::UnderPosters` (ScreenId 113, `settings_under_posters.rs`) is pushed from Settings >
Libraries (`root_form`'s `libraries` section declares its rows). The page has five rows (Title, Movie details ›, TV show details ›, Sort value, Reset), with Reset disabled when all values are at their defaults. Each details row carries its ticked parts on the right (their names joined with " · " in the line's fixed order, "Nothing", or a count such as "4 details" once the joined names pass `NAMES_BUDGET_CHARS`). The page draws the shared picture slot (`RootPicture`, also drawn on the Settings root and on both pickers): one movie poster on the left and one show poster on the right (250 x 375 tiles, 410 apart), each demonstrating the stored selections and each the first poster of its kind (with a poster path) in the WIDEST cache the Browse store holds (`DirectoryView::kind_poster`: the current library's listing and shelves, then every other library's retained rows and shelves), so a last-opened Movies library still shows a real show (a kind the cache has none of is asked for as its library's hubs by `PosterAsk`, from this page and from the Settings root while its Under posters row has focus, until the poster is there or `DirectoryView::kind_shelves_published`); a kind with no art anywhere draws `widgets::absent_card` (the never-sentinel absence ground, uncounted), never `Art::Poster(None)`, which is a skeleton the frame-dump harness refuses; each tile wears its KIND over it ("MOVIE", "TV SHOW": the catalog's `browse.kind.movie` / `browse.kind.tv_show` drawn by `plx_ui::table::draw_caps_label_aligned`, the section header's caps, centred over the tile in `TEXT_READING`), a bold title line above the details line when Title is On, and details in the 380 px preview column, wrapping to two lines if needed. The picker and the picture both use an example for a selected fact the poster lacks. A focused library poster still uses the focused-title marquee (`card_row.rs`); **the column of the kind that is not being chosen is dimmed to the design's `dim`** (`plx_ui::follow_copy::DIM`, 0.45, from `Sv2s-P2-Details`: on the page the kind of the OTHER details row, in a picker the other kind, both at 1 on the root and on Title / Sort value / Reset), caption, tile and lines together as one group on the shared appear spring (`ColumnDims`); it is not the disabled control state. No frame, no clipping and no caption such as "Sorted by Year" or "The library you last opened" (those locale keys were deleted). Each details row pushes `SettingsPage::UnderPostersDetails(PosterKind)` (ScreenId 114, `DetailsPage` in the same file, shared by both kinds), the picker of that kind's details parts: one section, "Show under posters", with a row per part (a movie: Year, Length, Genre, Video quality, Age rating, Score; a show: Year, Seasons, Genre, Age rating, Score), a check mark on the ticked ones and a sample of the part on the right. OK ticks or unticks the row and STAYS on the page (the write goes through `PreferenceCmd::Choose`); at most four are ticked (`DetailParts::MAX`) and with four ticked the unticked rows are DISABLED through the shared `FormSection::disabled` (focusable, inert to OK), their sentence beside the table saying why. The parts are `plx_base::detail_parts::{DetailPart, DetailParts}` (fixed line order, kept to what a kind offers by `for_movies` / `for_shows`); the stored setting keeps the retired single-choice ladder only as the migration source and as the downgrade key (`UnderPostersLadder`). The caption band stays shut only when Title is Off and BOTH part sets are empty (`CaptionPolicy::show_details` is the show's own set). `settings::caption_policy_of`
maps the stored `UnderPosters` to the ui `CaptionPolicy`. **EVERY poster tile reads that one policy through
`registry::captions`** (`policy_for(&ScreenInputs)` from the host's effective frame capture; `TEST_UNDER_POSTERS` is a fixture input only, `label()` the one builder of a focused
poster's `[title, details]`, `shelf_label()` for Home's and Recommended's shelves): the Library grid, the Collections page, the Watchlist,
Home's shelves, Recommended's poster shelves, **Search's poster rows** (Movies, Shows, Collections; a result from a server that is not the
household's own is credited after its details line, `CaptionFacts::source`), **the person page's filmography**, **Detail's Related and
collection shelves** and **the Collection screen's members** (an episode member's poster already prints its "S3 · E4" mark, so its caption names the show instead: `CaptionFacts::address_on_art`). The Library's movie, TV show, Other Videos, season and episode grids are the exception while they show their sort value (Sort value On, sorted by something that has a value for that kind of row): it draws the one value line described below instead. A grid page otherwise hands its grid the policy through `StackPage::caption_policy`
(Stack hands it to a `Body::Shelf` as well as a `Body::Grid`); Detail owns its shelves and sets the policy on Related and the
collection each step. **Landscape tiles and headshots are not posters and do not read it**: the Library's Episodes and Other Videos primary listings, Search's Episode stills and Person
headshots, Detail's Extras and Cast, and Home's and Recommended's landscape EPISODE and personal-video rows (not their Continue Watching decks, below) keep the legacy block under every setting (both landscape grids are handed
`None` for their policy, so their band is the legacy 114 px one the two-line label needs; the one thing that replaces that block is the
sort value line while either view shows one, below; every landscape block is made by `captions::still_block`: `still_label` words an episode's, `video_label` words a personal video's, Extras hand theirs in). A shelf is
handed the policy (`Shelf::set_caption_policy`) and reserves,
opens and reveals its band from `caption_policy::band_h`; a tile that carries a state keeps it (a Recommended poster deck's
time left is its details line, a filmography poster's character is its details line, a Watchlist title's release date or
"Server offline"), and with Title Off and both details lines (movie and show) set to Nothing no band opens (a shelf that mixes kinds, Home's, Search's, Watchlist's, holds the room for either kind's line; a Library grid lists ONE kind, so `Library::grid_policy` narrows the policy to that kind's own line with `CaptionPolicy::only` before `band_h`: a Movies grid with Movie details Nothing opens no band whatever the show line says) (a state line is dropped with the details line, a started movie's time left and a collection's size included), **except the Watchlist's own status words** ("Coming 12 Mar", "Not on your servers", "Server offline": `captions::label_with_states` shows them with no part ticked and `captions::status_policy` opens the band for them) **and Recommended's Continue Watching poster deck** (the owner's 2026-10-22 call): its progress line is the tile's state and is always shown, Nothing included, so that shelf is handed `captions::deck_policy(policy)` (`shelf_label` words its tiles by the same value) and keeps a one-line band (two with the Title On), per shelf so it never changes as focus walks the row. **The landscape Continue Watching deck is not that, on Home and on Recommended alike** (one object, one look: `RowStyle::STILL`, `Row::still_deck` / `hub_style` / `shelf_pitch` on Recommended): it is landscape stills handed `captions::NOTHING_UNDER_STILLS` (no band under them, `shelf_label` returns no label for them), and the tile's status (`S2 E4 · 38m left`) and bar are drawn BELOW the still as its one footer line (`ui::still_footer`), fading out in place via `still_footer::FooterFade` when focus is elsewhere (shown on Home's hero page and whenever the deck row itself holds focus, and on Recommended only while the deck row holds focus). **Both landscape Continue Watching decks (Home's, Recommended's) draw their footer with `tile_facts::deck_overlay` (the cue from `deck_press()`) and draw SHOW art, never the episode's still**: a card opts in with `tile_facts::for_deck(item, &DeckKeys)` (`DeckKeys` = the cover and composite store keys, built once per row with the row: Home's `HubProjection::deck`, Recommended's `Basis::deck`; a library grid or any other shelf never builds them), so `ui::card_art::pick` walks Plex's cover, our composite, then the show's background in type, then the still, then the poster, and the footer carries the `S2 E4` tag and the status only: the title is drawn ONCE, in the art (in type at the logo slot when neither cover nor composite exists, by `still_overlay`). The detail page's episode strip does not opt in and keeps the still.
**One rule for every kind of tile: a line the setting turns on is never drawn empty** (`caption_policy::caption_lines`): the title line is the name a reader
knows the tile by (`tile_facts::caption_facts`: a season by its SHOW, an episode by its own title, a show or movie by its title), and a
tile that has none of the ticked parts' facts (a season has no length, often no genre or rating) says the tile's identity instead: a season "Season 6" (its own title,
else "Season N", else "Specials" for the season numbered 0), an episode "S1 · E8" (the app's ONE address spelling, `fmt::episode_address`), a show or movie its year, a collection its size, and for an episode, movie, show or collection
with not even that the KIND word ("Episode", "Movie", "Show", "Collection") as the last fallback, so no band opens over nothing and no per-tile band is needed (a per-tile band
would move the rows below it as focus walks a row). Home's season tiles ("Recently Added TV") and the Library grid's seasons read it the same way; the
Library grid's episodes keep their own wording (title and release date). **A collection follows one rule on every surface**: its details line is its
size under every set of parts but the empty one, the Title switch governs its title line, and a name its face cuts (`registry::tile_facts::face_cuts_name`) rides the details line
("Name · 7 films") when the title line is off; the Collections page has no caption transform of its own. The Library page is the full grid under one
header row (`library/header.rs`); the hub shelves live on the Recommended page (`library/recommended.rs`), which the header's Recommended control pushes. The header's right cluster is the board's: Collections › and Recommended › are places (a chevron), a divider (no stop) separates them from the sort control, which is the sort icon, the chosen criterion and a down chevron; "Sort & Filter" is the control's name, the identity the row's swap matches it by, drawn nowhere: not on the control and not as a heading (the menu's own headings are Show, Sort and Filter; library navigation and management live in the separate ellipsis menu; "Sort & Filter" itself is never one). The criterion has no reserved slot (the control ends at the row's right edge and the places slide as its width changes while the control keeps its right edge and its chevron, the old criterion fading out at its own place and the new one in at its own; only the library names' budget is sized from the widest criterion), and the Collections page's Sort and the Watchlist's control are the same `HeaderItem::sort_control` (`plx_ui::page_header`; the Watchlist's criterion is its sort alone, a Type or Show filter shows as its "N of M" read-out, and its row begins the same `HeaderSwap` from `SharedRow::get_replacing`). Once the page is scrolled the shared capsule carries the sort too ("Films 1,284 · Date viewed": `LibraryScreen::sort_value`, the string the control shows, queued edit included, handed to `scroll_chrome::capsule_parts` as its criterion; library and criterion in the primary ink, the count at 50% white (`theme::COUNT_FILTERED_INK`) and the dot at 90% white (`theme::TEXT_SEPARATOR`), the capsule as wide as its pieces).

The **Sort value** switch is also in `UnderPosters` (`sort_value`, saved per profile, On by default and
stored as its Off state, so everyone starts On). While it is On and a movie, TV show or Other Videos library's movies, shows, videos, seasons or episodes (never its Collections) are
sorted by something that has a value FOR THAT KIND OF ROW (`registry::sort_info::shows_value(kind, key)`: not Title, Random,
the compound Show order Seasons and Episodes default to, or a sort the table does not word for the kind), every card shows
the value it is sorted by on ONE line under it
(`registry::sort_info::label`, drawn by `plx_ui::card_row::draw_sort_value`) and no title or details
line: CAPTION 24 regular at 80% white centred on the card's axis at rest (a poster's or an episode still's), bold white under the lifted
card when focused (a two-texture crossfade on the lift's own pop factor, so it snaps when the lift
does), rows 60 px apart (40 otherwise) with the focused row opening 26 px. The Library reads the
switch and the sort in `sync` (`LibraryScreen::values`, from `shows_sort_values(kind, listed, ..)`: the section kind and the
listing map to the row kind the listing holds, `value_row_kind`) and gives the layout and the grid the same
answer (`Layout::with_value_line`, `Grid::set_value_line`); with the switch Off, or a Title/Random
sort, the grid draws as it did before (an Episodes view keeps its legacy two-line caption and 114 px band). The Title switch does not change a value's band: the
value replaces the title and the details line, and the focused row opens 26 px whatever the Title switch says. Other poster surfaces keep the Title/Details policy
above. The values are Plex's own facts from the listing (no request is added): ratings as a
percentage beside the provider's mark (the shared `captions::rating_mark`, hung left of the number so
the number stays on the axis), `2h 14m`, `4K` with `+1` for a second version, `62.0 Mbps`, plays with their noun ("14 plays", "1 play": the
catalogue's plural message), the content rating, the year, for a show the episodes left to play ("9 episodes", the
catalogue's `browse.detail.episodes`; a show with none left draws NO line, while its slot keeps the 60 px pitch; a season is worded for the same count, its dates added and viewed and its plays), and dates as Today, Yesterday, `27 Oct` this year or `Oct 2024` otherwise,
in the interface language's month names (an English TV numeric-format locale does not override
Russian month names). Every space in a value is a no-break space; an empty value says what it means at 50% white and never bold:
"Never" under Date viewed and Plays for something nobody played, the en dash only for data the server did not send
(a show's Last episode added, `episode.addedAt`, is such a gap: the listing carries no date of its latest episode, so that sort is not worded and
the grid keeps its captions). **A sort the listing carries no fact for, for that kind of row, is not worded and shows NO line at all** (its rows stay 40 px
apart, its captions stay): never a column of dashes. The dash is for the one item of a worded sort whose fact the server did not send. An
episode is worded for every term a movie is, from its own row (its air date, never the show's; the two scores; length; plays; dates; media), a season for
Date added, Date viewed, Plays and Unplayed, a collection for none. A real PMS lists for Episodes the Show order, Release date, Critic and Audience rating,
Date added, Date viewed and Random (all but the Show order and Random read), and for Seasons the Show order and Random alone (`docs/pms-api.md`, "Sort[]"). The
episode view's cards are 4 columns wide, wider than a poster, so no value gains a truncation risk there; the fit test runs both widths in every shipped language. A line that does not fit drops its `+1`, then its mark, and is never cut. **Today is an
input, not a read:** a screen reads no clock and fetches no date; the application's loop publishes the
calendar date once per frame (`Bridge::publish_today`, read from the platform at most once a minute through
`app::clock::today`, the loop its one caller) and `LibraryLike::today` hands it in from the frame's views,
and `CaptionCache` keys its labels on it so "Today" rebuilds at midnight. **The time of day is the same kind of
input:** the loop publishes one clock reading per frame, the wall-clock instant and the zone's UTC offset at it
(`Bridge::publish_clock`, from `app::clock::reading`, whose date and offset are ONE per-minute zone read; the offset
is absent where the zone cannot be read, and then there is no `Wall`, while the Live TV store still takes its `now` from
the same instant), a page receives the `Wall` as `LiveTvLike::wall`, the player on `HudModel::wall` (the app's `hud_model` copies the published wall into
the model it sends, so the screen has no second route to it), and every clock face, "22m left" and progress fraction is derived from them by the pure
`plx_ui::fmt::airing_line` / `left` / `frac` (each takes the `Wall`, and decides through `plx_ui::fmt::phase`; `None`
under a replay: no clock face, never a guessed one). **The words are never cached in a published fact:** the player's
live info keeps the guide's raw begin and end and the HUD words the airing at draw, with the screen's
`clock_fingerprint` following the airing's phase stamp so a frame is owed when the minute turns. The Under posters page's picture
illustrates the mode as a library sorted by Year while the Sort value row has focus: each sample's own year
(through `registry::sort_info::year_value`, the Year sort's own wording) replaces its caption lines (`RootPicture::sorted`; the details pickers never preview it). The picture never adds sort choices.

## The Library's rail: letters for a title sort, bands for a value sort

`library/rail.rs` (`RailPart`) is ONE rail with one logic: an element is a place in the listing (`starts`, the index
of its first item), an element no item starts is dimmed and skipped by focus, moving focus inside the rail scrolls the
grid to the element's first card at once (`LibraryScreen::follow`, no OK), the grid has no focus while the rail has it,
and Left returns to the grid. A title sort (ascending) has the A-Z letters (`ListingView::rail_available`); a sort with
a value ladder has its BANDS (`ListingView::bands_available`: rating `95% 90% 85% 80% 75% <75%`, duration `3h+ 2½h 2h
1½h 1h <1h`, unplayed `12+ 10 8 6 4 2 1`, plays `10+ 5 3 2 1`, and the CALENDAR sorts: date added, date viewed and
last episode added (newest first only) read `Today Oct Sep ... Jan 2025 2024 ...`, release date reads `2026 2020s
2010s ...`), never both. A calendar rail needs the day, which the Library's ask hands the data layer
(`LibraryLike::today`), and its bands follow it: a day turn re-plans them, and the previous day's bands stay on screen
until the new day's are read (`SecState::shown_bands`), so a focus seated in the rail is not lost to a gap; a key the new
plan no longer holds is seated on the first band with films (`RailPart::reconcile`), never on an empty one. What differs:

- **Labels** are `library/rail_bands.rs`, built from the data layer's `Mark` tokens with `fmt::percent`, the locale's
  numbers and the catalog's `library_rail.hours` and `library_rail.hours_or_more` (the language's own short hour unit,
  spaced as `core.duration_hours` spaces it, `½` for a half hour). `<` is written by the code, and so is the `+` of the
  count ladders (`12+`, `10+`); the Duration ladder's `3h+` is `library_rail.hours_or_more`, a catalog string, so a
  language can put the `+` after its own unit. A calendar band is `library_rail.today` (the word under a poster, or
  its abbreviation where that is too wide for the column: French `Auj.`), a month is `LocaleContext::month_short`
  (the stand-alone abbreviation), a year is its plain digits (never the grouped `locale.number`) and a decade is
  `library_rail.decade` over the digits of its first year and the last two of its last (`{decade}` and `{end}`; the
  English entry lists `end` under `"optional"`, so a language reads the ones it needs): `2020s`, `2020er`, `años 2020`,
  `lata 2020.`, `2020-е`, and `2020–29` for a language whose phrase does not fit (French `années 2020` is 137 px;
  Hungarian's suffix alternates by vowel harmony, `2020-as` but `2010-es`). The widest label the column holds is
  the track limit less the least pill air each side (116 px at `MICRO`), so a new language's Today and decade
  strings are checked against it by `rail_bands`' fit test, which loops every family of every shipped language
  through the real measure. Focus identity is the token, not the text.
- **Geometry** is `layout::BandRows`: centre x 1834 (the letters keep 1844), rows 40 px apart (the letters' pitch is
  `layout::rail_pitch`: 32 at most, squeezed toward 26 for a long alphabet), the first
  at the grid's top (244), `BAND_STEP_GAP` extra before the rows a scale change names (`rail_bands::steps`, from the
  marks: between a month and a year, a year and a decade, in either direction of the sort; `Today` is on no scale, so
  `Today 2025` on the first of January has none), the
  track as wide as the widest label plus the pill's 12 px each side (never under the letters' 44, never into the
  posters: a label wider than the limit allows 12 each side gives air back, `layout::band_pill_pad`, down to 4).
  A calendar rail can hold some 35 rows (twelve months and every year back), more than the column's
  window: it scrolls in whole rows, the driving band one row clear of both fades, like a long alphabet. The grid
  does not move for it.
- **Ink**: a band that holds items is `TEXT_SECONDARY`, an empty one the same at 25%, the CURRENT band (the one the
  grid's card is in, none when the card is among the items the sort leaves without a value, which lie before the first
  band or after the last) `TEXT_PRIMARY`, and the focused band wears the white focus pill (38 high, built with
  `widgets::focus_pill`, filled as the letters' disc is). There is no position bar or marker.

## The live player: banner, debounced zap, BACK to the channel left (Live TV PR4)

A live channel has **no transport**. `PlayerScreen::hud_drawn` and `hud_up` are `false` on a live session, so the
scrubber, the control row, Info, Chapters and the track menus are not drawn and cannot be reached; what is drawn is the
art ground and the banner (`player/live.rs`), and what a key does is `PlayerScreen::live_key`, ahead of the VOD ladder:
CH+ and CH- (`consts::page_dir`: PageUp/PageDown and wcodes 300/301 and 480/481) step the zap — D-pad Up and Down no longer zap and, like Left and Right, only raise the banner; OK toggles play/pause (`PlayerReq::Transport(None)`) and raises the banner; BACK and STOP leave in ONE press at every phase
(the debounce, buffering, playing: the VOD transport's hide-first BACK never sees a live channel), and drop a zap still pending so no tune follows the exit; the digits 0-9 open number
entry (section below); Play/Pause and EXIT fall through to the ladder as before. A failure read-out still owns the frame
first, as on any playback. VOD input is untouched: every VOD player test passes unmodified.

The decisions are three named phases in `player/zap.rs`, pure, stepped from keys, the Tick and the app's addressed words
(`Live::press`, `reveal`, `started`, `refused`, `leave`, `cancel_zap`, `jump`, `tick`; no clock read, no session read): **`Zap`** (`Idle`,
`Pending` while presses are collected, `Tuning` after the ask until the session shows the target's first frame) with a
600 ms debounce (`DEBOUNCE_MS`) and ONE `PlayerReq::Tune` per run of presses, named by the channel's identity. Its events
are `Step`, `Jump`, `Tick`, `Session`, `Refused` and `Cancel`, all in the table at the top of `zap.rs`: a window that closes on
the channel already playing (CH+ then CH-, or a full lap) ends in `Idle` and asks for nothing; a tune the app took no
request for ends the zap on **`AppMsg::LiveTuneRefused`** (sent by `app::playback::tune_live_channel`'s refusal arm), never
on an inference from timing; BACK / STOP are `Cancel`. **`Art`** is driven by one `ArtEvent` a frame (`Zapping`, `NoFrame`,
`Frame`): `Waiting` before anything is known, `Covering` from the first press and while the stream has shown no frame yet,
`Fading` once one exists, then `Settled`: a later stall or rebuffer never brings the art back, only a zap does. It is drawn by
`plx_ui::art_ground` (the target programme's art over the video plane's hole, scaled 1.08 at 0.85 brightness: one textured quad of a blurred copy made once per
image (`art_fit::Derive`, requested with the art, `tex::resolve_art_on`), never the live glass, so it is as soft over a
bound video plane as anywhere; art with a clear ground stands on the app's flat ground: never black). **`Banner`** (`Entering`,
`Shown { until }`) is raised on every stream the app starts (`AppMsg::PlayerStart`, through `Live::started`), on every press, and on
D-pad arrows and OK; `Entering` is the page's first state, before it has a clock (the `PlayerStart` of the first mount is
sent before the page exists), and its first frame stamps the deadline. It is held while a zap is in flight or no picture
is there, fading .35 s after four seconds: `appkit::player_hud::live::SHOW_MS` / `FADE_MS`, declared values of the banner, not
`LINGER_MS`. The lineup the zap steps through is `PlayerLike::lineup` (a provided method; the app answers it with the store's
view) and the banner's placement is the HUD package's `layout.live` (`Compiled::live`, format 1.2). The page's one
live predicate is `plx_media::route::is_live(ps)`; `HudModel` carries no live flag. The tests are `player/live_tests.rs`,
`zap.rs`'s own and, through the real loop, `src/app/livetv_routing_tests.rs`.

**BACK lands on the channel left.** `app::playback::exit_player` names the channel the session was tuned to before it
stops it and tells the page the player was launched from (`bridge::seat_live_channel`, `AppMsg::LiveTvSeat`, a covered
page still receives an addressed command); `LiveTvScreen` keeps it and, on `Enter::Restored`, seats that channel's card:
its Recent tile, else its On now poster, else its Channels tile (`left_elem`); on the Guide scope the channel's row, at the
cell of what was airing, with that row's page showing. OK on that card tunes it again.

**The Guide's window scrolls by half hours.** `Mode::Guide(Board)` carries the board and the board its window, `Window::Live`
(the half hour before now, rolling with the clock) or `Window::Ahead(start)` (held where the reader moved it). RIGHT past a
row's last cell, or LEFT past its first, is handed to the screen (`EdgeRule::Screen`) and moves the window 30 minutes later
(as far as the server has guide data: a window that would hold no programme is refused) or earlier (never before the live
window); the store is told how far to read (`LiveTvCmd::Reach`, the window's end and a step) and releases it when the page
leaves. BACK first returns a scrolled window to the live one; a scope chosen and a restore from the player open on it too. A
frame with the instant and no zone offset still lays the board out (`H::instant`) and only omits the clock words.

**A channel's guide row is ONE list** (`plx_plex::plex::livetv::Airings`, `Channel::airings`): every programme the guide read kept in start order
(those that ended after the window's earliest start, which is the half hour at or before now, the one on now, and those to come), with the one on
now a position in that list, readable only through `on_air()` / `now_title()` / `begins_at()` / `ends_at()`; there is no second copy of it
to disagree with the list. The board turns each programme in the window into a cell (`Board::cells` holds its place in the row), so a programme that
has already ended but still overlaps the window is a cell the grid shades as aired. **OK on a cell tunes the channel when its programme is on
by the wall clock** (`Board::tunes`, whichever of the row it is), so OK on an aired programme is spent while another is on, as on one not begun; the
unscheduled cell tunes, and so does any cell of a row with nothing on air and nothing ahead (every cell aired: the stale-read and the
aired-only rows), so no row is left that cannot be tuned. A programme the guide gives no end is a cell to the next one's start, else the window's end. Focus lands on what is airing: the board is entered, a move from an unscheduled row goes and the player's return seats
(`left_elem`) the cell on now (`TimeGrid::entry` / `land`), never merely the row's first cell, which may have aired.

## Number entry (Live TV PR5)

A digit typed on the What's on page, the Guide or over the live player opens **one registered surface**, `AppArg::ChannelEntry`
(`channel_entry_panel.rs`, canon tag 16, page id 33, namespace `channel_entry`): a top-right panel on the safe frame
(`ui::popover::corner_panel`: right 96, top 54, 560 wide) with the typed number, a window of five rows on `TableView`'s
lineup face (`TableView::lineup`, `Row::lead`: the number in its own column, the station beside it) and "+N more" under
the window. **What it decides is one pure machine**, `channel_entry::NumberEntry` (`Fresh`, `Typing`, `Done`; events
`Digit`, `Moved`, `Touch`, `Ok`, `Back`, `Tick`; one effect, `Seat`, `Tune` or `Leave`; time passed in): the digits
narrow the lineup by PREFIX of each number's DIGITS (`6.1` is `61`: there is no dot key; the row shows `6.1`); a prefix that fits exactly ONE channel tunes at once, anything else only seats the highlight
(the exact match, else the first that is not on screen) and waits `IDLE_MS` (2.5 s) after the last key, which restarts on
every key; OK tunes the highlight, BACK closes with no tune; the channel already on screen is tagged "Playing" and never
retuned. The panel reports a choice as `AppMsg::LiveChannelPicked` to the instance named on its argument and starts
nothing itself, so a pick takes the host's own tune path: the page's `ContentReq::Play`, and over the player
`ZapEvent::Jump` (`Live::jump`), which makes the ONE `PlayerReq::Tune` on the next frame with the banner and art
following, exactly as a zap. The page opens it as `ContentPanel::ChannelEntry` (`Style::Compact`); the player asks
`PlayerReq::OpenChannelEntry`, presented as `Style::PlayerPanel` (`bridge::open_channel_entry`), which leaves the host
live so the video plane keeps presenting under it, and the digit drops a zap still pending (`Live::cancel_zap`).
Its ground is derived from that style: `Ground::Menu` with `Scrim::over_host(DIM_COMPACT)`, so over the page the
container owes the dim, the field latches and the panel is glass, and over the player nothing latches and it is the
sheet with no dim on the picture (and `popover_glass` never draws glass on a video-plane frame).
It is one surface however many keys ask for it: a request for a panel that is mounted is refused (the key reaches it as
input), and one for a panel whose `Present` is still parked for this frame's commit is folded into the parked argument
as one more opening digit (`bridge::present_once`, `Dispatcher::parked_present_mut`, `AppArg::absorb`). A panel dismissed
from outside (a press that misses it) hears `Closing` and stops acting, so its timer cannot tune afterwards.

## Browse (Live TV PR7)

The scope row's third stop (`Scope::Browse(Filter)`), a grid of programmes under it (`livetv/browse.rs` is the pure half, `livetv.rs` the page).
**The filter is the scope's own**: the scope carries it, so the filter exists exactly while Browse shows and no other scope can hold one
that disagrees with the set on show; the filter control's menu (`livetv/filter_menu.rs`, `AppArg::LiveTvFilter`, canon tag 17, page id 34,
namespace `livetv_filter`, opened as `ContentPanel::LiveTvFilter`) REPORTS a pick (`AppMsg::LiveTvFilterPicked`) and the page changes the
filter on that message alone (`LiveTvScreen::pick_filter`), rebuilding the set at once. The control is the row's last stop, drawn as the Library's sort
control (`HeaderItem::sort_control`), with "3 of 16" (the Library's own `library_header.filtered_of`) before it while a filter narrows what is on.
**A card is a programme**, not a channel: `browse::shown` lists one per programme of a channel's guide row (`Channel::airings`, in channel then
start order; one that has aired is no card under any filter), and what a programme IS right now is `browse::stand` (the clock and its own times, never where the read put it). The rules:
On now = begun and not over (an airing with no known end is on while it has begun); Just started = on and at most 10 whole minutes in; Ending soon =
on and at most 15 minutes left (whole minutes, rounded up; an open-ended airing is never ending soon); Later today = not begun and before the end of the
local day (`browse::day_end`: the next local midnight from the frame's zone offset, the UTC day without one). The count reads "shown of on now" for the
two narrowing filters only. The set is rebuilt by `Page::sync` when the store, the scope or the day changes and when the clock reaches the first instant
anything can change (`browse::next_change`: a start, ten minutes after it, fifteen before the end, the end), so the grid follows the clock with no event.
**A card's element is its programme's** (`Idents`, `livetv/idents.rs`: server, DVR, channel key and start, allocated the first time it is shown, counting up from
`BROWSE_FIRST_ELEM`, never reused in the page's life and not capped, looked up by borrowing the channel's strings; when the local day turns it forgets the
programmes that began before the previous day and are not on show), so the focus follows the programme across filters, clocks and refreshes. A focused
card that leaves the set (`StackPage::recover`) goes to its channel's card, else the one where the channel would stand (`browse::seat_for`); with nothing
shown it falls to the filter control (`Mode::BrowseNone`, the empty read-out under the row, the control the one stop). OK on a programme on air tunes
its channel (the page's play path) and does nothing on a later one, as the Guide does; BACK from the player seats the card of the programme tuned
(`left_elem`, the same rule). Later today asks the store to read to the end of the day through `LiveTvCmd::Reach` (the Guide's own re-read path; the
other filters ask for nothing): that far read is made once when the reach grows and again every window step (30 minutes), while the scheduled refresh of what
is on now asks the live window alone and keeps the far programmes the last far read answered (`data/src/livetv.rs`, `merge_far`). The grid is the shared `cards::Grid` (six columns of `RowStyle::PROGRAMME` posters on the Library's 280 pitch from y 244) and
the row above it **rides the page as the Library's does** (owner decision 2026-11-27; `library/header.rs`: "the row scrolls away with the page"): from the second row
it scrolls off with the grid and the top bar tucks through the one `scroll_chrome::Handoff`, and UP from the first row reaches the filter and the scope row and scrolls the
page back; the control it opens the menu from is the opener lift's (`redraw_opener`, shifted by the page's scroll). The row is built with `SharedRow::get_replacing`
and a `HeaderSwap`, so the filter word and the count dissolve; the filter menu is a host of the shared `plx_ui::menu::Menu`, built by `Menu::from_header_pill` as the Watchlist's Sort & Filter menu
is: a pick is reported to the page and the menu stays up with the check moved. The next row stands under the focused row's label
band as every shipped grid's does (`caption_policy::BAND_TWO_LINES`, 112: y 731), not at the board's 735.

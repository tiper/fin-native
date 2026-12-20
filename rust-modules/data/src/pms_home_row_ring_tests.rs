//! Home's row ring: every row keeps a descriptor, cards are held for the rows the screen holds,
//! and a row coming back is read again where its window began.

use super::*;
use super::test_support::*;

const ROWS: usize = 400;
const DEEP_ROWS: usize = 170;
const CARDS: usize = 12;
const RETAIN_CARDS_MAX: usize = RETAIN_ROWS_MAX * MAX_SHELF_ITEMS;

fn pageable_shelf(slot: u16, row: usize) -> Shelf {
    let keys: Vec<String> = (0..CARDS).map(|c| format!("{row}-{c}")).collect();
    let mut sh = shelf(slot, &format!("Row {row}"), &format!("x.{row}"), &keys.iter().map(String::as_str).collect::<Vec<_>>());
    sh.key = format!("/hubs/sections/1/{row}");
    sh.end = CARDS;
    sh.more = true;
    sh
}

/// A row whose key the pager does not read: a playlist's items.
fn opaque_shelf(slot: u16, row: usize) -> Shelf {
    let mut sh = pageable_shelf(slot, row);
    sh.key = format!("/playlists/{row}/items");
    sh.end = 0;
    sh.more = false;
    sh
}

/// A pageable row that has not been compared with its listing: its preview may be a random sample.
fn unprobed_shelf(slot: u16, row: usize) -> Shelf {
    let mut sh = pageable_shelf(slot, row);
    sh.row.mode = paging::RowMode::Unprobed;
    sh
}

/// A Home of `rows` pageable rows from one registered server, published through ARC retention as
/// a real landing publishes it.
fn ring_home(rows: usize, make: fn(u16, usize) -> Shelf) -> (Owner, ServerId) {
    plx_plex::plex::reset_servers_for_test();
    let id = plx_plex::plex::register_for_test("ring", "127.0.0.1", 9, "synthetic", "cid");
    let shelves = (0..rows).map(|r| make(id.raw(), r)).collect();
    let mut o = Owner::default();
    let mut source = src(id.raw(), "", HubState::Ready, Some(built(id.raw(), &[], shelves)));
    source.key = plx_plex::plex::client_for(id).map(plx_plex::plex::ClientKey::of);
    o.state.srcs = vec![source];
    let scope = BrowseScope::standalone();
    let mut srcs = std::mem::take(&mut o.state.srcs);
    let build = merge_with_arc(&mut srcs, &mut o.state.retention, &mut o.state.stale_watch, &scope, o.state.hold);
    o.state.srcs = srcs;
    remember_roster(&mut o.state, &scope);
    o.state.seen_facts = facts_key(&scope);
    commit(&mut o.state, build, None);
    (o, id)
}

/// A Home whose rows outside `state.hold` were explicitly released to descriptors (e.g. a legacy
/// recording), for tests that verify descriptor reload cancellation and bounded reload queueing.
fn ring_home_released(rows: usize, make: fn(u16, usize) -> Shelf) -> (Owner, ServerId) {
    let (mut o, id) = ring_home(rows, make);
    let scope = BrowseScope::standalone();
    let mut srcs = std::mem::take(&mut o.state.srcs);
    let (build, _) = merge_held(&mut srcs, &scope, o.state.hold);
    o.state.srcs = srcs;
    commit(&mut o.state, build, None);
    (o, id)
}

/// The cards the catalog holds for real: placeholders have no rating key.
fn held_cards(state: &PmsState) -> usize {
    catalog(state).iter().filter(|m| !m.rk.is_empty()).count()
}

fn row_has_cards(state: &PmsState, row: usize) -> bool {
    let h = &hubs(state)[row];
    h.len > 0 && (h.start..h.start + h.len).all(|i| !catalog(state)[i].rk.is_empty())
}

/// What the server answers a row's reload with: `CARDS` cards from the offset asked for.
fn serve(request: HubRequest) -> Landing {
    let page = request.page.clone().expect("a reload is a page request");
    assert!(page.reload, "only reloads are asked in these tests");
    let row: usize = page.id.trim_start_matches("x.").parse().unwrap();
    if let Some(window) = request.window.as_ref().filter(|window| !window.row.kept.is_empty()) {
        // the batch read: every card asked for, in the reverse of the order asked
        let mut many = |keys: &[String]| {
            let items: Vec<serde_json::Value> = keys.iter().rev().map(|key| serde_json::json!({
                "ratingKey": key, "type": "movie", "title": "Movie", "thumb": "/poster"})).collect();
            Some(serde_json::from_value(serde_json::json!({"Metadata": items})).unwrap())
        };
        let build = fetch_kept(request.sid, &page, window, &mut many);
        return request.complete_for_test(build);
    }
    // a listing that is a different sample every time it is read
    let keys: Vec<String> = (page.start..page.start + CARDS).map(|c| format!("fresh-{row}-{c}")).collect();
    let mut answer = shelf(request.sid.raw(), "", &page.id, &keys.iter().map(String::as_str).collect::<Vec<_>>());
    answer.key = page.key.clone();
    answer.positions = (page.start..page.start + CARDS).collect();
    answer.offset = page.start;
    answer.end = page.start + CARDS;
    answer.more = true;
    answer.total = 1000;
    let build = SourceBuild { shelves: vec![answer], ..Default::default() };
    request.complete_for_test(Some(build))
}

struct Ring { o: Owner, launched: Vec<(String, usize, usize)>, pending: Vec<Landing> }

impl Ring {
    fn new(rows: usize) -> Self { Self::of(rows, pageable_shelf) }
    fn of(rows: usize, make: fn(u16, usize) -> Shelf) -> Self {
        let (o, _) = ring_home(rows, make);
        Self { o, launched: Vec::new(), pending: Vec::new() }
    }
    fn released(rows: usize) -> Self {
        let (o, _) = ring_home_released(rows, pageable_shelf);
        Self { o, launched: Vec::new(), pending: Vec::new() }
    }
    fn hold(&mut self, lo: usize, hi: usize) {
        let scope = BrowseScope::standalone();
        let (pending, launched) = (&mut self.pending, &mut self.launched);
        let mut launch = |request: HubRequest| {
            let page = request.page.clone().unwrap();
            launched.push((page.id.clone(), page.start, request.window.as_ref().map_or(0, |w| w.end)));
            pending.push(serve(request));
        };
        let _ = run_hold(&mut self.o.state, &self.o.adapter, &scope, lo, hi, &mut launch);
    }
    /// Lands what the "server" has answered so far (one tick), launching what that frees.
    fn land(&mut self) -> usize {
        let scope = BrowseScope::standalone();
        let landed = std::mem::take(&mut self.pending);
        let n = landed.len();
        let (pending, launched) = (&mut self.pending, &mut self.launched);
        let mut launch = |request: HubRequest| {
            let page = request.page.clone().unwrap();
            launched.push((page.id.clone(), page.start, request.window.as_ref().map_or(0, |w| w.end)));
            pending.push(serve(request));
        };
        let _ = step_landings_with_scope(&mut self.o.state, &self.o.adapter, Some(0.0), move || landed, &scope, &mut launch);
        n
    }
    fn settle(&mut self) { while self.land() > 0 {} }
}

#[test]
fn a_400_row_home_stays_bounded_by_arc_and_leaves_no_row_off() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::new(ROWS);
    assert_eq!(hub_count(&ring.o.state), ROWS, "no row is left off");
    assert!(ring.o.state.retention.resident_rows() <= RETAIN_ROWS_MAX,
        "first publication stays within RETAIN_ROWS_MAX ({})", ring.o.state.retention.resident_rows());
    assert!(held_cards(&ring.o.state) <= RETAIN_CARDS_MAX);
    let walk: Vec<usize> = (0..ROWS).chain((0..ROWS).rev()).collect();
    for &row in &walk {
        ring.hold(row.saturating_sub(2), (row + 2).min(ROWS - 1));
        ring.settle();
        assert!(ring.o.state.retention.resident_rows() <= RETAIN_ROWS_MAX,
            "row {row}: {} rows resident", ring.o.state.retention.resident_rows());
        assert!(held_cards(&ring.o.state) <= RETAIN_CARDS_MAX, "row {row}: {} cards held", held_cards(&ring.o.state));
        assert_eq!(hub_count(&ring.o.state), ROWS);
        assert!(row_has_cards(&ring.o.state, row), "row {row} has its cards once settled");
    }
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn a_row_outside_hold_within_arc_retains_its_cards_and_window_offset_without_reloading() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::new(DEEP_ROWS);
    {
        let shelf = &mut ring.o.state.srcs[0].last.as_mut().unwrap().shelves[5];
        shelf.offset = 12;
        shelf.end = 24;
    }
    let scope = BrowseScope::standalone();
    let build = merge_with_scope(&ring.o.state.srcs, &scope);
    commit(&mut ring.o.state, build, None);
    let before_first = hubs_snapshot(&ring.o.state).view().hub(5).unwrap().items[0].rk.clone();
    ring.hold(100, 110);
    ring.settle();
    let hub = hubs_snapshot(&ring.o.state);
    assert!(!hub.view().hub(5).unwrap().items[0].rk.is_empty(), "row 5 retained its cards outside hold");
    assert_eq!(hub.view().hub(5).unwrap().offset, 12, "and kept its window offset");
    ring.hold(3, 8);
    ring.settle();
    assert!(ring.launched.is_empty(), "returning to row 5 issues zero reloads: {:?}", ring.launched);
    let hub = hubs_snapshot(&ring.o.state);
    let row = hub.view().hub(5).unwrap();
    assert_eq!(row.offset, 12);
    assert_eq!(row.items[0].rk, before_first, "the original card at the window offset is retained");
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn reads_are_bounded_and_none_is_asked_for_a_row_no_longer_held() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::released(ROWS);
    // held Down through every row without a single landing in between
    for row in 0..ROWS { ring.hold(row.saturating_sub(2), (row + 2).min(ROWS - 1)); }
    assert_eq!(ring.launched.len(), 1, "one source, one read out: not {ROWS} queued");
    ring.settle();
    let asked: Vec<usize> = ring.launched.iter().map(|(id, _, _)| id.trim_start_matches("x.").parse().unwrap()).collect();
    assert!(asked.iter().all(|&r| r == HOLD_ROWS || r >= ROWS - 5), "rows the key passed were never asked for: {asked:?}");
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn hold_that_does_not_move_does_nothing() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::new(40);
    ring.hold(10, 14);
    let gen = ring.o.state.catalog_gen;
    let asked = ring.launched.len();
    ring.hold(10, 14);
    assert_eq!((ring.o.state.catalog_gen, ring.launched.len()), (gen, asked));
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn a_queued_read_for_a_row_that_left_the_ring_is_dropped_before_it_starts() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::released(ROWS);
    // the fan-out gate had no room for row 5's read, so it waits in the queue, deferred
    let source = &mut ring.o.state.srcs[0];
    source.page = Some(PageQuery { id: "x.5".into(), key: "/hubs/sections/1/5".into(), start: 0, before: false, hidden: Vec::new(), reload: true });
    source.deferred = true;
    ring.hold(100, 104);
    ring.settle();
    let asked: Vec<&str> = ring.launched.iter().map(|(id, _, _)| id.as_str()).collect();
    assert!(!asked.contains(&"x.5"), "row 5 left the ring before its read started: {asked:?}");
    assert!(asked.iter().any(|id| *id == "x.100"), "the rows the key stopped on were read: {asked:?}");
    plx_plex::plex::reset_servers_for_test();
}

/// The cards of a row, by rating key, as the catalog holds them.
fn card_keys(state: &PmsState, row: usize) -> Vec<String> {
    let h = &hubs(state)[row];
    (h.start..h.start + h.len).map(|i| catalog(state)[i].rk.clone()).collect()
}

fn the_cards_every_row_showed(rows: usize) -> impl Fn(usize) -> Vec<String> {
    move |row| { assert!(row < rows); (0..CARDS).map(|c| format!("{row}-{c}")).collect() }
}

#[test]
fn rows_with_no_pageable_key_stay_bounded_by_arc_and_return_with_the_same_cards_in_order() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::of(ROWS, opaque_shelf);
    let showed = the_cards_every_row_showed(ROWS);
    let walk: Vec<usize> = (0..ROWS).chain((0..ROWS).rev()).collect();
    for &row in &walk {
        ring.hold(row.saturating_sub(2), (row + 2).min(ROWS - 1));
        ring.settle();
        assert!(ring.o.state.retention.resident_rows() <= RETAIN_ROWS_MAX);
        assert_eq!(card_keys(&ring.o.state, row), showed(row), "row {row} came back with the cards it showed, in order");
    }
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn an_unprobed_random_row_keeps_the_cards_the_user_saw_not_a_fresh_sample() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::of(DEEP_ROWS, unprobed_shelf);
    let showed = the_cards_every_row_showed(DEEP_ROWS);
    ring.hold(100, 104);
    ring.settle();
    ring.hold(1, 5);
    ring.settle();
    assert!(ring.launched.is_empty(), "returning to retained unprobed rows triggers zero reloads");
    for row in 1..=5 {
        assert_eq!(card_keys(&ring.o.state, row), showed(row), "row {row}");
    }
    plx_plex::plex::reset_servers_for_test();
}

/// A pageable row that has walked a long way: its ledger holds `WALKED` keys, and every fifth row
/// has moved onto it because its listing could not be addressed by offset.
const WALKED: usize = 200;

fn walked_shelf(slot: u16, row: usize) -> Shelf {
    let mut sh = pageable_shelf(slot, row);
    sh.row.mode = paging::RowMode::Head;
    sh.row.ledger = Some(paging::Ledger {
        keys: (0..WALKED).map(|k| paging::LedgerKey::new(&(row * 1000 + k).to_string())).collect(),
        active: row % 5 == 0,
        ..Default::default()
    });
    sh
}

#[test]
fn a_released_row_keeps_a_ledger_only_when_its_window_cannot_be_read_without_it() {
    let _guard = plx_base::testlock::serial();
    let (o, _) = ring_home_released(ROWS, walked_shelf);
    let build = o.state.srcs[0].last.as_ref().unwrap();
    let (mut released, mut kept) = (0, 0);
    for (row, shelf) in build.shelves.iter().enumerate().filter(|(_, shelf)| shelf.released()) {
        released += 1;
        match &shelf.row.ledger {
            Some(ledger) => {
                assert!(ledger.active, "row {row}: an idle ledger was kept on a released row");
                assert_eq!(ledger.keys.len(), WALKED, "an active ledger is kept whole: positions index into it");
                kept += 1;
            }
            None => assert_ne!(row % 5, 0, "row {row}: the ledger its window is read through was dropped"),
        }
    }
    assert!(released > ROWS / 2, "most rows are outside the held range");
    assert_eq!(kept, (0..ROWS).filter(|row| row % 5 == 0 && build.shelves[*row].released()).count());
    plx_plex::plex::reset_servers_for_test();
}

/// A Hold moves the band and the rows that left it give their cards up. The catalog is PATCHED for
/// them (their slices become placeholders, the shape is the same), not built a second time; the
/// result must be the catalog a second merge of the settled ring produces, hero pool included - a
/// hero in a row that left the band is kept as a card the catalog still holds.
#[test]
fn merge_held_equals_a_merge_of_the_settled_ring() {
    let _guard = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    let id = plx_plex::plex::register_for_test("ring", "127.0.0.1", 9, "synthetic", "cid");
    let hero_rows = [2, 60, 61, 300];
    let shelves = (0..ROWS).map(|row| {
        let mut sh = pageable_shelf(id.raw(), row);
        if hero_rows.contains(&row) {
            sh.hub_id = format!("x.recent.{row}");
            for item in &mut sh.items { Arc::make_mut(item).art = format!("/art/{row}"); }
        }
        sh
    }).collect();
    let mut srcs = vec![src(id.raw(), "", HubState::Ready, Some(built(id.raw(), &[], shelves)))];
    let scope = BrowseScope::standalone();
    let full = merge_with_scope(&srcs, &scope);
    assert!(full.2.len() >= 3, "the fixture pools heroes from several rows");
    let (patched, changed) = merge_held(&mut srcs, &scope, (0, 15));
    assert!(changed, "most rows are outside the band");
    // the old way: the same sources, merged again once the ring has settled
    let mut rebuilt = merge_with_scope(&srcs, &scope);
    keep_heroes(&full.0, &full.2, &mut rebuilt);
    let keys = |build: &HubBuild| build.0.iter().map(|m| (m.sid, m.rk.clone(), m.art.clone())).collect::<Vec<_>>();
    assert_eq!(keys(&patched), keys(&rebuilt), "the patched catalog holds the cards a second merge holds");
    let rows = |build: &HubBuild| build.1.iter().map(|h| (h.title.clone(), h.hub_id.clone(), h.key.clone(),
        h.source.clone(), h.total, h.start, h.len, h.offset, h.more, h.epoch)).collect::<Vec<_>>();
    assert_eq!(rows(&patched), rows(&rebuilt));
    let pool = |build: &HubBuild| build.2.iter().map(|h| (build.0[h.idx].rk.clone(), h.source.clone())).collect::<Vec<_>>();
    assert_eq!(pool(&patched), pool(&rebuilt));
    assert!(patched.2.iter().all(|h| !patched.0[h.idx].rk.is_empty()), "no hero is a placeholder");
    assert!(patched.1.iter().skip(16).all(|h| patched.0[h.start..h.start + h.len].iter().all(|m| m.rk.is_empty())),
        "the rows outside the band are placeholders");
    plx_plex::plex::reset_servers_for_test();
}

/// The same equivalence over what the one-source fixture above leaves out: two sources (the pool
/// spans them and the placeholder slot is per source), the placed Continue Watching deck (it leads
/// the catalog, so the held band counts it), a pin filter that withholds a row, and rows that
/// cannot give their cards up (a card with no rating key has no way back) and so stay whole outside
/// the band. For several bands, the later ones over rows that earlier ones released.
#[test]
fn merge_held_equals_a_merge_of_the_settled_ring_across_sources_the_deck_pins_and_rows_that_keep_their_cards() {
    let _guard = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    let a = plx_plex::plex::register_for_test("ring-a", "127.0.0.1", 9, "synthetic", "cid-a");
    let b = plx_plex::plex::register_for_test("ring-b", "127.0.0.2", 9, "synthetic", "cid-b");
    let (withheld_row, whole_row, hero_rows) = (7, 30, [2, 45, 50]);
    let shelves = |id: ServerId| -> Vec<Shelf> {
        (0..90).map(|row| {
            let mut sh = pageable_shelf(id.raw(), row);
            if hero_rows.contains(&row) {
                sh.hub_id = format!("x.recent.{row}");
                for item in &mut sh.items { Arc::make_mut(item).art = format!("/art/{}/{row}", id.raw()); }
            }
            if row == withheld_row {
                // every card of the row belongs to a library the pins turn off
                for item in &mut sh.items { Arc::make_mut(item).sec = 5; }
            }
            if row == whole_row {
                // a row that cannot be read again: its key is no pager's and one card has no rating key
                sh = opaque_shelf(id.raw(), row);
                Arc::make_mut(&mut sh.items[3]).rk.clear();
            }
            sh
        }).collect()
    };
    let deck: Vec<(i64, String)> = (0..8).map(|i| (1000 - i, format!("cw{i}"))).collect();
    let deck: Vec<(i64, &str)> = deck.iter().map(|(at, rk)| (*at, rk.as_str())).collect();
    let mut srcs = vec![
        src(a.raw(), "", HubState::Ready, Some(built(a.raw(), &deck, shelves(a)))),
        src(b.raw(), "", HubState::Ready, Some(built(b.raw(), &deck[..3], shelves(b)))),
    ];
    settle_deck(&mut srcs, true);
    let scope = BrowseScope { verdicts: &[], order: crate::pms::HomeOrder::Natural, sections_gen: 1, pins: &[(a, 5, false)], live_tv_pinned: true, clients: Default::default() };
    let keys = |build: &HubBuild| build.0.iter().map(|m| (m.sid, m.rk.clone(), m.art.clone())).collect::<Vec<_>>();
    let rows = |build: &HubBuild| build.1.iter().map(|h| (h.title.clone(), h.hub_id.clone(), h.key.clone(),
        h.source.clone(), h.total, h.start, h.len, h.offset, h.more, h.epoch)).collect::<Vec<_>>();
    let pool = |build: &HubBuild| build.2.iter().map(|h| (build.0[h.idx].sid, build.0[h.idx].rk.clone(), h.source.clone())).collect::<Vec<_>>();
    let full = merge_with_scope(&srcs, &scope);
    assert!(full.2.len() >= 3, "the fixture pools heroes from several rows");
    assert!(full.1.iter().any(|h| h.hub_id == "home.continue"), "premise: the deck leads the catalog");
    let rows_of = |hub_key: String| full.1.iter().filter(|h| h.key == hub_key).count();
    assert_eq!(rows_of(format!("/hubs/sections/1/{withheld_row}")), 1, "premise: the pins withhold the row of source a only");
    // the first band, then bands that move on, and back over rows released before
    let mut patches = Vec::new();
    for band in [(0, 15), (20, 35), (60, 75), (0, 15), (40, 55)] {
        let (patched, changed) = merge_held(&mut srcs, &scope, band);
        patches.push(changed);
        let mut rebuilt = merge_with_scope(&srcs, &scope);
        keep_heroes(&full.0, &full.2, &mut rebuilt);
        assert_eq!(keys(&patched), keys(&rebuilt), "band {band:?}: the patched catalog holds the cards a second merge holds");
        assert_eq!(rows(&patched), rows(&rebuilt), "band {band:?}");
        assert_eq!(pool(&patched), pool(&rebuilt), "band {band:?}");
        assert!(patched.2.iter().all(|h| !patched.0[h.idx].rk.is_empty()), "band {band:?}: no hero is a placeholder");
        // the row that cannot release keeps its cards wherever the band is, for both sources
        let whole: Vec<_> = patched.1.iter().filter(|h| h.key == format!("/playlists/{whole_row}/items")).collect();
        assert_eq!(whole.len(), 2, "band {band:?}: the row of each source is there");
        for h in whole {
            let cards = &patched.0[h.start..h.start + h.len];
            assert_eq!(cards.iter().filter(|m| m.rk.is_empty()).count(), 1, "band {band:?}: its cards are the row's own");
        }
    }
    // (no reads land here, so a row released by one band stays released: only the first two bands
    // hold cards to give up, and the later ones check that a patch with nothing to do is the merge too)
    assert_eq!(&patches[..2], &[true; 2], "the first bands release rows, so each is a patch and not a no-op: {patches:?}");
    plx_plex::plex::reset_servers_for_test();
}

/// Regression: a released shelf (its cards were given up to the row ring) must still honour the
/// profile's library pin filter — on cold load, after unpinning, and when re-pinned — while a
/// `ShelfLibrary::Mixed` released shelf remains visible.
#[test]
fn released_unpinned_shelf_is_excluded_on_cold_load_after_unpinning_and_restored_on_repinning() {
    let _guard = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    let id = plx_plex::plex::register_for_test("ring-pins", "127.0.0.1", 9, "synthetic", "cid-pins");

    let make_shelf = |row: usize, sec: i64, library: ShelfLibrary, released: bool| {
        let mut sh = pageable_shelf(id.raw(), row);
        sh.hub_id = format!("movie.row{row}");
        sh.key = format!("/hubs/sections/{sec}/row{row}");
        for item in &mut sh.items { Arc::make_mut(item).sec = sec; }
        sh.library = library;
        if released {
            sh.shown = sh.items.len();
            sh.items.clear();
            sh.positions.clear();
        }
        sh
    };

    // Cold load: released shelf in unpinned section 5 must be excluded, while released shelf in
    // pinned section 1 and a released ShelfLibrary::Mixed shelf stay visible.
    let mut mixed_released = make_shelf(3, 0, ShelfLibrary::Mixed, true);
    mixed_released.hub_id = "home.playlists".into();
    mixed_released.key = "/playlists/all".into();
    let cold_shelves = vec![
        make_shelf(0, 1, ShelfLibrary::One(1), false), // held, pinned
        make_shelf(1, 1, ShelfLibrary::One(1), true),  // released, pinned
        make_shelf(2, 5, ShelfLibrary::One(5), true),  // released, unpinned
        mixed_released,                                // released, Mixed
    ];
    let cold_srcs = vec![src(id.raw(), "", HubState::Ready, Some(built(id.raw(), &[], cold_shelves)))];
    let scope_unpinned = BrowseScope {
        verdicts: &[],
        order: crate::pms::HomeOrder::Natural,
        sections_gen: 1,
        pins: &[(id, 1, true), (id, 5, false)],
        live_tv_pinned: true,
        clients: Default::default(),
    };
    let cold_build = merge_with_scope(&cold_srcs, &scope_unpinned);
    let cold_ids: Vec<&str> = cold_build.1.iter().map(|h| h.hub_id.as_str()).collect();
    assert_eq!(
        cold_ids,
        vec!["movie.row0", "movie.row1", "home.playlists"],
        "cold load must exclude released shelf from unpinned section 5 while keeping pinned and Mixed released shelves"
    );

    // Unpinning after release, then re-pinning: start with both sections pinned, release section 5's
    // shelf via merge_held outside the band, then unpin section 5 and verify it disappears, then
    // re-pin section 5 and verify it returns.
    let mut mixed_row = make_shelf(20, 0, ShelfLibrary::Mixed, false);
    mixed_row.hub_id = "home.playlists".into();
    mixed_row.key = "/playlists/all".into();
    let mut live_shelves: Vec<Shelf> = (0..20)
        .map(|row| {
            let sec = if row == 18 { 5 } else { 1 };
            make_shelf(row, sec, ShelfLibrary::One(sec), false)
        })
        .collect();
    live_shelves.push(mixed_row);
    let mut live_srcs = vec![src(id.raw(), "", HubState::Ready, Some(built(id.raw(), &[], live_shelves)))];
    let scope_pinned = BrowseScope {
        verdicts: &[],
        order: crate::pms::HomeOrder::Natural,
        sections_gen: 1,
        pins: &[(id, 1, true), (id, 5, true)],
        live_tv_pinned: true,
        clients: Default::default(),
    };
    let (initial, _) = merge_held(&mut live_srcs, &scope_pinned, (0, 5));
    assert!(initial.1.iter().any(|h| h.hub_id == "movie.row18"), "premise: pinned row 18 is published");
    assert!(live_srcs[0].last.as_ref().unwrap().shelves[18].released(), "premise: row 18 is released outside the band");
    assert!(live_srcs[0].last.as_ref().unwrap().shelves[20].released(), "premise: Mixed row 20 is released outside the band");

    let (after_unpin, _) = merge_held(&mut live_srcs, &scope_unpinned, (0, 5));
    assert!(!after_unpin.1.iter().any(|h| h.hub_id == "movie.row18"), "unpinning section 5 hides its released row");
    assert!(after_unpin.1.iter().any(|h| h.hub_id == "movie.row19"), "pinned released row 19 stays visible");
    assert!(after_unpin.1.iter().any(|h| h.hub_id == "home.playlists"), "Mixed released row stays visible");

    let (after_repin, _) = merge_held(&mut live_srcs, &scope_pinned, (0, 5));
    assert!(after_repin.1.iter().any(|h| h.hub_id == "movie.row18"), "re-pinning section 5 restores its released row");

    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn walking_a_170_row_home_past_hold_rows_and_back_issues_zero_reloads_and_keeps_original_cards() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::new(DEEP_ROWS);
    let showed = the_cards_every_row_showed(DEEP_ROWS);
    assert_eq!(hub_count(&ring.o.state), DEEP_ROWS, "every row is published");
    let walk: Vec<usize> = (0..DEEP_ROWS).chain((0..DEEP_ROWS).rev()).collect();
    for &row in &walk {
        ring.hold(row.saturating_sub(2), (row + 2).min(DEEP_ROWS - 1));
        assert!(ring.launched.is_empty(), "row {row}: retained Home rows within ARC budget must trigger zero reloads, got {:?}", ring.launched);
        assert!(row_has_cards(&ring.o.state, row), "row {row} stays loaded with no blank placeholders");
        assert_eq!(card_keys(&ring.o.state, row), showed(row), "row {row} keeps its exact original cards");
    }
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn arc_protects_frequently_visited_top_rows_across_deep_scan_and_reloads_evicted_rows() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::new(ROWS);
    // Revisit top rows 0..8 so ARC promotes them into T2 (frequency list).
    ring.hold(20, 26);
    ring.hold(0, 7);
    assert!(ring.o.state.retention.t2_len() >= 8, "revisited top rows live in T2");
    // Scan deep through rows 200..399 (one-pass scan exceeding RETAIN_ROWS_MAX = 256).
    for row in (200..ROWS).step_by(4) {
        ring.hold(row.saturating_sub(2), (row + 2).min(ROWS - 1));
        ring.settle();
        assert!(ring.o.state.retention.resident_rows() <= RETAIN_ROWS_MAX);
        assert!(ring.o.state.retention.resident_bytes() <= RETAIN_BYTES_MAX);
    }
    // Top T2 rows 0..7 survived the deep scan with zero reloads on return!
    ring.launched.clear();
    ring.hold(0, 7);
    assert!(ring.launched.is_empty(), "frequently visited T2 top rows survived the deep scan without reloading: {:?}", ring.launched);
    for row in 0..8 {
        assert!(row_has_cards(&ring.o.state, row), "T2 row {row} stayed resident");
    }
    // While some unvisited/one-pass rows were evicted to descriptors and reload cleanly on demand.
    let evicted_row = (0..ROWS).find(|&r| !row_has_cards(&ring.o.state, r))
        .expect("400-row scan must evict rows past RETAIN_ROWS_MAX to descriptors");
    ring.hold(evicted_row.saturating_sub(1), (evicted_row + 1).min(ROWS - 1));
    ring.settle();
    assert!(row_has_cards(&ring.o.state, evicted_row), "evicted row {evicted_row} reloaded cleanly on scroll-back");
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn multi_source_shared_servers_and_padded_rows_stay_within_global_arc_budget() {
    let _g = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    let own = plx_plex::plex::register_for_test("own", "127.0.0.1", 9, "synthetic", "own-cid");
    let friend_a = plx_plex::plex::register_for_test("friend-a", "127.0.0.2", 9, "synthetic", "fa-cid");
    let friend_b = plx_plex::plex::register_for_test("friend-b", "127.0.0.3", 9, "synthetic", "fb-cid");

    let own_shelves: Vec<Shelf> = (0..120).map(|r| pageable_shelf(own.raw(), r)).collect();
    let fa_shelves: Vec<Shelf> = (0..120).map(|r| pageable_shelf(friend_a.raw(), r)).collect();
    // Friend B sends padded 64 KiB summaries per card (~768 KiB/row > RETAIN_ROW_BYTES_MAX).
    let pad = "P".repeat(64 * 1024);
    let fb_shelves: Vec<Shelf> = (0..120).map(|r| {
        let mut sh = pageable_shelf(friend_b.raw(), r);
        for item in &mut sh.items {
            Arc::make_mut(item).summary = pad.clone();
        }
        sh
    }).collect();

    let mut o = Owner::default();
    let mut s_own = src(own.raw(), "", HubState::Ready, Some(built(own.raw(), &[], own_shelves)));
    s_own.key = plx_plex::plex::client_for(own).map(plx_plex::plex::ClientKey::of);
    let mut s_fa = src(friend_a.raw(), "friend-a", HubState::Ready, Some(built(friend_a.raw(), &[], fa_shelves)));
    s_fa.key = plx_plex::plex::client_for(friend_a).map(plx_plex::plex::ClientKey::of);
    let mut s_fb = src(friend_b.raw(), "friend-b", HubState::Ready, Some(built(friend_b.raw(), &[], fb_shelves)));
    s_fb.key = plx_plex::plex::client_for(friend_b).map(plx_plex::plex::ClientKey::of);
    o.state.srcs = vec![s_own, s_fa, s_fb];

    let scope = BrowseScope::standalone();
    let mut srcs = std::mem::take(&mut o.state.srcs);
    let build = merge_with_arc(&mut srcs, &mut o.state.retention, &mut o.state.stale_watch, &scope, o.state.hold);
    o.state.srcs = srcs;
    commit(&mut o.state, build, None);

    assert_eq!(hub_count(&o.state), 360, "all 360 hubs across 3 servers stay addressable");
    assert!(o.state.retention.resident_rows() <= RETAIN_ROWS_MAX,
        "global resident rows {} must stay <= RETAIN_ROWS_MAX across all sources", o.state.retention.resident_rows());
    assert!(o.state.retention.resident_bytes() <= RETAIN_BYTES_MAX,
        "global resident bytes {} must stay <= RETAIN_BYTES_MAX across all sources", o.state.retention.resident_bytes());
    let fb_loaded = o.state.srcs[2].last.as_ref().unwrap().shelves.iter().filter(|s| !s.released()).count();
    assert_eq!(fb_loaded, 0, "oversized unheld shared-server rows drop straight to descriptors");
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn home_quiet_refetch_marks_unheld_retained_rows_for_watch_readback_on_scroll_back() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::new(60);
    // Scroll down to rows 40..48.
    ring.hold(40, 48);
    assert!(take_pending_reread_keys(&mut ring.o.state).is_empty());
    // Trigger RefetchSourceQuiet (as foreground resume does) while scrolled away; do not land yet.
    let sid = ring.o.state.srcs[0].sid;
    let scope = BrowseScope::standalone();
    let _ = refetch_source_quiet(&mut ring.o.state, &ring.o.adapter, &scope, sid, &mut |_| {});
    // Scroll back up to retained rows 0..4 before the quiet refetch lands:
    // cards stay loaded (0 blanks, 0 hub reloads) AND bounded watch-state read-back keys are queued.
    ring.hold(0, 4);
    assert!(ring.launched.is_empty(), "retained rows issue zero hub reloads");
    for row in 0..=4 {
        assert!(row_has_cards(&ring.o.state, row), "row {row} stays loaded with zero blanks");
    }
    let reread = take_pending_reread_keys(&mut ring.o.state);
    assert_eq!(reread.len(), 5 * CARDS, "all 5 newly-entered retained rows queued for watch-state read-back");
    assert!(take_pending_reread_keys(&mut ring.o.state).is_empty(), "read-back queue drains once");
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn refresh_preserves_already_fetched_rows_outside_hold_rows() {
    let _g = plx_base::testlock::serial();
    let mut server = crate::stores::paging::hub_list_tests::HubServer::new(60);
    let sid = ServerId::from_raw(0);
    // Initial projection while holding rows 0..16: rows outside HOLD_ROWS must keep their cards.
    let initial = project_hubs(sid, &[], |req| server.answer(req)).expect("initial hub list reads");
    assert_eq!(initial.shelves.len(), 60);
    assert!(initial.shelves.iter().all(|shelf| !shelf.released() && shelf.items.len() == CARDS),
        "initial projection must retain cards for all rows including those outside HOLD_ROWS");

    // Refresh while holding rows 40..56: rows 0..40 outside the hold band must also remain populated.
    let held: Vec<(String, String)> = (40..56)
        .map(|row| (format!("movie.row{row}"), format!("/hubs/sections/1/row{row}")))
        .collect();
    let mut refreshed = project_hubs(sid, &held, |req| server.answer(req)).expect("refresh hub list reads");
    assert!(refreshed.shelves.iter().all(|shelf| !shelf.released() && shelf.items.len() == CARDS),
        "refresh projection must not drop rows outside HOLD_ROWS");

    // If an incoming refresh ever carries a released descriptor for a row already retained in `old`,
    // `carry_descriptors` / `admit` must preserve the already-fetched cards instead of dropping them.
    refreshed.shelves[5].shown = refreshed.shelves[5].items.len();
    refreshed.shelves[5].items.clear();
    refreshed.shelves[5].positions.clear();
    admit(Some(&initial), &mut refreshed);
    assert!(!refreshed.shelves[5].released(), "admit must preserve already-fetched cards outside HOLD_ROWS");
    let expected: Vec<&str> = initial.shelves[5].items.iter().map(|m| m.rk.as_str()).collect();
    let got: Vec<&str> = refreshed.shelves[5].items.iter().map(|m| m.rk.as_str()).collect();
    assert_eq!(got, expected);
}

#[test]
fn deep_row_page_request_does_not_stall_behind_eviction_reloads() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::new(DEEP_ROWS);
    // Jump directly past HOLD_ROWS to row 150 (within ARC budget).
    ring.hold(148, 152);
    assert!(ring.launched.is_empty(), "scrolling to row 150 must not start eviction reloads: {:?}", ring.launched);
    assert!(row_has_cards(&ring.o.state, 150), "row 150 is immediately populated");
    // Request the next horizontal page of deep row 150 right away: it must launch immediately
    // rather than stalling behind serial eviction reloads on the source's single flight.
    let sid = ring.o.state.srcs[0].sid;
    let scope = BrowseScope::standalone();
    let mut paged = Vec::new();
    let _ = request_page(&mut ring.o.state, &ring.o.adapter, sid, "x.150", "/hubs/sections/1/150", false, &scope,
        &mut |req| paged.push(req));
    assert_eq!(paged.len(), 1, "deep row page request must launch immediately");
    let page = paged[0].page.as_ref().expect("page query");
    assert_eq!(page.id, "x.150");
    assert!(!page.reload, "the launched request is the user's page ask, not an eviction reload");
    plx_plex::plex::reset_servers_for_test();
}

/// Regression (Greptile P1 #4989898009): after a deep walk, a refresh brings fresh head rows while
/// carrying deep cached rows (`> RETAIN_ROWS_MAX` loaded rows entering `settle_arc`). Admitting an
/// early row must never evict a later unvisited shelf, re-admit it mid-loop, and still clear its
/// cards. Every shelf must maintain an exact 1:1 bijection with `retention.contains_resident`.
#[test]
fn settle_arc_refresh_preserves_exact_bijection_between_arc_and_loaded_shelves() {
    let _g = plx_base::testlock::serial();
    let mut ring = Ring::new(ROWS);
    // Walk deep so rows near 350..399 are resident and some head rows are evicted.
    for row in (16..ROWS).step_by(8) {
        ring.hold(row.saturating_sub(2), (row + 2).min(ROWS - 1));
        ring.settle();
    }
    let sid = ring.o.state.srcs[0].sid;
    // Build a refresh with fresh head rows 0..RETAIN_ROWS_MAX and released tail rows (carried by admit).
    let mut fresh_shelves: Vec<Shelf> = (0..ROWS).map(|r| pageable_shelf(sid.raw(), r)).collect();
    for shelf in &mut fresh_shelves[RETAIN_ROWS_MAX..] {
        let shown = shelf.items.len();
        let _ = release_shelf_cards(shelf, shown);
    }
    let mut incoming = built(sid.raw(), &[], fresh_shelves);
    let _ = admit(ring.o.state.srcs[0].last.as_ref(), &mut incoming);
    ring.o.state.srcs[0].staged = Some(incoming);
    ring.o.state.staged_gen = ring.o.state.staged_gen.wrapping_add(1);
    let scope = BrowseScope::standalone();
    publish_staged(&mut ring.o.state, &scope, false, None, false);

    let shelves = &ring.o.state.srcs[0].last.as_ref().unwrap().shelves;
    let mut loaded_count = 0usize;
    for shelf in shelves {
        let key: HomeRowKey = (sid, shelf.hub_id.clone(), shelf.key.clone());
        let resident = ring.o.state.retention.contains_resident(&key);
        let loaded = !shelf.released();
        assert_eq!(
            resident, loaded,
            "ARC residency ({resident}) must match shelf loaded state ({loaded}) for {}",
            shelf.hub_id
        );
        if loaded { loaded_count += 1; }
    }
    assert_eq!(loaded_count, ring.o.state.retention.resident_rows());
    assert!(loaded_count <= RETAIN_ROWS_MAX);
    plx_plex::plex::reset_servers_for_test();
}

/// Regression (Greptile P1 #4989898012):
/// 1. `publish_staged` must NOT clear `stale_watch` for carried-over rows whose fresh fetch arrived
///    released beyond the fetch budget; returning to them still queues watch-state read-back.
/// 2. A prompted refresh landing for source 1 must NOT clear `stale_watch` markers on source 2.
#[test]
fn home_refresh_only_clears_stale_watch_for_freshly_fetched_rows_of_that_source() {
    let _g = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    let s1 = plx_plex::plex::register_for_test("own", "127.0.0.1", 9, "synthetic", "own-cid");
    let s2 = plx_plex::plex::register_for_test("friend", "127.0.0.2", 9, "synthetic", "fr-cid");

    let mut o = Owner::default();
    let mut src1 = src(s1.raw(), "", HubState::Ready, Some(built(s1.raw(), &[], (0..40).map(|r| pageable_shelf(s1.raw(), r)).collect())));
    src1.key = plx_plex::plex::client_for(s1).map(plx_plex::plex::ClientKey::of);
    let mut src2 = src(s2.raw(), "friend", HubState::Ready, Some(built(s2.raw(), &[], (0..20).map(|r| pageable_shelf(s2.raw(), r)).collect())));
    src2.key = plx_plex::plex::client_for(s2).map(plx_plex::plex::ClientKey::of);
    o.state.srcs = vec![src1, src2];
    let scope = BrowseScope::standalone();
    let mut srcs = std::mem::take(&mut o.state.srcs);
    let build = merge_with_arc(&mut srcs, &mut o.state.retention, &mut o.state.stale_watch, &scope, (0, 5));
    o.state.srcs = srcs;
    o.state.hold = (0, 5);
    commit(&mut o.state, build, None);

    // Mark both sources' unheld rows stale (rows 6..40 on s1, all 20 rows on s2).
    mark_source_watch_stale(&mut o.state, &scope, s1);
    mark_source_watch_stale(&mut o.state, &scope, s2);
    let carried_key: HomeRowKey = (s1, "x.30".into(), "/hubs/sections/1/30".into());
    let fresh_key: HomeRowKey = (s1, "x.10".into(), "/hubs/sections/1/10".into());
    let s2_key: HomeRowKey = (s2, "x.5".into(), "/hubs/sections/1/5".into());
    assert!(o.state.stale_watch.contains(&carried_key));
    assert!(o.state.stale_watch.contains(&fresh_key));
    assert!(o.state.stale_watch.contains(&s2_key));

    // Part 1: quiet refresh stages for s1 where row 30 arrived released (so admit carries old cards),
    // row 25 is a walked Sample row, and row 26 is an active-ledger row (both kept verbatim by
    // HubRequest::fetch without re-reading items), while row 10 arrived fresh. Committing via
    // publish_staged clears row 10 ONLY, keeping rows 25, 26, 30 AND source 2 marked stale.
    let sample_key: HomeRowKey = (s1, "x.25".into(), "/hubs/sections/1/25".into());
    let ledger_key: HomeRowKey = (s1, "x.26".into(), "/hubs/sections/1/26".into());
    assert!(o.state.stale_watch.contains(&sample_key));
    assert!(o.state.stale_watch.contains(&ledger_key));

    let mut staged_shelves: Vec<Shelf> = (0..40).map(|r| pageable_shelf(s1.raw(), r)).collect();
    staged_shelves[25].row.mode = paging::RowMode::Sample(Default::default());
    staged_shelves[26].row.ledger = Some(paging::Ledger { active: true, ..Default::default() });
    let shown30 = staged_shelves[30].items.len();
    let _ = release_shelf_cards(&mut staged_shelves[30], shown30);
    let mut staged = built(s1.raw(), &[], staged_shelves);
    o.state.srcs[0].staged_carried = admit(o.state.srcs[0].last.as_ref(), &mut staged);
    o.state.srcs[0].staged = Some(staged);
    o.state.staged_gen = o.state.staged_gen.wrapping_add(1);
    publish_staged(&mut o.state, &scope, false, None, false);

    assert!(!o.state.stale_watch.contains(&fresh_key), "freshly fetched row 10 clears stale_watch");
    assert!(o.state.stale_watch.contains(&sample_key), "retained Sample row 25 MUST keep stale_watch");
    assert!(o.state.stale_watch.contains(&ledger_key), "retained active-ledger row 26 MUST keep stale_watch");
    assert!(o.state.stale_watch.contains(&carried_key), "carried-over row 30 MUST keep stale_watch");
    assert!(o.state.stale_watch.contains(&s2_key), "uncommitted source 2 MUST keep stale_watch");

    // Scrolling onto carried-over row 30 queues its items for watch-state read-back!
    assert!(apply_hold(&mut o.state, &scope, 28, 32));
    let reread = take_pending_reread_keys(&mut o.state);
    assert_eq!(reread.len(), CARDS, "carried-over row 30 queues watch-state read-back on entry");

    // Part 2: prompted refresh lands for s1 ONLY via step_landings_with_scope -> s2 stays stale!
    o.state.srcs[0].fetching = true;
    o.state.srcs[0].seq = 77;
    let landing = Landing {
        gen: o.state.hub_gen,
        seq: 77,
        sid: s1,
        client: None,
        token_gen: 0,
        build: Some(built(s1.raw(), &[], (0..40).map(|r| pageable_shelf(s1.raw(), r)).collect())),
    };
    let _ = step_landings_with_scope(&mut o.state, &o.adapter, None, || vec![landing], &scope, &mut |_| {});
    assert!(o.state.stale_watch.contains(&s2_key), "prompted landing on s1 must NOT clear s2 stale_watch");
    plx_plex::plex::reset_servers_for_test();
}

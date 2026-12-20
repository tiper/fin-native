//! Home's refresh reads the hub list in windows of hubs: no response carries more than a window,
//! the cards held while it is read stay within the held rows and one window, and every row is
//! still there to scroll to.

use super::*;
use crate::stores::paging::hub_list_tests::HubServer;
use crate::stores::paging::HUB_WINDOW;

const CARDS: usize = 12;
/// The ARC row budget plus one window of previews: the ceiling a streaming fetch may hold at once.
const PEAK_MAX: usize = (RETAIN_ROWS_MAX + HUB_WINDOW) * CARDS;

fn sid() -> ServerId { ServerId::from_raw(0) }

fn project_from(server: &mut HubServer, held: &[(String, String)]) -> SourceBuild {
    PEAK_CARDS.with(|peak| peak.set(0));
    project_hubs(sid(), held, |req| server.answer(req)).expect("the list reads")
}

fn id_of(row: usize) -> String { format!("movie.row{row}") }
fn key_of(row: usize) -> String { format!("/hubs/sections/1/row{row}") }
fn held_rows(rows: std::ops::Range<usize>) -> Vec<(String, String)> { rows.map(|r| (id_of(r), key_of(r))).collect() }
fn cards(build: &SourceBuild) -> usize { build.shelves.iter().map(|shelf| shelf.items.len()).sum() }

#[test]
fn a_400_row_refresh_reads_windows_and_bounds_retained_cards_by_arc_budget() {
    let mut server = HubServer::new(400);
    let build = project_from(&mut server, &[]);
    assert!(server.widest <= HUB_WINDOW, "no response carries more than one window of hubs");
    assert_eq!(server.requests, 400usize.div_ceil(HUB_WINDOW));
    let peak = PEAK_CARDS.with(|peak| peak.get());
    assert!(peak <= PEAK_MAX, "peak held cards {peak} must stay within {PEAK_MAX}");
    assert_eq!(build.shelves.len(), 400);
    assert_eq!(cards(&build), RETAIN_ROWS_MAX * CARDS, "rows beyond RETAIN_ROWS_MAX drop to descriptors during fetch");
}

#[test]
fn every_row_is_still_reachable_and_excess_rows_fall_back_to_descriptors() {
    let mut server = HubServer::new(400);
    let build = project_from(&mut server, &[]);
    for (row, shelf) in build.shelves.iter().enumerate() {
        assert_eq!((shelf.hub_id.as_str(), shelf.key.as_str()), (id_of(row).as_str(), key_of(row).as_str()), "list order");
        assert_eq!(shelf.title, format!("Row {row}"));
        if row < RETAIN_ROWS_MAX {
            assert!(!shelf.released(), "row {row} within ARC budget retains its cards");
            assert_eq!(shelf.items.len(), CARDS);
        } else {
            assert!(shelf.released(), "row {row} past ARC budget falls back to a descriptor");
            assert_eq!(shelf.shown, CARDS);
        }
        assert!(shelf.more && shelf.total == 500, "and can still be paged");
    }
}

#[test]
fn a_refresh_on_row_200_keeps_held_rows_and_bounds_excess_by_arc_budget() {
    let mut server = HubServer::new(400);
    let held = held_rows(192..208);
    let build = project_from(&mut server, &held);
    assert!(PEAK_CARDS.with(|peak| peak.get()) <= PEAK_MAX);
    assert_eq!(build.shelves[200].hub_id, id_of(200), "the row keeps its slot");
    assert_eq!(build.shelves[200].items.len(), CARDS, "and its cards");
    for row in 192..208 { assert!(!build.shelves[row].released(), "row {row} is held"); }
    assert!(!build.shelves[0].released(), "head rows within ARC budget stay retained");
    assert!(build.shelves[350].released(), "rows past RETAIN_ROWS_MAX fall back to descriptors");
    assert!(cards(&build) <= RETAIN_ROWS_MAX * CARDS, "retained cards stay bounded by RETAIN_ROWS_MAX");
}

#[test]
fn a_refresh_carries_the_descriptors_it_had() {
    let mut server = HubServer::new(400);
    let held = held_rows(192..208);
    let mut old = project_from(&mut server, &held);
    old.shelves[5].items.clear();
    old.shelves[5].positions.clear();
    old.shelves[5].offset = 36;
    old.shelves[5].end = 48;
    old.shelves[5].shown = CARDS;
    let mut fresh = project_from(&mut server, &held);
    carry_descriptors(&old, &mut fresh);
    assert_eq!(fresh.shelves[5].offset, 36, "a walked released row keeps the window it left");
    assert_eq!(fresh.shelves[200].items.len(), CARDS);
    assert_eq!(fresh.shelves.len(), 400);
}

#[test]
fn a_server_that_ignores_paging_still_yields_every_row_and_drops_excess_cards_as_it_parses() {
    let mut server = HubServer::new(400);
    server.honours = false;
    server.reports = false;
    let build = project_from(&mut server, &[]);
    assert_eq!(server.requests, 1);
    assert_eq!(build.shelves.len(), 400);
    assert_eq!(cards(&build), RETAIN_ROWS_MAX * CARDS);
    assert!(PEAK_CARDS.with(|peak| peak.get()) <= PEAK_MAX);
}

#[test]
fn hostile_padded_strings_are_dropped_to_descriptors_within_byte_budget_during_fetch() {
    let big_summary = "A".repeat(80 * 1024); // ~960 KiB per 12-card row (> RETAIN_ROW_BYTES_MAX = 512 KiB)
    let make_hub = |r: usize| serde_json::json!({
        "hubIdentifier": format!("movie.pad{r}"), "title": format!("Pad {r}"), "type": "movie",
        "key": format!("/hubs/sections/1/pad{r}"), "more": true, "size": 12, "totalSize": 500,
        "Metadata": (0..12).map(|i| serde_json::json!({
            "ratingKey": format!("{r}-{i}"), "type": "movie", "title": "Padded",
            "thumb": "/poster", "summary": big_summary,
        })).collect::<Vec<_>>(),
    });
    let page = serde_json::json!({"Hub": (0..30).map(make_hub).collect::<Vec<_>>(), "totalSize": 30, "offset": 0});
    let build = project_hubs(sid(), &[], |_| serde_json::from_value(page.clone()).ok()).unwrap();
    assert_eq!(build.shelves.len(), 30, "every row stays addressable as a descriptor");
    let retained_bytes: usize = build.shelves.iter().map(|s| shelf_arc_bytes(&s.items)).sum();
    assert!(retained_bytes <= RETAIN_BYTES_MAX, "retained bytes {retained_bytes} must stay <= RETAIN_BYTES_MAX");
    assert!(build.shelves.iter().all(|s| s.released()),
        "each unheld row exceeding RETAIN_ROW_BYTES_MAX drops straight to a descriptor");

    // Same guard when the server pads `SortInfo` fields (`ratingImage` / `audienceRatingImage`),
    // which are cloned verbatim onto every card by `SortInfo::of`.
    let big_img = "R".repeat(45 * 1024); // 2 * 45 KiB * 12 cards > 1 MiB per row
    let make_sort_hub = |r: usize| serde_json::json!({
        "hubIdentifier": format!("movie.sortpad{r}"), "title": format!("SortPad {r}"), "type": "movie",
        "key": format!("/hubs/sections/1/sortpad{r}"), "more": true, "size": 12, "totalSize": 500,
        "Metadata": (0..12).map(|i| serde_json::json!({
            "ratingKey": format!("sp-{r}-{i}"), "type": "movie", "title": "SortPadded",
            "thumb": "/poster", "ratingImage": big_img, "audienceRatingImage": big_img,
        })).collect::<Vec<_>>(),
    });
    let sort_page = serde_json::json!({"Hub": (0..10).map(make_sort_hub).collect::<Vec<_>>(), "totalSize": 10, "offset": 0});
    let sort_build = project_hubs(sid(), &[], |_| serde_json::from_value(sort_page.clone()).ok()).unwrap();
    assert_eq!(sort_build.shelves.len(), 10);
    assert!(sort_build.shelves.iter().all(|s| s.released()),
        "padded ratingImage/audienceRatingImage must be counted in movie_bytes and drop oversized rows to descriptors");
}

#[test]
fn a_list_that_changes_between_windows_ends_complete() {
    let mut server = HubServer::new(100);
    let mut calls = 0;
    PEAK_CARDS.with(|peak| peak.set(0));
    let build = project_hubs(sid(), &[], |req| {
        calls += 1;
        if calls == 3 { server.rows.remove(0); }
        server.answer(req)
    }).unwrap();
    let ids: Vec<&str> = build.shelves.iter().map(|shelf| shelf.hub_id.as_str()).collect();
    let want: Vec<String> = (1..100).map(id_of).collect();
    assert_eq!(ids, want.iter().map(String::as_str).collect::<Vec<_>>(), "the list as it ended, none twice, none missing");
}

#[test]
fn a_hub_preview_that_repeats_a_key_shows_the_card_once_and_ends_where_the_listing_does() {
    let card = |key: u32| serde_json::json!({
        "ratingKey": key.to_string(), "type": "movie", "title": "Movie", "thumb": "/poster"});
    let hub = serde_json::json!({"hubIdentifier": "movie.row0", "title": "Row 0", "type": "movie",
        "key": "/hubs/sections/1/row0", "more": true, "size": 5, "totalSize": 500,
        "Metadata": [card(1), card(2), card(1), card(3), card(2)]});
    let page = serde_json::json!({"Hub": [hub], "totalSize": 1, "offset": 0});
    let build = project_hubs(sid(), &[], |_| serde_json::from_value(page.clone()).ok()).unwrap();
    let shelf = &build.shelves[0];
    let keys: Vec<&str> = shelf.items.iter().map(|item| item.rk.as_str()).collect();
    assert_eq!(keys, ["1", "2", "3"], "first occurrence, listing order");
    assert_eq!(shelf.positions, [0, 1, 3], "positions stay the listing's");
    assert_eq!((shelf.offset, shelf.end), (0, 5), "the next ask continues from the listing's own end");
}

#[test]
fn a_short_list_is_one_request_that_keeps_every_card() {
    let mut server = HubServer::new(HOLD_ROWS);
    let build = project_from(&mut server, &[]);
    assert_eq!(server.requests, 1);
    assert_eq!(cards(&build), HOLD_ROWS * CARDS);
}

fn hub_json(id: &str, key: &str, title: &str, library: &str, rk: u32) -> serde_json::Value {
    serde_json::json!({
        "hubIdentifier": id,
        "title": title,
        "type": "movie",
        "key": key,
        "more": false,
        "size": 1,
        "totalSize": 1,
        "Metadata": [{
            "ratingKey": rk.to_string(),
            "type": "movie",
            "title": format!("Item {rk}"),
            "thumb": "/poster",
            "librarySectionTitle": library,
        }]
    })
}

/// Regression: duplicate `(hub_identifier, key)` hubs in an unpaged response (`len > HUB_WINDOW`)
/// must be deduplicated without inflating `counts` (preserving the unique per-type title), while
/// distinct keys sharing the same `hub_identifier` must both be kept with per-library titles.
#[test]
fn duplicate_hubs_in_unpaged_response_are_deduplicated_without_inflating_counts() {
    let mut hubs = Vec::new();
    // Duplicate (hub_identifier, key) pair, separated across a HUB_WINDOW chunk boundary.
    hubs.push(hub_json("home.movies.recent", "/hubs/sections/1/recentlyAdded", "Recently Added Movies", "Films", 1));
    // Two distinct keys sharing one hub_identifier: both must stay and disambiguate by library.
    hubs.push(hub_json("home.television.recent", "/hubs/sections/2/recentlyAdded", "Recently Added TV", "Anime", 2));
    hubs.push(hub_json("home.television.recent", "/hubs/sections/3/recentlyAdded", "Recently Added TV", "Series", 3));
    for i in 0..HUB_WINDOW {
        hubs.push(hub_json(&format!("movie.pad.{i}"), &format!("/hubs/sections/1/pad/{i}"), &format!("Pad {i}"), "Films", 100 + i as u32));
    }
    // Repeat the exact same (hub_identifier, key) as hubs[0] in a later chunk.
    hubs.push(hub_json("home.movies.recent", "/hubs/sections/1/recentlyAdded", "Recently Added Movies", "Films", 1));
    assert!(hubs.len() > HUB_WINDOW, "premise: triggers unpaged whole-list path");

    let page = serde_json::json!({ "Hub": hubs, "totalSize": hubs.len(), "offset": 0 });
    let build = project_hubs(sid(), &[], |_| serde_json::from_value(page.clone()).ok()).unwrap();

    let movies_recent: Vec<&Shelf> = build.shelves.iter().filter(|s| s.hub_id == "home.movies.recent").collect();
    assert_eq!(movies_recent.len(), 1, "duplicate (hub_identifier, key) must appear once");
    assert_eq!(
        movies_recent[0].title, "Recently Added Movies",
        "deduplicated hub must not inflate counts into the per-library title"
    );

    let tv_recent: Vec<&Shelf> = build.shelves.iter().filter(|s| s.hub_id == "home.television.recent").collect();
    assert_eq!(tv_recent.len(), 2, "distinct keys under the same hub_identifier must both be kept");
    assert_eq!(tv_recent[0].title, "Recently Added in Anime");
    assert_eq!(tv_recent[1].title, "Recently Added in Series");
}

/// Regression: when a paged response repeats a `(hub_identifier, key)` so `read_hub_list` falls
/// back to the unpaged `read(None)` request, `Projection::take` must still deduplicate it and
/// preserve `counts`.
#[test]
fn duplicate_hubs_in_read_none_fallback_are_deduplicated_without_inflating_counts() {
    let hubs = vec![
        hub_json("home.movies.recent", "/hubs/sections/1/recentlyAdded", "Recently Added Movies", "Films", 1),
        hub_json("home.movies.recent", "/hubs/sections/1/recentlyAdded", "Recently Added Movies", "Films", 1),
        hub_json("home.television.recent", "/hubs/sections/2/recentlyAdded", "Recently Added TV", "Anime", 2),
        hub_json("home.television.recent", "/hubs/sections/3/recentlyAdded", "Recently Added TV", "Series", 3),
    ];
    let page = serde_json::json!({ "Hub": hubs, "totalSize": hubs.len(), "offset": 0 });
    let mut saw_none = false;
    let build = project_hubs(sid(), &[], |req| {
        if req.is_none() { saw_none = true; }
        serde_json::from_value(page.clone()).ok()
    }).unwrap();

    assert!(saw_none, "premise: duplicate in paged window triggered read(None) fallback");
    let movies_recent: Vec<&Shelf> = build.shelves.iter().filter(|s| s.hub_id == "home.movies.recent").collect();
    assert_eq!(movies_recent.len(), 1, "duplicate (hub_identifier, key) in read(None) fallback must appear once");
    assert_eq!(
        movies_recent[0].title, "Recently Added Movies",
        "deduplicated hub in read(None) fallback must not inflate counts"
    );

    let tv_recent: Vec<&Shelf> = build.shelves.iter().filter(|s| s.hub_id == "home.television.recent").collect();
    assert_eq!(tv_recent.len(), 2, "distinct keys under the same hub_identifier must both be kept");
    assert_eq!(tv_recent[0].title, "Recently Added in Anime");
    assert_eq!(tv_recent[1].title, "Recently Added in Series");
}

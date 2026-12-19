//! A Library section's Recommended rows on the sliding window and the row ring: every row and card
//! reachable, held cards bounded, a row returning at the offset it left. The server is a closure.

use super::*;

type Container = plx_plex::plex::MediaContainer;

const ID: &str = "movie.genre";
const KEY: &str = "/hubs/sections/1/genre/5";

fn sid() -> ServerId { ServerId::from_raw(0) }

fn item(key: usize) -> serde_json::Value {
    serde_json::json!({"ratingKey": key.to_string(), "type": "movie", "title": "Movie", "thumb": "/poster"})
}

fn container(offset: usize, total: usize, keys: impl Iterator<Item = usize>) -> Container {
    serde_json::from_value(serde_json::json!({"offset": offset, "totalSize": total,
        "Metadata": keys.map(item).collect::<Vec<_>>()})).unwrap()
}

/// A hub list: `rows` hubs of twelve cards each, row `r` card `i` keyed `r * 1000 + i`.
fn hub_list(rows: usize) -> Container {
    let hubs: Vec<_> = (0..rows).map(|r| serde_json::json!({
        "hubIdentifier": format!("movie.row{r}"), "title": format!("Row {r}"), "type": "movie",
        "key": format!("/hubs/sections/1/row{r}"), "more": true, "size": 12, "totalSize": 500,
        "Metadata": (0..12).map(|i| item(r * 1000 + i)).collect::<Vec<_>>()})).collect();
    serde_json::from_value(serde_json::json!({"Hub": hubs})).unwrap()
}

/// One row whose preview is `preview` (rating keys) of a listing of `len`.
fn one_row(preview: &[usize], len: usize) -> Container {
    serde_json::from_value(serde_json::json!({"Hub": [{
        "hubIdentifier": ID, "title": "Genre", "type": "movie", "key": KEY, "more": true, "size": preview.len(),
        "totalSize": len, "Metadata": preview.iter().copied().map(item).collect::<Vec<_>>()}]})).unwrap()
}

fn published(mc: &Container) -> SecHubs {
    let mut hubs = SecHubs { armed: true, ..Default::default() };
    hubs.land_ok(parse_hubs(mc, sid(), 1).shelves);
    assert!(hubs.commit_staged(true));
    hubs
}

fn keys(shelf: &Shelf) -> Vec<String> { shelf.items.iter().map(|item| item.rk.clone()).collect() }

/// The batch read the ledger and a sample row's preview go through: one row per key, in order.
fn many(keys: &[String]) -> Option<Container> {
    Some(serde_json::from_value(serde_json::json!({
        "Metadata": keys.iter().map(|key| item(key.parse().unwrap())).collect::<Vec<_>>()})).unwrap())
}

/// One page the way the worker does it, landed the way the store does.
fn step(hubs: &mut SecHubs, ask: &RowAsk, list: impl FnMut(usize, usize) -> Option<Container>) -> bool {
    let window = hubs.committed.iter().find(|shelf| shelf.is(&ask.id, &ask.key)).cloned();
    let read = window.and_then(|window| read_shelf(sid(), &window, ask, list, many));
    hubs.land_row(ask, read)
}

fn walk(hubs: &mut SecHubs, before: bool, mut list: impl FnMut(usize, usize) -> Option<Container>) -> Vec<Vec<String>> {
    let mut windows = vec![keys(&hubs.committed[0])];
    for _ in 0..400 {
        if !hubs.want_page(hubs.revision, ID, KEY, before) { break; }
        let ask = hubs.next_ask().unwrap();
        step(hubs, &ask, &mut list);
        assert!(hubs.committed[0].items.len() <= MAX_SHELF_ITEMS, "the window is at most 24 cards");
        windows.push(keys(&hubs.committed[0]));
    }
    windows
}

fn held_cards(hubs: &SecHubs) -> usize { hubs.committed.iter().map(|shelf| shelf.items.len()).sum() }

#[test]
fn a_500_card_section_row_that_is_not_recently_added_pages_to_its_end_and_back() {
    let len = 500;
    let listing = move |start: usize, size: usize| Some(container(start, len, start..(start + size).min(len)));
    let mut hubs = published(&one_row(&(0..12).collect::<Vec<_>>(), len));
    let out = walk(&mut hubs, false, listing);
    let seen: std::collections::BTreeSet<usize> = out.iter().flatten().map(|key| key.parse().unwrap()).collect();
    assert_eq!(seen.len(), len, "every card of the row was reached");
    assert_eq!(hubs.committed[0].items.last().unwrap().rk, "499");
    assert!(!hubs.want_page(hubs.revision, ID, KEY, false), "the end of the listing ends the row");
    let back = walk(&mut hubs, true, listing);
    assert_eq!(hubs.committed[0].offset, 0);
    assert_eq!(keys(&hubs.committed[0])[0], "0", "and the way back reaches the head");
    assert!(back.len() > 10);
}

#[test]
fn a_random_section_row_shows_every_item_once() {
    let len = 90;
    // the preview is a shuffled sample of a stable listing
    let preview = [41, 7, 63, 2, 88, 19, 50, 33, 71, 5, 26, 80];
    let listing = move |start: usize, size: usize| Some(container(start, len, start..(start + size).min(len)));
    let mut hubs = published(&one_row(&preview, len));
    let out = walk(&mut hubs, false, listing);
    let mut first_seen = Vec::new();
    for window in &out {
        for key in window {
            if !first_seen.contains(key) { first_seen.push(key.clone()); }
        }
    }
    let mut sorted: Vec<usize> = first_seen.iter().map(|key| key.parse().unwrap()).collect();
    assert_eq!(first_seen[..12], preview.iter().map(usize::to_string).collect::<Vec<_>>()[..], "the preview leads");
    sorted.sort_unstable();
    assert_eq!(sorted, (0..len).collect::<Vec<_>>(), "every item of the listing, none twice");
    assert!(out.iter().all(|window| window.iter().collect::<std::collections::HashSet<_>>().len() == window.len()));
}

#[test]
fn a_listing_that_reshuffles_between_requests_still_shows_every_item_once() {
    let len = 80;
    let mut request = 0;
    let listing = move |start: usize, size: usize| {
        request += 1;
        // a stable head for the probe and the first page, then a listing that moves on every read
        let key = |p: usize| if request <= 2 { p } else { (p * 7 + request * 13) % len };
        Some(container(start, len, (start..(start + size).min(len)).map(key)))
    };
    let mut hubs = published(&one_row(&(0..12).collect::<Vec<_>>(), len));
    let out = walk(&mut hubs, false, listing);
    let mut seen: Vec<String> = Vec::new();
    for window in &out {
        for key in window {
            if !seen.contains(key) { seen.push(key.clone()); }
        }
    }
    assert_eq!(seen.len(), len, "the ledger reaches every item");
}

#[test]
fn a_rescan_through_more_than_a_window_of_known_keys_does_not_end_the_row() {
    let (len, known) = (1000, 600);
    let listing = move |start: usize, size: usize| Some(container(start, len, start..(start + size).min(len)));
    let mut hubs = published(&one_row(&(0..12).collect::<Vec<_>>(), len));
    // The row has shown 600 keys through its ledger and is on a rescan of the listing from 0.
    let shelf = &mut Arc::make_mut(&mut hubs.committed)[0];
    let window: Vec<usize> = (known - 12..known).collect();
    shelf.items = window.iter().map(|k| PmsMovie { rk: k.to_string(), sid: sid(), ..Default::default() }).collect();
    shelf.positions = window.clone();
    (shelf.offset, shelf.end, shelf.more) = (known - 12, known, true);
    shelf.row.ledger = Some(paging::Ledger { keys: (0..known).map(|k| paging::LedgerKey::new(&k.to_string())).collect(),
        active: true, next: 0, rescans: 1, ..Default::default() });
    let mut reached = std::collections::HashSet::new();
    for _ in 0..400 {
        if !hubs.want_page(hubs.revision, ID, KEY, false) { break; }
        let ask = hubs.next_ask().unwrap();
        step(&mut hubs, &ask, listing);
        reached.extend(keys(&hubs.committed[0]));
    }
    assert!(reached.contains("999"), "the rescan reached the last item");
    assert_eq!(reached.len(), len - known + 12, "every unseen item, none twice");
    assert!(!hubs.committed[0].more);
}

/// The shelf's repeat ladder reads a landing that moved nothing it sees as an ask nobody answered
/// unless the row says a page landed: the count moves on every landing, fruitful or not, and not on
/// a failure, and the 1000-item row with 600 known keys ends after one ask per landing.
#[test]
fn every_landing_on_a_section_row_moves_its_epoch_and_a_failure_does_not_and_the_walk_ends() {
    let (len, known) = (1000, 600);
    let listing = move |start: usize, size: usize| Some(container(start, len, start..(start + size).min(len)));
    let mut hubs = published(&one_row(&(0..12).collect::<Vec<_>>(), len));
    let shelf = &mut Arc::make_mut(&mut hubs.committed)[0];
    let window: Vec<usize> = (known - 12..known).collect();
    shelf.items = window.iter().map(|k| PmsMovie { rk: k.to_string(), sid: sid(), ..Default::default() }).collect();
    shelf.positions = window.clone();
    (shelf.offset, shelf.end, shelf.more) = (known - 12, known, true);
    shelf.row.ledger = Some(paging::Ledger { keys: (0..known).map(|k| paging::LedgerKey::new(&k.to_string())).collect(),
        active: true, next: 0, rescans: 1, ..Default::default() });
    let epoch = |hubs: &SecHubs| hubs.committed[0].epoch;
    assert!(hubs.want_page(hubs.revision, ID, KEY, false));
    let ask = hubs.next_ask().unwrap();
    let before = epoch(&hubs);
    step(&mut hubs, &ask, |_, _| None);
    assert_eq!(epoch(&hubs), before, "a failure is not a landing");
    let (mut asks, mut fruitless) = (0, 0);
    // the failed ask stands and the store's backoff gives it back; after that, one ask per landing
    for _ in 0..100_000 { if hubs.next_ask().is_some() { break; } hubs.tick(); }
    loop {
        let ask = match hubs.next_ask() {
            Some(ask) => ask,
            None if hubs.want_page(hubs.revision, ID, KEY, false) => hubs.next_ask().unwrap(),
            None => break,
        };
        let (e, items, end) = (epoch(&hubs), keys(&hubs.committed[0]), hubs.committed[0].end);
        step(&mut hubs, &ask, listing);
        asks += 1;
        assert_eq!(epoch(&hubs), e + 1, "every landing moves the count");
        if keys(&hubs.committed[0]) == items && hubs.committed[0].end == end { fruitless += 1; }
        assert!(asks < 400, "the walk must end");
    }
    assert!(!hubs.committed[0].more, "the row ended at the listing's end");
    assert!(fruitless > 0, "the rescan has landings that move nothing the shelf sees");
    assert!(fruitless < 100, "and they are bounded: {fruitless}");
}

#[test]
fn a_row_with_a_key_the_pager_does_not_admit_keeps_its_preview() {
    let mc: Container = serde_json::from_value(serde_json::json!({"Hub": [{
        "hubIdentifier": "test.section.unadmitted", "title": "Playlist", "type": "movie",
        "key": "/playlists/9/items", "more": true, "size": 12, "totalSize": 40,
        "Metadata": (0..12).map(item).collect::<Vec<_>>()}]})).unwrap();
    let mut hubs = published(&mc);
    assert_eq!(hubs.committed[0].items.len(), 12, "the preview stays");
    assert!(!hubs.committed[0].more, "and there is nothing to ask for");
    assert!(!hubs.want_page(hubs.revision, "test.section.unadmitted", "/playlists/9/items", false));
    hubs.set_hold(300, 310);
    assert!(!hubs.committed[0].released(), "an unpaged row retains its preview cards outside hold");
    assert_eq!(hubs.committed[0].items.len(), 12, "and keeps all twelve cards in memory");
}

#[test]
fn a_400_row_section_is_all_there_and_stays_bounded_by_arc() {
    let rows = 400;
    let mut hubs = published(&hub_list(rows));
    assert_eq!(hubs.committed.len(), rows, "no row is left off");
    assert!(hubs.retention.resident_rows() <= RETAIN_ROWS_MAX);
    assert!(held_cards(&hubs) <= RETAIN_ROWS_MAX * MAX_SHELF_ITEMS);
    let mut reached = vec![false; rows];
    let listing = |key: &str, start: usize, size: usize| {
        let row: usize = key.trim_start_matches("/hubs/sections/1/row").parse().unwrap();
        Some(container(start, 500, (start..(start + size).min(500)).map(move |i| row * 1000 + i)))
    };
    let mut hold = |hubs: &mut SecHubs, top: usize| {
        hubs.set_hold(top.saturating_sub(2), (top + 4).min(rows - 1));
        for _ in 0..40 {
            let Some(ask) = hubs.next_ask() else { break };
            let key = ask.key.clone();
            step(hubs, &ask, |start, size| listing(&key, start, size));
            assert!(hubs.retention.resident_rows() <= RETAIN_ROWS_MAX, "resident rows stay within ARC");
            assert!(held_cards(hubs) <= RETAIN_ROWS_MAX * MAX_SHELF_ITEMS, "held cards stay within ARC");
        }
        let (lo, hi) = hubs.held();
        for row in lo..=hi.min(rows - 1) {
            assert!(!hubs.committed[row].released(), "row {row} is held, so it has its cards");
            reached[row] = true;
        }
    };
    for top in (0..rows).step_by(3) { hold(&mut hubs, top); }
    for top in (0..rows).step_by(3).rev() { hold(&mut hubs, top); }
    assert!(reached.iter().all(|&reached| reached), "every row was reached");
    assert_eq!(hubs.committed.len(), rows);
}

#[test]
fn a_walked_row_outside_hold_retains_its_cards_and_offset_without_reloading() {
    let mut hubs = published(&hub_list(40));
    let listing = |key: &str, start: usize, size: usize| {
        let row: usize = key.trim_start_matches("/hubs/sections/1/row").parse().unwrap();
        Some(container(start, 500, (start..(start + size).min(500)).map(move |i| row * 1000 + i)))
    };
    let key = "/hubs/sections/1/row2";
    for _ in 0..4 {
        assert!(hubs.want_page(hubs.revision, "movie.row2", key, false));
        let ask = hubs.next_ask().unwrap();
        step(&mut hubs, &ask, |start, size| listing(key, start, size));
    }
    let (offset, first) = (hubs.committed[2].offset, hubs.committed[2].items[0].rk.clone());
    assert!(offset > 0);
    hubs.set_hold(20, 30);
    assert!(!hubs.committed[2].released(), "row 2 retains its cards outside hold");
    assert_eq!(hubs.committed[2].offset, offset, "and keeps its walked offset");
    hubs.set_hold(0, 6);
    assert!(hubs.next_ask().is_none(), "returning to row 2 issues zero reloads");
    assert_eq!((hubs.committed[2].offset, hubs.committed[2].items[0].rk.clone()), (offset, first));
}

#[test]
fn a_refresh_keeps_the_window_a_row_was_walked_to() {
    let mut hubs = published(&hub_list(5));
    let key = "/hubs/sections/1/row1";
    let listing = |start: usize, size: usize| Some(container(start, 500, (start..(start + size).min(500)).map(|i| 1000 + i)));
    assert!(hubs.want_page(hubs.revision, "movie.row1", key, false));
    let ask = hubs.next_ask().unwrap();
    step(&mut hubs, &ask, listing);
    let walked = (hubs.committed[1].offset, keys(&hubs.committed[1]));
    hubs.land_ok(parse_hubs(&hub_list(5), sid(), 1).shelves);
    assert!(hubs.commit_staged(true));
    assert_eq!((hubs.committed[1].offset, keys(&hubs.committed[1])), walked);
}

/// A hub list of rows whose key the pager does not admit: row `r` card `i` keyed `r * 1000 + i`.
fn unpaged_hub_list(rows: usize) -> Container {
    let hubs: Vec<_> = (0..rows).map(|r| serde_json::json!({
        "hubIdentifier": format!("movie.list{r}"), "title": format!("List {r}"), "type": "movie",
        "key": format!("/playlists/{r}/items"), "more": false, "size": 12, "totalSize": 12,
        "Metadata": (0..12).map(|i| item(r * 1000 + i)).collect::<Vec<_>>()})).collect();
    serde_json::from_value(serde_json::json!({"Hub": hubs})).unwrap()
}

#[test]
fn a_400_row_section_of_unpaged_rows_stays_bounded_by_arc_and_each_row_returns_with_its_cards() {
    let rows = 400;
    let mut hubs = published(&unpaged_hub_list(rows));
    assert_eq!(hubs.committed.len(), rows, "no row is left off");
    let shown: Vec<Vec<String>> = hubs.committed.iter().map(|shelf| (0..12).map(|i| {
        let row: usize = shelf.id.trim_start_matches("movie.list").parse().unwrap();
        (row * 1000 + i).to_string()
    }).collect()).collect();
    let hold = |hubs: &mut SecHubs, top: usize| {
        hubs.set_hold(top.saturating_sub(2), (top + 4).min(rows - 1));
        while let Some(ask) = hubs.next_ask() {
            assert!(ask.reload, "an unpaged row is only ever read again");
            step(hubs, &ask, |_, _| panic!("a row with no key to page by never reads a listing"));
            assert!(hubs.retention.resident_rows() <= RETAIN_ROWS_MAX, "resident rows stay within ARC");
            assert!(held_cards(hubs) <= RETAIN_ROWS_MAX * 12, "held cards stay within ARC");
        }
        let (lo, hi) = hubs.held();
        for row in lo..=hi.min(rows - 1) {
            assert_eq!(keys(&hubs.committed[row]), shown[row], "row {row} shows the cards it showed");
        }
    };
    for top in (0..rows).step_by(3) { hold(&mut hubs, top); }
    for top in (0..rows).step_by(3).rev() { hold(&mut hubs, top); }
    assert!(hubs.retention.resident_rows() <= RETAIN_ROWS_MAX);
}

#[test]
fn a_random_row_keeps_the_cards_it_showed_across_hold_moves_with_zero_reloads() {
    let preview = [41, 7, 63, 2, 88, 19, 50, 33, 71, 5, 26, 80];
    let mut hubs = published(&one_row(&preview, 90));
    hubs.set_hold(20, 30);
    assert!(!hubs.committed[0].released(), "an unprobed row retains its preview cards");
    hubs.set_hold(0, 6);
    assert!(hubs.next_ask().is_none(), "returning to the row issues zero reloads");
    assert_eq!(keys(&hubs.committed[0]), preview.iter().map(usize::to_string).collect::<Vec<_>>());
}

#[test]
fn a_refresh_gives_an_unpaged_row_the_cards_it_now_shows() {
    let mut hubs = published(&unpaged_hub_list(30));
    hubs.set_hold(20, 26);
    assert!(!hubs.committed[0].released());
    let mut fresh = parse_hubs(&unpaged_hub_list(30), sid(), 1).shelves;
    fresh[0].items.truncate(5);
    hubs.land_ok(fresh);
    assert!(hubs.commit_staged(true));
    assert_eq!(hubs.committed[0].items.len(), 5, "the refresh's own preview is what the row shows now");
    assert!(!hubs.committed[0].released());
}

/// A frame captures its views before its landings are delivered, so the tick that follows a
/// landing can ask from the window the landing replaced. The store has just cleared the row's
/// in-flight ask, so without the revision the asker read it would accept this one and slide the
/// NEW window, with focus in the middle of it.
#[test]
fn an_ask_computed_from_a_revision_the_row_has_since_left_is_refused() {
    let len = 500;
    let listing = move |start: usize, size: usize| Some(container(start, len, start..(start + size).min(len)));
    let mut hubs = published(&one_row(&(0..12).collect::<Vec<_>>(), len));
    let seen = hubs.revision;
    assert!(hubs.want_page(seen, ID, KEY, false));
    let ask = hubs.next_ask().unwrap();
    step(&mut hubs, &ask, listing);
    assert_ne!(seen, hubs.revision, "the landing published a new window");
    let window = keys(&hubs.committed[0]);
    assert!(!hubs.want_page(seen, ID, KEY, false), "the ask names a window the row no longer holds");
    assert!(hubs.next_ask().is_none());
    assert_eq!(keys(&hubs.committed[0]), window);
    assert!(hubs.want_page(hubs.revision, ID, KEY, false), "from the window that stands it is due again");
}

/// A page read that fails is asked for again by the store's own backoff, on either side, with no new
/// ask from the page: a reader held at the edge of a row presses into it and is not re-asking, so
/// the retry is the store's. (The ask used to be dropped on landing, failed or not, which left the
/// backoff with nothing to spawn: the row stayed short of its first card while the key was held.)
#[test]
fn a_failed_row_page_is_asked_for_again_without_a_new_ask_from_the_page() {
    let len = 500;
    let listing = move |start: usize, size: usize| Some(container(start, len, start..(start + size).min(len)));
    let mut hubs = published(&one_row(&(0..12).collect::<Vec<_>>(), len));
    for _ in 0..4 {
        assert!(hubs.want_page(hubs.revision, ID, KEY, false));
        let ask = hubs.next_ask().unwrap();
        step(&mut hubs, &ask, listing);
    }
    let offset = hubs.committed[0].offset;
    assert!(offset > 0, "the window has moved on from the head");
    for before in [true, false] {
        let from = hubs.committed[0].offset;
        assert!(hubs.want_page(hubs.revision, ID, KEY, before));
        let ask = hubs.next_ask().unwrap();
        step(&mut hubs, &ask, |_, _| None);
        assert_eq!(hubs.committed[0].offset, from, "a failed read moves nothing");
        let mut frames = 0;
        while hubs.next_ask().is_none() && frames < 100_000 {
            hubs.tick();
            frames += 1;
        }
        let retry = hubs.next_ask().expect("the failed page is due again once its backoff has run");
        assert_eq!((retry.before, retry.reload), (before, false), "the same page, not another");
        step(&mut hubs, &retry, listing);
        assert_ne!(hubs.committed[0].offset, from, "and it lands");
        assert!(hubs.next_ask().is_none(), "a landed page is not asked for again");
    }
}

/// The shelf repeats an ask nobody answered, so the store sees the same ask again and again: one
/// the store already holds (waiting, in flight, or backing off after a failure) is neither a second
/// read nor a restart of its backoff; one it refused for naming a window that has since been
/// replaced is taken when the shelf sends it again from the window that stands.
#[test]
fn a_repeated_ask_is_idempotent_and_one_refused_for_a_replaced_window_is_taken_when_resent() {
    let len = 500;
    let listing = move |start: usize, size: usize| Some(container(start, len, start..(start + size).min(len)));
    let mut hubs = published(&one_row(&(0..12).collect::<Vec<_>>(), len));
    let window = keys(&hubs.committed[0]);
    let revision = hubs.revision;
    assert!(hubs.want_page(revision, ID, KEY, false));
    let ask = hubs.next_ask().unwrap();
    hubs.inflight = Some((ask.clone(), false));
    for _ in 0..5 {
        assert!(!hubs.want_page(revision, ID, KEY, false), "the same ask while its read is out is not a second ask");
        assert_eq!((hubs.inflight.clone(), hubs.next_ask()), (Some((ask.clone(), false)), Some(ask.clone())));
    }
    assert!(step(&mut hubs, &ask, |_, _| None) || hubs.ask.is_some(), "a failed read keeps the ask");
    let backoff = hubs.ask_retry_left;
    assert!(backoff > 0, "and arms its backoff");
    assert!(!hubs.want_page(revision, ID, KEY, false), "a repeat while it backs off is not a new ask");
    assert_eq!(hubs.ask_retry_left, backoff, "and does not restart the backoff");
    assert_eq!(keys(&hubs.committed[0]), window, "nothing moved");
    // the ask was computed from a window a landing has since replaced: refused, nothing held
    hubs.cancel_page(ID, KEY);
    hubs.revised();
    assert!(!hubs.want_page(revision, ID, KEY, false), "the old revision is refused");
    assert!(hubs.next_ask().is_none(), "and leaves nothing behind");
    // the publication re-arms the shelf, which sends it again from the window that stands
    assert!(hubs.want_page(hubs.revision, ID, KEY, false), "the same ask, current this time, is taken");
    let ask = hubs.next_ask().unwrap();
    hubs.inflight = Some((ask.clone(), false));
    assert!(step(&mut hubs, &ask, listing));
    assert_ne!(keys(&hubs.committed[0]), window);
    assert!(hubs.next_ask().is_none(), "answered once");
}

/// Reach survives the guard: when every landing meets a stale ask (the worst frame order), the
/// ask the missed publication re-arms comes from the window that stands, and the row still
/// reaches its last card.
#[test]
fn a_row_whose_every_landing_meets_a_stale_ask_still_reaches_its_last_card() {
    let len = 500;
    let listing = move |start: usize, size: usize| Some(container(start, len, start..(start + size).min(len)));
    let mut hubs = published(&one_row(&(0..12).collect::<Vec<_>>(), len));
    let mut reached = std::collections::BTreeSet::new();
    for _ in 0..400 {
        reached.extend(keys(&hubs.committed[0]));
        let seen = hubs.revision;
        if !hubs.want_page(seen, ID, KEY, false) { break; }
        let ask = hubs.next_ask().unwrap();
        step(&mut hubs, &ask, listing);
        assert!(!hubs.want_page(seen, ID, KEY, false), "the stale ask of the landing's own frame");
    }
    assert_eq!(reached.len(), len);
    assert_eq!(hubs.committed[0].items.last().unwrap().rk, "499");
}

/// `HubHold` names rows `lo..=hi` of a catalog that a page ask does not reorder, so unlike a page
/// ask it is absolute: the last one said stands, and saying it again changes nothing. A hold read
/// from a view the frame's landing has since replaced is overwritten by the next tick's.
#[test]
fn a_hold_ask_is_absolute_so_a_stale_one_is_simply_overwritten() {
    let mut hubs = published(&hub_list(40));
    hubs.set_hold(20, 26);
    hubs.set_hold(0, 6);
    assert_eq!(hubs.held(), (0, 6), "the last ask stands whatever came before it");
    let revision = hubs.revision;
    assert!(!hubs.set_hold(0, 6), "saying it again changes nothing");
    assert_eq!(revision, hubs.revision);
}

// ---- the hub list read in windows of hubs ----------------------------------------------------

mod windows {
    use super::*;
    use crate::stores::paging::hub_list_tests::HubServer;
    use crate::stores::paging::HUB_WINDOW;

    const PEAK_MAX: usize = (RETAIN_ROWS_MAX + HUB_WINDOW) * 12;

    fn read(server: &mut HubServer, hold: (usize, usize)) -> Vec<Shelf> {
        PEAK_CARDS.with(|peak| peak.set(0));
        parse_hub_list(sid(), 1, hold, |req| server.answer(req)).expect("the list reads").shelves
    }

    fn peak() -> usize { PEAK_CARDS.with(|peak| peak.get()) }

    fn cards_of(shelves: &[Shelf]) -> usize { shelves.iter().map(|shelf| shelf.items.len()).sum() }

    #[test]
    fn a_400_row_section_is_read_in_windows_and_bounded_by_arc_budget() {
        let mut server = HubServer::new(400);
        let shelves = read(&mut server, (0, HOLD_ROWS - 1));
        assert!(server.widest <= HUB_WINDOW, "no response carries more than one window of hubs");
        assert_eq!(server.requests, 400usize.div_ceil(HUB_WINDOW));
        assert!(peak() <= PEAK_MAX, "peak held cards {} stay within {PEAK_MAX}", peak());
        assert_eq!(shelves.len(), 400);
        assert_eq!(cards_of(&shelves), RETAIN_ROWS_MAX * 12);
    }

    #[test]
    fn every_row_is_reachable_and_excess_rows_fall_back_to_descriptors() {
        let mut server = HubServer::new(400);
        let shelves = read(&mut server, (0, HOLD_ROWS - 1));
        for (row, shelf) in shelves.iter().enumerate() {
            assert_eq!(shelf.id, format!("movie.row{row}"));
            assert_eq!(shelf.key, format!("/hubs/sections/1/row{row}"));
            if row < RETAIN_ROWS_MAX {
                assert!(!shelf.released(), "row {row}");
                assert_eq!(shelf.items.len(), 12, "row {row}");
            } else {
                assert!(shelf.released(), "row {row} past RETAIN_ROWS_MAX drops to descriptor");
                assert_eq!(shelf.shown, 12, "row {row}");
            }
        }
        let last = &shelves[399];
        assert_eq!((last.shown, last.total, last.more), (12, 500, true), "a descriptor keeps what it showed and its listing");
    }

    #[test]
    fn a_refresh_while_the_user_is_on_row_200_keeps_that_rows_slot_window_and_cards() {
        let mut server = HubServer::new(400);
        let mut hubs = SecHubs { armed: true, ..Default::default() };
        hubs.land_ok(read(&mut server, (192, 208)));
        hubs.set_hold(192, 208);
        assert!(hubs.commit_staged(true));
        // the user has paged row 200 forward
        Arc::make_mut(&mut hubs.committed)[200].offset = 24;
        Arc::make_mut(&mut hubs.committed)[200].end = 48;
        hubs.land_ok(read(&mut server, (192, 208)));
        assert!(hubs.commit_staged(true));
        assert_eq!(hubs.committed[200].id, "movie.row200");
        assert_eq!((hubs.committed[200].offset, hubs.committed[200].end), (24, 48), "the window stays where it was");
        assert!(!hubs.committed[200].released());
        assert!(!hubs.committed[0].released(), "row 0 stays retained within ARC budget");
        assert!(hubs.retention.resident_rows() <= RETAIN_ROWS_MAX);
        assert!(held_cards(&hubs) <= RETAIN_ROWS_MAX * MAX_SHELF_ITEMS);
    }

    #[test]
    fn a_server_that_ignores_paging_still_yields_every_row() {
        let mut server = HubServer::new(400);
        server.honours = false;
        server.reports = false;
        let shelves = read(&mut server, (0, HOLD_ROWS - 1));
        assert_eq!((server.requests, shelves.len()), (1, 400));
        assert_eq!(cards_of(&shelves), RETAIN_ROWS_MAX * 12);
        assert!(peak() <= PEAK_MAX);
    }

    #[test]
    fn a_list_that_changes_between_windows_ends_complete_with_no_row_twice() {
        let mut server = HubServer::new(100);
        let mut calls = 0;
        let shelves = parse_hub_list(sid(), 1, (0, HOLD_ROWS - 1), |req| {
            calls += 1;
            if calls == 3 { server.rows.insert(5, 900); }
            server.answer(req)
        }).unwrap().shelves;
        let ids: Vec<String> = shelves.iter().map(|shelf| shelf.id.clone()).collect();
        let want: Vec<String> = server.rows.iter().map(|r| format!("movie.row{r}")).collect();
        assert_eq!(ids, want);
        assert_eq!(cards_of(&shelves), want.len() * 12, "every row of the restarted list keeps its cards");
    }

    #[test]
    fn a_short_section_list_is_one_request() {
        let mut server = HubServer::new(7);
        let shelves = read(&mut server, (0, HOLD_ROWS - 1));
        assert_eq!((server.requests, shelves.len()), (1, 7));
    }
}

/// Focus left the edge a page was asked from while the read was out: the page withdraws the ask, and
/// the read that lands afterwards must not slide the window from under it. An ask not yet claimed
/// is simply dropped, and asking again afterwards works.
#[test]
fn a_withdrawn_ask_is_discarded_when_its_read_lands() {
    let len = 500;
    let listing = move |start: usize, size: usize| Some(container(start, len, start..(start + size).min(len)));
    let mut hubs = published(&one_row(&(0..12).collect::<Vec<_>>(), len));
    let window = keys(&hubs.committed[0]);
    let revision = hubs.revision;
    // not yet claimed
    assert!(hubs.want_page(revision, ID, KEY, false));
    hubs.cancel_page(ID, KEY);
    assert!(hubs.next_ask().is_none(), "an unclaimed ask is dropped");
    // claimed by a worker, then withdrawn
    assert!(hubs.want_page(revision, ID, KEY, false));
    let ask = hubs.next_ask().unwrap();
    hubs.inflight = Some((ask.clone(), false));
    hubs.cancel_page(ID, KEY);
    assert!(!step(&mut hubs, &ask, listing), "the landing changes nothing");
    assert_eq!(keys(&hubs.committed[0]), window);
    assert_eq!(hubs.revision, revision);
    // and the row can be asked again, and that one lands
    assert!(hubs.want_page(revision, ID, KEY, false));
    let ask = hubs.next_ask().unwrap();
    hubs.inflight = Some((ask.clone(), false));
    assert!(step(&mut hubs, &ask, listing));
    assert_ne!(keys(&hubs.committed[0]), window);
}

#[test]
fn walking_a_170_row_section_past_hold_rows_and_back_issues_zero_reloads_and_keeps_original_cards() {
    let rows = 170;
    let mut hubs = published(&hub_list(rows));
    assert_eq!(hubs.committed.len(), rows);
    let expected: Vec<Vec<String>> = (0..rows)
        .map(|r| (0..12).map(|i| (r * 1000 + i).to_string()).collect())
        .collect();
    for top in (0..rows).step_by(3).chain((0..rows).step_by(3).rev()) {
        hubs.set_hold(top.saturating_sub(2), (top + 4).min(rows - 1));
        assert!(hubs.next_ask().is_none(), "top {top}: retained section rows within ARC budget must trigger zero reload asks");
        let (lo, hi) = hubs.held();
        for row in lo..=hi.min(rows - 1) {
            assert!(!hubs.committed[row].released(), "row {row} must stay loaded with no placeholders");
            assert_eq!(keys(&hubs.committed[row]), expected[row], "row {row} must keep its original cards");
        }
    }
}

#[test]
fn hostile_padded_section_hubs_drop_to_descriptors_within_byte_budget() {
    let pad = "Z".repeat(80 * 1024); // ~960 KiB per 12-card row (> RETAIN_ROW_BYTES_MAX)
    let hubs_json: Vec<_> = (0..40).map(|r| serde_json::json!({
        "hubIdentifier": format!("movie.pad{r}"), "title": format!("Pad {r}"), "type": "movie",
        "key": format!("/hubs/sections/1/pad{r}"), "more": true, "size": 12, "totalSize": 500,
        "Metadata": (0..12).map(|i| serde_json::json!({
            "ratingKey": (r * 1000 + i).to_string(), "type": "movie", "title": "Padded",
            "thumb": "/poster", "summary": pad,
        })).collect::<Vec<_>>()
    })).collect();
    let mc: Container = serde_json::from_value(serde_json::json!({"Hub": hubs_json})).unwrap();
    let parsed = parse_hubs_held(&mc, sid(), 1, (0, 3));
    assert_eq!(parsed.shelves.len(), 40, "every row stays addressable");
    for r in 0..=3 {
        assert!(!parsed.shelves[r].released(), "active hold band row {r} stays loaded");
    }
    for r in 4..40 {
        assert!(parsed.shelves[r].released(), "oversized unheld row {r} drops straight to descriptor");
    }

    // Same guard when the server pads SortInfo strings (`ratingImage` / `audienceRatingImage`).
    let img_pad = "Q".repeat(45 * 1024);
    let sort_json: Vec<_> = (0..10).map(|r| serde_json::json!({
        "hubIdentifier": format!("movie.sortpad{r}"), "title": format!("SortPad {r}"), "type": "movie",
        "key": format!("/hubs/sections/1/sortpad{r}"), "more": true, "size": 12, "totalSize": 500,
        "Metadata": (0..12).map(|i| serde_json::json!({
            "ratingKey": (r * 1000 + i).to_string(), "type": "movie", "title": "SortPadded",
            "thumb": "/poster", "ratingImage": img_pad, "audienceRatingImage": img_pad,
        })).collect::<Vec<_>>()
    })).collect();
    let mc2: Container = serde_json::from_value(serde_json::json!({"Hub": sort_json})).unwrap();
    let parsed2 = parse_hubs_held(&mc2, sid(), 1, (0, 1));
    assert_eq!(parsed2.shelves.len(), 10);
    for r in 2..10 {
        assert!(parsed2.shelves[r].released(), "SortInfo-padded unheld row {r} must drop to descriptor");
    }
}

#[test]
fn foreground_resume_while_scrolled_away_queues_watch_readback_when_returning_to_retained_rows() {
    let mut hubs = published(&hub_list(60));
    // User scrolls down to rows 40..46.
    hubs.set_hold(40, 46);
    assert!(hubs.take_pending_reread_keys().is_empty());
    // Foreground resume / cover re-read reads back held_items() (rows 40..46) and marks outside rows stale.
    hubs.mark_watch_stale();
    assert!(hubs.take_pending_reread_keys().is_empty(), "nothing queued until user scrolls back");
    // User scrolls back up to retained rows 0..4: cards stay loaded (0 blanks, 0 /hubs reloads)
    // AND watch-state read-back keys are queued for those newly-entered retained rows!
    hubs.set_hold(0, 4);
    assert!(hubs.next_ask().is_none(), "cached cards stay loaded with zero /hubs reloads");
    for row in 0..=4 {
        assert!(!hubs.committed[row].released(), "row {row} has zero blanks");
    }
    let reread = hubs.take_pending_reread_keys();
    assert_eq!(reread.len(), 5 * 12, "all 5 newly-entered retained rows queued for watch-state read-back");
    assert!(reread.iter().any(|(_, rk)| rk == "0") && reread.iter().any(|(_, rk)| rk == "4011"));
    // Scrolling within already-refreshed rows does not re-queue them.
    hubs.set_hold(1, 4);
    assert!(hubs.take_pending_reread_keys().is_empty(), "already refreshed rows are not re-queued");
}

#[test]
fn commit_staged_refresh_preserves_fetched_rows_outside_hold_rows() {
    let mut server = crate::stores::paging::hub_list_tests::HubServer::new(60);
    let mut hubs = SecHubs { armed: true, ..Default::default() };
    let initial = parse_hub_list(sid(), 1, (0, HOLD_ROWS - 1), |req| server.answer(req))
        .expect("initial list reads")
        .shelves;
    hubs.land_ok(initial);
    assert!(hubs.commit_staged(true));
    assert!(hubs.committed.iter().all(|shelf| !shelf.released() && shelf.items.len() == 12),
        "initial commit must retain all rows outside HOLD_ROWS");

    // Move hold deep into the section and stage a refresh.
    hubs.set_hold(40, 55);
    let mut refreshed = parse_hub_list(sid(), 1, (40, 55), |req| server.answer(req))
        .expect("refresh list reads")
        .shelves;
    // Even if a staged row outside HOLD_ROWS arrives as a released descriptor, committing must
    // preserve the already-fetched cards for that row.
    refreshed[3].shown = refreshed[3].items.len();
    refreshed[3].items.clear();
    refreshed[3].positions.clear();
    hubs.land_ok(refreshed);
    assert!(hubs.commit_staged(true));
    assert!(hubs.committed.iter().all(|shelf| !shelf.released() && shelf.items.len() == 12),
        "commit_staged must preserve fetched rows outside HOLD_ROWS");
    assert!(hubs.next_ask().is_none(), "no reload asks after refresh commit");
}

#[test]
fn deep_section_row_page_request_does_not_stall_behind_eviction_reloads() {
    let rows = 170;
    let mut hubs = published(&hub_list(rows));
    hubs.set_hold(148, 152);
    assert!(hubs.next_ask().is_none(), "moving hold to row 150 must not queue eviction reloads");
    assert!(!hubs.committed[150].released(), "row 150 must already hold its cards");
    assert!(hubs.want_page(hubs.revision, "movie.row150", "/hubs/sections/1/row150", false));
    let ask = hubs.next_ask().expect("deep row page ask is due immediately");
    assert_eq!(ask.id, "movie.row150");
    assert!(!ask.reload, "next ask must be the user's page request, not an eviction reload");
}

/// Regression (Greptile P1 #4989898009): after a deep walk in a 400-row section, a refresh bringing
/// fresh head rows while carrying deep rows must preserve an exact 1:1 bijection between
/// `hubs.retention.contains_resident` and `!shelf.released()` (no empty descriptor counted resident).
#[test]
fn section_refresh_preserves_exact_bijection_between_arc_and_loaded_shelves() {
    let rows = 400;
    let mut hubs = published(&hub_list(rows));
    // Walk deep so tail rows are loaded and early rows are evicted.
    for top in (16..rows).step_by(8) {
        hubs.set_hold(top.saturating_sub(2), (top + 2).min(rows - 1));
        while let Some(ask) = hubs.next_ask() {
            hubs.inflight = Some((ask.clone(), false));
            let row: usize = ask.id.trim_start_matches("movie.row").parse().unwrap();
            let base = row * 1000;
            let _ = step(&mut hubs, &ask, move |start, size| Some(container(start, 500, (base + start)..(base + start + size))));
        }
    }
    // Stage a refresh with fresh head rows 0..RETAIN_ROWS_MAX and released tail rows (carried over).
    let mut refreshed = parse_hubs_held(&hub_list(rows), sid(), 1, (0, HOLD_ROWS - 1)).shelves;
    for shelf in &mut refreshed[RETAIN_ROWS_MAX..] {
        let _ = release_shelf(shelf);
    }
    hubs.land_ok(refreshed);
    assert!(hubs.commit_staged(true));

    let mut loaded_count = 0usize;
    for shelf in hubs.committed.iter() {
        let key: SecRowKey = (shelf.id.clone(), shelf.key.clone());
        let resident = hubs.retention.contains_resident(&key);
        let loaded = !shelf.released();
        assert_eq!(
            resident, loaded,
            "ARC residency ({resident}) must match shelf loaded state ({loaded}) for {}",
            shelf.id
        );
        if loaded { loaded_count += 1; }
    }
    assert_eq!(loaded_count, hubs.retention.resident_rows());
    assert!(loaded_count <= RETAIN_ROWS_MAX);
}

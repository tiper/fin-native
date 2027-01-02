//! A catalog page's Related shelves (discussion #1659) against a scripted plex.tv and scripted
//! servers: what the two hubs become, which copy a title shows, and the store's second read beside the
//! record's (landing order, failure, refusal, a new title, a watch change, the read-back keys). All
//! titles and ids are synthetic.

use super::*;
use crate::pms::PmsMovie;
use crate::stores::catalog::{finish_catalog_related_with, CatalogStore};
use crate::stores::watchlist_job::{Snapshot, SnapshotData};
use crate::stores::StoreJob;
use crate::viewstate::{ViewAt, ViewEdit};
use crate::watchlist::decode_hex;
use plx_plex::plex::watchlist::{RelatedHub, WatchItem};
use plx_plex::plex::{GuidKind, GuidLookupError, ServerId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const PAGE: &str = "aaaaaaaaaaaaaaaaaaaaaa01";
const SEQUEL: &str = "aaaaaaaaaaaaaaaaaaaaaa02";
const PREQUEL: &str = "aaaaaaaaaaaaaaaaaaaaaa03";
const LIKE_A: &str = "bbbbbbbbbbbbbbbbbbbbbb01";
const LIKE_B: &str = "bbbbbbbbbbbbbbbbbbbbbb02";
const SHOW: &str = "cccccccccccccccccccccc01";

fn s(n: u16) -> ServerId {
    ServerId::from_raw(n)
}

fn movie(hex: &str, title: &str) -> WatchItem {
    WatchItem {
        hex: hex.into(),
        guid: format!("plex://movie/{hex}"),
        kind: Some(WatchKind::Movie),
        title: Some(title.into()),
        year: Some(2020),
        thumb: Some(format!("https://image.example/{hex}.jpg")),
        ..Default::default()
    }
}

fn show(hex: &str, title: &str) -> WatchItem {
    WatchItem { guid: format!("plex://show/{hex}"), kind: Some(WatchKind::Show), ..movie(hex, title) }
}

/// A server's own card for a title, as the guid lookup's row reads (`pms::parse_item`).
fn server_card(sid: ServerId, rk: &str, title: &str, watched: bool, resume_ms: i64) -> PmsMovie {
    PmsMovie { sid, rk: rk.into(), title: title.into(), watched, unwatched: !watched && resume_ms == 0, resume_ms,
        dur_ns: 100_000_000_000, thumb: format!("/library/metadata/{rk}/thumb"), ..Default::default() }
}

fn keys(rows: &crate::metadata::RelatedRows) -> (Vec<(ServerId, String)>, Vec<(ServerId, String)>) {
    let members = rows.collection.iter().flat_map(|c| c.members.iter()).map(|m| (m.sid, m.rk.clone())).collect();
    (members, rows.related.iter().map(|m| (m.sid, m.rk.clone())).collect())
}

/// **The two hubs as a server page's two shelves**: the collection in its own order with the page's
/// own title, the Related row without the page's title, without the collection's members and with each
/// title once. A title a server holds is that server's card (its key, its watch state); one no server
/// holds is a catalog card: no server, its catalog id as key, the service's poster and no mark.
#[test]
fn the_hubs_become_the_collection_shelf_and_the_related_row() {
    let collection = vec![movie(PREQUEL, "Prequel"), movie(PAGE, "Page"), movie(SEQUEL, "Sequel")];
    let similar = vec![movie(LIKE_A, "Like A"), movie(SEQUEL, "Sequel"), movie(PAGE, "Page"), show(SHOW, "Show"),
        movie(LIKE_A, "Like A again"), movie(LIKE_B, "Like B")];
    let mut held = HashMap::new();
    held.insert(format!("plex://movie/{SEQUEL}"), server_card(s(2), "42", "Sequel", true, 0));
    held.insert(format!("plex://movie/{LIKE_B}"), server_card(s(1), "7", "Like B", false, 30_000));
    let rows = related_rows(PAGE, Some(("Saga Collection".into(), collection)), &similar, &held);

    let c = rows.collection.as_ref().expect("a collection with other members is a shelf");
    assert_eq!((c.title.as_str(), c.count), ("Saga Collection", 3));
    let (members, related) = keys(&rows);
    assert_eq!(members, [(ServerId::UNSET, PREQUEL.into()), (ServerId::UNSET, PAGE.into()), (s(2), "42".into())],
        "the collection's order, the page's own title kept, the held member a server card");
    assert_eq!(related, [(ServerId::UNSET, LIKE_A.into()), (ServerId::UNSET, SHOW.into()), (s(1), "7".into())],
        "no page title, no collection member, each title once");

    let catalog = &rows.related[0];
    assert_eq!((catalog.title.as_str(), catalog.year, catalog.kind), ("Like A", 2020, 0));
    assert_eq!(catalog.thumb, format!("https://image.example/{LIKE_A}.jpg"), "the service's absolute poster");
    assert_eq!(catalog.guid, decode_hex(LIKE_A));
    assert!(!catalog.watched && catalog.resume_frac().is_none(), "a title no server holds wears no mark");
    assert_eq!(rows.related[1].kind, crate::pms::KIND_SHOW);
    let sequel = &rows.collection.as_ref().unwrap().members[2];
    assert!(sequel.watched, "a held copy keeps its real watch state");
    assert!(rows.related[2].resume_frac().is_some(), "and an in-progress copy its bar");
}

/// **A collection is a shelf only with another member**, as on a server page; the title alone in
/// its collection leaves its similar titles whole. No hubs at all is two empty shelves.
#[test]
fn a_collection_of_the_title_alone_is_no_shelf() {
    let lone = vec![movie(PAGE, "Page")];
    let similar = vec![movie(LIKE_A, "Like A"), movie(PAGE, "Page")];
    let rows = related_rows(PAGE, Some(("Saga".into(), lone)), &similar, &HashMap::new());
    assert!(rows.collection.is_none());
    assert_eq!(keys(&rows).1, [(ServerId::UNSET, LIKE_A.into())]);
    let rows = related_rows(PAGE, None, &[], &HashMap::new());
    assert!(rows.collection.is_none() && rows.related.is_empty());
}

/// A scripted plex.tv: the related list, the hubs by key, and which keys were asked.
#[derive(Default)]
struct Tv {
    hubs: Option<Vec<RelatedHub>>,
    items: HashMap<String, Vec<WatchItem>>,
    asked: Mutex<Vec<String>>,
}

impl CatalogIo for Tv {
    fn fetch(&self, _: &WatchlistAuth, _: &str) -> Result<plx_plex::plex::watchlist::CatalogItem, WatchlistError> {
        Err(WatchlistError::NotFound)
    }
    fn related(&self, _: &WatchlistAuth, hex: &str) -> Result<Vec<RelatedHub>, WatchlistError> {
        self.asked.lock().unwrap().push(format!("related {hex}"));
        self.hubs.clone().ok_or(WatchlistError::Transport)
    }
    fn hub(&self, _: &WatchlistAuth, key: &str) -> Result<Vec<WatchItem>, WatchlistError> {
        self.asked.lock().unwrap().push(key.to_owned());
        self.items.get(key).cloned().ok_or(WatchlistError::Unauthorized)
    }
    fn today(&self) -> Option<String> {
        None
    }
}

/// Scripted servers: what each holds by guid (its card), which are silent, and every question asked.
#[derive(Default)]
struct Servers {
    holds: HashMap<(ServerId, String), PmsMovie>,
    silent: Vec<ServerId>,
    asked: Mutex<Vec<(ServerId, GuidKind, Vec<String>)>>,
}

impl HeldRows for Servers {
    fn rows(&self, sid: ServerId, kind: GuidKind, guids: &[String]) -> Result<Vec<(String, PmsMovie)>, GuidLookupError> {
        self.asked.lock().unwrap().push((sid, kind, guids.to_vec()));
        if self.silent.contains(&sid) {
            return Err(GuidLookupError::Unanswered);
        }
        Ok(guids.iter().filter_map(|g| Some((g.clone(), self.holds.get(&(sid, g.clone()))?.clone()))).collect())
    }
}

fn hub(id: &str, title: &str) -> RelatedHub {
    RelatedHub { identifier: id.into(), title: title.into(), key: format!("/library/metadata/{PAGE}/{id}") }
}

fn tv() -> Tv {
    let mut tv = Tv {
        hubs: Some(vec![hub("extras", "Extras"), hub(SIMILAR_HUB, "Titles You Might Like"),
            hub("more-from-credits", "More"), hub("collection-dddddddddddddddddddddd01", "Saga Collection")]),
        ..Default::default()
    };
    tv.items.insert(format!("/library/metadata/{PAGE}/collection-dddddddddddddddddddddd01"),
        vec![movie(PAGE, "Page"), movie(SEQUEL, "Sequel")]);
    tv.items.insert(format!("/library/metadata/{PAGE}/{SIMILAR_HUB}"), vec![movie(LIKE_A, "Like A"), show(SHOW, "Show")]);
    tv
}

fn auth() -> WatchlistAuth {
    WatchlistAuth { client_id: "test-client".into(), credential: "test-credential".into(), user: Default::default(), generation: 1 }
}

/// **The read asks the two hubs it shows and nothing else, then the servers in the Watchlist's copy
/// order**: the first server that holds a title keeps it, a later one is asked only for what is still
/// unheld, a silent server holds nothing, and movies and shows are asked apart.
#[test]
fn the_read_asks_two_hubs_then_the_servers_in_copy_order() {
    let tv = tv();
    let sequel = format!("plex://movie/{SEQUEL}");
    let mut servers = Servers { silent: vec![s(3)], ..Default::default() };
    servers.holds.insert((s(1), sequel.clone()), server_card(s(1), "11", "Sequel on 1", false, 0));
    servers.holds.insert((s(2), sequel.clone()), server_card(s(2), "22", "Sequel on 2", false, 0));
    servers.holds.insert((s(2), format!("plex://show/{SHOW}")), server_card(s(2), "23", "Show on 2", false, 0));
    let answer = read_related(&tv, &servers, &[s(3), s(2), s(1)], &auth(), PAGE).expect("the list was read");
    assert!(!answer.complete, "server 3 did not answer: the answer is incomplete, and a re-read asks again");
    let rows = &answer.rows;

    assert_eq!(*tv.asked.lock().unwrap(), [format!("related {PAGE}"),
        format!("/library/metadata/{PAGE}/collection-dddddddddddddddddddddd01"), format!("/library/metadata/{PAGE}/{SIMILAR_HUB}")],
        "the collection and the similar titles only");
    let (members, related) = keys(rows);
    assert_eq!(members, [(ServerId::UNSET, PAGE.into()), (s(2), "22".into())], "the first server in copy order that holds it");
    assert_eq!(related, [(ServerId::UNSET, LIKE_A.into()), (s(2), "23".into())]);
    let asked = servers.asked.lock().unwrap();
    let of = |kind: GuidKind| asked.iter().filter(|(_, k, _)| *k == kind).map(|(sid, _, g)| (*sid, g.len())).collect::<Vec<_>>();
    assert_eq!(of(GuidKind::Movie), [(s(3), 3), (s(2), 3), (s(1), 2)],
        "a silent server holds nothing; the next is asked only for the titles still unheld");
    assert_eq!(of(GuidKind::Show), [(s(3), 1), (s(2), 1)], "once every show is held, no server is asked more");
}

/// **A list that cannot be read is a failed read**; a hub that cannot be read is a shelf with nothing
/// on it, and the other hub still shows.
#[test]
fn a_failed_list_fails_the_read_and_a_failed_hub_empties_its_shelf() {
    let failed = Tv { hubs: None, ..Default::default() };
    assert!(read_related(&failed, &Servers::default(), &[s(1)], &auth(), PAGE).is_none());
    let whole = read_related(&tv(), &Servers::default(), &[s(1)], &auth(), PAGE).unwrap();
    assert!(whole.complete, "both hubs and the server answered");
    let mut tv = tv();
    tv.items.remove(&format!("/library/metadata/{PAGE}/collection-dddddddddddddddddddddd01"));
    let answer = read_related(&tv, &Servers::default(), &[s(1)], &auth(), PAGE).unwrap();
    assert!(!answer.complete, "a hub that could not be read is asked again");
    assert!(answer.rows.collection.is_none());
    assert_eq!(keys(&answer.rows).1, [(ServerId::UNSET, LIKE_A.into()), (ServerId::UNSET, SHOW.into())]);
}

/// **A catalog page's collection holds every member the hub answered**, not the server page's
/// preview: its heading opens no collection page, so the shelf is the only way to a member.
#[test]
fn a_catalog_collection_holds_every_member() {
    let members: Vec<WatchItem> = (0..crate::metadata::COLLECTION_PREVIEW + 5)
        .map(|i| movie(&format!("eeeeeeeeeeeeeeeeeeee{i:04}"), &format!("Part {i}"))).collect();
    let rows = related_rows(PAGE, Some(("Long Saga".into(), members)), &[], &HashMap::new());
    let c = rows.collection.expect("a shelf");
    assert_eq!((c.members.len(), c.count), (crate::metadata::COLLECTION_PREVIEW + 5, crate::metadata::COLLECTION_PREVIEW + 5));
}

// ---- the store ----------------------------------------------------------------------------------

fn record_item() -> plx_plex::plex::watchlist::CatalogItem {
    plx_plex::plex::watchlist::CatalogItem { item: movie(PAGE, "Page"), ..Default::default() }
}

/// plex.tv for the store: the record, and the related reads of [`tv`].
struct Both(Tv);

impl CatalogIo for Both {
    fn fetch(&self, _: &WatchlistAuth, _: &str) -> Result<plx_plex::plex::watchlist::CatalogItem, WatchlistError> {
        Ok(record_item())
    }
    fn related(&self, a: &WatchlistAuth, hex: &str) -> Result<Vec<RelatedHub>, WatchlistError> {
        self.0.related(a, hex)
    }
    fn hub(&self, a: &WatchlistAuth, key: &str) -> Result<Vec<WatchItem>, WatchlistError> {
        self.0.hub(a, key)
    }
    fn today(&self) -> Option<String> {
        None
    }
}

/// Servers 1 and 2, both reachable, 2 first in copy order.
fn snapshot() -> Snapshot {
    SnapshotData { reach: vec![(s(1), true, 2), (s(2), true, 0), (s(3), false, 0)], ..Default::default() }.into()
}

fn page_hex() -> [u8; 12] {
    decode_hex(PAGE).unwrap()
}

/// Open the page as the Bridge does (`open`, then `read_related`) and take the two jobs apart.
fn opened(store: &mut CatalogStore) -> (StoreJob, StoreJob) {
    store.open(page_hex(), &crate::watchlist::WatchlistInput::for_test(1));
    store.read_related(snapshot());
    let mut jobs = store.take_jobs();
    assert_eq!(jobs.len(), 2, "the record's read and the related read");
    let related = jobs.remove(1);
    (jobs.remove(0), related)
}

fn run_record(job: StoreJob) {
    let StoreJob::Catalog(job, port) = job else { panic!("not the record's read") };
    crate::stores::catalog::finish_catalog_job(&port, job.addr, job.req);
}

fn run_related(job: StoreJob, servers: &Servers) {
    let StoreJob::CatalogRelated(job, port) = job else { panic!("not the related read") };
    finish_catalog_related_with(&port, job.addr, servers, &job.req);
}

fn profile() -> Arc<plx_plex::plex::session::CurrentProfile> {
    crate::watchlist::WatchlistInput::profile_for_test(1)
}

fn page(store: &CatalogStore) -> Option<&crate::metadata::Detail> {
    match &store.load {
        Load::Loaded(record) => Some(&record.detail),
        _ => None,
    }
}

fn held_sequel() -> Servers {
    let mut servers = Servers::default();
    servers.holds.insert((s(2), format!("plex://movie/{SEQUEL}")), server_card(s(2), "22", "Sequel", false, 0));
    servers
}

/// **Whichever read lands first, the shelves are on the page once both are in**: rows before the
/// record wait for it, rows after it go on at once, and each landing raises the notice. Only the
/// reachable servers are asked, in the Watchlist's copy order: server 2 (copy rank 0) before server 1
/// (rank 2, first on the roster), so the copy both hold is server 2's.
#[test]
fn the_related_rows_reach_the_page_whichever_read_lands_first() {
    let mut servers = held_sequel();
    servers.holds.insert((s(1), format!("plex://movie/{SEQUEL}")), server_card(s(1), "11", "Sequel on 1", false, 0));
    for related_first in [true, false] {
        let mut store = CatalogStore::with_io(Arc::new(Both(tv())));
        let (record, related) = opened(&mut store);
        if related_first {
            run_related(related, &servers);
            assert!(!store.pump(&profile()), "rows with no page to go on change nothing yet");
            assert!(page(&store).is_none());
            run_record(record);
        } else {
            run_record(record);
            assert!(store.pump(&profile()));
            assert!(page(&store).is_some_and(|d| d.related.is_empty() && d.collection.is_none()), "the record alone");
            run_related(related, &servers);
        }
        let before = store.gen();
        assert!(store.pump(&profile()), "the landing changes the page");
        assert!(store.gen() > before, "and raises the notice");
        let d = page(&store).unwrap();
        let members: Vec<_> = crate::metadata::shelf_tiles(d).map(|m| (m.sid, m.rk.as_str())).collect();
        assert_eq!(members, [(ServerId::UNSET, LIKE_A), (ServerId::UNSET, SHOW), (ServerId::UNSET, PAGE), (s(2), "22")],
            "related_first={related_first}");
        assert!(!store.related_owed(), "every read answered: nothing owed");
        assert!(!store.view(&crate::stores::watchlist::WatchlistStore::default()).related_pending, "landed: nothing to wait for");
        assert!(servers.asked.lock().unwrap().iter().all(|(sid, _, _)| *sid != s(3)), "an unreachable server is not asked");
        servers.asked.lock().unwrap().clear();
    }
}

/// **A failed related read leaves the page its record and says so** (a re-read asks it again); a
/// refused job is asked again after the retry ladder, and nothing in between; a new title's open
/// retires the old read, whose landing then reaches nothing.
#[test]
fn a_failed_read_is_owed_again_a_refused_one_retried_and_a_stale_one_dropped() {
    let mut store = CatalogStore::with_io(Arc::new(Both(Tv { hubs: None, ..Default::default() })));
    let (record, related) = opened(&mut store);
    let watchlist = crate::stores::watchlist::WatchlistStore::default();
    run_record(record);
    store.pump(&profile());
    assert!(store.view(&watchlist).related_pending, "the record is in, its shelves are still out: a restore onto them waits");
    run_related(related, &Servers::default());
    store.pump(&profile());
    assert!(store.related_owed() && page(&store).is_some_and(|d| d.related.is_empty()));
    assert!(!store.view(&watchlist).related_pending, "a failed read is nothing to wait for");

    // A server that did not answer: the shelves are shown as far as they could be read, and owed again.
    let mut store = CatalogStore::with_io(Arc::new(Both(tv())));
    let (record, related) = opened(&mut store);
    run_record(record);
    run_related(related, &Servers { silent: vec![s(2)], ..held_sequel() });
    store.pump(&profile());
    assert!(store.related_owed(), "a partial answer is asked again");
    assert!(page(&store).is_some_and(|d| crate::metadata::shelf_tiles(d).all(|m| !m.sid.is_set())),
        "the silent server's copy reads as a catalog card until then");

    let mut store = CatalogStore::with_io(Arc::new(Both(tv())));
    let (record, related) = opened(&mut store);
    run_record(record);
    let StoreJob::CatalogRelated(job, port) = related else { panic!() };
    plx_machine::job::Port::refused(&port, job.addr);
    store.pump(&profile());
    for _ in 0..crate::stores::catalog::RETRY_FRAMES {
        assert!(store.take_jobs().is_empty(), "nothing is asked while the ladder runs");
        store.pump(&profile());
    }
    let again = store.take_jobs();
    assert!(matches!(again.as_slice(), [StoreJob::CatalogRelated(..)]), "asked again once");

    let mut store = CatalogStore::with_io(Arc::new(Both(tv())));
    let (_record, related) = opened(&mut store);
    store.open(decode_hex(LIKE_A).unwrap(), &crate::watchlist::WatchlistInput::for_test(1));
    run_related(related, &held_sequel());
    store.pump(&profile());
    assert!(!store.related_owed() && page(&store).is_none(), "the old title's rows reach nothing");
}

/// **A watch change reaches the server cards of the shelves, as on a server page**, and only they
/// are the page's keys for a read-back: a catalog card names no server.
#[test]
fn a_watch_change_patches_a_server_card_and_only_server_cards_are_held() {
    let mut store = CatalogStore::with_io(Arc::new(Both(tv())));
    let (record, related) = opened(&mut store);
    run_record(record);
    run_related(related, &held_sequel());
    store.pump(&profile());
    assert_eq!(store.held_keys(&page_hex()), [(s(2), "22".to_string())]);
    assert!(store.held_keys(&decode_hex(LIKE_A).unwrap()).is_empty(), "another title's page holds nothing of this one");

    let before = store.gen();
    assert!(store.apply_edit(&ViewAt::leaf(s(2), "22"), ViewEdit::Watched(true)));
    assert!(store.gen() > before, "the page is told");
    let d = page(&store).unwrap();
    assert!(crate::metadata::shelf_tiles(d).any(|m| m.rk == "22" && m.watched), "the tick, now watched");
    assert!(!store.apply_edit(&ViewAt::leaf(s(1), "22"), ViewEdit::Watched(true)), "another server's key 22 is another title");
    assert!(!store.apply_edit(&ViewAt::leaf(ServerId::UNSET, LIKE_A), ViewEdit::Watched(true)),
        "a change that names no server is about no card here");
    assert!(crate::metadata::shelf_tiles(page(&store).unwrap()).all(|m| m.sid.is_set() || !m.watched),
        "a catalog card never wears a mark");
}

/// **A press made while the read was out survives its landing** (#1960 review): the read is stamped on
/// the shared view-state ledger when it is asked, and every watch change published after the stamp is
/// made again on the rows it brings before they go on the page, whichever of the record and the rows
/// lands first. A change published before the read was asked is the server's to answer.
#[test]
fn a_press_made_while_the_related_read_was_out_survives_its_landing() {
    for related_first in [true, false] {
        // the stores' own ledger, as `Stores` shares it with the catalog store
        let mut stores = crate::stores::Stores::default();
        stores.catalog = CatalogStore::with_io(Arc::new(Both(tv())));
        stores.share_view_ledger();
        let ledger = stores.view_ledger.clone();
        let store = &mut stores.catalog;
        let (record, related) = opened(store);
        // the user marks the held sequel watched; the server answers without it
        ledger.record(&ViewAt::leaf(s(2), "22"), ViewEdit::Watched(true));
        if related_first {
            run_related(related, &held_sequel());
            store.pump(&profile());
            run_record(record);
        } else {
            run_record(record);
            store.pump(&profile());
            run_related(related, &held_sequel());
        }
        store.pump(&profile());
        let d = page(store).expect("the page");
        assert!(crate::metadata::shelf_tiles(d).any(|m| m.rk == "22" && m.watched),
            "related_first={related_first}: the press the reply did not know of stands");
    }
    let ledger = crate::viewledger::ViewLedger::default();
    let mut store = CatalogStore::with_io(Arc::new(Both(tv())));
    store.share_ledger(&ledger);
    ledger.record(&ViewAt::leaf(s(2), "22"), ViewEdit::Watched(true));
    let (record, related) = opened(&mut store);
    run_record(record);
    run_related(related, &held_sequel());
    store.pump(&profile());
    assert!(crate::metadata::shelf_tiles(page(&store).unwrap()).any(|m| m.rk == "22" && !m.watched),
        "a change made before the read was asked is not made again over the server's answer");
}

/// **A settled read matched against servers that have since moved is stale** (#1960 review): a server
/// that came back (or went away) makes the page's re-read match again, so a title it holds becomes its
/// card. The same servers, or a read still out, are not stale.
#[test]
fn a_settled_related_read_is_stale_once_the_servers_move() {
    let mut store = CatalogStore::with_io(Arc::new(Both(tv())));
    let (record, related) = opened(&mut store);
    let back: Snapshot = SnapshotData { reach: vec![(s(1), true, 2), (s(2), true, 0), (s(3), true, 1)], ..Default::default() }.into();
    assert!(!store.related_stale(&back), "a read still out is answered anyway");
    run_record(record);
    run_related(related, &held_sequel());
    store.pump(&profile());
    assert!(!store.related_stale(&snapshot()), "the same servers");
    assert!(store.related_stale(&back), "server 3 came back");
    let gone: Snapshot = SnapshotData { reach: vec![(s(2), true, 0)], ..Default::default() }.into();
    assert!(store.related_stale(&gone), "server 1 went away");
}

/// **BACK onto a title the store still holds asks its shelves nothing** (the recent records, #1958):
/// the shelves are on the held record and so is how their read settled, so the page's restore has
/// nothing to wait for. Servers that moved since make them wanted again.
#[test]
fn back_onto_a_held_title_keeps_its_shelves_and_asks_them_nothing() {
    let mut store = CatalogStore::with_io(Arc::new(Both(tv())));
    let (record, related) = opened(&mut store);
    run_record(record);
    run_related(related, &held_sequel());
    store.pump(&profile());
    let input = crate::watchlist::WatchlistInput::for_test(1);
    store.open(decode_hex(LIKE_A).unwrap(), &input);
    assert!(store.related_wanted(&snapshot()), "a title opened afresh owes its shelves a read");
    let _ = store.take_jobs();
    store.open(page_hex(), &input);
    assert!(store.take_jobs().is_empty(), "the record is held: nothing is read");
    assert!(!store.related_wanted(&snapshot()), "its shelves settled over these same servers");
    assert!(!store.view(&crate::stores::watchlist::WatchlistStore::default()).related_pending, "nothing to wait for");
    assert!(page(&store).is_some_and(|d| crate::metadata::shelf_tiles(d).any(|m| m.rk == "22")), "the shelves are there");
    let back: Snapshot = SnapshotData { reach: vec![(s(1), true, 2), (s(2), true, 0), (s(3), true, 1)], ..Default::default() }.into();
    assert!(store.related_wanted(&back), "a server came back since: matched again");
}

/// **A watch change made while a page was held for BACK is on it when it comes back** (#1960
/// review): the held page is shown as it is held and its shelves are not read again, so a press (or a
/// stop, or a read-back) on a title it shows patches the held cards too, and the held page's server
/// cards are still the page's keys for the read-back a covered page owes.
#[test]
fn a_watch_change_while_a_page_is_held_for_back_is_on_it_when_it_comes_back() {
    let mut store = CatalogStore::with_io(Arc::new(Both(tv())));
    let (record, related) = opened(&mut store);
    run_record(record);
    run_related(related, &held_sequel());
    store.pump(&profile());
    let input = crate::watchlist::WatchlistInput::for_test(1);
    store.open(decode_hex(LIKE_A).unwrap(), &input);
    let _ = store.take_jobs();
    assert_eq!(store.held_keys(&page_hex()), [(s(2), "22".to_string())], "the held page's cards are still read back");
    assert!(store.apply_edit(&ViewAt::leaf(s(2), "22"), ViewEdit::Watched(true)), "the held card changed");
    store.open(page_hex(), &input);
    assert!(crate::metadata::shelf_tiles(page(&store).unwrap()).any(|m| m.rk == "22" && m.watched),
        "BACK shows the tick the press made while the page was under another");
}

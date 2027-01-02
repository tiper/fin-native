//! The held-key enumerators of the single-current stores (search, person, collection): each names
//! the items its page holds cards for and only for the page it is asked about.

use super::collection::{CollectionCmd, CollectionStore};
use super::content_arg::ContentArg;
use super::person::{PersonCmd, PersonStore};
use super::search::SearchStore;
use crate::collection::{CollectionStatus, CollectionTarget};
use crate::pms::PmsMovie;
use crate::search::{Item, Kind, Shelf};
use plx_plex::plex::collections::CollectionRef;
use plx_plex::plex::ServerId;

fn movie(rk: &str) -> PmsMovie {
    PmsMovie { sid: ServerId::UNSET, rk: rk.into(), ..Default::default() }
}

fn rks(keys: &super::HeldKeys) -> Vec<&str> {
    keys.iter().map(|(_, k)| k.as_str()).collect()
}

#[test]
fn search_holds_its_media_cards_only() {
    let _g = plx_base::testlock::serial();
    let mut store = SearchStore::default();
    assert!(store.held_keys().is_empty(), "no result shelves hold nothing");
    store.publish_shelves_for_test(vec![
        Shelf { epoch: 0, window: Default::default(), kind: Kind::Movie,
            items: vec![Item::Media(movie("1")), Item::Media(movie("2")), Item::Media(movie("1"))] },
    ]);
    assert_eq!(rks(&store.held_keys()), ["1", "2"], "deduplicated, in shelf order");
}

#[test]
fn person_holds_its_shelves_for_that_person_only() {
    let _g = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    let mut store = PersonStore::default();
    let arg = ContentArg::Person {
        sid: ServerId::UNSET, key: "42".into(), guid: String::new(), name: "N".into(), thumb: String::new() };
    assert!(store.held_keys(&arg).is_empty(), "no person mounted");
    let keys = plx_plex::plex::ClientKeys::default();
    let input = crate::person::PersonInput { keys: &keys, session: None, visible_generation: 0,
                profile_scope: 0, owner_epoch: 0, profile_generation: 0, tenure: 0, profile_key: "",
        controlled: false, profile_refused: false, credits_refused: false, dev_bio: None, dev_credits: None };
    store.run_with_input(PersonCmd::Open { sid: ServerId::UNSET, key: "42".into(), guid: String::new(), name: "N".into(), thumb: String::new() }, &input);
    store.install_for_test(vec![movie("a"), movie("b")], vec![movie("c")]);
    assert_eq!(rks(&store.held_keys(&arg)), ["a", "b", "c"]);
    let other = ContentArg::Person {
        sid: ServerId::UNSET, key: "43".into(), guid: String::new(), name: "M".into(), thumb: String::new() };
    assert!(store.held_keys(&other).is_empty(), "another person's page holds nothing of this one");
    assert!(store.held_keys(&ContentArg::Detail { sid: ServerId::UNSET, rk: "42".into() }).is_empty());
}

#[test]
fn collection_holds_its_wanted_window_for_that_collection_only() {
    let _g = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    let mut store = CollectionStore::default();
    let id = CollectionRef::by_rk(ServerId::UNSET, "col", 1, "C");
    let arg = ContentArg::Collection(id.clone());
    assert!(store.held_keys(&arg).is_empty());
    store.run(CollectionCmd::Open { target: CollectionTarget { id, want: 4 } }, &plx_plex::plex::ClientKeys::default());
    store.install_for_test((0..10).map(|i| movie(&format!("m{i}"))).collect(), CollectionStatus::Ready);
    store.run(CollectionCmd::Window { wanted: 2..5, focus: None, restore: None }, &plx_plex::plex::ClientKeys::default());
    assert_eq!(rks(&store.held_keys(&arg)), ["m2", "m3", "m4"]);
    let other = ContentArg::Collection(CollectionRef::by_rk(ServerId::UNSET, "other", 1, "O"));
    assert!(store.held_keys(&other).is_empty());
}

/// **A catalog page holds the server cards of its Related shelves** (discussion #1659), for the
/// notification map as for the read-back: the copies a server holds, never a card no server holds,
/// and only for the title the page is about.
#[test]
fn a_catalog_page_holds_the_server_cards_of_its_related_shelves() {
    let _g = plx_base::testlock::serial();
    let hex = crate::watchlist::decode_hex("0123456789abcdef01234567").unwrap();
    let mut stores = super::Stores::default();
    let item = plx_plex::plex::watchlist::CatalogItem {
        item: plx_plex::plex::watchlist::WatchItem { hex: "0123456789abcdef01234567".into(),
            kind: Some(plx_plex::plex::watchlist::WatchKind::Movie), title: Some("T".into()), ..Default::default() },
        ..Default::default()
    };
    let mut record = crate::catalog::record_of(&item, None);
    let held = PmsMovie { sid: ServerId::from_raw(2), rk: "22".into(), ..Default::default() };
    let catalog = PmsMovie { sid: ServerId::UNSET, rk: "bbbbbbbbbbbbbbbbbbbbbb01".into(), ..Default::default() };
    record.set_related(crate::metadata::RelatedRows { related: vec![catalog, held], ..Default::default() });
    stores.catalog.install_for_test(hex, record);
    let page = [ContentArg::Catalog { hex }];
    let shown = super::notify_map::Shown::default();
    assert!(stores.holds(ServerId::from_raw(2), "22", &page, shown), "the held copy is on the page");
    assert!(!stores.holds(ServerId::UNSET, "bbbbbbbbbbbbbbbbbbbbbb01", &page, shown), "a catalog card is owed nothing");
    let other = [ContentArg::Catalog { hex: [9; 12] }];
    assert!(!stores.holds(ServerId::from_raw(2), "22", &other, shown), "another title's page holds nothing of this one");
}

//! The Favorites tab key by key, on the route rig ([`World`]) over a scripted favourites read.
use super::*;
use super::super::test_support::World;
use plx_machine::machine::Key;
use plx_screens::item_menu::finnative::FinAction;
use std::sync::Mutex;

type Server = Arc<Mutex<Option<Vec<Favorite>>>>;

fn title(rk: &str, kind: i32, name: &str) -> Favorite {
    let item = PmsMovie { sid: ServerId::from_raw(0), rk: rk.into(), kind, title: name.into(), unwatched: true, ..Default::default() };
    favorite(item, ListingFacts::default())
}

fn three() -> Vec<Favorite> {
    vec![title("moon", 0, "Moon"), title("ark", 1, "Ark"), title("zed", 0, "Zed")]
}

/// The tab opened over a server that answers `server`'s list, or fails while it holds `None`.
fn favorites(name: &str, list: Option<Vec<Favorite>>) -> (World, Server) {
    let mut w = World::movies_library(name, false);
    let server: Server = Arc::new(Mutex::new(list));
    let answer = Arc::clone(&server);
    w.bridge.bridge().retained.favorites = Some(Favorites::reading(move |_| answer.lock().unwrap().clone()));
    super::super::nav_tab(&mut w.d, &mut w.bridge.bridge(), HomeTab::Watchlist, None, None);
    settle(&mut w);
    assert!(w.on(&AppArg::Watchlist), "the heart opens the Watchlist's page");
    (w, server)
}

/// Frames with the feed run as the loop runs it, until a read's worker and the page's motion are done.
fn settle(w: &mut World) {
    for _ in 0..80 {
        w.bridge.bridge().watchlist_feed(&mut w.d);
        w.frames(1);
        plx_base::task::drain_workers_for_test();
    }
}

/// The page asks for `request`, as the loop performs it.
fn ask(w: &mut World, request: WatchlistOut) {
    let entry = w.d.nav.top_page().unwrap().id;
    let ret = ReturnState { focus: w.d.focus(), ..Default::default() };
    crate::app::content::watchlist_request(&mut w.d, &mut w.bridge.bridge(), entry, request, ret);
    w.frames(1);
}

fn page(w: &World) -> &WatchlistScreen {
    w.d.top_screen().and_then(|s| s.as_any()).and_then(|a| a.downcast_ref()).expect("the tab's page is on top")
}

fn listed(w: &World) -> Vec<String> {
    page(w).tiles().iter().map(|tile| tile.row.guid.clone()).collect()
}

#[test]
fn the_tab_lists_the_favourites_and_ok_opens_the_title() {
    let (mut w, _server) = favorites("fav-open", Some(three()));
    assert_eq!(listed(&w), ["moon", "ark", "zed"]);
    assert_eq!(w.elem(), page(&w).elem_at(0), "the first title holds the arrival");
    w.press(Key::Ok);
    settle(&mut w);
    assert!(w.on(&AppArg::Content(ContentArg::Detail { sid: ServerId::from_raw(0), rk: "moon".into() })));
}

/// OK on a collection opens its page, BACK returns to its card, and its size reaches the page.
#[test]
fn ok_on_a_collection_opens_its_page_and_back_returns_to_its_card() {
    let mut set = title("set", KIND_COLLECTION, "Best of").item;
    set.child_count = 3;
    let (mut w, _server) = favorites("fav-collection", Some(vec![title("moon", 0, "Moon"), favorite(set, ListingFacts::default())]));
    assert_eq!(w.bridge.bridge().retained.watchlist.facts["set"].listing, collection_listing(3));
    w.press(Key::Right);
    settle(&mut w);
    let card = page(&w).elem_at(1);
    assert_eq!(w.elem(), card);
    w.press(Key::Ok);
    settle(&mut w);
    let collection = CollectionRef::by_rk(ServerId::from_raw(0), "set", 0, "Best of");
    assert!(w.on(&AppArg::Content(ContentArg::Collection(collection))));
    w.press(Key::Back);
    settle(&mut w);
    assert_eq!((w.on(&AppArg::Watchlist), w.elem()), (true, card));
}

#[test]
fn taking_the_mark_off_drops_the_title_and_a_landed_mark_reads_the_list_again() {
    let (mut w, server) = favorites("fav-remove", Some(three()));
    crate::app::finnative::item_action(FinAction::Unfavorite("ark".into()), &mut w.d, &mut w.bridge.bridge());
    settle(&mut w);
    assert_eq!(listed(&w), ["moon", "zed"]);
    *server.lock().unwrap() = Some(vec![title("new", 0, "New"), title("moon", 0, "Moon")]);
    plx_jellyfin::jellyfin::favorites::moved();
    w.bridge.bridge().watchlist_feed(&mut w.d);
    let due = &mut w.bridge.bridge().retained.watchlist.reread_at;
    assert!(due.is_some(), "news waits out its burst");
    *due = Some(crate::app::clock::now());
    settle(&mut w);
    assert_eq!(listed(&w), ["new", "moon"]);
}

#[test]
fn the_hold_menu_is_the_titles_own_card_menu() {
    let (mut w, _server) = favorites("fav-hold", Some(three()));
    ask(&mut w, WatchlistOut::Hold { index: 1, guid: "ark".into(), state: TileState::Available, copy: None });
    let arg = w.d.nav.modals.surfaces.iter().find_map(|s| match &s.entry.arg { AppArg::ItemMenu(arg) => Some(arg), _ => None }).expect("a menu");
    assert_eq!((arg.rk.as_str(), arg.watchlist.is_none()), ("ark", true));
    assert!(matches!(&arg.kind, ItemMenuKind::Card { row, from_deck: false } if row.title == "Ark"));
}

#[test]
fn the_sort_and_filter_menu_opens_on_the_lists_own_value_and_sets_it() {
    let (mut w, _server) = favorites("fav-options", Some(three()));
    let shows = WatchlistOptionsState { type_: plx_screens::watchlist::options::TypeFilter::Shows, ..Default::default() };
    ask(&mut w, WatchlistOut::SetOptions(shows));
    settle(&mut w);
    assert_eq!(listed(&w), ["ark"]);
    ask(&mut w, WatchlistOut::OpenOptions);
    assert!(w.d.nav.modals.surfaces.iter().any(|s| matches!(&s.entry.arg, AppArg::WatchlistMenu(arg) if arg.options == shows)));
}

#[test]
fn a_list_that_cannot_be_read_says_so_and_try_again_reads_it() {
    let (mut w, server) = favorites("fav-fail", None);
    assert!(listed(&w).is_empty());
    assert_eq!(w.bridge.bridge().retained.watchlist.list, Some(ListState::Failed));
    *server.lock().unwrap() = Some(three());
    ask(&mut w, WatchlistOut::Retry);
    settle(&mut w);
    assert_eq!(listed(&w).len(), 3);
}

#[test]
fn skeletons_stand_until_the_first_read_lands_and_open_nothing() {
    let mut w = World::movies_library("fav-loading", false);
    let (land, landed) = std::sync::mpsc::channel();
    let landed = Mutex::new(landed);
    w.bridge.bridge().retained.favorites = Some(Favorites::reading(move |_| landed.lock().unwrap().recv().unwrap()));
    super::super::nav_tab(&mut w.d, &mut w.bridge.bridge(), HomeTab::Watchlist, None, None);
    for _ in 0..80 {
        w.bridge.bridge().watchlist_feed(&mut w.d);
        w.frames(1);
    }
    assert_eq!((listed(&w).len(), w.elem()), (WAITING as usize, page(&w).elem_at(0)));
    w.press(Key::Ok);
    assert!(w.on(&AppArg::Watchlist));
    land.send(Some(three())).unwrap();
    settle(&mut w);
    assert_eq!((listed(&w), w.elem()), (vec!["moon".into(), "ark".into(), "zed".into()], page(&w).elem_at(0)));
}

/// **The page is drawn with its posters from the first frame it is on**: the picture the route dip fades in,
/// and holds while the page moves, is taken then. Opened again, it has its titles.
#[test]
fn the_first_frame_of_the_page_has_its_posters() {
    let (mut w, _server) = favorites("fav-first-frame", Some(three()));
    let open = |w: &mut World| {
        super::super::nav_tab(&mut w.d, &mut w.bridge.bridge(), HomeTab::Home, None, None);
        settle(w);
        super::super::nav_tab(&mut w.d, &mut w.bridge.bridge(), HomeTab::Watchlist, None, None);
        while !w.on(&AppArg::Watchlist) {
            w.bridge.bridge().watchlist_feed(&mut w.d);
            w.frames(1);
        }
        page(w).tiles().len()
    };
    assert_eq!(open(&mut w), 3, "the titles held from the last visit");
    w.bridge.bridge().retained.favorites = Some(Favorites::reading(|_| None));
    assert_eq!(open(&mut w), WAITING as usize, "skeletons, with nothing read yet");
}

/// **BACK goes to the tab before Home**: from down the list to its top, then the heart, then Home.
#[test]
fn back_reaches_the_heart_before_home() {
    let many = (0..40).map(|n| title(&format!("t{n}"), 0, "T")).collect();
    let (mut w, _server) = favorites("fav-back", Some(many));
    let heart = Some(plx_ui::widgets::TAB_KEY_WATCHLIST);
    let back = |w: &mut World| {
        w.press(Key::Back);
        settle(w);
        (w.on(&AppArg::Watchlist), w.elem())
    };
    for _ in 0..3 {
        w.press(Key::Down);
        settle(&mut w);
    }
    let top = page(&w).elem_at(0);
    assert_eq!(back(&mut w), (true, top));
    assert_eq!(back(&mut w), (true, heart));
    for _ in 0..2 {
        w.press(Key::Down); // the header, then the list
        settle(&mut w);
    }
    assert_eq!((w.on(&AppArg::Watchlist), w.elem()), (true, top));
    assert_eq!(back(&mut w), (true, heart));
    assert!(!back(&mut w).0, "the heart leaves for Home");
}

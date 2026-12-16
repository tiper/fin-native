//! **The Favorites tab**: the Watchlist's page over the user's favourite movies and shows. A
//! Jellyfin server has no plex.tv list, so while its backend is installed `app/watchlist.rs` hands
//! the page's feed and its requests here. The page, its Sort & Filter menu and its motion are
//! upstream's; the list is [`list::FavoritesList`], which performs no IO.
//!
//! A child of `app/watchlist.rs`, whose feed record ([`Feed`]) and page lookup it shares.
//!
//! A tile carries no matched copy: the page's `ServerMatch` names an item by Plex's number, and a
//! Jellyfin id is not one. So OK arrives as `OpenCatalog` with the item's id, and [`Bridge::favorites_request`]
//! opens its Detail page.

use std::sync::Arc;

use plx_data::pms::PmsMovie;
use plx_data::watchlist::model::TileState;
use plx_jellyfin::jellyfin::mailbox::Mailbox;
use plx_plex::plex::{ListingFacts, ServerId};
use plx_screens::registry::ItemMenuArg;
use plx_screens::watchlist::page::WatchlistOut;

use super::*;

mod list;
use list::{FavoritesList, ReadId, Status};

/// Titles one request asks for; the whole list is read, a page at a time.
const PAGE: i64 = 200;

type Read = dyn Fn(ServerId) -> Option<Vec<PmsMovie>> + Send + Sync;

/// The tab's list, its one read and the answer.
pub(crate) struct Favorites {
    list: FavoritesList,
    /// The server's news as of the last read ([`favorites::revision`](plx_jellyfin::jellyfin::favorites::revision)).
    revision: u32,
    read: Arc<Read>,
    arrivals: Arc<Mailbox<(ReadId, Option<Vec<PmsMovie>>)>>,
}

impl Favorites {
    /// The tab's reader while a backend that keeps favourites is installed; `None` leaves the tab
    /// to the Watchlist.
    pub(crate) fn when_offered() -> Option<Self> {
        crate::app::finnative::favorites_tab().then(|| Self::reading(read_list))
    }

    fn reading(read: impl Fn(ServerId) -> Option<Vec<PmsMovie>> + Send + Sync + 'static) -> Self {
        Self { list: FavoritesList::default(), revision: 0, read: Arc::new(read), arrivals: Arc::default() }
    }

    fn start(&self, id: ReadId, server: ServerId) {
        let (read, arrivals) = (Arc::clone(&self.read), Arc::clone(&self.arrivals));
        if !plx_base::task::spawn_off_frame("favorites", move |_| arrivals.push((id, read(server)))) {
            self.arrivals.push((id, None));
        }
    }
}

/// The whole list from `server`, or `None` when any page of it could not be read. OFF THE FRAME.
fn read_list(server: ServerId) -> Option<Vec<PmsMovie>> {
    use plx_jellyfin::jellyfin::translate::{shelf_key, FAVORITE_TITLES};
    let client = plx_plex::plex::client_for(server)?;
    let key = shelf_key(FAVORITE_TITLES);
    let (mut items, mut start) = (Vec::new(), 0);
    loop {
        let page = client.hub_items_paged(&key, start, PAGE)?;
        items.extend(page.metadata.iter().map(|item| plx_data::pms::parse_item(item, server)));
        start += PAGE;
        if page.metadata.is_empty() || start >= page.total_size {
            return Some(items);
        }
    }
}

/// What the page draws of `m` beyond its row.
fn facts(m: &PmsMovie) -> MatchedFacts {
    MatchedFacts {
        thumb: m.thumb.clone(),
        watched: m.watched,
        resume: m.resume_frac(),
        blur: m.has_blur.then_some(m.blur),
        listing: ListingFacts {
            genre: m.genre.clone(),
            video_resolution: m.video_resolution.clone(),
            hdr: m.hdr,
            dolby_vision: m.dolby_vision,
            content_rating: Some(m.rating.clone()).filter(|rating| !rating.is_empty()),
            audience_rating: m.audience_rating,
            duration_ms: Some(m.dur_ns / 1_000_000).filter(|ms| *ms > 0),
            leaf_count: m.leaf_count,
            viewed_leaf_count: m.viewed_leaf_count,
            season_count: u32::try_from(m.child_count).ok().filter(|n| *n > 0),
        },
    }
}

/// The hold menu of `item`, where `arg` hangs the Watchlist's: the card menu every poster has, whose
/// favourite row takes it off this list.
fn card_menu(item: PmsMovie, arg: ItemMenuArg) -> ItemMenuArg {
    let (sid, rk) = (item.sid, item.rk.clone());
    ItemMenuArg { sid, rk, kind: ItemMenuKind::Card { row: Box::new(item), from_deck: false }, catalog: None, watchlist: None, ..arg }
}

impl Bridge<'_> {
    /// Is the tab the user's favourites rather than the plex.tv Watchlist?
    pub(crate) fn lists_favorites(&self) -> bool {
        self.retained.favorites.is_some()
    }

    /// Once a frame, in `watchlist_feed`'s place: read the list for a page that just mounted, and again
    /// when the server has news while the page is the one in front, and hand the page what changed. As
    /// there, a page under a menu that veils it is told nothing until the menu is gone.
    pub(super) fn favorites_feed(&mut self, d: &mut Dispatcher<AppHost>) {
        let Some(favorites) = &mut self.retained.favorites else { return };
        let feed = &mut self.retained.watchlist;
        for (id, items) in favorites.arrivals.take() {
            favorites.list.landed(id, items);
        }
        let page_veiled = d.modal_presentation().read.page_veiled();
        let in_front = Self::watchlist_page_on_top(d);
        let Some((instance, screen)) = Self::watchlist_page(d) else {
            *feed = Feed::default();
            return;
        };
        if feed.instance != Some(instance) {
            *feed = Feed { instance: Some(instance), ..Feed::default() };
            favorites.list.open(Self::profile_scope());
        }
        let revision = plx_jellyfin::jellyfin::favorites::revision();
        if in_front && std::mem::replace(&mut favorites.revision, revision) != revision {
            favorites.list.reread();
        }
        // Every library is the one server's. With none listed yet the read stays owed.
        let server = self.retained.directory.view().sections().iter().find_map(|section| section.sid);
        if let Some((server, id)) = server.and_then(|server| Some((server, favorites.list.take_read()?))) {
            favorites.start(id, server);
        }
        let list = &mut favorites.list;
        list.restore(|rk| plx_plex::plex::favorite_mark(rk) == Some(true));
        if page_veiled {
            return;
        }
        let mut changed = false;
        if feed.art_server != Some(server) {
            feed.art_server = Some(server);
            screen.input(WatchlistIn::ArtServer(server));
            changed = true;
        }
        let (sort, filter) = list.options();
        let options = WatchlistOptionsState::from_specs(sort, filter);
        if feed.options != Some(options) {
            feed.options = Some(options);
            screen.input(WatchlistIn::Options(options));
            changed = true;
        }
        if feed.generation != Some(list.gen()) {
            feed.generation = Some(list.gen());
            if let Some(rk) = feed.removed.take() {
                screen.input(WatchlistIn::Removed(rk));
                feed.list = None;
            }
            let (mut tiles, mut now_facts) = (Vec::new(), HashMap::new());
            for (row, item) in list.shown() {
                tiles.push(WatchTile { row: row.clone(), state: TileState::Available, copy: None });
                now_facts.insert(row.guid.clone(), facts(item));
            }
            screen.input(WatchlistIn::Rows(tiles));
            for (rk, facts) in &now_facts {
                if feed.facts.get(rk) != Some(facts) {
                    screen.input(WatchlistIn::Facts(rk.clone(), facts.clone()));
                }
            }
            feed.facts = now_facts;
            changed = true;
        }
        let state = match list.status() {
            Status::Loading => ListState::Loading,
            Status::Ready => ListState::Ready { total: list.total() },
            Status::Failed => ListState::Failed,
        };
        if feed.list != Some(state) {
            feed.list = Some(state);
            screen.input(WatchlistIn::List(state));
            changed = true;
        }
        if changed {
            note_feed_landing(d, StoreId::Watchlist);
        }
    }

    /// What the page or its Sort & Filter menu asked, answered here when it concerns the list; what is
    /// the same on either list (the strip, BACK) comes back for `content::watchlist_request` to do.
    pub(crate) fn favorites_request(
        &mut self, d: &mut Dispatcher<AppHost>, entry: EntryId, request: WatchlistOut, ret: ReturnState<u32, PageMemory>,
    ) -> Option<(WatchlistOut, ReturnState<u32, PageMemory>)> {
        let Some(Favorites { list, .. }) = &mut self.retained.favorites else { return Some((request, ret)) };
        match request {
            WatchlistOut::SetOptions(options) => {
                let (sort, filter) = options.specs();
                list.set_options(sort, filter);
            }
            WatchlistOut::Retry => list.retry(),
            WatchlistOut::OpenOptions => {
                let (sort, filter) = list.options();
                if let Some(arg) = self.watchlist_menu_arg(d, entry) {
                    open_watchlist_menu(d, WatchlistMenuArg { options: WatchlistOptionsState::from_specs(sort, filter), ..arg });
                }
            }
            WatchlistOut::Hold { guid: rk, state, copy, .. } => {
                if let Some(item) = list.item(&rk).cloned() {
                    if let Some(arg) = self.watchlist_hold_arg(d, entry, ret.focus, &rk, state, copy) {
                        open_item_menu(d, card_menu(item, arg));
                    }
                }
            }
            WatchlistOut::OpenCatalog(rk) => {
                if let Some(sid) = list.item(&rk).map(|item| item.sid) {
                    open_detail(d, self, sid, &rk, None, Some(ret));
                }
            }
            other => return Some((other, ret)),
        }
        None
    }

    /// The favourite mark of `rk` was just taken off, from any menu: it leaves the list, with the
    /// page's removal landing when the page is what the press was made on.
    pub(crate) fn favorite_removed(&mut self, rk: &str, from_page: bool) {
        if self.retained.favorites.as_mut().is_some_and(|favorites| favorites.list.remove(rk)) && from_page {
            self.retained.watchlist.removed = Some(rk.to_owned());
        }
    }
}

#[cfg(test)]
mod tests;

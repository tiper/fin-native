//! **The Favorites tab**: the Watchlist's page over the user's favourite movies, shows and collections. A
//! Jellyfin server has no plex.tv list, so while its backend is installed `app/watchlist.rs` hands
//! the page's feed and its requests here. The page, its Sort & Filter menu and its motion are
//! upstream's; the list is [`list::FavoritesList`], which performs no IO.
//!
//! A child of `app/watchlist.rs`, whose feed record ([`Feed`]) and page lookup it shares.
//!
//! A tile carries no matched copy: the page's `ServerMatch` names an item by Plex's number, and a
//! Jellyfin id is not one. So OK arrives as `OpenCatalog` with the item's id, and [`Bridge::favorites_request`]
//! opens its Detail page, or a collection's own.

use std::sync::Arc;

use plx_data::pms::{PmsMovie, KIND_COLLECTION};
use plx_data::watchlist::model::TileState;
use plx_jellyfin::jellyfin::mailbox::Mailbox;
use plx_plex::plex::{collections::CollectionRef, ListingFacts, ServerId};
use plx_screens::registry::ItemMenuArg;
use plx_screens::watchlist::page::WatchlistOut;

use super::*;

mod list;
use list::{row_of, Favorite, FavoritesList, ReadId, Status};

/// Two rows of the page's six columns.
const WAITING: u32 = 12;

type Read = dyn Fn(ServerId) -> Option<Vec<Favorite>> + Send + Sync;

/// The tab's list, its one read and the answer.
pub(crate) struct Favorites {
    list: FavoritesList,
    /// The server's news as of the last read ([`favorites::revision`](plx_jellyfin::jellyfin::favorites::revision)).
    revision: u32,
    read: Arc<Read>,
    arrivals: Arc<Mailbox<(ReadId, Option<Vec<Favorite>>)>>,
}

impl Favorites {
    /// The tab's reader while a backend that keeps favourites is installed; `None` leaves the tab
    /// to the Watchlist.
    pub(crate) fn when_offered() -> Option<Self> {
        crate::app::finnative::favorites_tab().then(|| Self::reading(read_list))
    }

    fn reading(read: impl Fn(ServerId) -> Option<Vec<Favorite>> + Send + Sync + 'static) -> Self {
        Self { list: FavoritesList::default(), revision: 0, read: Arc::new(read), arrivals: Arc::default() }
    }

    fn start(&self, id: ReadId, server: ServerId) {
        let (read, arrivals) = (Arc::clone(&self.read), Arc::clone(&self.arrivals));
        if !plx_base::task::spawn_off_frame("favorites", move |_| arrivals.push((id, read(server)))) {
            self.arrivals.push((id, None));
        }
    }
}

/// The whole list from `server`, or `None` when it could not be read. OFF THE FRAME.
fn read_list(server: ServerId) -> Option<Vec<Favorite>> {
    use plx_jellyfin::jellyfin::translate::{shelf_key, FAVORITE_TITLES};
    let page = plx_plex::plex::client_for(server)?.hub_items_paged(&shelf_key(FAVORITE_TITLES), 0, 0)?;
    Some(page.metadata.iter().map(|m| favorite(plx_data::pms::parse_item(m, server), m.listing_facts())).collect())
}

fn favorite(item: PmsMovie, mut listing: ListingFacts) -> Favorite {
    if item.kind == KIND_COLLECTION {
        // what tells the page this movie row is a collection (`plx_screens::watchlist::finnative`)
        listing.leaf_count = Some(u32::try_from(item.child_count).unwrap_or(0));
    }
    let facts = MatchedFacts {
        thumb: item.thumb.clone(),
        watched: item.watched,
        resume: item.resume_frac(),
        blur: item.has_blur.then_some(item.blur),
        listing,
    };
    Favorite { item, facts }
}

/// What stands on the page until the first read lands: a screenful of titles nothing is known of yet,
/// which the grid draws as the skeleton posters every page loads with. OK on one opens nothing.
fn waiting() -> impl Iterator<Item = WatchTile> {
    (0..WAITING).map(|n| {
        let row = row_of(&PmsMovie { rk: format!("waiting-{n}"), ..Default::default() }, n);
        WatchTile { row, state: TileState::Unknown, copy: None }
    })
}

/// The hold menu of `item`, hung where the Watchlist's `arg` is: the card menu every poster has, whose
/// favourite row takes it off this list.
fn card_menu(item: &PmsMovie, arg: ItemMenuArg) -> ItemMenuArg {
    ItemMenuArg { anchor: arg.anchor, ..card_menu_arg(item, false, false, arg.host, arg.focus, None) }
}

/// BACK from the page's top goes to its tab first, and from there Home. The Watchlist's leaves at once, so
/// the seat is made here, where its request to leave arrives; an `Enter` would not do, because the page takes
/// one it did not ask for as its arrival, and seats its first title.
fn seat_heart(d: &mut Dispatcher<AppHost>, instance: InstanceId, entry: EntryId, from: Option<FocusKey<u32>>) {
    let to = FocusKey { entry, elem: plx_ui::widgets::TAB_KEY_WATCHLIST };
    d.set_focus_in(Some(to), Some(plx_ui::containers::tabs::STRIP));
    let moved = ScreenEvent::FocusMoved { from, to, by: plx_ui::screen::By::Restore };
    d.emit(MachineId::Nav, Fx::Deliver(MachineId::Instance(instance), Delivery::Screen(moved)));
}

impl Bridge<'_> {
    /// Once a frame, in `watchlist_feed`'s place: read the list for a page that just mounted, and again
    /// a little after the server's news while the page is the one in front, and hand the page what
    /// changed. As there, a page under a menu that veils it is told nothing until the menu is gone.
    /// `false`: the tab is the plex.tv Watchlist, and none of this was done.
    pub(super) fn favorites_feed(&mut self, d: &mut Dispatcher<AppHost>) -> bool {
        let Some(favorites) = &mut self.retained.favorites else { return false };
        let feed = &mut self.retained.watchlist;
        for (id, items) in favorites.arrivals.take() {
            favorites.list.landed(id, items);
        }
        let page_veiled = d.modal_presentation().read.page_veiled();
        let in_front = Self::watchlist_page_on_top(d);
        let Some((instance, screen)) = Self::watchlist_page(d) else {
            *feed = Feed::default();
            return true;
        };
        if feed.instance != Some(instance) {
            *feed = Feed { instance: Some(instance), ..Feed::default() };
            favorites.list.open(Self::profile_scope());
            favorites.revision = plx_jellyfin::jellyfin::favorites::revision();
        }
        // A write is news when it lands and again when the server echoes it: one read answers both.
        let now = crate::app::clock::now();
        let revision = plx_jellyfin::jellyfin::favorites::revision();
        if in_front && std::mem::replace(&mut favorites.revision, revision) != revision {
            feed.reread_at = Some(now.wrapping_add(REREAD_DELAY_MS));
        }
        if feed.reread_at.is_some_and(|at| now.wrapping_sub(at) as i32 >= 0) {
            feed.reread_at = None;
            favorites.list.reread();
        }
        // The one server, known before any of its libraries: a read of one out of reach fails, and says so.
        let server = self.retained.directory.view().sources().first().map(|(sid, _)| *sid);
        if let Some((server, id)) = server.and_then(|server| Some((server, favorites.list.take_read()?))) {
            favorites.start(id, server);
        }
        let list = &mut favorites.list;
        list.restore(|rk| plx_plex::plex::favorite_mark(rk) == Some(true));
        if page_veiled {
            return true;
        }
        let mut changed = false;
        if feed.art_server.replace(server) != Some(server) {
            screen.input(WatchlistIn::ArtServer(server));
            changed = true;
        }
        let options = list.options();
        if feed.options.replace(options) != Some(options) {
            screen.input(WatchlistIn::Options(options));
            changed = true;
        }
        if feed.generation.replace(list.gen()) != Some(list.gen()) {
            if let Some(rk) = feed.removed.take() {
                feed.facts.remove(&rk); // as the page does
                screen.input(WatchlistIn::Removed(rk));
                feed.list = None;
            }
            let mut tiles = Vec::new();
            // the facts before the rows: each rebuilds the tiles the page has, and a page just mounted has none
            for (row, it) in list.shown() {
                if feed.facts.get(&row.guid) != Some(&it.facts) {
                    feed.facts.insert(row.guid.clone(), it.facts.clone());
                    screen.input(WatchlistIn::Facts(row.guid.clone(), it.facts.clone()));
                }
                tiles.push(WatchTile { row: row.clone(), state: TileState::Available, copy: None });
            }
            if list.status() == Status::Loading {
                tiles.extend(waiting());
            }
            screen.input(WatchlistIn::Rows(tiles));
            changed = true;
        }
        let state = match list.status() {
            Status::Loading => ListState::Loading,
            Status::Ready => ListState::Ready { total: list.total() },
            Status::Failed => ListState::Failed,
        };
        if feed.list.replace(state) != Some(state) {
            screen.input(WatchlistIn::List(state));
            changed = true;
        }
        if changed {
            note_feed_landing(d, StoreId::Watchlist);
        }
        true
    }

    /// Feed a page that mounted in this frame before its first draw. The route dip takes its picture of
    /// the page there and shows it until the page stops moving, so one fed on the next frame fades in, and
    /// stands, with no posters.
    pub(crate) fn favorites_mounted(&mut self, d: &mut Dispatcher<AppHost>) {
        let fed = self.retained.watchlist.instance;
        if Self::watchlist_page(d).is_some_and(|(instance, _)| fed != Some(instance)) {
            self.favorites_feed(d);
        }
    }

    /// What the page or its Sort & Filter menu asked, answered here when it concerns the list, or is BACK
    /// from the page itself, which goes to the heart first; what is the same on either list (the strip, BACK
    /// from it) comes back for `content::watchlist_request` to do.
    pub(crate) fn favorites_request(
        &mut self, d: &mut Dispatcher<AppHost>, entry: EntryId, request: WatchlistOut, ret: ReturnState<u32, PageMemory>,
    ) -> Option<(WatchlistOut, ReturnState<u32, PageMemory>)> {
        let Some(Favorites { list, .. }) = &mut self.retained.favorites else { return Some((request, ret)) };
        match request {
            WatchlistOut::SetOptions(options) => list.set_options(options),
            WatchlistOut::Retry => list.retry(),
            WatchlistOut::OpenOptions => {
                let options = list.options();
                if let Some(arg) = self.watchlist_menu_arg(d, entry) {
                    open_watchlist_menu(d, WatchlistMenuArg { options, ..arg });
                }
            }
            WatchlistOut::Hold { guid: rk, state, copy, .. } => {
                if let Some(item) = list.item(&rk).cloned() {
                    if let Some(arg) = self.watchlist_hold_arg(d, entry, ret.focus, &rk, state, copy) {
                        open_item_menu(d, card_menu(&item, arg));
                    }
                }
            }
            WatchlistOut::OpenCatalog(rk) => {
                if let Some(item) = list.item(&rk) {
                    let sid = item.sid;
                    if item.kind == KIND_COLLECTION {
                        let collection = CollectionRef::by_rk(sid, &rk, item.sec, &item.title);
                        nav_push_with_return(d, AppArg::Content(ContentArg::Collection(collection)), ret);
                    } else {
                        open_detail(d, self, sid, &rk, None, Some(ret));
                    }
                }
            }
            WatchlistOut::Back if ret.focus.is_some_and(|key| key.elem < plx_ui::dispatch::STRIP_BASE) => {
                let (instance, _) = Self::watchlist_page(d)?;
                seat_heart(d, instance, entry, ret.focus);
            }
            other => return Some((other, ret)),
        }
        None
    }

    /// The favourite mark of `rk` was just taken off, from a menu or a Detail page: it leaves the list, with the
    /// page's removal landing when the page is what the press was made on.
    pub(crate) fn favorite_removed(&mut self, rk: &str, from_page: bool) {
        if self.retained.favorites.as_mut().is_some_and(|favorites| favorites.list.remove(rk)) && from_page {
            self.retained.watchlist.removed = Some(rk.to_owned());
        }
    }
}

#[cfg(test)]
mod tests;

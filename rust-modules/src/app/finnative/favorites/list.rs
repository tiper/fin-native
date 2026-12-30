//! **The user's favourite movies, videos, shows and collections** as the Favorites tab lists them.
//!
//! State only, and no IO: the list says when a read is owed ([`FavoritesList::take_read`]), the
//! application runs it and hands back the whole list ([`FavoritesList::landed`]). Sorting and
//! filtering are the Watchlist's own ([`sorted_filtered`]), over the list held, so neither asks the
//! server. The list arrives newest in the library first, which is the order "Date added" keeps.
use plx_data::pms::{PmsMovie, KIND_COLLECTION, KIND_MOVIE, KIND_SHOW};
use plx_data::watchlist::model::{Kind, WatchRow};
use plx_data::watchlist::order::sorted_filtered;
use plx_screens::watchlist::options::WatchlistOptionsState;
use plx_screens::watchlist::page::MatchedFacts;

/// Where the list stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// The first read has not landed.
    #[default]
    Loading,
    Ready,
    /// The first read failed. A list that has landed is kept instead.
    Failed,
}

/// One read of the list, handed back with its answer: an answer to any other read is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadId(u32);

/// A favourite as it was read: the item, and what the page draws of it beyond its row.
#[derive(Clone, PartialEq)]
pub struct Favorite {
    pub item: PmsMovie,
    pub facts: MatchedFacts,
}

#[derive(Default)]
pub struct FavoritesList {
    /// The profile the list is of ([`FavoritesList::open`]).
    profile: Option<u32>,
    status: Status,
    items: Vec<Favorite>,
    /// Parallel to `items`: what the order and the filter read.
    rows: Vec<WatchRow>,
    /// Indices into `items`, filtered and ordered.
    shown: Vec<usize>,
    options: WatchlistOptionsState,
    /// Items whose mark was just taken off: hidden until a read no longer lists them, or shown again
    /// when the server refused ([`FavoritesList::restore`]).
    leaving: Vec<String>,
    owed: bool,
    last_read: u32,
    reading: Option<ReadId>,
    gen: u32,
}

impl FavoritesList {
    /// A page opened for `profile`: the list is read, and one held for the same profile stays up
    /// meanwhile. Another profile's is dropped, with the read still out for it.
    pub fn open(&mut self, profile: u32) {
        if self.profile != Some(profile) {
            *self = Self { profile: Some(profile), last_read: self.last_read, gen: self.gen, ..Self::default() };
            self.gen += 1;
        }
        self.reread();
    }

    /// The list may have moved: read it again.
    pub fn reread(&mut self) {
        self.owed = true;
    }

    /// Try again after a failed first read.
    pub fn retry(&mut self) {
        if self.status == Status::Failed {
            self.status = Status::Loading;
            self.gen += 1;
        }
        self.reread();
    }

    /// The read the application owes now, one at a time.
    pub fn take_read(&mut self) -> Option<ReadId> {
        if self.reading.is_some() || !std::mem::take(&mut self.owed) {
            return None;
        }
        self.last_read += 1;
        self.reading = Some(ReadId(self.last_read));
        self.reading
    }

    /// The answer to `read`: the whole list, or `None` when it could not be read.
    pub fn landed(&mut self, read: ReadId, items: Option<Vec<Favorite>>) {
        if self.reading != Some(read) {
            return;
        }
        self.reading = None;
        match items {
            Some(mut items) => {
                items.retain(|it| matches!(it.item.kind, KIND_MOVIE | KIND_SHOW | KIND_COLLECTION));
                if self.status == Status::Ready && self.items == items {
                    return;
                }
                self.status = Status::Ready;
                self.rows = items.iter().zip(0..).map(|(it, order)| row_of(&it.item, order)).collect();
                self.items = items;
                self.leaving.retain(|rk| self.items.iter().any(|it| it.item.rk == *rk));
                self.arrange();
            }
            None if self.status == Status::Loading => {
                self.status = Status::Failed;
                self.gen += 1;
            }
            None => {}
        }
    }

    /// `rk` is no longer a favourite: it leaves the list now. Returns whether it was on it.
    pub fn remove(&mut self, rk: &str) -> bool {
        let listed = self.item(rk).is_some() && !self.leaving.iter().any(|gone| gone == rk);
        if listed {
            self.leaving.push(rk.to_owned());
            self.arrange();
        }
        listed
    }

    /// Put back every item [`remove`](Self::remove) hid that is a favourite again (the server refused).
    pub fn restore(&mut self, is_favorite: impl Fn(&str) -> bool) {
        let before = self.leaving.len();
        self.leaving.retain(|rk| !is_favorite(rk));
        if self.leaving.len() != before {
            self.arrange();
        }
    }

    pub fn set_options(&mut self, options: WatchlistOptionsState) {
        if self.options != options {
            self.options = options;
            self.arrange();
        }
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn options(&self) -> WatchlistOptionsState {
        self.options
    }

    /// Moves whenever what the page shows does.
    pub fn gen(&self) -> u32 {
        self.gen
    }

    /// The whole list's length, before the filter.
    pub fn total(&self) -> usize {
        self.items.len() - self.leaving.len()
    }

    /// The titles to show, in order.
    pub fn shown(&self) -> impl Iterator<Item = (&WatchRow, &Favorite)> {
        self.shown.iter().map(|&i| (&self.rows[i], &self.items[i]))
    }

    pub fn item(&self, rk: &str) -> Option<&PmsMovie> {
        self.items.iter().map(|it| &it.item).find(|m| m.rk == rk)
    }

    fn arrange(&mut self) {
        let (sort, filter) = self.options.specs();
        // every favourite is on the server that lists it
        let mut shown = sorted_filtered(&self.rows, &sort, &filter, &|_| true);
        // a collection's row is a movie's, and it is neither a movie nor a show to filter by
        if filter.kind.is_some() {
            shown.retain(|&i| self.items[i].item.kind != KIND_COLLECTION);
        }
        shown.retain(|&i| !self.leaving.contains(&self.rows[i].guid));
        self.shown = shown;
        self.gen += 1;
    }
}

/// `m`, a movie, a video, a show or a collection (the last a movie's row: [`plx_screens::watchlist::finnative`]),
/// as the Watchlist's page reads a title. The page keys a title by its guid, which is the item's own id
/// here; `hex`, a plex.tv id, stays empty.
pub fn row_of(m: &PmsMovie, order: u32) -> WatchRow {
    WatchRow {
        guid: m.rk.clone(),
        hex: [0; 12],
        kind: if m.kind == KIND_SHOW { Kind::Show } else { Kind::Movie },
        title: m.title.clone(),
        title_sort: String::new(),
        year: Some(m.year).filter(|year| *year > 0),
        added_at: m.added_at,
        release: Some(m.aired.clone()).filter(|date| !date.is_empty()),
        rating: m.audience_rating,
        released: true,
        order,
        thumb: m.thumb.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_data::watchlist::order::SortKey;
    use plx_plex::plex::ServerId;
    use plx_screens::watchlist::options::TypeFilter;

    fn title(rk: &str, kind: i32, name: &str) -> Favorite {
        let item = PmsMovie { sid: ServerId::from_raw(1), rk: rk.into(), kind, title: name.into(), unwatched: true, ..Default::default() };
        Favorite { item, facts: MatchedFacts::default() }
    }

    fn three() -> Vec<Favorite> {
        vec![title("a", 0, "Moon"), title("b", 1, "Ark"), title("c", 0, "Zed")]
    }

    fn landed(items: Vec<Favorite>) -> FavoritesList {
        let mut list = FavoritesList::default();
        list.open(1);
        answer(&mut list, Some(items));
        list
    }

    /// The read `list` owes, answered at once.
    fn answer(list: &mut FavoritesList, items: Option<Vec<Favorite>>) {
        let read = list.take_read().expect("a read is owed");
        list.landed(read, items);
    }

    fn shown(list: &FavoritesList) -> Vec<&str> {
        list.shown().map(|(row, it)| {
            assert_eq!(row.guid, it.item.rk, "a row and its item stay together");
            row.guid.as_str()
        }).collect()
    }

    #[test]
    fn the_list_keeps_the_servers_order_and_sorts_and_filters_without_a_read() {
        let mut items = three();
        items.insert(1, title("e", 3, "An episode"));
        let mut list = landed(items);
        assert_eq!((list.status(), list.total(), shown(&list)), (Status::Ready, 3, vec!["a", "b", "c"]));
        list.set_options(WatchlistOptionsState { sort: SortKey::Title, descending: false, ..Default::default() });
        assert_eq!(shown(&list), ["b", "a", "c"]);
        list.set_options(WatchlistOptionsState { type_: TypeFilter::Movies, descending: false, ..Default::default() });
        assert_eq!((shown(&list), list.total()), (vec!["c", "a"], 3));
        assert_eq!(list.take_read(), None);
    }

    /// A collection has no type to be filtered by, and one with no date or rating sorts after what has.
    #[test]
    fn a_collection_is_listed_and_sorted_but_is_neither_a_movie_nor_a_show() {
        let mut items = three();
        items[0].item.aired = "2001-05-01".into();
        items[0].item.audience_rating = Some(7.0);
        items.insert(0, title("set", 4, "Best of"));
        let mut list = landed(items);
        assert_eq!((shown(&list), list.total()), (vec!["set", "a", "b", "c"], 4));
        let by = |sort, type_, descending| WatchlistOptionsState { sort, type_, descending, ..Default::default() };
        for (options, want) in [
            (by(SortKey::DateAdded, TypeFilter::All, false), vec!["c", "b", "a", "set"]),
            (by(SortKey::Title, TypeFilter::All, false), vec!["b", "set", "a", "c"]),
            (by(SortKey::Release, TypeFilter::All, true), vec!["a", "set", "b", "c"]),
            (by(SortKey::Rating, TypeFilter::All, false), vec!["a", "set", "b", "c"]),
            (by(SortKey::DateAdded, TypeFilter::Movies, true), vec!["a", "c"]),
            (by(SortKey::DateAdded, TypeFilter::Shows, true), vec!["b"]),
        ] {
            list.set_options(options);
            assert_eq!((shown(&list), list.total()), (want, 4), "{options:?}");
        }
    }

    #[test]
    fn one_read_is_out_at_a_time_and_a_move_meanwhile_owes_the_next() {
        let mut list = FavoritesList::default();
        list.open(1);
        let first = list.take_read().unwrap();
        list.reread();
        assert_eq!(list.take_read(), None);
        list.landed(first, Some(three()));
        assert!(list.take_read().is_some_and(|next| next != first));
    }

    #[test]
    fn a_failed_read_shows_only_while_nothing_has_landed() {
        let mut list = FavoritesList::default();
        list.open(1);
        answer(&mut list, None);
        assert_eq!(list.status(), Status::Failed);
        list.retry();
        assert_eq!(list.status(), Status::Loading);
        answer(&mut list, Some(three()));
        list.reread();
        answer(&mut list, None);
        assert_eq!((list.status(), shown(&list).len()), (Status::Ready, 3));
    }

    #[test]
    fn a_read_that_brings_nothing_new_moves_nothing() {
        let mut list = landed(three());
        let gen = list.gen();
        list.reread();
        answer(&mut list, Some(three()));
        assert_eq!(list.gen(), gen);
        list.reread();
        assert!(list.take_read().is_some(), "and the next read can start");
    }

    #[test]
    fn a_removed_title_stays_away_until_the_server_agrees_or_refuses() {
        let mut list = landed(three());
        assert!(list.remove("b") && !list.remove("b") && !list.remove("nowhere"));
        assert_eq!((shown(&list), list.total()), (vec!["a", "c"], 2));
        list.reread();
        answer(&mut list, Some(three()));
        assert_eq!(shown(&list), ["a", "c"], "a read that crossed the write does not bring it back");
        list.restore(|_| false);
        assert_eq!(shown(&list), ["a", "c"]);
        list.restore(|rk| rk == "b");
        assert_eq!((shown(&list), list.total()), (vec!["a", "b", "c"], 3));
    }

    #[test]
    fn another_profile_starts_empty_and_the_last_ones_answer_is_dropped() {
        let mut list = landed(three());
        list.reread();
        let old = list.take_read().unwrap();
        list.open(2);
        assert_eq!((list.status(), list.total()), (Status::Loading, 0));
        list.landed(old, Some(three()));
        assert_eq!(list.total(), 0);
        answer(&mut list, Some(Vec::new()));
        assert_eq!((list.status(), list.total()), (Status::Ready, 0));
    }
}

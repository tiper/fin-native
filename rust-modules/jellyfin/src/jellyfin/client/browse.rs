//! Libraries, Home's shelves, library grids, people and search.

use super::*;
use super::paths::MOVIE_TYPES;

/// How many names [`JfClient::library_letters`] reads at a time: a long library is read in pages, so
/// a slow server answers each within an ordinary request's limit.
pub(super) const LETTERS_PAGE: i64 = 1_000;

impl JfClient {
    // ---- libraries and home ----

    /// The user's libraries (`Client::sections`).
    pub fn libraries(&self) -> Option<MediaContainer> {
        self.libraries_recent(Duration::ZERO)
    }

    /// The user's libraries as listed in the last `fresh_for`, else listed now.
    pub fn libraries_recent(&self, fresh_for: Duration) -> Option<MediaContainer> {
        let views = self.recent_libraries.get(fresh_for, || {
            self.get::<QueryResult<BaseItemDto>>(&paths::user_views(self.user_id())).map(Arc::new).ok_or(())
        }).ok()?;
        Some(translate::sections(&views, &self.sections))
    }

    /// A library from the last listing of the libraries, listing them again when that one does not
    /// have it (or there was none).
    pub fn library(&self, section_key: i64) -> Option<LibrarySection> {
        let find = |c: MediaContainer| c.directory.into_iter().find(|d| d.key.parse() == Ok(section_key));
        self.libraries_recent(Duration::MAX).and_then(find).or_else(|| self.libraries_recent(FRESH).and_then(find))
    }

    /// A library's model type (`movie`, `show`, ...).
    pub fn library_kind(&self, section_key: i64) -> Option<String> {
        self.library(section_key).map(|l| l.kind)
    }


    /// Home's deck: Continue Watching followed by the next episode of each show being watched that
    /// it does not hold ([`deck_of`]), as one list cut to `start..start + size`, its total the
    /// whole deck's. Home asks for the deck and then for the pages behind its preview, so one read
    /// of both lists, deep enough for all of them ([`DECK_READ`]), answers them, shared for [`FRESH`].
    pub fn deck(&self, start: i64, size: i64) -> Option<MediaContainer> {
        let start = start.max(0);
        // One past the page: the deck's total is what was read, and a total equal to the page's end
        // says the deck stops there.
        let reach = start + size + 1;
        let mut held = self.recent_deck.get(FRESH, || self.read_deck(DECK_READ.max(reach)).ok_or(())).ok()?;
        if held.depth < reach {
            held = self.read_deck(reach)?;
            self.recent_deck.put(held.clone());
        }
        let ctx = self.ctx(None);
        let next = cut_next_up(translate::container(&held.next_up, &ctx), &held.dismissed, 0, 0);
        Some(window(deck_of(translate::container(&held.resume, &ctx), Some(next)), start, size))
    }

    /// Both lists of the deck, `depth` items deep. The deck's total is its own length, so the server
    /// counts neither list; the dismissed episodes are read beside Continue Watching, for a first Home.
    fn read_deck(&self, depth: i64) -> Option<Arc<DeckRead>> {
        let (resume, next) = both(
            || self.get(&paths::resume(self.user_id(), None, 0, depth, false)),
            || self.next_up_read(None, Some(depth), false),
        );
        let resume = resume?;
        // A deck without the Next Up it had is not one without episodes to go on with.
        if !self.settled("deck", next.is_some()) {
            return None;
        }
        let (next_up, dismissed) = next.unwrap_or_default();
        Some(Arc::new(DeckRead { depth, resume, next_up, dismissed }))
    }

    /// Next Up from the top, deep enough that `want` episodes (`None`: all) are left once the
    /// dismissed ones are, and the dismissed ones. The list is read beside the dismissed episodes, as
    /// deep as the dismissed list last read asks; only a list that has grown since, over a read that
    /// did not reach Next Up's end, is read again.
    fn next_up_read(&self, parent: Option<&str>, want: Option<i64>, counted: bool) -> Option<(QueryResult<BaseItemDto>, Vec<String>)> {
        let read = |limit: i64| self.get::<QueryResult<BaseItemDto>>(&paths::next_up(self.user_id(), parent, 0, limit, counted));
        let known = self.dismissed_known();
        let limit = want.map_or(0, |w| w + known as i64);
        let (page, dismissed) = both(|| read(limit), || self.dismissed_next_up());
        let page = page?;
        let short = want.is_some() && page.items.len() as i64 >= limit && dismissed.len() > known;
        let page = if short { read(limit + (dismissed.len() - known) as i64)? } else { page };
        Some((page, dismissed))
    }

    /// Continue Watching (`Client::continue_watching_page`).
    pub fn continue_watching(&self, start: i64, size: i64) -> Option<MediaContainer> {
        self.listing(&paths::resume(self.user_id(), None, start, size, true), None)
    }

    /// Next Up across every show, without the episodes the user dismissed
    /// ([`Self::leave_continue_watching`]), read from the top past the window ([`Self::next_up_read`]):
    /// the server pages the list WITH the dismissed episodes, so the window, its offset and the total
    /// are cut from what is left.
    pub fn next_up(&self, start: i64, size: i64) -> Option<MediaContainer> {
        self.next_up_under(None, start, size)
    }

    /// [`Self::next_up`] of one library's shows.
    pub fn next_up_in(&self, section_key: i64, start: i64, size: i64) -> Option<MediaContainer> {
        self.next_up_under(Some(&self.section_guid(section_key)?), start, size)
    }

    fn next_up_under(&self, parent: Option<&str>, start: i64, size: i64) -> Option<MediaContainer> {
        let start = start.max(0);
        let (page, dismissed) = self.next_up_read(parent, (size > 0).then_some(start + size), true)?;
        Some(cut_next_up(translate::container(&page, &self.ctx(parent)), &dismissed, start, size))
    }

    /// The episodes the user marked as favourites, by name: Home's Favorites row. Films, videos,
    /// shows and collections are the Favorites tab's ([`Self::favorite_titles`]).
    pub fn favorites(&self, start: i64, size: i64) -> Option<MediaContainer> {
        self.favorites_under(None, "Episode", SortBy::Title, start, size)
    }

    /// The films, videos, shows and collections the user marked as favourites, across every library,
    /// the newest on the server first: the Favorites tab's grid.
    pub fn favorite_titles(&self, start: i64, size: i64) -> Option<MediaContainer> {
        self.favorites_under(None, &format!("{MOVIE_TYPES},Series,BoxSet"), SortBy::DateCreated, start, size)
    }

    /// [`Self::favorites`] of one library, with its films, videos and shows too: a library's own
    /// Favorites row.
    pub fn favorites_in(&self, section_key: i64, start: i64, size: i64) -> Option<MediaContainer> {
        self.favorites_under(Some(&self.section_guid(section_key)?), &format!("{MOVIE_TYPES},Series,Episode"), SortBy::Title, start, size)
    }

    fn favorites_under(&self, parent: Option<&str>, item_types: &str, sort: SortBy, start: i64, size: i64) -> Option<MediaContainer> {
        let path = paths::items(
            self.user_id(),
            &ItemsQuery {
                parent_id: parent,
                include_item_types: Some(item_types),
                recursive: true,
                sort_by: Some(sort),
                descending: sort == SortBy::DateCreated,
                filters: Some("IsFavorite"),
                start_index: start,
                limit: size,
                ..Default::default()
            },
        );
        self.listing(&path, parent)
    }

    /// Whether the user has Recently Added leave out what they watched, by their settings as read in
    /// the last [`RECENT_CONFIG`]; not when the server doesn't answer.
    fn hides_played(&self) -> bool {
        self.user_value(RECENT_CONFIG).is_ok_and(|user| home_config_of(&user).hide_played_in_latest == Some(true))
    }

    /// Recently added in one library, leaving out what the user has watched if they ask Jellyfin to.
    pub fn latest(&self, section_key: i64, size: i64) -> Option<MediaContainer> {
        self.latest_hiding(section_key, size, self.hides_played())
    }

    /// One page of [`Self::latest`]. `/Items/Latest` has no offset or total, so the pages are cut
    /// from the whole shelf (its length is the total the pager goes by), capped at a depth where
    /// that stays cheap and read once for the pages asked for while it is [`FRESH`].
    pub fn latest_page(&self, section_key: i64, start: i64, size: i64) -> Option<MediaContainer> {
        const LATEST_MAX: i64 = 96;
        let guid = self.section_guid(section_key)?;
        let path = paths::latest(self.user_id(), &guid, LATEST_MAX, self.hides_played());
        let items = self.recent_latest.get_for(&path, FRESH, || self.get(&path).map(Arc::new).ok_or(())).ok()?;
        Some(window(translate::container_of(&items, &self.ctx(Some(&guid))), start, size))
    }

    fn latest_hiding(&self, section_key: i64, size: i64, hide_played: bool) -> Option<MediaContainer> {
        let guid = self.section_guid(section_key)?;
        let items: Vec<BaseItemDto> = self.get(&paths::latest(self.user_id(), &guid, size, hide_played))?;
        Some(translate::container_of(&items, &self.ctx(Some(&guid))))
    }

    /// The home screen's shelves (`Client::home_hubs`): Favorite episodes, a shelf for each favorite
    /// collection ([`Self::favorite_collection_shelves`]), Recently Added for each movie, TV and video library,
    /// then Playlists. The libraries stand in the order the user arranged their views (`OrderedViews`),
    /// without those they excluded from Latest (`LatestItemsExcludes`) and, if they hide watched content
    /// (`HidePlayedInLatest`), without what they've watched. A shelf that comes back empty is left out;
    /// one whose request fails is left out too, so one slow library doesn't blank the whole screen,
    /// unless Home has been read whole before ([`Self::settled`]): then the read fails, and Home
    /// keeps the shelves it shows.
    ///
    /// The shelves are asked for at once rather than one after another: on a slow server each request
    /// is most of a second, and Home waits for all of them. A collection's members wait for the list that
    /// names it, and go out four collections at a time. The favorites go out beside the library list
    /// and the user's settings; the per-library shelves go out as soon as those two answer, or at once
    /// when both are held ([`Self::recently_added_shelves`]). Continue Watching and Next Up are not
    /// here: Home draws that row from its own deck (`Client::continue_watching`) and drops a hub list's
    /// copy of it, so asking for it twice would only crowd the server while Home waits.
    pub fn home_hubs(&self) -> Option<MediaContainer> {
        let (recent, (collections, (favorites, playlists))) = both(
            || self.recently_added_shelves(),
            || both(
                || self.favorite_collection_shelves(),
                || both(|| self.favorites(0, HOME_SHELF_SIZE), || self.playlist_shelf(0, HOME_SHELF_SIZE)),
            ),
        );
        let (recent, recent_whole) = recent?;
        let (collections, collections_whole) = collections;
        if !self.settled("home", recent_whole && collections_whole && favorites.is_some() && playlists.is_some()) {
            return None;
        }
        let mut hubs: Vec<Hub> = Vec::new();
        if let Some(c) = favorites {
            hubs.push(translate::hub("home.favorites", msg::browse_jf_favorites(), &translate::shelf_key("favorites"), c));
        }
        // Before the libraries: a shelf that belongs to none moves with the library above it when the
        // viewer reorders them.
        hubs.extend(collections);
        hubs.extend(recent);
        if let Some(c) = playlists {
            hubs.push(mixed_hub("home.jf.playlists", msg::browse_jf_playlists(), &translate::shelf_key("playlists"), c));
        }
        Some(translate::hubs(hubs))
    }

    /// A Home shelf for each collection the user marked as a favourite, by name, holding its first
    /// members. A collection that does not answer has no shelf, which the `bool` says: `true` when the
    /// list and every collection answered.
    pub(super) fn favorite_collection_shelves(&self) -> (Vec<Hub>, bool) {
        /// The collections asked for at once: any number may be favourites, and the server is one.
        const AT_ONCE: usize = 4;
        let named = ItemsQuery {
            include_item_types: Some("BoxSet"),
            recursive: true,
            sort_by: Some(SortBy::Title),
            filters: Some("IsFavorite"),
            fields: Some(paths::ENTRY_FIELDS),
            ..Default::default()
        };
        let Some(collections) = self.listing(&paths::items(self.user_id(), &named), None) else { return (Vec::new(), false) };
        let shelf = |c: &Metadata| Some(collection_shelf(c, self.collection_page(&c.rating_key, 0, HOME_SHELF_SIZE)?));
        let shelves = each_beside("jf-collection", AT_ONCE, &collections.metadata, shelf);
        let whole = shelves.iter().all(Option::is_some);
        (shelves.into_iter().flatten().collect(), whole)
    }

    /// Home's Recently Added shelves: the library list and the user's settings together, then every
    /// library's shelf at once. `None` when the library list is asked for first and does not answer;
    /// the `bool` is `true` when the settings and every shelf answered too.
    ///
    /// A Home opened again within [`RECENT_CONFIG`] asks for the shelves from the two it holds,
    /// beside reading them anew, and asks again only when that read names other shelves.
    fn recently_added_shelves(&self) -> Option<(Vec<Hub>, bool)> {
        let read = || both(|| self.libraries_recent(FRESH), || self.user_value(FRESH).ok().map(|user| home_config_of(&user)));
        let held = self.recent_libraries.held(RECENT_CONFIG).zip(self.recent_user.held(RECENT_CONFIG));
        let Some((views, user)) = held else {
            let (libs, config) = read();
            let (shelves, whole) = self.latest_shelves(&self.latest_wanted(&libs?, &config.clone().unwrap_or_default()));
            return Some((shelves, whole && config.is_some()));
        };
        let wanted = self.latest_wanted(&translate::sections(&views, &self.sections), &home_config_of(&user));
        let (shelves, (libs, config)) = both(|| self.latest_shelves(&wanted), read);
        let now = libs.zip(config).map(|(libs, config)| self.latest_wanted(&libs, &config));
        let (shelves, whole) = match now {
            Some(ref now) if *now != wanted => self.latest_shelves(now),
            _ => shelves,
        };
        Some((shelves, whole && now.is_some()))
    }

    /// The Recently Added shelves Home shows: one for each of `libs` that holds films, shows or videos,
    /// as `config` orders and excludes them. A video library's is known by its own number, so it is
    /// titled by the library's name and never as the Movies one.
    fn latest_wanted(&self, libs: &MediaContainer, config: &UserHomeConfig) -> LatestWanted {
        let excluded: HashSet<String> = config.latest_items_excludes.iter().map(|g| normalize(g)).collect();
        let rank = |lib: &LibrarySection| {
            let guid = self.sections.guid(lib.key.parse().unwrap_or_default()).unwrap_or_default();
            config.ordered_views.iter().position(|g| normalize(g) == guid).unwrap_or(usize::MAX)
        };
        let mut ordered: Vec<&LibrarySection> = libs.directory.iter().collect();
        ordered.sort_by_key(|lib| rank(lib));
        let shelves = ordered
            .into_iter()
            .filter(|lib| !excluded.contains(&self.sections.guid(lib.key.parse().unwrap_or_default()).unwrap_or_default()))
            .filter_map(|lib| {
                let id = match lib.kind.as_str() {
                    "movie" if lib.is_other_videos() => format!("movie.recentlyadded.{}", lib.key),
                    "movie" => "home.movies.recent".into(),
                    "show" => "home.television.recent".into(),
                    _ => return None,
                };
                Some((id, lib.key.parse().ok()?, lib.title.clone()))
            })
            .collect();
        LatestWanted { shelves, hide_played: config.hide_played_in_latest == Some(true) }
    }

    /// `wanted`'s shelves, all asked for at once. A shelf whose request fails is left out, which the
    /// `bool` says: `true` when every one answered.
    fn latest_shelves(&self, wanted: &LatestWanted) -> (Vec<Hub>, bool) {
        let latest = each_beside("jf-latest", usize::MAX, &wanted.shelves, |&(_, key, _)| {
            self.latest_hiding(key, HOME_SHELF_SIZE, wanted.hide_played)
        });
        let whole = latest.iter().all(Option::is_some);
        let hubs = wanted.shelves
            .iter()
            .zip(latest)
            .filter_map(|((id, key, title), c)| {
                let title = msg::browse_home_hub_recently_added_in(title);
                Some(translate::hub(id, &title, &translate::shelf_key(format_args!("latest/{key}")), c?))
            })
            .collect();
        (hubs, whole)
    }

    /// A movie library's suggestion rows (`/Movies/Recommendations`), each titled by why it is
    /// suggested: "Because you watched", "Because you like", "Directed by", "Starring". A row with
    /// no films is left out.
    pub fn recommendations(&self, section_key: i64, size: i64) -> Option<Vec<Hub>> {
        const ROWS: i64 = 4;
        let guid = self.section_guid(section_key)?;
        let rows: Vec<RecommendationDto> = self.get(&paths::movie_recommendations(self.user_id(), &guid, ROWS, size))?;
        let ctx = self.ctx(Some(&guid));
        let hubs = rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                let title = translate::recommendation_title(&row.recommendation_type, &row.baseline_item_name)?;
                let items = translate::container_of(&row.items, &ctx);
                (!items.metadata.is_empty())
                    .then(|| translate::hub(&format!("movie.jf.suggested.{section_key}.{i}"), &title, "", items))
            })
            .collect();
        Some(hubs)
    }

    /// A library's grid, one page (`Client::section_items_query`). Movie libraries list
    /// films, video libraries videos and TV libraries shows.
    pub fn library_items(&self, section_key: i64, q: &LibraryPage<'_>) -> Option<MediaContainer> {
        let guid = self.section_guid(section_key)?;
        self.listing(&paths::items(self.user_id(), &grid_query(&guid, q)), Some(&guid))
    }

    /// The A-Z rail's letters (`Client::section_directory`, `firstCharacter`): how many titles of
    /// the listing `q` describes each one starts, whatever page `q` names. The rail jumps by the sum
    /// of the counts before a letter, so they are counted from the listing itself, in its own order
    /// ([`translate::Letters`]).
    pub fn library_letters(&self, section_key: i64, q: &LibraryPage<'_>) -> Option<MediaContainer> {
        let guid = self.section_guid(section_key)?;
        let mut letters = translate::Letters::default();
        for start in (0..).step_by(LETTERS_PAGE as usize) {
            let asked = LibraryPage { start, size: LETTERS_PAGE, ..q.clone() };
            let query = ItemsQuery { names_only: true, ..grid_query(&guid, &asked) };
            let page: QueryResult<BaseItemDto> = self.get(&paths::items(self.user_id(), &query))?;
            for item in &page.items {
                // Show order lists a season or an episode by its show.
                letters.count(if q.sort_by == paths::SortBy::Show { item.series_name.as_deref().unwrap_or_default() } else { &item.name });
            }
            if start + LETTERS_PAGE >= page.total_record_count {
                break;
            }
        }
        Some(letters.rows())
    }

    /// The genres a library's grid can be narrowed to (`Client::section_directory`, `genre`): a
    /// `directory` row per genre, its Jellyfin id as the key.
    pub fn library_genres(&self, section_key: i64, item_types: &str) -> Option<MediaContainer> {
        let guid = self.section_guid(section_key)?;
        let page: QueryResult<BaseItemDto> = self.get(&paths::genres(self.user_id(), &guid, item_types))?;
        Some(translate::genre_rows(&page))
    }

    /// Every film, video and show a person appears in, across every library, newest first
    /// (`Client::person_media`). `person_id` is the person's id, the cast row's `tag_key`. Each
    /// title comes with its provider ids: its identity, which the Filmography page matches a
    /// credit to the library by.
    pub fn person_media(&self, person_id: &str) -> Option<MediaContainer> {
        Some(translate::container(&*self.person_titles(person_id)?, &self.ctx(None)))
    }

    /// The titles [`Self::person_media`] lists and [`Self::person_credits`] matches, as read for
    /// either of them while that read is [`FRESH`].
    fn person_titles(&self, person_id: &str) -> Option<Arc<QueryResult<BaseItemDto>>> {
        const MOST: i64 = 200;
        let path = paths::items(
            self.user_id(),
            &ItemsQuery {
                person_ids: Some(person_id),
                include_item_types: Some(&format!("{MOVIE_TYPES},Series")),
                recursive: true,
                sort_by: Some(paths::SortBy::PremiereDate),
                descending: true,
                limit: MOST,
                fields: Some(&format!("{},ProviderIds", paths::GRID_FIELDS)),
                ..Default::default()
            },
        );
        self.recent_person_titles.get_for(person_id, FRESH, || self.get(&path).map(Arc::new).ok_or(())).ok()
    }

    /// The person item, as read in the last [`FRESH`]: `Some(None)` for a person the server does not
    /// know, `None` for a read that failed.
    fn person(&self, person_id: &str) -> Option<Option<Arc<BaseItemDto>>> {
        self.recent_person.get_for(person_id, FRESH, || {
            let answer = self.send(Verb::Get, &paths::item(self.user_id(), person_id), None).ok_or(())?;
            match answer.status {
                404 => Ok(None),
                _ if answer.ok() => serde_json::from_slice(&answer.body).map(|i| Some(Arc::new(i))).map_err(|_| ()),
                _ => Err(()),
            }
        }).ok()
    }

    /// A person's whole career, as the Filmography page's departments
    /// (`AccountClient::person_credits`, same answers): The Movie Database's credits for the
    /// TMDB id the server keeps on the person, the titles the library holds named by their own
    /// identity. A build with no TMDB key, and a person the server has no TMDB id for, have no
    /// filmography.
    pub fn person_credits(&self, person_id: &str) -> Option<Vec<CreditGroup>> {
        self.person_credits_with(person_id, tmdb::API_KEY)
    }

    pub(super) fn person_credits_with(&self, person_id: &str, key: Option<&str>) -> Option<Vec<CreditGroup>> {
        let Some(key) = key.filter(|k| !k.is_empty()) else { return Some(Vec::new()) };
        let (credits, held) = both(
            || self.tmdb_credits(person_id, key),
            || self.person_titles(person_id),
        );
        let Some(credits) = credits? else { return Some(Vec::new()) };
        let held: Vec<tmdb::Held> = held?
            .items
            .iter()
            .filter_map(|i| {
                Some(tmdb::Held {
                    is_show: i.kind == "Series",
                    tmdb_id: i.provider_ids.get("Tmdb").filter(|id| !id.is_empty())?.clone(),
                    guid: translate::guid_of(i),
                    thumb: translate::primary_image(i),
                })
            })
            .collect();
        Some(tmdb::groups(credits, &held))
    }

    /// TMDB's credits for the person: `None` is a failure to ask again, `Some(None)` a person
    /// TMDB has nothing on (no TMDB id on the server, unknown to TMDB, or a key TMDB no longer
    /// takes), which no retry changes.
    fn tmdb_credits(&self, person_id: &str, key: &str) -> Option<Option<tmdb::CombinedCredits>> {
        let Some(person) = self.person(person_id)? else { return Some(None) };
        let Some(tmdb_id) = person.provider_ids.get("Tmdb").filter(|id| !id.is_empty()) else { return Some(None) };
        let url = tmdb::combined_credits_url(tmdb_id, key, plx_os::i18n::current().language().tag());
        let answer = self.transport.send(&url, Verb::Get, &["Accept: application/json".to_string()], None)?;
        match answer.status {
            200 => serde_json::from_slice(&answer.body).ok().map(Some),
            401 | 404 => Some(None),
            _ => None,
        }
    }

    /// A person's biography (`AccountClient::person_profile`): the overview, birth and death
    /// dates and birthplace Jellyfin keeps on the person item. A person the server does not know
    /// is an empty profile, the answer the page settles on.
    pub fn person_profile(&self, person_id: &str) -> Option<plx_plex::plex::discover::PersonProfile> {
        Some(self.person(person_id)?.map(|i| translate::person_profile(&i)).unwrap_or_default())
    }

    /// People matching a search (`Client::search_typed` for the People tab).
    pub fn search_people(&self, query: &str, start: i64, size: i64) -> Option<MediaContainer> {
        let page: QueryResult<BaseItemDto> = self.get(&paths::persons(self.user_id(), query, start, size))?;
        Some(translate::people_hits(&page))
    }

    /// The People shelf of a search: Plex's `actor` hub, whose rows are directory tags.
    pub fn people_hub(&self, query: &str, limit: i64) -> Option<plx_plex::plex::Hub> {
        let found = self.search_people(query, 0, limit)?;
        Some(plx_plex::plex::Hub {
            hub_identifier: "actor".into(),
            kind: "actor".into(),
            size: found.size,
            total_size: found.total_size,
            more: found.total_size > found.size,
            directory: found.search_result.into_iter().filter_map(|r| r.directory).collect(),
            ..Default::default()
        })
    }

    /// Search across every library (`Client::search_typed`).
    pub fn search(&self, query: &str, item_types: &str, start: i64, size: i64) -> Option<MediaContainer> {
        let path = paths::items(
            self.user_id(),
            &ItemsQuery {
                search_term: Some(query),
                include_item_types: Some(item_types),
                recursive: true,
                fields: Some(paths::GRID_FIELDS),
                start_index: start,
                limit: size,
                ..Default::default()
            },
        );
        self.listing(&path, None)
    }
}

/// The Home shelf of `collection`, holding `members`. Its id is a promoted collection's, so the heading
/// opens the Collection page (`promoted_collection_link`); it names `jf` where Plex names a library, because
/// a Jellyfin collection belongs to none.
fn collection_shelf(collection: &Metadata, members: MediaContainer) -> Hub {
    let id = &collection.rating_key;
    let key = translate::shelf_key(format_args!("collections/{id}"));
    mixed_hub(&format!("custom.collection.jf.{id}.{id}"), &collection.title, &key, members)
}

/// A Home shelf that may list a playlist or a collection first: "mixed", so the home projection keeps it
/// whatever its first row is, and reads each row by its own kind.
fn mixed_hub(id: &str, title: &str, key: &str, items: MediaContainer) -> Hub {
    Hub { kind: "mixed".to_string(), ..translate::hub(id, title, key, items) }
}

/// The Recently Added shelves of a Home: each one's hub id, library key and library title, in order.
#[derive(PartialEq)]
struct LatestWanted {
    shelves: Vec<(String, i64, String)>,
    hide_played: bool,
}

/// The Home keys of `user`'s `Configuration`, each at its default when it is missing.
fn home_config_of(user: &serde_json::Value) -> UserHomeConfig {
    user.get("Configuration").and_then(|c| UserHomeConfig::deserialize(c).ok()).unwrap_or_default()
}

/// The items query of one page of a library's grid.
fn grid_query<'a>(guid: &'a str, q: &LibraryPage<'a>) -> ItemsQuery<'a> {
    // A collection (BoxSet) lives in the server's own collections folder, never under the
    // library its members are in, so collections are listed server-wide.
    let collections = q.item_types == "BoxSet";
    ItemsQuery {
        parent_id: (!collections).then_some(guid),
        include_item_types: Some(q.item_types),
        recursive: true,
        sort_by: Some(q.sort_by),
        descending: q.descending,
        start_index: q.start,
        limit: q.size,
        // Plex's `Size=0` is a count probe; here a zero limit would list everything.
        count_only: q.size == 0,
        filters: if q.unwatched_only { Some("IsUnplayed") } else { None },
        genre_ids: q.genre_id,
        fields: Some(paths::GRID_FIELDS),
        ..Default::default()
    }
}

/// Next Up's `page` without the `dismissed` episodes, cut to `size` items from `start` (all of
/// them when `size` is 0), its offset and total corrected to match.
fn cut_next_up(mut page: MediaContainer, dismissed: &[String], start: i64, size: i64) -> MediaContainer {
    let listed = page.metadata.len();
    page.metadata.retain(|m| !dismissed.contains(&m.rating_key));
    // Only the dismissed episodes read are known to be in Next Up: one played since it was
    // dismissed has left it, so counting the others could hide its last episodes.
    page.total_size = (page.total_size - (listed - page.metadata.len()) as i64).max(page.metadata.len() as i64);
    page.metadata = page.metadata.into_iter().skip(start as usize).take(if size > 0 { size as usize } else { usize::MAX }).collect();
    page.size = page.metadata.len() as i64;
    page.offset = start;
    page
}

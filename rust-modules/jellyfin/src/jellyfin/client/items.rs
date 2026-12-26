//! One item and what hangs off it: its page, children, queue, watched state, subtitles and playback reports.

use super::*;

/// The key in the display preferences' `CustomPrefs` holding the dismissed Next Up episodes.
const DISMISSED_KEY: &str = "dismissedNextUp";

/// The ids in a display-preferences answer's dismissed list (comma-separated).
fn dismissed_in(prefs: &serde_json::Value) -> Vec<String> {
    prefs["CustomPrefs"][DISMISSED_KEY]
        .as_str()
        .map(|s| s.split(',').filter(|id| !id.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default()
}

impl JfClient {
    // ---- items ----

    /// One item with everything the detail page shows (`Client::metadata`), with its skip markers.
    /// Everything the page waits for is asked in one round, by the kind a listing noted for the
    /// item ([`image_tags::kind`]): a film or an episode with its segments, a show with the
    /// episode to play next, a season or a collection alone. An item no listing has shown is
    /// asked with its segments, and a show among those reads its next episode afterwards.
    pub fn metadata(&self, item_id: &str) -> Option<Metadata> {
        let kind = image_tags::kind(item_id);
        let kind = kind.as_deref();
        let has_segments = !matches!(kind, Some("show" | "season" | "collection"));
        let (dto, (segs, deck)) = both(
            || self.get::<BaseItemDto>(&paths::item(self.user_id(), item_id)),
            || match kind {
                Some("show") => (None, Some(self.on_deck(item_id))),
                _ if has_segments => (self.get::<QueryResult<MediaSegmentDto>>(&paths::media_segments(item_id)), None),
                _ => (None, None),
            },
        );
        let mut dto = dto?;
        // Asked for one item, a server can answer with a favourite mark older than the one it lists: the
        // mark held, from a listing, a press or the socket, stands.
        if let (Some(data), Some(mark)) = (&mut dto.user_data, crate::jellyfin::favorites::held(self.user_id(), &normalize(item_id))) {
            data.is_favorite = mark;
        }
        let segs = segs.map(|page| page.items);
        *self.recent_item.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((item_id.to_owned(), Instant::now() + RECENT_ITEM, dto.clone(), segs.clone()));
        self.item_page(&dto, segs.as_deref(), deck)
    }

    /// The item as [`Self::metadata`] read it while that read is held ([`RECENT_ITEM`], or until its
    /// playback ends once it is decided), else read now.
    pub fn metadata_recent(&self, item_id: &str) -> Option<Metadata> {
        match self.recent(item_id) {
            Some((dto, segs)) => self.item_page(&dto, segs.as_deref(), None),
            None => self.metadata(item_id),
        }
    }

    /// [`Self::metadata_recent`] for an item about to play: held from here, not from the first
    /// report, which a slow transcode start can delay past [`RECENT_ITEM`].
    pub fn metadata_playing(&self, item_id: &str) -> Option<Metadata> {
        let m = self.metadata_recent(item_id)?;
        self.hold_recent(item_id);
        Some(m)
    }

    /// Keeps the item [`Self::metadata`] read for the playback's own steps (a seek's new transcode,
    /// an audio switch, a trickplay sheet): [`Self::report`] forgets it when the playback ends.
    fn hold_recent(&self, item_id: &str) {
        if let Some((id, until, ..)) = self.recent_item.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
            if id == item_id && Instant::now() < *until {
                *until = Instant::now() + PLAYBACK_MAX;
            }
        }
    }

    /// The item and its segments as [`Self::metadata`] read them while that read is held.
    fn recent(&self, item_id: &str) -> Option<(BaseItemDto, Option<Vec<MediaSegmentDto>>)> {
        self.with_recent(item_id, |dto, segs| (dto.clone(), segs.map(<[_]>::to_vec)))
    }

    /// `f` of the item [`Self::recent`] would give, without copying it. Runs under the item's
    /// lock, so `f` sends nothing.
    fn with_recent<R>(&self, item_id: &str, f: impl FnOnce(&BaseItemDto, Option<&[MediaSegmentDto]>) -> R) -> Option<R> {
        self.recent_item.lock().unwrap_or_else(|p| p.into_inner()).as_ref()
            .filter(|(id, until, ..)| id == item_id && Instant::now() < *until)
            .map(|(_, _, dto, segs)| f(dto, segs.as_deref()))
    }

    /// The item's page from what the server said of it and its segments. `deck` is a show's next
    /// episode when it was already asked for; without it a show's is read here.
    fn item_page(&self, dto: &BaseItemDto, segs: Option<&[MediaSegmentDto]>, deck: Option<Option<Metadata>>)
        -> Option<Metadata> {
        let mut m = translate::metadata(dto, &self.ctx(None))?;
        if matches!(m.kind.as_str(), "movie" | "episode") {
            // Segments are optional: a server without a segment provider answers an empty list,
            // and an older server a 404, and both mean "no markers".
            if let Some(segs) = segs {
                m.marker = translate::markers(segs, m.duration);
            }
            // No segment provider: the file's own chapter names, when they say intro or credits.
            if m.marker.is_empty() {
                m.marker = translate::chapter_markers(&m.chapter, m.duration);
            }
        }
        if m.kind == "show" {
            let next = deck.unwrap_or_else(|| self.on_deck(&m.rating_key));
            m.on_deck = next.map(|e| OnDeckHub { metadata: Some(Box::new(e)) });
        }
        Some(m)
    }

    /// The scrubbing thumbnails of the item's version that plays, part `part_id`
    /// (`Client::trickplay`; the server's first version when no source is that part). Read from the
    /// item the playback started from when it is still held ([`Self::recent`]).
    pub fn trickplay(&self, item_id: &str, part_id: i64) -> Option<Trickplay> {
        self.with_trickplay_item(item_id, |dto| translate::trickplay(dto, translate::source_of_part(dto, part_id)))
    }

    /// One sheet of the thumbnails `trickplay` described for the same part, as the server's JPEG
    /// (`Client::trickplay_sheet`).
    pub fn trickplay_sheet(&self, item_id: &str, part_id: i64, info: &Trickplay, sheet: u32) -> Option<Vec<u8>> {
        let source = self.with_trickplay_item(item_id, |dto| translate::source_of_part(dto, part_id).map(str::to_owned));
        self.get_bytes(&paths::trickplay_sheet(item_id, info.width, sheet, source.as_deref())).ok()
    }

    /// `f` over the item with its thumbnails and versions: the one the playback started from when
    /// it is still held, else read again.
    fn with_trickplay_item<R>(&self, item_id: &str, f: impl Fn(&BaseItemDto) -> Option<R>) -> Option<R> {
        if let Some(held) = self.with_recent(item_id, |dto, _| f(dto)) {
            return held;
        }
        f(&self.get::<BaseItemDto>(&paths::item_trickplay(self.user_id(), item_id))?)
    }

    /// The episode a show's page plays and opens its season on (Plex's `OnDeck`): the one the
    /// viewer is in the middle of, else the next after the last one watched, else the first.
    pub(super) fn on_deck(&self, series_id: &str) -> Option<Metadata> {
        // Both asked at once; the in-progress episode wins when there is one.
        let (resume, next) = both(
            || self.get::<QueryResult<BaseItemDto>>(&paths::resume(self.user_id(), Some(series_id), 0, 1, false)),
            || self.get::<QueryResult<BaseItemDto>>(&paths::series_next_up(self.user_id(), series_id)),
        );
        let from_resume = resume.and_then(|page| page.items.into_iter().find(|i| i.kind == "Episode"));
        let item = from_resume.or_else(|| next?.items.into_iter().next())?;
        translate::metadata(&item, &self.ctx(None))
    }

    /// The queue a playback runs in (`Client::create_play_queue`), shaped as Plex answers one: an
    /// episode with the one before it (Previous) and the rest of its show after it (Up Next and
    /// the end-of-episode hand-off) when `continuous`, anything else on its own.
    pub fn play_queue(&self, item_id: &str, continuous: bool) -> Option<MediaContainer> {
        const WINDOW: i64 = 50;
        // The item the playback just decided on, read seconds ago; its show is its grandparent.
        let me = self.metadata_recent(item_id)?;
        let series = me.grandparent_rating_key.clone();
        let mut rows = match series.as_str() {
            series if continuous && me.kind == "episode" && !series.is_empty() => self
                .get::<QueryResult<BaseItemDto>>(&paths::episodes_from(self.user_id(), series, item_id, WINDOW))
                .map(|page| translate::container(&page, &self.ctx(None)).metadata)
                .filter(|rows| rows.first().is_some_and(|r| r.rating_key == me.rating_key))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        // Where the playing row sits: after the episode before it, when there is one.
        let at = if rows.is_empty() {
            rows.push(me);
            0
        } else if let Some(previous) = self.episode_before(&series, item_id, &rows[0].rating_key) {
            rows.insert(0, previous);
            1
        } else {
            0
        };
        for (i, row) in rows.iter_mut().enumerate() {
            row.play_queue_item_id = i as i64 + 1;
        }
        let id = {
            let mut queue = self.queue.lock().unwrap_or_else(|p| p.into_inner());
            *queue = (queue.0 + 1, rows.iter().map(|r| r.rating_key.clone()).collect());
            queue.0
        };
        Some(MediaContainer {
            play_queue_id: id,
            play_queue_selected_item_id: at + 1,
            play_queue_selected_item_offset: at,
            play_queue_total_count: rows.len() as i64,
            size: rows.len() as i64,
            metadata: rows,
            ..Default::default()
        })
    }

    /// The queue [`Self::play_queue`] built last, read again in its order with each row's resume
    /// point and watched state as the server now has them (`Client::play_queue_window`). `None`
    /// for any other queue, or when one of its items is gone.
    pub fn play_queue_window(&self, id: &str) -> Option<MediaContainer> {
        let keys = {
            let queue = self.queue.lock().unwrap_or_else(|p| p.into_inner());
            (id.parse() == Ok(queue.0)).then(|| queue.1.clone())?
        };
        let mut fresh = self.items_by_id(&keys.iter().map(String::as_str).collect::<Vec<_>>())?.metadata;
        let rows = keys.iter().enumerate().map(|(i, key)| {
            let mut row = fresh.swap_remove(fresh.iter().position(|r| &r.rating_key == key)?);
            row.play_queue_item_id = i as i64 + 1;
            Some(row)
        }).collect::<Option<Vec<_>>>()?;
        Some(MediaContainer { play_queue_id: id.parse().ok()?, size: rows.len() as i64, metadata: rows, ..Default::default() })
    }

    /// The episode before `item_id` (whose row key is `key`) in its show, if it has one.
    fn episode_before(&self, series: &str, item_id: &str, key: &str) -> Option<Metadata> {
        let page: QueryResult<BaseItemDto> = self.get(&paths::episodes_beside(self.user_id(), series, item_id))?;
        let mut rows = translate::container(&page, &self.ctx(None)).metadata;
        let at = rows.iter().position(|r| r.rating_key == key)?;
        at.checked_sub(1).map(|before| rows.swap_remove(before))
    }

    /// A show's seasons, a season's episodes, or a collection's or playlist's members
    /// (`Client::children_paged`). A season's episodes are
    /// asked for under its show (`parent_rating_key`), because Jellyfin lists episodes by series.
    pub fn children(&self, parent: &Metadata, start: i64, size: i64) -> Option<MediaContainer> {
        if plx_plex::plex::is_playlist_row(parent) {
            return self.playlist_page(&parent.rating_key, start, size);
        }
        let page: QueryResult<BaseItemDto> = match parent.kind.as_str() {
            "show" => self.get(&paths::seasons(self.user_id(), &parent.rating_key))?,
            "season" => self.get(&paths::episodes(
                self.user_id(),
                &parent.parent_rating_key,
                &parent.rating_key,
                start,
                size,
            ))?,
            "collection" => return self.collection_page(&parent.rating_key, start, size),
            _ => return None,
        };
        Some(translate::container(&page, &self.ctx(None)))
    }

    /// A collection's members, in the order they came out: its page's grid, its Home shelf and the shelf on
    /// a member's page ([`Self::collection_hub`]).
    pub fn collection_page(&self, collection: &str, start: i64, size: i64) -> Option<MediaContainer> {
        let query = ItemsQuery {
            parent_id: Some(collection),
            sort_by: Some(SortBy::PremiereDate),
            start_index: start,
            limit: size,
            fields: Some(paths::GRID_FIELDS),
            ..Default::default()
        };
        self.listing(&paths::items(self.user_id(), &query), None)
    }

    /// "More like this" (`Client::related`).
    pub fn similar(&self, item_id: &str, size: i64) -> Option<MediaContainer> {
        self.listing(&paths::similar(self.user_id(), item_id, size), None)
    }

    /// The collection the item is in, as the hub its page draws the collection shelf from: the first
    /// by name that holds another title too. `None` for an item in no such collection, and on a
    /// server before Jellyfin 12, which answers a 404.
    pub fn collection_hub(&self, item_id: &str) -> Option<Hub> {
        let collections = self.listing(&paths::collections_of(self.user_id(), item_id), None)?.metadata;
        let collection = collections.into_iter().find(|c| c.child_count > 1)?;
        let members = self.children(&collection, 0, HOME_SHELF_SIZE)?;
        // The heading finds its collection in a library's listing of them, and every library lists the
        // whole server's (`grid_query`), so the first will do.
        let libraries = self.libraries_recent(Duration::MAX)?;
        let key = format!("/library/sections/{}/all?tagId={}", libraries.directory.first()?.key, collection.index);
        Some(translate::hub("collection.related", &collection.title, &key, members))
    }

    /// Trailers and extras (`Client::extras`).
    pub fn extras(&self, item_id: &str) -> Option<MediaContainer> {
        // Jellyfin keeps trailers apart from the other extras, so they are a read of their own,
        // asked beside the other; one that fails leaves the extras, and the reverse.
        let (features, trailers) = both(
            || self.get::<Vec<BaseItemDto>>(&paths::special_features(self.user_id(), item_id)),
            || self.get::<Vec<BaseItemDto>>(&paths::local_trailers(self.user_id(), item_id)),
        );
        if features.is_none() && trailers.is_none() {
            return None;
        }
        let mut items = trailers.unwrap_or_default();
        items.extend(features.unwrap_or_default());
        Some(translate::container_of(&items, &self.ctx(None)))
    }

    /// Where this server's WebSocket is, signed in as this session (the live-update feed,
    /// [`live`]). `None` when signed out, or when the credential may not go to this origin.
    pub fn socket_target(&self) -> Option<live::Target> {
        let token = self.token()?;
        if !credential_may_go(&self.base) {
            return None;
        }
        Some(live::Target { url: self.socket_url(token)?, user_id: self.user_id().to_string() })
    }

    /// Tell the server what this client can do ([`remote::tell`]), so other clients can
    /// control it, or not. The server keeps it with this device's session, which a restart forgets: it is
    /// said again each time the socket opens. A refusal only leaves this client off the cast list.
    pub fn report_capabilities(&self) {
        let _ = self.send(Verb::Post, &paths::capabilities(), Some(remote::tell()));
    }

    /// The socket's address: `ws` for a plain server and `wss` for a TLS one, `/socket` under the
    /// server's base path, signed in by the token in the query, spelled `ApiKey` as on the stream addresses (a current server refuses the older `api_key`).
    /// It names no device: the server files it under the one recorded with the token, as it does
    /// the signed-in requests ([`super::super::auth`]).
    pub(super) fn socket_url(&self, token: &str) -> Option<String> {
        let origin = plx_plex::plex::Origin::parse(&self.base)?;
        Some(format!(
            "{}://{}{}/socket?ApiKey={}",
            if origin.is_tls() { "wss" } else { "ws" },
            origin.authority(),
            base_path(&self.base),
            plx_plex::plex::urlenc_str(token),
        ))
    }

    /// Make the item a favourite or not (`Client::set_favorite`): the current route, else the
    /// older `/Users/{userId}/FavoriteItems/{itemId}` on a server that answers 404 to it.
    pub fn set_favorite(&self, item_id: &str, favourite: bool) -> bool {
        let verb = if favourite { Verb::Post } else { Verb::Delete };
        let took = match self.send(verb, &paths::favorite(self.user_id(), item_id), None) {
            Some(a) if a.status == 404 => self
                .send(verb, &paths::favorite_legacy(self.user_id(), item_id), None)
                .is_some_and(|a| a.ok()),
            other => other.is_some_and(|a| a.ok()),
        };
        self.forget_recent(); // a read made meanwhile may hold the old mark
        took
    }

    /// May the signed-in user delete media? The user's policy as the server has it now; `None`
    /// when it does not answer.
    pub fn may_delete_media(&self) -> Option<bool> {
        let user = self.user_value(Duration::ZERO).ok()?;
        Some(UserDto::deserialize(&*user).ok()?.policy.unwrap_or_default().may_delete_media())
    }

    /// Delete one item, its children and their files (`Client::delete_metadata`): an id that names
    /// one item only, the user's permission read again, then `admitted` (the confirmation still
    /// stands), then one `DELETE`. Nothing is retried.
    pub fn delete_media(&self, item_id: &str, admitted: &mut dyn FnMut() -> bool) -> DeleteResult {
        if item_id.is_empty() || !item_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return DeleteResult::Forbidden;
        }
        match self.may_delete_media() {
            None => return DeleteResult::Unavailable,
            Some(false) => return DeleteResult::Forbidden,
            Some(true) => {}
        }
        if !admitted() {
            return DeleteResult::IdentityChanged;
        }
        self.forget_recent();
        match self.send(Verb::Delete, &paths::item_delete(item_id), None).map(|a| a.status) {
            Some(200..=299) => DeleteResult::Deleted,
            Some(401 | 403) => DeleteResult::Forbidden,
            Some(404) => DeleteResult::Missing,
            _ => DeleteResult::Unavailable,
        }
    }

    /// Mark watched (`Client::scrobble`).
    pub fn mark_played(&self, item_id: &str) -> bool {
        self.forget_recent();
        self.send(Verb::Post, &paths::played(self.user_id(), item_id), None).is_some_and(|a| a.ok())
    }

    /// Subtitle candidates for an item from the server's subtitle provider plugins
    /// (`Client::search_subtitles`). `language` is the app's code (`pt`); the server is asked in
    /// its own (`por`). A server without a provider answers an empty list.
    pub fn subtitle_candidates(&self, item_id: &str, language: &str) -> Option<MediaContainer> {
        let found: Vec<RemoteSubtitleInfo> =
            self.get(&paths::remote_subtitles(item_id, &languages::to_jellyfin(language)))?;
        Some(translate::subtitle_candidates(&found))
    }

    /// Download one candidate into the item (`Client::add_subtitle`). The server saves it beside
    /// the file and the item's next read lists it as an external subtitle.
    pub fn download_subtitle(&self, item_id: &str, candidate: &str) -> bool {
        self.forget_recent();
        self.send(Verb::Post, &paths::remote_subtitle(item_id, candidate), None).is_some_and(|a| a.ok())
    }

    /// Mark unwatched (`Client::unscrobble`).
    pub fn mark_unplayed(&self, item_id: &str) -> bool {
        self.forget_recent();
        self.send(Verb::Delete, &paths::played(self.user_id(), item_id), None).is_some_and(|a| a.ok())
    }

    /// Take an item off Continue Watching (`Client::remove_from_continue_watching`). Jellyfin has
    /// no hide flag: clearing the resume point takes the item off Resume, and an episode then
    /// becomes its show's Next Up. So an episode is also recorded as dismissed in this app's
    /// display preferences on the server ([`Self::next_up`] leaves those out), which the user's
    /// other installs share. The watched mark and play count stay as they were.
    pub fn leave_continue_watching(&self, item_id: &str) -> bool {
        self.forget_recent();
        let clear = || {
            self.send(Verb::Post, &paths::user_data(self.user_id(), item_id), Some(r#"{"PlaybackPositionTicks":0}"#))
                .is_some_and(|a| a.ok())
        };
        if !self.is_episode(item_id) {
            return clear();
        }
        // Read anew, beside the clearing: the write replaces the whole record, so it starts from
        // the server's. Next Up beside them, for the dismissed episodes still in it.
        let (cleared, (prefs, next_up)) = both(clear, || both(|| self.display_prefs(Duration::ZERO), || self.next_up_ids()));
        cleared && prefs.is_ok_and(|prefs| self.dismiss_next_up(item_id, &prefs, next_up.as_deref()))
    }

    /// The ids of the whole of Next Up, or `None` when the server doesn't answer.
    fn next_up_ids(&self) -> Option<Vec<String>> {
        let page = self.get::<QueryResult<BaseItemDto>>(&paths::next_up_ids(self.user_id()))?;
        Some(page.items.iter().map(|i| normalize(&i.id)).collect())
    }

    /// Whether the item is an episode: by the kind its listing noted, else by asking.
    fn is_episode(&self, item_id: &str) -> bool {
        let kind = image_tags::kind(item_id)
            .or_else(|| self.items_by_id(&[item_id])?.metadata.first().map(|m| m.kind.clone()));
        kind.as_deref() == Some("episode")
    }

    /// Record `item_id` among the Next Up episodes the user dismissed, keeping of the others only
    /// those still in `next_up` (an episode that was played moves Next Up on and is never named
    /// again), or all of them when Next Up could not be read.
    fn dismiss_next_up(&self, item_id: &str, prefs: &serde_json::Value, next_up: Option<&[String]>) -> bool {
        let mut prefs = prefs.clone();
        let mut ids = dismissed_in(&prefs);
        ids.retain(|d| d != item_id && next_up.is_none_or(|n| n.contains(d)));
        ids.push(item_id.to_owned());
        prefs["CustomPrefs"][DISMISSED_KEY] = ids.join(",").into();
        let written = self.send(Verb::Post, &paths::display_preferences(self.user_id()), Some(&prefs.to_string()))
            .is_some_and(|a| a.ok());
        if written {
            self.recent_prefs.put(Arc::new(prefs));
        }
        written
    }

    /// This app's server-side display preferences, where the dismissed episodes are kept, as read
    /// in the last `fresh_for`.
    fn display_prefs(&self, fresh_for: Duration) -> Result<Arc<serde_json::Value>, ()> {
        self.recent_prefs.get(fresh_for, || {
            self.get::<serde_json::Value>(&paths::display_preferences(self.user_id())).map(Arc::new).ok_or(())
        })
    }

    /// The Next Up episodes the user dismissed; none when the server doesn't answer.
    pub(super) fn dismissed_next_up(&self) -> Vec<String> {
        self.display_prefs(super::RECENT_CONFIG).map(|p| dismissed_in(&p)).unwrap_or_default()
    }

    /// How many episodes the dismissed list held when it was last read, at any age; 0 before.
    pub(super) fn dismissed_known(&self) -> usize {
        self.recent_prefs.held(Duration::MAX).map_or(0, |p| dismissed_in(&p).len())
    }

    /// Continue Watching inside one library (a library page's first shelf).
    pub fn continue_watching_in(&self, section_key: i64, start: i64, size: i64) -> Option<MediaContainer> {
        let guid = self.section_guid(section_key)?;
        self.listing(&paths::resume(self.user_id(), Some(&guid), start, size, true), Some(&guid))
    }

    /// Several items by id, in one request (`Client::metadata_many`).
    pub fn items_by_id(&self, ids: &[&str]) -> Option<MediaContainer> {
        let joined = ids.join(",");
        self.listing(&paths::items(self.user_id(), &ItemsQuery { ids: Some(&joined), ..Default::default() }), None)
    }

    /// The children of an item known only by id (`Client::children_paged`): one light read to
    /// learn whether it is a show, a season or a collection, then its listing.
    pub fn children_of(&self, item_id: &str, start: i64, size: i64) -> Option<MediaContainer> {
        // A page lists its children just after reading the item itself.
        if let Some(parent) = self.with_recent(item_id, |dto, _| translate::metadata(dto, &self.ctx(None))).flatten() {
            return self.children(&parent, start, size);
        }
        let path = paths::items(self.user_id(), &ItemsQuery { ids: Some(item_id), fields: Some("ChildCount"), ..Default::default() });
        let page: QueryResult<BaseItemDto> = self.get(&path)?;
        let parent = translate::metadata(page.items.first()?, &self.ctx(None))?;
        self.children(&parent, start, size)
    }

    /// Raw bytes from a server path (a subtitle file), with the token in the query.
    pub fn get_bytes(&self, path: &str) -> Result<Vec<u8>, String> {
        self.file_answer(self.send_file(&self.with_token(path)))
    }

    /// [`Self::get_bytes`] for a file of at most `max` bytes; a larger one is refused unread.
    pub fn get_bytes_capped(&self, path: &str, max: usize) -> Result<Vec<u8>, String> {
        self.file_answer(self.send_file_capped(&self.with_token(path), max))
    }

    fn file_answer(&self, a: Option<Answer>) -> Result<Vec<u8>, String> {
        let a = a.ok_or_else(|| "no answer".to_string())?;
        if !a.ok() {
            return Err(format!("HTTP {} ({} bytes)", a.status, a.body.len()));
        }
        if a.body.is_empty() {
            return Err("empty body".into());
        }
        Ok(a.body)
    }

    /// Report playback state (`Client::timeline`): the first report of a play session is its
    /// start, a stop ends it, and everything between is progress.
    pub fn report(&self, r: &PlaybackReport<'_>) -> bool {
        // The resume point moves; the playback's own steps (a seek's new transcode, an audio
        // switch) still read the item, so it is forgotten when the playback ends, not on progress.
        if r.state == PlayState::Stopped {
            self.forget_recent();
        }
        let mut body = serde_json::json!({
            "ItemId": r.item_id,
            "PositionTicks": ms_to_ticks(r.position_ms),
            "IsPaused": r.state == PlayState::Paused,
            "PlaySessionId": r.play_session_id,
            "PlayMethod": if self.is_transcoding(r.play_session_id) { "Transcode" } else { "DirectPlay" },
            "CanSeek": true,
        });
        if let Some(i) = r.audio_index {
            body["AudioStreamIndex"] = i.into();
        }
        if let Some(i) = r.subtitle_index {
            body["SubtitleStreamIndex"] = i.into();
        }
        let path = {
            let mut started = self.started.lock().unwrap_or_else(|p| p.into_inner());
            match r.state {
                PlayState::Stopped => {
                    started.remove(r.play_session_id);
                    paths::playing_stopped()
                }
                _ if started.insert(r.play_session_id.to_string()) => {
                    self.hold_recent(r.item_id);
                    paths::playing()
                }
                _ => paths::playing_progress(),
            }
        };
        self.send(Verb::Post, &path, Some(&body.to_string())).is_some_and(|a| a.ok())
    }
}

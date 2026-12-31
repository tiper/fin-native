//! An alternative media-server backend behind the `Client` surface (FinNative).
//!
//! Compiled only with the `alt-backend` feature. Without it there is no `backend` module and no hook
//! in any `Client` method, so the code is what upstream ships.
//!
//! The screens, stores and player call `Client` methods and read the model types in `models.rs`.
//! A [`Backend`] answers those same calls from another kind of server, in the same model. When one
//! is installed, each hooked `Client` method hands its call to it and returns the answer, and the
//! method's Plex body does not run. Every method has a default that answers "nothing here"
//! (`None`, `false`, an empty path), which is how a Plex-only feature (Plex Discover, agent
//! subtitle search) disappears for a server that has no such thing rather than being imitated.
//! The plex.tv account's audio and subtitle preferences are hooked too (`account.rs`), so a server
//! that keeps its own per-user preferences can stand in for them.
//!
//! The hook is the [`alt!`] macro at the top of each method body.

use crate::plex::account::{AudioPreferences, MarkerAccess, PreferenceError};
use crate::plex::notify::{Notification, NotifyEnd};
use crate::plex::{
    MediaContainer, Metadata, Oldest, PageReq, SearchKind, SectionQuery, SectionTotal, StreamUrl, TimelineReport,
    TranscodeSpec, Trickplay,
};
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;

/// What a non-Plex server answers. Signatures follow the `Client` methods of the same name.
#[allow(unused_variables)]
pub trait Backend: Send + Sync {
    // ---- the server ----
    fn friendly_name(&self) -> Option<String> {
        None
    }
    fn machine_identity(&self) -> Option<String> {
        None
    }

    // ---- libraries and shelves ----
    fn sections(&self) -> Option<MediaContainer> {
        None
    }
    fn home_hubs(&self, count: i64) -> Option<MediaContainer> {
        None
    }
    fn home_hubs_page(&self, count: i64, req: PageReq) -> Option<MediaContainer> {
        None
    }
    fn library_hubs(&self, section_key: i64, count: i64) -> Option<MediaContainer> {
        None
    }
    fn library_hubs_page(&self, section_key: i64, count: i64, req: PageReq) -> Option<MediaContainer> {
        None
    }
    fn hub_items_paged(&self, key: &str, start: i64, size: i64) -> Option<MediaContainer> {
        None
    }
    /// The dedicated Continue Watching hub: one `Hub` holding the deck's first `count` cards.
    fn continue_watching(&self, count: i64) -> Option<MediaContainer> {
        None
    }
    /// The deck's listing by offset: the cards themselves in `metadata`, not wrapped in a hub.
    fn continue_watching_page(&self, start: i64, size: i64) -> Option<MediaContainer> {
        None
    }
    fn remove_from_continue_watching(&self, rating_key: &str) -> bool {
        false
    }
    fn section_items_query(&self, q: &SectionQuery<'_>) -> Option<MediaContainer> {
        None
    }
    /// A section's secondary directory (`genre`, `firstCharacter`, ...) under `filters`, as
    /// `Client::section_directory` answers it.
    fn section_directory(&self, section_key: i64, directory: &str, filters: &[(String, String)]) -> Option<MediaContainer> {
        None
    }
    /// The count-only read (the A-Z rail's and the idle screen saver's) and the rail's extent read, as `Client::section_total` and
    /// `Client::section_oldest` answer them.
    fn section_total(&self, section_key: i64, terms: &[(String, String)]) -> Option<SectionTotal> {
        None
    }
    fn section_oldest(&self, section_key: i64, terms: &[(String, String)], field: &str) -> Option<Oldest> {
        None
    }
    fn search(&self, query: &str, limit: i64, section_id: i64) -> Option<MediaContainer> {
        None
    }
    fn search_typed(&self, query: &str, kind: SearchKind, req: PageReq) -> Option<MediaContainer> {
        None
    }

    // ---- items ----
    /// An item id from outside the app (a launch parameter, `app/launch.rs`) in the form this
    /// server's rating keys take, or `None` when it cannot be one of this server's items.
    fn item_key(&self, raw: &str) -> Option<String> {
        Some(raw.to_string())
    }
    fn metadata(&self, rating_key: &str) -> Option<Metadata> {
        None
    }
    fn metadata_many(&self, rating_keys: &[&str]) -> Option<MediaContainer> {
        None
    }
    fn children_paged(&self, rating_key: &str, start: i64, size: i64) -> Option<MediaContainer> {
        None
    }
    fn extras(&self, rating_key: &str) -> Option<MediaContainer> {
        None
    }
    fn related(&self, rating_key: &str) -> Option<MediaContainer> {
        None
    }
    fn trickplay(&self, rating_key: &str, part_id: i64) -> Option<Trickplay> {
        None
    }
    fn trickplay_sheet(&self, rating_key: &str, part_id: i64, info: &Trickplay, sheet: u32) -> Option<Vec<u8>> {
        None
    }
    fn person_media(&self, person_id: &str) -> Option<MediaContainer> {
        None
    }
    /// A person's biography record, in place of plex.tv's (`AccountClient::person_profile`, same
    /// answers: `None` is a failure to retry, an empty profile a person the server has nothing on).
    fn person_profile(&self, person_id: &str) -> Option<crate::plex::discover::PersonProfile> {
        None
    }
    /// A person's filmography beyond the library, in place of plex.tv's
    /// (`AccountClient::person_credits`, same answers).
    fn person_credits(&self, person_id: &str) -> Option<Vec<crate::plex::discover::CreditGroup>> {
        None
    }
    fn scrobble(&self, rating_key: &str) -> bool {
        false
    }
    fn unscrobble(&self, rating_key: &str) -> bool {
        false
    }
    /// Subtitle candidates for an item in one language (`Client::search_subtitles`; `language` is
    /// the two-letter code that call already checked), as subtitle `Stream` rows whose `key` is the
    /// handle `add_subtitle` takes. `None` when the search could not be made.
    fn search_subtitles(&self, rating_key: &str, language: &str) -> Option<MediaContainer> {
        None
    }
    /// Download one candidate into the item (`Client::add_subtitle`).
    fn add_subtitle(&self, rating_key: &str, candidate_key: &str) -> bool {
        false
    }

    // ---- artwork, subtitles, playback ----
    /// A fetchable path (relative to the client's origin) for a model image path sized `w`×`h`.
    fn image_transcode_path(&self, src_path: &str, w: i64, h: i64, png: bool) -> String {
        String::new()
    }
    /// Whether the picture at the fetchable `path` is shown to every profile (a who's-watching
    /// tile), so a profile switch's credential revocation must not take it off the screen.
    fn art_outlives_grant(&self, path: &str) -> bool {
        false
    }
    /// The picture at a fetchable `path` the server does not serve (`Client::fetch_built_outcome`,
    /// same answers); `None` leaves the fetch to the server.
    fn fetch_art(&self, path: &str) -> Option<crate::plex::ArtFetch> {
        None
    }
    fn sidecar_subtitle_detailed(&self, key: &str, codec: &str) -> Result<Vec<u8>, String> {
        Err("not supported by this server".into())
    }
    /// The MP3 bytes of the theme music at a validated theme `path` (`Client::theme_bytes`),
    /// bounded by [`crate::plex::THEME_MAX_BYTES`].
    fn theme_bytes(&self, path: &str) -> Result<Vec<u8>, String> {
        Err("not supported by this server".into())
    }
    /// The server's direct-play verdict for the version at `media_index` of an item
    /// (`Client::mde_decision`): a container whose `selected` version's first part carries
    /// `decision` (`directplay` when the file may be played as it is), or a refusal, which carries no
    /// version: `generalDecisionCode` 2000, or 2007 at the user's stream limit, and the reason in
    /// `generalDecisionText`. `caps` are the attempt's, as
    /// the Plex ask reads them (receiver passthrough admission included).
    fn mde_decision(&self, rating_key: &str, media_index: usize, session: &str, audio_stream_id: i64, subtitle_stream_id: i64,
        caps: &plx_os::devcaps::Caps, forced: bool) -> Option<MediaContainer> {
        None
    }
    fn direct_play_url(&self, part_key: &str, session: &str) -> Option<StreamUrl> {
        None
    }
    /// The play queue for one item, as the `MediaContainer` a Plex server answers `POST
    /// /playQueues` with (`playQueueID`, the selected item, the rows with their
    /// `playQueueItemID`s); `Client::create_play_queue` maps it the way it maps Plex's.
    fn play_queue(&self, rating_key: &str, continuous: bool) -> Option<MediaContainer> {
        None
    }
    /// That queue read again, for each row's current resume point (`Client::play_queue_window`).
    fn play_queue_window(&self, id: &str, center: i64) -> Option<MediaContainer> {
        None
    }
    fn timeline(&self, r: &TimelineReport<'_>) -> bool {
        false
    }
    /// The server's answer to a transcode request (`Client::transcode_decision`): a container
    /// whose first part's streams carry the codecs the stream will ARRIVE in, or a refusal
    /// (`generalDecisionCode` 2000, with `transcodeDecisionCode` 4010 where the server may not encode
    /// a video this request needs encoded).
    fn transcode_decision(&self, spec: &TranscodeSpec<'_>) -> Option<MediaContainer> {
        None
    }
    fn transcode_start_url(&self, spec: &TranscodeSpec<'_>) -> Option<StreamUrl> {
        None
    }
    /// Whether a conversion started at an offset keeps the file's timestamps (its first keyframe
    /// carries film time) rather than restarting them at 0 as Plex's does.
    fn conversion_keeps_file_time(&self) -> bool {
        false
    }
    /// Whether the server keeps a watch party's members in step itself, so the app offers Watch
    /// Party through it.
    fn runs_watch_party(&self) -> bool {
        false
    }
    /// Whether the server is known not to encode video for the signed-in user
    /// (`serverinfo::video_remux_only_known_of`): it words a refusal, and a play drops a saved quality
    /// rung over it. Answered from what the app holds, never by a request.
    fn video_transcoding_off(&self) -> bool {
        false
    }
    /// Ask the server for what [`Self::video_transcoding_off`] answers, where that may be out of date.
    fn refresh_video_transcoding(&self) {}
    /// Whether a conversion can carry any embedded subtitle the app draws, picture and ASS included,
    /// as a stream of its own (`TranscodeSubtitles::Embedded`).
    fn conversion_carries_subtitles(&self) -> bool {
        false
    }
    /// Stop the encoder for `session` (`Client::transcode_stop` and `transcode_stop_physical`).
    fn transcode_stop(&self, session: &str) -> bool {
        false
    }
    fn transcode_session_present(&self, session: &str) -> Option<bool> {
        None
    }
    fn transcode_resource_reconciled(&self, session: &str) -> Option<bool> {
        None
    }

    // ---- Live TV ([`crate::plex::livetv`]); the defaults read as "this server has no Live TV" ----
    /// `Client::live_tv_dvrs`: the tuner sources the server offers, with the read's status.
    fn live_tv_dvrs(&self) -> (Option<i32>, Option<Vec<crate::plex::Dvr>>) {
        (None, None)
    }
    /// `Client::epg_channels`: one source's channels, with the read's status.
    fn epg_channels(&self, epg: &str) -> (Option<i32>, Option<Vec<crate::plex::EpgChannel>>) {
        (None, None)
    }
    /// `Client::epg_guide`: per channel the airings that aired inside the Guide's window
    /// (`livetv::window_start` of `now`, Unix seconds), the one on at `now` and the ones that
    /// follow up to `until`.
    fn epg_guide(&self, epg: &str, now: i64, until: i64) -> Option<Vec<Metadata>> {
        None
    }
    /// `Client::tune`: start a channel. `playback` is the session id this client reports under.
    fn tune(&self, off: &plx_base::task::OffFrame, dvr: &str, channel: &str, playback: &str) -> crate::plex::livetv::TuneOutcome {
        crate::plex::livetv::TuneOutcome::Failed { status: None }
    }
    /// `Client::live_part`: what to play for a tuned session.
    fn live_part(&self, off: &plx_base::task::OffFrame, session: &crate::plex::livetv::LiveSession, playback: &str) -> Option<crate::plex::livetv::LivePlay> {
        None
    }
    /// `Client::live_timeline`: a live session's state; `Stopped` frees the tuner.
    fn live_timeline(&self, session: &crate::plex::livetv::LiveSession, state: crate::plex::TimelineState, watched_ms: i64, playback: &str) -> bool {
        false
    }

    // ---- favourites ([`crate::plex::favorite_mark`]) ----
    /// `rating_key`'s favourite mark, as last read or pressed; `None` for a server that keeps none.
    fn favorite_mark(&self, rating_key: &str) -> Option<bool> {
        None
    }
    /// Make `rating_key` a favourite, or not: the mark flips at once, the server is told off the
    /// frame thread, and a refusal flips it back.
    fn set_favorite_mark(&self, rating_key: &str, favourite: bool) {}
    /// Has a favourite or playlist write (or anything else that leaves Home out of date) landed since
    /// the last call? FRAME THREAD.
    fn take_favorite_landed(&self) -> bool {
        false
    }

    // ---- playlists ([`crate::plex::playlists`]) ----
    /// The signed-in user's playlists; `None` for a server whose playlists the app does not edit.
    fn playlists(&self) -> Option<&'static dyn crate::plex::Playlists> {
        None
    }

    // ---- media deletion ([`crate::plex::DeleteResult`]) ----
    /// May the signed-in user delete media from this server, as the server says now? `Some(None)`
    /// when it did not answer (what was known stays); `None` is asked of the server's own root, as
    /// for Plex.
    fn media_deletion_allowed(&self) -> Option<Option<bool>> {
        None
    }
    /// Delete one item and everything beneath it (a show's seasons, a season's episodes), asking
    /// the server again whether the user may, then `admitted` right before the write. `None`: the
    /// Plex path.
    fn delete_item(&self, rating_key: &str, admitted: &mut dyn FnMut() -> bool) -> Option<crate::plex::DeleteResult> {
        None
    }

    // ---- remote control ----
    /// Keys another device pressed on this one since the last call, oldest first, in the remote
    /// FIFO's token alphabet (`app::events::dispatch_remote_token`). FRAME THREAD.
    fn take_remote_keys(&self) -> Vec<String> {
        Vec::new()
    }
    /// Whether other devices may control this one (the Remote control setting). Off, this one
    /// leaves their cast lists and takes none of their commands. FRAME THREAD; no request.
    fn allow_remote_control(&self, _allowed: bool) {}
    /// Tell the server the signed-in user's session is over, so its token stops working. FRAME
    /// THREAD, called before the credentials are dropped: no request is made on it (the work
    /// leaves on a thread of its own), and the local sign-out goes on whatever the server answers.
    fn end_session(&self) {}

    // ---- who is signed in ----
    /// The signed-in user's name and avatar (an image path this backend resolves), for the
    /// account chip when there is no Plex Home profile to show. No request: answered from what
    /// sign-in already learned.
    fn signed_in_user(&self) -> Option<(String, String)> {
        None
    }
    /// Moves whenever [`Self::signed_in_user`]'s answer may have changed (a sign-in, a sign-out,
    /// a saved sign-in resumed), so a reader on the frame thread can ask again only then.
    fn signed_in_generation(&self) -> u32 {
        0
    }

    // ---- live updates ----
    /// `Client::notifications`: run one feed of what other clients are playing until it ends. A
    /// server with no such feed answers `Unsupported`, which parks it for the session.
    fn notifications(&self, off: &plx_base::task::OffFrame, cancel: &AtomicBool, on: &mut dyn FnMut(Notification))
        -> NotifyEnd {
        NotifyEnd::Unsupported
    }

    // ---- the signed-in user's audio and subtitle preferences ----
    /// What playback picks tracks by (`AccountClient::audio_preferences`) and Settings' Audio &
    /// Subtitles page shows (`PreferenceRequest::load`), in place of the plex.tv profile's.
    fn audio_preferences(&self) -> Result<AudioPreferences, PreferenceError> {
        Err(PreferenceError::Unavailable)
    }
    /// Save one Settings change (`PreferenceRequest::save`): `next` is `previous`, the preferences
    /// the page showed, with that change applied. Answers the preferences now in force.
    fn save_audio_preferences(&self, previous: &AudioPreferences, next: &AudioPreferences)
        -> Result<AudioPreferences, PreferenceError> {
        Err(PreferenceError::Unavailable)
    }
    /// Which skip markers the signed-in viewer may act on (`PreferenceRequest::load_marker_access`),
    /// in place of the plex.tv features a Plex Pass unlocks. The server hands out its markers to
    /// everyone who can play, so a backend without a paid tier grants both.
    fn marker_access(&self) -> Result<MarkerAccess, PreferenceError> {
        Err(PreferenceError::Unavailable)
    }
}

static BACKEND: OnceLock<Box<dyn Backend>> = OnceLock::new();

/// Install the backend for this run. The first install wins; FinNative installs one at boot, before
/// any `Client` method can be called.
pub fn install(b: Box<dyn Backend>) {
    let _ = BACKEND.set(b);
}

/// The installed backend, if any.
pub fn active() -> Option<&'static dyn Backend> {
    BACKEND.get().map(|b| b.as_ref())
}

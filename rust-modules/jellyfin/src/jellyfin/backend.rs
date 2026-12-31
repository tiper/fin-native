//! The `plx_plex` [`Backend`] that answers the app's `Client` calls from a Jellyfin server.
//!
//! The FinNative build installs [`JfBackend`] at boot ([`install`]); from then on every hooked
//! `Client` method asks it first. Until a server is signed in ([`JfBackend::set_client`]) it holds
//! no client and answers every read with `None`, the same "nothing here" a Plex `Client` with no
//! server gives.
//!
//! Shelf keys are this layer's own ([`translate::shelf_key`], see [`hub_key`]), so a "see all" on a shelf comes
//! back to [`Backend::hub_items_paged`] here rather than to a PMS path.

use super::auth::ClientIdentity;
use super::favorites;
use super::playlists;
use super::client::{both, CurlTransport, JfClient, LibraryPage, PlayState, PlaybackReport, Session as SignedIn, HOME_SHELF_SIZE};
use super::live;
use super::livetv;
use super::paths::{self, SortBy, MOVIE_TYPES};
use super::playback_info::{self, Encoders, Outcome};
use super::transcode;
use super::translate::{self, hubs};
use plx_plex::plex::account::{AudioPreferences, MarkerAccess, PreferenceError};
use plx_plex::plex::DeleteResult;
use plx_base::task::beside;
use plx_os::i18n::msg;
use plx_plex::plex::backend::Backend;
use plx_plex::plex::grant::{self, MintRefusal, PlaintextAsk};
use plx_plex::plex::notify::{Notification, NotifyEnd};
use plx_plex::plex::Origin;
use plx_plex::plex::{
    Hub, MediaContainer, Meta, MetaType, Metadata, Oldest, PageReq, SearchKind, SearchResult, SectionQuery, SectionTotal, SortOption,
    StreamUrl, TimelineReport,
    TimelineState, TranscodeSpec, Trickplay,
};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// The backend, holding the signed-in server (if any).
#[derive(Default)]
pub struct JfBackend {
    client: RwLock<Option<Arc<JfClient>>>,
    /// Moves whenever the signed-in user may read differently (`Backend::signed_in_generation`):
    /// a client installed or removed, or the installed one renamed ([`JfBackend::refresh_user`]).
    generation: AtomicU32,
    /// The server's verdict for the item about to play (`Backend::mde_decision`), read again when
    /// the player asks for its transcode. One playback at a time, so one version of one item.
    verdict: Mutex<Option<(FileKey, playback_info::Verdict)>>,
    /// Held while the saved server's plain-http grant is proved ([`JfBackend::prove_saved_server`]),
    /// so the calls a launch makes at once prove it once.
    proving: Mutex<()>,
    /// Moves after each proof of the saved sign-in's server, so a call that waited on
    /// [`Self::proving`] knows one just ran.
    proofs: AtomicU32,
    /// Held while a saved sign-in is resumed ([`JfBackend::client`]), so the calls a launch makes
    /// at once resume it once.
    resuming: Mutex<()>,
    /// Moves after each resume of the saved sign-in, so a call that waited on [`Self::resuming`]
    /// knows one just ran ([`JfBackend::settle_resume`]).
    resumes: AtomicU32,
    /// Set once the saved user has been checked against the server ([`JfBackend::refresh_user`]).
    user_checked: AtomicBool,
    /// The server's name and the base it answered at, from the launch's proof
    /// ([`JfBackend::prove_saved_server`]) or the last [`Backend::friendly_name`], so the name
    /// costs no second description of the server.
    server_name: Mutex<Option<(String, String)>>,
}

/// A launch parameter's item id as this backend's rating key: a Jellyfin GUID, dashed or not, in
/// any case, read as its 32 lowercase hex digits ([`super::ids::normalize`]); anything else is no
/// Jellyfin item. A Plex-style numeric key is refused rather than looked up.
fn launch_item_key(raw: &str) -> Option<String> {
    let key = super::ids::normalize(raw);
    (key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit())).then_some(key)
}

/// A handle that stays valid after the backend is installed, for the sign-in flow to hand the
/// signed-in client to.
static INSTANCE: OnceLock<Arc<JfBackend>> = OnceLock::new();

/// Install the Jellyfin backend for this run. Returns the handle sign-in uses; calling it again
/// returns the same one.
pub fn install() -> Arc<JfBackend> {
    INSTANCE
        .get_or_init(|| {
            let b = Arc::new(JfBackend::default());
            plx_plex::plex::backend::install(Box::new(Shared(b.clone())));
            b
        })
        .clone()
}

/// The installed backend, if [`install`] ran.
pub fn instance() -> Option<Arc<JfBackend>> {
    INSTANCE.get().cloned()
}

/// **The server edited the signed-in user** (its `UserUpdated` message, [`live`](super::live)):
/// read the user again off the feed's thread, so a name or avatar changed while the app is open
/// shows without a relaunch ([`JfBackend::refresh_user`]).
pub fn refresh_signed_in_user() {
    let saved = plx_plex::plex::session::peek();
    if saved.pms_token().is_empty() {
        return;
    }
    if let Some(c) = instance().and_then(|b| b.installed()) {
        c.forget_user();
    }
    refresh_user_off_thread(saved);
}

/// [`JfBackend::refresh_user`] for `saved`'s sign-in, on a thread of its own.
fn refresh_user_off_thread(saved: Arc<plx_plex::plex::session::Session>) {
    let spawned = plx_base::task::spawn_small("jellyfin-user-refresh", move || {
        if let Some(b) = instance() {
            b.refresh_user(&saved);
        }
    });
    if !spawned {
        plx_base::eventlog::log("jellyfin: the user was not checked (no thread)");
    }
}

/// What `plx_plex` holds: the shared backend behind an `Arc`, so sign-in can still reach it.
struct Shared(Arc<JfBackend>);

/// The server the playlists store reads and edits through. An edit it takes owes Home a re-read
/// (its Playlists shelf is the server's listing), as a favourite does.
impl playlists::Server for Shared {
    fn user<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        let client = self.0.installed();
        f(client.as_deref().map_or("", JfClient::user_id))
    }
    fn list(&self) -> Option<Vec<plx_plex::plex::Playlist>> {
        self.0.client()?.playlists()
    }
    fn entries(&self, playlist: &str) -> Option<Vec<plx_plex::plex::PlaylistEntry>> {
        self.0.client()?.playlist_entries(playlist)
    }
    fn apply(&self, edit: &plx_plex::plex::PlaylistEdit) -> bool {
        let took = self.0.client().is_some_and(|c| c.edit_playlist(edit));
        if took {
            favorites::owe_home();
        }
        took
    }
}

impl JfBackend {
    /// Use `client` (signed in) for every call from now on, or `None` after sign-out.
    pub fn set_client(&self, client: Option<JfClient>) {
        self.install_client(client.map(Arc::new));
    }

    fn install_client(&self, client: Option<Arc<JfClient>>) {
        *self.client.write().unwrap_or_else(|p| p.into_inner()) = client;
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// The installed client, if any, without making one: for the frame thread, which must not
    /// wait on the network ([`Self::client`] may resume a saved sign-in).
    fn installed(&self) -> Option<Arc<JfClient>> {
        self.client.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The current client. Cloned out of the lock so a slow request never holds it.
    ///
    /// With none set yet (a boot that resumed a saved sign-in), one is made from the saved
    /// session: the server it names, the token it holds and the user saved beside it
    /// ([`USER_KEY`]), with no request. A sign-in saved before the user was ([`saved_user`] finds
    /// none) asks the server whose the token is, gives `None` if it is no longer accepted, and
    /// saves the answer for the next launch. Calls that arrive while a resume runs wait for it
    /// rather than resume the same sign-in again; if it failed, they fail with it.
    pub fn client(&self) -> Option<Arc<JfClient>> {
        let saved = plx_plex::plex::session::peek();
        let token = saved.pms_token();
        if !token.is_empty() {
            self.prove_saved_server(&saved);
        }
        let current = || {
            self.installed().filter(|c| token.is_empty() || c.session().is_some_and(|s| s.token == token))
        };
        if let Some(c) = current() {
            return Some(c);
        }
        if token.is_empty() {
            return None;
        }
        let seen = self.resumes.load(Ordering::Acquire);
        let _one = self.resuming.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(c) = current() {
            return Some(c);
        }
        if self.resumes.load(Ordering::Acquire) != seen || !still_saved(token) {
            return None;
        }
        let from_saved = saved_user(&saved.server, token).is_some();
        let c = self.settle_resume(resume(&saved, token), token)?;
        if from_saved && !self.user_checked.swap(true, Ordering::AcqRel) {
            refresh_user_off_thread(saved.clone());
        }
        Some(c)
    }

    /// Install a finished resume of `token`'s sign-in, unless the saved sign-in moved on while it
    /// ran (a switch, a sign-out): its client is nobody's now. It is then not counted in
    /// [`Self::resumes`] either, so a call for the new sign-in that waited for it resumes that one.
    fn settle_resume(&self, resumed: Option<JfClient>, token: &str) -> Option<Arc<JfClient>> {
        if !still_saved(token) {
            return None;
        }
        self.resumes.fetch_add(1, Ordering::Release);
        let c = Arc::new(resumed?);
        self.install_client(Some(c.clone()));
        Some(c)
    }

    /// **Bring the saved user up to date** after a launch resumed from the record saved beside the
    /// sign-in, which names the user as of the sign-in: a name or avatar changed on the server
    /// since would show stale for good. Asks the server whose the token is, off the launch's
    /// path, through the installed client's read of the user, which Home's settings share
    /// ([`JfClient::user_value`]); when the name or avatar tag differ, saves the new record and
    /// gives them to the installed client in place, so a playback, its play queue and the keys
    /// handed out this run carry on (the generation moves, so what shows the user reads it
    /// again). A server that does not answer leaves the saved record; the next launch asks again.
    fn refresh_user(&self, saved: &plx_plex::plex::session::Session) {
        let token = saved.pms_token();
        let Some(current) = self.installed().filter(|c| c.session().is_some_and(|s| s.token == token)) else { return };
        let Ok(value) = current.user_value(super::client::FRESH) else { return };
        let Some(user) = SignedIn::of_value(&value, token) else { return };
        if !queue_user(saved, &user) {
            return;
        }
        current.rename_user(user);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// **Grant the saved server's plain-http origin before a request needs it**, in a build that
    /// sends a credential over plain http only on a live grant (`plx_plex::plex::grant`).
    ///
    /// A grant is never stored, and every one ends when the app comes to the foreground, which a
    /// launch does too. Until the session's endpoint re-proof mints it again (a round trip to the
    /// server), every request carrying the token is refused at once ([`CurlTransport`]), so Home
    /// read a launch's first fetch as "can't reach your server" and recovered on its retry. The
    /// request now asks first, on the same evidence the re-proof uses ([`prove_grant`]). Calls
    /// for the same sign-in that arrive while a proof runs wait for it and do not prove again; a
    /// server the person turned plain http off for is not asked at all.
    fn prove_saved_server(&self, saved: &plx_plex::plex::session::Session) {
        let base = saved_base(&saved.server);
        let Some(origin) = Origin::parse(&base) else { return };
        let machine_id = super::ids::normalize(&saved.server.machine_id);
        let token = saved.pms_token();
        let allowed = || grant::credential_allowed_for(&machine_id, &origin);
        if allowed() || PlaintextAsk::capture(&saved.account_token).refused(&machine_id) {
            return;
        }
        let seen = self.proofs.load(Ordering::Acquire);
        let _one = self.proving.lock().unwrap_or_else(|p| p.into_inner());
        if allowed() || self.proofs.load(Ordering::Acquire) != seen || !still_saved(token) {
            return;
        }
        let proved = prove_grant(
            &machine_id,
            || PlaintextAsk::capture(&saved.account_token),
            || {
                let info = curl_client(&base, &saved.client_id).probe().ok()?;
                self.remember_name(&base, &info.server_name);
                Some(super::ids::normalize(&info.id))
            },
            |ask| vouch_saved(ask, token, &machine_id, &origin),
        );
        // Not counted once the sign-in moved on: a call waiting with the new one proves its own server.
        if still_saved(token) {
            self.proofs.fetch_add(1, Ordering::Release);
        }
        if let Err(why) = proved {
            plx_base::eventlog::log(&format!("jellyfin: the saved server was not granted on plain http ({why:?})"));
        }
    }

    /// The signed-in client and the plan for a transcode of `spec`'s item on this device.
    /// When the server already gave its verdict for this version of the item and the viewer chose no
    /// quality ceiling, its encode choices are the plan's, and its own stream is
    /// used only when the plan describes exactly what that stream carries ([`transcode::server_url`]).
    /// The verdict was read for one audio track: its sound half and its stream serve only that track,
    /// so after an audio switch the plan decides the sound itself and builds its own request.
    ///
    /// `encoders` answers what the user's policy lets the server encode. Only the decision asks the
    /// server; the stream's address follows the policy as last answered.
    fn transcode_plan(&self, spec: &TranscodeSpec<'_>, encoders: fn(&JfClient) -> Encoders) -> Option<(Arc<JfClient>, transcode::Plan)> {
        let c = self.client()?;
        let item = transcode::library_item(spec)?;
        let m = c.metadata_recent(item)?;
        let file = m.media.get(spec.media_index).and_then(source_of).map(|source| (item.to_owned(), source));
        let encoders = encoders(&c);
        let held = file.and_then(|f| self.verdict_for(&f)).map(|v| v.under(encoders));
        let audio = transcode::carried_audio(&m, spec);
        let server = held.filter(|v| !v.direct_play && spec.contract.ceiling.is_none());
        let (video_encode, audio_encode) = server.as_ref().map_or((false, false), |v| v.encodes_for_audio(audio));
        // A server session's copy may reach the TV's own player whole: judged as a session, never
        // by the direct-play ask, which admits a DTS-HD wider than the row for its core (#1537).
        let audio_ok = |codec: &str, channels: i64, rate: i64| plx_plex::plex::is_session_audio_track_with(spec.caps, codec, channels, rate);
        let dev = transcode::Device {
            force_video_encode: video_encode,
            force_audio_encode: audio_encode,
            encoders,
            ..copy_device(spec.caps, &audio_ok)
        };
        let mut p = transcode::plan(m, spec, &dev)?;
        p.server_url = server.filter(|v| v.is_for_audio(audio)).and_then(|v| transcode::server_url(&p, &v));
        Some((c, p))
    }

    /// The channel list when `epg` names this server's one Live TV source.
    fn live_channels_of(&self, epg: &str) -> Option<Arc<Vec<super::dto::BaseItemDto>>> {
        if epg != livetv::SOURCE {
            return None;
        }
        self.client()?.live_channels()
    }

    fn remember_name(&self, base: &str, name: &str) {
        *self.server_name.lock().unwrap_or_else(|p| p.into_inner()) = Some((base.to_owned(), name.to_owned()));
    }

    /// The server's name as it answered at `base`, if it has.
    fn known_name(&self, base: &str) -> Option<String> {
        let held = self.server_name.lock().unwrap_or_else(|p| p.into_inner());
        held.as_ref().filter(|(b, _)| b == base).map(|(_, n)| n.clone())
    }

    fn remember_verdict(&self, read: Option<(FileKey, playback_info::Verdict)>) {
        *self.verdict.lock().unwrap_or_else(|p| p.into_inner()) = read;
    }

    fn verdict_for(&self, file: &FileKey) -> Option<playback_info::Verdict> {
        let held = self.verdict.lock().unwrap_or_else(|p| p.into_inner());
        held.as_ref().filter(|(f, _)| f == file).map(|(_, v)| v.clone())
    }
}

/// Is `token`'s sign-in still the saved one? Work that asked the server about it takes a round
/// trip, and a switch or a sign-out may have landed meanwhile.
fn still_saved(token: &str) -> bool {
    plx_plex::plex::session::peek().pms_token() == token
}

/// A client for the saved sign-in (see [`JfBackend::client`]). Section keys are not listed here:
/// Home's first requests list them anyway, and a page that needs one first lists them itself.
fn resume(saved: &plx_plex::plex::session::Session, token: &str) -> Option<JfClient> {
    let mut c = curl_client(&saved_base(&saved.server), &saved.client_id);
    if let Some(user) = saved_user(&saved.server, token) {
        c.resume_saved(user);
        return Some(c);
    }
    let user = c.who_is(token).ok()?;
    queue_user(saved, &user);
    Some(c)
}

/// Save `user`, the server's answer about `saved`'s sign-in, if it changes that session; whether it
/// does. The answer took a round trip, so the write checks the session it lands on again
/// ([`with_user`]).
fn queue_user(saved: &plx_plex::plex::session::Session, user: &SignedIn) -> bool {
    let machine_id = saved.server.machine_id.clone();
    if with_user(saved, &machine_id, user).is_none() {
        return false;
    }
    let user = user.clone();
    let _ = plx_plex::plex::session::queue_update(move |current| with_user(current, &machine_id, &user));
    true
}

/// The key the signed-in user is saved under, beside the session's server record: its id, name
/// and avatar tag ([`user_record`]), so a launch resumes without asking the server who it is.
pub const USER_KEY: &str = "jellyfinUser";

/// What [`USER_KEY`] holds for `user`.
pub fn user_record(user: &SignedIn) -> serde_json::Value {
    serde_json::json!({ "id": user.user_id, "name": user.user_name, "avatar": user.avatar_tag })
}

/// The user saved beside `server`, signed in with `token`; `None` for a sign-in saved before the
/// user was, or a record without an id.
fn saved_user(server: &plx_plex::plex::session::ServerRef, token: &str) -> Option<SignedIn> {
    let user = SavedUser::read(&server.extensions)?;
    Some(SignedIn {
        user_id: user.id,
        user_name: user.name,
        avatar_tag: Some(user.avatar).filter(|a| !a.is_empty()),
        token: token.to_owned(),
        server_id: super::ids::normalize(&server.machine_id),
    })
}

/// The user a [`USER_KEY`] record names: its id (normalized, never empty), name and avatar tag
/// (empty for none).
pub struct SavedUser {
    pub id: String,
    pub name: String,
    pub avatar: String,
}

impl SavedUser {
    /// The user saved under [`USER_KEY`] in `ext`.
    pub fn read(ext: &plx_plex::plex::session::OpaqueExtensions) -> Option<Self> {
        Self::of(ext.0.get(USER_KEY)?)
    }

    /// The user `record` ([`user_record`]) names; `None` for a record without an id.
    pub fn of(record: &serde_json::Value) -> Option<Self> {
        let text = |key: &str| record.get(key).and_then(|v| v.as_str()).unwrap_or_default();
        let id = super::ids::normalize(text("id"));
        (!id.is_empty()).then(|| Self { id, name: text("name").to_owned(), avatar: text("avatar").to_owned() })
    }

    /// The avatar's image path, empty for a user without one.
    pub fn thumb(&self) -> String {
        if self.avatar.is_empty() { String::new() } else { paths::user_image(&self.id, &self.avatar) }
    }
}

/// Save `record` ([`user_record`]) as the user in `ext`.
pub fn save_user(ext: &mut plx_plex::plex::session::OpaqueExtensions, record: &serde_json::Value) {
    ext.0.insert(USER_KEY.into(), record.clone());
}

/// `session` with every user record `stored` saves (each saved profile's and its seated user's),
/// where `session` holds the same sign-in: the backend saves a server-side edit there, so it is
/// the newer record, except for the user `session` seats on another sign-in than `stored`'s: a
/// profile switch has just read that one from the server. `None` when nothing would change.
pub fn with_stored_users(session: &plx_plex::plex::session::Session, stored: &plx_plex::plex::session::Session)
    -> Option<plx_plex::plex::session::Session> {
    // The seated user's record last: it is the one the backend writes as it learns of an edit.
    let saved = stored.profiles.iter().map(|p| (&p.server, false)).chain([(&stored.server, true)]);
    saved.fold(None, |next, (server, seated)| {
        let edited = with_saved_user(next.as_ref().unwrap_or(session), server, seated);
        edited.or(next)
    })
}

/// `session` with the user record saved on `server` (the stored session's `seated` user's, or a
/// saved profile's), where `session` holds that sign-in (the same server and token): as one of its
/// saved profiles, or as its seated user when the record is the stored seated user's too.
fn with_saved_user(session: &plx_plex::plex::session::Session, server: &plx_plex::plex::session::ServerRef,
    seated: bool) -> Option<plx_plex::plex::session::Session> {
    let record = server.extensions.0.get(USER_KEY)?;
    let same = |s: &plx_plex::plex::session::ServerRef| s.machine_id == server.machine_id && s.token == server.token;
    if same(&session.server) {
        return seated.then(|| saved_as(session, &server.machine_id, record, true))?;
    }
    let id = SavedUser::of(record)?.id;
    session.profiles.iter().any(|p| p.uuid == id && same(&p.server))
        .then(|| saved_as(session, &server.machine_id, record, false))?
}

/// `session` with `user` saved as the user of `machine_id`: on the server record and on that
/// server's source, and in the copies the screens read (the seated user, the who's-watching
/// tiles, the saved profiles), so a changed name or avatar shows everywhere it is drawn. `None`
/// when `machine_id` is no longer the signed-in server, `user`'s token no longer the signed-in one
/// (a switch to another user of the same server), or nothing would change.
fn with_user(session: &plx_plex::plex::session::Session, machine_id: &str, user: &SignedIn)
    -> Option<plx_plex::plex::session::Session> {
    if machine_id.is_empty() || session.server.machine_id != machine_id || session.pms_token() != user.token {
        return None;
    }
    saved_as(session, machine_id, &user_record(user), true)
}

/// [`with_user`]'s edit, on the signed-in server's own records only when the user is `seated`.
fn saved_as(session: &plx_plex::plex::session::Session, machine_id: &str, record: &serde_json::Value, seated: bool)
    -> Option<plx_plex::plex::session::Session> {
    let user = SavedUser::of(record)?;
    let (id, name, thumb) = (user.id.as_str(), user.name.as_str(), user.thumb());
    let mut next = session.clone();
    if seated {
        save_user(&mut next.server.extensions, record);
        for source in next.sources.iter_mut().filter(|s| s.machine_id == machine_id) {
            save_user(&mut source.extensions, record);
        }
    }
    if next.user.uuid == id {
        next.user.title = name.to_owned();
        next.user.thumb.clone_from(&thumb);
    }
    for tile in next.home_users.iter_mut().filter(|u| u.uuid == id) {
        tile.title = name.to_owned();
        tile.thumb.clone_from(&thumb);
    }
    for profile in next.profiles.iter_mut().filter(|p| p.uuid == id) {
        profile.user.title = name.to_owned();
        profile.user.thumb.clone_from(&thumb);
        if profile.server.machine_id == machine_id {
            save_user(&mut profile.server.extensions, record);
        }
        for source in profile.sources.iter_mut().filter(|s| s.machine_id == machine_id) {
            save_user(&mut source.extensions, record);
        }
    }
    (serde_json::to_value(&next).ok()? != serde_json::to_value(session).ok()?).then_some(next)
}

/// Why [`prove_grant`] granted nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unproved {
    /// Nothing answered the tokenless description.
    NoAnswer,
    /// Another server answers at that address.
    OtherServer,
    /// The saved sign-in moved on (a switch, a sign-out) while the server was asked.
    SignInMoved,
    /// The grant's own refusal.
    Refused(MintRefusal),
}

/// The mint of [`JfBackend::prove_saved_server`], for `token`'s sign-in while it is the saved one.
/// The capture alone cannot tell: a switch moves no grant generation, and a second capture is
/// already past a sign-out's.
fn vouch_saved(ask: &PlaintextAsk, token: &str, machine_id: &str, origin: &Origin) -> Result<(), Unproved> {
    if !still_saved(token) {
        return Err(Unproved::SignInMoved);
    }
    ask.settle_vouched(machine_id, origin).map_err(Unproved::Refused)
}

/// Grant `machine_id`'s plain-http origin on the server's own word: `probe` asks it, without a
/// credential, who it is, and `mint` vouches for it (`PlaintextAsk::settle_vouched`) when it
/// answers as `machine_id`, under the `capture` taken before that probe: a refusal, a sign-out or a
/// network change while the server was being asked makes the mint stale. A stale one (a launch's
/// foreground moves the network generation) is proved once more from a new capture and probe, so the
/// answer it rests on comes from the network as it is now.
fn prove_grant(
    machine_id: &str,
    mut capture: impl FnMut() -> PlaintextAsk,
    mut probe: impl FnMut() -> Option<String>,
    mut mint: impl FnMut(&PlaintextAsk) -> Result<(), Unproved>,
) -> Result<(), Unproved> {
    let mut again = true;
    loop {
        let ask = capture();
        match probe() {
            None => return Err(Unproved::NoAnswer),
            Some(id) if id != machine_id => return Err(Unproved::OtherServer),
            Some(_) => {}
        }
        match mint(&ask) {
            Err(Unproved::Refused(MintRefusal::Stale)) if std::mem::take(&mut again) => {}
            other => return other,
        }
    }
}

/// One file of an item: its rating key and its media source id.
type FileKey = (String, String);

fn source_of(media: &plx_plex::plex::Media) -> Option<String> {
    media.part.first().and_then(|p| transcode::media_source_of(&p.key))
}

/// The player's direct-play audio check over `caps`, as [`transcode::Device::audio_ok`] reads it.
fn dp_audio(caps: &plx_os::devcaps::Caps) -> impl Fn(&str, i64, i64) -> bool + '_ {
    move |codec, channels, rate| plx_plex::plex::is_dp_audio_track_with(caps, codec, channels, rate)
}

/// This device as [`transcode`] reads it: what it copies and decodes, the codec a server encodes
/// its audio to, nothing forced and every encode allowed.
fn copy_device<'a>(caps: &'a plx_os::devcaps::Caps, audio_ok: &'a dyn Fn(&str, i64, i64) -> bool) -> transcode::Device<'a> {
    transcode::Device {
        caps,
        audio_target: audio_encode_target(caps),
        audio_ok,
        force_video_encode: false,
        force_audio_encode: false,
        encoders: playback_info::Encoders::ALL,
    }
}

/// The device as the server's profile describes it: the capability table the player's own
/// direct-play gate reads, every video codec it lists (h264, hevc, vp9, av1) with their rows.
fn this_device(caps: &plx_os::devcaps::Caps) -> playback_info::Device<'_> {
    playback_info::Device {
        video: plx_plex::plex::direct_play_video_codecs(caps),
        max_w: caps.hevc_max.0,
        max_h: caps.hevc_max.1,
        rows: vec![("vp9", caps.vp9_row.0, caps.vp9_row.1), ("av1", caps.av1_row.0, caps.av1_row.1)],
        vp9_bit_depth: caps.vp9_bit_depth,
        audio: &caps.audio,
        audio_channels: caps.audio_channels.iter()
            // Jellyfin names PCM by sample layout (`pcm_s16le`), never the table's `pcm`: a bound on
            // that name matches no track.
            .filter(|(codec, _)| caps.audio_has(codec) && *codec != "pcm")
            .map(|(codec, &limit)| (codec.as_str(), plx_os::devcaps::profile_audio_channels(codec, limit)))
            .collect(),
        converted_audio: if plx_os::devcaps::tv_audio_conversion() { playback_info::converted_audio() } else { "" },
        receiver: caps.receiver,
        audio_target: audio_encode_target(caps),
    }
}

/// The audio codec a server encodes to when a track cannot be copied: the head of the Plex
/// profile's `audioCodec` chain (ac3 first, then the rest of what the TV decodes).
fn audio_encode_target(caps: &plx_os::devcaps::Caps) -> &'static str {
    ["ac3", "eac3", "aac", "dts"].into_iter().find(|c| caps.audio_has(c)).unwrap_or("aac")
}

/// How FinNative names itself to the server: the Dashboard's device list, and the cast targets
/// other clients offer, which tell two televisions apart by the model the boot probe read.
pub fn identity(device_id: &str) -> ClientIdentity {
    ClientIdentity {
        client: "FinNative".into(),
        device: device_name(&plx_os::tv::device::device().model),
        device_id: if device_id.is_empty() { "finnative".into() } else { device_id.into() },
        version: plx_plex::plex::identity::version().into(),
    }
}

/// `"LG TV (OLED55C1)"`, or `"LG TV"` when the probe read no model.
fn device_name(model: &str) -> String {
    match model.trim() {
        "" => "LG TV".into(),
        model => format!("LG TV ({model})"),
    }
}

/// A client for the server at `base`, over curl, named as this install (`client_id`).
pub fn curl_client(base: &str, client_id: &str) -> JfClient {
    JfClient::new(base, identity(client_id), Box::new(CurlTransport))
}

/// What the sign-in screen shows as the place to enter the Quick Connect code (the server's
/// address), set by the sign-in flow while its code is up.
static LINK: Mutex<String> = Mutex::new(String::new());

pub fn set_link_address(address: &str) {
    *LINK.lock().unwrap_or_else(|p| p.into_inner()) = address.to_string();
}

pub fn link_address() -> String {
    LINK.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// The key the server's whole base URL is saved under, beside the session's server record.
///
/// The record's own origin is scheme, host and port only, so a server behind a reverse-proxy path
/// (`https://media.example/jellyfin`) would come back from a restart without its `/jellyfin`.
pub const BASE_KEY: &str = "jellyfinBase";

/// The server's base URL as signed in: the saved [`BASE_KEY`], else the record's origin (a sign-in
/// saved before the key existed, which was always at the root).
pub fn saved_base(server: &plx_plex::plex::session::ServerRef) -> String {
    base_of(&server.extensions, &server.origin())
}

/// Saved user `id`'s picture `path` ([`paths::user_image`]), sized to fill `w`×`h`, built on the
/// base the user is saved at rather than the client's (a who's-watching tile; a switch moves the
/// client last). On `drawn_on`, the server a path is fetched from, it is a path; on another server
/// it is the picture's address there, fetched without a credential ([`fetch_address`]). `None` for
/// a user with no saved sign-in.
fn saved_user_image(saved: &plx_plex::plex::session::Session, drawn_on: &str, id: &str, path: &str, w: i64, h: i64) -> Option<String> {
    let user = saved.cached_profile(id)?;
    let base = super::client::normalize_base(&saved_base(&user.server));
    Some(if user.server.machine_id == drawn_on {
        super::client::image_path(&base, path, w, h)
    } else {
        super::client::sized(format!("{base}{path}"), w, h)
    })
}

/// A picture's bytes at its own address (a TMDB poster, or the avatar of a user on another server,
/// [`saved_user_image`]), fetched like the server's artwork (no time limit while it arrives, no
/// larger than the disk cache keeps) and without a credential.
fn fetch_address(url: &str) -> plx_plex::plex::ArtFetch {
    use plx_net::net;
    use plx_plex::plex::ArtFetch;
    match net::request_evidence(url, &[], "GET", None, net::BULK, false, Some(plx_os::imgcache::MAX_FILE), None) {
        Ok(r) if (200..300).contains(&r.status) => ArtFetch::Bytes(r.body),
        Ok(r) => ArtFetch::Status(r.status.into()),
        Err(f) if f.too_large() => ArtFetch::TooLarge,
        Err(_) => ArtFetch::NoResponse,
    }
}

/// [`saved_base`] for any saved record: its [`BASE_KEY`] in `ext`, else `origin`'s base.
pub fn base_of(ext: &plx_plex::plex::session::OpaqueExtensions, origin: &Origin) -> String {
    match ext.0.get(BASE_KEY).and_then(|v| v.as_str()) {
        Some(base) if !base.is_empty() => base.to_string(),
        _ => origin.base(),
    }
}

/// How the next sign-in reaches its user: Quick Connect, or a username and password.
#[derive(Clone, PartialEq, Eq)]
pub enum SignInMethod {
    QuickConnect,
    Password { username: String, password: String },
}

impl std::fmt::Debug for SignInMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the password, and not the username either: both are the person's.
        match self {
            Self::QuickConnect => f.write_str("QuickConnect"),
            Self::Password { .. } => f.write_str("Password"),
        }
    }
}

/// What the sign-in form asked for: the server it typed (empty means find one on the network) and
/// how to sign in to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInRequest {
    pub server: String,
    pub method: SignInMethod,
}

/// The form's request, waiting for the sign-in it starts to take it. Held here rather than in the
/// session's work description because that description is serialized, and a password must never be.
static REQUEST: Mutex<Option<SignInRequest>> = Mutex::new(None);

/// Hand the next sign-in what the form asked for. It is taken once ([`take_sign_in_request`]).
pub fn request_sign_in(request: SignInRequest) {
    *REQUEST.lock().unwrap_or_else(|p| p.into_inner()) = Some(request);
}

/// The form's request, if one is waiting; the sign-in that takes it is the only one that sees it.
pub fn take_sign_in_request() -> Option<SignInRequest> {
    REQUEST.lock().unwrap_or_else(|p| p.into_inner()).take()
}

/// The server the last sign-in found or was given, as a person would type it, for the form to
/// start from.
static SERVER_HINT: Mutex<String> = Mutex::new(String::new());

pub fn set_server_hint(address: &str) {
    *SERVER_HINT.lock().unwrap_or_else(|p| p.into_inner()) = address.to_string();
}

pub fn server_hint() -> String {
    SERVER_HINT.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// A base URL as a person types it, and as [`super::client::normalize_base`] reads it back:
/// `http://192.168.1.20:8096` is `192.168.1.20:8096`, and `https://media.example:443/jellyfin` is
/// `https://media.example/jellyfin`. An `https` address keeps its scheme, since without one an
/// address is read as plain `http`; a plain `http` address keeps its port, since without one it is
/// read as Jellyfin's 8096.
pub fn display_address(base: &str) -> String {
    match base.split_once("://") {
        Some(("http", rest)) => rest.to_string(),
        Some(("https", rest)) => {
            let (authority, path) = rest.find('/').map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
            format!("https://{}{path}", authority.strip_suffix(":443").unwrap_or(authority))
        }
        _ => base.to_string(),
    }
}

/// Shelf keys: [`translate::SHELF_KEY_PREFIX`] then `deck`, `resume`, `nextup`, `favorites`,
/// `favorites/titles`, `playlists`, `collections/{id}` (a collection's members), or the per-library
/// `latest/{section}`, `resume/{section}`, `nextup/{section}` and `favorites/{section}`;
/// or an item's own children key (`/jf/items/{id}/children`).
#[derive(Debug, PartialEq, Eq)]
pub enum HubKey<'a> {
    /// Continue Watching: Resume, then Next Up.
    Deck,
    Resume,
    NextUp,
    /// The favourite episodes (Home's row).
    Favorites,
    /// The favourite movies, videos, shows and collections (the Favorites tab).
    FavoriteTitles,
    Playlists,
    ResumeIn(i64),
    NextUpIn(i64),
    FavoritesIn(i64),
    Latest(i64),
    /// A favourite collection's members (Home's row).
    Collection(&'a str),
    Children(&'a str),
}

pub fn hub_key(key: &str) -> Option<HubKey<'_>> {
    let key = key.split('?').next().unwrap_or(key);
    if let Some(rest) = key.strip_prefix(translate::ITEM_KEY_PREFIX) {
        return rest.strip_suffix("/children").map(HubKey::Children);
    }
    let shelf = key.strip_prefix(translate::SHELF_KEY_PREFIX)?;
    match shelf.trim_end_matches('/').split('/').collect::<Vec<_>>()[..] {
        ["deck"] => Some(HubKey::Deck),
        ["resume"] => Some(HubKey::Resume),
        ["nextup"] => Some(HubKey::NextUp),
        ["favorites"] => Some(HubKey::Favorites),
        ["playlists"] => Some(HubKey::Playlists),
        ["resume", k] => k.parse().ok().map(HubKey::ResumeIn),
        ["nextup", k] => k.parse().ok().map(HubKey::NextUpIn),
        ["favorites", "titles"] => Some(HubKey::FavoriteTitles),
        ["favorites", k] => k.parse().ok().map(HubKey::FavoritesIn),
        ["latest", k] => k.parse().ok().map(HubKey::Latest),
        ["collections", id] => Some(HubKey::Collection(id)),
        _ => None,
    }
}

/// A Plex sort value (`titleSort`, `addedAt:desc`, ...) as a Jellyfin sort and direction. An
/// empty or unknown sort is by name, ascending.
pub fn sort_of(sort: &str) -> (SortBy, bool) {
    // A compound key (Show order) carries its direction on its first term:
    // `show.titleSort:desc,season.index,episode.index`.
    let first = sort.split(',').next().unwrap_or(sort);
    let (field, desc) = match first.split_once(':') {
        Some((f, d)) => (f, d == "desc"),
        None => (first, false),
    };
    let by = match field {
        "addedAt" => SortBy::DateCreated,
        "originallyAvailableAt" | "year" => SortBy::PremiereDate,
        "rating" => SortBy::CriticRating,
        "audienceRating" | "userRating" => SortBy::CommunityRating,
        "duration" => SortBy::Runtime,
        "lastViewedAt" => SortBy::DatePlayed,
        "viewCount" => SortBy::PlayCount,
        "random" => SortBy::Random,
        "show.titleSort" => SortBy::Show,
        _ => SortBy::Title,
    };
    (by, desc)
}

/// The sort menu of a listing of `item_types` ([`grid_types`]), in Plex's keys so the menu names
/// each one in the viewer's language. A Plex server sends it with the first page
/// (`Meta.Type[].Sort`); the app adds Plays itself. No Random: the server shuffles again for every
/// page, so a grid sorted so would repeat some titles and skip others.
fn sort_menu(item_types: &str) -> Meta {
    let keys: &[(&str, &str)] = match item_types {
        "Season" => &[(SHOW_ORDER_SEASONS, "asc"), ("addedAt", "desc"), ("lastViewedAt", "desc")],
        "Episode" => &[
            (SHOW_ORDER_EPISODES, "asc"), ("titleSort", "asc"), ("originallyAvailableAt", "desc"), ("addedAt", "desc"),
            ("audienceRating", "desc"), ("lastViewedAt", "desc"), ("duration", "asc"),
        ],
        "BoxSet" => &[("titleSort", "asc"), ("addedAt", "desc")],
        "Series" => &[
            ("titleSort", "asc"), ("addedAt", "desc"), ("originallyAvailableAt", "desc"), ("audienceRating", "desc"),
            ("lastViewedAt", "desc"),
        ],
        _ => &[
            ("titleSort", "asc"), ("addedAt", "desc"), ("originallyAvailableAt", "desc"), ("audienceRating", "desc"),
            ("duration", "asc"), ("lastViewedAt", "desc"),
        ],
    };
    let sort = keys
        .iter()
        .map(|&(key, direction)| SortOption {
            key: key.into(),
            default_direction: direction.into(),
            ..Default::default()
        })
        .collect();
    Meta { types: vec![MetaType { active: 1, sort }] }
}

/// Plex's show order for a season and an episode listing ([`SortBy::Show`]).
const SHOW_ORDER_SEASONS: &str = "show.titleSort,index";
const SHOW_ORDER_EPISODES: &str = "show.titleSort,season.index,episode.index";

/// The Jellyfin item types a library's grid lists: the library's own ([`MOVIE_TYPES`], `Series`), or the
/// listing its TYPE menu chose by Plex `type=` number (3 seasons, 4 episodes, 18 collections).
fn grid_types(kind: &str, plex_type: Option<&str>) -> &'static str {
    match (plex_type, kind) {
        (Some("3"), _) => "Season",
        (Some("4"), _) => "Episode",
        (Some("18"), _) => "BoxSet",
        (_, "show") => "Series",
        _ => MOVIE_TYPES,
    }
}

/// The listing Plex's `filters` ask of a `kind` library, in its title order: seasons and episodes by
/// their show, the rest by name. The A-Z rail offers itself over that order alone.
fn title_listing<'a>(kind: &str, filters: &'a [(String, String)]) -> LibraryPage<'a> {
    let filter = |key: &str| filters.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    let item_types = grid_types(kind, filter("type"));
    LibraryPage {
        item_types,
        sort_by: if matches!(item_types, "Season" | "Episode") { SortBy::Show } else { SortBy::Title },
        descending: false,
        unwatched_only: [filter("unwatched"), filter("unwatchedLeaves")].contains(&Some("1")),
        genre_id: filter("genre"),
        start: 0,
        size: 0,
    }
}

impl Backend for Shared {
    /// What the server calls itself (Dashboard → General → Server name).
    fn friendly_name(&self) -> Option<String> {
        let c = self.0.client()?;
        let name = self.0.known_name(c.base()).or_else(|| {
            let name = c.probe().ok()?.server_name;
            self.0.remember_name(c.base(), &name);
            Some(name)
        })?;
        Some(name).filter(|n| !n.is_empty())
    }
    fn signed_in_user(&self) -> Option<(String, String)> {
        let c = self.0.installed()?;
        let s = c.shown_user()?;
        let avatar = s.avatar_tag.as_deref().map(|t| paths::user_image(&s.user_id, t)).unwrap_or_default();
        Some((s.user_name, avatar)).filter(|(name, _)| !name.is_empty())
    }
    fn signed_in_generation(&self) -> u32 {
        self.0.generation.load(Ordering::Acquire)
    }
    fn machine_identity(&self) -> Option<String> {
        Some(self.0.client()?.session()?.server_id.clone())
    }

    // ---- libraries and shelves ----
    fn sections(&self) -> Option<MediaContainer> {
        // Home lists them too, at the same moment: one listing answers both.
        self.0.client()?.libraries_recent(super::client::FRESH)
    }
    fn home_hubs(&self, _count: i64) -> Option<MediaContainer> {
        self.0.client()?.home_hubs()
    }
    fn home_hubs_page(&self, count: i64, req: PageReq) -> Option<MediaContainer> {
        // Every home shelf comes in the first page; there is no second.
        if req.start > 0 {
            return Some(MediaContainer::default());
        }
        self.home_hubs(count)
    }
    fn library_hubs(&self, section_key: i64, count: i64) -> Option<MediaContainer> {
        let c = self.0.client()?;
        let library = c.library(section_key)?;
        let kind = library.kind.as_str();
        let size = if count > 0 { count } else { HOME_SHELF_SIZE };
        let shows = kind == "show";
        let films = kind == "movie" && !library.is_other_videos();
        // Every shelf asked for at once, in the order Jellyfin's own clients show them: Continue
        // Watching, Next Up (shows), Recently Added, the suggestion rows (films), Favorites.
        let (resume, next_up, latest, suggested, favorites) = std::thread::scope(|s| {
            let resume = beside(s, "jf-hub", || c.continue_watching_in(section_key, 0, size));
            let next_up = beside(s, "jf-hub", || shows.then(|| c.next_up_in(section_key, 0, size)).flatten());
            let latest = beside(s, "jf-hub", || c.latest(section_key, size));
            let suggested = beside(s, "jf-hub", || films.then(|| c.recommendations(section_key, size)).flatten());
            // The last one asked on this thread, while the others are out.
            let favorites = c.favorites_in(section_key, 0, size);
            (resume.finish(), next_up.finish(), latest.finish(), suggested.finish(), favorites)
        });
        // A library none of whose requests answered is not one with nothing in it; and once a page has been
        // read whole, one that loses a shelf is a failure, which keeps what the page shows.
        let any = resume.is_some() || latest.is_some() || favorites.is_some() || next_up.is_some() || suggested.is_some();
        let whole = resume.is_some() && latest.is_some() && favorites.is_some() && (!shows || next_up.is_some()) && (!films || suggested.is_some());
        if !any || !c.settled(&format!("library/{section_key}"), whole) {
            return None;
        }
        let shelf = |id: &str, title: &str, key: &str, items: Option<MediaContainer>| {
            items.map(|items| translate::hub(&format!("{kind}.{id}.{section_key}"), title, &translate::shelf_key(format_args!("{key}/{section_key}")), items))
        };
        let mut out: Vec<Hub> = [
            shelf("inprogress", msg::browse_home_continue_watching(), "resume", resume),
            shelf("jf.nextup", msg::browse_jf_next_up(), "nextup", next_up),
            shelf("recentlyadded", msg::browse_library_hub_recently_added(), "latest", latest),
        ]
        .into_iter()
        .flatten()
        .collect();
        out.extend(suggested.unwrap_or_default());
        out.extend(shelf("jf.favorites", msg::browse_jf_favorites(), "favorites", favorites));
        Some(hubs(out))
    }
    fn library_hubs_page(&self, section_key: i64, count: i64, req: PageReq) -> Option<MediaContainer> {
        if req.start > 0 {
            return Some(MediaContainer::default());
        }
        self.library_hubs(section_key, count)
    }
    fn hub_items_paged(&self, key: &str, start: i64, size: i64) -> Option<MediaContainer> {
        let c = self.0.client()?;
        match hub_key(key)? {
            HubKey::Resume => c.continue_watching(start, size),
            HubKey::Deck => self.continue_watching_page(start, size),
            HubKey::NextUp => c.next_up(start, size),
            HubKey::Favorites => c.favorites(start, size),
            HubKey::FavoriteTitles => c.favorite_titles(start, size),
            HubKey::Playlists => c.playlist_shelf(start, size),
            HubKey::ResumeIn(k) => c.continue_watching_in(k, start, size),
            HubKey::NextUpIn(k) => c.next_up_in(k, start, size),
            HubKey::FavoritesIn(k) => c.favorites_in(k, start, size),
            HubKey::Latest(k) => c.latest_page(k, start, size),
            HubKey::Collection(id) => c.collection_page(id, start, size),
            HubKey::Children(id) => c.children_of(id, start, size),
        }
    }
    fn continue_watching(&self, count: i64) -> Option<MediaContainer> {
        let deck = self.continue_watching_page(0, count)?;
        Some(hubs(vec![translate::hub("home.continue", msg::browse_home_continue_watching(), &translate::shelf_key("deck"), deck)]))
    }
    fn continue_watching_page(&self, start: i64, size: i64) -> Option<MediaContainer> {
        // Plex's deck is in-progress items followed by the next episode of each show being
        // watched; Jellyfin keeps those as Resume and Next Up. Both are short lists, so the deck is
        // their union ([`JfClient::deck`]), cut to the window.
        self.0.client()?.deck(start, size)
    }
    /// The live-update feed: the server's WebSocket ([`live`]).
    fn notifications(&self, off: &plx_base::task::OffFrame, cancel: &AtomicBool, on: &mut dyn FnMut(Notification))
        -> NotifyEnd {
        match self.0.client().and_then(|c| c.socket_target()) {
            // Listed as a remote-control target once the socket that carries the commands is open.
            // What the server says changed is not what a read of the last seconds says.
            Some(target) => live::open(off, &target, cancel, &mut |n| {
                if let Some(c) = self.0.client() {
                    c.heard(&n);
                }
                on(n)
            }, &|| {
                if let Some(c) = self.0.client() {
                    c.report_capabilities();
                }
            }),
            None => NotifyEnd::Refused { status: 0 },
        }
    }
    fn search_subtitles(&self, rating_key: &str, language: &str) -> Option<MediaContainer> {
        self.0.client()?.subtitle_candidates(rating_key, language)
    }
    fn add_subtitle(&self, rating_key: &str, candidate_key: &str) -> bool {
        self.0.client().is_some_and(|c| c.download_subtitle(rating_key, candidate_key))
    }
    fn remove_from_continue_watching(&self, rating_key: &str) -> bool {
        let Some(c) = self.0.client() else { return false };
        // One light read for the one thing it needs: whether the item is an episode, which Next
        // Up would bring back.
        c.leave_continue_watching(rating_key)
    }
    fn section_items_query(&self, q: &SectionQuery<'_>) -> Option<MediaContainer> {
        let c = self.0.client()?;
        let kind = c.library_kind(q.section_key).unwrap_or_default();
        let (sort_by, descending) = sort_of(q.sort);
        let asked = LibraryPage { sort_by, descending, start: q.start, size: q.size, ..title_listing(&kind, q.filters) };
        let mut page = c.library_items(q.section_key, &asked)?;
        if q.include_meta {
            page.meta = Some(sort_menu(asked.item_types));
        }
        Some(page)
    }
    fn section_directory(&self, section_key: i64, directory: &str, filters: &[(String, String)]) -> Option<MediaContainer> {
        let c = self.0.client()?;
        let kind = c.library_kind(section_key).unwrap_or_default();
        let listing = title_listing(&kind, filters);
        match directory {
            "genre" => c.library_genres(section_key, listing.item_types),
            "firstCharacter" => c.library_letters(section_key, &listing),
            _ => None,
        }
    }
    /// The A-Z rail bands a listing by counting the items at or past each edge (`rating>>=9.49`,
    /// `addedAt>=<epoch>`); Jellyfin's item query has no such range filters for most of the fields
    /// the sort menu offers. A server that cannot count is what `Ignored` says, so the listing gets
    /// no rail and the read is not asked again. The idle screen saver, which asks too, then counts
    /// through a one-row listing.
    fn section_total(&self, _section_key: i64, _terms: &[(String, String)]) -> Option<SectionTotal> {
        Some(SectionTotal::Ignored)
    }
    /// Never reached after [`Self::section_total`]'s answer; nothing to band either way.
    fn section_oldest(&self, _section_key: i64, _terms: &[(String, String)], _field: &str) -> Option<Oldest> {
        Some(Oldest::Nothing)
    }
    fn search(&self, query: &str, limit: i64, _section_id: i64) -> Option<MediaContainer> {
        let c = self.0.client()?;
        let kinds = [
            ("movie", msg::browse_kind_movies(), MOVIE_TYPES),
            ("show", msg::browse_kind_shows(), "Series"),
            ("episode", msg::browse_kind_episodes(), "Episode"),
        ];
        // Every kind, and the people, asked for at once.
        let (found, people) = std::thread::scope(|s| {
            let asked: Vec<_> = kinds.iter().map(|&(_, _, types)| beside(s, "jf-search", || c.search(query, types, 0, limit))).collect();
            let people = c.people_hub(query, limit);
            (asked.into_iter().map(|b| b.finish()).collect::<Vec<_>>(), people)
        });
        let mut out: Vec<Hub> = kinds.iter().zip(found)
            .filter_map(|(&(id, title, _), items)| Some(translate::hub(id, title, "", items?)))
            .collect();
        out.extend(people);
        Some(hubs(out))
    }
    fn search_typed(&self, query: &str, kind: SearchKind, req: PageReq) -> Option<MediaContainer> {
        let types = match kind {
            SearchKind::Movies => MOVIE_TYPES,
            SearchKind::Tv => "Series,Episode",
            SearchKind::People => return self.0.client()?.search_people(query, req.start as i64, req.size as i64),
        };
        let mut c = self.0.client()?.search(query, types, req.start as i64, req.size as i64)?;
        c.search_result = std::mem::take(&mut c.metadata)
            .into_iter()
            .map(|m| SearchResult { metadata: Some(m), directory: None })
            .collect();
        Some(c)
    }

    // ---- items ----
    /// A Jellyfin item id is a GUID: the rating keys this backend hands out are its 32 hex
    /// digits, lowercase, without dashes, and a launcher may spell it either way.
    fn item_key(&self, raw: &str) -> Option<String> {
        launch_item_key(raw)
    }
    fn metadata(&self, rating_key: &str) -> Option<Metadata> {
        let c = self.0.client()?;
        let mut m = c.metadata(rating_key)?;
        c.note_theme(&mut m);
        // Which versions the server will convert, so their plain-text subtitles come as files.
        let caps = plx_os::devcaps::caps();
        let audio_ok = dp_audio(&caps);
        let dev = copy_device(&caps, &audio_ok);
        translate::key_extracted_subtitles(&mut m, |md| transcode::plays_as_is(md, &dev));
        Some(m)
    }
    fn metadata_many(&self, rating_keys: &[&str]) -> Option<MediaContainer> {
        self.0.client()?.items_by_id(rating_keys)
    }
    fn children_paged(&self, rating_key: &str, start: i64, size: i64) -> Option<MediaContainer> {
        self.0.client()?.children_of(rating_key, start, size)
    }
    fn extras(&self, rating_key: &str) -> Option<MediaContainer> {
        self.0.client()?.extras(rating_key)
    }
    fn related(&self, rating_key: &str) -> Option<MediaContainer> {
        // Either is shown without the other; only when neither answers is there no answer.
        let c = self.0.client()?;
        let (similar, collection) = both(|| c.similar(rating_key, HOME_SHELF_SIZE), || c.collection_hub(rating_key));
        let similar = similar.map(|items| translate::hub("similar", msg::browse_jf_more_like_this(), "", items));
        let found: Vec<Hub> = collection.into_iter().chain(similar).collect();
        (!found.is_empty()).then(|| hubs(found))
    }
    fn favorite_mark(&self, rating_key: &str) -> Option<bool> {
        Some(self.0.installed().is_some_and(|c| favorites::state(c.user_id(), rating_key)))
    }
    fn set_favorite_mark(&self, rating_key: &str, favourite: bool) {
        let Some(c) = self.0.installed() else { return };
        let shared = self.0.clone();
        favorites::set(c.user_id(), rating_key, favourite, move |rk, fav| shared.client().is_some_and(|c| c.set_favorite(rk, fav)));
    }
    fn take_favorite_landed(&self) -> bool {
        favorites::take_landed()
    }
    fn playlists(&self) -> Option<&'static dyn plx_plex::plex::Playlists> {
        static STORE: OnceLock<playlists::Store<Shared>> = OnceLock::new();
        Some(STORE.get_or_init(|| playlists::Store::new(Shared(self.0.clone()))))
    }
    fn take_remote_keys(&self) -> Vec<String> {
        super::remote::take_keys()
    }
    fn allow_remote_control(&self, allowed: bool) {
        super::remote::allow(allowed);
    }
    fn end_session(&self) {
        // The installed client, never `client()`: a sign-out has no use for a resume or a proof
        // round trip. One that is not the seated user's (a switch whose client is not made yet)
        // or has no live grant is left alone, and says so. The request goes from a thread of its
        // own (a frame makes none, and a server that does not answer must not hold the
        // sign-out), so the grant is asked here, before the sign-out revokes it.
        let seated = plx_plex::plex::session::peek();
        let ours = self.0.installed().filter(|c| c.session().is_some_and(|s| s.token == seated.pms_token()));
        let Some(c) = ours.filter(|c| c.may_log_out()) else {
            plx_base::eventlog::log("jellyfin: the session was not ended on the server (no client for the seated user, or no grant)");
            return;
        };
        let spawned = plx_base::task::spawn_small("jellyfin-log-out", move || {
            plx_base::eventlog::log(if c.log_out() { "jellyfin: session ended on the server" } else { "jellyfin: the server did not end the session" });
        });
        if !spawned {
            plx_base::eventlog::log("jellyfin: the session was not ended on the server (no thread)");
        }
    }
    fn scrobble(&self, rating_key: &str) -> bool {
        favorites::moving(self.0.client().is_some_and(|c| c.mark_played(rating_key)))
    }
    fn unscrobble(&self, rating_key: &str) -> bool {
        favorites::moving(self.0.client().is_some_and(|c| c.mark_unplayed(rating_key)))
    }
    fn media_deletion_allowed(&self) -> Option<Option<bool>> {
        // Always this backend's answer: `GET /` is a Plex server's description, which Jellyfin
        // answers with a redirect to its web page. No signed-in user may not delete; a server that
        // does not answer leaves what was known.
        Some(self.0.client().map_or(Some(false), |c| c.may_delete_media()))
    }
    fn delete_item(&self, rating_key: &str, admitted: &mut dyn FnMut() -> bool) -> Option<DeleteResult> {
        let Some(c) = self.0.client() else { return Some(DeleteResult::Unavailable) };
        let answer = c.delete_media(rating_key, admitted);
        favorites::moved(); // a delete that went unanswered may still have been done
        Some(answer)
    }

    // ---- artwork, subtitles, playback ----
    fn image_transcode_path(&self, src_path: &str, w: i64, h: i64, _png: bool) -> String {
        // A TMDB poster (a Filmography title the library does not hold) comes from TMDB itself.
        if let Some(url) = super::tmdb::sized_poster(src_path, w) {
            return url;
        }
        // Against the server the poster pipeline draws a path on, the registry's current one: a
        // switch moves it before the saved record and the client catch up.
        let saved_user = |id| {
            let saved = plx_plex::plex::session::peek();
            let current = plx_plex::plex::client_opt().map(|c| c.machine_id()).filter(|m| !m.is_empty());
            saved_user_image(&saved, current.unwrap_or(&saved.server.machine_id), id, src_path, w, h)
        };
        if let Some(url) = paths::user_image_id(src_path).and_then(saved_user) {
            return url;
        }
        // Asked by the poster pipeline while it draws. An image path is the server's address and
        // the image's, so before a client is made it comes from the saved sign-in alone: making
        // the client resumes the sign-in, a request that, with the server not answering, held the
        // frame until the frame guard ended the app.
        if let Some(c) = self.0.installed() {
            return c.image_path(src_path, w, h);
        }
        let saved = plx_plex::plex::session::peek();
        if saved.pms_token().is_empty() {
            return String::new();
        }
        super::client::image_path(&super::client::normalize_base(&saved_base(&saved.server)), src_path, w, h)
    }
    fn art_outlives_grant(&self, path: &str) -> bool {
        // Nor does a picture at its own address (a TMDB poster, another server's avatar).
        paths::is_user_image(path) || paths::is_url(path)
    }
    fn fetch_art(&self, path: &str) -> Option<plx_plex::plex::ArtFetch> {
        paths::is_url(path).then(|| fetch_address(path))
    }
    fn sidecar_subtitle_detailed(&self, key: &str, _codec: &str) -> Result<Vec<u8>, String> {
        self.0.client().ok_or_else(|| "not signed in".to_string())?.get_bytes(key)
    }
    fn theme_bytes(&self, path: &str) -> Result<Vec<u8>, String> {
        self.0.client().ok_or_else(|| "not signed in".to_string())?.theme_bytes(path)
    }
    fn mde_decision(&self, rating_key: &str, media_index: usize, _session: &str, audio: i64, subtitle: i64,
        caps: &plx_os::devcaps::Caps, forced: bool)
        -> Option<MediaContainer> {
        // The server decides, from a profile of this device (`playback_info`): it knows the
        // Dashboard's bitrate limits and which subtitles it must burn in, and it may refuse the item.
        // Forced direct play (the viewer's setting) and a server that gives no verdict keep the
        // original file.
        let c = self.0.client()?;
        let mut m = c.metadata_playing(rating_key)?;
        // The version asked for, by its position in the item's versions (the server's order).
        let chosen = m.media.get_mut(media_index)?;
        chosen.selected = true;
        let source = source_of(chosen);
        let profile = playback_info::device_profile(&this_device(caps));
        let (asked, encoders) = if forced {
            (None, Encoders::ALL)
        } else {
            // The policy is asked for beside the verdict, since neither needs the other.
            super::client::both(
                || Some(c.playback_info(rating_key, source.as_deref(), translate::stream_index(audio), Some(translate::subtitle_index(subtitle)), &profile)),
                || c.encoders(),
            )
        };
        self.0.remember_verdict(None);
        let verdict = match asked {
            None => None,
            Some(Outcome::Verdict(v)) => {
                self.0.remember_verdict(source.map(|source| ((rating_key.to_owned(), source), v.clone())));
                let v = v.under(encoders);
                plx_base::eventlog::log(&format!(
                    "jellyfin: verdict direct_play={} video_encode={} audio_encode={} reasons={}",
                    v.direct_play, v.video_encode, v.audio_encode, v.reasons.join(",")
                ));
                Some(v)
            }
            Some(Outcome::Refused(code)) => return Some(transcode::playback_refusal(&code)),
            Some(Outcome::NoVerdict(status)) => {
                let why = status.map_or("no answer".into(), |s| format!("HTTP {s}"));
                plx_base::eventlog::log(&format!("jellyfin: no verdict ({why}), the file plays as it is"));
                None
            }
        };
        let direct = verdict.as_ref().is_none_or(|v| v.direct_play);
        for part in m.media.iter_mut().flat_map(|md| md.part.iter_mut()) {
            part.decision = if direct { "directplay" } else { "transcode" }.into();
            for st in part.stream.iter_mut().filter(|st| st.stream_type == 1 || st.stream_type == 2) {
                let encode = match (&verdict, st.stream_type) {
                    (Some(v), 1) => v.video_encode,
                    (Some(v), _) => v.audio_encode,
                    _ => false,
                };
                st.decision = if encode { "transcode" } else { "copy" }.into();
            }
        }
        Some(MediaContainer { size: 1, total_size: 1, metadata: vec![m], ..Default::default() })
    }
    fn live_tv_dvrs(&self) -> (Option<i32>, Option<Vec<plx_plex::plex::Dvr>>) {
        let Some(channels) = self.0.client().and_then(|c| c.live_channels()) else { return (None, None) };
        (Some(200), Some(if channels.is_empty() { Vec::new() } else { vec![livetv::source()] }))
    }
    fn epg_channels(&self, epg: &str) -> (Option<i32>, Option<Vec<plx_plex::plex::EpgChannel>>) {
        let Some(channels) = self.0.live_channels_of(epg) else { return (None, None) };
        (Some(200), Some(channels.iter().filter_map(livetv::channel_of).collect()))
    }
    fn epg_guide(&self, epg: &str, now: i64, until: i64) -> Option<Vec<Metadata>> {
        let channels = self.0.live_channels_of(epg)?;
        let until = until.max(plx_plex::plex::livetv::window_end(now));
        // A server that cannot answer the guide still says what is on now, as the lineup carries it.
        match self.0.client().and_then(|c| c.live_programs(now, until)) {
            Some(programs) => Some(livetv::programs_of(&programs, &channels)),
            None => Some(channels.iter().filter_map(livetv::airing_of).collect()),
        }
    }
    fn tune(&self, _off: &plx_base::task::OffFrame, _dvr: &str, channel: &str, playback: &str) -> plx_plex::plex::livetv::TuneOutcome {
        use plx_plex::plex::livetv::TuneOutcome;
        let Some(c) = self.0.client() else { return TuneOutcome::Failed { status: None } };
        let profile = livetv::live_profile();
        match c.tune_channel(channel, playback, &profile) {
            Some(session) => TuneOutcome::Tuned { session, status: 200 },
            None => TuneOutcome::Failed { status: None },
        }
    }
    fn live_part(&self, _off: &plx_base::task::OffFrame, session: &plx_plex::plex::livetv::LiveSession, _playback: &str) -> Option<plx_plex::plex::livetv::LivePlay> {
        self.0.client()?.live_play(&session.key)
    }
    fn live_timeline(&self, session: &plx_plex::plex::livetv::LiveSession, state: plx_plex::plex::TimelineState, _watched_ms: i64, playback: &str) -> bool {
        // Jellyfin keeps no live position: only the end of the play is news, and it frees the tuner.
        state != plx_plex::plex::TimelineState::Stopped
            || self.0.client().is_some_and(|c| c.close_live_stream(&session.key, playback))
    }
    fn direct_play_url(&self, part_key: &str, session: &str) -> Option<StreamUrl> {
        let c = self.0.client()?;
        let session = (!session.is_empty()).then_some(session);
        Some(StreamUrl::parse(&c.direct_play_url(part_key, session)))
    }
    fn transcode_decision(&self, spec: &TranscodeSpec<'_>) -> Option<MediaContainer> {
        if matches!(spec.source, plx_plex::plex::TranscodeSource::Live(_)) {
            return Some(transcode::live_refusal());
        }
        if transcode::is_hls(spec) {
            return Some(transcode::hls_refusal());
        }
        self.0.transcode_plan(spec, JfClient::encoders).map(|(_, p)| p.decision)
    }
    fn conversion_keeps_file_time(&self) -> bool {
        playback_info::COPY_TIMESTAMPS
    }
    fn conversion_carries_subtitles(&self) -> bool {
        true
    }
    /// SyncPlay keeps a group's members in step on the server.
    fn runs_watch_party(&self) -> bool {
        true
    }
    fn video_transcoding_off(&self) -> bool {
        self.0.installed().and_then(|c| c.known_encoders()).is_some_and(|may| !may.video)
    }
    fn refresh_video_transcoding(&self) {
        if let Some(c) = self.0.client() {
            c.encoders();
        }
    }
    fn transcode_start_url(&self, spec: &TranscodeSpec<'_>) -> Option<StreamUrl> {
        let (c, p) = self.0.transcode_plan(spec, |c| c.known_encoders().unwrap_or(Encoders::ALL))?;
        let url = match &p.server_url {
            Some(server) => c.server_transcode_url(server, spec.session, p.start_ticks),
            None => c.transcode_url(&p.request(transcode::library_item(spec)?, spec.session)),
        };
        Some(StreamUrl::parse(&url))
    }
    fn transcode_stop(&self, session: &str) -> bool {
        self.0.client().is_some_and(|c| c.stop_transcode(session))
    }
    fn transcode_session_present(&self, _session: &str) -> Option<bool> {
        // Jellyfin ends an encoder when its stop request is answered.
        Some(false)
    }
    fn transcode_resource_reconciled(&self, _session: &str) -> Option<bool> {
        Some(true)
    }
    fn person_profile(&self, person_id: &str) -> Option<plx_plex::plex::discover::PersonProfile> {
        self.0.client()?.person_profile(person_id)
    }
    fn person_credits(&self, person_id: &str) -> Option<Vec<plx_plex::plex::discover::CreditGroup>> {
        self.0.client()?.person_credits(person_id)
    }
    fn person_media(&self, person_id: &str) -> Option<MediaContainer> {
        self.0.client()?.person_media(person_id)
    }
    fn trickplay(&self, rating_key: &str, part_id: i64) -> Option<Trickplay> {
        self.0.client()?.trickplay(rating_key, part_id)
    }
    fn trickplay_sheet(&self, rating_key: &str, part_id: i64, info: &Trickplay, sheet: u32) -> Option<Vec<u8>> {
        self.0.client()?.trickplay_sheet(rating_key, part_id, info, sheet)
    }
    fn play_queue(&self, rating_key: &str, continuous: bool) -> Option<MediaContainer> {
        self.0.client()?.play_queue(rating_key, continuous)
    }
    fn play_queue_window(&self, id: &str, _center: i64) -> Option<MediaContainer> {
        self.0.client()?.play_queue_window(id)
    }
    fn timeline(&self, r: &TimelineReport<'_>) -> bool {
        let Some(c) = self.0.client() else { return false };
        c.report(&PlaybackReport {
            item_id: r.rating_key,
            play_session_id: r.session,
            state: match r.state {
                TimelineState::Playing => PlayState::Playing,
                TimelineState::Paused => PlayState::Paused,
                TimelineState::Stopped => PlayState::Stopped,
            },
            position_ms: r.time_ms,
            audio_index: translate::stream_index(r.audio_stream_id),
            subtitle_index: Some(translate::subtitle_index(r.subtitle_stream_id)),
        })
    }

    // The signed-in Jellyfin user's own settings stand in for the plex.tv profile's.
    fn audio_preferences(&self) -> Result<AudioPreferences, PreferenceError> {
        let c = self.0.client().ok_or(PreferenceError::Unavailable)?;
        c.language_preferences().map(|cfg| translate::audio_preferences(&cfg))
    }
    fn save_audio_preferences(&self, previous: &AudioPreferences, next: &AudioPreferences)
        -> Result<AudioPreferences, PreferenceError> {
        let c = self.0.client().ok_or(PreferenceError::Unavailable)?;
        let update = translate::language_update(previous, next);
        let saved = if update.is_empty() { c.language_preferences()? } else { c.save_language_preferences(&update)? };
        Ok(translate::audio_preferences(&saved))
    }
    // Jellyfin has no paid tier: the segments it serves are every viewer's.
    fn marker_access(&self) -> Result<MarkerAccess, PreferenceError> {
        Ok(MarkerAccess { intro: true, credits: true })
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::jellyfin::client::deck_of;

    /// The device name carries the probed model, so two televisions on one server read apart; an
    /// unread model leaves the plain name.
    #[test]
    fn device_name_names_the_probed_model() {
        assert_eq!(device_name("OLED55C1"), "LG TV (OLED55C1)");
        assert_eq!(device_name("  49SM9000PLA  "), "LG TV (49SM9000PLA)");
        assert_eq!(device_name(""), "LG TV");
        assert_eq!(device_name("  "), "LG TV");
    }

    /// The profile states the table's own ceilings for the codecs the set decodes, except a DTS row that holds the core: the app is
    /// fed the core of any DTS-HD, so the server may send every DTS width (#1537).
    #[test]
    fn the_profile_bounds_follow_the_table_and_widen_dts_to_its_core() {
        let caps = plx_os::devcaps::Caps {
            audio: "ac3,dts,opus,pcm".into(),
            audio_channels: [("dts".into(), 6), ("flac".into(), 2), ("opus".into(), 2), ("pcm".into(), 2)].into(),
            ..plx_os::devcaps::Caps::assumed()
        };
        assert_eq!(this_device(&caps).audio_channels, [("dts", 8), ("opus", 2)], "flac is not decoded, and Jellyfin has no `pcm`: no bound");
    }

    /// Skip markers are not behind a subscription here: Plex asks plex.tv, Jellyfin grants both.
    #[test]
    fn every_viewer_may_skip_intros_and_credits() {
        let access = Shared(Arc::new(JfBackend::default())).marker_access();
        assert_eq!(access, Ok(MarkerAccess { intro: true, credits: true }));
    }

    /// The server's description (`GET /`) is Plex's: a Jellyfin server answers whether its user
    /// may delete media instead, and with no signed-in user, no.
    #[test]
    fn the_deletion_permission_is_answered_without_asking_the_plex_root() {
        assert_eq!(Shared(Arc::new(JfBackend::default())).media_deletion_allowed(), Some(Some(false)));
    }

    /// The A-Z rail's band counts are Plex count probes (`rating>>=9.49`, `addedAt>=...`), which
    /// Jellyfin's item query cannot answer: the listing gets no rail, and its Plex requests are
    /// never sent to a Jellyfin server.
    #[test]
    fn a_library_sorted_by_a_banded_field_gets_no_rail_and_sends_no_plex_probe() {
        let backend = Shared(Arc::new(JfBackend::default()));
        let terms = [("unwatched".to_string(), "1".to_string()), ("addedAt>".to_string(), "0".to_string())];
        assert_eq!(backend.section_total(1, &terms), Some(SectionTotal::Ignored));
        assert_eq!(backend.section_oldest(1, &terms, "addedAt"), Some(Oldest::Nothing));
    }

    /// The same two reads asked of the app's `Client`, as the A-Z rail asks them: the installed
    /// backend answers, and no request reaches the server the client points at (a loopback
    /// listener that must never see a connection). The backend is a process-wide install, so the
    /// test runs alone in a child process.
    #[test]
    fn the_clients_band_reads_go_to_jellyfin_and_never_reach_the_server() {
        use plx_plex::plex::{Oldest, SectionTotal};
        if !plx_base::testlock::fresh_process(module_path!(), "the_clients_band_reads_go_to_jellyfin_and_never_reach_the_server") {
            return;
        }
        let server = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        server.set_nonblocking(true).expect("a non-blocking listener");
        let port = i32::from(server.local_addr().expect("its address").port());
        let _serial = plx_base::testlock::serial();
        let id = plx_plex::plex::register_for_test("jellyfin", "127.0.0.1", port, "token", "device");
        let client = plx_plex::plex::client_for(id).expect("the registered client");
        plx_plex::plex::backend::install(Box::new(Shared(Arc::new(JfBackend::default()))));
        let terms = [("addedAt>".to_string(), "0".to_string())];
        assert_eq!(client.section_total(1, &terms), Some(SectionTotal::Ignored));
        assert_eq!(client.section_oldest(1, &terms, "addedAt"), Some(Oldest::Nothing));
        let accepted = server.accept().map(|_| ()).map_err(|e| e.kind());
        assert_eq!(accepted, Err(std::io::ErrorKind::WouldBlock), "a Plex probe reached the server");
    }

    /// Search asks Plex's own catalog beside the servers, over the account's transport. With Jellyfin
    /// installed it answers no titles and makes no request, so nothing typed is sent to plex.tv.
    #[test]
    fn a_search_never_asks_the_plex_catalog() {
        if !plx_base::testlock::fresh_process(module_path!(), "a_search_never_asks_the_plex_catalog") {
            return;
        }
        let _serial = plx_base::testlock::serial();
        plx_plex::plex::backend::install(Box::new(Shared(Arc::new(JfBackend::default()))));
        let account = plx_plex::plex::account::AccountClient::new("device", Some("token"));
        let hits = account.catalog_search("a film", 20, &mut |_| panic!("a search reached plex.tv"));
        assert_eq!(hits, Ok(Vec::new()));
    }

    /// A picture larger than the disk cache keeps is refused for good, not a fetch to try again.
    #[test]
    fn a_picture_over_the_cache_limit_is_too_large() {
        use plx_base::testnet::{serve_once, CLIENT_WAIT};
        use std::io::{Read, Write};
        // libcurl is loaded at run time; the app does this at boot.
        if !plx_net::net::global_init() {
            eprintln!("no libcurl, skipped");
            return;
        }
        let server = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!("http://{}/poster.jpg", server.local_addr().expect("its address"));
        let answer = serve_once(server, CLIENT_WAIT, |mut peer| {
            let _ = peer.read(&mut [0; 1024]);
            let size = plx_os::imgcache::MAX_FILE + 1;
            let _ = write!(peer, "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
            // The client hangs up at the limit.
            let _ = peer.write_all(&vec![0; size]);
        });
        assert_eq!(fetch_address(&url), plx_plex::plex::ArtFetch::TooLarge);
        answer.join().expect("the server");
    }

    /// A shelf of people has rows in `directory`, not `metadata`: it is not an empty shelf.
    #[test]
    fn a_people_shelf_survives_the_empty_shelf_filter() {
        let people = Hub { directory: vec![plx_plex::plex::Tag::default()], ..Default::default() };
        assert_eq!(hubs(vec![people, Hub::default()]).hub.len(), 1);
    }

    #[test]
    fn shelf_keys_round_trip() {
        assert_eq!(hub_key("/hubs/jf/deck"), Some(HubKey::Deck));
        assert_eq!(hub_key("/hubs/jf/resume"), Some(HubKey::Resume));
        assert_eq!(hub_key("/hubs/jf/nextup"), Some(HubKey::NextUp));
        assert_eq!(hub_key("/hubs/jf/resume/3"), Some(HubKey::ResumeIn(3)));
        assert_eq!(hub_key("/hubs/jf/nextup/4"), Some(HubKey::NextUpIn(4)));
        assert_eq!(hub_key("/hubs/jf/favorites/5"), Some(HubKey::FavoritesIn(5)));
        assert_eq!(hub_key(&translate::shelf_key(translate::FAVORITE_TITLES)), Some(HubKey::FavoriteTitles));
        assert_eq!(hub_key("/hubs/jf/latest/12?x=1"), Some(HubKey::Latest(12)));
        assert_eq!(hub_key("/jf/items/abc/children"), Some(HubKey::Children("abc")));
        assert_eq!(hub_key(&translate::shelf_key("collections/b1")), Some(HubKey::Collection("b1")));
        assert_eq!(hub_key("/hubs/jf/collections"), None, "no collection named");
        assert_eq!(hub_key("/jf/latest/12"), None, "a shelf key sits under the shelf prefix");
        // The app pages a shelf only when its key is one it knows as pageable.
        assert!(plx_plex::plex::is_pageable_hub_key(&translate::shelf_key("latest/1")));
        assert_eq!(hub_key("/jf/items/abc"), None);
        assert_eq!(hub_key("/hubs/home/continueWatching"), None);
    }

    #[test]
    fn a_launch_item_id_is_read_as_a_jellyfin_guid() {
        let key = Some("f137a2dd21bbc1b99aa5c0f6bf02a805".to_string());
        assert_eq!(launch_item_key("f137a2dd21bbc1b99aa5c0f6bf02a805"), key);
        assert_eq!(launch_item_key("F137A2DD-21BB-C1B9-9AA5-C0F6BF02A805"), key, "dashes and case");
        for not_one in ["12345", "", "f137a2dd21bbc1b99aa5c0f6bf02a8", "f137a2dd21bbc1b99aa5c0f6bf02a805ff",
            "g137a2dd21bbc1b99aa5c0f6bf02a805"] {
            assert_eq!(launch_item_key(not_one), None, "{not_one}");
        }
    }

    fn ep(rk: &str, show: &str, last: i64) -> Metadata {
        Metadata { rating_key: rk.into(), grandparent_rating_key: show.into(), last_viewed_at: last, ..Default::default() }
    }
    fn keys(c: &MediaContainer) -> Vec<&str> {
        c.metadata.iter().map(|m| m.rating_key.as_str()).collect()
    }

    /// The deck is Resume, then each other show's Next Up episode.
    #[test]
    fn the_deck_adds_next_up_for_shows_not_already_on_it() {
        let resume = MediaContainer { metadata: vec![ep("m1", "", 50), ep("e1", "s1", 60)], ..Default::default() };
        let next = MediaContainer { metadata: vec![ep("e1", "s1", 0), ep("e2", "s1", 0), ep("e9", "s2", 0)], ..Default::default() };
        assert_eq!(keys(&deck_of(resume, Some(next))), ["m1", "e1", "e9"]);
    }

    #[test]
    fn plex_sorts_map_to_jellyfin_sorts() {
        assert_eq!(sort_of(""), (SortBy::Title, false));
        assert_eq!(sort_of("titleSort"), (SortBy::Title, false));
        assert_eq!(sort_of("addedAt:desc"), (SortBy::DateCreated, true));
        assert_eq!(sort_of("originallyAvailableAt:desc"), (SortBy::PremiereDate, true));
        assert_eq!(sort_of("audienceRating:desc"), (SortBy::CommunityRating, true));
        assert_eq!(sort_of("rating"), (SortBy::CriticRating, false));
        assert_eq!(sort_of("viewCount:desc"), (SortBy::PlayCount, true), "the app's own Plays sort");
        assert_eq!(sort_of("duration"), (SortBy::Runtime, false));
        assert_eq!(sort_of("lastViewedAt:desc"), (SortBy::DatePlayed, true));
        assert_eq!(sort_of(SHOW_ORDER_EPISODES), (SortBy::Show, false));
        // The app reverses a compound key on its first term (`SortEntry::query`).
        assert_eq!(sort_of("show.titleSort:desc,index"), (SortBy::Show, true));
        assert_eq!(sort_of("show.titleSort:desc,season.index,episode.index"), (SortBy::Show, true));
        // A title sort is by the name shown, never the server's stale `SortName`, and so is every
        // other sort's tie-break.
        assert_eq!(SortBy::Title.as_str(), "Name");
        assert_eq!(SortBy::DateCreated.as_str(), "DateCreated,Name");
    }

    /// Every key a menu offers sorts by what it names, never the title fallback (Plays sorted by
    /// title while the menu had no other entry), and a listing of seasons or episodes opens in
    /// show order, its menu's first entry.
    #[test]
    fn every_offered_sort_maps_to_its_own_jellyfin_sort() {
        let listings = [("movie", None), ("show", None), ("show", Some("3")), ("show", Some("4")), ("movie", Some("18"))];
        for types in listings.map(|(kind, plex_type)| grid_types(kind, plex_type)) {
            let menu = sort_menu(types);
            let [kind] = &menu.types[..] else { panic!("{types}: one type") };
            assert_eq!(kind.active, 1);
            for s in &kind.sort {
                let by = sort_of(&s.key).0;
                assert!(by != SortBy::Title || s.key == "titleSort", "{types} {}: falls back to title", s.key);
            }
        }
        assert_eq!(sort_of(&sort_menu("Season").types[0].sort[0].key).0, SortBy::Show);
        assert_eq!(sort_of(&sort_menu("Episode").types[0].sort[0].key).0, SortBy::Show);
        assert_eq!(sort_menu(MOVIE_TYPES).types[0].sort[0].key, "titleSort");
        assert!(listings.iter().all(|&(k, t)| sort_menu(grid_types(k, t)).types[0].sort.iter().all(|s| s.key != "random")),
            "a random order is shuffled again for every page");
    }
}

#[cfg(test)]
mod resume_tests {
    use super::{paths, saved_user_image, saved_user, user_record, with_user, JfBackend, Shared, SignedIn, BASE_KEY, USER_KEY};
    use std::sync::Arc;
    use plx_plex::plex::backend::Backend as _;
    use plx_plex::plex::session::{ServerRef, Session, SourceRef};

    const SERVER: &str = "0123456789abcdef0123456789abcdef";

    fn user() -> SignedIn {
        SignedIn {
            user_id: "fedcba9876543210fedcba9876543210".into(),
            user_name: "Ana".into(),
            avatar_tag: Some("tag".into()),
            token: "token".into(),
            server_id: SERVER.into(),
        }
    }

    fn signed_in() -> Session {
        let source = |id: &str| SourceRef { machine_id: id.into(), ..Default::default() };
        Session {
            server: ServerRef { machine_id: SERVER.into(), token: user().token, ..Default::default() },
            sources: vec![source(SERVER), source("another")],
            ..Default::default()
        }
    }

    /// The user saved at sign-in comes back as the same signed-in user, with the token in hand,
    /// so a launch needs no `/Users/Me`; a sign-in saved before the user was has none.
    #[test]
    fn a_saved_user_resumes_without_asking_the_server() {
        let mut server = ServerRef { machine_id: SERVER.into(), ..Default::default() };
        assert!(saved_user(&server, "token").is_none(), "saved before the user was");
        server.extensions.0.insert(USER_KEY.into(), user_record(&user()));
        assert_eq!(saved_user(&server, "token"), Some(user()));
        let no_avatar = SignedIn { avatar_tag: None, ..user() };
        server.extensions.0.insert(USER_KEY.into(), user_record(&no_avatar));
        assert_eq!(saved_user(&server, "token"), Some(no_avatar));
        server.extensions.0.insert(USER_KEY.into(), serde_json::json!({ "id": "", "name": "Ana" }));
        assert!(saved_user(&server, "token").is_none(), "a record without an id");
    }

    /// The user is saved on the server record and on that server's own source, once, and never
    /// on a session that has moved to another server.
    #[test]
    fn the_user_is_saved_for_the_signed_in_server_only() {
        let record = user_record(&user());
        let next = with_user(&signed_in(), SERVER, &user()).expect("saved");
        assert_eq!(next.server.extensions.0.get(USER_KEY), Some(&record));
        assert_eq!(next.sources[0].extensions.0.get(USER_KEY), Some(&record));
        assert!(next.sources[1].extensions.0.get(USER_KEY).is_none(), "another server's source");
        assert!(with_user(&next, SERVER, &user()).is_none(), "already saved: nothing to write");
        assert!(with_user(&signed_in(), "another", &user()).is_none(), "not the signed-in server");
        assert!(with_user(&signed_in(), "", &user()).is_none());
    }

    /// An answer about one user that lands after a switch to another user of the same server writes
    /// nothing: the new user's sign-in keeps its own record.
    #[test]
    fn a_late_answer_never_names_another_users_sign_in() {
        let mut switched = signed_in();
        switched.server.token = "another user's token".into();
        assert!(with_user(&switched, SERVER, &user()).is_none());
    }

    /// Save a sign-in on [`SERVER`] with `token`, or none when it is empty.
    pub(super) fn save_sign_in(token: &str) {
        let server = ServerRef { machine_id: SERVER.into(), token: token.into(), ..Default::default() };
        plx_plex::plex::session::save(&Session { client_id: "cid-test".into(), server, ..Default::default() });
    }

    /// A resume that finishes after its sign-in moved on (a switch, a sign-out) installs nothing,
    /// and leaves a call waiting with the new sign-in to resume it; the saved sign-in's is installed.
    #[test]
    fn a_resume_overtaken_by_a_switch_or_a_sign_out_is_not_installed() {
        use super::super::client::tests::client;
        use plx_plex::plex::session::TempSession;
        use std::sync::atomic::Ordering;
        let _serial = plx_base::testlock::serial();
        let _session = TempSession::new("late-resume");
        let backend = JfBackend::default();
        for now in ["another user's token", ""] {
            save_sign_in(now);
            assert!(backend.settle_resume(Some(client(vec![]).0), "token").is_none());
            assert!(backend.installed().is_none());
            assert_eq!(backend.resumes.load(Ordering::Acquire), 0, "a waiting call resumes for itself");
        }
        save_sign_in("token");
        assert!(backend.settle_resume(None, "token").is_none(), "the server did not accept it");
        assert_eq!(backend.resumes.load(Ordering::Acquire), 1, "the calls that waited fail with it");
        let resumed = backend.settle_resume(Some(client(vec![]).0), "token").expect("still the saved sign-in");
        assert!(Arc::ptr_eq(&backend.installed().expect("installed"), &resumed));
    }

    /// A name or avatar changed on the server replaces the saved record (what a launch's refresh
    /// writes), so the next launch resumes with the new ones.
    #[test]
    fn a_changed_name_or_avatar_replaces_the_saved_user() {
        let saved = with_user(&signed_in(), SERVER, &user()).expect("saved");
        let renamed = SignedIn { user_name: "new name".into(), avatar_tag: Some("tag2".into()), ..user() };
        let next = with_user(&saved, SERVER, &renamed).expect("changed: written");
        assert_eq!(saved_user(&next.server, "token"), Some(renamed));
    }

    /// A who's-watching tile draws each saved user at the base it is saved at: a path on the current
    /// server, the picture's address on another.
    #[test]
    fn a_users_avatar_on_the_picker_is_drawn_from_its_own_server() {
        use plx_plex::plex::session::ProfileCreds;
        let mut other = ServerRef { machine_id: "other".into(), ..Default::default() };
        other.extensions.0.insert(BASE_KEY.into(), "http://10.0.0.2:8096/jf".into());
        let mut saved = signed_in();
        other.origin_url = "http://10.0.0.2:8096".into();
        let profile = |uuid: &str, server: &ServerRef| {
            let mut p = ProfileCreds { uuid: uuid.into(), server: server.clone(), ..Default::default() };
            p.user.token = "tok".into();
            p
        };
        saved.server.origin_url = "http://10.0.0.1:8096".into();
        saved.profiles = vec![profile("5f0a", &other), profile("seated", &saved.server)];
        let path = paths::user_image("5f0a", "t1");
        let url = saved_user_image(&saved, SERVER, "5f0a", &path, 300, 300).expect("another server's user");
        assert_eq!(url, format!("http://10.0.0.2:8096/jf{path}&fillWidth=300&fillHeight=300"));
        let seated = paths::user_image("seated", "t1");
        let own = saved_user_image(&saved, SERVER, "seated", &seated, 300, 300);
        assert_eq!(own.as_deref(), Some(format!("{seated}&fillWidth=300&fillHeight=300").as_str()), "the current server's user: a path");
        assert_eq!(saved_user_image(&saved, SERVER, "unsaved", &seated, 300, 300), None, "no saved sign-in: the client's");
        // A switch makes the other server current while the saved record still names the one left;
        // each user keeps its own server's base, not the client's.
        let own = saved_user_image(&saved, "other", "5f0a", &path, 300, 300);
        assert_eq!(own.as_deref(), Some(format!("/jf{path}&fillWidth=300&fillHeight=300").as_str()));
        let left = saved_user_image(&saved, "other", "seated", &seated, 300, 300).expect("the server left");
        assert_eq!(left, format!("http://10.0.0.1:8096{seated}&fillWidth=300&fillHeight=300"));

        // That address outlives a switch's grant and is fetched without a credential.
        let backend = Shared(Arc::new(JfBackend::default()));
        assert!(backend.art_outlives_grant(&url));
        assert!(backend.fetch_art("/Items/5f0a/Images/Primary").is_none(), "an item's picture is the server's to fetch");
    }

    /// The copies the screens read (the seated user, the who's-watching tile, the saved profile)
    /// take the new name and avatar too, even when the saved record already has them.
    #[test]
    fn a_changed_name_or_avatar_reaches_every_copy_the_screens_read() {
        use super::paths;
        use plx_plex::plex::session::{HomeUserRef, ProfileCreds, UserRef};
        let old = user();
        let id = old.user_id.clone();
        let stale = |title: &str| UserRef { uuid: id.clone(), title: title.into(), thumb: paths::user_image(&id, "tag"), ..Default::default() };
        let mut session = with_user(&signed_in(), SERVER, &old).expect("saved");
        session.user = stale("old name");
        session.home_users = vec![HomeUserRef { uuid: id.clone(), title: "old name".into(), thumb: paths::user_image(&id, "tag"), ..Default::default() }];
        session.profiles = vec![ProfileCreds { uuid: id.clone(), user: stale("old name"), server: session.server.clone(), ..Default::default() }];
        let renamed = SignedIn { user_name: "new name".into(), avatar_tag: Some("tag2".into()), ..old };
        // The record is already the new one (a refresh that ran before the copies were kept).
        session.server.extensions.0.insert(USER_KEY.into(), user_record(&renamed));
        let next = with_user(&session, SERVER, &renamed).expect("the copies are stale: written");
        let fresh = paths::user_image(&id, "tag2");
        assert_eq!((next.user.title.as_str(), next.user.thumb.as_str()), ("new name", fresh.as_str()));
        assert_eq!((next.home_users[0].title.as_str(), next.home_users[0].thumb.as_str()), ("new name", fresh.as_str()));
        assert_eq!((next.profiles[0].user.title.as_str(), next.profiles[0].user.thumb.as_str()), ("new name", fresh.as_str()));
        assert!(with_user(&next, SERVER, &renamed).is_none(), "everything current: nothing to write");
    }

    /// The server renamed the user while a film plays: the name and avatar shown change, and the
    /// playback goes on in the same client, so its next report is progress, not a second start.
    #[test]
    fn a_renamed_user_keeps_the_playback_going() {
        use super::super::client::{tests::client, PlayState, PlaybackReport};
        use super::{paths, Backend, JfBackend, Shared};
        use std::sync::{atomic::Ordering, Arc};
        let (mut client, server) = client(vec![
            ("/Users/", 200, r#"{"Id":"fedcba9876543210fedcba9876543210","Name":"new name","PrimaryImageTag":"tag2"}"#),
            ("/Sessions/", 204, ""),
        ]);
        client.resume_saved(user());
        let backend = Arc::new(JfBackend::default());
        backend.set_client(Some(client));
        let report = |state| PlaybackReport { item_id: "film", play_session_id: "play1", state, position_ms: 0, audio_index: None, subtitle_index: None };
        let playing = backend.installed().expect("signed in");
        assert!(playing.report(&report(PlayState::Playing)));

        let saved = with_user(&signed_in(), SERVER, &user()).expect("saved");
        let shown = backend.generation.load(Ordering::Acquire);
        backend.refresh_user(&saved);
        assert_ne!(backend.generation.load(Ordering::Acquire), shown, "the chip reads the user again");
        let avatar = paths::user_image(&user().user_id, "tag2");
        assert_eq!(Shared(backend.clone()).signed_in_user(), Some(("new name".into(), avatar)));

        let c = backend.installed().expect("still signed in");
        assert!(Arc::ptr_eq(&c, &playing), "the playing client was replaced");
        assert!(c.report(&report(PlayState::Playing)));
        let log = server.log.lock().unwrap();
        let reports: Vec<_> = log.iter().map(|(path, ..)| path.as_str()).filter(|p| p.starts_with("/Sessions/")).collect();
        assert_eq!(reports, ["/Sessions/Playing", "/Sessions/Playing/Progress"]);
    }

    /// This backend signed in to a server with these canned answers, and that server. Hold the
    /// serial lock: `Shared::client` follows the saved sign-in, which other tests write.
    fn answering(routes: Vec<(&'static str, u16, &'static str)>) -> (super::Shared, std::sync::Arc<super::super::client::tests::Fake>) {
        let (mut client, server) = super::super::client::tests::client(routes);
        client.resume_saved(user());
        let backend = std::sync::Arc::new(super::JfBackend::default());
        backend.set_client(Some(client));
        (super::Shared(backend), server)
    }

    /// The hubs of `film`'s page when its similar titles and its collections answer with these statuses.
    fn related_of_film(similar: u16, collections: u16) -> Option<Vec<String>> {
        use super::Backend;
        let _serial = plx_base::testlock::serial();
        const FILMS: &str = r#"{"Items":[{"Id":"film","Type":"Movie"},{"Id":"other","Type":"Movie"}],"TotalRecordCount":2}"#;
        let (backend, _) = answering(vec![
            ("/Items/film/Similar", similar, FILMS),
            ("/Items/film/Collections", collections, r#"{"Items":[{"Id":"b1","Name":"Set","Type":"BoxSet","ChildCount":2}]}"#),
            ("/Items?", 200, FILMS),
            ("/UserViews", 200, r#"{"Items":[{"Id":"libm","Name":"Movies","CollectionType":"movies"}]}"#),
        ]);
        Some(backend.related("film")?.hub.into_iter().map(|h| h.hub_identifier).collect())
    }

    #[test]
    fn a_collection_and_the_similar_titles_do_not_wait_on_each_other() {
        let hubs = |ids: &[&str]| Some(ids.iter().map(|id| id.to_string()).collect::<Vec<_>>());
        assert_eq!(related_of_film(200, 200), hubs(&["collection.related", "similar"]), "the collection first");
        assert_eq!(related_of_film(200, 404), hubs(&["similar"]), "a server before 12");
        assert_eq!(related_of_film(500, 200), hubs(&["collection.related"]));
        assert_eq!(related_of_film(500, 404), None, "nothing answered: the page can ask again");
    }

    /// A video library's page asks for no film suggestions, and stands without them.
    #[test]
    fn a_video_librarys_page_has_no_film_suggestions() {
        use super::Backend;
        let _serial = plx_base::testlock::serial();
        let asked_for = |collection_type| {
            let films = r#"{"Items":[{"Id":"f1","Name":"One","Type":"Movie"}],"TotalRecordCount":1}"#;
            let views = match collection_type {
                "movies" => r#"{"Items":[{"Id":"lib","Name":"L","Type":"CollectionFolder","CollectionType":"movies"}]}"#,
                _ => r#"{"Items":[{"Id":"lib","Name":"L","Type":"CollectionFolder","CollectionType":"homevideos"}]}"#,
            };
            let (backend, server) = answering(vec![
                ("/UserViews", 200, views),
                ("/UserItems/Resume", 200, films),
                ("/Items/Latest", 200, r#"[{"Id":"f1","Name":"One","Type":"Movie"}]"#),
                ("/Movies/Recommendations", 200, "[]"),
                ("/Items?", 200, films),
            ]);
            let shelves = backend.library_hubs(1, 0).unwrap().hub.len();
            let suggestions = server.log.lock().unwrap().iter().any(|(path, ..)| path.starts_with("/Movies/Recommendations"));
            (shelves, suggestions)
        };
        assert_eq!(asked_for("movies"), (3, true));
        assert_eq!(asked_for("homevideos"), (3, false));
    }

    /// The verdict hook's answer for `film`, whose one source has a structured id, when the server
    /// answers its `PlaybackInfo` with `answer` (`None`: not at all), and the paths it asked.
    fn verdict_of_film(answer: Option<(u16, &'static str)>) -> (Option<plx_plex::plex::MediaContainer>, Vec<String>) {
        use super::Backend;
        let _serial = plx_base::testlock::serial();
        let mut routes = vec![(
            "/Items/film?",
            200,
            r#"{"Id":"film","Name":"Film","Type":"Movie","MediaSources":[{"Id":"ms:1/a b","Container":"mkv","MediaStreams":[]}]}"#,
        )];
        routes.extend(answer.map(|(status, body)| ("/Items/film/PlaybackInfo", status, body)));
        let (backend, server) = answering(routes);
        let mc = backend.mde_decision("film", 0, "play1", 0, 0, &plx_os::devcaps::Caps::assumed(), false);
        let asked = server.log.lock().unwrap().iter().map(|(path, ..)| path.clone()).collect();
        (mc, asked)
    }

    /// A source id with characters a URL escapes is asked for as itself, escaped once.
    #[test]
    fn the_verdict_is_asked_for_the_source_by_its_own_id() {
        let (_, asked) = verdict_of_film(Some((200, r#"{"MediaSources":[{"Id":"ms:1/a b","SupportsDirectPlay":true}]}"#)));
        let ask = asked.iter().find(|p| p.contains("/PlaybackInfo")).expect("the verdict was asked for");
        assert!(ask.contains("&mediaSourceId=ms%3A1%2Fa%20b&"), "{ask}");
    }

    /// A server that refuses the item stops the play with its reason; one that gives no verdict
    /// leaves the file to play as it is.
    #[test]
    fn a_refused_item_is_refused_and_an_unanswered_ask_plays_the_file() {
        let (mc, _) = verdict_of_film(Some((200, r#"{"ErrorCode":"NotAllowed","MediaSources":[]}"#)));
        let mc = mc.expect("an answer");
        assert_eq!(mc.general_decision_code, Some(2000));
        assert!(mc.general_decision_text.contains("not allowed"), "{}", mc.general_decision_text);
        for answer in [None, Some((500, "")), Some((200, "not json")), Some((200, r#"{"MediaSources":[]}"#))] {
            let mc = verdict_of_film(answer).0.expect("the file's own verdict");
            assert_eq!(mc.general_decision_code, None, "{answer:?}");
            assert_eq!(mc.metadata[0].media[0].part[0].decision, "directplay", "{answer:?}");
        }
    }

    /// A user the server may not convert video for.
    const OFF: &str = r#"{"Id":"u","Policy":{"EnableVideoPlaybackTranscoding":false}}"#;

    /// The player asks for no verdict on a codec the TV cannot decode, so the plan reads the user's
    /// policy itself: a server that may not encode refuses the film instead of promising H.264. An
    /// "off" read before is asked for again first.
    #[test]
    fn a_film_no_verdict_was_asked_for_follows_the_users_policy() {
        use super::Backend;
        use plx_plex::plex::{TranscodeSource, TranscodeSpec};
        let _serial = plx_base::testlock::serial();
        let spec = TranscodeSpec { source: TranscodeSource::Library("film"), ..super::transcode::tests::spec(false, None) };
        const ON: &str = r#"{"Id":"u","Policy":{"EnableVideoPlaybackTranscoding":true}}"#;
        for (known, policy, refused) in [(None, OFF, Some(4010)), (None, ON, None), (Some(OFF), OFF, Some(4010)), (Some(OFF), ON, None)] {
            let (backend, server) = answering(vec![
                (
                    "/Items/film?",
                    200,
                    r#"{"Id":"film","Name":"Film","Type":"Movie","MediaSources":[{"Id":"ms1","Container":"avi",
                        "MediaStreams":[{"Type":"Video","Index":0,"Codec":"mpeg4","Width":640,"Height":480}]}]}"#,
                ),
                ("/Users/", 200, policy),
            ]);
            if let Some(known) = known {
                backend.0.installed().expect("signed in").learn_encoders(&serde_json::from_str(known).unwrap());
            }
            assert_eq!(backend.video_transcoding_off(), known.is_some());
            let mc = backend.transcode_decision(&spec).expect("a plan");
            assert_eq!(mc.transcode_decision_code, refused, "{known:?}, now {policy}");
            assert_eq!(backend.video_transcoding_off(), refused.is_some(), "worded by what the decision learned");
            backend.transcode_start_url(&spec).expect("an address");
            let reads = server.log.lock().unwrap().iter().filter(|(path, ..)| path.starts_with("/Users/")).count();
            assert_eq!(reads, 1, "only the decision asks for the policy");
        }
    }

    /// A play that would plan from the policy asks for it first, unknown or "off" as last heard.
    #[test]
    fn a_play_settles_the_policy_before_it_plans() {
        use super::Backend;
        let _serial = plx_base::testlock::serial();
        for (known, policy, off) in [(None, OFF, true), (Some(OFF), r#"{"Id":"u","Policy":{}}"#, false)] {
            let (backend, _) = answering(vec![("/Users/", 200, policy)]);
            if let Some(known) = known {
                backend.0.installed().expect("signed in").learn_encoders(&serde_json::from_str(known).unwrap());
            }
            backend.refresh_video_transcoding();
            assert_eq!(backend.video_transcoding_off(), off, "{known:?}, now {policy}");
        }
    }

    const FILM: &str = r#"{"Id":"film","Name":"Film","Type":"Movie","MediaSources":[
        {"Id":"ms1","Container":"mkv","MediaStreams":[{"Type":"Video","Index":0,"Codec":"hevc","Width":1920,"Height":1080}]},
        {"Id":"ms2","Container":"mkv","MediaStreams":[{"Type":"Video","Index":0,"Codec":"hevc","Width":1920,"Height":1080}]}]}"#;
    /// Over the server's bitrate limit, which it meets by encoding where it may.
    const OVER_LIMIT: &str = r#"{"MediaSources":[{"Id":"ms1","SupportsDirectPlay":false,
        "TranscodingUrl":"/videos/film/stream.mkv?MediaSourceId=ms1&TranscodeReasons=ContainerBitrateExceedsLimit"}]}"#;

    /// Owner allows video transcoding while a film plays as a copy: the next plan of it (a seek) knows
    /// the server now encodes the picture.
    #[test]
    fn a_policy_lifted_mid_film_is_planned_for() {
        use super::Backend;
        use plx_plex::plex::{TranscodeSource, TranscodeSpec};
        let _serial = plx_base::testlock::serial();
        let (backend, _) = answering(vec![("/Items/film/PlaybackInfo", 200, OVER_LIMIT), ("/Items/film?", 200, FILM), ("/Users/", 200, OFF)]);
        let caps = plx_os::devcaps::Caps::assumed();
        let picture = |mc: plx_plex::plex::MediaContainer| mc.metadata[0].media[0].part[0].stream[0].decision.clone();
        assert_eq!(picture(backend.mde_decision("film", 0, "s1", 0, 0, &caps, false).unwrap()), "copy");
        let spec = TranscodeSpec { source: TranscodeSource::Library("film"), ..super::transcode::tests::spec(false, None) };
        assert_eq!(picture(backend.transcode_decision(&spec).unwrap()), "copy");
        backend.0.installed().unwrap().learn_encoders(&serde_json::json!({"Policy": {}}));
        assert_eq!(picture(backend.transcode_decision(&spec).unwrap()), "transcode");
    }

    /// The server's verdict and stream for one version of a film say nothing about another.
    #[test]
    fn a_verdict_is_for_the_version_it_was_read_for() {
        use super::Backend;
        use plx_plex::plex::{TranscodeSource, TranscodeSpec};
        let _serial = plx_base::testlock::serial();
        let (backend, _) = answering(vec![("/Items/film/PlaybackInfo", 200, OVER_LIMIT), ("/Items/film?", 200, FILM), ("/Users/", 200, r#"{"Id":"u"}"#)]);
        backend.mde_decision("film", 0, "s1", 0, 0, &plx_os::devcaps::Caps::assumed(), false).unwrap();
        for (media_index, source, encoded) in [(0, "ms1", true), (1, "ms2", false)] {
            let spec = TranscodeSpec { source: TranscodeSource::Library("film"), media_index, ..super::transcode::tests::spec(false, None) };
            let decision = backend.transcode_decision(&spec).unwrap();
            assert_eq!(decision.metadata[0].media[0].part[0].stream[0].decision == "transcode", encoded, "{source}");
            let url = backend.transcode_start_url(&spec).unwrap().path;
            assert!(url.to_lowercase().contains(&format!("mediasourceid={source}")), "{url}");
        }
    }

    /// A playback that shows no subtitle tells the server so: left out, the server applies the
    /// user's default subtitle choice to the session.
    #[test]
    fn a_playback_without_a_subtitle_reports_none() {
        use super::super::client::tests::client;
        use super::{Backend, JfBackend, Shared};
        use plx_plex::plex::{TimelineReport, TimelineState};
        use std::sync::Arc;
        let _serial = plx_base::testlock::serial();
        let (client, server) = client(vec![("/Sessions/", 204, "")]);
        let backend = Arc::new(JfBackend::default());
        backend.set_client(Some(client));
        let report = |subtitle_stream_id| TimelineReport {
            rating_key: "film",
            state: TimelineState::Playing,
            time_ms: 0,
            duration_ms: 0,
            session: "play1",
            play_queue_id: "",
            play_queue_item_id: "",
            audio_stream_id: 2,
            subtitle_stream_id,
            continuing: false,
        };
        assert!(Shared(backend.clone()).timeline(&report(0)));
        assert!(Shared(backend).timeline(&report(4)));
        let log = server.log.lock().unwrap();
        let subtitles: Vec<_> = log
            .iter()
            .map(|(_, _, body, _)| serde_json::from_str::<serde_json::Value>(body.as_deref().unwrap()).unwrap()["SubtitleStreamIndex"].clone())
            .collect();
        assert_eq!(subtitles, [-1, 3]);
    }
}

#[cfg(test)]
mod grant_tests {
    use super::{prove_grant, MintRefusal, PlaintextAsk, Unproved};
    use std::cell::Cell;

    const SERVER: &str = "0123456789abcdef0123456789abcdef";
    const STALE: Unproved = Unproved::Refused(MintRefusal::Stale);

    /// The saved server is granted when it answers as itself, before any credential goes out.
    #[test]
    fn the_saved_server_is_granted_when_it_answers_as_itself() {
        let (probes, mints) = (Cell::new(0), Cell::new(0));
        let proved = prove_grant(SERVER, PlaintextAsk::undecided, || { probes.set(probes.get() + 1); Some(SERVER.into()) },
            |_| { mints.set(mints.get() + 1); Ok(()) });
        assert_eq!(proved, Ok(()));
        assert_eq!((probes.get(), mints.get()), (1, 1));
    }

    /// A launch's foreground moves the generations under the first mint: the server is asked again
    /// and granted under what is true now, once.
    #[test]
    fn a_stale_mint_is_proved_again_from_the_probe_once() {
        let (probes, mints) = (Cell::new(0), Cell::new(0));
        let proved = prove_grant(SERVER, PlaintextAsk::undecided, || { probes.set(probes.get() + 1); Some(SERVER.into()) },
            |_| { mints.set(mints.get() + 1); if mints.get() == 1 { Err(STALE) } else { Ok(()) } });
        assert_eq!(proved, Ok(()));
        assert_eq!((probes.get(), mints.get()), (2, 2), "the second mint rests on a second answer");
    }

    /// Each mint rests on a capture taken before the probe behind it, so a refusal, a sign-out or a
    /// network change while the server is being asked makes that mint stale. Stale twice stays stale.
    #[test]
    fn a_grant_is_captured_before_the_server_is_asked() {
        let steps = std::cell::RefCell::new(Vec::new());
        let step = |name| steps.borrow_mut().push(name);
        let proved = prove_grant(SERVER, || { step("capture"); PlaintextAsk::undecided() },
            || { step("probe"); Some(SERVER.into()) }, |_| { step("mint"); Err(STALE) });
        assert_eq!(proved, Err(STALE));
        assert_eq!(steps.into_inner(), ["capture", "probe", "mint", "capture", "probe", "mint"]);
    }

    /// The mint is for the saved sign-in only: one that a switch or a sign-out replaced while its
    /// server was asked is not granted. (The saved one's is refused here for want of an installed
    /// backend.)
    #[test]
    fn a_proof_overtaken_by_a_switch_or_a_sign_out_grants_nothing() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("late-proof");
        let lan = super::Origin::http("192.168.1.20", 8096);
        let mint_with = |saved: &str| {
            super::resume_tests::save_sign_in(saved);
            super::vouch_saved(&PlaintextAsk::undecided(), "token", SERVER, &lan)
        };
        assert_eq!(mint_with("another user's token"), Err(Unproved::SignInMoved));
        assert_eq!(mint_with(""), Err(Unproved::SignInMoved));
        assert_eq!(mint_with("token"), Err(Unproved::Refused(MintRefusal::NotConsented)));
    }

    /// No answer, another server at the address, or any other refusal: nothing is granted, and
    /// only a stale mint is asked again.
    #[test]
    fn nothing_is_granted_without_the_saved_servers_own_answer() {
        assert_eq!(prove_grant(SERVER, PlaintextAsk::undecided, || None, |_| panic!("granted with no answer")), Err(Unproved::NoAnswer));
        assert_eq!(prove_grant(SERVER, PlaintextAsk::undecided, || Some("fedcba9876543210fedcba9876543210".into()), |_| panic!("granted to another server")),
            Err(Unproved::OtherServer));
        let refused = [MintRefusal::NotConsented, MintRefusal::NotPrivateLiteral, MintRefusal::NotPlaintext].map(Unproved::Refused);
        for refusal in refused.into_iter().chain([Unproved::SignInMoved]) {
            let mints = Cell::new(0);
            assert_eq!(prove_grant(SERVER, PlaintextAsk::undecided, || Some(SERVER.into()), |_| { mints.set(mints.get() + 1); Err(refusal) }),
                Err(refusal));
            assert_eq!(mints.get(), 1, "{refusal:?} is final");
        }
    }
}

#[cfg(test)]
mod grid_tests {
    use super::*;

    #[test]
    fn the_rail_counts_the_listing_the_grid_shows() {
        let terms = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
        let filters = terms(&[("type", "4"), ("unwatchedLeaves", "1"), ("genre", "g1")]);
        let episodes = title_listing("show", &filters);
        assert_eq!((episodes.item_types, episodes.sort_by), ("Episode", sort_of(SHOW_ORDER_EPISODES).0));
        assert_eq!((episodes.unwatched_only, episodes.genre_id), (true, Some("g1")));
        let films = title_listing("movie", &[]);
        assert_eq!((films.item_types, films.sort_by, films.unwatched_only), (MOVIE_TYPES, sort_of("titleSort").0, false));
    }

    #[test]
    fn the_type_menu_picks_what_a_library_lists() {
        assert_eq!(grid_types("movie", None), "Movie,Video,MusicVideo", "home and music videos too");
        assert_eq!(grid_types("show", Some("2")), "Series");
        assert_eq!(grid_types("show", Some("3")), "Season");
        assert_eq!(grid_types("show", Some("4")), "Episode");
        assert_eq!(grid_types("movie", Some("18")), "BoxSet");
        assert_eq!(grid_types("show", Some("18")), "BoxSet");
    }
}

#[cfg(test)]
mod sign_in_tests {
    use super::*;
    use crate::jellyfin::client::normalize_base;

    #[test]
    fn an_address_reads_back_as_the_base_it_was_shown_for() {
        for (base, shown) in [
            ("http://192.168.1.20:8096", "192.168.1.20:8096"),
            ("http://nas.local:80", "nas.local:80"),
            ("https://media.example:443/jellyfin", "https://media.example/jellyfin"),
            ("https://media.example:8920", "https://media.example:8920"),
        ] {
            assert_eq!(display_address(base), shown);
            assert_eq!(normalize_base(shown), base, "{shown} must read back as {base}");
        }
    }

    #[test]
    fn a_saved_base_keeps_the_path_the_origin_drops() {
        let mut server = plx_plex::plex::session::ServerRef {
            origin_url: "https://media.example:443".into(),
            ..Default::default()
        };
        assert_eq!(saved_base(&server), "https://media.example:443", "a record saved before the key");
        server.extensions.0.insert(BASE_KEY.into(), "https://media.example:443/jellyfin".into());
        assert_eq!(saved_base(&server), "https://media.example:443/jellyfin");
    }

    #[test]
    fn a_sign_in_request_is_taken_once_and_never_prints_its_credentials() {
        let request = SignInRequest {
            server: "nas.local".into(),
            method: SignInMethod::Password { username: "alice".into(), password: "hunter2".into() },
        };
        let shown = format!("{request:?}");
        assert!(!shown.contains("hunter2") && !shown.contains("alice"), "{shown}");
        request_sign_in(request.clone());
        assert_eq!(take_sign_in_request(), Some(request));
        assert_eq!(take_sign_in_request(), None);
    }
}

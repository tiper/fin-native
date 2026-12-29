//! A signed-in connection to one Jellyfin server, answering in the common item model.
//!
//! [`JfClient`] is to Jellyfin what `plx_plex::plex::Client` is to a Plex Media Server: the one
//! place requests to that server are made. Its read methods return the same `MediaContainer` /
//! `Metadata` the Plex client does, built by [`translate`](super::translate), so the layers above
//! can take either.
//!
//! The wire goes through a [`Transport`], so the whole client runs in host tests against canned
//! answers. [`CurlTransport`] is the real one: libcurl through `plx_net::net`, which handles both
//! `http://` (the usual LAN server) and `https://` (a reverse proxy), with a JSON body when a
//! request has one.

use super::auth::ClientIdentity;
use super::dto::{
    AuthenticationResult, BaseItemDto, MediaSegmentDto, PublicSystemInfo, QueryResult, QuickConnectResult, RecommendationDto, RemoteSubtitleInfo,
    UserDto,
    UserHomeConfig, UserLanguageConfig, UserLanguageUpdate,
};
use super::ids::{normalize, SectionIds};
use super::image_tags;
use super::languages;
use super::live;
use super::remote;
use super::paths::{self, ImageKind, ItemsQuery, SortBy};
use super::playback_info::Encoders;
use super::time::ms_to_ticks;
use super::tmdb;
use super::translate::{self, Ctx};
use plx_base::task::beside;
use plx_os::i18n::msg;
use plx_plex::plex::account::PreferenceError;
use plx_plex::plex::discover::CreditGroup;
use plx_plex::plex::notify::Notification;
use plx_plex::plex::{DeleteResult, Hub, LibrarySection, MediaContainer, Metadata, OnDeckHub, Trickplay};
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet};
use serde::Deserialize;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The verbs Jellyfin's API uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Get,
    Post,
    Delete,
}

impl Verb {
    pub fn as_str(self) -> &'static str {
        match self {
            Verb::Get => "GET",
            Verb::Post => "POST",
            Verb::Delete => "DELETE",
        }
    }
}

/// A completed HTTP exchange: whatever status the server sent, and its body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// One request out. `None` is a transport failure (nothing answered); any HTTP status, a 401
/// included, is `Some`.
pub trait Transport: Send + Sync {
    fn send(&self, url: &str, verb: Verb, headers: &[String], body: Option<&[u8]>) -> Option<Answer>;
    /// [`Self::send`] for a request whose credential grant the caller already asked
    /// ([`credential_may_go`]), so it is not asked again: the grant may be revoked before the
    /// request leaves.
    fn send_granted(&self, url: &str, verb: Verb, headers: &[String], body: Option<&[u8]>) -> Option<Answer> {
        self.send(url, verb, headers, body)
    }
    /// A `GET` for a file the server may have to build before it answers (a subtitle it extracts
    /// from the film), which may wait [`FILE_WAIT`] rather than an ordinary request's limit.
    fn send_file(&self, url: &str, headers: &[String]) -> Option<Answer> {
        self.send(url, Verb::Get, headers, None)
    }
    /// [`Self::send_file`] that gives up once the body passes `max` bytes, answering nothing.
    fn send_file_capped(&self, url: &str, headers: &[String], max: usize) -> Option<Answer> {
        self.send_file(url, headers).filter(|a| a.body.len() <= max)
    }
}

/// How long a file request ([`Transport::send_file`]) waits for its answer: 90 s. Jellyfin extracts
/// an embedded subtitle on its first request by reading through the film, which a slow server with
/// a large file takes longer than the 25 s an ordinary request allows (#49).
const FILE_WAIT: plx_net::net::Timeouts = plx_net::net::Timeouts { total_s: 90, ..plx_net::net::API };

/// The real transport: libcurl through `plx_net::net`.
pub struct CurlTransport;

impl Transport for CurlTransport {
    fn send(&self, url: &str, verb: Verb, headers: &[String], body: Option<&[u8]>) -> Option<Answer> {
        curl(url, verb, headers, body, plx_net::net::API, None)
    }
    fn send_granted(&self, url: &str, verb: Verb, headers: &[String], body: Option<&[u8]>) -> Option<Answer> {
        let r = plx_net::net::request(url, headers, verb.as_str(), body, plx_net::net::API, false, None, None)?;
        Some(Answer { status: r.status, body: r.body })
    }
    fn send_file(&self, url: &str, headers: &[String]) -> Option<Answer> {
        curl(url, Verb::Get, headers, None, FILE_WAIT, None)
    }
    fn send_file_capped(&self, url: &str, headers: &[String], max: usize) -> Option<Answer> {
        curl(url, Verb::Get, headers, None, FILE_WAIT, Some(max))
    }
}

fn curl(url: &str, verb: Verb, headers: &[String], body: Option<&[u8]>, wait: plx_net::net::Timeouts, max: Option<usize>)
    -> Option<Answer> {
    if carries_credential(url, headers, body.is_some()) && !credential_may_go(url) {
        // Refused like a request nothing answered.
        return None;
    }
    let r = plx_net::net::request(url, headers, verb.as_str(), body, wait, false, max, None)?;
    Some(Answer { status: r.status, body: r.body })
}

/// Does this request carry a credential: the token in the `Authorization` header or the URL, or a
/// body — every request body this client sends is a sign-in (a password, a Quick Connect secret)
/// or rides a signed-in session. Only the tokenless calls (the server's public description, starting
/// Quick Connect, images) go without one.
pub fn carries_credential(url: &str, headers: &[String], has_body: bool) -> bool {
    let url = url.to_ascii_lowercase();
    has_body
        || url.contains("apikey=")
        || url.contains("api_key=")
        || headers.iter().any(|h| {
            h.split_once(':').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("authorization") && value.contains(", Token=")
            })
        })
}

/// May a credential go to `url`'s origin: the one authority every Plex request asks too
/// (`plx_plex::plex::grant`) — TLS, a developer build, or a live grant for exactly this plaintext
/// origin. An address that does not parse may not.
fn credential_may_go(url: &str) -> bool {
    plx_plex::plex::Origin::parse(url).is_some_and(|o| plx_plex::plex::grant::credential_allowed(&o))
}

/// Why a sign-in step failed, in the terms the sign-in screen shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInError {
    /// Nothing answered at that address.
    Unreachable,
    /// Something answered, but not a Jellyfin server.
    NotJellyfin,
    /// Wrong username or password, or a Quick Connect secret the server no longer knows.
    Rejected,
    /// The server has Quick Connect turned off (Dashboard → General → Quick Connect).
    QuickConnectDisabled,
    /// Any other answer, with its status.
    Server(u16),
}

/// Who is signed in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Session {
    pub user_id: String,
    pub user_name: String,
    /// The avatar's image tag, when the user has one.
    pub avatar_tag: Option<String>,
    pub token: String,
    pub server_id: String,
}

impl Session {
    /// [`Self::of`] for a user as the server sent it.
    pub fn of_value(user: &serde_json::Value, token: &str) -> Option<Self> {
        Self::of(&UserDto::deserialize(user).ok()?, token)
    }

    /// `user`, signed in with `token`; `None` for a user without an id.
    pub fn of(user: &UserDto, token: &str) -> Option<Self> {
        (!user.id.is_empty()).then(|| Session {
            user_id: normalize(&user.id),
            user_name: user.name.clone(),
            avatar_tag: user.primary_image_tag.clone(),
            token: token.to_string(),
            server_id: user.server_id.as_deref().map(normalize).unwrap_or_default(),
        })
    }
}

/// One Jellyfin server, before or after sign-in.
pub struct JfClient {
    base: String,
    identity: ClientIdentity,
    session: Option<Session>,
    sections: SectionIds,
    /// The small numbers theme music paths carry in place of an item's GUID ([`theme`]).
    themes: SectionIds,
    /// Play sessions this client has reported as started, so the first report of each is the
    /// `/Sessions/Playing` start and the rest are progress.
    started: Mutex<HashSet<String>>,
    /// Play sessions the server is transcoding, which report as `Transcode` rather than `DirectPlay`.
    transcoding: Mutex<HashSet<String>>,
    live: livetv::LiveTv,
    /// The item [`Self::metadata`] read last, and until when it is reused: starting a playback asks for the same item
    /// at each step (the decision, the queue, a transcode's plan), seconds after its page did.
    /// Held until the playback ends from its play decision ([`Self::metadata_playing`]), and forgotten by every
    /// write this client makes about an item ([`Self::forget_recent`]).
    recent_item: Mutex<Option<(String, Instant, BaseItemDto, Option<Vec<MediaSegmentDto>>)>>,
    /// The queue [`Self::play_queue`] built last: its id and its rows' item ids, in order, which
    /// [`Self::play_queue_window`] reads again.
    queue: Mutex<(i64, Vec<String>)>,
    /// The signed-in user as the server last described it (`/Users/{id}`: name, avatar,
    /// `Configuration`, `Policy`) ([`Self::user_value`]).
    recent_user: Recent<Arc<serde_json::Value>, PreferenceError>,
    /// What the policy in the last answered read of the user lets the server encode. A failed read
    /// and [`Self::forget_user`] keep it: it is the best known until the server answers again.
    known_encoders: Mutex<Option<Encoders>>,
    /// The user's libraries as last listed ([`Self::libraries_recent`]).
    recent_libraries: Recent<Arc<QueryResult<BaseItemDto>>, ()>,
    /// This app's server-side display preferences, where the dismissed Next Up episodes are kept
    /// (`display_prefs`): read once per [`RECENT_CONFIG`], and replaced by this client's own write.
    recent_prefs: Recent<Arc<serde_json::Value>, ()>,
    /// The signed-in user as the server described them after the sign-in ([`Self::rename_user`]);
    /// [`Self::session`] keeps the name and avatar it signed in with.
    renamed: Mutex<Option<Session>>,
    /// The Home deck as last read, deep enough for the windows asked of it ([`Self::deck`]);
    /// forgotten by every write about an item and by every live update that names one
    /// ([`Self::heard`]).
    recent_deck: Recent<Arc<DeckRead>, ()>,
    /// The Recently Added list whose pages were asked for last ([`Self::latest_page`]), by its
    /// request; forgotten as [`Self::recent_deck`] is.
    recent_latest: Recent<Arc<Vec<BaseItemDto>>, ()>,
    /// The person asked about last, by their id: `None` for one the server does not know.
    recent_person: Recent<Option<Arc<BaseItemDto>>, ()>,
    /// The titles of the person asked about last, by the person's id; forgotten as
    /// [`Self::recent_deck`] is.
    recent_person_titles: Recent<Arc<QueryResult<BaseItemDto>>, ()>,
    /// The screens whose requests all answered once, each with the answers refused since
    /// ([`Self::settled`]).
    whole: Mutex<HashMap<String, u8>>,
    transport: Box<dyn Transport>,
}

/// How many answers in a row that lack a request's part are refused, for a screen read whole before
/// ([`JfClient::settled`]).
const HELD_ANSWERS: u8 = 3;

/// How long the item [`JfClient::metadata`] read is reused before its play decision; from then,
/// [`PLAYBACK_MAX`] holds it.
const RECENT_ITEM: Duration = Duration::from_secs(30);
/// How long a playing item is held at most: a playback that is never reported as stopped (the app
/// ended, the socket dropped) does not keep it for good.
const PLAYBACK_MAX: Duration = Duration::from_secs(12 * 3600);
/// How long the user's Home settings are reused by a library page's shelves, and how old the
/// libraries and settings a Home opened again starts from may be while it reads them anew.
const RECENT_CONFIG: Duration = Duration::from_secs(5 * 60);
/// How long a read answers the next call that wants it fresh (Home's settings and libraries, the
/// launch's check of the saved name and avatar): long enough for a launch's calls to share one.
pub(crate) const FRESH: Duration = Duration::from_secs(10);

/// A value read from the server, and when, shared by the calls that want it while it is recent
/// enough for them. Calls that arrive while it is read wait for that read and take its answer,
/// a failure included, rather than send another (a server that does not answer is waited on once).
/// A read that [`Self::forget`] overtook answers its own caller only; those that waited read again.
///
/// One value is held, under the key it was asked for with ([`Self::get_for`]): asking for another
/// key reads that one in its place. A value there is only one of has the empty key.
struct Recent<T, E> {
    last: Mutex<Option<(String, Instant, Result<T, E>)>>,
    reading: Mutex<()>,
    /// Moves with each [`Self::forget`], so a read that one overtook is not held.
    forgets: AtomicU32,
    /// Moves after each read, so a call that waited on [`Self::reading`] knows one just ran.
    reads: AtomicU32,
}

impl<T, E> Default for Recent<T, E> {
    fn default() -> Self {
        Self { last: Mutex::new(None), reading: Mutex::new(()), forgets: AtomicU32::new(0), reads: AtomicU32::new(0) }
    }
}

impl<T: Clone, E: Clone> Recent<T, E> {
    /// The value as read in the last `fresh_for`, else `read` now.
    fn get(&self, fresh_for: Duration, read: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        self.get_for("", fresh_for, read)
    }

    /// [`Self::get`] for the value `key` names.
    fn get_for(&self, key: &str, fresh_for: Duration, read: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let seen = self.reads.load(Ordering::Acquire);
        if let Some(Ok(v)) = self.within(key, fresh_for) {
            return Ok(v);
        }
        let _one = self.reading.lock().unwrap_or_else(|p| p.into_inner());
        if self.reads.load(Ordering::Acquire) != seen {
            if let Some(answer) = self.within(key, Duration::MAX) {
                return answer;
            }
        }
        let forgets = self.forgets.load(Ordering::Acquire);
        let answer = read();
        let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        if self.forgets.load(Ordering::Acquire) == forgets {
            *last = Some((key.to_owned(), Instant::now(), answer.clone()));
        }
        self.reads.fetch_add(1, Ordering::Release);
        answer
    }

    /// The value as read in the last `fresh_for`, without ever reading it.
    fn held(&self, fresh_for: Duration) -> Option<T> {
        self.within("", fresh_for)?.ok()
    }

    fn within(&self, key: &str, fresh_for: Duration) -> Option<Result<T, E>> {
        self.last.lock().unwrap_or_else(|p| p.into_inner()).as_ref()
            .filter(|(of, at, _)| of == key && at.elapsed() < fresh_for)
            .map(|(.., answer)| answer.clone())
    }

    fn put(&self, v: T) {
        *self.last.lock().unwrap_or_else(|p| p.into_inner()) = Some((String::new(), Instant::now(), Ok(v)));
    }

    fn forget(&self) {
        let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        self.forgets.fetch_add(1, Ordering::Release);
        *last = None;
    }
}

/// `a` here and `b` on a thread of its own, at once: two requests that need nothing from each
/// other ([`beside`]).
pub(crate) fn both<A, B: Send>(a: impl FnOnce() -> A, b: impl FnOnce() -> B + Send) -> (A, B) {
    std::thread::scope(|s| {
        let b = beside(s, "jf-both", b);
        (a(), b.finish())
    })
}

/// `ask` of each of `items`, up to `at_once` together ([`beside`]): the answers, in the items' order. Each
/// thread takes the next item as it finishes one, so a slow answer holds back no other.
pub(crate) fn each_beside<'a, T: Sync, R: Send>(what: &str, at_once: usize, items: &'a [T], ask: impl Fn(&'a T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let take = || std::iter::from_fn(|| {
        let i = next.fetch_add(1, Ordering::Relaxed);
        Some((i, ask(items.get(i)?)))
    }).collect::<Vec<_>>();
    let mut answers: Vec<_> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..at_once.min(items.len())).map(|_| beside(s, what, &take)).collect();
        threads.into_iter().flat_map(|b| b.finish()).collect()
    });
    answers.sort_unstable_by_key(|&(i, _)| i);
    answers.into_iter().map(|(_, answer)| answer).collect()
}

/// Keep `[start, start + size)` of an answer the server could not page itself.
pub(crate) fn window(mut c: MediaContainer, start: i64, size: i64) -> MediaContainer {
    let start = start.max(0) as usize;
    let total = c.metadata.len();
    c.metadata = c.metadata.into_iter().skip(start).take(if size > 0 { size as usize } else { usize::MAX }).collect();
    c.size = c.metadata.len() as i64;
    c.total_size = total as i64;
    c.offset = start as i64;
    c
}

/// The deck: in-progress items, then the next episode of each show being watched that is not
/// already on it (by item or by show).
pub(crate) fn deck_of(mut resume: MediaContainer, next: Option<MediaContainer>) -> MediaContainer {
    for m in next.map(|n| n.metadata).unwrap_or_default() {
        let same_show = |d: &Metadata| !m.grandparent_rating_key.is_empty() && d.grandparent_rating_key == m.grandparent_rating_key;
        if !resume.metadata.iter().any(|d| d.rating_key == m.rating_key || same_show(d)) {
            resume.metadata.push(m);
        }
    }
    resume
}

/// The two lists the Home deck is made of, as the server listed them, `depth` items deep.
struct DeckRead {
    depth: i64,
    resume: QueryResult<BaseItemDto>,
    next_up: QueryResult<BaseItemDto>,
    /// The episodes Next Up leaves out ([`JfClient::dismissed_next_up`]) when the lists were read.
    dismissed: Vec<String>,
}

/// How deep the deck is read at least: Home's preview and the read-ahead pages behind it
/// (`HUB_FETCH_COUNT` + `MAX_SHELF_ITEMS` + 1), so that one read answers both.
const DECK_READ: i64 = 37;

/// How many items each home shelf asks for.
pub const HOME_SHELF_SIZE: i64 = 24;

impl JfClient {
    /// A client for the server at `base` (`http://192.168.1.20:8096`, `https://media.example/jellyfin`).
    /// A trailing slash is dropped; a missing scheme means `http://`, which is what Jellyfin listens on.
    pub fn new(base: &str, identity: ClientIdentity, transport: Box<dyn Transport>) -> Self {
        Self {
            base: normalize_base(base),
            identity,
            session: None,
            sections: SectionIds::new(),
            themes: SectionIds::new(),
            started: Mutex::new(HashSet::new()),
            transcoding: Mutex::new(HashSet::new()),
            live: livetv::LiveTv::default(),
            recent_item: Mutex::new(None),
            queue: Mutex::new((0, Vec::new())),
            recent_user: Recent::default(),
            known_encoders: Mutex::new(None),
            recent_libraries: Recent::default(),
            recent_prefs: Recent::default(),
            renamed: Mutex::new(None),
            recent_deck: Recent::default(),
            recent_latest: Recent::default(),
            recent_person: Recent::default(),
            recent_person_titles: Recent::default(),
            whole: Mutex::new(HashMap::new()),
            transport,
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// Resume from a saved token alone: asks the server whose it is (`/Users/Me`).
    /// [`SignInError::Unreachable`] when nothing answered, [`SignInError::Rejected`] when the
    /// server no longer accepts the token (401, 403).
    pub fn who_is(&mut self, token: &str) -> Result<Session, SignInError> {
        self.session = Some(Session { token: token.to_string(), ..Default::default() });
        let answer = self.send(Verb::Get, &paths::users_me(), None);
        let me = match answer {
            None => Err(SignInError::Unreachable),
            Some(a) if a.status == 401 || a.status == 403 => Err(SignInError::Rejected),
            Some(a) if !a.ok() => Err(SignInError::Server(a.status)),
            Some(a) => serde_json::from_slice::<serde_json::Value>(&a.body).ok()
                .and_then(|v| Some((Session::of_value(&v, token)?, Arc::new(v))))
                .ok_or(SignInError::Server(a.status)),
        };
        match me {
            Ok((session, user)) => {
                self.session = Some(session.clone());
                self.remember_user(user);
                Ok(session)
            }
            Err(e) => {
                self.session = None;
                Err(e)
            }
        }
    }

    /// Resume a sign-in whose user was saved beside it: no request, so a launch's first fetch is
    /// not held behind a `/Users/Me`. A token the server stopped accepting then fails its first
    /// request instead, which reads the same as a resume that failed.
    pub fn resume_saved(&mut self, session: Session) {
        self.session = Some(session);
    }

    /// The library behind `section_key`. Keys are handed out by the library list
    /// ([`Self::libraries`]); a key this client has not listed yet (a page opened before any list)
    /// lists them once and looks again.
    fn section_guid(&self, section_key: i64) -> Option<String> {
        self.sections.guid(section_key).or_else(|| {
            self.libraries_recent(FRESH)?;
            self.sections.guid(section_key)
        })
    }

    /// A write changed what the server says about an item: the next read asks it again.
    fn forget_recent(&self) {
        *self.recent_item.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.forget_lists();
    }

    /// A live update: one that names changed items has the next read of the held lists ask again.
    /// A `Ping` (the keep-alive, and every message that names none) moves no list.
    pub(crate) fn heard(&self, n: &Notification) {
        if *n != Notification::Ping {
            self.forget_lists();
        }
    }

    /// Forget the held lists of items: the deck, Recently Added and a person's titles.
    fn forget_lists(&self) {
        self.recent_deck.forget();
        self.recent_latest.forget();
        self.recent_person_titles.forget();
    }

    fn token(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.token.as_str())
    }

    pub(super) fn user_id(&self) -> &str {
        self.session.as_ref().map_or("", |s| s.user_id.as_str())
    }

    fn send(&self, verb: Verb, path: &str, body: Option<&str>) -> Option<Answer> {
        let mut headers = self.headers();
        if body.is_some() {
            headers.push("Content-Type: application/json".to_string());
        }
        self.transport.send(&format!("{}{path}", self.base), verb, &headers, body.map(str::as_bytes))
    }

    /// [`Self::send`] for a file the server may build first ([`Transport::send_file`]).
    fn send_file(&self, path: &str) -> Option<Answer> {
        self.transport.send_file(&format!("{}{path}", self.base), &self.headers())
    }

    /// [`Self::send_file`] that refuses a body over `max` bytes before it is held whole.
    fn send_file_capped(&self, path: &str, max: usize) -> Option<Answer> {
        self.transport.send_file_capped(&format!("{}{path}", self.base), &self.headers(), max)
    }

    fn headers(&self) -> Vec<String> {
        vec![format!("Authorization: {}", self.identity.header(self.token())), "Accept: application/json".to_string()]
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Option<T> {
        let a = self.send(Verb::Get, path, None)?;
        if !a.ok() {
            return None;
        }
        serde_json::from_slice(&a.body).ok()
    }

    /// Whether the answer for `screen` may go out when `whole` says every request behind it
    /// answered. Once one has, a later answer that lacks a request's part is refused [`HELD_ANSWERS`]
    /// times in a row: the caller keeps what it showed and asks again, rather than replace a shelf
    /// with a gap that a slow moment made. After that, or until one has, the answer is the part that
    /// came, so a request that keeps failing neither blanks the screen nor freezes it.
    pub(crate) fn settled(&self, screen: &str, whole: bool) -> bool {
        let mut seen = self.whole.lock().unwrap_or_else(|p| p.into_inner());
        if whole {
            seen.insert(screen.to_owned(), 0);
            return true;
        }
        match seen.get_mut(screen) {
            Some(refused) if *refused < HELD_ANSWERS => {
                *refused += 1;
                false
            }
            Some(refused) => {
                *refused = 0;
                true
            }
            None => true,
        }
    }

    /// The signed-in user (`/Users/{id}`), as read in the last `fresh_for`, else read now. Calls
    /// that arrive while a read runs share it ([`Recent`]).
    pub fn user_value(&self, fresh_for: Duration) -> Result<Arc<serde_json::Value>, PreferenceError> {
        if self.user_id().is_empty() {
            return Err(PreferenceError::Unavailable);
        }
        self.recent_user.get(fresh_for, || {
            let a = preference_answer(self.send(Verb::Get, &paths::user(self.user_id()), None))?;
            let user = serde_json::from_slice(&a.body).map(Arc::new).map_err(|_| PreferenceError::InvalidResponse)?;
            self.learn_encoders(&user);
            Ok(user)
        })
    }

    /// What the user's policy lets the server encode: the user as read in the last `fresh_for`
    /// (Home's settings read it), else asked now. An ask that fails leaves the last answer, and
    /// with none yet the server's default, everything.
    pub fn encoders(&self, fresh_for: Duration) -> Encoders {
        let _ = self.user_value(fresh_for);
        self.held_encoders().unwrap_or(Encoders::ALL)
    }

    /// Whether the last policy the server answered with allows the user no video transcoding.
    /// Never asks the server, so the policy can have changed since.
    pub fn video_transcoding_off(&self) -> bool {
        self.held_encoders().is_some_and(|may| !may.video)
    }

    /// [`Self::encoders`] for a transcode's plan. A policy that allows everything is taken as last
    /// answered, so a seek asks nothing. One that forbids something is asked for again: it refuses
    /// the film or drops its quality, and the server's owner may have allowed it since.
    pub fn encoders_to_plan_by(&self) -> Encoders {
        self.held_encoders().filter(|may| *may == Encoders::ALL).unwrap_or_else(|| self.encoders(Duration::ZERO))
    }

    fn held_encoders(&self) -> Option<Encoders> {
        *self.known_encoders.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn learn_encoders(&self, user: &serde_json::Value) {
        let may = |what: &str| user["Policy"][what] != false;
        *self.known_encoders.lock().unwrap_or_else(|p| p.into_inner()) =
            Some(Encoders { video: may("EnableVideoPlaybackTranscoding"), audio: may("EnableAudioPlaybackTranscoding") });
    }

    /// Show `user`'s name and avatar from now on. The server changed them while this client is
    /// signed in, and everything it holds for this run (a playback's reports, the play queue, the
    /// keys it handed out) carries on.
    pub fn rename_user(&self, user: Session) {
        *self.renamed.lock().unwrap_or_else(|p| p.into_inner()) = Some(user);
    }

    /// The signed-in user, with the name and avatar the server last described.
    pub fn shown_user(&self) -> Option<Session> {
        self.renamed.lock().unwrap_or_else(|p| p.into_inner()).clone().or_else(|| self.session.clone())
    }

    /// Keep `user` as the latest read of the signed-in user ([`Self::user_value`]).
    fn remember_user(&self, user: Arc<serde_json::Value>) {
        self.learn_encoders(&user);
        self.recent_user.put(user);
    }

    /// Drop the held read of the user: the server says it changed, or this client changed it.
    pub fn forget_user(&self) {
        self.recent_user.forget();
    }

    fn ctx<'a>(&'a self, section_guid: Option<&'a str>) -> Ctx<'a> {
        Ctx { sections: &self.sections, section_guid, user_id: self.user_id() }
    }

    /// The items `path` lists, as a container (of the library `section_guid`, when one is known).
    fn listing(&self, path: &str, section_guid: Option<&str>) -> Option<MediaContainer> {
        let page: QueryResult<BaseItemDto> = self.get(path)?;
        Some(translate::container(&page, &self.ctx(section_guid)))
    }

}

/// A preference request's answer, or why there is none in the terms Settings shows.
fn preference_answer(a: Option<Answer>) -> Result<Answer, PreferenceError> {
    match a {
        None => Err(PreferenceError::Unavailable),
        Some(a) if a.ok() => Ok(a),
        Some(Answer { status: 401 | 403, .. }) => Err(PreferenceError::Refused),
        Some(_) => Err(PreferenceError::Unavailable),
    }
}

/// Where playback is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayState {
    Playing,
    Paused,
    Stopped,
}

/// One playback report.
#[derive(Clone, Debug)]
pub struct PlaybackReport<'a> {
    pub item_id: &'a str,
    pub play_session_id: &'a str,
    pub state: PlayState,
    pub position_ms: i64,
    pub audio_index: Option<i64>,
    pub subtitle_index: Option<i64>,
}

/// One page of a library grid.
#[derive(Clone, Debug)]
pub struct LibraryPage<'a> {
    /// `Movie` for a movie library, `Series` for a TV library, or the listing the library's TYPE
    /// menu chose: `Season`, `Episode` or `BoxSet`.
    pub item_types: &'a str,
    pub sort_by: SortBy,
    pub descending: bool,
    pub unwatched_only: bool,
    /// The genre the Genre filter chose: a Jellyfin genre id (a `/Genres` row's `Id`).
    pub genre_id: Option<&'a str>,
    pub start: i64,
    pub size: i64,
}

/// An image path in Plex's shape (`/library/metadata/{id}/clearLogo`, `/thumb`, `/art`, the app's own,
/// or `/art/{tag}`, the backdrop [`super::translate`] gives a row) as the Jellyfin image it means.
/// `None` for anything else.
pub fn plex_image_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/library/metadata/")?;
    let rest = rest.split('?').next().unwrap_or(rest);
    let mut parts = rest.split('/');
    let id = parts.next().filter(|id| !id.is_empty())?;
    let kind = match parts.next()? {
        "clearLogo" => ImageKind::Logo,
        "thumb" => ImageKind::Primary,
        "art" => ImageKind::Backdrop,
        _ => return None,
    };
    let tag = parts.next().filter(|t| !t.is_empty()).map(str::to_string).or_else(|| image_tags::tag(id, kind));
    Some(paths::image(id, kind, tag.as_deref(), 0, 0))
}

/// A server address as typed into a sign-in screen, as a base URL with an explicit port:
///
/// - `192.168.1.20` → `http://192.168.1.20:8096` (no scheme: Jellyfin's own default port)
/// - `192.168.1.20:8096/` → `http://192.168.1.20:8096`
/// - `https://media.example/jellyfin/` → `https://media.example:443/jellyfin` (a scheme written
///   without a port means that scheme's standard port, as a browser reads it)
///
/// The port is always spelled because the app's `Origin` reads a URL without one as Plex's 32400.
pub fn normalize_base(base: &str) -> String {
    let b = base.trim().trim_end_matches('/');
    let (scheme, rest, default_port) = match b.split_once("://") {
        Some((s, r)) => {
            let s = s.to_ascii_lowercase();
            let port = if s == "https" { 443 } else { 80 };
            (s, r, port)
        }
        None => ("http".to_string(), b, 8096),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    // A port is written when the authority ends in `:digits` outside any `[v6]` brackets.
    let has_port = match authority.rfind(':') {
        Some(i) => !authority[i..].contains(']') && authority[i + 1..].bytes().all(|c| c.is_ascii_digit()) && i + 1 < authority.len(),
        None => false,
    };
    if has_port {
        format!("{scheme}://{authority}{path}")
    } else {
        format!("{scheme}://{authority}:{default_port}{path}")
    }
}

/// [`JfClient::image_path`] for a client at `base` (a normalized base URL), without one: the
/// poster pipeline asks before the sign-in has made a client.
pub fn image_path(base: &str, model_path: &str, w: i64, h: i64) -> String {
    let model_path = plex_image_path(model_path).unwrap_or_else(|| model_path.to_string());
    sized(format!("{}{model_path}", base_path(base)), w, h)
}

/// `path` with the server asked to scale the picture to fill `w`×`h` (either may be 0 to leave it free).
pub fn sized(mut path: String, w: i64, h: i64) -> String {
    if w > 0 {
        paths::append_param(&mut path, "fillWidth", &w.to_string());
    }
    if h > 0 {
        paths::append_param(&mut path, "fillHeight", &h.to_string());
    }
    path
}

/// The path part of a base URL (`/jellyfin` for a server behind a reverse-proxy path, `""` at the
/// root). Requests and stream URLs built against the server's `Origin` are prefixed with it.
pub fn base_path(base: &str) -> &str {
    let rest = base.split_once("://").map_or(base, |(_, r)| r);
    rest.find('/').map_or("", |i| &rest[i..])
}

mod browse;
mod items;
mod livetv;
mod playback;
mod playlists;
mod signin;
mod syncplay;
mod theme;

#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod mock_server_tests;

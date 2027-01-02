//! The plex.tv Watchlist on `discover.provider.plex.tv` (docs/watchlist-plan.md §1.1, §1.3, §1.4).
//!
//! The types and signatures below are what `data::watchlist` compiles against; a change to a
//! name or a signature here is a change to every dependent, so make it deliberately and say so.
//!
//! Written as an `impl AccountClient` block like `discover.rs`, and on the SAME base: both read
//! [`discover`] (`account.rs`), so a stand-in armed for the person page serves the Watchlist and the
//! other way round, and the dev-build failsafes here (a refused write, a refused read on a dev-token
//! boot) are decided against the one answer to "is a stand-in armed". Every call is blocking; run it on
//! a worker thread. The account token rides in the request the transport builds, never in the
//! [`WatchRequest`] a closure sees, so a test closure cannot leak it and a log line cannot carry
//! it. Logs name the status and the endpoint SHAPE only.
//!
//! Wire facts (plan INPUT 1/2): list `GET /library/sections/watchlist/all` paged by
//! `X-Plex-Container-Start`/`-Size` (Size > 100 answers 400); `released` variant
//! `/library/sections/watchlist/released`; `userState` answers an ARRAY on discover and an OBJECT
//! on metadata.provider; add/remove are `PUT /actions/addToWatchlist?ratingKey=<hex>` /
//! `removeFromWatchlist`. Discover ratingKeys are 24-char hex, NOT PMS ratingKeys.
//!
//! The catalog search ([`AccountClient::catalog_search`], discussion #1659) is a read of the same
//! provider through the same transport, so its consent path (the dev-build read gate, the approved
//! origins, the account headers) is the Watchlist's.
use super::client::QueryBuilder;
use super::paging::{paged_path, PageReq};
use super::account::{
    discover, discover_read_allowed, endpoint_shape, note_response_contact, stand_in_armed, AccountClient,
};
use serde_json::Value;

/// Largest page the service accepts (101 answers 400).
pub const MAX_PAGE: u32 = 100;

/// What kind of title a watchlist row is. Plex also lists collections/other kinds; those decode to
/// [`WatchKind::Other`] and the data layer drops them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WatchKind {
    Movie,
    Show,
    Other,
}

/// One watchlist row. Every field but `hex` and `guid` tolerates absence (shape drift costs the
/// field, never the page).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WatchItem {
    /// The discover catalog id (24-char hex): the id `watchlist_add`/`remove`/`user_state` take.
    pub hex: String,
    /// `plex://movie/<hex>` or `plex://show/<hex>`; the join key to a PMS item.
    pub guid: String,
    pub kind: Option<WatchKind>,
    pub title: Option<String>,
    pub title_sort: Option<String>,
    pub year: Option<i32>,
    /// `watchlistedAt`, unix seconds. Only present while the item is on the list.
    pub added_at: Option<i64>,
    /// `originallyAvailableAt`, `YYYY-MM-DD`.
    pub originally_available: Option<String>,
    pub rating: Option<f32>,
    pub summary: Option<String>,
    pub thumb: Option<String>,
}

/// One page of the list. `total` is the container's `totalSize` when it sent one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WatchPage {
    pub items: Vec<WatchItem>,
    pub total: Option<u32>,
    /// The `start` this page was requested at.
    pub start: u32,
    /// The raw entry count on the wire. Paging advances by this, not by `items.len()`: an entry
    /// with no usable id is dropped from `items` but still occupied a slot.
    pub raw: u32,
    /// The response's `ETag`, when it sent one (read by [`AccountClient::watchlist_page`] callers
    /// that hold a validator for the next read).
    pub etag: Option<String>,
}

/// `GET .../{hex}/userState`: `watchlisted_at` is `Some` only while the item is on the list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserState {
    pub watchlisted_at: Option<i64>,
}

/// `GET /library/metadata/<hex>` on the discover provider: a Discover-only item's page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogItem {
    pub item: WatchItem,
    pub genres: Vec<String>,
    pub content_rating: Option<String>,
    pub duration_ms: Option<i64>,
    /// The `coverArt` entry of `Image[]`: Plex's own 16:9 cover of the title (its name baked into the
    /// picture), an ABSOLUTE https URL the PMS photo transcoder renders. `None` when the answer has
    /// no usable one; the catalog page does not read it.
    pub cover_art: Option<String>,
    /// What the Detail page of a title no server holds draws beyond the list row (discussion #1659),
    /// all from the same answer: [`CatalogPage`].
    pub page: CatalogPage,
}

/// **One hub of a discover title's `/related` list** (discussion #1659): which hub it is
/// (`hubIdentifier`: `similarTitles`, `collection-<id>`, `more-from-credits`, `extras`, `studio`, ...),
/// the heading the service gives it, and the relative `key` its titles are read from. Measured live on
/// 2026-12-30: the list carries no titles of its own (every hub is `size` 0 with `more`), so a hub
/// shown is one more read of its `key` ([`AccountClient::catalog_hub`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelatedHub {
    pub identifier: String,
    pub title: String,
    pub key: String,
}

/// **The rest of the discover record the Detail page draws**: the art, the clearLogo, the credits,
/// the review scores and the copy lines. Every image is an ABSOLUTE https URL (image.tmdb.org,
/// metadata-static.plex.tv) a reachable server's photo transcoder renders; a field the answer drifted
/// on is empty, never a failure (the title and the id are the only things a read fails on).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogPage {
    /// `art`, else the `background` entry of `Image[]`.
    pub art: Option<String>,
    /// The `clearLogo` entry of `Image[]`.
    pub logo: Option<String>,
    pub tagline: Option<String>,
    pub studio: Option<String>,
    /// `Role[]` in the service's order (it is billing order), each with its character.
    pub cast: Vec<CatalogCredit>,
    pub directors: Vec<CatalogCredit>,
    pub writers: Vec<CatalogCredit>,
    /// `Rating[]` as the service sent it: `(image, value, type)`, e.g.
    /// `("rottentomatoes://image.rating.ripe", 9.2, "critic")`.
    pub ratings: Vec<(String, f64, String)>,
}

/// One credit of a discover record: the person's name, the character or job (`role`), the
/// headshot (an absolute URL, empty when none) and the person's discover id (24 hex digits).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogCredit {
    pub name: String,
    pub role: String,
    pub thumb: String,
    pub id: String,
}

/// Why a watchlist call did not produce its answer. HTTP statuses map to the named variants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchlistError {
    /// 304: the page-0 `If-None-Match` validator still matches, so the list is unchanged. Carries
    /// no body, and is not logged as a failure.
    NotModified,
    /// 400: a malformed request (a page Size over 100, a bad id).
    BadRequest,
    /// 401: the token is missing or refused.
    Unauthorized,
    /// 404: no such item or list variant.
    NotFound,
    /// No answer: offline, TLS, timeout.
    Transport,
    /// The request was refused before hitting the wire: either a `devtriggers` build blocked a
    /// WRITE (neither discover stand-in nor live switch armed) or a READ on a dev-token boot (no
    /// stand-in armed), or `AccountClient::headers_for` rejected an unapproved request origin.
    Refused,
    /// A 2xx whose body this module could not read.
    Unreadable,
    /// Any other non-2xx status.
    Other(u16),
}

/// A request as the transport sees it. Carries no credential: the live transport adds the
/// identity headers and the token itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchRequest {
    /// `"GET"` or `"PUT"`.
    pub method: &'static str,
    /// Absolute URL, base from [`discover`].
    pub url: String,
    /// `If-None-Match` value: only the default-order list's page 0 ever sets it (NET1).
    pub if_none_match: Option<String>,
}

/// A transport answer: status and raw body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchResponse {
    pub status: u16,
    pub body: Vec<u8>,
    /// The response's `ETag` header, verbatim (`net::Resp::etag`).
    pub etag: Option<String>,
}

/// The injectable request closure every call takes (tests pass a canned one; production passes
/// [`AccountClient::watchlist_transport`]).
pub type WatchTransport<'a> = &'a mut dyn FnMut(&WatchRequest) -> Result<WatchResponse, WatchlistError>;

#[cfg(feature = "devtriggers")]
plx_base::devtrig::latched_flag!(
    /// **The owner's live switch** (`plxnative-watchlist-live` in the install's runtime root, on the
    /// television `/tmp/com.beb.plxnative.debug/`): a `devtriggers` build writes to the real service
    /// while it exists. Off by default, read ONCE at boot ([`announce_live_writes`]), so the owner
    /// creates it and relaunches; `/tmp` does not survive a reboot, and `tools/tv-session.sh up` and
    /// `tests/run.py` sweep every `plxnative-*` trigger, so any agent run turns it off again. **No agent
    /// creates this file unless the owner asks for it in that session** (AGENTS.md;
    /// `.claude/hooks/watchlist-live-guard.py` refuses a command that would).
    fn live_armed = "watchlist-live";
);
#[cfg(not(feature = "devtriggers"))]
fn live_armed() -> bool {
    false
}

/// BOOT: log once that the live switch is on, so an event log always says whether a debug build
/// could write to the real Watchlist. Silent without the trigger, and in a release build.
/// The body is gated on its own so the trigger's name never ships in a release binary
/// (`ci/check-package.py` grades a shipped `plxnative-*` name as dev triggers compiled in).
pub fn announce_live_writes() {
    #[cfg(feature = "devtriggers")]
    if live_armed() {
        plx_base::eventlog::log("watchlist: LIVE writes enabled by trigger (plxnative-watchlist-live)");
    }
}

/// The dev-build failsafe: a `devtriggers` build must never write to the real service unasked, so
/// a `PUT` is refused unless the loopback stand-in is armed (which then takes the write: it is
/// [`discover`]'s base) or the owner's live switch is on ([`live_armed`]). Release builds always write.
fn permit_write(method: &str, devtriggers_build: bool, armed: bool, live: bool) -> Result<(), WatchlistError> {
    if method == "PUT" && devtriggers_build && !armed && !live {
        return Err(WatchlistError::Refused);
    }
    Ok(())
}

/// Was the LAST write this process tried refused by the dev-build failsafe? Set by a refusal,
/// cleared by a write that went out. Only a `devtriggers` build refuses, so a release build always
/// answers `false`; the Watchlist page's debug cue reads it (the app feed polls it under
/// `cfg(feature = "devtriggers")`).
static LAST_WRITE_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// See [`LAST_WRITE_REFUSED`].
pub fn last_write_refused() -> bool {
    LAST_WRITE_REFUSED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The log line for a write that went out: endpoint SHAPE and status (or no answer), `LIVE` in
/// front when the owner's switch let a dev build send it. Never the id, the query or a header.
fn write_line(url: &str, outcome: Result<u16, ()>, live: bool) -> String {
    let shape = endpoint_shape(url);
    let tag = if live { "LIVE " } else { "" };
    match outcome {
        Ok(status) => format!("watchlist: {tag}PUT {shape} -> HTTP {status}"),
        Err(()) => format!("watchlist: {tag}PUT {shape} -> no answer"),
    }
}

/// The log line for a call that did not succeed: method, endpoint SHAPE (ids folded, query
/// dropped) and status. Never the query, the id or any header, so it cannot carry the token.
fn failure_line(method: &str, url: &str, outcome: Result<u16, ()>) -> String {
    let shape = endpoint_shape(url);
    match outcome {
        Ok(status) => format!("watchlist: {method} {shape} -> HTTP {status}"),
        Err(()) => format!("watchlist: {method} {shape} -> no answer"),
    }
}

/// A catalog id is exactly 24 hex digits. Anything else never reaches a URL.
fn is_hex_id(s: &str) -> bool {
    s.len() == 24 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A related hub's key as the service spells it: `/library/metadata/<24 hex>/<hub>`, the hub one
/// path segment of letters, digits and `-` (`similarTitles`, `collection-5f1b3227bcb821004187accd`).
fn is_hub_key(key: &str) -> bool {
    let Some((hex, hub)) = key.strip_prefix("/library/metadata/").and_then(|rest| rest.split_once('/')) else {
        return false;
    };
    is_hex_id(hex) && !hub.is_empty() && hub.len() <= 64 && hub.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A `/related` body: every `Hub` that names itself and a key [`is_hub_key`] accepts, in wire order.
fn related_from(response: &WatchResponse) -> Result<Vec<RelatedHub>, WatchlistError> {
    let body = parse(response)?;
    let hubs: &[Value] = container(&body)?.get("Hub").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    Ok(hubs.iter()
        .filter_map(|hub| Some(RelatedHub {
            identifier: text(hub, "hubIdentifier")?,
            title: text(hub, "title").unwrap_or_default(),
            key: text(hub, "key").filter(|k| is_hub_key(k))?,
        }))
        .collect())
}

/// Run one request through the transport and map the status to a typed answer: 2xx yields the
/// response, everything else its [`WatchlistError`]. Failures are logged by shape.
fn call(req: WatchTransport, method: &'static str, url: String) -> Result<WatchResponse, WatchlistError> {
    call_if_none_match(req, method, url, None)
}

/// [`call`] with an `If-None-Match` validator. A 304 is the answer the validator asked for, so it
/// maps to [`WatchlistError::NotModified`] without a failure line.
fn call_if_none_match(req: WatchTransport, method: &'static str, url: String, if_none_match: Option<String>)
    -> Result<WatchResponse, WatchlistError>
{
    let request = WatchRequest { method, url, if_none_match };
    match req(&request) {
        Ok(response) if (200..300).contains(&response.status) => Ok(response),
        Ok(response) => {
            if response.status != 304 {
                plx_base::eventlog::log(&failure_line(method, &request.url, Ok(response.status)));
            }
            Err(match response.status {
                304 => WatchlistError::NotModified,
                400 => WatchlistError::BadRequest,
                401 => WatchlistError::Unauthorized,
                404 => WatchlistError::NotFound,
                other => WatchlistError::Other(other),
            })
        }
        Err(e) => {
            if e != WatchlistError::Refused {
                plx_base::eventlog::log(&failure_line(method, &request.url, Err(())));
            }
            Err(e)
        }
    }
}

/// Account identity and destination-scoped token, plus the page-0 validator when present.
fn request_headers(client: &AccountClient, req: &WatchRequest) -> Option<Vec<String>> {
    let mut headers = client.headers_for(&req.url)?;
    if let Some(tag) = &req.if_none_match {
        headers.push(format!("If-None-Match: {tag}"));
    }
    Some(headers)
}

fn parse(response: &WatchResponse) -> Result<Value, WatchlistError> {
    serde_json::from_slice(&response.body).map_err(|_| WatchlistError::Unreadable)
}

/// `MediaContainer` of a decoded body; its absence is a drifted body, not an empty list.
fn container(body: &Value) -> Result<&Value, WatchlistError> {
    body.get("MediaContainer").filter(|c| c.is_object()).ok_or(WatchlistError::Unreadable)
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

fn int(v: &Value, key: &str) -> Option<i64> {
    match v.get(key)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn float(v: &Value, key: &str) -> Option<f32> {
    match v.get(key)? {
        Value::Number(n) => n.as_f64().map(|f| f as f32),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The first usable `coverArt` of an entry's `Image[]`: an entry whose `type` is exactly `coverArt`
/// and whose `url` is an absolute `http(s)` URL (Discover spells these absolute; a server-relative
/// path would name no host the transcoder could fetch it from). Anything else (no `Image`, not an
/// array, an unusable entry) is `None`: the cover is an extra, so drift costs it and nothing more.
fn cover_art_of(entry: &Value) -> Option<String> {
    entry.get("Image")?.as_array()?.iter()
        .filter(|image| image.get("type").and_then(Value::as_str) == Some("coverArt"))
        .filter_map(|image| text(image, "url"))
        .find(|url| url.starts_with("https://") || url.starts_with("http://"))
}

/// The absolute image of `Image[]` of type `kind`, if the answer carries one.
fn image_of(entry: &Value, kind: &str) -> Option<String> {
    entry.get("Image")?.as_array()?.iter()
        .filter(|image| image.get("type").and_then(Value::as_str) == Some(kind))
        .filter_map(|image| text(image, "url"))
        .find(|url| url.starts_with("https://") || url.starts_with("http://"))
}

/// An absolute image URL, or nothing: the page renders only what a server's photo transcoder can
/// fetch by URL.
fn absolute(url: Option<String>) -> Option<String> {
    url.filter(|u| u.starts_with("https://") || u.starts_with("http://"))
}

/// The credits of array `key` (`Role`, `Director`, `Writer`) in the service's order, without the
/// nameless rows.
fn credits_of(entry: &Value, key: &str) -> Vec<CatalogCredit> {
    entry.get(key).and_then(Value::as_array).map(|rows| rows.iter().filter_map(|row| {
        let name = text(row, "tag")?;
        let id = text(row, "id").filter(|id| is_hex_id(id)).unwrap_or_default();
        Some(CatalogCredit {
            name,
            role: text(row, "role").unwrap_or_default(),
            thumb: absolute(text(row, "thumb")).unwrap_or_default(),
            id,
        })
    }).collect()).unwrap_or_default()
}

/// The page half of a discover record ([`CatalogPage`]). Shape drift costs the field.
fn page_of(entry: &Value) -> CatalogPage {
    let ratings = entry.get("Rating").and_then(Value::as_array).map(|rows| rows.iter().filter_map(|row| {
        let value = row.get("value").and_then(Value::as_f64)?;
        Some((text(row, "image")?, value, text(row, "type").unwrap_or_default()))
    }).collect()).unwrap_or_default();
    CatalogPage {
        art: absolute(text(entry, "art")).or_else(|| image_of(entry, "background")),
        logo: image_of(entry, "clearLogo"),
        tagline: text(entry, "tagline"),
        studio: text(entry, "studio"),
        cast: credits_of(entry, "Role"),
        directors: credits_of(entry, "Director"),
        writers: credits_of(entry, "Writer"),
        ratings,
    }
}

/// One `Metadata` entry as a [`WatchItem`]. Shape drift costs the field; an entry whose id cannot
/// be recovered (no usable `ratingKey`, no `plex://` guid to take it from) is skipped because
/// nothing could act on it. `fallback_hex` is the id the caller asked for.
fn item_from(v: &Value, fallback_hex: Option<&str>) -> Option<WatchItem> {
    let kind = text(v, "type").map(|t| match t.as_str() {
        "movie" => WatchKind::Movie,
        "show" => WatchKind::Show,
        _ => WatchKind::Other,
    });
    let guid = text(v, "guid");
    let from_guid = guid.as_deref().and_then(|g| g.strip_prefix("plex://")).and_then(|r| r.rsplit('/').next());
    let hex = text(v, "ratingKey").filter(|h| is_hex_id(h))
        .or_else(|| from_guid.filter(|h| is_hex_id(h)).map(str::to_string))
        .or_else(|| fallback_hex.filter(|h| is_hex_id(h)).map(str::to_string))?;
    let guid = guid.filter(|g| g.starts_with("plex://")).or_else(|| match kind {
        Some(WatchKind::Movie) => Some(format!("plex://movie/{hex}")),
        Some(WatchKind::Show) => Some(format!("plex://show/{hex}")),
        _ => None,
    })?;
    Some(WatchItem {
        hex,
        guid,
        kind,
        title: text(v, "title"),
        title_sort: text(v, "titleSort"),
        year: int(v, "year").and_then(|y| i32::try_from(y).ok()),
        added_at: int(v, "watchlistedAt"),
        originally_available: text(v, "originallyAvailableAt"),
        rating: float(v, "rating"),
        summary: text(v, "summary"),
        thumb: text(v, "thumb"),
    })
}

/// A list body: the usable items, the raw entry count (paging follows the wire, not the filter)
/// and the container's `totalSize`.
fn list_from(response: &WatchResponse, start: u32) -> Result<(WatchPage, usize), WatchlistError> {
    let body = parse(response)?;
    let c = container(&body)?;
    let entries: &[Value] = c.get("Metadata").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let items = entries.iter().filter_map(|e| item_from(e, None)).collect();
    let total = int(c, "totalSize").and_then(|t| u32::try_from(t).ok());
    let raw = u32::try_from(entries.len()).unwrap_or(u32::MAX);
    Ok((WatchPage { items, total, start, raw, etag: response.etag.clone() }, entries.len()))
}

/// A catalog search body: every group's `SearchResult[*].Metadata`, flattened in wire order (Plex's
/// relevance order, fuzzy foreign-language matches included), as [`WatchItem`]s. Only movies and
/// shows are kept (a person, an episode or any other kind is dropped, as is an entry with no usable
/// id), and a title met twice keeps its first place. `Metadata` is an object on the wire; an array
/// there is read entry by entry, so shape drift costs nothing. A body with no `MediaContainer` is
/// [`WatchlistError::Unreadable`]; one with no `SearchResults` is an answer with no hits.
fn search_from(response: &WatchResponse) -> Result<Vec<WatchItem>, WatchlistError> {
    let body = parse(response)?;
    let groups: &[Value] = container(&body)?.get("SearchResults").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let entries = groups.iter()
        .filter_map(|group| group.get("SearchResult").and_then(Value::as_array))
        .flatten()
        .filter_map(|result| result.get("Metadata"))
        .flat_map(|metadata| match metadata {
            Value::Array(list) => list.iter().collect::<Vec<_>>(),
            other => vec![other],
        });
    let mut seen = std::collections::HashSet::new();
    Ok(entries
        .filter_map(|entry| item_from(entry, None))
        .filter(|item| matches!(item.kind, Some(WatchKind::Movie | WatchKind::Show)))
        .filter(|item| seen.insert(item.hex.clone()))
        .collect())
}

impl AccountClient {
    /// The live transport for this client: libcurl HTTPS with the account headers and token.
    /// A `devtriggers` build REFUSES a `PUT` with [`WatchlistError::Refused`] unless the
    /// discover stand-in or the owner's live switch is armed ([`permit_write`]); a write that goes
    /// out logs its status ([`write_line`]).
    pub fn watchlist_transport(&self) -> impl FnMut(&WatchRequest) -> Result<WatchResponse, WatchlistError> + '_ {
        move |req: &WatchRequest| -> Result<WatchResponse, WatchlistError> {
            // A READ is gated the way a person-page read is (`account::permit_read`): a dev-token
            // boot with no stand-in armed never dials the real provider.
            if req.method == "GET" && !discover_read_allowed(&req.url) {
                return Err(WatchlistError::Refused);
            }
            let dev = cfg!(feature = "devtriggers");
            let (armed, live) = (stand_in_armed(), live_armed());
            if let Err(e) = permit_write(req.method, dev, armed, live) {
                plx_base::eventlog::log(&format!(
                    "watchlist: {} {} refused (dev build: neither the discover stand-in nor the live switch is armed)",
                    req.method, endpoint_shape(&req.url)));
                LAST_WRITE_REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);
                return Err(e);
            }
            let Some(headers) = request_headers(self, req) else {
                return Err(WatchlistError::Refused);
            };
            let write = req.method == "PUT";
            let body = write.then_some(b"".as_slice());
            let response = plx_net::net::request_evidence(&req.url, &headers, req.method, body,
                plx_net::net::API, false, Some(crate::http::MAX_API_BODY_BYTES), None);
            note_response_contact(&req.url, &response);
            if write {
                LAST_WRITE_REFUSED.store(false, std::sync::atomic::Ordering::Relaxed);
                let status = match &response {
                    Ok(r) => Ok(r.status),
                    Err(f) => f.status.ok_or(()),
                };
                plx_base::eventlog::log(&write_line(&req.url, status, dev && live && !armed));
            }
            match response {
                Ok(r) => Ok(WatchResponse { status: r.status, body: r.body, etag: r.etag }),
                // A refusal whose body did not finish is still an authoritative status; a 2xx
                // that did not finish is not an answer.
                Err(f) => match f.status {
                    Some(status) if !(200..300).contains(&status) => Ok(WatchResponse { status, body: Vec::new(), etag: None }),
                    _ => Err(WatchlistError::Transport),
                },
            }
        }
    }

    /// One page of the default-order list (`start` 0-based, `size` clamped to [`MAX_PAGE`]).
    /// `if_none_match` is the `ETag` of the last complete read of this list; it is sent on page 0
    /// ONLY (a 304 on a later page is unverified against the service), and a 304 answers
    /// `Err(`[`WatchlistError::NotModified`]`)`. On a 200, [`WatchPage::etag`] is the validator for
    /// the next read.
    pub fn watchlist_page(&self, start: u32, size: u32, if_none_match: Option<&str>, req: WatchTransport)
        -> Result<WatchPage, WatchlistError>
    {
        let validator = if_none_match.filter(|_| start == 0).map(str::to_owned);
        self.list_page("all", start, size, validator, req).map(|(page, _)| page)
    }

    /// The `released` variant of the list (items already released), all pages folded in. The
    /// server's own answer ends it: `start` reaching `totalSize`, a short page, or an empty one
    /// (an empty page is also the loop-safety stop: `start` advances by the raw count, so a page
    /// that advances nothing never repeats).
    pub fn watchlist_released(&self, req: WatchTransport) -> Result<Vec<WatchItem>, WatchlistError> {
        let mut out = Vec::new();
        let mut start = 0;
        loop {
            let (page, raw) = self.list_page("released", start, MAX_PAGE, None, &mut *req)?;
            let total = page.total;
            out.extend(page.items);
            start += raw as u32;
            if raw == 0 || raw < MAX_PAGE as usize || total.is_some_and(|t| start >= t) {
                break;
            }
        }
        Ok(out)
    }

    /// `userState` for one item; accepts the array form (discover) or the object form.
    pub fn user_state(&self, hex: &str, req: WatchTransport) -> Result<UserState, WatchlistError> {
        if !is_hex_id(hex) {
            return Err(WatchlistError::BadRequest);
        }
        let response = call(req, "GET", format!("{}/library/metadata/{hex}/userState", discover()))?;
        let body = parse(&response)?;
        let state = container(&body)?.get("UserState").ok_or(WatchlistError::Unreadable)?;
        let state = match state {
            Value::Array(a) => a.first(),
            Value::Object(_) => Some(state),
            _ => return Err(WatchlistError::Unreadable),
        };
        Ok(UserState { watchlisted_at: state.and_then(|s| int(s, "watchlistedAt")) })
    }

    /// A Discover-only item's metadata, for the catalog page.
    pub fn catalog_item(&self, hex: &str, req: WatchTransport) -> Result<CatalogItem, WatchlistError> {
        if !is_hex_id(hex) {
            return Err(WatchlistError::BadRequest);
        }
        let response = call(req, "GET", format!("{}/library/metadata/{hex}", discover()))?;
        let body = parse(&response)?;
        let entry = container(&body)?.get("Metadata").and_then(Value::as_array).and_then(|a| a.first())
            .ok_or(WatchlistError::Unreadable)?;
        let item = item_from(entry, Some(hex)).ok_or(WatchlistError::Unreadable)?;
        let genres = entry.get("Genre").and_then(Value::as_array)
            .map(|g| g.iter().filter_map(|t| text(t, "tag")).collect()).unwrap_or_default();
        Ok(CatalogItem {
            item,
            genres,
            content_rating: text(entry, "contentRating"),
            duration_ms: int(entry, "duration"),
            cover_art: cover_art_of(entry),
            page: page_of(entry),
        })
    }

    /// Plex's own catalog (Discover) for `query`, movies and shows: `GET /library/search` with
    /// `searchProviders=discover`, read through `req` (production passes
    /// [`AccountClient::watchlist_transport`], the Watchlist's gated transport). Measured live on
    /// 2026-12-28: one `SearchResults` group ("More Ways To Watch") in relevance order; `limit`
    /// counts in total with a floor of 10; the service does not page (`X-Plex-Container-Start` and
    /// `-Size` are ignored), so `limit` is the whole answer. The token is not required by the
    /// service, and the request carries it anyway, as every call of this transport does. Logs name
    /// the endpoint shape only, never the query. See [`search_from`] for what is kept.
    pub fn catalog_search(&self, query: &str, limit: u32, req: WatchTransport) -> Result<Vec<WatchItem>, WatchlistError> {
        crate::alt!(_b => Ok(Vec::new())); // Plex's own catalog: another server's searches never go to plex.tv
        let path = QueryBuilder::new("/library/search")
            .str("query", query)
            .str("searchTypes", "movies,tv")
            .str("searchProviders", "discover")
            .int("limit", i64::from(limit))
            .build();
        search_from(&call(req, "GET", format!("{}{path}", discover()))?)
    }

    /// The related hubs of the discover title `hex`: `GET /library/metadata/<hex>/related`, read
    /// through `req` (production passes [`AccountClient::watchlist_transport`]). The list only names
    /// the hubs ([`RelatedHub`]); a hub with no identifier or no usable key is dropped.
    pub fn catalog_related(&self, hex: &str, req: WatchTransport) -> Result<Vec<RelatedHub>, WatchlistError> {
        if !is_hex_id(hex) {
            return Err(WatchlistError::BadRequest);
        }
        related_from(&call(req, "GET", format!("{}/library/metadata/{hex}/related", discover()))?)
    }

    /// The titles of one related hub, in the service's order: `GET <key>` on the discover provider,
    /// where `key` is a [`RelatedHub::key`]. Only a key of the shape the list gives
    /// (`/library/metadata/<hex>/<hub>`) is asked, so a drifted answer can never send the account's
    /// token to another path. Movies and shows only, each once (the catalog search's rule).
    pub fn catalog_hub(&self, key: &str, req: WatchTransport) -> Result<Vec<WatchItem>, WatchlistError> {
        if !is_hub_key(key) {
            return Err(WatchlistError::BadRequest);
        }
        let body = parse(&call(req, "GET", format!("{}{key}", discover()))?)?;
        let entries: &[Value] = container(&body)?.get("Metadata").and_then(Value::as_array).map_or(&[], Vec::as_slice);
        let mut seen = std::collections::HashSet::new();
        Ok(entries.iter()
            .filter_map(|entry| item_from(entry, None))
            .filter(|item| matches!(item.kind, Some(WatchKind::Movie | WatchKind::Show)))
            .filter(|item| seen.insert(item.hex.clone()))
            .collect())
    }

    /// `PUT /actions/addToWatchlist?ratingKey=<hex>`.
    pub fn watchlist_add(&self, hex: &str, req: WatchTransport) -> Result<(), WatchlistError> {
        self.write_action("addToWatchlist", hex, req)
    }

    /// `PUT /actions/removeFromWatchlist?ratingKey=<hex>`.
    pub fn watchlist_remove(&self, hex: &str, req: WatchTransport) -> Result<(), WatchlistError> {
        self.write_action("removeFromWatchlist", hex, req)
    }

    fn write_action(&self, action: &str, hex: &str, req: WatchTransport) -> Result<(), WatchlistError> {
        if !is_hex_id(hex) {
            return Err(WatchlistError::BadRequest);
        }
        call(req, "PUT", format!("{}/actions/{action}?ratingKey={hex}", discover())).map(|_| ())
    }

    fn list_page(&self, variant: &str, start: u32, size: u32, if_none_match: Option<String>, req: WatchTransport)
        -> Result<(WatchPage, usize), WatchlistError>
    {
        let size = size.clamp(1, MAX_PAGE);
        let order = if variant == "all" { "&sort=watchlistedAt:desc" } else { "" };
        let path = format!(
            "/library/sections/watchlist/{variant}?includeCollections=1&includeExternalMedia=1{order}");
        let url = format!("{}{}", discover(),
            paged_path(&path, PageReq { start: start as usize, size: size as usize }));
        list_from(&call_if_none_match(req, "GET", url, if_none_match)?, start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::account::REAL_DISCOVER as DISCOVER;

    const HEX: &str = "5d776824999c4a001f9a1b2c";
    const HEX2: &str = "5d776824999c4a001f9a1b2d";

    fn client() -> AccountClient {
        AccountClient::new("test-client", Some("TOKEN-SECRET-123"))
    }

    fn ok(body: &str) -> Result<WatchResponse, WatchlistError> {
        Ok(WatchResponse { status: 200, body: body.as_bytes().to_vec(), etag: None })
    }

    fn status(code: u16) -> Result<WatchResponse, WatchlistError> {
        Ok(WatchResponse { status: code, body: b"{}".to_vec(), etag: None })
    }

    /// Run `f` against a closure that answers `replies` in order and records every request.
    fn run<T>(replies: Vec<Result<WatchResponse, WatchlistError>>,
        f: impl FnOnce(&AccountClient, WatchTransport) -> T) -> (T, Vec<WatchRequest>)
    {
        let mut seen = Vec::new();
        let mut queue = replies.into_iter();
        let out = {
            let mut transport = |r: &WatchRequest| {
                seen.push(r.clone());
                queue.next().expect("more requests than canned replies")
            };
            f(&client(), &mut transport)
        };
        (out, seen)
    }

    fn list_body(hexes: &[&str], total: u32) -> String {
        let items: Vec<String> = hexes.iter().map(|h| format!(
            r#"{{"ratingKey":"{h}","guid":"plex://movie/{h}","type":"movie","title":"T {h}","year":1999,"watchlistedAt":1700000000}}"#)).collect();
        format!(r#"{{"MediaContainer":{{"size":{},"totalSize":{total},"Metadata":[{}]}}}}"#, hexes.len(), items.join(","))
    }


    fn tagged(body: &str, etag: &str) -> Result<WatchResponse, WatchlistError> {
        Ok(WatchResponse { status: 200, body: body.as_bytes().to_vec(), etag: Some(etag.to_owned()) })
    }

    #[test]
    fn page_zero_sends_if_none_match_when_given_one_and_nothing_otherwise() {
        let (_, seen) = run(vec![ok(&list_body(&[HEX], 1))], |c, t| c.watchlist_page(0, 100, Some("W/\"v1\""), t));
        assert_eq!(seen[0].if_none_match.as_deref(), Some("W/\"v1\""));
        let (_, seen) = run(vec![ok(&list_body(&[HEX], 1))], |c, t| c.watchlist_page(0, 100, None, t));
        assert_eq!(seen[0].if_none_match, None);
    }

    #[test]
    fn a_later_page_never_sends_if_none_match() {
        // 304 on a later page is unverified against the service, so the validator stays on page 0.
        let (_, seen) = run(vec![ok(&list_body(&[HEX], 1))], |c, t| c.watchlist_page(100, 100, Some("W/\"v1\""), t));
        assert_eq!(seen[0].if_none_match, None);
    }

    #[test]
    fn the_released_variant_never_sends_it() {
        let (_, seen) = run(vec![ok(&list_body(&[HEX], 1))], |c, t| c.watchlist_released(t));
        assert_eq!(seen[0].if_none_match, None);
    }

    #[test]
    fn a_304_with_an_empty_body_is_not_modified_not_unreadable() {
        let reply = Ok(WatchResponse { status: 304, body: Vec::new(), etag: Some("W/\"v1\"".into()) });
        let (out, _) = run(vec![reply], |c, t| c.watchlist_page(0, 100, Some("W/\"v1\""), t));
        assert_eq!(out, Err(WatchlistError::NotModified));
    }

    #[test]
    fn a_200_hands_back_its_etag_and_a_200_without_one_has_none() {
        let (out, _) = run(vec![tagged(&list_body(&[HEX], 1), "W/\"v2\"")], |c, t| c.watchlist_page(0, 100, None, t));
        assert_eq!(out.unwrap().etag.as_deref(), Some("W/\"v2\""));
        let (out, _) = run(vec![ok(&list_body(&[HEX], 1))], |c, t| c.watchlist_page(0, 100, None, t));
        assert_eq!(out.unwrap().etag, None);
    }

    #[test]
    fn the_live_transport_puts_the_validator_in_the_headers_it_hands_to_net() {
        let c = client();
        let url = format!("{DISCOVER}/library/sections/watchlist/all");
        let req = WatchRequest { method: "GET", url, if_none_match: Some("W/\"v1\"".into()) };
        assert!(request_headers(&c, &req).expect("approved origin").contains(&"If-None-Match: W/\"v1\"".to_string()));
        let req = WatchRequest { if_none_match: None, ..req };
        assert!(!request_headers(&c, &req).expect("approved origin").iter().any(|h| h.to_ascii_lowercase().starts_with("if-none-match")));
        let bad = WatchRequest { method: "GET", url: "https://evil.example/watchlist".into(), if_none_match: None };
        assert_eq!(request_headers(&c, &bad), None);
        assert_eq!(c.watchlist_transport()(&bad), Err(WatchlistError::Refused));
    }

    #[test]
    fn the_page_url_carries_the_paging_and_sort_params() {
        let (page, seen) = run(vec![ok(&list_body(&[HEX], 1))], |c, t| c.watchlist_page(200, 100, None, t));
        let page = page.unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].url, format!(
            "{}/library/sections/watchlist/all?includeCollections=1&includeExternalMedia=1&sort=watchlistedAt:desc&X-Plex-Container-Start=200&X-Plex-Container-Size=100",
            discover()));
        assert_eq!(seen[0].if_none_match, None);
        assert_eq!(page.start, 200);
        assert_eq!(page.total, Some(1));
        assert_eq!(page.items[0].hex, HEX);
        assert_eq!(page.items[0].added_at, Some(1_700_000_000));
        assert_eq!(page.items[0].year, Some(1999));
        assert_eq!(page.items[0].kind, Some(WatchKind::Movie));
    }

    #[test]
    fn the_raw_count_counts_entries_the_decoder_dropped() {
        // 100 entries, one without any usable id, no totalSize: paging must still see 100.
        let mut entries: Vec<String> = (1..100).map(|i| format!(
            r#"{{"ratingKey":"{i:024x}","guid":"plex://movie/{i:024x}","type":"movie","title":"T"}}"#)).collect();
        entries.push(r#"{"type":"movie","title":"No id"}"#.to_owned());
        let body = format!(r#"{{"MediaContainer":{{"size":100,"Metadata":[{}]}}}}"#, entries.join(","));
        let (page, _) = run(vec![ok(&body)], |c, t| c.watchlist_page(0, 100, None, t));
        let page = page.unwrap();
        assert_eq!(page.total, None);
        assert_eq!(page.items.len(), 99);
        assert_eq!(page.raw, 100);
    }

    #[test]
    fn a_page_size_over_the_limit_is_clamped_never_sent() {
        let (_, seen) = run(vec![ok(&list_body(&[], 0))], |c, t| c.watchlist_page(0, 500, None, t));
        assert!(seen[0].url.ends_with("X-Plex-Container-Size=100"), "{}", seen[0].url);
        let (_, seen) = run(vec![ok(&list_body(&[], 0))], |c, t| c.watchlist_page(0, 0, None, t));
        assert!(seen[0].url.ends_with("X-Plex-Container-Size=1"), "{}", seen[0].url);
    }

    #[test]
    fn the_released_list_folds_pages_and_stops_on_a_short_one() {
        let full: Vec<String> = (0..100).map(|i| format!("{i:024x}")).collect();
        let refs: Vec<&str> = full.iter().map(String::as_str).collect();
        let (out, seen) = run(vec![ok(&list_body(&refs, 101)), ok(&list_body(&[HEX], 101))],
            |c, t| c.watchlist_released(t));
        assert_eq!(out.unwrap().len(), 101);
        assert_eq!(seen.len(), 2);
        assert!(seen[0].url.contains("/library/sections/watchlist/released?"), "{}", seen[0].url);
        assert!(!seen[0].url.contains("sort="), "released is read unsorted: {}", seen[0].url);
        assert!(seen[0].url.contains("X-Plex-Container-Start=0&X-Plex-Container-Size=100"));
        assert!(seen[1].url.contains("X-Plex-Container-Start=100&X-Plex-Container-Size=100"));
    }

    fn full_page() -> Vec<String> {
        (0..100).map(|i| format!("{i:024x}")).collect()
    }

    #[test]
    fn the_released_list_follows_total_size_past_any_fixed_page_count() {
        let full = full_page();
        let refs: Vec<&str> = full.iter().map(String::as_str).collect();
        let body = list_body(&refs, 2500);
        let replies = (0..25).map(|_| ok(&body)).collect();
        let (out, seen) = run(replies, |c, t| c.watchlist_released(t));
        assert_eq!(out.unwrap().len(), 2500);
        assert_eq!(seen.len(), 25, "stops exactly when start reaches totalSize");
    }

    #[test]
    fn the_released_list_stops_on_an_empty_page_even_when_total_size_lies() {
        let full = full_page();
        let refs: Vec<&str> = full.iter().map(String::as_str).collect();
        let (out, seen) = run(vec![ok(&list_body(&refs, 100_000)), ok(&list_body(&[], 100_000))],
            |c, t| c.watchlist_released(t));
        assert_eq!(out.unwrap().len(), 100);
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn a_released_failure_on_a_later_page_fails_the_whole_read() {
        let full: Vec<String> = (0..100).map(|i| format!("{i:024x}")).collect();
        let refs: Vec<&str> = full.iter().map(String::as_str).collect();
        let (out, _) = run(vec![ok(&list_body(&refs, 150)), status(401)], |c, t| c.watchlist_released(t));
        assert_eq!(out, Err(WatchlistError::Unauthorized));
    }

    #[test]
    fn each_status_maps_to_its_typed_error() {
        for (code, want) in [(304, WatchlistError::NotModified), (400, WatchlistError::BadRequest),
            (401, WatchlistError::Unauthorized), (404, WatchlistError::NotFound),
            (503, WatchlistError::Other(503)), (403, WatchlistError::Other(403))]
        {
            let (out, _) = run(vec![status(code)], |c, t| c.watchlist_page(0, 100, None, t));
            assert_eq!(out, Err(want), "status {code}");
        }
    }

    #[test]
    fn a_200_is_read_and_a_transport_error_passes_through() {
        let (out, _) = run(vec![ok(&list_body(&[HEX, HEX2], 2))], |c, t| c.watchlist_page(0, 100, None, t));
        assert_eq!(out.unwrap().items.len(), 2);
        let (out, _) = run(vec![Err(WatchlistError::Transport)], |c, t| c.watchlist_page(0, 100, None, t));
        assert_eq!(out, Err(WatchlistError::Transport));
    }

    #[test]
    fn a_body_that_is_not_the_container_is_unreadable_not_empty() {
        for body in ["not json", "{}", r#"{"MediaContainer":[]}"#] {
            let (out, _) = run(vec![ok(body)], |c, t| c.watchlist_page(0, 100, None, t));
            assert_eq!(out, Err(WatchlistError::Unreadable), "{body}");
        }
        let (out, _) = run(vec![ok(r#"{"MediaContainer":{"size":0}}"#)], |c, t| c.watchlist_page(0, 100, None, t));
        assert_eq!(out.unwrap().items, Vec::new());
    }

    #[test]
    fn drifted_fields_cost_the_field_not_the_page() {
        let body = format!(r#"{{"MediaContainer":{{"totalSize":"3","Metadata":[
            {{"ratingKey":"{HEX}","guid":"plex://show/{HEX}","type":"show","title":7,"year":"2001","rating":"7.5","extra":{{"x":1}}}},
            {{"ratingKey":"12","title":"numeric key, no guid"}},
            {{"guid":"plex://movie/{HEX2}","type":"movie","year":null}},
            {{"ratingKey":"{HEX2}","type":"collection"}}
        ]}}}}"#);
        let (out, _) = run(vec![ok(&body)], |c, t| c.watchlist_page(0, 100, None, t));
        let page = out.unwrap();
        assert_eq!(page.total, Some(3));
        assert_eq!(page.items.len(), 2, "{:?}", page.items);
        assert_eq!(page.items[0].kind, Some(WatchKind::Show));
        assert_eq!(page.items[0].title, None);
        assert_eq!(page.items[0].year, Some(2001));
        assert_eq!(page.items[0].rating, Some(7.5));
        assert_eq!(page.items[1].hex, HEX2);
        assert_eq!(page.items[1].guid, format!("plex://movie/{HEX2}"));
        assert_eq!(page.items[1].year, None);
    }

    #[test]
    fn user_state_reads_the_array_form_and_the_object_form() {
        let array = format!(r#"{{"MediaContainer":{{"UserState":[{{"ratingKey":"{HEX}","type":"movie","viewCount":0,"watchlistedAt":1700000123}}]}}}}"#);
        let object = r#"{"MediaContainer":{"UserState":{"viewCount":1,"watchlistedAt":1700000456}}}"#;
        let bare = r#"{"MediaContainer":{"UserState":[{"viewCount":0}]}}"#;
        let empty = r#"{"MediaContainer":{"UserState":[]}}"#;
        for (body, want) in [(array.as_str(), Some(1_700_000_123)), (object, Some(1_700_000_456)), (bare, None), (empty, None)] {
            let (out, seen) = run(vec![ok(body)], |c, t| c.user_state(HEX, t));
            assert_eq!(out.unwrap().watchlisted_at, want, "{body}");
            assert_eq!(seen[0].method, "GET");
            assert_eq!(seen[0].url, format!("{}/library/metadata/{HEX}/userState", discover()));
        }
        let (out, _) = run(vec![ok(r#"{"MediaContainer":{}}"#)], |c, t| c.user_state(HEX, t));
        assert_eq!(out, Err(WatchlistError::Unreadable));
        let (out, _) = run(vec![status(404)], |c, t| c.user_state(HEX, t));
        assert_eq!(out, Err(WatchlistError::NotFound));
    }

    #[test]
    fn catalog_item_reads_the_item_and_its_extras() {
        let body = format!(r#"{{"MediaContainer":{{"Metadata":[{{"ratingKey":"{HEX}","guid":"plex://movie/{HEX}","type":"movie",
            "title":"A","contentRating":"PG","duration":5400000,"Genre":[{{"tag":"Drama"}},{{"tag":"Comedy"}},{{"id":3}}]}}]}}}}"#);
        let (out, seen) = run(vec![ok(&body)], |c, t| c.catalog_item(HEX, t));
        let item = out.unwrap();
        assert_eq!(seen[0].url, format!("{}/library/metadata/{HEX}", discover()));
        assert_eq!(item.item.hex, HEX);
        assert_eq!(item.genres, vec!["Drama", "Comedy"]);
        assert_eq!(item.content_rating.as_deref(), Some("PG"));
        assert_eq!(item.duration_ms, Some(5_400_000));
        let (out, _) = run(vec![ok(r#"{"MediaContainer":{"size":0}}"#)], |c, t| c.catalog_item(HEX, t));
        assert_eq!(out, Err(WatchlistError::Unreadable));
    }

    /// **The related list names its hubs and nothing else**: each hub's identifier, heading and key
    /// in wire order, and a hub whose key is not a `/library/metadata/<hex>/<hub>` path (absolute,
    /// another hex, a query) or that names no identifier is dropped. A bad id asks nothing.
    #[test]
    fn catalog_related_reads_the_hub_list_and_drops_a_key_it_would_not_ask() {
        let body = format!(r#"{{"MediaContainer":{{"size":5,"Hub":[
            {{"hubIdentifier":"similarTitles","title":"Titles You Might Like","key":"/library/metadata/{HEX}/similarTitles","size":0}},
            {{"hubIdentifier":"collection-5f1b3227bcb821004187accd","title":"Saga Collection","key":"/library/metadata/{HEX}/collection-5f1b3227bcb821004187accd"}},
            {{"hubIdentifier":"studio","title":"S","key":"https://elsewhere.example/library/metadata/{HEX}/studio"}},
            {{"hubIdentifier":"network","title":"N","key":"/library/metadata/{HEX}/network?x=1"}},
            {{"title":"nameless","key":"/library/metadata/{HEX}/extras"}}]}}}}"#);
        let (out, seen) = run(vec![ok(&body)], |c, t| c.catalog_related(HEX, t));
        assert_eq!(seen[0].url, format!("{}/library/metadata/{HEX}/related", discover()));
        assert_eq!(seen[0].method, "GET");
        let hubs = out.unwrap();
        assert_eq!(hubs.iter().map(|h| h.identifier.as_str()).collect::<Vec<_>>(),
            ["similarTitles", "collection-5f1b3227bcb821004187accd"]);
        assert_eq!(hubs[1].title, "Saga Collection");
        assert_eq!(hubs[0].key, format!("/library/metadata/{HEX}/similarTitles"));
        let (out, seen) = run(vec![], |c, t| c.catalog_related("../etc", t));
        assert_eq!((out, seen.len()), (Err(WatchlistError::BadRequest), 0));
    }

    /// **A hub's titles are its movies and shows, once each, in the service's order**, and only a key
    /// of the related list's own shape is ever asked (the account's token rides every request).
    #[test]
    fn catalog_hub_reads_movies_and_shows_and_asks_only_a_related_key() {
        let key = format!("/library/metadata/{HEX}/similarTitles");
        let body = format!(r#"{{"MediaContainer":{{"size":4,"Metadata":[
            {{"ratingKey":"{HEX2}","guid":"plex://show/{HEX2}","type":"show","title":"B","year":2001,"thumb":"https://image.example/b.jpg"}},
            {{"ratingKey":"{HEX}","guid":"plex://movie/{HEX}","type":"movie","title":"A"}},
            {{"ratingKey":"{HEX2}","guid":"plex://show/{HEX2}","type":"show","title":"B again"}},
            {{"ratingKey":"5d776824999c4a001f9a1b2e","type":"person","title":"P"}}]}}}}"#);
        let (out, seen) = run(vec![ok(&body)], |c, t| c.catalog_hub(&key, t));
        assert_eq!(seen[0].url, format!("{}{key}", discover()));
        let items = out.unwrap();
        assert_eq!(items.iter().map(|i| i.title.as_deref().unwrap()).collect::<Vec<_>>(), ["B", "A"]);
        assert_eq!((items[0].kind, items[0].year, items[0].thumb.as_deref()),
            (Some(WatchKind::Show), Some(2001), Some("https://image.example/b.jpg")));
        for bad in [format!("https://elsewhere.example/library/metadata/{HEX}/similarTitles"),
            format!("/library/metadata/{HEX}/similarTitles?token=x"), format!("/library/metadata/{HEX}/../x"),
            "/library/metadata/12/similarTitles".to_string(), format!("/library/metadata/{HEX}/")] {
            let (out, seen) = run(vec![], |c, t| c.catalog_hub(&bad, t));
            assert_eq!((out, seen.len()), (Err(WatchlistError::BadRequest), 0), "{bad}");
        }
        let (out, _) = run(vec![status(401)], |c, t| c.catalog_hub(&key, t));
        assert!(out.is_err(), "an anonymous read of a hub is refused by the service");
    }

    const COVER: &str = "https://metadata-static.plex.tv/a/plex/ab4a4e0e-798b-42dc-bc10-65219fdc54d7.jpg";

    fn catalog_body(extra: &str) -> String {
        format!(r#"{{"MediaContainer":{{"Metadata":[{{"ratingKey":"{HEX}","guid":"plex://movie/{HEX}","type":"movie",
            "title":"A","contentRating":"PG","duration":5400000,"Genre":[{{"tag":"Drama"}}]{extra}}}]}}}}"#)
    }

    /// **The page half of a discover record** (discussion #1659): the art, the clearLogo, the
    /// credits in billing order with their characters and discover ids, the review scores and the
    /// copy lines. A relative or nameless entry is dropped; nothing here fails the read.
    #[test]
    fn catalog_item_reads_the_page_the_detail_draws() {
        let person = "0123456789abcdef0123abcd";
        let extra = format!(r#","art":"https://image.example/art.jpg","tagline":"T","studio":"S",
            "Image":[{{"type":"clearLogo","url":"https://image.example/logo.png"}}],
            "Role":[{{"tag":"Lead","role":"Hero","thumb":"https://image.example/a.jpg","id":"{person}"}},
                    {{"tag":"Second","role":"Sidekick","thumb":"/library/relative.jpg","id":"7"}},{{"role":"No name"}}],
            "Director":[{{"tag":"Dee","thumb":"https://image.example/d.jpg","id":"{person}"}}],
            "Writer":[{{"tag":"Dee"}},{{"tag":"Wren"}}],
            "Rating":[{{"image":"rottentomatoes://image.rating.ripe","value":9.2,"type":"critic"}},{{"image":"x"}}]"#);
        let (out, _) = run(vec![ok(&catalog_body(&extra))], |c, t| c.catalog_item(HEX, t));
        let page = out.unwrap().page;
        assert_eq!(page.art.as_deref(), Some("https://image.example/art.jpg"));
        assert_eq!(page.logo.as_deref(), Some("https://image.example/logo.png"));
        assert_eq!((page.tagline.as_deref(), page.studio.as_deref()), (Some("T"), Some("S")));
        assert_eq!(page.cast.iter().map(|c| (c.name.as_str(), c.role.as_str())).collect::<Vec<_>>(),
            [("Lead", "Hero"), ("Second", "Sidekick")], "billing order, the nameless row dropped");
        assert_eq!(page.cast[0].id, person, "a discover person id is kept");
        assert_eq!(page.cast[1].id, "", "a numeric id is no discover person id");
        assert_eq!(page.cast[1].thumb, "", "a relative headshot is no URL a server can fetch");
        assert_eq!(page.directors[0].name, "Dee");
        assert_eq!(page.writers.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["Dee", "Wren"]);
        assert_eq!(page.ratings, [("rottentomatoes://image.rating.ripe".to_owned(), 9.2, "critic".to_owned())]);

        let (bare, _) = run(vec![ok(&catalog_body(""))], |c, t| c.catalog_item(HEX, t));
        assert_eq!(bare.unwrap().page, Default::default(), "an answer with none of it is an empty page, not a failure");
        let (fallback, _) = run(vec![ok(&catalog_body(r#","Image":[{"type":"background","url":"https://image.example/bg.jpg"}]"#))],
            |c, t| c.catalog_item(HEX, t));
        assert_eq!(fallback.unwrap().page.art.as_deref(), Some("https://image.example/bg.jpg"), "no `art`: the background image");
    }

    /// The cover is the `coverArt` entry of `Image[]` and nothing else: its neighbours (a poster,
    /// a square, the title-less background) are different pictures.
    #[test]
    fn catalog_item_reads_the_cover_art_from_the_image_array() {
        let image = format!(r#","Image":[
            {{"type":"background","url":"https://metadata-static.plex.tv/b.jpg","alt":"A"}},
            {{"type":"clearLogo","url":"https://metadata-static.plex.tv/l.png","alt":"A"}},
            {{"type":"coverPoster","url":"https://metadata-static.plex.tv/p.jpg","alt":"A"}},
            {{"type":"coverArt","url":"{COVER}","alt":"A"}},
            {{"type":"coverSquare","url":"https://metadata-static.plex.tv/s.jpg","alt":"A"}}]"#);
        let (out, _) = run(vec![ok(&catalog_body(&image))], |c, t| c.catalog_item(HEX, t));
        assert_eq!(out.unwrap().cover_art.as_deref(), Some(COVER));
    }

    /// A drifted `Image` is "no cover", never a failure: the catalog page's own rules (it needs
    /// the title and the id) are the only ones that fail a read.
    #[test]
    fn a_missing_or_drifted_image_array_is_no_cover_and_not_a_failure() {
        let plain = run(vec![ok(&catalog_body(""))], |c, t| c.catalog_item(HEX, t)).0.unwrap();
        assert_eq!(plain.cover_art, None, "no Image key");
        let reference = CatalogItem { cover_art: None, ..plain.clone() };
        for extra in [
            r#","Image":[]"#,
            r#","Image":null"#,
            r#","Image":"coverArt""#,
            r#","Image":{"type":"coverArt","url":"https://metadata-static.plex.tv/x.jpg"}"#,
            r#","Image":[{"type":"coverPoster","url":"https://metadata-static.plex.tv/p.jpg"}]"#,
            r#","Image":[{"type":"coverArt"}]"#,
            r#","Image":[{"type":"coverArt","url":""}]"#,
            r#","Image":[{"type":"coverArt","url":7}]"#,
            r#","Image":[{"type":"coverArt","url":"/library/metadata/1/art/9"}]"#,
            r#","Image":[{"type":"coverArt","url":"javascript:alert(1)"}]"#,
            r#","Image":[7,null,"x"]"#,
        ] {
            let got = run(vec![ok(&catalog_body(extra))], |c, t| c.catalog_item(HEX, t)).0
                .unwrap_or_else(|e| panic!("{extra}: {e:?}"));
            assert_eq!(got.cover_art, None, "{extra}");
            assert_eq!(got, reference, "{extra}: every other field is unchanged");
        }
        // An unusable first entry does not hide a good one after it.
        let image = format!(r#","Image":[{{"type":"coverArt","url":""}},{{"type":"coverArt","url":"{COVER}"}}]"#);
        let got = run(vec![ok(&catalog_body(&image))], |c, t| c.catalog_item(HEX, t)).0.unwrap();
        assert_eq!(got.cover_art.as_deref(), Some(COVER));
    }

    const HEX3: &str = "5d776824999c4a001f9a1b2e";

    /// A catalog search answer in the provider's shape (probed live 2026-12-28): one group, its
    /// `SearchResult[]` of `{score, Metadata}` in relevance order.
    fn search_body(results: &[String]) -> String {
        format!(r#"{{"MediaContainer":{{"suggestedTerms":[],"identifier":"tv.plex.provider.discover","size":{n},
            "SearchResults":[{{"id":"external","title":"More Ways To Watch","size":{n},"SearchResult":[{list}]}}]}}}}"#,
            n = results.len(), list = results.join(","))
    }

    fn search_hit(kind: &str, rating_key: &str, guid: &str, title: &str) -> String {
        format!(r#"{{"score":0.91,"Metadata":{{"ratingKey":"{rating_key}","guid":"{guid}","key":"/library/metadata/{rating_key}",
            "type":"{kind}","title":"{title}","year":2004,"thumb":"https://image.tmdb.org/t/p/original/poster.jpg",
            "art":"https://metadata-static.plex.tv/a/art.jpg","duration":5400000,"originallyAvailableAt":"2004-05-14",
            "Genre":[{{"tag":"Drama"}}],"addedAt":1100000000,"slug":"s","source":"provider://tv.plex.provider.metadata"}}}}"#)
    }

    /// The flattening rule: movies and shows in the wire's order, a fuzzy foreign-language match
    /// kept where Plex ranked it, an id recovered from the guid's tail, every other kind dropped,
    /// and a title met twice kept at its first place.
    #[test]
    fn a_catalog_search_keeps_movies_and_shows_in_wire_order_once_each() {
        let body = search_body(&[
            search_hit("movie", HEX, &format!("plex://movie/{HEX}"), "Mord in den Dünen"),
            search_hit("show", "", &format!("plex://show/{HEX2}"), "Shawn Walks"),
            search_hit("person", "5d776824999c4a001f9a1b2f", "plex://person/5d776824999c4a001f9a1b2f", "Wallace Shawn"),
            search_hit("episode", "5d776824999c4a001f9a1b30", "plex://episode/5d776824999c4a001f9a1b30", "Pilot"),
            search_hit("movie", HEX, &format!("plex://movie/{HEX}"), "Mord in den Dünen"),
            search_hit("movie", HEX3, &format!("plex://movie/{HEX3}"), "Wallace"),
        ]);
        let (out, seen) = run(vec![ok(&body)], |c, t| c.catalog_search("wallace", 20, t));
        let items = out.unwrap();
        assert_eq!(seen.len(), 1, "one request: the service does not page");
        assert_eq!(items.iter().map(|i| i.hex.as_str()).collect::<Vec<_>>(), [HEX, HEX2, HEX3]);
        assert_eq!(items[0].title.as_deref(), Some("Mord in den Dünen"));
        assert_eq!(items[0].kind, Some(WatchKind::Movie));
        assert_eq!(items[0].year, Some(2004));
        assert_eq!(items[0].thumb.as_deref(), Some("https://image.tmdb.org/t/p/original/poster.jpg"));
        assert_eq!(items[1].kind, Some(WatchKind::Show));
        assert_eq!(items[1].guid, format!("plex://show/{HEX2}"), "the id is the guid's tail");
    }

    #[test]
    fn a_catalog_search_with_no_hits_is_an_empty_answer_and_a_drifted_body_is_unreadable() {
        for body in [r#"{"MediaContainer":{"size":0}}"#, r#"{"MediaContainer":{"size":0,"SearchResults":[]}}"#,
            r#"{"MediaContainer":{"SearchResults":[{"id":"external","size":0}]}}"#,
            r#"{"MediaContainer":{"SearchResults":[{"SearchResult":[{"score":1},{"Metadata":7}]}]}}"#]
        {
            let (out, _) = run(vec![ok(body)], |c, t| c.catalog_search("wallace", 20, t));
            assert_eq!(out, Ok(Vec::new()), "{body}");
        }
        for body in ["not json", "{}", r#"{"MediaContainer":[]}"#, r#"{"SearchResults":[]}"#] {
            let (out, _) = run(vec![ok(body)], |c, t| c.catalog_search("wallace", 20, t));
            assert_eq!(out, Err(WatchlistError::Unreadable), "{body}");
        }
        let (out, _) = run(vec![status(401)], |c, t| c.catalog_search("wallace", 20, t));
        assert_eq!(out, Err(WatchlistError::Unauthorized));
        let (out, _) = run(vec![Err(WatchlistError::Refused)], |c, t| c.catalog_search("wallace", 20, t));
        assert_eq!(out, Err(WatchlistError::Refused), "the transport's read gate travels up");
    }

    /// The request: the discover base, the query percent-encoded, movies and shows from the
    /// discover provider only, and the limit; no validator. The token is in neither the request a
    /// transport sees nor the line a failure logs, and the query is not in that line either.
    #[test]
    fn a_catalog_search_asks_the_discover_provider_for_movies_and_shows() {
        let (_, seen) = run(vec![ok(&search_body(&[]))], |c, t| c.catalog_search("Mord in den Dünen", 20, t));
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].url, format!(
            "{}/library/search?query=Mord%20in%20den%20D%C3%BCnen&searchTypes=movies%2Ctv&searchProviders=discover&limit=20",
            discover()));
        assert_eq!(seen[0].if_none_match, None);
        let shown = format!("{:?}", seen[0]);
        assert!(!shown.contains("TOKEN-SECRET-123"), "{shown}");
        let line = failure_line("GET", &seen[0].url, Ok(401));
        assert_eq!(line, "watchlist: GET discover.provider.plex.tv/library/search -> HTTP 401");
        assert!(!line.contains("Mord") && !line.contains("TOKEN-SECRET-123"), "{line}");
    }

    #[test]
    fn add_and_remove_are_puts_to_their_action_urls() {
        let (out, seen) = run(vec![ok(r#"{"MediaContainer":{"size":0}}"#)], |c, t| c.watchlist_add(HEX, t));
        assert_eq!(out, Ok(()));
        assert_eq!((seen[0].method, seen[0].url.as_str()), ("PUT",
            format!("{}/actions/addToWatchlist?ratingKey={HEX}", discover()).as_str()));
        let (out, seen) = run(vec![ok(r#"{"MediaContainer":{"size":0}}"#)], |c, t| c.watchlist_remove(HEX, t));
        assert_eq!(out, Ok(()));
        assert_eq!((seen[0].method, seen[0].url.as_str()), ("PUT",
            format!("{}/actions/removeFromWatchlist?ratingKey={HEX}", discover()).as_str()));
        let (out, _) = run(vec![status(401)], |c, t| c.watchlist_add(HEX, t));
        assert_eq!(out, Err(WatchlistError::Unauthorized));
        let (out, _) = run(vec![status(404)], |c, t| c.watchlist_remove(HEX, t));
        assert_eq!(out, Err(WatchlistError::NotFound));
    }

    #[test]
    fn an_id_that_is_not_a_catalog_hex_never_reaches_the_transport() {
        for bad in ["", "12", "5d776824999c4a001f9a1b2", "5d776824999c4a001f9a1b2cc", "zd776824999c4a001f9a1b2c",
            "5d776824999c4a001f9a1b2c&x=1"]
        {
            let (a, seen) = run(vec![], |c, t| c.watchlist_add(bad, t));
            let (b, _) = run(vec![], |c, t| c.watchlist_remove(bad, t));
            let (c_, _) = run(vec![], |c, t| c.user_state(bad, t));
            let (d, _) = run(vec![], |c, t| c.catalog_item(bad, t));
            assert_eq!([a.err(), b.err(), c_.err(), d.err()], [const { Some(WatchlistError::BadRequest) }; 4], "{bad}");
            assert!(seen.is_empty());
        }
    }

    #[test]
    fn a_dev_build_refuses_a_write_unless_the_stand_in_or_the_live_switch_is_armed() {
        assert_eq!(permit_write("PUT", true, false, false), Err(WatchlistError::Refused), "the switch is off by default");
        assert_eq!(permit_write("PUT", true, true, false), Ok(()), "the stand-in takes the write");
        assert_eq!(permit_write("PUT", true, false, true), Ok(()), "the owner's live switch lets it out");
        assert_eq!(permit_write("PUT", true, true, true), Ok(()), "both armed: allowed, and the stand-in is the base");
        assert_eq!(permit_write("PUT", false, false, false), Ok(()), "release builds write");
        assert_eq!(permit_write("GET", true, false, false), Ok(()), "the WRITE gate never refuses a read (reads have their own, account::permit_read)");
        // The refusal travels up as the write's own error.
        let (out, _) = run(vec![Err(WatchlistError::Refused)], |c, t| c.watchlist_add(HEX, t));
        assert_eq!(out, Err(WatchlistError::Refused));
    }

    #[test]
    fn the_base_is_the_real_service_unless_a_dev_build_armed_a_loopback() {
        // No trigger exists in the test root, so the real base is in force and no write is armed.
        assert_eq!(discover(), DISCOVER);
        assert!(!stand_in_armed());
        assert!(!live_armed(), "the live switch is off unless its file exists");
    }

    /// The Watchlist and the person routes share ONE base: arming the stand-in for either moves
    /// both, and the Watchlist's write failsafe sees it.
    #[test]
    fn the_watchlist_reads_the_shared_base() {
        if !plx_base::devtrig::ENABLED {
            return;
        }
        plx_base::devtrig::with_private_triggers(|| {
            plx_base::devtrig::write_test_file("discover", "http://127.0.0.1:41999/");
            assert_eq!(discover(), "http://127.0.0.1:41999");
            assert!(stand_in_armed());
            let (_, seen) = run(vec![ok(&list_body(&[], 0))], |c, t| c.watchlist_page(0, 100, None, t));
            assert!(seen[0].url.starts_with("http://127.0.0.1:41999/library/sections/watchlist/all?"), "{}", seen[0].url);
        });
        // A redirected plex.tv carries its Discover along (the mock serves both on one listener).
        plx_base::devtrig::with_private_triggers(|| {
            plx_base::devtrig::write_test_file("plextv", "http://127.0.0.1:41998");
            assert_eq!(discover(), "http://127.0.0.1:41998");
            assert!(stand_in_armed());
        });
    }

    /// **Every request site** of the Watchlist builds its URL on the shared base: with the stand-in
    /// armed, the request each public method hands the transport sits on it. Spelling the real host
    /// (or any other base) in one of them turns this red; the tests above compare against
    /// `discover()` itself, which cannot see that.
    #[test]
    fn every_watchlist_request_site_is_built_on_the_armed_stand_in() {
        if !plx_base::devtrig::ENABLED {
            return;
        }
        const BASE: &str = "http://127.0.0.1:41999";
        let page = || ok(&list_body(&[], 0));
        plx_base::devtrig::with_private_triggers(|| {
            plx_base::devtrig::write_test_file("discover", BASE);
            let sites: Vec<(&str, Vec<WatchRequest>)> = vec![
                ("watchlist_page", run(vec![page()], |c, t| { let _ = c.watchlist_page(0, 100, None, t); }).1),
                ("watchlist_released", run(vec![page(), page(), page()], |c, t| { let _ = c.watchlist_released(t); }).1),
                ("user_state", run(vec![status(200)], |c, t| { let _ = c.user_state(HEX, t); }).1),
                ("catalog_item", run(vec![status(200)], |c, t| { let _ = c.catalog_item(HEX, t); }).1),
                ("watchlist_add", run(vec![status(200)], |c, t| { let _ = c.watchlist_add(HEX, t); }).1),
                ("watchlist_remove", run(vec![status(200)], |c, t| { let _ = c.watchlist_remove(HEX, t); }).1),
                ("catalog_search", run(vec![status(200)], |c, t| { let _ = c.catalog_search("harbor", 20, t); }).1),
            ];
            for (site, seen) in sites {
                assert!(!seen.is_empty(), "{site} made no request");
                for r in &seen {
                    assert!(r.url.starts_with(&format!("{BASE}/")), "{site}: {}", r.url);
                }
            }
        });
    }

    #[cfg(feature = "devtriggers")]
    #[test]
    fn account_override_uses_only_a_synthetic_token() {
        let client = client();
        for base in ["http://127.0.0.1:41999", "http://localhost:41999", DISCOVER] {
            let req = WatchRequest { method: "GET", url: format!("{base}/library/sections/watchlist/all"),
                if_none_match: Some("validator".to_string()) };
            let headers = request_headers(&client, &req).expect("approved or loopback base");
            let expected = if base == DISCOVER { "TOKEN-SECRET-123" } else { "mock-account-token" };
            assert!(headers.contains(&format!("X-Plex-Token: {expected}")));
            assert_eq!(headers.iter().filter(|h| h.starts_with("X-Plex-Token:")).count(), 1);
            assert!(headers.iter().any(|h| h == "If-None-Match: validator"));
        }
        let disallowed = WatchRequest {
            method: "GET",
            url: "https://evil.example/library/sections/watchlist/all".into(),
            if_none_match: None,
        };
        assert_eq!(request_headers(&client, &disallowed), None);
    }

    #[test]
    fn a_write_line_names_the_shape_and_status_and_marks_a_live_write() {
        let url = format!("{DISCOVER}/actions/removeFromWatchlist?ratingKey={HEX}&X-Plex-Token=abc");
        let live = write_line(&url, Ok(200), true);
        assert!(live.starts_with("watchlist: LIVE PUT "), "{live}");
        assert!(live.ends_with("-> HTTP 200"), "{live}");
        assert_eq!(write_line(&url, Err(()), false), live.replace("LIVE ", "").replace("HTTP 200", "no answer"));
        for line in [live, write_line(&url, Ok(401), false)] {
            assert!(!line.contains(HEX) && !line.contains("abc") && !line.contains('?'), "{line}");
        }
    }

    #[test]
    fn a_request_and_a_failure_line_carry_no_token_id_or_query() {
        // The request type has no credential field, so a closure cannot see (or log) the token.
        let client = client();
        let req = WatchRequest { method: "PUT", url: format!("{}/actions/addToWatchlist?ratingKey={HEX}", discover()),
            if_none_match: None };
        assert!(!format!("{req:?}").contains("TOKEN-SECRET-123"));
        // The token lives in the client's headers, which the log lines never format.
        assert!(client.headers_for(&req.url).expect("approved origin").iter().any(|h| h.contains("TOKEN-SECRET-123")));
        for line in [failure_line(req.method, &req.url, Ok(401)), failure_line(req.method, &req.url, Err(()))] {
            assert!(!line.contains("TOKEN-SECRET-123"), "{line}");
            assert!(!line.contains(HEX), "{line}");
            assert!(!line.contains("ratingKey"), "{line}");
            assert!(line.contains("addToWatchlist"), "{line}");
        }
        assert_eq!(failure_line("PUT", &req.url, Ok(401)),
            "watchlist: PUT discover.provider.plex.tv/actions/addToWatchlist -> HTTP 401");
        let page = failure_line("GET", &format!("{}/library/metadata/{HEX}/userState?X-Plex-Token=abc", discover()), Ok(404));
        assert_eq!(page, "watchlist: GET discover.provider.plex.tv/library/metadata/{id}/userState -> HTTP 404");
    }
}

//! The catalog page's data (plan §2.4 W6): the plex.tv discover record of a title no server holds
//! (`GET discover /library/metadata/<hex>`), and the page's membership answer. This module holds
//! the shared shapes, the I/O seam ([`CatalogIo`]: live in production, a script in tests) and the
//! mapping from the service's item to a [`CatalogRecord`]; `stores::catalog::CatalogStore` owns
//! the state, and its fetch is a job (`CatalogReq`, `finish_catalog_job`) that the application's
//! runner starts. The page's Related shelves are a second read (`catalog_related.rs`,
//! [`read_related`]), a job of their own (`CatalogRelatedReq`, `finish_catalog_related_job`).
//!
//! No title text appears in a `Debug` of these types' owners; the `Load` itself derives `Debug`
//! because the log scrubber treats `{:?}` of a page record as the screen's concern, so callers
//! must not format it into the event log.

use crate::metadata::Detail;
use crate::watchlist::model::Kind;
use crate::watchlist::WatchlistAuth;

use plx_plex::plex::watchlist::{CatalogItem, RelatedHub, WatchItem, WatchKind, WatchlistError};

/// Is the title on the signed-in profile's Watchlist? Read from `WatchlistStore` (never fetched by
/// the catalog store itself). `Unknown` while the list has not landed or plex.tv is unreachable:
/// the page then wears the Add face (the PUT is idempotent).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Membership {
    On,
    Off,
    #[default]
    Unknown,
}

/// What the status line says, and so which icon it wears (clock / circle-slash / server-slash / none).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CatalogStatus {
    /// Nothing to say: no icon.
    #[default]
    None,
    /// Not released yet: the clock icon (and the 'Coming <date>' line when `release_date` is set).
    ComingSoon,
    /// Released, and no reachable server holds a copy: the circle-slash icon.
    NotOnAnyServer,
    /// A copy was matched, and every server holding it is unreachable now: the server-slash icon
    /// and "Server offline" (the date says nothing of this; the Watchlist's tile state does).
    ServerOffline,
}

impl CatalogStatus {
    /// The status the title's tile on the Watchlist dictates, if it has one: `None` leaves the
    /// record's own date rule ([`record_of`]) standing (the title is not on the list read), or
    /// says nothing is to be said ([`Some`] of [`CatalogStatus::None`]: an `Unknown` tile, whose
    /// silent server never produces "on no server", and an `Available` one, which has a copy).
    pub fn of_tile(state: crate::watchlist::model::TileState) -> CatalogStatus {
        use crate::watchlist::model::TileState;
        match state {
            TileState::ComingSoon | TileState::ComingSoonMatched => CatalogStatus::ComingSoon,
            TileState::NotOnAnyServer => CatalogStatus::NotOnAnyServer,
            TileState::ServerOffline => CatalogStatus::ServerOffline,
            TileState::Available | TileState::Unknown => CatalogStatus::None,
        }
    }
}

/// The loaded record. Strings are empty, not optional, when the service sent none.
#[derive(Clone)]
pub struct CatalogRecord {
    pub title: String,
    pub year: Option<i32>,
    pub kind: Kind,
    pub summary: String,
    pub genres: Vec<String>,
    /// The discover item's art URL (absolute); empty when none. Proxied through a reachable PMS
    /// by the screen's image path, else the page draws a neutral ground.
    pub art_url: String,
    /// `originallyAvailableAt` as `YYYY-MM-DD`.
    pub release_date: Option<String>,
    pub status: CatalogStatus,
    /// The rest of the answer the Detail page draws: art, clearLogo, credits, scores, copy lines.
    pub page: plx_plex::plex::watchlist::CatalogPage,
    pub content_rating: Option<String>,
    pub duration_ms: Option<i64>,
    /// The record as the Detail page reads every item ([`catalog_detail`]), built once when the read
    /// lands: a pure function of the fields above and the title's id, and, once the related read is
    /// in too, the page's two Related shelves ([`CatalogRecord::set_related`]). It takes no part in
    /// equality or in `Debug`.
    pub detail: Detail,
}

impl CatalogRecord {
    /// The title's Related shelves ([`related_rows`]), put on the page the record is read as: the
    /// collection shelf and the Related row a server page draws from `/related`.
    pub fn set_related(&mut self, rows: crate::metadata::RelatedRows) {
        self.detail.collection = rows.collection;
        self.detail.related = rows.related;
        self.detail.related_tail = rows.tail;
    }
}

impl PartialEq for CatalogRecord {
    /// Every field the record was read from; [`CatalogRecord::detail`] is derived from them.
    fn eq(&self, other: &Self) -> bool {
        self.title == other.title && self.year == other.year && self.kind == other.kind
            && self.summary == other.summary && self.genres == other.genres && self.art_url == other.art_url
            && self.release_date == other.release_date && self.status == other.status && self.page == other.page
            && self.content_rating == other.content_rating && self.duration_ms == other.duration_ms
    }
}

impl std::fmt::Debug for CatalogRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogRecord")
            .field("title", &self.title).field("year", &self.year).field("kind", &self.kind)
            .field("status", &self.status).field("release_date", &self.release_date)
            .finish_non_exhaustive()
    }
}

/// Where the page's fetch stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Load {
    Loading,
    Loaded(Box<CatalogRecord>),
    /// The service answered and has no such title.
    NotFound,
    /// plex.tv could not be reached (or there is no account credential). The page says so; it
    /// reads again on resume or when uncovered (`Bridge::catalog_reread`), there is no control.
    Unreachable,
}

/// **What the Detail page of a title no server holds reads, for one frame** (discussion #1659): the
/// catalog store's record for the title it is about, the title's status and membership as the
/// Watchlist says them, and the server that renders its images. Borrowed from the two stores'
/// owner, as `MetadataView` is; the page never names a store.
#[derive(Clone, Copy)]
pub struct CatalogView<'a> {
    pub hex: Option<[u8; 12]>,
    pub load: &'a Load,
    /// The title's status as its tile on the Watchlist says it, when the list holds it; the record's
    /// own date rule otherwise ([`CatalogStatus::of_tile`]).
    pub tile: Option<CatalogStatus>,
    pub membership: Membership,
    /// The reachable server whose photo transcoder fetches the record's images (the Watchlist's
    /// `art_server`: current, then owned, then roster order); `None` draws the neutral ground.
    pub art_server: Option<plx_plex::plex::ServerId>,
    /// The title's Related shelves are still to land (their own read, after the record: a restore onto
    /// one of them waits for it, `detail::Page::related_pending`). False when none was asked.
    pub related_pending: bool,
}

impl<'a> CatalogView<'a> {
    /// The loaded record of the title this view is about, once its read has landed: what the About
    /// sheet over a catalog page reads, as the Collection's reads `collection::current()`.
    pub fn current(&self) -> Option<&'a CatalogRecord> {
        self.hex.as_ref().and_then(|hex| self.record(hex))
    }

    /// The loaded record of `hex`, if this view is about that title and its read has landed.
    pub fn record(&self, hex: &[u8; 12]) -> Option<&'a CatalogRecord> {
        match self.load {
            Load::Loaded(record) if self.hex.as_ref() == Some(hex) => Some(record),
            _ => None,
        }
    }

    /// Has the read of `hex` settled without a record (the service has no such title, or plex.tv
    /// could not be reached)?
    pub fn settled_empty(&self, hex: &[u8; 12]) -> bool {
        self.hex.as_ref() == Some(hex) && matches!(self.load, Load::NotFound | Load::Unreachable)
    }

    /// The status line of `hex`: the Watchlist tile's word for it when the list holds it, else the
    /// record's date rule.
    pub fn status(&self, hex: &[u8; 12]) -> CatalogStatus {
        let Some(record) = self.record(hex) else { return CatalogStatus::None };
        self.tile.unwrap_or(record.status)
    }
}

/// Everything the store asks of plex.tv. Production is [`LiveCatalogIo`].
pub trait CatalogIo: Send + Sync {
    /// WORKER THREAD: `GET discover /library/metadata/<hex>`.
    fn fetch(&self, auth: &WatchlistAuth, hex: &str) -> Result<CatalogItem, WatchlistError>;
    /// WORKER THREAD: `GET discover /library/metadata/<hex>/related`, the hubs the title has.
    fn related(&self, auth: &WatchlistAuth, hex: &str) -> Result<Vec<RelatedHub>, WatchlistError>;
    /// WORKER THREAD: the titles of one related hub, `GET discover <key>` ([`RelatedHub::key`]).
    fn hub(&self, auth: &WatchlistAuth, key: &str) -> Result<Vec<WatchItem>, WatchlistError>;
    /// Today as `YYYY-MM-DD` (UTC): what a release date is compared against.
    fn today(&self) -> Option<String>;
}

/// WORKER THREAD: which of `guids` (all of one `kind`) the server `sid` holds, each as
/// `(guid, the server's own card)`: the Watchlist's guid lookup (`Client::rows_by_guids`), its rows
/// read as every server row is (`pms::parse_item`). `Err` is a server that did not answer, never
/// "holds none". Production is [`LiveHeldRows`]; a test passes a script.
pub trait HeldRows {
    fn rows(&self, sid: plx_plex::plex::ServerId, kind: plx_plex::plex::GuidKind, guids: &[String])
        -> Result<Vec<(String, crate::pms::PmsMovie)>, plx_plex::plex::GuidLookupError>;
}

#[path = "catalog_ports.rs"]
mod ports;
pub use ports::{LiveCatalogIo, LiveHeldRows};

#[path = "catalog_related.rs"]
mod related;
pub use related::{read_related, related_rows, RelatedAnswer, SIMILAR_HUB};

/// The page's record from the service's item. The page opens for a title no reachable server
/// holds, so a released title reads "not on any server" and one whose date is still ahead reads
/// "coming soon"; a title with no date at all has nothing to say about release. `today` is
/// `YYYY-MM-DD`; when it is unknown a dated title is not called coming (the date still shows).
pub fn record_of(item: &CatalogItem, today: Option<&str>) -> CatalogRecord {
    let w = &item.item;
    let release_date = w.originally_available.clone().filter(|d| !d.is_empty());
    let status = match (&release_date, today) {
        // `YYYY-MM-DD` compares as text.
        (Some(d), Some(t)) if d.as_str() > t => CatalogStatus::ComingSoon,
        (Some(_), _) => CatalogStatus::NotOnAnyServer,
        (None, _) => CatalogStatus::None,
    };
    let mut record = CatalogRecord {
        title: w.title.clone().unwrap_or_default(),
        year: w.year,
        kind: if w.kind == Some(WatchKind::Show) { Kind::Show } else { Kind::Movie },
        summary: w.summary.clone().unwrap_or_default(),
        genres: item.genres.clone(),
        art_url: w.thumb.clone().unwrap_or_default(),
        release_date,
        status,
        page: item.page.clone(),
        content_rating: item.content_rating.clone(),
        duration_ms: item.duration_ms,
        detail: Detail::default(),
    };
    record.detail = catalog_detail(&w.hex, &w.guid, &record);
    record
}

/// **A title no server holds, as the Detail page reads every item** (discussion #1659): the
/// record's copy, art and credits in a [`Detail`], so the hero, the facts line, the ratings, the
/// people block and the Cast & Crew shelf read it the way they read a server's item.
///
/// It names no server: `sid` is [`ServerId::UNSET`](plx_plex::plex::ServerId::UNSET) and `rk` is
/// the title's 24-digit discover id, which no server's numeric rating key can equal, so nothing
/// that addresses a server item by `(sid, rk)` can mistake it for one. It has no file (`part` is
/// empty), no seasons, episodes or extras, and no watch state; its Related shelves come from their
/// own read, later ([`CatalogRecord::set_related`]). Its images are
/// the service's absolute URLs, which the page renders through a reachable server's photo
/// transcoder (`CatalogView::art_server`), never through `sid`.
pub fn catalog_detail(hex: &str, guid: &str, record: &CatalogRecord) -> Detail {
    let page = &record.page;
    let is_show = record.kind == Kind::Show;
    let guid = if guid.starts_with("plex://") {
        guid.to_owned()
    } else {
        format!("plex://{}/{hex}", if is_show { "show" } else { "movie" })
    };
    // The record's credits as the tags a server item's arrive as, so the cast, the "Directed by"
    // names and the crew fold are the server item's own (`metadata::cast_of`, `dedup_tags`,
    // `crew_of`). The discover person id is plex.tv's person guid, a server tag's `tagKey`.
    let tags = |credits: &[plx_plex::plex::watchlist::CatalogCredit]| -> Vec<plx_plex::plex::Tag> {
        credits
            .iter()
            .map(|c| plx_plex::plex::Tag {
                tag: c.name.clone(),
                role: c.role.clone(),
                thumb: c.thumb.clone(),
                tag_key: c.id.clone(),
                ..Default::default()
            })
            .collect()
    };
    let (cast, directors, writers) = (tags(&page.cast), tags(&page.directors), tags(&page.writers));
    Detail {
        sid: plx_plex::plex::ServerId::UNSET,
        rk: hex.to_owned(),
        guid,
        is_show,
        kind: if is_show { "show" } else { "movie" }.to_owned(),
        title: record.title.clone(),
        logo: page.logo.clone(),
        year: record.year.map_or(0, i64::from),
        rating: record.content_rating.clone().unwrap_or_default(),
        summary: record.summary.clone(),
        tagline: page.tagline.clone().unwrap_or_default(),
        aired: record.release_date.clone().unwrap_or_default(),
        dur_ms: record.duration_ms.unwrap_or(0),
        art: page.art.clone().unwrap_or_else(|| record.art_url.clone()),
        thumb: record.art_url.clone(),
        genres: record.genres.clone(),
        cast: crate::metadata::cast_of(&cast),
        directors: crate::metadata::dedup_tags(&directors),
        crew: crate::metadata::crew_of(&directors, &writers),
        ratings: crate::metadata::ratings_of(&page.ratings),
        ..Detail::default()
    }
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod catalog_tests;

#[cfg(test)]
#[path = "catalog_related_tests.rs"]
mod catalog_related_tests;

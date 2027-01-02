//! **Where a Detail page reads its title from.** Every read the page makes of its item and of the
//! fetch behind it goes through [`Page`], so the page has one place that says which store answers:
//! the metadata store ([`MetadataView`]) for a title a server holds, and for a title no server
//! holds (discussion #1659) the catalog store's [`CatalogView`], which the host publishes beside it
//! ([`MetadataLike::catalog`]). The page decides which one is its own (`DetailScreen::catalog`).

use plx_data::catalog::CatalogView;
use plx_data::metadata::{Detail, DetailSlot, MetadataView, PreplayPick};
use plx_machine::machine::Cx;
use plx_plex::plex::{MediaId, ServerId};

use crate::registry::MetadataLike;

/// The page's read side for one step or draw. `Copy`, like the view it wraps.
///
/// **A catalog page asks the catalog, never the metadata store.** The page of a title no server
/// holds is addressed by `(ServerId::UNSET, hex)` (`plx_data::catalog::catalog_detail`), an address
/// the metadata store never holds an item for. Every read below that takes a `(sid, rk)` answers
/// such an address from [`Self::catalog`]: the item is the catalog record's, the slot is its load,
/// and the questions only a server item has an answer to (a season loading, tracks, other copies,
/// picks) answer "none". So the page's 30-odd reads need no source of their own to stay right.
#[derive(Clone, Copy)]
pub struct Page<'a> {
    meta: MetadataView<'a>,
    catalog: Option<CatalogView<'a>>,
}

impl<'a> From<MetadataView<'a>> for Page<'a> {
    /// The metadata store alone: a host that publishes no catalog (the restore entries a server
    /// page's mount calls, the test hosts).
    fn from(meta: MetadataView<'a>) -> Self {
        Self { meta, catalog: None }
    }
}

/// The catalog id a page address names: `(UNSET, 24 hex digits)`, else `None` (a server item).
pub fn catalog_hex(sid: ServerId, rk: &str) -> Option<[u8; 12]> {
    if sid.is_set() {
        return None;
    }
    plx_data::watchlist::decode_hex(rk)
}

impl<'a> Page<'a> {
    /// The host's read side for this frame.
    pub fn of<H: MetadataLike>(cx: &Cx<'a, H>) -> Self {
        Self { meta: H::metadata(cx), catalog: H::catalog(cx) }
    }

    /// The catalog store's read, when the host publishes one.
    pub fn catalog(&self) -> Option<CatalogView<'a>> {
        self.catalog
    }

    /// **The server whose photo transcoder fetches the images of the item at `(sid, rk)`**: the item's
    /// own server for a server item, and for a catalog address (a title no server holds, whose art,
    /// logo and cast headshots are absolute catalog URLs) the catalog view's ranked art server (the
    /// Watchlist's `art_server`: current, then owned, then roster order). `None` for a catalog address
    /// with no reachable server: the page then draws no image, and never asks with `UNSET`.
    pub fn image_source(&self, sid: ServerId, rk: &str) -> Option<ServerId> {
        match catalog_hex(sid, rk) {
            Some(_) => self.catalog.and_then(|c| c.art_server).filter(|s| s.is_set()),
            None => Some(sid),
        }
    }

    /// The item at `(sid, rk)`: the catalog record of a catalog address, else the metadata store's
    /// current item when it is that address's.
    pub fn item(&self, sid: ServerId, rk: &str) -> Option<&'a Detail> {
        match catalog_hex(sid, rk) {
            Some(hex) => self.catalog.and_then(|c| c.record(&hex)).map(|r| &r.detail),
            None => self.meta.current().filter(|d| plx_plex::plex::same_item((d.sid, d.rk.as_str()), (sid, rk))),
        }
    }

    pub fn current(&self) -> Option<&'a Detail> {
        self.meta.current()
    }

    pub fn detail_slot(&self, sid: ServerId, rk: &str) -> DetailSlot<'a> {
        match catalog_hex(sid, rk) {
            Some(hex) => match (self.item(sid, rk), self.catalog.is_some_and(|c| c.settled_empty(&hex))) {
                (Some(d), _) => DetailSlot::Loaded(d),
                (None, true) => DetailSlot::Failed,
                (None, false) => DetailSlot::Waiting,
            },
            None => self.meta.detail_slot(sid, rk),
        }
    }

    /// `Some(true)` while a read of `(sid, rk)` is in flight, `Some(false)` once it settled, `None`
    /// when none was asked. A catalog address's read is the catalog store's.
    pub fn detail_request_status(&self, sid: ServerId, rk: &str) -> Option<bool> {
        match catalog_hex(sid, rk) {
            Some(hex) => match self.catalog.filter(|c| c.hex == Some(hex)) {
                Some(c) => Some(matches!(c.load, plx_data::catalog::Load::Loading)),
                None => None,
            },
            None => self.meta.detail_request_status(sid, rk),
        }
    }

    /// Are the Related shelves of the title at `(sid, rk)` still to land? A catalog address's come from
    /// their own read, after its record (`CatalogView::related_pending`); a server item's come with it,
    /// and its tail windows are the page's own to wait for.
    pub fn related_pending(&self, sid: ServerId, rk: &str) -> bool {
        catalog_hex(sid, rk).is_some_and(|hex| self.catalog.is_some_and(|c| c.hex == Some(hex) && c.related_pending))
    }

    pub fn detail_generation(&self) -> u32 {
        self.meta.detail_generation()
    }

    pub fn detail_loading(&self) -> bool {
        self.meta.detail_loading()
    }

    pub fn season_loading(&self) -> bool {
        self.meta.season_loading()
    }

    pub fn has_preplay_tracks(&self, sid: ServerId, rk: &str, version: Option<MediaId>) -> bool {
        catalog_hex(sid, rk).is_none() && self.meta.has_preplay_tracks(sid, rk, version)
    }

    pub fn alt_available(&self, sid: ServerId, rk: &str) -> bool {
        catalog_hex(sid, rk).is_none() && self.meta.alt_available(sid, rk)
    }

    pub fn picks_of(&self, sid: ServerId, rk: &str) -> Vec<PreplayPick> {
        if catalog_hex(sid, rk).is_some() {
            return Vec::new();
        }
        self.meta.picks_of(sid, rk)
    }
}

#[cfg(test)]
mod catalog_source_tests {
    use super::*;
    use plx_data::catalog::{CatalogStatus, CatalogView, Load, Membership};
    use plx_data::metadata::{Detail, DetailSlot};
    use plx_plex::plex::watchlist::{CatalogItem, WatchItem, WatchKind};

    const HEX: &str = "0123456789abcdef01234567";

    fn hex() -> [u8; 12] {
        plx_data::watchlist::decode_hex(HEX).unwrap()
    }

    fn record() -> plx_data::catalog::CatalogRecord {
        let item = CatalogItem {
            item: WatchItem { hex: HEX.into(), kind: Some(WatchKind::Movie), title: Some("Catalog Title".into()), ..Default::default() },
            ..Default::default()
        };
        plx_data::catalog::record_of(&item, None)
    }

    fn view(load: &Load) -> CatalogView<'_> {
        CatalogView { hex: Some(hex()), load, tile: None, membership: Membership::Unknown, art_server: None, related_pending: false }
    }

    /// **A catalog page's address is answered by the catalog, never by the metadata store**: even with
    /// a server item in the metadata store, the page `(UNSET, hex)` reads the catalog record, settles
    /// as Failed only on the catalog's word, and has no tracks, copies or picks. A server address
    /// reads the metadata store exactly as before.
    #[test]
    fn a_catalog_address_reads_the_catalog_and_a_server_address_the_metadata_store() {
        let _serial = plx_base::testlock::serial();
        let mut store = plx_data::stores::metadata::MetadataStore::default();
        let server = Detail { sid: ServerId::from_raw(0), rk: "42".into(), title: "Server Title".into(), ..Default::default() };
        plx_data::metadata::set_current_for_test(store.state_mut(), Some(server));
        let unset = ServerId::UNSET;

        let loaded = Load::Loaded(Box::new(record()));
        let page = Page { meta: store.view(), catalog: Some(view(&loaded)) };
        assert_eq!(page.item(unset, HEX).map(|d| d.title.as_str()), Some("Catalog Title"));
        assert!(matches!(page.detail_slot(unset, HEX), DetailSlot::Loaded(_)));
        assert_eq!(page.detail_request_status(unset, HEX), Some(false), "the read has settled");
        assert_eq!(page.item(ServerId::from_raw(0), "42").map(|d| d.title.as_str()), Some("Server Title"), "a server page is unchanged");
        assert!(!page.has_preplay_tracks(unset, HEX, None) && !page.alt_available(unset, HEX) && page.picks_of(unset, HEX).is_empty());

        let loading = Load::Loading;
        let page = Page { meta: store.view(), catalog: Some(view(&loading)) };
        assert!(page.item(unset, HEX).is_none(), "the server item is not the catalog page's");
        assert!(matches!(page.detail_slot(unset, HEX), DetailSlot::Waiting));
        assert_eq!(page.detail_request_status(unset, HEX), Some(true), "in flight");
        for empty in [Load::NotFound, Load::Unreachable] {
            let page = Page { meta: store.view(), catalog: Some(view(&empty)) };
            assert!(matches!(page.detail_slot(unset, HEX), DetailSlot::Failed), "{empty:?}");
        }
        let other = CatalogView { hex: plx_data::watchlist::decode_hex("ffffffffffffffffffffff01"), ..view(&loaded) };
        let page = Page { meta: store.view(), catalog: Some(other) };
        assert!(page.item(unset, HEX).is_none() && page.detail_request_status(unset, HEX).is_none(), "another title's read is not this page's");
        let page = Page::from(store.view());
        assert!(page.item(unset, HEX).is_none(), "a host with no catalog has no item for the page");
        assert_eq!(catalog_hex(ServerId::from_raw(0), HEX), None, "a server address is never a catalog page, whatever its key");
        assert_eq!(catalog_hex(unset, "42"), None, "nor is a numeric key");
        let _ = CatalogStatus::None;
    }
}

#[cfg(test)]
mod tests {
    /// **Every read the Detail page makes goes through [`super::Page`]**: no file of the page names the
    /// host's metadata view directly, so a second source (a catalog title) is one type's change.
    #[test]
    fn the_detail_page_reads_its_title_only_through_page() {
        let files: &[(&str, &str)] = &[
            ("mod.rs", include_str!("mod.rs")),
            ("episodes.rs", include_str!("episodes.rs")),
            ("hero.rs", include_str!("hero.rs")),
            ("season.rs", include_str!("season.rs")),
            ("cards.rs", include_str!("cards.rs")),
            ("cast.rs", include_str!("cast.rs")),
            ("about.rs", include_str!("about.rs")),
            ("trailer.rs", include_str!("trailer.rs")),
            ("extras.rs", include_str!("extras.rs")),
            ("related.rs", include_str!("related.rs")),
            ("collection.rs", include_str!("collection.rs")),
            ("failed.rs", include_str!("failed.rs")),
        ];
        for (name, text) in files {
            for (n, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                assert!(!code.contains("H::metadata(") && !code.contains("MetadataLike>::metadata("),
                    "detail/{name}:{} reads the metadata view directly; go through `Page`", n + 1);
            }
        }
    }
}

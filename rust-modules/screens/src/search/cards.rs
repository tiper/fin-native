//! One result row's cards, for `plx_ui::cards::Shelf`: the row's items read over the page's
//! element interning and the roster of sources the results came from.
use super::*;
use crate::registry::tile_facts;
use plx_data::search::catalog::CatalogHit;
use plx_data::search::scope::ScopeSource;
use plx_machine::machine::Measure;
use plx_ui::cards::TileLabel;
use plx_ui::cards::{CardSource, Tile};
use plx_ui::widgets::Art;
use plx_ui::Painter;

/// Row `kind`'s cards. `items[i]` (a server row's) or `hits[i]` (the catalog row's) is shown as
/// `elems[i]`; the two are built together by [`SearchScreen::sync`], and a view that has since moved
/// on shows as fewer cards, never as a card with no item.
pub struct RowCards<'a> {
    pub(super) policy: plx_ui::caption_policy::CaptionPolicy,
    pub(super) kind: Kind,
    pub(super) elems: &'a [u32],
    pub(super) items: &'a [Item],
    /// The catalog row's titles ([`Kind::Catalog`]); empty on a server row.
    pub(super) hits: &'a [CatalogHit],
    /// The server whose photo transcoder renders the catalog row's absolute poster URLs
    /// ([`plx_data::search::catalog::CatalogShelf::art`]), as the Watchlist's titles no server holds
    /// are rendered; `None` (no server answered yet) draws the skeleton poster.
    pub(super) art: Option<plx_plex::plex::ServerId>,
    pub(super) sources: &'a [ScopeSource],
    /// Where these cards sit in the row's hits ([`plx_data::search::Window`]).
    pub(super) window: plx_data::search::Window,
    /// The row's committed slides ([`plx_data::search::Shelf::epoch`]).
    pub(super) epoch: u32,
}

impl RowCards<'_> {
    /// The server handle credited under a card of a source that is not the household's own.
    fn handle(&self, item: &Item) -> &str {
        self.sources.iter().find(|source| source.sid == item.sid() && !source.household)
            .map_or("", |source| source.handle.as_str())
    }
    fn catalog(&self) -> bool { self.kind == Kind::Catalog }
    /// How many cards the row's content holds.
    fn held(&self) -> usize { if self.catalog() { self.hits.len() } else { self.items.len() } }
}

/// What catalog title `hit` draws as its poster: the absolute catalog URL, fetched by the art
/// server's photo transcoder (`CatalogShelf::art`, ranked as the Watchlist ranks its art server);
/// with no art server yet, or no poster in the catalog's answer, the skeleton, as a Watchlist tile
/// with nothing to fetch draws (Q9).
fn hit_facts(hit: &CatalogHit, art: Option<plx_plex::plex::ServerId>) -> Option<plx_ui::tile::TileFacts<'_>> {
    let art = art.filter(|_| !hit.thumb.is_empty())?;
    Some(plx_ui::tile::TileFacts {
        owner: hit as *const CatalogHit as usize,
        src: art.raw(),
        kind: match hit.kind {
            plx_data::watchlist::model::Kind::Movie => plx_ui::tile::TileKind::Movie,
            plx_data::watchlist::model::Kind::Show => plx_ui::tile::TileKind::Show,
        },
        title: &hit.title,
        thumb: &hit.thumb,
        year: hit.year.unwrap_or(0),
        ..Default::default()
    })
}

/// A catalog title's caption: the one Under posters builder over what the catalog says of it
/// (its title, year and kind; the rest of what a caption words is a server copy's, and no server
/// holds one). The row as a whole is the titles not on your servers, so no card repeats it.
fn hit_label(hit: &CatalogHit, policy: &plx_ui::caption_policy::CaptionPolicy) -> TileLabel {
    let facts = plx_ui::caption_policy::CaptionFacts {
        title: Some(hit.title.clone()).filter(|title| !title.is_empty()),
        year: hit.year,
        is_show: hit.kind == plx_data::watchlist::model::Kind::Show,
        is_movie: hit.kind == plx_data::watchlist::model::Kind::Movie,
        ..Default::default()
    };
    crate::registry::captions::label(policy, &facts, None)
}

impl<H: SearchLike> CardSource<H> for RowCards<'_> {
    fn len(&self) -> usize { self.elems.len().min(self.held()) }
    fn global(&self, i: usize) -> usize { self.window.start + i }
    fn elem(&self, i: usize) -> u32 { self.elems[i] }
    fn index_of(&self, e: &u32) -> Option<usize> {
        self.elems.iter().position(|elem| elem == e).filter(|&i| i < self.held())
    }
    fn art(&self, i: usize) -> Art<'_> {
        if self.catalog() {
            return Art::Poster(self.hits.get(i).and_then(|hit| hit_facts(hit, self.art)));
        }
        self.items.get(i).map_or(Art::Poster(None), |item| render::tile_art(self.kind, item))
    }
    fn label(&self, i: usize) -> TileLabel {
        if self.catalog() {
            return self.hits.get(i).map_or_else(TileLabel::default, |hit| hit_label(hit, &self.policy));
        }
        let Some(item) = self.items.get(i) else { return TileLabel::default() };
        let poster = match item {
            Item::Media(media) => Some(media),
            Item::Collection(hit) => Some(&hit.item),
            Item::Tag(_) => None,
        };
        match poster.filter(|_| layout::is_poster(self.kind)) {
            Some(row) => {
                // a POSTER is worded by the one Under posters builder, like every other poster; a
                // result from a server that is not the household's own is credited after its details
                let mut facts = tile_facts::caption_facts(row);
                facts.source = Some(self.handle(item)).filter(|handle| !handle.is_empty()).map(str::to_owned);
                crate::registry::captions::label(&self.policy, &facts, None)
            }
            // a still (an episode) is worded by the one landscape builder, like every other still; a
            // headshot is not a poster either and keeps its block, the server it came from last
            None => match item {
                Item::Media(row) if self.kind == Kind::Episode =>
                    crate::registry::captions::still_label(row, self.handle(item)),
                _ => TileLabel::titled(item.title(), self.handle(item)),
            },
        }
    }
    fn progress(&self, i: usize) -> Option<f32> {
        match self.items.get(i) {
            Some(Item::Media(media)) if self.kind != Kind::Episode => media.resume_frac(),
            _ => None,
        }
    }
    /// The hit's ratingKey, for a card that has one: a library item's, or a collection's own. A
    /// person (a tag, whose id is a tag id and not a ratingKey) and a tag-shaped collection (no
    /// ratingKey) have none, so a press names them by their place. A catalog title is named by its
    /// catalog guid.
    fn subject(&self, i: usize) -> Option<Cow<'_, str>> {
        if self.catalog() {
            return self.hits.get(i).map(|hit| Cow::Borrowed(hit.guid.as_str()));
        }
        let rk = match self.items.get(i)? {
            Item::Media(media) => media.rk.as_str(),
            Item::Collection(hit) => hit.item.rk.as_str(),
            Item::Tag(_) => return None,
        };
        (!rk.is_empty()).then(|| Cow::Borrowed(rk))
    }
    fn more(&self) -> bool { self.window.after }
    fn page_epoch(&self) -> u32 { self.epoch }
    fn more_before(&self) -> bool { self.window.before }
    fn overlay(&self, p: Painter, i: usize, tile: &Tile, measure: &dyn Measure) {
        if let (Kind::Episode, Some(Item::Media(media))) = (self.kind, self.items.get(i)) {
            plx_ui::widgets::still_overlay(p, &tile_facts::of(media), tile.rect, tile.radius, plx_ui::widgets::StillFooter::Shelf, measure);
        }
    }
}

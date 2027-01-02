//! **A catalog page's Related shelves** (discussion #1659): the title's collection and the titles
//! Plex suggests beside it, read from plex.tv and matched against the user's servers, as the two
//! shelves a server page draws ([`RelatedRows`]: the collection shelf and the Related row).
//!
//! The related list (`/library/metadata/<hex>/related`) only names the hubs, so a page shown reads
//! two of them more: the `collection-<id>` hub (the collection's members, in the collection's own
//! order) and [`SIMILAR_HUB`]. Every other hub (extras, cast and crew, studio, network) is left unread.
//!
//! **A title a server holds is that server's own card** (the owner's rule on #1659): the row the
//! Watchlist's guid lookup answers with, read as every server row is, so it opens the server's Detail
//! page and wears its real watch state (the tick only when watched, the bar when in progress, a clean
//! corner otherwise). Several servers holding it give the copy the Watchlist opens: the servers are
//! asked in its copy order (current, then owned, then roster order) and the first that holds a title
//! keeps it. **A title no server holds is a catalog card**: no server (`ServerId::UNSET`), its catalog
//! id as its key, the service's absolute poster, and no watch state, so it wears no mark and opens its
//! own catalog page.
//!
//! **A read that was only part answered says so** ([`RelatedAnswer::complete`]): a hub that could not
//! be read, or a server that did not answer the guid lookup, leaves its shelf or its titles as they
//! could be shown (a title the silent server holds reads as a catalog card), and the page's next
//! re-read asks again (`Bridge::catalog_reread`), so the copy a server holds comes back to its card.

use super::{CatalogIo, HeldRows};
use crate::metadata::{CollectionShelf, RelatedRows};
use crate::pms::{PmsMovie, KIND_SHOW};
use crate::watchlist::{decode_hex, WatchlistAuth};
use plx_plex::plex::watchlist::{RelatedHub, WatchItem, WatchKind};
use plx_plex::plex::{GuidKind, ServerId};
use std::collections::{HashMap, HashSet};

/// The `hubIdentifier` of the titles Plex suggests beside a title ("Titles You Might Like").
pub const SIMILAR_HUB: &str = "similarTitles";
/// A collection's hub is `collection-<the collection's catalog id>`.
const COLLECTION_HUB: &str = "collection-";

/// A catalog title as a card of a shelf: the title no server holds, addressed by its catalog id on
/// no server. `None` for an item that is not a movie or a show, or whose id is not one.
fn catalog_card(item: &WatchItem) -> Option<PmsMovie> {
    let kind = match item.kind? {
        WatchKind::Movie => 0,
        WatchKind::Show => KIND_SHOW,
        WatchKind::Other => return None,
    };
    Some(PmsMovie {
        sid: ServerId::UNSET,
        rk: item.hex.clone(),
        guid: Some(decode_hex(&item.hex)?),
        kind,
        title: item.title.clone().unwrap_or_default(),
        year: item.year.unwrap_or(0),
        thumb: item.thumb.clone().unwrap_or_default(),
        aired: item.originally_available.clone().unwrap_or_default(),
        ..PmsMovie::default()
    })
}

/// **The two shelves from the two hubs' titles**, pure. `own` is the page's catalog id; `collection`
/// is the collection's name and members, when the title is in one; `held` is what the servers hold,
/// by guid ([`held_copies`]). Each title is the server's card when one holds it, else a catalog card.
///
/// The server page's rules (`metadata::CollectionShelf`): the collection keeps its own order and the
/// page's own title, and is shown only when it has another member; the Related row never repeats the
/// page's title or a member of the collection shown, and holds each title once. Unlike a server
/// page's, the shelf holds EVERY member the hub answered, not a preview: its heading opens no
/// collection page here (nothing shows Plex's own), so the shelf is the only way to the members.
pub fn related_rows(own: &str, collection: Option<(String, Vec<WatchItem>)>, similar: &[WatchItem],
    held: &HashMap<String, PmsMovie>) -> RelatedRows
{
    let card = |item: &WatchItem| held.get(&item.guid).cloned().or_else(|| catalog_card(item));
    let mut seen = HashSet::new();
    let collection = collection.and_then(|(title, items)| {
        let members: Vec<(String, PmsMovie)> = items.iter()
            .filter(|i| seen.insert(i.hex.clone()))
            .filter_map(|i| Some((i.hex.clone(), card(i)?)))
            .collect();
        if members.len() < 2 {
            seen.clear();
            return None;
        }
        let count = members.len();
        Some(CollectionShelf { title, section: 0, tag: 0, members: members.into_iter().map(|(_, m)| m).collect(), count })
    });
    seen.insert(own.to_owned());
    let related = similar.iter().filter(|i| seen.insert(i.hex.clone())).filter_map(card).collect();
    RelatedRows { collection, related, tail: Default::default() }
}

/// What the servers hold of `items`, by guid, and whether every server asked answered: each server
/// in `ranked` is asked, per kind, only for the guids no server before it answered holding. A server
/// that does not answer holds nothing here, and makes the answer incomplete.
fn held_copies(servers: &dyn HeldRows, ranked: &[ServerId], items: &[&WatchItem]) -> (HashMap<String, PmsMovie>, bool) {
    let mut held: HashMap<String, PmsMovie> = HashMap::new();
    let mut complete = true;
    for (kind, guid_kind) in [(WatchKind::Movie, GuidKind::Movie), (WatchKind::Show, GuidKind::Show)] {
        let mut guids: Vec<String> = Vec::new();
        for item in items.iter().filter(|i| i.kind == Some(kind) && i.guid.starts_with("plex://")) {
            if !guids.contains(&item.guid) {
                guids.push(item.guid.clone());
            }
        }
        for &sid in ranked {
            let wanted: Vec<String> = guids.iter().filter(|g| !held.contains_key(*g)).cloned().collect();
            if wanted.is_empty() {
                break;
            }
            let Ok(rows) = servers.rows(sid, guid_kind, &wanted) else {
                complete = false;
                continue;
            };
            for (guid, card) in rows {
                if wanted.contains(&guid) && !card.rk.is_empty() {
                    held.entry(guid).or_insert(card);
                }
            }
        }
    }
    (held, complete)
}

/// The related read's answer: the two shelves, and whether every read behind them answered (both
/// hubs the list names, every server asked). An incomplete answer is shown and asked again.
#[derive(Default)]
pub struct RelatedAnswer {
    pub rows: RelatedRows,
    pub complete: bool,
}

/// **WORKER THREAD: the related read of the title `hex`**: the hub list, the collection's and the
/// similar titles' hubs, then the servers in `ranked` (the Watchlist's copy order) for the titles they
/// hold. `None` when the list itself could not be read (the shelves stay away, as a failed record
/// read leaves its page); a hub that cannot be read is a shelf with nothing on it, and like a server
/// that did not answer, makes the answer incomplete ([`RelatedAnswer::complete`]).
pub fn read_related(io: &dyn CatalogIo, servers: &dyn HeldRows, ranked: &[ServerId], auth: &WatchlistAuth,
    hex: &str) -> Option<RelatedAnswer>
{
    let hubs: Vec<RelatedHub> = io.related(auth, hex).ok()?;
    let mut complete = true;
    let mut read = |hub: &RelatedHub| {
        let items = io.hub(auth, &hub.key).ok();
        complete &= items.is_some();
        items
    };
    let collection = hubs.iter()
        .find(|h| h.identifier.starts_with(COLLECTION_HUB))
        .and_then(|h| Some((h.title.clone(), read(h)?)));
    let similar = hubs.iter().find(|h| h.identifier == SIMILAR_HUB).and_then(&mut read).unwrap_or_default();
    let items: Vec<&WatchItem> = collection.iter().flat_map(|(_, m)| m.iter()).chain(similar.iter()).collect();
    let (held, answered) = held_copies(servers, ranked, &items);
    Some(RelatedAnswer { rows: related_rows(hex, collection, &similar, &held), complete: complete && answered })
}

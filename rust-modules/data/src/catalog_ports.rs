//! Catalog worker transport; the store never calls these methods while stepping.
use crate::catalog::{CatalogIo, HeldRows};
use crate::watchlist::WatchlistAuth;
use plx_plex::plex::account::AccountClient;
use plx_plex::plex::watchlist::{CatalogItem, RelatedHub, WatchItem, WatchlistError};
use plx_plex::plex::{GuidKind, GuidLookupError, KeyedClients, ServerId};
pub struct LiveCatalogIo;
impl CatalogIo for LiveCatalogIo {
    fn fetch(&self, auth: &WatchlistAuth, hex: &str) -> Result<CatalogItem, WatchlistError> {
        let client = AccountClient::new(&auth.client_id, Some(&auth.credential));
        let mut transport = client.watchlist_transport();
        client.catalog_item(hex, &mut transport)
    }
    fn related(&self, auth: &WatchlistAuth, hex: &str) -> Result<Vec<RelatedHub>, WatchlistError> {
        let client = AccountClient::new(&auth.client_id, Some(&auth.credential));
        let mut transport = client.watchlist_transport();
        client.catalog_related(hex, &mut transport)
    }
    fn hub(&self, auth: &WatchlistAuth, key: &str) -> Result<Vec<WatchItem>, WatchlistError> {
        let client = AccountClient::new(&auth.client_id, Some(&auth.credential));
        let mut transport = client.watchlist_transport();
        client.catalog_hub(key, &mut transport)
    }
    fn today(&self) -> Option<String> {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some(crate::watchlist::ymd_of_unix_days((secs / 86_400) as i64))
    }
}

/// The live server half of the related read: a server's client only while it is the one the job's
/// snapshot keyed ([`KeyedClients::client`]); a slot without one is a server that did not answer.
pub struct LiveHeldRows<'a> {
    pub clients: KeyedClients<'a>,
}
impl HeldRows for LiveHeldRows<'_> {
    fn rows(&self, sid: ServerId, kind: GuidKind, guids: &[String])
        -> Result<Vec<(String, crate::pms::PmsMovie)>, GuidLookupError>
    {
        let client = self.clients.client(sid).ok_or(GuidLookupError::Unanswered)?;
        Ok(client.rows_by_guids(kind, guids)?.iter().map(|row| (row.guid.clone(), crate::pms::parse_item(row, sid))).collect())
    }
}

//! FinNative: the rooms a Jellyfin server holds (its SyncPlay groups), which the Join room page lists
//! in place of a code to type. The application reads them when the page asks (with
//! [`super::WatchPartyReq::SearchAgain`], which on a Jellyfin server means "read its rooms again")
//! and publishes them on [`super::PartyView::rooms`], which is `None` where no server holds the rooms:
//! they are on Open Watch Party's relays then, and only there does the page offer a relay of one's own.

use std::sync::Arc;

/// A room on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    /// What *Join room* sends ([`super::WatchPartyReq::Join`]'s `code`).
    pub id: String,
    pub name: String,
    pub people: usize,
}

/// The rooms as last read: the last list stands while it is read again.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Rooms {
    #[default]
    Loading,
    Failed,
    /// Shared, so the view a frame publishes copies no list.
    Ready(Arc<[Room]>),
}

//! FinNative: the rooms a Jellyfin server holds (its SyncPlay groups), which the Join room page lists
//! in place of a code to type. The application reads them when the page asks
//! ([`super::WatchPartyReq::ListRooms`]) and publishes them on [`super::PartyView::rooms`].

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
    Ready(Vec<Room>),
}

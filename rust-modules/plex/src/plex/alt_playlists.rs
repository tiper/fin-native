//! FinNative: the signed-in user's playlists, where the server keeps them.
//!
//! A Plex server's playlists are not offered (PlxNative has no playlist screens), so this is an
//! alternative backend's alone: [`playlists`] answers `None` on Plex, and every row and page that
//! edits a playlist is left out. A playlist itself browses and plays as a collection does (its card
//! opens the Collection page, its members in the playlist's own order); what this surface adds is
//! the list of the user's playlists and their entries, and the edits.
//!
//! **Nothing here blocks.** Reads and edits run on the backend's workers; the frame thread asks
//! for the latest answer ([`Read`], [`EditState`]) each time it draws, and a read starts when the
//! list is first asked for or [`Playlists::refresh`]ed.

use std::sync::Arc;

/// A list the backend reads from the server: not answered yet, its rows, or no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read<T> {
    Loading,
    Ready(T),
    Failed,
}

/// One of the user's playlists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playlist {
    /// The playlist's ratingKey: its card, its Collection page and every edit name it by this.
    pub rk: String,
    pub title: String,
    /// How many entries it holds, as the server last said.
    pub count: i64,
}

/// One entry of a playlist, in the playlist's order. The same item may be in a playlist twice;
/// `entry` tells the two apart, and edits name an entry by it.
pub struct PlaylistEntry {
    pub entry: String,
    /// The item, as any listing describes it.
    pub item: crate::plex::Metadata,
}

/// A change to the user's playlists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaylistEdit {
    /// A new playlist named `title`, holding `items` (ratingKeys; a show or a season adds its
    /// episodes).
    Create { title: String, items: Vec<String> },
    /// Append `items` to `playlist`.
    Add { playlist: String, items: Vec<String> },
    Rename { playlist: String, title: String },
    /// Move `entry` to position `to` (0 is the top).
    Move { playlist: String, entry: String, to: usize },
    Remove { playlist: String, entry: String },
    Delete { playlist: String },
}

impl PlaylistEdit {
    /// The playlist this edit changes; `None` for one it creates.
    pub fn playlist(&self) -> Option<&str> {
        match self {
            PlaylistEdit::Create { .. } => None,
            PlaylistEdit::Add { playlist, .. }
            | PlaylistEdit::Rename { playlist, .. }
            | PlaylistEdit::Move { playlist, .. }
            | PlaylistEdit::Remove { playlist, .. }
            | PlaylistEdit::Delete { playlist } => Some(playlist),
        }
    }
}

/// Where one edit stands ([`Playlists::edit_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditState {
    Pending,
    Done,
    Failed,
}

/// A ticket for one edit ([`Playlists::edit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EditTicket(pub u32);

/// The user's playlists on the installed backend. FRAME THREAD: every call answers from what is
/// held and at most starts a worker.
pub trait Playlists: Send + Sync {
    /// The user's playlists, by title. The first call starts the read.
    fn list(&self) -> Read<Arc<[Playlist]>>;
    /// Read the user's playlists again (a page opening shows the server's latest).
    fn refresh(&self);
    /// `playlist`'s entries, in its order. The first call for a playlist starts the read.
    fn entries(&self, playlist: &str) -> Read<Arc<[PlaylistEntry]>>;
    /// Read `playlist`'s entries again.
    fn refresh_entries(&self, playlist: &str);
    /// Start `edit` on a worker. Once the server takes it, the lists it changed are marked stale (still
    /// shown) and the next ask reads them again: the landing starts no read itself (the first ask and a
    /// refresh do).
    fn edit(&self, edit: PlaylistEdit) -> EditTicket;
    /// Where `ticket`'s edit stands. A ticket this run never issued reads `Failed`.
    fn edit_state(&self, ticket: EditTicket) -> EditState;
    /// Whether `rk` names one of the user's playlists, as listings have shown it.
    fn is_playlist(&self, rk: &str) -> bool;
    /// Has an edit landed since the last call? FRAME THREAD: Home then reads its Playlists shelf
    /// again.
    fn take_changed(&self) -> bool;
}

/// The installed backend's playlists, or `None` where the server keeps none the app can edit (Plex).
pub fn playlists() -> Option<&'static dyn Playlists> {
    #[cfg(feature = "alt-backend")]
    if let Some(b) = crate::plex::backend::active() {
        return b.playlists();
    }
    None
}

/// Whether `rk` is one of the user's playlists. `false` on Plex.
pub fn is_playlist(rk: &str) -> bool {
    playlists().is_some_and(|p| p.is_playlist(rk))
}

/// Whether `row` is one of the user's playlists, as the row itself says (a `collection` whose `subtype`
/// is `playlist`, which only an alternative backend writes): a shelf keeps its card where Plex shelves
/// leave collections out, so Home's Playlists shelf is drawn. Pure: it reads nothing but the row.
pub fn is_playlist_row(row: &crate::plex::Metadata) -> bool {
    row.kind == "collection" && row.subtype == "playlist"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_playlist_row_is_a_collection_that_says_it_is_a_playlist() {
        let row = |kind: &str, subtype: &str| crate::plex::Metadata { kind: kind.into(), subtype: subtype.into(), ..Default::default() };
        assert!(is_playlist_row(&row("collection", "playlist")));
        assert!(!is_playlist_row(&row("collection", "")), "another collection");
        assert!(!is_playlist_row(&row("collection", "movie")));
        assert!(!is_playlist_row(&row("movie", "playlist")));
    }
}

//! The user's playlists: list them, list one's entries, and the edits ([`super::super::playlists`]
//! runs these on its workers).

use super::*;
use crate::jellyfin::playlists::distinct;
use plx_plex::plex::{Playlist, PlaylistEdit, PlaylistEntry};

/// What creating a playlist answers.
#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Created {
    id: String,
}

impl JfClient {
    /// The user's playlists, by name.
    pub fn playlists(&self) -> Option<Vec<Playlist>> {
        let page: QueryResult<BaseItemDto> = self.get(&paths::playlists(self.user_id(), 0, 0))?;
        Some(
            page.items
                .iter()
                .map(|p| {
                    let rk = normalize(&p.id);
                    crate::jellyfin::playlists::note(&rk);
                    Playlist { rk, title: p.name.clone(), count: p.child_count.unwrap_or(0) }
                })
                .collect(),
        )
    }

    /// Home's Playlists shelf: the user's playlists, by name.
    pub fn playlist_shelf(&self, start: i64, size: i64) -> Option<MediaContainer> {
        self.listing(&paths::playlists(self.user_id(), start, size), None)
    }

    /// A playlist's entries, in its order, each with the id edits name it by.
    pub fn playlist_entries(&self, playlist: &str) -> Option<Vec<PlaylistEntry>> {
        let page: QueryResult<BaseItemDto> = self.get(&paths::playlist_items(self.user_id(), playlist, 0, 0))?;
        let ctx = self.ctx(None);
        Some(
            page.items
                .iter()
                .filter_map(|i| {
                    let entry = i.playlist_item_id.clone()?;
                    Some(PlaylistEntry { entry, item: translate::metadata(i, &ctx)? })
                })
                .collect(),
        )
    }

    /// A playlist's members as a page of the Collection page's grid (`Client::children_paged`): in
    /// the playlist's order, which an items query's sort cannot give.
    pub(super) fn playlist_page(&self, playlist: &str, start: i64, size: i64) -> Option<MediaContainer> {
        self.listing(&paths::playlist_items(self.user_id(), playlist, start, size.max(1)), None)
    }

    /// Perform one edit; `true` when the server took it.
    pub fn edit_playlist(&self, edit: &PlaylistEdit) -> bool {
        let user = self.user_id();
        let (verb, path, body) = match edit {
            PlaylistEdit::Create { title, items } => {
                (Verb::Post, paths::playlist_create(), Some(paths::playlist_create_body(user, title, &distinct(items))))
            }
            PlaylistEdit::Add { playlist, items } => {
                (Verb::Post, paths::playlist_add(user, playlist, &distinct(items).join(",")), None)
            }
            PlaylistEdit::Rename { playlist, title } => {
                (Verb::Post, paths::playlist_update(playlist), Some(paths::playlist_rename_body(title)))
            }
            PlaylistEdit::Move { playlist, entry, to } => (Verb::Post, paths::playlist_move(playlist, entry, *to), None),
            PlaylistEdit::Remove { playlist, entry } => (Verb::Delete, paths::playlist_remove(playlist, entry), None),
            PlaylistEdit::Delete { playlist } => (Verb::Delete, paths::item_delete(playlist), None),
        };
        let Some(answer) = self.send(verb, &path, body.as_deref()) else { return false };
        if let (PlaylistEdit::Create { .. }, true) = (edit, answer.ok()) {
            // Its card is a playlist's from the first listing that shows it.
            if let Ok(created) = serde_json::from_slice::<Created>(&answer.body) {
                crate::jellyfin::playlists::note(&normalize(&created.id));
            }
        }
        answer.ok()
    }
}

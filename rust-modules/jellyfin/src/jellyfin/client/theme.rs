//! Theme music: the path the detail page's player asks for, and the song behind it.
//!
//! The app plays a title's theme from a Plex-shaped path, `/library/metadata/<n>/theme/<t>`, whose
//! `<n>` is digits. A Jellyfin item is a GUID, so the path carries the number [`JfClient::themes`]
//! hands that GUID, and [`JfClient::theme_bytes`] turns it back. A season and an episode name
//! their show's theme, as Plex's `parentTheme` and `grandparentTheme` do, so the music carries on
//! from the show's page to its episodes. Jellyfin tells no title's page whether a theme exists;
//! the songs are asked for only when the theme is about to play.

use super::*;

/// The `<t>` of every path: Jellyfin keeps no version of a theme to name.
const THEME_TAG: &str = "1";

impl JfClient {
    /// Give a title's page the theme path of the item whose theme it plays: its own for a film or
    /// a show, its show's for a season or an episode.
    pub fn note_theme(&self, m: &mut Metadata) {
        let (slot, owner) = match m.kind.as_str() {
            "movie" | "show" => (&mut m.theme, m.rating_key.as_str()),
            "season" => (&mut m.parent_theme, m.parent_rating_key.as_str()),
            "episode" => (&mut m.grandparent_theme, m.grandparent_rating_key.as_str()),
            _ => return,
        };
        if !owner.is_empty() {
            *slot = format!("/library/metadata/{}/theme/{THEME_TAG}", self.themes.key(owner));
        }
    }

    /// The first theme song of the item a [`Self::note_theme`] path names, as MP3.
    pub fn theme_bytes(&self, path: &str) -> Result<Vec<u8>, String> {
        let owner = path
            .strip_prefix("/library/metadata/")
            .and_then(|rest| rest.split_once("/theme/"))
            .and_then(|(n, _)| n.parse::<i64>().ok())
            .and_then(|n| self.themes.guid(n))
            .ok_or_else(|| "theme path not issued here".to_string())?;
        let songs = self
            .get::<QueryResult<BaseItemDto>>(&paths::theme_songs(self.user_id(), &owner))
            .ok_or_else(|| "theme songs unanswered".to_string())?;
        let song = songs.items.first().ok_or_else(|| "no theme song".to_string())?;
        // The transport reads an answer whole, so the cap is checked after it: a conversion is
        // 192 kbps, and an MP3 sent as it is is a theme song, minutes long.
        let body = self.get_bytes(&paths::song_as_mp3(self.user_id(), &song.id))?;
        if body.len() > plx_plex::plex::THEME_MAX_BYTES {
            return Err(format!("theme too large ({} bytes)", body.len()));
        }
        Ok(body)
    }
}

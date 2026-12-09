//! FinNative's rows of the item menus: the favourite mark, on a movie, show or episode, where the
//! server keeps favourites (`plx_plex::plex::favorite_mark`); *Add to Playlist* on a movie, show,
//! season or episode, where the server keeps playlists (`plx_plex::plex::playlists`); and a playlist
//! card's own menu, *Edit Playlist*.
//!
//! PlxNative's `item_menu.rs` carries only the seams: the [`Action::Fin`] and [`ItemRow::Fin`]
//! variants, one arm per match that hands the question to the types here, the one [`rows`] call in
//! the card builder, the playlist card's menu ([`playlist_menu`], with [`is_playlist_card`] in
//! `has_actions`), and [`anchored`] in the commit, which gives *Add to Playlist* the card the menu
//! stood beside. A new FinNative row belongs here, not there.

use super::{Action, Form, ItemRow, MenuPage};
use crate::registry::ItemMenuArg;
use plx_data::pms::PmsMovie;
use plx_machine::machine::{EntryId, FocusKey};
use plx_ui::form::{FormSection, RowKey, RowKind};
use plx_ui::icons::Icon;
use plx_ui::table::Row;

/// What a FinNative row does on OK ([`Action::Fin`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinAction {
    /// make this item one of the user's favourites — only where the server keeps them
    /// (`plx_plex::plex::favorite_mark`)
    Favorite(String),
    /// take it off them — the twin of [`FinAction::Favorite`]
    Unfavorite(String),
    /// open the list of the user's playlists, to add this item to one (or to a new one) — only where
    /// the server keeps playlists (`plx_plex::plex::playlists`). `at` is what the list grows out of:
    /// the card the menu stood beside ([`anchored`] fills it in at the commit) or the Detail hero's
    /// control ([`Action::fin_add_to_playlist`]); `None` only on a row not yet committed.
    AddToPlaylist { rk: String, at: Option<Opener> },
    /// open this playlist's Edit Playlist page (rename, reorder, remove entries, delete); `title` is
    /// the card's, the page's heading until the server's list answers
    EditPlaylist { rk: String, title: String },
}

/// **Where the playlist picker grows from**: the drawn rect of what opened it (bit-preserving, as every
/// panel argument carries it), the page and the element that opener is (the page leaves it out of its
/// pass and the opener lift draws it), and whether it is a Detail hero control (the glass then grows out
/// of the control, `plx_ui::detail_layout::hero_host`) or a card (the glass stands beside it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opener {
    pub anchor: [u32; 4],
    pub host: EntryId,
    pub focus: Option<FocusKey<u32>>,
    pub hero: bool,
}

impl FinAction {
    /// The ratingKey this action acts on ([`Action::rk`]).
    pub fn rk(&self) -> &str {
        match self {
            FinAction::Favorite(rk) | FinAction::Unfavorite(rk) => rk,
            FinAction::AddToPlaylist { rk, .. } | FinAction::EditPlaylist { rk, .. } => rk,
        }
    }

    /// The favourite write this action performs, if it is one of the two that do: the item and the
    /// mark it sets (`plx_plex::plex::set_favorite_mark`, called by the app's `finnative::item_action`).
    pub fn favorite_write(&self) -> Option<(&str, bool)> {
        match self {
            FinAction::Favorite(rk) => Some((rk, true)),
            FinAction::Unfavorite(rk) => Some((rk, false)),
            FinAction::AddToPlaylist { .. } | FinAction::EditPlaylist { .. } => None,
        }
    }

    /// The action's tag in the recorded shape (`Action::write`): FinNative's own tags follow
    /// upstream's last one.
    pub(super) fn tag(&self) -> u32 {
        match self {
            FinAction::Favorite(_) => 17,
            FinAction::Unfavorite(_) => 18,
            FinAction::AddToPlaylist { .. } => 19,
            FinAction::EditPlaylist { .. } => 20,
        }
    }
}

impl Action {
    /// The Detail hero's *Add to Playlist* control: the same action the card menu's row commits, growing
    /// out of the control (`anchor`, the drawn rect of the control or of the `…` that held it; `opener`,
    /// the page's entry and that element). `detail` builds it through here, so it never names this module.
    pub fn fin_add_to_playlist(rk: &str, anchor: [u32; 4], opener: (EntryId, u32)) -> Self {
        let (host, elem) = opener;
        Action::Fin(FinAction::AddToPlaylist {
            rk: rk.to_owned(),
            at: Some(Opener { anchor, host, focus: Some(FocusKey { entry: host, elem }), hero: true }),
        })
    }
}

/// A FinNative row's identity in the menu ([`ItemRow::Fin`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FinRow {
    Favorite,
    Unfavorite,
    AddToPlaylist,
    EditPlaylist,
}

impl FinRow {
    /// The row's accessibility name (`itemmenu.<name>`).
    pub(super) fn a11y_name(self) -> &'static str {
        match self {
            FinRow::Favorite => "favorite",
            FinRow::Unfavorite => "unfavorite",
            FinRow::AddToPlaylist => "add_to_playlist",
            FinRow::EditPlaylist => "edit_playlist",
        }
    }

    /// The row's focus key, hand-assigned like every other row's.
    pub(super) fn key(self) -> RowKey {
        RowKey(match self {
            FinRow::Favorite => 14,
            FinRow::Unfavorite => 15,
            FinRow::AddToPlaylist => 16,
            FinRow::EditPlaylist => 17,
        })
    }
}

/// **FinNative's rows of a card menu**, after the state rows: the favourite mark, then *Add to Playlist*
/// (the one call in `item_menu::build_card`).
pub(super) fn rows(sec: FormSection<ItemRow, Action, MenuPage>, m: &PmsMovie) -> FormSection<ItemRow, Action, MenuPage> {
    rows_with(sec, m, plx_plex::plex::favorite_mark(&m.rk), plx_plex::plex::playlists().is_some())
}

/// [`rows`] over what the server says: `marked`, the item's favourite mark (`None`: no favourites), and
/// `playlists`, whether the server keeps playlists.
pub(super) fn rows_with(
    sec: FormSection<ItemRow, Action, MenuPage>,
    m: &PmsMovie,
    marked: Option<bool>,
    playlists: bool,
) -> FormSection<ItemRow, Action, MenuPage> {
    playlist_row(favorite_row(sec, m, marked), m, playlists)
}

/// *Add to Playlist* on a movie, show, season or episode, where the server keeps playlists. A show or a
/// season adds its episodes (the server's rule, `PlaylistEdit::Add`).
pub(super) fn playlist_row(
    sec: FormSection<ItemRow, Action, MenuPage>,
    m: &PmsMovie,
    playlists: bool,
) -> FormSection<ItemRow, Action, MenuPage> {
    sec.item_if(
        playlists && matches!(m.kind, 0..=3),
        ItemRow::Fin(FinRow::AddToPlaylist),
        RowKind::Button,
        Action::Fin(FinAction::AddToPlaylist { rk: m.rk.clone(), at: None }),
        Row::new(plx_os::i18n::msg::browse_jf_playlist_add()).licon(Icon::Collection),
    )
}

/// Is `m` one of the user's playlists (a collection card the server's playlists listing named)? Its
/// hold opens a menu ([`playlist_menu`]) where any other collection's opens the page (`has_actions`).
pub fn is_playlist_card(m: &PmsMovie) -> bool {
    m.kind == plx_data::pms::KIND_COLLECTION && plx_plex::plex::is_playlist(&m.rk)
}

/// **A playlist card's menu**: *Edit Playlist*, alone. `None` for every other card, whose menu is
/// upstream's (`item_menu::build_card` asks this first).
pub(super) fn playlist_menu(m: &PmsMovie) -> Option<Form<ItemRow, Action, MenuPage>> {
    playlist_menu_with(m, is_playlist_card(m))
}

/// [`playlist_menu`] over whether the card is a playlist.
pub(super) fn playlist_menu_with(m: &PmsMovie, playlist: bool) -> Option<Form<ItemRow, Action, MenuPage>> {
    (playlist && !m.rk.is_empty()).then(|| {
        Form::new().section(FormSection::new("").item(
            ItemRow::Fin(FinRow::EditPlaylist),
            RowKind::Button,
            Action::Fin(FinAction::EditPlaylist { rk: m.rk.clone(), title: m.title.clone() }),
            Row::new(plx_os::i18n::msg::browse_jf_playlist_edit()).licon(Icon::Sort),
        ))
    })
}

/// **The commit's one FinNative step** (`ItemMenuScreen::commit`): *Add to Playlist* learns what it grows
/// out of, the card this menu stands beside (the menu's own anchor and opener). Every other action is
/// handed back as it is.
pub(super) fn anchored(act: Action, arg: &ItemMenuArg) -> Action {
    match act {
        Action::Fin(FinAction::AddToPlaylist { rk, at: None }) => Action::Fin(FinAction::AddToPlaylist {
            rk,
            at: Some(Opener { anchor: arg.anchor, host: arg.host, focus: arg.focus, hero: false }),
        }),
        other => other,
    }
}

/// The favourite mark's one row on a card menu, stating the outcome of its press (the mark it would
/// set), like the watch rows. `marked` is the server's mark for the item (`None`: the server keeps
/// no favourites, so no row); a season has no row.
pub(super) fn favorite_row(
    sec: FormSection<ItemRow, Action, MenuPage>,
    m: &PmsMovie,
    marked: Option<bool>,
) -> FormSection<ItemRow, Action, MenuPage> {
    match marked.filter(|_| matches!(m.kind, 0 | 1 | 3)) {
        Some(true) => sec.item(
            ItemRow::Fin(FinRow::Unfavorite),
            RowKind::Button,
            Action::Fin(FinAction::Unfavorite(m.rk.clone())),
            Row::new(plx_os::i18n::msg::browse_jf_favorite_remove()).licon(Icon::HeartFill),
        ),
        Some(false) => sec.item(
            ItemRow::Fin(FinRow::Favorite),
            RowKind::Button,
            Action::Fin(FinAction::Favorite(m.rk.clone())),
            Row::new(plx_os::i18n::msg::browse_jf_favorite_add()).licon(Icon::Heart),
        ),
        None => sec,
    }
}

#[cfg(test)]
#[path = "finnative_tests.rs"]
mod tests;

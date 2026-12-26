//! FinNative's rows of the item menus: the favourite mark, on a movie, show, episode or collection,
//! where the server keeps favourites (`plx_plex::plex::favorite_mark`); *Add to Playlist* on a movie, show,
//! season or episode, where the server keeps playlists (`plx_plex::plex::playlists`); and a playlist
//! card's own menu, *Edit Playlist*.
//!
//! PlxNative's `item_menu.rs` carries only the seams: the [`Action::Fin`] and [`ItemRow::Fin`]
//! variants, one arm per match that hands the question to the types here, the one [`rows`] call in
//! the card builder, a collection card's menu ([`collection_menu`], with [`has_collection_menu`] in
//! `has_actions`), and [`anchored`] in the commit, which gives *Add to Playlist* the card the menu
//! stood beside. A new FinNative row belongs here, not there.

use super::{Action, Form, ItemRow, MenuPage};
use crate::registry::{ItemMenuArg, PlaylistAt as At};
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
    AddToPlaylist { rk: String, at: Option<At> },
    /// open this playlist's Edit Playlist page (rename, reorder, remove entries, delete); `title` is
    /// the card's, the page's heading until the server's list answers
    EditPlaylist { rk: String, title: String },
}

impl FinAction {
    /// The ratingKey this action acts on ([`Action::rk`]).
    pub fn rk(&self) -> &str {
        match self {
            FinAction::Favorite(rk) | FinAction::Unfavorite(rk) => rk,
            FinAction::AddToPlaylist { rk, .. } | FinAction::EditPlaylist { rk, .. } => rk,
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
    /// Make `rk` a favourite, or take it off them: what the Detail hero's heart asks, as the card menu's own row does.
    pub fn fin_mark(rk: &str, favourite: bool) -> Self {
        let rk = rk.to_owned();
        Action::Fin(if favourite { FinAction::Favorite(rk) } else { FinAction::Unfavorite(rk) })
    }

    /// The Detail hero's *Add to Playlist* control: the same action the card menu's row commits, growing
    /// out of the control (`anchor`, the drawn rect of the control or of the `…` that held it; `opener`,
    /// the page's entry and that element). `detail` builds it through here, so it never names this module.
    pub fn fin_add_to_playlist(rk: &str, anchor: [u32; 4], opener: (EntryId, u32)) -> Self {
        let (host, elem) = opener;
        Action::Fin(FinAction::AddToPlaylist {
            rk: rk.to_owned(),
            at: Some(At { anchor, host, focus: Some(FocusKey { entry: host, elem }), hero: true }),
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

/// **FinNative's rows of a card menu**, after the state rows: the favourite mark ([`favorite_row`]), then
/// *Add to Playlist* ([`playlist_row`]) (the one call in `item_menu::build_card`).
pub(super) fn rows(sec: FormSection<ItemRow, Action, MenuPage>, m: &PmsMovie) -> FormSection<ItemRow, Action, MenuPage> {
    let sec = favorite_row(sec, m, plx_plex::plex::favorite_mark(&m.rk));
    playlist_row(sec, m, plx_plex::plex::playlists().is_some())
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

/// Is `m` one of the user's playlists (a collection card whose subtype says so,
/// `plx_plex::plex::is_playlist_row`)? Its menu is
/// *Edit Playlist* ([`edit_menu`]).
fn is_playlist_card(m: &PmsMovie) -> bool {
    m.kind == plx_data::pms::KIND_COLLECTION && m.subtype.as_deref() == Some("playlist")
}

/// Does a hold on `m`, a collection card, open a menu? [`collection_menu`]'s own condition, without building
/// one: a focused card is asked every frame its hold hint is up (`has_actions`). Where there is none, the
/// app declines the hold and the card springs back.
pub(super) fn has_collection_menu(m: &PmsMovie) -> bool {
    is_playlist_card(m) || plx_plex::plex::favorite_mark(&m.rk).is_some()
}

/// **A collection card's whole menu**: a playlist's *Edit Playlist*, any other's favourite mark. `None` for
/// a collection with neither, and for every other card, whose menu is upstream's (`item_menu::build_card`
/// asks this first).
pub(super) fn collection_menu(m: &PmsMovie) -> Option<Form<ItemRow, Action, MenuPage>> {
    if m.kind != plx_data::pms::KIND_COLLECTION || m.rk.is_empty() {
        return None;
    }
    if is_playlist_card(m) {
        return Some(edit_menu(m));
    }
    mark_menu(m, plx_plex::plex::favorite_mark(&m.rk))
}

/// A collection card's menu where the server keeps favourites: the mark's row ([`favorite_row`]), alone.
pub(super) fn mark_menu(m: &PmsMovie, marked: Option<bool>) -> Option<Form<ItemRow, Action, MenuPage>> {
    marked?;
    Some(Form::new().section(favorite_row(FormSection::new(""), m, marked)))
}

/// A playlist card's menu: *Edit Playlist*, alone, carrying the card's title.
pub(super) fn edit_menu(m: &PmsMovie) -> Form<ItemRow, Action, MenuPage> {
    Form::new().section(FormSection::new("").item(
        ItemRow::Fin(FinRow::EditPlaylist),
        RowKind::Button,
        Action::Fin(FinAction::EditPlaylist { rk: m.rk.clone(), title: m.title.clone() }),
        Row::new(plx_os::i18n::msg::browse_jf_playlist_edit()).licon(Icon::Sort),
    ))
}

/// **The commit's one FinNative step** (`ItemMenuScreen::commit`): *Add to Playlist* learns what it grows
/// out of, the card this menu stands beside (the menu's own anchor and opener). Every other action is
/// handed back as it is.
pub(super) fn anchored(act: Action, arg: &ItemMenuArg) -> Action {
    match act {
        Action::Fin(FinAction::AddToPlaylist { rk, at: None }) => Action::Fin(FinAction::AddToPlaylist {
            rk,
            at: Some(At { anchor: arg.anchor, host: arg.host, focus: arg.focus, hero: false }),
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
    match marked.filter(|_| matches!(m.kind, 0 | 1 | 3 | plx_data::pms::KIND_COLLECTION)) {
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

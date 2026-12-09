//! FinNative's rows of the item menus: the favourite mark, on a movie, show or episode, where the
//! server keeps favourites (`plx_plex::plex::favorite_mark`).
//!
//! PlxNative's `item_menu.rs` carries only the seams: the [`Action::Fin`] and [`ItemRow::Fin`]
//! variants, one arm per match that hands the question to the types here, and the one
//! [`favorite_row`] call in the card builder. A new FinNative row belongs here, not there.

use super::{Action, ItemRow, MenuPage};
use plx_data::pms::PmsMovie;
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
}

impl FinAction {
    /// The ratingKey this action acts on ([`Action::rk`]).
    pub fn rk(&self) -> &str {
        match self {
            FinAction::Favorite(rk) | FinAction::Unfavorite(rk) => rk,
        }
    }

    /// The favourite write this action performs: the item and the mark it sets
    /// (`plx_plex::plex::set_favorite_mark`, called by `app::input::apply_item_action`).
    pub fn favorite_write(&self) -> (&str, bool) {
        match self {
            FinAction::Favorite(rk) => (rk, true),
            FinAction::Unfavorite(rk) => (rk, false),
        }
    }

    /// The action's tag in the recorded shape (`Action::write`): FinNative's own tags follow
    /// upstream's last one.
    pub(super) fn tag(&self) -> u32 {
        match self {
            FinAction::Favorite(_) => 17,
            FinAction::Unfavorite(_) => 18,
        }
    }
}

/// A FinNative row's identity in the menu ([`ItemRow::Fin`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FinRow {
    Favorite,
    Unfavorite,
}

impl FinRow {
    /// The row's accessibility name (`itemmenu.<name>`).
    pub(super) fn a11y_name(self) -> &'static str {
        match self {
            FinRow::Favorite => "favorite",
            FinRow::Unfavorite => "unfavorite",
        }
    }

    /// The row's focus key, hand-assigned like every other row's.
    pub(super) fn key(self) -> RowKey {
        RowKey(match self {
            FinRow::Favorite => 14,
            FinRow::Unfavorite => 15,
        })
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
    match marked.filter(|_| matches!(m.kind, 0 | 1 | 3 | plx_data::livetv::KIND_LIVE_CHANNEL)) {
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

/// A Live TV channel's menu: the favourite mark is its one row (a channel has no watch state, page or
/// versions of its own).
pub(super) fn channel_form(m: &PmsMovie, marked: Option<bool>) -> plx_ui::form::Form<ItemRow, Action, MenuPage> {
    plx_ui::form::Form::new().section(favorite_row(FormSection::new(""), m, marked))
}

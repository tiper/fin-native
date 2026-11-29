//! FinNative's own controls on the Detail hero: the favourite toggle, where the server keeps
//! favourites. Upstream's `hero.rs` knows them only as [`HeroCtl::Fin`], and each of its tables
//! hands that variant here in one line, so its own controls, ids and tests stay upstream's.

use std::ffi::CStr;

use plx_data::metadata::Detail;
use plx_ui::icons::Icon;

use super::hero::{HeroCtl, HeroSet, HERO_ELEM_RANGE_END};

/// The toggle's two faces. The outlined heart is worn while the item is not a favourite, the filled
/// heart once it is: each names what pressing it does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FinCtl {
    Favorite,
    Unfavorite,
}

/// The faces' ids sit at the top of the hero's elem range, far from upstream's, which grow up from 0.
pub const ELEM_FAVORITE: u32 = HERO_ELEM_RANGE_END - 2;
pub const ELEM_UNFAVORITE: u32 = HERO_ELEM_RANGE_END - 1;

const ALL: [FinCtl; 2] = [FinCtl::Favorite, FinCtl::Unfavorite];

impl FinCtl {
    pub const fn elem(self) -> u32 {
        match self {
            FinCtl::Favorite => ELEM_FAVORITE,
            FinCtl::Unfavorite => ELEM_UNFAVORITE,
        }
    }
    /// The accessibility word (`detail.hero.<word>`). Kept out of `HeroCtl::a11y_name`'s own table so
    /// the upstream test that reads that table back (`tests/test_a11y_tool.py`) sees upstream's
    /// controls only; `tests/test_finnative_a11y.py` pins these two.
    pub const fn a11y_name(self) -> &'static str {
        match self {
            FinCtl::Favorite => "favorite",
            FinCtl::Unfavorite => "unfavorite",
        }
    }
    /// Both faces write the server's favourite, so the page never seats itself on one.
    pub const fn writes_account(self) -> bool {
        true
    }
    /// The icon and the words of the face, for its round button and its row under ….
    pub fn face(self) -> (Icon, &'static CStr) {
        match self {
            FinCtl::Favorite => (Icon::Heart, plx_os::i18n::msg::browse_jf_favorite_add_c()),
            FinCtl::Unfavorite => (Icon::HeartFill, plx_os::i18n::msg::browse_jf_favorite_remove_c()),
        }
    }
    fn other(self) -> Self {
        match self {
            FinCtl::Favorite => FinCtl::Unfavorite,
            FinCtl::Unfavorite => FinCtl::Favorite,
        }
    }
}

pub fn of_elem(e: u32) -> Option<HeroCtl> {
    ALL.into_iter().find(|c| c.elem() == e).map(HeroCtl::Fin)
}

pub fn of_a11y_name(word: &str) -> Option<HeroCtl> {
    ALL.into_iter().find(|c| c.a11y_name() == word).map(HeroCtl::Fin)
}

/// The toggle's place in [`super::hero::actions`]: right after the watch toggle, in the face of the
/// item's state, and only where the server keeps favourites (`HeroSet::favorite`). A Jellyfin page has
/// no bookmark, so the toggle keeps a round button wherever the row has room for two.
pub fn action(set: HeroSet) -> Option<HeroCtl> {
    set.favorite.map(|on| HeroCtl::Fin(if on { FinCtl::Unfavorite } else { FinCtl::Favorite }))
}

/// The page's `HeroSet::favorite`: a movie, show or episode, where the server keeps favourites.
pub fn favorite(d: Option<&Detail>) -> Option<bool> {
    d.filter(|d| matches!(d.kind.as_str(), "movie" | "show" | "episode"))
        .and_then(|d| plx_plex::plex::favorite_mark(&d.rk))
}

/// A press: the mark flips at once, the server's answer arrives later, and a refusal flips it back.
pub fn press(ctl: FinCtl, d: Option<&Detail>) {
    if let Some(d) = d {
        plx_plex::plex::set_favorite_mark(&d.rk, ctl == FinCtl::Favorite);
    }
}

/// The focus after a press flipped the face: the other face, when `ctl` is a face `set` no longer
/// shows and the row draws the other (not one moved under …). `None` for every other control, which
/// upstream's own rule carries.
pub fn carried(set: HeroSet, ctl: HeroCtl) -> Option<HeroCtl> {
    let HeroCtl::Fin(c) = ctl else { return None };
    let shown = action(set)?;
    (shown == HeroCtl::Fin(c.other()) && super::hero::index_of(set, shown).is_some()).then_some(shown)
}

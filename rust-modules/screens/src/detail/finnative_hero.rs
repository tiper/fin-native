//! FinNative's own controls on the Detail hero: the favourite toggle and *Add to Playlist*, where the
//! server keeps favourites (a Jellyfin server, which keeps playlists too). Upstream's `hero.rs` knows them only as [`HeroCtl::Fin`], and each of its tables
//! hands that variant here in one line, so its own controls, ids and tests stay upstream's.

use std::ffi::CStr;

use plx_data::metadata::Detail;
use plx_machine::machine::{Cx, Effects, Fx};
use plx_ui::icons::Icon;

use super::hero::{self, HeroCtl, HeroSet, HERO_ELEM_RANGE_END};
use super::DetailScreen;
use crate::registry::{AppFx, ContentLike, ItemMenuAction, ItemMenuReq};

/// The toggle's two faces, and *Add to Playlist*. The outlined heart is worn while the item is not a
/// favourite, the filled heart once it is: each names what pressing it does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FinCtl {
    Favorite,
    Unfavorite,
    /// opens the user's playlists to add the page's item to one (the item menu's *Add to Playlist*)
    AddToPlaylist,
}

/// The faces' ids sit at the top of the hero's elem range, far from upstream's, which grow up from 0.
pub const ELEM_ADD_TO_PLAYLIST: u32 = HERO_ELEM_RANGE_END - 3;
pub const ELEM_FAVORITE: u32 = HERO_ELEM_RANGE_END - 2;
pub const ELEM_UNFAVORITE: u32 = HERO_ELEM_RANGE_END - 1;

const ALL: [FinCtl; 3] = [FinCtl::Favorite, FinCtl::Unfavorite, FinCtl::AddToPlaylist];

impl FinCtl {
    pub const fn elem(self) -> u32 {
        match self {
            FinCtl::Favorite => ELEM_FAVORITE,
            FinCtl::Unfavorite => ELEM_UNFAVORITE,
            FinCtl::AddToPlaylist => ELEM_ADD_TO_PLAYLIST,
        }
    }
    /// The accessibility word (`detail.hero.<word>`). Kept out of `HeroCtl::a11y_name`'s own table so
    /// the upstream test that reads that table back (`tests/test_a11y_tool.py`) sees upstream's
    /// controls only; `tests/test_finnative_a11y.py` pins these.
    pub const fn a11y_name(self) -> &'static str {
        match self {
            FinCtl::Favorite => "favorite",
            FinCtl::Unfavorite => "unfavorite",
            FinCtl::AddToPlaylist => "add_to_playlist",
        }
    }
    /// Both faces write the server's favourite, so the page never seats itself on one. *Add to
    /// Playlist* only opens the list (the write is a further, deliberate press there).
    pub const fn writes_account(self) -> bool {
        match self {
            FinCtl::Favorite | FinCtl::Unfavorite => true,
            FinCtl::AddToPlaylist => false,
        }
    }
    /// The icon and the words of the face, for its round button and its row under ….
    pub fn face(self) -> (Icon, &'static CStr) {
        match self {
            FinCtl::Favorite => (Icon::Heart, plx_os::i18n::msg::browse_jf_favorite_add_c()),
            FinCtl::Unfavorite => (Icon::HeartFill, plx_os::i18n::msg::browse_jf_favorite_remove_c()),
            FinCtl::AddToPlaylist => (Icon::Collection, plx_os::i18n::msg::browse_jf_playlist_add_c()),
        }
    }
    fn other(self) -> Self {
        match self {
            FinCtl::Favorite => FinCtl::Unfavorite,
            FinCtl::Unfavorite => FinCtl::Favorite,
            FinCtl::AddToPlaylist => FinCtl::AddToPlaylist,
        }
    }
}

pub fn of_elem(e: u32) -> Option<HeroCtl> {
    ALL.into_iter().find(|c| c.elem() == e).map(HeroCtl::Fin)
}

pub fn of_a11y_name(word: &str) -> Option<HeroCtl> {
    ALL.into_iter().find(|c| c.a11y_name() == word).map(HeroCtl::Fin)
}

/// The toggle's face in [`super::hero::actions`]: in the face of the item's state, and only where the
/// server keeps favourites (`HeroSet::favorite`). A Jellyfin page has no bookmark, so the toggle keeps a
/// round button wherever the row has room for two.
pub fn action(set: HeroSet) -> Option<HeroCtl> {
    set.favorite.map(|on| HeroCtl::Fin(if on { FinCtl::Unfavorite } else { FinCtl::Favorite }))
}

/// **FinNative's actions, in their place in [`super::hero::actions`]**: right after the watch toggle, the
/// favourite toggle ([`action`]) and then *Add to Playlist*. Both stand where the server keeps favourites
/// (`HeroSet::favorite`): a Jellyfin server, which keeps playlists too, on a movie, show or episode. No new
/// `HeroSet` field carries the second, so upstream's `HeroSet` literals stay as they are.
pub fn actions(set: HeroSet) -> impl Iterator<Item = HeroCtl> {
    action(set).into_iter().chain(set.favorite.map(|_| HeroCtl::Fin(FinCtl::AddToPlaylist)))
}

/// The page's `HeroSet::favorite`: a movie, show or episode, where the server keeps favourites.
pub fn favorite(d: Option<&Detail>) -> Option<bool> {
    d.filter(|d| matches!(d.kind.as_str(), "movie" | "show" | "episode"))
        .and_then(|d| plx_plex::plex::favorite_mark(&d.rk))
}

/// A press of the toggle: the mark flips at once, the server's answer arrives later, and a refusal flips
/// it back.
pub fn press(ctl: FinCtl, d: Option<&Detail>) {
    if let Some(d) = d {
        plx_plex::plex::set_favorite_mark(&d.rk, ctl == FinCtl::Favorite);
    }
}

impl DetailScreen {
    /// **A press of a FinNative control** (`activate_hero`'s one fork arm). The toggle is [`press`];
    /// *Add to Playlist* asks the application for the playlists' picker with the item menu's own action
    /// (`ItemMenuAction::fin_add_to_playlist`, the row a card's menu commits), growing out of the control's
    /// disc, or out of the `…` button when the control was pressed from under it (`menu_anchor`), exactly as
    /// the hero's Play Version and Audio & Subtitles panels do.
    pub(super) fn press_fin<H: ContentLike>(
        &mut self,
        ctl: FinCtl,
        menu_anchor: Option<[u32; 4]>,
        cx: &Cx<'_, H>,
        fx: &mut Effects<'_, H>,
        meta: plx_data::metadata::MetadataView<'_>,
    ) {
        if ctl != FinCtl::AddToPlaylist {
            press(ctl, self.detail(meta));
            return;
        }
        let Some(d) = self.detail(meta) else { return };
        let set = self.hero_set(meta);
        let me = HeroCtl::Fin(ctl);
        let drawn = hero::index_of(set, me).map(|i| {
            let widths = hero::hero_widths(cx.measure, set, set.restart, self.disc_unfurl.map(|s| s.pos), self.named_episode(meta));
            let mut rect = hero::hero_btn_rect_at(set, i, self.hero_chain(cx.measure, meta).btn_y, widths);
            rect.y -= self.scroll.pos;
            [rect.x, rect.y, rect.w, rect.h].map(f32::to_bits)
        });
        let Some(anchor) = menu_anchor.or(drawn) else { return };
        let opener = (self.entry, if menu_anchor.is_some() { hero::ELEM_MORE } else { me.elem() });
        fx.push(Fx::App(AppFx::ItemMenu(ItemMenuReq {
            act: ItemMenuAction::fin_add_to_playlist(&d.rk, anchor, opener),
            sid: d.sid,
            item: None,
            season: None,
            loaded_episode: false,
            from_home: false,
        })));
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

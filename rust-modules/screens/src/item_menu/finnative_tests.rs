//! FinNative's favourite row on the item menus, pinned here so PlxNative's `item_menu.rs` tests
//! keep their own tables.

use plx_ui::menu::Class;
use super::*;
use plx_machine::machine::Canon;
use plx_ui::form::{Form, FormId, FormTable};
use plx_machine::machine::{EntryId, FocusKey};

/// A card's section with only the favourite row's builder run on it, read back by identity.
fn favourite_rows(kind: i32, marked: Option<bool>) -> Vec<(ItemRow, Action, String)> {
    let m = PmsMovie { rk: "42".into(), kind, ..Default::default() };
    let mut t = FormTable::<ItemRow, Action, MenuPage>::with_class(crate::registry::BAND, Class::Action);
    t.set(Form::new().section(favorite_row(FormSection::new(""), &m, marked)), None);
    (0..t.table.n_rows() as usize)
        .filter_map(|i| {
            let id = *t.id_at(i)?;
            Some((id, t.binding_at(i)?.action.clone(), t.table.sections[0].rows[i].label.clone()))
        })
        .collect()
}

/// A movie, show or episode the server keeps a mark for gets ONE row stating what its press does:
/// *Add to favourites* while unmarked, *Remove from favourites* while marked, each naming the item.
/// A season, or a server that keeps no favourites (`None`, Plex), gets none.
#[test]
fn the_favourite_row_states_its_press_and_names_the_item() {
    for kind in [0, 1, 3] {
        assert_eq!(
            favourite_rows(kind, Some(false)),
            [(
                ItemRow::Fin(FinRow::Favorite),
                Action::Fin(FinAction::Favorite("42".into())),
                plx_os::i18n::msg::browse_jf_favorite_add().to_string(),
            )],
            "kind {kind}, unmarked"
        );
        assert_eq!(
            favourite_rows(kind, Some(true)),
            [(
                ItemRow::Fin(FinRow::Unfavorite),
                Action::Fin(FinAction::Unfavorite("42".into())),
                plx_os::i18n::msg::browse_jf_favorite_remove().to_string(),
            )],
            "kind {kind}, marked"
        );
        assert!(favourite_rows(kind, None).is_empty(), "kind {kind}: no favourites on the server, no row");
    }
    assert!(favourite_rows(2, Some(false)).is_empty(), "a season has no favourite row");
    assert!(favourite_rows(2, Some(true)).is_empty(), "a season has no favourite row");
}

/// The press is the write its row says, on the item the menu was opened on.
#[test]
fn the_favourite_actions_write_their_own_mark_on_their_item() {
    let add = Action::Fin(FinAction::Favorite("42".into()));
    let remove = Action::Fin(FinAction::Unfavorite("42".into()));
    for a in [&add, &remove] {
        assert!(a.has_subject(), "{a:?} names what it acts on");
        assert_eq!(a.rk(), "42");
        assert_eq!(a.watch_write(), None, "{a:?} is no watch-state write");
    }
}

/// The recorded shape: FinNative's tags (16, 17) follow upstream's last one, and the payload is the
/// ratingKey alone, as for every ratingKey-keyed action.
#[test]
fn the_favourite_actions_keep_their_recorded_tags() {
    for (a, tag) in [(FinAction::Favorite("42".into()), 17), (FinAction::Unfavorite("42".into()), 18)] {
        let mut got = Canon::new();
        Action::Fin(a).write(&mut got);
        let mut want = Canon::new();
        want.u32(tag).str("42");
        assert_eq!(got.finish(), want.finish(), "tag {tag}");
    }
}

/// The rows keep their focus keys (14, 15) and accessibility names (`itemmenu.favorite`,
/// `itemmenu.unfavorite`; `tests/test_finnative_a11y.py` reads them), and neither collides with a
/// fixed row of upstream's. A merge that brings an upstream row onto 14 or 15 fails here: move the
/// fork's keys, never upstream's.
#[test]
fn the_favourite_rows_keep_their_keys_and_names_clear_of_upstreams() {
    let fork = [(ItemRow::Fin(FinRow::Favorite), 14, "favorite"), (ItemRow::Fin(FinRow::Unfavorite), 15, "unfavorite")];
    let upstream = [
        ItemRow::GoToItem, ItemRow::GoToShow, ItemRow::MarkWatched, ItemRow::MarkUnwatched,
        ItemRow::PlayFromStart, ItemRow::PlayTrailer, ItemRow::RemoveFromDeck, ItemRow::Play,
        ItemRow::GoToCatalog, ItemRow::WatchlistRemove, ItemRow::WatchlistAdd, ItemRow::PlayVersion,
    ];
    for (row, key, name) in fork {
        assert_eq!(row.key().0, key, "{row:?}'s focus key");
        assert_eq!(row.a11y_name(), name, "{row:?}'s accessibility name");
        for up in upstream {
            assert_ne!(up.key(), row.key(), "{up:?} shares {row:?}'s key");
            assert_ne!(up.a11y_name(), name, "{up:?} shares {row:?}'s name");
        }
    }
}

/// A Live TV channel's menu is its favourite row alone: no watch state, page or versions to offer.
#[test]
fn a_channel_menu_is_the_favourite_row_alone() {
    let m = PmsMovie { rk: "livetv:jf:ab12".into(), kind: plx_data::livetv::KIND_LIVE_CHANNEL, ..Default::default() };
    let rows = |marked| {
        let mut t = FormTable::<ItemRow, Action, MenuPage>::with_class(crate::registry::BAND, Class::Action);
        t.set(super::channel_form(&m, marked), None);
        (0..t.table.n_rows() as usize).filter_map(|i| Some(t.binding_at(i)?.action.clone())).collect::<Vec<_>>()
    };
    assert_eq!(rows(Some(false)), [Action::Fin(FinAction::Favorite("livetv:jf:ab12".into()))]);
    assert_eq!(rows(Some(true)), [Action::Fin(FinAction::Unfavorite("livetv:jf:ab12".into()))]);
    assert!(rows(None).is_empty(), "a server that keeps no favourites offers none");
}

/// A card's section with the fork's whole row builder run on it, read back by identity.
fn fork_rows(kind: i32, marked: Option<bool>, playlists: bool) -> Vec<ItemRow> {
    let m = PmsMovie { rk: "42".into(), kind, ..Default::default() };
    let mut t = FormTable::<ItemRow, Action, MenuPage>::with_class(crate::registry::BAND, Class::Action);
    t.set(Form::new().section(playlist_row(favorite_row(FormSection::new(""), &m, marked), &m, playlists)), None);
    (0..t.table.n_rows() as usize).filter_map(|i| t.id_at(i).copied()).collect()
}

/// *Add to Playlist* follows the favourite row on a movie, show, season or episode, only where the
/// server keeps playlists; a collection card has none.
#[test]
fn add_to_playlist_follows_the_favourite_row_where_the_server_keeps_playlists() {
    let add = ItemRow::Fin(FinRow::AddToPlaylist);
    assert_eq!(fork_rows(0, Some(false), true), [ItemRow::Fin(FinRow::Favorite), add]);
    assert_eq!(fork_rows(2, Some(false), true), [add], "a season adds its episodes");
    assert_eq!(fork_rows(3, None, true), [add]);
    assert!(fork_rows(0, None, false).is_empty(), "no playlists on the server (Plex), no row");
    assert!(fork_rows(plx_data::pms::KIND_COLLECTION, None, true).is_empty());
    let m = PmsMovie { rk: "42".into(), kind: 1, ..Default::default() };
    let mut t = FormTable::<ItemRow, Action, MenuPage>::with_class(crate::registry::BAND, Class::Action);
    t.set(Form::new().section(playlist_row(FormSection::new(""), &m, true)), None);
    assert_eq!(
        t.binding_at(0).map(|b| b.action.clone()),
        Some(Action::Fin(FinAction::AddToPlaylist { rk: "42".into(), at: None }))
    );
    assert_eq!(t.table.sections[0].rows[0].label, plx_os::i18n::msg::browse_jf_playlist_add());
}

/// A playlist card's menu is *Edit Playlist* alone, carrying the card's title; any other card's is upstream's.
#[test]
fn a_playlist_card_menu_is_edit_playlist_alone() {
    let m = PmsMovie { rk: "77".into(), kind: plx_data::pms::KIND_COLLECTION, title: "Mix".into(), ..Default::default() };
    let form = edit_menu(&m);
    let mut t = FormTable::<ItemRow, Action, MenuPage>::with_class(crate::registry::BAND, Class::Action);
    t.set(form, None);
    assert_eq!(t.table.n_rows(), 1);
    assert_eq!(t.id_at(0), Some(&ItemRow::Fin(FinRow::EditPlaylist)));
    assert_eq!(
        t.binding_at(0).map(|b| b.action.clone()),
        Some(Action::Fin(FinAction::EditPlaylist { rk: "77".into(), title: "Mix".into() }))
    );
    assert!(playlist_menu(&m).is_none(), "a collection that does not say it is a playlist (Plex: none does)");
    let playlist = PmsMovie { subtype: Some("playlist".into()), ..m };
    assert!(playlist_menu(&playlist).is_some());
    let unkeyed = PmsMovie { rk: String::new(), ..playlist };
    assert!(playlist_menu(&unkeyed).is_none());
    assert!(!is_playlist_card(&PmsMovie { rk: "77".into(), kind: 0, ..Default::default() }));
}

/// The commit gives *Add to Playlist* the card the menu stood beside; every other action passes as it is.
#[test]
fn the_commit_anchors_add_to_playlist_on_the_menus_card() {
    let m = PmsMovie { rk: "42".into(), kind: 0, ..Default::default() };
    let arg = ItemMenuArg {
        sid: m.sid,
        rk: m.rk.clone(),
        kind: crate::registry::ItemMenuKind::Card { row: Box::new(m.clone()), from_deck: false },
        host: EntryId(5),
        focus: Some(FocusKey { entry: EntryId(5), elem: 9 }),
        anchor: [1, 2, 3, 4],
        loaded_episode: false,
        from_home: true,
        catalog: None,
        watchlist: None,
    };
    let act = anchored(Action::Fin(FinAction::AddToPlaylist { rk: "42".into(), at: None }), &arg);
    let want = At { anchor: [1, 2, 3, 4], host: EntryId(5), focus: Some(FocusKey { entry: EntryId(5), elem: 9 }), hero: false };
    assert_eq!(act, Action::Fin(FinAction::AddToPlaylist { rk: "42".into(), at: Some(want) }));
    let fav = Action::Fin(FinAction::Favorite("42".into()));
    assert_eq!(anchored(fav.clone(), &arg), fav);
    let hero = Action::fin_add_to_playlist("42", [9; 4], (EntryId(2), 30));
    assert_eq!(anchored(hero.clone(), &arg), hero, "the hero's control already says where it is");
    let Action::Fin(FinAction::AddToPlaylist { at: Some(at), .. }) = hero else { panic!("{hero:?}") };
    assert!(at.hero);
    assert_eq!(at.focus, Some(FocusKey { entry: EntryId(2), elem: 30 }));
}

/// The playlist actions name their item and keep their recorded tags (19, 20).
#[test]
fn the_playlist_actions_keep_their_tags() {
    for (a, tag) in [
        (FinAction::AddToPlaylist { rk: "42".into(), at: None }, 19),
        (FinAction::EditPlaylist { rk: "42".into(), title: "Mix".into() }, 20),
    ] {
        let a = Action::Fin(a);
        assert!(a.has_subject());
        let mut got = Canon::new();
        a.write(&mut got);
        let mut want = Canon::new();
        want.u32(tag).str("42");
        assert_eq!(got.finish(), want.finish(), "tag {tag}");
    }
}

/// The playlist rows keep their focus keys (16, 17) and names, clear of upstream's fixed rows.
#[test]
fn the_playlist_rows_keep_their_keys_and_names_clear_of_upstreams() {
    let fork = [(ItemRow::Fin(FinRow::AddToPlaylist), 16, "add_to_playlist"), (ItemRow::Fin(FinRow::EditPlaylist), 17, "edit_playlist")];
    let upstream = [
        ItemRow::GoToItem, ItemRow::GoToShow, ItemRow::MarkWatched, ItemRow::MarkUnwatched,
        ItemRow::PlayFromStart, ItemRow::PlayTrailer, ItemRow::RemoveFromDeck, ItemRow::Play,
        ItemRow::GoToCatalog, ItemRow::WatchlistRemove, ItemRow::WatchlistAdd, ItemRow::PlayVersion,
    ];
    for (row, key, name) in fork {
        assert_eq!(row.key().0, key, "{row:?}'s focus key");
        assert_eq!(row.a11y_name(), name, "{row:?}'s accessibility name");
        for up in upstream {
            assert_ne!(up.key(), row.key(), "{up:?} shares {row:?}'s key");
            assert_ne!(up.a11y_name(), name, "{up:?} shares {row:?}'s name");
        }
    }
}

//! FinNative's favourite toggle and *Add to Playlist* on the Detail hero, pinned here so the upstream hero tests
//! (`tests.rs`, `no_driver_tests.rs`) keep PlxNative's own tables. The one thing those files still carry
//! is the `favorite: None` field of a `HeroSet` literal, which the compiler requires.

use super::*;

/// Both faces of the toggle write to the server, name their page's own item, and have an accessibility
/// word of their own that reads back (`tests/test_finnative_a11y.py` pins the ids that carry the subject).
#[test]
fn the_favourite_toggle_writes_names_its_item_and_has_its_own_words() {
    let d = Detail { rk: "item".into(), ..Default::default() };
    for (ctl, word) in [(FAV, "favorite"), (UNFAV, "unfavorite")] {
        assert!(ctl.writes_account(), "{ctl:?} changes the server's favourite");
        assert!(!ctl.starts_playback(), "{ctl:?} plays nothing");
        assert_eq!(hero_control_subject(ctl, &d, None), Some("item"), "{ctl:?} acts on the page's item");
        assert_eq!(ctl.a11y_name(), word);
        assert_eq!(hero::HeroCtl::of_a11y_name(word), Some(ctl));
    }
}

/// A copy of `no_driver_tests`' `only_the_controls_that_play_lose_their_stop_and_the_row_is_never_empty`
/// sweep (keep the two in step at a merge), repeated over the rows with a favourite toggle,
/// every rule of it: the row's stops, their order and span, the column lookup, the default stop (which
/// never writes, so is never the toggle) and full-trailer mode.
#[test]
fn a_row_with_the_favourite_toggle_keeps_the_no_driver_rules() {
    for mark in [PosterMark::None, PosterMark::InProgress, PosterMark::Watched] {
        for favorite in [Some(false), Some(true)] {
            for bits in 0..256u32 {
                let set = hero::HeroSet {
                    favorite, delete: false, play_trailer: bits & 128 != 0,
                    watchlist: bits & 1 != 0, go_show: bits & 2 != 0, version: bits & 4 != 0, restart: bits & 8 != 0,
                    trailer: bits & 16 != 0, alt: bits & 32 != 0, tracks: bits & 64 != 0, mark,
                    catalog: false,
                };
                let (all, drawn) = hero::hero_ctls(set);
                for stops in [hero::Stops::default(), hero::Stops { no_playback: true, ..Default::default() }] {
                    let (visible, n) = hero::visible_ctls(set, stops);
                    assert!(n >= 1, "{set:?} {stops:?}: the row is never empty");
                    assert!(visible[..n].iter().all(|c| hero::focusable(*c, stops)));
                    assert_eq!(hero::first_stop(set, stops), visible[0], "{set:?} {stops:?}");
                    let want: Vec<_> = all[..drawn].iter().copied().filter(|c| !(stops.no_playback && c.starts_playback())).collect();
                    assert_eq!(&visible[..n], &want[..], "{set:?} {stops:?}: a subset of the drawn row, in drawn order");
                    let (first, last) = hero::stop_span(set, stops).expect("a stop");
                    assert_eq!((all[first], all[last]), (visible[0], visible[n - 1]), "{set:?} {stops:?}");
                    for col in 0..drawn + 2 {
                        let at = hero::stop_at(set, stops, col);
                        assert_eq!(at, (col < drawn && hero::focusable(all[col], stops)).then(|| all[col]),
                            "{set:?} {stops:?}: column {col}");
                    }
                    let default = hero::default_stop(set, stops);
                    assert_eq!(default, visible[..n].iter().copied().find(|c| !c.writes_account()), "{set:?} {stops:?}");
                    assert!(default.map_or(true, |c| hero::focusable(c, stops) && !c.writes_account()), "{set:?} {stops:?}");
                    if !stops.no_playback {
                        assert_eq!(default, Some(hero::HeroCtl::Play), "{set:?} {stops:?}: with a driver Play stays the default");
                    }
                    if stops.no_playback && !(set.go_show || set.restart || set.version || set.tracks || set.alt || set.play_trailer)
                        && set.favorite.is_none()
                    {
                        assert_eq!(default, None, "{set:?}: a row of writes only has no default stop of its own");
                    }
                }
                for no_playback in [false, true] {
                    let stops = hero::Stops { full_trailer: true, no_playback };
                    assert_eq!(hero::visible_ctls(set, stops).1, 1);
                    assert_eq!(hero::first_stop(set, stops), hero::HeroCtl::Play);
                    assert_eq!(hero::default_stop(set, stops), Some(hero::HeroCtl::Play));
                }
            }
        }
    }
}

// The two faces, named once so the pins below read the same whichever way hero.rs spells them.
const FAV: hero::HeroCtl = hero::HeroCtl::Fin(finnative_hero::FinCtl::Favorite);
const UNFAV: hero::HeroCtl = hero::HeroCtl::Fin(finnative_hero::FinCtl::Unfavorite);
const ADD: hero::HeroCtl = hero::HeroCtl::Fin(finnative_hero::FinCtl::AddToPlaylist);

fn is_fav(c: hero::HeroCtl) -> bool {
    c == FAV || c == UNFAV
}

/// Every `HeroSet` the page can show, with each favourite state.
fn every_set() -> impl Iterator<Item = hero::HeroSet> {
    [PosterMark::None, PosterMark::InProgress, PosterMark::Watched].into_iter().flat_map(|mark| {
        (0..128u32).flat_map(move |bits| {
            [None, Some(false), Some(true)].map(|favorite| hero::HeroSet {
                favorite, delete: false, play_trailer: false,
                watchlist: bits & 1 != 0, go_show: bits & 2 != 0, version: bits & 4 != 0, restart: bits & 8 != 0,
                trailer: bits & 16 != 0, alt: bits & 32 != 0, tracks: bits & 64 != 0, mark,
                catalog: false,
            })
        })
    })
}

/// The toggle is one more action, right after the watch toggle, wearing the face its press would undo:
/// the outlined heart while the item is not a favourite, the filled one once it is; *Add to Playlist*
/// comes last. Both are absent where the server keeps no favourites, and every other action keeps
/// upstream's order around them.
#[test]
fn the_toggle_is_the_action_after_the_watch_toggle_in_the_face_of_its_state() {
    for set in every_set() {
        let (with, n) = hero::actions(set);
        let (without, m) = hero::actions(hero::HeroSet { favorite: None, ..set });
        let Some(on) = set.favorite else {
            assert!(!with[..n].iter().any(|c| is_fav(*c)), "{set:?}");
            continue;
        };
        assert_eq!(n, m + 2, "{set:?}");
        let watch = without[..m].iter().position(|c| c.is_watch()).unwrap();
        let mut expected = without[..m].to_vec();
        expected.insert(watch + 1, if on { UNFAV } else { FAV });
        expected.push(ADD);
        assert_eq!(&with[..n], &expected[..], "{set:?}");
    }
}

/// Wherever the row shows the toggle it is a closed round button, never an unfurling disc; where the
/// row has no room it moves under … and the menu row has its own icon and words.
#[test]
fn the_toggle_is_a_round_button_or_an_overflow_row() {
    let cw = hero::HeroWidths { pill: 200.0, alt: 300.0, disc: [hero::CD; hero::DISCS] };
    for set in every_set().filter(|s| s.favorite.is_some()) {
        let face_ctl = if set.favorite == Some(true) { UNFAV } else { FAV };
        let (moved, k) = hero::overflow_ctls(set);
        match hero::index_of(set, face_ctl) {
            Some(i) => {
                assert_eq!(hero::hero_btn_rect_at(set, i, 0.0, cw).w, hero::CD, "{set:?}");
                assert!(!moved[..k].contains(&face_ctl), "{set:?}");
            }
            None => assert!(moved[..k].contains(&face_ctl), "{set:?}: in the row or under …"),
        }
        assert_eq!(hero::disc_verb(face_ctl, false), None);
        assert_eq!(hero::disc_slot(face_ctl), None);
        assert!(hero::face(face_ctl).is_some());
    }
}

/// Each face is an identity of its own in the hero's elem range, distinct from every upstream control
/// and from the failed page's *Try again*, and a focus key on it locates the hero control (a face that
/// located as *Try again* could never hold focus on a loaded page).
#[test]
fn each_face_is_its_own_hero_identity() {
    let upstream = [
        hero::ELEM_PLAY, hero::ELEM_RESTART, hero::ELEM_ALT, hero::ELEM_MARK_WATCHED, hero::ELEM_MARK_UNWATCHED,
        hero::ELEM_TRAILER, hero::ELEM_WATCHLIST, hero::ELEM_VERSION, hero::ELEM_GO_TO_SHOW, hero::ELEM_MORE,
        hero::ELEM_AUDIO_SUBTITLES, failed::RETRY_ELEM,
    ];
    assert_ne!(FAV.elem(), UNFAV.elem());
    assert!(![FAV.elem(), UNFAV.elem()].contains(&ADD.elem()));
    for ctl in [FAV, UNFAV, ADD] {
        let e = ctl.elem();
        assert!(e < hero::HERO_ELEM_RANGE_END);
        assert!(!upstream.contains(&e), "{ctl:?} shares elem {e} with an upstream control");
        assert_eq!(hero::HeroCtl::of_elem(e), Some(ctl));
        assert!(matches!(DetailScreen::locate_local(e, false), Some(Located::Hero(c)) if c == ctl), "{ctl:?}");
    }
}

/// A press flips the face, and the focus stays on the toggle: each face carries to the other when the
/// set shows the other, a face still shown keeps the focus, and nothing carries where the server keeps
/// no favourites. `focus_after` is `DetailScreen::reconcile`'s order: the fork's line, then upstream's.
#[test]
fn a_flipped_favourite_carries_the_focus_to_its_other_face() {
    let focus_after = |set, ctl| finnative_hero::carried(set, ctl).or(hero::index_of(set, ctl).map(|_| ctl));
    let base = hero::HeroSet { restart: true, ..Default::default() };
    let not_fav = hero::HeroSet { favorite: Some(false), ..base };
    let fav = hero::HeroSet { favorite: Some(true), ..base };
    assert_eq!(focus_after(fav, FAV), Some(UNFAV));
    assert_eq!(focus_after(not_fav, UNFAV), Some(FAV));
    assert_eq!(focus_after(fav, UNFAV), Some(UNFAV));
    assert_eq!(focus_after(base, FAV), None, "no favourites on this server");
    let crowded = hero::HeroSet { watchlist: true, favorite: Some(true), ..base };
    assert_eq!(hero::index_of(crowded, UNFAV), None, "the toggle is under …");
    assert_eq!(finnative_hero::carried(crowded, FAV), None, "a face under … is not carried to");
    for ctl in [hero::HeroCtl::Play, hero::HeroCtl::MarkWatched, hero::HeroCtl::MarkUnwatched, hero::HeroCtl::Restart] {
        assert_eq!(finnative_hero::carried(fav, ctl), None, "{ctl:?} is upstream's to carry");
    }
}

/// *Add to Playlist* opens the list and writes nothing itself, so the page may seat on it and its id carries
/// no subject (only a write is pressed by name, `tests/test_finnative_a11y.py`: the picker's rows name the
/// item); it has its own words and reads back from its accessibility word.
#[test]
fn add_to_playlist_writes_nothing_itself_names_no_subject_and_has_its_own_words() {
    let d = Detail { rk: "item".into(), ..Default::default() };
    assert!(!ADD.writes_account(), "the write is the picker's, a further press");
    assert!(!ADD.starts_playback());
    assert_eq!(hero_control_subject(ADD, &d, None), None, "the page fixes what it opens the list for");
    assert_eq!(ADD.a11y_name(), "add_to_playlist");
    assert_eq!(hero::HeroCtl::of_a11y_name("add_to_playlist"), Some(ADD));
    assert!(hero::face(ADD).is_some());
    assert_eq!(hero::disc_verb(ADD, false), None);
    assert_eq!(finnative_hero::carried(hero::HeroSet { favorite: Some(true), ..Default::default() }, ADD), None);
}

/// Wherever the server keeps favourites the control stands in the row as a round button, or under ….
#[test]
fn add_to_playlist_is_a_round_button_or_an_overflow_row() {
    let cw = hero::HeroWidths { pill: 200.0, alt: 300.0, disc: [hero::CD; hero::DISCS] };
    for set in every_set() {
        let (all, n) = hero::actions(set);
        assert_eq!(all[..n].contains(&ADD), set.favorite.is_some(), "{set:?}");
        if set.favorite.is_none() {
            continue;
        }
        let (moved, k) = hero::overflow_ctls(set);
        match hero::index_of(set, ADD) {
            Some(i) => {
                assert_eq!(hero::hero_btn_rect_at(set, i, 0.0, cw).w, hero::CD, "{set:?}");
                assert!(!moved[..k].contains(&ADD), "{set:?}");
            }
            None => assert!(moved[..k].contains(&ADD), "{set:?}: in the row or under …"),
        }
    }
}

/// A press asks the application for the playlists' picker with the item menu's own action, growing out
/// of the `…` button it was pressed from under; with neither a drawn control nor a menu it asks nothing.
#[test]
fn add_to_playlist_asks_for_the_picker_from_where_it_was_pressed() {
    use plx_machine::machine::{Effects, InstanceId, MachineId};
    let store = super::tests::test_store;
    let _guard = plx_base::testlock::serial();
    let d = Detail { sid: ServerId::UNSET, rk: "item".into(), kind: "movie".into(), ..Default::default() };
    plx_data::metadata::set_current_for_test(store().state_mut(), Some(d));
    let mut screen = super::tests::bare_held(ServerId::UNSET, "item");
    let measure = plx_ui::fixture::FixtureMeasure;
    let cx = Cx::<super::tests::TestHost> {
        views: crate::registry::caption_fixture(),
        tick: Default::default(),
        measure: &measure,
        press: Default::default(),
        modal: Default::default(),
        page_image: Default::default(),
        hold_hint: Default::default(),
        focus: Default::default(),
        owner: plx_machine::machine::InputOwner::Entry(EntryId(7)),
    };
    let press = |screen: &mut DetailScreen, menu_anchor| {
        let mut effects = Vec::new();
        let mut present = plx_machine::present::Present::new();
        {
            let mut fx = Effects::new(&mut effects, MachineId::Instance(InstanceId(1)), &mut present);
            screen.press_fin(finnative_hero::FinCtl::AddToPlaylist, menu_anchor, &cx, &mut fx, store().view().into());
        }
        effects
            .into_iter()
            .filter_map(|e| match e.fx {
                Fx::App(AppFx::ItemMenu(req)) => Some(req.act),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let acts = press(&mut screen, Some([1, 2, 3, 4]));
    let want = crate::registry::ItemMenuAction::fin_add_to_playlist("item", [1, 2, 3, 4], (EntryId(7), hero::ELEM_MORE));
    assert_eq!(acts, vec![want]);
    // no favourites on this test server: the control is in no row, and with no menu there is no anchor
    assert!(press(&mut screen, None).is_empty());
    plx_data::metadata::set_current_for_test(store().state_mut(), None);
}

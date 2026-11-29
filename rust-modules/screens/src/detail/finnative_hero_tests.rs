//! FinNative's favourite toggle on the Detail hero, pinned here so the upstream hero tests
//! (`tests.rs`, `no_driver_tests.rs`) keep PlxNative's own tables. The one thing those files still carry
//! is the `favorite: None` field of a `HeroSet` literal, which the compiler requires.

use super::*;

/// Both faces of the toggle write to the server, name their page's own item, and have an accessibility
/// word of their own that reads back (`tests/test_finnative_a11y.py` pins the ids that carry the subject).
#[test]
fn the_favourite_toggle_writes_names_its_item_and_has_its_own_words() {
    let d = Detail { rk: "item".into(), ..Default::default() };
    for (ctl, word) in [(hero::HeroCtl::Favorite, "favorite"), (hero::HeroCtl::Unfavorite, "unfavorite")] {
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
            for bits in 0..128u32 {
                let set = hero::HeroSet {
                    favorite,
                    watchlist: bits & 1 != 0, go_show: bits & 2 != 0, version: bits & 4 != 0, restart: bits & 8 != 0,
                    trailer: bits & 16 != 0, alt: bits & 32 != 0, tracks: bits & 64 != 0, mark,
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
                    if stops.no_playback && !(set.go_show || set.restart || set.version || set.tracks || set.alt) {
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

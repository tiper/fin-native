//! FinNative's Live TV additions, pinned here so PlxNative's `livetv_tests.rs` keeps its own tables: the hold menu on a
//! channel plate and the Favourites switch of the scope row.

use super::*;

/// A hold opens a menu on a channel plate only: an odd element is a programme poster, and the Guide's cells are neither.
#[test]
fn only_a_channel_plate_has_a_hold_menu_tile() {
    let (store, _screen) = seeded();
    let context = cx(store.view(), None);
    let tile = plate(&context, FIRST_CARD_ELEM + 2).expect("channel 102's plate");
    assert_eq!(tile.title, "102 Cartoons");
    assert!(plate(&context, FIRST_CARD_ELEM + 1).is_none(), "a programme poster");
    assert!(plate(&context, GUIDE_FIRST_ELEM).is_none(), "a Guide cell");
}

/// The Favourites switch is the scope row's last stop where the server keeps favourites, after Browse's filter.
#[test]
fn the_favourites_switch_is_the_scope_rows_last_stop() {
    let (_store, mut screen) = seeded();
    let stops = |screen: &LiveTvScreen| (0..screen.page.head_stops()).filter_map(|n| screen.page.head_elem(n)).collect::<Vec<_>>();
    assert_eq!(stops(&screen), [WHATS_ON_ELEM, GUIDE_ELEM, BROWSE_ELEM], "Plex keeps none");
    screen.page.favourites = Some(false);
    assert_eq!(stops(&screen), [WHATS_ON_ELEM, GUIDE_ELEM, BROWSE_ELEM, FAVOURITES_ELEM]);
    let _guards = browse_guards();
    let (_store, mut screen) = browse_over(browse_lineup());
    screen.page.favourites = Some(false);
    assert_eq!(stops(&screen), [WHATS_ON_ELEM, GUIDE_ELEM, BROWSE_ELEM, FILTER_ELEM, FAVOURITES_ELEM]);
}

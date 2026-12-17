use super::*;
use super::test_support::World;
use plx_ui::widgets::{TAB_KEY_CHIP, TAB_KEY_ROOM};

fn enter_a_room(w: &mut World) {
    let mut bridge = w.bridge.bridge();
    *bridge.watch_party = crate::app::watch_party::WatchParty::in_room_for_test();
    assert!(bridge.publish_watch_party(1000), "premise: the room is published");
}

fn drawn_in_the_room_band(w: &mut World, text: &str) -> Vec<plx_ui::draw_census::Run> {
    let band = plx_ui::widgets::room_button::ROOM_CAP_MAX;
    w.drawn().runs.into_iter()
        .filter(|run| run.text == text && run.at.x >= band.x && run.at.x < band.x + band.w && run.at.y < band.y + band.h)
        .collect()
}

fn step_the_bar(w: &mut World) {
    let mut glass = plx_ui::frame::glass::GlassPlan::new();
    for _ in 0..40 {
        w.bridge.bridge().update_home_chrome(&mut w.d, &mut glass, 0.016);
    }
}

fn walk_to_the_chip(w: &mut World) {
    for _ in 0..14 {
        if w.elem() == Some(TAB_KEY_CHIP) { break; }
        w.press(if w.on_nav() { Key::Left } else { Key::Up });
    }
    assert_eq!(w.elem(), Some(TAB_KEY_CHIP), "premise: the chip holds focus");
}

#[test]
fn in_a_room_the_button_after_the_chip_opens_the_watch_party_page_by_keys() {
    let worlds: [(&str, fn() -> World); 5] = [
        ("home", || World::home_grid("route-room-home", 3, 5)),
        ("search", || World::search_results("route-room-search", |_| Vec::new())),
        ("library", || World::movies_library("route-room-library", false)),
        ("recommended", || World::recommended("route-room-recommended")),
        ("watchlist", || World::watchlist("route-room-watchlist")),
    ];
    for (name, world) in worlds {
        let mut w = world();
        enter_a_room(&mut w);
        w.settle(2);
        let page = w.d.nav.top_page().map(|e| e.id);
        let label = plx_os::i18n::msg::watch_party_people(2);
        let plate = drawn_in_the_room_band(&mut w, "2");
        assert_eq!(plate.len(), 1, "{name}: the bar draws the room of two's count, got {plate:?}");
        assert_eq!(plate[0].size, plx_ui::widgets::room_button::COUNT_SIZE, "{name}: on the plate");
        assert!(drawn_in_the_room_band(&mut w, &label).is_empty(), "{name}: the label waits for focus");
        walk_to_the_chip(&mut w);
        w.press(Key::Right);
        assert_eq!(w.elem(), Some(TAB_KEY_ROOM), "{name}: Right from the chip is the room button");
        step_the_bar(&mut w);
        let named = drawn_in_the_room_band(&mut w, &label);
        assert_eq!(named.len(), 1, "{name}: focus unfurls the button to {label:?}");
        assert!(named[0].ink[3] > 0.99, "{name}: fully in, at {}", named[0].ink[3]);
        assert!(drawn_in_the_room_band(&mut w, "2").is_empty(), "{name}: the label takes the plate's place");
        assert!(!crate::app::bridge::settings_up(&w.d), "{name}: focus alone opens nothing");
        w.press(Key::Ok);
        w.settle(40);
        assert!(crate::app::bridge::settings_up(&w.d), "{name}: OK presents Settings");
        assert_eq!(crate::app::bridge::overlay_word(&w.d), Some("watch-party"), "{name}: on the Watch Party page");
        assert_eq!(w.d.nav.top_page().map(|e| e.id), page, "{name}: over the page, not in place of it");
    }
}

#[test]
fn the_bar_carries_the_room_button_only_while_the_party_is_in_a_room() {
    let _serial = plx_base::testlock::serial();
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    let room_count = |bridge: &Bridge<'_>| bridge.retained.chrome.read(0.0, 0.0).room.map(|room| room.count);
    bridge.publish_watch_party(1000);
    assert_eq!(room_count(&bridge), None, "outside a room the bar has no room button");
    *bridge.watch_party = crate::app::watch_party::WatchParty::in_room_for_test();
    bridge.publish_watch_party(1000);
    let people = bridge.retained.screen_inputs.watch_party.people_in_room();
    assert!(people.is_some(), "premise: the published view is in a room");
    assert_eq!(room_count(&bridge), people, "the button counts the room the view shows");
    bridge.watch_party.leave(2000);
    bridge.watch_party.pump(2000);
    bridge.publish_watch_party(2000);
    assert_eq!(bridge.retained.screen_inputs.watch_party.people_in_room(), None, "premise: the room is left");
    assert_eq!(room_count(&bridge), None, "leaving takes the button away");
}

#[test]
fn a_room_that_drops_draws_its_count_in_the_amber_plates_ink_and_the_bar_runs_the_fade() {
    let mut w = World::home_grid("route-room-drop", 3, 5);
    enter_a_room(&mut w);
    w.settle(2);
    let rgb = |w: &mut World| {
        let plate = drawn_in_the_room_band(w, "2");
        assert_eq!(plate.len(), 1, "the count, once: {plate:?}");
        [plate[0].ink[0], plate[0].ink[1], plate[0].ink[2]]
    };
    let close = |got: [f32; 3], want: [f32; 4]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-4);
    assert!(close(rgb(&mut w), plx_ui::theme::ACCENT_INK), "premise: a connected room's count");
    {
        let mut bridge = w.bridge.bridge();
        bridge.watch_party.drop_connection_for_test(1500);
        assert!(bridge.publish_watch_party(1500), "the drop is published");
        assert_eq!(bridge.retained.strip.room_wait_age(), 0.0, "premise: no frame has run the fade yet");
    }
    step_the_bar(&mut w);
    assert!(w.bridge.bridge().retained.strip.room_wait_age() > 0.0, "the bar's frames run the fade");
    assert!(close(rgb(&mut w), plx_ui::theme::INK_ON_RESUME), "the count is drawn in the amber plate's ink");
}

#[test]
fn a_reconnecting_rooms_fade_rests_while_the_library_has_tucked_the_bar_away() {
    let mut w = World::movies_library("route-room-tucked", true);
    enter_a_room(&mut w);
    {
        let mut bridge = w.bridge.bridge();
        bridge.watch_party.drop_connection_for_test(1500);
        assert!(bridge.publish_watch_party(1500), "the drop is published");
    }
    let age = |w: &mut World| w.bridge.bridge().retained.strip.room_wait_age();
    step_the_bar(&mut w);
    assert!(age(&mut w) > 0.0, "premise: the shown bar runs the fade");
    w.climb_into_header();
    for _ in 0..3 { w.press(Key::Down); }
    w.frames(60);
    assert!(w.tuck() > 0.99, "premise: the grid's rows have tucked the bar (tuck {})", w.tuck());
    step_the_bar(&mut w);
    assert_eq!(age(&mut w), 0.0, "a bar nobody sees runs no fade and asks for no frame");
    for _ in 0..4 { w.press(Key::Up); }
    w.frames(60);
    assert!(w.tuck() < 0.01, "premise: the bar is back (tuck {})", w.tuck());
    step_the_bar(&mut w);
    assert!(age(&mut w) > 0.0, "the bar back, the fade runs again");
}

#[test]
fn a_reconnecting_rooms_fade_rests_while_the_label_covers_its_plate_or_one_person_has_none() {
    let mut w = World::home_grid("route-room-plate-hidden", 3, 5);
    enter_a_room(&mut w);
    w.settle(2);
    {
        let mut bridge = w.bridge.bridge();
        bridge.watch_party.drop_connection_for_test(1500);
        assert!(bridge.publish_watch_party(1500), "the drop is published");
    }
    let age = |w: &mut World| w.bridge.bridge().retained.strip.room_wait_age();
    step_the_bar(&mut w);
    assert!(age(&mut w) > 0.0, "premise: the plate runs the fade");
    walk_to_the_chip(&mut w);
    w.press(Key::Right);
    assert_eq!(w.elem(), Some(TAB_KEY_ROOM), "premise: the button holds focus");
    step_the_bar(&mut w);
    assert!(w.bridge.bridge().retained.strip.room_expand_pos() > 0.99, "premise: the label has taken the plate's place");
    assert_eq!(age(&mut w), 0.0, "no plate under the label: no fade and no frame");
    w.press(Key::Left);
    step_the_bar(&mut w);
    assert!(age(&mut w) > 0.0, "the plate back, the fade runs again");
    {
        let bridge = w.bridge.bridge();
        let alone = Some(crate::app::chrome::BarRoom { count: 1, waiting: true });
        assert!(bridge.retained.chrome.set_room(alone, &bridge.retained.measure), "premise: one person left in the reconnecting room");
    }
    step_the_bar(&mut w);
    assert_eq!(age(&mut w), 0.0, "one person has no plate: no fade and no frame");
}

struct RestoreProfile(std::sync::Arc<plx_plex::plex::session::CurrentProfile>);

impl Drop for RestoreProfile {
    fn drop(&mut self) { plx_plex::plex::session::publish_profile_for_test(self.0.user.clone(), self.0.generation); }
}

fn in_a_room_beside_sams_unfurled_chip(id: &str) -> (World, RestoreProfile, plx_ui::Rect) {
    use plx_plex::plex::session;
    let mut w = World::home_grid(id, 3, 5);
    let restore = RestoreProfile(session::current_snapshot());
    session::publish_profile_for_test(Some(session::UserRef { uuid: format!("u-{id}"), title: "Sam".into(), ..Default::default() }),
        session::current_gen().wrapping_add(1));
    enter_a_room(&mut w);
    w.settle(4);
    walk_to_the_chip(&mut w);
    step_the_bar(&mut w);
    let (chip_expand, name_w) = {
        let bridge = w.bridge.bridge();
        (bridge.retained.strip.chip_expand_pos(), bridge.retained.chrome.read(0.0, 0.0).profile.name_w)
    };
    assert!(chip_expand > 0.99 && name_w > 0.0, "premise: the focused chip unfurls its name ({chip_expand}, {name_w})");
    let drawn = plx_ui::widgets::room_button::room_cap(plx_ui::widgets::chip_cap(chip_expand, name_w), 0.0, 0.0);
    assert!(drawn.x > plx_ui::widgets::room_button::ROOM_CAP_REST.x, "premise: the name pushes the button right");
    (w, restore, drawn)
}

#[test]
fn a_pointer_resting_on_the_button_beside_the_unfurled_chip_clicks_it_once_the_chip_has_folded() {
    let (mut w, _profile, drawn) = in_a_room_beside_sams_unfurled_chip("route-room-hover");
    let fold = drawn.x - plx_ui::widgets::room_button::ROOM_CAP_REST.x;
    assert!(fold > plx_ui::widgets::CHIP_D * 0.5, "premise: folding the chip would carry the button {fold} px from under the pointer");
    w.bridge.bridge().bar_pointer_mode(true);
    w.present_bar();
    w.hover(drawn.cx(), drawn.cy());
    assert_eq!(w.elem(), Some(TAB_KEY_ROOM), "the pointer takes the button");
    step_the_bar(&mut w);
    let (chip_expand, room_expand) = {
        let bridge = w.bridge.bridge();
        (bridge.retained.strip.chip_expand_pos(), bridge.retained.strip.room_expand_pos())
    };
    assert!(chip_expand < 0.01 && room_expand > 0.99, "premise: the chip has folded and the button unfurled ({chip_expand}, {room_expand})");
    let label = plx_os::i18n::msg::watch_party_people(2);
    let named: Vec<_> = w.drawn().runs.into_iter().filter(|run| run.text == label).collect();
    assert_eq!(named.len(), 1, "the label, once: {named:?}");
    assert!(named[0].at.x > drawn.x + drawn.w - plx_ui::widgets::TAB_TRACK_PAD,
        "the label opens from the button where it stands: {:?} against {drawn:?}", named[0].at);
    w.present_bar();
    w.click(drawn.cx(), drawn.cy());
    w.settle(40);
    assert!(crate::app::bridge::settings_up(&w.d), "the click lands on the button the pointer rests on");
    assert_eq!(crate::app::bridge::overlay_word(&w.d), Some("watch-party"));
}

#[test]
fn a_pointer_click_on_the_button_beside_an_unfurled_chip_opens_the_watch_party_page() {
    let (mut w, _profile, drawn) = in_a_room_beside_sams_unfurled_chip("route-room-pointer");
    let plate: Vec<_> = w.drawn().runs.into_iter()
        .filter(|run| run.text == "2" && run.size == plx_ui::widgets::room_button::COUNT_SIZE && run.at.y < drawn.y + drawn.h)
        .collect();
    assert_eq!(plate.len(), 1, "the count, once: {plate:?}");
    let disc = plx_ui::widgets::room_button::count_plate(drawn, plx_ui::widgets::room_button::COUNT_PLATE_H);
    assert!((plate[0].at.x + plate[0].at.w * 0.5 - disc.cx()).abs() < 0.5,
        "the count rides the button the name pushed: {:?} against {disc:?}", plate[0].at);
    w.present_bar();
    w.click(drawn.cx(), drawn.cy());
    w.settle(40);
    assert!(crate::app::bridge::settings_up(&w.d), "the click lands on the button where it is drawn");
    assert_eq!(crate::app::bridge::overlay_word(&w.d), Some("watch-party"));
}

fn leave_the_room(w: &mut World) {
    let mut bridge = w.bridge.bridge();
    bridge.watch_party.leave(2000);
    bridge.watch_party.pump(2000);
    bridge.publish_watch_party(2000);
}

#[test]
fn a_room_that_ends_under_the_focused_button_leaves_the_focus_on_the_pages_own_pill() {
    let worlds: [(&str, fn() -> World, u32); 2] = [
        ("home", || World::home_grid("route-room-ends-home", 3, 5), plx_ui::widgets::TAB_KEY_HOME),
        ("library", || World::movies_library("route-room-ends-library", false), plx_ui::widgets::TAB_KEY_MOVIES),
    ];
    for (name, world, own) in worlds {
        for through_the_page in [false, true] {
            let mut w = world();
            enter_a_room(&mut w);
            w.settle(2);
            walk_to_the_chip(&mut w);
            w.press(Key::Right);
            assert_eq!(w.elem(), Some(TAB_KEY_ROOM), "{name}: premise: the button holds focus");
            if through_the_page {
                w.press(Key::Ok);
                w.settle(40);
                assert!(crate::app::bridge::settings_up(&w.d), "{name}: premise: on the Watch Party page");
                leave_the_room(&mut w);
                w.press(Key::Back);
                w.settle(40);
                assert!(!crate::app::bridge::settings_up(&w.d), "{name}: premise: back on the page");
            } else {
                leave_the_room(&mut w);
                w.settle(4);
            }
            assert_eq!(w.elem(), Some(own), "{name}, through the page {through_the_page}: the focus falls to the page's own pill");
            let mut walked = Vec::new();
            while w.elem() != Some(TAB_KEY_CHIP) && walked.len() < 8 {
                w.press(Key::Left);
                walked.extend(w.elem());
            }
            assert_eq!(w.elem(), Some(TAB_KEY_CHIP), "{name}: Left still reaches the chip: {walked:?}");
            assert!(!walked.contains(&TAB_KEY_ROOM), "{name}: no stop is left where the button was: {walked:?}");
        }
    }
}

#[test]
fn outside_a_room_right_from_the_chip_is_the_first_pill() {
    let mut w = World::home_grid("route-room-outside", 3, 5);
    walk_to_the_chip(&mut w);
    w.press(Key::Right);
    assert_eq!(w.elem(), Some(plx_ui::widgets::TAB_KEY_HOME));
}

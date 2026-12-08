use super::*;
use crate::app::run::lifecycle_regression_tests::app;
use crate::app::watch_party::WatchParty;
use crate::app::App;
use plx_screens::registry::PlayerReq;

fn in_room(app: &mut App) {
    app.runtime.watch_party.driver = WatchParty::in_room_for_test();
}

fn presses_the_room_got(app: &mut App) -> usize {
    app.runtime.watch_party.driver.take_outcomes().len()
}

fn press(app: &mut App, req: PlayerReq) {
    player_requests(
        &mut app.player,
        &mut app.adapters.player,
        &mut app.repause_at,
        vec![req],
        0,
        &mut app.refresh_hubs,
        &mut app.pages,
        &mut app.runtime.bridge(&mut app.bridge),
    );
}

fn every_route() -> Vec<(&'static str, PlayerReq)> {
    vec![
        ("hud play", PlayerReq::Transport(Some(true))),
        ("hud pause", PlayerReq::Transport(Some(false))),
        ("hud play/pause", PlayerReq::Transport(None)),
        ("seek to, chapters", PlayerReq::SeekTo(61_000_000_000)),
        ("commit seek", PlayerReq::CommitSeek(62_000_000_000)),
    ]
}

#[test]
fn a_speed_pick_reaches_no_room_without_a_player_that_plays_it() {
    let _serial = plx_base::testlock::serial();
    for attached in [true, false] {
        let mut app = app();
        let mut party = WatchParty::in_room_for_test();
        if !attached {
            party.detach_for_test();
        }
        app.runtime.watch_party.driver = party;
        press(&mut app, PlayerReq::More(plx_appkit::more_menu::Action::SetSpeed(1100)));
        assert_eq!(presses_the_room_got(&mut app), 0, "attached: {attached}");
    }
}

#[test]
fn with_an_attached_player_every_hud_route_goes_to_the_room() {
    let _serial = plx_base::testlock::serial();
    for (route, req) in every_route() {
        let mut app = app();
        in_room(&mut app);
        press(&mut app, req);
        assert_eq!(presses_the_room_got(&mut app), 1, "{route}");
    }
}

#[test]
fn without_an_attached_player_no_hud_route_reaches_the_room() {
    let _serial = plx_base::testlock::serial();
    for (route, req) in every_route() {
        let mut app = app();
        let mut party = WatchParty::in_room_for_test();
        party.detach_for_test();
        app.runtime.watch_party.driver = party;
        press(&mut app, req);
        assert_eq!(presses_the_room_got(&mut app), 0, "{route}");
    }
}

#[test]
fn skip_intro_and_auto_skip_seek_through_the_room() {
    let _serial = plx_base::testlock::serial();
    let mut app = app();
    in_room(&mut app);
    let prompt = plx_appkit::skip_pill::Prompt {
        kind: plx_data::metadata::MarkerKind::Intro,
        marker: plx_data::metadata::Marker {
            kind: plx_data::metadata::MarkerKind::Intro,
            start_ms: 30_000,
            end_ms: 90_000,
            final_seg: false,
        },
        action: plx_appkit::skip_pill::SkipAction::Seek(90_000_000_000),
        automatic: false,
    };
    let finished = perform_skip_prompt(
        &mut app.player,
        &mut app.adapters.player,
        &mut app.repause_at,
        prompt,
        &mut app.refresh_hubs,
        &mut app.pages,
        &mut app.runtime.bridge(&mut app.bridge),
    );
    assert!(!finished);
    assert_eq!(presses_the_room_got(&mut app), 1);
}

#[test]
fn the_remote_transport_keys_go_to_the_room_only_on_the_player() {
    let _serial = plx_base::testlock::serial();
    for play in [Some(true), Some(false), None] {
        let mut app = app();
        in_room(&mut app);
        assert!(!room_takes_transport(&mut app, play), "off the player PLAY starts playback: {play:?}");
        assert_eq!(presses_the_room_got(&mut app), 0);
        let routed = route_transport(&app.player.session, &app.adapters.player, &mut app.runtime.bridge(&mut app.bridge),
            0, &mut app.pages, play);
        assert!(routed, "{play:?}");
        assert_eq!(presses_the_room_got(&mut app), 1, "{play:?}");
    }
}

#[test]
fn a_transport_press_asks_the_room_for_the_state_the_player_would_take() {
    use crate::app::watch_party::Press;
    for (play, viewer_paused, press) in [
        (Some(true), true, Press::Play),
        (Some(true), false, Press::Play),
        (Some(false), true, Press::Pause),
        (Some(false), false, Press::Pause),
        (None, true, Press::Play),
        (None, false, Press::Pause),
    ] {
        assert_eq!(transport_press(play, viewer_paused), press, "{play:?} {viewer_paused}");
    }
}

#[test]
fn a_guest_never_steps_the_queue_and_skips_only_with_control() {
    use crate::app::watch_party::Seat;
    for (seat, queue, skip) in [
        (Seat::Alone, true, true),
        (Seat::Host, true, true),
        (Seat::Guest { can_control: true }, false, true),
        (Seat::Guest { can_control: false }, false, false),
    ] {
        assert_eq!(room_allows_queue(seat), queue, "{seat:?}");
        assert_eq!(room_allows_skip(seat), skip, "{seat:?}");
    }
}

#[test]
fn a_joined_guest_is_seated_with_the_room_s_control() {
    use crate::app::watch_party::Seat;
    assert_eq!(WatchParty::guest_for_test("host").seat(), Seat::Guest { can_control: false });
    assert_eq!(WatchParty::guest_for_test("everyone").seat(), Seat::Guest { can_control: true });
    let mut left = WatchParty::guest_for_test("host");
    left.leave(1100);
    assert_eq!(left.seat(), Seat::Alone);
}

#[test]
fn a_guest_without_control_has_skip_intro_and_auto_skip_off() {
    let _serial = plx_base::testlock::serial();
    for (control, reaches_the_room) in [("host", 0), ("everyone", 1)] {
        let mut app = app();
        app.runtime.watch_party.driver = WatchParty::guest_for_test(control);
        app.runtime.watch_party.driver.take_outcomes();
        let prompt = plx_appkit::skip_pill::Prompt {
            kind: plx_data::metadata::MarkerKind::Intro,
            marker: plx_data::metadata::Marker { kind: plx_data::metadata::MarkerKind::Intro, start_ms: 30_000, end_ms: 90_000, final_seg: false },
            action: plx_appkit::skip_pill::SkipAction::Seek(90_000_000_000),
            automatic: true,
        };
        perform_skip_prompt(
            &mut app.player,
            &mut app.adapters.player,
            &mut app.repause_at,
            prompt,
            &mut app.refresh_hubs,
            &mut app.pages,
            &mut app.runtime.bridge(&mut app.bridge),
        );
        assert_eq!(presses_the_room_got(&mut app), reaches_the_room, "{control}");
    }
}

#[test]
fn the_return_rejoins_at_the_room_position_and_only_after_a_player_was_attached() {
    let mut party = WatchParty::guest_for_test("host");
    party.background(2000);
    assert_eq!(party.foreground(3000), Some(60_000_000_000), "the room is paused at 60 s");
    assert_eq!(party.foreground(3100), None, "once");
    let mut unattached = WatchParty::guest_for_test("host");
    unattached.detach_for_test();
    unattached.background(2000);
    assert_eq!(unattached.foreground(3000), None);
}

#[test]
fn a_server_switch_stays_in_the_room() {
    use crate::app::watch_party::Seat;
    let _serial = plx_base::testlock::serial();
    let mut app = app();
    app.runtime.watch_party.driver = WatchParty::guest_for_test("host");
    app.runtime.watch_party.driver.take_outcomes();
    let _ = crate::app::boot::activate_server_owned(&mut app.runtime.bridge(&mut app.bridge));
    assert_eq!(app.runtime.watch_party.driver.seat(), Seat::Guest { can_control: false });
    assert!(app.runtime.watch_party.driver.take_outcomes().is_empty(), "no leave was sent");
}

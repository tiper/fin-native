//! Live TV through the mounted dispatcher and the loop's real request drain. These tests stop at
//! the accepted playback request: no device backend or PMS client is installed for a channel.

use super::*;
use crate::app::{run::{lifecycle_regression_tests::app, Frame}, App};
use plx_data::livetv::{Channel, LiveTvStatus};
use plx_machine::machine::{InputEvent, Key, Stamped};
use plx_screens::registry::{ContentReq, HomeReq, PlayIntent};
use plx_ui::dispatch::Tap;

fn channel(vcn: &str, name: &str) -> Channel {
    Channel { sid: plx_plex::plex::ServerId::from_raw(0), dvr: "7".into(),
        channel: format!("C{vcn}.242.ersatztv.org"), vcn: vcn.into(), name: name.into(),
        thumb: String::new(),
        airings: plx_data::livetv::Airings::on_then(plx_data::livetv::LiveAiring::new("Family Show", 0, 0), Vec::new()) }
}

#[derive(Default)]
struct Observed {
    plays: Vec<PlayIntent>,
    enters: usize,
}
impl Tap<AppHost> for Observed {
    fn effect(&mut self, _frame: u64, effect: &Stamped<AppHost>) {
        match &effect.fx {
            Fx::App(AppFx::Content(ContentReq::Play { play, .. })) => self.plays.push(play.clone()),
            Fx::Deliver(_, Delivery::Screen(ScreenEvent::Enter(_))) => self.enters += 1,
            _ => {}
        }
    }
}

fn step(app: &mut App, now: &mut u32, inputs: Vec<InputEvent<u32>>) -> Observed {
    *now += 16;
    let mut observed = Observed::default();
    super::app_frame_with_tap(app, Tick { ms: *now, dt_us: 16_000 }, inputs, &mut observed);
    let mut frame = Frame::begin(&app.player.session, app.runtime.metadata_view());
    frame.now = *now;
    crate::app::content::content_requests(app, &mut frame);
    app.runtime.bridge(&mut app.bridge).assert_no_store_jobs_left_for_test();
    observed
}

fn settle(app: &mut App, now: &mut u32) {
    for _ in 0..24 { step(app, now, Vec::new()); }
}

fn mounted(app: &App) -> MachineId {
    MachineId::Instance(app.pages.top_page().expect("the asking page is mounted"))
}

fn open_live(app: &mut App, now: &mut u32) {
    app.runtime.bridge(&mut app.bridge).stores.livetv.install_for_test(vec![channel("101", "Family Channel"), channel("102", "Cartoons")]);
    super::nav_root(&mut app.pages, AppArg::LiveTv);
    settle(app, now);
    assert!(app.route() == AppArg::LiveTv);
}

fn activate(app: &mut App, now: &mut u32, key: u32) {
    let source = mounted(app);
    app.pages.emit(source, Fx::Deliver(source, Delivery::Screen(ScreenEvent::Activate(key))));
    settle(app, now);
}

fn player_request(app: &mut App, now: u32, req: plx_screens::registry::PlayerReq) {
    crate::app::playback::player_requests(
        &mut app.player, &mut app.adapters.player, &mut app.repause_at, vec![req], now,
        &mut app.refresh_hubs, &mut app.pages, &mut app.runtime.bridge(&mut app.bridge),
    );
}

/// **The screen's zap, as the loop receives it**: the neighbour of the channel playing, by number order and wrapping,
/// asked as the `Tune` the player's debounce ends in (`PlayerScreen`'s zap machine decides which channel; the app tunes
/// the one it is named). The lineup is read as the screen would read it, from the store's view.
fn tune_neighbour(app: &mut App, now: u32, direction: i32) {
    let tune = {
        let bridge = app.runtime.bridge(&mut app.bridge);
        let channels = bridge.livetv_view().channels;
        let (sid, live) = plx_media::route::live_request(&app.player.session).expect("a live channel is playing");
        let at = channels.iter().position(|c| c.sid == sid && c.dvr == live.dvr && c.channel == live.channel).expect("it is in the lineup");
        let next = if direction < 0 { at.checked_sub(1).unwrap_or(channels.len() - 1) } else { (at + 1) % channels.len() };
        let c = &channels[next];
        plx_screens::registry::PlayerReq::Tune { sid: c.sid, dvr: c.dvr.clone(), channel: c.channel.clone(), title: c.name.clone() }
    };
    player_request(app, now, tune);
}

fn start_channel(app: &mut App, now: &mut u32) {
    let mut bridge = app.runtime.bridge(&mut app.bridge);
    let ch = &bridge.livetv_view().channels[0];
    let intent = PlayIntent::Live { sid: ch.sid, dvr: ch.dvr.clone(), channel: ch.channel.clone(), title: ch.name.clone() };
    assert!(crate::app::content::request_play_intent(&mut app.player.session, bridge.metadata_mut(), &intent));
    assert!(crate::app::playback::start_playback(&mut app.player.session, &mut app.adapters.player,
        0, crate::app::playback::Origin::Here, 4_500, None, &mut app.pages, &mut bridge));
    settle(app, now);
    assert!(app.route() == AppArg::Player);
}

#[test]
fn channel_requests_wrap_the_lineup_and_keep_the_original_return_entry() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-player-channel");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    // An equal DVR/channel on a different server cannot steal the current channel's identity.
    let mut other = channel("101", "Other server");
    other.sid = plx_plex::plex::ServerId::from_raw(1);
    app.runtime.bridge(&mut app.bridge).stores.livetv.install_for_test(vec![channel("101", "Family Channel"), channel("102", "Cartoons"), other]);
    let origin_entry = app.pages.nav.top_page().unwrap().id;
    start_channel(&mut app, &mut now);
    let player_entry = app.pages.nav.top_page().unwrap().id;
    let origin = super::player(&app.pages).unwrap().origin.unwrap();
    assert_eq!(origin.entry, origin_entry);
    for (direction, sid, title) in [(1, 0, "Cartoons"), (1, 1, "Other server"), (1, 0, "Family Channel"), (-1, 1, "Other server")] {
        app.repause_at = 50;
        tune_neighbour(&mut app, now, direction);
        settle(&mut app, &mut now);
        let (actual, _) = plx_media::route::live_request(&app.player.session).unwrap();
        assert_eq!(actual.raw(), sid);
        // SAFETY: the session owns the NUL-terminated banner for this assertion.
        assert_eq!(unsafe { std::ffi::CStr::from_ptr(plx_media::route::title_cptr(&app.player.session)) }.to_str().unwrap(), title);
        assert_eq!(app.repause_at, -1, "the old channel's pending pause was retired");
        assert_eq!(app.pages.nav.top_page().unwrap().id, player_entry);
        assert_eq!(super::player(&app.pages).unwrap().origin.unwrap().entry, origin_entry);
    }
    player_request(&mut app, now, plx_screens::registry::PlayerReq::Exit);
    settle(&mut app, &mut now);
    assert_eq!(app.pages.nav.top_page().unwrap().id, origin_entry);
    assert!(!plx_media::route::is_live(&app.player.session));
}

/// The landing's note alone, for a test that exits the player: it needs no server session (`admit`'s marked one would
/// make the exit retire a live session through the engine).
fn note_tune(app: &mut App) {
    app.runtime.bridge(&mut app.bridge).note_live_tune(&app.player.session);
}

/// A digit key's press, as the keyboard or a remote delivers it.
fn digit_press(d: u8, now: u32) -> InputEvent<u32> {
    InputEvent {
        at: Tick { ms: now, dt_us: 16_000 },
        source: plx_machine::machine::Source::Script,
        kind: plx_machine::machine::InputKind::Key {
            key: Key::Other,
            sym: 48 + u32::from(d),
            wcode: 0,
            edge: plx_machine::machine::Edge::Down,
            at_edge: false,
        },
    }
}

/// The number-entry surfaces in the tree, with what each has typed.
fn entries(app: &App) -> Vec<String> {
    app.pages.nav.modals.surfaces.iter().filter_map(|s| {
        let panel = s.entry.inst.as_ref()?.screen.as_any()?.downcast_ref::<plx_screens::channel_entry_panel::ChannelEntryScreen>()?;
        Some(panel.machine().typed().to_string())
    }).collect()
}

/// **Two digits in one frame open ONE number entry, with both digits.** A surface mounts at the commit, once a frame, so
/// the second key's request cannot see the first panel in the tree: it must be folded into the parked request, not
/// presented again (two panels would each tune their own highlight, and the lower one would tune after the top one
/// was dismissed or still reads "No channel").
#[test]
fn two_digits_in_one_frame_open_one_number_entry_over_the_player() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-entry-two-digits");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    start_channel(&mut app, &mut now);
    note_tune(&mut app);
    let publish = |app: &mut App| app.runtime.bridge(&mut app.bridge).publish_playback(&app.player.session, true, None);
    publish(&mut app);
    let at = now + 16;
    step(&mut app, &mut now, vec![digit_press(1, at), digit_press(0, at)]);
    for _ in 0..24 {
        publish(&mut app);
        step(&mut app, &mut now, Vec::new());
    }
    assert_eq!(entries(&app), vec!["10".to_string()], "one surface, typed with both keys");
    // a third key reaches that one surface as input, not a second panel
    publish(&mut app);
    let at = now + 16;
    step(&mut app, &mut now, vec![digit_press(2, at)]);
    publish(&mut app);
    step(&mut app, &mut now, Vec::new());
    assert_eq!(entries(&app).len(), 1);
}

/// The same over the What's on page, where the panel is a `ContentPanel`.
#[test]
fn two_digits_in_one_frame_open_one_number_entry_over_the_page() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-entry-two-digits-page");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    let at = now + 16;
    step(&mut app, &mut now, vec![digit_press(1, at), digit_press(0, at)]);
    settle(&mut app, &mut now);
    assert_eq!(entries(&app), vec!["10".to_string()]);
}

/// The server admits the tune the rig's plan resolution never makes: the session holds a live session
/// and the landing notes it, as `run`'s `pump_play` arm does for a real tune.
fn admit(app: &mut App) {
    plx_media::route::mark_live_for_test(&mut app.player.session);
    app.runtime.bridge(&mut app.bridge).note_live_tune(&app.player.session);
}

/// **Asking for a tune is not noting it.** The rig has no PMS, so no plan ever lands here: a play and
/// a zap through the real loop's requests note nothing. (A tune the server refuses is the loop test
/// `a_live_plan_landing_without_an_admitted_tune_notes_nothing`'s, which lands one.)
#[test]
fn a_tune_the_server_did_not_admit_joins_no_recent() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-recent-refused");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    start_channel(&mut app, &mut now);
    app.repause_at = 50;
    tune_neighbour(&mut app, now, 1);
    settle(&mut app, &mut now);
    assert!(app.runtime.bridge(&mut app.bridge).livetv_view().recent.is_empty(), "nothing was admitted");
}

/// A live play and every zap are noted in Recent once admitted: the first tune joins, a channel tuned
/// again does not move, and the newest is at the front. A run with nobody seated keeps the row for
/// the session only (the memory door refuses the write).
/// **The zap ends on the app's answer, through the real loop**: Up on the live page, the debounce, the `Tune` the app
/// takes (the session is the target; the zap stands until its frame), and the app's word that it took no request
/// (`AppMsg::LiveTuneRefused`) ends the zap. Nothing infers the end from timing.
#[test]
fn a_zap_key_runs_the_debounce_and_the_app_answers_the_tune() {
    use plx_screens::player::zap::Zap;
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-zap-answer");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    start_channel(&mut app, &mut now);
    note_tune(&mut app);
    // the loop publishes the playback picture before every frame: the page reads the session through it
    let publish = |app: &mut App| app.runtime.bridge(&mut app.bridge).publish_playback(&app.player.session, true, None);
    let zap = |app: &App| crate::app::bridge::player(&app.pages).expect("the player page is mounted").zap().clone();
    publish(&mut app);
    let dpad_up = super::script_key(Key::Up, Tick { ms: now + 16, dt_us: 16_000 });
    step(&mut app, &mut now, dpad_up);
    assert!(zap(&app).is_idle(), "D-pad Up raises the banner without starting a zap: {:?}", zap(&app));
    let ch_up = [plx_machine::machine::Edge::Down, plx_machine::machine::Edge::Up]
        .into_iter()
        .map(|edge| InputEvent {
            at: Tick { ms: now + 16, dt_us: 16_000 },
            source: plx_machine::machine::Source::Sdl,
            kind: plx_machine::machine::InputKind::Key {
                key: Key::Other, sym: 0, wcode: plx_ui::consts::WCODE_CH_UP_REMOTE, edge, at_edge: false,
            },
        })
        .collect();
    step(&mut app, &mut now, ch_up);
    assert!(matches!(zap(&app), Zap::Pending { .. }), "CH+ opens a zap window: {:?}", zap(&app));
    // the window closes; the app takes the tune (or refuses it) and the page is told either way
    for _ in 0..(plx_screens::player::zap::DEBOUNCE_MS / 16 + 4) {
        publish(&mut app);
        step(&mut app, &mut now, Vec::new());
    }
    publish(&mut app);
    step(&mut app, &mut now, Vec::new());
    let Zap::Tuning { target } = zap(&app) else { panic!("the app took the tune, so the zap stands until a frame: {:?}", zap(&app)) };
    assert_eq!(plx_media::route::live_request(&app.player.session).map(|(_, l)| l.channel.clone()), Some(target.channel.clone()),
        "the session is the channel the debounce closed on");
    // the app's word that it took no request ends the zap at once, whatever the clock says
    crate::app::bridge::send_player_message(&mut app.pages, plx_screens::registry::AppMsg::LiveTuneRefused);
    publish(&mut app);
    step(&mut app, &mut now, Vec::new());
    assert!(zap(&app).is_idle(), "refused: {:?}", zap(&app));
}

#[test]
fn an_admitted_live_play_and_every_zap_are_noted_without_moving_a_known_channel() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-recent-noted");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    let mut other = channel("101", "Other server");
    other.sid = plx_plex::plex::ServerId::from_raw(1);
    app.runtime.bridge(&mut app.bridge).stores.livetv.install_for_test(vec![channel("101", "Family Channel"), channel("102", "Cartoons"), other]);
    assert!(app.runtime.bridge(&mut app.bridge).livetv_view().recent.is_empty(), "nothing tuned yet");
    start_channel(&mut app, &mut now);
    admit(&mut app);
    for direction in [1, 1, 1, -1] {
        app.repause_at = 50;
        tune_neighbour(&mut app, now, direction);
        settle(&mut app, &mut now);
        admit(&mut app);
    }
    let bridge = app.runtime.bridge(&mut app.bridge);
    let row: Vec<_> = bridge.livetv_view().recent.iter().map(|c| (c.sid.raw(), c.name.as_str())).collect();
    assert_eq!(row, [(1, "Other server"), (0, "Cartoons"), (0, "Family Channel")],
        "first tuned in the order Family, Cartoons, Other; going back round to Family and Other changes nothing");
}

/// **The seated profile's Recent survives a restart under another slot assignment.** A tune is
/// written to the memory door under the server's machine identifier; a later run, whose registry
/// numbered the servers the other way round, reads the same channel back from the stored list.
#[test]
fn recent_is_stored_by_machine_and_read_back_under_another_slot_assignment() {
    use plx_plex::plex::session::prefs::RecentChannelEntry;
    let _serial = plx_base::testlock::serial();
    let session = plx_plex::plex::session::TempSession::new("livetv-recent-persist");
    session.seated("", "acct");
    plx_media::route::seed_memory_for_test::<RecentChannelEntry>(&plx_plex::plex::session::Session {
        client_id: "cid-1".into(), account_token: "acct".into(), ..Default::default() });

    plx_plex::plex::reset_servers_for_test();
    let a = plx_plex::plex::register_for_test("machine-a", "127.0.0.1", 9, "synthetic", "fixture");
    {
        let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
        let mut bridge = owner.bridge();
        bridge.seat_recent_for_test();
        bridge.note_recent_for_test(a, "7", "C101");
    }
    assert_eq!(plx_media::route::recall_all::<RecentChannelEntry>(""), [RecentChannelEntry::new("machine-a", "7", "C101")],
        "stored by machine identifier, never by slot");

    // A new run: its registry numbers the servers the other way round, and its store starts empty.
    plx_plex::plex::reset_servers_for_test();
    let filler = plx_plex::plex::register_for_test("machine-filler", "127.0.0.1", 10, "synthetic", "fixture");
    let moved = plx_plex::plex::register_for_test("machine-a", "127.0.0.1", 9, "synthetic", "fixture");
    assert_ne!(moved, a, "the same server holds another slot");
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    bridge.seat_recent_for_test();
    bridge.clock_for_test(1_000);
    bridge.livetv_pump();
    let mut on_moved = channel("101", "Family Channel");
    on_moved.sid = moved;
    on_moved.channel = "C101".into();
    let mut decoy = on_moved.clone();
    decoy.sid = filler;
    bridge.stores.livetv.install_for_test(vec![decoy, on_moved]);
    bridge.livetv_pump();
    let row: Vec<_> = bridge.livetv_view().recent.iter().map(|c| c.sid).collect();
    assert_eq!(row, [moved], "the channel is the one on machine-a, not whatever now holds the old slot");
}

/// **One list, one cap.** The door's list is the only one: `[A1, A2, A3, B1, B2]` is stored (oldest
/// first) and server B is not registered, so the row is `[A3, A2, A1]`; tuning A4 makes the door
/// drain A1 (a hidden entry counts toward the door's five), and the row, right then, is what a
/// restart would show. The store used to keep a second list of the REGISTERED servers' channels
/// under its own cap, so it still held A1 after the tune and lost it at the next restore.
#[test]
fn a_tune_and_a_restart_show_the_same_row_when_a_server_is_hidden() {
    use plx_plex::plex::session::prefs::{MemoryEntry, RecentChannelEntry};
    let _serial = plx_base::testlock::serial();
    let session = plx_plex::plex::session::TempSession::new("livetv-recent-one-cap");
    session.seated("", "acct");
    plx_media::route::seed_memory_for_test::<RecentChannelEntry>(&plx_plex::plex::session::Session {
        client_id: "cid-1".into(), account_token: "acct".into(), ..Default::default() });
    plx_plex::plex::reset_servers_for_test();
    let a = plx_plex::plex::register_for_test("machine-a", "127.0.0.1", 9, "synthetic", "fixture");
    for (machine, channel) in [("a", "1"), ("a", "2"), ("a", "3"), ("b", "1"), ("b", "2")] {
        let entry = RecentChannelEntry::new(&format!("machine-{machine}"), "7", &format!("C{machine}{channel}"));
        plx_media::route::remember::<RecentChannelEntry>("", entry.key(), entry.noted());
    }
    let lineup = |bridge: &mut crate::app::bridge::Bridge| {
        let mut channels = Vec::new();
        for n in ["1", "2", "3", "4"] {
            let mut ch = channel(n, &format!("Channel a{n}"));
            ch.sid = a;
            ch.channel = format!("Ca{n}");
            channels.push(ch);
        }
        bridge.stores.livetv.install_for_test(channels);
    };
    let names = |bridge: &crate::app::bridge::Bridge| -> Vec<String> {
        bridge.livetv_view().recent.iter().map(|c| c.vcn.clone()).collect()
    };
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    bridge.seat_recent_for_test();
    bridge.clock_for_test(1_000);
    bridge.livetv_pump();
    lineup(&mut bridge);
    bridge.livetv_pump();
    assert_eq!(names(&bridge), ["3", "2", "1"], "server B is hidden, not forgotten");
    bridge.note_recent_for_test(a, "7", "Ca4");
    bridge.livetv_pump();
    assert_eq!(names(&bridge), ["4", "3", "2"], "the door's five are [A2, A3, B1, B2, A4]: A1 went at the tune");
    let tuned = names(&bridge);
    drop(bridge);
    drop(owner);
    // A restart reads the list from the session record, not from this process's mirror: let the queued
    // write land in the record, forget the mirror and seed it again from the record, as the handoff's
    // restore does at the next boot.
    plx_base::storage_worker::drain_for_test();
    plx_media::route::unseed_memory_for_test::<RecentChannelEntry>();
    assert!(plx_media::route::recall_all::<RecentChannelEntry>("").is_empty(), "the mirror is forgotten");
    plx_media::route::restore_install_rows(&plx_plex::plex::session::peek());
    assert_eq!(plx_media::route::recall_all::<RecentChannelEntry>("").len(), 5, "the record held the door's five");

    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    bridge.seat_recent_for_test();
    bridge.clock_for_test(1_000);
    bridge.livetv_pump();
    lineup(&mut bridge);
    bridge.livetv_pump();
    assert_eq!(names(&bridge), tuned, "a restart shows the row the tune showed");
}

/// **BACK from a zapped channel lands on the channel left.** The page the player was launched from was told which
/// channel the exit leaves (`AppMsg::LiveTvSeat`); on its restore it seats that channel's Recent tile, not the poster that
/// was pressed to start. (The zap's neighbour rule, the empty and the one-channel lineup are the screen's:
/// `player::live_tests` and `player::zap`'s.)
#[test]
fn leaving_the_player_seats_the_channel_left_on_the_page_it_came_from() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-player-seat-left");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    assert_eq!(app.pages.focus().map(|k| k.elem), Some(0x1001), "On now's first poster: the page has no Recent row yet");
    start_channel(&mut app, &mut now);
    note_tune(&mut app);
    // Zapped to 102 and noted (without `admit`'s marked server session: this test exits the player, and that exit must not
    // retire a live session through the engine's globals): 102 is Recent's newest, the first tile (lineup index 1, element 0x1002).
    app.repause_at = 50;
    tune_neighbour(&mut app, now, 1);
    settle(&mut app, &mut now);
    note_tune(&mut app);
    player_request(&mut app, now, plx_screens::registry::PlayerReq::Exit);
    settle(&mut app, &mut now);
    assert!(app.route() == AppArg::LiveTv);
    assert_eq!(app.pages.focus().map(|k| k.elem), Some(0x1002), "the channel left, in Recent, not the poster pressed");
}

#[test]
fn live_banner_uses_the_existing_caption_and_tracks_the_airing() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-player-banner");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    start_channel(&mut app, &mut now);
    for (number, programme, expected) in [("101", "Family Show", "101 · Family Show"),
        ("101", "Next Show", "101 · Next Show"), ("", "Next Show", "Next Show"), ("101", "", "101"), ("", "", "")] {
        let mut ch = channel(number, "Family Channel");
        ch.channel = "C101.242.ersatztv.org".into();
        ch.airings = plx_data::livetv::Airings::on_then(plx_data::livetv::LiveAiring {
            summary: format!("About {programme}"), ..plx_data::livetv::LiveAiring::new(programme, 1_792_523_168, 1_792_524_417)
        }, Vec::new());
        crate::app::playback::publish_live_banner(&mut app.player.session, &[ch]);
        let info = plx_media::route::live_info(&app.player.session).expect("the tuned channel's facts");
        assert_eq!(info.channel.airings.on_air().map(|a| a.summary.clone()), Some(format!("About {programme}")));
        assert_eq!((info.channel.airings.begins_at(), info.channel.airings.ends_at()), (1_792_523_168, 1_792_524_417), "the raw airing, worded at draw");
        // SAFETY: the session owns the NUL-terminated banner for this assertion.
        assert_eq!(unsafe { std::ffi::CStr::from_ptr(plx_media::route::ctxline_cptr(&app.player.session)) }.to_str().unwrap(), expected);
    }
    player_request(&mut app, now, plx_screens::registry::PlayerReq::Exit);
}

#[test]
fn an_unchanged_channel_is_not_republished_and_a_rollover_is() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-banner-republish");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    start_channel(&mut app, &mut now);
    let mut ch = channel("101", "Family Channel");
    ch.channel = "C101.242.ersatztv.org".into();
    ch.airings = plx_data::livetv::Airings::on_then(plx_data::livetv::LiveAiring::new("Family Show", 1_792_523_168, 1_792_526_768), Vec::new());
    let info_at = |app: &App| plx_media::route::live_info(&app.player.session).expect("the tuned channel's facts") as *const plx_media::route::LiveInfo;
    crate::app::playback::publish_live_banner(&mut app.player.session, std::slice::from_ref(&ch));
    let first = info_at(&app);
    // Frame after frame the same guide row is the same published info: nothing is rebuilt per frame
    // (the airing's words are the HUD's, from the raw begin and end, at draw).
    for _ in 0..3 {
        crate::app::playback::publish_live_banner(&mut app.player.session, std::slice::from_ref(&ch));
    }
    assert_eq!(info_at(&app), first, "an unchanged channel keeps its info");
    // A programme rollover is a different row and is published.
    ch.airings = plx_data::livetv::Airings::on_then(plx_data::livetv::LiveAiring::new("Next Show", 1_792_526_768, 1_792_530_368), Vec::new());
    crate::app::playback::publish_live_banner(&mut app.player.session, std::slice::from_ref(&ch));
    let info = plx_media::route::live_info(&app.player.session).unwrap();
    assert_eq!((info.channel.airings.now_title(), info.channel.airings.begins_at()), ("Next Show", 1_792_526_768));
    player_request(&mut app, now, plx_screens::registry::PlayerReq::Exit);
}

#[test]
fn a_channel_ok_reaches_the_real_content_drain_and_live_playback_request() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-content-play");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    assert!(!plx_media::route::is_live(&app.player.session));
    assert_eq!(app.pages.focus().map(|k| k.elem), Some(0x1001)); // On now's first poster: the page has no Recent row yet
    let keys = super::script_key(Key::Right, Tick { ms: now + 16, dt_us: 16_000 });
    step(&mut app, &mut now, keys);
    settle(&mut app, &mut now);
    assert_eq!(app.pages.focus().map(|k| k.elem), Some(0x1003));
    let keys = super::script_key(Key::Ok, Tick { ms: now + 16, dt_us: 16_000 });
    let mut observed = step(&mut app, &mut now, keys);
    // The real press machine commits after the release animation, on a later frame.
    for _ in 0..24 { observed.plays.extend(step(&mut app, &mut now, Vec::new()).plays); }
    assert_eq!(observed.plays, vec![PlayIntent::Live {
        sid: plx_plex::plex::ServerId::from_raw(0), dvr: "7".into(),
        channel: "C102.242.ersatztv.org".into(), title: "Cartoons".into(),
    }]);
    assert!(plx_media::route::is_live(&app.player.session), "the loop accepted the channel's real Play request");
    // SAFETY: the session owns this NUL-terminated HUD title for the duration of the assertion.
    assert_eq!(unsafe { std::ffi::CStr::from_ptr(plx_media::route::title_cptr(&app.player.session)) }.to_str().unwrap(), "Cartoons");
}

#[test]
fn a_covered_live_tv_page_cannot_start_a_delayed_play() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-covered-play");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    let source = mounted(&app);
    activate(&mut app, &mut now, plx_ui::widgets::TAB_KEY_CHIP);
    assert!(super::account_menu_up(&app.pages));
    let MachineId::Instance(instance) = source else { unreachable!() };
    let entry = app.pages.nav.entry_of_instance(instance).expect("the covered page stays mounted");
    assert_ne!(app.pages.nav.input_owner(), Some(InputOwner::Entry(entry)));
    app.pages.emit(source, Fx::App(AppFx::Content(ContentReq::Play { play: PlayIntent::Live {
        sid: plx_plex::plex::ServerId::from_raw(0), dvr: "7".into(),
        channel: "C101.242.ersatztv.org".into(), title: "Family Channel".into(),
    }, resume_ns: 0 })));
    let observed = step(&mut app, &mut now, Vec::new());
    assert_eq!(observed.plays.len(), 1, "the stale request reached the real drain");
    assert!(!plx_media::route::is_live(&app.player.session));
    assert!(app.route() == AppArg::LiveTv);
    assert!(super::account_menu_up(&app.pages));
}

#[test]
fn live_tv_uses_the_real_home_request_lane_for_tabs_back_and_the_profile_surface() {
    use plx_ui::widgets::{TAB_KEY_CHIP, TAB_KEY_LIVETV, TAB_KEY_SEARCH};
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-home-requests");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    let live_instance = mounted(&app);
    activate(&mut app, &mut now, TAB_KEY_LIVETV);
    assert_eq!(mounted(&app), live_instance, "the current TV pill keeps the mounted page");
    app.pages.emit(live_instance, Fx::App(AppFx::Home(HomeReq::Tab(HomeTab::LiveTv))));
    settle(&mut app, &mut now);
    assert_eq!(mounted(&app), live_instance, "the request drain also treats the current tab as a no-op");
    activate(&mut app, &mut now, TAB_KEY_SEARCH);
    assert!(app.route() == AppArg::Search, "a TV strip request is accepted by the loop");

    open_live(&mut app, &mut now);
    for _ in 0..4 {
        if app.route() == AppArg::Home { break; }
        let keys = super::script_key(Key::Back, Tick { ms: now + 16, dt_us: 16_000 });
        step(&mut app, &mut now, keys);
        settle(&mut app, &mut now);
    }
    assert!(app.route() == AppArg::Home, "BACK leaves through the mounted page's Home request");

    open_live(&mut app, &mut now);
    activate(&mut app, &mut now, TAB_KEY_CHIP);
    assert!(super::account_menu_up(&app.pages));
    assert!(app.route() == AppArg::LiveTv, "the profile is a surface over the same page");
}

#[test]
fn home_only_requests_from_live_tv_are_discarded() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-home-only-requests");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    open_live(&mut app, &mut now);
    let bridge = app.runtime.bridge(&mut app.bridge);
    bridge.stores.hubs.seed_for_test(1, plx_data::pms::HubState::Ready);
    let snapshot = bridge.stores.hubs.snapshot();
    let item = snapshot.view().hub(0).expect("a seeded Home hub").items[0].clone();
    let source = mounted(&app);
    for request in [HomeReq::FoldToHero,
        HomeReq::Play { sid: item.sid, rk: item.rk.clone(), resume_ns: 0 },
        HomeReq::Detail { sid: item.sid, rk: item.rk.clone() },
        HomeReq::ItemMenu { sid: item.sid, rk: item.rk.clone() }] {
        app.pages.emit(source, Fx::App(AppFx::Home(request)));
        step(&mut app, &mut now, Vec::new());
        assert!(!app.pages.has_pending_navigation(), "a Home-only request starts no navigation");
        let after = step(&mut app, &mut now, Vec::new());
        assert_eq!(after.enters, 0, "Home's fold must not reseat the TV page");
        assert!(app.route() == AppArg::LiveTv);
        assert_eq!(mounted(&app), source);
        assert!(!super::account_menu_up(&app.pages));
        assert!(!plx_media::route::is_live(&app.player.session));
    }
}

#[test]
fn a_library_pill_reopens_a_remembered_library_page_over_its_grid() {
    use plx_plex::plex::session::LibraryPage;
    let mut world = super::test_support::World::movies_library("livetv-remembered-library-page", false);
    let key = world.bridge.bridge().retained.directory.view().sections()[0].key;
    world.bridge.bridge().remember_library_page("route-own", key, LibraryPage::Recommended);
    let mut app = app();
    app.pages = std::mem::take(&mut world.d);
    let mut now = world.frame * 16;
    world.bridge.swap_parts(&mut app.runtime, &mut app.bridge);
    open_live(&mut app, &mut now);
    activate(&mut app, &mut now, plx_ui::widgets::TAB_KEY_MOVIES);
    let want = AppArg::LibraryRecommended { section: u32::try_from(key).unwrap() };
    assert!(app.route() == want, "the real request drain uses the remembered library destination");
    let stack = &app.pages.nav.tabs.stack.entries;
    assert!(stack.len() >= 2);
    assert!(stack[stack.len() - 2].arg == AppArg::Library);
    assert!(stack[stack.len() - 1].arg == want);
    let keys = super::script_key(Key::Back, Tick { ms: now + 16, dt_us: 16_000 });
    step(&mut app, &mut now, keys);
    settle(&mut app, &mut now);
    assert!(app.route() == AppArg::Library, "BACK from the remembered child reveals its grid");
}

#[test]
fn the_live_tv_tab_tracks_the_store_and_an_open_empty_page_stays_open() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-store-availability");
    plx_plex::plex::reset_servers_for_test();
    let mut app = app();
    let mut now = 0;
    assert!(!app.runtime.bridge(&mut app.bridge).search_tab_available(HomeTab::LiveTv));
    open_live(&mut app, &mut now);
    assert!(app.runtime.bridge(&mut app.bridge).search_tab_available(HomeTab::LiveTv));
    let instance = mounted(&app);
    app.runtime.bridge(&mut app.bridge).stores.livetv.install_for_test(Vec::new());
    settle(&mut app, &mut now);
    {
        let bridge = app.runtime.bridge(&mut app.bridge);
        assert!(!bridge.search_tab_available(HomeTab::LiveTv));
        assert_eq!(bridge.livetv_view().status, LiveTvStatus::Empty);
    }
    assert!(app.route() == AppArg::LiveTv);
    assert_eq!(mounted(&app), instance, "withdrawing the tab does not evict its open page");
    let mut bridge = app.runtime.bridge(&mut app.bridge);
    bridge.livetv_run(plx_data::livetv::LiveTvCmd::Reset);
    assert!(!bridge.search_tab_available(HomeTab::LiveTv));
}

#[test]
fn losing_feed_hides_the_tab_but_does_not_prevent_an_identity_reset() {
    let _serial = plx_base::testlock::serial();
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    bridge.stores.livetv.install_for_test(vec![channel("101", "Family Channel")]);
    assert!(bridge.livetv_available());

    let mut session = plx_media::route::PlaybackSession::IDLE;
    session.install_backends(plx_media::route::BackendSet::NONE);
    bridge.publish_player_presentation(&session);
    assert!(!bridge.livetv_available());
    assert!(!bridge.livetv_pump());
    assert!(!bridge.livetv_run(plx_data::livetv::LiveTvCmd::Retry));

    assert!(bridge.livetv_run(plx_data::livetv::LiveTvCmd::Reset));
    assert!(bridge.livetv_view().channels.is_empty());
    bridge.assert_no_store_jobs_left_for_test();
}

fn home_hub_summaries(app: &mut App) -> Vec<(String, usize)> {
    app.runtime.bridge(&mut app.bridge).with_home(&app.pages, |_, cx, _| {
        let hubs = <AppHost as plx_screens::registry::HomeLike>::hubs(cx);
        (0..hubs.hub_count()).filter_map(|i| hubs.hub(i).map(|h| (h.title.to_owned(), h.total))).collect()
    }).unwrap_or_default()
}

#[test]
fn home_shows_only_recent_channels_at_bottom_and_live_tv_pin_hides_home_and_tab() {
    use plx_data::stores::browse::BrowseCmd;
    use plx_os::i18n::msg;
    use plx_plex::plex::session::prefs::RecentChannelEntry;

    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-home-pins");
    let acct = plx_plex::plex::session::Session {
        client_id: "cid-1".into(), account_token: "acct".into(), ..Default::default()
    };
    plx_plex::plex::session::save(&acct);
    plx_media::route::seed_memory_for_test::<RecentChannelEntry>(&acct);
    plx_plex::plex::reset_servers_for_test();
    let own = plx_plex::plex::register_for_test("mac-mini", "127.0.0.1", 9, "synthetic", "fixture");
    let shared = plx_plex::plex::register_for_test("nas-home", "127.0.0.1", 10, "synthetic", "fixture");

    let mut app = app();
    let mut now = 0;
    {
        let mut bridge = app.runtime.bridge(&mut app.bridge);
        bridge.seed_registered_browse_for_test([own, shared]);
        bridge.browse_run(BrowseCmd::ApplyPins { libs: Vec::new(), live_tv: None });
        bridge.refresh_browse_directory();
        bridge.seed_hubs_for_directory_test(own, 2, plx_data::pms::HubState::Ready);
        bridge.seat_recent_for_test();
        bridge.clock_for_test(1_000);
        bridge.livetv_pump();
    }
    settle(&mut app, &mut now);
    {
        let mut bridge = app.runtime.bridge(&mut app.bridge);
        let mut ch1 = channel("101", "Family Channel");
        ch1.sid = own;
        let mut ch2 = channel("102", "Cartoons");
        ch2.sid = own;
        bridge.stores.livetv.install_for_test(vec![ch1, ch2]);
        bridge.livetv_pump();
    }
    plx_base::storage_worker::drain_for_test();
    super::nav_root(&mut app.pages, AppArg::Home);
    settle(&mut app, &mut now);
    assert!(app.route() == AppArg::Home, "Home should be mounted");

    // Recent channels is empty: tab is available, Home shows no Recent channels shelf.
    assert!(app.runtime.bridge(&mut app.bridge).livetv_available());
    assert!(app.runtime.bridge(&mut app.bridge).search_tab_available(HomeTab::LiveTv));
    assert!(!home_hub_summaries(&mut app).iter().any(|(t, _)| t == msg::browse_livetv_recent()),
        "empty Recent channels is hidden on Home");

    // Tune one channel (C102): Home appends "Recent channels" at the bottom with 1 item (not the whole lineup).
    {
        let mut bridge = app.runtime.bridge(&mut app.bridge);
        bridge.note_recent_for_test(own, "7", "C102.242.ersatztv.org");
        bridge.livetv_pump();
    }
    settle(&mut app, &mut now);
    let hubs = home_hub_summaries(&mut app);
    assert_eq!(hubs.last(), Some(&(msg::browse_livetv_recent().to_owned(), 1)),
        "Home shows only Recent channels at the bottom by default: {hubs:?}");

    // Unfavourite Live TV: hides both Home's Recent channels row and the top Live TV tab.
    {
        let mut bridge = app.runtime.bridge(&mut app.bridge);
        bridge.browse_run(BrowseCmd::ApplyPins { libs: Vec::new(), live_tv: Some(false) });
    }
    plx_base::storage_worker::drain_for_test();
    settle(&mut app, &mut now);
    assert!(!app.runtime.bridge(&mut app.bridge).livetv_available());
    assert!(!app.runtime.bridge(&mut app.bridge).search_tab_available(HomeTab::LiveTv));
    assert!(!home_hub_summaries(&mut app).iter().any(|(t, _)| t == msg::browse_livetv_recent()),
        "unfavourited Live TV hides Home's Recent channels shelf");

    // Re-favourite Live TV: both tab and Home's Recent channels row return.
    {
        let mut bridge = app.runtime.bridge(&mut app.bridge);
        bridge.browse_run(BrowseCmd::ApplyPins { libs: Vec::new(), live_tv: Some(true) });
    }
    plx_base::storage_worker::drain_for_test();
    settle(&mut app, &mut now);
    assert!(app.runtime.bridge(&mut app.bridge).livetv_available());
    assert_eq!(home_hub_summaries(&mut app).last(), Some(&(msg::browse_livetv_recent().to_owned(), 1)));

    plx_media::route::unseed_memory_for_test::<RecentChannelEntry>();
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn library_order_moves_home_recent_channels_and_reset_returns_it_to_bottom() {
    use plx_data::stores::browse::BrowseCmd;
    use plx_os::i18n::msg;
    use plx_plex::plex::livetv::{LIVE_TV_PIN_KEY, LIVE_TV_PIN_MACHINE};
    use plx_plex::plex::session::prefs::RecentChannelEntry;

    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("livetv-home-order");
    let acct = plx_plex::plex::session::Session {
        client_id: "cid-1".into(), account_token: "acct".into(), ..Default::default()
    };
    plx_plex::plex::session::save(&acct);
    plx_media::route::seed_memory_for_test::<RecentChannelEntry>(&acct);
    plx_plex::plex::reset_servers_for_test();
    let own = plx_plex::plex::register_for_test("mac-mini", "127.0.0.1", 9, "synthetic", "fixture");
    let shared = plx_plex::plex::register_for_test("nas-home", "127.0.0.1", 10, "synthetic", "fixture");

    let mut app = app();
    let mut now = 0;
    {
        let mut bridge = app.runtime.bridge(&mut app.bridge);
        bridge.seed_registered_browse_for_test([own, shared]);
        bridge.browse_run(BrowseCmd::ApplyPins { libs: Vec::new(), live_tv: None });
        bridge.refresh_browse_directory();
        let adapter = bridge.stores.hubs.adapter_for_test();
        let directory = bridge.retained.directory.view();
        plx_data::pms::seed_named_hubs_for_directory_test(
            bridge.stores.hubs.state_mut(), &adapter, own, 2,
            &[("movie.recentlyadded.1", "/library/sections/1/all", "Recently Added Movies", 1),
              ("tv.recentlyadded.2", "/library/sections/2/all", "Recently Added TV", 2)],
            directory,
        );
        bridge.seat_recent_for_test();
        bridge.clock_for_test(1_000);
        bridge.livetv_pump();
    }
    settle(&mut app, &mut now);
    {
        let mut bridge = app.runtime.bridge(&mut app.bridge);
        let mut ch1 = channel("101", "Family Channel");
        ch1.sid = own;
        bridge.stores.livetv.install_for_test(vec![ch1]);
        bridge.note_recent_for_test(own, "7", "C101.242.ersatztv.org");
        bridge.livetv_pump();
    }
    plx_base::storage_worker::drain_for_test();
    super::nav_root(&mut app.pages, AppArg::Home);
    settle(&mut app, &mut now);
    assert!(app.route() == AppArg::Home, "Home should be mounted");

    let default_titles: Vec<String> = home_hub_summaries(&mut app).into_iter().map(|(t, _)| t).collect();
    assert_eq!(default_titles, ["Recently Added Movies", "Recently Added TV", msg::browse_livetv_recent()]);

    // Move Live TV first via Library order.
    {
        let mut bridge = app.runtime.bridge(&mut app.bridge);
        bridge.browse_run(BrowseCmd::SetLibraryOrder(vec![
            (LIVE_TV_PIN_MACHINE.into(), LIVE_TV_PIN_KEY),
            ("mac-mini".into(), 1),
            ("mac-mini".into(), 2),
        ]));
    }
    plx_base::storage_worker::drain_for_test();
    settle(&mut app, &mut now);
    let moved_titles: Vec<String> = home_hub_summaries(&mut app).into_iter().map(|(t, _)| t).collect();
    assert_eq!(moved_titles, [msg::browse_livetv_recent(), "Recently Added Movies", "Recently Added TV"]);

    // Reset Library order: returns Recent channels to the bottom.
    {
        let mut bridge = app.runtime.bridge(&mut app.bridge);
        bridge.browse_run(BrowseCmd::ResetLibraryOrder);
    }
    plx_base::storage_worker::drain_for_test();
    settle(&mut app, &mut now);
    let reset_titles: Vec<String> = home_hub_summaries(&mut app).into_iter().map(|(t, _)| t).collect();
    assert_eq!(reset_titles, ["Recently Added Movies", "Recently Added TV", msg::browse_livetv_recent()]);

    plx_media::route::unseed_memory_for_test::<RecentChannelEntry>();
    plx_plex::plex::reset_servers_for_test();
}

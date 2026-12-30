#![cfg_attr(all(not(test), feature = "test-support"), allow(dead_code))]

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::Duration;

pub(crate) fn poll_until(reason: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..5000 {
        if ready() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("{reason}");
}

// No boot, renderer or device: the real App/event/frame phases with Bridge's host rig.
pub(crate) fn app() -> App {
    app_on(&crate::app::platform::Platform::HOST_TEST)
}

/// [`app`] on `platform`: the application's shell and its bridge's are that platform's.
pub(crate) fn app_on(platform: &'static crate::app::platform::Platform) -> App {
    plx_play_feed::ff_test_support::reset_session_for_test(&mut plx_media::player::reset_common_for_test);
    let (runtime, bridge) = super::super::bridge::BridgeRetained::for_test_on(|| 0, platform.shell);
    let mut app = App {
        home_one_poster: false,
        motion_defer_uploads: false,
        platform,
        last_input: Default::default(),
        idle_art: Default::default(),
        idle_assets: Default::default(),
        loop_t: Default::default(),
        iters_ct: Default::default(),
        loop_shown: Default::default(),
        #[cfg(feature = "devtools")]
        fps_shown: Default::default(),
        play_prev: None,
        #[cfg(feature = "play-feed")]
        vpres_prev: Default::default(),
        hud: None,
        dev_hud: Default::default(),
        running: Default::default(),
        window_activity: crate::app::window_activity::WindowActivity::new(),
        #[cfg(feature = "devtools")]
        buffer_flip_count: Default::default(),
        down_sym: Default::default(),
        modal_repeat: RepeatGate::IDLE,
        held_direction: HeldDirection::IDLE,
        diagnostics: Default::default(),
        lab_toast: Default::default(),
        player: plx_media::player::machine::Player::new(),
        adapters: Adapters {
            player: crate::app::adapters::backends::test_adapter(),
        },
        repause_at: -1,
        decoder_parked: false,
        foreground_retry: None,

        last_route_reported: Default::default(),
        ptr: Pointer::IDLE,
        menu_play_await: Default::default(),
        companion_resolve_gen: None,
        #[cfg(feature = "devtriggers")]
        api_waiting: Default::default(),
        deeplink: Default::default(),
        deeplink_preflight: Default::default(),
        prev: Default::default(),
        refresh_hubs: Default::default(),
        return_hold: Default::default(),
        plaintext_upgrade: Default::default(),
        reread: Default::default(),
        ev: [0; 128],
        remote: Default::default(),
        surface: crate::app::platform::detached_surface(),
        frame_pacing: false,
        frame: platform.shell.frame(),
        t0: Default::default(),
        instr: plx_base::diag::heartbeat::Instruments::new(false, 22.0),
        theme_music: crate::app::theme_music::ThemeMusicController::stub(),
        scenarios: crate::dev::scenarios::Scenarios {
            #[cfg(feature = "devtriggers")]
            poster_gate: Default::default(),
            pick_user: Default::default(),
            home_osc_last: Default::default(),
            hero_osc_last: Default::default(),
            home_fold_osc_last: Default::default(),
            home_fold_down: Default::default(),
            lib_osc_last: Default::default(),
            lib_switch_last: Default::default(),
            lib_switch_step: Default::default(),
            search_osc_last: Default::default(),
            settings_osc_last: Default::default(),
            settings_osc_down: Default::default(),
            modal_osc_last: Default::default(),
            legal_doc_tried: Default::default(),
            alert_tried: Default::default(),
            alert_step: Default::default(),
            account_osc_last: Default::default(),
            account_osc_down: Default::default(),
            consent_osc_last: Default::default(),
            consent_osc_down: Default::default(),
            onboard_osc_last: Default::default(),
            onboard_osc_right: Default::default(),
            nav_osc_last: Default::default(),
            marker_tried: Default::default(),
            press_tried: Default::default(),
            press_release_at: Default::default(),
            itemmenu_tried: Default::default(),
            acct_tried: Default::default(),
            acct_rest: Default::default(),
            shots: Default::default(),
            auto_tried: Default::default(),
            playurl_armed: Default::default(),
            replay_left: Default::default(),
            grid_tried: Default::default(),
            settings_tried: Default::default(),
            seek_tried: Default::default(),
            seek_script: Default::default(),
            seek_script_at: Default::default(),
            seek_gap_ms: Default::default(),
            seek_script_last: Default::default(),
            quality_script: Default::default(),
            quality_script_at: Default::default(),
            quality_gap_ms: Default::default(),
            quality_tried: Default::default(),
            quality_playing_since: Default::default(),
            detail_tried: Default::default(),
            collection_tried: Default::default(),
            content_boot: Default::default(),
            play_tried: Default::default(),
            play_await: Default::default(),
            play_resume_ns: None,
            menu_tried: Default::default(),
            menupick_tried: Default::default(),
            menupick_target: Default::default(),
            subtiming: Default::default(),
            submenu_osc: Default::default(),
            more_osc: Default::default(),
            pause_tried: Default::default(),
            pause_script: Default::default(),
            pause_resume_at: Default::default(),
            push_bench: Default::default(),
            modal_bench: Default::default(),
            deep_bench: Default::default(),
            hero_bench: Default::default(),
            hold_bench: Default::default(),
            dev: crate::dev::scenarios::DevFlags {
                detail_osc: Default::default(),
                home_osc: Default::default(),
                hero_osc: Default::default(),
                home_fold_osc: Default::default(),
                lib_osc: Default::default(),
                lib_switch: Default::default(),
                search_osc: Default::default(),
                settings_boot: Default::default(),
                settings_osc: Default::default(),
                modal_osc: Default::default(),
                legal_doc: Default::default(),
                alert_boot: Default::default(),
                account_osc: Default::default(),
                consent_osc: Default::default(),
                onboard_osc: Default::default(),
                nav_osc: Default::default(),
                nav_osc_rk: Default::default(),
                nobudget: Default::default(),
            },
        },

        measure_fault_logged: Default::default(),
        rec: super::super::recorder::Recplay::Off,
        boot_initial: Default::default(),
        telemetry_guard: Default::default(),
        drop_probe: Default::default(),

        glass: Default::default(),
        pages: plx_ui::dispatch::Dispatcher::new(),
        inputs: Default::default(),
        #[cfg(feature = "devtriggers")]
        a11y_pending: Default::default(),
        runtime,
        bridge,
        extension: Box::new(crate::app::NoProductExtension),
        pending_ext_actions: Vec::new(),
        pending_extension_play: None,
        extension_resume_pending: false,
    };
    app.hud = boot_hud(&mut app.runtime.bridge(&mut app.bridge), false);
    plx_media::route::reset_player_control_for_test(&app.player.session);
    app
}

pub(crate) fn frame(app: &mut App, now: u32) {
    super::super::bridge::app_frame(
        app,
        plx_machine::machine::Tick {
            ms: now,
            dt_us: 16_000,
        },
        vec![],
    );
    app.runtime.bridge(&mut app.bridge).assert_no_store_jobs_left_for_test();
}

/// The fixture's original answers, verbatim: `/decision` direct-plays, anything else is the
/// PlayQueue (two episodes, or one film when `successor` is false).
pub(crate) fn queue_body(request: &str, successor: bool) -> &'static str {
    if request.contains("/decision?") {
        r#"{"MediaContainer":{"Metadata":[{"Media":[{"Part":[{"decision":"directplay"}]}]}]}}"#
    } else if !successor {
        r#"{"MediaContainer":{"machineIdentifier":"lifecycle-fixture","size":1,
        "playQueueID":1,"playQueueSelectedItemID":11,"playQueueTotalCount":1,
        "Metadata":[
        {"ratingKey":"1","playQueueItemID":11,"type":"movie","title":"First",
         "duration":60000,
         "Media":[{"videoCodec":"h264","audioCodec":"aac","width":1280,"height":720,
         "Part":[{"id":1,"key":"/library/parts/1/file.mkv","Stream":[
         {"id":1,"streamType":1,"codec":"h264"},
         {"id":2,"streamType":2,"codec":"aac","selected":true}]}]}]}]}}"#
    } else {
        r#"{"MediaContainer":{"machineIdentifier":"lifecycle-fixture","size":2,
        "playQueueID":1,"playQueueSelectedItemID":11,"playQueueTotalCount":2,
        "Metadata":[
        {"ratingKey":"1","playQueueItemID":11,"type":"episode","title":"First",
         "parentIndex":1,"index":1,"duration":60000,
         "Media":[{"videoCodec":"h264","audioCodec":"aac","width":1280,"height":720,
         "Part":[{"id":1,"key":"/library/parts/1/file.mkv","Stream":[
         {"id":1,"streamType":1,"codec":"h264"},
         {"id":2,"streamType":2,"codec":"aac","selected":true}]}]}]},
        {"ratingKey":"2","playQueueItemID":12,"type":"episode","title":"Next",
         "parentIndex":1,"index":2,"duration":60000,
         "Media":[{"videoCodec":"h264","audioCodec":"aac",
         "Part":[{"id":2,"key":"/library/parts/2/file.mkv"}]}]}]}}"#
    }
}

pub(crate) struct Rig {
    pub(crate) app: App,
    pub(crate) sid: plx_plex::plex::ServerId,
    pub(crate) release: mpsc::Sender<()>,
    pub(crate) entered: mpsc::Receiver<()>,
    pub(crate) requests: Arc<Mutex<Vec<String>>>,
    pub(crate) stop: Arc<AtomicBool>,
    /// The fixture's answer gate: while it is closed ([`Self::hold_answers`]) every request that
    /// reaches the fixture waits, unanswered, until [`Self::answer_held`] opens it.
    pub(crate) gate: Arc<(Mutex<bool>, std::sync::Condvar)>,
    pub(crate) worker: Option<std::thread::JoinHandle<()>>,
}

impl Rig {
    pub(crate) fn new() -> Option<Rig> {
        Self::serving(true)
    }

    /// `successor: false` serves a one-row queue — a film, with no Up Next to hand off to — so
    /// an end of stream leaves the player instead of starting the next item.
    pub(crate) fn serving(successor: bool) -> Option<Rig> {
        Self::serving_with(move |request: &str| queue_body(request, successor).to_owned())
    }

    /// [`Self::serving`] with the server's answers chosen by `respond(request line)`. The first
    /// request still parks until [`Self::resolve`] releases it.
    pub(crate) fn serving_with(respond: impl Fn(&str) -> String + Send + 'static) -> Option<Rig> {
        Self::serving_registered_as("lifecycle-fixture", respond)
    }

    /// [`Self::serving`] with the server registered by ADDRESS ONLY (`""` for its machine
    /// identifier), the way a dev-token boot registers its primary
    /// (`install_captured_registry` calls `register("", …)`): nothing has learned the id.
    #[cfg(feature = "test-support")]
    pub(crate) fn serving_by_address(successor: bool) -> Option<Rig> {
        Self::serving_registered_as("", move |request: &str| queue_body(request, successor).to_owned())
    }

    /// The fixture server, registered under `machine_id` (the registry's id for the client).
    pub(crate) fn serving_registered_as(
        machine_id: &str,
        respond: impl Fn(&str) -> String + Send + 'static,
    ) -> Option<Rig> {
        plx_plex::plex::reset_servers_for_test();
        plx_media::route::retire_pending_stops(); // the stop mailbox is process-global
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (release, wait) = mpsc::channel();
        let (arrived, entered) = mpsc::channel();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let fixture_gate = gate.clone();
        let worker = match plx_base::task::spawn_small_keeping("lifecycle-fixture", move || {
            let mut first = true;
            while !stopping.load(Ordering::Acquire) {
                let (mut socket, _) = match plx_base::testnet::accept(&listener) {
                    Ok(v) => v,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(e) => panic!("fixture accept: {e}"),
                };
                // Darwin accept inherits the nonblocking listener flag. Reads must wait
                // for request bytes rather than racing the loopback client's first write.
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; length]).unwrap();
                log.lock().unwrap().push(request.clone());
                if first {
                    first = false;
                    arrived.send(()).unwrap();
                    let _ = wait.recv_timeout(Duration::from_secs(5));
                }
                {
                    let (closed, opened) = &*fixture_gate;
                    let mut held = closed.lock().unwrap();
                    while *held && !stopping.load(Ordering::Acquire) {
                        held = opened.wait_timeout(held, Duration::from_millis(50)).unwrap().0;
                    }
                }
                let body = respond(&request);
                // a handler answers `!503` for a refusal: a 5xx with an empty body
                let (status, body) = match body.as_str() {
                    "!503" => ("503 Service Unavailable", String::new()),
                    _ => ("200 OK", body),
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }) {
            Some(h) => h,
            None => {
                plx_plex::plex::reset_servers_for_test();
                return None;
            }
        };
        let sid = plx_plex::plex::register_for_test(
            machine_id,
            "127.0.0.1",
            port as i32,
            "synthetic",
            "lifecycle-fixture",
        );
        let mut app = app();
        super::super::bridge::nav_root(&mut app.pages, AppArg::Home);
        frame(&mut app, 0);
        Some(Self {
            app,
            sid,
            release,
            entered,
            requests,
            stop,
            gate,
            worker: Some(worker),
        })
    }

    /// Close the answer gate: every request the fixture receives from now on is logged and then
    /// waits, unanswered, until [`Self::answer_held`]. The worker that sent it blocks on its reply,
    /// so a resolve started after this cannot land inside the frame that started it.
    pub(crate) fn hold_answers(&self) {
        *self.gate.0.lock().unwrap() = true;
    }

    pub(crate) fn answer_held(&self) {
        *self.gate.0.lock().unwrap() = false;
        self.gate.1.notify_all();
    }

    pub(crate) fn request(&mut self) {
        assert!(plx_media::route::request_play(
            &mut self.app.player.session,
            self.app.runtime.metadata_mut(),
            plx_os::devcaps::caps(),
            self.sid,
            "1",
            "/library/parts/1/file.mkv",
            "h264",
            "aac",
            "First",
            "",
            None,
            "",
        ));
        self.entered.recv_timeout(Duration::from_secs(3)).unwrap();
    }

    /// The pipeline's decoder release as the app loop sees it: the Feed counts one, and the sample
    /// the pump would take next is ingested now.
    pub(crate) fn note_decoder_revoked(&mut self) {
        plx_play_feed::shared::FEED_SHARED.raise_decoder_revoked();
        plx_media::player::publish_feed_sample_for_test(&mut self.app.player.session, &mut self.app.adapters.player);
    }

    pub(crate) fn accept_start(&mut self) {
        assert!(start_playback(
            &mut self.app.player.session,
            &mut self.app.adapters.player,
            0,
            Origin::Here,
            HUD_LINGER_MS,
            None,
            &mut self.app.pages,
            &mut self.app.runtime.bridge(&mut self.app.bridge)
        ));
    }

    pub(crate) fn resolve(&mut self) {
        self.release.send(()).unwrap();
        poll_until("fixture plan did not land", || {
            plx_media::route::pump_play(&mut self.app.player.session, self.app.runtime.metadata_mut()).is_some()
        });
        assert_eq!(
            plx_media::route::up_next(&self.app.player.session).unwrap().rk,
            "2"
        );
    }

    #[cfg(test)]
    pub(crate) fn due_up_next(&mut self) -> Frame {
        self.request();
        self.resolve();
        self.expire_up_next_countdown()
    }

    /// The resolved item's Player page, mounted, with its Up Next countdown run out.
    #[cfg(test)]
    pub(crate) fn expire_up_next_countdown(&mut self) -> Frame {
        super::super::bridge::nav_push(&mut self.app.pages, AppArg::Player);
        frame(&mut self.app, 16);
        self.expire_countdown_on_mounted_player()
    }

    /// The Up Next countdown of the Player page already on screen (an Engine started through
    /// `accept_start` has mounted it), run out.
    #[cfg(test)]
    pub(crate) fn expire_countdown_on_mounted_player(&mut self) -> Frame {
        let player = super::super::bridge::player_mut(&mut self.app.pages).unwrap();
        let slot = plx_appkit::player_hud::ControlSlot::UpNext(plx_data::metadata::Marker {
            kind: plx_data::metadata::MarkerKind::Credits,
            start_ms: 0,
            end_ms: 60_000,
            final_seg: true,
        });
        player.up_next.tick(slot, 20);
        let mut fr = Frame::begin(&self.app.player.session, self.app.runtime.metadata_view());
        fr.ctrl = slot;
        fr.now = 20 + plx_appkit::up_next::COUNTDOWN_MS;
        assert!(player.up_next.expired(fr.now));
        fr
    }

    /// Play E1 of `show_fixture` and wait for its plan to land.
    pub(crate) fn play_show_episode_one(&mut self) {
        assert!(plx_media::route::request_play(
            &mut self.app.player.session,
            self.app.runtime.metadata_mut(),
            plx_os::devcaps::caps(),
            self.sid,
            "1",
            "/library/parts/1/file.mkv",
            "hevc",
            "eac3",
            "Episode 1",
            "",
            None,
            "",
        ));
        self.entered.recv_timeout(Duration::from_secs(3)).unwrap();
        self.resolve();
    }

    /// Pick the subtitle `id` through the track menu, as OK on its row, and perform the commit
    /// the way the loop does.
    pub(crate) fn pick_subtitle(&mut self, id: i64) {
        let meta = self.app.runtime.metadata_view();
        let playing = meta.playing().expect("the item is installed");
        let index = playing.subs.iter().position(|s| s.id == id).unwrap_or_else(|| panic!("no subtitle {id}"));
        let mut menu = plx_appkit::track_menu::TrackMenuState::new(&self.app.player.session, meta, 1, Vec::new());
        let plx_appkit::track_menu::TrackOk::Commit { commit, .. } = menu.commit_sub_track(index, meta) else {
            panic!("the menu committed nothing for subtitle {id}");
        };
        super::super::playback::commit_track(
            &mut self.app.player.session,
            &mut self.app.adapters.player,
            self.app.runtime.metadata_mut(),
            commit,
        );
    }

    /// Pick the Subtitles tab's Forced only row through the track menu: focus it, OK, and perform
    /// the commit the way the loop does.
    pub(crate) fn pick_forced_only(&mut self) {
        let meta = self.app.runtime.metadata_view();
        let mut menu = plx_appkit::track_menu::TrackMenuState::new(&self.app.player.session, meta, 1, Vec::new());
        assert!(menu.focus_id(plx_appkit::track_menu::TrackRow::SubForcedOnly), "the Forced only row is on the page");
        let plx_appkit::track_menu::TrackOk::Commit { commit, .. } = menu.step(
            &self.app.player.session,
            meta,
            plx_ui::menu::Event::Ok(plx_ui::form::FormId::key(&plx_appkit::track_menu::TrackRow::SubForcedOnly).0),
        ) else {
            panic!("the menu committed nothing for Forced only");
        };
        super::super::playback::commit_track(
            &mut self.app.player.session,
            &mut self.app.adapters.player,
            self.app.runtime.metadata_mut(),
            commit,
        );
    }

    /// Pick the audio track `id` through the track menu: focus its row, OK.
    pub(crate) fn pick_audio(&mut self, id: i64) {
        let meta = self.app.runtime.metadata_view();
        let playing = meta.playing().expect("the item is installed");
        let index = playing.audio.iter().position(|s| s.id == id).unwrap_or_else(|| panic!("no audio {id}"));
        let mut menu = plx_appkit::track_menu::TrackMenuState::new(&self.app.player.session, meta, 0, Vec::new());
        assert!(menu.focus_id(plx_appkit::track_menu::TrackRow::Audio(index)), "the audio row is on the page");
        let plx_appkit::track_menu::TrackOk::Commit { commit, .. } = menu.step(
            &self.app.player.session,
            meta,
            plx_ui::menu::Event::Ok(plx_ui::form::FormId::key(&plx_appkit::track_menu::TrackRow::Audio(index)).0),
        ) else {
            panic!("the menu committed nothing for audio {id}");
        };
        super::super::playback::commit_track(
            &mut self.app.player.session,
            &mut self.app.adapters.player,
            self.app.runtime.metadata_mut(),
            commit,
        );
    }

    /// Advance to the queue's next episode the way the countdown does (the loop's
    /// `play_up_next`, run by `playback_tick` once the countdown expires), and wait for its plan.
    #[cfg(test)]
    pub(crate) fn advance_to_next_episode(&mut self) {
        let mut fr = self.expire_up_next_countdown();
        unsafe {
            playback_tick(&mut self.app, &mut fr);
        }
        assert!(plx_media::route::play_pending(), "the countdown requested the successor");
        poll_until("E2's plan did not land", || {
            plx_media::route::pump_play(&mut self.app.player.session, self.app.runtime.metadata_mut()).is_some()
        });
        assert_eq!(plx_media::route::cur_rk(&self.app.player.session), "2");
    }
}

#[cfg(feature = "test-support")]
impl Rig {
    pub(crate) fn playback_frame(&mut self) {
        let mut fr = Frame::begin(&self.app.player.session, self.app.runtime.metadata_view());
        unsafe {
            playback_tick(&mut self.app, &mut fr);
        }
    }

    pub(crate) fn shown_pos_ns(&mut self) -> i64 {
        player_model(&mut self.app).shown_pos_ns()
    }

    pub(crate) fn intended_pos_ns(&mut self) -> i64 {
        intended_pos(&mut self.app.player.session)
    }

    pub(crate) fn park_playback(&mut self) {
        park_playback(&mut self.app);
    }

    pub(crate) fn did_foreground_with_link(&mut self) -> String {
        format!("{:?}", did_foreground_with_link(&mut self.app))
    }

    pub(crate) fn restore_ms(&self) -> i64 {
        use plx_media::player::lifecycle::ForegroundState;
        let (ForegroundState::Prepared { resume_ns, .. } | ForegroundState::PreparePending { resume_ns, .. }) =
            self.app.player.lifecycle.state()
        else {
            panic!("the restore prepares at a position");
        };
        resume_ns / 1_000_000
    }

    pub(crate) fn end_playback_for_exit(&mut self) {
        end_playback_for_exit(&mut self.app.player.session, &mut self.app.adapters.player);
    }

    pub(crate) fn no_player_page(&self) -> bool {
        super::super::bridge::player(&self.app.pages).is_none()
    }

    pub(crate) fn apply_speed_1500(&mut self) {
        assert!(
            !crate::app::watch_party_player::applies_rate(&self.app.player.session, 1500),
            "a room speed needs Feed: URI offers it only by re-resolving"
        );
        crate::app::playback::apply_more_action(
            &mut self.app.player.session,
            &mut self.app.adapters.player,
            &mut self.app.runtime.bridge(&mut self.app.bridge),
            plx_appkit::more_menu::Action::SetSpeed(1500),
            &mut self.app.pages.present,
        );
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.answer_held();
        let _ = self.release.send(());
        plx_media::route::cancel_play(&mut self.app.player.session);
        let _ = plx_media::route::wait_resolve_workers_for_test(Duration::from_secs(10));
        plx_media::player::stop_bufferfeed(
            &mut self.app.player.session,
            &mut self.app.adapters.player,
        );
        plx_media::route::drain_scrobble();
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.worker.take() {
            plx_base::task::join("lifecycle-fixture", h);
        }
        plx_play_feed::ff_test_support::reset_session_for_test(&mut plx_media::player::reset_common_for_test);
        plx_media::route::reset_player_control_for_test(&self.app.player.session);
        plx_plex::plex::reset_servers_for_test();
    }
}

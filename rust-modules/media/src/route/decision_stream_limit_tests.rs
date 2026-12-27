//! Regression tests for PMS `generalDecisionCode: 2007` (simultaneous stream limit)
//! and the explicit [`ResolveMailbox`] + [`PreviewMachine`] coordination that keeps
//! cancelled/stopped hero previews and rapid play transitions off a 1-slot server collision.

use super::*;
use super::test_support::*;
use super::test_support::apply_plan;
use plx_plex::plex::serverinfo::Subscription;
use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const STREAM_LIMIT_BODY: &[u8] = br#"{"MediaContainer":{"generalDecisionCode":2007,"generalDecisionText":"Maximum number of simultaneous streams for this user"}}"#;

#[derive(Default)]
struct OneSlotState {
    slots: HashSet<String>,
    requests: Vec<String>,
    decision_codes: Vec<i64>,
    hold_mde_response: bool,
    hold_stop_until_2007: bool,
    mde_entered: bool,
}

fn handle_one_slot_connection(
    mut socket: std::net::TcpStream,
    shared: Arc<(Mutex<OneSlotState>, Condvar)>,
    stop_delay: Duration,
) {
    let line = drain_http(&mut socket);
    if line.contains("/decision?") {
        let session_id = query_param(&line, "X-Plex-Session-Identifier")
            .or_else(|| query_param(&line, "session"))
            .unwrap_or("")
            .to_owned();
        let is_mde = line.contains("hasMDE=1");
        let (allowed, should_hold) = {
            let (lock, cv) = &*shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.requests.push(line.clone());
            let ok = !session_id.is_empty()
                && (st.slots.is_empty() || st.slots.contains(&session_id));
            if ok {
                st.slots.insert(session_id.clone());
                st.decision_codes.push(1000);
            } else {
                st.decision_codes.push(2007);
            }
            if is_mde {
                st.mde_entered = true;
            }
            cv.notify_all();
            (ok, is_mde && st.hold_mde_response)
        };
        if should_hold {
            let (lock, cv) = &*shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            let hold_deadline = Instant::now() + Duration::from_secs(5);
            while st.hold_mde_response && Instant::now() < hold_deadline {
                let (guard, _) = cv
                    .wait_timeout(st, Duration::from_millis(20))
                    .unwrap_or_else(|e| e.into_inner());
                st = guard;
            }
        }
        if !allowed {
            write_json(&mut socket, STREAM_LIMIT_BODY);
        } else if is_mde {
            write_json(&mut socket, MDE_DIRECTPLAY);
        } else {
            write_json(&mut socket, MDE_TRANSCODE_COPY);
        }
    } else if line.contains("/video/:/transcode/universal/stop?") {
        let session_id = query_param(&line, "session")
            .or_else(|| query_param(&line, "X-Plex-Session-Identifier"))
            .unwrap_or("")
            .to_owned();
        let close_res = query_param(&line, "closeResourceSession") == Some("1");
        let should_hold_stop = {
            let (lock, cv) = &*shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.requests.push(line.clone());
            let occupied = close_res && st.slots.contains(&session_id);
            cv.notify_all();
            occupied && st.hold_stop_until_2007
        };
        if should_hold_stop {
            let (lock, cv) = &*shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            let hold_deadline = Instant::now() + Duration::from_secs(2);
            while st.hold_stop_until_2007
                && !st.decision_codes.contains(&2007)
                && Instant::now() < hold_deadline
            {
                let (guard, _) = cv
                    .wait_timeout(st, Duration::from_millis(10))
                    .unwrap_or_else(|e| e.into_inner());
                st = guard;
            }
        }
        if !stop_delay.is_zero() {
            std::thread::sleep(stop_delay);
        }
        let removed = if close_res {
            let (lock, cv) = &*shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            let had = st.slots.remove(&session_id);
            cv.notify_all();
            had
        } else {
            false
        };
        write_status(&mut socket, if removed { 200 } else { 404 });
    } else if line.starts_with("POST /status/sessions/close?") {
        let session_id = query_param(&line, "X-Plex-Session-Identifier")
            .unwrap_or("")
            .to_owned();
        let removed = {
            let (lock, cv) = &*shared;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.requests.push(line.clone());
            let had = st.slots.remove(&session_id);
            cv.notify_all();
            had
        };
        write_status(&mut socket, if removed { 200 } else { 404 });
    } else {
        let (lock, cv) = &*shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.requests.push(line);
        cv.notify_all();
        write_json(&mut socket, EMPTY_MC);
    }
}

/// Stateful 1-slot loopback PMS fixture modeling account-wide Streaming Resource admission.
struct OneSlotPms {
    sid: ServerId,
    port: i32,
    shared: Arc<(Mutex<OneSlotState>, Condvar)>,
    done: std::sync::mpsc::Sender<()>,
    server: Option<std::thread::JoinHandle<()>>,
}

impl OneSlotPms {
    fn start(
        preoccupy: Option<&str>,
        stop_delay: Duration,
        hold_mde_response: bool,
        hold_stop_until_2007: bool,
    ) -> Self {
        assert!(plx_net::net::global_init());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind 1-slot pms");
        let port = listener.local_addr().unwrap().port() as i32;
        listener.set_nonblocking(true).unwrap();
        let mut initial = OneSlotState {
            hold_mde_response,
            hold_stop_until_2007,
            ..Default::default()
        };
        if let Some(id) = preoccupy {
            initial.slots.insert(id.to_owned());
        }
        let shared = Arc::new((Mutex::new(initial), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let (done, stop) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            loop {
                match plx_base::testnet::accept(&listener) {
                    Ok((socket, _)) => {
                        let conn_shared = Arc::clone(&worker_shared);
                        handlers.push(std::thread::spawn(move || {
                            handle_one_slot_connection(socket, conn_shared, stop_delay);
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if stop.try_recv().is_ok() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("1-slot pms accept: {e}"),
                }
            }
            for handler in handlers {
                let _ = handler.join();
            }
        });
        let sid = plx_plex::plex::register_for_test(
            "one-slot-pms",
            "127.0.0.1",
            port,
            "token",
            "one-slot-client",
        );
        let client = plx_plex::plex::client_for(sid).unwrap();
        client.set_link(plx_plex::plex::probe::Location::Local);
        plx_plex::plex::serverinfo::store_for_test(sid, Subscription::Yes, "1.43.6");
        OneSlotPms {
            sid,
            port,
            shared,
            done,
            server: Some(server),
        }
    }

    fn wait_mde_entered(&self) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !st.mde_entered {
            assert!(Instant::now() < deadline, "timed out waiting for MDE entry");
            let (guard, _) = cv
                .wait_timeout(st, Duration::from_millis(20))
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }

    fn release_holds(&self) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.hold_mde_response = false;
        st.hold_stop_until_2007 = false;
        cv.notify_all();
    }

    fn wait_until_request(&self, what: &str, pred: impl Fn(&[String]) -> bool) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pred(&st.requests) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}: {:?}", st.requests);
            let (guard, _) = cv
                .wait_timeout(st, Duration::from_millis(20))
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }

    fn occupy_slot(&self, id: &str) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.slots.insert(id.to_owned());
        cv.notify_all();
    }

    fn finish(mut self) -> (Vec<String>, Vec<i64>) {
        self.release_holds();
        let _ = self.done.send(());
        if let Some(th) = self.server.take() {
            th.join().unwrap();
        }
        let st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        (st.requests.clone(), st.decision_codes.clone())
    }
}

impl Drop for OneSlotPms {
    fn drop(&mut self) {
        self.release_holds();
        let _ = self.done.send(());
        if let Some(th) = self.server.take() {
            let _ = th.join();
        }
    }
}

fn pump_until_landing(
    ps: &mut PlaybackSession,
    meta: &mut plx_data::stores::metadata::MetadataStore,
) -> ResolvedStart {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(start) = pump_play(ps, meta) {
            return start;
        }
        assert!(Instant::now() < deadline, "timed out waiting for ResolveMailbox landing");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn cleanup_all(ps: &mut PlaybackSession) {
    cancel_play(ps);
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)));
    drain_scrobble();
    crate::player::preview::reset_for_test();
    reset_player_control_for_test(ps);
    reset_session(ps);
    crate::player::restore_audio_enhancements(plx_plex::plex::AudioEnhancements::NONE);
    crate::player::reset_audio_track(ps);
    crate::player::reset_subtitle();
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn cold_play_2007_at_mde_returns_server_verdict_without_put_or_start() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let pms = OneSlotPms::start(Some("other-device"), Duration::ZERO, false, false);

    let mut env = ResolveEnv::snapshot(
        &ps,
        plx_data::stores::metadata::MetadataStore::default().view(),
        pms.sid,
        "rk-4k",
    );
    env.direct_play_mode = DirectPlayMode::Auto;
    env.cached_item = Some(fourk_item(pms.sid, vec![eac3_track()]));

    let plan = build_stream(
        &plx_base::task::OffFrame::for_test(),
        "rk-4k",
        "/library/parts/36013/1/file.mkv",
        "hevc",
        "eac3",
        &env,
    );
    assert!(plan.url.is_empty(), "2007 refusal produces no URL");
    assert!(
        matches!(
            &plan.verdict,
            Some(PlayVerdict::Server(_, codes)) if codes.general == Some(DECISION_STREAM_LIMIT)
        ),
        "expected Server(2007), got {:?}",
        plan.verdict
    );

    let (requests, codes) = pms.finish();
    assert_eq!(codes, vec![2007]);
    assert!(
        !requests.iter().any(|r| r.starts_with("PUT /library/parts/")),
        "MDE 2007 must not PUT selection: {requests:?}"
    );
    assert!(
        !requests.iter().any(|r| r.contains("start.mkv")),
        "MDE 2007 must not probe start.mkv: {requests:?}"
    );
    cleanup_all(&mut ps);
}

#[test]
fn cold_play_2007_in_forced_mode_returns_server_verdict_not_unauthorized() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let pms = OneSlotPms::start(Some("other-device"), Duration::ZERO, false, false);

    let mut env = ResolveEnv::snapshot(
        &ps,
        plx_data::stores::metadata::MetadataStore::default().view(),
        pms.sid,
        "rk-4k",
    );
    env.direct_play_mode = DirectPlayMode::Forced;
    env.cached_item = Some(fourk_item(pms.sid, vec![eac3_track()]));

    let plan = build_stream(
        &plx_base::task::OffFrame::for_test(),
        "rk-4k",
        "/library/parts/36013/1/file.mkv",
        "hevc",
        "eac3",
        &env,
    );
    assert!(plan.url.is_empty());
    assert!(
        matches!(
            &plan.verdict,
            Some(PlayVerdict::Server(_, codes)) if codes.general == Some(DECISION_STREAM_LIMIT)
        ),
        "Forced 2007 must preserve PlayVerdict::Server(2007), got {:?}",
        plan.verdict
    );

    let (requests, codes) = pms.finish();
    assert_eq!(codes, vec![2007]);
    assert!(!requests.iter().any(|r| r.starts_with("PUT /library/parts/")));
    assert!(!requests.iter().any(|r| r.contains("start.mkv")));
    cleanup_all(&mut ps);
}

#[test]
fn cold_play_2007_at_transcode_decision_returns_server_verdict_without_start_mkv() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let pms = OneSlotPms::start(Some("other-device"), Duration::ZERO, false, false);

    let mut env = ResolveEnv::snapshot(
        &ps,
        plx_data::stores::metadata::MetadataStore::default().view(),
        pms.sid,
        "rk-4k",
    );
    env.direct_play_mode = DirectPlayMode::Disabled;
    env.cached_item = Some(fourk_item(pms.sid, vec![eac3_track()]));

    let plan = build_stream(
        &plx_base::task::OffFrame::for_test(),
        "rk-4k",
        "/library/parts/36013/1/file.mkv",
        "hevc",
        "eac3",
        &env,
    );
    assert!(plan.url.is_empty());
    assert!(
        matches!(
            &plan.verdict,
            Some(PlayVerdict::Server(_, codes)) if codes.general == Some(DECISION_STREAM_LIMIT)
        ),
        "Disabled-DP transcode /decision 2007 must return Server(2007), got {:?}",
        plan.verdict
    );

    let (requests, codes) = pms.finish();
    assert_eq!(codes, vec![2007]);
    assert!(!requests.iter().any(|r| r.contains("hasMDE=1")));
    assert!(!requests.iter().any(|r| r.contains("start.mkv")));
    cleanup_all(&mut ps);
}

#[test]
fn mid_play_claim_2007_skips_legacy_decision_and_reverts_put() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let pms = OneSlotPms::start(Some("other-device"), Duration::ZERO, false, false);

    let a5 = CarriedAudio {
        sid: 15,
        ordinal: 5,
        codec: "ac3".into(),
        channels: 2,
        can_normalize_loudness: false,
        immersive: false,
        sample_rate: 0,
        bit_depth: 0,
        dts_extension: false,
    };
    let a4_truehd = CarriedAudio {
        sid: 14,
        ordinal: 4,
        codec: "truehd".into(),
        channels: 8,
        can_normalize_loudness: true,
        immersive: false,
        sample_rate: 0,
        bit_depth: 0,
        dts_extension: false,
    };

    crate::player::restore_audio_enhancements(plx_plex::plex::AudioEnhancements {
        boost_dialog: false,
        normalize_loudness: true,
    });
    let cand = AutoOriginalCandidate {
        direct: true,
        audio: Some(a5.clone()),
        ..test_original_candidate(None)
    };
    apply_plan(
        &mut ps,
        Plan {
            sid: pms.sid,
            url: format!("http://127.0.0.1:{}/library/parts/960001/1/file.mkv", pms.port),
            sess: "playing-session".into(),
            part_id: 960001,
            vcodec: "hevc".into(),
            acodec: "ac3".into(),
            src_vcodec: "hevc".into(),
            src_acodec: "ac3".into(),
            src_fps: 23.976,
            transport_kbps: 28_000,
            audio: Some(a5.clone()),
            auto_original: Some(cand),
            selection_fetched: Some(ServerSelection::put(960001, 15, Some(0))),
            ..Default::default()
        },
        "960001",
    );

    // Selecting TrueHD with enhancement active arms Remux primary + Legacy Retranscode fallback.
    commit_audio_selection(&mut ps, a4_truehd);
    let action = claim_route_action().expect("queued retranscode action");
    let tail = match execute_retranscode_claim(&mut ps, &action, 60, -1, 0) {
        RetranscodeClaimDispatch::Sync(tail) => tail,
        RetranscodeClaimDispatch::Pending | RetranscodeClaimDispatch::PendingNoHold => {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some((_, tail, ..)) = take_ready_retranscode_claim(&mut ps) {
                    break tail;
                }
                assert!(Instant::now() < deadline, "retranscode claim never landed");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    };
    assert_eq!(tail, ClaimTail::Rejected(LEGACY_REJECTED, RetranscodeRefusal::StreamLimit));
    assert!(finish_rejected_route_action(&mut ps, &action, RetranscodeRefusal::StreamLimit));
    assert_eq!(ps.cur_audio, Some(a5), "rejected 2007 reverts selection to previous track");
    assert_eq!(
        route_notice(&ps).map(|n| n.kind),
        Some(RouteNoticeKind::AudioRefused(RetranscodeRefusal::StreamLimit)),
        "refused 2007 audio switch must publish a typed stream-limit notice for the player HUD"
    );

    // Wait for both provisional PUT (14) and rollback PUT (15) to reach PMS.
    pms.wait_until_request("reverted selection PUT", |reqs| {
        reqs.iter()
            .filter(|r| r.starts_with("PUT /library/parts/"))
            .count()
            >= 2
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !selection_queue_idle() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)));

    let (requests, codes) = pms.finish();
    assert_eq!(codes, vec![2007], "Legacy /decision must be skipped on 2007: {requests:?}");
    let puts: Vec<_> = requests
        .iter()
        .filter(|r| r.starts_with("PUT /library/parts/"))
        .map(|r| query_param(r, "audioStreamID").unwrap_or(""))
        .collect();
    assert_eq!(puts, vec!["14", "15"], "provisional PUT reverted: {puts:?}");
    cleanup_all(&mut ps);
}

#[test]
fn hls_abr_prime_2007_maps_to_control_and_cleans_up_candidate() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let pms = OneSlotPms::start(Some("other-device"), Duration::ZERO, false, false);

    apply_plan(
        &mut ps,
        Plan {
            sid: pms.sid,
            url: format!("http://127.0.0.1:{}/video/:/transcode/universal/start.m3u8", pms.port),
            tsession: "abr-base-enc".into(),
            sess: "abr-logical".into(),
            part_id: 960001,
            vcodec: "h264".into(),
            acodec: "aac".into(),
            src_vcodec: "hevc".into(),
            src_acodec: "ac3".into(),
            contract: plx_plex::plex::EncodeContract {
                delivery: plx_plex::plex::TranscodeDelivery::FixedHls {
                    seconds_per_segment: 2,
                },
                ceiling: Some(crate::abr::Rung::P480.ceiling()),
                ..Default::default()
            },
            ..Default::default()
        },
        "rk-abr",
    );

    let (control, ticket) = hls_abr_control(&ps).expect("HLS controller");
    let res = control.prime(
        &plx_base::task::OffFrame::for_test(),
        &ticket,
        crate::abr::Proposal {
            rung: crate::abr::Rung::P1080M12,
            direction: crate::abr::Direction::Up,
        },
        60_000_000,
        None,
    );
    assert_eq!(res.err(), Some(PrimeRefusal::Control), "2007 must not arm Rung structural backoff");

    pms.wait_until_request("candidate cleanup /stop", |reqs| {
        reqs.iter()
            .any(|r| r.contains("/video/:/transcode/universal/stop") && r.contains("abr-logical-abr-"))
    });
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)));
    let (_requests, codes) = pms.finish();
    assert_eq!(codes, vec![2007]);
    cleanup_all(&mut ps);
}

#[test]
fn halted_preview_in_fetching_landed_and_playing_hands_1_slot_to_viewer_play_without_2007() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    let caps = plx_os::devcaps::caps();

    // 1. Halted in Fetching (preview MDE allocated the slot and is still in flight).
    crate::player::preview::reset_for_test();
    let pms_fetching = OneSlotPms::start(None, Duration::from_millis(35), true, false);
    ps.install_backends(plx_playback_contract::BackendSet::FEED);
    assert_eq!(
        crate::player::preview::request_start(pms_fetching.sid, "rk-prev-1", 10),
        crate::player::preview::Start::Accepted
    );
    assert!(request_preview(
        &mut ps,
        &mut meta,
        caps.clone(),
        pms_fetching.sid,
        "rk-prev-1",
        "/library/parts/1001/1/trailer.mkv",
        "h264",
        "aac",
        "Trailer 1",
    ));
    pms_fetching.wait_mde_entered();

    let mut pa = crate::player::adapter::PlayerAdapter::new_probed(unsafe {
        plx_base::task::MainThread::assume()
    });
    crate::player::preview::halt(&mut ps, &mut pa);
    assert!(!crate::player::preview::occupies());
    assert!(request_play(
        &mut ps,
        &mut meta,
        caps.clone(),
        pms_fetching.sid,
        "rk-film-1",
        "/library/parts/2001/1/movie.mkv",
        "h264",
        "aac",
        "Film 1",
        "",
        None,
        "",
    ));
    pms_fetching.release_holds();
    let _start_1 = pump_until_landing(&mut ps, &mut meta);
    assert!(!ps.url.is_empty(), "film 1 must resolve after Fetching halt");
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)));
    let (reqs_1, codes_1) = pms_fetching.finish();
    assert_eq!(codes_1, vec![1000, 1000], "Fetching halt must prevent 2007: {reqs_1:?}");
    cancel_play(&mut ps);
    reset_player_control_for_test(&ps);
    reset_session(&mut ps);
    plx_plex::plex::reset_servers_for_test();

    // 2. Halted while unpumped in ResolveMailbox::Landed.
    crate::player::preview::reset_for_test();
    let pms_landed = OneSlotPms::start(None, Duration::from_millis(35), false, false);
    ps.install_backends(plx_playback_contract::BackendSet::FEED);
    assert_eq!(
        crate::player::preview::request_start(pms_landed.sid, "rk-prev-2", 20),
        crate::player::preview::Start::Accepted
    );
    assert!(request_preview(
        &mut ps,
        &mut meta,
        caps.clone(),
        pms_landed.sid,
        "rk-prev-2",
        "/library/parts/1002/1/trailer.mkv",
        "h264",
        "aac",
        "Trailer 2",
    ));
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)));
    assert!(play_pending() && !is_preview(&ps), "landing sits in mailbox while preview is Fetching");
    crate::player::preview::halt(&mut ps, &mut pa);
    assert!(request_play(
        &mut ps,
        &mut meta,
        caps.clone(),
        pms_landed.sid,
        "rk-film-2",
        "/library/parts/2002/1/movie.mkv",
        "h264",
        "aac",
        "Film 2",
        "",
        None,
        "",
    ));
    let _start_2 = pump_until_landing(&mut ps, &mut meta);
    assert!(!ps.url.is_empty(), "film 2 must resolve after Landed halt");
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)));
    let (reqs_2, codes_2) = pms_landed.finish();
    assert_eq!(codes_2, vec![1000, 1000], "Landed halt must prevent 2007: {reqs_2:?}");
    cancel_play(&mut ps);
    reset_player_control_for_test(&ps);
    reset_session(&mut ps);
    plx_plex::plex::reset_servers_for_test();

    // 3. Halted while Playing (installed live preview engine).
    crate::player::preview::reset_for_test();
    let pms_playing = OneSlotPms::start(None, Duration::from_millis(35), false, false);
    ps.install_backends(plx_playback_contract::BackendSet::FEED);
    assert_eq!(
        crate::player::preview::request_start(pms_playing.sid, "rk-prev-3", 30),
        crate::player::preview::Start::Accepted
    );
    assert!(request_preview(
        &mut ps,
        &mut meta,
        caps.clone(),
        pms_playing.sid,
        "rk-prev-3",
        "/library/parts/1003/1/trailer.mkv",
        "h264",
        "aac",
        "Trailer 3",
    ));
    let preview_start = pump_until_landing(&mut ps, &mut meta);
    settle_plan_start_in_unit_test(&mut ps, preview_start.route_start);
    assert!(is_preview(&ps) && !ps.sess.is_empty());

    crate::player::preview::install_playing_preview_for_test(&mut pa);
    crate::player::preview::halt(&mut ps, &mut pa);
    assert!(request_play(
        &mut ps,
        &mut meta,
        caps,
        pms_playing.sid,
        "rk-film-3",
        "/library/parts/2003/1/movie.mkv",
        "h264",
        "aac",
        "Film 3",
        "",
        None,
        "",
    ));
    let _start_3 = pump_until_landing(&mut ps, &mut meta);
    assert!(!ps.url.is_empty(), "film 3 must resolve after Playing halt");
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)));
    let (reqs_3, codes_3) = pms_playing.finish();
    assert_eq!(codes_3, vec![1000, 1000], "Playing halt must prevent 2007: {reqs_3:?}");

    crate::player::preview::reset_playing_preview_for_test(&mut pa);
    cleanup_all(&mut ps);
}

#[test]
fn delayed_async_stop_after_back_recovers_via_one_shot_2007_retry() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let pms = OneSlotPms::start(None, Duration::ZERO, false, true);
    pms.occupy_slot("film-a-sess");

    ps.install_backends(plx_playback_contract::BackendSet::FEED);
    apply_plan(
        &mut ps,
        Plan {
            sid: pms.sid,
            url: format!("http://127.0.0.1:{}/library/parts/3001/1/film_a.mkv", pms.port),
            sess: "film-a-sess".into(),
            part_id: 3001,
            vcodec: "h264".into(),
            acodec: "aac".into(),
            src_vcodec: "h264".into(),
            src_acodec: "aac".into(),
            ..Default::default()
        },
        "rk-film-a",
    );

    // BACK queues async `scrobble_stop` on `film-a-sess` (held on PMS until `2007` is observed),
    // and immediate Play of Film B hits the race first (2007), waits for stop/drain, and recovers.
    scrobble_stop(&mut ps, None, None);
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(request_play(
        &mut ps,
        &mut meta,
        plx_os::devcaps::caps(),
        pms.sid,
        "rk-film-b",
        "/library/parts/3002/1/film_b.mkv",
        "h264",
        "aac",
        "Film B",
        "",
        None,
        "",
    ));

    let _start = pump_until_landing(&mut ps, &mut meta);
    assert!(!ps.url.is_empty(), "Film B must recover via 1-shot 2007 retry: {:?}", ps.play_verdict);
    assert!(ps.play_verdict.is_none());
    assert!(wait_resolve_workers_for_test(Duration::from_secs(5)));
    drain_scrobble();

    let (reqs, codes) = pms.finish();
    assert_eq!(codes, vec![2007, 1000], "expected initial 2007 then 1000 retry: {reqs:?}");
    cleanup_all(&mut ps);
}

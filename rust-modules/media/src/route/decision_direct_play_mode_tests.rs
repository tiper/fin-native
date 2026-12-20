//! Strict original-stream override and ordinary disabled-direct-play routing.
use super::*;
use super::test_support::*;
#[cfg(feature = "devtriggers")]
use std::time::Duration;

#[test]
fn direct_play_modes_compose_with_each_quality_ceiling() {
    for q in QUALITY_LADDER {
        for measured in [(0, 0, 0), (3_000, 1280, 720), (60_000, 3840, 2160)] {
            let ordinary = quality_policy(q, false, measured.0, measured.1, measured.2);
            let auto = direct_play_policy(DirectPlayMode::Auto, ordinary);
            assert_eq!((auto.direct_play, auto.remux), (ordinary.direct_play, ordinary.remux));
            let disabled = direct_play_policy(DirectPlayMode::Disabled, ordinary);
            assert!(!disabled.direct_play);
            assert_eq!(disabled.remux, ordinary.remux);
            let forced = direct_play_policy(DirectPlayMode::Forced, ordinary);
            assert!(forced.direct_play && !forced.remux);
        }
    }
}

#[test]
#[cfg(feature = "devtriggers")]
fn force_registers_original_despite_saved_quality_relay_and_device_raster() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    assert!(plx_net::net::global_init());
    let (port, rx, server) = plan_pms(2, MDE_DIRECTPLAY);
    let sid = plx_plex::plex::register_for_test("forced-original", "127.0.0.1", port, "token", "forced-client");
    plx_plex::plex::client_for(sid).unwrap().set_link(plx_plex::plex::probe::Location::Relay);
    restore_quality(Quality::P480);
    restore_direct_play_mode(DirectPlayMode::Forced);
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-4k");
    let mut item = fourk_item(sid, vec![eac3_track()]);
    item.width = 7680;
    item.height = 4320;
    env.cached_item = Some(item);
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-4k", "/library/parts/36013/1/file.mkv", "hevc", "eac3", &env);
    let requests = rx.recv_timeout(Duration::from_secs(15)).unwrap();
    server.join().unwrap();
    assert!(plan.url.contains("/library/parts/36013/"));
    assert!(plan.tsession.is_empty() && plan.contract.ceiling.is_none() && !plan.contract.remux);
    assert!(plan.auto_original.is_none() && !plan.auto_original_watched);
    assert_eq!(plan.direct_play_mode, DirectPlayMode::Forced);
    let decision = requests.iter().find(|r| r.contains("/decision?")).unwrap();
    assert_eq!(query_param(decision, "directPlay"), Some("1"));
    assert_eq!(query_param(decision, "directStream"), Some("0"));
    assert!(
        query_param(decision, "X-Plex-Client-Profile-Extra")
            .is_some_and(|p| p.contains("%2Badd-settings%28DirectPlayStreamSelection%3Dtrue%29")),
        "forced /decision must advertise DirectPlayStreamSelection=true: {decision}"
    );
    assert!(!requests.iter().any(|r| r.contains("start.") || r.starts_with("PUT ")));
    assert_eq!(quality(), Quality::P480, "Force must retain the saved ceiling");
    restore_quality(Quality::Original);
    restore_direct_play_mode(DirectPlayMode::Auto);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn force_server_refusal_or_missing_mde_never_attempts_conversion() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    assert!(plx_net::net::global_init());
    for body in [MDE_TRANSCODE, EMPTY_MC] {
        let (port, rx, server) = plan_pms(2, body);
        let sid = plx_plex::plex::register_for_test("forced-refusal", "127.0.0.1", port, "token", "forced-client");
        let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-4k");
        env.direct_play_mode = DirectPlayMode::Forced;
        env.cached_item = Some(fourk_item(sid, vec![eac3_track()]));
        let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-4k", "/library/parts/36013/1/file.mkv", "hevc", "eac3", &env);
        let requests = rx.recv_timeout(Duration::from_secs(15)).unwrap();
        server.join().unwrap();
        assert!(plan.url.is_empty() && plan.tsession.is_empty());
        assert!(plan.verdict.as_ref().unwrap().text().contains("Force Direct Play is on"));
        assert_eq!(requests.iter().filter(|r| r.contains("/decision?")).count(), 1);
        assert!(!requests.iter().any(|r| r.starts_with("PUT ") || r.contains("start.")));
        plx_plex::plex::reset_servers_for_test();
    }
}

#[test]
#[cfg(feature = "devtriggers")]
fn disabling_direct_play_keeps_codec_preserving_remux() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    assert!(plx_net::net::global_init());
    let (port, rx, server) = plan_pms(3, MDE_TRANSCODE_COPY);
    let sid = plx_plex::plex::register_for_test("disabled-original", "127.0.0.1", port, "token", "disabled-client");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-4k");
    env.direct_play_mode = DirectPlayMode::Disabled;
    env.cached_item = Some(fourk_item(sid, vec![eac3_track()]));
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-4k", "/library/parts/36013/1/file.mkv", "hevc", "eac3", &env);
    let requests = rx.recv_timeout(Duration::from_secs(15)).unwrap();
    server.join().unwrap();
    assert!(plan.contract.remux && plan.url.contains("start.mkv") && !plan.tsession.is_empty());
    assert!(!requests.iter().any(|r| query_param(r, "directPlay") == Some("1")));
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn force_retains_feed_limits_and_session_snapshot_across_retry_and_track_edits() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    ps.direct_play_mode = DirectPlayMode::Forced;
    restore_direct_play_mode(DirectPlayMode::Disabled);
    assert!(forced_direct_play(&ps));
    assert_eq!(current_retry_context(&ps, 123).direct_play_mode, DirectPlayMode::Forced);
    assert!(forced_direct_play(&ps.publication()));
    assert!(audio_track_direct_plays(&ps, "eac3", 8, 0), "Force bypasses device channels");
    assert!(!audio_track_direct_plays(&ps, "dca", 6, 0), "Force admits DTS only with a table DTS row (assumed caps have none)");
    assert!(!audio_track_direct_plays(&ps, "truehd", 8, 0));
    assert!(!audio_track_direct_plays(&ps, "", 0, 0));
    assert!(!video_feed_supported("vp9", plx_data::metadata::DvPresentation::NotDv, &plx_os::devcaps::Caps::assumed()));
    let blocked_dv = plx_data::metadata::Dovi { present: true, profile: 5, bl_compat: 0, ..plx_data::metadata::Dovi::NONE }
        .presentation(false, plx_os::devcaps::dv::DvCapability::Unsupported, true);
    assert!(!video_feed_supported("hevc", blocked_dv, &plx_os::devcaps::Caps::assumed()));
    assert!(!video_feed_supported("av1", plx_data::metadata::DvPresentation::NotDv, &plx_os::devcaps::Caps::assumed()), "Force never feeds AV1 to a set whose table lists no AV1 decoder");
    assert!(hls_abr_control(&ps).is_none());
    assert!(auto_original_watch(&ps).is_none());
    assert!(fallback_auto_to_hls(&mut ps, 1000, 0).is_none());
    assert!(transcode_seek(&mut ps, 0).is_none());
    assert!(recover_auto_to_original(&mut ps, 0).is_none());
    commit_audio_selection(&mut ps, CarriedAudio { sid: 9, ordinal: 0, codec: "truehd".into(), channels: 8, can_normalize_loudness: false, immersive: false, sample_rate: 0, bit_depth: 0, dts_extension: false });
    assert!(play_verdict(&ps).unwrap().contains("Force Direct Play is on"));
    assert_eq!(cur_audio_sid(&ps), 0, "refusing an unsupported track leaves the current selection intact");
    restore_direct_play_mode(DirectPlayMode::Auto);
}

#[test]
fn disabled_mode_refuses_an_original_only_url_without_a_pms_item() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), unregistered_sid(), "");
    env.direct_play_mode = DirectPlayMode::Disabled;
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "", "/movie.mkv", "h264", "aac", &env);
    assert!(plan.url.is_empty());
    assert_eq!(plan.verdict, Some(PlayVerdict::DirectPlayDisabled));
}

/// **Switch to Auto and play** (the failure read-out's fix for Force): a plain retry repeats the
/// failed attempt under Force — the same request, the same refusal — so the fix must resolve the
/// retry under the override, whatever the failed attempt's own snapshot says.
#[test]
fn the_play_automatically_retry_resolves_under_auto_not_the_failed_force() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    ps.direct_play_mode = DirectPlayMode::Forced;
    assert_eq!(retry_context_with(&ps, 123, None).direct_play_mode, DirectPlayMode::Forced,
        "an ordinary retry is the SAME request");
    assert_eq!(retry_context_with(&ps, 123, Some(DirectPlayMode::Auto)).direct_play_mode, DirectPlayMode::Auto);
    assert_eq!(retry_context_with(&ps, 123, Some(DirectPlayMode::Auto)).resume_ns, 123);
}

/// **The recovery door's overrides reach the resolve the retry hands its worker**: on a session whose failed attempt
/// ran under Force, *Play automatically* (through [`begin_recovery`]) builds a resolve under Auto, while *Try again*
/// builds the SAME request, under the failed attempt's own Force. This reads the NEW attempt's mode (`ResolveEnv`),
/// not the live preference cell, which Play automatically has already moved to Auto and so cannot tell the two apart.
#[test]
fn the_recovery_doors_overrides_set_the_mode_the_retry_resolves_under() {
    use crate::player::{FailureKind, FrozenOffers, LiveOffers, PlaybackFailure, Recovery};
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    ps.direct_play_mode = DirectPlayMode::Forced;
    seed_request_for_test(&mut ps, "m1");
    // a transient cause under Force: the row draws both *Try again* and *Play automatically*
    record_failure(&mut ps, PlaybackFailure::for_test(
        FailureKind::MediaSource, DirectPlayMode::Forced, FrozenOffers { can_retry: true, quality_carriable: true }));
    let live = LiveOffers { repair_idle: true, tracks_available: false, versions_available: false };
    let request = ps.request.clone().expect("seeded");
    let resolves_under = |ps: &mut PlaybackSession, recovery: Recovery| {
        let overrides = begin_recovery(ps, live, None, &recovery).expect("the Force failure offers both");
        let retry = retry_context_with(ps, 0, overrides.direct_play);
        request_env(ps, plx_data::stores::metadata::MetadataStore::default().view(), &request, Some(retry)).direct_play_mode
    };
    assert_eq!(resolves_under(&mut ps, Recovery::RetrySame), DirectPlayMode::Forced, "Try again repeats the failed attempt");
    assert_eq!(resolves_under(&mut ps, Recovery::PlayAutomatically), DirectPlayMode::Auto, "Play automatically resolves under Auto");
}

/// Issue #951: an LG B8 refused a 96 kHz AAC Load, and a 96 kHz AAC also reaches the player
/// without the server's `/decision` having seen it: the track menu's mark, a mid-play pick, the
/// displaced pick's legacy reload. They all ask `audio_track_direct_plays`, so each must send
/// that track to the server (converted at the profile's 48 kHz ceiling) instead of reloading it
/// natively; a 48 kHz sibling still reloads natively.
#[test]
fn a_96_khz_aac_is_converted_not_reloaded_natively_by_the_paths_that_skip_the_decision() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let aac = |rate| CarriedAudio {
        sid: 31, ordinal: 2, codec: "aac".into(), channels: 2,
        can_normalize_loudness: false, immersive: false, sample_rate: rate, bit_depth: 0,
        dts_extension: false,
    };

    assert!(audio_track_direct_plays(&ps, "aac", 2, 48_000));
    assert!(!audio_track_direct_plays(&ps, "aac", 2, 96_000));
    // the track menu's "converted by your server" mark
    assert!(!audio_converted_by_server(&ps, "aac", 2, 48_000));
    assert!(!audio_converted_by_server(&ps, "aac", 2, 0), "an unstated rate is not a reason to convert");
    assert!(audio_converted_by_server(&ps, "aac", 2, 96_000));
    // the displaced pick's legacy reload
    ps.cur_audio = Some(aac(48_000));
    assert_eq!(legacy_action(&ps), LegacyAction::Native { ordinal: 2, codec: "aac".into() });
    ps.cur_audio = Some(aac(96_000));
    assert_eq!(legacy_action(&ps), LegacyAction::Retranscode);
    // a mid-play pick: the 48 kHz track is a native reload of its ordinal, the 96 kHz one is not
    crate::player::reset_audio_track(&mut ps);
    assert!(commit_audio_selection(&mut ps, aac(96_000)));
    assert_eq!(desired_audio_idx(&ps), -1, "a 96 kHz AAC must not be staged for a native reload");
    assert!(commit_audio_selection(&mut ps, aac(48_000)));
    assert_eq!(desired_audio_idx(&ps), 2, "a 48 kHz AAC reloads natively");
    // Force Direct Play refuses it, as it refuses a 5.1 FLAC (a 96 kHz stereo one is resampled by the app and plays), rather than failing at the Load
    ps.direct_play_mode = DirectPlayMode::Forced;
    restore_direct_play_mode(DirectPlayMode::Forced);
    assert!(!commit_audio_selection(&mut ps, aac(96_000)));
    assert!(play_verdict(&ps).unwrap().contains("Force Direct Play is on"));
    restore_direct_play_mode(DirectPlayMode::Auto);
    crate::player::reset_route_requests_for_test(&mut ps);
    crate::player::reset_audio_track(&mut ps);
}

/// **A mid-play pick under Force Direct Play accepts a STEREO track the app decodes, and refuses a
/// surround one** (owner, 2026-10-28, #1082: the app never mixes a surround source down by default): the
/// pick goes through the same `audio_direct_plays_with` the planner uses, so a stereo DTS track on a set
/// whose table has no DTS row is staged for a native reload (the app decodes it, nothing is lost) while
/// a DTS 5.1 track is refused as it was before the app decoded anything; with no lossy policy both are
/// refused (`force_retains_feed_limits_and_session_snapshot_across_retry_and_track_edits`).
#[test]
fn a_forced_pick_of_an_app_decodable_track_is_accepted() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let dts = |channels| CarriedAudio {
        sid: 41, ordinal: 3, codec: "dca".into(), channels,
        can_normalize_loudness: false, immersive: false, sample_rate: 48_000, bit_depth: 0,
        dts_extension: false,
    };
    ps.direct_play_mode = DirectPlayMode::Forced;
    restore_direct_play_mode(DirectPlayMode::Forced);
    crate::player::reset_audio_track(&mut ps);
    assert!(!audio_track_direct_plays(&ps, "dca", 2, 48_000), "sanity: no DTS row, no policy");
    assert!(!commit_audio_selection(&mut ps, dts(2)), "with no policy the pick is refused");
    assert!(play_verdict(&ps).is_some());
    ps.play_verdict = None;

    ps.begin_attempt(std::sync::Arc::new(plx_os::devcaps::Caps {
        app_lossy: plx_os::devcaps::AppLossy::Measured,
        ..plx_os::devcaps::Caps::assumed()
    }));
    assert!(audio_track_direct_plays(&ps, "dca", 2, 48_000));
    assert!(!audio_decoded_in_app(&ps, "dca", 6, 48_000), "a surround track is not mixed down under Force");
    assert!(!audio_track_direct_plays(&ps, "dca", 6, 48_000));
    assert!(!audio_converted_by_server(&ps, "dca", 2, 48_000), "Forced converts nothing");
    assert!(!audio_track_direct_plays(&ps, "truehd", 2, 48_000), "an unmeasured row stays refused");
    assert!(!commit_audio_selection(&mut ps, dts(6)), "a DTS 5.1 pick is refused, not decoded to stereo");
    assert!(play_verdict(&ps).is_some());
    ps.play_verdict = None;
    assert!(commit_audio_selection(&mut ps, dts(2)), "the app decodes a stereo one");
    assert!(play_verdict(&ps).is_none(), "{:?}", play_verdict(&ps));
    assert_eq!(desired_audio_idx(&ps), 3, "staged for a native reload of its ordinal");
    restore_direct_play_mode(DirectPlayMode::Auto);
    crate::player::reset_route_requests_for_test(&mut ps);
    crate::player::reset_audio_track(&mut ps);
}

#[test]
#[cfg(feature = "devtriggers")]
fn force_decision_refusal_logs_direct_play_and_general_reasons() {
    const REFUSED_MDE: &[u8] = br#"{"MediaContainer":{"generalDecisionCode":2000,"generalDecisionText":"Neither direct play nor conversion is available.","directPlayDecisionCode":3001,"directPlayDecisionText":"App cannot direct play this item. Direct play audio codec truehd is not supported."}}"#;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    assert!(plx_net::net::global_init());
    let (port, rx, server) = plan_pms(2, REFUSED_MDE);
    let sid = plx_plex::plex::register_for_test("forced-refusal-log", "127.0.0.1", port, "token", "forced-client");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-4k");
    env.direct_play_mode = DirectPlayMode::Forced;
    env.cached_item = Some(fourk_item(sid, vec![eac3_track()]));
    let (plan, logged) = plx_base::eventlog::with_private_log(|| {
        let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-4k", "/library/parts/36013/1/file.mkv", "hevc", "eac3", &env);
        let logged = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        (plan, logged)
    });
    let _requests = rx.recv_timeout(Duration::from_secs(15)).unwrap();
    server.join().unwrap();
    plx_plex::plex::reset_servers_for_test();
    assert_eq!(plan.verdict, Some(PlayVerdict::Forced(ForcedFailure::Unauthorized)));
    assert!(logged.contains("decision: REFUSED general=Some(2000) dp=Some(3001)"), "{logged}");
    assert!(logged.contains("Direct play audio codec truehd is not supported."), "{logged}");
}

#[test]
#[cfg(feature = "devtriggers")]
fn force_decision_http_error_logs_status_and_no_original() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port() as i32;
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut seen = 0usize;
        while seen < 2 && std::time::Instant::now() < deadline {
            match plx_base::testnet::accept(&listener) {
                Ok((mut socket, _)) => {
                    let first = drain_http(&mut socket);
                    if first.contains("/decision?") {
                        write_status(&mut socket, 400);
                    } else {
                        write_json(&mut socket, EMPTY_MC);
                    }
                    seen += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(4));
                }
                Err(error) => panic!("accept: {error}"),
            }
        }
        assert_eq!(seen, 2, "expected 2 requests, saw {seen}");
    });
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    assert!(plx_net::net::global_init());
    let sid = plx_plex::plex::register_for_test("forced-400-log", "127.0.0.1", port, "token", "forced-client");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-4k");
    env.direct_play_mode = DirectPlayMode::Forced;
    env.cached_item = Some(fourk_item(sid, vec![eac3_track()]));
    let (plan, logged) = plx_base::eventlog::with_private_log(|| {
        let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-4k", "/library/parts/36013/1/file.mkv", "hevc", "eac3", &env);
        let logged = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        (plan, logged)
    });
    server.join().unwrap();
    plx_plex::plex::reset_servers_for_test();
    assert_eq!(plan.verdict, Some(PlayVerdict::Forced(ForcedFailure::Unauthorized)));
    assert!(logged.contains("pms: GET /video/:/transcode/universal/decision answered HTTP 400"), "{logged}");
    assert!(logged.contains("decision: forced no/unparseable response -> no Original"), "{logged}");
}

#[test]
fn mde_verdict_logs_direct_play_refusal_on_transcode_part() {
    let mc = serde_json::from_slice::<plx_plex::plex::Envelope>(
        br#"{"MediaContainer":{"generalDecisionCode":1001,"directPlayDecisionCode":3001,"directPlayDecisionText":"Not enough bandwidth for direct play of this item.","Metadata":[{"Media":[{"Part":[{"decision":"transcode","Stream":[{"streamType":1,"decision":"copy"}]}]}]}]}}"#,
    )
    .expect("parse")
    .media_container;
    let (verdict, logged) = plx_base::eventlog::with_private_log(|| {
        let verdict = mde_verdict(&mc, false);
        let logged = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        (verdict, logged)
    });
    let MdeOutcome::Verdict(v) = verdict else { panic!("expected MdeOutcome::Verdict, got something else") };
    assert!(!v.original && !v.video_forbids_copy);
    assert!(logged.contains("decision: part=transcode video=copy general=Some(1001) mde=None -> REMUX"), "{logged}");
    assert!(
        logged.contains("decision: direct play refused dp=Some(3001) \"Not enough bandwidth for direct play of this item.\""),
        "{logged}"
    );
}

#[test]
#[cfg(feature = "devtriggers")]
fn force_decision_admits_dp_ok_when_only_conversion_encoders_are_missing() {
    const DP_OK_NO_ENCODERS: &[u8] = br#"{"MediaContainer":{"generalDecisionCode":2000,"generalDecisionText":"Neither direct play nor conversion is available.","directPlayDecisionCode":1000,"directPlayDecisionText":"Direct play OK.","mdeDecisionCode":3001,"mdeDecisionText":"Not enough bandwidth for direct play of this item.","transcodeDecisionCode":4005,"transcodeDecisionText":"Cannot convert this item. No conversion audio and video encoders could be found in app profile."}}"#;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    assert!(plx_net::net::global_init());
    let (port, rx, server) = plan_pms(2, DP_OK_NO_ENCODERS);
    let sid = plx_plex::plex::register_for_test("forced-dp-ok", "127.0.0.1", port, "token", "forced-client");
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-4k");
    env.direct_play_mode = DirectPlayMode::Forced;
    env.cached_item = Some(fourk_item(sid, vec![eac3_track()]));
    let (plan, logged) = plx_base::eventlog::with_private_log(|| {
        let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-4k", "/library/parts/36013/1/file.mkv", "hevc", "eac3", &env);
        let logged = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        (plan, logged)
    });
    let _requests = rx.recv_timeout(Duration::from_secs(15)).unwrap();
    server.join().unwrap();
    plx_plex::plex::reset_servers_for_test();
    assert_eq!(plan.verdict, None);
    assert!(plan.url.contains("/library/parts/36013/"), "{}", plan.url);
    assert!(plan.tsession.is_empty(), "{}", plan.tsession);
    assert!(
        logged.contains("decision: forced direct play admitted despite general=2000 (dp=1000 mde=Some(3001) transcode=4005)"),
        "{logged}"
    );
    let mc = serde_json::from_slice::<plx_plex::plex::Envelope>(DP_OK_NO_ENCODERS)
        .expect("parse")
        .media_container;
    assert!(matches!(mde_verdict(&mc, false), MdeOutcome::Refused { .. }), "Auto mode must still refuse general=2000");
}

#[test]
fn force_decision_still_refuses_non_1000_dp_or_other_transcode_codes() {
    fn mc(json: &[u8]) -> plx_plex::plex::MediaContainer {
        serde_json::from_slice::<plx_plex::plex::Envelope>(json)
            .expect("parse")
            .media_container
    }
    let admitted = [
        br#"{"MediaContainer":{"generalDecisionCode":2000,"directPlayDecisionCode":1000,"mdeDecisionCode":3001,"transcodeDecisionCode":4005}}"#.as_slice(),
        br#"{"MediaContainer":{"generalDecisionCode":2000,"directPlayDecisionCode":1000,"transcodeDecisionCode":4005}}"#.as_slice(),
    ];
    for body in admitted {
        let MdeOutcome::Verdict(v) = mde_verdict(&mc(body), true) else { panic!("admitted") };
        assert!(v.original && !v.video_forbids_copy);
    }
    let refused = [
        br#"{"MediaContainer":{"generalDecisionCode":2000,"directPlayDecisionCode":3000,"transcodeDecisionCode":4005}}"#.as_slice(),
        br#"{"MediaContainer":{"generalDecisionCode":2000,"directPlayDecisionCode":3001,"transcodeDecisionCode":4005}}"#.as_slice(),
        br#"{"MediaContainer":{"generalDecisionCode":2000,"directPlayDecisionCode":1000,"transcodeDecisionCode":4007}}"#.as_slice(),
        br#"{"MediaContainer":{"generalDecisionCode":2000,"directPlayDecisionCode":1000}}"#.as_slice(),
        br#"{"MediaContainer":{"generalDecisionCode":2007,"directPlayDecisionCode":1000,"transcodeDecisionCode":4005}}"#.as_slice(),
    ];
    for body in refused {
        assert!(matches!(mde_verdict(&mc(body), true), MdeOutcome::Refused { .. }));
    }
}

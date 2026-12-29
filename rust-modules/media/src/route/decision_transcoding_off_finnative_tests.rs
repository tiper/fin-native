//! FinNative: a Jellyfin user's transcoding policy is read by the resolve it governs.
use super::*;

/// What the server says while a play resolves words that play, not the one after it.
#[test]
fn a_play_is_worded_by_what_its_own_resolve_learned() {
    use plx_plex::plex::serverinfo::{store_facts_for_test, Subscription};
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, requests, server) = plan_pms(2, MDE_DIRECTPLAY);
    let sid = plx_plex::plex::register_for_test("learned-late", "127.0.0.1", port, "tok", "cid");
    let learn = |off| store_facts_for_test(sid, Subscription::Yes, "1.43.6", false, off);
    learn(false);
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-4k");
    env.cached_item = Some(fourk_item(sid, vec![]));
    learn(true);
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-4k", "/library/parts/36013/1/file.mkv", "hevc", "ac3", &env);
    requests.recv_timeout(std::time::Duration::from_secs(15)).expect("the resolve's requests");
    server.join().unwrap();
    assert_eq!((env.video_remux_only, plan.video_remux_only), (Some(false), Some(true)));
    plx_plex::plex::reset_servers_for_test();
}

/// A saved rung no server will make plays as Original, not as a transcode that copies.
#[test]
#[cfg(feature = "devtriggers")]
fn a_saved_rung_plays_as_original_where_video_is_only_copied() {
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    let (plan, requests) = cold_audio_resolve("saved-rung", 2, MDE_DIRECTPLAY, vec![], vec![], "ac3", |env, _| env.quality = Quality::P720);
    assert!(plan.url.contains("/library/parts/"), "{requests:?}");
}

/// The one refusal the same request can get past, once the owner allows it, and no rung can.
#[test]
fn a_refusal_the_owner_can_lift_offers_to_try_again() {
    use crate::player::{failure_actions, failure_for_test, FailureAction, LiveOffers};
    let request = PlaybackRequest {
        sid: plx_plex::plex::ServerId::UNSET, rk: "rk-1".into(), part: String::new(), vcodec: String::new(), acodec: String::new(),
        title: String::new(), ctx: String::new(), preview: false, live: None, version: None, show_rk: String::new(), adopted_play_queue: None,
    };
    let live = LiveOffers { repair_idle: false, tracks_available: false, versions_available: false };
    let _g = plx_base::testlock::serial();
    let mut ps = PlaybackSession { request: Some(request), ..PlaybackSession::IDLE };
    let codes = DecisionCodes { general: Some(2000), transcode: Some(4010) };
    let plan = Plan { verdict: Some(PlayVerdict::Server("refused".into(), codes)), part_id: 1, ..Default::default() };
    super::super::test_support::apply_plan(&mut ps, plan, "rk-1");
    assert!(!failure_for_test(&ps).refusal_may_lift(), "Plex answers the same");
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    let failure = failure_for_test(&ps);
    assert_eq!(failure_actions(&failure, live), [FailureAction::TryAgain, FailureAction::Back]);
    reset_player_control_for_test(&ps);
}

/// With only a commentary to stand in for the sound, a cold start burns the subtitle; where the server
/// burns nothing it stays the remux instead of a refused film.
#[test]
#[cfg(feature = "devtriggers")]
fn a_start_burns_nothing_where_video_is_only_copied() {
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    let tracks = vec![cold_track(1, "truehd", "eng", true, ""), cold_track(2, "ac3", "eng", false, "Commentary")];
    let (plan, requests) = cold_audio_resolve("cold-no-burn", 4, MDE_TRANSCODE_COPY, tracks, vec![selected_sub(50, "srt")], "truehd", |env, _| {
        plx_plex::plex::client_for(env.sid).expect("registered").set_link(plx_plex::plex::probe::Location::Local);
    });
    assert!(plan.contract.remux && plan.sub_sid == 0, "{requests:?}");
    assert!(!requests.iter().any(|l| l.contains("subtitles=burn")), "{requests:?}");
}

/// A subtitle the app was drawing that this plan cannot draw is not burned where the server burns nothing:
/// the stream stays a copy and says the subtitle is not shown.
#[test]
#[cfg(feature = "devtriggers")]
fn a_carried_subtitle_is_not_burned_where_video_is_only_copied() {
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    let (plan, requests) = cold_audio_resolve("carried-no-burn", 4, MDE_TRANSCODE_COPY, vec![], vec![selected_sub(50, "srt")], "ac3", |env, _| {
        plx_plex::plex::client_for(env.sid).expect("registered").set_link(plx_plex::plex::probe::Location::Remote);
        (env.sub_sid, env.sub_drawn) = (50, Some(0));
    });
    assert!(plan.contract.remux && !requests.iter().any(|l| l.contains("subtitles=burn")), "{requests:?}");
}

/// The facts row follows the play: a saved rung that no server will make is not promised as a conversion.
#[test]
fn the_preview_does_not_promise_a_rung_where_video_is_only_copied() {
    let mut ps = crate::route::PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    restore_quality(Quality::P720);
    let movie = plx_data::metadata::Detail {
        part: "/library/parts/1/2/file.mkv".into(),
        vcodec: "hevc".into(),
        width: 1920,
        height: 1080,
        audio: vec![plx_data::metadata::Stream { codec: "eac3".into(), ..Default::default() }],
        ..Default::default()
    };
    let preview = || playback_preview_with_capability_for_test(&movie, plx_os::devcaps::dv::DvCapability::Supported);
    assert_eq!(preview(), Some(Preview::Converts), "Plex converts to the rung");
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    assert_eq!(preview(), Some(Preview::DirectPlay));
    restore_quality(Quality::Original);
}

//! FinNative: a Jellyfin user's transcoding policy is read by the resolve it governs.
use super::*;

/// A saved rung no server will make plays as Original, not as a transcode that copies.
#[test]
#[cfg(feature = "devtriggers")]
fn a_saved_rung_plays_as_original_where_video_is_only_copied() {
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    let (plan, requests) = cold_audio_resolve("saved-rung", 2, MDE_DIRECTPLAY, vec![], vec![], "ac3", |env, _| {
        env.quality = Quality::P720;
        assert!(settle_quality(&plx_base::task::OffFrame::for_test(), env, false));
    });
    assert!(plan.url.contains("/library/parts/"), "{requests:?}");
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
    let undecodable = plx_data::metadata::Detail { vcodec: "vc1".into(), ..movie.clone() };
    let preview = |d| playback_preview_with_capability_for_test(d, plx_os::devcaps::dv::DvCapability::Supported);
    assert_eq!((preview(&movie), preview(&undecodable)), (Some(Preview::Converts), Some(Preview::Converts)), "Plex converts both");
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    assert_eq!(preview(&movie), Some(Preview::DirectPlay));
    assert_eq!(preview(&undecodable), None, "refused, so nothing is promised");
    restore_quality(Quality::Original);
}

/// The quality a play started at is its own until the viewer picks another: a policy lifted meanwhile
/// brings back no bitrate cap, so a track pick keeps the remux and its subtitle.
#[test]
fn a_dropped_rung_stays_dropped_for_the_play() {
    let _g = plx_base::testlock::serial();
    restore_quality(Quality::P720);
    let mut ps = PlaybackSession::IDLE;
    assert!(!enhancement_quality(&ps), "Plex caps at the rung");
    super::super::test_support::apply_plan(&mut ps, Plan { rung_dropped: true, ..Default::default() }, "rk-1");
    assert!(!plx_plex::plex::video_only_copied(), "lifted since");
    assert!(enhancement_quality(&ps) && enhancement_quality(&ps.publication()));
    assert_eq!(facts(&ps).quality, Quality::Original);
    use crate::player::report::AttemptOrigin;
    let keeps = |origin, reconfigures| keeps_dropped_rung(&ps, origin, reconfigures);
    assert!(keeps(AttemptOrigin::ViewerReconfigure, true) && keeps(AttemptOrigin::Resume, false));
    assert!(!keeps(AttemptOrigin::ViewerReconfigure, false), "a track or version picked on the failure screen");
    assert!(!keeps(AttemptOrigin::UserRetry, false) && !keeps(AttemptOrigin::Fresh, false));
    ps.rung_dropped = false;
    assert_eq!(play_quality(&ps, quality()), Quality::P720);
    restore_quality(Quality::Original);
    reset_player_control_for_test(&ps);
}

/// Only a rung a server might make is asked about, and only a play the server could convert.
#[test]
fn a_play_settles_its_quality_once() {
    let ps = PlaybackSession::IDLE;
    let _g = plx_base::testlock::serial();
    let off = plx_base::task::OffFrame::for_test();
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), plx_plex::plex::ServerId::UNSET, "rk-1");
    let mut settled = |quality, mode, stays_dropped| {
        (env.quality, env.direct_play_mode) = (quality, mode);
        (settle_quality(&off, &mut env, stays_dropped), env.quality)
    };
    assert_eq!(settled(Quality::P720, DirectPlayMode::Auto, false), (false, Quality::P720), "Plex makes the rung");
    assert_eq!(settled(Quality::P720, DirectPlayMode::Auto, true), (true, Quality::Original), "the same play goes on");
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    assert_eq!(settled(Quality::P720, DirectPlayMode::Auto, false), (true, Quality::Original));
    assert_eq!(settled(Quality::Auto, DirectPlayMode::Auto, false), (false, Quality::Auto));
    assert_eq!(settled(Quality::P720, DirectPlayMode::Forced, false), (false, Quality::P720));
}

/// A rung picked while the film plays as Original is saved, and the film plays on as it is: no reload,
/// and a later subtitle or audio pick still keeps the remux.
#[test]
fn a_rung_picked_during_the_play_leaves_it_original() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    restore_quality(Quality::Original);
    ps.cur_rk = "rk-1".into();
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    assert!(set_quality(&mut ps, Quality::P720));
    assert_eq!((quality(), play_quality(&ps, quality())), (Quality::P720, Quality::Original));
    assert!(enhancement_quality(&ps) && ps.cur_contract.ceiling.is_none());
    assert!(PLAYER_CONTROL.lock().unwrap().pending_user.is_none(), "nothing to rebuild");
    assert!(set_quality(&mut ps, Quality::Auto));
    assert_eq!(play_quality(&ps, quality()), Quality::Auto);
    restore_quality(Quality::Original);
    reset_player_control_for_test(&ps);
}

/// The one server refusal that offers *Try again*, since the owner may have lifted it, and no rung.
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
    let codes = DecisionCodes { general: Some(2000), transcode: None };
    let refused = Plan { verdict: Some(PlayVerdict::Server("refused".into(), codes)), part_id: 1, ..Default::default() };
    super::super::test_support::apply_plan(&mut ps, refused, "rk-1");
    assert!(!failure_for_test(&ps).refusal_may_lift(), "Plex answers the same");
    let _copied = plx_plex::plex::VideoOnlyCopied::new();
    assert_eq!(failure_actions(&failure_for_test(&ps), live), [FailureAction::TryAgain, FailureAction::Back]);
    reset_player_control_for_test(&ps);
}

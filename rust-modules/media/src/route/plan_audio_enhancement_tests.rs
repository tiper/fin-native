//! Issue #266 PR 2: the Plex Pass audio enhancement's OFFERING and RESOLVE — who gets it
//! (`enhancements_offered`), what `build_stream` sends for it, and what it does when the server
//! says no. Every playback here runs against a loopback PMS (`enhancement_pms`) and grades the
//! wire it saw, because the invariants are wire facts: the params ride the transcode leg only
//! (I3), the payload codec comes from the decision (I4), and without Plex Pass nothing changes.
//!
//! "Enhanced" below means: a remux whose `start.mkv` carries `normalizeLoudness=1`, a Load payload
//! audio codec of `ac3`, and `cur_enhancement == Applied` once installed.

use super::*;
#[allow(unused_imports)]
use super::test_support::*;
use super::test_support::apply_plan;
use plx_plex::plex::serverinfo::Subscription;

const PREF: plx_plex::plex::AudioEnhancements = plx_plex::plex::AudioEnhancements {
    boost_dialog: false,
    normalize_loudness: true,
};

fn track(id: i64, codec: &str, channels: i64, capable: bool) -> plx_data::metadata::Stream {
    plx_data::metadata::Stream {
        id,
        index: id,
        lang_code: "eng".into(),
        codec: codec.into(),
        channels,
        default: true,
        selected: true,
        can_normalize_loudness: capable,
        ..Default::default()
    }
}

/// One resolve against a fresh loopback PMS. `setup` edits the env (it starts as a Plex Pass,
/// opted-in, Local, Original playback of `item`) and may re-link the client.
struct Resolve {
    plan: Plan,
    requests: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn resolve(
    ps: &mut PlaybackSession,
    mde: &'static [u8],
    mode: EnhMode,
    media_bytes: usize,
    part: &str,
    acodec: &str,
    item: impl FnOnce(ServerId) -> plx_data::metadata::PlayingItem,
    setup: impl FnOnce(&mut ResolveEnv, &plx_plex::plex::Client),
) -> Resolve {
    resolve_with_parts(ps, mde, mode, media_bytes, PartAnswer::Serve, part, acodec, item, setup)
}

/// [`resolve`] with the raw Part's answer chosen (`PartAnswer`), for the cases where what the
/// server does to Auto's Part preflight is the point.
#[allow(clippy::too_many_arguments)]
fn resolve_with_parts(
    ps: &mut PlaybackSession,
    mde: &'static [u8],
    mode: EnhMode,
    media_bytes: usize,
    parts: PartAnswer,
    part: &str,
    acodec: &str,
    item: impl FnOnce(ServerId) -> plx_data::metadata::PlayingItem,
    setup: impl FnOnce(&mut ResolveEnv, &plx_plex::plex::Client),
) -> Resolve {
    assert!(plx_net::net::global_init() && crate::curlio::available());
    let (port, done, server) = enhancement_pms_parts(mde, mode, media_bytes, parts);
    let sid = plx_plex::plex::register_for_test("enh-pms", "127.0.0.1", port, "token", "enh-client");
    let client = plx_plex::plex::client_for(sid).unwrap();
    client.set_link(plx_plex::plex::probe::Location::Local);
    let mut env = ResolveEnv::snapshot(ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-enh");
    env.quality = Quality::Original;
    env.pass = Subscription::Yes;
    env.audio_enhancements = PREF;
    env.cached_item = Some(item(sid));
    setup(&mut env, client);
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-enh", part, "hevc", acodec, &env);
    done.send(()).unwrap();
    let requests = server.join().unwrap();
    Resolve { plan, requests }
}

const MKV: &str = "/library/parts/960001/1/file.mkv";

fn ac3_item(sid: ServerId) -> plx_data::metadata::PlayingItem {
    fourk_item(sid, vec![track(1, "ac3", 2, true)])
}

fn any_param(requests: &[String]) -> bool {
    requests.iter().any(|r| r.contains("boostDialog") || r.contains("normalizeLoudness"))
}

fn mde_lines(requests: &[String]) -> Vec<&String> {
    requests.iter().filter(|r| r.contains("/decision?") && r.contains("hasMDE=1")).collect()
}

fn transcode_decisions(requests: &[String]) -> Vec<&String> {
    requests.iter().filter(|r| r.contains("/decision?") && !r.contains("hasMDE=1")).collect()
}

/// The plain direct play, with nothing enhancement-shaped anywhere on the wire.
#[track_caller]
fn assert_direct_no_params(r: &Resolve) {
    assert!(r.plan.url.contains("/library/parts/"), "direct play expected: {}", r.plan.url);
    assert!(!r.plan.url.contains("start.mkv"), "{}", r.plan.url);
    assert!(r.plan.tsession.is_empty());
    assert!(!any_param(&r.requests), "no request may carry a param: {:?}", r.requests);
    assert_eq!(r.plan.contract.audio, plx_plex::plex::AudioEnhancements::NONE);
    assert_eq!(r.plan.enhancement, EnhancementOutcome::Off);
}

#[track_caller]
fn assert_enhanced(r: &Resolve) {
    assert!(r.plan.contract.remux, "an enhanced route is a remux");
    assert_eq!(r.plan.contract.audio, PREF);
    assert!(r.plan.url.contains("start.mkv"), "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "normalizeLoudness"), Some("1"), "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "boostDialog"), None, "only the chosen param rides");
    assert_eq!(r.plan.acodec, "ac3");
    for mde in mde_lines(&r.requests) {
        assert!(!mde.contains("boostDialog") && !mde.contains("normalizeLoudness"), "I3: {mde}");
    }
}

#[test]
#[cfg(feature = "devtriggers")]
fn pass_capable_ac3_local_original_is_enhanced_remux() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, _| {
        // Production's capture, not the test default: the snapshot reads serverinfo for `sid`.
        plx_plex::plex::serverinfo::store_for_test(env.sid, Subscription::Yes, "1.43.4");
        env.pass = Subscription::Unknown;
        env.pass = ResolveEnv::snapshot(&PlaybackSession::IDLE, plx_data::stores::metadata::MetadataStore::default().view(), env.sid, "rk-enh").pass;
    });
    assert_enhanced(&r);
    let mde = mde_lines(&r.requests);
    let enhanced = transcode_decisions(&r.requests);
    assert_eq!(mde.len(), 1, "{:?}", r.requests);
    assert_eq!(enhanced.len(), 1, "{:?}", r.requests);
    assert_eq!(
        query_param(mde[0], "X-Plex-Session-Identifier"),
        query_param(enhanced[0], "X-Plex-Session-Identifier"),
        "the enhanced decision reuses the MDE's session (M5)",
    );
    assert_eq!(query_param(enhanced[0], "normalizeLoudness"), Some("1"));
    assert_eq!(r.plan.enhancement, EnhancementOutcome::Applied);
    apply_plan(&mut ps, r.plan, "rk-enh");
    assert_eq!(ps.cur_enhancement, EnhancementOutcome::Applied);
    assert_eq!(ps.cur_contract.audio, PREF);
    plx_plex::plex::reset_servers_for_test();
}

/// The enhanced remux COPIES the source's video stream, so the plan must carry the file's own rate
/// (23.976 in `fourk_item`) for the Load to declare: a 4K H.264 24p stream declared at the 60 an
/// unknown rate keeps is presented at ~13 fps on webOS 4. The re-encoding burn below it claims none.
#[test]
#[cfg(feature = "devtriggers")]
fn enhanced_remux_plan_carries_the_source_rate_and_a_burn_does_not() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |_, _| {});
    assert_enhanced(&r);
    assert_eq!(r.plan.fps, 23.976, "a video copy keeps the source's rate");
    assert_eq!(r.plan.src_fps, 23.976);
    plx_plex::plex::reset_servers_for_test();

    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        |sid| fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(9, "srt")]),
        |_, _| {});
    assert!(!r.plan.contract.remux, "a burn is a real re-encode");
    assert_eq!(r.plan.fps, 0.0, "a re-encode owns its rate");
    assert_eq!(r.plan.src_fps, 23.976, "the file's rate is still the file's");
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn no_pass_is_direct_no_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, _| {
        env.pass = Subscription::No;
    });
    assert_direct_no_params(&r);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn unknown_subscription_is_direct_no_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, _| {
        env.pass = Subscription::Unknown;
    });
    assert_direct_no_params(&r);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn incapable_track_is_direct_no_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        |sid| fourk_item(sid, vec![track(1, "ac3", 2, false)]), |_, _| {});
    assert_direct_no_params(&r);
    plx_plex::plex::reset_servers_for_test();
}

/// No fetched track list: the plan names the server default (no id), whose facts are unknown —
/// and unknown fails closed.
#[test]
#[cfg(feature = "devtriggers")]
fn server_default_audio_none_is_direct_no_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        |sid| fourk_item(sid, Vec::new()), |_, _| {});
    assert_direct_no_params(&r);
    assert_eq!(r.plan.audio, None);
    assert!(r.plan.auto_original.as_ref().is_some_and(|c| c.audio.is_none()));
    plx_plex::plex::reset_servers_for_test();
}

/// No fetched track list, but a transcode still NAMES an id (a retry's / the session's earlier
/// pick, sent as `audioStreamID`): the plan keeps that id as [`CarriedAudio::named`] — so the
/// session's timeline goes on reporting it, as before #266 — while every fact stays unknown. (A
/// direct play with no list names no id at all, as before.)
#[test]
#[cfg(feature = "devtriggers")]
fn named_unfetched_audio_keeps_its_id_and_fails_closed() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_TRANSCODE_VIDEO, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        |sid| fourk_item(sid, Vec::new()), |env, _| env.audio_sid = 42);
    assert!(r.plan.url.contains("/transcode/"), "a video transcode expected: {}", r.plan.url);
    assert!(!any_param(&r.requests), "nothing is offered for an unread track: {:?}", r.requests);
    let audio = r.plan.audio.clone().expect("the named id survives");
    assert_eq!(audio.sid, 42);
    assert!(audio.codec.is_empty() && !audio.can_normalize_loudness && !audio.immersive);
    apply_plan(&mut ps, r.plan, "rk-enh");
    assert_eq!(cur_audio_sid(&ps), 42);
    plx_plex::plex::reset_servers_for_test();
}

/// A declared Dolby Vision source whose base layer IS self-displayable (P7/P8) gets the
/// enhancement too, and the remux keeps the declaration: the server copies the video, so the
/// elementary stream still carries the DOVI configuration record the Load payload describes.
/// (Measured on the dev PMS, `docs/pms-api.md` M9: the copied output keeps the DOVI record; a
/// Jellyfin DirectStream, `-codec:v copy`, showed the same.)
#[test]
#[cfg(feature = "devtriggers")]
fn dv_declared_p8_usable_base_is_enhanced_remux_that_keeps_dv() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        |sid| {
            let mut item = ac3_item(sid);
            item.dovi = p8();
            item
        },
        |env, _| env.dv_capability = plx_os::devcaps::dv::DvCapability::Supported);
    let direct = r.plan.auto_original.as_ref().map(|c| c.dv_decision);
    assert!(
        direct.is_some_and(|d| d.presentation.declared().is_some()),
        "precondition: the P8 direct play would have declared DolbyHdrInfo",
    );
    assert_enhanced(&r);
    assert_eq!(r.plan.dovi, p8(), "the copied video keeps its raw record");
    assert_eq!(
        Some(r.plan.dv_decision),
        direct,
        "the remux declares what the direct play would have: the video is copied, not re-encoded",
    );
    plx_plex::plex::reset_servers_for_test();
}

/// I7's other half, at the predicate: a base whose DV base layer is not self-displayable is a
/// plain reason (Disabled, never Hidden — Plex Pass is Yes here), whatever else holds (end to end
/// such a file is refused Original before a candidate exists, so the predicate is where the rule
/// can be seen on its own).
#[test]
fn dv_unusable_base_is_disabled_not_offered() {
    let carried = CarriedAudio::from_stream(&track(1, "ac3", 2, true), 0);
    let mut base = test_original_candidate(None);
    base.audio = Some(carried.clone());
    let facts = |b| EnhancementFacts { pass: Subscription::Yes, base: Some(b), carried: Some(&carried), subtitle_effect: SubtitleEffect::None, refused: false, quality: Quality::Original, declined: None };
    assert!(enhancements_offered(&facts(&base), RouteFamily::Direct), "control: the clean base is offered");
    let mut unusable = base.clone();
    unusable.dovi = p5();
    assert!(unusable.dovi.base_layer_unusable());
    assert!(!enhancements_offered(&facts(&unusable), RouteFamily::Direct));
    assert_eq!(
        enhancement_availability(&facts(&unusable), RouteFamily::Direct),
        EnhancementAvailability::Disabled(DisabledReason::DolbyVisionUnusable),
    );
    assert_eq!(desired_audio(PREF, enhancements_offered(&facts(&unusable), RouteFamily::Direct)), plx_plex::plex::AudioEnhancements::NONE);
}

/// M7 / owner decision: an embedded subtitle keeps playing by BURNING it in — the audio
/// enhancement forces a real re-encode instead of the ordinary uncapped remux.
#[test]
#[cfg(feature = "devtriggers")]
fn embedded_default_subtitle_with_enhancement_is_burned() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        |sid| fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(9, "srt")]),
        |_, _| {});
    // `sub_render_ordinal` is only ever filled by `fill_direct_plan` — a burn never calls it, by
    // construction (it is not a direct play) — so the subtitle's identity is proven below instead,
    // on the wire: `subtitleStreamID=9&subtitles=burn` is the only evidence a burn CAN carry.
    assert!(r.plan.url.contains("start.mkv"), "a burn is never a direct play: {}", r.plan.url);
    assert!(!r.plan.contract.remux, "a burn is a real re-encode, not a codec-preserving copy");
    assert_eq!(r.plan.contract.audio, PREF);
    assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("9"), "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
    assert_eq!(r.plan.enhancement, EnhancementOutcome::Applied);
    plx_plex::plex::reset_servers_for_test();
}

/// The cold-start twin of item 3's fix: the LIVE reconcile path (`install_retranscode_outcome`)
/// prints `enhancement: applied boost=.. loudness=..` to the event log the harness greps, and so
/// does the COLD START branch above — `plan.enhancement = classify_outcome(..)` in `route::plan`,
/// reached with no live pick at all when the item already carries a server-selected embedded
/// subtitle — so a case that boots straight into a Burn has a line to key on. Grade the same
/// scenario as `embedded_default_subtitle_with_enhancement_is_burned` above, but on the event log
/// rather than `r.plan`, the way `tests/run.py::op_audio_enhancement_burn` actually reads it.
#[test]
#[cfg(feature = "devtriggers")]
fn embedded_default_subtitle_with_enhancement_logs_applied_on_cold_start() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    // A PRIVATE log: the shared one is a single machine-wide file every other test binary (and any
    // other `make check` beside this one) appends to and the simulator truncates, so slicing "what it
    // gained" off it by offset can read another run's lines or panic on a file that shrank. The
    // resolve logs on this thread (`eventlog::with_private_log`).
    let (r, appended) = plx_base::eventlog::with_private_log(|| {
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
            |sid| fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(9, "srt")]),
            |_, _| {});
        (r, std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default())
    });
    assert_eq!(r.plan.enhancement, EnhancementOutcome::Applied, "precondition: cold start is a Burn");
    assert!(
        appended.contains("enhancement: applied boost=0 loudness=1"),
        "no `enhancement: applied` line from the cold-start branch :: {appended:?}"
    );
    plx_plex::plex::reset_servers_for_test();
}

/// A subtitle the client renders itself (an external sidecar) is UNAFFECTED by the enhancement:
/// the route still becomes the ordinary enhanced remux, and the sidecar restore is independent of
/// it (`player::sidecar`, not the transcoded stream).
#[test]
#[cfg(feature = "devtriggers")]
fn server_selected_external_srt_is_enhanced_remux_sidecar_unaffected() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let external = plx_data::metadata::Stream {
        id: 77,
        codec: "srt".into(),
        key: "/library/streams/77".into(),
        external: true,
        selected: true,
        ..Default::default()
    };
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        move |sid| fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![external]),
        |_, _| {});
    assert_enhanced(&r);
    // PMS discards a DOWNLOADED subtitle the moment the part's selection moves off it, so the app
    // that draws the sidecar itself must leave the selection on it: a PUT of 0 here is the bug that
    // made a freshly searched subtitle 404 at the next playback start (docs/pms-api.md, 2026-10-06).
    assert_eq!(selection_subtitles(&r.requests), vec!["77"], "{:?}", r.requests);
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("none"), "the wire says the app draws it: {}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), None, "{}", r.plan.url);
    assert_eq!(r.plan.sub_sid, 77, "the sidecar stays the session's subtitle");
    plx_plex::plex::reset_servers_for_test();
}

/// The `subtitleStreamID` of every selection PUT, in order.
fn selection_subtitles(requests: &[String]) -> Vec<&str> {
    requests
        .iter()
        .filter(|l| l.starts_with("PUT /library/parts/"))
        .filter_map(|l| query_param(l, "subtitleStreamID"))
        .collect()
}

/// The viewer's own Off is the one case that still sends 0 (and nothing is drawn).
#[test]
#[cfg(feature = "devtriggers")]
fn viewer_off_over_an_enhanced_remux_still_puts_zero() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let external = plx_data::metadata::Stream {
        id: 77,
        codec: "srt".into(),
        key: "/library/streams/77".into(),
        external: true,
        selected: true,
        ..Default::default()
    };
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        move |sid| fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![external]),
        |env, _| env.subtitle_override = Some(0));
    assert_enhanced(&r);
    assert_eq!(selection_subtitles(&r.requests), vec!["0"], "{:?}", r.requests);
}

/// A film with one embedded English subtitle (id 5, unselected) and the subtitle the viewer
/// downloaded mid-playback (id 77, an external SRT the server has SELECTED). The language pick
/// would choose the embedded track, so any selection PUT naming it is the app overriding the server.
fn embedded_english_and_selected_download(sid: ServerId) -> plx_data::metadata::PlayingItem {
    let embedded = plx_data::metadata::Stream { selected: false, ..selected_sub(5, "srt") };
    let download = plx_data::metadata::Stream {
        id: 77,
        index: 0,
        lang_code: "eng".into(),
        codec: "srt".into(),
        key: "/library/streams/77".into(),
        external: true,
        selected: true,
        ..Default::default()
    };
    fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![embedded, download])
}

/// **Regression (2026-10-06, second sequence):** a start whose server selection is a downloaded
/// sidecar must keep it on the remux — never PUT the embedded track the language pick would take.
#[test]
#[cfg(feature = "devtriggers")]
fn remux_start_keeps_the_servers_selected_download_over_an_embedded_language_match() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        embedded_english_and_selected_download, |_, _| {});
    assert_enhanced(&r);
    assert_eq!(selection_subtitles(&r.requests), vec!["77"], "{:?}", r.requests);
    assert_eq!(r.plan.sub_sid, 77);
    assert_eq!(r.plan.sub_render_ordinal, None, "a sidecar has no side-reader target");
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("none"), "{}", r.plan.url);
    plx_plex::plex::reset_servers_for_test();
}

/// Direct play never PUTs a subtitle selection at all, and the landing restores the sidecar.
#[test]
#[cfg(feature = "devtriggers")]
fn direct_play_start_leaves_the_servers_selected_download_alone() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        embedded_english_and_selected_download, |env, _| env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE);
    assert!(r.plan.url.contains("/library/parts/"), "direct play expected: {}", r.plan.url);
    assert!(selection_subtitles(&r.requests).is_empty(), "{:?}", r.requests);
    assert_eq!(r.plan.sub_render_ordinal, None, "the embedded track is not drawn");
    plx_plex::plex::reset_servers_for_test();
}

/// The viewer's own pick for this play (the detail page's track row) still wins over the server.
#[test]
#[cfg(feature = "devtriggers")]
fn a_viewer_pick_made_before_play_still_wins_over_the_servers_selection() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        embedded_english_and_selected_download, |env, _| env.subtitle_override = Some(5));
    // (over this 48 Mbit/s Part the embedded track is burned, M7; only the selection is graded)
    assert_eq!(selection_subtitles(&r.requests), vec!["5"], "{:?}", r.requests);
}

/// A capped re-encode cannot leave the app to draw the sidecar, and a selection moved to 0 would
/// make PMS discard the download: it stays selected and the encoder burns it.
#[test]
#[cfg(feature = "devtriggers")]
fn capped_reencode_start_keeps_the_servers_selected_download_selected() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_TRANSCODE, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        embedded_english_and_selected_download,
        |env, _| { env.quality = Quality::P720; env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE; });
    assert!(!r.plan.contract.remux, "a re-encode: {}", r.plan.url);
    assert_eq!(selection_subtitles(&r.requests), vec!["77"], "{:?}", r.requests);
    assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("77"), "{}", r.plan.url);
    assert_eq!(r.plan.sub_sid, 77);
    plx_plex::plex::reset_servers_for_test();
}

/// A film whose own audio the TV cannot decode (TrueHD), with a second, decodable track beside
/// it (what the stand-in rule used to reach for) and an embedded subtitle that is selected.
fn truehd_with_ac3_sibling_and_embedded_sub(sid: ServerId, kbps: i64) -> plx_data::metadata::PlayingItem {
    let truehd = track(1, "truehd", 8, true);
    let mut sibling = track(2, "ac3", 2, true);
    sibling.default = false;
    sibling.selected = false;
    sibling.lang_code = "fra".into();
    let mut item = fourk_item_with_subs(sid, vec![truehd, sibling], vec![selected_sub(9, "srt")]);
    item.bitrate = kbps;
    item
}

/// **Cold start, a subtitle the app draws beside the remux.** On a local link with a known, moderate
/// Part bitrate the viewer keeps the audio track they asked for (no direct-playing stand-in chosen
/// for the subtitle's sake), the route is the remux, nothing is burned, and the wire tells the
/// server to carry it: `subtitleStreamID=<id>&subtitles=embedded`. The enhancement is offered on that remux.
#[test]
#[cfg(feature = "devtriggers")]
fn cold_start_keeps_intended_audio_and_draws_the_subtitle() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
        |sid| truehd_with_ac3_sibling_and_embedded_sub(sid, 7_400),
        |_, _| {});
    assert!(r.plan.url.contains("start.mkv"), "the intended TrueHD is converted by the server: {}", r.plan.url);
    assert!(r.plan.contract.remux, "a copy of the video, not a burn");
    assert_eq!(r.plan.audio.as_ref().map(|a| a.sid), Some(1), "the track asked for, not the stand-in");
    assert_eq!(r.plan.sub_sid, 9, "the subtitle stays the selection");
    assert_eq!(r.plan.sub_render_ordinal, Some(0), "and the app is told which track to draw");
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("embedded"), "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("9"), "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "normalizeLoudness"), Some("1"), "the enhancement is offered: {}", r.plan.url);
    for d in transcode_decisions(&r.requests) {
        assert!(!d.contains("subtitles=burn"), "{d}");
    }
    assert_eq!(selection_subtitles(&r.requests), vec!["9"], "an admitted embedded track stays the selection: {:?}", r.requests);
    assert_eq!(r.plan.asked_carried_ordinal, Some(0));
    plx_plex::plex::reset_servers_for_test();
}

/// The same start with its selection PUT refused: PMS would carry whatever it still holds, so the remux
/// is asked for without a track and the side reader draws the right one from the Part.
#[test]
#[cfg(feature = "devtriggers")]
fn cold_start_whose_selection_put_failed_asks_for_no_carried_track() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve_with_parts(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, PartAnswer::RefuseSelection, MKV, "truehd",
        |sid| truehd_with_ac3_sibling_and_embedded_sub(sid, 7_400),
        |_, _| {});
    assert!(r.plan.contract.remux, "{}", r.plan.url);
    assert_eq!(r.plan.sub_render_ordinal, Some(0), "the app still draws the track");
    assert_eq!(r.plan.asked_carried_ordinal, None, "and the open is told of no carried one");
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("none"), "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), None, "{}", r.plan.url);
    assert_eq!(selection_subtitles(&r.requests), vec!["9"], "fixture: the PUT was sent: {:?}", r.requests);
    plx_plex::plex::reset_servers_for_test();
}

/// The same film over the bound (or unmeasured) is today's behaviour: the stand-in direct-plays and
/// the app draws the subtitle on it.
/// The cold re-resolve re-asks the admission the live route asked: an embedded track the app was
/// drawing (`sub_drawn >= 0`) stays drawn only where THIS plan's link and Part still admit the
/// reader, so the wire and the landed presenter cannot disagree. A sidecar needs none of it.
#[test]
#[cfg(feature = "devtriggers")]
fn cold_reresolve_of_a_drawn_embedded_track_burns_where_the_reader_is_not_admitted() {
    for (drawn, kbps, link, burns) in [
        (Some(0), 40_000, plx_plex::plex::probe::Location::Local, true),
        (Some(0), 0, plx_plex::plex::probe::Location::Local, true),
        (Some(0), 7_400, plx_plex::plex::probe::Location::Remote, true),
        (Some(-1), 40_000, plx_plex::plex::probe::Location::Local, false),
    ] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| {
                let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                item.bitrate = kbps;
                item
            },
            |env, client| {
                client.set_link(link);
                env.sub_sid = 77;
                env.sub_drawn = drawn;
            });
        let wire = query_param(&r.plan.url, "subtitles");
        if burns {
            assert_ne!(wire, Some("none"), "{drawn:?} {kbps} {link:?}: the server burns: {}", r.plan.url);
            assert_eq!(r.plan.sub_render_ordinal, None, "{drawn:?} {kbps} {link:?}");
        } else {
            assert_eq!(wire, Some("none"), "{drawn:?} {kbps} {link:?}: {}", r.plan.url);
        }
        plx_plex::plex::reset_servers_for_test();
    }
}

/// The typed effect the resolve asks for a Part's throughput: a test names the rate instead of
/// opening a socket, exactly as `docs/sans-io.md` asks.
struct FixedLink(Option<i64>);

impl crate::route::PartProbe for FixedLink {
    fn measure_kbps(&self, _url: &str) -> Option<i64> {
        self.0
    }
}

/// **The cold start prices the reader's duplicate read against the MEASURED link, not the Part's
/// size**, and the landing carries the rate so a subtitle picked after the start costs no probe of
/// its own. The same 40 Mbit/s Part the unmeasured fallback refuses is drawn over a measured
/// 200 Mbit/s link, and burned over a measured 50 Mbit/s one.
#[test]
#[cfg(feature = "devtriggers")]
fn a_measured_link_decides_the_embedded_track_over_a_remux() {
    for (armed, draws) in [(Some(200_000), true), (Some(50_000), false), (None, false)] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| {
                let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                item.bitrate = 40_000; // over the unmeasured 30 Mbit/s ceiling
                item
            },
            |env, client| {
                client.set_link(plx_plex::plex::probe::Location::Local);
                env.sub_sid = 77;
                env.subtitle_override = Some(77);
                env.sub_drawn = Some(0);
                env.side_link_port = armed.map(|kbps| {
                    crate::route::SideLinkPort::new(std::sync::Arc::new(FixedLink(Some(kbps))))
                });
            });
        assert_eq!(r.plan.contract.remux, draws, "{armed:?}: {}", r.plan.url);
        assert_eq!(r.plan.sub_sid, 77, "{armed:?}: carried subtitle must stay selected");
        assert_eq!(r.plan.side_link_kbps, armed, "{armed:?}: the plan carries what was measured");
        assert_eq!(
            query_param(&r.plan.url, "subtitles"),
            Some(if draws { "embedded" } else { "burn" }),
            "{armed:?}: {}",
            r.plan.url
        );
        assert_eq!(r.plan.sub_render_ordinal.is_some(), draws, "{armed:?}");
        apply_plan(&mut ps, r.plan, "rk-enh");
        assert_eq!(
            crate::route::side_link_kbps(&ps),
            armed,
            "the landing installs the measurement on the session"
        );
        plx_plex::plex::reset_servers_for_test();
    }
}

/// A link probe that records how many times the route asked it for a measurement.
struct CountingLink {
    answer: Option<i64>,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl CountingLink {
    fn new(answer: Option<i64>) -> (crate::route::SideLinkPort, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let port = crate::route::SideLinkPort::new(std::sync::Arc::new(Self {
            answer,
            calls: calls.clone(),
        }));
        (port, calls)
    }
}

impl crate::route::PartProbe for CountingLink {
    fn measure_kbps(&self, _url: &str) -> Option<i64> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.answer
    }
}

/// **Regression (#1615 follow-up 1):** re-resolving with a carried embedded subtitle (`sub_drawn >= 0`)
/// whose new link measurement (or declared DV) rejects the side reader must classify as `Embedded`
/// before enhancement route selection, forcing a burn with `env.sub_sid` rather than taking a copy
/// remux that drops `plan.sub_sid` to 0. A carried sidecar (`sub_drawn < 0`) stays drawn over remux.
#[test]
#[cfg(feature = "devtriggers")]
fn carried_embedded_subtitle_rejected_by_slow_link_burns_instead_of_dropping() {
    // Slow measured link rejects the carried embedded subtitle -> burns id 77.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| {
                let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                item.bitrate = 40_000;
                item
            },
            |env, client| {
                client.set_link(plx_plex::plex::probe::Location::Local);
                env.sub_sid = 77;
                env.sub_drawn = Some(0);
                env.side_link_port = Some(crate::route::SideLinkPort::new(
                    std::sync::Arc::new(FixedLink(Some(50_000))),
                ));
            });
        assert!(!r.plan.contract.remux, "rejected carried embedded track must force burn: {}", r.plan.url);
        assert_eq!(r.plan.sub_sid, 77, "carried subtitle must not be dropped to 0");
        assert_eq!(r.plan.sub_render_ordinal, None);
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
        assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("77"), "{}", r.plan.url);
        plx_plex::plex::reset_servers_for_test();
    }
    // Declared DV source refuses embedded side-reader drawing -> burns id 77 even on a fast link.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| {
                let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                item.bitrate = 7_400;
                item.dovi = p8();
                item
            },
            |env, client| {
                client.set_link(plx_plex::plex::probe::Location::Local);
                env.dv_capability = plx_os::devcaps::dv::DvCapability::Supported;
                env.sub_sid = 77;
                env.sub_drawn = Some(0);
                env.side_link_port = Some(crate::route::SideLinkPort::new(
                    std::sync::Arc::new(FixedLink(Some(200_000))),
                ));
            });
        assert!(!r.plan.contract.remux, "DV declared refuses embedded side reader: {}", r.plan.url);
        assert_eq!(r.plan.sub_sid, 77);
        assert_eq!(r.plan.sub_render_ordinal, None);
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
        assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("77"), "{}", r.plan.url);
        plx_plex::plex::reset_servers_for_test();
    }
    // Carried sidecar (`ord < 0`) stays drawn over remux even on a slow measured link.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| {
                let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                item.bitrate = 40_000;
                item
            },
            |env, client| {
                client.set_link(plx_plex::plex::probe::Location::Local);
                env.sub_sid = 77;
                env.sub_drawn = Some(-1);
                env.side_link_port = Some(crate::route::SideLinkPort::new(
                    std::sync::Arc::new(FixedLink(Some(50_000))),
                ));
            });
        assert!(r.plan.contract.remux, "sidecar stays on enhanced remux: {}", r.plan.url);
        assert_eq!(r.plan.sub_sid, 77);
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some("none"), "{}", r.plan.url);
        plx_plex::plex::reset_servers_for_test();
    }
}

/// **Regression (#1615 follow-up 2):** streamable MKV+AC3 forced into remux by audio enhancement or
/// `DirectPlayMode::Disabled` must probe the link instead of falling back to the 30 Mbit/s ceiling,
/// while ordinary direct play skips the probe.
#[test]
#[cfg(feature = "devtriggers")]
fn enhanced_remux_and_disabled_direct_play_probe_the_link_while_direct_play_skips_it() {
    // 1. Enhanced remux on a 40 Mbit/s MKV+AC3 over a measured 200 Mbit/s LAN draws instead of burning.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let (port, calls) = CountingLink::new(Some(200_000));
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
            |sid| {
                let mut item = fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(9, "srt")]);
                item.bitrate = 40_000;
                item
            },
            |env, _| env.side_link_port = Some(port));
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1, "enhanced remux must probe");
        assert_eq!(r.plan.side_link_kbps, Some(200_000));
        assert!(r.plan.contract.remux, "200 Mbit/s LAN carries 40 Mbit/s twice: {}", r.plan.url);
        assert_eq!(r.plan.sub_render_ordinal, Some(0));
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some("embedded"), "{}", r.plan.url);
        plx_plex::plex::reset_servers_for_test();
    }
    // 2. Enhanced remux on a 20 Mbit/s MKV+AC3 over a measured 45 Mbit/s link burns instead of drawing.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let (port, calls) = CountingLink::new(Some(45_000));
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
            |sid| {
                let mut item = fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(9, "srt")]);
                item.bitrate = 20_000;
                item
            },
            |env, _| env.side_link_port = Some(port));
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1, "enhanced remux must probe");
        assert_eq!(r.plan.side_link_kbps, Some(45_000));
        assert!(!r.plan.contract.remux, "45 Mbit/s cannot carry 20 Mbit/s twice: {}", r.plan.url);
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
        plx_plex::plex::reset_servers_for_test();
    }
    // 3. DirectPlayMode::Disabled on a 40 Mbit/s MKV+AC3 probes and draws over a 200 Mbit/s LAN.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let (port, calls) = CountingLink::new(Some(200_000));
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
            |sid| {
                let mut item = fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(9, "srt")]);
                item.bitrate = 40_000;
                item
            },
            |env, _| {
                env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
                env.direct_play_mode = DirectPlayMode::Disabled;
                env.side_link_port = Some(port);
            });
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1, "disabled direct play must probe");
        assert_eq!(r.plan.side_link_kbps, Some(200_000));
        assert!(r.plan.contract.remux, "{}", r.plan.url);
        assert_eq!(r.plan.sub_render_ordinal, Some(0));
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some("embedded"), "{}", r.plan.url);
        plx_plex::plex::reset_servers_for_test();
    }
    // 4. Ordinary direct play (no enhancement, direct play enabled, streamable MKV+AC3) skips the probe.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let (port, calls) = CountingLink::new(Some(200_000));
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
            |sid| {
                let mut item = fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(9, "srt")]);
                item.bitrate = 40_000;
                item
            },
            |env, _| {
                env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
                env.side_link_port = Some(port);
            });
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0, "ordinary direct play must skip probe");
        assert_eq!(r.plan.side_link_kbps, None);
        assert!(r.plan.url.contains("/library/parts/"), "direct play expected: {}", r.plan.url);
        plx_plex::plex::reset_servers_for_test();
    }
}

/// **Regression (#1615 review follow-up 1):** a rejected carried embedded subtitle (`env.sub_sid > 0`,
/// `env.sub_drawn = Some(ord)` with `ord >= 0`, `!carried_draw`) must still force a burn re-encode
/// (`!remux`, `subtitles=burn`, `plan.sub_sid == env.sub_sid`) and log the burn when audio enhancement
/// is off, unsubscribed, or unanalyzed — not leave a remux contract with `plan.sub_sid == 0`.
#[test]
#[cfg(feature = "devtriggers")]
fn carried_embedded_subtitle_rejected_by_slow_link_burns_without_audio_enhancement() {
    // 1. AudioEnhancements::NONE + slow measured link rejecting carried embedded subtitle -> burns id 77.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let (r, appended) = plx_base::eventlog::with_private_log(|| {
            let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
                |sid| {
                    let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                    item.bitrate = 40_000;
                    item
                },
                |env, client| {
                    client.set_link(plx_plex::plex::probe::Location::Local);
                    env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
                    env.sub_sid = 77;
                    env.sub_drawn = Some(0);
                    env.side_link_port = Some(crate::route::SideLinkPort::new(
                        std::sync::Arc::new(FixedLink(Some(50_000))),
                    ));
                });
            (r, std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default())
        });
        assert!(!r.plan.contract.remux, "rejected carried embedded track must force burn even with enhancement off: {}", r.plan.url);
        assert_eq!(r.plan.sub_sid, 77, "carried subtitle must not drop to 0");
        assert_eq!(r.plan.sub_render_ordinal, None);
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
        assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("77"), "{}", r.plan.url);
        assert!(!appended.contains("is unused"), "burn must not log unused :: {appended:?}");
        assert!(!appended.contains("shows nothing"), "burn must not log shows nothing :: {appended:?}");
        assert!(
            appended.contains("subtitles: side reader burns the pick into a re-encode"),
            "expected burn log :: {appended:?}"
        );
        plx_plex::plex::reset_servers_for_test();
    }
    // 2. Enhancement requested, but unsubscribed + unanalyzed track + slow link -> still burns id 77.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let (r, appended) = plx_base::eventlog::with_private_log(|| {
            let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
                |sid| {
                    let mut item = fourk_item(sid, vec![track(1, "truehd", 8, false)]);
                    item.bitrate = 40_000;
                    item
                },
                |env, client| {
                    client.set_link(plx_plex::plex::probe::Location::Local);
                    env.pass = plx_plex::plex::serverinfo::Subscription::No;
                    env.sub_sid = 77;
                    env.sub_drawn = Some(0);
                    env.side_link_port = Some(crate::route::SideLinkPort::new(
                        std::sync::Arc::new(FixedLink(Some(50_000))),
                    ));
                });
            (r, std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default())
        });
        assert!(!r.plan.contract.remux, "unsubscribed/unanalyzed rejected carried track must force burn: {}", r.plan.url);
        assert_eq!(r.plan.sub_sid, 77);
        assert_eq!(r.plan.sub_render_ordinal, None);
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
        assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("77"), "{}", r.plan.url);
        assert!(!appended.contains("is unused"), "burn must not log unused :: {appended:?}");
        assert!(!appended.contains("shows nothing"), "burn must not log shows nothing :: {appended:?}");
        plx_plex::plex::reset_servers_for_test();
    }
    // 3. AudioEnhancements::NONE + declared DV refuses embedded side-reader drawing -> burns id 77.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| {
                let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                item.bitrate = 7_400;
                item.dovi = p8();
                item
            },
            |env, client| {
                client.set_link(plx_plex::plex::probe::Location::Local);
                env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
                env.dv_capability = plx_os::devcaps::dv::DvCapability::Supported;
                env.sub_sid = 77;
                env.sub_drawn = Some(0);
                env.side_link_port = Some(crate::route::SideLinkPort::new(
                    std::sync::Arc::new(FixedLink(Some(200_000))),
                ));
            });
        assert!(!r.plan.contract.remux, "DV declared without enhancement must force burn: {}", r.plan.url);
        assert_eq!(r.plan.sub_sid, 77);
        assert_eq!(r.plan.sub_render_ordinal, None);
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
        assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("77"), "{}", r.plan.url);
        plx_plex::plex::reset_servers_for_test();
    }
}

/// **Regression (#1615 review follow-up 2):** an unanalyzed direct-play track (`can_normalize_loudness:
/// false`) cannot be promoted into an enhanced remux (`enhancement_source_offer` returns
/// `Disabled(NotAnalyzed)`), so it must skip the 8 MB side-link probe even when audio enhancement
/// is enabled and the server carries Plex Pass.
#[test]
#[cfg(feature = "devtriggers")]
fn unanalyzed_direct_play_track_skips_side_link_probe_even_with_enhancement_enabled() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, calls) = CountingLink::new(Some(200_000));
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        |sid| {
            let mut item = fourk_item_with_subs(sid, vec![track(1, "ac3", 2, false)], vec![selected_sub(9, "srt")]);
            item.bitrate = 40_000;
            item
        },
        |env, _| {
            env.audio_enhancements = plx_plex::plex::AudioEnhancements {
                boost_dialog: false,
                normalize_loudness: true,
            };
            env.pass = plx_plex::plex::serverinfo::Subscription::Yes;
            env.side_link_port = Some(port);
        });
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0, "unanalyzed direct play must skip probe");
    assert_eq!(r.plan.side_link_kbps, None);
    assert!(r.plan.url.contains("/library/parts/") && !r.plan.url.contains("start.mkv"), "direct play expected: {}", r.plan.url);
    plx_plex::plex::reset_servers_for_test();
}

/// **Regression (#1615 follow-up 3):** hero previews and non-admissible parts (`!part.starts_with('/')`
/// or `source_transport_kbps == 0`) must neither invoke the 8 MB link probe nor log `subtitles: side reader`.
#[test]
#[cfg(feature = "devtriggers")]
fn preview_and_non_admissible_parts_skip_the_side_link_probe_and_log() {
    // 1. Hero preview on a non-direct-playable local TrueHD MKV.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let (port, calls) = CountingLink::new(Some(200_000));
        let (r, appended) = plx_base::eventlog::with_private_log(|| {
            let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
                |sid| {
                    let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                    item.bitrate = 20_000;
                    item
                },
                |env, _| {
                    env.set_preview(true);
                    env.side_link_port = Some(port);
                });
            (r, std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default())
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0, "preview must never probe");
        assert_eq!(r.plan.side_link_kbps, None);
        assert!(!appended.contains("subtitles: side reader"), "preview must not log side reader :: {appended:?}");
        assert!(matches!(r.plan.verdict, Some(PlayVerdict::PreviewNeedsDirectPlay { .. })));
        plx_plex::plex::reset_servers_for_test();
    }
    // 2. Zero Part bitrate (`source_transport_kbps == 0`).
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let (port, calls) = CountingLink::new(Some(200_000));
        let (r, appended) = plx_base::eventlog::with_private_log(|| {
            let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
                |sid| {
                    let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                    item.bitrate = 0;
                    item
                },
                |env, _| env.side_link_port = Some(port));
            (r, std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default())
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0, "unknown bitrate must skip probe");
        assert_eq!(r.plan.side_link_kbps, None);
        assert!(!appended.contains("subtitles: side reader"), "unknown bitrate must not log side reader :: {appended:?}");
        plx_plex::plex::reset_servers_for_test();
    }
    // 3. Part path not starting with '/'.
    {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let (port, calls) = CountingLink::new(Some(200_000));
        let (r, appended) = plx_base::eventlog::with_private_log(|| {
            let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, "fixture.avi", "truehd",
                |sid| {
                    let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                    item.bitrate = 20_000;
                    item
                },
                |env, _| env.side_link_port = Some(port));
            (r, std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default())
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0, "non-slash part must skip probe");
        assert_eq!(r.plan.side_link_kbps, None);
        assert!(!appended.contains("subtitles: side reader"), "non-slash part must not log side reader :: {appended:?}");
        plx_plex::plex::reset_servers_for_test();
    }
}

/// **Regression (#1615 follow-up 4a):** when `stand_in_retry` turns a prospective remux into a
/// direct play, the app draws the subtitle on direct play — the diagnostic log must not claim
/// `"shows nothing of the pick (a copy cannot carry it)"`.
#[test]
#[cfg(feature = "devtriggers")]
fn stand_in_direct_play_does_not_log_shows_nothing_of_the_pick() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (r, appended) = plx_base::eventlog::with_private_log(|| {
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| truehd_with_ac3_sibling_and_embedded_sub(sid, 40_000),
            |env, _| {
                env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
                env.side_link_port = Some(crate::route::SideLinkPort::new(
                    std::sync::Arc::new(FixedLink(Some(50_000))),
                ));
            });
        (r, std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default())
    });
    assert!(r.plan.url.contains("/library/parts/"), "stand-in direct play expected: {}", r.plan.url);
    assert!(
        !appended.contains("shows nothing of the pick"),
        "direct play draws the pick itself :: {appended:?}"
    );
    assert!(
        appended.contains("subtitles: side reader is unused (direct play)"),
        "expected direct-play unused log :: {appended:?}"
    );
    plx_plex::plex::reset_servers_for_test();
}

/// **Cold start, a selected subtitle the app draws but the profile does not advertise** (MicroDVD,
/// SAMI, …): `mde_subtitle_id_of` is 0 for it, yet the side reader's decoder set covers it, so the
/// plan must still carry the selection and the track to draw. Without them the route is a
/// client-drawn remux with nobody drawing and the menu reading Off.
#[test]
#[cfg(feature = "devtriggers")]
fn cold_start_draws_a_subtitle_codec_the_profile_does_not_advertise() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
        |sid| {
            let truehd = track(1, "truehd", 8, true);
            let mut item = fourk_item_with_subs(sid, vec![truehd], vec![selected_sub(9, "microdvd")]);
            item.bitrate = 7_400;
            item
        },
        |_, _| {});
    assert!(r.plan.contract.remux, "{}", r.plan.url);
    assert_eq!(r.plan.sub_sid, 9, "the selection is the plan's, not 0");
    assert_eq!(r.plan.sub_render_ordinal, Some(0), "and the app is told which track to draw");
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("embedded"), "{}", r.plan.url);
    plx_plex::plex::reset_servers_for_test();
}

/// The cold-start plan, LANDED: the session reads it back as an app-drawn embedded track over the
/// remux with a reader target naming the plan's ordinal — what the wire promised.
#[test]
#[cfg(feature = "devtriggers")]
fn cold_start_plan_lands_as_client_over_remux_with_a_reader_target() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
        |sid| truehd_with_ac3_sibling_and_embedded_sub(sid, 7_400),
        |_, _| {});
    assert_eq!(r.plan.sub_render_ordinal, Some(0));
    apply_plan(&mut ps, r.plan, "rk-enh");
    assert_eq!(subtitle_presenter(&ps), SubtitlePresenter::ClientOverRemux);
    assert!(!subtitles_burned(&ps));
    let target = side_reader_target(&ps).expect("the landed route starts the reader");
    assert_eq!(target.ordinal, 0);
    assert_eq!(ps.cur_sub_sid, 9);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn cold_start_over_the_bound_keeps_the_stand_in() {
    for kbps in [30_001, 48_000] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| truehd_with_ac3_sibling_and_embedded_sub(sid, kbps),
            |env, _| env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE);
        assert!(!r.plan.url.contains("start.mkv"), "{kbps}: the stand-in direct-plays: {}", r.plan.url);
        assert_eq!(r.plan.audio.as_ref().map(|a| a.sid), Some(2), "{kbps}");
        plx_plex::plex::reset_servers_for_test();
    }
}

/// A cold re-resolve (a retry, a restart) that carries a subtitle the app is already drawing into a
/// remux-shaped plan: no burn rides the wire, the id stays the selection.
#[test]
#[cfg(feature = "devtriggers")]
fn cold_reresolve_with_a_client_drawn_subtitle_sends_no_burn() {
    // A sidecar is the app's own fetch; an embedded track rides inside the remux.
    for (drawn, wire, id) in [(Some(-1), "none", None), (Some(0), "embedded", Some("77"))] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| {
                let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                item.bitrate = 7_400; // an embedded track is only drawn beside a measured, moderate Part
                item
            },
            |env, _| {
                env.sub_sid = 77;
                env.sub_drawn = drawn;
            });
        assert!(r.plan.contract.remux, "{drawn:?}: {}", r.plan.url);
        assert_eq!(query_param(&r.plan.url, "subtitles"), Some(wire), "{drawn:?}: {}", r.plan.url);
        assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), id, "{drawn:?}: {}", r.plan.url);
        for d in transcode_decisions(&r.requests) {
            assert!(!d.contains("subtitles=burn"), "{drawn:?}: {d}");
        }
        assert_eq!(r.plan.sub_sid, 77, "{drawn:?}");
        plx_plex::plex::reset_servers_for_test();
    }
}

#[test]
#[cfg(feature = "devtriggers")]
fn fixed_720p_rung_no_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, _| {
        env.quality = Quality::P720;
    });
    assert!(r.plan.auto_original.is_none(), "a fixed rung captures no Original candidate");
    assert!(!any_param(&r.requests), "{:?}", r.requests);
    assert_eq!(r.plan.contract.audio, plx_plex::plex::AudioEnhancements::NONE);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn remote_auto_hls_no_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    // No media bytes: the Remote probe of the Part fails, so Auto starts on HLS.
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, client| {
        client.set_link(plx_plex::plex::probe::Location::Remote);
        env.quality = Quality::Auto;
    });
    assert!(matches!(r.plan.contract.delivery, plx_plex::plex::TranscodeDelivery::FixedHls { .. }), "precondition: HLS");
    assert!(!any_param(&r.requests), "{:?}", r.requests);
    assert_eq!(r.plan.contract.audio, plx_plex::plex::AudioEnhancements::NONE);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn relay_no_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |_, client| {
        client.set_link(plx_plex::plex::probe::Location::Relay);
    });
    assert!(!any_param(&r.requests), "{:?}", r.requests);
    assert_eq!(r.plan.contract.audio, plx_plex::plex::AudioEnhancements::NONE);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn forced_direct_play_no_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, _| {
        env.direct_play_mode = DirectPlayMode::Forced;
    });
    assert_direct_no_params(&r);
    plx_plex::plex::reset_servers_for_test();
}

/// A hero preview is direct play or nothing, so marking the env as a preview must drop the
/// opt-in — otherwise the enhanced remux is what the preview gate then refuses.
#[test]
#[cfg(feature = "devtriggers")]
fn preview_never_carries_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, _| {
        env.set_preview(true);
    });
    assert_direct_no_params(&r);
    plx_plex::plex::reset_servers_for_test();
}

/// The carried track is the one the route NAMES on the wire (the direct-play pick), not the
/// session's earlier `audio_sid`: a capable TrueHD pick the TV cannot decode gives way to the AC3
/// sibling, and it is the sibling's capability that decides.
#[test]
#[cfg(feature = "devtriggers")]
fn carried_track_is_encode_audio_not_audio_sel() {
    for (truehd_capable, ac3_capable, want_params) in [(true, false, false), (false, true, true)] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
            |sid| fourk_item(sid, vec![track(1, "truehd", 8, truehd_capable), track(2, "ac3", 6, ac3_capable)]),
            |env, _| env.audio_sid = 1);
        assert_eq!(r.plan.auto_original.as_ref().and_then(|c| c.audio.as_ref()).map(|a| a.sid), Some(2));
        assert_eq!(any_param(&r.requests), want_params, "truehd={truehd_capable} ac3={ac3_capable}: {:?}", r.requests);
        plx_plex::plex::reset_servers_for_test();
    }
}

/// I4: the enhanced Load payload's audio codec is the DECISION's, else `ac3` — never the source's.
#[test]
#[cfg(feature = "devtriggers")]
fn payload_codec_from_decision_else_ac3() {
    let eac3 = |sid| fourk_item(sid, vec![track(1, "eac3", 6, true)]);
    for (mode, want) in [(EnhMode::Honor("aac"), "aac"), (EnhMode::HonorNoCodecs, "ac3")] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let r = resolve(&mut ps, MDE_DIRECTPLAY, mode, 0, MKV, "eac3", eac3, |_, _| {});
        assert!(r.plan.contract.audio.any(), "{mode:?}");
        assert_eq!(r.plan.acodec, want, "{mode:?}");
        assert_ne!(r.plan.acodec, "eac3", "the source codec is silent audio");
        plx_plex::plex::reset_servers_for_test();
    }
}

#[track_caller]
fn assert_fell_back_to_direct(r: &Resolve) {
    assert!(r.plan.url.contains("/library/parts/") && !r.plan.url.contains("start.mkv"), "{}", r.plan.url);
    assert!(r.plan.tsession.is_empty());
    assert!(!r.plan.contract.remux);
    assert_eq!(r.plan.contract.audio, plx_plex::plex::AudioEnhancements::NONE);
    assert_eq!(r.plan.enhancement, EnhancementOutcome::Refused);
    assert_eq!(r.plan.acodec, "ac3", "the direct play's own source codec again");
    assert_eq!(mde_lines(&r.requests).len(), 2, "MDE re-issued before the Part: {:?}", r.requests);
    assert!(r.plan.verdict.is_none(), "a refused ENHANCEMENT is not a refused playback");
}

#[test]
#[cfg(feature = "devtriggers")]
fn refusal_falls_back_to_direct_refused() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Refuse, 0, MKV, "ac3", ac3_item, |_, _| {});
    assert_fell_back_to_direct(&r);
    apply_plan(&mut ps, r.plan, "rk-enh");
    assert_eq!(ps.cur_enhancement, EnhancementOutcome::Refused);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn ignored_params_audio_copy_falls_back_refused() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Ignore, 0, MKV, "ac3", ac3_item, |_, _| {});
    assert_fell_back_to_direct(&r);
    plx_plex::plex::reset_servers_for_test();
}

/// A remux-family Original (an `.avi`, so no MDE) on a Remote link: the probe samples the remux
/// that will play, so the probe's decision and the play decision carry the same params, on the
/// same session.
#[test]
#[cfg(feature = "devtriggers")]
fn remote_probe_and_play_decision_carry_same_params() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let bytes = remote_probe_plan(320).unwrap().target_bytes;
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), bytes, "/library/parts/960001/1/file.avi", "ac3",
        |sid| {
            let mut item = ac3_item(sid);
            item.bitrate = 320;
            item
        },
        |env, client| {
            client.set_link(plx_plex::plex::probe::Location::Remote);
            env.quality = Quality::Auto;
        });
    let decisions = transcode_decisions(&r.requests);
    assert_eq!(decisions.len(), 2, "probe + play: {:?}", r.requests);
    for d in &decisions {
        assert_eq!(query_param(d, "normalizeLoudness"), Some("1"), "{d}");
    }
    assert_eq!(
        query_param(decisions[0], "X-Plex-Session-Identifier"),
        query_param(decisions[1], "X-Plex-Session-Identifier"),
    );
    assert_enhanced(&r);
    plx_plex::plex::reset_servers_for_test();
}

/// The remote remux probe is the FIRST decision the enhanced ask reaches, so a server that refuses
/// (or ignores) it must be caught there. Before this, the probe's refusal read as "no Original" and
/// the play dropped to HLS — where main plays the Original remux — and, with nothing recorded, did
/// so on every play. Now the probe re-asks once without the params on the same session, samples
/// THAT remux, and the play is the plain Original remux with the outcome `Refused`.
#[track_caller]
fn remote_probe_fallback(mode: EnhMode) {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let bytes = remote_probe_plan(320).unwrap().target_bytes;
    let r = resolve(&mut ps, MDE_DIRECTPLAY, mode, bytes, "/library/parts/960001/1/file.avi", "ac3",
        |sid| {
            let mut item = ac3_item(sid);
            item.bitrate = 320;
            item
        },
        |env, client| {
            client.set_link(plx_plex::plex::probe::Location::Remote);
            env.quality = Quality::Auto;
        });
    assert!(r.plan.url.contains("start.mkv"), "the Original remux, not HLS: {} {:?}", r.plan.url, r.requests);
    assert!(!r.plan.url.contains(".m3u8"), "{}", r.plan.url);
    assert!(r.plan.contract.remux, "an Original remux");
    assert_eq!(r.plan.contract.delivery, plx_plex::plex::TranscodeDelivery::ProgressiveMkv);
    assert_eq!(r.plan.contract.audio, plx_plex::plex::AudioEnhancements::NONE);
    assert_eq!(query_param(&r.plan.url, "normalizeLoudness"), None, "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "boostDialog"), None, "{}", r.plan.url);
    assert_eq!(r.plan.enhancement, EnhancementOutcome::Refused);
    let decisions = transcode_decisions(&r.requests);
    assert!(decisions.iter().any(|d| query_param(d, "normalizeLoudness") == Some("1")), "asked once: {decisions:?}");
    // Only the probe's first decision carries the params: its re-ask and the play decision do not,
    // and no enhanced start.mkv was ever fetched — nothing enhanced is left on the session.
    assert_eq!(decisions.iter().filter(|d| any_param(&[d.to_string()])).count(), 1, "{decisions:?}");
    assert!(!r.requests.iter().any(|q| q.contains("start.mkv") && any_param(&[q.clone()])), "{:?}", r.requests);
    let sessions: Vec<_> = decisions.iter().map(|d| query_param(d, "X-Plex-Session-Identifier")).collect();
    assert!(sessions.windows(2).all(|w| w[0] == w[1]), "one session throughout: {sessions:?}");
    assert!(r.plan.verdict.is_none(), "a refused ENHANCEMENT is not a refused playback");
    apply_plan(&mut ps, r.plan, "rk-enh");
    assert_eq!(ps.cur_enhancement, EnhancementOutcome::Refused);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn remote_probe_refused_falls_back_to_remux() {
    remote_probe_fallback(EnhMode::Refuse);
}

#[test]
#[cfg(feature = "devtriggers")]
fn remote_probe_ignored_falls_back_to_remux() {
    remote_probe_fallback(EnhMode::Ignore);
}

/// M2's AAC 5.1: the audio is transcoded with or without the params, so a transcode in the answer
/// proves nothing. Graded at the classifier, because on this host's assumed caps every track the
/// direct-play pick can carry is in the profile's copy list — the resolve cannot reach the case,
/// but a device whose caps bound AAC to 2 channels does.
#[test]
fn aac51_source_outcome_unverified() {
    let mc: plx_plex::plex::MediaContainer = serde_json::from_str(
        r#"{"Metadata":[{"Media":[{"Part":[{"decision":"transcode","Stream":[{"streamType":1,"decision":"copy"},{"streamType":2,"codec":"ac3","decision":"transcode"}]}]}]}]}"#,
    ).unwrap();
    let copyable = CarriedAudio::from_stream(&track(1, "ac3", 2, true), 0);
    let not_copyable = CarriedAudio::from_stream(&track(1, "truehd", 8, true), 0);
    assert_eq!(classify_outcome(&plx_os::devcaps::caps(), Some(&mc), Some(&copyable), PREF), EnhancementOutcome::Applied);
    assert_eq!(classify_outcome(&plx_os::devcaps::caps(), Some(&mc), Some(&not_copyable), PREF), EnhancementOutcome::Unverified);
    assert_eq!(classify_outcome(&plx_os::devcaps::caps(), None, Some(&copyable), PREF), EnhancementOutcome::Unverified);
    assert_eq!(classify_outcome(&plx_os::devcaps::caps(), Some(&mc), Some(&copyable), plx_plex::plex::AudioEnhancements::NONE), EnhancementOutcome::Off);
}

/// #1537: on a `DTS/6` row an encoder session converts a 7.1 DTS-HD MA at baseline (its profile
/// keeps the row on the layout), so a transcode in the answer proves nothing: `Unverified`.
#[test]
fn a_7_1_dts_on_a_core_row_is_converted_at_baseline() {
    let mc: plx_plex::plex::MediaContainer = serde_json::from_str(
        r#"{"Metadata":[{"Media":[{"Part":[{"decision":"transcode","Stream":[{"streamType":1,"decision":"copy"},{"streamType":2,"codec":"ac3","decision":"transcode"}]}]}]}]}"#,
    ).unwrap();
    let mut caps = plx_os::devcaps::Caps::assumed();
    caps.audio.push_str(",dts");
    caps.audio_channels.insert("dts".into(), 6);
    let wide = CarriedAudio::from_stream(&track(1, "dca", 8, true), 0);
    let core = CarriedAudio::from_stream(&track(1, "dca", 6, true), 0);
    assert_eq!(classify_outcome(&caps, Some(&mc), Some(&wide), PREF), EnhancementOutcome::Unverified);
    assert_eq!(classify_outcome(&caps, Some(&mc), Some(&core), PREF), EnhancementOutcome::Applied);
}

// ---- Q-TOP (b) beside the enhancement: a remembered subtitle on the forced burn ------------------

/// What the profile remembered for show 4242: the English text track.
fn remembers_english_subtitle() -> Vec<plx_plex::plex::session::prefs::TrackMemoryEntry> {
    use plx_plex::plex::session::prefs::{SubtitleMemo, SubtitleTrackMemo, TrackMemoryEntry};
    let english = SubtitleTrackMemo { lang: "eng".into(), kind: "text".into(), ..Default::default() };
    vec![TrackMemoryEntry::new("enh-pms", "4242", None, Some(SubtitleMemo::Track(english)))]
}

/// An episode of show 4242 with one embedded English subtitle the server has NOT selected.
fn episode_with_an_unselected_subtitle(
    sid: ServerId, audio: Vec<plx_data::metadata::Stream>,
) -> plx_data::metadata::PlayingItem {
    let sub = plx_data::metadata::Stream { selected: false, ..selected_sub(9, "srt") };
    plx_data::metadata::PlayingItem {
        kind: "episode".into(),
        show_rk: "4242".into(),
        ..fourk_item_with_subs(sid, audio, vec![sub])
    }
}

/// M7's forced burn is a route that already re-encodes (it denies the remux), so the remembered pick
/// rides it: the same wire an embedded server selection gets.
#[test]
#[cfg(feature = "devtriggers")]
fn q_top_b_the_forced_burn_carries_the_remembered_subtitle() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3",
        |sid| episode_with_an_unselected_subtitle(sid, vec![track(1, "ac3", 2, true)]),
        |env, _| env.memory = remembers_english_subtitle());
    assert!(r.plan.url.contains("start.mkv") && !r.plan.contract.remux, "a burn is a re-encode: {}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("9"), "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
    assert_eq!(selection_subtitles(&r.requests), vec!["9"], "{:?}", r.requests);
    assert_eq!((r.plan.sub_sid, r.plan.memory_note), (9, false));
    plx_plex::plex::reset_servers_for_test();
}

/// The edge: the server refuses the enhancement and the route falls back to the direct play it
/// decorated. The burn existed only for the enhancement, so the fallback wire carries none (its MDE
/// is the direct play's own), the plan draws the remembered track itself, and the menu has no note.
#[test]
#[cfg(feature = "devtriggers")]
fn q_top_b_a_refused_enhancement_falls_back_to_a_direct_play_with_no_burn() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Refuse, 0, MKV, "ac3",
        |sid| episode_with_an_unselected_subtitle(sid, vec![track(1, "ac3", 2, true)]),
        |env, _| env.memory = remembers_english_subtitle());
    assert!(r.plan.url.contains("/library/parts/") && !r.plan.url.contains("start.mkv"), "direct play: {}", r.plan.url);
    assert_eq!(r.plan.enhancement, EnhancementOutcome::Refused);
    let after_refusal = r.requests.iter().rposition(|l| l.contains("/decision?") && !l.contains("hasMDE=1"))
        .expect("the refused transcode decision");
    assert!(
        r.requests[after_refusal + 1..].iter().all(|l| !l.contains("subtitles=burn")),
        "nothing after the refusal burns: {:?}", r.requests,
    );
    // The parallel PlayQueue request may arrive after the route's last decision.
    let fallback_mde = r.requests[after_refusal + 1..].iter().rfind(|l| l.contains("/decision?"))
        .expect("the fallback makes its own decision request");
    assert!(fallback_mde.contains("hasMDE=1"), "the last decision must be for direct play: {fallback_mde}");
    assert_eq!(query_param(fallback_mde, "subtitles"), Some("none"), "{fallback_mde}");
    assert_eq!((r.plan.sub_sid, r.plan.sub_render_ordinal, r.plan.memory_note), (9, Some(0), false));
    plx_plex::plex::reset_servers_for_test();
}

/// A refused enhancement on an enhanced remux that was a forced burn (no direct play behind it) is
/// still a re-encode: the rebuilt request keeps the remembered subtitle the plan reports, instead of
/// dropping to the session's (empty) selection.
#[test]
#[cfg(feature = "devtriggers")]
fn q_top_b_a_refused_forced_burn_keeps_the_remembered_subtitle() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_TRANSCODE_COPY, EnhMode::Refuse, 0, MKV, "truehd",
        |sid| episode_with_an_unselected_subtitle(sid, vec![track(1, "truehd", 8, true)]),
        |env, _| env.memory = remembers_english_subtitle());
    assert!(r.plan.url.contains("start.mkv"), "setup: the server still encodes: {}", r.plan.url);
    assert_eq!(r.plan.enhancement, EnhancementOutcome::Refused);
    assert!(!r.plan.contract.remux, "setup: the forced burn was a re-encode");
    assert_eq!(r.plan.sub_sid, 9);
    assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("9"), "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908 (Greptile P1): a refused enhancement on a forced burn over a server-selected
/// embedded SRT (no track memory, `env.sub_sid == 0`, cannot direct play) must keep `subtitles=burn`
/// for that track on the rebuilt decision and `start.mkv` instead of degrading to `subtitles=none`
/// while `plan.sub_sid` still names it.
#[test]
#[cfg(feature = "devtriggers")]
fn refused_forced_burn_keeps_server_selected_subtitle() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_TRANSCODE_COPY, EnhMode::Refuse, 0, MKV, "truehd",
        |sid| fourk_item_with_subs(sid, vec![track(1, "truehd", 8, true)], vec![selected_sub(9, "srt")]),
        |_, client| client.set_link(plx_plex::plex::probe::Location::Remote));
    assert!(r.plan.url.contains("start.mkv"), "setup: the server still encodes: {}", r.plan.url);
    assert_eq!(r.plan.enhancement, EnhancementOutcome::Refused);
    assert!(!r.plan.contract.remux, "setup: the forced burn was a re-encode");
    assert_eq!(r.plan.sub_sid, 9);
    assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("9"), "{}", r.plan.url);
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("burn"), "{}", r.plan.url);
    let decs = transcode_decisions(&r.requests);
    let fallback_dec = decs.last().expect("fallback transcode decision");
    assert_eq!(query_param(fallback_dec, "subtitleStreamID"), Some("9"), "{decs:?}");
    assert_eq!(query_param(fallback_dec, "subtitles"), Some("burn"), "{decs:?}");
    plx_plex::plex::reset_servers_for_test();
}

/// **Both enhancement toggles off, the route is not forced into a burn.** `enhancement_route` says
/// what the enhancement WOULD take where it is offered (Plex Pass, an analysed track, an embedded
/// subtitle on screen: `Burn`), and says it whether or not the viewer turned anything on. The forced
/// re-encode is that route spent, so with no param to send it has nothing to carry: the plan stays
/// the codec-preserving remux the server's own decision named, with the video copied and nothing
/// burned.
#[test]
#[cfg(feature = "devtriggers")]
fn burn_route_offered_but_no_enhancement_wanted_is_not_forced_into_a_re_encode() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_TRANSCODE_COPY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
        |sid| fourk_item_with_subs(sid, vec![track(1, "truehd", 8, true)], vec![selected_sub(9, "srt")]),
        |env, _| env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE);
    assert!(r.plan.url.contains("start.mkv"), "setup: the TrueHD is converted by the server: {}", r.plan.url);
    assert_eq!(r.plan.contract.audio, plx_plex::plex::AudioEnhancements::NONE, "setup: nothing is asked for");
    assert!(!any_param(&r.requests), "no enhancement param rides: {:?}", r.requests);
    assert!(r.plan.contract.remux, "the video is copied: nothing was asked that needs a re-encode");
    for d in transcode_decisions(&r.requests) {
        assert!(!d.contains("subtitles=burn"), "nothing burns: {d}");
    }
    plx_plex::plex::reset_servers_for_test();
}

// ---------------------------------------------------------------------------------------------
// The preview gate's REASON (Sentry PLX-NATIVE-23). The gate refuses everything but a plain direct
// play; which condition refused is typed data on the verdict, graded here on real resolves against
// the loopback PMS because the interesting cases are wire facts (what the server's decision said,
// whether Auto's Remote probe came back).

/// The reason a resolve's refusal carries, or `None` for a plan that was not refused as a preview.
fn preview_refusal_of(r: &Resolve) -> Option<plx_telemetry::telemetry::classes::PreviewRefusal> {
    match &r.plan.verdict {
        Some(PlayVerdict::PreviewNeedsDirectPlay { reason }) => Some(*reason),
        _ => None,
    }
}

/// An item with no media part has nothing to play, whatever the server says about direct play.
#[test]
#[cfg(feature = "devtriggers")]
fn a_preview_with_no_part_is_refused_as_no_part() {
    use plx_telemetry::telemetry::classes::PreviewRefusal;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, "", "ac3", ac3_item, |env, _| {
        env.set_preview(true);
    });
    assert!(r.plan.url.is_empty());
    assert_eq!(preview_refusal_of(&r), Some(PreviewRefusal::NoPart), "{:?}", r.plan.verdict);
    plx_plex::plex::reset_servers_for_test();
}

/// The server's decision is a transcode: a direct play was never on offer.
#[test]
#[cfg(feature = "devtriggers")]
fn a_preview_the_server_would_transcode_is_refused_as_not_direct() {
    use plx_telemetry::telemetry::classes::PreviewRefusal;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_TRANSCODE, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, _| {
        env.set_preview(true);
    });
    assert!(r.plan.url.is_empty());
    assert_eq!(preview_refusal_of(&r), Some(PreviewRefusal::NotDirect), "{:?}", r.plan.verdict);
    plx_plex::plex::reset_servers_for_test();
}

/// **The hypothesis this tag exists to test.** The server would direct-play the item, but Auto
/// quality's Remote bandwidth probe came back empty (the loopback PMS serves no media bytes), so
/// Auto chose HLS: a direct play was on offer and the bandwidth decision refused it.
#[test]
#[cfg(feature = "devtriggers")]
fn a_direct_playable_preview_that_auto_sends_to_hls_is_refused_as_adaptive() {
    use plx_telemetry::telemetry::classes::PreviewRefusal;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, client| {
        client.set_link(plx_plex::plex::probe::Location::Remote);
        env.quality = Quality::Auto;
        env.set_preview(true);
    });
    assert!(r.plan.url.is_empty());
    assert_eq!(preview_refusal_of(&r), Some(PreviewRefusal::Adaptive), "{:?}", r.plan.verdict);
    plx_plex::plex::reset_servers_for_test();
}

/// **The order is part of the contract.** Auto's override sets `directplay` false whenever it picks
/// HLS, so a preview the server would transcode ALSO ends on an adaptive plan under Auto. The first
/// failing condition is the one that was true BEFORE Auto chose: no direct play was on offer, so
/// `not_direct`, not `adaptive`. (Reading the refusal off the values the gate sees would report
/// every Auto-quality refusal as `adaptive` and make the hypothesis above unfalsifiable.)
#[test]
#[cfg(feature = "devtriggers")]
fn a_transcoded_preview_under_auto_is_not_direct_even_though_auto_also_chose_hls() {
    use plx_telemetry::telemetry::classes::PreviewRefusal;
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_TRANSCODE, EnhMode::Honor("ac3"), 0, MKV, "ac3", ac3_item, |env, client| {
        client.set_link(plx_plex::plex::probe::Location::Remote);
        env.quality = Quality::Auto;
        env.set_preview(true);
    });
    assert!(r.plan.url.is_empty());
    assert_eq!(preview_refusal_of(&r), Some(PreviewRefusal::NotDirect), "{:?}", r.plan.verdict);
    plx_plex::plex::reset_servers_for_test();
}

/// A resolve of the 4K item the server would direct play, on a Remote link, at `quality`, with the
/// raw Part answering `parts` (and serving `media_bytes` when it serves), as a preview or a full
/// play. Returns the resolve and the event log it wrote.
#[cfg(feature = "devtriggers")]
fn remote_resolve(quality: Quality, preview: bool, media_bytes: usize, parts: PartAnswer) -> (Resolve, String) {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let out = plx_base::eventlog::with_private_log(|| {
        let r = resolve_with_parts(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), media_bytes, parts, MKV, "ac3", ac3_item,
            |env, client| {
                client.set_link(plx_plex::plex::probe::Location::Remote);
                env.quality = quality;
                env.set_preview(preview);
            });
        (r, std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default())
    });
    plx_plex::plex::reset_servers_for_test();
    out
}

/// The raw Part GETs a resolve made: Auto's remote Original preflight is one.
fn part_gets(requests: &[String]) -> usize {
    requests.iter().filter(|r| r.starts_with("GET /library/parts/")).count()
}

/// **#1425.** A preview is direct play or nothing, so when Auto's remote Original preflight gets no
/// response at all (its open fails in the network: the trailer behind two cross-origin redirects)
/// there is no evidence the link is slow, and the refusal that followed was the preview's only
/// outcome. It plans the Original instead, as quality Original does, and says why in the event log.
/// The preflight itself still runs: only its empty answer is read differently.
#[test]
#[cfg(feature = "devtriggers")]
fn a_preview_on_auto_whose_preflight_gets_no_response_direct_plays_the_original() {
    let (r, log) = remote_resolve(Quality::Auto, true, 0, PartAnswer::Hangup);
    assert!(r.plan.verdict.is_none(), "not refused: {:?}", r.plan.verdict);
    assert!(r.plan.url.contains("/library/parts/") && !r.plan.url.contains("start."), "direct play: {}", r.plan.url);
    assert!(part_gets(&r.requests) >= 1, "the preflight still ran: {:?}", r.requests);
    assert!(log.contains("auto: remote Original preflight produced no capacity sample failure=Open(Transport("), "{log}");
    assert_eq!(
        log.matches("route: Auto preview — the remote Original preflight got no response").count(), 1,
        "one line says why: {log}",
    );
    assert!(!log.contains("route: Auto adaptive"), "Auto did not choose HLS: {log}");
    assert!(
        !matches!(r.plan.contract.delivery, plx_plex::plex::TranscodeDelivery::FixedHls { .. }),
        "not an adaptive HLS plan: {:?}", r.plan.contract,
    );
    assert!(!r.plan.auto_original_watched, "a preview's Original is never watched");
    // It is the plan quality Original makes: the same Part and the same contract.
    let (original, _) = remote_resolve(Quality::Original, true, 0, PartAnswer::Hangup);
    assert_eq!(part_gets(&original.requests), 0, "Original never preflights: {:?}", original.requests);
    assert_eq!(r.plan.contract, original.plan.contract);
    // (Each resolve has its own loopback server, so only the Part's path can agree.)
    let part_of = |url: &str| url.split('?').next().and_then(|u| u.split_once("/library/parts/")).map(|(_, part)| part.to_owned());
    assert_eq!(part_of(&r.plan.url), part_of(&original.plan.url), "the same Part");
    assert!(part_of(&r.plan.url).is_some(), "a Part url: {}", r.plan.url);
}

/// **The other half of the contract: a measured link still decides.** The preflight's open succeeded
/// and read bytes, but fewer than the source needs inside its budget (an `Ok` sample whose target
/// was not reached): a slow link, not a missing answer. The preview is refused as it is on `main`,
/// because nothing rescues a direct play that stalls. (Passes before and after the fix.)
#[test]
#[cfg(feature = "devtriggers")]
fn a_preview_on_auto_whose_preflight_measures_a_slow_link_is_still_refused() {
    use plx_telemetry::telemetry::classes::PreviewRefusal;
    let (r, log) = remote_resolve(Quality::Auto, true, 100_000, PartAnswer::Serve);
    assert!(r.plan.url.is_empty(), "refused: {}", r.plan.url);
    assert_eq!(preview_refusal_of(&r), Some(PreviewRefusal::Adaptive), "{:?}", r.plan.verdict);
    assert!(part_gets(&r.requests) >= 1, "the preflight ran: {:?}", r.requests);
    assert!(log.contains("route: Auto adaptive"), "{log}");
    assert!(!log.contains("route: Auto preview"), "{log}");
}

/// A server's own refusal of the Part (the 503 PMS answers a session that may not direct play) is
/// a statement about the request, not a missing answer: the preview stays refused too. (Passes
/// before and after the fix.)
#[test]
#[cfg(feature = "devtriggers")]
fn a_preview_on_auto_whose_part_the_server_refuses_is_still_refused() {
    use plx_telemetry::telemetry::classes::PreviewRefusal;
    let (r, log) = remote_resolve(Quality::Auto, true, 0, PartAnswer::Refuse);
    assert!(r.plan.url.is_empty(), "refused: {}", r.plan.url);
    assert_eq!(preview_refusal_of(&r), Some(PreviewRefusal::Adaptive), "{:?}", r.plan.verdict);
    assert!(!log.contains("route: Auto preview"), "{log}");
}

/// **The control: only a preview reads an empty answer this way.** The same item, link and failing
/// open, played in full on Auto, still takes the preflight and still starts HLS. (Passes before and
/// after the fix.)
#[test]
#[cfg(feature = "devtriggers")]
fn the_same_item_played_in_full_on_auto_still_starts_hls_when_the_preflight_gets_no_response() {
    let (r, log) = remote_resolve(Quality::Auto, false, 0, PartAnswer::Hangup);
    assert!(part_gets(&r.requests) >= 1, "the preflight samples the Part: {:?}", r.requests);
    assert!(log.contains("auto: remote Original preflight produced no capacity sample"), "{log}");
    assert!(log.contains("route: Auto adaptive"), "{log}");
    assert!(!log.contains("route: Auto preview"), "{log}");
    assert!(
        matches!(r.plan.contract.delivery, plx_plex::plex::TranscodeDelivery::FixedHls { .. }),
        "no sample starts HLS: {:?}", r.plan.contract,
    );
}

/// A preview under quality Original is unchanged: a direct play of the Part, no Part GET, a
/// progressive contract and no `Auto` line of any kind. (Passes before and after the fix.)
#[test]
#[cfg(feature = "devtriggers")]
fn a_preview_under_original_is_unchanged() {
    let (r, log) = remote_resolve(Quality::Original, true, 0, PartAnswer::Serve);
    assert!(r.plan.verdict.is_none(), "{:?}", r.plan.verdict);
    assert!(r.plan.url.contains("/library/parts/") && !r.plan.url.contains("start."), "{}", r.plan.url);
    assert_eq!(part_gets(&r.requests), 0, "{:?}", r.requests);
    assert_eq!(r.plan.contract.delivery, plx_plex::plex::TranscodeDelivery::ProgressiveMkv);
    assert_eq!(r.plan.contract.ceiling, None);
    assert!(!log.contains("route: Auto"), "Original names no Auto route: {log}");
}

#[path = "plan_carried_subtitle_finnative_tests.rs"]
mod carried_subtitle_finnative_tests;

/// Issue #1908: starting a transcode on an item with no subtitles (viewer never chose Off) must
/// omit `subtitleStreamID` from `PUT /library/parts/{id}` so PMS/Ether do not persist an explicit
/// manual Off, and must send `subtitles=none` on `/decision` and `start.mkv`.
#[test]
fn transcode_start_with_no_subtitles_omits_subtitle_stream_id_and_sends_subtitles_none() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(
        &mut ps,
        MDE_TRANSCODE,
        EnhMode::Honor("ac3"),
        0,
        MKV,
        "ac3",
        ac3_item,
        |env, _| {
            env.quality = Quality::P720;
            env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
        },
    );
    let puts: Vec<&String> = r.requests.iter().filter(|req| req.starts_with("PUT /library/parts/")).collect();
    assert_eq!(puts.len(), 1, "one selection PUT for audio: {puts:?}");
    assert_eq!(query_param(puts[0], "audioStreamID"), Some("1"), "{puts:?}");
    assert_eq!(query_param(puts[0], "subtitleStreamID"), None, "must not send subtitleStreamID=0 when viewer never chose Off: {puts:?}");
    let decs = transcode_decisions(&r.requests);
    assert_eq!(decs.len(), 1, "{decs:?}");
    assert_eq!(query_param(decs[0], "subtitles"), Some("none"), "decision must say subtitles=none: {decs:?}");
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("none"), "start url must say subtitles=none: {}", r.plan.url);
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908 (PMS 1.43.6 auto-select case): starting a transcode on an item whose subtitles are
/// unselected (viewer never chose Off) must omit `subtitleStreamID` on the PUT and send
/// `subtitles=none` on `/decision` and `start.mkv` so PMS does not lock subtitles Off or burn an
/// auto-selected track.
#[test]
fn transcode_start_with_unselected_subtitles_omits_subtitle_stream_id_and_sends_subtitles_none() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(
        &mut ps,
        MDE_TRANSCODE,
        EnhMode::Honor("ac3"),
        0,
        MKV,
        "ac3",
        |sid| {
            let mut sub1 = selected_sub(11, "srt");
            sub1.selected = false;
            let mut sub2 = selected_sub(12, "srt");
            sub2.selected = false;
            fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![sub1, sub2])
        },
        |env, _| {
            env.quality = Quality::P720;
            env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
        },
    );
    let puts: Vec<&String> = r.requests.iter().filter(|req| req.starts_with("PUT /library/parts/")).collect();
    assert_eq!(puts.len(), 1, "one selection PUT for audio: {puts:?}");
    assert_eq!(query_param(puts[0], "audioStreamID"), Some("1"), "{puts:?}");
    assert_eq!(query_param(puts[0], "subtitleStreamID"), None, "must not send subtitleStreamID=0 when viewer never chose Off: {puts:?}");
    let decs = transcode_decisions(&r.requests);
    assert_eq!(decs.len(), 1, "{decs:?}");
    assert_eq!(query_param(decs[0], "subtitles"), Some("none"), "decision must say subtitles=none: {decs:?}");
    assert_eq!(query_param(&r.plan.url, "subtitles"), Some("none"), "start url must say subtitles=none: {}", r.plan.url);
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908: an explicit viewer Off (`SubPick::Off`) on an item with subtitles STILL sends
/// `subtitleStreamID=0` on the start PUT (clearing a selected subtitle), while `subtitles=none`
/// rides `/decision` and `start.mkv`.
#[test]
fn transcode_start_with_explicit_viewer_off_sends_subtitle_stream_id_zero() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(
        &mut ps,
        MDE_TRANSCODE,
        EnhMode::Honor("ac3"),
        0,
        MKV,
        "ac3",
        |sid| {
            let mut item = fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(11, "srt")]);
            item.sub_choice = plx_data::metadata::SubPick::Off;
            item
        },
        |env, _| {
            env.quality = Quality::P720;
            env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
        },
    );
    let puts: Vec<&String> = r.requests.iter().filter(|req| req.starts_with("PUT /library/parts/")).collect();
    assert_eq!(puts.len(), 1, "{puts:?}");
    assert_eq!(query_param(puts[0], "audioStreamID"), Some("1"), "{puts:?}");
    assert_eq!(query_param(puts[0], "subtitleStreamID"), Some("0"), "explicit viewer Off must send subtitleStreamID=0: {puts:?}");
    assert_eq!(r.plan.put_subtitle, plx_plex::plex::SubtitleSelection::Off);
    let decs = transcode_decisions(&r.requests);
    assert_eq!(query_param(decs[0], "subtitles"), Some("none"), "{decs:?}");
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908: a live retranscode (`select_streams_for_encode`, e.g. quality switch / audio switch
/// / Auto HLS fallback) on a playback where the viewer never chose subtitles Off must omit
/// `subtitleStreamID` on the PUT and send `subtitles=none` on `/decision`.
#[test]
fn live_retranscode_with_untouched_subtitles_omits_subtitle_stream_id_and_sends_subtitles_none() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, done, server) = enhancement_pms(MDE_TRANSCODE, EnhMode::Honor("ac3"), 0);
    let sid = plx_plex::plex::register_for_test("re-pms", "127.0.0.1", port, "token", "re-client");
    let client = plx_plex::plex::client_for(sid).unwrap();
    client.set_link(plx_plex::plex::probe::Location::Local);
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-re");
    env.quality = Quality::P720;
    env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
    env.cached_item = Some(ac3_item(sid));
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-re", MKV, "hevc", "ac3", &env);
    assert_eq!(plan.put_subtitle, plx_plex::plex::SubtitleSelection::Unchanged);
    apply_plan(&mut ps, plan, "rk-re");
    let ticket = worker_ticket();
    let inputs = prepare_retranscode_inputs(&ps, &ticket, 30).expect("live retranscode inputs");
    let off = plx_base::task::OffFrame::for_test();
    let mut puts_trail = super::super::server_selection::PutTrail::default();
    puts_trail.note(select_streams_for_encode(&off, &inputs));
    let prepared = request_retranscode(&off, &inputs, &puts_trail, ps.cur_contract).expect("retranscode prepared");
    assert_eq!(query_param(&prepared.url, "subtitles"), Some("none"), "{}", prepared.url);
    done.send(()).unwrap();
    let requests = server.join().unwrap();
    let puts: Vec<&String> = requests.iter().filter(|req| req.starts_with("PUT /library/parts/")).collect();
    assert_eq!(puts.len(), 2, "cold start PUT + retranscode PUT: {puts:?}");
    for put in &puts {
        assert_eq!(query_param(put, "subtitleStreamID"), None, "neither PUT may send subtitleStreamID=0: {puts:?}");
    }
    let decs = transcode_decisions(&requests);
    assert_eq!(decs.len(), 2, "{decs:?}");
    for dec in &decs {
        assert_eq!(query_param(dec, "subtitles"), Some("none"), "every /decision must say subtitles=none: {decs:?}");
    }
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908 (retry/reconfigure): when an item with unselected subtitles lands with no subtitle
/// chosen (`cur_sub_put == Unchanged`), a subsequent retry (`current_retry_context` + `apply_retry`)
/// must still omit `subtitleStreamID` on the PUT and carry `subtitles=none` on `/decision` and
/// `start.mkv` instead of mistaking `subtitle_override == Some(0)` for an explicit viewer Off.
#[test]
fn retry_after_untouched_landing_omits_subtitle_stream_id_and_sends_subtitles_none() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, done, server) = enhancement_pms(MDE_TRANSCODE, EnhMode::Honor("ac3"), 0);
    let sid = plx_plex::plex::register_for_test("retry-pms", "127.0.0.1", port, "token", "retry-client");
    let client = plx_plex::plex::client_for(sid).unwrap();
    client.set_link(plx_plex::plex::probe::Location::Local);
    let item = || {
        let mut sub = selected_sub(11, "srt");
        sub.selected = false;
        fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![sub])
    };
    let meta = plx_data::stores::metadata::MetadataStore::default();
    let mut env = ResolveEnv::snapshot(&ps, meta.view(), sid, "rk-retry");
    env.quality = Quality::P720;
    env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
    env.cached_item = Some(item());
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-retry", MKV, "hevc", "ac3", &env);
    assert_eq!(plan.put_subtitle, plx_plex::plex::SubtitleSelection::Unchanged);
    apply_plan(&mut ps, plan, "rk-retry");
    assert_eq!(ps.cur_sub_put, plx_plex::plex::SubtitleSelection::Unchanged);

    let retry = current_retry_context(&ps, 0);
    assert_eq!(
        retry.selection.map(|h| h.sub_put),
        Some(plx_plex::plex::SubtitleSelection::Unchanged),
        "untouched landing carries Unchanged across retry"
    );
    let mut retry_env = ResolveEnv::snapshot(&ps, meta.view(), sid, "rk-retry");
    retry_env.quality = Quality::P720;
    retry_env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
    retry_env.cached_item = Some(item());
    apply_retry(&mut retry_env, retry);
    let retry_plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-retry", MKV, "hevc", "ac3", &retry_env);
    assert_eq!(retry_plan.put_subtitle, plx_plex::plex::SubtitleSelection::Unchanged);
    assert_eq!(query_param(&retry_plan.url, "subtitles"), Some("none"), "{}", retry_plan.url);

    done.send(()).unwrap();
    let requests = server.join().unwrap();
    let puts: Vec<&String> = requests.iter().filter(|req| req.starts_with("PUT /library/parts/")).collect();
    assert_eq!(puts.len(), 2, "cold start PUT + retry PUT: {puts:?}");
    for put in &puts {
        assert_eq!(query_param(put, "subtitleStreamID"), None, "retry must not synthesize subtitleStreamID=0: {puts:?}");
    }
    let decs = transcode_decisions(&requests);
    assert_eq!(decs.len(), 2, "{decs:?}");
    for dec in &decs {
        assert_eq!(query_param(dec, "subtitles"), Some("none"), "{decs:?}");
    }
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908 (retry after explicit Off): an explicit viewer Off (`SubPick::Off`) survives both a
/// normal retry and a refused retry (`begin_track_selection` + refused `apply_plan`), so the next
/// retry still PUTs `subtitleStreamID=0`.
#[test]
fn retry_after_explicit_off_preserves_subtitle_stream_id_zero_even_after_refusal() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, done, server) = enhancement_pms(MDE_TRANSCODE, EnhMode::Honor("ac3"), 0);
    let sid = plx_plex::plex::register_for_test("off-retry-pms", "127.0.0.1", port, "token", "off-retry");
    let client = plx_plex::plex::client_for(sid).unwrap();
    client.set_link(plx_plex::plex::probe::Location::Local);
    let item_with_off = || {
        let mut item = fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(11, "srt")]);
        item.sub_choice = plx_data::metadata::SubPick::Off;
        item
    };
    let meta = plx_data::stores::metadata::MetadataStore::default();
    let mut env = ResolveEnv::snapshot(&ps, meta.view(), sid, "rk-off");
    env.quality = Quality::P720;
    env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
    env.cached_item = Some(item_with_off());
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-off", MKV, "hevc", "ac3", &env);
    assert_eq!(plan.put_subtitle, plx_plex::plex::SubtitleSelection::Off);
    apply_plan(&mut ps, plan, "rk-off");
    assert_eq!(ps.cur_sub_put, plx_plex::plex::SubtitleSelection::Off);

    // First retry is refused before landing — Off must survive on the session and carried_selection.
    let retry1 = current_retry_context(&ps, 0);
    begin_track_selection(&mut ps, Some(retry1));
    assert_eq!(ps.cur_sub_put, plx_plex::plex::SubtitleSelection::Off);
    apply_plan(
        &mut ps,
        Plan {
            verdict: Some(PlayVerdict::Server("temporary refusal".into(), DecisionCodes::default())),
            ..Default::default()
        },
        "rk-off",
    );
    assert_eq!(ps.cur_sub_put, plx_plex::plex::SubtitleSelection::Off);

    // Second retry resolves against a fresh item (without preplay SubPick::Off) and still PUTs 0.
    let retry2 = current_retry_context(&ps, 0);
    assert_eq!(retry2.selection.map(|h| h.sub_put), Some(plx_plex::plex::SubtitleSelection::Off));
    let mut retry_env = ResolveEnv::snapshot(&ps, meta.view(), sid, "rk-off");
    retry_env.quality = Quality::P720;
    retry_env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
    retry_env.cached_item = Some(fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(11, "srt")]));
    apply_retry(&mut retry_env, retry2);
    let retry_plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-off", MKV, "hevc", "ac3", &retry_env);
    assert_eq!(retry_plan.put_subtitle, plx_plex::plex::SubtitleSelection::Off);

    done.send(()).unwrap();
    let requests = server.join().unwrap();
    let puts: Vec<&String> = requests.iter().filter(|req| req.starts_with("PUT /library/parts/")).collect();
    assert_eq!(puts.len(), 2, "{puts:?}");
    for put in &puts {
        assert_eq!(query_param(put, "subtitleStreamID"), Some("0"), "explicit Off must survive retry: {puts:?}");
    }
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908: a stale `PlayingItem::sub_choice == SubPick::Off` on a cached item must NOT trigger
/// `subtitleStreamID=0` when a retry is in `SubMode::ForcedOnly` (e.g. viewer picked Off on Detail,
/// switched to Forced only during playback with no matching forced track, and then retried).
#[test]
fn retry_under_forced_only_with_stale_preplay_off_omits_subtitle_stream_id() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(
        &mut ps,
        MDE_TRANSCODE,
        EnhMode::Honor("ac3"),
        0,
        MKV,
        "ac3",
        |sid| {
            let ext = plx_data::metadata::Stream {
                id: 77,
                codec: "srt".into(),
                key: "/library/streams/77".into(),
                external: true,
                selected: false,
                ..Default::default()
            };
            let mut item = fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![ext]);
            item.sub_choice = plx_data::metadata::SubPick::Off;
            item
        },
        |env, _| {
            env.quality = Quality::P720;
            env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
            env.subtitle_override = Some(0);
            env.subtitle_override_put = Some(plx_plex::plex::SubtitleSelection::Unchanged);
            env.sub_mode = SubMode::ForcedOnly;
        },
    );
    let puts: Vec<&String> = r.requests.iter().filter(|req| req.starts_with("PUT /library/parts/")).collect();
    assert_eq!(puts.len(), 1, "{puts:?}");
    assert_eq!(query_param(puts[0], "subtitleStreamID"), None, "ForcedOnly retry must ignore stale SubPick::Off: {puts:?}");
    assert_eq!(r.plan.put_subtitle, plx_plex::plex::SubtitleSelection::Unchanged);
    let decs = transcode_decisions(&r.requests);
    assert_eq!(query_param(decs[0], "subtitles"), Some("none"), "{decs:?}");
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908 (Greptile P1): during a live 720p transcode on a Part carrying an external
/// subtitle, an EXPLICIT viewer Forced-only pick (`commit_forced_only_pick(..., changed: true)`)
/// must send its matched subtitle stream id (or `0` when none matched) on the transcode rebuild
/// PUT so PMS switches away from its previously selected subtitle; a subsequent DERIVED Forced-only
/// update over that external Part (`follow_audio_with_forced_only`) still preserves W5 protection
/// (`SubtitleSelection::Unchanged`).
#[test]
fn live_forced_only_pick_over_external_part_sends_selection_put_on_transcode_rebuild() {
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, done, server) = enhancement_pms(MDE_TRANSCODE, EnhMode::Honor("ac3"), 0);
    let sid = plx_plex::plex::register_for_test("fo-pms", "127.0.0.1", port, "token", "fo-client");
    let client = plx_plex::plex::client_for(sid).unwrap();
    client.set_link(plx_plex::plex::probe::Location::Local);
    let eng_aud = track(1, "ac3", 2, true);
    let mut jpn_aud = track(2, "ac3", 2, false);
    jpn_aud.lang_code = "jpn".into();
    let old_sub = selected_sub(55001, "srt");
    let mut forced_eng = selected_sub(55002, "srt");
    forced_eng.selected = false;
    forced_eng.forced = true;
    let mut forced_jpn = selected_sub(55003, "srt");
    forced_jpn.selected = false;
    forced_jpn.forced = true;
    forced_jpn.lang_code = "jpn".into();
    let ext_sub = plx_data::metadata::Stream {
        id: 55004,
        codec: "srt".into(),
        key: "/library/streams/55004".into(),
        external: true,
        selected: false,
        ..Default::default()
    };
    let item = fourk_item_with_subs(sid, vec![eng_aud, jpn_aud], vec![old_sub, forced_eng, forced_jpn, ext_sub]);
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-fo");
    env.quality = Quality::P720;
    env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
    env.cached_item = Some(item);
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-fo", MKV, "hevc", "ac3", &env);
    apply_plan(&mut ps, plan, "rk-fo");

    // Viewer explicitly picks Forced only during the live 720p transcode -> matched embedded forced track 55002.
    memory::commit_forced_only_pick(&mut ps, 1, 55002, true, "eng", true);
    assert_eq!(session_put_subtitle(&ps), plx_plex::plex::SubtitleSelection::Stream(55002));
    let ticket = worker_ticket();
    let inputs = prepare_retranscode_inputs(&ps, &ticket, 30).expect("retranscode inputs");
    let off = plx_base::task::OffFrame::for_test();
    let mut puts_trail = super::super::server_selection::PutTrail::default();
    puts_trail.note(select_streams_for_encode(&off, &inputs));
    let _ = request_retranscode(&off, &inputs, &puts_trail, ps.cur_contract).expect("retranscode prepared");

    // Later, an automatic audio-follow under Forced only over this external Part withholds the PUT (W5).
    memory::follow_audio_with_forced_only(&mut ps, 2);
    assert_eq!(ps.cur_sub_sid, 55003);
    assert_eq!(session_put_subtitle(&ps), plx_plex::plex::SubtitleSelection::Unchanged);

    done.send(()).unwrap();
    let requests = server.join().unwrap();
    let puts: Vec<&String> = requests.iter().filter(|req| req.starts_with("PUT /library/parts/")).collect();
    assert_eq!(puts.len(), 2, "cold start PUT + Forced-only rebuild PUT: {puts:?}");
    assert_eq!(query_param(puts[0], "subtitleStreamID"), None, "cold start omitted subtitleStreamID: {puts:?}");
    assert_eq!(
        query_param(puts[1], "subtitleStreamID"),
        Some("55002"),
        "explicit Forced-only pick must PUT 55002 so PMS does not burn old 55001: {puts:?}"
    );
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908 (Greptile P2): a URI Original landing that applies a remembered `SubtitleMemo::Off`
/// over a selected embedded subtitle must record `put_subtitle = SubtitleSelection::Off` so a
/// subsequent URI-to-Feed retry PUTs `subtitleStreamID=0` instead of leaving PMS's subtitle selected.
#[test]
fn uri_landing_with_remembered_off_carries_off_into_feed_retry() {
    use crate::route::uri_preflight::{ProductEvidence, ResolvePort};
    use plx_playback_contract::Capabilities;
    use plx_plex::plex::session::prefs::{SubtitleMemo, TrackMemoryEntry};
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, done, server) = enhancement_pms(MDE_TRANSCODE, EnhMode::Honor("ac3"), 0);
    let sid = plx_plex::plex::register_for_test("uri-off-pms", "127.0.0.1", port, "token", "uri-off");
    let client = plx_plex::plex::client_for(sid).unwrap();
    client.set_link(plx_plex::plex::probe::Location::Local);
    let episode = || {
        let mut item = fourk_item_with_subs(sid, vec![track(1, "ac3", 2, true)], vec![selected_sub(11, "srt")]);
        item.kind = "episode".into();
        item.show_rk = "show-1".into();
        item.duration_ms = Some(7_200_000);
        item
    };
    let all_caps = Capabilities {
        progressive_uri: true,
        hls_uri: false,
        packet_feed: true,
        pause: true,
        seek: true,
        audio_track: true,
        subtitle_track: true,
        audio_off: false,
        subtitle_off: true,
    };
    let uri_port = ResolvePort::new(
        ProductEvidence {
            display: plx_playback_contract::uri::DisplayEvidence::ready("test"),
            callable: all_caps,
            certified: all_caps,
        },
        std::sync::Arc::new(crate::route::uri_preflight::CarrierQualifier),
    );
    let meta = plx_data::stores::metadata::MetadataStore::default();
    let mut env = ResolveEnv::snapshot(&ps, meta.view(), sid, "rk-uri-off");
    env.quality = Quality::Original;
    env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
    env.uri_engine = plx_plex::plex::session::UriEngine::On;
    env.backends = plx_playback_contract::BackendSet::BOTH;
    env.uri_preflight_port = Some(uri_port);
    env.feed_original_eligible = false;
    env.memory = vec![TrackMemoryEntry::new("uri-off-pms", "show-1", None, Some(SubtitleMemo::Off))];
    env.cached_item = Some(episode());
    let uri_plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-uri-off", MKV, "hevc", "ac3", &env);
    assert!(uri_plan.uri_original.is_some(), "setup: must land on URI Original");
    assert_eq!(uri_plan.put_subtitle, plx_plex::plex::SubtitleSelection::Off, "URI landing must retain remembered Off");
    apply_plan(&mut ps, uri_plan, "rk-uri-off");
    assert_eq!(ps.cur_sub_put, plx_plex::plex::SubtitleSelection::Off);

    // Fall back to a Feed 720p transcode retry -> must carry explicit Off and PUT subtitleStreamID=0.
    let retry = current_retry_context(&ps, 0);
    assert_eq!(retry.selection.map(|h| h.sub_put), Some(plx_plex::plex::SubtitleSelection::Off));
    let mut retry_env = ResolveEnv::snapshot(&ps, meta.view(), sid, "rk-uri-off");
    retry_env.quality = Quality::P720;
    retry_env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
    retry_env.uri_preflight_port = None;
    retry_env.cached_item = Some(episode());
    apply_retry(&mut retry_env, retry);
    let feed_plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-uri-off", MKV, "hevc", "ac3", &retry_env);
    assert_eq!(feed_plan.put_subtitle, plx_plex::plex::SubtitleSelection::Off);

    done.send(()).unwrap();
    let requests = server.join().unwrap();
    let puts: Vec<&String> = requests.iter().filter(|req| req.starts_with("PUT /library/parts/")).collect();
    assert_eq!(puts.len(), 1, "Feed retry PUT: {puts:?}");
    assert_eq!(
        query_param(puts[0], "subtitleStreamID"),
        Some("0"),
        "URI-to-Feed retry must carry remembered Off as subtitleStreamID=0: {puts:?}"
    );
    plx_plex::plex::reset_servers_for_test();
}

/// Issue #1908 (Greptile P1): when a retry's metadata fetch fails (`plan.playing` has empty
/// streams or is `None`), a carried explicit Off (`subtitle_override_put == Some(Off)`) must still
/// send `subtitleStreamID=0` and retain `plan.put_subtitle == SubtitleSelection::Off` on a
/// playable transcode, while an untouched retry (`Some(Unchanged)`) must still omit
/// `subtitleStreamID`.
#[test]
fn retry_with_failed_metadata_fetch_preserves_explicit_off_put() {
    for (label, put_override, expected_put_subs) in [
        ("explicit off without metadata", plx_plex::plex::SubtitleSelection::Off, vec!["0"]),
        ("untouched without metadata", plx_plex::plex::SubtitleSelection::Unchanged, Vec::<&str>::new()),
    ] {
        let mut ps = PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        assert!(plx_net::net::global_init() && crate::curlio::available());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port() as i32;
        listener.set_nonblocking(true).unwrap();
        let (done, stop) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            loop {
                match plx_base::testnet::accept(&listener) {
                    Ok((mut socket, _)) => {
                        let line = drain_http(&mut socket);
                        if line.starts_with("GET /library/metadata/") {
                            write_status(&mut socket, 500);
                        } else if line.contains("/decision?") && line.contains("hasMDE=1") {
                            write_json(&mut socket, MDE_DIRECTPLAY);
                        } else if line.contains("/decision?") {
                            write_json(&mut socket, MDE_TRANSCODE);
                        } else {
                            write_json(&mut socket, EMPTY_MC);
                        }
                        requests.push(line);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if stop.try_recv().is_ok() { break; }
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(e) => panic!("fixture accept: {e}"),
                }
            }
            requests
        });
        let sid = plx_plex::plex::register_for_test("meta-fail", "127.0.0.1", port, "token", "meta-fail-client");
        plx_plex::plex::client_for(sid).unwrap().set_link(plx_plex::plex::probe::Location::Local);
        let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-enh");
        env.cached_item = None;
        env.quality = Quality::P720;
        env.audio_enhancements = plx_plex::plex::AudioEnhancements::NONE;
        env.audio_sid = 1;
        env.sub_sid = 0;
        env.subtitle_override = Some(0);
        env.subtitle_override_put = Some(put_override);
        env.sub_mode = SubMode::Off;
        let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-enh", MKV, "hevc", "ac3", &env);
        done.send(()).unwrap();
        let requests = server.join().unwrap();
        assert!(
            plan.playing.as_ref().is_none_or(|p| p.audio.is_empty() && p.subs.is_empty()),
            "{label}: setup expects failed metadata fetch with no streams"
        );
        assert!(plan.url.contains("start.mkv"), "{label}: playable transcode: {}", plan.url);
        assert_eq!(plan.put_subtitle, put_override, "{label}");
        let put_subs: Vec<&str> = requests
            .iter()
            .filter(|req| req.starts_with("PUT /library/parts/"))
            .filter_map(|req| query_param(req, "subtitleStreamID"))
            .collect();
        assert_eq!(
            put_subs,
            expected_put_subs,
            "{label}: PUTs={requests:?}",
        );
        plx_plex::plex::reset_servers_for_test();
    }
}

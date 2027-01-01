//! **"Convert audio: on the TV"** in the route (FinNative). The app decodes the codecs of
//! `devcaps::TV_CONVERTED_AUDIO_CODECS` itself and re-encodes them to AC3 (`plx_play_feed`'s
//! `ff_audio.rs`), so while the viewer picked that a track the set cannot take still direct-plays,
//! and a refusal of such a track's native decode is recovered by reloading the same route with the
//! app converting.
//!
//! `decision.rs` declares this module and re-exports it; its own code reaches it at the track
//! menu's audio test (`audio_track_direct_plays`) and the forced preview, the planner at its audio
//! pick (`plan::build_stream`), and the player's open recovery at its audio rung (`pump.rs`).
use super::*;

/// [`audio_direct_plays_track_with`], or the app converts the track to AC3 ("Convert audio: on the TV",
/// `devcaps::converted_with`, at any channel count and rate): the same rule as
/// `plx_plex::plex::is_dp_audio_track_with`. `conversion` is the viewer's choice, passed in so the
/// rule is decidable from values alone.
pub(in crate::route) fn audio_direct_plays_or_converted(
    caps: &plx_os::devcaps::Caps, conversion: bool, mode: DirectPlayMode, codec: &str, channels: i64,
    sample_rate: i64, dts_extension: bool,
) -> bool {
    audio_direct_plays_track_with(caps, mode, codec, channels, sample_rate, dts_extension)
        || plx_os::devcaps::converted_with(caps, conversion, codec, channels, sample_rate, dts_extension)
}

/// Does the app convert this stream's audio on the TV ("Convert audio: on the TV") under the
/// attempt's capabilities? The attempt is what the recovery ladder narrowed, so after a refusal of
/// a native codec this answers true for a codec the app converts, where the process-wide caps still
/// list the codec as the set's own. The Load declaration reads it (`engine::start_bufferfeed`).
pub fn audio_converts_on_tv(ps: &PlaybackSession) -> bool {
    audio_converts_on_tv_with(ps, plx_os::devcaps::tv_audio_conversion())
}

/// [`audio_converts_on_tv`] over an explicit choice (`conversion`).
fn audio_converts_on_tv_with(ps: &PlaybackSession, conversion: bool) -> bool {
    let (channels, rate, dts_extension) =
        ps.cur_audio.as_ref().map_or((0, 0, false), |a| (a.channels, a.sample_rate, a.dts_extension));
    plx_os::devcaps::converted_with(&ps.attempt_caps(), conversion, &stream_acodec(ps), channels, rate, dts_extension)
}

/// Whether [`dispatch_refusal_on_tv`] reloads the route for the app to convert (`conversion` is the
/// viewer's choice): only a direct play whose audio the app converts.
fn refusal_reloads_on_tv(ps: &PlaybackSession, conversion: bool) -> bool {
    !is_transcoding(ps) && audio_converts_on_tv_with(ps, conversion)
}

/// The refused audio facet's conversion when the APP does it: the stream is a direct play and
/// [`audio_converts_on_tv`] holds for the facet the machine just narrowed out, so the replacement
/// is the same route reloaded (no server round trip) and the demuxer converts the audio. `None`
/// when the server must convert (a server transcode, the setting off, a codec the app does not
/// convert), and the ladder asks for [`dispatch_refusal_conversion`] instead.
pub fn dispatch_refusal_on_tv(ps: &mut PlaybackSession, offset_secs: i64) -> Option<RecoveryDispatch> {
    if !refusal_reloads_on_tv(ps, plx_os::devcaps::tv_audio_conversion()) {
        return None;
    }
    let expected = worker_ticket();
    if !rebuild_precheck(ps, &expected) {
        return Some(RecoveryDispatch::Refused);
    }
    let Some(ticket) = begin_recovery_flight_start() else {
        return Some(RecoveryDispatch::Refused);
    };
    let offset_ns = offset_secs * 1_000_000_000;
    begin_recovery_flight(ticket.serial, offset_ns);
    if spawn_flight(
        FlightOwner::Recovery(ticket),
        offset_ns,
        offset_ns,
        None,
        ClaimWork::KeepRoute,
        RetranscodeFallback::RejectWith(REFUSAL_CONVERSION_REJECTED),
    ) {
        Some(RecoveryDispatch::Flying { serial: ticket.serial })
    } else {
        let _ = reject_route_start_preparation(ticket);
        Some(RecoveryDispatch::Refused)
    }
}

// ---- Rows played by their key, and a live server stream's length ------------------------------

/// Whether a movie row can start a play. A row with its part plays it; a row without one (a
/// FinNative listing, which leaves media out) is resolved by its key like an episode is, when the
/// server's rows work that way ([`plx_plex::plex::rows_resolve_by_key`]).
pub(crate) fn movie_row_playable(part: &str, rk: &str, resolve_by_key: bool) -> bool {
    !part.is_empty() || (resolve_by_key && !rk.is_empty())
}

/// Hand the item's runtime to the demuxer as the length of a live server stream, which never
/// carries one (`plx_play_feed::shared::Shared::adopt_duration_hint`, through
/// `FeedOpenRequest::capture`). Only a transcode or remux plan gets it: a direct-play file with no
/// duration of its own is a bug to see, not to paper over. Every plan replaces it.
pub(super) fn store_duration_hint(plan: &Plan) {
    let hint_ns = plan.playing.as_ref()
        .filter(|_| !plan.tsession.is_empty())
        .and_then(|p| p.duration_ms)
        .map_or(0, |ms| i64::try_from(ms).unwrap_or(i64::MAX).saturating_mul(1_000_000));
    crate::player::SHARED.duration_hint_ns.store(hint_ns, std::sync::atomic::Ordering::Relaxed);
}

// ---- Seeks on a conversion that keeps the file's timestamps -----------------------------------

/// The offset a seek's rebuild asks the server for ([`dispatch_transcode_seek`]). A conversion
/// that keeps the file's timestamps is measured against the target itself
/// (`player::readout::realign_target` restarts it on a keyframe, to the millisecond), so it is
/// asked for exactly that; any other starts on the whole second, as it always has.
pub(super) fn seek_offset(target_ns: i64, keeps_file_time: bool) -> plx_plex::plex::TranscodeOffset {
    if keeps_file_time {
        plx_plex::plex::TranscodeOffset::from_micros(target_ns / 1_000)
    } else {
        plx_plex::plex::TranscodeOffset::from_seconds((target_ns / 1_000_000_000).max(0))
    }
}

// ---- A subtitle the conversion carries ------------------------------------------------------------
//
// A server that can (`plx_plex::plex::conversion_carries_subtitles`) muxes the picture or ASS track
// the app draws into the remux itself, so where the side reader is not admitted the track is drawn
// from the stream's own subtitle packets instead of the server burning it in. The stream holds that
// one track, so it is the demuxer's track 0.

/// Can the conversion carry this pick: a track of the file (not a sidecar) with a server that can?
pub(super) fn carries_pick(sidecar: bool) -> bool {
    !sidecar && plx_plex::plex::conversion_carries_subtitles()
}

/// Does the conversion carry a pick the side reader is not admitted to draw? An admitted reader
/// keeps the track it always drew.
fn carries(ps: &PlaybackSession, sidecar: bool) -> bool {
    carries_pick(sidecar) && !side_reader_admitted(ps)
}

/// Does a pick of `stream_id` rebuild the remux to carry it? Not for the track the stream already
/// carries.
pub(super) fn embeds_pick(ps: &PlaybackSession, stream_id: i64, sidecar: bool) -> bool {
    stream_id != ps.cur_sub_sid && carries(ps, sidecar)
}

/// Does the live remux carry the selected track, which the app reads from the stream?
pub(super) fn embedded_in_stream(ps: &PlaybackSession) -> bool {
    ps.cur_sub_sid != 0
        && ps.cur_sub_client_drawable
        && ps.cur_sub_ordinal >= 0
        && is_transcoding(ps)
        && live_family(ps) == RouteFamily::Remux
        && carries(ps, ps.cur_sub_sidecar)
}

/// Ask the demuxer for the track the remux carries: its only subtitle, which is its track 0 whatever
/// the track's place in the file. Run wherever the selection lands (a plan, a pick).
pub(super) fn request_carried_track(ps: &PlaybackSession) {
    if let Some(track) = carried_track(ps, carries_pick(ps.cur_sub_sidecar)) {
        crate::player::request_subtitle(track);
    }
}

/// The demuxer track the live remux carries the selected subtitle as, if it does (`carries_pick`
/// is [`carries_pick`] for the selection, passed in so the rule is decidable from values alone).
fn carried_track(ps: &PlaybackSession, carries_pick: bool) -> Option<i32> {
    (ps.cur_sub_sid != 0
        && ps.cur_sub_client_drawable
        && ps.cur_sub_ordinal >= 0
        && is_transcoding(ps)
        && carries_pick
        && !side_reader_admitted(ps))
    .then_some(0)
}

/// The quality the live play runs at: the `picked` one, or Original while it runs without the saved
/// rung ([`settle_quality`]), until the viewer picks another.
pub(super) fn play_quality(ps: &PlaybackSession, picked: Quality) -> Quality {
    if ps.rung_dropped { Quality::Original } else { picked }
}

/// Does a resolve go on with the play that dropped its rung: an edit of the running one
/// (`reconfigures`), a return to it or an automatic recovery? One that starts a play (a fresh one, any
/// pick on the failure screen) or restarts a resolve in flight settles its own.
pub(super) fn keeps_dropped_rung(ps: &PlaybackSession, origin: crate::player::report::AttemptOrigin, reconfigures: bool) -> bool {
    use crate::player::report::AttemptOrigin::{Recovery, Resume};
    ps.rung_dropped && (reconfigures || matches!(origin, Recovery | Resume))
}

// ---- Why the side reader is not reading -------------------------------------------------------

/// Say why the side reader does not read the selected embedded subtitle over this remux, if it
/// does not ([`side_reader_refusal`]).
pub(super) fn log_side_reader_refusal(ps: &PlaybackSession) {
    if embedded_in_stream(ps) {
        crate::player::log("subside: not needed (the remux carries the track)");
    } else if let Some(why) = side_reader_refusal(ps) {
        crate::player::log(&format!("subside: reader not admitted ({why})"));
    }
}

/// Why the side reader does not read the selected embedded subtitle over this remux, for the
/// `subside:` log line; `None` when it may, or when nothing asks it to. The decision stays with
/// upstream's predicates ([`side_subs_allowed_for`], [`side_reader_target`]): this names the gate
/// that said no, with the facts it read, and never re-decides a term.
pub(super) fn side_reader_refusal(ps: &PlaybackSession) -> Option<String> {
    if ps.cur_sub_sid == 0 || ps.cur_sub_sidecar || !is_transcoding(ps) {
        return None;
    }
    let why = if !ps.cur_sub_client_drawable {
        "not drawable"
    } else if ps.side_subs_refused {
        "refused earlier"
    } else if !original_remux_shape(ps) {
        return Some(format!(
            "not an Original remux: quality {:?}, candidate {}, ceiling {:?}, delivery {:?}, video copied {}",
            play_quality(ps, quality()),
            ps.auto_original.is_some(),
            ps.cur_contract.ceiling,
            cur_delivery(ps),
            !is_no_video_copy(ps),
        ));
    } else if !side_reader_admitted(ps) {
        return Some(format!(
            "link {:?} at {:?} kbps, part {:?} at {} kbps",
            cur_client(ps).and_then(|c| c.link()),
            ps.cur_side_link_kbps,
            ps.auto_original.as_ref().map_or("", |c| c.probe_part.as_str()),
            ps.cur_transport_kbps,
        ));
    } else if !ps.cur_contract.remux {
        "not a remux"
    } else if ps.cur_sub_ordinal < 0 {
        "no ordinal"
    } else if ps.tsession.is_empty() {
        "no session"
    } else if ps.cur_part.is_empty() {
        "no part"
    } else {
        return None;
    };
    Some(why.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A live conversion carries the selected embedded track as its only subtitle, track 0, whatever
    /// the track's place in the file: a pick, a landing and a route change (an audio switch out of
    /// direct play) all ask for it through `request_carried_track`.
    #[test]
    fn a_conversion_carries_the_selected_track_as_track_zero() {
        let mut ps = PlaybackSession::IDLE;
        ps.cur_sub_sid = 7;
        ps.cur_sub_client_drawable = true;
        ps.cur_sub_ordinal = 22;
        ps.tsession = "encoder".into();
        assert_eq!(carried_track(&ps, true), Some(0));
        assert_eq!(carried_track(&ps, false), None, "a server that cannot carry it");
        ps.tsession.clear();
        assert_eq!(carried_track(&ps, true), None, "direct play reads the file's own track");
        ps.tsession = "encoder".into();
        ps.cur_sub_ordinal = -1;
        assert_eq!(carried_track(&ps, true), None, "a sidecar is drawn from its file");
        ps.cur_sub_ordinal = 22;
        ps.cur_sub_sid = 0;
        assert_eq!(carried_track(&ps, true), None, "nothing selected");
    }
    use std::sync::Arc;
    use super::super::test_support::{apply_plan, fresh_registry, HD};

    fn track(codec: &str, channels: i64, sample_rate: i64) -> CarriedAudio {
        CarriedAudio {
            sid: 7, ordinal: 1, codec: codec.into(), channels, can_normalize_loudness: false, immersive: false,
            sample_rate, bit_depth: 0, dts_extension: false,
        }
    }

    /// A session playing `codec` at `channels` on an attempt over `caps`.
    fn playing(caps: plx_os::devcaps::Caps, codec: &str, channels: i64) -> PlaybackSession {
        let mut ps = PlaybackSession::default();
        ps.begin_attempt(Arc::new(caps));
        ps.cur_audio = Some(track(codec, channels, 48_000));
        ps.stream_acodec = codec.into();
        ps
    }

    /// The C1: Opus is listed but limited to stereo (`opus<=2`).
    fn c1() -> plx_os::devcaps::Caps {
        plx_os::devcaps::Caps {
            audio: "aac,ac3,eac3,opus".into(),
            audio_channels: [("opus".into(), 2)].into(),
            ..plx_os::devcaps::Caps::assumed()
        }
    }

    /// What the Load declares converted: a track the attempt's set does not take and the app
    /// converts, only with the viewer's choice on. Stereo Opus and AC3 stay the set's own; Opus 5.1,
    /// DTS without a row and TrueHD 7.1 are converted.
    #[test]
    fn the_app_converts_only_what_the_attempt_does_not_take() {
        for (codec, channels, converts) in
            [("opus", 6, true), ("opus", 2, false), ("dts", 6, true), ("truehd", 8, true), ("ac3", 6, false), ("eac3", 6, false)]
        {
            let ps = playing(c1(), codec, channels);
            assert_eq!(audio_converts_on_tv_with(&ps, true), converts, "{codec} {channels}ch");
            assert!(!audio_converts_on_tv_with(&ps, false), "{codec} {channels}ch: conversion off, the server converts");
        }
    }

    /// Receiver passthrough owns the DTS lane it planned: the app converts nothing there, and once
    /// the receiver is withdrawn the same track converts again.
    #[test]
    fn receiver_passthrough_wins_over_conversion() {
        use plx_plex::plex::session::ReceiverAudio;
        use plx_os::tv::sound::ReceiverOffer;
        use plx_playback_contract::feed::ReceiverAudioPlan;
        let mut ps = playing(c1(), "dts", 6);
        crate::route::set_receiver_state_for_test(&mut ps, crate::route::receiver::ReceiverState::Planned {
            plan: ReceiverAudioPlan::DtsCore { output: "external_optical".into() },
            output: "external_optical".into(),
            pref: ReceiverAudio::DtsCore,
            offer: ReceiverOffer::DtsCore,
            hbr_admitted: false,
            watch_token: None,
        });
        assert!(!audio_converts_on_tv_with(&ps, true), "the receiver decodes the DTS");
        crate::route::withdraw_receiver(&mut ps, "switched to tv_speaker");
        assert!(audio_converts_on_tv_with(&ps, true), "withdrawn, the app converts");
    }

    /// After a refusal the attempt no longer lists the native codec: the app converts the stereo
    /// Opus the boot caps still call the set's own.
    #[test]
    fn a_narrowed_attempt_converts_the_refused_native_codec() {
        let narrowed = plx_os::devcaps::Caps { audio: "aac,ac3,eac3".into(), ..c1() };
        assert!(audio_converts_on_tv_with(&playing(narrowed, "opus", 2), true));
    }

    /// The open recovery reloads the same route only for a direct play the app converts; a server
    /// session, or the setting off, leaves the conversion to the server. With the setting off (every
    /// host test: no converter) the dispatch is `None` and touches nothing.
    #[test]
    fn only_a_direct_play_the_app_converts_reloads_on_the_tv() {
        let mut ps = playing(c1(), "opus", 6);
        assert!(refusal_reloads_on_tv(&ps, true));
        assert!(!refusal_reloads_on_tv(&ps, false));
        assert!(!refusal_reloads_on_tv(&playing(c1(), "opus", 2), true), "the set's own track");
        assert!(dispatch_refusal_on_tv(&mut ps, 12).is_none());
        ps.tsession = "remux-1".into();
        assert!(!refusal_reloads_on_tv(&ps, true), "a server session converts on the server");
    }

    #[test]
    fn only_a_conversion_in_file_time_is_asked_for_the_exact_target() {
        use plx_plex::plex::TranscodeOffset;
        assert_eq!(seek_offset(46_850_000_000, true), TranscodeOffset::from_micros(46_850_000));
        assert_eq!(seek_offset(46_850_000_000, false), TranscodeOffset::from_seconds(46));
        assert_eq!(seek_offset(-1, false), TranscodeOffset::from_seconds(0));
        assert_eq!(seek_offset(-1, true), TranscodeOffset::from_micros(0));
    }

    // FinNative's Home and library rows carry no part (the listing leaves media out); under a
    // backend whose rows resolve by key they still play.
    #[test]
    fn a_row_without_a_part_plays_by_key_only_where_rows_resolve_that_way() {
        assert!(movie_row_playable("", "abc", true));
        assert!(!movie_row_playable("", "abc", false));
        assert!(!movie_row_playable("", "", true));
        assert!(movie_row_playable("/library/parts/1/file.mkv", "abc", false));
    }

    /// The item's runtime stands in for the length of a live server stream, and for nothing else:
    /// a transcode or remux plan installs it as the duration hint, a direct play installs none, so a
    /// direct-play file with no duration of its own still shows as the bug it is.
    #[test]
    fn apply_plan_hints_the_items_runtime_for_a_server_stream_only() {
        let mut ps = crate::route::PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        let playing = || {
            Some(plx_data::metadata::PlayingItem { duration_ms: Some(5_400_000), ..plx_data::metadata::PlayingItem::with_subs(Vec::new()) })
        };
        apply_plan(
            &mut ps,
            Plan {
                url: "https://example.invalid/stream.mkv?static=false".into(),
                tsession: "enc-1".into(),
                playing: playing(),
                ..Default::default()
            },
            "rk-live",
        );
        assert_eq!(crate::player::SHARED.duration_hint_ns.load(std::sync::atomic::Ordering::Relaxed), 5_400_000_000_000);
        apply_plan(
            &mut ps,
            Plan { url: "https://example.invalid/f.mkv".into(), playing: playing(), ..Default::default() },
            "rk-direct",
        );
        assert_eq!(
            crate::player::SHARED.duration_hint_ns.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "a direct play never adopts the item's runtime"
        );
    }

    /// **Auto on a server with no fixed-HLS transcode plays Original unwatched**, the way a manual
    /// Original does: every exit of the Original watchdog lands on HLS, and such a server (FinNative's
    /// Jellyfin) cannot build it. Watched, a buffer that fell to 1.8 s an hour into a film fired
    /// `auto: Original -> HLS EmergencyLowBuffer`, the demux stopped to hand Original over, the
    /// fallback was refused (`AUTO_HLS_REJECTED`) and playback ended on the error screen. Unwatched,
    /// the demux keeps feeding Original and the Feed holds the clock through a stall
    /// (`is_progressive_original`), as under a manual Original.
    #[test]
    fn auto_does_not_watch_original_when_the_server_cannot_build_hls() {
        let mut ps = crate::route::PlaybackSession::IDLE;
        let _g = fresh_registry(&mut ps);
        restore_quality(Quality::Auto);
        assert_eq!(
            arm_auto_fixture(&mut ps, "http://host/clip.mkv", 24_862, "http://host/__abr", false, HD),
            None,
        );

        assert!(
            auto_original_watch_on(&ps, true).is_some(),
            "a server with the fixed-HLS transcode keeps Auto's Original watchdog",
        );
        assert!(
            auto_original_watch_on(&ps, false).is_none(),
            "a server without it has nowhere to fall back to, so nothing may stop the Original",
        );
        assert!(
            !is_progressive_original_on(&ps, true),
            "a watched Original leaves a starved link to the watchdog's HLS exit",
        );
        assert!(
            is_progressive_original_on(&ps, false),
            "with no HLS exit the Feed holds the clock through a stall, as under a manual Original",
        );

        restore_quality(Quality::Original);
        install_active_encoder("");
        reset_session(&mut ps);
    }
}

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

/// [`audio_direct_plays_with`], or the app converts the track to AC3 ("Convert audio: on the TV",
/// `devcaps::converted_with`, at any channel count and rate): the same rule as
/// `plx_plex::plex::is_dp_audio_track_with`. `conversion` is the viewer's choice, passed in so the
/// rule is decidable from values alone.
pub(in crate::route) fn audio_direct_plays_or_converted(
    caps: &plx_os::devcaps::Caps, conversion: bool, mode: DirectPlayMode, codec: &str, channels: i64,
    sample_rate: i64,
) -> bool {
    audio_direct_plays_with(caps, mode, codec, channels, sample_rate)
        || plx_os::devcaps::converted_with(caps, conversion, codec, channels, sample_rate)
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
    let (channels, rate) = ps.cur_audio.as_ref().map_or((0, 0), |a| (a.channels, a.sample_rate));
    plx_os::devcaps::converted_with(&ps.attempt_caps(), conversion, &stream_acodec(ps), channels, rate)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn track(codec: &str, channels: i64, sample_rate: i64) -> CarriedAudio {
        CarriedAudio {
            sid: 7, ordinal: 1, codec: codec.into(), channels, can_normalize_loudness: false, immersive: false,
            sample_rate, bit_depth: 0,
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
}

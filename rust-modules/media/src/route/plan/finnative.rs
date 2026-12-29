//! FinNative's part of the route plan (`plan.rs` declares this module and re-exports it): the
//! item read for a row played by its key, the "Convert audio: on the TV" lines of the audio pick,
//! and the line that says what a play start decided from.
use super::*;
pub(super) use super::super::decision::audio_direct_plays_or_converted;
pub use plx_plex::plex::session::AudioConversion;

/// Whether `build_stream` reads the item behind the row first: a row that carries no media
/// (FinNative's Home shelves, library grids and episode lists leave it out), played by its key.
/// The item's file and codecs then stand in for the row's ([`item_media`]), or every such play
/// would reach the direct-play gate with no source codec and be re-encoded, and the same read is
/// the playing item ([`bare_row_playing`]). Never on Plex, whose rows carry their part.
pub(super) fn bare_row(rk: &str, part: &str) -> bool {
    part.is_empty() && super::super::decision::movie_row_playable(part, rk, plx_plex::plex::rows_resolve_by_key())
}

/// An item's first part and its video and audio codecs, as a listing row would have carried them:
/// `(part key, video codec, audio codec)`. `None` when the item has no part.
pub(super) fn item_media(m: &plx_plex::plex::Metadata) -> Option<(String, String, String)> {
    let media = m.media.first()?;
    let part = media.part.first().filter(|p| !p.key.is_empty())?;
    Some((part.key.clone(), media.video_codec.clone(), media.audio_codec.clone()))
}

/// The playing item of a [`bare_row`]'s read, so the plan asks the server for it once.
pub(super) fn bare_row_playing(
    sid: ServerId, rk: &str, item: Option<&plx_plex::plex::Metadata>,
) -> Option<plx_data::metadata::PlayingItem> {
    item.map(|it| plx_data::metadata::playing_version_from(sid, rk, Some(it), None).0)
}

/// Force Direct Play's audio line: the app decodes the picked track to stereo, or converts it to
/// AC3 on the TV when the viewer chose that and the set cannot take the track.
pub(super) fn log_forced_audio(env: &ResolveEnv, tracks: &[plx_data::metadata::Stream], index: i32, raw: &str) {
    let converted = usize::try_from(index).ok().and_then(|i| tracks.get(i)).is_some_and(|t| {
        plx_os::devcaps::converted_with(&env.caps, env.audio_conversion, &t.codec, t.channels, t.sampling_rate, t.has_dts_extension())
    });
    crate::player::log(&format!(
        "playback_policy: Force Direct Play {} audio codec {raw} ({}) {}",
        if converted { "converts" } else { "decodes" },
        plx_data::metadata::friendly_codec(raw),
        if converted { "to AC3 on the TV" } else { "in the app, stereo" },
    ));
}

/// One line that says what this play start decided from: the mode, the Convert audio choice, the
/// quality, the audio track it picked and the link (no URL, no token).
pub(super) fn log_play_start(
    env: &ResolveEnv, tracks: &[plx_data::metadata::Stream], audio_sel: Option<&(i32, String, i64)>,
    quality: Quality, location: Option<plx_plex::plex::probe::Location>,
) {
    let audio_pick = audio_sel.map_or_else(|| "none".to_owned(), |(i, raw, _)| {
        let channels = usize::try_from(*i).ok().and_then(|i| tracks.get(i)).map_or(0, |t| t.channels);
        format!("{raw}/{channels}ch")
    });
    crate::player::log(&format!(
        "playback_policy: direct_play_mode={:?} convert_audio={} quality={quality:?} audio_pick={audio_pick} link={location:?}",
        env.direct_play_mode,
        if env.audio_conversion { "tv" } else { "server" },
    ));
}

/// The quality a play starts at, from what the server last said: a saved rung means nothing where
/// it only copies the video, so the film plays as Original instead of being sent as a "transcode"
/// that copies.
pub(in crate::route) fn starting_quality(quality: Quality) -> Quality {
    if quality.ceiling().is_some() && plx_plex::plex::video_only_copied() { Quality::Original } else { quality }
}

/// Does `preview` promise a new picture where the server only copies it? Such a film is refused, so
/// the facts row says nothing of how it plays.
pub(in crate::route) fn promises_unmade_picture(preview: Preview) -> bool {
    preview == Preview::Converts && plx_plex::plex::video_only_copied()
}

/// Settle the one quality `env`'s play runs at, before anything is planned from it: with a rung
/// saved, and a play the server could convert, what it may encode is brought up to date first
/// ([`starting_quality`]). `stays_dropped`: this resolve goes on with a play that dropped the rung
/// (`keeps_dropped_rung`). Returns whether the rung is dropped, which the session keeps
/// (`play_quality`): what the server says later is the next play's.
pub(in crate::route) fn settle_quality(off: &plx_base::task::OffFrame, env: &mut ResolveEnv, stays_dropped: bool) -> bool {
    if env.live.is_some() || env.direct_play_mode == DirectPlayMode::Forced || env.quality.ceiling().is_none() {
        return false;
    }
    let saved = env.quality;
    env.quality = if stays_dropped {
        Quality::Original
    } else {
        plx_plex::plex::refresh_video_only_copied(off);
        starting_quality(saved)
    };
    env.quality != saved
}

/// Does the conversion carry an embedded subtitle the app draws? It needs
/// the remux's shape alone: nothing reads the film a second time, so neither the link nor a declared
/// Dolby Vision video, which the copy keeps, speaks against it.
pub(super) fn carries_drawn(video_dp: bool, copy_blocked: bool, part: &str, quality: Quality) -> bool {
    plx_plex::plex::conversion_carries_subtitles() && side_reader_shape(video_dp, copy_blocked, part, quality, false, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::test_support::{server_selected, trk};
    use plx_plex::plex::{Media, MediaPart, Metadata};

    // The Jellyfin row a movie card or an episode list hands the route has no media; the route
    // reads it from the item so the direct-play gate sees the real codecs instead of none.
    #[test]
    fn the_item_supplies_the_part_and_codecs_a_bare_row_lacks() {
        let m = Metadata {
            media: vec![Media {
                video_codec: "hevc".into(),
                audio_codec: "eac3".into(),
                part: vec![MediaPart { key: "/Videos/a/stream.mkv?static=true&mediaSourceId=a".into(), ..Default::default() }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            item_media(&m),
            Some(("/Videos/a/stream.mkv?static=true&mediaSourceId=a".into(), "hevc".into(), "eac3".into()))
        );
        assert_eq!(item_media(&Metadata::default()), None);
    }

    /// The C1: Opus is listed but limited to stereo (`opus<=2`), the shape `devcaps` leaves it in.
    fn c1_opus_caps() -> plx_os::devcaps::Caps {
        plx_os::devcaps::Caps {
            audio: "aac,ac3,eac3,dts,flac,opus".into(),
            audio_channels: [("opus".into(), 2), ("flac".into(), 2)].into(),
            ..plx_os::devcaps::Caps::assumed()
        }
    }

    /// **"Convert audio: on the TV" makes a track the app converts a direct-play pick in Auto**, as it
    /// does in Forced: the original file is played and the TV converts the audio. Without it Opus 5.1
    /// (beyond the C1's stereo limit) read as not direct-playable, the planner asked the server for
    /// a remux, and the live stream it returned has no duration, so every seek was dropped.
    #[test]
    fn auto_direct_plays_audio_the_app_converts_on_the_tv() {
        let caps = c1_opus_caps();
        for mode in [DirectPlayMode::Auto, DirectPlayMode::Forced] {
            assert!(audio_direct_plays_or_converted(&caps, true, mode, "opus", 6, 0, false), "{mode:?}: converted on the TV");
            assert!(audio_direct_plays_or_converted(&caps, true, mode, "opus", 2, 0, false), "{mode:?}: stereo is the set's own");
        }
        assert!(!audio_direct_plays_or_converted(&caps, false, DirectPlayMode::Auto, "opus", 6, 0, false), "conversion off: the server converts");
        assert!(audio_direct_plays_or_converted(&caps, false, DirectPlayMode::Auto, "opus", 2, 0, false), "stereo Opus stays native");
        assert!(audio_direct_plays_or_converted(&caps, true, DirectPlayMode::Auto, "dts", 6, 0, false), "DTS the set has no row for is converted");
        assert!(!audio_direct_plays_or_converted(&caps, false, DirectPlayMode::Auto, "dts", 6, 0, false), "conversion off: the server converts");
        assert!(audio_direct_plays_or_converted(&caps, true, DirectPlayMode::Auto, "truehd", 8, 0, false), "TrueHD is");
    }

    /// The planner's pick follows it: a lone Opus 5.1 track is picked with conversion on and left to
    /// the server with it off.
    #[test]
    fn the_planner_picks_an_opus_51_track_only_when_the_tv_converts_it() {
        let caps = c1_opus_caps();
        let mut opus = server_selected(trk(7, "opus", "por", true));
        opus.channels = 6;
        let tracks = [opus];
        let pick = |conversion: bool| {
            pick_dp_audio_eligible(&tracks, "opus", AudioLangPrefs::default(), 0, StandIn::Any,
                |c, n, r| audio_direct_plays_or_converted(&caps, conversion, DirectPlayMode::Auto, c, n, r, false))
                .map(|(_, _, id)| id)
        };
        assert_eq!(pick(true), Some(7));
        assert_eq!(pick(false), None);
    }
}

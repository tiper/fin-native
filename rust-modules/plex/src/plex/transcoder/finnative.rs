//! **"Convert audio: on the TV"** in what the server is told (FinNative). The app decodes the codecs
//! of `devcaps::TV_CONVERTED_AUDIO_CODECS` itself and re-encodes them to AC3 (`plx_play_feed`'s
//! `ff_audio.rs`), so while the seated profile picked that ([`plx_os::devcaps::tv_audio_conversion`])
//! such a track direct-plays, and an encoder session copies it, at any channel count: the conversion
//! folds 7.1 to 5.1.
//!
//! `transcoder.rs` reaches this module through two calls: the track predicates add [`converted`],
//! and the encoder-session and forced direct-play profiles pass through [`widened`]. The direct-play
//! ask (`profile_for`) does not: it is left as the server's own decision.

/// This track direct-plays, or is copied by a session, because the app converts it
/// (`devcaps::converted_with` under the seated profile's choice).
pub(super) fn converted(caps: &plx_os::devcaps::Caps, codec: &str, channels: i64, sample_rate: i64) -> bool {
    plx_os::devcaps::converted_with(caps, plx_os::devcaps::tv_audio_conversion(), codec, channels, sample_rate, false)
}

/// `profile` with its direct-play `audioCodec` list followed by the codecs the app converts, while
/// the seated profile converts on the TV. Only that list grows: the transcode target is what a server
/// ENCODES to, and a converted codec carries no channel limitation of its own.
pub(super) fn widened(profile: String) -> String {
    widened_with(profile, plx_os::devcaps::tv_audio_conversion())
}

/// [`widened`] over an explicit choice (`converting`).
fn widened_with(profile: String, converting: bool) -> String {
    const LIST: &str = "&audioCodec=";
    if !converting {
        return profile;
    }
    let Some(dp) = profile.find("add-direct-play-profile(") else { return profile };
    let Some(at) = profile[dp..].find(LIST).map(|i| dp + i + LIST.len()) else { return profile };
    let end = profile[at..].find(['&', ')']).map_or(profile.len(), |i| at + i);
    let mut list = profile[at..end].split(',').filter(|c| !c.is_empty()).map(str::to_owned).collect::<Vec<_>>();
    for codec in plx_os::devcaps::TV_CONVERTED_AUDIO_CODECS.split(',').map(super::profile_codec_name) {
        if !list.iter().any(|c| c == codec) {
            list.push(codec.to_owned());
        }
    }
    format!("{}{}{}", &profile[..at], list.join(","), &profile[end..])
}

#[cfg(test)]
mod tests {
    use super::super::TranscodeDelivery;
    use plx_os::devcaps::Caps;

    const CONVERTED: [&str; 10] = ["aac", "ac3", "eac3", "truehd", "flac", "alac", "opus", "vorbis", "pcm", "dca"];

    fn list_of(segment: &str, key: &str) -> Vec<String> {
        let v = segment.split(key).nth(1).expect(key).split('&').next().unwrap_or("");
        v.trim_end_matches(')').split(',').filter(|c| !c.is_empty()).map(str::to_owned).collect()
    }

    fn target_of(p: &str) -> &str {
        p.split("add-transcode-target").nth(1).expect("profile declares a transcode target")
    }

    /// What an encoder session copies is judged by the session predicate: a 7.1 DTS-HD MA on a
    /// `DTS/6` set is converted by the server (the TV's own player may read the copy whole), and a
    /// codec the app converts itself is copied at any width only while the viewer converts on the TV
    /// (host tests never have the converter, so the predicates read it off).
    #[test]
    fn the_session_predicate_bounds_dts_by_its_layout_and_admits_what_the_app_converts() {
        let mut caps = Caps::assumed();
        caps.audio.push_str(",dts");
        caps.audio_channels.insert("dts".into(), 6);
        assert!(super::super::is_dp_audio_track_with(&caps, "dts", 8, 48_000), "the direct-play ask feeds the core");
        assert!(!super::super::is_session_audio_track_with(&caps, "dts", 8, 48_000), "a session keeps the row's 6");
        assert!(super::super::is_session_audio_track_with(&caps, "dts", 6, 48_000));
        assert!(!super::converted(&caps, "truehd", 8, 48_000), "no converter in a host test");
        assert!(!super::super::is_session_audio_track_with(&caps, "truehd", 8, 48_000));
        assert!(!super::super::is_dp_audio_track_with(&caps, "truehd", 8, 48_000));
        assert!(!plx_os::devcaps::converted_with(&caps, false, "truehd", 8, 48_000, false));
        assert!(plx_os::devcaps::converted_with(&caps, true, "truehd", 8, 48_000, false));
        assert!(!plx_os::devcaps::converted_with(&caps, true, "dts", 8, 48_000, false), "the set feeds a DTS row's core");
        assert!(!plx_os::devcaps::converted_with(&caps, true, "ac3", 6, 48_000, false), "the set's own codec");
    }

    /// The direct-play profile offers the codecs the app converts after the TV's own, with no channel
    /// limitation of their own, and the transcode target (what a server encodes to) is unchanged. The
    /// forced profile grows the same way; the direct-play ask never does.
    #[test]
    fn converting_on_the_tv_offers_the_converted_codecs_for_direct_play_only() {
        let caps = Caps::assumed();
        let off = super::super::profile_for_delivery(&caps, TranscodeDelivery::ProgressiveMkv);
        let on = super::widened_with(off.clone(), true);
        assert_eq!(super::widened_with(off.clone(), false), off);
        assert_eq!(list_of(&off, "audioCodec="), ["aac", "ac3", "eac3"]);
        assert_eq!(list_of(&on, "audioCodec="), CONVERTED);
        assert_eq!(target_of(&on), target_of(&off));
        assert!(!on.contains("scopeName=truehd"), "{on}");
        assert_eq!(on.replace(",truehd,flac,alac,opus,vorbis,pcm,dca", ""), off, "only the direct-play list grows");
        let forced = super::super::forced_direct_profile_for(&caps);
        assert_eq!(list_of(&super::widened_with(forced, true), "audioCodec="), CONVERTED);
        let hls = super::super::profile_for_delivery(&caps, TranscodeDelivery::FixedHls { seconds_per_segment: 2 });
        assert_eq!(list_of(&super::widened_with(hls, true), "audioCodec="), CONVERTED);
        // Host tests never have the converter: every profile reads the choice off.
        assert_eq!(super::super::profile_for(&caps), super::super::profile_with(&caps, TranscodeDelivery::ProgressiveMkv, true, false));
    }

    /// A codec already listed is not listed twice (DTS is `dca` in a profile, FLAC is in both lists on
    /// a set whose table names it), and a profile with no direct-play list is left as it is.
    #[test]
    fn the_widened_list_names_each_codec_once() {
        let mut caps = Caps::assumed();
        caps.audio.push_str(",dts,flac");
        let p = super::super::profile_for_delivery(&caps, TranscodeDelivery::ProgressiveMkv);
        assert_eq!(list_of(&p, "audioCodec="), ["aac", "ac3", "eac3", "dca", "flac"]);
        assert_eq!(list_of(&super::widened_with(p, true), "audioCodec="),
            ["aac", "ac3", "eac3", "dca", "flac", "truehd", "alac", "opus", "vorbis", "pcm"]);
        let bare = "add-transcode-target(type=videoProfile&audioCodec=ac3)".to_string();
        assert_eq!(super::widened_with(bare.clone(), true), bare);
    }
}

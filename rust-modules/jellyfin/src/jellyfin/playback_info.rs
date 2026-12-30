//! The server's own playback decision: `POST /Items/{id}/PlaybackInfo` with a device profile.
//!
//! The player decides direct play from its device profile and asks the server for a verdict
//! before playing (`Backend::mde_decision`). Asking Jellyfin with a profile built from the same
//! capability table (`plx_os::devcaps`) lets the server apply what only it knows: the
//! bitrate limits set on the Dashboard for this user, and which subtitles must be burned into the
//! picture because the profile does not list them. Its answer is a verdict (direct play, or not)
//! and, when not, the `TranscodingUrl` it would serve: the progressive Matroska stream this
//! client already plays (the profile's only transcoding target), never Jellyfin's HLS. It may
//! refuse the item instead, with an `ErrorCode` ([`Outcome::Refused`]) and no stream at all.

use serde::Deserialize;
use serde_json::{json, Value};

/// The profile's own bitrate ceiling: high enough never to be the limit on a home network, so the
/// limit that applies is the server's (the user's remote limit on the Dashboard).
const PROFILE_MAX_BPS: i64 = 200_000_000;

/// Containers the demuxer plays as they are.
const DIRECT_CONTAINERS: &str = "mkv,mp4,m4v,mov,ts,m2ts,mpegts";

/// A conversion keeps the file's timestamps, so its first keyframe carries film time and a
/// subtitle in file time lines up with the picture. The profile, the built transcode URL
/// (`paths::transcode`) and `Backend::conversion_keeps_file_time` all read this one value.
pub const COPY_TIMESTAMPS: bool = true;

/// Does the device profile let the server send a file in `container` (the model's name) as it is?
pub fn is_direct_container(container: &str) -> bool {
    DIRECT_CONTAINERS.split(',').any(|c| c == container)
}

/// Text subtitle formats the player draws itself, embedded or as a sidecar.
const TEXT_SUBTITLES: [&str; 7] = ["srt", "subrip", "ass", "ssa", "vtt", "webvtt", "mov_text"];

/// Picture subtitle formats (PGS, VobSub, DVB) the player decodes and draws itself, in the names
/// Jellyfin gives them. Embedded only: the server matches an embedded track to a profile by codec
/// name, so without these it burns the track in and re-encodes a film that would otherwise play as
/// it is (#49). The app reads no picture subtitle from a separate file, so an external one still
/// has no profile and the server burns it.
const IMAGE_SUBTITLES: [&str; 3] = ["pgssub", "dvdsub", "dvbsub"];

/// What the device decodes, in the server's codec names: the same lists the player's own
/// direct-play gate reads (`plx_plex::plex::direct_play_video_codecs`, `devcaps::Caps::audio`).
pub struct Device<'a> {
    /// Video codecs the device direct-plays, h264 first (`direct_play_video_codecs`). The
    /// transcoding profile lists them too, h264 at the head as the encode target and the rest as
    /// codecs the server may copy.
    pub video: Vec<&'a str>,
    /// The decoder's frame bound (every codec at once, as the direct-play gate applies it).
    pub max_w: u32,
    pub max_h: u32,
    /// A codec's own `(width, height)` row from the device table (vp9, av1), 0 on an axis the
    /// table did not state. Each tightens the shared bound for that codec only where it is
    /// strictly tighter, as the Plex profile's codec-scoped limitations do.
    pub rows: Vec<(&'a str, u32, u32)>,
    /// The deepest VP9 bit depth the device is known to decode (`Caps::vp9_bit_depth`).
    pub vp9_bit_depth: u32,
    /// Audio codecs the device decodes, comma-separated.
    pub audio: &'a str,
    /// The widest layout the device takes of each audio codec it decodes, in the server's names
    /// (`Caps::audio_channels`, held to the codecs in [`Device::audio`]); a codec with no entry has
    /// no bound.
    pub audio_channels: Vec<(&'a str, u32)>,
    /// Audio codecs the app converts to AC3 itself ("Convert audio: on the TV"), in the server's
    /// names, or empty while that is off. Offered for direct play only: the server never has to
    /// encode to them.
    pub converted_audio: &'a str,
    /// Receiver passthrough admitted for this attempt (`Caps::receiver`): the receiver takes DTS
    /// (48 kHz core, or DTS-HD up to 192 kHz over high-bitrate eARC) and, over high-bitrate eARC,
    /// TrueHD as they are (`Caps::receiver_takes`), so they are offered for direct play even where
    /// the TV refuses them.
    pub receiver: plx_os::devcaps::ReceiverAdmission,
    /// The audio codec the server should encode to.
    pub audio_target: &'a str,
}

/// Jellyfin's spellings of the PCM the app converts: it names PCM by sample layout, and its
/// direct-play match is by exact name.
const PCM_LAYOUTS: &str = "pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_bluray,pcm_dvd";

/// What "Convert audio: on the TV" converts, as Jellyfin names it: exactly
/// `devcaps::TV_CONVERTED_AUDIO_CODECS`, with `pcm` spelled out ([`PCM_LAYOUTS`]), so a codec the
/// app learns to convert reaches the server's profile without a second edit.
pub fn converted_audio() -> &'static str {
    static LIST: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        plx_os::devcaps::TV_CONVERTED_AUDIO_CODECS
            .split(',')
            .map(|c| if c == "pcm" { PCM_LAYOUTS } else { c })
            .collect::<Vec<_>>()
            .join(",")
    });
    &LIST
}

/// The audio codecs a server may be asked to encode to.
const TRANSCODE_AUDIO: [&str; 4] = ["aac", "ac3", "eac3", "dts"];

/// The `DeviceProfile` for [`Device`].
pub fn device_profile(d: &Device<'_>) -> Value {
    // Encode to H.264 (every Jellyfin server has the encoder), copy the rest where it already fits.
    let video = d.video.join(",");
    // The server encodes to the device's usual codecs only, never to the ones the TV merely decodes
    // (FLAC, Opus, Vorbis): a transcode's audio has to come out as something every route can feed.
    let audio_targets: Vec<&str> = std::iter::once(d.audio_target)
        .chain(d.audio.split(',').filter(|a| *a != d.audio_target && TRANSCODE_AUDIO.contains(a)))
        .collect();
    // What the TV decodes, then what the app converts for it, each codec once.
    let mut direct_audio = d.audio.to_string();
    let converted = d.converted_audio.split(',').filter(|c| !c.is_empty() && !lists(d.audio, c));
    for codec in converted.chain(receiver_rows(d).into_iter().map(|(codec, _)| codec)) {
        direct_audio.push(',');
        direct_audio.push_str(codec);
    }
    let mut subtitles: Vec<Value> = Vec::new();
    for f in TEXT_SUBTITLES {
        subtitles.push(json!({"Format": f, "Method": "Embed"}));
        subtitles.push(json!({"Format": f, "Method": "External"}));
    }
    subtitles.extend(IMAGE_SUBTITLES.iter().map(|f| json!({"Format": f, "Method": "Embed"})));
    json!({
        "Name": "FinNative",
        "MaxStreamingBitrate": PROFILE_MAX_BPS,
        "MaxStaticBitrate": PROFILE_MAX_BPS,
        "DirectPlayProfiles": [
            {"Type": "Video", "Container": DIRECT_CONTAINERS, "VideoCodec": video, "AudioCodec": direct_audio}
        ],
        "TranscodingProfiles": [
            {"Type": "Video", "Container": "mkv", "Protocol": "http", "Context": "Streaming",
             "VideoCodec": video, "AudioCodec": audio_targets.join(","), "CopyTimestamps": COPY_TIMESTAMPS,
             "EnableSubtitlesInManifest": false}
        ],
        "CodecProfiles": codec_profiles(d),
        "SubtitleProfiles": subtitles,
        "ContainerProfiles": [],
        "ResponseProfiles": []
    })
}

/// The DTS a high-bitrate eARC receiver takes (`Caps::receiver_takes`): DTS-HD or DTS:X, in
/// Jellyfin's profile names. Plain DTS goes to the receiver only on the core path.
const HBR_DTS_PROFILES: &str = "DTS-HD MA|DTS-HD HRA|DTS:X|DTS-HD MA + DTS:X|DTS-HD MA + DTS:X IMAX";
/// The rates a high-bitrate eARC receiver takes that DTS at.
const HBR_DTS_RATES: &str = "48000|96000|192000";

/// What only the receiver takes under this attempt's admission (`Caps::receiver_takes`), each
/// codec with the conditions that hold it to that: neither the TV nor the app takes it.
fn receiver_rows(d: &Device<'_>) -> Vec<(&'static str, Vec<Value>)> {
    let channels = cond("LessThanEqual", "AudioChannels", plx_os::devcaps::DTS_HD_CHANNELS);
    let mut rows = Vec::new();
    if d.receiver.hbr_dts {
        rows.push(("dts", vec![
            channels.clone(),
            cond("EqualsAny", "AudioSampleRate", HBR_DTS_RATES),
            cond("EqualsAny", "AudioProfile", HBR_DTS_PROFILES),
        ]));
    } else if d.receiver.dts_core {
        rows.push(("dts", vec![channels.clone(), cond("Equals", "AudioSampleRate", plx_os::devcaps::AUDIO_RATE_CEILING)]));
    }
    if d.receiver.hbr {
        rows.push(("truehd", vec![channels]));
    }
    rows.retain(|(codec, _)| !lists(d.audio, codec) && !lists(d.converted_audio, codec));
    rows
}

/// One `ProfileCondition`.
fn cond(condition: &str, property: &str, value: impl std::fmt::Display) -> Value {
    json!({"Condition": condition, "Property": property, "Value": value.to_string(), "IsRequired": false})
}

/// Is `codec` in the comma-separated `list`?
fn lists(list: &str, codec: &str) -> bool {
    list.split(',').any(|c| c == codec)
}

/// The frame bound for every codec, then a codec-scoped profile for each listed codec whose row is
/// strictly tighter (never roomier than the shared bound), VP9's bit depth where it is below
/// 10, the depth the shared profile otherwise leaves open, and the channel ceiling of each audio
/// codec the TV takes itself, and the receiver's DTS and TrueHD rows where only the receiver takes them.
fn codec_profiles(d: &Device<'_>) -> Vec<Value> {
    let le = |property: &str, value: u32| cond("LessThanEqual", property, value);
    let mut out = vec![json!({"Type": "Video", "Conditions": [le("Width", d.max_w), le("Height", d.max_h)]})];
    for &(codec, w, h) in &d.rows {
        if !d.video.contains(&codec) {
            continue;
        }
        let bound = |row: u32, shared: u32| if row > 0 { row.min(shared) } else { shared };
        let mut conditions = Vec::new();
        if bound(w, d.max_w) < d.max_w {
            conditions.push(le("Width", w));
        }
        if bound(h, d.max_h) < d.max_h {
            conditions.push(le("Height", h));
        }
        if codec == "vp9" && d.vp9_bit_depth < 10 {
            conditions.push(le("VideoBitDepth", d.vp9_bit_depth));
        }
        if !conditions.is_empty() {
            out.push(json!({"Type": "Video", "Codec": codec, "Conditions": conditions}));
        }
    }
    // A codec the app converts is offered at any width: the app, not the TV, decodes it.
    for &(codec, channels) in &d.audio_channels {
        if channels > 0 && !lists(d.converted_audio, codec) {
            out.push(json!({"Type": "VideoAudio", "Codec": codec, "Conditions": [le("AudioChannels", channels)]}));
        }
    }
    out.extend(receiver_rows(d).into_iter().map(|(codec, conditions)| {
        json!({"Type": "VideoAudio", "Codec": codec, "Conditions": conditions})
    }));
    out
}

/// The part of `PlaybackInfoResponse` this client reads.
#[derive(Deserialize, Default, Debug)]
#[serde(rename_all = "PascalCase", default)]
pub struct Response {
    /// Set when the server will not play the item (`NotAllowed`, `NoCompatibleStream`,
    /// `RateLimitExceeded`).
    pub error_code: Option<String>,
    pub media_sources: Vec<Source>,
}

#[derive(Deserialize, Default, Debug)]
#[serde(rename_all = "PascalCase", default)]
pub struct Source {
    pub id: String,
    pub supports_direct_play: bool,
    pub transcoding_url: Option<String>,
    /// A live source the server has opened (`autoOpenLiveStream`): what closes it.
    pub live_stream_id: Option<String>,
}

/// The server's verdict for one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub direct_play: bool,
    /// The server's progressive stream, relative to its base (`/videos/{id}/stream.mkv?...`).
    pub url: Option<String>,
    /// The server would re-encode the picture: a codec, size or bitrate it will not send as it is,
    /// or a subtitle it has to burn in. Whether it may is the user's policy ([`Self::under`]).
    pub video_encode: bool,
    /// The server would re-encode the sound, where the user's policy lets it.
    pub audio_encode: bool,
    /// The server's `TranscodeReasons`, as it named them: why it would not direct play.
    pub reasons: Vec<String>,
}

/// What asking the server for its verdict gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Verdict(Verdict),
    /// The server will not play the item: its `ErrorCode`.
    Refused(String),
    /// Nothing to go by: no answer, or one with this HTTP status that carries no verdict.
    NoVerdict(Option<u16>),
}

#[cfg(test)]
impl Outcome {
    pub fn verdict(self) -> Option<Verdict> {
        match self {
            Outcome::Verdict(v) => Some(v),
            Outcome::Refused(_) | Outcome::NoVerdict(_) => None,
        }
    }
}

/// Transcode reasons that re-encode the picture. Jellyfin lists them in the URL's
/// `TranscodeReasons`; a burned-in subtitle and a bitrate over the limit both mean a new picture.
const VIDEO_REASONS: [&str; 15] = [
    "VideoCodecNotSupported", "VideoProfileNotSupported", "VideoLevelNotSupported",
    "VideoResolutionNotSupported", "VideoBitDepthNotSupported", "VideoFramerateNotSupported",
    "RefFramesNotSupported", "AnamorphicVideoNotSupported", "InterlacedVideoNotSupported",
    "VideoBitrateNotSupported", "ContainerBitrateExceedsLimit", "SubtitleCodecNotSupported",
    "VideoRangeTypeNotSupported", "VideoCodecTagNotSupported", "UnknownVideoStreamInfo",
];
const AUDIO_REASONS: [&str; 7] = [
    "AudioCodecNotSupported", "AudioChannelsNotSupported", "AudioProfileNotSupported",
    "AudioSampleRateNotSupported", "AudioBitrateNotSupported", "AudioBitDepthNotSupported",
    "SecondaryAudioNotSupported",
];

/// What the user's policy lets the server encode. A stream the server may not encode is copied as
/// it is, whatever its transcode reasons said (Jellyfin's `EncodingHelper::TryStreamCopy`: "force
/// stream copy, regardless of whether it will be compatible or not"), so the verdict must not
/// promise a new picture or sound the server will never make; [`Verdict::under`] applies it and
/// names the one encode that stays asked for, to be refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoders {
    pub video: bool,
    pub audio: bool,
}

impl Encoders {
    pub const ALL: Encoders = Encoders { video: true, audio: true };
}

impl Verdict {
    /// What comes of this verdict where the server may encode only `may`: a copy in place of each
    /// encode it may not make. A picture too deep for this device keeps its need of one, since the
    /// player checks a file's codec and size itself but leaves its bit depth to the server.
    pub fn under(mut self, may: Encoders) -> Self {
        self.video_encode &= may.video || self.reasons.iter().any(|r| r == "VideoBitDepthNotSupported");
        self.audio_encode &= may.audio;
        self
    }

    /// Was this verdict read for the audio track `audio_index`? Its stream names the track the server
    /// negotiated it for (the one chosen when playback began), so after an audio switch it says
    /// nothing about the new one.
    pub fn is_for_audio(&self, audio_index: Option<i64>) -> bool {
        let named = self.url.as_deref().and_then(|u| super::paths::query_value(u, "AudioStreamIndex"));
        named.and_then(|v| v.parse().ok()) == audio_index
    }

    /// What the server will re-encode, (picture, sound), for a request carrying `audio_index`: the
    /// picture's verdict holds for every track, the sound's only for the track it was read for.
    pub fn encodes_for_audio(&self, audio_index: Option<i64>) -> (bool, bool) {
        (self.video_encode, self.audio_encode && self.is_for_audio(audio_index))
    }
}

/// The verdict for the source `media_source_id`, else the first one.
pub fn verdict(r: &Response, media_source_id: Option<&str>) -> Option<Verdict> {
    let s = media_source_id
        .and_then(|id| r.media_sources.iter().find(|s| s.id.eq_ignore_ascii_case(id)))
        .or_else(|| r.media_sources.first())?;
    let url = s.transcoding_url.clone().filter(|u| !u.is_empty());
    let reasons = url.as_deref().map(|u| super::paths::query_list(u, "TranscodeReasons")).unwrap_or_default();
    let has = |set: &[&str]| reasons.iter().any(|r| set.contains(&r.as_str()));
    Some(Verdict {
        direct_play: s.supports_direct_play,
        video_encode: !s.supports_direct_play && has(&VIDEO_REASONS),
        audio_encode: !s.supports_direct_play && has(&AUDIO_REASONS),
        url,
        reasons,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jellyfin::paths::with_param;
    use plx_os::devcaps::ReceiverAdmission;

    #[test]
    fn a_verdict_is_for_the_audio_track_its_stream_names() {
        let verdict = |url: &str| Verdict { direct_play: false, url: Some(url.into()), video_encode: false, audio_encode: true, reasons: vec![] };
        let v = verdict("/v/stream.mkv?MediaSourceId=s&AudioStreamIndex=1");
        assert!(v.is_for_audio(Some(1)));
        assert!(!v.is_for_audio(Some(2)), "an audio switch");
        assert!(!v.is_for_audio(None));
        assert!(!verdict("/v/stream.mkv?MediaSourceId=s").is_for_audio(Some(1)), "a stream that names no track");
        let both = Verdict { video_encode: true, ..v };
        assert_eq!(both.encodes_for_audio(Some(1)), (true, true));
        assert_eq!(both.encodes_for_audio(Some(2)), (true, false), "the picture's verdict outlives an audio switch");
    }

    fn device() -> Device<'static> {
        Device {
            video: vec!["h264", "hevc"],
            max_w: 3840,
            max_h: 2176,
            rows: vec![],
            vp9_bit_depth: 8,
            audio: "aac,ac3,eac3",
            audio_channels: vec![],
            converted_audio: "",
            receiver: ReceiverAdmission::NONE,
            audio_target: "aac",
        }
    }

    const DTS_CORE: ReceiverAdmission = ReceiverAdmission { dts_core: true, ..ReceiverAdmission::NONE };
    const HBR: ReceiverAdmission = ReceiverAdmission { hbr: true, hbr_dts: true, ..ReceiverAdmission::NONE };

    /// The `CodecProfiles` row for `codec`'s audio, if any.
    fn audio_row(p: &Value, codec: &str) -> Option<Value> {
        p["CodecProfiles"].as_array().unwrap().iter().find(|r| r["Type"] == "VideoAudio" && r["Codec"] == codec).cloned()
    }

    /// Receiver passthrough offers DTS for direct play at 48 kHz only, and adds nothing where the
    /// TV or the app already takes DTS at any rate.
    #[test]
    fn receiver_offers_48k_dts_only_where_nothing_else_takes_it() {
        let p = device_profile(&Device { receiver: DTS_CORE, ..device() });
        assert_eq!(p["DirectPlayProfiles"][0]["AudioCodec"], "aac,ac3,eac3,dts");
        assert!(p["TranscodingProfiles"][0]["AudioCodec"].as_str().unwrap().split(',').all(|c| c != "dts"));
        let row = audio_row(&p, "dts").expect("a dts row");
        assert_eq!(row["Conditions"][0]["Value"], "8");
        assert_eq!(row["Conditions"][1]["Property"], "AudioSampleRate");
        assert_eq!(row["Conditions"][1]["Condition"], "Equals");
        assert_eq!(row["Conditions"][1]["Value"], "48000");
        assert!(audio_row(&p, "truehd").is_none(), "the DTS core path takes no TrueHD");
        for d in [Device { receiver: DTS_CORE, audio: "aac,ac3,eac3,dts", ..device() },
                  Device { receiver: DTS_CORE, converted_audio: converted_audio(), ..device() }] {
            let p = device_profile(&d);
            let listed = p["DirectPlayProfiles"][0]["AudioCodec"].as_str().unwrap().to_string();
            assert_eq!(listed.split(',').filter(|c| *c == "dts").count(), 1, "{listed}");
            assert!(!p["CodecProfiles"].as_array().unwrap().iter()
                .any(|r| r["Codec"] == "dts" && r["Conditions"].to_string().contains("AudioSampleRate")));
        }
    }

    /// High-bitrate eARC offers DTS-HD at 48, 96 or 192 kHz and TrueHD up to 8 channels for direct play,
    /// never as something the server encodes to.
    #[test]
    fn high_bitrate_earc_offers_dts_hd_and_truehd() {
        let p = device_profile(&Device { receiver: HBR, ..device() });
        assert_eq!(p["DirectPlayProfiles"][0]["AudioCodec"], "aac,ac3,eac3,dts,truehd");
        assert!(p["TranscodingProfiles"][0]["AudioCodec"].as_str().unwrap().split(',').all(|c| c != "dts" && c != "truehd"));
        let dts = audio_row(&p, "dts").expect("a dts row");
        assert_eq!(dts["Conditions"][1]["Condition"], "EqualsAny");
        assert_eq!(dts["Conditions"][1]["Value"], "48000|96000|192000");
        assert_eq!(dts["Conditions"][2]["Property"], "AudioProfile", "plain DTS goes to the receiver only on the core path");
        let truehd = audio_row(&p, "truehd").expect("a truehd row");
        assert_eq!(truehd["Conditions"].as_array().unwrap().len(), 1);
        assert_eq!(truehd["Conditions"][0]["Property"], "AudioChannels");
        assert_eq!(truehd["Conditions"][0]["Value"], "8");
        // webOS 26 carries TrueHD alone.
        let p = device_profile(&Device { receiver: ReceiverAdmission { hbr_dts: false, ..HBR }, ..device() });
        assert_eq!(p["DirectPlayProfiles"][0]["AudioCodec"], "aac,ac3,eac3,truehd");
        assert!(audio_row(&p, "dts").is_none());
        // The app converting TrueHD already offers it at any width.
        let p = device_profile(&Device { receiver: HBR, converted_audio: converted_audio(), ..device() });
        let listed = p["DirectPlayProfiles"][0]["AudioCodec"].as_str().unwrap().to_string();
        assert_eq!(listed.split(',').filter(|c| *c == "truehd").count(), 1, "{listed}");
        assert!(audio_row(&p, "truehd").is_none());
    }

    /// "Convert audio: on the TV" offers the converted codecs for direct play, and the transcoding
    /// profile, which the server encodes to, stays the device's own.
    #[test]
    fn converted_audio_is_offered_for_direct_play_only() {
        let converted = converted_audio();
        let p = device_profile(&Device { converted_audio: converted, ..device() });
        assert_eq!(p["DirectPlayProfiles"][0]["AudioCodec"], format!("aac,ac3,eac3,{converted}"));
        assert_eq!(p["TranscodingProfiles"][0]["AudioCodec"], "aac,ac3,eac3");
        for codec in converted.split(',') {
            assert!(plx_os::devcaps::tv_convertible(codec), "{codec} is one the app converts");
        }
    }

    /// Every codec the app converts is offered, so the two lists cannot drift apart.
    #[test]
    fn the_converted_list_covers_what_the_app_converts() {
        let offered: Vec<&str> = converted_audio().split(',').collect();
        for codec in plx_os::devcaps::TV_CONVERTED_AUDIO_CODECS.split(',').filter(|c| *c != "pcm") {
            assert!(offered.contains(&codec), "{codec} is converted by the app but not offered");
        }
        assert!(offered.contains(&"pcm_s24le") && !offered.contains(&"pcm"));
    }

    /// A set whose table lists DTS gets it once, in the TV's own place: converting changes nothing for it.
    #[test]
    fn a_set_that_lists_dts_offers_it_once() {
        let d = Device { audio: "aac,ac3,eac3,dts", converted_audio: converted_audio(), ..device() };
        let listed = device_profile(&d)["DirectPlayProfiles"][0]["AudioCodec"].as_str().unwrap().to_string();
        assert!(listed.starts_with("aac,ac3,eac3,dts,"), "{listed}");
        assert_eq!(listed.split(',').filter(|c| *c == "dts").count(), 1, "{listed}");
    }

    /// A TV that decodes FLAC, Opus and Vorbis itself lists them once for direct play, and the server
    /// is still never asked to encode to them.
    #[test]
    fn audio_the_tv_decodes_itself_is_direct_play_and_never_a_transcode_target() {
        let d = Device { audio: "aac,ac3,eac3,flac,opus,vorbis", converted_audio: converted_audio(), ..device() };
        let p = device_profile(&d);
        assert_eq!(
            p["DirectPlayProfiles"][0]["AudioCodec"],
            "aac,ac3,eac3,flac,opus,vorbis,truehd,alac,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_bluray,pcm_dvd,dts"
        );
        assert_eq!(p["TranscodingProfiles"][0]["AudioCodec"], "aac,ac3,eac3");
        let p = device_profile(&Device { audio: "aac,ac3,eac3,flac,opus,vorbis", ..device() });
        assert_eq!(p["DirectPlayProfiles"][0]["AudioCodec"], "aac,ac3,eac3,flac,opus,vorbis");
    }

    /// The widest layout a codec the TV decodes may carry is part of the profile, so the server
    /// encodes a track wider than the set takes (Opus 5.1 on a set that takes stereo Opus) instead
    /// of answering direct play for a file the player then refuses. A codec the app converts itself
    /// has no bound: the app takes it at any width.
    #[test]
    fn a_codecs_channel_ceiling_is_a_video_audio_profile() {
        let bounds = |d: &Device<'_>| -> Vec<(String, String)> {
            device_profile(d)["CodecProfiles"].as_array().unwrap().iter()
                .filter(|p| p["Type"] == "VideoAudio")
                .map(|p| (p["Codec"].as_str().unwrap().into(), p["Conditions"][0]["Value"].as_str().unwrap().into()))
                .collect()
        };
        let d = Device {
            audio: "aac,ac3,eac3,dts,opus",
            audio_channels: vec![("aac", 6), ("dts", 2), ("opus", 2)],
            ..device()
        };
        assert_eq!(bounds(&d), [("aac".into(), "6".into()), ("dts".into(), "2".into()), ("opus".into(), "2".into())]);
        let profile = device_profile(&d);
        let aac = profile["CodecProfiles"].as_array().unwrap().iter().find(|p| p["Codec"] == "aac").unwrap();
        assert_eq!(aac["Conditions"][0], json!({"Condition": "LessThanEqual", "Property": "AudioChannels", "Value": "6", "IsRequired": false}));
        let converted = Device { converted_audio: converted_audio(), ..d };
        assert_eq!(bounds(&converted), [("aac".into(), "6".into())], "opus and dts convert on the TV at any width");
    }

    #[test]
    fn the_profile_names_the_devices_codecs_and_its_subtitles() {
        let p = device_profile(&device());
        assert_eq!(p["DirectPlayProfiles"][0]["VideoCodec"], "h264,hevc");
        assert_eq!(p["DirectPlayProfiles"][0]["AudioCodec"], "aac,ac3,eac3");
        let t = &p["TranscodingProfiles"][0];
        assert_eq!((t["Container"].as_str(), t["Protocol"].as_str()), (Some("mkv"), Some("http")));
        assert_eq!(t["AudioCodec"], "aac,ac3,eac3");
        assert_eq!(t["CopyTimestamps"], COPY_TIMESTAMPS);
        assert_eq!(p["CodecProfiles"][0]["Conditions"][0]["Value"], "3840");
        let subs: Vec<&str> = p["SubtitleProfiles"].as_array().unwrap().iter().filter_map(|s| s["Format"].as_str()).collect();
        assert!(subs.contains(&"srt") && subs.contains(&"ass"));
        let h264_only = device_profile(&Device { video: vec!["h264"], ..device() });
        assert_eq!(h264_only["TranscodingProfiles"][0]["VideoCodec"], "h264");
    }

    /// An AV1 row puts av1 in both lists (direct play, and a copy lane after the h264 encode
    /// target), with no bit-depth cap: 10-bit AV1 direct-plays. A row tighter than the shared
    /// bound scopes its own limit to that codec; one as roomy adds nothing.
    #[test]
    fn av1_and_vp9_rows_are_offered_with_their_own_bounds() {
        let p = device_profile(&Device {
            video: vec!["h264", "hevc", "vp9", "av1"],
            rows: vec![("vp9", 3840, 2176), ("av1", 1920, 1080)],
            ..device()
        });
        assert_eq!(p["DirectPlayProfiles"][0]["VideoCodec"], "h264,hevc,vp9,av1");
        assert_eq!(p["TranscodingProfiles"][0]["VideoCodec"], "h264,hevc,vp9,av1");
        let profiles = p["CodecProfiles"].as_array().unwrap();
        let scoped = |c: &str| profiles.iter().find(|x| x["Codec"] == c).cloned();
        let av1 = scoped("av1").expect("a tighter AV1 row is scoped");
        let props: Vec<(&str, &str)> = av1["Conditions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["Property"].as_str().unwrap(), c["Value"].as_str().unwrap()))
            .collect();
        assert_eq!(props, [("Width", "1920"), ("Height", "1080")], "no bit-depth cap on AV1");
        let vp9 = scoped("vp9").expect("8-bit VP9 is capped");
        assert_eq!(vp9["Conditions"].as_array().unwrap().len(), 1);
        assert_eq!(vp9["Conditions"][0]["Property"], "VideoBitDepth");
        assert_eq!(vp9["Conditions"][0]["Value"], "8");

        let roomy = device_profile(&Device {
            video: vec!["h264", "hevc", "av1"],
            rows: vec![("av1", 4096, 2304)],
            ..device()
        });
        assert_eq!(roomy["CodecProfiles"].as_array().unwrap().len(), 1, "a roomier row adds nothing");
        let unlisted = device_profile(&Device { rows: vec![("av1", 1920, 1080)], ..device() });
        assert_eq!(unlisted["CodecProfiles"].as_array().unwrap().len(), 1, "no row for a codec not listed");
    }

    /// The server's choice for one subtitle track, as Jellyfin's `StreamBuilder.GetSubtitleProfile`
    /// makes it for a direct play: an embedded track takes the first `Embed` profile whose format is
    /// its codec (any case) and whose text-ness is its own; any track takes an `External` profile of
    /// its format; anything else is burned in (`Encode`, the reason `SubtitleCodecNotSupported`).
    fn server_method(profile: &Value, codec: &str, external: bool) -> &'static str {
        let text = |f: &str| TEXT_SUBTITLES.contains(&f.to_ascii_lowercase().as_str());
        let profiles = profile["SubtitleProfiles"].as_array().unwrap();
        let matches = |method: &str| {
            profiles.iter().any(|p| {
                let f = p["Format"].as_str().unwrap();
                p["Method"] == method && f.eq_ignore_ascii_case(codec) && text(f) == text(codec)
            })
        };
        if !external && matches("Embed") {
            "Embed"
        } else if matches("External") {
            "External"
        } else {
            "Encode"
        }
    }

    /// #49: a film with an embedded VobSub track was burned in and re-encoded, because the profile
    /// offered no picture format. Every embedded picture track, in the codec names Jellyfin reports
    /// (`PGSSUB`, `dvdsub`, `DVBSUB`), is now the player's to draw, so the film plays as it is; an
    /// external picture file, which the app does not read, is still the server's to burn.
    #[test]
    fn an_embedded_picture_subtitle_plays_as_it_is_and_an_external_one_is_burned() {
        let p = device_profile(&device());
        for codec in ["dvdsub", "PGSSUB", "pgssub", "DVBSUB"] {
            assert_eq!(server_method(&p, codec, false), "Embed", "embedded {codec}");
            assert_eq!(server_method(&p, codec, true), "Encode", "external {codec}");
        }
        assert_eq!(server_method(&p, "subrip", false), "Embed");
        assert_eq!(server_method(&p, "srt", true), "External");
        // The player knows a picture track by its model codec (`image_codec_badge`).
        let model: Vec<String> = IMAGE_SUBTITLES.iter().map(|f| crate::jellyfin::translate::codec_name(f)).collect();
        assert_eq!(model, ["pgs", "vobsub", "dvbsub"]);
    }

    #[test]
    fn the_verdict_reads_the_sources_answer_and_its_reasons() {
        let r: Response = serde_json::from_str(r#"{"MediaSources":[
            {"Id":"a","SupportsDirectPlay":true},
            {"Id":"b","SupportsDirectPlay":false,"TranscodingUrl":"/videos/x/stream.mkv?DeviceId=d&PlaySessionId=s1&TranscodeReasons=SubtitleCodecNotSupported,AudioCodecNotSupported"}],
            "PlaySessionId":"s1"}"#).unwrap();
        let a = verdict(&r, None).unwrap();
        assert!(a.direct_play && a.url.is_none() && !a.video_encode);
        let b = verdict(&r, Some("B")).unwrap();
        assert!(!b.direct_play && b.video_encode && b.audio_encode);
        let r: Response = serde_json::from_str(r#"{"MediaSources":[{"Id":"c","SupportsDirectPlay":false,
            "TranscodingUrl":"/videos/x/stream.mkv?TranscodeReasons=ContainerNotSupported"}]}"#).unwrap();
        let c = verdict(&r, None).unwrap();
        assert!(!c.direct_play && !c.video_encode && !c.audio_encode, "a remux copies both");
        assert_eq!(c.reasons, ["ContainerNotSupported"], "the server's reasons are kept for the log");
    }

    /// Jellyfin writes the list's commas as `%2C` when it escapes the URL; read as one name it
    /// matched no reason, so a picture or sound re-encode went unnoticed.
    #[test]
    fn reasons_the_server_escaped_are_still_read() {
        let r: Response = serde_json::from_str(r#"{"MediaSources":[{"Id":"e","SupportsDirectPlay":false,
            "TranscodingUrl":"/videos/x/stream.mkv?TranscodeReasons=VideoCodecNotSupported%2CAudioCodecNotSupported"}]}"#).unwrap();
        let v = verdict(&r, None).unwrap();
        assert_eq!(v.reasons, ["VideoCodecNotSupported", "AudioCodecNotSupported"]);
        assert!(v.video_encode && v.audio_encode);
    }

    /// The C1's AV1 failure: the server named a video reason, but the user may not transcode video,
    /// so it copied the AV1 picture while the player expected H.264. A stream the policy forbids
    /// encoding is a copy.
    #[test]
    fn a_stream_the_user_may_not_encode_is_copied_whatever_the_reasons() {
        let r: Response = serde_json::from_str(r#"{"MediaSources":[{"Id":"m","SupportsDirectPlay":false,
            "TranscodingUrl":"/videos/x/stream.mkv?VideoCodec=h264,hevc&TranscodeReasons=VideoCodecNotSupported,AudioCodecNotSupported"}]}"#).unwrap();
        let v = verdict(&r, None).unwrap().under(Encoders { video: false, audio: true });
        assert!(!v.direct_play && !v.video_encode && v.audio_encode);
        let a = verdict(&r, None).unwrap().under(Encoders { video: true, audio: false });
        assert!(a.video_encode && !a.audio_encode);
    }

    /// Depth is the one thing the player leaves to the server, so a picture too deep is no copy.
    #[test]
    fn a_picture_too_deep_still_needs_its_encode() {
        let r: Response = serde_json::from_str(r#"{"MediaSources":[{"Id":"m","SupportsDirectPlay":false,
            "TranscodingUrl":"/videos/x/stream.mkv?TranscodeReasons=VideoBitDepthNotSupported"}]}"#).unwrap();
        assert!(verdict(&r, None).unwrap().under(Encoders { video: false, audio: true }).video_encode);
    }

    #[test]
    fn a_param_is_set_once_whatever_its_case() {
        let u = with_param("/videos/x/stream.mkv?PlaySessionId=srv&a=1", "playSessionId", "ours");
        assert_eq!(u, "/videos/x/stream.mkv?a=1&playSessionId=ours");
        assert_eq!(with_param("/v", "k", "1"), "/v?k=1");
    }
}

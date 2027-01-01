//! A transcode request in the app's terms (`plx_plex::plex::TranscodeSpec`) as a Jellyfin stream.
//!
//! The player asks for a transcode when its device profile says the file will not play as it is:
//! a container it cannot pull (REMUX: copy the codecs into Matroska, convert only what it cannot
//! decode), or a codec, size or rate it cannot take (RE-ENCODE). Jellyfin serves both from the
//! same progressive route, `/Videos/{id}/stream.mkv`, deciding per track from two things this
//! module sends: the codec list (copy a track whose codec is listed, else encode to the first) and
//! whether a copy is allowed at all.
//!
//! The answer the player builds its decoder from is the codec each track will ARRIVE in, so the
//! decision here names exactly what the request makes the server send: a copied track keeps its
//! codec, an encoded video is H.264 (an encoder every Jellyfin server has; HEVC encoding is off by
//! default there), and an encoded audio track is the device's first audio target.
//!
//! Jellyfin's HLS is not offered: the player's segmented route is built for Plex's playlist shape
//! and credential, so a request for it is refused and the player keeps to the progressive stream.

use super::paths::{append_param, without_param, SubtitleDelivery, Transcode};
use super::playback_info::{Encoders, Verdict};
use super::time::ms_to_ticks;
use plx_plex::plex::{Ceiling, Media, MediaContainer, Metadata, Stream, TranscodeDelivery, TranscodeOffset, TranscodeSource, TranscodeSpec, TranscodeSubtitles};

/// What the device takes, read once per request from its capability table.
#[derive(Clone, Copy)]
pub struct Device<'a> {
    /// Its capability table: the video codecs it decodes, which a server may copy, and each one's
    /// largest frame.
    pub caps: &'a plx_os::devcaps::Caps,
    /// The audio codec the server encodes to.
    pub audio_target: &'a str,
    /// Whether the device decodes this audio codec at this channel count.
    pub audio_ok: &'a dyn Fn(&str, i64, i64) -> bool,
    /// The server's verdict asks for a re-encode of the picture or the sound
    /// ([`super::playback_info::Verdict::under`]): the decision must not claim a copy the stream will
    /// not carry.
    pub force_video_encode: bool,
    pub force_audio_encode: bool,
    /// What the user's policy lets the server encode ([`super::playback_info::Encoders`]). A
    /// stream it may not encode arrives copied, whatever was asked for.
    pub encoders: Encoders,
}

impl Device<'_> {
    fn decodes_video(&self, codec: &str, width: i64, height: i64) -> bool {
        let (w, h) = self.caps.raster_bound(codec);
        plx_plex::plex::direct_play_video_codecs(self.caps).contains(&codec) && width <= i64::from(w) && height <= i64::from(h)
    }
}

/// The encoder Jellyfin always has.
const VIDEO_TARGET: &str = "h264";

/// A planned transcode: the query for the stream and the decision the player reads.
pub struct Plan {
    pub media_source_id: String,
    pub video_codecs: String,
    pub audio_codecs: String,
    pub copy_video: bool,
    pub copy_audio: bool,
    pub audio_index: Option<i64>,
    pub subtitle: Option<SubtitleDelivery>,
    pub ceiling: Option<Ceiling>,
    pub start_ticks: i64,
    pub decision: MediaContainer,
    /// The server's own stream for this plan ([`server_url`]).
    pub server_url: Option<String>,
}

impl Plan {
    pub fn request<'a>(&'a self, item_id: &'a str, play_session_id: &'a str) -> Transcode<'a> {
        Transcode {
            item_id,
            media_source_id: &self.media_source_id,
            play_session_id,
            device_id: "",
            video_codecs: &self.video_codecs,
            audio_codecs: &self.audio_codecs,
            copy_video: self.copy_video,
            copy_audio: self.copy_audio,
            audio_index: self.audio_index,
            subtitle: self.subtitle,
            max_bitrate: self.ceiling.map(|c| c.max_kbps.saturating_mul(1000)),
            max_width: self.ceiling.map(|c| c.max_w),
            max_height: self.ceiling.map(|c| c.max_h),
            start_ticks: self.start_ticks,
        }
    }
}

fn unplayable(text: &str) -> MediaContainer {
    MediaContainer { general_decision_code: Some(2000), general_decision_text: text.into(), ..Default::default() }
}

pub fn hls_refusal() -> MediaContainer {
    unplayable("This server's streams are served as Matroska, not HLS.")
}

/// A live channel the server could not serve has no other cut to fall back to: the channel is what
/// failed, not the format.
pub fn live_refusal() -> MediaContainer {
    unplayable("The server could not start this channel.")
}

/// The server refused the item outright, naming why (`PlaybackInfoResponse.ErrorCode`). A user at
/// their stream limit gets the stream-limit code (2007): the player asks once more when the
/// playback before this one has ended.
pub fn playback_refusal(error_code: &str) -> MediaContainer {
    match error_code {
        "NotAllowed" => unplayable("This server's user is not allowed to play this."),
        "NoCompatibleStream" => unplayable("The server has no version of this that it can play on this TV."),
        "RateLimitExceeded" => MediaContainer {
            general_decision_code: Some(2007),
            ..unplayable("This server's user is already playing as many streams as the server allows.")
        },
        _ => unplayable(&format!("The server refused to play this ({error_code}).")),
    }
}

/// The refusal of a request that needs `kind` encoded where the server may only copy it. For video it
/// carries the player's code (4010), which words it for the viewer.
pub fn copy_refusal(kind: &str, codec: &str) -> MediaContainer {
    MediaContainer {
        transcode_decision_code: (kind == "video").then_some(4010),
        ..unplayable(&format!(
            "This play needs the {kind} ({codec}) converted, and this server's user may not transcode {kind}."
        ))
    }
}

pub fn is_hls(spec: &TranscodeSpec<'_>) -> bool {
    matches!(spec.contract.delivery, TranscodeDelivery::FixedHls { .. })
}

/// The library item a transcode is for. A live channel's session has no Jellyfin item, so none.
pub fn library_item<'a>(spec: &TranscodeSpec<'a>) -> Option<&'a str> {
    match spec.source {
        TranscodeSource::Library(item) => Some(item),
        TranscodeSource::Live(_) => None,
    }
}

/// The media source id a part key carries (`...&mediaSourceId=<id>`), as the server named it: every
/// path built from it encodes it again.
pub fn media_source_of(part_key: &str) -> Option<String> {
    super::paths::query_value(part_key, "mediaSourceId").filter(|v| !v.is_empty()).map(super::paths::decode_value)
}

/// Plan `spec` for item `m`: the version at `spec.media_index` (the player's `mediaIndex`), which a
/// seek or a change of quality asks for again, so a chosen version keeps playing.
pub fn plan(mut m: Metadata, spec: &TranscodeSpec<'_>, dev: &Device<'_>) -> Option<Plan> {
    if spec.media_index >= m.media.len() {
        return None;
    }
    m.media.swap(0, spec.media_index);
    m.media.truncate(1);
    let media = m.media.first_mut()?;
    media.part.truncate(1);
    let (bitrate, width, height) = (media.bitrate, media.width, media.height);
    let part = media.part.first_mut()?;
    let media_source_id = media_source_of(&part.key)?;
    let streams = std::mem::take(&mut part.stream);
    let (embed, burn) = match spec.subtitles {
        TranscodeSubtitles::None => (None, None),
        TranscodeSubtitles::Embedded(id) => (embedded_track(&streams, id), None),
        TranscodeSubtitles::Burn(id) => (None, super::translate::stream_index(id)),
    };
    let mut video = None;
    let mut audio = None;
    let audio_at = pick_audio(&streams, spec.audio_stream_id);
    for (n, s) in streams.into_iter().enumerate() {
        if s.stream_type == 1 && video.is_none() {
            video = Some(s);
        } else if Some(n) == audio_at {
            audio = Some(s);
        }
    }
    let c = &spec.contract;

    // A remux is a copy by definition. A re-encode still copies when the server may and the
    // source already fits: the device decodes it and it is inside the ceiling.
    // A server whose user may not encode copies the stream whatever it was asked for.
    let video_decodable = video.as_ref().is_some_and(|v| dev.decodes_video(&v.codec, width, height));
    let wants_encode = dev.force_video_encode || (!c.remux && (!video_decodable || c.no_video_copy));
    let fits = c.remux || c.ceiling.is_none_or(|ceil| ceil.admits(bitrate, width, height));
    let copy_video = video.is_some() && (!dev.encoders.video || (!wants_encode && fits));
    let audio_decodable = audio.as_ref().is_some_and(|a| (dev.audio_ok)(&a.codec, a.channels, a.sampling_rate));
    let copy_audio = audio.is_some() && (!dev.encoders.audio || (audio_decodable && !dev.force_audio_encode));
    let refusal = match (&video, &audio) {
        (Some(v), _) if !dev.encoders.video && (wants_encode || (!c.remux && burn.is_some())) => Some(copy_refusal("video", &v.codec)),
        (_, Some(a)) if copy_audio && !audio_decodable => Some(copy_refusal("audio", &a.codec)),
        _ => None,
    };
    let video_codecs = match &video {
        Some(v) if copy_video && v.codec != VIDEO_TARGET => format!("{},{VIDEO_TARGET}", v.codec),
        _ => VIDEO_TARGET.to_string(),
    };
    let audio_codecs = match &audio {
        Some(a) if copy_audio && a.codec != dev.audio_target => format!("{},{}", plx_os::devcaps::audio_codec_id(&a.codec), dev.audio_target),
        _ => dev.audio_target.to_string(),
    };
    let audio_index = audio.as_ref().map(|a| a.index);

    let subtitle = burn.map(SubtitleDelivery::Burn).or(embed.map(SubtitleDelivery::Embed));
    let start_ticks = match spec.offset {
        TranscodeOffset::Fresh => 0,
        TranscodeOffset::AtMicros(us) => ms_to_ticks(us / 1000),
    };

    // The decision: the part, with the streams as they will arrive. The chosen audio track is the
    // only audio stream, because the player reads the first one as the stream's audio.
    part.decision = "transcode".into();
    part.container = "mkv".into();
    // A source that lists no streams still arrives as the targets where the server may encode, so
    // the decision declares them; where it may not, the server copies an unknown codec.
    let unlisted = video.is_none() && audio.is_none();
    let declared = |s: Option<Stream>, kind, copied, target: &str, encodes| match s {
        Some(s) => Some(arriving(s, copied, target)),
        None if unlisted && encodes => Some(arriving(Stream { stream_type: kind, ..Default::default() }, false, target)),
        None => None,
    };
    part.stream = declared(video, 1, copy_video, VIDEO_TARGET, dev.encoders.video)
        .into_iter()
        .chain(declared(audio, 2, copy_audio, dev.audio_target, dev.encoders.audio))
        .collect();
    media.container = "mkv".into();

    Some(Plan {
        media_source_id,
        video_codecs,
        audio_codecs,
        copy_video,
        copy_audio,
        audio_index,
        subtitle,
        // A ceiling makes Jellyfin re-encode a source above it, so a copied stream carries none.
        ceiling: if copy_video { None } else { c.ceiling },
        start_ticks,
        decision: refusal.unwrap_or(MediaContainer { size: 1, total_size: 1, metadata: vec![m], ..Default::default() }),
        server_url: None,
    })
}

/// Does `dev` play `media` as it is: a container it pulls itself, a video codec it copies inside
/// that codec's frame bound ([`plx_os::devcaps::Caps::raster_bound`]), and the default audio track (`pick_audio`) it
/// decodes (the checks the device profile sends the server)?
/// Where it does not, the server converts the version and the stream it sends carries no
/// subtitle ([`super::translate::key_extracted_subtitles`]).
pub fn plays_as_is(media: &Media, dev: &Device<'_>) -> bool {
    let Some(part) = media.part.first() else { return false };
    super::playback_info::is_direct_container(&part.container)
        && part.stream.iter().find(|s| s.stream_type == 1)
            .is_some_and(|v| dev.decodes_video(&v.codec, media.width, media.height))
        && pick_audio(&part.stream, 0)
            .is_none_or(|n| { let a = &part.stream[n]; (dev.audio_ok)(&a.codec, a.channels, a.sampling_rate) })
}

/// The server's own stream (`Verdict::url`) with its subtitle replaced by `subtitle`, or none: the
/// server names no subtitle for a profile that draws text subtitles, and a re-encode shows only the
/// server's burn (#49).
pub fn server_stream(url: &str, subtitle: Option<SubtitleDelivery>) -> String {
    let mut url = without_param(&without_param(url, "SubtitleMethod"), "SubtitleStreamIndex");
    if let Some(s) = subtitle {
        append_param(&mut url, "SubtitleStreamIndex", &s.index().to_string());
        append_param(&mut url, "SubtitleMethod", s.method());
    }
    url
}

/// The server's own stream for `plan`, when it describes exactly what that stream carries: the same
/// copy and encode choices.
pub fn server_url(plan: &Plan, verdict: &Verdict) -> Option<String> {
    let same_choices = plan.copy_video == !verdict.video_encode && plan.copy_audio == !verdict.audio_encode;
    let url = verdict.url.as_deref().filter(|_| same_choices)?;
    Some(server_stream(url, plan.subtitle))
}

/// The Jellyfin stream index of the audio track a plan for `spec` carries from `m`, which a plan
/// answers itself ([`Plan::audio_index`]); a verdict read for another track does not apply to it.
pub fn carried_audio(m: &Metadata, spec: &TranscodeSpec<'_>) -> Option<i64> {
    let streams = &m.media.get(spec.media_index)?.part.first()?.stream;
    pick_audio(streams, spec.audio_stream_id).map(|n| streams[n].index)
}

/// The index of the subtitle a remux carries for the app to draw: the track asked for (`id`), when
/// it is one of the file's own and no extracted file stands in for it
/// ([`super::translate::key_extracted_subtitles`]).
fn embedded_track(streams: &[Stream], id: i64) -> Option<i64> {
    let track = streams.iter().find(|s| id != 0 && s.id == id && s.stream_type == 3)?;
    track.key.is_empty().then_some(track.index)
}

/// The position of the audio track to carry: the one asked for, else the selected one, else the
/// first.
fn pick_audio(streams: &[Stream], asked: i64) -> Option<usize> {
    let audio = || streams.iter().enumerate().filter(|(_, s)| s.stream_type == 2);
    audio()
        .find(|(_, s)| asked > 0 && s.id == asked)
        .or_else(|| audio().find(|(_, s)| s.selected == 1))
        .or_else(|| audio().next())
        .map(|(n, _)| n)
}

fn arriving(mut s: Stream, copied: bool, target: &str) -> Stream {
    s.decision = if copied { "copy" } else { "transcode" }.into();
    if !copied {
        s.codec = target.into();
    }
    s
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use super::super::translate::stream_id;
    use plx_plex::plex::{AudioEnhancements, EncodeContract, Media, MediaPart};

    fn stream(index: i64, kind: i64, codec: &str, channels: i64, selected: bool) -> Stream {
        Stream {
            id: stream_id(index),
            index,
            stream_type: kind,
            codec: codec.into(),
            channels,
            selected: i64::from(selected),
            ..Default::default()
        }
    }

    fn item(video: &str, audios: &[(&str, i64)]) -> Metadata {
        let mut streams = vec![stream(0, 1, video, 0, true)];
        for (n, (codec, ch)) in audios.iter().enumerate() {
            streams.push(stream(n as i64 + 1, 2, codec, *ch, n == 0));
        }
        streams.push(stream(9, 3, "pgs", 0, false));
        Metadata {
            rating_key: "abc".into(),
            media: vec![Media {
                bitrate: 8000,
                width: 1920,
                height: 1080,
                part: vec![MediaPart {
                    key: "/Videos/abc/stream.avi?static=true&mediaSourceId=ms1".into(),
                    stream: streams,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    pub(crate) fn spec(remux: bool, ceiling: Option<Ceiling>) -> TranscodeSpec<'static> {
        static ASSUMED: std::sync::OnceLock<plx_os::devcaps::Caps> = std::sync::OnceLock::new();
        TranscodeSpec {
            caps: ASSUMED.get_or_init(plx_os::devcaps::Caps::assumed),
            source: TranscodeSource::Library("abc"),
            session: "s1",
            encoder_session: "s1",
            contract: EncodeContract {
                remux,
                delivery: TranscodeDelivery::ProgressiveMkv,
                no_video_copy: false,
                ceiling,
                audio: AudioEnhancements::NONE,
            },
            media_index: 0,
            audio_stream_id: 0,
            subtitles: TranscodeSubtitles::None,
            offset: TranscodeOffset::Fresh,
        }
    }

    fn device() -> Device<'static> {
        // HEVC to 4K, h264 to 1080p: each codec's own frame bound.
        static CAPS: std::sync::LazyLock<plx_os::devcaps::Caps> = std::sync::LazyLock::new(|| plx_os::devcaps::Caps {
            hevc_max: (3840, 2160),
            video_ceiling: [("h264".to_owned(), (1920, 1080))].into(),
            ..plx_os::devcaps::Caps::assumed()
        });
        static OK: fn(&str, i64, i64) -> bool = |c, ch, _| matches!(c, "ac3" | "eac3" | "aac") && ch <= 6;
        Device { caps: &CAPS, audio_target: "ac3", audio_ok: &OK, force_video_encode: false, force_audio_encode: false, encoders: Encoders::ALL }
    }

    fn codecs(p: &Plan) -> Vec<(i64, String, String)> {
        p.decision.metadata[0].media[0].part[0]
            .stream
            .iter()
            .map(|s| (s.stream_type, s.codec.clone(), s.decision.clone()))
            .collect()
    }

    #[test]
    fn a_remux_copies_the_video_and_converts_audio_the_tv_cannot_decode() {
        let p = plan(item("hevc", &[("truehd", 8)]), &spec(true, None), &device()).unwrap();
        assert!(p.copy_video && !p.copy_audio);
        assert_eq!((p.video_codecs.as_str(), p.audio_codecs.as_str()), ("hevc,h264", "ac3"));
        assert_eq!(
            codecs(&p),
            [(1, "hevc".into(), "copy".into()), (2, "ac3".into(), "transcode".into())]
        );
        assert_eq!(p.media_source_id, "ms1");
        assert_eq!(p.decision.metadata[0].media[0].part[0].decision, "transcode");
    }

    /// A source that lists no streams (an RTP `.strm`) is still encoded to the targets the query
    /// names, so the decision declares them and the Load describes what arrives, not a default.
    #[test]
    fn a_source_without_streams_is_declared_as_the_targets() {
        let mut m = item("hevc", &[]);
        m.media[0].part[0].stream.clear();
        let p = plan(m, &spec(false, None), &device()).unwrap();
        assert_eq!(
            codecs(&p),
            [(1, "h264".into(), "transcode".into()), (2, "ac3".into(), "transcode".into())]
        );
    }

    /// Where the server may not encode, it copies the unknown source: nothing is claimed for it.
    #[test]
    fn a_source_without_streams_is_not_declared_where_the_server_copies() {
        let mut m = item("hevc", &[]);
        m.media[0].part[0].stream.clear();
        let mut dev = device();
        dev.encoders = Encoders { video: false, audio: false };
        let p = plan(m, &spec(false, None), &dev).unwrap();
        assert!(codecs(&p).is_empty());
    }

    /// The version asked for by its position (`mediaIndex`) is the one transcoded, every time it
    /// is asked (a seek or a change of quality asks again); a position past the item's versions
    /// plans nothing rather than another version.
    #[test]
    fn the_version_at_the_media_index_is_the_one_transcoded() {
        let two = || {
            let mut m = item("hevc", &[("truehd", 8)]);
            m.media.extend(item("hevc", &[("truehd", 8)]).media);
            m.media[1].part[0].key = "/Videos/abc/stream.mkv?static=true&mediaSourceId=ms2".into();
            m
        };
        let at = |i: usize| TranscodeSpec { media_index: i, ..spec(true, None) };
        assert_eq!(plan(two(), &at(0), &device()).unwrap().media_source_id, "ms1");
        assert_eq!(plan(two(), &at(1), &device()).unwrap().media_source_id, "ms2");
        assert!(plan(two(), &at(2), &device()).is_none());
    }

    #[test]
    fn a_codec_the_tv_cannot_decode_is_encoded_to_h264() {
        let p = plan(item("mpeg4", &[("ac3", 6)]), &spec(false, None), &device()).unwrap();
        assert!(!p.copy_video && p.copy_audio);
        assert_eq!((p.video_codecs.as_str(), p.audio_codecs.as_str()), ("h264", "ac3"));
        assert_eq!(codecs(&p), [(1, "h264".into(), "transcode".into()), (2, "ac3".into(), "copy".into())]);
    }

    /// The server said it re-encodes (a bitrate limit, a subtitle to burn in): the decision names
    /// what arrives, not what the device could have taken.
    #[test]
    fn the_servers_encode_overrides_a_copy() {
        let dev = Device { force_video_encode: true, force_audio_encode: true, ..device() };
        let p = plan(item("hevc", &[("ac3", 6)]), &spec(false, None), &dev).unwrap();
        assert!(!p.copy_video && !p.copy_audio);
        assert_eq!(codecs(&p), [(1, "h264".into(), "transcode".into()), (2, "ac3".into(), "transcode".into())]);
        assert_eq!(p.server_url, None, "the plan alone never names a server stream");
    }

    /// The C1's AV1 failure: the server said it would encode the picture, but its user may not
    /// transcode video, so it copied the AV1 source. The decision names the copy the stream carries.
    #[test]
    fn a_server_that_may_not_encode_video_copies_it() {
        let caps = plx_os::devcaps::Caps { av1: true, ..plx_os::devcaps::Caps::assumed() };
        let dev = Device {
            caps: &caps,
            force_audio_encode: true,
            encoders: Encoders { video: false, audio: true },
            ..device()
        };
        let p = plan(item("av1", &[("opus", 8)]), &spec(false, None), &dev).unwrap();
        assert!(p.copy_video && !p.copy_audio);
        assert_eq!(codecs(&p), [(1, "av1".into(), "copy".into()), (2, "ac3".into(), "transcode".into())]);
        let low = Ceiling { max_kbps: 4000, max_w: 1280, max_h: 720 };
        let p = plan(item("av1", &[("ac3", 6)]), &spec(false, Some(low)), &dev).unwrap();
        assert!(p.copy_video && p.ceiling.is_none(), "a ceiling it cannot apply is not sent");
    }

    /// A source it would copy and the TV cannot decode is refused with the reason, before a byte moves.
    #[test]
    fn a_copy_the_tv_cannot_decode_is_refused_with_a_reason() {
        let no_video = Device { encoders: Encoders { video: false, audio: true }, ..device() };
        let p = plan(item("mpeg4", &[("ac3", 6)]), &spec(false, None), &no_video).unwrap();
        assert_eq!(p.decision.general_decision_code, Some(2000));
        assert!(p.decision.general_decision_text.contains("mpeg4"));
        assert_eq!(p.decision.transcode_decision_code, Some(4010), "the player says transcoding is off");
        let no_audio = Device { encoders: Encoders { video: true, audio: false }, ..device() };
        let p = plan(item("h264", &[("truehd", 8)]), &spec(false, None), &no_audio).unwrap();
        assert_eq!(p.decision.general_decision_code, Some(2000));
        assert!(p.decision.general_decision_text.contains("truehd"));
        assert_eq!(p.decision.transcode_decision_code, None, "the video was not what was refused");
        let p = plan(item("h264", &[("ac3", 6)]), &spec(false, None), &no_audio).unwrap();
        assert_eq!(p.decision.general_decision_code, None, "a copy the TV decodes plays");
    }

    /// What this device or the viewer needs an encode for, beyond the codec: the frame, the depth
    /// (the server's verdict), a picture no copy is allowed of (Dolby Vision) and a burned subtitle.
    #[test]
    fn a_picture_that_needs_an_encode_is_refused_where_none_is_allowed() {
        let sized = |(w, h): (i64, i64)| { let mut m = item("h264", &[("ac3", 6)]); (m.media[0].width, m.media[0].height) = (w, h); m };
        let (hd, uhd) = ((1920, 1080), (3840, 2160));
        let deep = Device { force_video_encode: true, ..device() };
        let (mut no_copy, mut burned) = (spec(false, None), spec(false, None));
        no_copy.contract.no_video_copy = true;
        burned.subtitles = TranscodeSubtitles::Burn(stream_id(9));
        for (what, size, s, dev) in [
            ("a frame over the decoder's bound", uhd, spec(false, None), device()),
            ("too deep", hd, spec(false, None), deep),
            ("too deep, remuxed", hd, spec(true, None), deep),
            ("no copy allowed", hd, no_copy, device()),
            ("a burned subtitle", hd, burned, device()),
        ] {
            let p = plan(sized(size), &s, &dev).unwrap();
            assert_eq!(p.decision.transcode_decision_code, None, "{what}: the server encodes it");
            let off = Device { encoders: Encoders { video: false, audio: true }, ..dev };
            assert_eq!(plan(sized(size), &s, &off).unwrap().decision.transcode_decision_code, Some(4010), "{what}");
        }
    }

    #[test]
    fn a_ceiling_the_source_exceeds_forces_an_encode_and_is_sent() {
        let low = Ceiling { max_kbps: 4000, max_w: 1280, max_h: 720 };
        let p = plan(item("h264", &[("aac", 2)]), &spec(false, Some(low)), &device()).unwrap();
        assert!(!p.copy_video);
        let r = p.request("abc", "s1");
        assert_eq!((r.max_bitrate, r.max_width, r.max_height), (Some(4_000_000), Some(1280), Some(720)));
    }

    #[test]
    fn the_asked_audio_track_is_the_one_carried_and_a_subtitle_is_burned() {
        let mut s = spec(false, None);
        s.audio_stream_id = stream_id(2);
        s.subtitles = TranscodeSubtitles::Burn(stream_id(9));
        s.offset = TranscodeOffset::from_seconds(90);
        let p = plan(item("h264", &[("aac", 2), ("dts", 6)]), &s, &device()).unwrap();
        assert_eq!(p.audio_index, Some(2));
        assert!(!p.copy_audio);
        assert_eq!(p.subtitle, Some(SubtitleDelivery::Burn(9)));
        assert_eq!(p.start_ticks, 90 * 10_000_000);
        s.subtitles = TranscodeSubtitles::None;
        assert_eq!(plan(item("h264", &[("aac", 2)]), &s, &device()).unwrap().subtitle, None);
    }

    /// A remux carries the track the app draws as a stream of its own, unless an extracted file
    /// stands in for it.
    #[test]
    fn a_remux_carries_the_track_the_app_draws_and_nothing_a_file_stands_in_for() {
        let mut s = spec(true, None);
        s.subtitles = TranscodeSubtitles::Embedded(stream_id(9));
        let embed = |m: Metadata, s: &TranscodeSpec<'_>| plan(m, s, &device()).unwrap();
        let p = embed(item("h264", &[("aac", 2)]), &s);
        assert_eq!(p.subtitle, Some(SubtitleDelivery::Embed(9)));
        assert!(super::super::paths::transcode(&p.request("abc", "s1"), "t").contains("&subtitleStreamIndex=9&subtitleMethod=Embed"));
        let mut m = item("h264", &[("aac", 2)]);
        let t = m.media[0].part[0].stream.iter_mut().find(|t| t.stream_type == 3).unwrap();
        t.key = "/Items/abc/Subtitles/9/0/Stream.srt".into();
        assert_eq!(embed(m, &s).subtitle, None, "the extracted file stands in for it");
        let mut m = item("h264", &[("aac", 2)]);
        m.media[0].part[0].stream.iter_mut().find(|t| t.stream_type == 3).unwrap().codec = "srt".into();
        assert_eq!(embed(m, &s).subtitle, Some(SubtitleDelivery::Embed(9)), "a text track of a file that plays as it is");
        s.subtitles = TranscodeSubtitles::None;
        assert_eq!(embed(item("h264", &[("aac", 2)]), &s).subtitle, None, "no track asked for");
    }

    /// Stream 0 is asked for like any other: the audio of an audio-only file, a subtitle a remux
    /// put first.
    #[test]
    fn stream_zero_can_be_asked_for() {
        let streams = [stream(0, 2, "aac", 2, false), stream(1, 2, "dts", 6, true)];
        assert_eq!(pick_audio(&streams, stream_id(0)), Some(0));
        assert_eq!(pick_audio(&streams, 0), Some(1), "no choice is the selected track");
        let mut s = spec(false, None);
        s.subtitles = TranscodeSubtitles::Burn(stream_id(0));
        assert_eq!(plan(item("h264", &[("aac", 2)]), &s, &device()).unwrap().subtitle, Some(SubtitleDelivery::Burn(0)));
    }

    #[test]
    fn the_carried_audio_is_the_one_the_plan_carries() {
        let m = || item("h264", &[("dts", 6), ("ac3", 2)]);
        for asked in [0, stream_id(1), stream_id(2)] {
            let mut s = spec(false, None);
            s.audio_stream_id = asked;
            assert_eq!(carried_audio(&m(), &s), plan(m(), &s, &device()).unwrap().audio_index, "asked {asked}");
        }
        assert_ne!(carried_audio(&m(), &{ let mut s = spec(false, None); s.audio_stream_id = stream_id(2); s }), Some(1));
    }

    #[test]
    fn the_servers_stream_burns_the_planned_subtitle_and_nothing_else() {
        let url = "/v/stream.mkv?MediaSourceId=s&SubtitleStreamIndex=3&SubtitleMethod=Embed&TranscodeReasons=VideoBitrateNotSupported";
        assert_eq!(server_stream(url, Some(SubtitleDelivery::Burn(5))),
                   "/v/stream.mkv?MediaSourceId=s&TranscodeReasons=VideoBitrateNotSupported&SubtitleStreamIndex=5&SubtitleMethod=Encode");
        assert_eq!(server_stream("/v/stream.mkv?MediaSourceId=s", Some(SubtitleDelivery::Burn(2))),
                   "/v/stream.mkv?MediaSourceId=s&SubtitleStreamIndex=2&SubtitleMethod=Encode");
        assert_eq!(server_stream(url, None), "/v/stream.mkv?MediaSourceId=s&TranscodeReasons=VideoBitrateNotSupported");
    }

    #[test]
    fn a_version_plays_as_it_is_only_with_a_container_video_and_audio_the_tv_takes() {
        let d = device();
        let plays = |m: Metadata| plays_as_is(&m.media[0], &d);
        let mkv = |mut m: Metadata| { m.media[0].part[0].container = "mkv".into(); m };
        assert!(plays(mkv(item("hevc", &[("aac", 6)]))), "6-channel AAC plays");
        assert!(!plays(mkv(item("hevc", &[("aac", 8)]))), "8-channel AAC is converted (#49)");
        assert!(!plays(mkv(item("vc1", &[("ac3", 6)]))), "a video the TV cannot decode");
        assert!(!plays(item("hevc", &[("aac", 2)])), "an AVI is remuxed");
        let mut big = mkv(item("hevc", &[("aac", 2)]));
        big.media[0].width = 7680;
        assert!(!plays(big), "a frame above the decoder's bound");
        let mut uhd_h264 = mkv(item("h264", &[("aac", 2)]));
        uhd_h264.media[0].width = 3840;
        assert!(!plays(uhd_h264), "a 4K h264 is above h264's own bound");
    }

    // The model spells DTS Plex's way ("dca"); the server matches a copy against "dts".
    #[test]
    fn a_copied_dts_track_is_named_the_way_the_server_names_it() {
        let dev = Device {
            audio_target: "ac3",
            audio_ok: &|c, _, _| c == "dca",
            ..device()
        };
        let p = plan(item("h264", &[("dca", 6)]), &spec(false, None), &dev).unwrap();
        assert!(p.copy_audio);
        assert_eq!(p.audio_codecs, "dts,ac3");
    }

    // A remux under a quality ceiling still copies: the ceiling would make the server re-encode.
    #[test]
    fn a_copied_video_carries_no_ceiling() {
        let low = Ceiling { max_kbps: 4000, max_w: 1280, max_h: 720 };
        let p = plan(item("hevc", &[("ac3", 6)]), &spec(true, Some(low)), &device()).unwrap();
        assert!(p.copy_video);
        assert_eq!(p.request("abc", "s1").max_bitrate, None);
    }

    #[test]
    fn a_live_channel_the_server_could_not_serve_says_so_not_that_hls_is_unsupported() {
        let r = live_refusal();
        assert_eq!(r.general_decision_code, Some(2000));
        assert!(r.general_decision_text.contains("channel"));
        assert_ne!(r.general_decision_text, hls_refusal().general_decision_text);
    }

    #[test]
    fn hls_is_refused_with_the_unplayable_code() {
        let r = hls_refusal();
        assert_eq!(r.general_decision_code, Some(2000));
        assert_eq!(media_source_of("/Videos/a/stream.mkv?static=true&mediaSourceId=x9").as_deref(), Some("x9"));
        assert_eq!(media_source_of("/Videos/a/stream.mkv"), None);
    }

    /// Only the stream limit carries the code the player retries once; an error this client does not
    /// know is still a refusal, and names itself.
    #[test]
    fn a_refusal_carries_its_code_and_its_reason() {
        let refused = |error| {
            let r = playback_refusal(error);
            (r.general_decision_code, r.general_decision_text)
        };
        assert_eq!(refused("NotAllowed").0, Some(2000));
        assert_eq!(refused("NoCompatibleStream").0, Some(2000));
        assert_eq!(refused("RateLimitExceeded").0, Some(2007));
        let (code, text) = refused("Newer");
        assert!(code == Some(2000) && text.contains("Newer"), "{text}");
    }

    /// A plugin's or channel's source id is no GUID: it comes back from the part key as it went in.
    #[test]
    fn a_structured_source_id_survives_the_part_key() {
        for id in ["ms:1/a b", "100%", "a%2Fb&c=d", "canção"] {
            let key = crate::jellyfin::translate::part_key("abc", id, "mkv");
            assert_eq!(media_source_of(&key).as_deref(), Some(id), "{key}");
        }
    }
}

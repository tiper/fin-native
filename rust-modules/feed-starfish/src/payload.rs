//! Starfish BUFFERSTREAM Load payload builders, sink-envelope clamping, and codec/PCM metadata.

use crate::pcm_lead::{pcm_lead_plan, PcmLead};
use crate::seam::StarfishSeam;
use plx_acb::sink::VP_EXPORTED;
use plx_base::eventlog::log;
use plx_base::task::MainThread;
use plx_os::devcaps::AudioStack;
use plx_playback_contract::feed::ReceiverAudioPlan;
use plx_playback_contract::RATE_NORMAL;
use std::ffi::{CStr, CString};
use std::sync::Arc;

pub use plx_os::devcaps::LoadVideo;
pub use plx_playback_contract::feed::PcmFormat;
pub use plx_playback_contract::packet_sink::DoviConfig as DolbyHdrInfo;
pub use plx_playback_contract::packet_sink::{
    DoviConfig, OpenHints, RouteAudio, RouteAudioKind, RouteVideo, SessionOpen, SinkEnvelope,
};

// BUFFERSTREAM Load payloads (ss4s shape). Video-only for the local sample path;
// video+AC3 for streaming. Copied VERBATIM from playback.c.
//
// `@APPID@` is substituted by `with_app_id` at the single choke point every variant passes
// through.
pub const PAYLOAD_V: &str = r#"{"args":[{"mediaTransportType":"BUFFERSTREAM","option":{"appId":"@APPID@","externalStreamingInfo":{"contents":{"codec":{"video":"H264"},"esInfo":{"pauseAtDecodeTime":false,"ptsToDecode":0,"seperatedPTS":true},"format":"RAW","provider":"plxnative"},"streamQualityInfo":true,"streamQualityInfoNonFlushable":true,"audioSync":true,"restartStreaming":false,"bufferingCtrInfo":{"bufferMaxLevel":0,"bufferMinLevel":0,"preBufferByte":0,"qBufferLevelAudio":0,"qBufferLevelVideo":0,"srcBufferLevelAudio":{"minimum":1,"maximum":32768},"srcBufferLevelVideo":{"minimum":1,"maximum":8388608}}},"needAudio":false,"queryPosition":false,"lowDelayMode":true,"transmission":{"contentsType":"LIVE"},"adaptiveStreaming":{"audioOnly":false,"maxWidth":1920,"maxHeight":1080,"maxFrameRate":30}}}]}"#;
pub const PAYLOAD_AV: &str = r#"{"args":[{"mediaTransportType":"BUFFERSTREAM","option":{"appId":"@APPID@","externalStreamingInfo":{"contents":{"codec":{"video":"H264","audio":"AC3"},"esInfo":{"pauseAtDecodeTime":false,"ptsToDecode":0,"seperatedPTS":true},"format":"RAW","provider":"plxnative"},"streamQualityInfo":true,"streamQualityInfoNonFlushable":true,"audioSync":true,"restartStreaming":false,"bufferingCtrInfo":{"bufferMaxLevel":0,"bufferMinLevel":0,"preBufferByte":0,"qBufferLevelAudio":0,"qBufferLevelVideo":0,"srcBufferLevelAudio":{"minimum":1,"maximum":1048576},"srcBufferLevelVideo":{"minimum":1,"maximum":8388608}}},"needAudio":true,"queryPosition":false,"lowDelayMode":false,"transmission":{"contentsType":"LIVE"},"adaptiveStreaming":{"audioOnly":false,"maxWidth":1920,"maxHeight":1080,"maxFrameRate":30}}}]}"#;
pub const PAYLOAD_H265: &str = r#"{"args":[{"mediaTransportType":"BUFFERSTREAM","option":{"appId":"@APPID@","externalStreamingInfo":{"contents":{"codec":{"video":"H265"},"esInfo":{"pauseAtDecodeTime":false,"ptsToDecode":0,"seperatedPTS":true},"format":"RAW","provider":"plxnative"},"streamQualityInfo":true,"streamQualityInfoNonFlushable":true,"audioSync":true,"restartStreaming":false,"bufferingCtrInfo":{"bufferMaxLevel":0,"bufferMinLevel":0,"preBufferByte":0,"qBufferLevelAudio":0,"qBufferLevelVideo":0,"srcBufferLevelAudio":{"minimum":1,"maximum":32768},"srcBufferLevelVideo":{"minimum":1,"maximum":8388608}}},"needAudio":false,"queryPosition":false,"lowDelayMode":true,"transmission":{"contentsType":"LIVE"},"adaptiveStreaming":{"audioOnly":false,"maxWidth":3840,"maxHeight":2160,"maxFrameRate":60}}}]}"#;

pub const ENVELOPE_UHD60: SinkEnvelope = SinkEnvelope {
    w: 3840,
    h: 2160,
    fps: 60,
};
pub const ENVELOPE_FHD60: SinkEnvelope = SinkEnvelope {
    w: 1920,
    h: 1080,
    fps: 60,
};

/// True when the Load must be refused: see [`LoadVideo::refused_by`].
pub fn load_video_refused(lv: LoadVideo, caps: &plx_os::devcaps::Caps) -> bool {
    lv.refused_by(caps)
}

/// Sink envelope for this session (4K60 HEVC/VP9/AV1, FHD60 H.264 when widest raster fits FHD,
/// clamped against `caps` when `measured` is true).
pub fn sink_envelope(
    video: LoadVideo,
    max_raster: (u16, u16),
    stream_fps: f64,
    caps: &plx_os::devcaps::Caps,
    measured: bool,
) -> SinkEnvelope {
    let fits_fhd = |w: u32, h: u32| w > 0 && h > 0 && w <= 1920 && h <= 1088;
    let (mw, mh) = (u32::from(max_raster.0), u32::from(max_raster.1));
    let mut env = if video == LoadVideo::H264 && fits_fhd(mw, mh) {
        ENVELOPE_FHD60
    } else {
        ENVELOPE_UHD60
    };
    if video == LoadVideo::H264 && stream_fps > 0.0 && stream_fps.is_finite() {
        env.fps = fps_class(stream_fps);
    }
    if measured {
        let (rw, rh, rf) = decoder_row(video, caps);
        let clamp = |v: u32, bound: u32| if bound == 0 { v } else { v.min(bound) };
        env.w = clamp(env.w, rw);
        env.h = clamp(env.h, rh);
        env.fps = clamp(env.fps, rf);
        if env.h == 1088 {
            env.h = 1080;
        }
    }
    env
}

/// The device's measured decoder row (`(w, h, fps)`, 0 = no bound) for the codec a Load declares.
pub fn decoder_row(video: LoadVideo, caps: &plx_os::devcaps::Caps) -> (u32, u32, u32) {
    video.decoder_row(caps)
}

pub struct BuiltPayload {
    pub json: String,
    /// Existing one-per-Load diagnostics, emitted by the media adapter.
    pub notices: Vec<String>,
}

/// Pure sink envelope selection for a [`SessionOpen`].
pub fn sink_envelope_for_open(session: &SessionOpen, video: LoadVideo) -> SinkEnvelope {
    if let Some(env) = session.hints.envelope_override {
        return env;
    }
    let (max_raster, fps, force_direct_play) = match session.video.as_ref() {
        Some(v) => (v.max_raster, v.fps, v.force_direct_play),
        None => ((0, 0), 0.0, session.hints.force_direct_play),
    };
    sink_envelope(
        video,
        max_raster,
        fed_fps(fps, session.rate_permille),
        &plx_os::devcaps::caps(),
        plx_os::devcaps::measured() && !force_direct_play,
    )
}

pub fn static_envelope(video: LoadVideo) -> SinkEnvelope {
    match video {
        LoadVideo::H264 => SinkEnvelope {
            w: 1920,
            h: 1080,
            fps: 30,
        },
        LoadVideo::H265 | LoadVideo::Av1 | LoadVideo::Vp9 => ENVELOPE_UHD60,
    }
}

/// The `PAYLOAD_H265` template with its codec renamed: the static Load for an AV1 or VP9 stream on
/// the no-audio path.
pub fn renamed_static_payload(video: LoadVideo) -> String {
    let to = format!(r#""video":"{}""#, video.payload_name());
    PAYLOAD_H265.replacen(r#""video":"H265""#, &to, 1)
}

/// The broadcast/film rate class (24, 25, 30, 50, 60) a stream's reported rate belongs to, else
/// the rate rounded up.
pub fn fps_class(fps: f64) -> u32 {
    for class in [24u32, 25, 30, 50, 60] {
        let c = f64::from(class);
        if fps <= c + 0.01 || 1000.0 / fps > 1000.0 / c - 1.0 {
            return class;
        }
    }
    fps.ceil() as u32
}

/// `WxH@F` — three positive integers; anything else is `None`.
pub fn parse_sinkmax(spec: &str) -> Option<SinkEnvelope> {
    SinkEnvelope::parse(spec)
}

/// LG's buffer-feed vocabulary.
pub fn audio_payload_codec(codec: &str) -> Option<(&'static str, u8)> {
    match plx_os::devcaps::audio_codec_id(codec).as_ref() {
        "ac3" => Some(("AC3", 1)),
        "eac3" => Some(("AC3 PLUS", 2)),
        "aac" => Some(("AAC", 3)),
        "dts" => Some(("DTS", 4)),
        "opus" => Some(("OPUS", 6)),
        c if plx_os::devcaps::PCM_AUDIO_CODECS.split(',').any(|p| p == c) => Some(("PCM", 5)),
        _ => None,
    }
}

/// The audio name and diagnostic code a Load declares for `codec`.
pub fn audio_declaration(codec: &str, pcm: bool) -> Option<(&'static str, u8)> {
    if pcm {
        return Some(("PCM", 5));
    }
    audio_payload_codec(codec)
}

/// What a Load declares for its audio, and the plan for the sink lead that follows from it.
pub struct LoadAudio {
    pub name: &'static str,
    pub diagnostic: u8,
    pub lead: PcmLead,
}

/// [`LoadAudio`] for a track of `codec` at `session_rate` (permille).
pub fn load_audio(
    codec: &str,
    session_rate: i32,
    app_pcm: bool,
    lead_override_ms: Option<&str>,
    stack: AudioStack,
) -> Option<LoadAudio> {
    let declared = audio_declaration(codec, app_pcm);
    let (name, diagnostic) = if session_rate != RATE_NORMAL {
        ("PCM", declared.map_or(5, |(_, code)| code))
    } else {
        declared?
    };
    Some(LoadAudio {
        name,
        diagnostic,
        lead: pcm_lead_plan(name, lead_override_ms, stack),
    })
}

/// [`load_audio`] extended with HBR receiver carrier declaration.
pub fn load_audio_with_receiver(
    codec: &str,
    session_rate: i32,
    app_pcm: bool,
    hbr_carrier: bool,
    lead_override_ms: Option<&str>,
    stack: AudioStack,
) -> Option<LoadAudio> {
    if hbr_carrier && session_rate == RATE_NORMAL {
        return Some(LoadAudio {
            name: "AC3 PLUS",
            diagnostic: 2,
            lead: pcm_lead_plan("AC3 PLUS", lead_override_ms, stack),
        });
    }
    load_audio(codec, session_rate, app_pcm, lead_override_ms, stack)
}

/// RFC 7845 §5.1 `OpusHead`.
pub fn opus_head(channels: i64) -> Option<Vec<u8>> {
    const FAMILY1: [(u8, u8, &[u8]); plx_os::devcaps::OPUS_LOAD_CHANNELS as usize - 2] = [
        (2, 1, &[0, 2, 1]),
        (2, 2, &[0, 1, 2, 3]),
        (3, 2, &[0, 4, 1, 2, 3]),
        (4, 2, &[0, 4, 1, 2, 3, 5]),
        (4, 3, &[0, 4, 1, 2, 3, 5, 6]),
        (5, 3, &[0, 6, 1, 2, 3, 4, 5, 7]),
    ];
    let ch = u8::try_from(channels)
        .ok()
        .filter(|c| (1..=plx_os::devcaps::OPUS_LOAD_CHANNELS).contains(&u32::from(*c)))?;
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, ch]);
    head.extend_from_slice(&312u16.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0u16.to_le_bytes());
    if ch <= 2 {
        head.push(0);
    } else {
        let (streams, coupled, mapping) = FAMILY1[usize::from(ch) - 3];
        head.extend_from_slice(&[1, streams, coupled]);
        head.extend_from_slice(mapping);
    }
    Some(head)
}

/// The `contents.opusInfo` node an `OPUS` Load needs.
pub fn with_opus_info(p: &str, channels: i64) -> Option<String> {
    let head = opus_head(channels)?;
    let anchor = r#""provider":"plxnative""#;
    p.contains(anchor).then(|| {
        p.replace(
            anchor,
            &format!(
                r#"{anchor},"opusInfo":{{"channels":{channels},"sampleRate":48,"streamHeader":"{}"}}"#,
                plx_base::b64::encode(&head)
            ),
        )
    })
}

/// `hz` as the kilohertz number `pcmInfo.sampleRate` is matched as.
pub fn pcm_rate_khz(hz: u32) -> String {
    (f64::from(hz) / 1000.0).to_string()
}

/// The `contents.pcmInfo` node a PCM Load needs.
pub fn with_pcm_info(p: &str, audio: &str, pcm: Option<PcmFormat>) -> String {
    let (Some(f), "PCM") = (pcm, audio) else {
        return p.to_string();
    };
    let anchor = r#""provider":"plxnative""#;
    let format = if f.bits == 16 { "S16LE" } else { "S32LE" };
    let mode = if f.channels == 1 { "mono" } else { "stereo" };
    p.replace(
        anchor,
        &format!(
            r#"{anchor},"pcmInfo":{{"format":"{format}","channelMode":"{mode}","layout":"interleaved","sampleRate":{},"bitsPerSample":{}}}"#,
            pcm_rate_khz(f.sample_rate),
            f.bits
        ),
    )
}

/// The diagnostics line for an app-decoded PCM Load.
pub fn pcm_decode_line(codec: &str, f: &PcmFormat) -> String {
    let resampled = if f.source_rate != f.sample_rate {
        format!(" (resampled from {}Hz)", f.source_rate)
    } else {
        String::new()
    };
    format!(
        "pcm: {codec} decoded in-app -> {}Hz {}-bit {}ch{resampled}",
        f.sample_rate, f.bits, f.channels
    )
}

pub fn fed_fps(fps: f64, rate_permille: i32) -> f64 {
    fps * rate_permille as f64 / 1000.0
}

pub fn fed_fps_rational(fps: f64, rate_permille: i32) -> Option<(i64, i64)> {
    let (num, den) = fps_rational(fps)?;
    let (num, den) = (num * rate_permille as i64, den * 1000);
    let g = gcd(num, den);
    Some((num / g, den / g))
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 {
        a.abs().max(1)
    } else {
        gcd(b, a % b)
    }
}

pub fn fps_rational(fps: f64) -> Option<(i64, i64)> {
    if fps <= 0.0 {
        return None;
    }
    let near = |a: f64, tol: f64| (fps - a).abs() < tol;
    Some(if near(23.976, 0.01) {
        (24000, 1001)
    } else if near(29.97, 0.01) {
        (30000, 1001)
    } else if near(59.94, 0.02) {
        (60000, 1001)
    } else if near(47.952, 0.02) {
        (48000, 1001)
    } else if fps.fract().abs() < 0.001 {
        (fps.round() as i64, 1)
    } else {
        ((fps * 1000.0).round() as i64, 1000)
    })
}

pub fn build_av_payload(
    session: &SessionOpen,
    video: &str,
    audio: &str,
    env: SinkEnvelope,
) -> BuiltPayload {
    let mut notices = Vec::new();
    let rate = session.rate_permille;
    let pcm = session.audio.as_ref().and_then(|a| match &a.kind {
        RouteAudioKind::Pcm(r) => Some(r.clone()),
        RouteAudioKind::Iec61937(plan) if plan.is_dts_core() => Some(Ok(PcmFormat {
            sample_rate: 48_000,
            bits: 16,
            channels: 2,
            source_rate: 48_000,
        })),
        RouteAudioKind::Codec(_) | RouteAudioKind::Iec61937(_) => None,
    });
    let fps = session.video.as_ref().map_or(0.0, |v| v.fps);
    let dv = session.video.as_ref().and_then(|v| v.dovi);
    let atmos = session.audio.as_ref().is_some_and(|a| a.atmos);
    let app_pcm = app_pcm_for_rate(rate, pcm).and_then(Result::ok);
    let mut p = PAYLOAD_AV
        .replace(r#""video":"H264""#, &format!(r#""video":"{video}""#))
        .replace(r#""audio":"AC3""#, &format!(r#""audio":"{audio}""#))
        .replace(
            r#""esInfo":"#,
            if audio == "PCM" && app_pcm.is_none() {
                r#""pcmInfo":{"bitsPerSample":16,"sampleRate":48,"channelMode":"stereo"},"esInfo":"#
            } else {
                r#""esInfo":"#
            },
        )
        .replace(r#""maxWidth":1920"#, &format!(r#""maxWidth":{}"#, env.w))
        .replace(r#""maxHeight":1080"#, &format!(r#""maxHeight":{}"#, env.h))
        .replace(
            r#""maxFrameRate":30"#,
            &format!(r#""maxFrameRate":{}"#, env.fps),
        );
    if !session.hints.with_fps {
        // The adapter owns the nofps trigger and its diagnostic line.
    } else if let Some((num, den)) = fed_fps_rational(fps, rate) {
        p = p
            .replace(
                r#""seperatedPTS":true}"#,
                &format!(r#""seperatedPTS":true,"videoFpsValue":{num},"videoFpsScale":{den}}}"#),
            )
            .replace(
                r#""audioOnly":false"#,
                r#""audioOnly":false,"adaptiveResolution":true"#,
            );
        notices.push(format!(
            "esInfo: videoFps {num}/{den} + adaptiveResolution (src {:.3})",
            fps
        ));
    }
    let (p, dv_notice) = with_dolby_hdr_info(&p, video, dv, session.hints.suppress_dv_node);
    notices.extend(dv_notice);
    let p = with_pcm_info(&p, audio, app_pcm);
    let (json, immersive_notice) = with_immersive(&p, audio, atmos);
    notices.extend(immersive_notice);
    BuiltPayload { json, notices }
}

pub fn with_immersive(p: &str, audio: &str, atmos: bool) -> (String, Option<String>) {
    if !atmos {
        return (p.to_string(), None);
    }
    if audio != "AC3 PLUS" {
        return (
            p.to_string(),
            Some(format!(
                "atmos: immersive NOT sent — payload audio codec is {audio}, not AC3 PLUS"
            )),
        );
    }
    let anchor = r#""provider":"plxnative""#;
    if !p.contains(anchor) {
        return (
            p.to_string(),
            Some("atmos: payload has no provider anchor — immersive NOT spliced".into()),
        );
    }
    (
        p.replace(anchor, &format!(r#"{anchor},"immersive":"ATMOS""#)),
        Some("atmos: sourceInfo contents.immersive=ATMOS".into()),
    )
}

pub fn with_dolby_hdr_info(
    p: &str,
    video: &str,
    dv: Option<DolbyHdrInfo>,
    suppress: bool,
) -> (String, Option<String>) {
    let Some(n) = dv else {
        return (p.to_string(), None);
    };
    if suppress {
        return (
            p.to_string(),
            Some(format!(
                "dv: DolbyHdrInfo P{} SUPPRESSED by diagnostic override (direct play kept)",
                n.profile_id
            )),
        );
    }
    if video != "H265" && video != "AV1" {
        return (
            p.to_string(),
            Some(format!(
                "dv: DolbyHdrInfo P{} NOT sent — payload video codec is {video}, not H265 or AV1",
                n.profile_id
            )),
        );
    }
    let anchor = r#""provider":"plxnative""#;
    if !p.contains(anchor) {
        return (
            p.to_string(),
            Some("dv: payload has no provider anchor — DolbyHdrInfo NOT spliced".into()),
        );
    }
    let node = format!(
        r#","DolbyHdrInfo":{{"trackType":"{}","encryptionType":"{}","profileId":{}}}"#,
        n.track_type, n.encryption_type, n.profile_id
    );
    (
        p.replace(anchor, &format!("{anchor}{node}")),
        Some(format!(
            "dv: sourceInfo contents.DolbyHdrInfo profileId={} trackType={} encryptionType={} (codec {video})",
            n.profile_id, n.track_type, n.encryption_type
        )),
    )
}

pub fn app_pcm_for_rate<T>(
    session_rate: i32,
    pcm: Option<Result<T, String>>,
) -> Option<Result<T, String>> {
    if session_rate == 1000 {
        pcm
    } else {
        None
    }
}

/// Build a streamed BUFFERSTREAM Load payload from a neutral [`SessionOpen`].
pub fn build_stream_payload_from_session(
    session: &SessionOpen,
    video: &str,
    audio: Option<&str>,
    env: SinkEnvelope,
) -> String {
    let audio_name = audio.unwrap_or("");
    let video_only_session;
    let effective = if audio.is_some() {
        session
    } else {
        video_only_session = SessionOpen {
            start: session.start,
            rate_permille: session.rate_permille,
            video: session.video.clone(),
            audio: None,
            hints: session.hints.clone(),
        };
        &video_only_session
    };
    let built = build_av_payload(effective, video, audio_name, env);
    for line in built.notices {
        log(&line);
    }
    if audio.is_some() {
        built.json
    } else {
        built
            .json
            .replace(r#","audio":"""#, "")
            .replace(
                r#""srcBufferLevelAudio":{"minimum":1,"maximum":1048576}"#,
                r#""srcBufferLevelAudio":{"minimum":1,"maximum":32768}"#,
            )
            .replace(r#""needAudio":true"#, r#""needAudio":false"#)
            .replace(r#""lowDelayMode":false"#, r#""lowDelayMode":true"#)
    }
}

pub fn build_av_payload_from_session(
    session: &SessionOpen,
    video: &str,
    audio: &str,
    env: SinkEnvelope,
) -> String {
    build_stream_payload_from_session(session, video, Some(audio), env)
}

pub fn app_id_key() -> String {
    app_id_key_for(plx_base::paths::app_id())
}

pub fn app_id_key_for(app_id: &str) -> String {
    format!(r#""appId":"{app_id}""#)
}

pub fn with_app_id(p: &str) -> String {
    with_app_id_for(p, plx_base::paths::app_id())
}

pub fn with_app_id_for(p: &str, app_id: &str) -> String {
    p.replace("@APPID@", app_id)
}

pub fn with_window_id_on(
    mt: &MainThread,
    sink: &dyn StarfishSeam,
    app_id: &str,
    on_exported_window_create: fn(),
    p: &str,
) -> String {
    with_window_id_for_mode(
        mt,
        sink,
        app_id,
        sink.window_mode() == VP_EXPORTED,
        on_exported_window_create,
        p,
    )
}

pub fn with_window_id_for_mode(
    mt: &MainThread,
    sink: &dyn StarfishSeam,
    app_id: &str,
    exported: bool,
    on_exported_window_create: fn(),
    p: &str,
) -> String {
    if !exported {
        return p.to_string();
    }
    let id = unsafe { sink.create_window(mt) };
    on_exported_window_create();
    if id.is_null() {
        log("windowId: no exported window — video will not bind");
        return p.to_string();
    }
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy();
    let anchor = app_id_key_for(app_id);
    if !p.contains(&anchor) {
        log("windowId: payload has no appId anchor — NOT spliced; video will not bind");
        return p.to_string();
    }
    log(&format!(
        "vplane: exported windowId={id} spliced into the Load payload"
    ));
    p.replace(&anchor, &format!(r#"{anchor},"windowId":"{id}""#))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenRefusalKind {
    UnsupportedVideo { codec: String },
    VideoDecoderRefused { payload_name: &'static str },
    PcmRefused { why: String },
    UnsupportedAudio { codec: String },
    UnsupportedOpusLayout { channels: i64 },
}

#[derive(Clone)]
pub struct OpenPayload {
    pub payload_c: Arc<CString>,
    pub sink_env: SinkEnvelope,
    pub video_declared: &'static str,
    pub video_diag: u8,
    pub audio_declared: &'static str,
    pub audio_diag: u8,
    pub hbr_carrier: bool,
    pub active_receiver: ReceiverAudioPlan,
    pub pcm: Option<PcmFormat>,
    pub pcm_is_lossy: bool,
    pub no_audio: bool,
    pub is_vp9: bool,
}

pub fn build_open_payload(
    mt: &MainThread,
    sink: &dyn StarfishSeam,
    session: &SessionOpen,
    on_exported_window_create: fn(),
) -> Result<OpenPayload, OpenRefusalKind> {
    build_open_payload_for_mode(
        mt,
        sink,
        session,
        sink.window_mode() == VP_EXPORTED,
        on_exported_window_create,
    )
}

pub fn build_open_payload_for_mode(
    mt: &MainThread,
    sink: &dyn StarfishSeam,
    session: &SessionOpen,
    exported: bool,
    on_exported_window_create: fn(),
) -> Result<OpenPayload, OpenRefusalKind> {
    let app_id = if session.hints.app_id.is_empty() {
        plx_base::paths::app_id()
    } else {
        session.hints.app_id.as_str()
    };
    if session.hints.is_sample {
        let is_h265 = session
            .video
            .as_ref()
            .is_some_and(|v| matches!(LoadVideo::of_stream(&v.codec), Some(LoadVideo::H265)));
        let sink_env = static_envelope(if is_h265 {
            LoadVideo::H265
        } else {
            LoadVideo::H264
        });
        let raw = if is_h265 { PAYLOAD_H265 } else { PAYLOAD_V };
        let composed = with_window_id_for_mode(
            mt,
            sink,
            app_id,
            exported,
            on_exported_window_create,
            &with_app_id_for(raw, app_id),
        );
        let payload_c = Arc::new(CString::new(composed).unwrap());
        return Ok(OpenPayload {
            payload_c,
            sink_env,
            video_declared: "-",
            video_diag: 0,
            audio_declared: "-",
            audio_diag: 0,
            hbr_carrier: false,
            active_receiver: ReceiverAudioPlan::Standard,
            pcm: None,
            pcm_is_lossy: false,
            no_audio: true,
            is_vp9: false,
        });
    }

    let stream_vcodec = session.video.as_ref().map_or("", |v| v.codec.as_str());
    let Some(lv) = LoadVideo::of_stream(stream_vcodec) else {
        log(&format!(
            "start_bufferfeed: the pipeline cannot feed video codec {stream_vcodec:?}; refusing the Load instead of declaring it H.264"
        ));
        return Err(OpenRefusalKind::UnsupportedVideo {
            codec: stream_vcodec.to_string(),
        });
    };
    if load_video_refused(lv, &plx_os::devcaps::caps()) {
        log(&format!(
            "start_bufferfeed: {} stream but the device table lists no such decoder; refusing the Load",
            lv.payload_name()
        ));
        return Err(OpenRefusalKind::VideoDecoderRefused {
            payload_name: lv.payload_name(),
        });
    }
    let is_vp9 = matches!(lv, LoadVideo::Vp9);
    let video_declared = lv.payload_name();
    let video_diag = lv.diag_code();
    let no_audio = session.hints.no_audio
        || session
            .audio
            .as_ref()
            .is_none_or(|a| a.codec.is_empty());
    let sink_env = sink_envelope_for_open(session, lv);

    let (raw_json, audio_declared, audio_diag, hbr_carrier, active_receiver, pcm, pcm_is_lossy) =
        if no_audio {
            (
                build_stream_payload_from_session(session, video_declared, None, sink_env),
                "-",
                0_u8,
                false,
                ReceiverAudioPlan::Standard,
                None,
                false,
            )
        } else {
            let audio = session.audio.as_ref().expect("checked non-empty audio");
            let active_receiver = if session.rate_permille == RATE_NORMAL {
                match &audio.kind {
                    RouteAudioKind::Iec61937(plan) => plan.clone(),
                    RouteAudioKind::Codec(_) | RouteAudioKind::Pcm(_) => {
                        ReceiverAudioPlan::Standard
                    }
                }
            } else {
                ReceiverAudioPlan::Standard
            };
            let hbr_carrier = active_receiver.declares_hbr_carrier();
            let raw_pcm = if hbr_carrier {
                None
            } else {
                match &audio.kind {
                    RouteAudioKind::Pcm(res) => {
                        app_pcm_for_rate(session.rate_permille, Some(res.clone()))
                    }
                    RouteAudioKind::Iec61937(_) if active_receiver.is_dts_core() => {
                        Some(Ok(PcmFormat {
                            sample_rate: 48_000,
                            bits: 16,
                            channels: 2,
                            source_rate: 48_000,
                        }))
                    }
                    RouteAudioKind::Codec(_) | RouteAudioKind::Iec61937(_) => None,
                }
            };
            let pcm = match raw_pcm {
                Some(Ok(f)) => Some(f),
                Some(Err(why)) => {
                    log(&format!("start_bufferfeed: PCM audio refused — {why}"));
                    return Err(OpenRefusalKind::PcmRefused { why });
                }
                None => None,
            };
            let (audio_declared, audio_diag) = if hbr_carrier {
                ("AC3 PLUS", 2)
            } else if pcm.is_some() || session.rate_permille != RATE_NORMAL {
                ("PCM", 5)
            } else if let Some(pair) = audio_payload_codec(&audio.codec) {
                pair
            } else {
                log(&format!(
                    "start_bufferfeed: unsupported audio codec {:?}; refusing incorrect Load declaration",
                    audio.codec
                ));
                return Err(OpenRefusalKind::UnsupportedAudio {
                    codec: audio.codec.clone(),
                });
            };
            let av = build_stream_payload_from_session(
                session,
                video_declared,
                Some(audio_declared),
                sink_env,
            );
            let final_json = if audio_declared == "OPUS" {
                let channels = audio.channels;
                let Some(p) = with_opus_info(&av, channels) else {
                    log(&format!(
                        "start_bufferfeed: no Opus layout for {channels} channel(s); refusing the Load"
                    ));
                    return Err(OpenRefusalKind::UnsupportedOpusLayout { channels });
                };
                log(&format!("start_bufferfeed: opusInfo channels={channels}"));
                p
            } else {
                av
            };
            (
                final_json,
                audio_declared,
                audio_diag,
                hbr_carrier,
                active_receiver,
                pcm,
                audio.pcm_is_lossy,
            )
        };

    let composed = with_window_id_for_mode(
        mt,
        sink,
        app_id,
        exported,
        on_exported_window_create,
        &with_app_id_for(&raw_json, app_id),
    );
    let payload_c = Arc::new(CString::new(composed).unwrap());
    Ok(OpenPayload {
        payload_c,
        sink_env,
        video_declared,
        video_diag,
        audio_declared,
        audio_diag,
        hbr_carrier,
        active_receiver,
        pcm,
        pcm_is_lossy,
        no_audio,
        is_vp9,
    })
}

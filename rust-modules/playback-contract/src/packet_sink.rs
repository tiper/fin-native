//! Backend-neutral packet-sink contract shared by the feed engine and platform sinks
//! (Starfish, Tizen `esplusplayer`, desktop host).
//!
//! Pure data and the [`PacketSink`] trait: native handles, worker threads, and firmware callbacks
//! live behind each concrete sink implementation. Callbacks only post epoch-scoped events into the
//! sink's mailbox; the main thread drains them via [`PacketSink::drain_events`].
#![deny(clippy::wildcard_enum_match_arm)]

use std::task::Poll;
use std::time::{Duration, Instant};

use plx_base::task::MainThread;

pub use crate::feed::DisplayFacts;
use crate::feed::{OriginalDvFacts, PcmFormat, ReceiverAudioPlan};
use crate::video::ContainerHdr;

/// Video envelope dimensions and frame-rate override carried in [`OpenHints::envelope_override`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SinkEnvelope {
    pub w: u32,
    pub h: u32,
    pub fps: u32,
}

impl SinkEnvelope {
    /// Parses `"WxH@F"` — three positive integers; anything else is `None`.
    pub fn parse(spec: &str) -> Option<Self> {
        let (wh, fps) = spec.trim().split_once('@')?;
        let (w, h) = wh.split_once('x')?;
        let env = Self {
            w: w.trim().parse().ok()?,
            h: h.trim().parse().ok()?,
            fps: fps.trim().parse().ok()?,
        };
        (env.w > 0 && env.h > 0 && env.fps > 0).then_some(env)
    }
}

/// Monotonic session epoch minted by the engine. Every callback/event carrying a
/// stale epoch MUST be dropped by the sink before reaching `drain_events`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SinkEpoch(pub u32);

/// Nanosecond timestamp on the stream timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    NotKey,
    /// HEVC IDR (NAL 19/20) or keyframe for any non-HEVC codec.
    Key,
    /// Non-IDR HEVC IRAP (BLA/CRA NAL 16..=18, 21..=23) — read by `dv_start`.
    HevcIrapNotIdr(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitstreamFormat {
    /// Annex-B start codes with SPS/PPS/VPS prepended in-band on keyframes.
    AnnexB { in_band_params: bool },
    /// Length-prefixed NALs / raw OBUs with out-of-band `codec_data` (avcC/hvcC/av1C).
    LengthPrefixed { needs_codec_data: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitstreamPrefs {
    pub h264: BitstreamFormat,
    pub hevc: BitstreamFormat,
    pub av1: BitstreamFormat,
    /// `true` when AAC frames must carry ADTS headers (`ff.rs` `adts_params` / `adts_framed`);
    /// `false` for raw AAC AUs with `AudioSpecificConfig` in `AudioConfig.codec_data`.
    pub aac_adts: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockKind {
    /// Sink pushes `SinkEvent::Position` ticks (Starfish 5 Hz `FRAMEREADY`).
    Pushed { nominal_hz: u8 },
    /// Engine samples `PacketSink::clock()` (esplusplayer, AudioTrack, HostPacketSink).
    Polled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureSignal {
    /// Sink emits `SinkEvent::FirstPicture` (Starfish displayed counter / Android `onFrameRendered` / `EsPlusSink`).
    Event,
    /// Engine uses `Polled` clock advance past start after `Prepared` (Apple).
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekResume {
    SameTarget,
    PerStreamOffset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekStyle {
    InPlace { resume: SeekResume },
    FlushAndRefeed,
    ReopenOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrerollStyle {
    /// Progressive offset-0 plays at `loadCompleted` before feeding; rebase or segmented HLS primes first (`prime_before_play`).
    PlayAtOpenUnlessPriming,
    /// Submit AUs once `ReadyForData(stream)` arrives until `Prepared(true)`, then `start()`.
    FeedUntilPrepared { per_stream: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigureTiming {
    /// `open` carries route facts and opens concurrently with demux; `configure` handles late facts only (VP9 HDR).
    AtOpen,
    /// `open` prepares handle/surface; `configure` supplies probed `StreamConfig` before first `submit`.
    AfterProbe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseStyle {
    Blocking { off_frame: bool },
    Async,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayKind {
    HardwarePlane { hole: bool, straight_alpha: bool },
    AppComposited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateSupport {
    None,
    AtOpen { min_permille: i32, max_permille: i32 },
    Live { min_permille: i32, max_permille: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackSwitch {
    Reopen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SinkTraits {
    pub bitstream: BitstreamPrefs,
    pub clock: ClockKind,
    pub first_picture: PictureSignal,
    pub presented_counter: bool,
    pub seek: SeekStyle,
    pub preroll: PrerollStyle,
    pub configure: ConfigureTiming,
    pub release: ReleaseStyle,
    pub display: DisplayKind,
    pub rate: RateSupport,
    pub audio_pts_offset: bool,
    pub track_switch: TrackSwitch,
    /// True when PCM submissions must be 16-bit signed little-endian (`AUDIO_MIME_PCM_S16LE` only,
    /// such as Tizen `esplusplayer`), so 24-bit/hi-res lossless app decode narrows/resamples to S16LE.
    pub pcm_s16le_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DoviConfig {
    pub profile_id: i64,
    pub track_type: &'static str,
    pub encryption_type: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RouteVideo {
    pub codec: String,
    pub max_raster: (u16, u16),
    pub fps: f64,
    pub bit_depth: u8,
    pub dovi: Option<DoviConfig>,
    pub force_direct_play: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteAudioKind {
    Codec(String),
    Pcm(Result<PcmFormat, String>),
    Iec61937(ReceiverAudioPlan),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteAudio {
    pub kind: RouteAudioKind,
    /// Original stream audio codec spelling (e.g. `"aac"`, `"ac3"`, `"dts"`, `"truehd"`).
    pub codec: String,
    pub channels: i64,
    pub atmos: bool,
    pub pcm_is_lossy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenHints {
    pub app_id: String,
    /// Diagnostic overrides (`nofps`, `dvnonode`, `sinkmax`) read ONCE at the IO open boundary
    /// (`media::player::feed_open` / `FeedBackend`); `StarfishPacketSink` never re-reads `/tmp/plxnative-*`.
    pub with_fps: bool,
    pub suppress_dv_node: bool,
    pub start_paused: bool,
    pub seek_preroll: bool,
    pub no_audio: bool,
    pub is_sample: bool,
    pub force_direct_play: bool,
    pub envelope_override: Option<SinkEnvelope>,
    pub original_dv: OriginalDvFacts,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionOpen {
    pub start: Timestamp,
    pub rate_permille: i32,
    pub video: Option<RouteVideo>,
    pub audio: Option<RouteAudio>,
    pub hints: OpenHints,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoConfig {
    pub codec: String,
    pub codec_data: Option<Vec<u8>>,
    pub bitstream: BitstreamFormat,
    pub coded_size: Size,
    pub fps_num: u32,
    pub fps_den: u32,
    pub bit_depth: u8,
    pub color: Option<ContainerHdr>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioConfig {
    pub kind: RouteAudioKind,
    pub sample_rate: u32,
    pub channels: u32,
    pub bitrate: u32,
    pub codec_data: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamConfig {
    pub video: Option<VideoConfig>,
    pub audio: Option<AudioConfig>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuSide<'a> {
    None,
    Color(&'a ContainerHdr),
    Hdr10Plus(&'a [u8]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessUnit<'a> {
    pub stream: StreamKind,
    pub data: &'a [u8],
    pub pts: Timestamp,
    pub duration: Option<Duration>,
    pub key: KeyKind,
    pub side: AuSide<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAnswer {
    Started,
    Refused,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Ok,
    NoOp,
    Refused(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Submit {
    Accepted,
    Full,
    Rejected(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekAnswer {
    Accepted,
    NeedsReopen,
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekPrepare {
    Immediate,
    SegmentConfirm,
    ReopenOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockSample {
    Unknown,
    Known { media: Timestamp, at: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenFacts {
    pub audio_pts_offset_ns: i64,
    pub applied_rate_permille: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenFailureKind {
    Refused,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenFailure {
    pub kind: OpenFailureKind,
    pub code: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkErrorClass {
    Pipeline,
    Codec,
    Resource,
    Network,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SinkEvent {
    Opened(Result<OpenFacts, OpenFailure>),
    ReadyForData { stream: StreamKind },
    Prepared { ok: bool },
    PictureRouted,
    FirstPicture,
    Position { media: Timestamp },
    Presented { displayed: i64 },
    Dropped { n: i64 },
    SeekReady { stream: StreamKind, resume_from: Timestamp },
    SeekDone,
    Underrun { stream: StreamKind },
    Eos,
    DecoderRevoked,
    AudioRefused,
    SourceFacts { aspect: Option<(u32, u32)>, fps_milli: Option<i64> },
    SpeedAudioOk(bool),
    Error { class: SinkErrorClass, code: i64 },
    Diagnostic(&'static str, String),
}

/// Exclusive main-thread-issued ownership ticket for `PacketSink::release`.
pub use plx_base::task::ReleaseTicket;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseOutcome {
    Released,
    Leaked(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseTail {
    Done,
    Quarantined,
}

/// Neutral session lifecycle phase (replaces `Stage { Loading, Playing, Bound, Streaming }`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SinkPhase {
    Idle = 0,
    Opening,
    Configuring,
    Priming,
    Prepared,
    Presenting,
    Releasing,
    Quarantined,
}

pub trait PacketSink: Send + Sync {
    fn traits(&self) -> &SinkTraits;
    fn open(&self, mt: &MainThread, session: &SessionOpen, epoch: SinkEpoch) -> OpenAnswer;
    fn configure(&self, mt: &MainThread, streams: &StreamConfig) -> Verb;
    fn submit(&self, mt: &MainThread, au: &AccessUnit<'_>) -> Submit;
    fn start(&self, mt: &MainThread) -> Verb;
    fn pause(&self, mt: &MainThread) -> Verb;
    fn resume(&self, mt: &MainThread) -> Verb;
    fn set_volume(&self, mt: &MainThread, percent: u8) -> Verb;
    fn set_rate(&self, mt: &MainThread, permille: i32) -> Verb;
    fn seek(&self, mt: &MainThread, target: Timestamp) -> SeekAnswer;
    fn end_of_stream(&self, mt: &MainThread, stream: StreamKind) -> Verb;
    fn place(&self, mt: &MainThread, src: Size, dst: Rect) -> Verb;
    fn clock(&self) -> ClockSample;
    fn drain_events(&self, mt: &MainThread, out: &mut Vec<SinkEvent>);
    fn release(&self, ticket: ReleaseTicket) -> ReleaseOutcome;
    fn finish_release(&self, mt: &MainThread) -> Poll<ReleaseTail>;
    fn display_facts(&self) -> DisplayFacts;

    fn phase(&self) -> SinkPhase {
        SinkPhase::Idle
    }
    fn ctor_ready(&self, _mt: &MainThread) -> bool {
        false
    }
    fn open_worker_finished(&self) -> bool {
        true
    }
    /// True when an asynchronous [`open`](Self::open) settles via [`SinkEvent::Opened`] rather
    /// than via the sink's open thread calling `mark_native_load_returned` directly.
    fn open_completes_by_event(&self) -> bool {
        false
    }
    /// Wait off the frame thread for any sink-side demux/FFmpeg initialization started by
    /// [`open`](Self::open) to complete before entering the demuxer.
    fn ensure_demux_ready(&self) -> bool {
        true
    }
    fn join_open_worker(&self, _may_abandon: bool) -> bool {
        false
    }
    fn has_abandoned_open(&self) -> bool {
        false
    }
    fn reap_abandoned_open(&self, _mt: &MainThread) -> Option<crate::ReleaseStatus> {
        None
    }
    fn prepare_release(&self, _mt: &MainThread, _sync_only: bool) {}
    fn release_pending(&self) -> bool {
        false
    }
    fn release_worker_finished(&self) -> bool {
        true
    }
    fn join_release_worker(&self) {}
    fn prepare_seek(&self, _mt: &MainThread) -> SeekPrepare {
        match self.effective_seek_style() {
            SeekStyle::ReopenOnly => SeekPrepare::ReopenOnly,
            SeekStyle::InPlace { .. } | SeekStyle::FlushAndRefeed => SeekPrepare::Immediate,
        }
    }
    fn effective_seek_style(&self) -> SeekStyle {
        self.traits().seek
    }
    fn on_begin_playback(&self, _mt: &MainThread, _paused: bool, _seek_preroll: bool) {}
    fn mirror_display_playstate(&self, _mt: &MainThread, _phase: SinkPhase, _playing: bool) {}
    fn display_plane_ready(&self) -> bool {
        true
    }
    fn plane_active(&self) -> bool {
        false
    }
    fn open_refusal_is_demux(&self) -> bool {
        false
    }
    fn on_new_playback(&self) {}
    fn leak_for_exit(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sink_phase_orders_from_idle_to_quarantined() {
        assert!(SinkPhase::Idle < SinkPhase::Opening);
        assert!(SinkPhase::Opening < SinkPhase::Configuring);
        assert!(SinkPhase::Configuring < SinkPhase::Priming);
        assert!(SinkPhase::Priming < SinkPhase::Prepared);
        assert!(SinkPhase::Prepared < SinkPhase::Presenting);
        assert!(SinkPhase::Presenting < SinkPhase::Releasing);
        assert!(SinkPhase::Releasing < SinkPhase::Quarantined);
        assert_eq!(SinkPhase::Idle as u8, 0);
    }

    #[test]
    fn packet_sink_trait_is_object_safe() {
        fn _takes_dyn(_sink: &dyn PacketSink) {}
    }

    #[test]
    fn display_facts_is_canonical_with_feed_module() {
        let a: DisplayFacts = crate::feed::DisplayFacts::NONE;
        let b: crate::feed::DisplayFacts = DisplayFacts::NONE;
        assert_eq!(a, b);
    }
}

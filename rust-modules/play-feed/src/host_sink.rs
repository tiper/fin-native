//! Neutral [`PacketSink`] implementation for the desktop simulator (`plxnative-sim`) and
//! host unit tests.
//!
//! `HostPacketSink` implements [`PacketSink`] directly without `ffi_host::HostSink`, `VideoSink`,
//! Starfish JSON Load payloads, or ACB plane bindings. Video AUs are forwarded to an injected
//! [`FrameSink`] (the simulator's `SimVideo` decoder on desktop, or [`NoFrames`] in tests), while a
//! monotonic wall-clock timer advances the polled presentation clock from `start`/`resume` through
//! `pause`, `set_rate`, `seek`, `stop_clock_at`, `FirstPicture`, and `Eos`.

use crate::shared::FEED_SHARED;
use plx_base::eventlog::log;
use plx_base::task::MainThread;
use plx_playback_contract::feed::SinkPhase;
use plx_playback_contract::packet_sink::{
    AccessUnit, BitstreamFormat, BitstreamPrefs, ClockKind, ClockSample, ConfigureTiming,
    DisplayFacts, DisplayKind, OpenAnswer, OpenFacts, OpenFailure, OpenFailureKind, PacketSink,
    PictureSignal, PrerollStyle, RateSupport, Rect, ReleaseOutcome, ReleaseStyle, ReleaseTail,
    ReleaseTicket, SeekAnswer, SeekResume, SeekStyle, SessionOpen, SinkEpoch, SinkErrorClass,
    SinkEvent, SinkTraits, Size, StreamConfig, StreamKind, Submit, Timestamp, TrackSwitch, Verb,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::task::Poll;
#[cfg(any(test, feature = "test-support"))]
use std::time::Duration;
use std::time::Instant;

/// Optional host-side decoded picture consumer. The desktop simulator supplies `SimVideo`; host
/// unit tests supply [`NoFrames`].
pub trait FrameSink: Sync {
    fn load(&self, codec: &str, clock: fn() -> i64);
    fn flush(&self);
    fn feed(&self, au: &[u8], pts: i64);
    fn stop(&self);
}

/// No-op [`FrameSink`] for headless host unit tests.
pub struct NoFrames;

impl FrameSink for NoFrames {
    fn load(&self, _: &str, _: fn() -> i64) {}
    fn flush(&self) {}
    fn feed(&self, _: &[u8], _: i64) {}
    fn stop(&self) {}
}

fn default_media_to_fed(media_ns: i64) -> i64 {
    FEED_SHARED.media_to_fed(media_ns)
}

fn zero_frame_clock() -> i64 {
    0
}

/// Composition hooks injected into [`HostPacketSink`].
pub struct HostHooks {
    pub media_to_fed: fn(i64) -> i64,
    pub frames: &'static dyn FrameSink,
    pub frame_clock: fn() -> i64,
    pub use_triggers: bool,
}

impl HostHooks {
    /// Always-armed hooks over `frames` for headless unit tests.
    pub const fn over(frames: &'static dyn FrameSink) -> Self {
        Self {
            media_to_fed: default_media_to_fed,
            frames,
            frame_clock: zero_frame_clock,
            use_triggers: false,
        }
    }

    /// Trigger-gated desktop hooks (`plxnative-clocksink`, `plxnative-refuseload`) wired to the
    /// simulator's `frame_clock` function.
    pub const fn triggered(frames: &'static dyn FrameSink, frame_clock: fn() -> i64) -> Self {
        Self {
            media_to_fed: default_media_to_fed,
            frames,
            frame_clock,
            use_triggers: true,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
struct TestState {
    play_calls: usize,
    pause_calls: usize,
    flush_calls: usize,
    release_calls: usize,
    video_aus: usize,
    audio_aus: usize,
    seek_log_ms: Vec<i64>,
    verb_order: Vec<String>,
    video_backpressure: bool,
    audio_backpressure: bool,
    open_refusal: bool,
    async_open_refusal: bool,
    pause_refusal: bool,
    play_refusal: bool,
    seek_refusal: bool,
    open_held: bool,
    pending_open: Option<(SinkEpoch, i32, bool)>,
    release_delay_ms: u64,
    clock_hushed: bool,
    manual_clock_at: Option<Instant>,
}

#[cfg(any(test, feature = "test-support"))]
impl TestState {
    const fn new() -> Self {
        Self {
            play_calls: 0,
            pause_calls: 0,
            flush_calls: 0,
            release_calls: 0,
            video_aus: 0,
            audio_aus: 0,
            seek_log_ms: Vec::new(),
            verb_order: Vec::new(),
            video_backpressure: false,
            audio_backpressure: false,
            open_refusal: false,
            async_open_refusal: false,
            pause_refusal: false,
            play_refusal: false,
            seek_refusal: false,
            open_held: false,
            pending_open: None,
            release_delay_ms: 0,
            clock_hushed: false,
            manual_clock_at: None,
        }
    }
}

#[derive(Debug)]
struct HostState {
    epoch: Option<SinkEpoch>,
    phase: SinkPhase,
    playing: bool,
    base_ns: i64,
    resumed_at: Option<Instant>,
    rate_permille: i32,
    fed_max_ns: i64,
    stop_at_media_ns: i64,
    volume: u8,
    backpressure: bool,
    first_picture_emitted: bool,
    eos_pending: bool,
    eos_emitted: bool,
    accepted_aus: usize,
    mailbox: VecDeque<(SinkEpoch, SinkEvent)>,
    #[cfg(any(test, feature = "test-support"))]
    test: TestState,
}

impl HostState {
    const fn new() -> Self {
        Self {
            epoch: None,
            phase: SinkPhase::Idle,
            playing: false,
            base_ns: 0,
            resumed_at: None,
            rate_permille: 1000,
            fed_max_ns: i64::MIN,
            stop_at_media_ns: i64::MAX,
            volume: 100,
            backpressure: false,
            first_picture_emitted: false,
            eos_pending: false,
            eos_emitted: false,
            accepted_aus: 0,
            mailbox: VecDeque::new(),
            #[cfg(any(test, feature = "test-support"))]
            test: TestState::new(),
        }
    }

    fn clock_instant(&self) -> Instant {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(at) = self.test.manual_clock_at {
            return at;
        }
        Instant::now()
    }
}

/// Neutral simulator/test [`PacketSink`].
pub struct HostPacketSink {
    hooks: HostHooks,
    state: Mutex<HostState>,
    /// 0 = uninitialized, 1 = disabled, 2 = enabled (for `use_triggers`).
    trigger_enabled: AtomicU8,
    /// Remaining `plxnative-refuseload` refusals (`-1` = uninitialized, `i64::MAX` = unlimited).
    refusals_left: AtomicI64,
    open_worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl HostPacketSink {
    /// Canonical traits of the neutral host simulator sink.
    pub const TRAITS: SinkTraits = SinkTraits {
        bitstream: BitstreamPrefs {
            h264: BitstreamFormat::AnnexB { in_band_params: true },
            hevc: BitstreamFormat::AnnexB { in_band_params: true },
            av1: BitstreamFormat::LengthPrefixed { needs_codec_data: false },
            aac_adts: true,
        },
        clock: ClockKind::Polled,
        first_picture: PictureSignal::Event,
        presented_counter: false,
        seek: SeekStyle::InPlace { resume: SeekResume::SameTarget },
        preroll: PrerollStyle::PlayAtOpenUnlessPriming,
        configure: ConfigureTiming::AtOpen,
        release: ReleaseStyle::Blocking { off_frame: false },
        display: DisplayKind::AppComposited,
        rate: RateSupport::AtOpen { min_permille: 500, max_permille: 2000 },
        audio_pts_offset: false,
        track_switch: TrackSwitch::Reopen,
        pcm_s16le_only: false,
    };

    /// Always-armed host packet sink for unit tests.
    pub const fn new(hooks: HostHooks) -> Self {
        let use_triggers = hooks.use_triggers;
        Self {
            hooks,
            state: Mutex::new(HostState::new()),
            trigger_enabled: AtomicU8::new(if use_triggers { 0 } else { 2 }),
            refusals_left: AtomicI64::new(if use_triggers { -1 } else { 0 }),
            open_worker: Mutex::new(None),
        }
    }

    /// Trigger-gated desktop simulator host packet sink (`plxnative-clocksink` /
    /// `plxnative-refuseload`).
    pub const fn from_triggers(hooks: HostHooks) -> Self {
        Self::new(hooks)
    }

    fn is_enabled(&self) -> bool {
        match self.trigger_enabled.load(Ordering::Relaxed) {
            2 => true,
            1 => false,
            _ => {
                let on = !self.hooks.use_triggers || plx_base::devtrig::flag("clocksink");
                if on && self.hooks.use_triggers {
                    log(
                        "clocksink: ARMED (HostPacketSink) — AUs are accepted and the presentation \
                         clock runs cleanly",
                    );
                }
                self.trigger_enabled
                    .store(if on { 2 } else { 1 }, Ordering::Relaxed);
                on
            }
        }
    }

    /// Override trigger enablement in tests that exercise `from_triggers`.
    pub fn force_enabled_for_test(&self, on: bool) {
        self.trigger_enabled
            .store(if on { 2 } else { 1 }, Ordering::Relaxed);
    }

    fn parse_refusal_spec(spec: Option<&str>) -> i64 {
        match spec {
            None => 0,
            Some(v) if v.trim().is_empty() => i64::MAX,
            Some(v) => v.trim().parse::<i64>().unwrap_or(0).max(0),
        }
    }

    #[cfg(test)]
    fn force_refusals_for_test(&self, spec: Option<&str>) {
        self.refusals_left
            .store(Self::parse_refusal_spec(spec), Ordering::Relaxed);
    }

    fn take_refusal_if_armed(&self) -> bool {
        if self.refusals_left.load(Ordering::Relaxed) < 0 {
            let parsed = Self::parse_refusal_spec(plx_base::devtrig::read("refuseload").as_deref());
            if parsed > 0 {
                log(&format!(
                    "clocksink: plxnative-refuseload armed — the next {} Load(s) get async refusal \
                     code 601 after open returns Started",
                    if parsed == i64::MAX {
                        "∞".to_string()
                    } else {
                        parsed.to_string()
                    }
                ));
            }
            let _ = self.refusals_left.compare_exchange(
                -1,
                parsed,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        loop {
            let left = self.refusals_left.load(Ordering::Relaxed);
            if left <= 0 {
                return false;
            }
            let next = if left == i64::MAX { left } else { left - 1 };
            if self
                .refusals_left
                .compare_exchange(left, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                log(&format!(
                    "clocksink: Load async-REFUSED by plxnative-refuseload ({} remaining)",
                    if next == i64::MAX {
                        "∞".to_string()
                    } else {
                        next.to_string()
                    }
                ));
                return true;
            }
        }
    }

    fn fed_to_sink_ns(fed_ns: i64, rate_permille: i32) -> i64 {
        ((i128::from(fed_ns) * 1000) / i128::from(rate_permille.max(1)))
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    fn sink_to_fed_ns(sink_ns: i64, rate_permille: i32) -> i64 {
        ((i128::from(sink_ns) * i128::from(rate_permille)) / 1000)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    /// Current sink-timeline clock position (ns), for decoded frame consumers (`SimVideo`) whose
    /// fed `au.pts` values arrive in sink wall-clock units (`to_sink_ns`).
    pub fn sink_clock_ns(&self) -> i64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_none() || st.phase < SinkPhase::Priming || st.phase >= SinkPhase::Releasing {
            return 0;
        }
        self.compute_position_ns(&mut st)
    }

    /// Arm (or clear with `None`) a media-timeline stop point for simulator screenshot harnesses.
    pub fn stop_clock_at(&self, media_ns: Option<i64>) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(media_ns) = media_ns else {
            st.stop_at_media_ns = i64::MAX;
            return false;
        };
        let pos_sink = self.compute_position_ns(&mut st);
        let cap_fed = (self.hooks.media_to_fed)(media_ns).max(0);
        let cap_sink = Self::fed_to_sink_ns(cap_fed, st.rate_permille).max(0);
        if pos_sink > cap_sink {
            return false;
        }
        st.stop_at_media_ns = media_ns;
        true
    }

    /// Advance and clamp the internal clock in **sink wall-clock units** (`au.pts` / `seek` units).
    fn compute_position_ns(&self, st: &mut HostState) -> i64 {
        let now = st.clock_instant();
        let raw = if let Some(since) = st.resumed_at {
            let elapsed_ns = now
                .saturating_duration_since(since)
                .as_nanos()
                .min(i128::from(i64::MAX) as u128) as i64;
            st.base_ns.saturating_add(elapsed_ns)
        } else {
            st.base_ns
        };
        let mut clamped = if st.fed_max_ns == i64::MIN {
            st.base_ns
        } else {
            raw.min(st.fed_max_ns.max(st.base_ns))
        };
        if st.stop_at_media_ns != i64::MAX {
            let cap_fed = (self.hooks.media_to_fed)(st.stop_at_media_ns).max(0);
            let cap_sink = Self::fed_to_sink_ns(cap_fed, st.rate_permille).max(0);
            clamped = clamped.min(cap_sink);
        }
        if st.playing {
            st.base_ns = clamped;
            st.resumed_at = Some(now);
        }
        clamped
    }

    fn push_event(st: &mut HostState, event: SinkEvent) {
        if let Some(epoch) = st.epoch {
            st.mailbox.push_back((epoch, event));
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl HostPacketSink {
    /// Construct an always-armed headless test instance.
    pub const fn new_test() -> Self {
        Self::new(HostHooks::over(&NoFrames))
    }

    /// Reset all sink and test-probe state cleanly to `Idle`.
    pub fn reset(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *st = HostState::new();
    }

    pub fn play_calls(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.play_calls
    }

    pub fn pause_calls(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.pause_calls
    }

    pub fn flush_calls(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.flush_calls
    }

    pub fn release_calls(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.release_calls
    }

    pub fn volume(&self) -> u8 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).volume
    }

    pub fn rate_permille(&self) -> i32 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).rate_permille
    }

    pub fn clock_running(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).playing
    }

    pub fn clock_position_ns(&self) -> i64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let sink_pos = self.compute_position_ns(&mut st);
        Self::sink_to_fed_ns(sink_pos, st.rate_permille)
    }

    pub fn clock_state(&self) -> (i64, bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let playing = st.playing;
        let sink_pos = self.compute_position_ns(&mut st);
        (Self::sink_to_fed_ns(sink_pos, st.rate_permille), playing)
    }

    /// Start the virtual clock running at `base_ns` (even before AUs arrive).
    pub fn clock_run(&self, base_ns: i64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_none() {
            st.epoch = Some(SinkEpoch(1));
        }
        if st.phase < SinkPhase::Presenting {
            st.phase = SinkPhase::Presenting;
        }
        let now = st.test.manual_clock_at.unwrap_or_else(Instant::now);
        st.test.manual_clock_at = Some(now);
        st.base_ns = Self::fed_to_sink_ns(base_ns, st.rate_permille);
        st.fed_max_ns = i64::MAX / 2;
        st.resumed_at = Some(now);
        st.playing = true;
    }

    /// Step virtual time forward deterministically by `ms` milliseconds.
    pub fn advance_clock_ms(&self, ms: i64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.compute_position_ns(&mut st);
        let prev_at = st.test.manual_clock_at.unwrap_or_else(Instant::now);
        let step = Duration::from_millis(ms.max(0) as u64);
        let next_at = prev_at + step;
        st.test.manual_clock_at = Some(next_at);
        if st.playing {
            let add_ns = ms.max(0).saturating_mul(1_000_000);
            let raw = st.base_ns.saturating_add(add_ns);
            st.base_ns = if st.fed_max_ns == i64::MIN {
                st.base_ns
            } else {
                raw.min(st.fed_max_ns.max(st.base_ns))
            };
            st.resumed_at = Some(next_at);
        }
    }

    pub fn set_clock_position_ns(&self, pos_ns: i64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let sink_ns = Self::fed_to_sink_ns(pos_ns, st.rate_permille);
        st.base_ns = sink_ns;
        st.fed_max_ns = st.fed_max_ns.max(sink_ns);
        if let Some(at) = st.test.manual_clock_at.as_mut() {
            *at += Duration::from_millis(60);
        }
        if st.playing {
            st.resumed_at = Some(st.test.manual_clock_at.unwrap_or_else(Instant::now));
        }
    }

    pub fn hush_clock(&self, hush: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.clock_hushed = hush;
    }

    /// Pin the sink's clock to virtual time so only `advance_clock_ms` / `set_clock_position_ns`
    /// advance it (no wall-clock drift).
    pub fn freeze_clock(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let pos = self.compute_position_ns(&mut st);
        st.base_ns = pos;
        let now = st.test.manual_clock_at.unwrap_or_else(Instant::now);
        st.test.manual_clock_at = Some(now);
        if st.resumed_at.is_some() {
            st.resumed_at = Some(now);
        }
    }

    pub fn submitted_aus(&self, stream: StreamKind) -> usize {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match stream {
            StreamKind::Video => st.test.video_aus,
            StreamKind::Audio => st.test.audio_aus,
        }
    }

    pub fn video_feed_count(&self) -> usize {
        self.submitted_aus(StreamKind::Video)
    }

    pub fn audio_feed_count(&self) -> usize {
        self.submitted_aus(StreamKind::Audio)
    }

    pub fn seek_log(&self) -> Vec<i64> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.seek_log_ms.clone()
    }

    pub fn verb_order(&self) -> Vec<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.verb_order.clone()
    }

    pub fn reset_verb_probe(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.test.verb_order.clear();
        st.volume = 100;
    }

    pub fn set_backpressure(&self, backpressure: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.backpressure = backpressure;
        if !backpressure {
            st.test.video_backpressure = false;
            st.test.audio_backpressure = false;
        }
    }

    pub fn set_stream_backpressure(&self, stream: StreamKind, backpressure: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match stream {
            StreamKind::Video => st.test.video_backpressure = backpressure,
            StreamKind::Audio => st.test.audio_backpressure = backpressure,
        }
    }

    pub fn set_open_refusal(&self, refuse: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.open_refusal = refuse;
    }

    pub fn set_open_worker(&self, th: std::thread::JoinHandle<()>) {
        *self.open_worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(th);
    }

    pub fn take_open_worker(&self) -> Option<std::thread::JoinHandle<()>> {
        self.open_worker.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn set_async_open_refusal(&self, refuse: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.async_open_refusal = refuse;
    }

    pub fn set_pause_refusal(&self, refuse: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.pause_refusal = refuse;
    }

    pub fn set_play_refusal(&self, refuse: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.play_refusal = refuse;
    }

    pub fn set_seek_refusal(&self, refuse: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.seek_refusal = refuse;
    }

    pub fn hold_open(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.open_held = true;
    }

    pub fn release_open_hold(&self) {
        let released = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.test.open_held = false;
            let Some((epoch, rate, wants_audio)) = st.test.pending_open.take() else {
                return;
            };
            if st.epoch != Some(epoch) || st.phase >= SinkPhase::Releasing {
                return;
            }
            st.phase = SinkPhase::Priming;
            st.mailbox.push_back((
                epoch,
                SinkEvent::Opened(Ok(OpenFacts {
                    audio_pts_offset_ns: 0,
                    applied_rate_permille: rate,
                })),
            ));
            st.mailbox.push_back((
                epoch,
                SinkEvent::ReadyForData {
                    stream: StreamKind::Video,
                },
            ));
            if wants_audio {
                st.mailbox.push_back((
                    epoch,
                    SinkEvent::ReadyForData {
                        stream: StreamKind::Audio,
                    },
                ));
            }
            true
        };
        if released {
            (self.hooks.frames).load("", self.hooks.frame_clock);
        }
    }

    pub fn delay_release_ms(&self, ms: u64) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).test.release_delay_ms = ms;
    }

    pub fn push_test_event(&self, event: SinkEvent) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Self::push_event(&mut st, event);
    }
}

impl HostPacketSink {
    fn test_async_open_refusal(st: &HostState) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            return st.test.async_open_refusal;
        }
        #[allow(unreachable_code)]
        {
            let _ = st;
            false
        }
    }

    fn test_open_held(st: &HostState) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            return st.test.open_held;
        }
        #[allow(unreachable_code)]
        {
            let _ = st;
            false
        }
    }

    fn test_stream_backpressure(st: &HostState, stream: StreamKind) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            return match stream {
                StreamKind::Video => st.test.video_backpressure,
                StreamKind::Audio => st.test.audio_backpressure,
            };
        }
        #[allow(unreachable_code)]
        {
            let _ = (st, stream);
            false
        }
    }
}

impl PacketSink for HostPacketSink {
    fn traits(&self) -> &SinkTraits {
        &Self::TRAITS
    }

    fn open(&self, _mt: &MainThread, session: &SessionOpen, epoch: SinkEpoch) -> OpenAnswer {
        if !self.is_enabled() {
            return OpenAnswer::Refused;
        }
        let rate = if session.rate_permille == 0 {
            1000
        } else if (500..=2000).contains(&session.rate_permille) {
            session.rate_permille
        } else {
            return OpenAnswer::Refused;
        };
        let codec = session.video.as_ref().map_or("", |v| v.codec.as_str());
        let (refused, held) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(any(test, feature = "test-support"))]
            if st.test.open_refusal {
                return OpenAnswer::Refused;
            }
            let test_async_refusal = Self::test_async_open_refusal(&st);
            let open_held = Self::test_open_held(&st);
            let refused = self.take_refusal_if_armed() || test_async_refusal;
            st.mailbox.clear();
            st.epoch = Some(epoch);
            st.playing = false;
            // `feed_stream` rebases initial opens (including resumes) to fed-pts 0 via `pts_shift`,
            // so the sink wall-clock starts at 0 rather than `session.start`.
            st.base_ns = 0;
            st.resumed_at = None;
            st.rate_permille = rate;
            st.fed_max_ns = i64::MIN;
            st.stop_at_media_ns = i64::MAX;
            st.first_picture_emitted = false;
            st.eos_pending = false;
            st.eos_emitted = false;
            st.accepted_aus = 0;
            #[cfg(any(test, feature = "test-support"))]
            {
                st.test.pending_open = None;
            }
            if refused {
                st.phase = SinkPhase::Opening;
                st.mailbox.push_back((
                    epoch,
                    SinkEvent::Error {
                        class: SinkErrorClass::Pipeline,
                        code: 601,
                    },
                ));
                st.mailbox.push_back((
                    epoch,
                    SinkEvent::Opened(Err(OpenFailure {
                        kind: OpenFailureKind::Refused,
                        code: 601,
                    })),
                ));
                (true, false)
            } else if open_held {
                st.phase = SinkPhase::Opening;
                #[cfg(any(test, feature = "test-support"))]
                {
                    st.test.pending_open =
                        Some((epoch, rate, !session.hints.no_audio && session.audio.is_some()));
                }
                (false, true)
            } else {
                st.phase = SinkPhase::Priming;
                st.mailbox.push_back((
                    epoch,
                    SinkEvent::Opened(Ok(OpenFacts {
                        audio_pts_offset_ns: 0,
                        applied_rate_permille: rate,
                    })),
                ));
                st.mailbox.push_back((
                    epoch,
                    SinkEvent::ReadyForData {
                        stream: StreamKind::Video,
                    },
                ));
                if !session.hints.no_audio && session.audio.is_some() {
                    st.mailbox.push_back((
                        epoch,
                        SinkEvent::ReadyForData {
                            stream: StreamKind::Audio,
                        },
                    ));
                }
                (false, false)
            }
        };
        if !refused && !held {
            (self.hooks.frames).load(codec, self.hooks.frame_clock);
        }
        OpenAnswer::Started
    }

    fn configure(&self, _mt: &MainThread, _stream: &StreamConfig) -> Verb {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_some() && st.phase >= SinkPhase::Configuring && st.phase < SinkPhase::Releasing {
            Verb::Ok
        } else {
            Verb::Refused(-1)
        }
    }

    fn submit(&self, _mt: &MainThread, au: &AccessUnit<'_>) -> Submit {
        let feed_video = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.epoch.is_none() || st.phase < SinkPhase::Priming || st.phase >= SinkPhase::Releasing {
                return Submit::Rejected(-1);
            }
            let stream_bp = Self::test_stream_backpressure(&st, au.stream);
            if st.backpressure || stream_bp {
                return Submit::Full;
            }
            st.accepted_aus += 1;
            #[cfg(any(test, feature = "test-support"))]
            match au.stream {
                StreamKind::Video => st.test.video_aus += 1,
                StreamKind::Audio => st.test.audio_aus += 1,
            }
            if au.stream == StreamKind::Video {
                st.fed_max_ns = st.fed_max_ns.max(au.pts.0);
                if st.playing && !st.first_picture_emitted {
                    st.first_picture_emitted = true;
                    Self::push_event(&mut st, SinkEvent::FirstPicture);
                }
                true
            } else {
                false
            }
        };
        if feed_video {
            (self.hooks.frames).feed(au.data, au.pts.0);
        }
        Submit::Accepted
    }

    fn start(&self, _mt: &MainThread) -> Verb {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_none() || st.phase < SinkPhase::Priming || st.phase >= SinkPhase::Releasing {
            return Verb::Refused(-1);
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            st.test.play_calls += 1;
            st.test.verb_order.push("play".to_string());
            if st.test.play_refusal {
                return Verb::Refused(0);
            }
        }
        st.phase = SinkPhase::Presenting;
        st.playing = true;
        if st.resumed_at.is_none() {
            st.resumed_at = Some(st.clock_instant());
        }
        if st.fed_max_ns != i64::MIN && !st.first_picture_emitted {
            st.first_picture_emitted = true;
            Self::push_event(&mut st, SinkEvent::FirstPicture);
        }
        Verb::Ok
    }

    fn pause(&self, _mt: &MainThread) -> Verb {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_none() || st.phase >= SinkPhase::Releasing {
            return Verb::Refused(-1);
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            st.test.pause_calls += 1;
            st.test.verb_order.push("pause".to_string());
            if st.test.pause_refusal {
                return Verb::Refused(0);
            }
        }
        let pos = self.compute_position_ns(&mut st);
        st.base_ns = pos;
        st.resumed_at = None;
        st.playing = false;
        Verb::Ok
    }

    fn resume(&self, _mt: &MainThread) -> Verb {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_none() || st.phase >= SinkPhase::Releasing {
            return Verb::Refused(-1);
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            st.test.play_calls += 1;
            st.test.verb_order.push("play".to_string());
            if st.test.play_refusal {
                return Verb::Refused(0);
            }
        }
        st.phase = SinkPhase::Presenting;
        st.playing = true;
        if st.resumed_at.is_none() {
            st.resumed_at = Some(st.clock_instant());
        }
        if st.fed_max_ns != i64::MIN && !st.first_picture_emitted {
            st.first_picture_emitted = true;
            Self::push_event(&mut st, SinkEvent::FirstPicture);
        }
        Verb::Ok
    }

    fn set_volume(&self, _mt: &MainThread, percent: u8) -> Verb {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_none() || st.phase >= SinkPhase::Releasing {
            return Verb::Refused(-1);
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            st.test.verb_order.push(format!("volume:{percent}"));
        }
        st.volume = percent;
        Verb::Ok
    }

    fn set_rate(&self, _mt: &MainThread, permille: i32) -> Verb {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_none()
            || st.phase >= SinkPhase::Releasing
            || !(500..=2000).contains(&permille)
        {
            return Verb::Refused(-1);
        }
        let pos = self.compute_position_ns(&mut st);
        let old_rate = st.rate_permille;
        st.base_ns = ((i128::from(pos) * i128::from(old_rate)) / i128::from(permille))
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        st.rate_permille = permille;
        st.resumed_at = st.playing.then(|| st.clock_instant());
        Verb::Ok
    }

    fn seek(&self, _mt: &MainThread, target: Timestamp) -> SeekAnswer {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.epoch.is_none() || st.phase >= SinkPhase::Releasing {
                return SeekAnswer::Refused;
            }
            #[cfg(any(test, feature = "test-support"))]
            {
                st.test.seek_log_ms.push(target.0 / 1_000_000);
                if st.test.seek_refusal {
                    return SeekAnswer::Refused;
                }
            }
            st.base_ns = target.0.max(0);
            st.resumed_at = st.playing.then(|| st.clock_instant());
            st.fed_max_ns = i64::MIN;
            st.first_picture_emitted = false;
            st.eos_pending = false;
            st.eos_emitted = false;
            Self::push_event(
                &mut st,
                SinkEvent::SeekReady {
                    stream: StreamKind::Video,
                    resume_from: target,
                },
            );
            Self::push_event(&mut st, SinkEvent::SeekDone);
        }
        (self.hooks.frames).flush();
        SeekAnswer::Accepted
    }

    fn end_of_stream(&self, _mt: &MainThread, stream: StreamKind) -> Verb {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_none() || st.phase >= SinkPhase::Releasing {
            return Verb::Refused(-1);
        }
        if stream == StreamKind::Video {
            st.eos_pending = true;
        }
        Verb::Ok
    }

    fn place(&self, _mt: &MainThread, _src: Size, _dst: Rect) -> Verb {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.epoch.is_some() && st.phase < SinkPhase::Releasing {
            Verb::Ok
        } else {
            Verb::Refused(-1)
        }
    }

    fn clock(&self) -> ClockSample {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(any(test, feature = "test-support"))]
        if st.test.clock_hushed {
            return ClockSample::Unknown;
        }
        if st.epoch.is_none() || st.phase < SinkPhase::Priming || st.phase >= SinkPhase::Releasing {
            return ClockSample::Unknown;
        }
        let sink_pos = self.compute_position_ns(&mut st);
        let fed_pos = Self::sink_to_fed_ns(sink_pos, st.rate_permille);
        ClockSample::Known {
            media: Timestamp(fed_pos),
            at: st.clock_instant(),
        }
    }

    fn drain_events(&self, _mt: &MainThread, out: &mut Vec<SinkEvent>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let active = st.epoch;
        while let Some((ev_epoch, ev)) = st.mailbox.pop_front() {
            if Some(ev_epoch) == active {
                out.push(ev);
            }
        }
        if active.is_some() && st.eos_pending && !st.eos_emitted && st.playing {
            let pos = self.compute_position_ns(&mut st);
            if st.fed_max_ns == i64::MIN || pos >= st.fed_max_ns {
                st.eos_emitted = true;
                out.push(SinkEvent::Eos);
            }
        }
    }

    fn release(&self, _ticket: ReleaseTicket) -> ReleaseOutcome {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.epoch = None;
            st.phase = SinkPhase::Releasing;
            st.playing = false;
            st.resumed_at = None;
            st.mailbox.clear();
            #[cfg(any(test, feature = "test-support"))]
            {
                st.test.release_calls += 1;
                st.test.pending_open = None;
            }
        }
        (self.hooks.frames).stop();
        ReleaseOutcome::Released
    }

    fn finish_release(&self, _mt: &MainThread) -> Poll<ReleaseTail> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let delay_ms = self.state.lock().unwrap_or_else(|e| e.into_inner()).test.release_delay_ms;
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.phase = SinkPhase::Idle;
        Poll::Ready(ReleaseTail::Done)
    }

    fn display_facts(&self) -> DisplayFacts {
        DisplayFacts {
            lacks_video_path: !self.is_enabled(),
            mode_tag: "sim",
            diag_label: "host simulator",
            window_id_present: false,
        }
    }

    fn open_worker_finished(&self) -> bool {
        self.open_worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|th| th.is_finished())
    }

    fn join_open_worker(&self, _may_abandon: bool) -> bool {
        let th = self
            .open_worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(th) = th {
            plx_base::task::join("media", th);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_playback_contract::packet_sink::{AuSide, KeyKind};
    use plx_playback_contract::packet_sink_fake::{
        run_packet_sink_conformance, sample_session_open, PacketSinkProbe,
    };
    use std::sync::atomic::AtomicUsize;

    const TEST_ANNEXB_AU: [u8; 8] = [0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21];

    fn sample_video_au(pts: Timestamp) -> AccessUnit<'static> {
        AccessUnit {
            stream: StreamKind::Video,
            data: &TEST_ANNEXB_AU,
            pts,
            duration: Some(std::time::Duration::from_millis(33)),
            key: KeyKind::Key,
            side: AuSide::None,
        }
    }

    struct HostProbe;

    impl PacketSinkProbe<HostPacketSink> for HostProbe {
        fn post_event(&self, sink: &HostPacketSink, epoch: SinkEpoch, event: SinkEvent) {
            let mut st = sink.state.lock().unwrap();
            if st.epoch == Some(epoch) {
                st.mailbox.push_back((epoch, event));
            }
        }

        fn arm_backpressure(&self, sink: &HostPacketSink) {
            sink.state.lock().unwrap().backpressure = true;
        }

        fn clear_backpressure(&self, sink: &HostPacketSink) {
            sink.state.lock().unwrap().backpressure = false;
        }

        fn accepted_au_count(&self, sink: &HostPacketSink) -> Option<usize> {
            Some(sink.state.lock().unwrap().accepted_aus)
        }

        fn complete_seek(&self, _sink: &HostPacketSink, _epoch: SinkEpoch, _target: Timestamp) {
            // HostPacketSink::seek posts SeekReady + SeekDone synchronously.
        }

        fn complete_release(&self, _sink: &HostPacketSink, _epoch: SinkEpoch) {}
    }

    fn mt() -> MainThread {
        unsafe { MainThread::assume() }
    }

    #[test]
    fn host_packet_sink_passes_contract_conformance() {
        run_packet_sink_conformance(|| HostPacketSink::new(HostHooks::over(&NoFrames)), &HostProbe);
    }

    #[test]
    fn host_packet_sink_reports_desktop_traits_and_display_facts() {
        let sink = HostPacketSink::new(HostHooks::over(&NoFrames));
        let t = sink.traits();
        assert_eq!(t.display, DisplayKind::AppComposited);
        assert_eq!(t.clock, ClockKind::Polled);
        assert_eq!(t.first_picture, PictureSignal::Event);
        assert_eq!(t.configure, ConfigureTiming::AtOpen);
        assert_eq!(t.release, ReleaseStyle::Blocking { off_frame: false });
        assert_eq!(
            t.seek,
            SeekStyle::InPlace {
                resume: SeekResume::SameTarget
            }
        );
        assert_eq!(
            sink.display_facts(),
            DisplayFacts {
                lacks_video_path: false,
                mode_tag: "sim",
                diag_label: "host simulator",
                window_id_present: false,
            }
        );
    }

    #[test]
    fn clock_polling_pause_resume_stop_clock_at_first_picture_eos_and_release() {
        let sink = HostPacketSink::new(HostHooks::over(&NoFrames));
        let m = mt();
        assert_eq!(sink.clock(), ClockSample::Unknown);
        assert_eq!(
            sink.open(&m, &sample_session_open(), SinkEpoch(1)),
            OpenAnswer::Started
        );

        let mut events = Vec::new();
        sink.drain_events(&m, &mut events);
        assert!(events.iter().any(|e| matches!(e, SinkEvent::Opened(Ok(_)))));

        // Submit video AUs up to 40 ms and start playback.
        let au = sample_video_au(Timestamp(40_000_000));
        assert_eq!(sink.submit(&m, &au), Submit::Accepted);
        assert_eq!(sink.start(&m), Verb::Ok);

        events.clear();
        sink.drain_events(&m, &mut events);
        assert_eq!(events, [SinkEvent::FirstPicture]);

        std::thread::sleep(std::time::Duration::from_millis(12));
        let t1 = match sink.clock() {
            ClockSample::Known { media, .. } => media.0,
            ClockSample::Unknown => panic!("expected Known clock while playing"),
        };
        assert!(t1 > 0, "expected polled clock to advance: {t1}");

        // Pause freezes the clock.
        assert_eq!(sink.pause(&m), Verb::Ok);
        let paused_at = match sink.clock() {
            ClockSample::Known { media, .. } => media.0,
            ClockSample::Unknown => panic!("expected Known clock while paused"),
        };
        std::thread::sleep(std::time::Duration::from_millis(12));
        let after_pause = match sink.clock() {
            ClockSample::Known { media, .. } => media.0,
            ClockSample::Unknown => panic!("expected Known clock while paused"),
        };
        assert_eq!(after_pause, paused_at, "paused clock must remain stationary");

        // Arm stop_clock_at ahead of current position; clock must freeze at the cap.
        let cap_ns = paused_at + 5_000_000;
        let au2 = sample_video_au(Timestamp(200_000_000));
        assert_eq!(sink.submit(&m, &au2), Submit::Accepted);
        assert!(sink.stop_clock_at(Some(cap_ns)));
        assert!(!sink.stop_clock_at(Some(0)), "stop behind clock must return false");

        assert_eq!(sink.resume(&m), Verb::Ok);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let capped = match sink.clock() {
            ClockSample::Known { media, .. } => media.0,
            ClockSample::Unknown => panic!("expected Known clock while stopped at cap"),
        };
        assert!(capped <= cap_ns, "clock {capped} exceeded stop_clock_at {cap_ns}");

        // Lift cap and finish stream for Eos.
        assert!(!sink.stop_clock_at(None));
        let au_short = sample_video_au(Timestamp(capped + 5_000_000));
        assert_eq!(sink.submit(&m, &au_short), Submit::Accepted);
        assert_eq!(sink.end_of_stream(&m, StreamKind::Video), Verb::Ok);

        // Drain once clock plays out past the last submitted AU (200 ms -> wait or test directly
        // with seek near end).
        assert_eq!(sink.seek(&m, Timestamp(200_000_000)), SeekAnswer::Accepted);
        events.clear();
        sink.drain_events(&m, &mut events);
        assert!(events.contains(&SinkEvent::SeekReady {
            stream: StreamKind::Video,
            resume_from: Timestamp(200_000_000)
        }));
        assert!(events.contains(&SinkEvent::SeekDone));

        assert_eq!(
            sink.submit(&m, &sample_video_au(Timestamp(205_000_000))),
            Submit::Accepted
        );
        assert_eq!(sink.end_of_stream(&m, StreamKind::Video), Verb::Ok);
        std::thread::sleep(std::time::Duration::from_millis(12));
        events.clear();
        sink.drain_events(&m, &mut events);
        assert!(events.contains(&SinkEvent::FirstPicture));
        assert!(events.contains(&SinkEvent::Eos), "expected Eos after drain: {events:?}");

        assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
        assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
        assert_eq!(sink.clock(), ClockSample::Unknown);
    }

    #[test]
    fn frame_sink_hooks_receive_load_feed_flush_and_stop() {
        static LOADS: AtomicUsize = AtomicUsize::new(0);
        static FLUSHES: AtomicUsize = AtomicUsize::new(0);
        static FEEDS: AtomicUsize = AtomicUsize::new(0);
        static STOPS: AtomicUsize = AtomicUsize::new(0);

        struct CountingFrames;
        impl FrameSink for CountingFrames {
            fn load(&self, codec: &str, _: fn() -> i64) {
                assert_eq!(codec, "h264");
                LOADS.fetch_add(1, Ordering::Relaxed);
            }
            fn flush(&self) {
                FLUSHES.fetch_add(1, Ordering::Relaxed);
            }
            fn feed(&self, _: &[u8], _: i64) {
                FEEDS.fetch_add(1, Ordering::Relaxed);
            }
            fn stop(&self) {
                STOPS.fetch_add(1, Ordering::Relaxed);
            }
        }
        static FRAMES: CountingFrames = CountingFrames;
        let sink = HostPacketSink::new(HostHooks::over(&FRAMES));
        let m = mt();
        assert_eq!(
            sink.open(&m, &sample_session_open(), SinkEpoch(1)),
            OpenAnswer::Started
        );
        assert_eq!(
            sink.submit(&m, &sample_video_au(Timestamp(0))),
            Submit::Accepted
        );
        assert_eq!(sink.seek(&m, Timestamp(0)), SeekAnswer::Accepted);
        assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
        assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
        assert_eq!(LOADS.load(Ordering::Relaxed), 1);
        assert_eq!(FEEDS.load(Ordering::Relaxed), 1);
        assert_eq!(FLUSHES.load(Ordering::Relaxed), 1);
        assert_eq!(STOPS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn playback_speed_scales_fed_clock_without_scaling_sink_timeline() {
        let sink = HostPacketSink::new(HostHooks::over(&NoFrames));
        let m = mt();
        let mut session = sample_session_open();
        session.rate_permille = 1500;
        session.start = Timestamp(30_000_000_000);
        assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);

        // Initial open starts sink clock at 0 so pts_shift-rebased frames at 0 never clamp below base.
        assert_eq!(sink.sink_clock_ns(), 0);
        assert!(matches!(
            sink.clock(),
            ClockSample::Known {
                media: Timestamp(0),
                ..
            }
        ));

        // Seek close to 60 s sink wall time (90 s fed media time at 1.5x) and submit up to 60 s sink.
        assert_eq!(sink.seek(&m, Timestamp(59_990_000_000)), SeekAnswer::Accepted);
        assert_eq!(
            sink.submit(&m, &sample_video_au(Timestamp(60_000_000_000))),
            Submit::Accepted
        );
        assert_eq!(sink.start(&m), Verb::Ok);

        // Wait past the remaining 10 ms wall time; sink clock clamps to 60 s, fed clock returns 90 s.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(sink.sink_clock_ns(), 60_000_000_000);
        match sink.clock() {
            ClockSample::Known { media, .. } => assert_eq!(media, Timestamp(90_000_000_000)),
            ClockSample::Unknown => panic!("expected Known clock at 1.5x clamp"),
        }

        // Eos compares sink wall position (60 s) against fed_max_ns (60 s).
        assert_eq!(sink.end_of_stream(&m, StreamKind::Video), Verb::Ok);
        let mut events = Vec::new();
        sink.drain_events(&m, &mut events);
        assert!(events.contains(&SinkEvent::Eos), "expected Eos at 60s sink wall limit: {events:?}");

        // stop_clock_at converts fed media cap (90 s -> 60 s sink, or 89.995 s -> 59.9966 s sink).
        assert_eq!(sink.seek(&m, Timestamp(59_990_000_000)), SeekAnswer::Accepted);
        assert_eq!(
            sink.submit(&m, &sample_video_au(Timestamp(60_000_000_000))),
            Submit::Accepted
        );
        assert!(sink.stop_clock_at(Some(89_994_000_000)));
        std::thread::sleep(std::time::Duration::from_millis(15));
        match sink.clock() {
            ClockSample::Known { media, .. } => assert!(
                media.0 <= 89_994_000_000,
                "expected fed clock <= 89.994s under stop_clock_at, got {}",
                media.0
            ),
            ClockSample::Unknown => panic!("expected Known clock under stop_clock_at"),
        }
    }

    #[test]
    fn refuseload_bare_flag_refuses_every_load_asynchronously_with_601() {
        let sink = HostPacketSink::new(HostHooks::over(&NoFrames));
        sink.force_refusals_for_test(Some(""));
        let m = mt();
        let session = sample_session_open();

        for epoch in 1..=3 {
            assert_eq!(
                sink.open(&m, &session, SinkEpoch(epoch)),
                OpenAnswer::Started,
                "refuseload returns Started synchronously then posts async Error/Opened(Err)"
            );
            let mut events = Vec::new();
            sink.drain_events(&m, &mut events);
            assert_eq!(
                events,
                [
                    SinkEvent::Error {
                        class: SinkErrorClass::Pipeline,
                        code: 601,
                    },
                    SinkEvent::Opened(Err(OpenFailure {
                        kind: OpenFailureKind::Refused,
                        code: 601,
                    })),
                ],
                "unlimited refuseload must emit async Error(601) + Opened(Err(601)) on epoch {epoch}"
            );
            assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
            assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
        }
    }

    #[test]
    fn refuseload_counted_flag_refuses_n_times_then_allows_open() {
        let sink = HostPacketSink::new(HostHooks::over(&NoFrames));
        sink.force_refusals_for_test(Some("2"));
        let m = mt();
        let session = sample_session_open();

        for epoch in 1..=2 {
            assert_eq!(sink.open(&m, &session, SinkEpoch(epoch)), OpenAnswer::Started);
            let mut events = Vec::new();
            sink.drain_events(&m, &mut events);
            assert_eq!(
                events,
                [
                    SinkEvent::Error {
                        class: SinkErrorClass::Pipeline,
                        code: 601,
                    },
                    SinkEvent::Opened(Err(OpenFailure {
                        kind: OpenFailureKind::Refused,
                        code: 601,
                    })),
                ]
            );
            assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
            assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
        }

        // 3rd attempt succeeds normally with Opened(Ok).
        assert_eq!(sink.open(&m, &session, SinkEpoch(3)), OpenAnswer::Started);
        let mut events = Vec::new();
        sink.drain_events(&m, &mut events);
        assert!(
            events.iter().any(|e| matches!(e, SinkEvent::Opened(Ok(_)))),
            "3rd open after count=2 refusal must succeed: {events:?}"
        );
        assert!(!events.iter().any(|e| matches!(e, SinkEvent::Error { .. })));
    }

    #[test]
    fn host_packet_sink_test_controls_and_inspection_hooks() {
        let sink = HostPacketSink::new_test();
        sink.freeze_clock();
        let m = mt();
        let session = sample_session_open();

        // Sync open refusal
        sink.set_open_refusal(true);
        assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Refused);
        sink.set_open_refusal(false);

        // Held open + release_open_hold
        sink.hold_open();
        assert_eq!(sink.open(&m, &session, SinkEpoch(2)), OpenAnswer::Started);
        let mut events = Vec::new();
        sink.drain_events(&m, &mut events);
        assert!(events.is_empty(), "held open must not emit Opened yet");
        sink.release_open_hold();
        sink.drain_events(&m, &mut events);
        assert!(events.iter().any(|e| matches!(e, SinkEvent::Opened(Ok(_)))));

        // Submit + backpressure (stream & global) + verb probe + seek log
        assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(100_000_000))), Submit::Accepted);
        assert_eq!(sink.video_feed_count(), 1);
        assert_eq!(sink.audio_feed_count(), 0);
        sink.set_stream_backpressure(StreamKind::Video, true);
        assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(200_000_000))), Submit::Full);
        sink.set_backpressure(false);
        assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(200_000_000))), Submit::Accepted);
        assert_eq!(sink.video_feed_count(), 2);

        assert_eq!(sink.set_volume(&m, 0), Verb::Ok);
        assert_eq!(sink.volume(), 0);
        assert_eq!(sink.start(&m), Verb::Ok);
        assert_eq!(sink.play_calls(), 1);
        assert!(sink.clock_running());
        assert_eq!(sink.pause(&m), Verb::Ok);
        assert_eq!(sink.pause_calls(), 1);
        assert!(!sink.clock_running());
        assert_eq!(sink.verb_order(), vec!["volume:0", "play", "pause"]);
        sink.reset_verb_probe();
        assert!(sink.verb_order().is_empty());
        assert_eq!(sink.volume(), 100);

        // Virtual clock advance & hush
        assert_eq!(sink.resume(&m), Verb::Ok);
        sink.advance_clock_ms(120);
        assert_eq!(sink.clock_position_ns(), 120_000_000);
        sink.hush_clock(true);
        assert_eq!(sink.clock(), ClockSample::Unknown);
        sink.hush_clock(false);
        assert!(matches!(sink.clock(), ClockSample::Known { .. }));

        // Seek log + push_test_event + release
        assert_eq!(sink.seek(&m, Timestamp(5_000_000_000)), SeekAnswer::Accepted);
        assert_eq!(sink.seek_log(), vec![5_000]);
        sink.push_test_event(SinkEvent::Eos);
        events.clear();
        sink.drain_events(&m, &mut events);
        assert!(events.iter().any(|e| matches!(e, SinkEvent::Eos)));

        assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
        assert_eq!(sink.release_calls(), 1);
        assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));

        sink.reset();
        assert_eq!(sink.play_calls(), 0);
        assert_eq!(sink.video_feed_count(), 0);
        assert!(sink.seek_log().is_empty());
    }
}

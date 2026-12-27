//! `EsPlusSink`: Tizen Feed `PacketSink` runner backed by [`EsPlusMachine`] and `libesplusplayer.so`.
//!
//! One background worker thread (`esplus-worker`, spawned lazily via `plx_base::task::spawn` on
//! the first `open()`) exclusively owns the `libesplusplayer.so` handle and executes every native
//! call except `esplusplayer_set_ecore_display`, which runs on the host's main thread through
//! [`crate::espp::EsPlusOps::bind_display`] (`Hosted::on_host`).
//!
//! Callbacks from `libesplusplayer.so` arrive on arbitrary player threads and push into a `UserData`
//! target whose `Arc` count is freed ONLY when `esplusplayer_destroy` returns `0`; any non-zero
//! `destroy` or hung display bind quarantines the sink and keeps `UserData` alive so late C
//! callbacks never cause use-after-free.

use super::machine::{
    EmittedSinkEvent, EsPlusEffect, EsPlusEvent, EsPlusMachine, FeedUnavailableReason, SubmitGate,
    TeardownOutcome,
};
use crate::espp::{
    self, ApiLoadError, AudioStreamInfo, CallbackTarget, DisplayBindResult, EsCallback, EsHandle,
    EsPacket, EsPlusOps, MatroskaColor, RealEsPlusOps, UserData, VideoStreamInfo,
};
use plx_base::eventlog::log;
use plx_base::task::{self, MainThread};
use plx_playback_contract::packet_sink::{
    AccessUnit, AuSide, BitstreamFormat, BitstreamPrefs, ClockKind, ClockSample, ConfigureTiming,
    DisplayFacts, DisplayKind, OpenAnswer, PacketSink, PictureSignal, PrerollStyle, RateSupport,
    Rect, ReleaseOutcome, ReleaseStyle, ReleaseTail, ReleaseTicket, RouteAudioKind, SeekAnswer,
    SeekStyle, SessionOpen, SinkEpoch, SinkErrorClass, SinkEvent, SinkPhase, SinkTraits, Size,
    StreamConfig, StreamKind, Submit, Timestamp, TrackSwitch, Verb,
};
use plx_playback_contract::video::ContainerHdr;
use std::collections::VecDeque;
use std::ffi::{c_char, c_int};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::Poll;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Upper bound on AUs buffered between the main thread and `esplus-worker`.
pub const MAX_QUEUED_AUS: usize = 64;
const CLOCK_POLL_INTERVAL: Duration = Duration::from_millis(50);
const BACKPRESSURE_RETRY_WAIT: Duration = Duration::from_millis(5);
const IDLE_WORKER_WAIT: Duration = Duration::from_millis(250);
const DROP_JOIN_WAIT: Duration = Duration::from_millis(250);
const CLOCK_UNKNOWN_NS: i64 = i64::MIN;

pub const ESPLUS_TRAITS: SinkTraits = SinkTraits {
    bitstream: BitstreamPrefs {
        h264: BitstreamFormat::AnnexB { in_band_params: true },
        hevc: BitstreamFormat::AnnexB { in_band_params: true },
        av1: BitstreamFormat::LengthPrefixed { needs_codec_data: true },
        aac_adts: true,
    },
    clock: ClockKind::Polled,
    first_picture: PictureSignal::Event,
    presented_counter: false,
    seek: SeekStyle::FlushAndRefeed,
    preroll: PrerollStyle::FeedUntilPrepared { per_stream: true },
    configure: ConfigureTiming::AfterProbe,
    release: ReleaseStyle::Async,
    display: DisplayKind::HardwarePlane { hole: true, straight_alpha: true },
    rate: RateSupport::AtOpen { min_permille: 500, max_permille: 2000 },
    audio_pts_offset: false,
    track_switch: TrackSwitch::Reopen,
    pcm_s16le_only: true,
};

/// Single-writer seqlock for `ClockSample` paired with a wait-free atomic `invalidation_gen`
/// bumped by main-thread control transitions (`open`/`seek`/`release`) so `seq` parity is owned
/// strictly by the worker thread and concurrent `clock()` readers never spin on torn writes.
struct AtomicClockSample {
    origin: Instant,
    invalidation_gen: AtomicU64,
    seq: AtomicU64,
    sample_gen: AtomicU64,
    media_ns: AtomicI64,
    at_ns: AtomicU64,
}

impl AtomicClockSample {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            invalidation_gen: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            sample_gen: AtomicU64::new(0),
            media_ns: AtomicI64::new(CLOCK_UNKNOWN_NS),
            at_ns: AtomicU64::new(0),
        }
    }

    /// Wait-free invalidation safe from any thread without touching `seq`.
    fn invalidate(&self) {
        self.invalidation_gen.fetch_add(1, Ordering::AcqRel);
    }

    fn current_gen(&self) -> u64 {
        self.invalidation_gen.load(Ordering::Acquire)
    }

    /// Strictly single-writer (called only from `esplus-worker`).
    fn store_known(&self, expected_gen: u64, media: Timestamp, at: Instant) {
        if self.invalidation_gen.load(Ordering::Acquire) != expected_gen {
            return;
        }
        let ns = if media.0 == CLOCK_UNKNOWN_NS { CLOCK_UNKNOWN_NS + 1 } else { media.0 };
        let elapsed = at.saturating_duration_since(self.origin).as_nanos().min(u64::MAX as u128) as u64;
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        self.sample_gen.store(expected_gen, Ordering::Relaxed);
        self.media_ns.store(ns, Ordering::Relaxed);
        self.at_ns.store(elapsed, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    fn load(&self) -> ClockSample {
        loop {
            let want_gen = self.invalidation_gen.load(Ordering::Acquire);
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let sample_gen = self.sample_gen.load(Ordering::Relaxed);
            let media_ns = self.media_ns.load(Ordering::Relaxed);
            let at_ns = self.at_ns.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Relaxed);
            if s1 == s2 {
                let now_gen = self.invalidation_gen.load(Ordering::Acquire);
                if sample_gen != want_gen || now_gen != want_gen || media_ns == CLOCK_UNKNOWN_NS {
                    return ClockSample::Unknown;
                }
                return ClockSample::Known {
                    media: Timestamp(media_ns),
                    at: self.origin + Duration::from_nanos(at_ns),
                };
            }
            std::hint::spin_loop();
        }
    }
}

struct PreparedVideo {
    mime_type: c_int,
    codec_data: Vec<u8>,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
}

struct PreparedAudio {
    mime_type: c_int,
    codec_data: Vec<u8>,
    bitrate: u32,
    channels: u32,
    sample_rate: u32,
}

struct PreparedConfigure {
    video: Option<PreparedVideo>,
    audio: Option<PreparedAudio>,
}

enum QueuedSide {
    None,
    Color(MatroskaColor),
    Hdr10Plus(Vec<u8>),
}

struct QueuedAu {
    epoch: SinkEpoch,
    seek_gen: u64,
    stream: StreamKind,
    data: Vec<u8>,
    pts_ms: u64,
    duration_ms: u64,
    side: QueuedSide,
}

enum WorkerCmd {
    Open { epoch: SinkEpoch, area: [c_int; 4] },
    Configure { epoch: SinkEpoch, payload: PreparedConfigure },
    Start { epoch: SinkEpoch },
    Pause { epoch: SinkEpoch },
    Resume { epoch: SinkEpoch },
    Seek { epoch: SinkEpoch, target_ms: u64 },
    Place { epoch: SinkEpoch, area: [c_int; 4] },
    Teardown { epoch: SinkEpoch },
}

struct SinkCore {
    machine: EsPlusMachine,
    live_drain_epoch: Option<SinkEpoch>,
    seek_gen: u64,
    cmds: VecDeque<WorkerCmd>,
    callbacks: VecDeque<(SinkEpoch, EsCallback)>,
    video_queue: VecDeque<QueuedAu>,
    audio_queue: VecDeque<QueuedAu>,
    pending_video_eos: Option<(SinkEpoch, u64)>,
    pending_audio_eos: Option<(SinkEpoch, u64)>,
    events: VecDeque<(SinkEpoch, SinkEvent)>,
    video_full: bool,
    audio_full: bool,
    pending_area: [c_int; 4],
    pending_configure: Option<PreparedConfigure>,
    configured_video_color: Option<(ContainerHdr, u8)>,
    stop_worker: bool,
    worker_alive: bool,
    worker_busy: bool,
    boot_ffmpeg_ready: Option<bool>,
    test_backpressure: bool,
}

impl SinkCore {
    fn new() -> Self {
        Self {
            machine: EsPlusMachine::new(),
            live_drain_epoch: None,
            seek_gen: 0,
            cmds: VecDeque::new(),
            callbacks: VecDeque::new(),
            video_queue: VecDeque::new(),
            audio_queue: VecDeque::new(),
            pending_video_eos: None,
            pending_audio_eos: None,
            events: VecDeque::new(),
            video_full: false,
            audio_full: false,
            pending_area: espp::DEFAULT_DISPLAY_AREA,
            pending_configure: None,
            configured_video_color: None,
            stop_worker: false,
            worker_alive: false,
            worker_busy: false,
            boot_ffmpeg_ready: None,
            test_backpressure: false,
        }
    }

    fn stream_backpressure(&self, stream: StreamKind) -> bool {
        self.test_backpressure
            || match stream {
                StreamKind::Video => self.video_full,
                StreamKind::Audio => self.audio_full,
            }
    }

    fn set_stream_backpressure(&mut self, stream: StreamKind, full: bool) {
        match stream {
            StreamKind::Video => self.video_full = full,
            StreamKind::Audio => self.audio_full = full,
        }
    }

    fn set_pending_eos(&mut self, stream: StreamKind, pending: Option<(SinkEpoch, u64)>) {
        match stream {
            StreamKind::Video => self.pending_video_eos = pending,
            StreamKind::Audio => self.pending_audio_eos = pending,
        }
    }

    fn stream_queue(&self, stream: StreamKind) -> &VecDeque<QueuedAu> {
        match stream {
            StreamKind::Video => &self.video_queue,
            StreamKind::Audio => &self.audio_queue,
        }
    }

    fn stream_queue_mut(&mut self, stream: StreamKind) -> &mut VecDeque<QueuedAu> {
        match stream {
            StreamKind::Video => &mut self.video_queue,
            StreamKind::Audio => &mut self.audio_queue,
        }
    }

    fn clear_stream_queues(&mut self) {
        self.video_queue.clear();
        self.audio_queue.clear();
        self.pending_video_eos = None;
        self.pending_audio_eos = None;
        self.video_full = false;
        self.audio_full = false;
    }

    fn has_queued_stream_au(&self, epoch: SinkEpoch, seek_gen: u64, stream: StreamKind) -> bool {
        self.stream_queue(stream)
            .iter()
            .any(|au| au.epoch == epoch && au.seek_gen == seek_gen)
    }

    fn push_emitted(&mut self, epoch: SinkEpoch, kind: EmittedSinkEvent) {
        self.events.push_back((epoch, kind.into_sink_event()));
    }

    fn apply_effects(&mut self, fx: Vec<EsPlusEffect>) -> bool {
        let mut reset_clock = false;
        for effect in fx {
            match effect {
                EsPlusEffect::EmitSink { epoch, kind } => {
                    if matches!(kind, EmittedSinkEvent::OpenedErr { .. }) {
                        reset_clock = true;
                    }
                    self.push_emitted(epoch, kind);
                }
                EsPlusEffect::RunWorkerOpen { epoch } => {
                    self.cmds.push_back(WorkerCmd::Open {
                        epoch,
                        area: self.pending_area,
                    });
                }
                EsPlusEffect::RunWorkerConfigure { epoch } => {
                    if let Some(payload) = self.pending_configure.take() {
                        self.cmds.push_back(WorkerCmd::Configure { epoch, payload });
                    }
                }
                EsPlusEffect::RunWorkerStart { epoch } => {
                    self.cmds.push_back(WorkerCmd::Start { epoch });
                }
                EsPlusEffect::RunWorkerPause { epoch } => {
                    self.cmds.push_back(WorkerCmd::Pause { epoch });
                }
                EsPlusEffect::RunWorkerResume { epoch } => {
                    self.cmds.push_back(WorkerCmd::Resume { epoch });
                }
                EsPlusEffect::RunWorkerSeek { epoch, target_ms } => {
                    self.cmds.push_back(WorkerCmd::Seek { epoch, target_ms });
                }
                EsPlusEffect::RunWorkerEos { epoch, stream } => {
                    let sgen = self.seek_gen;
                    if self.machine.current_epoch() == Some(epoch) {
                        self.set_pending_eos(stream, Some((epoch, sgen)));
                    }
                }
                EsPlusEffect::RunWorkerTeardown { epoch } => {
                    if self.worker_alive {
                        self.cmds.push_back(WorkerCmd::Teardown { epoch });
                    }
                }
            }
        }
        reset_clock
    }
}

struct SinkShared {
    core: Mutex<SinkCore>,
    wake: Condvar,
    clock: AtomicClockSample,
    live_user_data: AtomicUsize,
}

impl SinkShared {
    fn apply_machine_effects(&self, fx: Vec<EsPlusEffect>) {
        if fx.is_empty() {
            return;
        }
        let reset_clock = {
            let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.apply_effects(fx)
        };
        if reset_clock {
            self.clock.invalidate();
        }
        self.wake.notify_all();
    }
}

struct WorkerCallbackTarget {
    epoch: SinkEpoch,
    shared: Arc<SinkShared>,
    counted: AtomicBool,
}

impl WorkerCallbackTarget {
    fn new(epoch: SinkEpoch, shared: Arc<SinkShared>) -> Arc<Self> {
        shared.live_user_data.fetch_add(1, Ordering::Relaxed);
        Arc::new(Self {
            epoch,
            shared,
            counted: AtomicBool::new(true),
        })
    }
}

impl Drop for WorkerCallbackTarget {
    fn drop(&mut self) {
        if self.counted.swap(false, Ordering::AcqRel) {
            self.shared.live_user_data.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl CallbackTarget for WorkerCallbackTarget {
    fn push(&self, cb: EsCallback) {
        let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.live_drain_epoch != Some(self.epoch) {
            return;
        }
        core.callbacks.push_back((self.epoch, cb));
        self.shared.wake.notify_all();
    }
}

struct WorkerPlayer {
    handle: EsHandle,
    user: Option<UserData>,
    display_pending: bool,
}

struct WorkerState {
    api_first_frame: Option<bool>,
    logged_unverified_color: bool,
    player: Option<WorkerPlayer>,
    sticky_leak: bool,
    start_baseline_ms: Option<u64>,
    next_clock_poll: Instant,
    video_retry_at: Option<Instant>,
    audio_retry_at: Option<Instant>,
    prefer_audio: bool,
}

fn teardown_player(ops: &dyn EsPlusOps, player_opt: &mut Option<WorkerPlayer>) -> TeardownOutcome {
    let Some(mut player) = player_opt.take() else {
        return TeardownOutcome::Clean;
    };
    if player.display_pending {
        log("esplus: display bind timed out; retaining handle and callback user_data");
        return TeardownOutcome::Leaked;
    }
    let _stop = ops.stop(player.handle);
    let _close = ops.close(player.handle);
    let destroy = ops.destroy(player.handle);
    if destroy == 0 {
        if let Some(user) = player.user.take() {
            // SAFETY: `esplusplayer_destroy` returned 0, so no further C callbacks can arrive.
            unsafe { user.release() };
        }
        TeardownOutcome::Clean
    } else {
        log(&format!(
            "esplus: destroy returned {destroy} ({}); retaining callback user_data",
            espp::error_name(destroy)
        ));
        TeardownOutcome::Leaked
    }
}

fn step_callbacks(shared: &Arc<SinkShared>) -> bool {
    let mut fx = Vec::new();
    let reset_clock = {
        let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.callbacks.is_empty() {
            return false;
        }
        let pending: Vec<(SinkEpoch, EsCallback)> = core.callbacks.drain(..).collect();
        for (epoch, cb) in pending {
            core.machine.step_into(EsPlusEvent::NativeCallback { epoch, cb }, &mut fx);
        }
        core.apply_effects(fx)
    };
    if reset_clock {
        shared.clock.invalidate();
    }
    shared.wake.notify_all();
    true
}

fn run_worker_cmd(
    ops: &dyn EsPlusOps,
    shared: &Arc<SinkShared>,
    w: &mut WorkerState,
    cmd: WorkerCmd,
) {
    match cmd {
        WorkerCmd::Open { epoch, area } => {
            w.start_baseline_ms = None;
            let ffmpeg_ok = ops.boot_ffmpeg();
            if !ffmpeg_ok {
                log("esplus: bundled FFmpeg boot failed; aborting Feed open");
                let mut fx = Vec::new();
                let reset_clock = {
                    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                    core.boot_ffmpeg_ready = Some(false);
                    if core.machine.current_epoch() == Some(epoch) {
                        core.push_emitted(
                            epoch,
                            EmittedSinkEvent::Error {
                                class: SinkErrorClass::Pipeline,
                                code: -2,
                            },
                        );
                    }
                    core.machine.step_into(
                        EsPlusEvent::OpenCompleted {
                            epoch,
                            bound: false,
                            rc: -2,
                            leaked: false,
                        },
                        &mut fx,
                    );
                    core.apply_effects(fx)
                };
                if reset_clock {
                    shared.clock.invalidate();
                }
                shared.wake.notify_all();
                return;
            }
            let first_frame = match w.api_first_frame {
                Some(ff) => ff,
                None => match ops.load_api() {
                    Ok(ready) => {
                        w.api_first_frame = Some(ready.first_frame);
                        ready.first_frame
                    }
                    Err(ApiLoadError::Api(detail)) => {
                        log(&format!("esplus: {detail}"));
                        let mut fx = Vec::new();
                        {
                            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                            core.boot_ffmpeg_ready = Some(false);
                            core.machine.step_into(
                                EsPlusEvent::ApiLoadFailed {
                                    epoch,
                                    reason: FeedUnavailableReason::DlopenFailed,
                                },
                                &mut fx,
                            );
                            core.events.push_back((epoch, SinkEvent::Diagnostic("esplus", detail)));
                        }
                        shared.apply_machine_effects(fx);
                        return;
                    }
                    Err(ApiLoadError::Layout { detail, .. }) => {
                        log(&format!("esplus: layout mismatch: {detail}"));
                        let mut fx = Vec::new();
                        {
                            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                            core.boot_ffmpeg_ready = Some(false);
                            core.machine.step_into(
                                EsPlusEvent::ApiLoadFailed {
                                    epoch,
                                    reason: FeedUnavailableReason::LayoutMismatch,
                                },
                                &mut fx,
                            );
                            core.events.push_back((epoch, SinkEvent::Diagnostic("esplus", detail)));
                        }
                        shared.apply_machine_effects(fx);
                        return;
                    }
                },
            };

            let still_active = {
                let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                core.boot_ffmpeg_ready = Some(true);
                core.machine.current_epoch() == Some(epoch)
            };
            shared.wake.notify_all();
            if !still_active {
                return;
            }

            let handle = ops.create();
            if handle.is_null() {
                let mut fx = Vec::new();
                {
                    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                    core.machine.step_into(
                        EsPlusEvent::OpenCompleted {
                            epoch,
                            bound: false,
                            rc: -12,
                            leaked: false,
                        },
                        &mut fx,
                    );
                }
                shared.apply_machine_effects(fx);
                return;
            }

            let target = WorkerCallbackTarget::new(epoch, Arc::clone(shared));
            let user = UserData::new(target);
            let user_ptr = user.ptr_usize();
            w.player = Some(WorkerPlayer { handle, user: Some(user), display_pending: false });

            if let Err((step, rc)) = ops.register_callbacks(handle, user_ptr, first_frame) {
                log(&format!("esplus: {step} failed: {rc} ({})", espp::error_name(rc)));
                let leaked = teardown_player(ops, &mut w.player) == TeardownOutcome::Leaked;
                if leaked {
                    w.sticky_leak = true;
                }
                let mut fx = Vec::new();
                {
                    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                    core.machine.step_into(
                        EsPlusEvent::OpenCompleted {
                            epoch,
                            bound: false,
                            rc,
                            leaked,
                        },
                        &mut fx,
                    );
                }
                shared.apply_machine_effects(fx);
                return;
            }

            let rc = ops.open(handle);
            if rc != 0 {
                log(&format!("esplus: open failed: {rc} ({})", espp::error_name(rc)));
                let leaked = teardown_player(ops, &mut w.player) == TeardownOutcome::Leaked;
                if leaked {
                    w.sticky_leak = true;
                }
                let mut fx = Vec::new();
                {
                    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                    core.machine.step_into(
                        EsPlusEvent::OpenCompleted {
                            epoch,
                            bound: false,
                            rc,
                            leaked,
                        },
                        &mut fx,
                    );
                }
                shared.apply_machine_effects(fx);
                return;
            }

            let (bound, open_rc, leaked) = match ops.bind_display(handle, area, espp::DISPLAY_WAIT) {
                DisplayBindResult::Bound { rc, .. } => {
                    if rc == 0 {
                        (true, 0, false)
                    } else {
                        log(&format!("esplus: set_ecore_display failed: {rc} ({})", espp::error_name(rc)));
                        let leaked = teardown_player(ops, &mut w.player) == TeardownOutcome::Leaked;
                        (false, rc, leaked)
                    }
                }
                DisplayBindResult::Failed(why) => {
                    log(&format!("esplus: bind_display failed: {why}"));
                    let leaked = teardown_player(ops, &mut w.player) == TeardownOutcome::Leaked;
                    (false, -1, leaked)
                }
                DisplayBindResult::TimedOut => {
                    if let Some(p) = w.player.as_mut() {
                        p.display_pending = true;
                    }
                    let leaked = teardown_player(ops, &mut w.player) == TeardownOutcome::Leaked;
                    log("esplus: bind_display timed out on host thread");
                    (false, -110, leaked)
                }
            };
            if leaked {
                w.sticky_leak = true;
            }

            let mut fx = Vec::new();
            {
                let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                core.machine.step_into(
                    EsPlusEvent::OpenCompleted {
                        epoch,
                        bound,
                        rc: open_rc,
                        leaked,
                    },
                    &mut fx,
                );
            }
            shared.apply_machine_effects(fx);
        }
        WorkerCmd::Configure { epoch, mut payload } => {
            let Some(handle) = w.player.as_ref().map(|p| p.handle) else { return };
            if let Some(v) = payload.video.as_mut() {
                let (cd, cd_len) = if v.codec_data.is_empty() {
                    (std::ptr::null_mut(), 0)
                } else {
                    (v.codec_data.as_mut_ptr() as *mut c_char, v.codec_data.len() as u32)
                };
                let mut info = VideoStreamInfo {
                    codec_data: cd,
                    codec_data_length: cd_len,
                    mime_type: v.mime_type,
                    width: v.width,
                    height: v.height,
                    max_width: v.width,
                    max_height: v.height,
                    framerate_num: v.fps_num,
                    framerate_den: v.fps_den.max(1),
                };
                let rc = ops.set_video_stream_info(handle, &mut info);
                if rc != 0 {
                    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                    core.push_emitted(
                        epoch,
                        EmittedSinkEvent::Error {
                            class: SinkErrorClass::Codec,
                            code: i64::from(rc),
                        },
                    );
                    shared.wake.notify_all();
                    return;
                }
            }
            if let Some(a) = payload.audio.as_mut() {
                let (cd, cd_len) = if a.codec_data.is_empty() {
                    (std::ptr::null_mut(), 0)
                } else {
                    (a.codec_data.as_mut_ptr() as *mut c_char, a.codec_data.len() as u32)
                };
                let mut info = AudioStreamInfo {
                    codec_data: cd,
                    codec_data_length: cd_len,
                    mime_type: a.mime_type,
                    bitrate: a.bitrate,
                    channels: a.channels,
                    sample_rate: a.sample_rate,
                };
                let rc = ops.set_audio_stream_info(handle, &mut info);
                if rc != 0 {
                    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                    if core.machine.current_rate_permille() != plx_playback_contract::RATE_NORMAL {
                        log(&format!(
                            "esplus: set_audio_stream_info failed at speed ({rc}: {}) -> SpeedAudioOk(false)",
                            espp::error_name(rc)
                        ));
                        core.push_emitted(epoch, EmittedSinkEvent::SpeedAudioOk { ok: false });
                    } else {
                        core.push_emitted(epoch, EmittedSinkEvent::AudioRefused);
                        core.push_emitted(
                            epoch,
                            EmittedSinkEvent::Error {
                                class: SinkErrorClass::Codec,
                                code: i64::from(rc),
                            },
                        );
                    }
                    shared.wake.notify_all();
                    return;
                }
            }
            let rc = ops.prepare_async(handle);
            if rc != 0 {
                let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                core.push_emitted(
                    epoch,
                    EmittedSinkEvent::Error {
                        class: SinkErrorClass::Pipeline,
                        code: i64::from(rc),
                    },
                );
                shared.wake.notify_all();
            }
        }
        WorkerCmd::Start { epoch } => {
            let Some(handle) = w.player.as_ref().map(|p| p.handle) else { return };
            let mut pre_ms: u64 = 0;
            let has_pre = ops.get_playing_time(handle, &mut pre_ms) == 0;
            let cgen = shared.clock.current_gen();
            let rc = ops.start(handle);
            if rc != 0 {
                let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                core.push_emitted(
                    epoch,
                    EmittedSinkEvent::Error {
                        class: SinkErrorClass::Pipeline,
                        code: i64::from(rc),
                    },
                );
                shared.wake.notify_all();
            } else {
                w.start_baseline_ms = if has_pre { Some(pre_ms) } else { None };
                if let Some(ms) = sample_clock(ops, shared, handle, epoch, cgen) {
                    maybe_emit_clock_first_picture(shared, w, epoch, ms);
                }
            }
        }
        WorkerCmd::Pause { epoch } => {
            let Some(handle) = w.player.as_ref().map(|p| p.handle) else { return };
            let cgen = shared.clock.current_gen();
            let rc = ops.pause(handle);
            if rc != 0 {
                let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                core.push_emitted(
                    epoch,
                    EmittedSinkEvent::Error {
                        class: SinkErrorClass::Pipeline,
                        code: i64::from(rc),
                    },
                );
                shared.wake.notify_all();
            } else {
                let _ = sample_clock(ops, shared, handle, epoch, cgen);
            }
        }
        WorkerCmd::Resume { epoch } => {
            let Some(handle) = w.player.as_ref().map(|p| p.handle) else { return };
            let cgen = shared.clock.current_gen();
            let rc = ops.resume(handle);
            if rc != 0 {
                let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                core.push_emitted(
                    epoch,
                    EmittedSinkEvent::Error {
                        class: SinkErrorClass::Pipeline,
                        code: i64::from(rc),
                    },
                );
                shared.wake.notify_all();
            } else {
                let _ = sample_clock(ops, shared, handle, epoch, cgen);
            }
        }
        WorkerCmd::Seek { epoch, target_ms } => {
            let Some(handle) = w.player.as_ref().map(|p| p.handle) else { return };
            w.start_baseline_ms = None;
            let rc = ops.seek(handle, target_ms);
            if rc != 0 {
                let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                core.push_emitted(
                    epoch,
                    EmittedSinkEvent::Error {
                        class: SinkErrorClass::Pipeline,
                        code: i64::from(rc),
                    },
                );
                shared.wake.notify_all();
            }
        }
        WorkerCmd::Place { epoch, area } => {
            let Some(handle) = w.player.as_ref().map(|p| p.handle) else { return };
            match ops.bind_display(handle, area, espp::DISPLAY_WAIT) {
                DisplayBindResult::Bound { rc: 0, .. } => {}
                DisplayBindResult::Bound { rc, .. } => {
                    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                    core.events.push_back((
                        epoch,
                        SinkEvent::Diagnostic(
                            "esplus",
                            format!("place failed: {rc} ({})", espp::error_name(rc)),
                        ),
                    ));
                    shared.wake.notify_all();
                }
                DisplayBindResult::Failed(why) => {
                    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                    core.events.push_back((epoch, SinkEvent::Diagnostic("esplus", why.to_owned())));
                    shared.wake.notify_all();
                }
                DisplayBindResult::TimedOut => {
                    if let Some(p) = w.player.as_mut() {
                        p.display_pending = true;
                    }
                    let _ = teardown_player(ops, &mut w.player);
                    w.sticky_leak = true;
                    shared.clock.invalidate();
                    let mut fx = Vec::new();
                    {
                        let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                        core.cmds.clear();
                        core.clear_stream_queues();
                        core.machine.step_into(EsPlusEvent::PlaceTimedOut { epoch }, &mut fx);
                        core.events.push_back((
                            epoch,
                            SinkEvent::Diagnostic(
                                "esplus",
                                "place bind timed out; quarantined handle and stopped playback".to_owned(),
                            ),
                        ));
                    }
                    shared.apply_machine_effects(fx);
                }
            }
        }
        WorkerCmd::Teardown { epoch } => {
            let outcome = if w.sticky_leak && w.player.is_none() {
                TeardownOutcome::Leaked
            } else {
                teardown_player(ops, &mut w.player)
            };
            w.sticky_leak = false;
            w.start_baseline_ms = None;
            shared.clock.invalidate();
            let mut fx = Vec::new();
            {
                let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                core.machine.step_into(EsPlusEvent::TeardownCompleted { epoch, outcome }, &mut fx);
            }
            shared.apply_machine_effects(fx);
        }
    }
}

fn sample_clock(
    ops: &dyn EsPlusOps,
    shared: &Arc<SinkShared>,
    handle: EsHandle,
    epoch: SinkEpoch,
    gen: u64,
) -> Option<u64> {
    {
        let core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.machine.current_epoch() != Some(epoch)
            || !core.machine.can_publish_clock()
            || shared.clock.current_gen() != gen
        {
            return None;
        }
    }
    let mut ms: u64 = 0;
    if ops.get_playing_time(handle, &mut ms) != 0 {
        return None;
    }
    {
        let core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.machine.current_epoch() != Some(epoch)
            || !core.machine.can_publish_clock()
            || shared.clock.current_gen() != gen
        {
            return None;
        }
        let ns = esplus_media_ms_to_content_ns(ms, core.machine.current_rate_permille());
        shared.clock.store_known(gen, Timestamp(ns), Instant::now());
    }
    Some(ms)
}

fn maybe_emit_clock_first_picture(
    shared: &Arc<SinkShared>,
    w: &mut WorkerState,
    epoch: SinkEpoch,
    media_ms: u64,
) {
    if w.start_baseline_ms.is_none() {
        w.start_baseline_ms = Some(media_ms);
    }
    let mut fx = Vec::new();
    {
        let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        core.machine.step_into(
            EsPlusEvent::ClockSampled {
                epoch,
                media_ms,
                baseline_ms: w.start_baseline_ms,
            },
            &mut fx,
        );
    }
    shared.apply_machine_effects(fx);
}

fn run_next_au(
    ops: &dyn EsPlusOps,
    shared: &Arc<SinkShared>,
    w: &mut WorkerState,
    mut au: QueuedAu,
) {
    let Some(handle) = w.player.as_ref().map(|p| p.handle) else { return };
    {
        let core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.machine.current_epoch() != Some(au.epoch)
            || core.seek_gen != au.seek_gen
            || core.machine.is_quarantined()
        {
            return;
        }
        if core.machine.can_accept_submit(au.stream) != SubmitGate::Allow {
            drop(core);
            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
            if core.machine.current_epoch() == Some(au.epoch)
                && core.seek_gen == au.seek_gen
                && !core.machine.is_quarantined()
            {
                let stream = au.stream;
                core.stream_queue_mut(stream).push_front(au);
            }
            return;
        }
    }

    let mut color_box = match au.side {
        QueuedSide::Color(c) => Some(c),
        QueuedSide::None | QueuedSide::Hdr10Plus(_) => None,
    };
    let (hdr10p_ptr, hdr10p_len) = match au.side {
        QueuedSide::Hdr10Plus(ref mut bytes) if !bytes.is_empty() => {
            (bytes.as_mut_ptr() as *mut c_char, bytes.len() as u32)
        }
        QueuedSide::None | QueuedSide::Color(_) | QueuedSide::Hdr10Plus(_) => {
            (std::ptr::null_mut(), 0)
        }
    };
    let matroska_color_info = match color_box.as_mut() {
        Some(c) if ops.matroska_color_verified() => (c as *mut MatroskaColor).cast(),
        Some(_) => {
            if !w.logged_unverified_color {
                w.logged_unverified_color = true;
                log("esplus: omitting MatroskaColor metadata (get_size_of_esplusplayer_matroska_color_info unverified)");
                let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                if core.machine.current_epoch() == Some(au.epoch) {
                    core.events.push_back((
                        au.epoch,
                        SinkEvent::Diagnostic(
                            "matroska_color",
                            "omitted (get_size_of_esplusplayer_matroska_color_info unverified)".to_owned(),
                        ),
                    ));
                    shared.wake.notify_all();
                }
            }
            std::ptr::null_mut()
        }
        None => std::ptr::null_mut(),
    };
    let mut pkt = EsPacket {
        stream_type: match au.stream {
            StreamKind::Video => espp::STREAM_VIDEO,
            StreamKind::Audio => espp::STREAM_AUDIO,
        },
        buffer: if au.data.is_empty() {
            std::ptr::null_mut()
        } else {
            au.data.as_mut_ptr() as *mut c_char
        },
        buffer_size: au.data.len() as u32,
        pts: au.pts_ms,
        duration: au.duration_ms,
        matroska_color_info,
        hdr10p_metadata_size: hdr10p_len,
        hdr10p_metadata: hdr10p_ptr,
    };

    let rc = ops.submit_packet(handle, &mut pkt);
    if rc == espp::SUBMIT_FULL {
        let stream = au.stream;
        let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.machine.current_epoch() == Some(au.epoch)
            && core.seek_gen == au.seek_gen
            && !core.machine.is_quarantined()
        {
            core.set_stream_backpressure(stream, true);
            core.stream_queue_mut(stream).push_front(au);
            let retry_at = Instant::now() + BACKPRESSURE_RETRY_WAIT;
            match stream {
                StreamKind::Video => w.video_retry_at = Some(retry_at),
                StreamKind::Audio => w.audio_retry_at = Some(retry_at),
            }
        }
        return;
    }

    if rc == espp::SUBMIT_NOT_PREPARED {
        let mut fx = Vec::new();
        {
            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
            if core.machine.current_epoch() == Some(au.epoch)
                && core.seek_gen == au.seek_gen
                && !core.machine.is_quarantined()
            {
                let epoch = au.epoch;
                let stream = au.stream;
                core.stream_queue_mut(stream).push_front(au);
                core.machine
                    .step_into(EsPlusEvent::StreamNotPrepared { epoch, stream }, &mut fx);
            }
        }
        shared.apply_machine_effects(fx);
        return;
    }

    if rc == espp::SUBMIT_SUCCESS {
        let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        core.set_stream_backpressure(au.stream, false);
        match au.stream {
            StreamKind::Video => w.video_retry_at = None,
            StreamKind::Audio => w.audio_retry_at = None,
        }
        return;
    }

    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
    core.set_stream_backpressure(au.stream, false);
    match au.stream {
        StreamKind::Video => w.video_retry_at = None,
        StreamKind::Audio => w.audio_retry_at = None,
    }
    if core.machine.current_epoch() == Some(au.epoch) && core.seek_gen == au.seek_gen {
        core.push_emitted(
            au.epoch,
            EmittedSinkEvent::Error {
                class: SinkErrorClass::Pipeline,
                code: i64::from(rc),
            },
        );
        shared.wake.notify_all();
    }
}

fn stream_ready_for_worker(
    core: &SinkCore,
    stream: StreamKind,
    retry_at: Option<Instant>,
    now: Instant,
) -> bool {
    if core.test_backpressure || retry_at.is_some_and(|t| now < t) {
        return false;
    }
    core.stream_queue(stream).front().is_some_and(|au| {
        core.machine.current_epoch() == Some(au.epoch)
            && core.seek_gen == au.seek_gen
            && core.machine.can_accept_submit(stream) == SubmitGate::Allow
    })
}

fn prune_stale_front(core: &mut SinkCore, stream: StreamKind) {
    let active_ep = core.machine.current_epoch();
    let sgen = core.seek_gen;
    let q = core.stream_queue_mut(stream);
    while q
        .front()
        .is_some_and(|au| active_ep != Some(au.epoch) || sgen != au.seek_gen)
    {
        q.pop_front();
    }
}

fn pop_ready_au(core: &mut SinkCore, w: &mut WorkerState, now: Instant) -> Option<QueuedAu> {
    prune_stale_front(core, StreamKind::Video);
    prune_stale_front(core, StreamKind::Audio);
    if !core.video_full {
        w.video_retry_at = None;
    }
    if !core.audio_full {
        w.audio_retry_at = None;
    }
    if w.video_retry_at.is_some_and(|t| now >= t) {
        w.video_retry_at = None;
    }
    if w.audio_retry_at.is_some_and(|t| now >= t) {
        w.audio_retry_at = None;
    }
    let video_ok = stream_ready_for_worker(core, StreamKind::Video, w.video_retry_at, now);
    let audio_ok = stream_ready_for_worker(core, StreamKind::Audio, w.audio_retry_at, now);
    let pick = match (video_ok, audio_ok) {
        (true, true) => {
            w.prefer_audio = !w.prefer_audio;
            if w.prefer_audio {
                Some(StreamKind::Audio)
            } else {
                Some(StreamKind::Video)
            }
        }
        (true, false) => Some(StreamKind::Video),
        (false, true) => Some(StreamKind::Audio),
        (false, false) => None,
    };
    match pick {
        Some(stream) => core.stream_queue_mut(stream).pop_front(),
        None => None,
    }
}

fn eos_ready_for_worker(
    core: &SinkCore,
    stream: StreamKind,
    retry_at: Option<Instant>,
    now: Instant,
) -> bool {
    if core.test_backpressure || retry_at.is_some_and(|t| now < t) {
        return false;
    }
    let pending = match stream {
        StreamKind::Video => core.pending_video_eos,
        StreamKind::Audio => core.pending_audio_eos,
    };
    pending.is_some_and(|(ep, sgen)| {
        core.machine.current_epoch() == Some(ep)
            && core.seek_gen == sgen
            && core.machine.can_accept_submit(stream) == SubmitGate::Allow
            && !core.has_queued_stream_au(ep, sgen, stream)
    })
}

fn pop_ready_eos(
    core: &mut SinkCore,
    w: &WorkerState,
    now: Instant,
) -> Option<(SinkEpoch, u64, StreamKind)> {
    if eos_ready_for_worker(core, StreamKind::Video, w.video_retry_at, now) {
        if let Some((ep, sgen)) = core.pending_video_eos.take() {
            return Some((ep, sgen, StreamKind::Video));
        }
    }
    if eos_ready_for_worker(core, StreamKind::Audio, w.audio_retry_at, now) {
        if let Some((ep, sgen)) = core.pending_audio_eos.take() {
            return Some((ep, sgen, StreamKind::Audio));
        }
    }
    None
}

fn run_pending_eos(
    ops: &dyn EsPlusOps,
    shared: &Arc<SinkShared>,
    w: &mut WorkerState,
    epoch: SinkEpoch,
    seek_gen: u64,
    stream: StreamKind,
) {
    let Some(handle) = w.player.as_ref().map(|p| p.handle) else { return };
    {
        let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.machine.current_epoch() != Some(epoch)
            || core.seek_gen != seek_gen
            || core.machine.is_quarantined()
        {
            return;
        }
        if core.machine.can_accept_submit(stream) != SubmitGate::Allow
            || core.has_queued_stream_au(epoch, seek_gen, stream)
        {
            core.set_pending_eos(stream, Some((epoch, seek_gen)));
            return;
        }
    }

    let stream_type = match stream {
        StreamKind::Video => espp::STREAM_VIDEO,
        StreamKind::Audio => espp::STREAM_AUDIO,
    };
    let rc = ops.submit_eos_packet(handle, stream_type);
    if rc == espp::SUBMIT_SUCCESS {
        let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        core.set_stream_backpressure(stream, false);
        match stream {
            StreamKind::Video => w.video_retry_at = None,
            StreamKind::Audio => w.audio_retry_at = None,
        }
        return;
    }

    if rc == espp::SUBMIT_FULL {
        let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.machine.current_epoch() == Some(epoch)
            && core.seek_gen == seek_gen
            && !core.machine.is_quarantined()
        {
            core.set_stream_backpressure(stream, true);
            core.set_pending_eos(stream, Some((epoch, seek_gen)));
            let retry_at = Instant::now() + BACKPRESSURE_RETRY_WAIT;
            match stream {
                StreamKind::Video => w.video_retry_at = Some(retry_at),
                StreamKind::Audio => w.audio_retry_at = Some(retry_at),
            }
        }
        return;
    }

    if rc == espp::SUBMIT_NOT_PREPARED {
        let mut fx = Vec::new();
        {
            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
            if core.machine.current_epoch() == Some(epoch)
                && core.seek_gen == seek_gen
                && !core.machine.is_quarantined()
            {
                core.set_pending_eos(stream, Some((epoch, seek_gen)));
                core.machine
                    .step_into(EsPlusEvent::StreamNotPrepared { epoch, stream }, &mut fx);
            }
        }
        shared.apply_machine_effects(fx);
        return;
    }

    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
    core.set_stream_backpressure(stream, false);
    match stream {
        StreamKind::Video => w.video_retry_at = None,
        StreamKind::Audio => w.audio_retry_at = None,
    }
    if core.machine.current_epoch() == Some(epoch) && core.seek_gen == seek_gen {
        core.push_emitted(
            epoch,
            EmittedSinkEvent::Error {
                class: SinkErrorClass::Pipeline,
                code: i64::from(rc),
            },
        );
        shared.wake.notify_all();
    }
}

fn worker_loop(ops: Arc<dyn EsPlusOps>, shared: Arc<SinkShared>) {
    let mut w = WorkerState {
        api_first_frame: None,
        logged_unverified_color: false,
        player: None,
        sticky_leak: false,
        start_baseline_ms: None,
        next_clock_poll: Instant::now() + CLOCK_POLL_INTERVAL,
        video_retry_at: None,
        audio_retry_at: None,
        prefer_audio: false,
    };

    let _res = catch_unwind(AssertUnwindSafe(|| loop {
        while step_callbacks(&shared) {}

        let next_cmd = {
            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
            if core.stop_worker {
                break;
            }
            let cmd = core.cmds.pop_front();
            if cmd.is_some() {
                core.worker_busy = true;
            }
            cmd
        };
        if let Some(cmd) = next_cmd {
            run_worker_cmd(&*ops, &shared, &mut w, cmd);
            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
            core.worker_busy = false;
            shared.wake.notify_all();
            continue;
        }

        // Poll playing clock on cadence BEFORE checking AU queues so continuous AU feeds never
        // starve clock progression.
        let now = Instant::now();
        if let Some(handle) = w.player.as_ref().map(|p| p.handle) {
            let (presenting_epoch, cgen) = {
                let core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
                let ep = if core.machine.can_publish_clock() {
                    core.machine.current_epoch()
                } else {
                    None
                };
                (ep, shared.clock.current_gen())
            };
            if let Some(epoch) = presenting_epoch {
                if now >= w.next_clock_poll {
                    if let Some(ms) = sample_clock(&*ops, &shared, handle, epoch, cgen) {
                        maybe_emit_clock_first_picture(&shared, &mut w, epoch, ms);
                    }
                    w.next_clock_poll = now + CLOCK_POLL_INTERVAL;
                }
            }
        }

        let next_au = {
            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
            let au = pop_ready_au(&mut core, &mut w, now);
            if au.is_some() {
                core.worker_busy = true;
            }
            au
        };
        if let Some(au) = next_au {
            run_next_au(&*ops, &shared, &mut w, au);
            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
            core.worker_busy = false;
            shared.wake.notify_all();
            continue;
        }

        let next_eos = {
            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
            let eos = pop_ready_eos(&mut core, &w, now);
            if eos.is_some() {
                core.worker_busy = true;
            }
            eos
        };
        if let Some((epoch, seek_gen, stream)) = next_eos {
            run_pending_eos(&*ops, &shared, &mut w, epoch, seek_gen, stream);
            let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
            core.worker_busy = false;
            shared.wake.notify_all();
            continue;
        }

        let core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.stop_worker {
            break;
        }
        let sleep_now = Instant::now();
        let earliest_retry = match (w.video_retry_at, w.audio_retry_at) {
            (Some(v), Some(a)) => Some(v.min(a)),
            (Some(v), None) => Some(v),
            (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let wait = if let Some(until) = earliest_retry {
            let d = until.saturating_duration_since(sleep_now).max(Duration::from_millis(1));
            if core.machine.can_publish_clock() {
                d.min(
                    w.next_clock_poll
                        .saturating_duration_since(sleep_now)
                        .max(Duration::from_millis(1)),
                )
            } else {
                d
            }
        } else if core.machine.can_publish_clock() {
            w.next_clock_poll
                .saturating_duration_since(sleep_now)
                .max(Duration::from_millis(1))
        } else {
            IDLE_WORKER_WAIT
        };

        let has_ready_au = stream_ready_for_worker(&core, StreamKind::Video, w.video_retry_at, sleep_now)
            || stream_ready_for_worker(&core, StreamKind::Audio, w.audio_retry_at, sleep_now);
        let has_ready_eos = eos_ready_for_worker(&core, StreamKind::Video, w.video_retry_at, sleep_now)
            || eos_ready_for_worker(&core, StreamKind::Audio, w.audio_retry_at, sleep_now);
        if core.cmds.is_empty() && core.callbacks.is_empty() && !has_ready_au && !has_ready_eos {
            let _ = shared.wake.wait_timeout(core, wait);
        }
    }));

    if w.player.is_some() {
        let outcome = teardown_player(&*ops, &mut w.player);
        let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ep) = core.machine.current_epoch() {
            core.machine.step_into(EsPlusEvent::ReleaseRequested, &mut Vec::new());
            core.machine.step_into(
                EsPlusEvent::TeardownCompleted { epoch: ep, outcome },
                &mut Vec::new(),
            );
        }
    }
    let mut core = shared.core.lock().unwrap_or_else(|e| e.into_inner());
    core.boot_ffmpeg_ready.get_or_insert(false);
    core.worker_busy = false;
    core.worker_alive = false;
    shared.wake.notify_all();
}

/// Tizen elementary-stream `PacketSink` driven by `libesplusplayer.so`.
pub struct EsPlusSink {
    ops: Arc<dyn EsPlusOps>,
    shared: Arc<SinkShared>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl EsPlusSink {
    pub fn new() -> Self {
        Self::with_ops(Arc::new(RealEsPlusOps::new(&crate::HOSTED)))
    }

    pub fn with_ops(ops: Arc<dyn EsPlusOps>) -> Self {
        Self {
            ops,
            shared: Arc::new(SinkShared {
                core: Mutex::new(SinkCore::new()),
                wake: Condvar::new(),
                clock: AtomicClockSample::new(),
                live_user_data: AtomicUsize::new(0),
            }),
            worker: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub fn feed_unavailable(&self) -> Option<FeedUnavailableReason> {
        self.shared
            .core
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .machine
            .unavailable()
    }

    #[cfg(test)]
    pub fn live_user_data_count(&self) -> usize {
        self.shared.live_user_data.load(Ordering::Acquire)
    }

    fn ensure_worker(&self) -> bool {
        let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref handle) = *guard {
            if !handle.is_finished() {
                return true;
            }
            if let Some(finished) = guard.take() {
                let _ = finished.join();
            }
        }
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            core.stop_worker = false;
            core.worker_alive = true;
        }
        let ops = Arc::clone(&self.ops);
        let shared = Arc::clone(&self.shared);
        match task::spawn("esplus-worker", move || worker_loop(ops, shared)) {
            Some(handle) => {
                *guard = Some(handle);
                true
            }
            None => {
                log("esplus: failed to spawn esplus-worker");
                let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
                core.worker_alive = false;
                false
            }
        }
    }

    /// Wait until all queued worker commands, callbacks, AUs, and EOS have settled, or `timeout` elapses.
    #[cfg(test)]
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        while !core.cmds.is_empty()
            || !core.callbacks.is_empty()
            || (!core.test_backpressure
                && (core.video_full
                    || core.audio_full
                    || core.video_queue.iter().any(|au| {
                        core.machine.current_epoch() == Some(au.epoch)
                            && core.seek_gen == au.seek_gen
                            && core.machine.can_accept_submit(StreamKind::Video) == SubmitGate::Allow
                    })
                    || core.audio_queue.iter().any(|au| {
                        core.machine.current_epoch() == Some(au.epoch)
                            && core.seek_gen == au.seek_gen
                            && core.machine.can_accept_submit(StreamKind::Audio) == SubmitGate::Allow
                    })
                    || core.pending_video_eos.is_some_and(|(ep, sgen)| {
                        core.machine.current_epoch() == Some(ep)
                            && core.seek_gen == sgen
                            && core.machine.can_accept_submit(StreamKind::Video)
                                == SubmitGate::Allow
                    })
                    || core.pending_audio_eos.is_some_and(|(ep, sgen)| {
                        core.machine.current_epoch() == Some(ep)
                            && core.seek_gen == sgen
                            && core.machine.can_accept_submit(StreamKind::Audio)
                                == SubmitGate::Allow
                    })))
            || core.worker_busy
        {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return false;
            }
            let (next, _) = self.shared.wake.wait_timeout(core, rem).unwrap_or_else(|e| e.into_inner());
            core = next;
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn push_test_event(&self, epoch: SinkEpoch, event: SinkEvent) {
        let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        core.events.push_back((epoch, event));
        self.shared.wake.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn set_test_backpressure(&self, full: bool) {
        let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        core.test_backpressure = full;
        if !full {
            core.video_full = false;
            core.audio_full = false;
        }
        self.shared.wake.notify_all();
    }
}

impl Default for EsPlusSink {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EsPlusSink {
    fn drop(&mut self) {
        let handle = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(handle) = handle else { return };
        let deadline = Instant::now() + DROP_JOIN_WAIT;
        let exited = {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            core.stop_worker = true;
            self.shared.wake.notify_all();
            while core.worker_alive {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                let (next, _) = self.shared.wake.wait_timeout(core, rem).unwrap_or_else(|e| e.into_inner());
                core = next;
            }
            !core.worker_alive
        };
        if exited || handle.is_finished() {
            let _ = handle.join();
        } else {
            log("esplus: drop timed out waiting for esplus-worker; detaching thread");
        }
    }
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn scale_fps(fps_num: u32, fps_den: u32, rate_permille: i32) -> (u32, u32) {
    let den_in = fps_den.max(1);
    if fps_num == 0 || rate_permille == plx_playback_contract::RATE_NORMAL {
        return (fps_num, den_in);
    }
    let rate = rate_permille.max(1) as u64;
    let mut num = u64::from(fps_num).saturating_mul(rate);
    let mut den = u64::from(den_in).saturating_mul(1_000);
    let g = gcd_u64(num, den);
    num /= g;
    den /= g;
    while num > u64::from(u32::MAX) || den > u64::from(u32::MAX) {
        num >>= 1;
        den = (den >> 1).max(1);
    }
    (num.max(1) as u32, den.max(1) as u32)
}

fn prepare_configure_with_rate(
    streams: &StreamConfig,
    rate_permille: i32,
) -> Result<(PreparedConfigure, Option<(ContainerHdr, u8)>), i32> {
    if streams.video.is_none() && streams.audio.is_none() {
        return Err(-22);
    }
    let mut hdr_color = None;
    let video = match streams.video.as_ref() {
        Some(v) => {
            let Some(mime_type) = espp::video_mime(&v.codec) else {
                return Err(-22);
            };
            if let Some(c) = v.color {
                hdr_color = Some((c, v.bit_depth));
            }
            let (fps_num, fps_den) = scale_fps(v.fps_num, v.fps_den.max(1), rate_permille);
            Some(PreparedVideo {
                mime_type,
                codec_data: v.codec_data.clone().unwrap_or_default(),
                width: v.coded_size.w,
                height: v.coded_size.h,
                fps_num,
                fps_den,
            })
        }
        None => None,
    };
    let audio = match streams.audio.as_ref() {
        Some(a) => {
            let (mime_type, channels, sample_rate) = match &a.kind {
                RouteAudioKind::Codec(c) => {
                    (espp::audio_mime(c).ok_or(-22)?, a.channels, a.sample_rate)
                }
                RouteAudioKind::Pcm(Ok(fmt)) => {
                    if fmt.bits != 16 || fmt.channels == 0 || fmt.sample_rate == 0 {
                        return Err(-22);
                    }
                    (espp::AUDIO_MIME_PCM_S16LE, fmt.channels, fmt.sample_rate)
                }
                RouteAudioKind::Pcm(Err(_)) | RouteAudioKind::Iec61937(_) => {
                    return Err(-22);
                }
            };
            let (codec_data, bitrate) = if mime_type == espp::AUDIO_MIME_PCM_S16LE {
                let pcm_bps = sample_rate.saturating_mul(channels).saturating_mul(16);
                (Vec::new(), if pcm_bps > 0 { pcm_bps } else { a.bitrate })
            } else {
                (a.codec_data.clone().unwrap_or_default(), a.bitrate)
            };
            Some(PreparedAudio {
                mime_type,
                codec_data,
                bitrate,
                channels,
                sample_rate,
            })
        }
        None => None,
    };
    Ok((PreparedConfigure { video, audio }, hdr_color))
}

fn normalize_rate_permille(raw: i32) -> i32 {
    if raw == 0 || raw == plx_playback_contract::RATE_NORMAL {
        plx_playback_contract::RATE_NORMAL
    } else {
        raw
    }
}

pub(super) fn esplus_media_ms_to_content_ns(ms: u64, rate_permille: i32) -> i64 {
    let rate = i128::from(if rate_permille <= 0 {
        plx_playback_contract::RATE_NORMAL
    } else {
        rate_permille
    });
    let content_ns = (i128::from(ms) * 1_000_000 * rate) / 1_000;
    i64::try_from(content_ns).unwrap_or(i64::MAX)
}

fn ns_to_ms(ts: Timestamp) -> u64 {
    if ts.0 <= 0 {
        0
    } else {
        (ts.0 as u64) / 1_000_000
    }
}

impl PacketSink for EsPlusSink {
    fn traits(&self) -> &SinkTraits {
        &ESPLUS_TRAITS
    }

    fn phase(&self) -> SinkPhase {
        self.shared
            .core
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .machine
            .phase()
    }

    fn open(&self, _mt: &MainThread, session: &SessionOpen, epoch: SinkEpoch) -> OpenAnswer {
        let rate_permille = normalize_rate_permille(session.rate_permille);
        let rate_supported = match ESPLUS_TRAITS.rate {
            RateSupport::None => rate_permille == plx_playback_contract::RATE_NORMAL,
            RateSupport::AtOpen { min_permille, max_permille }
            | RateSupport::Live { min_permille, max_permille } => {
                rate_permille >= min_permille && rate_permille <= max_permille
            }
        };
        if !rate_supported {
            log(&format!(
                "esplus: refusing unsupported playback rate {rate_permille} permille under {:?}",
                ESPLUS_TRAITS.rate
            ));
            return OpenAnswer::Refused;
        }
        {
            let core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            if core.machine.unavailable().is_some() || core.machine.is_quarantined() {
                return OpenAnswer::Refused;
            }
            if core.machine.phase() != SinkPhase::Idle {
                return OpenAnswer::Busy;
            }
        }
        if !self.ensure_worker() {
            return OpenAnswer::Refused;
        }
        let mut fx = Vec::new();
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            if core.machine.unavailable().is_some() || core.machine.is_quarantined() {
                return OpenAnswer::Refused;
            }
            if core.machine.phase() != SinkPhase::Idle {
                return OpenAnswer::Busy;
            }
            core.seek_gen = core.seek_gen.wrapping_add(1);
            core.clear_stream_queues();
            core.callbacks.clear();
            core.pending_configure = None;
            core.boot_ffmpeg_ready = None;
            core.live_drain_epoch = Some(epoch);
            core.machine.step_into(
                EsPlusEvent::OpenRequested {
                    epoch,
                    has_video: session.video.is_some(),
                    has_audio: session.audio.is_some(),
                    rate_permille,
                },
                &mut fx,
            );
            let _ = core.apply_effects(fx);
        }
        self.shared.clock.invalidate();
        self.shared.wake.notify_all();
        OpenAnswer::Started
    }

    fn configure(&self, _mt: &MainThread, streams: &StreamConfig) -> Verb {
        let mut fx = Vec::new();
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            let phase = core.machine.phase();
            if phase != SinkPhase::Opening && phase != SinkPhase::Configuring {
                return Verb::Refused(-38);
            }
            let Some(epoch) = core.machine.current_epoch() else {
                return Verb::Refused(-38);
            };
            let rate_permille = core.machine.current_rate_permille();
            let (payload, hdr_color) = match prepare_configure_with_rate(streams, rate_permille) {
                Ok(v) => v,
                Err(code) => return Verb::Refused(code),
            };
            let has_video = payload.video.is_some();
            let has_audio = payload.audio.is_some();
            let has_hdr_color = hdr_color.is_some();
            core.configured_video_color = hdr_color;
            core.pending_configure = Some(payload);
            core.machine.step_into(
                EsPlusEvent::ConfigureApplied {
                    epoch,
                    has_video,
                    has_audio,
                    has_hdr_color,
                },
                &mut fx,
            );
            let _ = core.apply_effects(fx);
        }
        self.shared.wake.notify_all();
        Verb::Ok
    }

    fn submit(&self, _mt: &MainThread, au: &AccessUnit<'_>) -> Submit {
        let hint_full = self.ops.submit_hint_full();
        let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        match core.machine.can_accept_submit(au.stream) {
            SubmitGate::Allow => {}
            SubmitGate::WaitSeekReady => return Submit::Full,
            SubmitGate::NotReady => return Submit::Rejected(espp::SUBMIT_NOT_PREPARED),
            SubmitGate::BadPhase => return Submit::Rejected(-38),
        }
        let Some(epoch) = core.machine.current_epoch() else {
            return Submit::Rejected(-38);
        };
        if hint_full || core.stream_backpressure(au.stream) || core.stream_queue(au.stream).len() >= MAX_QUEUED_AUS {
            return Submit::Full;
        }
        let side = match au.side {
            AuSide::Color(hdr) => {
                let bit_depth = core.configured_video_color.map_or(10, |(_, d)| d);
                core.machine.step_into(EsPlusEvent::ColorSent { epoch }, &mut Vec::new());
                QueuedSide::Color(espp::matroska_color_of(hdr, bit_depth))
            }
            AuSide::Hdr10Plus(bytes) => QueuedSide::Hdr10Plus(bytes.to_vec()),
            AuSide::None => {
                if au.stream == StreamKind::Video && core.machine.should_send_color_on_video() {
                    if let Some((hdr, bit_depth)) = core.configured_video_color {
                        core.machine.step_into(EsPlusEvent::ColorSent { epoch }, &mut Vec::new());
                        QueuedSide::Color(espp::matroska_color_of(&hdr, bit_depth))
                    } else {
                        QueuedSide::None
                    }
                } else {
                    QueuedSide::None
                }
            }
        };
        let duration_ms = au
            .duration
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let seek_gen = core.seek_gen;
        let stream = au.stream;
        core.stream_queue_mut(stream).push_back(QueuedAu {
            epoch,
            seek_gen,
            stream,
            data: au.data.to_vec(),
            pts_ms: ns_to_ms(au.pts),
            duration_ms,
            side,
        });
        self.shared.wake.notify_all();
        Submit::Accepted
    }

    fn start(&self, _mt: &MainThread) -> Verb {
        let mut fx = Vec::new();
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            let phase = core.machine.phase();
            if phase != SinkPhase::Prepared && phase != SinkPhase::Presenting {
                return Verb::Refused(-38);
            }
            let Some(epoch) = core.machine.current_epoch() else {
                return Verb::Refused(-38);
            };
            core.machine.step_into(EsPlusEvent::StartRequested { epoch }, &mut fx);
            let _ = core.apply_effects(fx);
        }
        self.shared.wake.notify_all();
        Verb::Ok
    }

    fn pause(&self, _mt: &MainThread) -> Verb {
        let mut fx = Vec::new();
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            let phase = core.machine.phase();
            if phase != SinkPhase::Priming
                && phase != SinkPhase::Prepared
                && phase != SinkPhase::Presenting
            {
                return Verb::Refused(-38);
            }
            let Some(epoch) = core.machine.current_epoch() else {
                return Verb::Refused(-38);
            };
            core.machine.step_into(EsPlusEvent::PauseRequested { epoch }, &mut fx);
            let _ = core.apply_effects(fx);
        }
        self.shared.wake.notify_all();
        Verb::Ok
    }

    fn resume(&self, _mt: &MainThread) -> Verb {
        let mut fx = Vec::new();
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            if core.machine.phase() != SinkPhase::Presenting {
                return Verb::Refused(-38);
            }
            let Some(epoch) = core.machine.current_epoch() else {
                return Verb::Refused(-38);
            };
            core.machine.step_into(EsPlusEvent::ResumeRequested { epoch }, &mut fx);
            let _ = core.apply_effects(fx);
        }
        self.shared.wake.notify_all();
        Verb::Ok
    }

    fn set_volume(&self, _mt: &MainThread, _percent: u8) -> Verb {
        Verb::NoOp
    }

    fn set_rate(&self, _mt: &MainThread, permille: i32) -> Verb {
        if permille == plx_playback_contract::RATE_NORMAL {
            Verb::NoOp
        } else {
            Verb::Refused(-22)
        }
    }

    fn seek(&self, _mt: &MainThread, target: Timestamp) -> SeekAnswer {
        let target_ms = ns_to_ms(target);
        let mut fx = Vec::new();
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            let phase = core.machine.phase();
            if phase != SinkPhase::Presenting {
                return if matches!(phase, SinkPhase::Priming | SinkPhase::Prepared) {
                    SeekAnswer::NeedsReopen
                } else {
                    SeekAnswer::Refused
                };
            }
            let Some(epoch) = core.machine.current_epoch() else {
                return SeekAnswer::Refused;
            };
            core.seek_gen = core.seek_gen.wrapping_add(1);
            core.clear_stream_queues();
            core.machine.step_into(EsPlusEvent::SeekRequested { epoch, target_ms }, &mut fx);
            let _ = core.apply_effects(fx);
        }
        self.shared.clock.invalidate();
        self.shared.wake.notify_all();
        SeekAnswer::Accepted
    }

    fn end_of_stream(&self, _mt: &MainThread, stream: StreamKind) -> Verb {
        let mut fx = Vec::new();
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            let phase = core.machine.phase();
            if phase != SinkPhase::Priming && phase != SinkPhase::Prepared && phase != SinkPhase::Presenting {
                return Verb::Refused(-38);
            }
            let Some(epoch) = core.machine.current_epoch() else {
                return Verb::Refused(-38);
            };
            core.machine.step_into(EsPlusEvent::EosRequested { epoch, stream }, &mut fx);
            let _ = core.apply_effects(fx);
        }
        self.shared.wake.notify_all();
        Verb::Ok
    }

    fn place(&self, _mt: &MainThread, _src: Size, dst: Rect) -> Verb {
        let area = [dst.x, dst.y, dst.w as c_int, dst.h as c_int];
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            let phase = core.machine.phase();
            if matches!(phase, SinkPhase::Releasing | SinkPhase::Quarantined) {
                return Verb::Refused(-38);
            }
            core.pending_area = area;
            if matches!(
                phase,
                SinkPhase::Opening
                    | SinkPhase::Configuring
                    | SinkPhase::Priming
                    | SinkPhase::Prepared
                    | SinkPhase::Presenting
            ) {
                if let Some(epoch) = core.machine.current_epoch() {
                    core.cmds.push_back(WorkerCmd::Place { epoch, area });
                    self.shared.wake.notify_all();
                }
            }
        }
        Verb::Ok
    }

    fn clock(&self) -> ClockSample {
        self.shared.clock.load()
    }

    fn drain_events(&self, _mt: &MainThread, out: &mut Vec<SinkEvent>) {
        let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        let active = core.live_drain_epoch;
        while let Some((epoch, ev)) = core.events.pop_front() {
            if Some(epoch) == active {
                out.push(ev);
            }
        }
    }

    fn release(&self, _ticket: ReleaseTicket) -> ReleaseOutcome {
        let mut fx = Vec::new();
        {
            let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
            if core.machine.is_quarantined() {
                return ReleaseOutcome::Leaked("esplus handle quarantined");
            }
            if core.machine.phase() == SinkPhase::Idle {
                core.live_drain_epoch = None;
                core.seek_gen = core.seek_gen.wrapping_add(1);
                core.clear_stream_queues();
                core.callbacks.clear();
                core.events.clear();
                return ReleaseOutcome::Released;
            }
            if core.machine.phase() == SinkPhase::Releasing {
                return ReleaseOutcome::Released;
            }
            let Some(epoch) = core.machine.current_epoch() else {
                return ReleaseOutcome::Released;
            };
            let worker_dead = !core.worker_alive;
            core.live_drain_epoch = None;
            core.seek_gen = core.seek_gen.wrapping_add(1);
            core.clear_stream_queues();
            core.callbacks.clear();
            core.pending_configure = None;
            core.events.clear();
            core.machine.step_into(EsPlusEvent::ReleaseRequested, &mut fx);
            if worker_dead {
                core.machine.step_into(
                    EsPlusEvent::TeardownCompleted { epoch, outcome: TeardownOutcome::Leaked },
                    &mut fx,
                );
                let _ = core.apply_effects(fx);
                self.shared.clock.invalidate();
                self.shared.wake.notify_all();
                return ReleaseOutcome::Leaked("esplus-worker exited with live player handle");
            }
            let _ = core.apply_effects(fx);
        }
        self.shared.clock.invalidate();
        self.shared.wake.notify_all();
        ReleaseOutcome::Released
    }

    fn finish_release(&self, _mt: &MainThread) -> Poll<ReleaseTail> {
        let core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        match core.machine.phase() {
            SinkPhase::Idle => Poll::Ready(ReleaseTail::Done),
            SinkPhase::Quarantined => Poll::Ready(ReleaseTail::Quarantined),
            SinkPhase::Releasing
            | SinkPhase::Opening
            | SinkPhase::Configuring
            | SinkPhase::Priming
            | SinkPhase::Prepared
            | SinkPhase::Presenting => Poll::Pending,
        }
    }

    fn display_facts(&self) -> DisplayFacts {
        let core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        DisplayFacts {
            lacks_video_path: core.machine.unavailable().is_some(),
            mode_tag: "esplus-overlay",
            diag_label: "ES+ overlay (ecore_wl2 window 1)",
            window_id_present: core.machine.display_bound(),
        }
    }

    fn open_worker_finished(&self) -> bool {
        let core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        !matches!(core.machine.phase(), SinkPhase::Opening)
    }

    fn open_completes_by_event(&self) -> bool {
        true
    }

    fn effective_seek_style(&self) -> SeekStyle {
        let core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        if core.machine.phase() == SinkPhase::Presenting {
            SeekStyle::FlushAndRefeed
        } else {
            SeekStyle::ReopenOnly
        }
    }

    fn ensure_demux_ready(&self) -> bool {
        let mut core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(ok) = core.boot_ffmpeg_ready {
                return ok;
            }
            if !core.worker_alive {
                return false;
            }
            core = self.shared.wake.wait(core).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn release_pending(&self) -> bool {
        let core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        matches!(core.machine.phase(), SinkPhase::Releasing)
    }

    fn release_worker_finished(&self) -> bool {
        let core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        matches!(core.machine.phase(), SinkPhase::Idle | SinkPhase::Quarantined)
    }

    fn display_plane_ready(&self) -> bool {
        let core = self.shared.core.lock().unwrap_or_else(|e| e.into_inner());
        core.machine.display_bound()
    }
}

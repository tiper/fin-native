//! In-crate [`PacketSink`] adapter over LG's Starfish (`VideoSink`) seam.
//!
//! `W11b-2a`: Owns the epoch-scoped event mailbox (`StarfishMailbox`) posted into by `sf_on_event`,
//! `drain_events` + `Shared` mirror application, `PacketSink::clock`, and `PacketSink::submit`
//! (including HBR `receiver_carrier` staging, `SILENT_EAC3` feeding, and `'B'` rollback).
//! `open`, `configure`, ACB bind, `seek`, and `release` continue migrating in `W11b-2b` / `W11b-2c`.
#![deny(clippy::wildcard_enum_match_arm)]

pub mod bind_machine;
pub mod configure_machine;

use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::ops::Deref;
use std::os::raw::{c_char, c_int};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Mutex;
use std::task::Poll;
use std::time::Instant;

use plx_base::eventlog::log;
use plx_base::task::MainThread;
use plx_acb::sink::VideoSink;
use plx_playback_contract::feed::ReceiverAudioPlan;
use plx_playback_contract::packet_sink::{
    AccessUnit, BitstreamFormat, BitstreamPrefs, ClockKind, ClockSample, ConfigureTiming,
    DisplayFacts, DisplayKind, OpenAnswer, OpenFailure, PacketSink, PictureSignal,
    PrerollStyle, RateSupport, Rect, ReleaseOutcome, ReleaseStyle, ReleaseTail, ReleaseTicket,
    RouteAudioKind, SeekAnswer, SeekResume, SeekStyle, SessionOpen, SinkEpoch, SinkEvent,
    SinkPhase, SinkTraits, Size, StreamConfig, StreamKind, Submit, Timestamp, TrackSwitch, Verb,
};
use plx_playback_contract::video::ContainerHdr;

use self::bind_machine::{BindEffect, BindEvent, StarfishAcbBindMachine};
use self::configure_machine::{ConfigureEffect, ConfigureEvent, ConfigureJoinMachine};
use crate::feed_state::PRES_NONE;
use crate::seek::{seek_mode_from_u8, seek_mode_to_u8, SeekMode};
use crate::shared::{self, Shared};

/// Starfish capabilities (`AtOpen`, `Pushed` 5 Hz clock, `Event` first picture, `InPlace` seek,
/// `Blocking` release).
pub const STARFISH_TRAITS: SinkTraits = SinkTraits {
    bitstream: BitstreamPrefs {
        h264: BitstreamFormat::AnnexB { in_band_params: true },
        hevc: BitstreamFormat::AnnexB { in_band_params: true },
        av1: BitstreamFormat::LengthPrefixed { needs_codec_data: false },
        aac_adts: true,
    },
    clock: ClockKind::Pushed { nominal_hz: 5 },
    first_picture: PictureSignal::Event,
    presented_counter: true,
    seek: SeekStyle::InPlace { resume: SeekResume::SameTarget },
    preroll: PrerollStyle::PlayAtOpenUnlessPriming,
    configure: ConfigureTiming::AtOpen,
    release: ReleaseStyle::Blocking { off_frame: true },
    display: DisplayKind::HardwarePlane { hole: false, straight_alpha: true },
    rate: RateSupport::AtOpen { min_permille: 500, max_permille: 2000 },
    audio_pts_offset: true,
    track_switch: TrackSwitch::Reopen,
};

/// Variant of [`STARFISH_TRAITS`] advertised when off-frame release hooks are installed
/// (`StarfishPacketSink::with_release_hooks` / `set_release_hooks`).
pub const STARFISH_ASYNC_RELEASE_TRAITS: SinkTraits = SinkTraits {
    release: ReleaseStyle::Async,
    ..STARFISH_TRAITS
};

struct MailboxInner {
    epoch: Option<SinkEpoch>,
    events: VecDeque<SinkEvent>,
    raw_media_id: Option<CString>,
    raw_source_info: Option<Vec<u8>>,
    seen_first_frame: bool,
    seen_load_completed: bool,
    seen_eos: bool,
    seen_media_id: bool,
    seen_source_info: bool,
    last_clock_at: Option<Instant>,
}

impl MailboxInner {
    const fn new() -> Self {
        Self {
            epoch: None,
            events: VecDeque::new(),
            raw_media_id: None,
            raw_source_info: None,
            seen_first_frame: false,
            seen_load_completed: false,
            seen_eos: false,
            seen_media_id: false,
            seen_source_info: false,
            last_clock_at: None,
        }
    }

    fn reset_epoch_state(&mut self, epoch: Option<SinkEpoch>) {
        self.epoch = epoch;
        self.events.clear();
        self.raw_media_id = None;
        self.raw_source_info = None;
        self.seen_first_frame = false;
        self.seen_load_completed = false;
        self.seen_eos = false;
        self.seen_media_id = false;
        self.seen_source_info = false;
        self.last_clock_at = None;
    }
}

/// Epoch-scoped event mailbox written by `sf_on_event` and drained on the main thread via
/// [`StarfishPacketSink::drain_events`].
pub struct StarfishMailbox {
    inner: Mutex<MailboxInner>,
    /// Receipt-time monotonic sequence for positive `Presented` callbacks admitted in the current
    /// epoch. Sampled by `SegmentPlay` before `Play` so an already-queued callback drained later
    /// cannot satisfy post-Play landing confirmation.
    displayed_receipt_seq: AtomicU32,
    /// Receipt-time ACB bind fence: armed when the plane connects (`forget_displayed_before_bind`)
    /// so callbacks that arrived before the bind and drain afterward cannot count as post-bind.
    bind_fence_active: AtomicBool,
    post_bind_position_seen: AtomicBool,
    post_bind_displayed_seen: AtomicBool,
}

impl StarfishMailbox {
    pub const fn new() -> Self {
        Self {
            inner: Mutex::new(MailboxInner::new()),
            displayed_receipt_seq: AtomicU32::new(0),
            bind_fence_active: AtomicBool::new(false),
            post_bind_position_seen: AtomicBool::new(false),
            post_bind_displayed_seen: AtomicBool::new(false),
        }
    }

    pub fn arm_epoch(&self, epoch: SinkEpoch) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.reset_epoch_state(Some(epoch));
        self.displayed_receipt_seq.store(0, Ordering::Release);
        self.bind_fence_active.store(false, Ordering::Release);
        self.post_bind_position_seen.store(false, Ordering::Release);
        self.post_bind_displayed_seen.store(false, Ordering::Release);
    }

    pub fn disarm(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.reset_epoch_state(None);
        self.displayed_receipt_seq.store(0, Ordering::Release);
        self.bind_fence_active.store(false, Ordering::Release);
        self.post_bind_position_seen.store(false, Ordering::Release);
        self.post_bind_displayed_seen.store(false, Ordering::Release);
    }

    pub fn mark_bind_fence(&self) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.epoch.is_some() {
            self.post_bind_position_seen.store(false, Ordering::Release);
            self.post_bind_displayed_seen.store(false, Ordering::Release);
            self.bind_fence_active.store(true, Ordering::Release);
        }
    }

    pub fn post_bind_position_ok(&self) -> bool {
        !self.bind_fence_active.load(Ordering::Acquire)
            || self.post_bind_position_seen.load(Ordering::Acquire)
    }

    pub fn post_bind_displayed_ok(&self) -> bool {
        !self.bind_fence_active.load(Ordering::Acquire)
            || self.post_bind_displayed_seen.load(Ordering::Acquire)
    }

    pub fn displayed_sequence(&self) -> u32 {
        self.displayed_receipt_seq.load(Ordering::Acquire)
    }

    pub fn current_epoch(&self) -> Option<SinkEpoch> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).epoch
    }

    pub fn post(&self, epoch: SinkEpoch, event: SinkEvent) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.epoch != Some(epoch) {
            return false;
        }
        let fenced = self.bind_fence_active.load(Ordering::Acquire);
        match &event {
            SinkEvent::FirstPicture => inner.seen_first_frame = true,
            SinkEvent::Position { .. } => {
                inner.seen_first_frame = true;
                inner.last_clock_at = Some(Instant::now());
                if fenced {
                    self.post_bind_position_seen.store(true, Ordering::Release);
                }
            }
            SinkEvent::Opened(Ok(_)) => inner.seen_load_completed = true,
            SinkEvent::Eos => inner.seen_eos = true,
            SinkEvent::Presented { displayed } if *displayed > 0 => {
                self.displayed_receipt_seq.fetch_add(1, Ordering::Release);
                if fenced {
                    self.post_bind_displayed_seen.store(true, Ordering::Release);
                }
            }
            SinkEvent::Presented { .. }
            | SinkEvent::Opened(Err(_))
            | SinkEvent::ReadyForData { .. }
            | SinkEvent::Prepared { .. }
            | SinkEvent::PictureRouted
            | SinkEvent::Dropped { .. }
            | SinkEvent::SeekReady { .. }
            | SinkEvent::SeekDone
            | SinkEvent::Underrun { .. }
            | SinkEvent::DecoderRevoked
            | SinkEvent::AudioRefused
            | SinkEvent::SourceFacts { .. }
            | SinkEvent::SpeedAudioOk(_)
            | SinkEvent::Error { .. }
            | SinkEvent::Diagnostic(_, _) => {}
        }
        inner.events.push_back(event);
        true
    }

    pub fn post_raw_media_id(&self, epoch: SinkEpoch, id: CString) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.epoch != Some(epoch) || inner.seen_media_id {
            return false;
        }
        inner.seen_media_id = true;
        inner.raw_media_id = Some(id);
        true
    }

    pub fn post_raw_source_info(&self, epoch: SinkEpoch, raw: Vec<u8>) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.epoch != Some(epoch) || inner.seen_source_info {
            return false;
        }
        inner.seen_source_info = true;
        inner.raw_source_info = Some(raw);
        true
    }

    pub fn seen_first_frame(&self, epoch: SinkEpoch) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.epoch == Some(epoch) && inner.seen_first_frame
    }

    pub fn seen_load_completed(&self, epoch: SinkEpoch) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.epoch == Some(epoch) && inner.seen_load_completed
    }

    pub fn seen_eos(&self, epoch: SinkEpoch) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.epoch == Some(epoch) && inner.seen_eos
    }

    pub fn has_media_id(&self, epoch: SinkEpoch) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.epoch == Some(epoch) && inner.seen_media_id
    }

    pub fn has_source_info(&self, epoch: SinkEpoch) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.epoch == Some(epoch) && inner.seen_source_info
    }

    pub fn last_clock_instant(&self) -> Option<Instant> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).last_clock_at
    }

    pub fn drain(&self, epoch: SinkEpoch, out: &mut Vec<SinkEvent>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.epoch != Some(epoch) {
            return;
        }
        out.extend(inner.events.drain(..));
    }

    /// Drop any queued pre-seek position ticks (`Position` and `Diagnostic("vpres_ms", _)`) and
    /// pre-seek `Eos` markers when a media discontinuity begins so a late-drained pre-seek tick or
    /// EOS cannot corrupt the post-seek state.
    pub fn discard_queued_presentation_events(&self, epoch: SinkEpoch) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.epoch != Some(epoch) {
            return;
        }
        inner.seen_eos = false;
        inner.events.retain(|ev| {
            !matches!(
                ev,
                SinkEvent::Position { .. } | SinkEvent::Diagnostic("vpres_ms", _) | SinkEvent::Eos
            )
        });
    }

    /// Clear `seen_eos` and drop any queued `SinkEvent::Eos` when a seek clears `pipeline_eos`,
    /// so reaching the end of the file again after seeking back still emits `SinkEvent::Eos`.
    pub fn reset_eos(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.seen_eos = false;
        inner.events.retain(|ev| !matches!(ev, SinkEvent::Eos));
    }

    pub fn take_raw_for(&self, epoch: SinkEpoch) -> (Option<CString>, Option<Vec<u8>>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.epoch != Some(epoch) {
            return (None, None);
        }
        (inner.raw_media_id.take(), inner.raw_source_info.take())
    }
}

enum SharedBinding {
    Static(&'static Shared),
    Owned(Box<Shared>),
}

impl Deref for SharedBinding {
    type Target = Shared;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Static(s) => s,
            Self::Owned(s) => s,
        }
    }
}

/// Open-time refusal reason captured by [`StarfishPacketSink::open`] so the feed adapter can
/// raise its exact historical telemetry latch without duplicating codec validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenRefusalKind {
    UnsupportedVideo { codec: String },
    VideoDecoderRefused { payload_name: &'static str },
    PcmRefused { why: String },
    UnsupportedAudio { codec: String },
    UnsupportedOpusLayout { channels: i64 },
}

/// Prepared payload and resolved Starfish Load metadata produced inside [`StarfishPacketSink::open`].
#[derive(Clone)]
pub struct OpenPayload {
    pub payload_c: CString,
    pub sink_env: crate::SinkEnvelope,
    pub video_declared: &'static str,
    pub video_diag: u8,
    pub audio_declared: &'static str,
    pub audio_diag: u8,
    pub hbr_carrier: bool,
    pub active_receiver: ReceiverAudioPlan,
    pub pcm: Option<crate::PcmFormat>,
    pub pcm_is_lossy: bool,
    pub no_audio: bool,
    pub is_vp9: bool,
}

/// Coordinates [`ConfigureTiming::AfterProbe`] and [`ConfigureTiming::AtOpen`] open/probe join
/// invariants (`SPEC.md §4.2`) for `FeedBackend` and tests:
///
/// Thin driver wrapper around [`ConfigureJoinMachine`] executing [`ConfigureEffect::Configure`]
/// against a [`PacketSink`] and feeding [`ConfigureEvent::ConfigureVerdict`] back.
#[derive(Clone, Debug, Default)]
pub struct ConfigureJoin {
    machine: ConfigureJoinMachine,
    pending: Vec<ConfigureEffect>,
}

impl ConfigureJoin {
    pub fn new() -> Self {
        Self {
            machine: ConfigureJoinMachine::new(),
            pending: Vec::new(),
        }
    }

    pub fn arm(&mut self, epoch: SinkEpoch, timing: ConfigureTiming) {
        self.pending.clear();
        self.machine.step_into(ConfigureEvent::Arm { epoch, timing }, &mut self.pending);
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.machine.step_into(ConfigureEvent::Reset, &mut self.pending);
    }

    pub fn on_sink_events(&mut self, events: &[SinkEvent]) {
        for ev in events {
            let cev = match ev {
                SinkEvent::Opened(Ok(facts)) => Some(ConfigureEvent::OpenedOk(*facts)),
                SinkEvent::Opened(Err(fail)) => Some(ConfigureEvent::OpenedErr(*fail)),
                SinkEvent::ReadyForData { stream } => Some(ConfigureEvent::ReadyForData(*stream)),
                SinkEvent::Prepared { .. }
                | SinkEvent::PictureRouted
                | SinkEvent::FirstPicture
                | SinkEvent::Position { .. }
                | SinkEvent::Presented { .. }
                | SinkEvent::Dropped { .. }
                | SinkEvent::SeekReady { .. }
                | SinkEvent::SeekDone
                | SinkEvent::Underrun { .. }
                | SinkEvent::Eos
                | SinkEvent::DecoderRevoked
                | SinkEvent::AudioRefused
                | SinkEvent::SourceFacts { .. }
                | SinkEvent::SpeedAudioOk(_)
                | SinkEvent::Error { .. }
                | SinkEvent::Diagnostic(_, _) => None,
            };
            if let Some(cev) = cev {
                self.machine.step_into(cev, &mut self.pending);
            }
        }
        if self.machine.aborted().is_some() {
            self.pending.clear();
        }
    }

    pub fn on_stream_facts(&mut self, config: StreamConfig) {
        self.machine
            .step_into(ConfigureEvent::StreamFacts(config), &mut self.pending);
    }

    pub fn aborted(&self) -> Option<OpenFailure> {
        self.machine.aborted()
    }

    pub fn configured(&self) -> bool {
        self.machine.configured()
    }

    /// Executes any queued [`ConfigureEffect::Configure`] against `sink` and feeds the verdict
    /// back into [`ConfigureJoinMachine`].
    pub fn maybe_configure(&mut self, sink: &dyn PacketSink, mt: &MainThread) -> Option<Verb> {
        if self.machine.aborted().is_some() {
            self.pending.clear();
            return None;
        }
        let pending = std::mem::take(&mut self.pending);
        let mut last = None;
        for fx in pending {
            match fx {
                ConfigureEffect::Configure(cfg) => {
                    let verb = sink.configure(mt, &cfg);
                    self.machine.step_into(
                        ConfigureEvent::ConfigureVerdict(verb),
                        &mut self.pending,
                    );
                    last = Some(verb);
                }
            }
        }
        last
    }

    /// True once `stream` may accept access units (`AfterProbe` holds until `configure` succeeded
    /// and `ReadyForData { stream }` arrived).
    pub fn can_submit(&self, sink: &dyn PacketSink, stream: StreamKind) -> bool {
        self.machine.can_submit(sink.traits().configure, stream)
    }
}

struct PendingSinkRelease {
    epoch: u32,
    unload_th: Option<std::thread::JoinHandle<()>>,
    joined_async: bool,
    handed_off_at: Instant,
}

/// [`PacketSink`] adapter over a Starfish [`VideoSink`] provider and a [`Shared`] mailbox.
pub struct StarfishPacketSink {
    sink: fn() -> &'static dyn VideoSink,
    shared: SharedBinding,
    carrier: &'static crate::ff::receiver_carrier::SessionCarrier,
    on_exported_window_create: fn(),
    release_hooks: Mutex<Option<crate::native_executor::ReleaseHooks>>,
    has_release_hooks: AtomicBool,
    sync_only_release: AtomicBool,
    release_job: Mutex<Option<PendingSinkRelease>>,
    epoch: AtomicU32,
    hbr_carrier: AtomicBool,
    allow_vp9_hdr: AtomicBool,
    seek_preroll_open: AtomicBool,
    preroll_muted: AtomicBool,
    seek_mode: AtomicU8,
    native_seek_refused: AtomicBool,
    phase: Mutex<SinkPhase>,
    bind: Mutex<StarfishAcbBindMachine>,
    open_payload: Mutex<Option<OpenPayload>>,
    open_refusal: Mutex<Option<OpenRefusalKind>>,
    vp9_hdr: Mutex<Option<ContainerHdr>>,
    vp9_hdr_rewritten: AtomicBool,
}

impl StarfishPacketSink {
    /// Engine-scoped view used inside `native_executor` (`submit`, `clock`, `seek`, `pause`,
    /// `resume`, `end_of_stream`) where `begin_native_session` already armed `shared.starfish_mailbox`
    /// for `epoch`.
    pub fn for_engine(
        sink: fn() -> &'static dyn VideoSink,
        shared: &'static Shared,
        epoch: u32,
        hbr_carrier: bool,
    ) -> Self {
        Self {
            sink,
            shared: SharedBinding::Static(shared),
            carrier: crate::ff::receiver_carrier::active_carrier(),
            on_exported_window_create: || {},
            release_hooks: Mutex::new(None),
            has_release_hooks: AtomicBool::new(false),
            sync_only_release: AtomicBool::new(false),
            release_job: Mutex::new(None),
            epoch: AtomicU32::new(epoch),
            hbr_carrier: AtomicBool::new(hbr_carrier),
            allow_vp9_hdr: AtomicBool::new(true),
            seek_preroll_open: AtomicBool::new(false),
            preroll_muted: AtomicBool::new(false),
            seek_mode: AtomicU8::new(seek_mode_to_u8(crate::seek::seek_mode())),
            native_seek_refused: AtomicBool::new(crate::seek::native_seek_refused()),
            phase: Mutex::new(SinkPhase::Presenting),
            bind: Mutex::new(StarfishAcbBindMachine::new()),
            open_payload: Mutex::new(None),
            open_refusal: Mutex::new(None),
            vp9_hdr: Mutex::new(None),
            vp9_hdr_rewritten: AtomicBool::new(false),
        }
    }

    pub fn with_exported_window_hook(mut self, hook: fn()) -> Self {
        self.on_exported_window_create = hook;
        self
    }

    pub fn with_release_hooks(self, hooks: crate::native_executor::ReleaseHooks) -> Self {
        self.set_release_hooks(hooks);
        self
    }

    pub fn set_release_hooks(&self, hooks: crate::native_executor::ReleaseHooks) {
        *self.release_hooks.lock().unwrap_or_else(|e| e.into_inner()) = Some(hooks);
        self.has_release_hooks.store(true, Ordering::Release);
    }

    pub fn mark_sync_only_release(&self) {
        self.sync_only_release.store(true, Ordering::Release);
    }

    pub fn sync_epoch_for_stop(&self, epoch: u32) {
        if epoch != 0 {
            self.epoch.store(epoch, Ordering::Release);
        }
    }

    pub fn has_async_release_pending(&self) -> bool {
        self.release_job
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|job| job.unload_th.is_some() || job.joined_async)
    }

    pub fn is_async_release_finished(&self) -> bool {
        self.release_job
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|job| job.unload_th.as_ref().is_none_or(|th| th.is_finished()))
    }

    pub fn join_async_release_worker(&self) {
        let th = self
            .release_job
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|job| {
                let th = job.unload_th.take();
                if th.is_some() {
                    job.joined_async = true;
                }
                th
            });
        if let Some(th) = th {
            plx_base::task::join("sf-unload", th);
        }
    }

    pub fn async_release_handed_off_at(&self) -> Option<Instant> {
        self.release_job
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|job| job.handed_off_at)
    }

    pub fn set_allow_vp9_hdr(&self, allow: bool) {
        self.allow_vp9_hdr.store(allow, Ordering::Release);
    }

    pub fn set_seek_preroll(&self, preroll: bool) {
        self.seek_preroll_open.store(preroll, Ordering::Release);
        if !preroll {
            self.preroll_muted.store(false, Ordering::Release);
        }
    }

    /// Main-thread drain / control view bound to whatever active epoch `shared.starfish_mailbox`
    /// currently holds.
    pub fn for_shared(sink: fn() -> &'static dyn VideoSink, shared: &'static Shared) -> Self {
        let epoch = shared.starfish_mailbox.current_epoch().map_or(0, |e| e.0);
        Self {
            sink,
            shared: SharedBinding::Static(shared),
            carrier: crate::ff::receiver_carrier::active_carrier(),
            on_exported_window_create: || {},
            release_hooks: Mutex::new(None),
            has_release_hooks: AtomicBool::new(false),
            sync_only_release: AtomicBool::new(false),
            release_job: Mutex::new(None),
            epoch: AtomicU32::new(epoch),
            hbr_carrier: AtomicBool::new(false),
            allow_vp9_hdr: AtomicBool::new(true),
            seek_preroll_open: AtomicBool::new(false),
            preroll_muted: AtomicBool::new(false),
            seek_mode: AtomicU8::new(seek_mode_to_u8(crate::seek::seek_mode())),
            native_seek_refused: AtomicBool::new(crate::seek::native_seek_refused()),
            phase: Mutex::new(SinkPhase::Presenting),
            bind: Mutex::new(StarfishAcbBindMachine::new()),
            open_payload: Mutex::new(None),
            open_refusal: Mutex::new(None),
            vp9_hdr: Mutex::new(None),
            vp9_hdr_rewritten: AtomicBool::new(false),
        }
    }

    /// Self-contained instance with its own [`Shared`] (conformance / unit tests).
    pub fn isolated(sink: fn() -> &'static dyn VideoSink) -> Self {
        Self {
            sink,
            shared: SharedBinding::Owned(Box::new(Shared::new())),
            carrier: crate::ff::receiver_carrier::active_carrier(),
            on_exported_window_create: || {},
            release_hooks: Mutex::new(None),
            has_release_hooks: AtomicBool::new(false),
            sync_only_release: AtomicBool::new(false),
            release_job: Mutex::new(None),
            epoch: AtomicU32::new(0),
            hbr_carrier: AtomicBool::new(false),
            allow_vp9_hdr: AtomicBool::new(true),
            seek_preroll_open: AtomicBool::new(false),
            preroll_muted: AtomicBool::new(false),
            seek_mode: AtomicU8::new(seek_mode_to_u8(SeekMode::Segment)),
            native_seek_refused: AtomicBool::new(false),
            phase: Mutex::new(SinkPhase::Idle),
            bind: Mutex::new(StarfishAcbBindMachine::new()),
            open_payload: Mutex::new(None),
            open_refusal: Mutex::new(None),
            vp9_hdr: Mutex::new(None),
            vp9_hdr_rewritten: AtomicBool::new(false),
        }
    }

    fn is_fenced(&self) -> bool {
        self.shared.native_releasing()
            || matches!(
                *self.phase.lock().unwrap_or_else(|e| e.into_inner()),
                SinkPhase::Releasing | SinkPhase::Quarantined
            )
    }

    pub fn current_seek_mode(&self) -> SeekMode {
        if matches!(self.shared, SharedBinding::Static(_)) {
            crate::seek::seek_mode()
        } else {
            seek_mode_from_u8(self.seek_mode.load(Ordering::Acquire))
        }
    }

    fn update_seek_mode(&self, mode: SeekMode) {
        self.seek_mode.store(seek_mode_to_u8(mode), Ordering::Release);
        if matches!(self.shared, SharedBinding::Static(_)) {
            crate::seek::set_seek_mode(mode);
        }
    }

    pub fn is_native_seek_refused(&self) -> bool {
        if matches!(self.shared, SharedBinding::Static(_)) {
            crate::seek::native_seek_refused()
        } else {
            self.native_seek_refused.load(Ordering::Acquire)
        }
    }

    pub fn mark_native_seek_refused(&self, refused: bool) {
        self.native_seek_refused.store(refused, Ordering::Release);
        if matches!(self.shared, SharedBinding::Static(_)) {
            crate::seek::set_native_seek_refused(refused);
        }
    }

    pub fn select_seek_mode_for_open(&self, hbr_carrier: bool) -> SeekMode {
        let mode = crate::seek::select_seek_mode_for_sink(
            (self.sink)(),
            hbr_carrier,
            self.is_native_seek_refused(),
        );
        self.update_seek_mode(mode);
        mode
    }

    /// Pre-seek pipeline flush for an in-place seek (`Segment` flushes here and arms
    /// `SegmentLanding`; `NativeSeek` must NOT flush here because LG's `Seek` flushes itself).
    pub fn prepare_inplace_seek(&self, mt: &MainThread) -> Option<SeekMode> {
        if self.is_fenced() {
            return None;
        }
        let mode = self.current_seek_mode();
        if mode != SeekMode::NativeSeek {
            unsafe { (self.sink)().flush(mt) };
        }
        Some(mode)
    }

    pub fn take_open_payload(&self) -> Option<OpenPayload> {
        self.open_payload.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn take_open_refusal(&self) -> Option<OpenRefusalKind> {
        self.open_refusal.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn bind_phase(&self) -> SinkPhase {
        self.bind.lock().unwrap_or_else(|e| e.into_inner()).phase()
    }

    pub fn bind_bound_at_frames(&self) -> Option<i32> {
        self.bind
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bound_at_frames()
    }

    pub fn bind_placed_src(&self) -> (i32, i32) {
        self.bind
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .placed_src()
    }

    pub fn bind_step(&self, event: BindEvent) -> Vec<BindEffect> {
        let mut bind = self.bind.lock().unwrap_or_else(|e| e.into_inner());
        let fx = bind.step(event);
        let new_phase = bind.phase();
        drop(bind);
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*phase, SinkPhase::Idle | SinkPhase::Releasing | SinkPhase::Quarantined) {
            *phase = new_phase;
        }
        fx
    }

    pub fn apply_bind_effects(&self, mt: &MainThread, fx: &[BindEffect]) {
        for &effect in fx {
            match effect {
                BindEffect::PlaceExported { src } => {
                    let _ = self.place(
                        mt,
                        Size {
                            w: src.0.max(0) as u32,
                            h: src.1.max(0) as u32,
                        },
                        Rect {
                            x: 0,
                            y: 0,
                            w: 1920,
                            h: 1080,
                        },
                    );
                }
                BindEffect::StartAcbWindow => {
                    unsafe { (self.sink)().plane_start(mt, 0, 0, 1920, 1080) };
                }
                BindEffect::ForgetDisplayedBeforeBind => {
                    self.shared.forget_displayed_before_bind();
                }
                BindEffect::PauseAcb => {
                    unsafe { (self.sink)().plane_pause(mt) };
                    log("setMediaVideoData sent under a paused pipeline → ACB PAUSED");
                }
            }
        }
    }

    /// Rewrite VP9 `sourceInfo` once if [`StarfishPacketSink::configure`] or `shared.container_hdr`
    /// recorded a VP9 `ContainerHdr` and `allow_vp9_hdr` is set. HEVC and AV1 `ContainerHdr`s
    /// never rewrite Starfish `sourceInfo`.
    pub fn send_vp9_source_info(&self, mt: &MainThread, mut bytes: Vec<u8>, is_vp9: bool) -> c_int {
        let vp9_hdr = *self.vp9_hdr.lock().unwrap_or_else(|e| e.into_inner());
        let hdr = vp9_hdr.or_else(|| {
            if is_vp9 {
                *self.shared.container_hdr.lock().unwrap_or_else(|e| e.into_inner())
            } else {
                None
            }
        });
        if let Some(h) = hdr {
            if self.allow_vp9_hdr.load(Ordering::Acquire)
                && !self.vp9_hdr_rewritten.swap(true, Ordering::AcqRel)
            {
                if let Some(rewritten) = crate::vp9_hdr::rewrite_source_info(&bytes, &h) {
                    log(&crate::vp9_hdr::log_line(&h));
                    bytes = rewritten;
                }
            }
        }
        unsafe { (self.sink)().plane_send_video_data(mt, bytes.as_ptr() as *const c_char) }
    }

    pub fn post_event(&self, epoch: SinkEpoch, event: SinkEvent) -> bool {
        self.shared.starfish_mailbox.post(epoch, event)
    }

    pub fn shared(&self) -> &Shared {
        &self.shared
    }

    pub fn active_epoch(&self) -> Option<SinkEpoch> {
        let ep = self.epoch.load(Ordering::Acquire);
        (ep != 0).then_some(SinkEpoch(ep))
    }
}

fn app_id_key_for(app_id: &str) -> String {
    format!(r#""appId":"{app_id}""#)
}

fn with_app_id_for(p: &str, app_id: &str) -> String {
    p.replace("@APPID@", app_id)
}

fn with_window_id_on(
    mt: &MainThread,
    sink: &dyn VideoSink,
    app_id: &str,
    on_exported_window_create: fn(),
    p: &str,
) -> String {
    if sink.window_mode() != plx_acb::sink::VP_EXPORTED {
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

fn build_open_payload(
    mt: &MainThread,
    sink: &dyn VideoSink,
    session: &SessionOpen,
    on_exported_window_create: fn(),
) -> Result<OpenPayload, OpenRefusalKind> {
    let app_id = if session.hints.app_id.is_empty() {
        plx_base::paths::app_id()
    } else {
        session.hints.app_id.as_str()
    };
    if session.hints.is_sample {
        let is_h265 = session.video.as_ref().is_some_and(|v| {
            matches!(crate::LoadVideo::of_stream(&v.codec), Some(crate::LoadVideo::H265))
        });
        let sink_env = crate::static_envelope(if is_h265 {
            crate::LoadVideo::H265
        } else {
            crate::LoadVideo::H264
        });
        let raw = if is_h265 {
            crate::PAYLOAD_H265
        } else {
            crate::PAYLOAD_V
        };
        let composed =
            with_window_id_on(mt, sink, app_id, on_exported_window_create, &with_app_id_for(raw, app_id));
        let payload_c = CString::new(composed).unwrap();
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

    let stream_vcodec = session
        .video
        .as_ref()
        .map_or("", |v| v.codec.as_str());
    let Some(lv) = crate::LoadVideo::of_stream(stream_vcodec) else {
        log(&format!(
            "start_bufferfeed: the pipeline cannot feed video codec {stream_vcodec:?}; refusing the Load instead of declaring it H.264"
        ));
        return Err(OpenRefusalKind::UnsupportedVideo {
            codec: stream_vcodec.to_string(),
        });
    };
    if crate::load_video_refused(lv, &plx_os::devcaps::caps()) {
        log(&format!(
            "start_bufferfeed: {} stream but the device table lists no such decoder; refusing the Load",
            lv.payload_name()
        ));
        return Err(OpenRefusalKind::VideoDecoderRefused {
            payload_name: lv.payload_name(),
        });
    }
    let is_vp9 = matches!(lv, crate::LoadVideo::Vp9);
    let video_declared = lv.payload_name();
    let video_diag = lv.diag_code();
    let no_audio = session.hints.no_audio
        || session
            .audio
            .as_ref()
            .is_none_or(|a| a.codec.is_empty());
    let sink_env = crate::sink_envelope_for_open(session, lv);

    let (raw_json, audio_declared, audio_diag, hbr_carrier, active_receiver, pcm, pcm_is_lossy) =
        if no_audio {
            (
                crate::native_executor::build_stream_payload_from_session(
                    session,
                    video_declared,
                    None,
                    sink_env,
                ),
                "-",
                0_u8,
                false,
                ReceiverAudioPlan::Standard,
                None,
                false,
            )
        } else {
            let audio = session.audio.as_ref().expect("checked non-empty audio");
            let active_receiver = if session.rate_permille == crate::shared::RATE_NORMAL {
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
                    RouteAudioKind::Pcm(res) => crate::app_pcm_for_rate(session.rate_permille, Some(res.clone())),
                    RouteAudioKind::Iec61937(_) if active_receiver.is_dts_core() => {
                        Some(Ok(crate::PcmFormat {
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
            } else if pcm.is_some() || session.rate_permille != crate::shared::RATE_NORMAL {
                ("PCM", 5)
            } else if let Some(pair) = crate::audio_payload_codec(&audio.codec) {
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
            let av = crate::native_executor::build_stream_payload_from_session(
                session,
                video_declared,
                Some(audio_declared),
                sink_env,
            );
            let final_json = if audio_declared == "OPUS" {
                let channels = audio.channels;
                let Some(p) = crate::with_opus_info(&av, channels) else {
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

    let composed = with_window_id_on(
        mt,
        sink,
        app_id,
        on_exported_window_create,
        &with_app_id_for(&raw_json, app_id),
    );
    let payload_c = CString::new(composed).unwrap();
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

impl PacketSink for StarfishPacketSink {
    fn traits(&self) -> &SinkTraits {
        if self.has_release_hooks.load(Ordering::Acquire) {
            &STARFISH_ASYNC_RELEASE_TRAITS
        } else {
            &STARFISH_TRAITS
        }
    }

    fn open(&self, mt: &MainThread, session: &SessionOpen, epoch: SinkEpoch) -> OpenAnswer {
        if epoch.0 == 0 {
            return OpenAnswer::Refused;
        }
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if self.shared.native_releasing()
            || matches!(*phase, SinkPhase::Releasing | SinkPhase::Quarantined)
        {
            return OpenAnswer::Busy;
        }
        let built = match build_open_payload(
            mt,
            (self.sink)(),
            session,
            self.on_exported_window_create,
        ) {
            Ok(built) => built,
            Err(why) => {
                *self.open_refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
                *self.open_payload.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return OpenAnswer::Refused;
            }
        };
        let _ = self.select_seek_mode_for_open(built.hbr_carrier);
        self.hbr_carrier.store(built.hbr_carrier, Ordering::Release);
        self.seek_preroll_open
            .store(session.hints.seek_preroll, Ordering::Release);
        self.preroll_muted.store(false, Ordering::Release);
        *self.vp9_hdr.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.vp9_hdr_rewritten.store(false, Ordering::Release);
        *self.open_refusal.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.open_payload.lock().unwrap_or_else(|e| e.into_inner()) = Some(built);
        self.bind
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .step(BindEvent::Reset);
        self.sync_only_release.store(false, Ordering::Release);
        *self.release_job.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if matches!(self.shared, SharedBinding::Owned(_)) {
            let _ = self.shared.arm_isolated_epoch(epoch.0);
        }
        self.shared.starfish_mailbox.arm_epoch(epoch);
        self.epoch.store(epoch.0, Ordering::Release);
        *phase = SinkPhase::Opening;
        OpenAnswer::Started
    }

    fn configure(&self, _mt: &MainThread, streams: &StreamConfig) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        let vp9_color = streams.video.as_ref().and_then(|v| {
            if v.codec.eq_ignore_ascii_case("vp9") {
                v.color
            } else {
                None
            }
        });
        *self.vp9_hdr.lock().unwrap_or_else(|e| e.into_inner()) = vp9_color;
        if let Some(hdr) = vp9_color {
            if self.allow_vp9_hdr.load(Ordering::Acquire) {
                let mut slot = self.shared.source_info.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(bytes) = slot.as_deref() {
                    if !self.vp9_hdr_rewritten.swap(true, Ordering::AcqRel) {
                        if let Some(rewritten) = crate::vp9_hdr::rewrite_source_info(bytes, &hdr) {
                            log(&crate::vp9_hdr::log_line(&hdr));
                            *slot = Some(rewritten);
                        }
                    }
                }
            }
        }
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if *phase == SinkPhase::Opening {
            *phase = SinkPhase::Priming;
        }
        Verb::Ok
    }

    fn submit(&self, mt: &MainThread, au: &AccessUnit<'_>) -> Submit {
        if self.is_fenced() {
            return Submit::Rejected(i32::from(b'e'));
        }
        let es: c_int = match au.stream {
            StreamKind::Video => 1,
            StreamKind::Audio => 2,
        };
        let sink_pts = au.pts.0;
        let (reply, staged_seq) =
            if au.stream == StreamKind::Audio && self.hbr_carrier.load(Ordering::Acquire) {
                let epoch = self.epoch.load(Ordering::Acquire);
                let Some(seq) = self.carrier.stage(
                    epoch,
                    sink_pts.max(0) as u64,
                    au.data.to_vec(),
                ) else {
                    return Submit::Full;
                };
                let r = plx_base::diag::spans::span("sfa", || unsafe {
                    (self.sink)().feed(
                        mt,
                        crate::ff::receiver::SILENT_EAC3.as_ptr(),
                        crate::ff::receiver::SILENT_EAC3.len() as u32,
                        sink_pts,
                        es,
                    )
                });
                (r, Some((epoch, seq)))
            } else {
                let span_name = if es == 1 { "sfv" } else { "sfa" };
                let r = plx_base::diag::spans::span(span_name, || unsafe {
                    (self.sink)().feed(mt, au.data.as_ptr(), au.data.len() as u32, sink_pts, es)
                });
                (r, None)
            };
        match reply as u8 {
            b'O' => Submit::Accepted,
            b'B' => {
                if let Some((epoch, seq)) = staged_seq {
                    self.carrier.reject(epoch, seq);
                }
                Submit::Full
            }
            other => {
                if let Some((epoch, seq)) = staged_seq {
                    self.carrier.reject(epoch, seq);
                }
                Submit::Rejected(i32::from(other))
            }
        }
    }

    fn start(&self, mt: &MainThread) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if self.seek_preroll_open.load(Ordering::Acquire)
            && !self.preroll_muted.swap(true, Ordering::AcqRel)
        {
            crate::control::mute_for_preroll_on((self.sink)(), mt);
        }
        if unsafe { (self.sink)().play(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn pause(&self, mt: &MainThread) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if unsafe { (self.sink)().pause(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn resume(&self, mt: &MainThread) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if unsafe { (self.sink)().play(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn set_volume(&self, mt: &MainThread, percent: u8) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if unsafe { (self.sink)().set_volume(mt, c_int::from(percent)) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn set_rate(&self, _mt: &MainThread, _permille: i32) -> Verb {
        if self.is_fenced() {
            Verb::Refused(0)
        } else {
            Verb::NoOp
        }
    }

    fn seek(&self, mt: &MainThread, target: Timestamp) -> SeekAnswer {
        if self.is_fenced() {
            return SeekAnswer::Refused;
        }
        match self.current_seek_mode() {
            SeekMode::Reload => SeekAnswer::NeedsReopen,
            SeekMode::NativeSeek => {
                // NATIVE in-place seek (#568): feed real content PTS (`pts_shift = 0`, `disp_base = 0`)
                // and anchor the pipeline with LG's public `StarfishMediaAPIs::Seek(millis)`. Never
                // negative millis: `Seek` refuses it.
                self.shared.pts_shift.store(0, Ordering::Relaxed);
                let ms = target.0.max(0) / 1_000_000;
                let rv = unsafe { (self.sink)().seek(mt, ms) };
                log(&format!("in-place seek(native): Seek({ms}) rv={rv}"));
                if rv == 0 {
                    self.update_seek_mode(SeekMode::Reload);
                    self.mark_native_seek_refused(true);
                    log(
                        "in-place seek DOWNGRADE: native Seek refused -> reload-per-seek for \
                         the rest of this playback",
                    );
                    SeekAnswer::NeedsReopen
                } else {
                    if let Some(ep) = self.active_epoch() {
                        self.post_event(
                            ep,
                            SinkEvent::SeekReady {
                                stream: StreamKind::Video,
                                resume_from: target,
                            },
                        );
                        self.post_event(ep, SinkEvent::SeekDone);
                    }
                    SeekAnswer::Accepted
                }
            }
            SeekMode::Segment => {
                // Kodi IN-PLACE seek (#568): feed real content PTS, set decode target, inject
                // fresh GStreamer SEGMENT. On webOS<11 `setTimeToDecode` returns 0, falling back
                // to `setContentInfo(ptsToDecode)`.
                self.shared.pts_shift.store(0, Ordering::Relaxed);
                let ok = unsafe { (self.sink)().set_time_to_decode(mt, target.0) };
                let ci = if ok == 0 {
                    unsafe { (self.sink)().set_content_info(mt, target.0) }
                } else {
                    1
                };
                let seg = unsafe { (self.sink)().send_segment(mt) };
                log(&format!(
                    "in-place seek: setTimeToDecode({}) rv={ok} setContentInfo={ci} sendSegment={seg}",
                    target.0
                ));
                if seg == 0 {
                    self.update_seek_mode(SeekMode::Reload);
                    log(
                        "in-place seek DOWNGRADE: sendSegment=0 (CustomPipeline unreachable) \
                         -> reload-per-seek for the rest of this session",
                    );
                    SeekAnswer::Refused
                } else {
                    if let Some(ep) = self.active_epoch() {
                        self.post_event(
                            ep,
                            SinkEvent::SeekReady {
                                stream: StreamKind::Video,
                                resume_from: target,
                            },
                        );
                    }
                    SeekAnswer::Accepted
                }
            }
        }
    }

    fn end_of_stream(&self, mt: &MainThread, _stream: StreamKind) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if unsafe { (self.sink)().push_eos(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn place(&self, mt: &MainThread, src: Size, dst: Rect) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if (self.sink)().window_mode() != plx_acb::sink::VP_EXPORTED {
            return Verb::NoOp;
        }
        let w = if src.w > 0 { src.w as c_int } else { 1920 };
        let h = if src.h > 0 { src.h as c_int } else { 1080 };
        let rv = unsafe {
            (self.sink)().place_window(
                mt,
                w,
                h,
                dst.x as c_int,
                dst.y as c_int,
                dst.w as c_int,
                dst.h as c_int,
            )
        };
        self.shared.dg_place_rv.store(rv, Ordering::Relaxed);
        self.shared.dg_placed_w.store(w, Ordering::Relaxed);
        self.shared.dg_placed_h.store(h, Ordering::Relaxed);
        log(&format!("vplane: exported window placed src={w}x{h} rv={rv}"));
        if rv != 0 {
            Verb::Ok
        } else {
            Verb::Refused(rv)
        }
    }

    fn clock(&self) -> ClockSample {
        let media_ns = self.shared.pres_fed.load(Ordering::Relaxed);
        if media_ns == PRES_NONE {
            ClockSample::Unknown
        } else {
            let at = self
                .shared
                .starfish_mailbox
                .last_clock_instant()
                .unwrap_or_else(Instant::now);
            ClockSample::Known {
                media: Timestamp(media_ns),
                at,
            }
        }
    }

    fn drain_events(&self, _mt: &MainThread, out: &mut Vec<SinkEvent>) {
        let ep = self.epoch.load(Ordering::Acquire);
        if ep != 0 {
            self.shared.starfish_mailbox.drain(SinkEpoch(ep), out);
        }
    }

    fn release(&self, ticket: ReleaseTicket) -> ReleaseOutcome {
        let ep = self.epoch.swap(0, Ordering::AcqRel);
        self.shared.starfish_mailbox.disarm();
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = SinkPhase::Releasing;
        let sync_only = self.sync_only_release.swap(false, Ordering::AcqRel);
        let hooks = *self.release_hooks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hooks) = hooks {
            let unload_th = if !sync_only && ep != 0 && self.shared.begin_native_release(ep) {
                (hooks.spawn_unload)(ticket)
            } else {
                None
            };
            *self.release_job.lock().unwrap_or_else(|e| e.into_inner()) = Some(PendingSinkRelease {
                epoch: ep,
                unload_th,
                joined_async: false,
                handed_off_at: Instant::now(),
            });
        } else {
            drop(ticket);
        }
        ReleaseOutcome::Released
    }

    fn finish_release(&self, mt: &MainThread) -> Poll<ReleaseTail> {
        let mut job_guard = self.release_job.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut job) = job_guard.take() {
            if let Some(ref th) = job.unload_th {
                if !th.is_finished() {
                    *job_guard = Some(job);
                    return Poll::Pending;
                }
            }
            let hooks = self
                .release_hooks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .expect("release_job is only populated when release_hooks is Some");
            let status = if let Some(th) = job.unload_th.take() {
                plx_base::task::join("sf-unload", th);
                crate::native_executor::run_release_tail_epoch(
                    mt,
                    job.epoch,
                    job.handed_off_at,
                    &self.shared,
                    &hooks,
                )
            } else if job.joined_async {
                crate::native_executor::run_release_tail_epoch(
                    mt,
                    job.epoch,
                    job.handed_off_at,
                    &self.shared,
                    &hooks,
                )
            } else if self.shared.native_releasing() {
                crate::native_executor::finish_unspawned_release(
                    mt,
                    job.epoch,
                    &self.shared,
                    &hooks,
                )
            } else if job.epoch != 0 {
                let mut sp = crate::native_executor::TeardownSpans::new();
                crate::native_executor::release_native_object_timed(
                    mt,
                    job.epoch,
                    &mut sp,
                    &self.shared,
                    &hooks,
                )
            } else {
                plx_playback_contract::ReleaseStatus::Released
            };
            let tail = match status {
                plx_playback_contract::ReleaseStatus::Released => {
                    *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = SinkPhase::Idle;
                    ReleaseTail::Done
                }
                plx_playback_contract::ReleaseStatus::Closing
                | plx_playback_contract::ReleaseStatus::Quarantined => {
                    *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = SinkPhase::Quarantined;
                    ReleaseTail::Quarantined
                }
            };
            return Poll::Ready(tail);
        }
        let mut phase_guard = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        match *phase_guard {
            SinkPhase::Quarantined => Poll::Ready(ReleaseTail::Quarantined),
            SinkPhase::Idle
            | SinkPhase::Opening
            | SinkPhase::Configuring
            | SinkPhase::Priming
            | SinkPhase::Prepared
            | SinkPhase::Presenting
            | SinkPhase::Releasing => {
                *phase_guard = SinkPhase::Idle;
                Poll::Ready(ReleaseTail::Done)
            }
        }
    }

    fn display_facts(&self) -> DisplayFacts {
        crate::control::display_facts_of((self.sink)())
    }
}

/// Apply drained [`SinkEvent`]s onto `shared` on the main thread, preserving all counters, error
/// latches, presentation ticks, `pts_shift`/`disp_base`-rebased `playpos_ns`, and webOS log lines.
pub fn apply_events_to_shared(shared: &Shared, events: &[SinkEvent]) {
    let major = plx_os::tv::device::info().major;
    for ev in events {
        match ev {
            SinkEvent::Opened(Ok(_facts)) => {
                if !shared.load_completed.swap(true, Ordering::Relaxed) {
                    log("SMP loadCompleted");
                }
            }
            SinkEvent::Opened(Err(fail)) => {
                if shared.dg_cb_err.load(Ordering::Relaxed) == 0 {
                    let n = shared.dg_cb_count.fetch_add(1, Ordering::Relaxed) + 1;
                    shared.dg_cb_err.store(18, Ordering::Relaxed);
                    shared.dg_cb_err_at.store(n, Ordering::Relaxed);
                    shared.dg_cb_err_num.store(
                        fail.code
                            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
                        Ordering::Relaxed,
                    );
                }
                shared.note_refusal_path(shared::RefusalPath::Async);
                shared.load_failed.store(true, Ordering::Release);
            }
            SinkEvent::FirstPicture => {
                shared.seen_frame.store(true, Ordering::Relaxed);
                crate::sf_event::notify_audio_rebuild_presented();
            }
            SinkEvent::Position { media } => {
                shared.frames.fetch_add(1, Ordering::Relaxed);
                shared.seen_frame.store(true, Ordering::Relaxed);
                crate::sf_event::notify_audio_rebuild_presented();
                shared.pres_fed.store(media.0, Ordering::Relaxed);
                let content_ns = media.0 - shared.pts_shift.load(Ordering::Relaxed)
                    + shared.disp_base.load(Ordering::Relaxed);
                shared.playpos_ns.store(content_ns, Ordering::Relaxed);
                shared.reported_playpos_ns.store(content_ns, Ordering::Relaxed);
                shared.dg_pos_ticks.fetch_add(1, Ordering::Release);
            }
            SinkEvent::Presented { displayed } => {
                shared.dg_cb_count.fetch_add(1, Ordering::Relaxed);
                shared.dg_sink_displayed_cb.fetch_add(1, Ordering::Relaxed);
                shared.note_displayed_frames(*displayed);
                let ty = crate::sf_event::displayed_counter_type(major);
                log(&format!("sink: displayed={displayed} (type={ty})"));
            }
            SinkEvent::Dropped { n } => {
                shared.dg_cb_count.fetch_add(1, Ordering::Relaxed);
                let ty = crate::sf_event::dropped_counter_type(major);
                log(&format!("sink: dropped={n} (type={ty})"));
            }
            SinkEvent::Eos => {
                shared.dg_cb_count.fetch_add(1, Ordering::Relaxed);
                if shared.seen_frame.load(Ordering::Relaxed)
                    && !shared.pipeline_eos.swap(true, Ordering::Relaxed)
                {
                    log("smp: the pipeline reached end-of-stream");
                }
            }
            SinkEvent::DecoderRevoked => {
                log("smp: the pipeline released the video decoder (type=18 num=600) — parking the session");
                shared.raise_decoder_revoked();
            }
            SinkEvent::AudioRefused => {
                shared.raise_native_audio_refused();
            }
            SinkEvent::SourceFacts { aspect, fps_milli } => {
                if let Some(milli) = *fps_milli {
                    shared.video_fps_milli.store(milli, Ordering::Relaxed);
                }
                if let Some((num, den)) = *aspect {
                    shared.publish_video_aspect(num, den);
                }
            }
            SinkEvent::SpeedAudioOk(ok) => {
                shared.speed_audio_verdict.store(
                    if *ok {
                        shared::SPEED_AUDIO_OK
                    } else {
                        shared::SPEED_AUDIO_BAD
                    },
                    Ordering::Relaxed,
                );
            }
            SinkEvent::Error { class: _, code } => {
                let n = shared.dg_cb_count.fetch_add(1, Ordering::Relaxed) + 1;
                if shared.dg_cb_err.load(Ordering::Relaxed) == 0 {
                    shared.dg_cb_err.store(18, Ordering::Relaxed);
                    shared.dg_cb_err_at.store(n, Ordering::Relaxed);
                    shared.dg_cb_err_num.store(
                        (*code).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
                        Ordering::Relaxed,
                    );
                }
                if !shared.seen_frame.load(Ordering::Relaxed) {
                    log(&format!(
                        "smp: Load refused by the pipeline before any picture (type=18 num={code}) — failing the source"
                    ));
                    shared.note_refusal_path(shared::RefusalPath::Async);
                    shared.load_failed.store(true, Ordering::Release);
                }
            }
            SinkEvent::Diagnostic("cb", _) => {
                shared.dg_cb_count.fetch_add(1, Ordering::Relaxed);
            }
            SinkEvent::Diagnostic("sink_other_cb", _) => {
                shared.dg_cb_count.fetch_add(1, Ordering::Relaxed);
                shared.dg_sink_other_cb.fetch_add(1, Ordering::Relaxed);
            }
            SinkEvent::Diagnostic("vpres_ms", ts) => {
                if let Ok(t) = ts.parse::<u32>() {
                    let prev = shared.dg_vpres_at.swap(t, Ordering::Relaxed);
                    shared.dg_vpres_ct.fetch_add(1, Ordering::Relaxed);
                    if prev != 0 {
                        let gap = t.saturating_sub(prev);
                        shared.dg_vpres_gap_sum.fetch_add(gap, Ordering::Relaxed);
                        shared.dg_vpres_gap_ct.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            SinkEvent::Diagnostic(_, _)
            | SinkEvent::ReadyForData { .. }
            | SinkEvent::Prepared { .. }
            | SinkEvent::PictureRouted
            | SinkEvent::SeekReady { .. }
            | SinkEvent::SeekDone
            | SinkEvent::Underrun { .. } => {}
        }
    }
}

/// Drain all pending events (and any raw `media_id`/`source_info` bytes) from `sink` into `shared`.
pub fn drain_shared_into(shared: &Shared, sink: &StarfishPacketSink, mt: &MainThread) -> Vec<SinkEvent> {
    let mut events = Vec::new();
    sink.drain_events(mt, &mut events);
    if !events.is_empty() {
        apply_events_to_shared(shared, &events);
    }
    if let Some(ep) = sink.active_epoch() {
        drain_raw_for_epoch(shared, ep);
    }
    events
}

fn drain_raw_for_epoch(shared: &Shared, ep: SinkEpoch) {
    let (mid, si) = shared.starfish_mailbox.take_raw_for(ep);
    if let Some(c) = mid {
        let mut slot = shared.media_id.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(c);
        }
    }
    if let Some(raw) = si {
        let mut slot = shared.source_info.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(raw);
        }
    }
}

/// Drain [`FEED_SHARED`]'s mailbox into [`FEED_SHARED`] for direct-`sf_on_event` tests that inspect
/// [`FEED_SHARED`] without driving `FeedBackend` / `pump`.
#[cfg(feature = "test-support")]
pub fn drain_shared_for_test() {
    if let Some(ep) = shared::FEED_SHARED.starfish_mailbox.current_epoch() {
        let mut events = Vec::new();
        shared::FEED_SHARED.starfish_mailbox.drain(ep, &mut events);
        if !events.is_empty() {
            apply_events_to_shared(&shared::FEED_SHARED, &events);
        }
        drain_raw_for_epoch(&shared::FEED_SHARED, ep);
    }
}

static INSTALLED_FENCE: crate::sink_fence::SinkFence = crate::sink_fence::SinkFence::new(
    plx_acb::sink::installed,
    &plx_acb::sink::RefusingSink(plx_acb::sink::installed),
);

fn installed_fenced_sink() -> &'static dyn VideoSink {
    INSTALLED_FENCE.current()
}

/// Build [`NativeHooks`](crate::native_executor::NativeHooks) over the installed webOS
/// [`VideoSink`](plx_acb::sink::VideoSink) (`plx_acb::sink::installed`) and
/// [`PlaneOwner`](plx_acb::plane::PlaneOwner) so `app::adapters::backends` never names `plx_acb`.
#[allow(clippy::too_many_arguments)]
pub const fn installed_hooks(
    demux_transport: fn() -> crate::ff::DemuxTransport,
    on_exported_window_create: fn(),
    load_refusal_latch: u8,
    receiver_lease_refused_latch: u8,
    receiver_seam_unavailable_latch: u8,
    side_reader_job: &'static dyn plx_playback_contract::subtitle::SideReaderJobPort,
    feed_clock_us: fn() -> u64,
    on_release_step: fn(crate::native_release::ReleaseStep),
    on_exported_window_destroy: fn(),
) -> crate::native_executor::NativeHooks {
    fn mirror_playstate(mt: &MainThread, stage: crate::shared::SinkPhase, playing: bool) {
        crate::control::acb_mirror_playstate_on(
            installed_fenced_sink(),
            plx_acb::plane::installed(),
            mt,
            stage,
            playing,
        );
    }
    fn mute_for_preroll(mt: &MainThread) {
        crate::control::mute_for_preroll_on(installed_fenced_sink(), mt);
    }
    fn load_thread(
        payload: crate::SendPtr<c_char>,
        native_epoch: u32,
        receipt: Option<crate::feed_resources::LoadReceipt>,
        pcm_lead: crate::pcm_lead::PcmLead,
    ) {
        crate::native_load::load_thread(
            installed_fenced_sink,
            payload,
            native_epoch,
            receipt,
            pcm_lead,
        );
    }
    fn spawn_unload(ticket: ReleaseTicket) -> Option<std::thread::JoinHandle<()>> {
        plx_base::task::spawn("sf-unload", move || unsafe {
            plx_acb::sink::installed().unload(&ticket)
        })
    }
    crate::native_executor::NativeHooks {
        prepare: crate::native_executor::PrepareHooks {
            sink: installed_fenced_sink,
            on_exported_window_create,
            load_refusal_latch,
            receiver_lease_refused_latch,
            receiver_seam_unavailable_latch,
            side_reader_job,
        },
        launch: crate::native_executor::LaunchHooks {
            demux_transport,
            load_thread,
            sink: installed_fenced_sink,
        },
        feed: crate::native_executor::FeedHooks {
            sink: installed_fenced_sink,
            mirror_playstate,
            mute_for_preroll,
            feed_clock_us,
        },
        release: crate::native_executor::ReleaseHooks {
            raw_sink: plx_acb::sink::installed,
            plane: plx_acb::plane::installed(),
            on_release_step,
            on_exported_window_destroy,
            spawn_unload,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;
    use std::os::raw::{c_char, c_long, c_uint};
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Duration;

    use plx_acb::sink::{DisplaySink, PlaneCompletion, PlaneFinish, PlaneUnload};
    use plx_playback_contract::packet_sink::{AuSide, KeyKind};
    use plx_playback_contract::packet_sink_fake::{run_packet_sink_conformance, PacketSinkProbe};

    struct TestVideoSink {
        full: AtomicBool,
        accepted: AtomicUsize,
    }

    impl TestVideoSink {
        const fn new() -> Self {
            Self {
                full: AtomicBool::new(false),
                accepted: AtomicUsize::new(0),
            }
        }
    }

    impl DisplaySink for TestVideoSink {
        fn window_mode(&self) -> c_int { plx_acb::sink::VP_ACB }
        fn window_id(&self) -> &'static CStr { c"" }
        unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char { std::ptr::null() }
        unsafe fn place_window(&self, _mt: &MainThread, _sw: c_int, _sh: c_int, _dx: c_int, _dy: c_int, _dw: c_int, _dh: c_int) -> c_int { 1 }
        unsafe fn destroy_window(&self, _mt: &MainThread) {}
        unsafe fn plane_create(&self, _mt: &MainThread, _app_id: *const c_char, _pt: c_int) -> c_long { 1 }
        unsafe fn plane_initialized(&self, _mt: &MainThread) -> bool { true }
        #[cfg(feature = "devtriggers")]
        unsafe fn plane_probe_dass_available(&self, _mt: &MainThread) -> bool { false }
        unsafe fn plane_media_id(&self, _mt: &MainThread, _id: *const c_char) -> c_int { 1 }
        unsafe fn plane_loaded(&self, _mt: &MainThread) -> c_int { 1 }
        #[cfg(feature = "devtriggers")]
        unsafe fn plane_probe_connect_dass(&self, _mt: &MainThread) -> c_int { 0 }
        unsafe fn plane_finish(&self, _mt: &MainThread) -> PlaneFinish { PlaneFinish::REFUSED }
        unsafe fn plane_bind(&self, _mt: &MainThread, _id: *const c_char) {}
        unsafe fn plane_send_video_data(&self, _mt: &MainThread, _si: *const c_char) -> c_int { 1 }
        unsafe fn plane_send_atmos(&self, _mt: &MainThread, _id: *const c_char) -> c_int { 1 }
        unsafe fn plane_start(&self, _mt: &MainThread, _x: c_long, _y: c_long, _w: c_long, _h: c_long) {}
        unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload { PlaneUnload::NOT_REGISTERED }
        fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> { Vec::new() }
        unsafe fn plane_pause(&self, _mt: &MainThread) {}
        unsafe fn plane_resume(&self, _mt: &MainThread) {}
    }

    impl VideoSink for TestVideoSink {
        fn lacks_video_path(&self) -> bool { true }
        unsafe fn load(&self, _payload: *const c_char, _epoch: u32) -> c_int { 1 }
        unsafe fn ready(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn is_load_completed(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn play(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn pause(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn set_volume(&self, _mt: &MainThread, _volume: c_int) -> c_int { 1 }
        unsafe fn flush(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn push_eos(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn set_time_to_decode(&self, _mt: &MainThread, _position_ns: i64) -> c_int { 1 }
        unsafe fn set_content_info(&self, _mt: &MainThread, _position_ns: i64) -> c_int { 1 }
        unsafe fn send_segment(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn seek(&self, _mt: &MainThread, _ms: i64) -> c_int { 0 }
        fn feed_abi_is_cow(&self) -> bool { false }
        unsafe fn feed(&self, _mt: &MainThread, _p: *const u8, _size: c_uint, _pts: i64, _es_data: c_int) -> c_char {
            if self.full.load(Ordering::Acquire) {
                return b'B' as c_char;
            }
            self.accepted.fetch_add(1, Ordering::Relaxed);
            b'O' as c_char
        }
        unsafe fn unload(&self, _owner: &ReleaseTicket) {}
        unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 { 0 }
        unsafe fn destroy(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn quarantine(&self, _mt: &MainThread) {}
    }

    static TEST_SINK: TestVideoSink = TestVideoSink::new();
    fn test_sink() -> &'static dyn VideoSink { &TEST_SINK }

    struct StarfishProbe;
    impl StarfishPacketSink {
        fn with_carrier(
            mut self,
            carrier: &'static crate::ff::receiver_carrier::SessionCarrier,
        ) -> Self {
            self.carrier = carrier;
            self
        }
    }
    impl PacketSinkProbe<StarfishPacketSink> for StarfishProbe {
        fn post_event(&self, sink: &StarfishPacketSink, epoch: SinkEpoch, event: SinkEvent) {
            sink.post_event(epoch, event);
        }
        fn arm_backpressure(&self, _sink: &StarfishPacketSink) {
            TEST_SINK.full.store(true, Ordering::Release);
        }
        fn clear_backpressure(&self, _sink: &StarfishPacketSink) {
            TEST_SINK.full.store(false, Ordering::Release);
        }
        fn accepted_au_count(&self, _sink: &StarfishPacketSink) -> Option<usize> {
            Some(TEST_SINK.accepted.load(Ordering::Relaxed))
        }
        fn complete_seek(&self, sink: &StarfishPacketSink, epoch: SinkEpoch, target: Timestamp) {
            sink.post_event(epoch, SinkEvent::SeekReady { stream: StreamKind::Video, resume_from: target });
            sink.post_event(epoch, SinkEvent::SeekDone);
        }
        fn complete_release(&self, _sink: &StarfishPacketSink, _epoch: SinkEpoch) {}
    }

    #[test]
    fn starfish_packet_sink_passes_contract_conformance() {
        use std::sync::mpsc;
        let _serial = plx_base::testlock::serial();
        TEST_SINK.full.store(false, Ordering::Release);
        TEST_SINK.accepted.store(0, Ordering::Release);
        run_packet_sink_conformance(
            || {
                TEST_SINK.full.store(false, Ordering::Release);
                TEST_SINK.accepted.store(0, Ordering::Release);
                let s = StarfishPacketSink::isolated(test_sink);
                assert_eq!(s.traits().release, ReleaseStyle::Blocking { off_frame: true });
                s
            },
            &StarfishProbe,
        );

        // Also run conformance against an Async-release hooked StarfishPacketSink.
        static ASYNC_UNLOAD_GATE: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> =
            Mutex::new(None);
        static ASYNC_DONE_TX: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);
        static ASYNC_PLANE: plx_acb::plane::PlaneOwner = plx_acb::plane::PlaneOwner::new();
        fn noop_step(_: crate::native_release::ReleaseStep) {}
        fn noop_destroy() {}
        fn spawn_conformance_unload(ticket: ReleaseTicket) -> Option<std::thread::JoinHandle<()>> {
            let (done_tx, done_rx) = mpsc::channel();
            let (go_tx, go_rx) = mpsc::channel();
            *ASYNC_UNLOAD_GATE.lock().unwrap() = Some((go_tx, done_rx));
            *ASYNC_DONE_TX.lock().unwrap() = Some(done_tx);
            plx_base::task::spawn("conf-unload", move || {
                let _ = go_rx.recv();
                unsafe { test_sink().unload(&ticket) };
                if let Some(tx) = ASYNC_DONE_TX.lock().unwrap().take() {
                    let _ = tx.send(());
                }
            })
        }
        struct AsyncStarfishProbe;
        impl PacketSinkProbe<StarfishPacketSink> for AsyncStarfishProbe {
            fn post_event(&self, sink: &StarfishPacketSink, epoch: SinkEpoch, event: SinkEvent) {
                sink.post_event(epoch, event);
            }
            fn arm_backpressure(&self, _sink: &StarfishPacketSink) {
                TEST_SINK.full.store(true, Ordering::Release);
            }
            fn clear_backpressure(&self, _sink: &StarfishPacketSink) {
                TEST_SINK.full.store(false, Ordering::Release);
            }
            fn accepted_au_count(&self, _sink: &StarfishPacketSink) -> Option<usize> {
                Some(TEST_SINK.accepted.load(Ordering::Relaxed))
            }
            fn complete_seek(&self, sink: &StarfishPacketSink, epoch: SinkEpoch, target: Timestamp) {
                sink.post_event(epoch, SinkEvent::SeekReady { stream: StreamKind::Video, resume_from: target });
                sink.post_event(epoch, SinkEvent::SeekDone);
            }
            fn complete_release(&self, sink: &StarfishPacketSink, epoch: SinkEpoch) {
                sink.shared().with_native_session_scoped(
                    epoch.0,
                    crate::shared::NativeEventClass::UnloadCompleted,
                    0,
                    |_| {},
                );
                if let Some((go_tx, done_rx)) = ASYNC_UNLOAD_GATE.lock().unwrap().take() {
                    let _ = go_tx.send(());
                    let _ = done_rx.recv();
                    while !sink.is_async_release_finished() {
                        std::thread::yield_now();
                    }
                }
            }
        }
        let hooks = crate::native_executor::ReleaseHooks {
            raw_sink: test_sink,
            plane: &ASYNC_PLANE,
            on_release_step: noop_step,
            on_exported_window_destroy: noop_destroy,
            spawn_unload: spawn_conformance_unload,
        };
        run_packet_sink_conformance(
            || {
                TEST_SINK.full.store(false, Ordering::Release);
                TEST_SINK.accepted.store(0, Ordering::Release);
                let s = StarfishPacketSink::isolated(test_sink).with_release_hooks(hooks);
                assert_eq!(s.traits().release, ReleaseStyle::Async);
                s
            },
            &AsyncStarfishProbe,
        );
    }

    #[test]
    fn clock_maps_pres_none_to_unknown_and_position_to_known() {
        let sink = StarfishPacketSink::isolated(test_sink);
        let mt = unsafe { MainThread::assume() };
        sink.shared().pres_fed.store(PRES_NONE, Ordering::Relaxed);
        assert_eq!(sink.clock(), ClockSample::Unknown);

        assert_eq!(
            sink.open(
                &mt,
                &plx_playback_contract::packet_sink_fake::sample_session_open(),
                SinkEpoch(7)
            ),
            OpenAnswer::Started
        );
        sink.post_event(SinkEpoch(7), SinkEvent::Position { media: Timestamp(420_000_000) });
        let mut drained = Vec::new();
        sink.drain_events(&mt, &mut drained);
        apply_events_to_shared(sink.shared(), &drained);

        match sink.clock() {
            ClockSample::Known { media, .. } => assert_eq!(media, Timestamp(420_000_000)),
            ClockSample::Unknown => panic!("expected Known clock after Position"),
        }
    }

    #[test]
    fn hbr_submit_stages_silent_eac3_and_rolls_back_on_buffer_full() {
        static HBR_SINK: TestVideoSink = TestVideoSink::new();
        fn hbr_sink() -> &'static dyn VideoSink { &HBR_SINK }
        static HBR_CARRIER: std::sync::OnceLock<crate::ff::receiver_carrier::SessionCarrier> =
            std::sync::OnceLock::new();
        let carrier = HBR_CARRIER.get_or_init(crate::ff::receiver_carrier::SessionCarrier::new);

        let mt = unsafe { MainThread::assume() };
        static HBR_SHARED: Shared = Shared::new();
        let ep = 55;
        HBR_SHARED.starfish_mailbox.arm_epoch(SinkEpoch(ep));
        carrier.arm_with_lease(ep, None);

        let sink = StarfishPacketSink::for_engine(hbr_sink, &HBR_SHARED, ep, true)
            .with_carrier(carrier);
        let payload = vec![0xAB_u8; plx_media_codecs::iec61937::CARRIER_BYTES];
        let au = AccessUnit {
            stream: StreamKind::Audio,
            data: &payload,
            pts: Timestamp(123_000_000),
            duration: Some(Duration::from_nanos(plx_media_codecs::iec61937::FRAME_NS as u64)),
            key: KeyKind::NotKey,
            side: AuSide::None,
        };

        HBR_SINK.full.store(true, Ordering::Release);
        assert_eq!(sink.submit(&mt, &au), Submit::Full);
        assert_eq!(
            carrier.queued_len(),
            0,
            "BufferFull must roll back the staged carrier chunk"
        );

        HBR_SINK.full.store(false, Ordering::Release);
        assert_eq!(sink.submit(&mt, &au), Submit::Accepted);
        assert_eq!(carrier.queued_len(), 1);
        assert_eq!(HBR_SINK.accepted.load(Ordering::Relaxed), 1);
        carrier.disarm();
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum PlaneCall {
        CreateWindow,
        PlaceWindow { sw: c_int, sh: c_int, dx: c_int, dy: c_int, dw: c_int, dh: c_int },
        PlaneBind(String),
        PlaneSendVideoData(String),
        PlaneSendAtmos(String),
        PlaneStart { x: c_long, y: c_long, w: c_long, h: c_long },
        PlanePause,
        PlaneResume,
        SetVolume(c_int),
        Play,
    }

    struct ScriptedPlaneSink {
        mode: AtomicI32,
        calls: Mutex<Vec<PlaneCall>>,
    }

    use std::sync::atomic::AtomicI32;

    impl ScriptedPlaneSink {
        const fn new(mode: c_int) -> Self {
            Self {
                mode: AtomicI32::new(mode),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn reset(&self, mode: c_int) {
            self.mode.store(mode, Ordering::Release);
            self.calls.lock().unwrap().clear();
        }

        fn take_calls(&self) -> Vec<PlaneCall> {
            std::mem::take(&mut *self.calls.lock().unwrap())
        }
    }

    impl DisplaySink for ScriptedPlaneSink {
        fn window_mode(&self) -> c_int {
            self.mode.load(Ordering::Acquire)
        }
        fn window_id(&self) -> &'static CStr {
            if self.mode.load(Ordering::Acquire) == plx_acb::sink::VP_EXPORTED {
                c"exp-win-1"
            } else {
                c""
            }
        }
        unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char {
            self.calls.lock().unwrap().push(PlaneCall::CreateWindow);
            if self.mode.load(Ordering::Acquire) == plx_acb::sink::VP_EXPORTED {
                c"exp-win-1".as_ptr()
            } else {
                std::ptr::null()
            }
        }
        unsafe fn place_window(
            &self,
            _mt: &MainThread,
            sw: c_int,
            sh: c_int,
            dx: c_int,
            dy: c_int,
            dw: c_int,
            dh: c_int,
        ) -> c_int {
            self.calls.lock().unwrap().push(PlaneCall::PlaceWindow {
                sw,
                sh,
                dx,
                dy,
                dw,
                dh,
            });
            1
        }
        unsafe fn destroy_window(&self, _mt: &MainThread) {}
        unsafe fn plane_create(&self, _mt: &MainThread, _app_id: *const c_char, _pt: c_int) -> c_long {
            1
        }
        unsafe fn plane_initialized(&self, _mt: &MainThread) -> bool {
            true
        }
        #[cfg(feature = "devtriggers")]
        unsafe fn plane_probe_dass_available(&self, _mt: &MainThread) -> bool {
            false
        }
        unsafe fn plane_media_id(&self, _mt: &MainThread, _id: *const c_char) -> c_int {
            1
        }
        unsafe fn plane_loaded(&self, _mt: &MainThread) -> c_int {
            1
        }
        #[cfg(feature = "devtriggers")]
        unsafe fn plane_probe_connect_dass(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn plane_finish(&self, _mt: &MainThread) -> PlaneFinish {
            PlaneFinish::REFUSED
        }
        unsafe fn plane_bind(&self, _mt: &MainThread, id: *const c_char) {
            let s = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
            self.calls.lock().unwrap().push(PlaneCall::PlaneBind(s));
        }
        unsafe fn plane_send_video_data(&self, _mt: &MainThread, si: *const c_char) -> c_int {
            let s = unsafe { CStr::from_ptr(si) }.to_string_lossy().into_owned();
            self.calls
                .lock()
                .unwrap()
                .push(PlaneCall::PlaneSendVideoData(s));
            1
        }
        unsafe fn plane_send_atmos(&self, _mt: &MainThread, id: *const c_char) -> c_int {
            let s = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
            self.calls.lock().unwrap().push(PlaneCall::PlaneSendAtmos(s));
            1
        }
        unsafe fn plane_start(&self, _mt: &MainThread, x: c_long, y: c_long, w: c_long, h: c_long) {
            self.calls
                .lock()
                .unwrap()
                .push(PlaneCall::PlaneStart { x, y, w, h });
        }
        unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload {
            PlaneUnload::NOT_REGISTERED
        }
        fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> {
            Vec::new()
        }
        unsafe fn plane_pause(&self, _mt: &MainThread) {
            self.calls.lock().unwrap().push(PlaneCall::PlanePause);
        }
        unsafe fn plane_resume(&self, _mt: &MainThread) {
            self.calls.lock().unwrap().push(PlaneCall::PlaneResume);
        }
    }

    impl VideoSink for ScriptedPlaneSink {
        fn lacks_video_path(&self) -> bool {
            self.mode.load(Ordering::Acquire) != plx_acb::sink::VP_EXPORTED
        }
        unsafe fn load(&self, _payload: *const c_char, _epoch: u32) -> c_int {
            1
        }
        unsafe fn ready(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn is_load_completed(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn play(&self, _mt: &MainThread) -> c_int {
            self.calls.lock().unwrap().push(PlaneCall::Play);
            1
        }
        unsafe fn pause(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn set_volume(&self, _mt: &MainThread, volume: c_int) -> c_int {
            self.calls
                .lock()
                .unwrap()
                .push(PlaneCall::SetVolume(volume));
            1
        }
        unsafe fn flush(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn push_eos(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn set_time_to_decode(&self, _mt: &MainThread, _position_ns: i64) -> c_int {
            1
        }
        unsafe fn set_content_info(&self, _mt: &MainThread, _position_ns: i64) -> c_int {
            1
        }
        unsafe fn send_segment(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn seek(&self, _mt: &MainThread, _ms: i64) -> c_int {
            0
        }
        fn feed_abi_is_cow(&self) -> bool {
            false
        }
        unsafe fn feed(
            &self,
            _mt: &MainThread,
            _p: *const u8,
            _size: c_uint,
            _pts: i64,
            _es_data: c_int,
        ) -> c_char {
            b'O' as c_char
        }
        unsafe fn unload(&self, _owner: &ReleaseTicket) {}
        unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 {
            0
        }
        unsafe fn destroy(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn quarantine(&self, _mt: &MainThread) {}
    }

    static SCRIPTED_PLANE_SINK: ScriptedPlaneSink =
        ScriptedPlaneSink::new(plx_acb::sink::VP_ACB);
    fn scripted_plane_sink() -> &'static dyn VideoSink {
        &SCRIPTED_PLANE_SINK
    }

    #[test]
    fn scripted_plane_sink_acb_bind_orders_bound_to_streaming_and_pauses_when_paused() {
        let _serial = plx_base::testlock::serial();
        SCRIPTED_PLANE_SINK.reset(plx_acb::sink::VP_ACB);
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(scripted_plane_sink);
        let mut session = plx_playback_contract::packet_sink_fake::sample_session_open();
        session.hints.seek_preroll = true;

        assert_eq!(sink.open(&mt, &session, SinkEpoch(11)), OpenAnswer::Started);
        assert_eq!(sink.bind_phase(), SinkPhase::Opening);
        // On VP_ACB, place() is a NoOp.
        assert_eq!(
            sink.place(&mt, Size { w: 1920, h: 1080 }, Rect { x: 0, y: 0, w: 1920, h: 1080 }),
            Verb::NoOp
        );

        let fx = sink.bind_step(BindEvent::LoadCompleted {
            exported: false,
            raster: (0, 0),
        });
        assert!(fx.is_empty());
        assert_eq!(sink.bind_phase(), SinkPhase::Priming);

        let fx = sink.bind_step(BindEvent::AcbBound);
        assert!(fx.is_empty());
        assert_eq!(sink.bind_phase(), SinkPhase::Prepared);

        // Start preroll mutes volume to 0 before calling play().
        assert_eq!(sink.start(&mt), Verb::Ok);

        // Bound -> Streaming emits StartAcbWindow + ForgetDisplayedBeforeBind + PauseAcb.
        let fx = sink.bind_step(BindEvent::VideoDataSent {
            accepted: true,
            frames: 2,
            paused: true,
            seek_preroll: false,
        });
        sink.apply_bind_effects(&mt, &fx);
        assert_eq!(sink.bind_phase(), SinkPhase::Presenting);
        assert_eq!(sink.bind_bound_at_frames(), Some(2));

        let fx = sink.bind_step(BindEvent::FramesUpdated { frames: 3 });
        assert!(fx.is_empty());
        assert_eq!(sink.bind_bound_at_frames(), None);

        assert_eq!(
            SCRIPTED_PLANE_SINK.take_calls(),
            vec![
                PlaneCall::SetVolume(0),
                PlaneCall::Play,
                PlaneCall::PlaneStart {
                    x: 0,
                    y: 0,
                    w: 1920,
                    h: 1080
                },
                PlaneCall::PlanePause,
            ]
        );
    }

    #[test]
    fn scripted_plane_sink_exported_skips_prepared_places_and_updates_raster() {
        let _serial = plx_base::testlock::serial();
        SCRIPTED_PLANE_SINK.reset(plx_acb::sink::VP_EXPORTED);
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(scripted_plane_sink);
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();

        assert_eq!(sink.open(&mt, &session, SinkEpoch(12)), OpenAnswer::Started);
        let built = sink.take_open_payload().expect("open payload built");
        let json = built.payload_c.to_string_lossy();
        assert!(
            json.contains(r#""windowId":"exp-win-1""#),
            "exported open must splice windowId: {json}"
        );

        let fx = sink.bind_step(BindEvent::LoadCompleted {
            exported: true,
            raster: (0, 0),
        });
        sink.apply_bind_effects(&mt, &fx);
        assert_eq!(sink.bind_phase(), SinkPhase::Presenting);
        assert_eq!(sink.bind_placed_src(), (1920, 1080));

        let fx = sink.bind_step(BindEvent::ExportedRasterUpdated {
            raster: (3840, 2160),
        });
        sink.apply_bind_effects(&mt, &fx);
        assert_eq!(sink.bind_placed_src(), (3840, 2160));
        assert_eq!(
            SCRIPTED_PLANE_SINK.take_calls(),
            vec![
                PlaneCall::CreateWindow,
                PlaneCall::PlaceWindow {
                    sw: 1920,
                    sh: 1080,
                    dx: 0,
                    dy: 0,
                    dw: 1920,
                    dh: 1080
                },
                PlaneCall::PlaceWindow {
                    sw: 3840,
                    sh: 2160,
                    dx: 0,
                    dy: 0,
                    dw: 1920,
                    dh: 1080
                },
            ]
        );
    }

    #[test]
    fn scripted_plane_sink_vp9_hdr_configure_rewrites_only_vp9_source_info() {
        let _serial = plx_base::testlock::serial();
        SCRIPTED_PLANE_SINK.reset(plx_acb::sink::VP_ACB);
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(scripted_plane_sink);
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(13)), OpenAnswer::Started);

        let pq_hdr = ContainerHdr {
            trc: crate::vp9_hdr::TRC_PQ,
            pri: 9,
            mc: 9,
            mastering: Some(plx_playback_contract::video::Mastering {
                primaries: [
                    [(34000, 50000), (16000, 50000)],
                    [(13250, 50000), (34500, 50000)],
                    [(7500, 50000), (3000, 50000)],
                ],
                white_point: [(15635, 50000), (16450, 50000)],
                min_luminance: (100, 10_000),
                max_luminance: (10_000_000, 10_000),
                has_primaries: true,
                has_luminance: true,
            }),
            cll: Some((1000, 400)),
        };
        let raw_si = b"{\"context\":\"ctx\",\"video\":{\"hdrType\":\"none\"}}\0".to_vec();
        *sink.shared().source_info.lock().unwrap() = Some(raw_si.clone());

        // HEVC ContainerHdr must NOT rewrite Starfish sourceInfo.
        let mut hevc_cfg =
            plx_playback_contract::packet_sink_fake::sample_stream_config(sink.traits());
        hevc_cfg.video.as_mut().unwrap().codec = "hevc".into();
        hevc_cfg.video.as_mut().unwrap().color = Some(pq_hdr);
        assert_eq!(sink.configure(&mt, &hevc_cfg), Verb::Ok);
        let after_hevc = sink.shared().source_info.lock().unwrap().clone().unwrap();
        assert_eq!(after_hevc, raw_si, "HEVC must not trigger vp9_hdr rewrite");

        // VP9 ContainerHdr rewrites sourceInfo to HDR10 inside configure().
        let mut vp9_cfg = hevc_cfg;
        vp9_cfg.video.as_mut().unwrap().codec = "vp9".into();
        assert_eq!(sink.configure(&mt, &vp9_cfg), Verb::Ok);
        let after_vp9 = sink.shared().source_info.lock().unwrap().clone().unwrap();
        let after_str = std::str::from_utf8(&after_vp9[..after_vp9.len() - 1]).unwrap();
        assert!(
            after_str.contains(r#""hdrType":"HDR10""#),
            "VP9 configure must rewrite hdrType to HDR10: {after_str}"
        );
    }

    #[test]
    fn configure_timing_after_probe_join_and_abort_invariants() {
        use plx_playback_contract::packet_sink::{OpenFacts, OpenFailure, OpenFailureKind};
        use plx_playback_contract::packet_sink_fake::{FakePacketSink, FakeSinkCall};

        let mt = unsafe { MainThread::assume() };
        let open_ok = SinkEvent::Opened(Ok(OpenFacts {
            audio_pts_offset_ns: 0,
            applied_rate_permille: 1000,
        }));
        let open_err = SinkEvent::Opened(Err(OpenFailure {
            kind: OpenFailureKind::Refused,
            code: 601,
        }));

        // 1) Opened(Ok) before StreamFacts -> configures only once StreamFacts arrives; submit held
        //    until ReadyForData per stream.
        let (sink, handle) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        let cfg = plx_playback_contract::packet_sink_fake::sample_stream_config(sink.traits());
        let mut join = ConfigureJoin::new();
        assert_eq!(
            sink.open(
                &mt,
                &plx_playback_contract::packet_sink_fake::sample_session_open(),
                SinkEpoch(1)
            ),
            OpenAnswer::Started
        );
        join.arm(SinkEpoch(1), sink.traits().configure);

        join.on_sink_events(&[open_ok.clone()]);
        assert_eq!(join.maybe_configure(&sink, &mt), None);
        assert!(!join.can_submit(&sink, StreamKind::Video));
        assert!(!join.can_submit(&sink, StreamKind::Audio));

        join.on_stream_facts(cfg.clone());
        assert_eq!(join.maybe_configure(&sink, &mt), Some(Verb::Ok));
        assert!(join.configured());
        // Still held until ReadyForData arrives per stream.
        assert!(!join.can_submit(&sink, StreamKind::Video));
        assert!(!join.can_submit(&sink, StreamKind::Audio));

        join.on_sink_events(&[SinkEvent::ReadyForData {
            stream: StreamKind::Video,
        }]);
        assert!(join.can_submit(&sink, StreamKind::Video));
        assert!(!join.can_submit(&sink, StreamKind::Audio));
        join.on_sink_events(&[SinkEvent::ReadyForData {
            stream: StreamKind::Audio,
        }]);
        assert!(join.can_submit(&sink, StreamKind::Audio));
        assert!(handle
            .calls()
            .iter()
            .any(|c| matches!(c, FakeSinkCall::Configure { .. })));

        // 2) StreamFacts before Opened(Ok) -> waits for Opened(Ok).
        let (sink2, handle2) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        let mut join2 = ConfigureJoin::new();
        assert_eq!(
            sink2.open(
                &mt,
                &plx_playback_contract::packet_sink_fake::sample_session_open(),
                SinkEpoch(2)
            ),
            OpenAnswer::Started
        );
        join2.arm(SinkEpoch(2), sink2.traits().configure);
        join2.on_stream_facts(cfg.clone());
        assert_eq!(join2.maybe_configure(&sink2, &mt), None);
        join2.on_sink_events(&[open_ok.clone()]);
        assert_eq!(join2.maybe_configure(&sink2, &mt), Some(Verb::Ok));
        assert_eq!(
            handle2
                .calls()
                .iter()
                .filter(|c| matches!(c, FakeSinkCall::Configure { .. }))
                .count(),
            1
        );

        // 3) Opened(Err) before or after StreamFacts -> aborts, configure is never called.
        for err_first in [true, false] {
            let (sink3, handle3) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
            let mut join3 = ConfigureJoin::new();
            assert_eq!(
                sink3.open(
                    &mt,
                    &plx_playback_contract::packet_sink_fake::sample_session_open(),
                    SinkEpoch(3)
                ),
                OpenAnswer::Started
            );
            join3.arm(SinkEpoch(3), sink3.traits().configure);
            if err_first {
                join3.on_sink_events(&[open_err.clone()]);
                join3.on_stream_facts(cfg.clone());
            } else {
                join3.on_stream_facts(cfg.clone());
                join3.on_sink_events(&[open_err.clone()]);
            }
            assert_eq!(join3.maybe_configure(&sink3, &mt), None);
            assert!(join3.aborted().is_some());
            assert!(!join3.can_submit(&sink3, StreamKind::Video));
            assert!(!handle3
                .calls()
                .iter()
                .any(|c| matches!(c, FakeSinkCall::Configure { .. })));
        }

        // 4) [StreamFacts, Opened(Ok), Opened(Err)] queued before maybe_configure -> abort
        //    clears pending configure and never calls sink.configure().
        let (sink4, handle4) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        let mut join4 = ConfigureJoin::new();
        assert_eq!(
            sink4.open(
                &mt,
                &plx_playback_contract::packet_sink_fake::sample_session_open(),
                SinkEpoch(4)
            ),
            OpenAnswer::Started
        );
        join4.arm(SinkEpoch(4), sink4.traits().configure);
        join4.on_stream_facts(cfg);
        join4.on_sink_events(&[open_ok, open_err]);
        assert_eq!(join4.maybe_configure(&sink4, &mt), None);
        assert!(join4.aborted().is_some());
        assert!(!join4.configured());
        assert!(!handle4
            .calls()
            .iter()
            .any(|c| matches!(c, FakeSinkCall::Configure { .. })));
    }

    #[test]
    fn starfish_seek_568_modes_flush_rules_and_downgrade_are_preserved() {
        let _serial = plx_base::testlock::serial();
        struct SeekProbeSink {
            mode: AtomicI32,
            seek_rv: AtomicI32,
            seg_rv: AtomicI32,
            flushes: AtomicUsize,
            seeks: Mutex<Vec<i64>>,
            segments: AtomicUsize,
        }
        impl SeekProbeSink {
            const fn new() -> Self {
                Self {
                    mode: AtomicI32::new(plx_acb::sink::VP_EXPORTED),
                    seek_rv: AtomicI32::new(1),
                    seg_rv: AtomicI32::new(1),
                    flushes: AtomicUsize::new(0),
                    seeks: Mutex::new(Vec::new()),
                    segments: AtomicUsize::new(0),
                }
            }
            fn reset(&self, mode: c_int, seek_rv: c_int, seg_rv: c_int) {
                self.mode.store(mode, Ordering::Release);
                self.seek_rv.store(seek_rv, Ordering::Release);
                self.seg_rv.store(seg_rv, Ordering::Release);
                self.flushes.store(0, Ordering::Release);
                self.seeks.lock().unwrap().clear();
                self.segments.store(0, Ordering::Release);
            }
        }
        impl DisplaySink for SeekProbeSink {
            fn window_mode(&self) -> c_int { self.mode.load(Ordering::Acquire) }
            fn window_id(&self) -> &'static CStr { c"" }
            unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char { std::ptr::null() }
            unsafe fn place_window(&self, _mt: &MainThread, _sw: c_int, _sh: c_int, _dx: c_int, _dy: c_int, _dw: c_int, _dh: c_int) -> c_int { 1 }
            unsafe fn destroy_window(&self, _mt: &MainThread) {}
            unsafe fn plane_create(&self, _mt: &MainThread, _app_id: *const c_char, _pt: c_int) -> c_long { 1 }
            unsafe fn plane_initialized(&self, _mt: &MainThread) -> bool { true }
            #[cfg(feature = "devtriggers")]
            unsafe fn plane_probe_dass_available(&self, _mt: &MainThread) -> bool { false }
            unsafe fn plane_media_id(&self, _mt: &MainThread, _id: *const c_char) -> c_int { 1 }
            unsafe fn plane_loaded(&self, _mt: &MainThread) -> c_int { 1 }
            #[cfg(feature = "devtriggers")]
            unsafe fn plane_probe_connect_dass(&self, _mt: &MainThread) -> c_int { 0 }
            unsafe fn plane_finish(&self, _mt: &MainThread) -> PlaneFinish { PlaneFinish::REFUSED }
            unsafe fn plane_bind(&self, _mt: &MainThread, _id: *const c_char) {}
            unsafe fn plane_send_video_data(&self, _mt: &MainThread, _si: *const c_char) -> c_int { 1 }
            unsafe fn plane_send_atmos(&self, _mt: &MainThread, _id: *const c_char) -> c_int { 1 }
            unsafe fn plane_start(&self, _mt: &MainThread, _x: c_long, _y: c_long, _w: c_long, _h: c_long) {}
            unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload { PlaneUnload::NOT_REGISTERED }
            fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> { Vec::new() }
            unsafe fn plane_pause(&self, _mt: &MainThread) {}
            unsafe fn plane_resume(&self, _mt: &MainThread) {}
        }
        impl VideoSink for SeekProbeSink {
            fn lacks_video_path(&self) -> bool { false }
            unsafe fn load(&self, _payload: *const c_char, _epoch: u32) -> c_int { 1 }
            unsafe fn ready(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn is_load_completed(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn play(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn pause(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn set_volume(&self, _mt: &MainThread, _volume: c_int) -> c_int { 1 }
            unsafe fn flush(&self, _mt: &MainThread) -> c_int {
                self.flushes.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn push_eos(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn set_time_to_decode(&self, _mt: &MainThread, _position_ns: i64) -> c_int { 0 }
            unsafe fn set_content_info(&self, _mt: &MainThread, _position_ns: i64) -> c_int { 1 }
            unsafe fn send_segment(&self, _mt: &MainThread) -> c_int {
                self.segments.fetch_add(1, Ordering::Relaxed);
                self.seg_rv.load(Ordering::Acquire)
            }
            unsafe fn seek(&self, _mt: &MainThread, ms: i64) -> c_int {
                self.seeks.lock().unwrap().push(ms);
                self.seek_rv.load(Ordering::Acquire)
            }
            fn feed_abi_is_cow(&self) -> bool { false }
            unsafe fn feed(&self, _mt: &MainThread, _p: *const u8, _size: c_uint, _pts: i64, _es_data: c_int) -> c_char { b'O' as c_char }
            unsafe fn unload(&self, _owner: &ReleaseTicket) {}
            unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 { 0 }
            unsafe fn destroy(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn quarantine(&self, _mt: &MainThread) {}
        }
        static PROBE: SeekProbeSink = SeekProbeSink::new();
        fn probe_sink() -> &'static dyn VideoSink { &PROBE }

        let mt = unsafe { MainThread::assume() };
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();

        // 1) VP_EXPORTED selects NativeSeek: prepare_inplace_seek does NOT flush, accepted Seek
        //    emits SeekReady + SeekDone.
        PROBE.reset(plx_acb::sink::VP_EXPORTED, 1, 1);
        let sink = StarfishPacketSink::isolated(probe_sink);
        assert_eq!(sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(sink.current_seek_mode(), SeekMode::NativeSeek);
        assert_eq!(sink.prepare_inplace_seek(&mt), Some(SeekMode::NativeSeek));
        assert_eq!(PROBE.flushes.load(Ordering::Relaxed), 0);
        assert_eq!(sink.seek(&mt, Timestamp(9_500_000_000)), SeekAnswer::Accepted);
        assert_eq!(*PROBE.seeks.lock().unwrap(), vec![9_500]);
        let mut events = Vec::new();
        sink.drain_events(&mt, &mut events);
        assert!(matches!(
            events.as_slice(),
            [SinkEvent::SeekReady { stream: StreamKind::Video, resume_from: Timestamp(9_500_000_000) }, SinkEvent::SeekDone]
        ));

        // 2) Refused NativeSeek downgrades to Reload + latches native_seek_refused across reopen.
        PROBE.reset(plx_acb::sink::VP_EXPORTED, 0, 1);
        assert_eq!(sink.seek(&mt, Timestamp(12_000_000_000)), SeekAnswer::NeedsReopen);
        assert_eq!(sink.current_seek_mode(), SeekMode::Reload);
        assert!(sink.is_native_seek_refused());
        assert_eq!(sink.release(ReleaseTicket::issue(&mt)), ReleaseOutcome::Released);
        assert_eq!(sink.finish_release(&mt), Poll::Ready(ReleaseTail::Done));
        assert_eq!(sink.open(&mt, &session, SinkEpoch(2)), OpenAnswer::Started);
        assert_eq!(sink.current_seek_mode(), SeekMode::Reload, "native_seek_refused survives reload");

        // 3) VP_ACB selects Segment: prepare_inplace_seek flushes, sendSegment=0 downgrades to
        //    Reload and returns Refused.
        PROBE.reset(plx_acb::sink::VP_ACB, 0, 0);
        let seg_sink = StarfishPacketSink::isolated(probe_sink);
        assert_eq!(seg_sink.open(&mt, &session, SinkEpoch(3)), OpenAnswer::Started);
        assert_eq!(seg_sink.current_seek_mode(), SeekMode::Segment);
        assert_eq!(seg_sink.prepare_inplace_seek(&mt), Some(SeekMode::Segment));
        assert_eq!(PROBE.flushes.load(Ordering::Relaxed), 1);
        assert_eq!(seg_sink.seek(&mt, Timestamp(5_000_000_000)), SeekAnswer::Refused);
        assert_eq!(seg_sink.current_seek_mode(), SeekMode::Reload);
    }

    #[test]
    fn starfish_packet_sink_fences_verbs_during_release_and_supports_async_quarantine_release() {
        use std::sync::mpsc;
        let _serial = plx_base::testlock::serial();

        struct GateSink {
            retire_rv: AtomicI32,
            destroyed: AtomicUsize,
            quarantined: AtomicUsize,
            verbs: AtomicUsize,
        }
        impl GateSink {
            const fn new() -> Self {
                Self {
                    retire_rv: AtomicI32::new(1),
                    destroyed: AtomicUsize::new(0),
                    quarantined: AtomicUsize::new(0),
                    verbs: AtomicUsize::new(0),
                }
            }
            fn reset(&self, retire_rv: c_int) {
                self.retire_rv.store(retire_rv, Ordering::Release);
                self.destroyed.store(0, Ordering::Release);
                self.quarantined.store(0, Ordering::Release);
                self.verbs.store(0, Ordering::Release);
            }
        }
        impl DisplaySink for GateSink {
            fn window_mode(&self) -> c_int { plx_acb::sink::VP_ACB }
            fn window_id(&self) -> &'static CStr { c"" }
            unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char { std::ptr::null() }
            unsafe fn place_window(&self, _mt: &MainThread, _sw: c_int, _sh: c_int, _dx: c_int, _dy: c_int, _dw: c_int, _dh: c_int) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn destroy_window(&self, _mt: &MainThread) {}
            unsafe fn plane_create(&self, _mt: &MainThread, _app_id: *const c_char, _pt: c_int) -> c_long { 1 }
            unsafe fn plane_initialized(&self, _mt: &MainThread) -> bool { true }
            #[cfg(feature = "devtriggers")]
            unsafe fn plane_probe_dass_available(&self, _mt: &MainThread) -> bool { false }
            unsafe fn plane_media_id(&self, _mt: &MainThread, _id: *const c_char) -> c_int { 1 }
            unsafe fn plane_loaded(&self, _mt: &MainThread) -> c_int { 1 }
            #[cfg(feature = "devtriggers")]
            unsafe fn plane_probe_connect_dass(&self, _mt: &MainThread) -> c_int { 0 }
            unsafe fn plane_finish(&self, _mt: &MainThread) -> PlaneFinish { PlaneFinish::REFUSED }
            unsafe fn plane_bind(&self, _mt: &MainThread, _id: *const c_char) {}
            unsafe fn plane_send_video_data(&self, _mt: &MainThread, _si: *const c_char) -> c_int { 1 }
            unsafe fn plane_send_atmos(&self, _mt: &MainThread, _id: *const c_char) -> c_int { 1 }
            unsafe fn plane_start(&self, _mt: &MainThread, _x: c_long, _y: c_long, _w: c_long, _h: c_long) {}
            unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload { PlaneUnload::NOT_REGISTERED }
            fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> { Vec::new() }
            unsafe fn plane_pause(&self, _mt: &MainThread) {}
            unsafe fn plane_resume(&self, _mt: &MainThread) {}
        }
        impl VideoSink for GateSink {
            fn lacks_video_path(&self) -> bool { false }
            unsafe fn load(&self, _payload: *const c_char, _epoch: u32) -> c_int { 1 }
            unsafe fn ready(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn is_load_completed(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn play(&self, _mt: &MainThread) -> c_int { self.verbs.fetch_add(1, Ordering::Relaxed); 1 }
            unsafe fn pause(&self, _mt: &MainThread) -> c_int { self.verbs.fetch_add(1, Ordering::Relaxed); 1 }
            unsafe fn set_volume(&self, _mt: &MainThread, _volume: c_int) -> c_int { self.verbs.fetch_add(1, Ordering::Relaxed); 1 }
            unsafe fn flush(&self, _mt: &MainThread) -> c_int { self.verbs.fetch_add(1, Ordering::Relaxed); 1 }
            unsafe fn push_eos(&self, _mt: &MainThread) -> c_int { self.verbs.fetch_add(1, Ordering::Relaxed); 1 }
            unsafe fn set_time_to_decode(&self, _mt: &MainThread, _position_ns: i64) -> c_int { self.verbs.fetch_add(1, Ordering::Relaxed); 1 }
            unsafe fn set_content_info(&self, _mt: &MainThread, _position_ns: i64) -> c_int { self.verbs.fetch_add(1, Ordering::Relaxed); 1 }
            unsafe fn send_segment(&self, _mt: &MainThread) -> c_int { self.verbs.fetch_add(1, Ordering::Relaxed); 1 }
            unsafe fn seek(&self, _mt: &MainThread, _ms: i64) -> c_int { self.verbs.fetch_add(1, Ordering::Relaxed); 1 }
            fn feed_abi_is_cow(&self) -> bool { false }
            unsafe fn feed(&self, _mt: &MainThread, _p: *const u8, _size: c_uint, _pts: i64, _es_data: c_int) -> c_char {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                b'O' as c_char
            }
            unsafe fn unload(&self, _owner: &ReleaseTicket) {}
            unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int { self.retire_rv.load(Ordering::Acquire) }
            unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 { 1 }
            unsafe fn destroy(&self, _mt: &MainThread) -> c_int {
                self.destroyed.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn quarantine(&self, _mt: &MainThread) {
                self.quarantined.fetch_add(1, Ordering::Relaxed);
            }
        }
        static GATE_SINK: GateSink = GateSink::new();
        fn gate_sink() -> &'static dyn VideoSink { &GATE_SINK }
        static SHARED: Shared = Shared::new();
        static UNLOAD_RX: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
        static STEPS: Mutex<Vec<crate::native_release::ReleaseStep>> = Mutex::new(Vec::new());
        static PLANE: plx_acb::plane::PlaneOwner = plx_acb::plane::PlaneOwner::new();
        fn on_step(s: crate::native_release::ReleaseStep) { STEPS.lock().unwrap().push(s); }
        fn no_destroy() {}
        fn spawn_gated(ticket: ReleaseTicket) -> Option<std::thread::JoinHandle<()>> {
            let rx = UNLOAD_RX.lock().unwrap().take();
            plx_base::task::spawn("test-unload", move || {
                if let Some(rx) = rx {
                    let _ = rx.recv();
                }
                unsafe { gate_sink().unload(&ticket) };
            })
        }

        let mt = unsafe { MainThread::assume() };
        let hooks = crate::native_executor::ReleaseHooks {
            raw_sink: gate_sink,
            plane: &PLANE,
            on_release_step: on_step,
            on_exported_window_destroy: no_destroy,
            spawn_unload: spawn_gated,
        };

        // 1) Async drain + PLX-NATIVE-1Q fence while Releasing -> Poll::Pending -> Done.
        GATE_SINK.reset(1);
        STEPS.lock().unwrap().clear();
        SHARED.test_force_native_idle();
        let ep = SHARED.begin_native_session().expect("epoch");
        let (tx, rx) = mpsc::channel();
        *UNLOAD_RX.lock().unwrap() = Some(rx);
        let sink = StarfishPacketSink::for_engine(gate_sink, &SHARED, ep, false)
            .with_release_hooks(hooks);
        assert_eq!(sink.release(ReleaseTicket::issue(&mt)), ReleaseOutcome::Released);
        assert!(SHARED.native_releasing());
        assert_eq!(sink.pause(&mt), Verb::Refused(0));
        assert_eq!(sink.resume(&mt), Verb::Refused(0));
        assert_eq!(sink.start(&mt), Verb::Refused(0));
        assert_eq!(sink.set_volume(&mt, 10), Verb::Refused(0));
        assert_eq!(sink.set_rate(&mt, 1000), Verb::Refused(0));
        assert_eq!(sink.seek(&mt, Timestamp(1_000)), SeekAnswer::Refused);
        assert_eq!(sink.end_of_stream(&mt, StreamKind::Video), Verb::Refused(0));
        assert_eq!(sink.place(&mt, Size { w: 1920, h: 1080 }, Rect { x: 0, y: 0, w: 1920, h: 1080 }), Verb::Refused(0));
        assert_eq!(
            sink.submit(&mt, &AccessUnit {
                stream: StreamKind::Video,
                data: &[0],
                pts: Timestamp(0),
                duration: None,
                key: KeyKind::Key,
                side: AuSide::None,
            }),
            Submit::Rejected(i32::from(b'e'))
        );
        assert_eq!(GATE_SINK.verbs.load(Ordering::Relaxed), 0, "PLX-NATIVE-1Q: no verb reached sink while Releasing");
        assert_eq!(sink.finish_release(&mt), Poll::Pending);

        // Complete Unload (deliver type=23 and unblock worker thread).
        crate::sf_event::sf_on_event_into(&SHARED, ep, 23, 0, std::ptr::null(), crate::shared::EventScope::Live);
        // Simulate type=23 via native_session transition as sf_on_event does.
        SHARED.with_native_session_scoped(ep, crate::shared::NativeEventClass::UnloadCompleted, 0, |_| {});
        tx.send(()).unwrap();
        let tail = loop {
            match sink.finish_release(&mt) {
                Poll::Ready(t) => break t,
                Poll::Pending => std::thread::yield_now(),
            }
        };
        assert_eq!(tail, ReleaseTail::Done);
        assert_eq!(GATE_SINK.destroyed.load(Ordering::Relaxed), 1);
        assert_eq!(GATE_SINK.quarantined.load(Ordering::Relaxed), 0);

        // 2) Missing proof (callback_gate_retire=0) quarantines and refuses subsequent open().
        GATE_SINK.reset(0);
        SHARED.test_force_native_idle();
        let ep2 = SHARED.begin_native_session().expect("epoch2");
        let sink2 = StarfishPacketSink::for_engine(gate_sink, &SHARED, ep2, false)
            .with_release_hooks(hooks);
        assert_eq!(sink2.release(ReleaseTicket::issue(&mt)), ReleaseOutcome::Released);
        let tail2 = loop {
            match sink2.finish_release(&mt) {
                Poll::Ready(t) => break t,
                Poll::Pending => std::thread::yield_now(),
            }
        };
        assert_eq!(tail2, ReleaseTail::Quarantined);
        assert_eq!(GATE_SINK.quarantined.load(Ordering::Relaxed), 1);
        assert_eq!(
            sink2.open(&mt, &plx_playback_contract::packet_sink_fake::sample_session_open(), SinkEpoch(9)),
            OpenAnswer::Busy
        );
        SHARED.test_force_native_idle();
    }

    #[test]
    fn discontinuity_discards_queued_presentation_events_while_keeping_session_events() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        static DISC_SHARED: Shared = Shared::new();
        DISC_SHARED.test_force_native_idle();
        DISC_SHARED.reset_session();
        let ep = DISC_SHARED.begin_native_session().expect("native epoch");

        // Pre-seek callbacks queued in the mailbox before the main thread drained them.
        crate::sf_event::sf_on_event_into(
            &DISC_SHARED,
            ep,
            0,
            7_000_000_000,
            std::ptr::null(),
            crate::shared::EventScope::Live,
        );
        crate::sf_event::sf_on_event_into(
            &DISC_SHARED,
            ep,
            2,
            0,
            c"{\"loadCompleted\":true}".as_ptr(),
            crate::shared::EventScope::Live,
        );

        assert!(DISC_SHARED.begin_native_media_discontinuity(ep));
        DISC_SHARED.frames.store(0, Ordering::Relaxed);
        DISC_SHARED.playpos_ns.store(1_000_000_000, Ordering::Relaxed);
        DISC_SHARED.reported_playpos_ns.store(1_000_000_000, Ordering::Relaxed);
        DISC_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);

        let sink = StarfishPacketSink::for_shared(test_sink, &DISC_SHARED);
        drain_shared_into(&DISC_SHARED, &sink, &mt);

        assert_eq!(
            DISC_SHARED.frames.load(Ordering::Relaxed),
            0,
            "pre-seek Position must not advance post-seek frames"
        );
        assert_eq!(DISC_SHARED.pres_fed.load(Ordering::Relaxed), PRES_NONE);
        assert_eq!(DISC_SHARED.playpos_ns.load(Ordering::Relaxed), 1_000_000_000);
        assert_eq!(
            DISC_SHARED.reported_playpos_ns.load(Ordering::Relaxed),
            1_000_000_000
        );
        assert_eq!(DISC_SHARED.dg_vpres_ct.load(Ordering::Relaxed), 0);
        assert!(
            DISC_SHARED.seen_frame.load(Ordering::Relaxed),
            "FirstPicture is session-scoped and stays"
        );
        assert!(
            DISC_SHARED.load_completed.load(Ordering::Relaxed),
            "Opened(Ok) is session-scoped and stays"
        );

        assert!(DISC_SHARED.begin_native_presentation_probe(ep));
        assert!(DISC_SHARED.commit_native_presentation_probe(ep, |_| {}));
        crate::sf_event::sf_on_event_into(
            &DISC_SHARED,
            ep,
            0,
            8_000_000_000,
            std::ptr::null(),
            crate::shared::EventScope::Live,
        );
        drain_shared_into(&DISC_SHARED, &sink, &mt);
        assert_eq!(DISC_SHARED.frames.load(Ordering::Relaxed), 1);
        assert_eq!(DISC_SHARED.pres_fed.load(Ordering::Relaxed), 8_000_000_000);

        assert!(DISC_SHARED.retire_native_session(ep));
        DISC_SHARED.reset_session();
    }

    #[test]
    fn seek_resets_eos_so_second_end_of_stream_still_surfaces() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        shared::FEED_SHARED.test_force_native_idle();
        shared::FEED_SHARED.reset_session();
        let ep = shared::FEED_SHARED.begin_native_session().expect("native epoch");
        let sink = StarfishPacketSink::for_shared(test_sink, &shared::FEED_SHARED);

        // First picture + first EOS.
        crate::sf_event::sf_on_event_into(
            &shared::FEED_SHARED,
            ep,
            0,
            7_000_000_000,
            std::ptr::null(),
            crate::shared::EventScope::Live,
        );
        crate::sf_event::sf_on_event_into(
            &shared::FEED_SHARED,
            ep,
            28,
            1,
            c"true".as_ptr(),
            crate::shared::EventScope::Live,
        );
        drain_shared_into(&shared::FEED_SHARED, &sink, &mt);
        assert!(shared::FEED_SHARED.starfish_mailbox.seen_eos(SinkEpoch(ep)));
        assert!(shared::FEED_SHARED.pipeline_eos.load(Ordering::Relaxed));

        // Viewer seeks back: both `seek_requested` and `begin_native_media_discontinuity` clear EOS.
        crate::feed_pump::seek_requested(1, 1_000_000_000, 1_000_000_000);
        assert!(!shared::FEED_SHARED.pipeline_eos.load(Ordering::Relaxed));
        assert!(!shared::FEED_SHARED.starfish_mailbox.seen_eos(SinkEpoch(ep)));
        assert!(shared::FEED_SHARED.begin_native_media_discontinuity(ep));

        // Reaching EOS again emits `SinkEvent::Eos` and sets `pipeline_eos = true` on drain.
        crate::sf_event::sf_on_event_into(
            &shared::FEED_SHARED,
            ep,
            28,
            1,
            c"true".as_ptr(),
            crate::shared::EventScope::Live,
        );
        let mut drained = Vec::new();
        StarfishPacketSink::for_shared(test_sink, &shared::FEED_SHARED).drain_events(&mt, &mut drained);
        assert!(
            drained.contains(&SinkEvent::Eos),
            "second EOS after seek must emit SinkEvent::Eos, got {drained:?}"
        );
        apply_events_to_shared(&shared::FEED_SHARED, &drained);
        assert!(shared::FEED_SHARED.pipeline_eos.load(Ordering::Relaxed));

        assert!(shared::FEED_SHARED.retire_native_session(ep));
        shared::FEED_SHARED.reset_session();
    }

    #[test]
    fn queued_displayed_callback_drained_after_play_baseline_does_not_confirm_landing() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        static DISPLAYED_SHARED: Shared = Shared::new();
        DISPLAYED_SHARED.test_force_native_idle();
        DISPLAYED_SHARED.reset_session();
        let ep = DISPLAYED_SHARED.begin_native_session().expect("native epoch");
        let displayed_ty =
            crate::sf_event::displayed_counter_type(plx_os::tv::device::info().major);

        // Pre-Play positive Displayed arrives before SegmentPlay snapshots its baseline, still
        // sitting queued in the mailbox (not yet drained onto Shared).
        crate::sf_event::sf_on_event_into(
            &DISPLAYED_SHARED,
            ep,
            displayed_ty,
            24,
            std::ptr::null(),
            crate::shared::EventScope::Live,
        );
        let baseline = DISPLAYED_SHARED.starfish_mailbox.displayed_sequence();

        // Draining the already-queued event advances Shared::sink_displayed_sequence, but must NOT
        // advance the receipt-time baseline.
        let sink = StarfishPacketSink::for_shared(test_sink, &DISPLAYED_SHARED);
        drain_shared_into(&DISPLAYED_SHARED, &sink, &mt);
        assert_eq!(
            DISPLAYED_SHARED.starfish_mailbox.displayed_sequence(),
            baseline,
            "draining a pre-baseline Presented event must not advance displayed_sequence"
        );

        // A genuinely new post-Play Presented event DOES advance displayed_sequence.
        crate::sf_event::sf_on_event_into(
            &DISPLAYED_SHARED,
            ep,
            displayed_ty,
            25,
            std::ptr::null(),
            crate::shared::EventScope::Live,
        );
        assert_ne!(DISPLAYED_SHARED.starfish_mailbox.displayed_sequence(), baseline);

        assert!(DISPLAYED_SHARED.retire_native_session(ep));
        DISPLAYED_SHARED.reset_session();
    }

    #[test]
    fn queued_pre_bind_callbacks_drained_after_bind_do_not_satisfy_panel_picture_gates() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        static BIND_SHARED: Shared = Shared::new();
        BIND_SHARED.test_force_native_idle();
        BIND_SHARED.reset_session();
        let ep = BIND_SHARED.begin_native_session().expect("native epoch");
        let displayed_ty =
            crate::sf_event::displayed_counter_type(plx_os::tv::device::info().major);

        // Pre-bind callbacks arrive in the mailbox before `forget_displayed_before_bind()`,
        // before the main thread drains them.
        crate::sf_event::sf_on_event_into(
            &BIND_SHARED,
            ep,
            0,
            5_000_000_000,
            std::ptr::null(),
            crate::shared::EventScope::Live,
        );
        crate::sf_event::sf_on_event_into(
            &BIND_SHARED,
            ep,
            displayed_ty,
            24,
            std::ptr::null(),
            crate::shared::EventScope::Live,
        );

        let bound_at = BIND_SHARED.frames.load(Ordering::Relaxed);
        BIND_SHARED.forget_displayed_before_bind();
        assert!(!BIND_SHARED.starfish_mailbox.post_bind_position_ok());
        assert!(!BIND_SHARED.displayed_after_bind());

        // Draining queued pre-bind events advances `frames` past `bound_at` and flips
        // `sink_displayed_live`, yet the bind fence keeps both post-bind gates false.
        let sink = StarfishPacketSink::for_shared(test_sink, &BIND_SHARED);
        drain_shared_into(&BIND_SHARED, &sink, &mt);
        assert_ne!(BIND_SHARED.frames.load(Ordering::Relaxed), bound_at);
        assert!(!BIND_SHARED.starfish_mailbox.post_bind_position_ok());
        assert!(!BIND_SHARED.displayed_after_bind());
        assert!(!crate::feed_pump::picture_on_panel(
            &BIND_SHARED,
            true,
            SinkPhase::Presenting,
            Some(bound_at),
        ));

        // Genuine post-bind Position and Displayed callbacks clear both gates once drained.
        crate::sf_event::sf_on_event_into(
            &BIND_SHARED,
            ep,
            0,
            5_200_000_000,
            std::ptr::null(),
            crate::shared::EventScope::Live,
        );
        crate::sf_event::sf_on_event_into(
            &BIND_SHARED,
            ep,
            displayed_ty,
            25,
            std::ptr::null(),
            crate::shared::EventScope::Live,
        );
        drain_shared_into(&BIND_SHARED, &sink, &mt);
        assert!(BIND_SHARED.starfish_mailbox.post_bind_position_ok());
        assert!(BIND_SHARED.displayed_after_bind());
        assert!(crate::feed_pump::picture_on_panel(
            &BIND_SHARED,
            true,
            SinkPhase::Presenting,
            Some(bound_at),
        ));

        assert!(BIND_SHARED.retire_native_session(ep));
        BIND_SHARED.reset_session();
    }
}

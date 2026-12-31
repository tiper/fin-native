//! Starfish [`PacketSink`] adapter over [`StarfishSeam`] (`DisplayMode::Acb` for webOS < 5,
//! `DisplayMode::Exported` for webOS 5+).

#![deny(clippy::wildcard_enum_match_arm)]

pub mod bind_machine;
mod fel;

use std::ffi::CString;
use std::ops::Deref;
use std::os::raw::{c_char, c_int};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::thread::JoinHandle;
use std::time::Instant;

use plx_acb::plane::{BindPolicy, BindVerdict, PlaneHandle, PlaneOwner};
use plx_acb::sink::{VP_ACB, VP_EXPORTED, VP_NONE};
use plx_base::eventlog::log;
use plx_base::task::MainThread;
use plx_media_codecs::iec61937::SILENT_EAC3;
use plx_playback_contract::feed::DisplayFacts;
use plx_playback_contract::packet_sink::{
    AccessUnit, BitstreamFormat, BitstreamPrefs, ClockKind, ClockSample, ConfigureTiming,
    DisplayKind, OpenAnswer, OpenFacts, PacketSink, PictureSignal, PrerollStyle, RateSupport,
    Rect, ReleaseOutcome, ReleaseStyle, ReleaseTail, ReleaseTicket, SeekAnswer, SeekPrepare,
    SeekResume, SeekStyle, SessionOpen, SinkEpoch, SinkEvent, SinkPhase, SinkTraits, Size,
    StreamConfig, StreamKind, Submit, Timestamp, TrackSwitch, Verb,
};
use plx_playback_contract::video::ContainerHdr;
use plx_playback_contract::ReleaseStatus;

use self::bind_machine::{BindEffect, BindEvent, StarfishAcbBindMachine};
use crate::era_callbacks;
use crate::native_load;
use crate::native_release::{self, ReleaseStep};
use crate::payload::{build_open_payload_for_mode, OpenPayload, OpenRefusalKind};
use crate::pcm_lead::{pcm_lead_plan, PcmLead};
use crate::receiver_carrier::{self, SessionCarrier};
use crate::seam::{RefusingStarfish, StarfishSeam, NO_STARFISH};
use crate::seek::{
    self, seek_mode, seek_mode_from_u8, seek_mode_to_u8, select_seek_mode_for_sink, SeekMode,
};
use crate::sf_event;
use crate::sink_fence::SinkFence;
use crate::vp9_hdr;
use plx_play_feed::shared::{apply_events_to_shared, drain_raw_for_epoch, Shared, FEED_SHARED};

/// Pipeline default volume (`0..=100`).
pub const PIPELINE_DEFAULT_VOLUME: i32 = 100;

/// Starfish capabilities (`AtOpen`, `Pushed` 5 Hz clock, `Event` first picture, `InPlace` seek,
/// `Blocking` release).
pub const STARFISH_TRAITS: SinkTraits = SinkTraits {
    bitstream: BitstreamPrefs {
        h264: BitstreamFormat::AnnexB {
            in_band_params: true,
        },
        hevc: BitstreamFormat::AnnexB {
            in_band_params: true,
        },
        av1: BitstreamFormat::LengthPrefixed {
            needs_codec_data: false,
        },
        aac_adts: true,
    },
    clock: ClockKind::Pushed { nominal_hz: 5 },
    first_picture: PictureSignal::Event,
    presented_counter: true,
    seek: SeekStyle::InPlace {
        resume: SeekResume::SameTarget,
    },
    preroll: PrerollStyle::PlayAtOpenUnlessPriming,
    configure: ConfigureTiming::AtOpen,
    release: ReleaseStyle::Blocking { off_frame: true },
    display: DisplayKind::HardwarePlane {
        hole: false,
        straight_alpha: true,
    },
    rate: RateSupport::AtOpen {
        min_permille: 500,
        max_permille: 2000,
    },
    audio_pts_offset: true,
    track_switch: TrackSwitch::Reopen,
    pcm_s16le_only: false,
};

/// Variant of [`STARFISH_TRAITS`] advertised when off-frame release hooks are installed.
pub const STARFISH_ASYNC_RELEASE_TRAITS: SinkTraits = SinkTraits {
    release: ReleaseStyle::Async,
    ..STARFISH_TRAITS
};

/// Configured once at boot from the television's video-plane era (`VP_NONE`, `VP_ACB`, or
/// `VP_EXPORTED`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayMode {
    None = 0,
    Acb = 1,
    Exported = 2,
}

impl DisplayMode {
    pub fn from_window_mode(window_mode: c_int) -> Self {
        match window_mode {
            VP_EXPORTED => Self::Exported,
            VP_ACB => Self::Acb,
            _ => Self::None,
        }
    }

    pub(crate) fn window_mode(self) -> c_int {
        match self {
            Self::None => VP_NONE,
            Self::Acb => VP_ACB,
            Self::Exported => VP_EXPORTED,
        }
    }

    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Acb,
            2 => Self::Exported,
            _ => Self::None,
        }
    }
}

fn spawn_media_load_worker(job: Box<dyn FnOnce() + Send>) -> Option<JoinHandle<()>> {
    plx_base::task::spawn("media", job)
}

/// Optional worker/window hooks injected by the platform composition (`platform-webos`).
#[derive(Clone, Copy)]
pub struct OpenHooks {
    pub spawn_load: bool,
    pub on_exported_window_create: fn(),
}

impl OpenHooks {
    pub const INERT: Self = Self {
        spawn_load: false,
        on_exported_window_create: noop_hook,
    };
}

/// Release/plane/window hooks injected by the platform composition (`platform-webos`) or tests.
#[derive(Clone, Copy)]
pub struct ReleaseHooks {
    pub raw_sink: fn() -> &'static dyn StarfishSeam,
    pub plane: &'static PlaneOwner,
    pub on_release_step: fn(ReleaseStep),
    pub on_exported_window_destroy: fn(),
    pub spawn_unload: fn(ReleaseTicket) -> Option<JoinHandle<()>>,
}

fn noop_hook() {}

#[cfg(any(test, feature = "test-support"))]
impl ReleaseHooks {
    pub fn over(raw_sink: fn() -> &'static dyn StarfishSeam, plane: &'static PlaneOwner) -> Self {
        Self {
            raw_sink,
            plane,
            on_release_step: |_| {},
            on_exported_window_destroy: noop_hook,
            spawn_unload: |_| None,
        }
    }
}

struct SinkReleasePort<'a>(&'a ReleaseHooks);

impl native_release::NativeReleasePort for SinkReleasePort<'_> {
    fn callback_gate_retire(&self, mt: &MainThread) -> bool {
        unsafe { (self.0.raw_sink)().callback_gate_retire(mt) != 0 }
    }

    fn callback_intercepts(&self, mt: &MainThread) -> u32 {
        unsafe { (self.0.raw_sink)().callback_intercepts(mt) }
    }

    fn plane_unload(&self, mt: &MainThread) {
        let _ = self.0.plane.unload((self.0.raw_sink)(), mt);
    }

    fn destroy(&self, mt: &MainThread) -> bool {
        unsafe { (self.0.raw_sink)().destroy(mt) != 0 }
    }

    fn quarantine(&self, mt: &MainThread) {
        unsafe { (self.0.raw_sink)().quarantine(mt) }
    }
}

pub use plx_play_feed::native_executor::TeardownSpans;

pub(crate) fn finish_unloaded_object_with(
    mt: &MainThread,
    epoch: u32,
    sp: &mut TeardownSpans,
    shared: &Shared,
    hooks: &ReleaseHooks,
) -> ReleaseStatus {
    let mut status = ReleaseStatus::Quarantined;
    native_release::finish_unloaded_object(
        &SinkReleasePort(hooks),
        shared,
        mt,
        epoch,
        || hooks.plane.handle(),
        |label| sp.mark(label),
        |step| {
            if step == ReleaseStep::NativeDestroyed {
                status = ReleaseStatus::Released;
            }
            (hooks.on_release_step)(step);
        },
    );
    status
}

pub(crate) fn destroy_native_window_with(
    mt: &MainThread,
    sp: &mut TeardownSpans,
    hooks: &ReleaseHooks,
) {
    unsafe { (hooks.raw_sink)().destroy_window(mt) };
    sp.mark("destroy_window");
    if (hooks.raw_sink)().window_mode() == VP_EXPORTED {
        (hooks.on_exported_window_destroy)();
    }
}

pub fn release_native_object_timed(
    mt: &MainThread,
    epoch: u32,
    sp: &mut TeardownSpans,
    shared: &Shared,
    hooks: &ReleaseHooks,
) -> ReleaseStatus {
    let status = if unsafe { (hooks.raw_sink)().ready(mt) } != 0 {
        sp.mark("pre_unload");
        unsafe { (hooks.raw_sink)().unload(&ReleaseTicket::issue(mt)) };
        sp.mark("sf_unload");
        finish_unloaded_object_with(mt, epoch, sp, shared, hooks)
    } else {
        let no_object = (hooks.raw_sink)().no_object_proof(mt);
        let retired = shared.retire_native_session(epoch);
        if !retired {
            log(&format!(
                "native lifecycle: no dispatchable object and epoch={epoch} was already retired",
            ));
        }
        if retired && no_object {
            ReleaseStatus::Released
        } else {
            ReleaseStatus::Quarantined
        }
    };
    destroy_native_window_with(mt, sp, hooks);
    status
}

pub(crate) fn finish_unspawned_release(
    mt: &MainThread,
    epoch: u32,
    shared: &Shared,
    hooks: &ReleaseHooks,
) -> ReleaseStatus {
    let mut sp = TeardownSpans::new();
    log("native lifecycle: no thread for the off-frame Unload; unloading on the main thread");
    unsafe { (hooks.raw_sink)().unload(&ReleaseTicket::issue(mt)) };
    sp.mark("sf_unload");
    let status = finish_unloaded_object_with(mt, epoch, &mut sp, shared, hooks);
    destroy_native_window_with(mt, &mut sp, hooks);
    status
}

pub(crate) fn run_release_tail_epoch(
    mt: &MainThread,
    epoch: u32,
    handed_off_at: Instant,
    shared: &Shared,
    hooks: &ReleaseHooks,
) -> ReleaseStatus {
    let mut sp = TeardownSpans::new();
    sp.mark("join");
    let status = finish_unloaded_object_with(mt, epoch, &mut sp, shared, hooks);
    destroy_native_window_with(mt, &mut sp, hooks);
    sp.emit("release");
    log(&format!(
        "native lifecycle: off-frame Unload epoch={} released {} ms after the stop",
        epoch,
        handed_off_at.elapsed().as_millis(),
    ));
    status
}

/// Project a [`StarfishSeam`]'s display-path facts into [`DisplayFacts`].
pub fn display_facts_of(sink: &dyn StarfishSeam) -> DisplayFacts {
    display_facts_for_mode(sink, DisplayMode::from_window_mode(sink.window_mode()))
}

/// Project a [`StarfishSeam`]'s display-path facts for an explicit [`DisplayMode`].
pub fn display_facts_for_mode(sink: &dyn StarfishSeam, mode: DisplayMode) -> DisplayFacts {
    let lacks_video_path = sink.lacks_video_path();
    let window_id_present = !sink.window_id().to_bytes().is_empty();
    match mode {
        DisplayMode::Exported => DisplayFacts {
            lacks_video_path,
            mode_tag: "exported",
            diag_label: "exported window (webOS 5+)",
            window_id_present,
        },
        DisplayMode::Acb => DisplayFacts {
            lacks_video_path,
            mode_tag: "acb",
            diag_label: "ACB (webOS 4)",
            window_id_present,
        },
        DisplayMode::None => DisplayFacts {
            lacks_video_path,
            ..DisplayFacts::NONE
        },
    }
}

pub fn mute_for_preroll_on(sink: &dyn StarfishSeam, mt: &MainThread) {
    unsafe { sink.set_volume(mt, 0) };
    log(&format!(
        "preroll: volume set 0 (pipeline default {PIPELINE_DEFAULT_VOLUME} is restored later; no readback)"
    ));
}

pub fn acb_mirror_playstate_on(
    sink: &dyn StarfishSeam,
    plane: &PlaneOwner,
    mt: &MainThread,
    stage: SinkPhase,
    playing: bool,
) {
    if !plane.handle() || stage < SinkPhase::Presenting {
        return;
    }
    unsafe {
        if playing {
            sink.plane_resume(mt);
        } else {
            sink.plane_pause(mt);
        }
    }
}

fn acb_bind_frames_needed(preroll_open: bool) -> i32 {
    if preroll_open {
        1
    } else {
        2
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

struct PendingSinkRelease {
    epoch: u32,
    unload_th: Option<JoinHandle<()>>,
    joined_async: bool,
    handed_off_at: Instant,
}

struct LoadWorker {
    thread: JoinHandle<()>,
    // Only the explicit pre-Load return can prove no native object was created.
    // A panic, failed Load or absent probe leaves normal quarantine rules intact.
    cancelled_before_load: Option<Arc<AtomicBool>>,
}

struct AbandonedOpen {
    epoch: u32,
    worker: LoadWorker,
    _payload: Option<Arc<CString>>,
    abandoned_at: Instant,
}

/// [`PacketSink`] adapter over a [`StarfishSeam`] provider and a [`Shared`] mailbox.
pub struct StarfishPacketSink {
    sink: fn() -> &'static dyn StarfishSeam,
    fence: SinkFence,
    display_mode: AtomicU8,
    shared: SharedBinding,
    carrier: &'static SessionCarrier,
    open_hooks: OpenHooks,
    spawn_load_fn: Mutex<fn(Box<dyn FnOnce() + Send>) -> Option<JoinHandle<()>>>,
    release_hooks: Mutex<Option<ReleaseHooks>>,
    has_release_hooks: AtomicBool,
    sync_only_release: AtomicBool,
    release_job: Mutex<Option<PendingSinkRelease>>,
    load_th: Mutex<Option<LoadWorker>>,
    abandoned_open: Mutex<Option<AbandonedOpen>>,
    epoch: AtomicU32,
    hbr_carrier: AtomicBool,
    immersive: AtomicBool,
    is_vp9: AtomicBool,
    allow_vp9_hdr: AtomicBool,
    seek_preroll_open: AtomicBool,
    preroll_muted: AtomicBool,
    seek_mode: AtomicU8,
    native_seek_refused: AtomicBool,
    seen_playback_gen: AtomicU32,
    presentation_rearm_pending: AtomicBool,
    phase: Mutex<SinkPhase>,
    bind: Mutex<StarfishAcbBindMachine>,
    era_watch: Mutex<era_callbacks::Watch>,
    reserve_fel: fn() -> bool,
    open_payload: Arc<Mutex<Option<OpenPayload>>>,
    open_refusal: Mutex<Option<OpenRefusalKind>>,
    vp9_hdr: Mutex<Option<ContainerHdr>>,
    vp9_hdr_rewritten: AtomicBool,
}

impl StarfishPacketSink {
    /// Production television constructor configured once at boot with `DisplayMode` (`Acb` vs
    /// `Exported`), `OpenHooks`, and `ReleaseHooks`.
    pub fn for_tv(
        sink: fn() -> &'static dyn StarfishSeam,
        refusing: &'static RefusingStarfish,
        shared: &'static Shared,
        open_hooks: OpenHooks,
        release_hooks: ReleaseHooks,
    ) -> Self {
        let mode = DisplayMode::from_window_mode(sink().window_mode());
        let is_feed = std::ptr::eq(shared, &FEED_SHARED);
        let init_seek_mode = if is_feed { seek_mode() } else { SeekMode::Segment };
        let init_seek_refused = is_feed && seek::native_seek_refused();
        Self {
            sink,
            fence: SinkFence::for_shared(sink, refusing, shared),
            display_mode: AtomicU8::new(mode as u8),
            shared: SharedBinding::Static(shared),
            carrier: receiver_carrier::active_carrier(),
            open_hooks,
            spawn_load_fn: Mutex::new(spawn_media_load_worker),
            release_hooks: Mutex::new(Some(release_hooks)),
            has_release_hooks: AtomicBool::new(true),
            sync_only_release: AtomicBool::new(false),
            release_job: Mutex::new(None),
            load_th: Mutex::new(None),
            abandoned_open: Mutex::new(None),
            epoch: AtomicU32::new(0),
            hbr_carrier: AtomicBool::new(false),
            immersive: AtomicBool::new(false),
            is_vp9: AtomicBool::new(false),
            allow_vp9_hdr: AtomicBool::new(!plx_base::devtrig::flag("novp9hdr")),
            seek_preroll_open: AtomicBool::new(false),
            preroll_muted: AtomicBool::new(false),
            seek_mode: AtomicU8::new(seek_mode_to_u8(init_seek_mode)),
            native_seek_refused: AtomicBool::new(init_seek_refused),
            seen_playback_gen: AtomicU32::new(shared.playback_generation.load(Ordering::Acquire)),
            presentation_rearm_pending: AtomicBool::new(false),
            phase: Mutex::new(SinkPhase::Idle),
            bind: Mutex::new(StarfishAcbBindMachine::new()),
            era_watch: Mutex::new(era_callbacks::Watch::new()),
            reserve_fel: fel::reserve,
            open_payload: Arc::new(Mutex::new(None)),
            open_refusal: Mutex::new(None),
            vp9_hdr: Mutex::new(None),
            vp9_hdr_rewritten: AtomicBool::new(false),
        }
    }

    pub fn for_engine(
        sink: fn() -> &'static dyn StarfishSeam,
        shared: &'static Shared,
        epoch: u32,
        hbr_carrier: bool,
    ) -> Self {
        let mode = DisplayMode::from_window_mode(sink().window_mode());
        let is_feed = std::ptr::eq(shared, &FEED_SHARED);
        let init_seek_mode = if is_feed { seek_mode() } else { SeekMode::Segment };
        let init_seek_refused = is_feed && seek::native_seek_refused();
        Self {
            sink,
            fence: SinkFence::for_shared(sink, &NO_STARFISH, shared),
            display_mode: AtomicU8::new(mode as u8),
            shared: SharedBinding::Static(shared),
            carrier: receiver_carrier::active_carrier(),
            open_hooks: OpenHooks::INERT,
            spawn_load_fn: Mutex::new(spawn_media_load_worker),
            release_hooks: Mutex::new(None),
            has_release_hooks: AtomicBool::new(false),
            sync_only_release: AtomicBool::new(false),
            release_job: Mutex::new(None),
            load_th: Mutex::new(None),
            abandoned_open: Mutex::new(None),
            epoch: AtomicU32::new(epoch),
            hbr_carrier: AtomicBool::new(hbr_carrier),
            immersive: AtomicBool::new(false),
            is_vp9: AtomicBool::new(false),
            allow_vp9_hdr: AtomicBool::new(true),
            seek_preroll_open: AtomicBool::new(false),
            preroll_muted: AtomicBool::new(false),
            seek_mode: AtomicU8::new(seek_mode_to_u8(init_seek_mode)),
            native_seek_refused: AtomicBool::new(init_seek_refused),
            seen_playback_gen: AtomicU32::new(shared.playback_generation.load(Ordering::Acquire)),
            presentation_rearm_pending: AtomicBool::new(false),
            phase: Mutex::new(SinkPhase::Presenting),
            bind: Mutex::new(StarfishAcbBindMachine::new()),
            era_watch: Mutex::new(era_callbacks::Watch::new()),
            reserve_fel: fel::reserve,
            open_payload: Arc::new(Mutex::new(None)),
            open_refusal: Mutex::new(None),
            vp9_hdr: Mutex::new(None),
            vp9_hdr_rewritten: AtomicBool::new(false),
        }
    }

    pub fn for_shared(sink: fn() -> &'static dyn StarfishSeam, shared: &'static Shared) -> Self {
        let epoch = shared.sink_mailbox.current_epoch().map_or(0, |e| e.0);
        let s = Self::for_engine(sink, shared, epoch, false);
        *s.phase.lock().unwrap_or_else(|e| e.into_inner()) = SinkPhase::Presenting;
        s
    }

    pub fn isolated(sink: fn() -> &'static dyn StarfishSeam) -> Self {
        let mode = DisplayMode::from_window_mode(sink().window_mode());
        Self {
            sink,
            fence: SinkFence::new_open(sink),
            display_mode: AtomicU8::new(mode as u8),
            shared: SharedBinding::Owned(Box::new(Shared::new())),
            carrier: receiver_carrier::active_carrier(),
            open_hooks: OpenHooks::INERT,
            spawn_load_fn: Mutex::new(spawn_media_load_worker),
            release_hooks: Mutex::new(None),
            has_release_hooks: AtomicBool::new(false),
            sync_only_release: AtomicBool::new(false),
            release_job: Mutex::new(None),
            load_th: Mutex::new(None),
            abandoned_open: Mutex::new(None),
            epoch: AtomicU32::new(0),
            hbr_carrier: AtomicBool::new(false),
            immersive: AtomicBool::new(false),
            is_vp9: AtomicBool::new(false),
            allow_vp9_hdr: AtomicBool::new(true),
            seek_preroll_open: AtomicBool::new(false),
            preroll_muted: AtomicBool::new(false),
            seek_mode: AtomicU8::new(seek_mode_to_u8(SeekMode::Segment)),
            native_seek_refused: AtomicBool::new(false),
            seen_playback_gen: AtomicU32::new(0),
            presentation_rearm_pending: AtomicBool::new(false),
            phase: Mutex::new(SinkPhase::Idle),
            bind: Mutex::new(StarfishAcbBindMachine::new()),
            era_watch: Mutex::new(era_callbacks::Watch::new()),
            reserve_fel: fel::reserve,
            open_payload: Arc::new(Mutex::new(None)),
            open_refusal: Mutex::new(None),
            vp9_hdr: Mutex::new(None),
            vp9_hdr_rewritten: AtomicBool::new(false),
        }
    }

    pub fn with_display_mode(self, mode: DisplayMode) -> Self {
        self.display_mode.store(mode as u8, Ordering::Release);
        self
    }

    pub fn display_mode(&self) -> DisplayMode {
        DisplayMode::from_u8(self.display_mode.load(Ordering::Acquire))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_display_mode_for_test(&self, mode: DisplayMode) {
        self.display_mode.store(mode as u8, Ordering::Release);
    }

    pub fn with_open_hooks(mut self, hooks: OpenHooks) -> Self {
        self.open_hooks = hooks;
        self
    }

    pub fn with_exported_window_hook(mut self, hook: fn()) -> Self {
        self.open_hooks.on_exported_window_create = hook;
        self
    }

    pub fn with_release_hooks(self, hooks: ReleaseHooks) -> Self {
        self.set_release_hooks(hooks);
        self
    }

    pub fn set_release_hooks(&self, hooks: ReleaseHooks) {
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

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_open_worker_for_test(&self, th: std::thread::JoinHandle<()>) {
        *self.load_th.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(LoadWorker { thread: th, cancelled_before_load: None });
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn peek_open_payload_str(&self) -> Option<String> {
        self.open_payload
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|p| p.payload_c.to_string_lossy().into_owned())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_unload_spawner_for_test(
        &self,
        spawner: fn(ReleaseTicket) -> Option<JoinHandle<()>>,
    ) {
        if let Some(hooks) = self.release_hooks.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            hooks.spawn_unload = spawner;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_load_spawner_for_test(
        &self,
        spawner: fn(Box<dyn FnOnce() + Send>) -> Option<JoinHandle<()>>,
    ) {
        *self.spawn_load_fn.lock().unwrap_or_else(|e| e.into_inner()) = spawner;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_phase_for_test(&self, phase: SinkPhase) {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = phase;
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

    fn is_feed_shared(&self) -> bool {
        matches!(self.shared, SharedBinding::Static(s) if std::ptr::eq(s, &FEED_SHARED))
    }

    fn fenced_sink(&self) -> &'static dyn StarfishSeam {
        if self.is_fenced() {
            self.fence.fence_seam()
        } else {
            self.fence.current()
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
        if self.is_feed_shared() {
            seek_mode()
        } else {
            seek_mode_from_u8(self.seek_mode.load(Ordering::Acquire))
        }
    }

    fn update_seek_mode(&self, mode: SeekMode) {
        self.seek_mode
            .store(seek_mode_to_u8(mode), Ordering::Release);
        if self.is_feed_shared() {
            seek::set_seek_mode(mode);
        }
    }

    pub fn is_native_seek_refused(&self) -> bool {
        if self.is_feed_shared() {
            seek::native_seek_refused()
        } else {
            self.native_seek_refused.load(Ordering::Acquire)
        }
    }

    pub fn mark_native_seek_refused(&self, refused: bool) {
        self.native_seek_refused.store(refused, Ordering::Release);
        if self.is_feed_shared() {
            seek::set_native_seek_refused(refused);
        }
    }

    pub fn select_seek_mode_for_open(&self, hbr_carrier: bool) -> SeekMode {
        let seam = (self.sink)();
        let mode = select_seek_mode_for_sink(
            seam,
            self.display_mode().window_mode(),
            hbr_carrier,
            self.is_native_seek_refused(),
        );
        self.update_seek_mode(mode);
        mode
    }

    pub fn prepare_inplace_seek(&self, mt: &MainThread) -> Option<SeekMode> {
        if self.is_fenced() {
            return None;
        }
        let mode = self.current_seek_mode();
        if mode != SeekMode::NativeSeek {
            unsafe { self.fenced_sink().flush(mt) };
        }
        Some(mode)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn take_open_payload(&self) -> Option<OpenPayload> {
        self.open_payload.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn take_open_refusal(&self) -> Option<OpenRefusalKind> {
        self.open_refusal.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn bind_phase(&self) -> SinkPhase {
        self.bind.lock().unwrap_or_else(|e| e.into_inner()).phase()
    }

    pub fn bind_is_opening(&self) -> bool {
        self.bind.lock().unwrap_or_else(|e| e.into_inner()).is_opening()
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
        if !matches!(
            *phase,
            SinkPhase::Idle | SinkPhase::Releasing | SinkPhase::Quarantined
        ) {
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
                    unsafe { self.fenced_sink().plane_start(mt, 0, 0, 1920, 1080) };
                }
                BindEffect::ForgetDisplayedBeforeBind => {
                    self.shared.forget_displayed_before_bind();
                }
                BindEffect::PauseAcb => {
                    unsafe { self.fenced_sink().plane_pause(mt) };
                    log("setMediaVideoData sent under a paused pipeline → ACB PAUSED");
                }
            }
        }
    }

    pub fn send_vp9_source_info(&self, mt: &MainThread, mut bytes: Vec<u8>, is_vp9: bool) -> c_int {
        let vp9_hdr = *self.vp9_hdr.lock().unwrap_or_else(|e| e.into_inner());
        let hdr = vp9_hdr.or_else(|| {
            if is_vp9 {
                *self.shared.container_hdr.lock().unwrap_or_else(|e| e.into_inner())
            } else {
                None
            }
        });
        let mut rewrote = None;
        if let Some(h) = hdr {
            if self.allow_vp9_hdr.load(Ordering::Acquire)
                && !self.vp9_hdr_rewritten.load(Ordering::Acquire)
            {
                if let Some(rewritten) = vp9_hdr::rewrite_source_info(&bytes, &h) {
                    bytes = rewritten;
                    rewrote = Some(h);
                }
            }
        }
        let rc = unsafe {
            self.fenced_sink()
                .plane_send_video_data(mt, bytes.as_ptr() as *const c_char)
        };
        if rc >= 0 {
            if let Some(h) = rewrote {
                log(&vp9_hdr::log_line(&h));
                self.vp9_hdr_rewritten.store(true, Ordering::Release);
            }
        }
        rc
    }

    pub fn post_event(&self, epoch: SinkEpoch, event: SinkEvent) -> bool {
        self.shared.sink_mailbox.post(epoch, event)
    }

    pub fn shared(&self) -> &Shared {
        &self.shared
    }

    pub fn active_epoch(&self) -> Option<SinkEpoch> {
        let ep = self.epoch.load(Ordering::Acquire);
        (ep != 0).then_some(SinkEpoch(ep))
    }

    fn plane_handle(&self) -> bool {
        self.release_hooks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|h| h.plane.handle())
    }

    fn plane_any_handle(&self) -> bool {
        self.release_hooks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|h| h.plane.any_handle())
    }

    fn static_shared_ptr(&self) -> Option<&'static Shared> {
        match self.shared {
            SharedBinding::Static(s) => Some(s),
            SharedBinding::Owned(_) => None,
        }
    }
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
        if self.reap_abandoned_open(mt).is_none() && self.has_abandoned_open() {
            log("start_bufferfeed: an abandoned Load has not returned yet (refusing native start)");
            return OpenAnswer::Busy;
        }
        if self.release_pending() && self.release_worker_finished() {
            let _ = self.finish_release(mt);
        }
        {
            let mut slot = self.load_th.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = slot.as_ref() {
                if !prev.thread.is_finished() {
                    log("start_bufferfeed: previous Load worker is still running (refusing open)");
                    return OpenAnswer::Busy;
                }
                let finished = slot.take().expect("checked above");
                drop(slot);
                plx_base::task::join("media", finished.thread);
            }
        }
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if self.shared.native_releasing()
            || matches!(*phase, SinkPhase::Releasing | SinkPhase::Quarantined)
        {
            return OpenAnswer::Busy;
        }
        let display_mode = self.display_mode();
        // Window creation stays on the frame. The Load worker supplies the DV
        // node only after it knows whether the paired parser is usable.
        let mut template;
        let candidate = fel::candidate(session)
            .filter(|_| self.open_hooks.spawn_load && self.static_shared_ptr().is_some());
        let payload_session = if candidate.is_some() {
            template = session.clone();
            template.video.as_mut().expect("FEL video").dovi = None;
            &template
        } else {
            session
        };
        let built = match build_open_payload_for_mode(
            mt,
            (self.sink)(),
            payload_session,
            display_mode == DisplayMode::Exported,
            self.open_hooks.on_exported_window_create,
        ) {
            Ok(built) => built,
            Err(why) => {
                *self.open_refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
                *self.open_payload.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return OpenAnswer::Refused;
            }
        };
        let cur_playback_gen = self.shared.playback_generation.load(Ordering::Acquire);
        if cur_playback_gen != self.seen_playback_gen.swap(cur_playback_gen, Ordering::AcqRel) {
            self.mark_native_seek_refused(false);
        }
        let _ = self.select_seek_mode_for_open(built.hbr_carrier);
        self.hbr_carrier.store(built.hbr_carrier, Ordering::Release);
        self.immersive.store(
            session.audio.as_ref().is_some_and(|a| a.atmos),
            Ordering::Release,
        );
        self.is_vp9.store(built.is_vp9, Ordering::Release);
        self.seek_preroll_open
            .store(session.hints.seek_preroll, Ordering::Release);
        self.preroll_muted.store(false, Ordering::Release);
        self.presentation_rearm_pending.store(false, Ordering::Release);
        *self.vp9_hdr.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.vp9_hdr_rewritten.store(false, Ordering::Release);
        *self.open_refusal.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.era_watch.lock().unwrap_or_else(|e| e.into_inner()) = era_callbacks::Watch::new();
        self.bind
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .step(BindEvent::Reset);
        self.sync_only_release.store(false, Ordering::Release);
        *self.release_job.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.fence.open();

        if matches!(self.shared, SharedBinding::Owned(_)) {
            let _ = self.shared.arm_isolated_epoch(epoch.0);
        }
        self.shared.sink_mailbox.arm_epoch(epoch);
        self.epoch.store(epoch.0, Ordering::Release);

        let audio_lead = if !built.no_audio {
            let lead_override = plx_base::devtrig::read("pcmavoffset");
            pcm_lead_plan(
                built.audio_declared,
                lead_override.as_deref(),
                plx_os::devcaps::audio_stack(),
            )
        } else {
            PcmLead::Off
        };
        let (lead_at_start, lead_pending) = audio_lead.at_engine_start();
        self.shared.arm_pcm_lead(epoch.0, lead_at_start, lead_pending);
        if !built.no_audio {
            if let Some(line) = audio_lead.start_log_line() {
                log(&line);
            }
        }

        let hbr_carrier = built.hbr_carrier;
        let load_log = (!session.hints.is_sample).then(|| {
            let dv = session.hints.original_dv;
            let src_fps = session.video.as_ref().map_or(0.0, |v| v.fps);
            let immersive = session.audio.as_ref().is_some_and(|a| a.atmos);
            format!(
                "load: v={} a={:?} fps={:.3} dv=present:{} P{}/{} el:{} atmos:{} max={}x{}@{}",
                built.video_declared,
                built.audio_declared,
                src_fps,
                dv.present as i32,
                dv.profile,
                dv.bl_compat,
                dv.el_present as i32,
                immersive as i32,
                built.sink_env.w,
                built.sink_env.h,
                built.sink_env.fps,
            )
        });
        let payload_c = Arc::clone(&built.payload_c);
        *self.open_payload.lock().unwrap_or_else(|e| e.into_inner()) = Some(built);

        if let Some(shared) = self.static_shared_ptr() {
            shared.hbr_carrier_epoch.store(
                if hbr_carrier { epoch.0 } else { 0 },
                Ordering::Release,
            );
            if hbr_carrier {
                self.carrier.request_epoch(epoch.0);
            } else {
                self.carrier.disarm();
            }
            if self.open_hooks.spawn_load {
                let sink_fn = self.sink;
                let carrier = self.carrier;
                let ep = epoch.0;
                let spawn_load = *self.spawn_load_fn.lock().unwrap_or_else(|e| e.into_inner());
                let reserve = self.reserve_fel;
                let cancelled_before_load = candidate.map(|_| Arc::new(AtomicBool::new(false)));
                let pending = candidate.zip(cancelled_before_load.clone()).map(|(node, flag)| {
                    (node, shared.begin_fel_decision(ep), Arc::clone(&self.open_payload), flag)
                });
                let th = spawn_load(Box::new(move || {
                    let payload_c = if let Some((node, tx, slot, cancelled)) = pending {
                        let (payload, mode) = fel::prepare(&payload_c, node, reserve);
                        if let Some(built) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                            built.payload_c = Arc::clone(&payload);
                        }
                        // Stop can park this worker mid-probe. Never issue a late
                        // Load for an epoch which no longer owns the session.
                        if shared.with_active_demux_epoch(ep, || ()).is_none() {
                            fel::reset();
                            cancelled.store(true, Ordering::Release);
                            return;
                        }
                        let _ = tx.send(mode);
                        payload
                    } else {
                        payload_c
                    };
                    native_load::load_thread_owned(
                        sink_fn,
                        shared,
                        carrier,
                        payload_c,
                        ep,
                        audio_lead,
                    );
                }));
                if th.is_none() {
                    shared.hbr_carrier_epoch.store(0, Ordering::Release);
                    self.hbr_carrier.store(false, Ordering::Release);
                    self.carrier.disarm_if_epoch(epoch.0);
                    self.shared.sink_mailbox.disarm();
                    self.epoch.store(0, Ordering::Release);
                    *self.open_payload.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    if display_mode == DisplayMode::Exported {
                        unsafe { (self.sink)().destroy_window(mt) };
                        if let Some(hooks) =
                            *self.release_hooks.lock().unwrap_or_else(|e| e.into_inner())
                        {
                            (hooks.on_exported_window_destroy)();
                        }
                    }
                    return OpenAnswer::Refused;
                }
                *self.load_th.lock().unwrap_or_else(|e| e.into_inner()) =
                    th.map(|thread| LoadWorker { thread, cancelled_before_load });
            }
        }

        if let Some(line) = load_log {
            log(&line);
        }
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
                let mut slot = self
                    .shared
                    .source_info
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(bytes) = slot.as_deref() {
                    if !self.vp9_hdr_rewritten.swap(true, Ordering::AcqRel) {
                        if let Some(rewritten) = vp9_hdr::rewrite_source_info(bytes, &hdr) {
                            log(&vp9_hdr::log_line(&hdr));
                            *slot = Some(rewritten);
                        }
                    }
                }
            }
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
        let epoch_now = self.epoch.load(Ordering::Acquire);
        let presentation_probe = if au.stream == StreamKind::Video
            && self.presentation_rearm_pending.load(Ordering::Acquire)
        {
            let armed = self.shared.begin_native_presentation_probe(epoch_now);
            if !armed {
                log("rebase: native presentation epoch retired before post-seek Feed");
            }
            armed
        } else {
            false
        };
        let (reply, staged_seq) =
            if au.stream == StreamKind::Audio && self.hbr_carrier.load(Ordering::Acquire) {
                let Some(seq) =
                    self.carrier
                        .stage(epoch_now, sink_pts.max(0) as u64, au.data.to_vec())
                else {
                    return Submit::Full;
                };
                let r = plx_base::diag::spans::span("sfa", || unsafe {
                    self.fenced_sink().feed(
                        mt,
                        SILENT_EAC3.as_ptr(),
                        SILENT_EAC3.len() as u32,
                        sink_pts,
                        es,
                    )
                });
                (r, Some((epoch_now, seq)))
            } else {
                let span_name = if es == 1 { "sfv" } else { "sfa" };
                let r = plx_base::diag::spans::span(span_name, || unsafe {
                    self.fenced_sink()
                        .feed(mt, au.data.as_ptr(), au.data.len() as u32, sink_pts, es)
                });
                (r, None)
            };
        let verdict = match reply as u8 {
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
        };
        if presentation_probe {
            if verdict == Submit::Accepted {
                self.presentation_rearm_pending.store(false, Ordering::Release);
                if !self.shared.commit_native_presentation_probe(epoch_now, |num| {
                    crate::sf_event::sf_on_event_into(
                        &self.shared,
                        epoch_now,
                        0,
                        num,
                        std::ptr::null(),
                        plx_play_feed::shared::EventScope::Live,
                    );
                }) {
                    log("rebase: native presentation probe lost its epoch after accepted Feed");
                }
                drain_shared_into(&self.shared, self, mt);
            } else if !self.shared.reject_native_presentation_probe(epoch_now) {
                log("rebase: native presentation probe lost its epoch after rejected Feed");
            }
        }
        verdict
    }

    fn start(&self, mt: &MainThread) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if self.seek_preroll_open.load(Ordering::Acquire)
            && !self.preroll_muted.swap(true, Ordering::AcqRel)
        {
            mute_for_preroll_on(self.fenced_sink(), mt);
        }
        if unsafe { self.fenced_sink().play(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn pause(&self, mt: &MainThread) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if unsafe { self.fenced_sink().pause(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn resume(&self, mt: &MainThread) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if unsafe { self.fenced_sink().play(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn set_volume(&self, mt: &MainThread, percent: u8) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if percent == 0 && self.seek_preroll_open.load(Ordering::Acquire) {
            self.preroll_muted.store(true, Ordering::Release);
            log(&format!(
                "preroll: volume set 0 (pipeline default {PIPELINE_DEFAULT_VOLUME} is restored later; no readback)"
            ));
        }
        if unsafe { self.fenced_sink().set_volume(mt, c_int::from(percent)) } != 0 {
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
                self.shared.pts_shift.store(0, Ordering::Relaxed);
                let ms = target.0.max(0) / 1_000_000;
                let rv = unsafe { self.fenced_sink().seek(mt, ms) };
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
                    self.presentation_rearm_pending.store(true, Ordering::Release);
                    SeekAnswer::Accepted
                }
            }
            SeekMode::Segment => {
                self.shared.pts_shift.store(0, Ordering::Relaxed);
                let ok = unsafe { self.fenced_sink().set_time_to_decode(mt, target.0) };
                let ci = if ok == 0 {
                    unsafe { self.fenced_sink().set_content_info(mt, target.0) }
                } else {
                    1
                };
                let seg = unsafe { self.fenced_sink().send_segment(mt) };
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
                    self.presentation_rearm_pending.store(true, Ordering::Release);
                    SeekAnswer::Accepted
                }
            }
        }
    }

    fn end_of_stream(&self, mt: &MainThread, _stream: StreamKind) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if unsafe { self.fenced_sink().push_eos(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn place(&self, mt: &MainThread, src: Size, dst: Rect) -> Verb {
        if self.is_fenced() {
            return Verb::Refused(0);
        }
        if self.display_mode() != DisplayMode::Exported {
            return Verb::NoOp;
        }
        let w = if src.w > 0 { src.w as c_int } else { 1920 };
        let h = if src.h > 0 { src.h as c_int } else { 1080 };
        let rv = unsafe {
            self.fenced_sink().place_window(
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
        if media_ns == i64::MIN {
            ClockSample::Unknown
        } else {
            let at = self
                .shared
                .sink_mailbox
                .last_clock_instant()
                .unwrap_or_else(Instant::now);
            ClockSample::Known {
                media: Timestamp(media_ns),
                at,
            }
        }
    }

    fn drain_events(&self, mt: &MainThread, out: &mut Vec<SinkEvent>) {
        let ep = self.epoch.load(Ordering::Acquire);
        if ep == 0 {
            return;
        }
        let sink_ep = SinkEpoch(ep);
        self.shared.sink_mailbox.drain(sink_ep, out);
        drain_raw_for_epoch(&self.shared, sink_ep);

        let cur_phase = *self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(
            cur_phase,
            SinkPhase::Idle | SinkPhase::Releasing | SinkPhase::Quarantined
        ) && self.bind_is_opening()
            && !self.shared.load_completed.load(Ordering::Relaxed)
            && !self.shared.sink_mailbox.seen_load_completed(sink_ep)
            && self.shared.native_load_returned(ep)
            && !out
                .iter()
                .any(|e| matches!(e, SinkEvent::Opened(Ok(_))))
            && unsafe { self.fenced_sink().is_load_completed(mt) != 0 }
        {
            out.push(SinkEvent::Opened(Ok(OpenFacts {
                audio_pts_offset_ns: 0,
                applied_rate_permille: self.shared.applied_rate_permille.load(Ordering::Relaxed),
            })));
        }
    }

    fn release(&self, ticket: ReleaseTicket) -> ReleaseOutcome {
        self.presentation_rearm_pending.store(false, Ordering::Release);
        let ep = self.epoch.swap(0, Ordering::AcqRel);
        self.shared.hbr_carrier_epoch.store(0, Ordering::Release);
        self.carrier.disarm();
        self.fence.fence();
        self.shared.sink_mailbox.disarm();
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = SinkPhase::Releasing;
        let sync_only = self.sync_only_release.swap(false, Ordering::AcqRel);
        let hooks = *self.release_hooks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hooks) = hooks {
            let abandon = self.abandoned_open.lock().unwrap_or_else(|e| e.into_inner()).is_some();
            if abandon {
                *self.release_job.lock().unwrap_or_else(|e| e.into_inner()) = None;
                drop(ticket);
                return ReleaseOutcome::Released;
            }
            let unload_th = if !sync_only && ep != 0 && self.shared.begin_native_release(ep) {
                (hooks.spawn_unload)(ticket)
            } else {
                None
            };
            *self.release_job.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(PendingSinkRelease {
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
                run_release_tail_epoch(mt, job.epoch, job.handed_off_at, &self.shared, &hooks)
            } else if job.joined_async {
                run_release_tail_epoch(mt, job.epoch, job.handed_off_at, &self.shared, &hooks)
            } else if self.shared.native_releasing() {
                finish_unspawned_release(mt, job.epoch, &self.shared, &hooks)
            } else if job.epoch != 0 {
                let mut sp = TeardownSpans::new();
                release_native_object_timed(mt, job.epoch, &mut sp, &self.shared, &hooks)
            } else {
                ReleaseStatus::Released
            };
            let tail = match status {
                ReleaseStatus::Released => {
                    *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = SinkPhase::Idle;
                    ReleaseTail::Done
                }
                ReleaseStatus::Closing | ReleaseStatus::Quarantined => {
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
        display_facts_for_mode((self.sink)(), self.display_mode())
    }

    fn phase(&self) -> SinkPhase {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ctor_ready(&self, mt: &MainThread) -> bool {
        if self.phase() != SinkPhase::Opening {
            return true;
        }
        unsafe { self.fenced_sink().ready(mt) != 0 }
    }

    fn open_worker_finished(&self) -> bool {
        self.load_th
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|worker| worker.thread.is_finished())
    }

    fn join_open_worker(&self, may_abandon: bool) -> bool {
        let Some(worker) = self.load_th.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return false;
        };
        if !worker.thread.is_finished() && may_abandon {
            let ep = self.epoch.load(Ordering::Acquire);
            self.shared.hbr_carrier_epoch.store(0, Ordering::Release);
            self.carrier.disarm_if_epoch(ep);
            if !self.shared.abandon_native_session(ep) {
                log(&format!(
                    "native lifecycle: abandoned Load epoch={ep} no longer owned the Active phase",
                ));
            }
            log(&format!(
                "native lifecycle: Load epoch={ep} still in flight at teardown — not joining; the \
                 object stays parked (and native playback refused) until Load returns",
            ));
            let payload = self
                .open_payload
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .map(|p| p.payload_c);
            *self
                .abandoned_open
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(AbandonedOpen {
                epoch: ep,
                worker,
                _payload: payload,
                abandoned_at: Instant::now(),
            });
            true
        } else {
            plx_base::task::join("media", worker.thread);
            false
        }
    }

    fn has_abandoned_open(&self) -> bool {
        self.abandoned_open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    fn reap_abandoned_open(&self, mt: &MainThread) -> Option<ReleaseStatus> {
        let mut slot = self.abandoned_open.lock().unwrap_or_else(|e| e.into_inner());
        let finished = slot.as_ref().is_some_and(|p| p.worker.thread.is_finished());
        if !finished {
            return None;
        }
        let parked = slot.take().expect("checked above");
        drop(slot);
        plx_base::task::join("media", parked.worker.thread);
        self.carrier.disarm_if_epoch(parked.epoch);
        log(&format!(
            "native lifecycle: abandoned Load epoch={} returned {}ms after teardown; releasing it",
            parked.epoch,
            parked.abandoned_at.elapsed().as_millis(),
        ));
        let hooks = self.release_hooks.lock().unwrap_or_else(|e| e.into_inner());
        let cancelled = parked.worker.cancelled_before_load
            .is_some_and(|flag| flag.load(Ordering::Acquire));
        let status = if cancelled {
            let retired = self.shared.retire_native_session(parked.epoch);
            if let Some(hooks) = hooks.as_ref() {
                destroy_native_window_with(mt, &mut TeardownSpans::new(), hooks);
                self.fence.fence();
            }
            if retired { ReleaseStatus::Released } else { ReleaseStatus::Quarantined }
        } else if let Some(hooks) = hooks.as_ref() {
            let s = release_native_object_timed(
                mt,
                parked.epoch,
                &mut TeardownSpans::new(),
                &self.shared,
                hooks,
            );
            self.fence.fence();
            s
        } else {
            ReleaseStatus::Released
        };
        let _ = self.epoch.compare_exchange(
            parked.epoch,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = match status {
            ReleaseStatus::Released => SinkPhase::Idle,
            ReleaseStatus::Closing | ReleaseStatus::Quarantined => SinkPhase::Quarantined,
        };
        Some(status)
    }

    fn prepare_release(&self, mt: &MainThread, sync_only: bool) {
        if sync_only {
            self.mark_sync_only_release();
        } else {
            let ready = unsafe { (self.sink)().ready(mt) != 0 };
            if !ready {
                self.mark_sync_only_release();
            }
        }
    }

    fn release_pending(&self) -> bool {
        self.has_async_release_pending()
    }

    fn release_worker_finished(&self) -> bool {
        self.is_async_release_finished()
    }

    fn join_release_worker(&self) {
        self.join_async_release_worker();
    }

    fn prepare_seek(&self, mt: &MainThread) -> SeekPrepare {
        self.presentation_rearm_pending.store(false, Ordering::Release);
        let mode = self
            .prepare_inplace_seek(mt)
            .unwrap_or_else(|| self.current_seek_mode());
        match mode {
            SeekMode::NativeSeek => SeekPrepare::Immediate,
            SeekMode::Segment => SeekPrepare::SegmentConfirm,
            SeekMode::Reload => SeekPrepare::ReopenOnly,
        }
    }

    fn effective_seek_style(&self) -> SeekStyle {
        match self.current_seek_mode() {
            SeekMode::Reload => SeekStyle::ReopenOnly,
            SeekMode::NativeSeek | SeekMode::Segment => SeekStyle::InPlace {
                resume: SeekResume::SameTarget,
            },
        }
    }

    fn on_begin_playback(&self, mt: &MainThread, paused: bool, seek_preroll: bool) {
        if self.is_fenced() {
            return;
        }
        self.seek_preroll_open
            .store(seek_preroll, Ordering::Release);
        let ep = self.epoch.load(Ordering::Acquire);
        let load_returned = ep != 0 && self.shared.native_load_returned(ep);
        let mode = self.display_mode();
        if self.bind_is_opening()
            && load_returned
            && self.shared.load_completed.load(Ordering::Relaxed)
        {
            let event = match mode {
                DisplayMode::Exported => BindEvent::LoadCompleted {
                    exported: true,
                    raster: self.shared.video_raster(),
                },
                DisplayMode::Acb if self.plane_handle() => BindEvent::LoadCompleted {
                    exported: false,
                    raster: self.shared.video_raster(),
                },
                DisplayMode::Acb | DisplayMode::None => BindEvent::PlaneAbsent,
            };
            let fx = self.bind_step(event);
            if !fx.is_empty() {
                self.apply_bind_effects(mt, &fx);
            }
        }

        if mode == DisplayMode::Acb {
            if self.bind_phase() == SinkPhase::Priming && !self.plane_handle() {
                let _ = self.bind_step(BindEvent::PlaneAbsent);
            }
            if self.bind_phase() == SinkPhase::Priming && self.plane_handle() {
                let id = self
                    .shared
                    .media_id
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let granted = id.as_ref().is_some_and(|id| {
                    let hooks = self.release_hooks.lock().unwrap_or_else(|e| e.into_inner());
                    hooks.as_ref().is_some_and(|h| {
                        matches!(
                            h.plane.bind(
                                self.fenced_sink(),
                                mt,
                                PlaneHandle::Feed,
                                BindPolicy::Rebind,
                                &id.to_string_lossy(),
                            ),
                            BindVerdict::Granted
                        )
                    })
                });
                if let Some(id) = id.filter(|_| granted) {
                    unsafe { self.fenced_sink().plane_bind(mt, id.as_ptr()) };
                    log(&format!("SMP ACB bound id={}", id.to_string_lossy()));
                    if self.immersive.load(Ordering::Acquire) && !plx_base::devtrig::flag("noatmosacb")
                    {
                        let rv = unsafe { self.fenced_sink().plane_send_atmos(mt, id.as_ptr()) };
                        log(&format!("atmos: acb setMediaAudioData rv={rv}"));
                    }
                    self.bind_step(BindEvent::AcbBound);
                }
            }

            let cur_frames = self.shared.frames.load(Ordering::Relaxed);
            if let Some(at) = self.bind_bound_at_frames() {
                if cur_frames != at && self.shared.sink_mailbox.post_bind_position_ok() {
                    self.bind_step(BindEvent::FramesUpdated { frames: cur_frames });
                }
            }

            if self.bind_phase() == SinkPhase::Prepared
                && cur_frames >= acb_bind_frames_needed(seek_preroll)
            {
                let bytes = self
                    .shared
                    .source_info
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(bytes) = bytes {
                    let is_vp9 = self.is_vp9.load(Ordering::Acquire);
                    let rv = self.send_vp9_source_info(mt, bytes, is_vp9);
                    log(&format!("setMediaVideoData rv={rv} frames={cur_frames}"));
                    if rv != -1 {
                        let fx = self.bind_step(BindEvent::VideoDataSent {
                            accepted: true,
                            frames: cur_frames,
                            paused,
                            seek_preroll,
                        });
                        self.apply_bind_effects(mt, &fx);
                        log("setMediaVideoData sent → window+PLAYING");
                    }
                }
            }
        } else if self.bind_phase() >= SinkPhase::Priming && self.bind_placed_src() != (0, 0) {
            let now = self.shared.video_raster();
            let fx = self.bind_step(BindEvent::ExportedRasterUpdated { raster: now });
            if !fx.is_empty() {
                self.apply_bind_effects(mt, &fx);
            }
        }

        // Era displayed-frame callback diagnostic watch.
        if self.phase() >= SinkPhase::Opening {
            let major = plx_os::tv::device::info().major;
            let probe = era_callbacks::Probe {
                ticks: self.shared.dg_pos_ticks.load(Ordering::Relaxed),
                displayed: self.shared.dg_sink_displayed_cb.load(Ordering::Relaxed),
                other_numbering: self.shared.dg_sink_other_cb.load(Ordering::Relaxed),
                major,
                expected_type: sf_event::displayed_counter_type(major),
            };
            if let era_callbacks::Step::Missing(m) =
                self.era_watch.lock().unwrap_or_else(|e| e.into_inner()).step(&probe)
            {
                log(&era_callbacks::line(&m));
            }
        }
    }

    fn mirror_display_playstate(&self, mt: &MainThread, stage: SinkPhase, playing: bool) {
        if self.is_fenced() || self.display_mode() != DisplayMode::Acb {
            return;
        }
        let hooks = self.release_hooks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = hooks.as_ref() {
            acb_mirror_playstate_on(self.fenced_sink(), h.plane, mt, stage, playing);
        }
    }

    fn display_plane_ready(&self) -> bool {
        match self.display_mode() {
            DisplayMode::None | DisplayMode::Exported => return true,
            DisplayMode::Acb => {
                if self.has_release_hooks.load(Ordering::Acquire) && !self.plane_handle() {
                    return true;
                }
            }
        }
        let stage = self.phase();
        let bound_at = self.bind_bound_at_frames();
        let frames = self.shared.frames.load(Ordering::Relaxed);
        stage >= SinkPhase::Presenting
            && bound_at.is_none_or(|at| frames != at)
            && self.shared.sink_mailbox.post_bind_position_ok()
    }

    fn plane_active(&self) -> bool {
        self.display_mode() == DisplayMode::Acb && self.plane_any_handle()
    }

    fn open_refusal_is_demux(&self) -> bool {
        matches!(
            self.open_refusal
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref(),
            Some(
                OpenRefusalKind::PcmRefused { .. }
                    | OpenRefusalKind::UnsupportedOpusLayout { .. }
            )
        )
    }

    fn on_new_playback(&self) {
        let cur = self.shared.playback_generation.load(Ordering::Acquire);
        self.seen_playback_gen.store(cur, Ordering::Release);
        self.mark_native_seek_refused(false);
    }

    fn leak_for_exit(&self) {
        if let Some(parked) = self
            .abandoned_open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            std::mem::forget(parked);
        }
        if let Some(job) = self
            .release_job
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            std::mem::forget(job);
        }
    }
}

/// Drain [`FEED_SHARED`]'s mailbox into [`FEED_SHARED`] for direct-`sf_on_event` tests.
pub fn drain_shared_for_test() {
    if let Some(ep) = FEED_SHARED.sink_mailbox.current_epoch() {
        let mut events = Vec::new();
        FEED_SHARED.sink_mailbox.drain(ep, &mut events);
        if !events.is_empty() {
            apply_events_to_shared(&FEED_SHARED, &events);
        }
        drain_raw_for_epoch(&FEED_SHARED, ep);
    }
}

static REFUSING_INSTALLED: RefusingStarfish = RefusingStarfish(crate::seam::installed);

/// Off-frame `sf_unload` worker over the installed [`StarfishSeam`].
pub fn spawn_installed_unload(ticket: ReleaseTicket) -> Option<JoinHandle<()>> {
    plx_base::task::spawn("sf-unload", move || unsafe {
        crate::seam::installed().unload(&ticket);
    })
}

/// Build the television's [`PacketSink`] against the installed [`StarfishSeam`], [`FEED_SHARED`],
/// and [`PlaneOwner`].
pub fn installed_tv_sink(
    on_exported_window_create: fn(),
    on_release_step: fn(ReleaseStep),
    on_exported_window_destroy: fn(),
) -> std::sync::Arc<dyn PacketSink> {
    std::sync::Arc::new(StarfishPacketSink::for_tv(
        crate::seam::installed,
        &REFUSING_INSTALLED,
        &FEED_SHARED,
        OpenHooks {
            spawn_load: true,
            on_exported_window_create,
        },
        ReleaseHooks {
            raw_sink: crate::seam::installed,
            plane: plx_acb::plane::installed(),
            on_release_step,
            on_exported_window_destroy,
            spawn_unload: spawn_installed_unload,
        },
    ))
}

/// Drain all pending events (and any raw `media_id`/`source_info` bytes) from `sink` into `shared`.
pub fn drain_shared_into(
    shared: &Shared,
    sink: &StarfishPacketSink,
    mt: &MainThread,
) -> Vec<SinkEvent> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;
    use std::os::raw::{c_char, c_int, c_long, c_uint};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize};
    use std::time::Duration;

    use plx_acb::sink::{DisplaySink, PlaneCompletion, PlaneFinish, PlaneUnload};
    use plx_playback_contract::packet_sink::{
        AuSide, KeyKind, OpenHints, RouteAudio, RouteAudioKind, RouteVideo,
    };
    use plx_playback_contract::RATE_NORMAL;
    use plx_playback_contract::packet_sink_fake::{run_packet_sink_conformance, PacketSinkProbe};
    use plx_play_feed::shared::{EventScope, NativeEventClass};

    struct TestVideoSink {
        ready: c_int,
        loads: AtomicUsize,
        destroyed: AtomicUsize,
        full: AtomicBool,
        accepted: AtomicUsize,
    }

    impl TestVideoSink {
        const fn new() -> Self {
            Self {
                ready: 1,
                loads: AtomicUsize::new(0),
                destroyed: AtomicUsize::new(0),
                full: AtomicBool::new(false),
                accepted: AtomicUsize::new(0),
            }
        }
    }

    impl DisplaySink for TestVideoSink {
        fn window_mode(&self) -> c_int {
            VP_ACB
        }
        fn window_id(&self) -> &'static CStr {
            c""
        }
        unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char {
            std::ptr::null()
        }
        unsafe fn place_window(
            &self,
            _mt: &MainThread,
            _sw: c_int,
            _sh: c_int,
            _dx: c_int,
            _dy: c_int,
            _dw: c_int,
            _dh: c_int,
        ) -> c_int {
            1
        }
        unsafe fn destroy_window(&self, _mt: &MainThread) {
            self.destroyed.fetch_add(1, Ordering::Relaxed);
        }
        unsafe fn plane_create(
            &self,
            _mt: &MainThread,
            _app_id: *const c_char,
            _pt: c_int,
        ) -> c_long {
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
        unsafe fn plane_bind(&self, _mt: &MainThread, _id: *const c_char) {}
        unsafe fn plane_send_video_data(&self, _mt: &MainThread, _si: *const c_char) -> c_int {
            1
        }
        unsafe fn plane_send_atmos(&self, _mt: &MainThread, _id: *const c_char) -> c_int {
            1
        }
        unsafe fn plane_start(
            &self,
            _mt: &MainThread,
            _x: c_long,
            _y: c_long,
            _w: c_long,
            _h: c_long,
        ) {
        }
        unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload {
            PlaneUnload::NOT_REGISTERED
        }
        fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> {
            Vec::new()
        }
        unsafe fn plane_pause(&self, _mt: &MainThread) {}
        unsafe fn plane_resume(&self, _mt: &MainThread) {}
    }

    impl StarfishSeam for TestVideoSink {
        fn lacks_video_path(&self) -> bool {
            true
        }
        unsafe fn load(&self, _payload: *const c_char, _epoch: u32) -> c_int {
            self.loads.fetch_add(1, Ordering::Relaxed);
            1
        }
        unsafe fn ready(&self, _mt: &MainThread) -> c_int {
            self.ready
        }
        unsafe fn is_load_completed(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn play(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn pause(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn set_volume(&self, _mt: &MainThread, _volume: c_int) -> c_int {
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
            if self.full.load(Ordering::Acquire) {
                return b'B' as c_char;
            }
            self.accepted.fetch_add(1, Ordering::Relaxed);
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

    static TEST_SINK: TestVideoSink = TestVideoSink::new();
    fn test_sink() -> &'static dyn StarfishSeam {
        &TEST_SINK
    }

    struct StarfishProbe;
    impl StarfishPacketSink {
        fn with_carrier(mut self, carrier: &'static SessionCarrier) -> Self {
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
            sink.post_event(
                epoch,
                SinkEvent::SeekReady {
                    stream: StreamKind::Video,
                    resume_from: target,
                },
            );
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
                assert_eq!(
                    s.traits().release,
                    ReleaseStyle::Blocking { off_frame: true }
                );
                s
            },
            &StarfishProbe,
        );

        static ASYNC_UNLOAD_GATE: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> =
            Mutex::new(None);
        static ASYNC_DONE_TX: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);
        static ASYNC_PLANE: PlaneOwner = PlaneOwner::new();
        fn noop_step(_: ReleaseStep) {}
        fn noop_destroy() {}
        fn spawn_conformance_unload(ticket: ReleaseTicket) -> Option<JoinHandle<()>> {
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
                sink.post_event(
                    epoch,
                    SinkEvent::SeekReady {
                        stream: StreamKind::Video,
                        resume_from: target,
                    },
                );
                sink.post_event(epoch, SinkEvent::SeekDone);
            }
            fn complete_release(&self, sink: &StarfishPacketSink, epoch: SinkEpoch) {
                sink.shared().with_native_session_scoped(
                    epoch.0,
                    NativeEventClass::UnloadCompleted,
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
        let hooks = ReleaseHooks {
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
        sink.shared().pres_fed.store(i64::MIN, Ordering::Relaxed);
        assert_eq!(sink.clock(), ClockSample::Unknown);

        assert_eq!(
            sink.open(
                &mt,
                &plx_playback_contract::packet_sink_fake::sample_session_open(),
                SinkEpoch(7)
            ),
            OpenAnswer::Started
        );
        sink.post_event(
            SinkEpoch(7),
            SinkEvent::Position {
                media: Timestamp(420_000_000),
            },
        );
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
        fn hbr_sink() -> &'static dyn StarfishSeam {
            &HBR_SINK
        }
        static HBR_CARRIER: std::sync::OnceLock<SessionCarrier> = std::sync::OnceLock::new();
        let carrier = HBR_CARRIER.get_or_init(SessionCarrier::new);

        let mt = unsafe { MainThread::assume() };
        static HBR_SHARED: Shared = Shared::new();
        let ep = 55;
        HBR_SHARED.sink_mailbox.arm_epoch(SinkEpoch(ep));
        carrier.arm_with_lease(ep, None);

        let sink = StarfishPacketSink::for_engine(hbr_sink, &HBR_SHARED, ep, true)
            .with_carrier(carrier);
        let payload = vec![0xAB_u8; plx_media_codecs::iec61937::CARRIER_BYTES];
        let au = AccessUnit {
            stream: StreamKind::Audio,
            data: &payload,
            pts: Timestamp(123_000_000),
            duration: Some(Duration::from_nanos(
                plx_media_codecs::iec61937::FRAME_NS as u64,
            )),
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
        DestroyWindow,
        PlaceWindow {
            sw: c_int,
            sh: c_int,
            dx: c_int,
            dy: c_int,
            dw: c_int,
            dh: c_int,
        },
        PlaneStart {
            x: c_long,
            y: c_long,
            w: c_long,
            h: c_long,
        },
        PlanePause,
        PlaneBind,
        SetVolume(c_int),
        Play,
    }

    struct ScriptedPlaneSink {
        mode: AtomicI32,
        win_seq: AtomicUsize,
        active_win: Mutex<String>,
        calls: Mutex<Vec<PlaneCall>>,
        fail_next_send_video: AtomicBool,
        sent_video_data: Mutex<Vec<Vec<u8>>>,
    }

    impl ScriptedPlaneSink {
        const fn new(mode: c_int) -> Self {
            Self {
                mode: AtomicI32::new(mode),
                win_seq: AtomicUsize::new(0),
                active_win: Mutex::new(String::new()),
                calls: Mutex::new(Vec::new()),
                fail_next_send_video: AtomicBool::new(false),
                sent_video_data: Mutex::new(Vec::new()),
            }
        }

        fn reset(&self, mode: c_int) {
            self.mode.store(mode, Ordering::Release);
            self.win_seq.store(0, Ordering::Release);
            self.active_win.lock().unwrap().clear();
            self.calls.lock().unwrap().clear();
            self.fail_next_send_video.store(false, Ordering::Release);
            self.sent_video_data.lock().unwrap().clear();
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
            if self.mode.load(Ordering::Acquire) == VP_EXPORTED {
                match self.win_seq.load(Ordering::Acquire) {
                    0 => c"",
                    1 => c"exp-win-1",
                    _ => c"exp-win-2",
                }
            } else {
                c""
            }
        }
        unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char {
            self.calls.lock().unwrap().push(PlaneCall::CreateWindow);
            if self.mode.load(Ordering::Acquire) == VP_EXPORTED {
                let n = self.win_seq.fetch_add(1, Ordering::AcqRel) + 1;
                let id = format!("exp-win-{n}");
                *self.active_win.lock().unwrap() = id;
                if n == 1 {
                    c"exp-win-1".as_ptr()
                } else {
                    c"exp-win-2".as_ptr()
                }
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
        unsafe fn destroy_window(&self, _mt: &MainThread) {
            self.calls.lock().unwrap().push(PlaneCall::DestroyWindow);
            self.active_win.lock().unwrap().clear();
        }
        unsafe fn plane_create(
            &self,
            _mt: &MainThread,
            _app_id: *const c_char,
            _pt: c_int,
        ) -> c_long {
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
        unsafe fn plane_bind(&self, _mt: &MainThread, _id: *const c_char) {
            self.calls.lock().unwrap().push(PlaneCall::PlaneBind);
        }
        unsafe fn plane_send_video_data(&self, _mt: &MainThread, si: *const c_char) -> c_int {
            if !si.is_null() {
                let bytes = unsafe { CStr::from_ptr(si) }.to_bytes().to_vec();
                self.sent_video_data.lock().unwrap().push(bytes);
            }
            if self.fail_next_send_video.swap(false, Ordering::AcqRel) {
                -1
            } else {
                1
            }
        }
        unsafe fn plane_send_atmos(&self, _mt: &MainThread, _id: *const c_char) -> c_int {
            1
        }
        unsafe fn plane_start(
            &self,
            _mt: &MainThread,
            x: c_long,
            y: c_long,
            w: c_long,
            h: c_long,
        ) {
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
        unsafe fn plane_resume(&self, _mt: &MainThread) {}
    }

    impl StarfishSeam for ScriptedPlaneSink {
        fn lacks_video_path(&self) -> bool {
            self.mode.load(Ordering::Acquire) != VP_EXPORTED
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
            1
        }
        unsafe fn destroy(&self, _mt: &MainThread) -> c_int {
            1
        }
        unsafe fn quarantine(&self, _mt: &MainThread) {}
    }

    static SCRIPTED_PLANE_SINK: ScriptedPlaneSink = ScriptedPlaneSink::new(VP_ACB);
    fn scripted_plane_sink() -> &'static dyn StarfishSeam {
        &SCRIPTED_PLANE_SINK
    }

    #[test]
    fn scripted_plane_sink_acb_bind_orders_bound_to_streaming_and_pauses_when_paused() {
        let _serial = plx_base::testlock::serial();
        SCRIPTED_PLANE_SINK.reset(VP_ACB);
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(scripted_plane_sink);
        let mut session = plx_playback_contract::packet_sink_fake::sample_session_open();
        session.hints.seek_preroll = true;

        assert_eq!(sink.open(&mt, &session, SinkEpoch(11)), OpenAnswer::Started);
        assert_eq!(sink.display_mode(), DisplayMode::Acb);
        assert_eq!(sink.bind_phase(), SinkPhase::Opening);
        assert_eq!(
            sink.place(
                &mt,
                Size { w: 1920, h: 1080 },
                Rect {
                    x: 0,
                    y: 0,
                    w: 1920,
                    h: 1080
                }
            ),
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

        assert_eq!(sink.start(&mt), Verb::Ok);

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
    fn exported_display_mode_handles_open_resize_place_async_release_and_window_reuse() {
        let _serial = plx_base::testlock::serial();
        SCRIPTED_PLANE_SINK.reset(VP_EXPORTED);
        static EXP_SHARED: Shared = Shared::new();
        static EXP_PLANE: PlaneOwner = PlaneOwner::new();
        static EXP_EPOCH: AtomicU32 = AtomicU32::new(0);
        static DESTROYED_WINDOWS: AtomicUsize = AtomicUsize::new(0);
        fn no_step(_: ReleaseStep) {}
        fn count_destroy() {
            DESTROYED_WINDOWS.fetch_add(1, Ordering::Relaxed);
        }
        fn spawn_exp_unload(ticket: ReleaseTicket) -> Option<JoinHandle<()>> {
            plx_base::task::spawn("exp-unload", move || unsafe {
                scripted_plane_sink().unload(&ticket);
                let ep = EXP_EPOCH.load(Ordering::Acquire);
                if ep != 0 {
                    EXP_SHARED.with_native_session_scoped(
                        ep,
                        NativeEventClass::UnloadCompleted,
                        0,
                        |scope| {
                            sf_event::sf_on_event_into(
                                &EXP_SHARED,
                                ep,
                                23,
                                0,
                                std::ptr::null(),
                                scope,
                            );
                        },
                    );
                }
            })
        }
        DESTROYED_WINDOWS.store(0, Ordering::Release);
        EXP_SHARED.test_force_native_idle();
        let ep = EXP_SHARED.begin_native_session().expect("epoch");
        EXP_EPOCH.store(ep, Ordering::Release);

        let mt = unsafe { MainThread::assume() };
        let hooks = ReleaseHooks {
            raw_sink: scripted_plane_sink,
            plane: &EXP_PLANE,
            on_release_step: no_step,
            on_exported_window_destroy: count_destroy,
            spawn_unload: spawn_exp_unload,
        };
        let sink =
            StarfishPacketSink::for_engine(scripted_plane_sink, &EXP_SHARED, ep, false)
                .with_release_hooks(hooks);
        assert_eq!(sink.display_mode(), DisplayMode::Exported);
        assert_eq!(sink.traits().release, ReleaseStyle::Async);
        assert!(!sink.plane_active(), "Exported mode never holds an ACB handle");
        assert!(
            sink.display_plane_ready(),
            "Exported mode needs no ACB bind before panel picture is ready"
        );

        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep)), OpenAnswer::Started);
        let built1 = sink.take_open_payload().expect("first open payload built");
        assert!(built1
            .payload_c
            .to_string_lossy()
            .contains(r#""windowId":"exp-win-1""#));

        // Transition LoadCompleted -> Presenting -> place(1920x1080), then coded raster update -> place(3840x2160).
        let fx = sink.bind_step(BindEvent::LoadCompleted {
            exported: true,
            raster: (0, 0),
        });
        sink.apply_bind_effects(&mt, &fx);
        assert_eq!(sink.phase(), SinkPhase::Presenting);
        assert_eq!(sink.bind_placed_src(), (1920, 1080));
        assert_eq!(sink.shared().dg_place_rv.load(Ordering::Relaxed), 1);
        assert_eq!(sink.shared().dg_placed_w.load(Ordering::Relaxed), 1920);
        assert_eq!(sink.shared().dg_placed_h.load(Ordering::Relaxed), 1080);

        let fx = sink.bind_step(BindEvent::ExportedRasterUpdated {
            raster: (3840, 2160),
        });
        sink.apply_bind_effects(&mt, &fx);
        assert_eq!(sink.bind_placed_src(), (3840, 2160));
        assert_eq!(sink.shared().dg_placed_w.load(Ordering::Relaxed), 3840);
        assert_eq!(sink.shared().dg_placed_h.load(Ordering::Relaxed), 2160);

        // Async release destroys the exported window (`O3` lifecycle) and returns to Idle.
        assert_eq!(sink.release(ReleaseTicket::issue(&mt)), ReleaseOutcome::Released);
        let tail = loop {
            match sink.finish_release(&mt) {
                Poll::Ready(t) => break t,
                Poll::Pending => std::thread::yield_now(),
            }
        };
        assert_eq!(tail, ReleaseTail::Done);
        assert_eq!(DESTROYED_WINDOWS.load(Ordering::Relaxed), 1);

        // Second session open on the same sink creates/reuses a fresh exported window cleanly.
        assert_eq!(sink.open(&mt, &session, SinkEpoch(13)), OpenAnswer::Started);
        let built2 = sink.take_open_payload().expect("second open payload built");
        assert!(built2
            .payload_c
            .to_string_lossy()
            .contains(r#""windowId":"exp-win-2""#));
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
                PlaneCall::DestroyWindow,
                PlaneCall::CreateWindow,
            ]
        );
    }

    #[test]
    fn scripted_plane_sink_vp9_hdr_configure_rewrites_only_vp9_source_info() {
        let _serial = plx_base::testlock::serial();
        SCRIPTED_PLANE_SINK.reset(VP_ACB);
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(scripted_plane_sink);
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(13)), OpenAnswer::Started);

        let pq_hdr = ContainerHdr {
            trc: vp9_hdr::TRC_PQ,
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

        let mut hevc_cfg =
            plx_playback_contract::packet_sink_fake::sample_stream_config(sink.traits());
        hevc_cfg.video.as_mut().unwrap().codec = "hevc".into();
        hevc_cfg.video.as_mut().unwrap().color = Some(pq_hdr);
        assert_eq!(sink.configure(&mt, &hevc_cfg), Verb::Ok);
        let after_hevc = sink.shared().source_info.lock().unwrap().clone().unwrap();
        assert_eq!(after_hevc, raw_si, "HEVC must not trigger vp9_hdr rewrite");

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
    fn send_vp9_source_info_keeps_hdr_rewrite_when_plane_send_refuses_and_succeeds_on_retry() {
        let _serial = plx_base::testlock::serial();
        SCRIPTED_PLANE_SINK.reset(VP_ACB);
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(scripted_plane_sink);
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(14)), OpenAnswer::Started);

        let pq_hdr = ContainerHdr {
            trc: vp9_hdr::TRC_PQ,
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
        sink.allow_vp9_hdr.store(true, Ordering::Release);
        *sink.shared().container_hdr.lock().unwrap() = Some(pq_hdr);
        let raw_si = b"{\"context\":\"ctx\",\"video\":{\"hdrType\":\"none\"}}\0".to_vec();

        SCRIPTED_PLANE_SINK
            .fail_next_send_video
            .store(true, Ordering::Release);
        assert_eq!(sink.send_vp9_source_info(&mt, raw_si.clone(), true), -1);
        assert!(
            !sink.vp9_hdr_rewritten.load(Ordering::Acquire),
            "refused plane_send_video_data (-1) must not latch vp9_hdr_rewritten"
        );

        assert_eq!(sink.send_vp9_source_info(&mt, raw_si, true), 1);
        assert!(
            sink.vp9_hdr_rewritten.load(Ordering::Acquire),
            "accepted retry latches vp9_hdr_rewritten"
        );

        let sent = SCRIPTED_PLANE_SINK.sent_video_data.lock().unwrap();
        assert_eq!(sent.len(), 2);
        let retry_str = std::str::from_utf8(&sent[1]).unwrap();
        assert!(
            retry_str.contains(r#""hdrType":"HDR10""#),
            "retry after refused plane_send_video_data must still send HDR10, not SDR: {retry_str}"
        );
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
                    mode: AtomicI32::new(VP_EXPORTED),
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
            fn window_mode(&self) -> c_int {
                self.mode.load(Ordering::Acquire)
            }
            fn window_id(&self) -> &'static CStr {
                c""
            }
            unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char {
                std::ptr::null()
            }
            unsafe fn place_window(
                &self,
                _mt: &MainThread,
                _sw: c_int,
                _sh: c_int,
                _dx: c_int,
                _dy: c_int,
                _dw: c_int,
                _dh: c_int,
            ) -> c_int {
                1
            }
            unsafe fn destroy_window(&self, _mt: &MainThread) {}
            unsafe fn plane_create(
                &self,
                _mt: &MainThread,
                _app_id: *const c_char,
                _pt: c_int,
            ) -> c_long {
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
            unsafe fn plane_bind(&self, _mt: &MainThread, _id: *const c_char) {}
            unsafe fn plane_send_video_data(
                &self,
                _mt: &MainThread,
                _si: *const c_char,
            ) -> c_int {
                1
            }
            unsafe fn plane_send_atmos(&self, _mt: &MainThread, _id: *const c_char) -> c_int {
                1
            }
            unsafe fn plane_start(
                &self,
                _mt: &MainThread,
                _x: c_long,
                _y: c_long,
                _w: c_long,
                _h: c_long,
            ) {
            }
            unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload {
                PlaneUnload::NOT_REGISTERED
            }
            fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> {
                Vec::new()
            }
            unsafe fn plane_pause(&self, _mt: &MainThread) {}
            unsafe fn plane_resume(&self, _mt: &MainThread) {}
        }
        impl StarfishSeam for SeekProbeSink {
            fn lacks_video_path(&self) -> bool {
                false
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
                1
            }
            unsafe fn pause(&self, _mt: &MainThread) -> c_int {
                1
            }
            unsafe fn set_volume(&self, _mt: &MainThread, _volume: c_int) -> c_int {
                1
            }
            unsafe fn flush(&self, _mt: &MainThread) -> c_int {
                self.flushes.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn push_eos(&self, _mt: &MainThread) -> c_int {
                1
            }
            unsafe fn set_time_to_decode(&self, _mt: &MainThread, _position_ns: i64) -> c_int {
                0
            }
            unsafe fn set_content_info(&self, _mt: &MainThread, _position_ns: i64) -> c_int {
                1
            }
            unsafe fn send_segment(&self, _mt: &MainThread) -> c_int {
                self.segments.fetch_add(1, Ordering::Relaxed);
                self.seg_rv.load(Ordering::Acquire)
            }
            unsafe fn seek(&self, _mt: &MainThread, ms: i64) -> c_int {
                self.seeks.lock().unwrap().push(ms);
                self.seek_rv.load(Ordering::Acquire)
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
        static PROBE: SeekProbeSink = SeekProbeSink::new();
        fn probe_sink() -> &'static dyn StarfishSeam {
            &PROBE
        }

        let mt = unsafe { MainThread::assume() };
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();

        PROBE.reset(VP_EXPORTED, 1, 1);
        let sink = StarfishPacketSink::isolated(probe_sink);
        assert_eq!(sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(sink.current_seek_mode(), SeekMode::NativeSeek);
        assert_eq!(sink.prepare_seek(&mt), SeekPrepare::Immediate);
        assert_eq!(PROBE.flushes.load(Ordering::Relaxed), 0);
        assert_eq!(sink.seek(&mt, Timestamp(9_500_000_000)), SeekAnswer::Accepted);
        assert_eq!(*PROBE.seeks.lock().unwrap(), vec![9_500]);
        let mut events = Vec::new();
        sink.drain_events(&mt, &mut events);
        assert!(matches!(
            events.as_slice(),
            [
                SinkEvent::SeekReady {
                    stream: StreamKind::Video,
                    resume_from: Timestamp(9_500_000_000)
                },
                SinkEvent::SeekDone
            ]
        ));

        PROBE.reset(VP_EXPORTED, 0, 1);
        assert_eq!(
            sink.seek(&mt, Timestamp(12_000_000_000)),
            SeekAnswer::NeedsReopen
        );
        assert_eq!(sink.current_seek_mode(), SeekMode::Reload);
        assert!(sink.is_native_seek_refused());
        assert_eq!(sink.release(ReleaseTicket::issue(&mt)), ReleaseOutcome::Released);
        assert_eq!(sink.finish_release(&mt), Poll::Ready(ReleaseTail::Done));
        assert_eq!(sink.open(&mt, &session, SinkEpoch(2)), OpenAnswer::Started);
        assert_eq!(
            sink.current_seek_mode(),
            SeekMode::Reload,
            "native_seek_refused survives reload"
        );

        PROBE.reset(VP_ACB, 0, 0);
        let seg_sink = StarfishPacketSink::isolated(probe_sink);
        assert_eq!(
            seg_sink.open(&mt, &session, SinkEpoch(3)),
            OpenAnswer::Started
        );
        assert_eq!(seg_sink.current_seek_mode(), SeekMode::Segment);
        assert_eq!(seg_sink.prepare_seek(&mt), SeekPrepare::SegmentConfirm);
        assert_eq!(PROBE.flushes.load(Ordering::Relaxed), 1);
        assert_eq!(
            seg_sink.seek(&mt, Timestamp(5_000_000_000)),
            SeekAnswer::Refused
        );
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
            fn window_mode(&self) -> c_int {
                VP_ACB
            }
            fn window_id(&self) -> &'static CStr {
                c""
            }
            unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char {
                std::ptr::null()
            }
            unsafe fn place_window(
                &self,
                _mt: &MainThread,
                _sw: c_int,
                _sh: c_int,
                _dx: c_int,
                _dy: c_int,
                _dw: c_int,
                _dh: c_int,
            ) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn destroy_window(&self, _mt: &MainThread) {}
            unsafe fn plane_create(
                &self,
                _mt: &MainThread,
                _app_id: *const c_char,
                _pt: c_int,
            ) -> c_long {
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
            unsafe fn plane_bind(&self, _mt: &MainThread, _id: *const c_char) {}
            unsafe fn plane_send_video_data(
                &self,
                _mt: &MainThread,
                _si: *const c_char,
            ) -> c_int {
                1
            }
            unsafe fn plane_send_atmos(&self, _mt: &MainThread, _id: *const c_char) -> c_int {
                1
            }
            unsafe fn plane_start(
                &self,
                _mt: &MainThread,
                _x: c_long,
                _y: c_long,
                _w: c_long,
                _h: c_long,
            ) {
            }
            unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload {
                PlaneUnload::NOT_REGISTERED
            }
            fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> {
                Vec::new()
            }
            unsafe fn plane_pause(&self, _mt: &MainThread) {}
            unsafe fn plane_resume(&self, _mt: &MainThread) {}
        }
        impl StarfishSeam for GateSink {
            fn lacks_video_path(&self) -> bool {
                false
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
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn pause(&self, _mt: &MainThread) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn set_volume(&self, _mt: &MainThread, _volume: c_int) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn flush(&self, _mt: &MainThread) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn push_eos(&self, _mt: &MainThread) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn set_time_to_decode(&self, _mt: &MainThread, _position_ns: i64) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn set_content_info(&self, _mt: &MainThread, _position_ns: i64) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn send_segment(&self, _mt: &MainThread) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn seek(&self, _mt: &MainThread, _ms: i64) -> c_int {
                self.verbs.fetch_add(1, Ordering::Relaxed);
                1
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
                self.verbs.fetch_add(1, Ordering::Relaxed);
                b'O' as c_char
            }
            unsafe fn unload(&self, _owner: &ReleaseTicket) {}
            unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int {
                self.retire_rv.load(Ordering::Acquire)
            }
            unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 {
                1
            }
            unsafe fn destroy(&self, _mt: &MainThread) -> c_int {
                self.destroyed.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn quarantine(&self, _mt: &MainThread) {
                self.quarantined.fetch_add(1, Ordering::Relaxed);
            }
        }
        static GATE_SINK: GateSink = GateSink::new();
        fn gate_sink() -> &'static dyn StarfishSeam {
            &GATE_SINK
        }
        static SHARED: Shared = Shared::new();
        static UNLOAD_RX: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
        static STEPS: Mutex<Vec<ReleaseStep>> = Mutex::new(Vec::new());
        static PLANE: PlaneOwner = PlaneOwner::new();
        fn on_step(s: ReleaseStep) {
            STEPS.lock().unwrap().push(s);
        }
        fn no_destroy() {}
        fn spawn_gated(ticket: ReleaseTicket) -> Option<JoinHandle<()>> {
            let rx = UNLOAD_RX.lock().unwrap().take();
            plx_base::task::spawn("test-unload", move || {
                if let Some(rx) = rx {
                    let _ = rx.recv();
                }
                unsafe { gate_sink().unload(&ticket) };
            })
        }

        let mt = unsafe { MainThread::assume() };
        let hooks = ReleaseHooks {
            raw_sink: gate_sink,
            plane: &PLANE,
            on_release_step: on_step,
            on_exported_window_destroy: no_destroy,
            spawn_unload: spawn_gated,
        };

        GATE_SINK.reset(1);
        STEPS.lock().unwrap().clear();
        SHARED.test_force_native_idle();
        let ep = SHARED.begin_native_session().expect("epoch");
        let (tx, rx) = mpsc::channel();
        *UNLOAD_RX.lock().unwrap() = Some(rx);
        let sink =
            StarfishPacketSink::for_engine(gate_sink, &SHARED, ep, false).with_release_hooks(hooks);
        assert_eq!(sink.release(ReleaseTicket::issue(&mt)), ReleaseOutcome::Released);
        assert!(SHARED.native_releasing());
        assert_eq!(sink.pause(&mt), Verb::Refused(0));
        assert_eq!(sink.resume(&mt), Verb::Refused(0));
        assert_eq!(sink.start(&mt), Verb::Refused(0));
        assert_eq!(sink.set_volume(&mt, 10), Verb::Refused(0));
        assert_eq!(sink.set_rate(&mt, 1000), Verb::Refused(0));
        assert_eq!(sink.seek(&mt, Timestamp(1_000)), SeekAnswer::Refused);
        assert_eq!(sink.end_of_stream(&mt, StreamKind::Video), Verb::Refused(0));
        assert_eq!(
            sink.place(
                &mt,
                Size { w: 1920, h: 1080 },
                Rect {
                    x: 0,
                    y: 0,
                    w: 1920,
                    h: 1080
                }
            ),
            Verb::Refused(0)
        );
        assert_eq!(
            sink.submit(
                &mt,
                &AccessUnit {
                    stream: StreamKind::Video,
                    data: &[0],
                    pts: Timestamp(0),
                    duration: None,
                    key: KeyKind::Key,
                    side: AuSide::None,
                }
            ),
            Submit::Rejected(i32::from(b'e'))
        );
        assert_eq!(GATE_SINK.verbs.load(Ordering::Relaxed), 0);
        assert_eq!(sink.finish_release(&mt), Poll::Pending);

        sf_event::sf_on_event_into(&SHARED, ep, 23, 0, std::ptr::null(), EventScope::Live);
        SHARED.with_native_session_scoped(ep, NativeEventClass::UnloadCompleted, 0, |_| {});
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
            sink2.open(
                &mt,
                &plx_playback_contract::packet_sink_fake::sample_session_open(),
                SinkEpoch(9)
            ),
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

        sf_event::sf_on_event_into(
            &DISC_SHARED,
            ep,
            0,
            7_000_000_000,
            std::ptr::null(),
            EventScope::Live,
        );
        sf_event::sf_on_event_into(
            &DISC_SHARED,
            ep,
            2,
            0,
            c"{\"loadCompleted\":true}".as_ptr(),
            EventScope::Live,
        );

        assert!(DISC_SHARED.begin_native_media_discontinuity(ep));
        DISC_SHARED.frames.store(0, Ordering::Relaxed);
        DISC_SHARED.playpos_ns.store(1_000_000_000, Ordering::Relaxed);
        DISC_SHARED
            .reported_playpos_ns
            .store(1_000_000_000, Ordering::Relaxed);
        DISC_SHARED.pres_fed.store(i64::MIN, Ordering::Relaxed);

        let sink = StarfishPacketSink::for_shared(test_sink, &DISC_SHARED);
        drain_shared_into(&DISC_SHARED, &sink, &mt);

        assert_eq!(DISC_SHARED.frames.load(Ordering::Relaxed), 0);
        assert_eq!(DISC_SHARED.pres_fed.load(Ordering::Relaxed), i64::MIN);
        assert_eq!(DISC_SHARED.playpos_ns.load(Ordering::Relaxed), 1_000_000_000);
        assert_eq!(
            DISC_SHARED.reported_playpos_ns.load(Ordering::Relaxed),
            1_000_000_000
        );
        assert_eq!(DISC_SHARED.dg_vpres_ct.load(Ordering::Relaxed), 0);
        assert!(DISC_SHARED.seen_frame.load(Ordering::Relaxed));
        assert!(DISC_SHARED.load_completed.load(Ordering::Relaxed));

        assert!(DISC_SHARED.begin_native_presentation_probe(ep));
        assert!(DISC_SHARED.commit_native_presentation_probe(ep, |_| {}));
        sf_event::sf_on_event_into(
            &DISC_SHARED,
            ep,
            0,
            8_000_000_000,
            std::ptr::null(),
            EventScope::Live,
        );
        drain_shared_into(&DISC_SHARED, &sink, &mt);
        assert_eq!(DISC_SHARED.frames.load(Ordering::Relaxed), 1);
        assert_eq!(DISC_SHARED.pres_fed.load(Ordering::Relaxed), 8_000_000_000);

        assert!(DISC_SHARED.retire_native_session(ep));
        DISC_SHARED.reset_session();
    }

    #[test]
    fn queued_displayed_callback_drained_after_play_baseline_does_not_confirm_landing() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        static DISPLAYED_SHARED: Shared = Shared::new();
        DISPLAYED_SHARED.test_force_native_idle();
        DISPLAYED_SHARED.reset_session();
        let ep = DISPLAYED_SHARED
            .begin_native_session()
            .expect("native epoch");
        let displayed_ty = sf_event::displayed_counter_type(plx_os::tv::device::info().major);

        sf_event::sf_on_event_into(
            &DISPLAYED_SHARED,
            ep,
            displayed_ty,
            24,
            std::ptr::null(),
            EventScope::Live,
        );
        let baseline = DISPLAYED_SHARED.sink_mailbox.displayed_sequence();

        let sink = StarfishPacketSink::for_shared(test_sink, &DISPLAYED_SHARED);
        drain_shared_into(&DISPLAYED_SHARED, &sink, &mt);
        assert_eq!(
            DISPLAYED_SHARED.sink_mailbox.displayed_sequence(),
            baseline
        );

        sf_event::sf_on_event_into(
            &DISPLAYED_SHARED,
            ep,
            displayed_ty,
            25,
            std::ptr::null(),
            EventScope::Live,
        );
        assert_ne!(
            DISPLAYED_SHARED.sink_mailbox.displayed_sequence(),
            baseline
        );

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
        let displayed_ty = sf_event::displayed_counter_type(plx_os::tv::device::info().major);

        sf_event::sf_on_event_into(
            &BIND_SHARED,
            ep,
            0,
            5_000_000_000,
            std::ptr::null(),
            EventScope::Live,
        );
        sf_event::sf_on_event_into(
            &BIND_SHARED,
            ep,
            displayed_ty,
            24,
            std::ptr::null(),
            EventScope::Live,
        );

        let bound_at = BIND_SHARED.frames.load(Ordering::Relaxed);
        BIND_SHARED.forget_displayed_before_bind();
        assert!(!BIND_SHARED.sink_mailbox.post_bind_position_ok());
        assert!(!BIND_SHARED.displayed_after_bind());

        let sink = StarfishPacketSink::for_shared(test_sink, &BIND_SHARED)
            .with_display_mode(DisplayMode::Acb);
        drain_shared_into(&BIND_SHARED, &sink, &mt);
        assert_ne!(BIND_SHARED.frames.load(Ordering::Relaxed), bound_at);
        assert!(!BIND_SHARED.sink_mailbox.post_bind_position_ok());
        assert!(!BIND_SHARED.displayed_after_bind());
        assert!(!sink.display_plane_ready());

        sf_event::sf_on_event_into(
            &BIND_SHARED,
            ep,
            0,
            5_200_000_000,
            std::ptr::null(),
            EventScope::Live,
        );
        sf_event::sf_on_event_into(
            &BIND_SHARED,
            ep,
            displayed_ty,
            25,
            std::ptr::null(),
            EventScope::Live,
        );
        drain_shared_into(&BIND_SHARED, &sink, &mt);
        assert!(BIND_SHARED.sink_mailbox.post_bind_position_ok());
        assert!(BIND_SHARED.displayed_after_bind());
        assert!(sink.display_plane_ready());

        assert!(BIND_SHARED.retire_native_session(ep));
        BIND_SHARED.reset_session();
    }

    #[test]
    fn host_seam_destroys_only_with_evidence_and_latches_quarantine() {
        let _serial = plx_base::testlock::serial();
        crate::ffi_host::reset_native_lifecycle_for_test();
        crate::ffi_host::force_clocksink_for_test(true);
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        let sink = crate::ffi_host::test_sink::sink();

        let first = FEED_SHARED.begin_native_session().expect("first native epoch");
        assert_eq!(unsafe { sink.load(c"{}".as_ptr(), first) }, 1);
        assert!(unsafe { sink.callback_intercepts(&mt) } > 0);
        unsafe { sink.unload(&ReleaseTicket::issue(&mt)) };
        assert!(FEED_SHARED.native_unload_completed(first));
        assert_eq!(unsafe { sink.callback_gate_retire(&mt) }, 1);
        assert!(FEED_SHARED.retire_native_session(first));
        assert_eq!(unsafe { sink.destroy(&mt) }, 1);
        assert_eq!(unsafe { sink.ready(&mt) }, 0);

        FEED_SHARED.reset_session();
        let unproven = FEED_SHARED.begin_native_session().expect("unproven native epoch");
        assert_eq!(unsafe { sink.load(c"{}".as_ptr(), unproven) }, 1);
        crate::ffi_host::force_callback_intercepts_for_test(0);
        unsafe { sink.unload(&ReleaseTicket::issue(&mt)) };
        assert_eq!(unsafe { sink.callback_gate_retire(&mt) }, 0);
        assert!(FEED_SHARED.retire_native_session(unproven));
        unsafe { sink.quarantine(&mt) };

        FEED_SHARED.reset_session();
        let refused = FEED_SHARED.begin_native_session().expect("refused native epoch");
        assert_eq!(
            unsafe { sink.load(c"{}".as_ptr(), refused) },
            0,
            "quarantine must remain a process-long refusal",
        );
        assert!(FEED_SHARED.retire_native_session(refused));
        crate::ffi_host::reset_native_lifecycle_for_test();
        crate::ffi_host::force_clocksink_for_test(false);
        FEED_SHARED.reset_session();
    }

    #[test]
    fn a_refused_load_with_no_constructed_object_releases_its_epoch() {
        let _serial = plx_base::testlock::serial();
        crate::ffi_host::reset_native_lifecycle_for_test();
        crate::ffi_host::force_clocksink_for_test(false);
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        let sink = crate::ffi_host::test_sink::sink();
        static PLANE: PlaneOwner = PlaneOwner::new();
        fn host_test_sink() -> &'static dyn StarfishSeam {
            crate::ffi_host::test_sink::sink()
        }
        let hooks = ReleaseHooks::over(host_test_sink, &PLANE);

        let epoch = FEED_SHARED.begin_native_session().expect("native epoch");
        assert_eq!(unsafe { sink.load(c"{}".as_ptr(), epoch) }, 0);
        assert_eq!(unsafe { sink.ready(&mt) }, 0);
        assert_eq!(
            release_native_object_timed(&mt, epoch, &mut TeardownSpans::new(), &FEED_SHARED, &hooks),
            ReleaseStatus::Released,
            "the joined host Load refused before constructing any native object"
        );
        let next = FEED_SHARED
            .begin_native_session()
            .expect("an explicitly empty native seam must not quarantine subsequent attempts");
        assert!(FEED_SHARED.retire_native_session(next));
        crate::ffi_host::reset_native_lifecycle_for_test();
        FEED_SHARED.reset_session();
    }

    #[test]
    fn ready_zero_with_an_allocated_epoch_is_still_uncertain() {
        let _serial = plx_base::testlock::serial();
        crate::ffi_host::reset_native_lifecycle_for_test();
        crate::ffi_host::force_clocksink_for_test(true);
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        let sink = crate::ffi_host::test_sink::sink();
        static PLANE: PlaneOwner = PlaneOwner::new();
        fn host_test_sink() -> &'static dyn StarfishSeam {
            crate::ffi_host::test_sink::sink()
        }
        let hooks = ReleaseHooks::over(host_test_sink, &PLANE);

        let epoch = FEED_SHARED.begin_native_session().expect("native epoch");
        assert_eq!(unsafe { sink.load(c"{}".as_ptr(), epoch) }, 1);
        assert_eq!(unsafe { sink.ready(&mt) }, 1);
        crate::ffi_host::force_object_ready_for_test(false);
        assert_eq!(unsafe { sink.ready(&mt) }, 0);
        assert_eq!(
            release_native_object_timed(&mt, epoch, &mut TeardownSpans::new(), &FEED_SHARED, &hooks),
            ReleaseStatus::Quarantined,
            "ready=0 alone cannot authorize release of an allocated object"
        );
        crate::ffi_host::reset_native_lifecycle_for_test();
        crate::ffi_host::force_clocksink_for_test(false);
        FEED_SHARED.reset_session();
    }

    #[test]
    fn a_blocked_host_lifecycle_never_becomes_no_object_proof() {
        let _serial = plx_base::testlock::serial();
        crate::ffi_host::reset_native_lifecycle_for_test();
        crate::ffi_host::force_clocksink_for_test(true);
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        let sink = crate::ffi_host::test_sink::sink();
        static PLANE: PlaneOwner = PlaneOwner::new();
        fn host_test_sink() -> &'static dyn StarfishSeam {
            crate::ffi_host::test_sink::sink()
        }
        let hooks = ReleaseHooks::over(host_test_sink, &PLANE);

        let epoch = FEED_SHARED.begin_native_session().expect("native epoch");
        assert_eq!(unsafe { sink.load(c"{}".as_ptr(), epoch) }, 1);
        assert_eq!(unsafe { sink.ready(&mt) }, 1);
        unsafe { sink.quarantine(&mt) };
        assert!(crate::ffi_host::lifecycle_blocked_for_test());
        assert_eq!(unsafe { sink.ready(&mt) }, 0);
        assert_eq!(
            release_native_object_timed(&mt, epoch, &mut TeardownSpans::new(), &FEED_SHARED, &hooks),
            ReleaseStatus::Quarantined
        );
        crate::ffi_host::reset_native_lifecycle_for_test();
        crate::ffi_host::force_clocksink_for_test(false);
        FEED_SHARED.reset_session();
    }

    #[test]
    fn dts_core_receiver_open_declares_48k_stereo_pcm_in_starfish_payload() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(test_sink);
        let plan = plx_playback_contract::feed::ReceiverAudioPlan::DtsCore {
            output: "external_arc".into(),
        };
        let session = SessionOpen {
            start: Timestamp(0),
            rate_permille: RATE_NORMAL,
            video: Some(RouteVideo {
                codec: "hevc".into(),
                max_raster: (3840, 2160),
                fps: 23.976,
                bit_depth: 10,
                dovi: None,
                force_direct_play: false,
            }),
            audio: Some(RouteAudio {
                kind: RouteAudioKind::Iec61937(plan),
                codec: "dca".into(),
                channels: 6,
                atmos: false,
                pcm_is_lossy: false,
            }),
            hints: OpenHints {
                app_id: plx_base::paths::app_id().to_string(),
                with_fps: true,
                suppress_dv_node: false,
                start_paused: false,
                seek_preroll: false,
                no_audio: false,
                is_sample: false,
                force_direct_play: false,
                envelope_override: None,
                original_dv: Default::default(),
            },
        };
        assert_eq!(sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);
        let built = sink.take_open_payload().expect("OpenPayload");
        let parsed: serde_json::Value =
            serde_json::from_str(built.payload_c.to_str().expect("UTF-8")).expect("JSON");
        let contents = &parsed["args"][0]["option"]["externalStreamingInfo"]["contents"];
        assert_eq!(contents["codec"]["audio"], "PCM");
        let pcm_info = &contents["pcmInfo"];
        assert_eq!(pcm_info["format"], "S16LE");
        assert_eq!(pcm_info["channelMode"], "stereo");
        assert_eq!(pcm_info["layout"], "interleaved");
        assert_eq!(pcm_info["bitsPerSample"], 16);
        assert_eq!(pcm_info["sampleRate"], 48);
        assert!(contents.get("dtsInfo").is_none());
        let _ = sink.release(ReleaseTicket::issue(&mt));
    }

    #[test]
    fn hbr_truehd_open_declares_ac3_plus_without_pcm_and_stages_rebased_carrier_chunks() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(test_sink);
        let plan = plx_playback_contract::feed::ReceiverAudioPlan::HbrTrueHd {
            output: "external_arc".into(),
        };
        let session = SessionOpen {
            start: Timestamp(0),
            rate_permille: RATE_NORMAL,
            video: Some(RouteVideo {
                codec: "hevc".into(),
                max_raster: (3840, 2160),
                fps: 23.976,
                bit_depth: 10,
                dovi: None,
                force_direct_play: false,
            }),
            audio: Some(RouteAudio {
                kind: RouteAudioKind::Iec61937(plan),
                codec: "truehd".into(),
                channels: 8,
                atmos: false,
                pcm_is_lossy: false,
            }),
            hints: OpenHints {
                app_id: plx_base::paths::app_id().to_string(),
                with_fps: true,
                suppress_dv_node: false,
                start_paused: false,
                seek_preroll: false,
                no_audio: false,
                is_sample: false,
                force_direct_play: false,
                envelope_override: None,
                original_dv: Default::default(),
            },
        };
        assert_eq!(sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);
        let built = sink.take_open_payload().expect("OpenPayload");
        assert!(built.hbr_carrier);
        assert!(built.pcm.is_none());
        let parsed: serde_json::Value =
            serde_json::from_str(built.payload_c.to_str().expect("UTF-8")).expect("JSON");
        let contents = &parsed["args"][0]["option"]["externalStreamingInfo"]["contents"];
        assert_eq!(contents["codec"]["audio"], "AC3 PLUS");
        assert!(contents.get("pcmInfo").is_none());
        assert_eq!(sink.current_seek_mode(), SeekMode::Reload);

        crate::receiver_carrier::active_carrier().arm_with_lease(1, None);
        let chunk = vec![0x5a; plx_media_codecs::iec61937::CARRIER_BYTES];
        let au = AccessUnit {
            stream: StreamKind::Audio,
            data: &chunk,
            pts: Timestamp(0),
            duration: None,
            key: KeyKind::NotKey,
            side: AuSide::None,
        };
        assert_eq!(sink.submit(&mt, &au), Submit::Accepted);
        assert_eq!(crate::receiver_carrier::active_carrier().queued_len(), 1);
        let mut kadp = crate::receiver_carrier::LxAudRenderFeed {
            p_buffer: 0x1000,
            reserved_04: 0,
            buffer_size: crate::receiver_carrier::EXPECTED_ES_CARRIER_BYTES,
            buffer_status: 1,
            timestamp: 0,
            reserved_18: [0, 0],
            data_type: crate::receiver_carrier::ES_DATA_TYPE,
            reserved_24: 0,
        };
        let mut saw_hbr_len = 0;
        let rc = crate::receiver_carrier::active_carrier().intercept_feed(0xdead, &mut kadp, |p| {
            saw_hbr_len = p.buffer_size;
            0
        });
        assert_eq!(rc, 0);
        assert_eq!(saw_hbr_len, plx_media_codecs::iec61937::CARRIER_BYTES as u32);
        assert_eq!(crate::receiver_carrier::active_carrier().queued_len(), 0);
        crate::receiver_carrier::active_carrier().disarm();
        let _ = sink.release(ReleaseTicket::issue(&mt));
    }

    #[test]
    fn fel_abandoned_during_probe_releases_window_and_allows_next_open() {
        use std::sync::Barrier;
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        static SHARED: Shared = Shared::new();
        static PLANE: PlaneOwner = PlaneOwner::new();
        static RAW: TestVideoSink = TestVideoSink { ready: 0, ..TestVideoSink::new() };
        static PROBE: Barrier = Barrier::new(2);
        fn raw() -> &'static dyn StarfishSeam { &RAW }
        let mut sink = StarfishPacketSink::for_shared(raw, &SHARED)
            .with_open_hooks(OpenHooks { spawn_load: true, ..OpenHooks::INERT })
            .with_release_hooks(ReleaseHooks::over(raw, &PLANE));
        sink.reserve_fel = || {
            PROBE.wait();
            PROBE.wait();
            true
        };
        let mut session = plx_playback_contract::packet_sink_fake::sample_session_open();
        let video = session.video.as_mut().unwrap();
        video.codec = "hevc".into();
        video.dovi = Some(plx_playback_contract::packet_sink::DoviConfig {
            profile_id: 7, track_type: "single", encryption_type: "clear",
        });
        session.hints.original_dv = plx_playback_contract::feed::OriginalDvFacts {
            present: true, profile: 7, bl_compat: 6, el_present: true,
        };
        let ep = SHARED.begin_native_session().unwrap();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep)), OpenAnswer::Started);
        let decision = SHARED.take_fel_decision(ep).unwrap();
        PROBE.wait();
        assert!(sink.join_open_worker(true));
        let _ = sink.release(ReleaseTicket::issue(&mt));
        assert!(sink.reap_abandoned_open(&mt).is_none());
        PROBE.wait();
        let status = loop {
            if let Some(status) = sink.reap_abandoned_open(&mt) { break status; }
            std::thread::yield_now();
        };
        assert!(decision.recv().is_err());
        assert_eq!(RAW.loads.load(Ordering::Relaxed), 0);
        assert_eq!(RAW.destroyed.load(Ordering::Relaxed), 1);
        assert_eq!(status, ReleaseStatus::Released);
        let next = SHARED.begin_native_session().unwrap();
        let plain = plx_playback_contract::packet_sink_fake::sample_session_open();
        assert_eq!(sink.open(&mt, &plain, SinkEpoch(next)), OpenAnswer::Started);
        assert!(!sink.join_open_worker(false));
        assert_eq!(RAW.loads.load(Ordering::Relaxed), 1);
        // This time Load ran. With ready=0 and no proof, quarantine still applies.
        sink.prepare_release(&mt, true);
        let _ = sink.release(ReleaseTicket::issue(&mt));
        assert_eq!(sink.finish_release(&mt), Poll::Ready(ReleaseTail::Quarantined));
    }

    #[test]
    fn fel_worker_commits_the_same_profile_to_load_and_demux() {
        use plx_play_feed::shared::{await_fel, FelMode};
        use plx_playback_contract::packet_sink::DoviConfig;
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        static SHARED: Shared = Shared::new();
        static CALLER: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);
        fn accept() -> bool {
            assert_ne!(Some(std::thread::current().id()), *CALLER.lock().unwrap());
            true
        }
        *CALLER.lock().unwrap() = Some(std::thread::current().id());
        for (profile, suppress, accept_parser, expected, preserve) in [
            (Some(7), false, true, Some(7), true),
            (Some(7), false, false, Some(8), false),
            (Some(8), false, false, Some(8), false), // ConvertP7
            (None, false, false, None, false),       // Off
            (Some(7), true, false, None, false),
        ] {
            SHARED.test_force_native_idle();
            SHARED.reset_session();
            let ep = SHARED.begin_native_session().unwrap();
            let mut sink = StarfishPacketSink::for_shared(test_sink, &SHARED)
                .with_open_hooks(OpenHooks { spawn_load: true, ..OpenHooks::INERT });
            sink.reserve_fel = if accept_parser { accept } else { || false };
            let mut session = plx_playback_contract::packet_sink_fake::sample_session_open();
            let video = session.video.as_mut().unwrap();
            video.codec = "hevc".into();
            video.dovi = profile.map(|profile_id| DoviConfig {
                profile_id, track_type: "single", encryption_type: "clear",
            });
            session.hints.original_dv = plx_playback_contract::feed::OriginalDvFacts {
                present: true, profile: 7, bl_compat: 6, el_present: true,
            };
            session.hints.suppress_dv_node = suppress;
            assert_eq!(sink.open(&mt, &session, SinkEpoch(ep)), OpenAnswer::Started);
            let decision = SHARED.take_fel_decision(ep);
            assert_eq!(decision.is_some(), profile == Some(7) && !suppress);
            assert!(!sink.join_open_worker(false));
            let mode = await_fel(decision, || false).unwrap();
            assert_eq!(mode == FelMode::Preserve, preserve);
            assert_eq!(mode.convert_packets(true), !preserve);
            assert!(!mode.convert_packets(false));
            let payload = sink.take_open_payload().unwrap();
            let json: serde_json::Value = serde_json::from_slice(payload.payload_c.as_bytes()).unwrap();
            assert_eq!(json["args"][0]["option"]["externalStreamingInfo"]["contents"]["DolbyHdrInfo"]["profileId"].as_i64(), expected, "{json}");
            SHARED.retire_native_session(ep);
        }
    }

    #[test]
    fn video_only_stream_open_uses_payload_v_matching_baseline() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(test_sink);
        let session = SessionOpen {
            start: Timestamp(0),
            rate_permille: RATE_NORMAL,
            video: Some(RouteVideo {
                codec: "h264".into(),
                max_raster: (1920, 1080),
                fps: 50.0,
                bit_depth: 8,
                dovi: None,
                force_direct_play: false,
            }),
            audio: None,
            hints: OpenHints {
                app_id: plx_base::paths::app_id().to_string(),
                with_fps: true,
                suppress_dv_node: false,
                start_paused: false,
                seek_preroll: false,
                no_audio: true,
                is_sample: false,
                force_direct_play: false,
                envelope_override: None,
                original_dv: Default::default(),
            },
        };
        assert_eq!(sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);
        let built = sink.take_open_payload().expect("OpenPayload");
        assert!(built.no_audio);
        let parsed: serde_json::Value =
            serde_json::from_str(built.payload_c.to_str().expect("UTF-8")).expect("JSON");
        let option = &parsed["args"][0]["option"];
        assert_eq!(option["needAudio"], false);
        let contents = &option["externalStreamingInfo"]["contents"];
        assert_eq!(contents["codec"]["video"], "H264");
        assert!(contents["codec"].get("audio").is_none());
        let adaptive = &option["adaptiveStreaming"];
        assert_eq!(adaptive["maxFrameRate"], 50);

        let baseline = SessionOpen {
            start: Timestamp(0),
            rate_permille: RATE_NORMAL,
            video: Some(RouteVideo {
                codec: "h264".into(),
                max_raster: (1920, 1080),
                fps: 0.0,
                bit_depth: 8,
                dovi: None,
                force_direct_play: false,
            }),
            audio: None,
            hints: OpenHints {
                app_id: "@APPID@".into(),
                with_fps: true,
                suppress_dv_node: false,
                start_paused: false,
                seek_preroll: false,
                no_audio: true,
                is_sample: false,
                force_direct_play: false,
                envelope_override: None,
                original_dv: Default::default(),
            },
        };
        assert_eq!(
            crate::payload::build_stream_payload_from_session(
                &baseline,
                "H264",
                None,
                crate::payload::static_envelope(plx_play_feed::LoadVideo::H264),
            ),
            crate::payload::PAYLOAD_V
        );
        let _ = sink.release(ReleaseTicket::issue(&mt));
    }

    fn era_lines(run: impl FnOnce()) -> usize {
        plx_base::eventlog::with_private_log(|| {
            run();
            std::fs::read_to_string(plx_base::eventlog::events_log())
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("era callbacks:"))
                .count()
        })
    }

    fn open_for_era_watch(mt: &MainThread) -> StarfishPacketSink {
        let sink = StarfishPacketSink::isolated(test_sink);
        let session = SessionOpen {
            start: Timestamp(0),
            rate_permille: RATE_NORMAL,
            video: Some(RouteVideo {
                codec: "h264".into(),
                max_raster: (1920, 1080),
                fps: 24.0,
                bit_depth: 8,
                dovi: None,
                force_direct_play: false,
            }),
            audio: None,
            hints: OpenHints {
                app_id: "plx".into(),
                with_fps: false,
                suppress_dv_node: false,
                start_paused: false,
                seek_preroll: false,
                no_audio: true,
                is_sample: false,
                force_direct_play: false,
                envelope_override: None,
                original_dv: Default::default(),
            },
        };
        assert_eq!(sink.open(mt, &session, SinkEpoch(1)), OpenAnswer::Started);
        sink
    }

    /// A played session that never receives the displayed-frame counter says so, once.
    #[test]
    fn a_played_session_without_the_displayed_counter_logs_one_line() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let sink = open_for_era_watch(&mt);
        let lines = era_lines(|| {
            let mut events = Vec::new();
            for tick in 0..80u64 {
                crate::sf_event::sf_on_event_into(
                    sink.shared(),
                    1,
                    0,
                    (tick as i64) * 200_000_000,
                    std::ptr::null(),
                    plx_play_feed::shared::EventScope::Live,
                );
                events.clear();
                sink.drain_events(&mt, &mut events);
                plx_play_feed::shared::apply_events_to_shared(sink.shared(), &events);
                sink.on_begin_playback(&mt, false, false);
            }
        });
        assert!(sink.shared().dg_pos_ticks.load(Ordering::Relaxed) >= 80);
        assert_eq!(sink.shared().dg_sink_displayed_cb.load(Ordering::Relaxed), 0);
        assert_eq!(lines, 1, "a played session with no displayed counter logs exactly one line");
        let _ = sink.release(ReleaseTicket::issue(&mt));
    }

    #[test]
    fn a_session_that_receives_the_displayed_counter_logs_nothing() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let sink = open_for_era_watch(&mt);
        let displayed_ty = crate::sf_event::displayed_counter_type(plx_os::tv::device::info().major);
        let lines = era_lines(|| {
            let mut events = Vec::new();
            for tick in 0..80u64 {
                crate::sf_event::sf_on_event_into(
                    sink.shared(),
                    1,
                    0,
                    (tick as i64) * 200_000_000,
                    std::ptr::null(),
                    plx_play_feed::shared::EventScope::Live,
                );
                crate::sf_event::sf_on_event_into(
                    sink.shared(),
                    1,
                    displayed_ty,
                    5,
                    std::ptr::null(),
                    plx_play_feed::shared::EventScope::Live,
                );
                events.clear();
                sink.drain_events(&mt, &mut events);
                plx_play_feed::shared::apply_events_to_shared(sink.shared(), &events);
                sink.on_begin_playback(&mt, false, false);
            }
        });
        assert!(sink.shared().dg_sink_displayed_cb.load(Ordering::Relaxed) > 0);
        assert!(sink.shared().dg_pos_ticks.load(Ordering::Relaxed) >= 40);
        assert_eq!(lines, 0);
        let _ = sink.release(ReleaseTicket::issue(&mt));
    }

    #[test]
    fn a_session_that_has_not_played_logs_nothing() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let sink = open_for_era_watch(&mt);
        let lines = era_lines(|| {
            for _tick in 0..200u64 {
                sink.on_begin_playback(&mt, false, false);
            }
        });
        assert!(sink.shared().dg_pos_ticks.load(Ordering::Relaxed) < 25);
        assert_eq!(lines, 0);
        let _ = sink.release(ReleaseTicket::issue(&mt));
    }

    #[test]
    fn early_configure_before_load_completed_still_binds_acb_and_places_exported() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();

        // 1. DisplayMode::Acb: early configure() + even an early Priming phase must still
        // advance BindMachine on LoadCompleted -> Priming -> AcbBound -> Prepared.
        SCRIPTED_PLANE_SINK.reset(VP_ACB);
        static TEST_PLANE: PlaneOwner = PlaneOwner::new();
        TEST_PLANE.ensure_handle(
            &SCRIPTED_PLANE_SINK,
            &mt,
            PlaneHandle::Feed,
            Some(c"com.test"),
            plx_acb::plane::DEFAULT_PLAYER_TYPE,
        );
        let acb_sink = StarfishPacketSink::isolated(scripted_plane_sink)
            .with_release_hooks(ReleaseHooks::over(scripted_plane_sink, &TEST_PLANE));
        assert_eq!(acb_sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);
        let cfg = plx_playback_contract::packet_sink_fake::sample_stream_config(acb_sink.traits());
        assert_eq!(acb_sink.configure(&mt, &cfg), Verb::Ok);
        assert_eq!(acb_sink.phase(), SinkPhase::Opening);
        assert!(acb_sink.bind_is_opening());
        // Even if phase were already Priming, bind_is_opening() still drives LoadCompleted.
        acb_sink.set_phase_for_test(SinkPhase::Priming);
        acb_sink.shared().load_completed.store(true, Ordering::Release);
        acb_sink.shared().mark_native_load_returned(1, None);
        acb_sink
            .shared()
            .sink_mailbox
            .post_raw_media_id(SinkEpoch(1), std::ffi::CString::new("acb-id-1").unwrap());
        plx_play_feed::shared::drain_raw_for_epoch(acb_sink.shared(), SinkEpoch(1));
        acb_sink.on_begin_playback(&mt, false, false);
        assert_eq!(acb_sink.bind_phase(), SinkPhase::Prepared);
        assert!(SCRIPTED_PLANE_SINK
            .take_calls()
            .contains(&PlaneCall::PlaneBind));

        // 2. DisplayMode::Exported: early configure() must still run PlaceExported on LoadCompleted.
        SCRIPTED_PLANE_SINK.reset(VP_EXPORTED);
        let exported_sink = StarfishPacketSink::isolated(scripted_plane_sink)
            .with_open_hooks(OpenHooks {
                spawn_load: false,
                on_exported_window_create: || {},
            })
            .with_release_hooks(ReleaseHooks::over(scripted_plane_sink, &TEST_PLANE));
        assert_eq!(exported_sink.open(&mt, &session, SinkEpoch(2)), OpenAnswer::Started);
        assert_eq!(exported_sink.configure(&mt, &cfg), Verb::Ok);
        assert_eq!(exported_sink.phase(), SinkPhase::Opening);
        exported_sink.set_phase_for_test(SinkPhase::Priming);
        exported_sink.shared().load_completed.store(true, Ordering::Release);
        exported_sink.shared().mark_native_load_returned(2, None);
        exported_sink.on_begin_playback(&mt, false, false);
        assert_eq!(exported_sink.phase(), SinkPhase::Presenting);
        assert_eq!(exported_sink.bind_placed_src(), (1920, 1080));
        assert!(SCRIPTED_PLANE_SINK
            .take_calls()
            .iter()
            .any(|c| matches!(c, PlaneCall::PlaceWindow { sw: 1920, sh: 1080, .. })));
    }

    #[test]
    fn open_refuses_while_load_worker_is_in_flight_and_cleans_up_for_retry() {
        use std::sync::{Condvar, Mutex as StdMutex};
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };

        struct BlockingLoadSink;
        static GATE: (StdMutex<(bool, bool)>, Condvar) =
            (StdMutex::new((false, false)), Condvar::new());
        static LOADS: AtomicUsize = AtomicUsize::new(0);
        static DESTROYS: AtomicUsize = AtomicUsize::new(0);
        static LAST_EPOCH: AtomicU32 = AtomicU32::new(0);

        impl DisplaySink for BlockingLoadSink {
            fn window_mode(&self) -> c_int { VP_ACB }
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
        impl StarfishSeam for BlockingLoadSink {
            fn lacks_video_path(&self) -> bool { false }
            unsafe fn load(&self, payload: *const c_char, epoch: u32) -> c_int {
                LAST_EPOCH.store(epoch, Ordering::Release);
                let first = unsafe { std::ffi::CStr::from_ptr(payload).to_str().unwrap_or("") };
                assert!(!first.is_empty());
                if LOADS.fetch_add(1, Ordering::AcqRel) == 0 {
                    let (lock, cv) = &GATE;
                    let mut st = lock.lock().unwrap();
                    st.0 = true;
                    cv.notify_all();
                    while !st.1 {
                        st = cv.wait(st).unwrap();
                    }
                }
                1
            }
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
            unsafe fn seek(&self, _mt: &MainThread, _ms: c_long) -> c_int { 1 }
            fn feed_abi_is_cow(&self) -> bool { false }
            unsafe fn feed(&self, _mt: &MainThread, _data: *const u8, _len: u32, _pts: i64, _es: c_int) -> c_char { b'O' as c_char }
            unsafe fn unload(&self, _ticket: &ReleaseTicket) {
                let ep = LAST_EPOCH.load(Ordering::Acquire);
                if ep != 0 {
                    FEED_SHARED.with_native_session_scoped(
                        ep,
                        plx_play_feed::shared::NativeEventClass::UnloadCompleted,
                        0,
                        |scope| {
                            crate::sf_event::sf_on_event_into(
                                &FEED_SHARED,
                                ep,
                                23,
                                0,
                                std::ptr::null(),
                                scope,
                            );
                        },
                    );
                }
            }
            unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 { 0 }
            unsafe fn destroy(&self, _mt: &MainThread) -> c_int {
                DESTROYS.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn quarantine(&self, _mt: &MainThread) {}
        }

        static BLOCKING_SINK: BlockingLoadSink = BlockingLoadSink;
        static REFUSING: RefusingStarfish = RefusingStarfish(|| &BLOCKING_SINK);
        static TEST_PLANE: PlaneOwner = PlaneOwner::new();
        fn blocking_seam() -> &'static dyn StarfishSeam { &BLOCKING_SINK }
        fn spawn_unload(ticket: ReleaseTicket) -> Option<JoinHandle<()>> {
            plx_base::task::spawn("sf-unload", move || unsafe {
                BLOCKING_SINK.unload(&ticket);
            })
        }

        *GATE.0.lock().unwrap() = (false, false);
        LOADS.store(0, Ordering::Release);
        DESTROYS.store(0, Ordering::Release);

        let sink = std::sync::Arc::new(StarfishPacketSink::for_tv(
            blocking_seam,
            &REFUSING,
            &FEED_SHARED,
            OpenHooks { spawn_load: true, on_exported_window_create: || {} },
            ReleaseHooks {
                raw_sink: blocking_seam,
                plane: &TEST_PLANE,
                on_release_step: |_| {},
                on_exported_window_destroy: || {},
                spawn_unload,
            },
        ));
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        let guard1 = plx_play_feed::native_executor::NativeSessionStartGuard::arm(&FEED_SHARED)
            .expect("ep1");
        let ep1 = guard1.epoch();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep1)), OpenAnswer::Started);

        // Wait until load_thread is actively inside BlockingLoadSink::load holding payload_c.
        {
            let (lock, cv) = &GATE;
            let mut st = lock.lock().unwrap();
            while !st.0 {
                st = cv.wait(st).unwrap();
            }
        }
        let payload_before = sink.peek_open_payload_str();

        // A retry while load_th is still running must refuse Busy and keep payload intact.
        assert_eq!(
            sink.open(&mt, &session, SinkEpoch(ep1 + 1)),
            OpenAnswer::Busy
        );
        assert_eq!(sink.peek_open_payload_str(), payload_before);

        // Let first Load finish, then abort_prepared_open starts non-blocking release cleanly.
        {
            let (lock, cv) = &GATE;
            let mut st = lock.lock().unwrap();
            st.1 = true;
            cv.notify_all();
        }
        while !sink.open_worker_finished() {
            std::thread::yield_now();
        }
        let sink_dyn: std::sync::Arc<dyn PacketSink> = sink.clone();
        let pending = plx_play_feed::native_executor::abort_prepared_open(
            &mt,
            &FEED_SHARED,
            guard1,
            &sink_dyn,
        );
        while !sink.release_worker_finished() {
            std::thread::yield_now();
        }
        while matches!(sink.finish_release(&mt), Poll::Pending) {
            std::thread::yield_now();
        }
        drop(pending);
        assert_eq!(sink.phase(), SinkPhase::Idle);
        assert_eq!(DESTROYS.load(Ordering::Relaxed), 1);

        let ep3 = FEED_SHARED.begin_native_session().expect("ep3");
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep3)), OpenAnswer::Started);
        assert!(!sink.join_open_worker(false));
        let _ = sink.release(ReleaseTicket::issue(&mt));
        sink.join_release_worker();
        let _ = sink.finish_release(&mt);
        FEED_SHARED.reset_session();
    }

    #[test]
    fn abandoned_hbr_load_disarms_carrier_and_releases_lease_on_stop_and_reap() {
        use std::sync::{Condvar, Mutex as StdMutex};
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        static TEST_PLANE: PlaneOwner = PlaneOwner::new();
        fn test_seam() -> &'static dyn StarfishSeam { crate::ffi_host::test_sink::sink() }

        let sink = StarfishPacketSink::for_tv(
            test_seam,
            &REFUSING_INSTALLED,
            &FEED_SHARED,
            OpenHooks::INERT,
            ReleaseHooks::over(test_seam, &TEST_PLANE),
        );
        let ep = FEED_SHARED.begin_native_session().expect("ep");
        let mut session = plx_playback_contract::packet_sink_fake::sample_session_open();
        session.audio = Some(RouteAudio {
            kind: RouteAudioKind::Iec61937(
                plx_playback_contract::feed::ReceiverAudioPlan::HbrTrueHd {
                    output: "external_arc".into(),
                },
            ),
            codec: "truehd".into(),
            channels: 8,
            atmos: true,
            pcm_is_lossy: false,
        });
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep)), OpenAnswer::Started);

        // Simulate Load worker arming the HBR carrier and acquiring its /dev/earc_route lease,
        // then remaining blocked in firmware Load while Stop abandons it.
        let armed = sink
            .carrier
            .arm_for_load_with(ep, true, || std::fs::File::open("/dev/null"))
            .expect("arm succeeds");
        assert!(armed);
        assert!(sink.carrier.is_armed());
        assert!(sink.carrier.has_lease());

        static RELEASE_WORKER: (StdMutex<bool>, Condvar) = (StdMutex::new(false), Condvar::new());
        *RELEASE_WORKER.0.lock().unwrap() = false;
        let th = std::thread::spawn(|| {
            let (lock, cv) = &RELEASE_WORKER;
            let mut go = lock.lock().unwrap();
            while !*go {
                go = cv.wait(go).unwrap();
            }
        });
        sink.set_open_worker_for_test(th);

        // Abandoning the in-flight Load during stop must disarm and drop the lease immediately.
        assert!(sink.join_open_worker(true));
        assert!(sink.has_abandoned_open());
        assert!(!sink.carrier.is_armed());
        assert!(!sink.carrier.has_lease());
        assert_eq!(FEED_SHARED.hbr_carrier_epoch.load(Ordering::Acquire), 0);

        // Even if armed state somehow lingered until reap, reaping the abandoned Load disarms too.
        sink.carrier.arm_with_lease(ep, std::fs::File::open("/dev/null").ok());
        assert!(sink.carrier.is_armed());
        assert!(sink.carrier.has_lease());
        {
            let (lock, cv) = &RELEASE_WORKER;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let status = loop {
            if let Some(s) = sink.reap_abandoned_open(&mt) {
                break s;
            }
            std::thread::yield_now();
        };
        assert_eq!(status, ReleaseStatus::Released);
        assert!(!sink.has_abandoned_open());
        assert!(!sink.carrier.is_armed());
        assert!(!sink.carrier.has_lease());

        // Requested-but-not-yet-armed HBR Load cancelled on abandonment drops its lease on return.
        FEED_SHARED.reset_session();
        let ep2 = FEED_SHARED.begin_native_session().expect("ep2");
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep2)), OpenAnswer::Started);
        *RELEASE_WORKER.0.lock().unwrap() = false;
        let th2 = std::thread::spawn(|| {
            let (lock, cv) = &RELEASE_WORKER;
            let mut go = lock.lock().unwrap();
            while !*go {
                go = cv.wait(go).unwrap();
            }
        });
        sink.set_open_worker_for_test(th2);
        assert!(sink.join_open_worker(true));
        let armed2 = sink
            .carrier
            .arm_for_load_with(ep2, true, || std::fs::File::open("/dev/null"))
            .expect("cancelled arm returns Ok(false)");
        assert!(!armed2);
        assert!(!sink.carrier.is_armed());
        assert!(!sink.carrier.has_lease());
        {
            let (lock, cv) = &RELEASE_WORKER;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        while sink.reap_abandoned_open(&mt).is_none() {
            std::thread::yield_now();
        }
        assert!(!sink.carrier.is_armed());
        assert!(!sink.carrier.has_lease());
        FEED_SHARED.reset_session();
    }

    #[test]
    fn load_completed_before_load_returns_does_not_bind_until_load_returns() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();

        // ACB: synchronous loadCompleted during a still-running Load must NOT bind ACB or advance
        // BindMachine until the matching epoch's Load returns.
        SCRIPTED_PLANE_SINK.reset(VP_ACB);
        static TEST_PLANE: PlaneOwner = PlaneOwner::new();
        TEST_PLANE.ensure_handle(
            &SCRIPTED_PLANE_SINK,
            &mt,
            PlaneHandle::Feed,
            Some(c"com.test"),
            plx_acb::plane::DEFAULT_PLAYER_TYPE,
        );
        let acb_sink = StarfishPacketSink::isolated(scripted_plane_sink)
            .with_release_hooks(ReleaseHooks::over(scripted_plane_sink, &TEST_PLANE));
        assert_eq!(acb_sink.open(&mt, &session, SinkEpoch(10)), OpenAnswer::Started);
        acb_sink.shared().load_completed.store(true, Ordering::Release);
        acb_sink
            .shared()
            .sink_mailbox
            .post_raw_media_id(SinkEpoch(10), std::ffi::CString::new("acb-id-10").unwrap());
        plx_play_feed::shared::drain_raw_for_epoch(acb_sink.shared(), SinkEpoch(10));

        // Load has not returned yet (and a stale epoch's Load return must not satisfy epoch 10).
        assert!(acb_sink.shared().mark_native_load_returned(9, None).is_none());
        acb_sink.on_begin_playback(&mt, false, false);
        assert!(acb_sink.bind_is_opening());
        assert_eq!(acb_sink.bind_phase(), SinkPhase::Opening);
        assert!(SCRIPTED_PLANE_SINK.take_calls().is_empty());

        // Once epoch 10's Load returns, on_begin_playback advances BindMachine and binds ACB.
        assert!(acb_sink.shared().mark_native_load_returned(10, None).is_some());
        acb_sink.on_begin_playback(&mt, false, false);
        assert_eq!(acb_sink.bind_phase(), SinkPhase::Prepared);
        assert!(SCRIPTED_PLANE_SINK
            .take_calls()
            .contains(&PlaneCall::PlaneBind));

        // Exported: same invariant — PlaceWindow waits until Load returns for the active epoch.
        SCRIPTED_PLANE_SINK.reset(VP_EXPORTED);
        let exported_sink = StarfishPacketSink::isolated(scripted_plane_sink)
            .with_open_hooks(OpenHooks {
                spawn_load: false,
                on_exported_window_create: || {},
            })
            .with_release_hooks(ReleaseHooks::over(scripted_plane_sink, &TEST_PLANE));
        assert_eq!(exported_sink.open(&mt, &session, SinkEpoch(11)), OpenAnswer::Started);
        let _ = SCRIPTED_PLANE_SINK.take_calls();
        exported_sink.shared().load_completed.store(true, Ordering::Release);
        exported_sink.on_begin_playback(&mt, false, false);
        assert!(exported_sink.bind_is_opening());
        assert!(SCRIPTED_PLANE_SINK.take_calls().is_empty());

        assert!(exported_sink.shared().mark_native_load_returned(11, None).is_some());
        exported_sink.on_begin_playback(&mt, false, false);
        assert_eq!(exported_sink.phase(), SinkPhase::Presenting);
        assert!(SCRIPTED_PLANE_SINK
            .take_calls()
            .iter()
            .any(|c| matches!(c, PlaneCall::PlaceWindow { sw: 1920, sh: 1080, .. })));
    }

    #[test]
    fn stream_open_emits_load_declaration_line_matching_harness_re_load() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let sink = StarfishPacketSink::isolated(test_sink);
        let session = SessionOpen {
            start: Timestamp(0),
            rate_permille: RATE_NORMAL,
            video: Some(RouteVideo {
                codec: "hevc".into(),
                max_raster: (3840, 2160),
                fps: 23.976,
                bit_depth: 10,
                dovi: Some(plx_playback_contract::packet_sink::DoviConfig {
                    profile_id: 8,
                    track_type: "HEVC",
                    encryption_type: "none",
                }),
                force_direct_play: false,
            }),
            audio: Some(RouteAudio {
                kind: RouteAudioKind::Iec61937(
                    plx_playback_contract::feed::ReceiverAudioPlan::HbrTrueHd {
                        output: "external_arc".into(),
                    },
                ),
                codec: "truehd".into(),
                channels: 8,
                atmos: true,
                pcm_is_lossy: false,
            }),
            hints: OpenHints {
                app_id: "com.beb.plxnative".into(),
                with_fps: true,
                suppress_dv_node: false,
                start_paused: false,
                seek_preroll: false,
                no_audio: false,
                is_sample: false,
                force_direct_play: false,
                envelope_override: None,
                original_dv: plx_playback_contract::feed::OriginalDvFacts {
                    present: true,
                    profile: 8,
                    bl_compat: 1,
                    el_present: false,
                },
            },
        };
        let log_text = plx_base::eventlog::with_private_log(|| {
            assert_eq!(sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);
            std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default()
        });
        let load_line = log_text
            .lines()
            .find(|l| l.contains("load: v="))
            .expect("StarfishPacketSink::open must emit `load: v=...` matching tests/run.py::RE_LOAD");
        assert!(
            load_line.ends_with(
                r#"load: v=H265 a="AC3 PLUS" fps=23.976 dv=present:1 P8/1 el:0 atmos:1 max=3840x2160@60"#
            ),
            "unexpected load declaration line: {load_line}"
        );
        let _ = sink.release(ReleaseTicket::issue(&mt));
    }

    #[test]
    fn abort_open_sink_does_not_block_on_in_flight_load_or_async_unload_and_reaps_cleanly() {
        use std::sync::{Condvar, Mutex as StdMutex};
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };

        struct BlockedBothSink;
        static LOAD_GATE: (StdMutex<(bool, bool)>, Condvar) =
            (StdMutex::new((false, false)), Condvar::new());
        static UNLOAD_GATE: (StdMutex<(bool, bool)>, Condvar) =
            (StdMutex::new((false, false)), Condvar::new());
        static BLOCK_LOAD: AtomicBool = AtomicBool::new(true);
        static BLOCK_UNLOAD: AtomicBool = AtomicBool::new(false);
        static DESTROYS: AtomicUsize = AtomicUsize::new(0);
        static LAST_EP: AtomicU32 = AtomicU32::new(0);

        impl DisplaySink for BlockedBothSink {
            fn window_mode(&self) -> c_int { VP_ACB }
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
        impl StarfishSeam for BlockedBothSink {
            fn lacks_video_path(&self) -> bool { false }
            unsafe fn load(&self, _payload: *const c_char, epoch: u32) -> c_int {
                LAST_EP.store(epoch, Ordering::Release);
                if BLOCK_LOAD.load(Ordering::Acquire) {
                    let (lock, cv) = &LOAD_GATE;
                    let mut st = lock.lock().unwrap();
                    st.0 = true;
                    cv.notify_all();
                    while !st.1 {
                        st = cv.wait(st).unwrap();
                    }
                }
                1
            }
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
            unsafe fn seek(&self, _mt: &MainThread, _ms: c_long) -> c_int { 1 }
            fn feed_abi_is_cow(&self) -> bool { false }
            unsafe fn feed(&self, _mt: &MainThread, _data: *const u8, _len: u32, _pts: i64, _es: c_int) -> c_char { b'O' as c_char }
            unsafe fn unload(&self, _ticket: &ReleaseTicket) {
                if BLOCK_UNLOAD.load(Ordering::Acquire) {
                    let (lock, cv) = &UNLOAD_GATE;
                    let mut st = lock.lock().unwrap();
                    st.0 = true;
                    cv.notify_all();
                    while !st.1 {
                        st = cv.wait(st).unwrap();
                    }
                }
                let ep = LAST_EP.load(Ordering::Acquire);
                if ep != 0 {
                    FEED_SHARED.with_native_session_scoped(
                        ep,
                        plx_play_feed::shared::NativeEventClass::UnloadCompleted,
                        0,
                        |scope| {
                            crate::sf_event::sf_on_event_into(
                                &FEED_SHARED,
                                ep,
                                23,
                                0,
                                std::ptr::null(),
                                scope,
                            );
                        },
                    );
                }
            }
            unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 { 0 }
            unsafe fn destroy(&self, _mt: &MainThread) -> c_int {
                DESTROYS.fetch_add(1, Ordering::Relaxed);
                1
            }
            unsafe fn quarantine(&self, _mt: &MainThread) {}
        }

        static BLOCKED_SINK: BlockedBothSink = BlockedBothSink;
        static REFUSING: RefusingStarfish = RefusingStarfish(|| &BLOCKED_SINK);
        static TEST_PLANE: PlaneOwner = PlaneOwner::new();
        fn blocked_seam() -> &'static dyn StarfishSeam { &BLOCKED_SINK }
        fn spawn_unload(ticket: ReleaseTicket) -> Option<JoinHandle<()>> {
            plx_base::task::spawn("sf-unload", move || unsafe {
                BLOCKED_SINK.unload(&ticket);
            })
        }

        *LOAD_GATE.0.lock().unwrap() = (false, false);
        *UNLOAD_GATE.0.lock().unwrap() = (false, false);
        BLOCK_LOAD.store(true, Ordering::Release);
        BLOCK_UNLOAD.store(false, Ordering::Release);
        DESTROYS.store(0, Ordering::Release);

        let sink = std::sync::Arc::new(StarfishPacketSink::for_tv(
            blocked_seam,
            &REFUSING,
            &FEED_SHARED,
            OpenHooks { spawn_load: true, on_exported_window_create: || {} },
            ReleaseHooks {
                raw_sink: blocked_seam,
                plane: &TEST_PLANE,
                on_release_step: |_| {},
                on_exported_window_destroy: || {},
                spawn_unload,
            },
        ));
        let sink_dyn: std::sync::Arc<dyn PacketSink> = sink.clone();

        // Part 1: blocked Load + armed HBR carrier -> abort_prepared_open returns immediately without
        // blocking, parks abandoned_open, commits NativeSessionStartGuard (keeping ep1 Abandoned),
        // and disarms HBR carrier.
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        let guard1 = plx_play_feed::native_executor::NativeSessionStartGuard::arm(&FEED_SHARED)
            .expect("guard1");
        let ep1 = guard1.epoch();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep1)), OpenAnswer::Started);
        {
            let (lock, cv) = &LOAD_GATE;
            let mut st = lock.lock().unwrap();
            while !st.0 {
                st = cv.wait(st).unwrap();
            }
        }
        FEED_SHARED.hbr_carrier_epoch.store(ep1, Ordering::Release);
        sink.carrier.request_epoch(ep1);
        assert!(sink
            .carrier
            .arm_for_load_with(ep1, true, || std::fs::File::open("/dev/null"))
            .expect("arm"));
        assert!(sink.carrier.is_armed() && sink.carrier.has_lease());

        assert!(plx_play_feed::native_executor::abort_prepared_open(
            &mt,
            &FEED_SHARED,
            guard1,
            &sink_dyn,
        )
        .is_none());
        assert!(sink.has_abandoned_open());
        assert!(!sink.carrier.is_armed() && !sink.carrier.has_lease());
        assert_eq!(FEED_SHARED.hbr_carrier_epoch.load(Ordering::Acquire), 0);

        // Unblock Load and reap via reap_abandoned_open -> Idle & destroyed.
        {
            let (lock, cv) = &LOAD_GATE;
            let mut st = lock.lock().unwrap();
            st.1 = true;
            cv.notify_all();
        }
        while sink.reap_abandoned_open(&mt).is_none() {
            std::thread::yield_now();
        }
        assert!(!sink.has_abandoned_open());
        assert_eq!(sink.phase(), SinkPhase::Idle);
        assert_eq!(DESTROYS.load(Ordering::Relaxed), 1);

        // Part 2: finished Load + blocked Unload -> abort_prepared_open returns PendingRelease
        // keeping ep2 un-retired, open() refuses Busy, then open() finalizes once Unload finishes.
        BLOCK_LOAD.store(false, Ordering::Release);
        BLOCK_UNLOAD.store(true, Ordering::Release);
        let guard2 = plx_play_feed::native_executor::NativeSessionStartGuard::arm(&FEED_SHARED)
            .expect("guard2");
        let ep2 = guard2.epoch();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep2)), OpenAnswer::Started);
        while !sink.open_worker_finished() {
            std::thread::yield_now();
        }
        let mut pending = plx_play_feed::native_executor::abort_prepared_open(
            &mt,
            &FEED_SHARED,
            guard2,
            &sink_dyn,
        )
        .expect("async unload returns PendingRelease retaining NativeSessionStartGuard");
        {
            let (lock, cv) = &UNLOAD_GATE;
            let mut st = lock.lock().unwrap();
            while !st.0 {
                st = cv.wait(st).unwrap();
            }
        }
        assert!(FEED_SHARED.native_releasing(), "ep2 must stay in Releasing while PendingRelease is parked");
        assert!(sink.release_pending());
        assert!(!sink.release_worker_finished());
        assert_eq!(sink.phase(), SinkPhase::Releasing);
        let ep_busy = ep2 + 1;
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep_busy)), OpenAnswer::Busy);

        // Deliver UnloadCompleted *after* abort returned, then unblock Unload -> finish_release
        // completes cleanly (Idle, never Quarantined) and retry opens cleanly.
        crate::sf_event::sf_on_event(ep2, 23, 0, std::ptr::null());
        assert!(
            FEED_SHARED.native_unload_completed(ep2),
            "UnloadCompleted arriving after startup abort must match the un-retired epoch"
        );
        {
            let (lock, cv) = &UNLOAD_GATE;
            let mut st = lock.lock().unwrap();
            st.1 = true;
            cv.notify_all();
        }
        while !sink.release_worker_finished() {
            std::thread::yield_now();
        }
        BLOCK_UNLOAD.store(false, Ordering::Release);
        pending.join_returned_worker();
        assert_eq!(
            pending.packet_sink.finish_release(&mt),
            std::task::Poll::Ready(plx_playback_contract::packet_sink::ReleaseTail::Done)
        );
        drop(pending);
        assert_eq!(sink.phase(), SinkPhase::Idle);

        let guard3 = plx_play_feed::native_executor::NativeSessionStartGuard::arm(&FEED_SHARED)
            .expect("guard3 after aborted async release completed");
        let ep3 = guard3.epoch();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep3)), OpenAnswer::Started);
        guard3.commit();
        assert_eq!(DESTROYS.load(Ordering::Relaxed), 2);

        while !sink.open_worker_finished() {
            std::thread::yield_now();
        }
        let _ = sink.release(ReleaseTicket::issue(&mt));
        while !sink.release_worker_finished() {
            std::thread::yield_now();
        }
        let _ = sink.finish_release(&mt);
        FEED_SHARED.reset_session();
    }

    #[test]
    fn presentation_probe_drains_replayed_position_before_segment_play_baseline() {
        static PROBE_SHARED: Shared = Shared::new();
        struct ReplayOnFeedSink;
        impl DisplaySink for ReplayOnFeedSink {
            fn window_mode(&self) -> c_int { VP_ACB }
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
        impl StarfishSeam for ReplayOnFeedSink {
            fn lacks_video_path(&self) -> bool { false }
            unsafe fn load(&self, _payload: *const c_char, _epoch: u32) -> c_int { 1 }
            unsafe fn ready(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn is_load_completed(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn play(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn pause(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn set_volume(&self, _mt: &MainThread, _p: c_int) -> c_int { 1 }
            unsafe fn flush(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn push_eos(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn set_time_to_decode(&self, _mt: &MainThread, _position_ns: i64) -> c_int { 1 }
            unsafe fn set_content_info(&self, _mt: &MainThread, _position_ns: i64) -> c_int { 1 }
            unsafe fn send_segment(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn seek(&self, _mt: &MainThread, _ms: i64) -> c_int { 1 }
            fn feed_abi_is_cow(&self) -> bool { false }
            unsafe fn feed(&self, _mt: &MainThread, _d: *const u8, _l: u32, pts: i64, es: c_int) -> c_char {
                if es == 1 {
                    // Simulate firmware firing a pre-Play type=0 callback inside the post-seek keyframe Feed.
                    let handled = PROBE_SHARED.with_native_session(
                        1,
                        NativeEventClass::Presentation,
                        pts,
                        || {},
                    );
                    assert!(
                        handled.is_none(),
                        "PendingArm latches pre-Play position for replay when submit accepts"
                    );
                }
                b'O' as c_char
            }
            unsafe fn unload(&self, _t: &ReleaseTicket) {}
            unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int { 0 }
            unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 { 0 }
            unsafe fn destroy(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn quarantine(&self, _mt: &MainThread) {}
        }
        static REPLAY_SINK: ReplayOnFeedSink = ReplayOnFeedSink;
        fn replay_seam() -> &'static dyn StarfishSeam { &REPLAY_SINK }
        static LOCAL_PLANE: PlaneOwner = PlaneOwner::new();
        static LOCAL_REFUSING: RefusingStarfish = RefusingStarfish(replay_seam);
        fn local_noop_unload(_: ReleaseTicket) -> Option<std::thread::JoinHandle<()>> { None }

        let _serial = plx_base::testlock::serial();
        PROBE_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        let sink = std::sync::Arc::new(StarfishPacketSink::for_tv(
            replay_seam,
            &LOCAL_REFUSING,
            &PROBE_SHARED,
            OpenHooks { spawn_load: false, on_exported_window_create: || {} },
            ReleaseHooks {
                raw_sink: replay_seam,
                plane: &LOCAL_PLANE,
                on_release_step: |_| {},
                on_exported_window_destroy: || {},
                spawn_unload: local_noop_unload,
            },
        ));
        assert!(PROBE_SHARED.arm_isolated_epoch(1));
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);
        assert!(PROBE_SHARED.mark_native_load_returned(1, None).is_some());

        // Arm presentation re-arm probe for post-seek keyframe (as post-seek rebase does).
        sink.presentation_rearm_pending.store(true, Ordering::Release);
        let key_au = AccessUnit {
            stream: StreamKind::Video,
            data: &[0x00, 0x00, 0x01, 0x65],
            pts: Timestamp(5_000_000_000),
            duration: None,
            key: KeyKind::Key,
            side: AuSide::None,
        };
        assert_eq!(sink.submit(&mt, &key_au), Submit::Accepted);

        // The replayed pre-Play Position must ALREADY have been drained & applied to PROBE_SHARED
        // before try_prime snapshots the SegmentPlay baseline.
        assert_eq!(PROBE_SHARED.dg_pos_ticks.load(Ordering::Acquire), 1);
        assert_eq!(PROBE_SHARED.pres_fed.load(Ordering::Relaxed), 5_000_000_000);
        let baseline_pos_tick = PROBE_SHARED.dg_pos_ticks.load(Ordering::Acquire);
        assert_eq!(sink.start(&mt), Verb::Ok);

        // Next drain_events() has no leftover pre-Play Position to mistakenly bump pos_ticks.
        let mut after_play = Vec::new();
        sink.drain_events(&mt, &mut after_play);
        assert!(after_play.is_empty());
        assert_eq!(
            PROBE_SHARED.dg_pos_ticks.load(Ordering::Acquire),
            baseline_pos_tick,
            "stuck seek must not see pre-Play replayed Position advance the Play clock baseline"
        );

        // A genuine post-Play Position callback advances the counter beyond baseline.
        crate::sf_event::sf_on_event_into(
            &PROBE_SHARED,
            1,
            0,
            5_100_000_000,
            std::ptr::null(),
            EventScope::Live,
        );
        drain_shared_into(&PROBE_SHARED, &sink, &mt);
        assert!(PROBE_SHARED.dg_pos_ticks.load(Ordering::Acquire) > baseline_pos_tick);

        let _ = sink.release(ReleaseTicket::issue(&mt));
        let _ = sink.finish_release(&mt);
        PROBE_SHARED.reset_session();
    }

    #[test]
    fn vp_none_and_absent_acb_plane_advance_to_presenting_and_allow_eos_and_display_mode_consistency() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();

        // 1. VP_NONE maps to DisplayMode::None, advances directly to Presenting, reports
        // display_plane_ready() == true, and allows EOF end_of_stream.
        SCRIPTED_PLANE_SINK.reset(VP_NONE);
        static ABSENT_PLANE: PlaneOwner = PlaneOwner::new();
        ABSENT_PLANE.boot(plx_acb::plane::PlaneFacts::ABSENT);
        static NONE_SHARED: Shared = Shared::new();
        NONE_SHARED.reset_session();
        let ep1 = NONE_SHARED.begin_native_session().expect("ep1");
        let none_sink = StarfishPacketSink::for_tv(
            scripted_plane_sink,
            &REFUSING_INSTALLED,
            &NONE_SHARED,
            OpenHooks::INERT,
            ReleaseHooks::over(scripted_plane_sink, &ABSENT_PLANE),
        );
        assert_eq!(none_sink.display_mode(), DisplayMode::None);
        assert_eq!(none_sink.display_facts().mode_tag, "none");
        assert!(!none_sink.plane_active());
        assert!(none_sink.display_plane_ready());
        assert_eq!(none_sink.open(&mt, &session, SinkEpoch(ep1)), OpenAnswer::Started);
        assert_eq!(
            none_sink.place(
                &mt,
                Size { w: 1920, h: 1080 },
                Rect { x: 0, y: 0, w: 1920, h: 1080 },
            ),
            Verb::NoOp
        );
        NONE_SHARED.load_completed.store(true, Ordering::Release);
        assert!(NONE_SHARED.mark_native_load_returned(ep1, None).is_some());
        none_sink.on_begin_playback(&mt, false, false);
        assert_eq!(none_sink.phase(), SinkPhase::Presenting);
        assert!(none_sink.display_plane_ready());
        assert_eq!(none_sink.end_of_stream(&mt, StreamKind::Video), Verb::Ok);
        assert!(SCRIPTED_PLANE_SINK.take_calls().is_empty());
        let _ = none_sink.release(ReleaseTicket::issue(&mt));
        let _ = none_sink.finish_release(&mt);
        NONE_SHARED.reset_session();

        // 2. VP_ACB with failed AcbAPI_create (!plane_handle()) also avoids wedging in Priming.
        SCRIPTED_PLANE_SINK.reset(VP_ACB);
        let ep2 = NONE_SHARED.begin_native_session().expect("ep2");
        let acb_absent_sink = StarfishPacketSink::for_tv(
            scripted_plane_sink,
            &REFUSING_INSTALLED,
            &NONE_SHARED,
            OpenHooks::INERT,
            ReleaseHooks::over(scripted_plane_sink, &ABSENT_PLANE),
        );
        assert_eq!(acb_absent_sink.display_mode(), DisplayMode::Acb);
        assert_eq!(
            acb_absent_sink.open(&mt, &session, SinkEpoch(ep2)),
            OpenAnswer::Started
        );
        NONE_SHARED.load_completed.store(true, Ordering::Release);
        assert!(NONE_SHARED.mark_native_load_returned(ep2, None).is_some());
        acb_absent_sink.on_begin_playback(&mt, true, true);
        assert_eq!(acb_absent_sink.phase(), SinkPhase::Presenting);
        assert!(acb_absent_sink.display_plane_ready());
        assert_eq!(acb_absent_sink.end_of_stream(&mt, StreamKind::Video), Verb::Ok);
        let _ = acb_absent_sink.release(ReleaseTicket::issue(&mt));
        let _ = acb_absent_sink.finish_release(&mt);
        NONE_SHARED.reset_session();

        // 3. Overriding DisplayMode to None over a VP_EXPORTED seam keeps open, place,
        // select_seek_mode_for_open, and display_facts consistent with DisplayMode::None.
        SCRIPTED_PLANE_SINK.reset(VP_EXPORTED);
        let overridden = StarfishPacketSink::isolated(scripted_plane_sink)
            .with_display_mode(DisplayMode::None);
        assert_eq!(overridden.display_facts().mode_tag, "none");
        assert_eq!(
            overridden.open(&mt, &session, SinkEpoch(3)),
            OpenAnswer::Started
        );
        assert_eq!(
            overridden.select_seek_mode_for_open(false),
            select_seek_mode_for_sink(scripted_plane_sink(), VP_NONE, false, false)
        );
        assert_eq!(
            overridden.place(
                &mt,
                Size { w: 1920, h: 1080 },
                Rect { x: 0, y: 0, w: 1920, h: 1080 },
            ),
            Verb::NoOp
        );
        assert!(
            SCRIPTED_PLANE_SINK.take_calls().is_empty(),
            "DisplayMode::None must not create or place an exported window even on a VP_EXPORTED seam"
        );
        let _ = overridden.release(ReleaseTicket::issue(&mt));
    }

    #[test]
    fn open_payload_arc_survives_take_and_sink_drop_while_load_thread_runs() {
        use std::sync::{Condvar, Mutex as StdMutex};
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };

        struct PayloadLifetimeSink;
        static ENTERED: (StdMutex<bool>, Condvar) = (StdMutex::new(false), Condvar::new());
        static PROCEED: (StdMutex<bool>, Condvar) = (StdMutex::new(false), Condvar::new());
        static READ_AFTER_DROP: StdMutex<Option<String>> = StdMutex::new(None);
        static DONE: (StdMutex<bool>, Condvar) = (StdMutex::new(false), Condvar::new());

        impl DisplaySink for PayloadLifetimeSink {
            fn window_mode(&self) -> c_int { VP_NONE }
            fn window_id(&self) -> &'static CStr { c"" }
            unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char { std::ptr::null() }
            unsafe fn place_window(&self, _mt: &MainThread, _sw: c_int, _sh: c_int, _dx: c_int, _dy: c_int, _dw: c_int, _dh: c_int) -> c_int { 1 }
            unsafe fn destroy_window(&self, _mt: &MainThread) {}
            unsafe fn plane_create(&self, _mt: &MainThread, _app_id: *const c_char, _pt: c_int) -> c_long { 0 }
            unsafe fn plane_initialized(&self, _mt: &MainThread) -> bool { false }
            #[cfg(feature = "devtriggers")]
            unsafe fn plane_probe_dass_available(&self, _mt: &MainThread) -> bool { false }
            unsafe fn plane_media_id(&self, _mt: &MainThread, _id: *const c_char) -> c_int { 0 }
            unsafe fn plane_loaded(&self, _mt: &MainThread) -> c_int { 0 }
            #[cfg(feature = "devtriggers")]
            unsafe fn plane_probe_connect_dass(&self, _mt: &MainThread) -> c_int { 0 }
            unsafe fn plane_finish(&self, _mt: &MainThread) -> PlaneFinish { PlaneFinish::REFUSED }
            unsafe fn plane_bind(&self, _mt: &MainThread, _id: *const c_char) {}
            unsafe fn plane_send_video_data(&self, _mt: &MainThread, _si: *const c_char) -> c_int { -1 }
            unsafe fn plane_send_atmos(&self, _mt: &MainThread, _id: *const c_char) -> c_int { 0 }
            unsafe fn plane_start(&self, _mt: &MainThread, _x: c_long, _y: c_long, _w: c_long, _h: c_long) {}
            unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload { PlaneUnload::NOT_REGISTERED }
            fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> { Vec::new() }
            unsafe fn plane_pause(&self, _mt: &MainThread) {}
            unsafe fn plane_resume(&self, _mt: &MainThread) {}
        }
        impl StarfishSeam for PayloadLifetimeSink {
            fn lacks_video_path(&self) -> bool { true }
            unsafe fn load(&self, payload: *const c_char, _epoch: u32) -> c_int {
                {
                    let (lock, cv) = &ENTERED;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                }
                {
                    let (lock, cv) = &PROCEED;
                    let mut go = lock.lock().unwrap();
                    while !*go {
                        go = cv.wait(go).unwrap();
                    }
                }
                let text = unsafe { CStr::from_ptr(payload) }.to_str().unwrap().to_owned();
                *READ_AFTER_DROP.lock().unwrap() = Some(text);
                {
                    let (lock, cv) = &DONE;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                }
                1
            }
            unsafe fn ready(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn is_load_completed(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn play(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn pause(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn set_volume(&self, _mt: &MainThread, _v: c_int) -> c_int { 1 }
            unsafe fn flush(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn push_eos(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn set_time_to_decode(&self, _mt: &MainThread, _position_ns: i64) -> c_int { 1 }
            unsafe fn set_content_info(&self, _mt: &MainThread, _position_ns: i64) -> c_int { 1 }
            unsafe fn send_segment(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn seek(&self, _mt: &MainThread, _ms: i64) -> c_int { 0 }
            fn feed_abi_is_cow(&self) -> bool { false }
            unsafe fn feed(&self, _mt: &MainThread, _p: *const u8, _size: c_uint, _pts: i64, _es_data: c_int) -> c_char { b'O' as c_char }
            unsafe fn unload(&self, _owner: &ReleaseTicket) {}
            unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 { 0 }
            unsafe fn destroy(&self, _mt: &MainThread) -> c_int { 1 }
            unsafe fn quarantine(&self, _mt: &MainThread) {}
        }

        static LIFETIME_SINK: PayloadLifetimeSink = PayloadLifetimeSink;
        static LIFETIME_REFUSING: RefusingStarfish = RefusingStarfish(|| &LIFETIME_SINK);
        static LIFETIME_SHARED: Shared = Shared::new();
        static LIFETIME_PLANE: PlaneOwner = PlaneOwner::new();
        fn lifetime_seam() -> &'static dyn StarfishSeam { &LIFETIME_SINK }

        *ENTERED.0.lock().unwrap() = false;
        *PROCEED.0.lock().unwrap() = false;
        *DONE.0.lock().unwrap() = false;
        *READ_AFTER_DROP.lock().unwrap() = None;
        LIFETIME_SHARED.test_force_native_idle();
        LIFETIME_SHARED.reset_session();
        let ep = LIFETIME_SHARED.begin_native_session().expect("ep");

        let sink = StarfishPacketSink::for_tv(
            lifetime_seam,
            &LIFETIME_REFUSING,
            &LIFETIME_SHARED,
            OpenHooks {
                spawn_load: true,
                on_exported_window_create: || {},
            },
            ReleaseHooks::over(lifetime_seam, &LIFETIME_PLANE),
        );
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep)), OpenAnswer::Started);

        {
            let (lock, cv) = &ENTERED;
            let mut entered = lock.lock().unwrap();
            while !*entered {
                entered = cv.wait(entered).unwrap();
            }
        }

        // Take and drop the sink's OpenPayload AND drop the sink itself while sf_load is paused
        // before reading `payload`.
        let taken = sink.take_open_payload().expect("open_payload present");
        let expected = taken.payload_c.to_str().unwrap().to_owned();
        drop(taken);
        drop(sink);

        {
            let (lock, cv) = &PROCEED;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        {
            let (lock, cv) = &DONE;
            let mut done = lock.lock().unwrap();
            while !*done {
                done = cv.wait(done).unwrap();
            }
        }
        assert_eq!(READ_AFTER_DROP.lock().unwrap().as_deref(), Some(expected.as_str()));
        LIFETIME_SHARED.test_force_native_idle();
        LIFETIME_SHARED.reset_session();
    }

    #[test]
    fn isolated_and_non_feed_shared_sinks_do_not_leak_feed_shared_or_seek_statics() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        FEED_SHARED.test_force_native_idle();
        FEED_SHARED.reset_session();

        // Put FEED_SHARED into Releasing and set legacy global seek statics.
        let feed_ep = FEED_SHARED.begin_native_session().expect("feed_ep");
        assert!(FEED_SHARED.begin_native_release(feed_ep));
        assert!(FEED_SHARED.native_releasing());
        seek::set_seek_mode(SeekMode::Reload);
        seek::set_native_seek_refused(true);

        static OTHER_SHARED: Shared = Shared::new();
        static OTHER_REFUSING: RefusingStarfish = RefusingStarfish(scripted_plane_sink);
        OTHER_SHARED.test_force_native_idle();
        OTHER_SHARED.reset_session();
        SCRIPTED_PLANE_SINK.reset(VP_EXPORTED);

        // Unbound SinkFence and OTHER_SHARED-bound SinkFence must ignore FEED_SHARED.native_releasing().
        let unbound_fence = SinkFence::new(scripted_plane_sink, &OTHER_REFUSING);
        let bound_fence = SinkFence::for_shared(scripted_plane_sink, &OTHER_REFUSING, &OTHER_SHARED);
        assert!(!std::ptr::eq(
            unbound_fence.current() as *const dyn StarfishSeam as *const (),
            &OTHER_REFUSING as *const RefusingStarfish as *const (),
        ));
        assert!(!std::ptr::eq(
            bound_fence.current() as *const dyn StarfishSeam as *const (),
            &OTHER_REFUSING as *const RefusingStarfish as *const (),
        ));

        let other_sink = StarfishPacketSink::for_engine(scripted_plane_sink, &OTHER_SHARED, 1, false);
        let isolated_sink = StarfishPacketSink::isolated(scripted_plane_sink);
        assert_eq!(other_sink.pause(&mt), Verb::Ok);
        assert_eq!(isolated_sink.pause(&mt), Verb::Ok);
        assert_eq!(other_sink.current_seek_mode(), SeekMode::Segment);
        assert!(!other_sink.is_native_seek_refused());
        assert_eq!(isolated_sink.current_seek_mode(), SeekMode::Segment);
        assert!(!isolated_sink.is_native_seek_refused());

        // Reset global seek statics and verify mutating other_sink never writes them.
        seek::set_seek_mode(SeekMode::Segment);
        seek::set_native_seek_refused(false);
        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        assert_eq!(other_sink.open(&mt, &session, SinkEpoch(5)), OpenAnswer::Started);
        assert_eq!(other_sink.current_seek_mode(), SeekMode::NativeSeek);
        assert_eq!(seek::seek_mode(), SeekMode::Segment);
        other_sink.mark_native_seek_refused(true);
        assert!(other_sink.is_native_seek_refused());
        assert!(!seek::native_seek_refused());

        FEED_SHARED.test_force_native_idle();
        FEED_SHARED.reset_session();
        seek::set_seek_mode(SeekMode::Segment);
        seek::set_native_seek_refused(false);
        OTHER_SHARED.reset_session();
    }

    #[test]
    fn exported_open_cleans_up_mailbox_epoch_and_window_when_load_spawn_fails() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        SCRIPTED_PLANE_SINK.reset(VP_EXPORTED);
        static SPAWN_FAIL_SHARED: Shared = Shared::new();
        static SPAWN_FAIL_PLANE: PlaneOwner = PlaneOwner::new();
        static CREATED: AtomicUsize = AtomicUsize::new(0);
        static DESTROYED: AtomicUsize = AtomicUsize::new(0);
        fn count_create() {
            CREATED.fetch_add(1, Ordering::Relaxed);
        }
        fn count_destroy() {
            DESTROYED.fetch_add(1, Ordering::Relaxed);
        }
        fn refuse_spawn(_: Box<dyn FnOnce() + Send>) -> Option<JoinHandle<()>> {
            None
        }
        CREATED.store(0, Ordering::Release);
        DESTROYED.store(0, Ordering::Release);
        SPAWN_FAIL_SHARED.test_force_native_idle();
        SPAWN_FAIL_SHARED.reset_session();

        let sink = StarfishPacketSink::for_tv(
            scripted_plane_sink,
            &REFUSING_INSTALLED,
            &SPAWN_FAIL_SHARED,
            OpenHooks {
                spawn_load: true,
                on_exported_window_create: count_create,
            },
            ReleaseHooks {
                raw_sink: scripted_plane_sink,
                plane: &SPAWN_FAIL_PLANE,
                on_release_step: |_| {},
                on_exported_window_destroy: count_destroy,
                spawn_unload: |_| None,
            },
        );
        sink.set_load_spawner_for_test(refuse_spawn);

        let session = plx_playback_contract::packet_sink_fake::sample_session_open();
        assert_eq!(sink.open(&mt, &session, SinkEpoch(42)), OpenAnswer::Refused);
        assert_eq!(sink.active_epoch(), None);
        assert_eq!(SPAWN_FAIL_SHARED.sink_mailbox.current_epoch(), None);
        assert_eq!(sink.phase(), SinkPhase::Idle);
        assert!(sink.take_open_payload().is_none());
        assert_eq!(CREATED.load(Ordering::Relaxed), 1);
        assert_eq!(DESTROYED.load(Ordering::Relaxed), 1);
        assert!(SCRIPTED_PLANE_SINK.active_win.lock().unwrap().is_empty());
        assert_eq!(
            SCRIPTED_PLANE_SINK.take_calls(),
            vec![PlaneCall::CreateWindow, PlaneCall::DestroyWindow]
        );

        // Restoring the default spawner lets a subsequent open succeed cleanly.
        sink.set_load_spawner_for_test(spawn_media_load_worker);
        let ep = SPAWN_FAIL_SHARED.begin_native_session().expect("ep");
        assert_eq!(sink.open(&mt, &session, SinkEpoch(ep)), OpenAnswer::Started);
        assert!(!sink.join_open_worker(false));
        let _ = sink.release(ReleaseTicket::issue(&mt));
        let _ = sink.finish_release(&mt);
        SPAWN_FAIL_SHARED.test_force_native_idle();
        SPAWN_FAIL_SHARED.reset_session();
    }
}

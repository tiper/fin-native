//! In-crate [`PacketSink`] adapter over LG's Starfish (`VideoSink`) seam.
//!
//! `W11b-2a`: Owns the epoch-scoped event mailbox (`StarfishMailbox`) posted into by `sf_on_event`,
//! `drain_events` + `Shared` mirror application, `PacketSink::clock`, and `PacketSink::submit`
//! (including HBR `receiver_carrier` staging, `SILENT_EAC3` feeding, and `'B'` rollback).
//! `open`, `configure`, ACB bind, `seek`, and `release` continue migrating in `W11b-2b` / `W11b-2c`.
#![deny(clippy::wildcard_enum_match_arm)]

use std::collections::VecDeque;
use std::ffi::CString;
use std::ops::Deref;
use std::os::raw::c_int;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::task::Poll;
use std::time::Instant;

use plx_base::eventlog::log;
use plx_base::task::MainThread;
use plx_os::tv::sink::VideoSink;
use plx_playback_contract::packet_sink::{
    AccessUnit, BitstreamFormat, BitstreamPrefs, ClockKind, ClockSample, ConfigureTiming,
    DisplayFacts, DisplayKind, OpenAnswer, PacketSink, PictureSignal, PrerollStyle, RateSupport,
    Rect, ReleaseOutcome, ReleaseStyle, ReleaseTail, ReleaseTicket, SeekAnswer, SeekResume,
    SeekStyle, SessionOpen, SinkEpoch, SinkEvent, SinkPhase, SinkTraits, Size, StreamConfig,
    StreamKind, Submit, Timestamp, TrackSwitch, Verb,
};

use crate::feed_state::PRES_NONE;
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

/// [`PacketSink`] adapter over a Starfish [`VideoSink`] provider and a [`Shared`] mailbox.
pub struct StarfishPacketSink {
    sink: fn() -> &'static dyn VideoSink,
    shared: SharedBinding,
    carrier: &'static crate::ff::receiver_carrier::SessionCarrier,
    epoch: AtomicU32,
    hbr_carrier: bool,
    phase: Mutex<SinkPhase>,
}

impl StarfishPacketSink {
    /// Engine-scoped view used inside `native_executor` (`submit`, `clock`) where `begin_native_session`
    /// already armed `shared.starfish_mailbox` for `epoch`.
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
            epoch: AtomicU32::new(epoch),
            hbr_carrier,
            phase: Mutex::new(SinkPhase::Presenting),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_carrier(
        mut self,
        carrier: &'static crate::ff::receiver_carrier::SessionCarrier,
    ) -> Self {
        self.carrier = carrier;
        self
    }

    /// Main-thread drain view bound to whatever active epoch `shared.starfish_mailbox` currently holds.
    pub fn for_shared(sink: fn() -> &'static dyn VideoSink, shared: &'static Shared) -> Self {
        let epoch = shared.starfish_mailbox.current_epoch().map_or(0, |e| e.0);
        Self {
            sink,
            shared: SharedBinding::Static(shared),
            carrier: crate::ff::receiver_carrier::active_carrier(),
            epoch: AtomicU32::new(epoch),
            hbr_carrier: false,
            phase: Mutex::new(SinkPhase::Presenting),
        }
    }

    /// Self-contained instance with its own [`Shared`] (conformance / unit tests).
    pub fn isolated(sink: fn() -> &'static dyn VideoSink) -> Self {
        Self {
            sink,
            shared: SharedBinding::Owned(Box::new(Shared::new())),
            carrier: crate::ff::receiver_carrier::active_carrier(),
            epoch: AtomicU32::new(0),
            hbr_carrier: false,
            phase: Mutex::new(SinkPhase::Idle),
        }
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

impl PacketSink for StarfishPacketSink {
    fn traits(&self) -> &SinkTraits {
        &STARFISH_TRAITS
    }

    fn open(&self, _mt: &MainThread, _session: &SessionOpen, epoch: SinkEpoch) -> OpenAnswer {
        if epoch.0 == 0 {
            return OpenAnswer::Refused;
        }
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*phase, SinkPhase::Releasing | SinkPhase::Quarantined) {
            return OpenAnswer::Busy;
        }
        self.shared.starfish_mailbox.arm_epoch(epoch);
        self.epoch.store(epoch.0, Ordering::Release);
        *phase = SinkPhase::Opening;
        OpenAnswer::Started
    }

    fn configure(&self, _mt: &MainThread, _streams: &StreamConfig) -> Verb {
        let mut phase = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        if *phase == SinkPhase::Opening {
            *phase = SinkPhase::Priming;
        }
        Verb::Ok
    }

    fn submit(&self, mt: &MainThread, au: &AccessUnit<'_>) -> Submit {
        let es: c_int = match au.stream {
            StreamKind::Video => 1,
            StreamKind::Audio => 2,
        };
        let sink_pts = au.pts.0;
        let (reply, staged_seq) = if au.stream == StreamKind::Audio && self.hbr_carrier {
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
        if unsafe { (self.sink)().play(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn pause(&self, mt: &MainThread) -> Verb {
        if unsafe { (self.sink)().pause(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn resume(&self, mt: &MainThread) -> Verb {
        if unsafe { (self.sink)().play(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn set_volume(&self, mt: &MainThread, percent: u8) -> Verb {
        if unsafe { (self.sink)().set_volume(mt, c_int::from(percent)) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn set_rate(&self, _mt: &MainThread, _permille: i32) -> Verb {
        Verb::NoOp
    }

    fn seek(&self, _mt: &MainThread, _target: Timestamp) -> SeekAnswer {
        // W11b-2c migrates Segment / Starfish::Seek; until then, in-place callers still drive it
        // directly and neutral callers see NeedsReopen.
        SeekAnswer::NeedsReopen
    }

    fn end_of_stream(&self, mt: &MainThread, _stream: StreamKind) -> Verb {
        if unsafe { (self.sink)().push_eos(mt) } != 0 {
            Verb::Ok
        } else {
            Verb::Refused(0)
        }
    }

    fn place(&self, mt: &MainThread, src: Size, dst: Rect) -> Verb {
        let rv = unsafe {
            (self.sink)().place_window(
                mt,
                src.w as c_int,
                src.h as c_int,
                dst.x as c_int,
                dst.y as c_int,
                dst.w as c_int,
                dst.h as c_int,
            )
        };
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

    fn release(&self, _ticket: ReleaseTicket) -> ReleaseOutcome {
        self.epoch.store(0, Ordering::Release);
        self.shared.starfish_mailbox.disarm();
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = SinkPhase::Releasing;
        ReleaseOutcome::Released
    }

    fn finish_release(&self, _mt: &MainThread) -> Poll<ReleaseTail> {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = SinkPhase::Idle;
        Poll::Ready(ReleaseTail::Done)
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
pub fn drain_shared_into(shared: &Shared, sink: &StarfishPacketSink, mt: &MainThread) {
    let mut events = Vec::new();
    sink.drain_events(mt, &mut events);
    if !events.is_empty() {
        apply_events_to_shared(shared, &events);
    }
    if let Some(ep) = sink.active_epoch() {
        drain_raw_for_epoch(shared, ep);
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;
    use std::os::raw::{c_char, c_long, c_uint};
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Duration;

    use plx_os::tv::sink::{DisplaySink, PlaneCompletion, PlaneFinish, PlaneUnload, UnloadTicket};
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
        fn window_mode(&self) -> c_int { plx_os::tv::sink::VP_ACB }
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
        unsafe fn unload(&self, _owner: &UnloadTicket) {}
        unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 { 0 }
        unsafe fn destroy(&self, _mt: &MainThread) -> c_int { 1 }
        unsafe fn quarantine(&self, _mt: &MainThread) {}
    }

    static TEST_SINK: TestVideoSink = TestVideoSink::new();
    fn test_sink() -> &'static dyn VideoSink { &TEST_SINK }

    struct StarfishProbe;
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
        let _serial = plx_base::testlock::serial();
        TEST_SINK.full.store(false, Ordering::Release);
        TEST_SINK.accepted.store(0, Ordering::Release);
        run_packet_sink_conformance(
            || {
                TEST_SINK.full.store(false, Ordering::Release);
                TEST_SINK.accepted.store(0, Ordering::Release);
                StarfishPacketSink::isolated(test_sink)
            },
            &StarfishProbe,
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
            crate::shared::Stage::Streaming,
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
            crate::shared::Stage::Streaming,
            Some(bound_at),
        ));

        assert!(BIND_SHARED.retire_native_session(ep));
        BIND_SHARED.reset_session();
    }
}

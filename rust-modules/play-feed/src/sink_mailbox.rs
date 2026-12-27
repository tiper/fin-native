//! Neutral epoch-scoped [`SinkEvent`] mailbox and main-thread [`Shared`] mirror projection.

use crate::shared::{self, RefusalPath, Shared, FEED_SHARED};
use plx_base::eventlog::log;
use plx_playback_contract::packet_sink::{SinkEpoch, SinkEvent};
use std::collections::VecDeque;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static AUDIO_REBUILD_PRESENTED: OnceLock<fn()> = OnceLock::new();

/// Register the common player's audio-rebuild-presented callback once at boot.
pub fn set_audio_rebuild_presented_hook(hook: fn()) {
    let _ = AUDIO_REBUILD_PRESENTED.set(hook);
}

pub fn notify_audio_rebuild_presented() {
    if let Some(hook) = AUDIO_REBUILD_PRESENTED.get() {
        hook();
    }
}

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

/// Epoch-scoped event mailbox written by sink callbacks and drained on the main thread via
/// [`PacketSink::drain_events`].
pub struct SinkMailbox {
    inner: Mutex<MailboxInner>,
    displayed_receipt_seq: AtomicU32,
    bind_fence_active: AtomicBool,
    post_bind_position_seen: AtomicBool,
    post_bind_displayed_seen: AtomicBool,
}

impl Default for SinkMailbox {
    fn default() -> Self {
        Self::new()
    }
}

impl SinkMailbox {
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

/// Apply drained [`SinkEvent`]s onto `shared` on the main thread.
pub fn apply_events_to_shared(shared: &Shared, events: &[SinkEvent]) {
    let speed_bad = shared.applied_rate_permille.load(Ordering::Relaxed) != shared::RATE_NORMAL
        && (shared.speed_audio_verdict.load(Ordering::Relaxed) == shared::SPEED_AUDIO_BAD
            || events
                .iter()
                .any(|ev| matches!(ev, SinkEvent::SpeedAudioOk(false))));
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
                if !speed_bad {
                    shared.note_refusal_path(RefusalPath::Async);
                    shared.load_failed.store(true, Ordering::Release);
                }
            }
            SinkEvent::FirstPicture => {
                shared.seen_frame.store(true, Ordering::Relaxed);
                notify_audio_rebuild_presented();
            }
            SinkEvent::Position { media } => {
                shared.frames.fetch_add(1, Ordering::Relaxed);
                shared.seen_frame.store(true, Ordering::Relaxed);
                notify_audio_rebuild_presented();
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
                log(&format!("sink: displayed={displayed}"));
            }
            SinkEvent::Dropped { n } => {
                shared.dg_cb_count.fetch_add(1, Ordering::Relaxed);
                log(&format!("sink: dropped={n}"));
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
                log(
                    "smp: the pipeline released the video decoder (type=18 num=600) — parking the session",
                );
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
                if !shared.seen_frame.load(Ordering::Relaxed) && !speed_bad {
                    log(&format!(
                        "smp: Load refused by the pipeline before any picture (type=18 num={code}) — failing the source"
                    ));
                    shared.note_refusal_path(RefusalPath::Async);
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
            SinkEvent::Prepared { ok: false } => {
                if !speed_bad {
                    shared.load_failed.store(true, Ordering::Release);
                }
            }
            SinkEvent::Prepared { ok: true }
            | SinkEvent::Diagnostic(_, _)
            | SinkEvent::ReadyForData { .. }
            | SinkEvent::PictureRouted
            | SinkEvent::SeekReady { .. }
            | SinkEvent::SeekDone
            | SinkEvent::Underrun { .. } => {}
        }
    }
}

pub fn drain_raw_for_epoch(shared: &Shared, ep: SinkEpoch) {
    let (mid, si) = shared.sink_mailbox.take_raw_for(ep);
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

pub fn sink_mailbox_drain_for_test() {
    if let Some(ep) = FEED_SHARED.sink_mailbox.current_epoch() {
        let mut events = Vec::new();
        FEED_SHARED.sink_mailbox.drain(ep, &mut events);
        if !events.is_empty() {
            apply_events_to_shared(&FEED_SHARED, &events);
        }
        drain_raw_for_epoch(&FEED_SHARED, ep);
    }
}

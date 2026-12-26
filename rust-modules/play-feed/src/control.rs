//! The buffer-feed backend behind the contract's [`FeedControl`] and [`DriverSet`]: the player's
//! seek, Load and stop verbs reach the physical feed through this one owner of its native session
//! and its driver, and every method is the body of the function the player's adapter called
//! directly before the seam existed. A forwarding layer, except `sample`, which answers only for a
//! live session and adds the Engine's Load-side half (`FeedRaw::load`) to the mailbox sample, the
//! open, which parks the prepared open between its phases, and the stop, which keeps the
//! [`NativeStop`] in progress between its phases; the verbs, their
//! borrows and their answers are otherwise unchanged.

use crate::feed_driver::FeedDriver;
use crate::feed_pump;
use crate::feed_resources::FeedResources;
use crate::feed_state::PendingRelease;
use crate::native_executor::{
    begin_native_open, prepare_native_open, reap_abandoned_load_resource, NativePrepared,
    NativeStop, PrepareRefusal,
};
use crate::open::PhysicalOpen;
use crate::shared::{apply_events_to_shared, FEED_TX};
use crate::side_reader::SideReaderOpen;
use plx_base::task::MainThread;
use plx_playback_contract::demux::DemuxSession;
use plx_playback_contract::feed::{
    AcceptedLoadOutcome, CtorGate, DisplayFacts, DvWithdrawal, FeedCommand, FeedControl,
    FeedFacts, FeedLoad, FeedOpen, FeedSeek, FeedStop, FeedTransportAction, HoldRoute, LoadTick,
    OpenRequest, PausedSeekStep, PresentationTick, ReleaseHandoff, ResetScope, SeekPause,
    SinkPhase, StuckSeekAction, UnblockFacts, UserPauseOutcome, UserResumeOutcome,
};
use plx_playback_contract::packet_sink::SinkEpoch;
use plx_playback_contract::{
    AttemptId, BackendEvent, BackendKind, Capabilities, CommandId, DispatchResult, DriverSet,
    ExitDisposition, Failure, Operation, SourceKey,
};
use std::sync::atomic::{AtomicI32, AtomicU32};

/// The physical buffer-feed backend: the native session slot with its Load and release
/// resources, and the driver that answers the runner for it.
pub struct FeedBackend {
    resources: FeedResources,
    driver: FeedDriver,
    /// The stop in progress ([`FeedStop`]): the Engine taken out of the resources, owned through
    /// the phases. At most one exists.
    stop: Option<NativeStop>,
    /// A parked release whose `Unload` worker returned and was joined, waiting for its
    /// main-thread tail ([`FeedStop::run_release_tail`]).
    returned_release: Option<PendingRelease>,
    /// The prepared open between [`FeedOpen::open_prepare`] and [`FeedOpen::open_stage`] (or
    /// [`FeedOpen::open_abort`]): it owns the clock and native-epoch guards and side reader.
    prepared: Option<NativePrepared>,
    /// Last polled media position + timestamp for `ClockKind::Polled` sinks.
    last_polled_clock: Option<(std::time::Instant, i64)>,
    /// Pre-seek sample timestamp captured at `apply_inplace_seek_post`; cleared once a truly
    /// post-seek clock sample (or `Unknown` invalidation) arrives after `packet_sink.seek`.
    pre_seek_clock_at: Option<std::time::Instant>,
}

impl FeedBackend {
    pub fn new(resources: FeedResources) -> Self {
        Self {
            resources,
            driver: FeedDriver::new(),
            stop: None,
            returned_release: None,
            prepared: None,
            last_polled_clock: None,
            pre_seek_clock_at: None,
        }
    }

    /// The session resources, for the test fixtures that install, take and inspect an Engine.
    pub fn resources(&self) -> &FeedResources { &self.resources }

    pub fn resources_mut(&mut self) -> &mut FeedResources { &mut self.resources }

    pub(crate) fn rate_support(&self) -> plx_playback_contract::packet_sink::RateSupport {
        self.resources.sink().traits().rate
    }
}

/// The feed alone composes with the runner directly, as a URI-only set does: it answers only for
/// [`BackendKind::Feed`], and a larger composition wraps it beside the URI driver.
impl DriverSet for FeedBackend {
    type Context = MainThread;

    fn capabilities(&self, backend: BackendKind) -> Option<Capabilities> {
        (backend == BackendKind::Feed).then(|| self.driver.capabilities())
    }

    fn dispatch(&mut self, backend: BackendKind, mt: &MainThread, attempt: AttemptId,
        command: CommandId, operation: Operation) -> DispatchResult {
        if backend != BackendKind::Feed { return DispatchResult::Refused(Failure::Unavailable); }
        self.driver.dispatch(&mut self.resources, mt, attempt, command, operation)
    }

    fn poll(&mut self, mt: &MainThread) -> Vec<BackendEvent> {
        self.drain_events(mt);
        self.driver.poll(&mut self.resources)
    }

    fn discard_staged(&mut self, backend: BackendKind, mt: &MainThread, attempt: AttemptId, key: SourceKey) {
        if backend == BackendKind::Feed {
            self.driver.discard_staged(&self.resources, mt, attempt, key);
            self.resources.probe_join_mut().reset();
        }
    }

    fn exit_disposition(&self) -> ExitDisposition {
        self.driver.exit_disposition(&self.resources)
    }
}

impl FeedSeek for FeedBackend {
    fn paused_seek_step(&mut self, now: u32, route_flight: bool, claim_owns_pause: bool)
        -> PausedSeekStep {
        feed_pump::paused_seek_step(&mut self.resources, now, route_flight, claim_owns_pause)
    }

    fn stuck_seek_due(&mut self, now: u32, feed_allowed: bool, route_flight: bool, budget_ms: u32)
        -> bool {
        feed_pump::stuck_seek_due(&mut self.resources, now, feed_allowed, route_flight, budget_ms)
    }

    fn retry_stuck_seek(&mut self, now: u32, target_ns: i64, can_retry: bool) -> StuckSeekAction {
        feed_pump::retry_stuck_seek(&mut self.resources, now, target_ns, can_retry)
    }

    fn pending_seek_ready(&self, seek_reloads: bool) -> bool {
        feed_pump::pending_seek_ready(&self.resources, seek_reloads)
    }

    fn prepare_seek_pause(&mut self, mt: &MainThread) -> SeekPause {
        feed_pump::prepare_seek_pause(&mut self.resources, mt)
    }

    fn begin_seek_discontinuity(&mut self) -> bool {
        feed_pump::begin_seek_discontinuity(&mut self.resources)
    }

    fn apply_inplace_seek_pre(&mut self, mt: &MainThread, target_ns: i64, coalesced: u32) {
        feed_pump::apply_inplace_seek_pre(&mut self.resources, mt, target_ns, coalesced);
    }

    fn apply_inplace_seek_post(&mut self, target_ns: i64, now: u32) {
        self.pre_seek_clock_at = self.last_polled_clock.map(|(at, _)| at);
        feed_pump::apply_inplace_seek_post(&mut self.resources, target_ns, now);
    }
}

impl FeedLoad for FeedBackend {
    fn drain_events(&mut self, mt: &MainThread) {
        let shared = self.resources.shared();
        let sink = self.resources.packet_sink();
        let mut events = Vec::new();
        sink.drain_events(mt, &mut events);
        if !events.is_empty() {
            apply_events_to_shared(shared, &events);
            self.resources.probe_join_mut().on_sink_events(&events);
            let speed_bad = shared.applied_rate_permille.load(std::sync::atomic::Ordering::Relaxed)
                != crate::shared::RATE_NORMAL
                && shared.speed_audio_verdict.load(std::sync::atomic::Ordering::Relaxed)
                    == crate::shared::SPEED_AUDIO_BAD;
            if sink.open_completes_by_event() {
                if let Some(epoch) = self.resources.engine_epoch() {
                    if let Some(opened_ok) = events.iter().find_map(|ev| match ev {
                        plx_playback_contract::packet_sink::SinkEvent::Opened(res) => Some(res.is_ok()),
                        _ => None,
                    }) {
                        if let Some(receipt) = self.resources.take_pending_load_receipt(epoch) {
                            let elapsed_ms = if !shared.native_load_returned(epoch) {
                                shared
                                    .mark_native_load_returned(epoch, None)
                                    .map(|d| d.as_millis() as u64)
                            } else {
                                None
                            };
                            if !opened_ok && speed_bad {
                                // Speed fallback handles this open via `fall_back_from_speed`; do not
                                // fail the attempt via `LoadReceipt` -> `Failure::Backend`.
                                self.resources.cancel_load_receipt(receipt.token());
                            } else {
                                receipt.deliver(epoch, opened_ok, elapsed_ms);
                            }
                        }
                    }
                }
            }
            if !speed_bad
                && events.iter().any(|ev| {
                    matches!(
                        ev,
                        plx_playback_contract::packet_sink::SinkEvent::Opened(Err(_))
                            | plx_playback_contract::packet_sink::SinkEvent::Prepared { ok: false }
                    )
                })
            {
                self.driver.note_sink_open_failed();
            }
        }
        let (presenting, seek_gated) = self.resources.engine().map_or((false, false), |eng| {
            (
                eng.stage >= SinkPhase::Presenting,
                eng.seek_clock_gated || eng.flushed || eng.presentation_rearm_pending,
            )
        });
        if sink.traits().clock == plx_playback_contract::packet_sink::ClockKind::Polled && presenting
        {
            if seek_gated {
                if let plx_playback_contract::packet_sink::ClockSample::Known { at, .. } =
                    sink.clock()
                {
                    self.pre_seek_clock_at = Some(
                        self.pre_seek_clock_at
                            .map_or(at, |prev| prev.max(at)),
                    );
                }
            } else {
                match sink.clock() {
                plx_playback_contract::packet_sink::ClockSample::Unknown => {
                    if self.pre_seek_clock_at.take().is_some() {
                        self.last_polled_clock = None;
                    }
                }
                plx_playback_contract::packet_sink::ClockSample::Known { media, at } => {
                    let stale_pre_seek = self
                        .pre_seek_clock_at
                        .is_some_and(|prev_at| at <= prev_at);
                    if !stale_pre_seek {
                        if self.pre_seek_clock_at.take().is_some() {
                            self.last_polled_clock = None;
                        }
                        let should_tick = match self.last_polled_clock {
                            None => shared.seen_frame.load(std::sync::atomic::Ordering::Relaxed),
                            Some((prev_at, prev_media)) => {
                                media.0 != prev_media
                                    && at.saturating_duration_since(prev_at)
                                        >= std::time::Duration::from_millis(50)
                            }
                        };
                        if should_tick {
                            self.last_polled_clock = Some((at, media.0));
                            let pos_events = [
                                plx_playback_contract::packet_sink::SinkEvent::Diagnostic(
                                    "vpres_ms",
                                    crate::shared::vclock_ms().to_string(),
                                ),
                                plx_playback_contract::packet_sink::SinkEvent::Position { media },
                            ];
                            apply_events_to_shared(shared, &pos_events);
                        }
                    }
                }
            }
            }
        }
        let cfg = shared
            .probed_stream_config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(cfg) = cfg {
            self.resources.probe_join_mut().on_stream_facts(cfg);
        }
        if let Some(plx_playback_contract::packet_sink::Verb::Refused(code)) =
            self.resources.probe_join_mut().maybe_configure(&*sink, mt)
        {
            let err_events = [plx_playback_contract::packet_sink::SinkEvent::Error {
                class: plx_playback_contract::packet_sink::SinkErrorClass::Codec,
                code: i64::from(code),
            }];
            apply_events_to_shared(shared, &err_events);
            shared
                .load_failed
                .store(true, std::sync::atomic::Ordering::Release);
            self.driver.note_sink_open_failed();
        }
        let sink_phase = sink.phase();
        if let Some(eng) = self.resources.engine() {
            if eng.stage >= SinkPhase::Configuring
                && matches!(
                    sink_phase,
                    SinkPhase::Configuring
                        | SinkPhase::Priming
                        | SinkPhase::Prepared
                        | SinkPhase::Presenting
                )
            {
                eng.stage = sink_phase;
            }
        }
    }

    fn tick_load(&mut self, mt: &MainThread, now: u32, segmented_hls: bool,
        speed_deadline_ms: u32, no_audio: bool) -> LoadTick {
        self.drain_events(mt);
        feed_pump::tick_load(&mut self.resources, mt, now, segmented_hls, speed_deadline_ms, no_audio)
    }

    fn tick_presentation(&mut self, mt: &MainThread, route: HoldRoute, immersive: bool)
        -> PresentationTick {
        self.drain_events(mt);
        feed_pump::tick_presentation(&mut self.resources, mt, route, immersive)
    }

    fn ctor_gate(&mut self, mt: &MainThread) -> CtorGate {
        self.drain_events(mt);
        feed_pump::ctor_gate(&mut self.resources, mt)
    }

    /// The driver learns each verdict as the player takes it, so a Load that failed for the active
    /// attempt becomes that attempt's `Failed` observation on the runner's next poll.
    fn take_load_outcomes(&mut self) -> Vec<AcceptedLoadOutcome> {
        let mut outcomes = self.resources.take_load_outcomes();
        let shared = self.resources.shared();
        let speed_bad = shared.applied_rate_permille.load(std::sync::atomic::Ordering::Relaxed)
            != crate::shared::RATE_NORMAL
            && shared.speed_audio_verdict.load(std::sync::atomic::Ordering::Relaxed)
                == crate::shared::SPEED_AUDIO_BAD;
        if speed_bad {
            outcomes.retain(|outcome| outcome.ok);
        }
        for outcome in &outcomes {
            self.driver.note_load_outcome(outcome.attempt, outcome.ok);
        }
        outcomes
    }

    fn native_audio_stall_fired(&mut self, now: u32) -> bool {
        feed_pump::native_audio_stall_fired(&mut self.resources, now)
    }

    fn dv_landing_due(&mut self, now: u32, route_flight: bool) -> Option<DvWithdrawal> {
        feed_pump::dv_landing_due(&mut self.resources, now, route_flight)
    }

    fn note_missing_era_callback(&mut self) {
        feed_pump::note_missing_era_callback(&mut self.resources);
    }

    fn inject_refuse601(&mut self, generation: u32, preview: bool, refused_for: &AtomicU32) {
        feed_pump::inject_refuse601(&mut self.resources, generation, preview, refused_for);
    }

    fn publish_diag(&mut self, now: u32, last_frames: &AtomicI32, diag_readout_on: bool) {
        feed_pump::publish_diag(&mut self.resources, now, last_frames, diag_readout_on);
    }

    fn defer_preview_join(&mut self) -> bool { self.resources.defer_preview_join() }

    fn sample(&self) -> Option<FeedFacts> {
        self.resources.is_live().then(|| {
            let mut facts = feed_pump::native_feed_facts();
            facts.raw.load = self.resources.load_raw();
            facts.raw.seek_style = self.resources.sink().effective_seek_style();
            facts
        })
    }

    fn has_abandoned_load(&self) -> bool { self.resources.has_abandoned_load() }

    fn reap_abandoned_load(&mut self, mt: &MainThread) -> bool {
        reap_abandoned_load_resource(&mut self.resources, mt)
    }

    fn display_facts(&self) -> DisplayFacts {
        self.resources.sink().display_facts()
    }

    fn acb_ok(&self) -> bool {
        self.resources.sink().plane_active()
    }
}

impl FeedOpen for FeedBackend {
    fn open_begin(&mut self, mt: &MainThread) -> bool {
        begin_native_open(&mut self.resources, mt)
    }

    fn open_prepare(&mut self, mt: &MainThread, request: OpenRequest) -> Result<u32, Failure> {
        debug_assert!(self.prepared.is_none(), "an open is staged or aborted before the next one");
        self.last_polled_clock = None;
        self.pre_seek_clock_at = None;
        let hooks = self.resources.hooks();
        let sink = self.resources.packet_sink();
        let side_reader = Box::new(SideReaderOpen::new(request.side_reader, hooks.side_reader_job));
        let prepared = prepare_native_open(
            mt, self.resources.shared(), request.start_paused, request.seek_preroll,
            request.stream.map(PhysicalOpen::from), request.sample, request.is_h265,
            request.session_rate, side_reader, request.no_audio,
            request.dv_landing, hooks, &sink,
        ).map_err(|refusal| match refusal {
            PrepareRefusal::ClockBusy | PrepareRefusal::NativeBusy => Failure::Busy,
            PrepareRefusal::Refused => Failure::Refused,
        })?;
        let epoch = prepared.native_epoch();
        self.resources.probe_join_mut().arm(
            SinkEpoch(epoch),
            sink.traits().configure,
        );
        self.prepared = Some(prepared);
        Ok(epoch)
    }

    fn open_stage(&mut self, attempt: AttemptId, key: SourceKey, session: Box<dyn DemuxSession>)
        -> Result<(), Failure> {
        let Some(mut prepared) = self.prepared.take() else { return Err(Failure::Stale); };
        prepared.bind_demux_session(session);
        match self.driver.stage(attempt, key, prepared) {
            Ok(()) => Ok(()),
            Err(rejected) => {
                self.prepared = Some(rejected);
                Err(Failure::Busy)
            }
        }
    }

    fn open_abort(&mut self, mt: &MainThread) -> Option<ReleaseHandoff> {
        let handoff = self.prepared.take().and_then(|prepared| prepared.abort(mt)).map(|release| {
            let handoff = ReleaseHandoff {
                epoch: release.epoch(),
                at: release.handed_off_at(),
            };
            self.resources.park_release(release);
            handoff
        });
        self.resources.probe_join_mut().reset();
        handoff
    }
}

impl FeedBackend {
    fn stop_mut(&mut self) -> &mut NativeStop {
        self.stop.as_mut().expect("stop_begin ran before this phase of the stop")
    }
}

impl FeedStop for FeedBackend {
    fn stop_begin(&mut self, terminal: bool) -> Option<FeedFacts> {
        self.resources.shared().stop_hls_clock();
        let last = self.sample();
        self.stop = Some(NativeStop::take(&mut self.resources, terminal));
        last
    }

    fn stop_side_reader(&mut self, for_reload: bool) {
        self.stop_mut().stop_side_reader(for_reload);
    }

    fn stop_unblock(&mut self) -> UnblockFacts {
        let stop = self.stop_mut();
        stop.unblock_join_close();
        let load_abandoned = stop.load_abandoned();
        UnblockFacts { attempt: feed_pump::native_attempt_facts(), load_abandoned }
    }

    fn stop_report_dispatched(&mut self) { self.stop_mut().report_dispatched(); }

    fn stop_release(&mut self, mt: &MainThread, for_reload: bool) {
        let stop = self.stop.as_mut().expect("stop_begin ran before this phase of the stop");
        stop.release_and_drain(mt, &mut self.resources, for_reload);
    }

    fn stop_finish(&mut self, for_reload: bool) -> Option<ReleaseHandoff> {
        let stop = self.stop.take().expect("stop_begin ran before this phase of the stop");
        let (attempt, status) = (stop.attempt(), stop.release_status());
        let handoff = stop.finish(for_reload).map(|release| {
            let handoff = ReleaseHandoff { epoch: release.epoch(), at: release.handed_off_at() };
            self.resources.park_release(release);
            handoff
        });
        self.driver.note_release(attempt, status);
        handoff
    }

    fn reset(&mut self, scope: ResetScope, common: &mut dyn FnMut()) {
        self.resources.probe_join_mut().reset();
        self.resources.shared().reset_scoped(scope, common);
        // The transport's half of the same teardown, after the common stores (as the player ran it
        // when it reached for the transport itself): a real stop clears the viewer's Pause, the
        // preroll and the owed re-pause; a reload keeps them for the new engine.
        match scope {
            ResetScope::Stop => FEED_TX.reset(),
            ResetScope::Reload => FEED_TX.reset_for_reload(),
        }
    }

    fn take_returned_release(&mut self) -> Option<u32> {
        let mut release = self.resources.take_finished_release()?;
        release.join_returned_worker();
        let epoch = release.epoch();
        // A release the machine did not ask the tail of is dropped here, with its Engine, by the
        // next one or by the exit's leak.
        self.returned_release = Some(release);
        Some(epoch)
    }

    fn run_release_tail(&mut self, mt: &MainThread, epoch: u32) -> bool {
        use plx_playback_contract::packet_sink::ReleaseTail;
        let Some(release) = self.returned_release.take() else { return false; };
        debug_assert_eq!(release.epoch(), epoch);
        let attempt = release.attempt();
        let status = match release.packet_sink.finish_release(mt) {
            std::task::Poll::Ready(ReleaseTail::Done) => {
                plx_playback_contract::ReleaseStatus::Released
            }
            std::task::Poll::Ready(ReleaseTail::Quarantined) => {
                plx_playback_contract::ReleaseStatus::Quarantined
            }
            std::task::Poll::Pending => {
                unreachable!("take_finished_release only pops a release whose worker finished")
            }
        };
        if let Some(attempt) = attempt {
            self.driver.note_release(attempt, status);
        }
        true
    }

    fn pending_release_handoff(&self) -> Option<ReleaseHandoff> {
        self.resources.pending_release_handoff()
    }

    fn leak_for_exit(&mut self) {
        if let Some(engine) = self.resources.take() { std::mem::forget(engine); }
        if let Some(release) = self.returned_release.take() { std::mem::forget(release); }
        if let Some(release) = self.resources.take_pending_release_any() { std::mem::forget(release); }
        self.resources.sink().leak_for_exit();
    }
}

impl FeedControl for FeedBackend {
    fn command(&mut self, command: FeedCommand) {
        match command {
            FeedCommand::Seek { epoch, target_ns, display_ns } => {
                feed_pump::seek_requested(epoch, target_ns, display_ns);
            }
            FeedCommand::AbandonSeek => {
                if let Some(engine) = self.resources.engine() {
                    engine.segment_landing = None;
                }
                feed_pump::seek_abandoned();
            }
            // The take addresses the newest request it belongs to; the feed clears its copy of the
            // pending target whatever that is (a reload zeroes the feed's own epoch, and a copy
            // left armed would hold the AU gate shut).
            FeedCommand::SeekTaken { epoch: _ } => feed_pump::seek_taken(),
            FeedCommand::SeekRequeued { target_ns } => feed_pump::seek_requeued(target_ns),
            FeedCommand::ArmOpen { target_ns, disp_base, playpos_ns } => {
                feed_pump::arm_open(target_ns, disp_base, playpos_ns);
            }
            FeedCommand::CommitPaused { paused } => FEED_TX.commit_paused(paused),
            FeedCommand::BeginPausedSeek => { FEED_TX.begin_paused_seek(); }
            FeedCommand::OwnPausedSeek { target_ns } => { FEED_TX.own_paused_seek(target_ns); }
            FeedCommand::FinishSeekPreroll => FEED_TX.finish_seek_preroll(),
            FeedCommand::NoteFailure(flag) => feed_pump::note_failure(flag),
            FeedCommand::Rebase { playpos_ns, disp_base, anchor } => feed_pump::rebase(playpos_ns, disp_base, anchor),
            FeedCommand::SelectAudio { idx } => feed_pump::select_audio(idx),
            FeedCommand::BeginPlayback => {
                self.resources
                    .shared()
                    .playback_generation
                    .fetch_add(1, std::sync::atomic::Ordering::Release);
                self.resources.sink().on_new_playback();
            }
            FeedCommand::DvStandDown => feed_pump::dv_stand_down(&mut self.resources),
            FeedCommand::ViewerHoldsStartup => feed_pump::viewer_holds_startup(&mut self.resources),
            FeedCommand::SyncSideReader(want) => crate::side_reader::sync(
                want.map(|spec| (*spec).clone()), self.resources.hooks().side_reader_job),
        }
    }

    fn user_pause(&mut self, mt: &MainThread) -> UserPauseOutcome {
        feed_pump::user_pause(&mut self.resources, mt)
    }

    fn user_resume(&mut self, mt: &MainThread) -> UserResumeOutcome {
        feed_pump::user_resume(&mut self.resources, mt)
    }

    fn take_transport_action(&mut self) -> Option<FeedTransportAction> {
        self.driver.take_transport_action()
    }

    fn note_transport_result(&mut self, mt: &MainThread, action: FeedTransportAction,
        accepted: bool, native_acknowledged: bool) {
        self.driver.note_transport_result(&mut self.resources, mt, action, accepted,
            native_acknowledged);
    }

    fn restore_preroll_volume(&mut self, mt: &MainThread) {
        let Some(volume) = FEED_TX.take_preroll_volume() else { return };
        let percent = u8::try_from(volume).unwrap_or(100);
        let _ = self.resources.sink().set_volume(mt, percent);
        plx_base::eventlog::log(&format!("preroll: volume set {volume} (restored; no readback)"));
    }

    fn mirror_playstate(&mut self, mt: &MainThread, stage: SinkPhase, playing: bool) {
        self.resources
            .sink()
            .mirror_display_playstate(mt, stage, playing);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::native_executor::FeedEngineHooks;
    use crate::shared::HlsUserPause;
    use crate::shared::{FEED_SHARED, FEED_TX};

    fn mailboxes() -> FeedFacts { feed_pump::native_feed_facts() }

    const HOOKS: FeedEngineHooks = FeedEngineHooks {
        demux_transport: || unreachable!("no session, no demux"),
        load_refusal_latch: 0,
        receiver_lease_refused_latch: 0,
        receiver_seam_unavailable_latch: 0,
        side_reader_job: &NoSideJob,
        feed_clock_us: || 0,
    };

    pub(crate) fn backend() -> FeedBackend {
        let host_sink = std::sync::Arc::new(crate::host_sink::HostPacketSink::new(
            crate::host_sink::HostHooks::over(&crate::host_sink::NoFrames),
        ));
        FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, host_sink))
    }

    /// A forwarded verb gives the answer of the function it wraps: with no session installed the
    /// constructor gate is still awaiting, with no Load budget epoch to check.
    #[test]
    fn a_forwarded_verb_answers_like_the_function_it_wraps() {
        let _serial = plx_base::testlock::serial();
        // SAFETY: a host test; nothing here touches the thread-affine state the token guards.
        let mt = unsafe { MainThread::assume() };
        let mut backend = backend();
        let wrapped = feed_pump::ctor_gate(backend.resources_mut(), &mt);
        assert_eq!(wrapped, CtorGate::Awaiting { timeout: None });
        let control: &mut dyn FeedControl = &mut backend;
        assert_eq!(control.ctor_gate(&mt), wrapped);
    }

    /// With no session the sample is `None`, the Load half is the idle value and nothing defers
    /// (the sample's own gate is the session slot, which nothing here installs).
    #[test]
    fn a_feed_with_no_session_has_no_sample_and_nothing_to_defer() {
        use plx_playback_contract::feed::LoadRaw;
        let _serial = plx_base::testlock::serial();
        let mut backend = backend();
        assert_eq!(backend.resources().load_raw(), LoadRaw::IDLE);
        let control: &mut dyn FeedControl = &mut backend;
        assert!(control.sample().is_none());
        assert!(!control.defer_preview_join());
        assert!(!control.pending_seek_ready(false));
        assert!(!control.begin_seek_discontinuity());
    }

    /// **The reset is one barrier around the Feed's mirrors and the player's own stores.** The
    /// mirrors are clear when `common` runs, and `common` runs once; a reload keeps the duration
    /// the demuxer published, a stop does not.
    #[test]
    fn reset_runs_the_common_stores_after_the_mirrors_and_a_reload_keeps_the_duration() {
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = plx_base::testlock::serial();
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;
        for (scope, duration_after) in [(ResetScope::Reload, 90_000_000_000), (ResetScope::Stop, 0)] {
            FEED_SHARED.duration_ns.store(90_000_000_000, Relaxed);
            FEED_SHARED.seeking.store(true, Relaxed);
            let mut ran = 0;
            control.reset(scope, &mut || {
                ran += 1;
                assert!(!FEED_SHARED.seeking.load(Relaxed), "the mirrors are clear when common runs");
            });
            assert_eq!(ran, 1, "{scope:?}: common runs once");
            assert_eq!(FEED_SHARED.duration_ns.load(Relaxed), duration_after, "{scope:?}");
        }
        FEED_SHARED.reset_session();
    }

    /// The transport's half of a teardown is the feed's own `reset`, by scope: a real stop clears the
    /// viewer's Pause, a reload keeps it for the new engine (the player no longer reaches for the
    /// transport itself).
    #[test]
    fn reset_clears_the_transports_pause_for_a_stop_and_keeps_it_for_a_reload() {
        use std::sync::atomic::Ordering::Acquire;
        let _serial = plx_base::testlock::serial();
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;
        FEED_TX.commit_paused(true);
        control.reset(ResetScope::Reload, &mut || {});
        assert!(FEED_TX.paused.load(Acquire), "a reload keeps the viewer's Pause");
        control.reset(ResetScope::Stop, &mut || {});
        assert!(!FEED_TX.paused.load(Acquire), "a real stop clears it");
        FEED_SHARED.reset_session();
    }

    /// A fresh play advances playback_generation (`BeginPlayback`), and `FeedLoad::sample()`
    /// reports the configured sink's effective seek style.
    #[test]
    fn a_new_playback_advances_generation_and_sample_reports_sink_seek_style() {
        use plx_playback_contract::packet_sink::{SeekResume, SeekStyle};
        use std::sync::atomic::Ordering::Acquire;
        let _serial = plx_base::testlock::serial();
        let mut backend = backend();
        let before = FEED_SHARED.playback_generation.load(Acquire);
        backend.command(FeedCommand::BeginPlayback);
        assert_eq!(FEED_SHARED.playback_generation.load(Acquire), before.wrapping_add(1));
        assert_eq!(
            backend.resources().sink().effective_seek_style(),
            SeekStyle::InPlace { resume: SeekResume::SameTarget }
        );
    }

    /// `command(Seek)` makes the stores the player's `request_seek` made itself, and the sample
    /// carries what the player derives its `seeking` from: the epoch the landing reports (only
    /// once playback resumed, so a request is in flight until then), and the pipeline's own end of
    /// stream, which the request clears. `AbandonSeek` is the give-up's two stores, and the
    /// session's reset zeroes the epochs with the rest of the seek family.
    #[test]
    fn the_seek_commands_leave_the_mailboxes_as_the_players_own_stores_did() {
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        FEED_SHARED.pipeline_eos.store(true, Relaxed);
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;

        control.command(FeedCommand::Seek { epoch: 1, target_ns: 40_000_000_000, display_ns: 41_000_000_000 });
        control.command(FeedCommand::Seek { epoch: 2, target_ns: 50_000_000_000, display_ns: 50_000_000_000 });
        assert!(FEED_SHARED.seeking.load(Relaxed), "the request arms the flag the feed reads");
        assert!(!FEED_SHARED.pipeline_eos.load(Relaxed), "a seek back from the end un-ends it");
        assert_eq!(FEED_SHARED.seek_display_ns.load(Relaxed), 50_000_000_000);
        assert_eq!(FEED_TX.seek_to_ns.load(Relaxed), 50_000_000_000, "the newest target wins");
        let raw = mailboxes().raw;
        assert_eq!(raw.seek_landed_epoch, 0, "requested is not landed");
        assert!(!raw.pipeline_eos);

        control.command(FeedCommand::AbandonSeek);
        assert!(!FEED_SHARED.seeking.load(Relaxed));
        assert_eq!(FEED_SHARED.seek_display_ns.load(Relaxed), -1, "no stale frozen playhead");
        assert_eq!(FEED_TX.seek_to_ns.load(Relaxed), 50_000_000_000,
            "giving up leaves the pending target to the pump, as it always did");

        control.command(FeedCommand::Seek { epoch: 3, target_ns: 1, display_ns: 1 });
        FEED_SHARED.seek_landed_epoch
            .store(FEED_SHARED.seek_epoch.load(Relaxed), std::sync::atomic::Ordering::Release);
        assert_eq!(mailboxes().raw.seek_landed_epoch, 3, "the landing reports the newest request");
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        assert_eq!(mailboxes().raw.seek_landed_epoch, 0, "a new session has landed nothing");
        assert_eq!(FEED_SHARED.seek_epoch.load(Relaxed), 0);
    }

    /// The feed's copy of the pending seek gates feeding, and only commands write it: a take clears
    /// it whatever epoch the feed holds (a reload zeroes the feed's own, and a copy left armed would
    /// hold every AU back), and a requeue re-arms it WITHOUT being a request: the in-flight flag,
    /// the display target and the pipeline's end of stream keep the values the reload left, exactly
    /// as the pump's own re-arm stores did.
    #[test]
    fn the_take_clears_the_feed_gate_and_the_requeue_rearms_only_it() {
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;

        control.command(FeedCommand::Seek { epoch: 9, target_ns: 7_000_000_000, display_ns: 7_000_000_000 });
        assert_eq!(FEED_TX.seek_to_ns.load(Relaxed), 7_000_000_000);
        // The take names an epoch the feed does not hold (a reload zeroed it): it clears anyway.
        FEED_SHARED.seek_epoch.store(0, Relaxed);
        control.command(FeedCommand::SeekTaken { epoch: 9 });
        assert_eq!(FEED_TX.seek_to_ns.load(Relaxed), -1, "the feed gate reads no seek armed");
        control.command(FeedCommand::SeekTaken { epoch: 9 });
        assert_eq!(FEED_TX.seek_to_ns.load(Relaxed), -1, "a take with nothing armed changes nothing");

        // A reload reset the session; a newer tap is carried across it.
        FEED_SHARED.reset_session();
        FEED_TX.reset_for_reload();
        control.command(FeedCommand::SeekRequeued { target_ns: 8_000_000_000 });
        assert_eq!(FEED_TX.seek_to_ns.load(Relaxed), 8_000_000_000, "the carried target is armed again");
        assert!(!FEED_SHARED.seeking.load(Relaxed), "re-arming a target is not a request");
        assert_eq!(FEED_SHARED.seek_display_ns.load(Relaxed), -1);
        assert_eq!(FEED_SHARED.seek_epoch.load(Relaxed), 0);
        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }

    /// `ArmOpen` stores what the player's old `arm_seek` stored: the demuxer's open target, the display base
    /// and the position the HUD reads until frames land, and nothing of the pending-seek mailbox.
    #[test]
    fn arm_open_leaves_the_mailboxes_as_the_players_own_arm_did() {
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        FEED_SHARED.disp_base.store(123, Relaxed);
        FEED_SHARED.playpos_ns.store(456, Relaxed);
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;

        control.command(FeedCommand::ArmOpen {
            target_ns: 90_000_000_000, disp_base: 0, playpos_ns: 90_000_000_000,
        });
        assert_eq!(FEED_SHARED.seek_to_ns.load(Relaxed), 90_000_000_000, "the demuxer's open target");
        assert_eq!(FEED_SHARED.disp_base.load(Relaxed), 0, "direct-play reads content time");
        assert_eq!(FEED_SHARED.playpos_ns.load(Relaxed), 90_000_000_000, "instant HUD feedback");
        assert_eq!(FEED_TX.seek_to_ns.load(Relaxed), -1, "the feed gate is not the open target");
        assert!(!FEED_SHARED.seeking.load(Relaxed), "arming an open is not a seek request");

        // The three values are stored as given, each in its own cell.
        control.command(FeedCommand::ArmOpen {
            target_ns: 11_000_000_000, disp_base: 7_000_000_000, playpos_ns: 8_000_000_000,
        });
        assert_eq!(FEED_SHARED.seek_to_ns.load(Relaxed), 11_000_000_000);
        assert_eq!(FEED_SHARED.disp_base.load(Relaxed), 7_000_000_000);
        assert_eq!(FEED_SHARED.playpos_ns.load(Relaxed), 8_000_000_000);

        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }

    /// A transcode restart's `Rebase` stores the display base and the HUD position, arms no seek, and
    /// both come back in the NEXT sample (`FeedRaw::disp_base` / `playpos_ns`), which is how the
    /// player reads them now. The feed's own reset zeroes the base again, and the sample says so.
    #[test]
    fn rebase_sets_the_display_base_and_the_position_and_the_next_sample_reads_them() {
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;
        assert_eq!(mailboxes().raw.disp_base, 0);

        control.command(FeedCommand::Rebase { playpos_ns: 600_000_000_000, disp_base: 600_000_000_000, anchor: false });
        assert_eq!(FEED_SHARED.disp_base.load(Relaxed), 600_000_000_000);
        assert_eq!(FEED_SHARED.playpos_ns.load(Relaxed), 600_000_000_000);
        assert_eq!(FEED_SHARED.seek_to_ns.load(Relaxed), -1, "a rebase arms no demuxer seek");
        let raw = mailboxes().raw;
        assert_eq!((raw.disp_base, raw.playpos_ns), (600_000_000_000, 600_000_000_000));

        FEED_SHARED.reset_session();
        assert_eq!(mailboxes().raw.disp_base, 0, "the session reset is the feed's own");
        FEED_TX.reset();
    }

    /// `SelectAudio` writes the copy the demuxer reads as it opens the container, and the feed's own
    /// session reset leaves it alone: the player's choice survives a reload and is sent again.
    #[test]
    fn select_audio_sets_the_stream_the_demuxer_feeds_and_a_session_reset_keeps_it() {
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;
        control.command(FeedCommand::SelectAudio { idx: 3 });
        assert_eq!(FEED_SHARED.desired_audio_idx.load(Relaxed), 3);
        FEED_SHARED.reset_session();
        assert_eq!(FEED_SHARED.desired_audio_idx.load(Relaxed), 3, "a reload keeps the choice");
        control.command(FeedCommand::SelectAudio { idx: -1 });
        assert_eq!(FEED_SHARED.desired_audio_idx.load(Relaxed), -1);
    }

    /// The transport commands make the stores the player's own calls made: `CommitPaused` publishes
    /// the feed gate and the exact pause clock together, a preroll opens only under a Pause
    /// (`BeginPausedSeek`), the pump's seek under a Pause takes ownership of it and a later request
    /// retargets it (`OwnPausedSeek`, never below 0), and `FinishSeekPreroll` closes the preroll
    /// and the ownership with it.
    #[test]
    fn the_transport_commands_leave_the_mailboxes_as_the_players_own_stores_did() {
        use std::sync::atomic::Ordering::Acquire;
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;

        control.command(FeedCommand::BeginPausedSeek);
        assert!(!FEED_TX.seek_preroll_active(), "a feed that is not paused opens no preroll");
        control.command(FeedCommand::OwnPausedSeek { target_ns: 5 });
        assert!(FEED_TX.owned_paused_seek().is_none(), "nothing to hold: nothing owned");

        control.command(FeedCommand::CommitPaused { paused: true });
        assert!(FEED_TX.paused.load(Acquire));
        assert!(FEED_TX.pause_state_sample().paused, "the pause clock moved with the gate");
        assert!(!FEED_TX.feed_allowed(), "a paused feed feeds nothing");

        control.command(FeedCommand::OwnPausedSeek { target_ns: -7 });
        assert!(FEED_TX.seek_preroll_active(), "the pump's seek under a Pause opens the preroll");
        assert_eq!(FEED_TX.owned_paused_seek(), Some(0), "an owned target is never negative");
        assert!(FEED_TX.feed_allowed(), "the preroll lets the keyframe through");
        control.command(FeedCommand::OwnPausedSeek { target_ns: 9_000_000_000 });
        assert_eq!(FEED_TX.owned_paused_seek(), Some(9_000_000_000), "a coalesced tap retargets it");

        control.command(FeedCommand::FinishSeekPreroll);
        assert!(!FEED_TX.seek_preroll_active() && FEED_TX.owned_paused_seek().is_none());
        assert!(!FEED_TX.feed_allowed(), "the gate is shut again behind the closed preroll");

        control.command(FeedCommand::BeginPausedSeek);
        assert!(FEED_TX.seek_preroll_active(), "a caller's own preroll opens under a Pause");
        assert!(FEED_TX.owned_paused_seek().is_none(), "and stays the caller's");

        control.command(FeedCommand::CommitPaused { paused: false });
        assert!(!FEED_TX.paused.load(Acquire));
        assert!(!FEED_TX.pause_state_sample().paused);
        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }

    /// The viewer's Pause and Resume, run by the feed. With the sink refusing (the stand-in sink
    /// here), a native Pause or Play changes nothing: no transport commit, no preroll closed, and
    /// the clock transition is completed as refused so the next press can try again. A Pause the
    /// clock already holds commits without issuing anything native, and a Resume with no hold to
    /// release says so.
    #[test]
    fn a_refused_native_transition_commits_nothing_and_a_held_clock_pauses_without_one() {
        use std::sync::atomic::Ordering::Acquire;
        use plx_playback_contract::feed::{HlsPauseCompletion, UserPauseOutcome, UserResumeOutcome};
        let _serial = plx_base::testlock::serial();
        // SAFETY: a host test; nothing here touches the thread-affine state the token guards.
        let mt = unsafe { MainThread::assume() };
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;

        assert_eq!(control.user_resume(&mt), UserResumeOutcome::NoHold, "nothing is paused");
        assert_eq!(control.user_pause(&mt), UserPauseOutcome::Issued(HlsPauseCompletion::Refused));
        assert!(!FEED_TX.paused.load(Acquire), "a refused Pause never enters the transport");
        assert_eq!(control.user_pause(&mt), UserPauseOutcome::Issued(HlsPauseCompletion::Refused),
            "and leaves the clock free for the next press");

        // The viewer's Pause is accepted elsewhere (a sink that took it); the next one finds it held.
        let Some(HlsUserPause::Issue(token)) = FEED_SHARED.prepare_hls_user_pause() else {
            panic!("a running clock issues the user Pause");
        };
        assert_eq!(FEED_SHARED.complete_hls_user_pause(token, true), HlsPauseCompletion::Accepted);
        assert_eq!(control.user_pause(&mt), UserPauseOutcome::AlreadyHeld);
        assert!(FEED_TX.paused.load(Acquire), "the held clock commits the transport Paused");

        assert_eq!(control.user_resume(&mt), UserResumeOutcome::PlayRefused, "the sink refuses Play");
        assert!(FEED_TX.paused.load(Acquire), "a refused Play leaves the viewer paused");
        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }

    /// The mute a paused preroll saved is restored once by `restore_preroll_volume`, clearing it.
    #[test]
    fn the_saved_preroll_volume_is_restored_once() {
        let _serial = plx_base::testlock::serial();
        // SAFETY: a host test; nothing here touches the thread-affine state the token guards.
        let mt = unsafe { MainThread::assume() };
        FEED_TX.reset();
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;
        control.restore_preroll_volume(&mt);
        assert!(!FEED_TX.preroll_muted(), "nothing was muted");
        FEED_TX.note_preroll_muted(30);
        assert!(FEED_TX.preroll_muted());
        control.restore_preroll_volume(&mt);
        assert!(!FEED_TX.preroll_muted(), "the mute is cleared by the restore");
        control.restore_preroll_volume(&mt);
        assert!(!FEED_TX.preroll_muted());
    }

    /// The feed's request to seek again reaches the player as a numbered raw fact, together with
    /// the in-place target it aimed at, and the session's reset forgets both.
    #[test]
    fn the_sample_carries_the_requeue_and_the_in_place_target() {
        use std::sync::atomic::Ordering::{Release, Relaxed};
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let idle = mailboxes().raw;
        assert_eq!(idle.seek_requeue, plx_playback_contract::feed::SeekRequeue::NONE);
        assert_eq!(idle.seek_target_ns, None);

        FEED_SHARED.seek_target_ns.store(61_000_000_000, Relaxed);
        FEED_SHARED.seek_requeue_target.store(61_000_000_000, Relaxed);
        FEED_SHARED.seek_requeue_epoch.fetch_add(1, Release);
        let raw = mailboxes().raw;
        assert_eq!(raw.seek_target_ns, Some(61_000_000_000));
        assert_eq!(raw.seek_requeue.epoch, 1);
        assert_eq!(raw.seek_requeue.target_ns, 61_000_000_000);

        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let raw = mailboxes().raw;
        assert_eq!(raw.seek_requeue.epoch, 0, "a new session has requested nothing");
        assert_eq!(raw.seek_target_ns, None);
    }

    /// A failure the player notes is written inside the feed, in the callbacks' ordering, and
    /// comes back through the sample's flags (the readout reads nothing else), alongside the code
    /// that explains it: the flags are loaded first, so a code published before its flag is never
    /// read as 0. The session's reset takes the notes with the rest.
    #[test]
    fn a_noted_failure_returns_through_the_samples_flags() {
        use plx_playback_contract::feed::{FailureFlag, FailureFlags};
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mut backend = backend();
        let control: &mut dyn FeedControl = &mut backend;
        assert_eq!(mailboxes().raw.flags, FailureFlags::default());

        control.command(FeedCommand::NoteFailure(FailureFlag::LoadFailed));
        control.command(FeedCommand::NoteFailure(FailureFlag::LoadTimedOut));
        let raw = mailboxes().raw;
        assert!(raw.flags.load_failed && raw.flags.load_timed_out, "the notes come back as flags");
        assert!(!raw.flags.demux_io_failed && !raw.flags.demux_failed, "and only those");
        assert_eq!(mailboxes().attempt.runtime_failure,
            Some(plx_playback_contract::readout::RuntimeFailure::LoadTimeout),
            "the mapped half collapses the same flags");

        FEED_SHARED.dg_cb_err_num.store(601, Relaxed);
        FEED_SHARED.dg_http_status.store(404, Relaxed);
        control.command(FeedCommand::NoteFailure(FailureFlag::DemuxIoFailed));
        let raw = mailboxes().raw;
        assert!(raw.flags.demux_io_failed);
        assert_eq!((raw.cb_err_num, raw.http_status), (601, 404), "the codes ride the same sample");

        FEED_SHARED.reset_session();
        assert_eq!(mailboxes().raw.flags, FailureFlags::default(), "a reset retires the notes");
        assert_eq!(mailboxes().raw.cb_err_num, 0);
    }

    /// The pipeline's decoder revocations and native-audio refusals are COUNTS the feed keeps for
    /// the session: each callback adds one, the sample carries the count, the session's reset zeroes it.
    #[test]
    fn the_sample_counts_the_one_shot_edges_and_a_reset_zeroes_them() {
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        assert_eq!((mailboxes().raw.decoder_revocations, mailboxes().raw.native_audio_refusals), (0, 0));
        FEED_SHARED.raise_decoder_revoked();
        FEED_SHARED.raise_decoder_revoked();
        FEED_SHARED.raise_native_audio_refused();
        let raw = mailboxes().raw;
        assert_eq!((raw.decoder_revocations, raw.native_audio_refusals), (2, 1));
        FEED_SHARED.reset_session();
        let raw = mailboxes().raw;
        assert_eq!((raw.decoder_revocations, raw.native_audio_refusals), (0, 0));
    }

    /// The read-out's feed-written values ride the sample, each from the mailbox of its own name
    /// (every one given a different value, so a swapped pair fails), and the session's reset returns
    /// the whole set to `FeedDiag::IDLE`: the value the read-out showed from the mailboxes after a
    /// stop or a reload, `place_rv` included (`i32::MIN`, not 0).
    #[test]
    fn the_sample_carries_the_readouts_mailboxes_and_a_reset_returns_them_to_idle() {
        use plx_playback_contract::feed::FeedDiag;
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        crate::native_executor::reset_fed_counters();
        crate::ff::store_pushed_any(false);
        assert_eq!(mailboxes().raw.diag, FeedDiag::IDLE, "a fresh session reads the idle set");

        FEED_SHARED.dg_place_rv.store(-3, Relaxed);
        FEED_SHARED.dg_placed_w.store(3840, Relaxed);
        FEED_SHARED.dg_placed_h.store(2160, Relaxed);
        FEED_SHARED.load_completed.store(true, Relaxed);
        FEED_SHARED.dg_cb_count.store(41, Relaxed);
        FEED_SHARED.dg_aq_video.store(9_000_001, Relaxed);
        FEED_SHARED.dg_aq_audio.store(9_000_002, Relaxed);
        FEED_SHARED.dg_fed_v_pts.store(10_400_000_000, Relaxed);
        FEED_SHARED.dg_fed_a_pts.store(10_300_000_000, Relaxed);
        FEED_SHARED.dg_load_v.store(2, Relaxed);
        FEED_SHARED.dg_load_a.store(5, Relaxed);
        FEED_SHARED.dg_feed_state.store(4, Relaxed);
        FEED_SHARED.dg_cb_err.store(18, Relaxed);
        FEED_SHARED.dg_cb_err_at.store(7, Relaxed);
        FEED_SHARED.dg_net_rx.store(13_000_000, Relaxed);
        FEED_SHARED.dg_load_at.store(4_200, Relaxed);
        FEED_SHARED.dg_frame_at.store(5_300, Relaxed);
        FEED_SHARED.video_fps_milli.store(23_976, Relaxed);
        crate::native_executor::store_fed_totals(5_000, 4_800);
        crate::ff::store_pushed_any(true);
        assert_eq!(mailboxes().raw.diag, FeedDiag {
            place_rv: -3, placed_w: 3840, placed_h: 2160, load_completed: true, cb_count: 41,
            aq_video: 9_000_001, aq_audio: 9_000_002, fed_v_pts: 10_400_000_000,
            fed_a_pts: 10_300_000_000, load_v: 2, load_a: 5, feed_state: 4, cb_err: 18, cb_err_at: 7,
            net_rx: 13_000_000, load_at: 4_200, frame_at: 5_300, video_fps_milli: 23_976,
            fed_v: 5_000, fed_a: 4_800, pushed_any: true,
        });

        FEED_SHARED.reset_session();
        crate::native_executor::reset_fed_counters();
        crate::ff::store_pushed_any(false);
        assert_eq!(mailboxes().raw.diag, FeedDiag::IDLE, "a stop or a reload returns the whole set");
    }

    /// The audio the demuxer feeds natively rides the sample (the player reads it from there, not
    /// from the demuxer's cell), and a new session forgets it.
    #[test]
    fn the_sample_carries_the_audio_the_demuxer_feeds_natively() {
        use plx_playback_contract::feed::NativeAudio;
        let _serial = plx_base::testlock::serial();
        crate::native_audio::reset();
        assert_eq!(mailboxes().raw.native_audio, None, "nothing fed natively yet");
        crate::native_audio::publish_fed(crate::native_audio::Kind::Opus, 6);
        assert_eq!(mailboxes().raw.native_audio, Some(NativeAudio { codec: "opus", channels: 6 }));
        crate::native_audio::reset();
        assert_eq!(mailboxes().raw.native_audio, None, "a new session forgets it");
    }

    /// The side reader's caption runner for tests that never start a reader.
    struct NoSideJob;

    impl plx_playback_contract::subtitle::SideReaderJobPort for NoSideJob {
        fn read_once(
            &self, _: &plx_playback_contract::subtitle::ReadCfg, _: &std::sync::Arc<crate::side_reader::SideStop>,
            _: &plx_playback_contract::subtitle::Anchor, _: &mut Option<i64>, _: &dyn Fn(i64) -> i64,
            _: &dyn Fn() -> i64, _: &dyn Fn() -> (i64, i64),
            _: &dyn Fn() -> plx_playback_contract::subtitle::CaptionRetention, _: &dyn Fn(i64), _: &dyn Fn(i64),
        ) -> crate::side_reader::RunEnd { crate::side_reader::RunEnd::Stopped }
        fn desired_sub_idx(&self) -> i32 { -1 }
        fn request_subtitle(&self, _: i32) {}
        fn clear_bitmaps(&self) {}
    }

    /// A local-sample open: it needs no stream, no demux session and no device.
    fn sample_request() -> OpenRequest {
        OpenRequest {
            start_paused: false, seek_preroll: false, stream: None,
            sample: Some(Box::new(crate::feed_state::SampleBuf::new(Vec::new(), Vec::new()))),
            is_h265: false, session_rate: crate::shared::RATE_NORMAL, requested_rate: 1000,
            no_audio: true, side_reader: Default::default(),
            dv_landing: plx_playback_contract::feed::DvLandingPlan::INERT,
        }
    }

    /// A start lost between `open_prepare` and `open_stage` (the route reducer refused the attempt
    /// claim) aborts its parked open: the prepared open owns the clock and native-epoch guards, so
    /// without the abort the next start would be refused as an overlapping one, and with it the
    /// next start prepares.
    #[test]
    fn a_start_lost_after_open_prepare_aborts_and_the_next_open_prepares() {
        let _serial = plx_base::testlock::serial();
        // SAFETY: a host test; nothing here touches the thread-affine state the token guards.
        let mt = unsafe { MainThread::assume() };
        let mut backend = backend();
        assert!(backend.open_begin(&mt));
        backend.open_prepare(&mt, sample_request()).expect("the first open prepares");
        backend.open_abort(&mt);
        assert!(backend.open_begin(&mt));
        let epoch = backend.open_prepare(&mt, sample_request())
            .expect("the guards of the lost start were released, so the next start prepares");
        assert!(epoch > 0);
        backend.open_abort(&mt);
    }

    #[test]
    fn the_backend_is_a_feed_only_driver_set_that_is_idle_without_a_session() {
        let _serial = plx_base::testlock::serial();
        // SAFETY: a host test; nothing here touches the thread-affine state the token guards.
        let mt = unsafe { MainThread::assume() };
        let mut backend = backend();
        assert!(backend.capabilities(BackendKind::Feed).is_some_and(|caps| caps.packet_feed));
        assert_eq!(backend.capabilities(BackendKind::Uri), None);
        assert!(backend.poll(&mt).is_empty());
        assert_eq!(backend.exit_disposition(), ExitDisposition::Clean);
        backend.discard_staged(BackendKind::Feed, &mt, AttemptId::new(1, 1), SourceKey::new(1));
        assert_eq!(backend.take_transport_action(), None);
    }

    #[test]
    fn host_packet_sink_emits_presented_observation_on_first_picture() {
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use plx_playback_contract::packet_sink::{
            AccessUnit, AuSide, KeyKind, PacketSink, StreamKind, Submit, Timestamp,
        };
        use plx_playback_contract::{
            DriverEvent, Fidelity, Observation, Requirements, SourceKind, StopReason, TrackChoice,
        };
        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }

        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        let host_sink = std::sync::Arc::new(crate::host_sink::HostPacketSink::new(
            crate::host_sink::HostHooks::over(&crate::host_sink::NoFrames),
        ));
        let mut backend = FeedBackend::new(FeedResources::with_packet_sink(
            &FEED_SHARED,
            &HOOKS,
            host_sink.clone(),
        ));
        let attempt = AttemptId::new(1, 1);
        let key = SourceKey::new(1);
        assert!(backend.open_begin(&mt));
        let epoch = backend.open_prepare(&mt, sample_request()).expect("open prepares");
        let session = FeedDemuxSession::capture(
            attempt,
            epoch,
            DemuxMediaHooks {
                exit_latch: |_| 0,
                replace_track_names: |n| n,
            },
            |_| NoSub,
        );
        backend
            .open_stage(attempt, key, session)
            .expect("open stages");
        let requirements = Requirements {
            source: SourceKind::PacketFeed,
            video: Fidelity::Exact,
            audio: Fidelity::Exact,
            audio_track: TrackChoice::Unspecified,
            subtitle_track: TrackChoice::Off,
        };
        assert_eq!(
            backend.dispatch(
                BackendKind::Feed,
                &mt,
                attempt,
                CommandId::for_test(1),
                Operation::Start {
                    source: key,
                    requirements,
                },
            ),
            DispatchResult::Queued
        );
        let _ = backend.tick_load(&mt, 0, false, 0, true);
        let _ = backend.poll(&mt);

        // Submit one video AU and start HostPacketSink -> SinkEvent::FirstPicture surfaces on poll.
        let au = AccessUnit {
            stream: StreamKind::Video,
            data: &[0x00, 0x00, 0x00, 0x01, 0x65, 0x88],
            pts: Timestamp(0),
            duration: Some(std::time::Duration::from_millis(33)),
            key: KeyKind::Key,
            side: AuSide::None,
        };
        assert_eq!(host_sink.submit(&mt, &au), Submit::Accepted);
        assert_eq!(
            host_sink.start(&mt),
            plx_playback_contract::packet_sink::Verb::Ok
        );
        let events = backend.poll(&mt);
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                BackendEvent {
                    backend: BackendKind::Feed,
                    event: DriverEvent::Observation {
                        observation: Observation::Presented,
                        ..
                    }
                }
            )),
            "expected Observation::Presented on HostPacketSink FirstPicture: {events:?}"
        );

        let _ = backend.dispatch(
            BackendKind::Feed,
            &mt,
            attempt,
            CommandId::for_test(2),
            Operation::Stop(StopReason::Stop),
        );
        let control: &mut dyn FeedControl = &mut backend;
        control.stop_begin(true);
        control.stop_side_reader(false);
        control.stop_unblock();
        control.stop_report_dispatched();
        control.stop_release(&mt, false);
        assert!(control.stop_finish(false).is_none());
        FEED_SHARED.reset_session();
    }

    #[test]
    fn polled_clock_ticks_update_vpres_stamps_alongside_playpos() {
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::packet_sink::{
            AccessUnit, AuSide, KeyKind, PacketSink, StreamKind, Submit, Timestamp,
        };
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use plx_playback_contract::{
            Fidelity, Requirements, SourceKind, StopReason, TrackChoice,
        };
        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }

        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        let host_sink = std::sync::Arc::new(crate::host_sink::HostPacketSink::new(
            crate::host_sink::HostHooks::over(&crate::host_sink::NoFrames),
        ));
        let mut backend = FeedBackend::new(FeedResources::with_packet_sink(
            &FEED_SHARED,
            &HOOKS,
            host_sink.clone(),
        ));
        let attempt = AttemptId::new(1, 2);
        let key = SourceKey::new(2);
        assert!(backend.open_begin(&mt));
        let epoch = backend.open_prepare(&mt, sample_request()).expect("open prepares");
        let session = FeedDemuxSession::capture(
            attempt,
            epoch,
            DemuxMediaHooks {
                exit_latch: |_| 0,
                replace_track_names: |n| n,
            },
            |_| NoSub,
        );
        backend
            .open_stage(attempt, key, session)
            .expect("open stages");
        let requirements = Requirements {
            source: SourceKind::PacketFeed,
            video: Fidelity::Exact,
            audio: Fidelity::Exact,
            audio_track: TrackChoice::Unspecified,
            subtitle_track: TrackChoice::Off,
        };
        assert_eq!(
            backend.dispatch(
                BackendKind::Feed,
                &mt,
                attempt,
                CommandId::for_test(1),
                Operation::Start {
                    source: key,
                    requirements,
                },
            ),
            DispatchResult::Queued
        );
        let _ = backend.tick_load(&mt, 0, false, 0, true);
        let _ = backend.poll(&mt);

        // Submit video AUs up to 120 ms, start clock, and poll twice across >50 ms so polled clock ticks.
        let au = AccessUnit {
            stream: StreamKind::Video,
            data: &[0x00, 0x00, 0x00, 0x01, 0x65, 0x88],
            pts: Timestamp(120_000_000),
            duration: Some(std::time::Duration::from_millis(33)),
            key: KeyKind::Key,
            side: AuSide::None,
        };
        assert_eq!(host_sink.submit(&mt, &au), Submit::Accepted);
        assert_eq!(
            host_sink.start(&mt),
            plx_playback_contract::packet_sink::Verb::Ok
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
        let _ = backend.poll(&mt);
        assert_eq!(FEED_SHARED.dg_vpres_ct.load(std::sync::atomic::Ordering::Relaxed), 1);
        let first_vpres_at = FEED_SHARED.dg_vpres_at.load(std::sync::atomic::Ordering::Relaxed);
        assert!(first_vpres_at > 0);
        let first_ticks = FEED_SHARED.dg_pos_ticks.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(first_ticks, 1);

        std::thread::sleep(std::time::Duration::from_millis(60));
        let _ = backend.poll(&mt);
        assert_eq!(FEED_SHARED.dg_vpres_ct.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert!(FEED_SHARED.dg_vpres_at.load(std::sync::atomic::Ordering::Relaxed) > first_vpres_at);
        assert_eq!(FEED_SHARED.dg_pos_ticks.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert!(FEED_SHARED.playpos_ns.load(std::sync::atomic::Ordering::Relaxed) > 0);

        let _ = backend.dispatch(
            BackendKind::Feed,
            &mt,
            attempt,
            CommandId::for_test(2),
            Operation::Stop(StopReason::Stop),
        );
        let control: &mut dyn FeedControl = &mut backend;
        control.stop_begin(true);
        control.stop_side_reader(false);
        control.stop_unblock();
        control.stop_report_dispatched();
        control.stop_release(&mt, false);
        assert!(control.stop_finish(false).is_none());
        FEED_SHARED.reset_session();
    }

    #[test]
    fn open_abort_with_async_unload_parks_pending_release_until_tail_finishes() {
        use plx_playback_contract::packet_sink::{
            AccessUnit, ClockSample, OpenAnswer, PacketSink, Rect, ReleaseOutcome, ReleaseTail,
            ReleaseTicket, SeekAnswer, SessionOpen, SinkEpoch, SinkEvent, SinkTraits, Size,
            StreamConfig, StreamKind, Submit, Timestamp, Verb,
        };
        use std::sync::atomic::{AtomicBool, Ordering as AOrd};
        use std::sync::Arc;
        use std::task::Poll;

        struct AsyncUnloadSink {
            unload_finished: AtomicBool,
            joined: AtomicBool,
            finished: AtomicBool,
        }
        impl PacketSink for AsyncUnloadSink {
            fn traits(&self) -> &SinkTraits { &crate::host_sink::HostPacketSink::TRAITS }
            fn open(&self, _mt: &MainThread, _s: &SessionOpen, _e: SinkEpoch) -> OpenAnswer { OpenAnswer::Started }
            fn configure(&self, _mt: &MainThread, _c: &StreamConfig) -> Verb { Verb::Ok }
            fn submit(&self, _mt: &MainThread, _au: &AccessUnit<'_>) -> Submit { Submit::Accepted }
            fn start(&self, _mt: &MainThread) -> Verb { Verb::Ok }
            fn pause(&self, _mt: &MainThread) -> Verb { Verb::Ok }
            fn resume(&self, _mt: &MainThread) -> Verb { Verb::Ok }
            fn set_volume(&self, _mt: &MainThread, _p: u8) -> Verb { Verb::Ok }
            fn set_rate(&self, _mt: &MainThread, _r: i32) -> Verb { Verb::Ok }
            fn seek(&self, _mt: &MainThread, _t: Timestamp) -> SeekAnswer { SeekAnswer::Accepted }
            fn end_of_stream(&self, _mt: &MainThread, _k: StreamKind) -> Verb { Verb::Ok }
            fn place(&self, _mt: &MainThread, _s: Size, _r: Rect) -> Verb { Verb::Ok }
            fn clock(&self) -> ClockSample { ClockSample::Unknown }
            fn drain_events(&self, _mt: &MainThread, _out: &mut Vec<SinkEvent>) {}
            fn release(&self, _t: ReleaseTicket) -> ReleaseOutcome { ReleaseOutcome::Released }
            fn finish_release(&self, _mt: &MainThread) -> Poll<ReleaseTail> {
                self.finished.store(true, AOrd::Release);
                Poll::Ready(ReleaseTail::Done)
            }
            fn display_facts(&self) -> DisplayFacts { DisplayFacts::NONE }
            fn join_open_worker(&self, _may_abandon: bool) -> bool { false }
            fn release_pending(&self) -> bool { !self.finished.load(AOrd::Acquire) }
            fn release_worker_finished(&self) -> bool { self.unload_finished.load(AOrd::Acquire) }
            fn join_release_worker(&self) { self.joined.store(true, AOrd::Release); }
        }

        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        let sink = Arc::new(AsyncUnloadSink {
            unload_finished: AtomicBool::new(false),
            joined: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        });
        let mut backend = FeedBackend::new(FeedResources::new(
            &FEED_SHARED,
            &HOOKS,
            Arc::clone(&sink) as Arc<dyn PacketSink>,
        ));

        assert!(backend.open_begin(&mt));
        let epoch = backend.open_prepare(&mt, sample_request()).expect("open prepares");
        let handoff = backend
            .open_abort(&mt)
            .expect("async Unload on open_abort must return ReleaseHandoff");
        assert_eq!(handoff.epoch, epoch);
        assert_eq!(
            backend.pending_release_handoff().map(|h| h.epoch),
            Some(epoch),
        );
        assert_eq!(
            backend.exit_disposition(),
            ExitDisposition::PreserveNativeOwnership,
        );
        // Active epoch stays un-retired until the off-frame release finishes.
        assert!(FEED_SHARED.begin_native_release(epoch));
        assert!(FEED_SHARED.native_releasing());
        assert_eq!(backend.take_returned_release(), None);

        sink.unload_finished.store(true, AOrd::Release);
        assert_eq!(backend.take_returned_release(), Some(epoch));
        assert!(sink.joined.load(AOrd::Acquire));
        assert!(backend.run_release_tail(&mt, epoch));
        assert!(sink.finished.load(AOrd::Acquire));
        assert_eq!(backend.exit_disposition(), ExitDisposition::Clean);
        FEED_SHARED.retire_native_session(epoch);
        FEED_SHARED.reset_session();
    }

    #[test]
    fn discard_staged_aborts_open_and_parks_pending_release_preserving_epoch() {
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::packet_sink::{
            AccessUnit, ClockSample, OpenAnswer, PacketSink, Rect, ReleaseOutcome, ReleaseTail,
            ReleaseTicket, SeekAnswer, SessionOpen, SinkEpoch, SinkEvent, SinkTraits, Size,
            StreamConfig, StreamKind, Submit, Timestamp, Verb,
        };
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use std::sync::atomic::{AtomicBool, Ordering as AOrd};
        use std::sync::Arc;
        use std::task::Poll;

        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }
        struct AsyncStagedDiscardSink {
            unload_finished: AtomicBool,
            joined: AtomicBool,
            finished: AtomicBool,
        }
        impl PacketSink for AsyncStagedDiscardSink {
            fn traits(&self) -> &SinkTraits { &crate::host_sink::HostPacketSink::TRAITS }
            fn open(&self, _mt: &MainThread, _s: &SessionOpen, _e: SinkEpoch) -> OpenAnswer { OpenAnswer::Started }
            fn configure(&self, _mt: &MainThread, _c: &StreamConfig) -> Verb { Verb::Ok }
            fn submit(&self, _mt: &MainThread, _au: &AccessUnit<'_>) -> Submit { Submit::Accepted }
            fn start(&self, _mt: &MainThread) -> Verb { Verb::Ok }
            fn pause(&self, _mt: &MainThread) -> Verb { Verb::Ok }
            fn resume(&self, _mt: &MainThread) -> Verb { Verb::Ok }
            fn set_volume(&self, _mt: &MainThread, _p: u8) -> Verb { Verb::Ok }
            fn set_rate(&self, _mt: &MainThread, _r: i32) -> Verb { Verb::Ok }
            fn seek(&self, _mt: &MainThread, _t: Timestamp) -> SeekAnswer { SeekAnswer::Accepted }
            fn end_of_stream(&self, _mt: &MainThread, _k: StreamKind) -> Verb { Verb::Ok }
            fn place(&self, _mt: &MainThread, _s: Size, _r: Rect) -> Verb { Verb::Ok }
            fn clock(&self) -> ClockSample { ClockSample::Unknown }
            fn drain_events(&self, _mt: &MainThread, _out: &mut Vec<SinkEvent>) {}
            fn release(&self, _t: ReleaseTicket) -> ReleaseOutcome { ReleaseOutcome::Released }
            fn finish_release(&self, _mt: &MainThread) -> Poll<ReleaseTail> {
                self.finished.store(true, AOrd::Release);
                Poll::Ready(ReleaseTail::Done)
            }
            fn display_facts(&self) -> DisplayFacts { DisplayFacts::NONE }
            fn join_open_worker(&self, _may_abandon: bool) -> bool { false }
            fn release_pending(&self) -> bool { !self.finished.load(AOrd::Acquire) }
            fn release_worker_finished(&self) -> bool { self.unload_finished.load(AOrd::Acquire) }
            fn join_release_worker(&self) { self.joined.store(true, AOrd::Release); }
        }

        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        let mt = unsafe { MainThread::assume() };
        let sink = Arc::new(AsyncStagedDiscardSink {
            unload_finished: AtomicBool::new(false),
            joined: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        });
        let mut backend = FeedBackend::new(FeedResources::new(
            &FEED_SHARED,
            &HOOKS,
            Arc::clone(&sink) as Arc<dyn PacketSink>,
        ));
        let attempt = AttemptId::new(2, 1);
        let key = SourceKey::new(9);
        assert!(backend.open_begin(&mt));
        let epoch = backend.open_prepare(&mt, sample_request()).expect("open prepares");
        let session = FeedDemuxSession::capture(
            attempt,
            epoch,
            DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
            |_| NoSub,
        );
        backend.open_stage(attempt, key, session).expect("open stages");
        backend.discard_staged(BackendKind::Feed, &mt, attempt, key);

        assert_eq!(backend.pending_release_handoff().map(|h| h.epoch), Some(epoch));
        assert_eq!(backend.exit_disposition(), ExitDisposition::PreserveNativeOwnership);
        assert!(FEED_SHARED.begin_native_release(epoch), "epoch stays active until async release finishes");
        sink.unload_finished.store(true, AOrd::Release);
        assert_eq!(backend.take_returned_release(), Some(epoch));
        assert!(sink.joined.load(AOrd::Acquire));
        assert!(backend.run_release_tail(&mt, epoch));
        assert!(sink.finished.load(AOrd::Acquire));
        assert_eq!(backend.exit_disposition(), ExitDisposition::Clean);
        FEED_SHARED.retire_native_session(epoch);
        FEED_SHARED.reset_session();
    }

    #[test]
    fn configure_refusal_and_prepared_false_fail_the_load_immediately() {
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::packet_sink::{
            OpenFacts, PacketSink, SinkEpoch, SinkErrorClass, SinkEvent, Verb,
        };
        use plx_playback_contract::packet_sink_fake::{sample_stream_config, FakePacketSink};
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use plx_playback_contract::{
            DriverEvent, Fidelity, Observation, Requirements, SourceKind, StopReason, TrackChoice,
        };
        use std::sync::atomic::Ordering as AOrd;

        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }

        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let requirements = Requirements {
            source: SourceKind::PacketFeed,
            video: Fidelity::Exact,
            audio: Fidelity::Exact,
            audio_track: TrackChoice::Unspecified,
            subtitle_track: TrackChoice::Off,
        };

        // 1) Sink returning Verb::Refused from AfterProbe configure() marks load_failed + Failed(Backend).
        FEED_SHARED.reset_session();
        let (sink1_raw, h1) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        h1.script(|s| s.configure_verb = Verb::Refused(-22));
        let sink1: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink1_raw);
        let mut b1 = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink1.clone()));
        let attempt1 = AttemptId::new(10, 1);
        let key1 = SourceKey::new(10);
        assert!(b1.open_begin(&mt));
        let epoch1 = b1.open_prepare(&mt, sample_request()).expect("open prepares");
        let session1 = FeedDemuxSession::capture(
            attempt1,
            epoch1,
            DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
            |_| NoSub,
        );
        b1.open_stage(attempt1, key1, session1).expect("open stages");
        assert_eq!(
            b1.dispatch(
                BackendKind::Feed,
                &mt,
                attempt1,
                CommandId::for_test(1),
                Operation::Start { source: key1, requirements },
            ),
            DispatchResult::Queued
        );
        h1.post_event(
            SinkEpoch(epoch1),
            SinkEvent::Opened(Ok(OpenFacts {
                audio_pts_offset_ns: 0,
                applied_rate_permille: 1000,
            })),
        );
        {
            let mut slot = FEED_SHARED.probed_stream_config.lock().unwrap();
            *slot = Some(sample_stream_config(sink1.traits()));
        }
        b1.drain_events(&mt);
        assert!(
            FEED_SHARED.load_failed.load(AOrd::Acquire),
            "configure Verb::Refused must mark load_failed"
        );
        assert_eq!(
            FEED_SHARED.dg_cb_err_num.load(AOrd::Relaxed),
            -22,
            "configure Verb::Refused must preserve error code in dg_cb_err_num"
        );
        assert_eq!(
            FEED_SHARED.dg_cb_err.load(AOrd::Relaxed),
            18,
            "configure Verb::Refused must latch dg_cb_err"
        );
        assert!(
            b1.poll(&mt).into_iter().any(|ev| matches!(
                ev.event,
                DriverEvent::Observation {
                    attempt,
                    observation: Observation::Failed(Failure::Backend)
                } if attempt == attempt1
            )),
            "configure Verb::Refused must emit Observation::Failed(Backend)"
        );
        let _ = b1.dispatch(
            BackendKind::Feed,
            &mt,
            attempt1,
            CommandId::for_test(2),
            Operation::Stop(StopReason::Stop),
        );
        FEED_SHARED.retire_native_session(epoch1);

        // 2) SinkEvent::Prepared { ok: false } marks load_failed + Failed(Backend).
        FEED_SHARED.reset_session();
        let (sink2_raw, h2) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        let sink2: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink2_raw);
        let mut b2 = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink2));
        let attempt2 = AttemptId::new(11, 1);
        let key2 = SourceKey::new(11);
        assert!(b2.open_begin(&mt));
        let epoch2 = b2.open_prepare(&mt, sample_request()).expect("open prepares");
        let session2 = FeedDemuxSession::capture(
            attempt2,
            epoch2,
            DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
            |_| NoSub,
        );
        b2.open_stage(attempt2, key2, session2).expect("open stages");
        assert_eq!(
            b2.dispatch(
                BackendKind::Feed,
                &mt,
                attempt2,
                CommandId::for_test(3),
                Operation::Start { source: key2, requirements },
            ),
            DispatchResult::Queued
        );
        h2.post_event(SinkEpoch(epoch2), SinkEvent::Prepared { ok: false });
        b2.drain_events(&mt);
        assert!(
            FEED_SHARED.load_failed.load(AOrd::Acquire),
            "Prepared {{ ok: false }} must mark load_failed"
        );
        assert!(
            b2.poll(&mt).into_iter().any(|ev| matches!(
                ev.event,
                DriverEvent::Observation {
                    attempt,
                    observation: Observation::Failed(Failure::Backend)
                } if attempt == attempt2
            )),
            "Prepared {{ ok: false }} must emit Observation::Failed(Backend)"
        );
        let _ = b2.dispatch(
            BackendKind::Feed,
            &mt,
            attempt2,
            CommandId::for_test(4),
            Operation::Stop(StopReason::Stop),
        );
        FEED_SHARED.retire_native_session(epoch2);

        // 3) On a non-1x session, SpeedAudioOk(false) suppresses load_failed and Failure::Backend
        //    even if Prepared(false) or Error arrives alongside it.
        FEED_SHARED.reset_session();
        let (sink3_raw, h3) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        let sink3: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink3_raw);
        let mut b3 = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink3));
        let attempt3 = AttemptId::new(12, 1);
        let key3 = SourceKey::new(12);
        assert!(b3.open_begin(&mt));
        let mut req3 = sample_request();
        req3.session_rate = 1500;
        req3.requested_rate = 1500;
        let epoch3 = b3.open_prepare(&mt, req3).expect("open prepares");
        let session3 = FeedDemuxSession::capture(
            attempt3,
            epoch3,
            DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
            |_| NoSub,
        );
        b3.open_stage(attempt3, key3, session3).expect("open stages");
        assert_eq!(
            b3.dispatch(
                BackendKind::Feed,
                &mt,
                attempt3,
                CommandId::for_test(5),
                Operation::Start { source: key3, requirements },
            ),
            DispatchResult::Queued
        );
        FEED_SHARED.applied_rate_permille.store(1500, AOrd::Relaxed);
        h3.post_event(SinkEpoch(epoch3), SinkEvent::SpeedAudioOk(false));
        h3.post_event(SinkEpoch(epoch3), SinkEvent::Prepared { ok: false });
        h3.post_event(
            SinkEpoch(epoch3),
            SinkEvent::Error {
                class: SinkErrorClass::Codec,
                code: -26476498,
            },
        );
        b3.drain_events(&mt);
        assert_eq!(
            FEED_SHARED.speed_audio_verdict.load(AOrd::Relaxed),
            crate::shared::SPEED_AUDIO_BAD
        );
        assert!(
            !FEED_SHARED.load_failed.load(AOrd::Acquire),
            "SpeedAudioOk(false) on non-1x session must not set load_failed"
        );
        assert!(
            !b3.poll(&mt).into_iter().any(|ev| matches!(
                ev.event,
                DriverEvent::Observation {
                    observation: Observation::Failed(Failure::Backend),
                    ..
                }
            )),
            "SpeedAudioOk(false) must not emit Failure::Backend"
        );
        let _ = b3.dispatch(
            BackendKind::Feed,
            &mt,
            attempt3,
            CommandId::for_test(6),
            Operation::Stop(StopReason::Stop),
        );
        FEED_SHARED.retire_native_session(epoch3);
        FEED_SHARED.reset_session();
    }

    #[test]
    fn after_probe_feed_until_prepared_async_open_configures_gates_submits_and_starts() {
        use crate::aq;
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use crate::feed_state::Source;
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::packet_sink::{
            OpenFacts, PacketSink, SinkEpoch, SinkEvent, StreamKind,
        };
        use plx_playback_contract::packet_sink_fake::{
            sample_stream_config, FakePacketSink, FakeSinkCall,
        };
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use plx_playback_contract::{
            DriverEvent, Fidelity, Observation, Playback, Requirements, SourceKind, StopReason,
            TrackChoice,
        };
        use std::os::raw::c_int;

        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }

        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mt = unsafe { MainThread::assume() };

        for primed in [false, true] {
            FEED_SHARED.reset_session();
            FEED_TX.reset();
            let (sink_raw, handle) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
            handle.script(|s| {
                s.open_in_flight = true;
                s.open_completes_by_event = true;
            });
            let sink: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink_raw);
            let mut backend = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink.clone()));
            let attempt = AttemptId::new(if primed { 22 } else { 21 }, 1);
            let key = SourceKey::new(if primed { 22 } else { 21 });

            if primed {
                backend.command(FeedCommand::ArmOpen {
                    target_ns: 30_000_000_000,
                    disp_base: 0,
                    playpos_ns: 30_000_000_000,
                });
            }

            assert!(backend.open_begin(&mt));
            let epoch = backend.open_prepare(&mt, sample_request()).expect("open prepares");
            let session = FeedDemuxSession::capture(
                attempt,
                epoch,
                DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
                |_| NoSub,
            );
            backend.open_stage(attempt, key, session).expect("open stages");
            let requirements = Requirements {
                source: SourceKind::PacketFeed,
                video: Fidelity::Exact,
                audio: Fidelity::Exact,
                audio_track: TrackChoice::Unspecified,
                subtitle_track: TrackChoice::Off,
            };
            assert_eq!(
                backend.dispatch(
                    BackendKind::Feed,
                    &mt,
                    attempt,
                    CommandId::for_test(1),
                    Operation::Start { source: key, requirements },
                ),
                DispatchResult::Queued
            );

            // Install stream queues directly on the live Engine to exercise feed_stream + feed_audio_lane.
            let mut qv = aq::aq_new(256 * 1024);
            let mut qa = aq::aq_new(128 * 1024);
            let base_pts = if primed { 30_000_000_000i64 } else { 0 };
            let v_frame = [0x00, 0x00, 0x00, 0x01, 0x65, 0x88];
            let a_frame = [0xFF, 0xF1, 0x4C, 0x80, 0x01, 0x1F, 0xFC, 0xDE];
            for i in 0..25i64 {
                assert_eq!(
                    aq::aq_push(
                        &mut *qv,
                        v_frame.as_ptr(),
                        v_frame.len() as c_int,
                        base_pts + i * 40_000_000,
                        c_int::from(i == 0),
                        1
                    ),
                    0
                );
                assert_eq!(
                    aq::aq_push(
                        &mut *qa,
                        a_frame.as_ptr(),
                        a_frame.len() as c_int,
                        base_pts + i * 21_000_000,
                        1,
                        2
                    ),
                    0
                );
            }
            {
                let eng = backend.resources_mut().engine().unwrap();
                eng.source = Source::Stream;
                eng.aq_video = Some(qv);
                eng.aq_audio = Some(qa);
                eng.rebase_pending = primed;
            }

            // 1) While async open is in flight: ctor_gate awaits, native_load_returned is false,
            //    take_load_outcomes is empty, tick_load stays Opening, zero submits.
            assert!(!FEED_SHARED.native_load_returned(epoch));
            assert_eq!(backend.ctor_gate(&mt), CtorGate::Awaiting { timeout: None });
            assert!(backend.take_load_outcomes().is_empty());
            let _ = backend.tick_load(&mt, 0, false, 0, false);
            assert_eq!(backend.resources().engine_stage(), Some(SinkPhase::Opening));
            let _ = backend.tick_presentation(&mt, HoldRoute::Unheld, false);
            assert!(handle.accepted_aus().is_empty());

            // 2) Async Opened(Ok) arrives -> marks native_load_returned, delivers LoadOutcome,
            //    tick_load preserves SinkPhase::Configuring (never Presenting), zero starts/submits.
            handle.post_event(
                SinkEpoch(epoch),
                SinkEvent::Opened(Ok(OpenFacts {
                    audio_pts_offset_ns: 0,
                    applied_rate_permille: 1000,
                })),
            );
            assert_eq!(backend.ctor_gate(&mt), CtorGate::Ready);
            assert!(FEED_SHARED.native_load_returned(epoch));
            let outcomes = backend.take_load_outcomes();
            assert_eq!(outcomes.len(), 1);
            assert_eq!(outcomes[0].attempt, attempt);
            assert!(outcomes[0].ok);
            assert!(outcomes[0].elapsed_ms.is_some());
            assert!(backend.take_load_outcomes().is_empty(), "outcome delivered once");
            let _ = backend.tick_load(&mt, 10, false, 0, false);
            assert_eq!(backend.resources().engine_stage(), Some(SinkPhase::Configuring));
            let _ = backend.tick_presentation(&mt, HoldRoute::Unheld, false);
            assert!(handle.accepted_aus().is_empty(), "must not submit while Configuring");
            assert!(!handle.calls().iter().any(|c| matches!(c, FakeSinkCall::Start | FakeSinkCall::Resume)));

            // 3) StreamFacts arrives -> probe_join calls configure(), advancing to Priming and ReadyAwaitPlay.
            {
                let mut slot = FEED_SHARED.probed_stream_config.lock().unwrap();
                *slot = Some(sample_stream_config(sink.traits()));
            }
            let poll_events = backend.poll(&mt);
            assert!(
                poll_events.iter().any(|ev| matches!(
                    ev.event,
                    DriverEvent::Observation {
                        observation: Observation::Playback(o),
                        ..
                    } if o.value == Playback::ReadyAwaitPlay
                )),
                "Configuring -> Priming must emit ReadyAwaitPlay: {poll_events:?}"
            );
            assert_eq!(backend.resources().engine_stage(), Some(SinkPhase::Priming));
            assert_eq!(
                backend.dispatch(
                    BackendKind::Feed,
                    &mt,
                    attempt,
                    CommandId::for_test(2),
                    Operation::Play,
                ),
                DispatchResult::Queued
            );

            // 4) Before ReadyForData, ConfigureJoin::can_submit keeps submit() gated off.
            let _ = backend.tick_presentation(&mt, HoldRoute::Unheld, false);
            assert!(handle.accepted_aus().is_empty(), "can_submit must block submits before ReadyForData");

            // 5) ReadyForData(Video) allows video only; ReadyForData(Audio) allows audio too;
            //    Prepared(true) has not arrived yet so start()/resume() must NOT fire.
            handle.post_event(SinkEpoch(epoch), SinkEvent::ReadyForData { stream: StreamKind::Video });
            let _ = backend.tick_presentation(&mt, HoldRoute::Unheld, false);
            assert!(handle.accepted_aus().iter().any(|a| a.stream == StreamKind::Video));
            assert!(!handle.accepted_aus().iter().any(|a| a.stream == StreamKind::Audio));
            assert!(!handle.calls().iter().any(|c| matches!(c, FakeSinkCall::Start | FakeSinkCall::Resume)));

            handle.post_event(SinkEpoch(epoch), SinkEvent::ReadyForData { stream: StreamKind::Audio });
            let _ = backend.tick_presentation(&mt, HoldRoute::Unheld, false);
            assert!(handle.accepted_aus().iter().any(|a| a.stream == StreamKind::Audio));
            assert!(
                !handle.calls().iter().any(|c| matches!(c, FakeSinkCall::Start | FakeSinkCall::Resume)),
                "FeedUntilPrepared must wait for Prepared(true) before start()"
            );

            // 6) Prepared(true) arrives -> try_prime calls start() (NEVER resume()) and reaches Presenting.
            handle.post_event(SinkEpoch(epoch), SinkEvent::Prepared { ok: true });
            let tick = backend.tick_presentation(&mt, HoldRoute::Unheld, false);
            assert_eq!(tick.stage, SinkPhase::Presenting);
            assert_eq!(handle.phase(), SinkPhase::Presenting);
            assert!(!backend.resources_mut().engine().unwrap().prime_play);
            assert_eq!(
                handle.calls().iter().filter(|c| matches!(c, FakeSinkCall::Start)).count(),
                1
            );
            assert!(
                !handle.calls().iter().any(|c| matches!(c, FakeSinkCall::Resume)),
                "FeedUntilPrepared initial/primed open must call start(), never resume()"
            );
            let play_events = backend.poll(&mt);
            assert!(play_events.iter().any(|ev| matches!(
                ev.event,
                DriverEvent::ControlAccepted {
                    operation: Operation::Play,
                    native_acknowledged: true,
                    ..
                }
            )));

            let _ = backend.dispatch(
                BackendKind::Feed,
                &mt,
                attempt,
                CommandId::for_test(3),
                Operation::Stop(StopReason::Stop),
            );
            let control: &mut dyn FeedControl = &mut backend;
            control.stop_begin(true);
            control.stop_side_reader(false);
            control.stop_unblock();
            control.stop_report_dispatched();
            control.stop_release(&mt, false);
            assert!(control.stop_finish(false).is_none());
            FEED_SHARED.retire_native_session(epoch);
        }
        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }

    #[test]
    fn inplace_seek_post_clears_last_polled_clock_and_opened_err_with_speed_bad_preserves_fallback() {
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::packet_sink::{
            ClockSample, OpenFailure, OpenFailureKind, OpenFacts, PacketSink, SinkEpoch,
            SinkEvent, Timestamp,
        };
        use plx_playback_contract::packet_sink_fake::{sample_stream_config, FakePacketSink};
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use plx_playback_contract::{
            DriverEvent, Fidelity, Observation, Requirements, SourceKind, StopReason, TrackChoice,
        };
        use std::sync::atomic::Ordering as AOrd;

        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }

        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mt = unsafe { MainThread::assume() };
        let requirements = Requirements {
            source: SourceKind::PacketFeed,
            video: Fidelity::Exact,
            audio: Fidelity::Exact,
            audio_track: TrackChoice::Unspecified,
            subtitle_track: TrackChoice::Off,
        };

        // Part 1: apply_inplace_seek_post gates polled clock reads until sink.seek() runs so a
        // cached pre-seek clock cannot restore the old position or increment frames prematurely,
        // and then accepts a fresh post-seek sample even within <50 ms or at the same timestamp.
        let (sink1_raw, h1) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        let fixed_now = std::time::Instant::now();
        h1.script(|s| {
            s.clock = ClockSample::Known {
                media: Timestamp(10_000_000_000),
                at: fixed_now,
            };
        });
        let sink1: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink1_raw);
        let mut b1 = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink1.clone()));
        let attempt1 = AttemptId::new(31, 1);
        let key1 = SourceKey::new(31);
        assert!(b1.open_begin(&mt));
        let epoch1 = b1.open_prepare(&mt, sample_request()).expect("open prepares");
        let session1 = FeedDemuxSession::capture(
            attempt1,
            epoch1,
            DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
            |_| NoSub,
        );
        b1.open_stage(attempt1, key1, session1).expect("open stages");
        assert_eq!(
            b1.dispatch(
                BackendKind::Feed,
                &mt,
                attempt1,
                CommandId::for_test(1),
                Operation::Start { source: key1, requirements },
            ),
            DispatchResult::Queued
        );
        let qv1 = crate::aq::aq_new(64 * 1024);
        {
            let eng = b1.resources_mut().engine().unwrap();
            eng.source = crate::feed_state::Source::Stream;
            eng.aq_video = Some(qv1);
        }
        h1.post_event(
            SinkEpoch(epoch1),
            SinkEvent::Opened(Ok(OpenFacts {
                audio_pts_offset_ns: 0,
                applied_rate_permille: 1000,
            })),
        );
        {
            let mut slot = FEED_SHARED.probed_stream_config.lock().unwrap();
            *slot = Some(sample_stream_config(sink1.traits()));
        }
        b1.drain_events(&mt);
        h1.post_event(
            SinkEpoch(epoch1),
            SinkEvent::ReadyForData {
                stream: plx_playback_contract::packet_sink::StreamKind::Video,
            },
        );
        h1.post_event(SinkEpoch(epoch1), SinkEvent::Prepared { ok: true });
        b1.drain_events(&mt);
        assert_eq!(sink1.start(&mt), plx_playback_contract::packet_sink::Verb::Ok);
        b1.resources_mut().engine().unwrap().stage = SinkPhase::Presenting;
        FEED_SHARED.seen_frame.store(true, AOrd::Relaxed);
        b1.drain_events(&mt);
        assert_eq!(FEED_SHARED.dg_pos_ticks.load(AOrd::Relaxed), 1);

        // Arm an in-place seek to 5s while cached pre-seek clock still reports 10s (even with an
        // updated wall timestamp before sink.seek runs): must NOT restore 10s or bump frames.
        b1.apply_inplace_seek_pre(&mt, 5_000_000_000, 0);
        b1.apply_inplace_seek_post(5_000_000_000, 100);
        FEED_TX.seek_to_ns.store(-1, AOrd::Release);
        h1.script(|s| {
            s.clock = ClockSample::Known {
                media: Timestamp(10_000_000_000),
                at: fixed_now + std::time::Duration::from_millis(60),
            };
        });
        b1.drain_events(&mt);
        assert_eq!(
            FEED_SHARED.dg_pos_ticks.load(AOrd::Relaxed),
            1,
            "drain_events before sink.seek must ignore cached pre-seek clock"
        );
        assert_eq!(FEED_SHARED.frames.load(AOrd::Acquire), 0);
        assert_eq!(FEED_SHARED.playpos_ns.load(AOrd::Relaxed), 5_000_000_000);

        // Now push post-seek keyframe so tick_presentation invokes sink.seek(), then feed a fresh
        // post-seek clock sample: frames/position must update immediately.
        {
            let eng = b1.resources_mut().engine().unwrap();
            let qv_ptr = crate::aq::queue_ptr(&mut eng.aq_video);
            assert_eq!(
                crate::aq::aq_push(
                    qv_ptr,
                    [0x00, 0x00, 0x00, 0x01, 0x65].as_ptr(),
                    5,
                    5_000_000_000,
                    1,
                    1
                ),
                0
            );
        }
        let _ = b1.tick_presentation(&mt, HoldRoute::Unheld, false);
        assert!(h1.calls().iter().any(|c| matches!(
            c,
            plx_playback_contract::packet_sink_fake::FakeSinkCall::Seek { .. }
        )));
        // Even if the stale pre-seek sample lingers briefly after sink.seek, ignore until fresh.
        b1.drain_events(&mt);
        assert_eq!(FEED_SHARED.dg_pos_ticks.load(AOrd::Relaxed), 1);
        assert_eq!(FEED_SHARED.frames.load(AOrd::Acquire), 0);

        // Clock invalidates on seek or delivers a fresh post-seek sample -> ticks immediately!
        h1.script(|s| s.clock = ClockSample::Unknown);
        b1.drain_events(&mt);
        h1.script(|s| {
            s.clock = ClockSample::Known {
                media: Timestamp(10_000_000_000),
                at: fixed_now + std::time::Duration::from_millis(70),
            };
        });
        b1.drain_events(&mt);
        assert_eq!(
            FEED_SHARED.dg_pos_ticks.load(AOrd::Relaxed),
            2,
            "fresh post-seek sample after sink.seek must publish immediately"
        );
        assert_eq!(FEED_SHARED.frames.load(AOrd::Acquire), 1);
        let _ = b1.dispatch(
            BackendKind::Feed,
            &mt,
            attempt1,
            CommandId::for_test(2),
            Operation::Stop(StopReason::Stop),
        );
        FEED_SHARED.retire_native_session(epoch1);

        // Part 2: Opened(Err) accompanied by speed_bad preserves 1x fallback without load_failed.
        FEED_SHARED.reset_session();
        let (sink2_raw, h2) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        h2.script(|s| {
            s.open_in_flight = true;
            s.open_completes_by_event = true;
        });
        let sink2: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink2_raw);
        let mut b2 = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink2));
        let attempt2 = AttemptId::new(32, 1);
        let key2 = SourceKey::new(32);
        assert!(b2.open_begin(&mt));
        let mut req2 = sample_request();
        req2.no_audio = false;
        req2.session_rate = 1500;
        req2.requested_rate = 1500;
        let epoch2 = b2.open_prepare(&mt, req2).expect("open prepares");
        let session2 = FeedDemuxSession::capture(
            attempt2,
            epoch2,
            DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
            |_| NoSub,
        );
        b2.open_stage(attempt2, key2, session2).expect("open stages");
        assert_eq!(
            b2.dispatch(
                BackendKind::Feed,
                &mt,
                attempt2,
                CommandId::for_test(3),
                Operation::Start { source: key2, requirements },
            ),
            DispatchResult::Queued
        );
        FEED_SHARED.applied_rate_permille.store(1500, AOrd::Relaxed);
        h2.post_event(SinkEpoch(epoch2), SinkEvent::SpeedAudioOk(false));
        h2.post_event(
            SinkEpoch(epoch2),
            SinkEvent::Opened(Err(OpenFailure {
                kind: OpenFailureKind::Refused,
                code: -26476498,
            })),
        );
        b2.drain_events(&mt);
        assert!(
            !FEED_SHARED.load_failed.load(AOrd::Acquire),
            "Opened(Err) with speed_bad must not set load_failed"
        );
        assert!(
            FEED_SHARED.native_load_returned(epoch2),
            "Opened(Err) with speed_bad must still mark native_load_returned"
        );
        assert!(
            b2.take_load_outcomes().is_empty(),
            "Opened(Err) with speed_bad must not emit a failed LoadOutcome"
        );
        assert!(
            b2.tick_load(&mt, 10, false, 0, false)
                .speed_fallback
                .is_some(),
            "Opened(Err) with speed_bad must trigger 1x speed_fallback"
        );
        assert!(
            !b2.poll(&mt).into_iter().any(|ev| matches!(
                ev.event,
                DriverEvent::Observation {
                    observation: Observation::Failed(Failure::Backend),
                    ..
                }
            )),
            "Opened(Err) with speed_bad must not emit Failure::Backend"
        );
        let _ = b2.dispatch(
            BackendKind::Feed,
            &mt,
            attempt2,
            CommandId::for_test(4),
            Operation::Stop(StopReason::Stop),
        );
        FEED_SHARED.retire_native_session(epoch2);
        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }

    #[test]
    fn short_clip_under_700ms_starts_after_prepared_on_feed_until_prepared() {
        use crate::aq;
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use crate::feed_state::Source;
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::packet_sink::{
            OpenFacts, PacketSink, SinkEpoch, SinkEvent, StreamKind,
        };
        use plx_playback_contract::packet_sink_fake::{
            sample_stream_config, FakePacketSink, FakeSinkCall,
        };
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use plx_playback_contract::{
            Fidelity, Requirements, SourceKind, StopReason, TrackChoice,
        };
        use std::os::raw::c_int;

        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }

        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        let requirements = Requirements {
            source: SourceKind::PacketFeed,
            video: Fidelity::Exact,
            audio: Fidelity::Exact,
            audio_track: TrackChoice::Unspecified,
            subtitle_track: TrackChoice::Off,
        };

        for rebase_pending in [false, true] {
            FEED_SHARED.reset_session();
            FEED_TX.reset();
            let (sink_raw, handle) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
            handle.script(|s| {
                s.open_in_flight = true;
                s.open_completes_by_event = true;
            });
            let sink: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink_raw);
            let mut backend = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink.clone()));
            let attempt = AttemptId::new(if rebase_pending { 42 } else { 41 }, 1);
            let key = SourceKey::new(if rebase_pending { 42 } else { 41 });

            if rebase_pending {
                backend.command(FeedCommand::ArmOpen {
                    target_ns: 1_000_000_000,
                    disp_base: 0,
                    playpos_ns: 1_000_000_000,
                });
            }
            assert!(backend.open_begin(&mt));
            let epoch = backend.open_prepare(&mt, sample_request()).expect("open prepares");
            let session = FeedDemuxSession::capture(
                attempt,
                epoch,
                DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
                |_| NoSub,
            );
            backend.open_stage(attempt, key, session).expect("open stages");
            assert_eq!(
                backend.dispatch(
                    BackendKind::Feed,
                    &mt,
                    attempt,
                    CommandId::for_test(1),
                    Operation::Start { source: key, requirements },
                ),
                DispatchResult::Queued
            );

            // Short ~200 ms clip (far below 700 ms PRIME_NS) with completed producer + EOS.
            let mut qv = aq::aq_new(64 * 1024);
            let mut qa = aq::aq_new(64 * 1024);
            let base = if rebase_pending { 1_000_000_000i64 } else { 0 };
            for i in 0..5i64 {
                assert_eq!(
                    aq::aq_push(&mut *qv, [0x00, 0x00, 0x00, 0x01, 0x65].as_ptr(), 5, base + i * 40_000_000, c_int::from(i == 0), 1),
                    0
                );
                assert_eq!(
                    aq::aq_push(&mut *qa, [0xFF, 0xF1, 0x4C, 0x80].as_ptr(), 4, base + i * 40_000_000, 1, 2),
                    0
                );
            }
            aq::aq_set_eof(&mut *qv);
            aq::aq_set_eof(&mut *qa);
            {
                let eng = backend.resources_mut().engine().unwrap();
                eng.source = Source::Stream;
                eng.aq_video = Some(qv);
                eng.aq_audio = Some(qa);
                eng.rebase_pending = rebase_pending;
            }

            handle.post_event(
                SinkEpoch(epoch),
                SinkEvent::Opened(Ok(OpenFacts {
                    audio_pts_offset_ns: 0,
                    applied_rate_permille: 1000,
                })),
            );
            {
                let mut slot = FEED_SHARED.probed_stream_config.lock().unwrap();
                *slot = Some(sample_stream_config(sink.traits()));
            }
            let _ = backend.poll(&mt);
            let _ = backend.dispatch(
                BackendKind::Feed,
                &mt,
                attempt,
                CommandId::for_test(2),
                Operation::Play,
            );
            let _ = backend.tick_load(&mt, 10, false, 0, false);

            handle.post_event(SinkEpoch(epoch), SinkEvent::ReadyForData { stream: StreamKind::Video });
            handle.post_event(SinkEpoch(epoch), SinkEvent::ReadyForData { stream: StreamKind::Audio });
            let _ = backend.tick_presentation(&mt, HoldRoute::Unheld, false);
            assert!(
                !handle.calls().iter().any(|c| matches!(c, FakeSinkCall::Start | FakeSinkCall::Resume)),
                "must wait for Prepared(true) before starting short clip"
            );

            handle.post_event(SinkEpoch(epoch), SinkEvent::Prepared { ok: true });
            let tick = backend.tick_presentation(&mt, HoldRoute::Unheld, false);
            assert_eq!(tick.stage, SinkPhase::Presenting);
            assert_eq!(handle.phase(), SinkPhase::Presenting);
            assert!(
                handle.calls().iter().any(|c| matches!(c, FakeSinkCall::Start)),
                "short clip (<700ms) must call start() once Prepared(true) arrives (rebase_pending={rebase_pending})"
            );

            let _ = backend.dispatch(
                BackendKind::Feed,
                &mt,
                attempt,
                CommandId::for_test(3),
                Operation::Stop(StopReason::Stop),
            );
            FEED_SHARED.retire_native_session(epoch);
        }
        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }

    #[test]
    fn duplicate_load_outcome_from_shared_and_opened_event_deduplicates_per_epoch() {
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::packet_sink::{OpenFacts, PacketSink, SinkEpoch, SinkEvent};
        use plx_playback_contract::packet_sink_fake::FakePacketSink;
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use plx_playback_contract::{
            Fidelity, Requirements, SourceKind, StopReason, TrackChoice,
        };

        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }

        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mt = unsafe { MainThread::assume() };
        let (sink_raw, handle) = FakePacketSink::new(FakePacketSink::starfish_like_traits());
        handle.script(|s| {
            s.open_in_flight = true;
            s.open_completes_by_event = true;
        });
        let sink: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink_raw);
        let mut backend = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink));

        let attempt = AttemptId::new(43, 1);
        let key = SourceKey::new(43);
        let requirements = Requirements {
            source: SourceKind::PacketFeed,
            video: Fidelity::Exact,
            audio: Fidelity::Exact,
            audio_track: TrackChoice::Unspecified,
            subtitle_track: TrackChoice::Off,
        };

        assert!(backend.open_begin(&mt));
        let epoch = backend.open_prepare(&mt, sample_request()).expect("open prepares");
        let session = FeedDemuxSession::capture(
            attempt,
            epoch,
            DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
            |_| NoSub,
        );
        backend.open_stage(attempt, key, session).expect("open stages");
        assert_eq!(
            backend.dispatch(
                BackendKind::Feed,
                &mt,
                attempt,
                CommandId::for_test(1),
                Operation::Start { source: key, requirements },
            ),
            DispatchResult::Queued
        );

        // Simulate Starfish completing via BOTH shared record_native_load_result AND SinkEvent::Opened(Ok)
        // before events/outcomes are drained.
        FEED_SHARED.mark_native_load_returned(epoch, None);
        FEED_SHARED.record_native_load_result(epoch, true, Some(17));
        handle.post_event(
            SinkEpoch(epoch),
            SinkEvent::Opened(Ok(OpenFacts {
                audio_pts_offset_ns: 0,
                applied_rate_permille: 1000,
            })),
        );

        backend.drain_events(&mt);
        let outcomes = backend.take_load_outcomes();
        assert_eq!(
            outcomes.len(),
            1,
            "duplicate outcomes from shared + Opened event must deduplicate to 1: {outcomes:?}"
        );
        assert!(outcomes[0].ok);
        assert!(backend.take_load_outcomes().is_empty());

        let _ = backend.dispatch(
            BackendKind::Feed,
            &mt,
            attempt,
            CommandId::for_test(2),
            Operation::Stop(StopReason::Stop),
        );
        FEED_SHARED.retire_native_session(epoch);
        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }

    #[test]
    fn non_event_worker_sink_opened_event_does_not_bypass_worker_return_gate() {
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::packet_sink::{OpenFacts, PacketSink, SinkEpoch, SinkEvent};
        use plx_playback_contract::packet_sink_fake::FakePacketSink;
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use plx_playback_contract::{
            Fidelity, Requirements, SourceKind, StopReason, TrackChoice,
        };

        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }

        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mt = unsafe { MainThread::assume() };
        // Worker-owned async sink (Starfish-like): open_in_flight=true, open_completes_by_event=false.
        let (sink_raw, handle) = FakePacketSink::new(FakePacketSink::starfish_like_traits());
        handle.script(|s| {
            s.open_in_flight = true;
            s.open_completes_by_event = false;
        });
        let sink: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink_raw);
        let mut backend = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink));

        let attempt = AttemptId::new(44, 1);
        let key = SourceKey::new(44);
        let requirements = Requirements {
            source: SourceKind::PacketFeed,
            video: Fidelity::Exact,
            audio: Fidelity::Exact,
            audio_track: TrackChoice::Unspecified,
            subtitle_track: TrackChoice::Off,
        };

        assert!(backend.open_begin(&mt));
        let epoch = backend.open_prepare(&mt, sample_request()).expect("open prepares");
        let session = FeedDemuxSession::capture(
            attempt,
            epoch,
            DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
            |_| NoSub,
        );
        backend.open_stage(attempt, key, session).expect("open stages");
        assert_eq!(
            backend.dispatch(
                BackendKind::Feed,
                &mt,
                attempt,
                CommandId::for_test(1),
                Operation::Start { source: key, requirements },
            ),
            DispatchResult::Queued
        );

        // Callback fires Opened(Ok) while the worker's Load call is still blocking (`native_load_returned == false`).
        handle.post_event(
            SinkEpoch(epoch),
            SinkEvent::Opened(Ok(OpenFacts {
                audio_pts_offset_ns: 0,
                applied_rate_permille: 1000,
            })),
        );
        backend.drain_events(&mt);
        assert!(
            !FEED_SHARED.native_load_returned(epoch),
            "SinkEvent::Opened must NOT mark native_load_returned early for non-event worker sinks"
        );
        assert!(
            backend.take_load_outcomes().is_empty(),
            "SinkEvent::Opened must NOT settle LoadOutcome early for non-event worker sinks"
        );

        // Now the worker itself finishes Load and records its result.
        FEED_SHARED.mark_native_load_returned(epoch, None);
        FEED_SHARED.record_native_load_result(epoch, true, Some(23));
        let outcomes = backend.take_load_outcomes();
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].ok);
        assert_eq!(outcomes[0].elapsed_ms, Some(23));

        let _ = backend.dispatch(
            BackendKind::Feed,
            &mt,
            attempt,
            CommandId::for_test(2),
            Operation::Stop(StopReason::Stop),
        );
        FEED_SHARED.retire_native_session(epoch);
        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }

    #[test]
    fn needs_reopen_requeue_leaves_pending_seek_ready_for_reload_without_style_flip() {
        use crate::aq;
        use crate::demux_clock::{DemuxMediaHooks, FeedDemuxSession};
        use crate::feed_state::Source;
        use plx_playback_contract::demux::DemuxSubtitle;
        use plx_playback_contract::packet_sink::{
            OpenFacts, PacketSink, SeekAnswer, SinkEpoch, SinkEvent, StreamKind,
        };
        use plx_playback_contract::packet_sink_fake::{sample_stream_config, FakePacketSink};
        use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
        use plx_playback_contract::{
            Fidelity, Requirements, SourceKind, StopReason, TrackChoice,
        };

        struct NoSub;
        impl DemuxSubtitle for NoSub {
            fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
            fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
            fn max_header_bytes(&self) -> usize { 0 }
            fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
            fn record_tracks(&self) {}
            fn selected_track(&self) -> i32 { -1 }
            fn bitmap_budget(&self) -> usize { 0 }
            fn emit(&mut self, _: u64, _: RawCue) {}
            fn seek(&mut self, _: u64) {}
        }

        let _serial = plx_base::testlock::serial();
        FEED_SHARED.reset_session();
        FEED_TX.reset();
        let mt = unsafe { MainThread::assume() };
        let (sink_raw, handle) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        handle.script(|s| {
            s.open_in_flight = true;
            s.open_completes_by_event = true;
            s.seek_answer = Some(SeekAnswer::NeedsReopen);
        });
        let sink: std::sync::Arc<dyn PacketSink> = std::sync::Arc::new(sink_raw);
        let mut backend = FeedBackend::new(FeedResources::new(&FEED_SHARED, &HOOKS, sink.clone()));
        let attempt = AttemptId::new(45, 1);
        let key = SourceKey::new(45);
        let requirements = Requirements {
            source: SourceKind::PacketFeed,
            video: Fidelity::Exact,
            audio: Fidelity::Exact,
            audio_track: TrackChoice::Unspecified,
            subtitle_track: TrackChoice::Off,
        };

        assert!(backend.open_begin(&mt));
        let epoch = backend.open_prepare(&mt, sample_request()).expect("open prepares");
        let session = FeedDemuxSession::capture(
            attempt,
            epoch,
            DemuxMediaHooks { exit_latch: |_| 0, replace_track_names: |n| n },
            |_| NoSub,
        );
        backend.open_stage(attempt, key, session).expect("open stages");
        assert_eq!(
            backend.dispatch(
                BackendKind::Feed,
                &mt,
                attempt,
                CommandId::for_test(1),
                Operation::Start { source: key, requirements },
            ),
            DispatchResult::Queued
        );
        let qv = aq::aq_new(64 * 1024);
        {
            let eng = backend.resources_mut().engine().unwrap();
            eng.source = Source::Stream;
            eng.aq_video = Some(qv);
        }
        handle.post_event(
            SinkEpoch(epoch),
            SinkEvent::Opened(Ok(OpenFacts {
                audio_pts_offset_ns: 0,
                applied_rate_permille: 1000,
            })),
        );
        {
            let mut slot = FEED_SHARED.probed_stream_config.lock().unwrap();
            *slot = Some(sample_stream_config(sink.traits()));
        }
        let _ = backend.poll(&mt);
        let _ = backend.dispatch(
            BackendKind::Feed,
            &mt,
            attempt,
            CommandId::for_test(2),
            Operation::Play,
        );
        handle.post_event(SinkEpoch(epoch), SinkEvent::ReadyForData { stream: StreamKind::Video });
        handle.post_event(SinkEpoch(epoch), SinkEvent::Prepared { ok: true });
        let _ = backend.tick_load(&mt, 10, false, 0, false);
        let _ = backend.tick_presentation(&mt, HoldRoute::Unheld, false);
        assert_eq!(backend.resources().engine_stage(), Some(SinkPhase::Presenting));

        // Arm an in-place seek while sink returns SeekAnswer::NeedsReopen.
        backend.apply_inplace_seek_pre(&mt, 15_000_000_000, 0);
        backend.apply_inplace_seek_post(15_000_000_000, 20);
        FEED_TX.seek_to_ns.store(-1, std::sync::atomic::Ordering::Release);
        {
            let eng = backend.resources_mut().engine().unwrap();
            let qv_ptr = aq::queue_ptr(&mut eng.aq_video);
            assert_eq!(
                aq::aq_push(qv_ptr, [0x00, 0x00, 0x00, 0x01, 0x65].as_ptr(), 5, 15_000_000_000, 1, 1),
                0
            );
        }
        let _ = backend.tick_presentation(&mt, HoldRoute::Unheld, false);

        assert!(FEED_SHARED.seek_requeue_epoch.load(std::sync::atomic::Ordering::Acquire) > 0);
        assert!(backend.resources_mut().engine().unwrap().flushed);
        assert!(backend.resources_mut().engine().unwrap().rebase_pending);
        assert!(
            backend.pending_seek_ready(false),
            "pending_seek_ready must remain true after SeekAnswer::NeedsReopen even when effective_seek_style stays FlushAndRefeed"
        );

        let _ = backend.dispatch(
            BackendKind::Feed,
            &mt,
            attempt,
            CommandId::for_test(3),
            Operation::Stop(StopReason::Stop),
        );
        FEED_SHARED.retire_native_session(epoch);
        FEED_SHARED.reset_session();
        FEED_TX.reset();
    }
}

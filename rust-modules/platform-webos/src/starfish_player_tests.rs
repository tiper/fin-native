//! Starfish-only player / engine / pump tests migrated from `plx_media` in W11b-4.
//!
//! Neutral `HostPacketSink` / `PlaybackSession` / `Route` / `FeedBackend` tests stay in
//! `plx_media`; every test that exercises Starfish payloads, `StarfishPacketSink`,
//! `StarfishAcbBindMachine`, `PcmLead`, `SeekMode`, `sf_on_event`, or `plx_feed_starfish::ffi_host`
//! runs here over the real `plx_platform_webos` -> `plx_feed_starfish` + `plx_play_feed` composition.

use plx_base::task::MainThread;
use plx_data::metadata::Dovi;
use plx_feed_starfish::ffi_host::{self, HostSinkProxy};
use plx_feed_starfish::native_load;
use plx_feed_starfish::native_release::ReleaseStep as StarfishReleaseStep;
use plx_feed_starfish::payload::{
    app_id_key, app_pcm_for_rate, audio_declaration, audio_payload_codec,
    build_av_payload_from_session, fed_fps, fed_fps_rational, load_audio, load_video_refused,
    opus_head, parse_sinkmax, pcm_rate_khz, renamed_static_payload, sink_envelope, static_envelope,
    with_app_id, with_dolby_hdr_info, with_immersive, with_opus_info, with_pcm_info,
    with_window_id_on, ENVELOPE_FHD60, ENVELOPE_UHD60, PAYLOAD_AV, PAYLOAD_H265, PAYLOAD_V,
};
use plx_feed_starfish::pcm_lead::{
    pcm_lead_plan, pcm_output_lead, PcmLead, PCM_LEAD_BY_OUTPUT, PCM_SINK_LEAD_NS,
};
use plx_feed_starfish::seek::{self, effective_seek_style, SeekMode};
use plx_feed_starfish::sf_event::{sf_on_event, SfEventHooks};
use plx_feed_starfish::starfish::bind_machine::BindEvent;
use plx_feed_starfish::starfish::{
    self, release_native_object_timed, StarfishPacketSink, TeardownSpans,
};
use plx_media::player::test_support::{
    self as ts, AttemptBackend, AttemptFacts, AttemptOrigin, BufferfeedStartOutcome, FailureAction,
    FailureKind, FailureTrigger, FrozenOffers, LiveOffers, NativeExit, PlaybackFailure,
    PlayerAdapter, PreviewPhase, ReadoutEvent, ReleaseEvent, ReloadOutcome, StartHooks,
    ABR_FAILURE_ORIGINAL_DEADLINE, ABR_FAILURE_ORIGINAL_HTTP, ABR_FAILURE_ORIGINAL_OPEN,
    ABR_FAILURE_ORIGINAL_TRANSPORT, PLAY_RATES, RATE_NORMAL, RELEASE_DEADLINE, SPEED_MAX_FPS,
};
use plx_media::route::flight_rig::FlightRig;
use plx_media::route::{self, PlaybackSession, RouteStartAttempt};
use plx_os::devcaps::{AudioStack, LoadVideo};
use plx_play_feed::control::FeedBackend;
use plx_play_feed::feed_resources::FeedResources;
use plx_play_feed::feed_state::{Engine, FeedPace, Source, AQ_AUDIO_BYTES, AQ_VIDEO_BYTES};
use plx_play_feed::native_executor::{feed_both_lanes, settle_pcm_lead, FeedEngineHooks};
use plx_play_feed::physical::probe::Probe;
use plx_play_feed::physical::FeedSet;
use plx_play_feed::shared::{self, FEED_SHARED, FEED_TX};
use plx_play_feed::DoviConfig;
use plx_playback_contract::feed::{DisplayFacts, FeedDiag, SinkPhase};
use plx_playback_contract::packet_sink::{PacketSink, SinkEnvelope, SinkEpoch};
use plx_telemetry::telemetry::classes::DemuxExitClass;
use std::cell::RefMut;
use std::os::raw::{c_char, c_int};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::Arc;
use std::time::Duration;

fn raw_sink() -> HostSinkProxy {
    HostSinkProxy(ffi_host::raw_no_frames_sink)
}

fn sink() -> HostSinkProxy {
    HostSinkProxy(ffi_host::fenced_no_frames_sink)
}

fn release_step_shim(step: StarfishReleaseStep) {
    ts::release_step(step);
}

fn install_sf_event_hooks() {
    let _ = plx_feed_starfish::sf_event::install(&SfEventHooks {
        audio_rebuild_presented: ts::audio_rebuild_presented,
    });
}

fn reset_session() {
    plx_play_feed::ff_test_support::reset_session_for_test(&mut plx_media::player::reset_common_for_test);
}

fn reset_session_for_reload() {
    plx_play_feed::ff_test_support::reset_session_for_reload_for_test(
        &mut plx_media::player::reset_common_for_reload_for_test,
    );
}

thread_local! {
    static TEST_CLOCK_US: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn test_clock_us() -> u64 {
    TEST_CLOCK_US.with(|c| c.get())
}

fn demux_transport() -> plx_play_feed::DemuxTransport {
    plx_play_feed::DemuxTransport::new(
        plx_media::curlio::range_factory(),
        plx_media::curlio::CREDENTIAL_GATE,
    )
}

fn demux_session(
    attempt: plx_playback_contract::AttemptId,
    native_epoch: u32,
) -> Box<dyn plx_playback_contract::demux::DemuxSession> {
    plx_play_feed::demux_clock::FeedDemuxSession::capture(
        attempt,
        native_epoch,
        plx_play_feed::demux_clock::DemuxMediaHooks {
            exit_latch: ts::demux_exit_latch,
            replace_track_names: ts::replace_track_names,
        },
        ts::PlayerDemuxSubtitle::new,
    )
}

const TEST_ENGINE_HOOKS: FeedEngineHooks = FeedEngineHooks {
    demux_transport,
    load_refusal_latch: DemuxExitClass::LoadRefused.latch(),
    receiver_lease_refused_latch: DemuxExitClass::ReceiverLeaseRefused.latch(),
    receiver_seam_unavailable_latch: DemuxExitClass::ReceiverSeamUnavailable.latch(),
    side_reader_job: ts::SUBSIDE_JOB,
    feed_clock_us: test_clock_us,
};

const START_HOOKS: StartHooks = StartHooks {
    demux_session,
    play_url: plx_play_feed::playurl::playurl,
};

struct StarfishAdapter {
    pa: PlayerAdapter,
    probe: Probe,
    starfish: Arc<StarfishPacketSink>,
}

impl StarfishAdapter {
    fn new(mt: MainThread) -> Self {
        install_sf_event_hooks();
        let starfish = Arc::new(ffi_host::no_frames_packet_sink(
            ts::exported_window_created,
            release_step_shim,
            ts::exported_window_destroyed,
        ));
        let set = FeedSet::new(FeedBackend::new(FeedResources::new(
            &FEED_SHARED,
            &TEST_ENGINE_HOOKS,
            Arc::clone(&starfish) as Arc<dyn PacketSink>,
        )));
        let (probe, physical) = Probe::new(set);
        let mut pa = PlayerAdapter::new(mt);
        ts::install_physical_for_test(&mut pa, physical, START_HOOKS);
        Self { pa, probe, starfish }
    }

    fn engine(&self) -> Option<RefMut<'_, Engine>> {
        self.probe.engine()
    }

    fn install(&mut self, eng: Engine) {
        self.pa.bind_test_feed_attempt();
        self.probe.resources(|r| r.install(eng));
    }

    fn mt(&self) -> &MainThread {
        self.pa.mt()
    }

    fn is_live(&self) -> bool {
        self.pa.is_live()
    }

    fn has_pending_release(&self) -> bool {
        self.probe.resources(|r| r.has_pending_release())
    }

    fn has_abandoned_load(&mut self) -> bool {
        self.pa.has_abandoned_load()
    }

    fn reap_abandoned_load(&mut self) -> bool {
        self.pa.reap_abandoned_load()
    }
}

fn streaming_engine_with_sink(
    starfish: Arc<StarfishPacketSink>,
    native_epoch: u32,
) -> Engine {
    FEED_SHARED.ensure_initial_clock_hold_for_test();
    starfish.sync_epoch_for_stop(native_epoch);
    starfish.set_phase_for_test(SinkPhase::Presenting);
    if native_epoch != 0 {
        FEED_SHARED.sink_mailbox.arm_epoch(SinkEpoch(native_epoch));
    }
    Engine {
        shared: &FEED_SHARED,
        attempt: RouteStartAttempt::fixture().contract_id(),
        native_epoch,
        stage: SinkPhase::Presenting,
        eos_pushed: false,
        rebase_pending: false,
        rebase_drops: 0,
        seek_armed_at: 0,
        seek_retries: 0,
        segment_landing: None,
        flushed: false,
        presentation_rearm_pending: false,
        seek_clock_gated: false,
        progressive_hold: plx_play_feed::feed_state::ProgressiveHoldWatch::default(),
        hls_debt: plx_play_feed::feed_state::ProgressiveHoldWatch::default(),
        hls_video_headroom_granted: false,
        max_fed_video_pts: 0,
        max_fed_audio_pts: 0,
        audio_start_fp: None,
        audio_stale_dropped: 0,
        pcm_sink_lead_ns: 0,
        pcm_lead_pending: false,
        feed_pace: FeedPace::default(),
        seek_base_pts: 0,
        prime_play: true,
        startup_controlled: false,
        startup_user_held: false,
        startup_play_commanded: false,
        startup_first_play_done: false,
        startup_play_refused: false,
        startup_immediate_play: false,
        aq_video: Some(plx_play_feed::aq::aq_new(AQ_VIDEO_BYTES)),
        aq_audio: Some(plx_play_feed::aq::aq_new(AQ_AUDIO_BYTES)),
        hs: Engine::host_http_stream_for_test(),
        pending_video: None,
        pending_audio: None,
        source: Source::Stream,
        stream_th: None,
        side_reader: Box::new(plx_play_feed::side_reader::SideReaderOpen::new(
            Default::default(),
            ts::SUBSIDE_JOB,
        )),
        preview_abandon: false,
        dv_start: plx_play_feed::dv_start::Guard::inert(),
        hbr_carrier: false,
        packet_sink: starfish,
    }
}

fn streaming_engine_for_test(native_epoch: u32) -> Engine {
    let sink = Arc::new(StarfishPacketSink::for_engine(
        ffi_host::fenced_no_frames_sink,
        &FEED_SHARED,
        native_epoch,
        false,
    ));
    streaming_engine_with_sink(sink, native_epoch)
}

fn assert_transport_copies_agree(ps: &PlaybackSession) {
    assert_eq!(
        FEED_TX.paused.load(Relaxed),
        ps.readout().paused(),
        "the feed's Pause and the readout's disagree"
    );
    assert_eq!(
        FEED_TX.seek_preroll_active(),
        ps.readout().seek_preroll(),
        "the feed's preroll and the readout's disagree"
    );
    assert_eq!(
        FEED_TX.feed_allowed(),
        ps.readout().feed_allowed(),
        "the feed's gate and the readout's derivation of it disagree"
    );
}

fn diag(ps: &PlaybackSession) -> plx_media::player::Diag {
    ts::diag_with(ps, DisplayFacts::NONE, false)
}

fn build_av_payload_at(
    ps: &PlaybackSession,
    video: &str,
    audio: &str,
    env: SinkEnvelope,
    rate: i32,
) -> String {
    let session_open = ts::capture_session_open(ps, rate);
    build_av_payload_from_session(&session_open, video, audio, env)
}

fn build_av_payload(ps: &PlaybackSession, video: &str, audio: &str, env: SinkEnvelope) -> String {
    build_av_payload_at(ps, video, audio, env, FEED_SHARED.applied_rate_permille.load(Relaxed))
}

fn with_dolby_hdr(p: &str, video: &str, dv: plx_data::metadata::DvPresentation) -> String {
    let (payload, notice) = with_dolby_hdr_info(
        p,
        video,
        dv.declared().map(|n| DoviConfig {
            profile_id: n.profile_id,
            track_type: n.track_type,
            encryption_type: n.encryption_type,
        }),
        dv.declared().is_some() && plx_data::metadata::dv_node_suppressed(),
    );
    if let Some(line) = notice {
        plx_base::eventlog::log(&line);
    }
    payload
}

fn with_imm(p: &str, audio: &str, atmos: bool) -> String {
    let (payload, notice) = with_immersive(p, audio, atmos);
    if let Some(line) = notice {
        plx_base::eventlog::log(&line);
    }
    payload
}

fn with_window_id(mt: &MainThread, p: &str) -> String {
    with_window_id_on(
        mt,
        ffi_host::fenced_no_frames_sink(),
        "@APPID@",
        ts::exported_window_created,
        p,
    )
}

fn load_thread(payload: native_load::SendPtr<c_char>, epoch: u32, pcm_lead: PcmLead) {
    native_load::load_thread(
        ffi_host::fenced_no_frames_sink,
        &FEED_SHARED,
        plx_feed_starfish::receiver_carrier::active_carrier(),
        payload,
        epoch,
        pcm_lead,
    );
}

fn release_native_object_for_test(mt: &MainThread, epoch: u32) -> plx_playback_contract::ReleaseStatus {
    let hooks = ffi_host::no_frames_release_hooks(release_step_shim, ts::exported_window_destroyed);
    release_native_object_timed(mt, epoch, &mut TeardownSpans::new(), &FEED_SHARED, &hooks)
}

// =================================================================================================
// 1. native_lifecycle_host_seam_tests (7 tests)
// =================================================================================================
mod native_lifecycle_host_seam_tests {
    use super::*;

    struct FreshProcess;

    impl Drop for FreshProcess {
        fn drop(&mut self) {
            ffi_host::reset_native_lifecycle_for_test();
            ffi_host::force_clocksink_for_test(false);
            reset_session();
        }
    }

    struct Consented(Option<plx_telemetry::telemetry::consent::Consent>);

    impl Consented {
        fn grant() -> Self {
            use plx_telemetry::telemetry::consent::{self, Consent};
            let previous = consent::current();
            let mut granted = Consent::default();
            granted.errors = true;
            granted.asked_version = consent::POLICY_VERSION;
            consent::install(granted);
            plx_telemetry::telemetry::window::close_cycle_for_test();
            plx_telemetry::telemetry::window::take_recorded_for_test();
            Self(previous)
        }

        fn grant_in_cycle() -> Self {
            let granted = Self::grant();
            plx_telemetry::telemetry::window::lifecycle(0x103, true);
            plx_telemetry::telemetry::window::take_recorded_for_test();
            granted
        }
    }

    impl Drop for Consented {
        fn drop(&mut self) {
            plx_telemetry::telemetry::consent::install(self.0.take().unwrap_or_default());
            plx_telemetry::telemetry::window::close_cycle_for_test();
            plx_telemetry::telemetry::window::take_recorded_for_test();
        }
    }

    fn loaded_epoch(mt: &MainThread) -> u32 {
        let epoch = FEED_SHARED.begin_native_session().expect("native epoch");
        assert_eq!(unsafe { sink().load(c"{}".as_ptr(), epoch) }, 1);
        assert_eq!(unsafe { sink().ready(mt) }, 1);
        epoch
    }

    #[test]
    fn a_proven_release_leaves_unload_destroyed_and_window_destroy_in_order() {
        let _serial = plx_base::testlock::serial();
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        reset_session();
        let _fresh_process = FreshProcess;
        let consent = Consented::grant_in_cycle();
        let mt = unsafe { MainThread::assume() };
        let epoch = loaded_epoch(&mt);
        assert_eq!(
            release_native_object_for_test(&mt, epoch),
            plx_playback_contract::ReleaseStatus::Released
        );
        assert_eq!(
            plx_telemetry::telemetry::window::take_recorded_for_test(),
            ["native_unload", "native_destroyed", "exported_window_destroy"],
        );
        drop(consent);
    }

    #[test]
    fn an_unproven_release_records_quarantine_not_destroyed() {
        let _serial = plx_base::testlock::serial();
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        reset_session();
        let _fresh_process = FreshProcess;
        let consent = Consented::grant_in_cycle();
        let mt = unsafe { MainThread::assume() };
        let epoch = loaded_epoch(&mt);
        ffi_host::force_callback_intercepts_for_test(0);
        assert_eq!(
            release_native_object_for_test(&mt, epoch),
            plx_playback_contract::ReleaseStatus::Quarantined
        );
        assert_eq!(
            plx_telemetry::telemetry::window::take_recorded_for_test(),
            ["native_unload", "native_quarantined", "exported_window_destroy"],
        );
        drop(consent);
    }

    #[test]
    fn a_seam_rejected_destroy_is_recorded_as_quarantine() {
        let _serial = plx_base::testlock::serial();
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        reset_session();
        let _fresh_process = FreshProcess;
        let consent = Consented::grant_in_cycle();
        let mt = unsafe { MainThread::assume() };
        let epoch = loaded_epoch(&mt);
        ffi_host::force_destroy_refusal_for_test(true);
        assert_eq!(
            release_native_object_for_test(&mt, epoch),
            plx_playback_contract::ReleaseStatus::Quarantined
        );
        let recorded = plx_telemetry::telemetry::window::take_recorded_for_test();
        assert!(recorded.contains(&"native_quarantined"), "{recorded:?}");
        assert!(!recorded.contains(&"native_destroyed"), "{recorded:?}");
        drop(consent);
    }

    #[test]
    fn the_acb_plane_unload_is_a_step_only_when_acb_is_the_plane() {
        let _serial = plx_base::testlock::serial();
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        reset_session();
        let _fresh_process = FreshProcess;
        let consent = Consented::grant_in_cycle();
        let mt = unsafe { MainThread::assume() };
        let epoch = loaded_epoch(&mt);
        plx_acb::plane::installed().boot(plx_acb::plane::PlaneFacts { handle: true, player_type: 0 });
        let _ = release_native_object_for_test(&mt, epoch);
        plx_acb::plane::installed().reset_for_test();
        let recorded = plx_telemetry::telemetry::window::take_recorded_for_test();
        let at = |label| recorded.iter().position(|l| *l == label);
        assert!(
            at("native_unload") < at("acb_plane_unload")
                && at("acb_plane_unload") < at("native_destroyed"),
            "{recorded:?}",
        );
        drop(consent);
    }

    #[test]
    fn without_a_dispatchable_object_or_an_exported_window_nothing_is_recorded() {
        let _serial = plx_base::testlock::serial();
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(false);
        reset_session();
        let _fresh_process = FreshProcess;
        let consent = Consented::grant_in_cycle();
        let mt = unsafe { MainThread::assume() };
        let epoch = FEED_SHARED.begin_native_session().expect("native epoch");
        let _ = release_native_object_for_test(&mt, epoch);
        assert!(
            plx_telemetry::telemetry::window::take_recorded_for_test().is_empty(),
            "the seam's destroy_window is a no-op outside exported-window mode, so it is not a step",
        );
        drop(consent);
    }

    #[test]
    fn creating_the_exported_window_is_a_step_only_in_that_mode() {
        let _serial = plx_base::testlock::serial();
        ffi_host::reset_native_lifecycle_for_test();
        reset_session();
        let _fresh_process = FreshProcess;
        let consent = Consented::grant_in_cycle();
        let mt = unsafe { MainThread::assume() };
        ffi_host::force_clocksink_for_test(false);
        let _ = with_window_id(&mt, "{}");
        assert!(plx_telemetry::telemetry::window::take_recorded_for_test().is_empty());
        ffi_host::force_clocksink_for_test(true);
        let _ = with_window_id(&mt, "{}");
        assert_eq!(
            plx_telemetry::telemetry::window::take_recorded_for_test(),
            ["exported_window_create"],
        );
        drop(consent);
    }

    fn engine_comes_and_goes(mt: &MainThread) {
        let _ = with_window_id(mt, "{}");
        let epoch = loaded_epoch(mt);
        let _ = release_native_object_for_test(mt, epoch);
    }

    #[test]
    fn trailer_starts_and_reloads_add_no_window_crumbs_and_a_whole_cycle_fits_the_ring() {
        use plx_telemetry::telemetry::window::{self, Observation, Stage};
        let _serial = plx_base::testlock::serial();
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        reset_session();
        let _fresh_process = FreshProcess;
        let consent = Consented::grant();
        let mt = unsafe { MainThread::assume() };
        let step = |stage| window::record(Observation::step(stage, Some(true)));
        let mut ring = Vec::new();

        for _ in 0..6 {
            engine_comes_and_goes(&mt);
        }
        assert_eq!(
            window::take_recorded_for_test(),
            Vec::<&str>::new(),
            "browsing trailers and reloading engines is not a lifecycle cycle",
        );

        window::lifecycle(0x103, true);
        step(Stage::WaylandReleased);
        window::lifecycle(0x104, true);
        let epoch = loaded_epoch(&mt);
        let _ = release_native_object_for_test(&mt, epoch);
        step(Stage::BackgroundDone);
        ring.extend(window::take_recorded_for_test());

        window::lifecycle(0x105, true);
        window::lifecycle(0x106, true);
        step(Stage::WmQuery);
        step(Stage::WmReady);
        let _ = with_window_id(&mt, "{}");
        step(Stage::ForegroundDone);
        ring.extend(window::take_recorded_for_test());

        engine_comes_and_goes(&mt);
        step(Stage::FirstFrame);
        step(Stage::FirstSwapComplete);
        engine_comes_and_goes(&mt);
        ring.extend(window::take_recorded_for_test());

        assert_eq!(
            ring,
            [
                "will_background", "wayland_released", "did_background", "native_unload",
                "native_destroyed", "exported_window_destroy", "background_done",
                "will_foreground", "did_foreground", "wm_query", "wm_ready",
                "exported_window_create", "foreground_done", "first_frame", "first_swap_complete",
            ],
        );
        assert!(ring.len() <= window::LIMIT);
        drop(consent);
    }
}

// =================================================================================================
// 2. off_frame_release_tests (15 tests)
// =================================================================================================
mod off_frame_release_tests {
    use super::*;

    const UNLOAD_MS: u64 = 400;

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            ffi_host::reset_native_lifecycle_for_test();
            ffi_host::force_clocksink_for_test(false);
            FEED_SHARED.test_force_native_idle();
            reset_session();
            route::reset_player_control_for_test(route::idle_session_for_test());
        }
    }

    fn ready_now() -> c_int {
        unsafe { sink().ready(&MainThread::assume()) }
    }

    fn playing_engine(sa: &mut StarfishAdapter) -> u32 {
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        assert_eq!(unsafe { sink().load(c"{}".as_ptr(), epoch) }, 1);
        assert!(FEED_SHARED.mark_native_load_returned(epoch, None).is_some());
        let eng = streaming_engine_with_sink(Arc::clone(&sa.starfish), epoch);
        sa.install(eng);
        assert_ne!(
            ready_now(),
            0,
            "PRECONDITION FAILED: the object must be dispatchable, or the stop has nothing to Unload"
        );
        epoch
    }

    fn arm(ps: &PlaybackSession) -> StarfishAdapter {
        reset_session();
        route::reset_player_control_for_test(ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        StarfishAdapter::new(unsafe { MainThread::assume() })
    }

    #[test]
    fn server_stop_releases_a_loaded_engine_off_the_frame() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        playing_engine(&mut sa);
        route::note_engine_failure(&mut ps, ts::RuntimeFailure::ServerStopped, 0);
        ffi_host::delay_unload_for_test(UNLOAD_MS);

        ts::release_server_stopped_engine(&mut ps, &mut sa.pa);

        assert!(!sa.is_live());
        assert!(sa.has_pending_release(), "the Unload must run off the frame thread");
        ts::finish_release_for_test(&mut sa.pa);
        assert_eq!(ts::error_for_test(&ps).kind, FailureKind::ServerStopped);
    }

    #[test]
    fn a_stop_returns_before_the_unload_and_the_next_start_is_deferred_until_its_tail_ran() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        let epoch = playing_engine(&mut sa);
        ffi_host::delay_unload_for_test(UNLOAD_MS);

        let started = std::time::Instant::now();
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        let stop = started.elapsed();
        assert!(
            stop < std::time::Duration::from_millis(UNLOAD_MS / 4),
            "the stop held the frame for {stop:?} on a {UNLOAD_MS} ms Unload"
        );
        assert!(!sa.is_live());
        assert!(sa.has_pending_release());

        let before = FEED_SHARED.dg_cb_count.load(Relaxed);
        sf_on_event(epoch, 5, 0, std::ptr::null());
        assert_eq!(FEED_SHARED.dg_cb_count.load(Relaxed), before);
        assert!(FEED_SHARED.begin_native_session().is_none());
        assert!(!ts::poll_release(&mut ps, &mut sa.pa, std::time::Instant::now()));

        let before_start = std::time::Instant::now();
        let outcome = ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa);
        assert_eq!(outcome, BufferfeedStartOutcome::Deferred);
        assert!(before_start.elapsed() < std::time::Duration::from_millis(UNLOAD_MS / 4));
        assert!(sa.has_pending_release());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ts::poll_release(&mut ps, &mut sa.pa, std::time::Instant::now()) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(started.elapsed() >= std::time::Duration::from_millis(UNLOAD_MS));
        assert!(!sa.has_pending_release());
        assert_eq!(ready_now(), 0);
        assert!(!ffi_host::lifecycle_blocked_for_test());
        let next = FEED_SHARED.begin_native_session().expect("native sessions resume");
        assert!(FEED_SHARED.retire_native_session(next));
    }

    #[test]
    fn the_frame_poll_finishes_a_returned_unload_and_exit_waits_for_a_running_one() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;

        playing_engine(&mut sa);
        ffi_host::delay_unload_for_test(50);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(sa.has_pending_release());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ts::poll_release(&mut ps, &mut sa.pa, std::time::Instant::now()) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!sa.has_pending_release());
        assert_eq!(ready_now(), 0);
        assert!(!ffi_host::lifecycle_blocked_for_test());

        route::reset_player_control_for_test(&ps);
        playing_engine(&mut sa);
        ffi_host::delay_unload_for_test(UNLOAD_MS);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(sa.has_pending_release());
        ts::finish_release_for_test(&mut sa.pa);
        assert!(!sa.has_pending_release());
        assert_eq!(ready_now(), 0);
        assert!(!ffi_host::lifecycle_blocked_for_test());
    }

    #[test]
    fn the_releases_own_unloadcompleted_does_not_count_into_the_next_sessions_diagnostics() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        playing_engine(&mut sa);
        ffi_host::delay_unload_for_test(50);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(sa.has_pending_release());
        ts::finish_release_for_test(&mut sa.pa);
        assert!(!ffi_host::lifecycle_blocked_for_test());
        assert_eq!(FEED_SHARED.dg_cb_count.load(Relaxed), 0);
        assert_eq!(FEED_SHARED.dg_cb_err_at.load(Relaxed), 0);
    }

    #[test]
    fn taking_the_token_or_splitting_never_waits_for_a_running_unload() {
        for use_split in [false, true] {
            let mut ps = PlaybackSession::IDLE;
            let _serial = plx_base::testlock::serial();
            let mut sa = arm(&ps);
            let _cleanup = Cleanup;
            playing_engine(&mut sa);
            ffi_host::delay_unload_for_test(UNLOAD_MS);
            let started = std::time::Instant::now();
            ts::stop_bufferfeed(&mut ps, &mut sa.pa);
            assert!(sa.has_pending_release());
            let before = std::time::Instant::now();
            if use_split {
                let _ = sa.probe.engine();
                let _ = sa.mt();
            } else {
                let _ = sa.mt();
            }
            assert!(before.elapsed() < std::time::Duration::from_millis(UNLOAD_MS / 4));
            assert_eq!(sa.probe.pause_fenced_sink(sa.mt()), 0);
            assert!(sa.has_pending_release());
            ts::finish_release_for_test(&mut sa.pa);
            assert!(started.elapsed() >= std::time::Duration::from_millis(UNLOAD_MS));
            assert_eq!(ready_now(), 0);
            assert!(!ffi_host::lifecycle_blocked_for_test());
        }
    }

    #[test]
    fn a_refused_unload_thread_unloads_on_the_main_thread_and_still_d1s() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        playing_engine(&mut sa);
        ffi_host::delay_unload_for_test(150);
        sa.starfish.set_unload_spawner_for_test(|_| None);
        let started = std::time::Instant::now();
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(started.elapsed() >= std::time::Duration::from_millis(150));
        assert!(!sa.has_pending_release());
        assert_eq!(ready_now(), 0);
        assert!(!ffi_host::lifecycle_blocked_for_test());
    }

    struct ReleaseUnloadOnDrop;
    impl Drop for ReleaseUnloadOnDrop {
        fn drop(&mut self) {
            ffi_host::release_unload_for_test();
        }
    }

    #[test]
    fn a_start_over_an_unload_that_never_returns_does_not_block_and_fails_typed_at_the_deadline() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        let _release = ReleaseUnloadOnDrop;
        playing_engine(&mut sa);
        ffi_host::hold_unload_for_test();
        let t_stop = std::time::Instant::now();
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(sa.has_pending_release());
        let helper = std::thread::Builder::new()
            .name("test-unload-release".into())
            .spawn(|| {
                std::thread::sleep(std::time::Duration::from_secs(3));
                ffi_host::release_unload_for_test();
            })
            .expect("spawn helper");

        let started = std::time::Instant::now();
        let outcome = ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa);
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_millis(50));
        assert_eq!(outcome, BufferfeedStartOutcome::Deferred);
        assert!(!sa.is_live());
        assert!(FEED_SHARED.begin_native_session().is_none());
        assert!(sa.has_pending_release());
        assert_eq!(ts::state(&ps), plx_media::player::PlaybackState::Resolving);

        let t0 = t_stop;
        assert!(!ts::poll_release(&mut ps, &mut sa.pa, t0 + RELEASE_DEADLINE - std::time::Duration::from_millis(1)));
        assert_ne!(ts::error_for_test(&ps).kind, FailureKind::ReleaseTimeout);
        assert!(!ts::poll_release(&mut ps, &mut sa.pa, t0 + RELEASE_DEADLINE + std::time::Duration::from_secs(5)));
        assert_eq!(ts::state(&ps), plx_media::player::PlaybackState::Error);
        let shape = ts::error_for_test(&ps);
        assert_eq!(shape.kind, FailureKind::ReleaseTimeout);
        assert_eq!(shape.kind.code(), "release_timeout");
        let actions = ts::failure_actions(
            &PlaybackFailure::for_test(
                shape.kind,
                plx_plex::plex::session::DirectPlayMode::Auto,
                FrozenOffers { can_retry: true, quality_carriable: true },
            ),
            LiveOffers { repair_idle: true, tracks_available: false, versions_available: false },
        );
        assert!(actions.contains(&FailureAction::TryAgain), "{actions:?}");

        assert_eq!(ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa), BufferfeedStartOutcome::Failed);
        assert!(!sa.is_live());
        assert_eq!(ts::error_for_test(&ps).kind, FailureKind::ReleaseTimeout);
        assert_ne!(unsafe { raw_sink().ready(&MainThread::assume()) }, 0);
        assert!(sa.has_pending_release());
        assert!(sa.pa.release_overdue());

        helper.join().unwrap();
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ts::poll_release(&mut ps, &mut sa.pa, std::time::Instant::now()) {
            assert!(std::time::Instant::now() < give_up);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!sa.has_pending_release());
        assert_eq!(ready_now(), 0);
        assert!(!ffi_host::lifecycle_blocked_for_test());
        assert_ne!(ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa), BufferfeedStartOutcome::Deferred);
        assert_ne!(ts::error_for_test(&ps).kind, FailureKind::ReleaseTimeout);
    }

    #[test]
    fn a_stop_over_a_deferred_start_cancels_it() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        playing_engine(&mut sa);
        ffi_host::delay_unload_for_test(50);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(!ps.readout().start_queued());
        assert_eq!(ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa), BufferfeedStartOutcome::Deferred);
        assert!(ps.readout().start_queued());
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(!sa.pa.release_has_queued_start());
        assert!(!ps.readout().start_queued());
        assert_ne!(ts::state(&ps), plx_media::player::PlaybackState::Resolving);
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while sa.pa.release_busy() {
            assert!(std::time::Instant::now() < give_up);
            ts::poll_release(&mut ps, &mut sa.pa, std::time::Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!sa.is_live());
        assert_eq!(ready_now(), 0);
    }

    #[test]
    fn a_stop_after_a_landing_replaced_the_session_still_cancels_the_queued_start() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        playing_engine(&mut sa);
        ffi_host::delay_unload_for_test(50);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert_eq!(ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa), BufferfeedStartOutcome::Deferred);
        assert_eq!(ts::state(&ps), plx_media::player::PlaybackState::Resolving);
        ps = PlaybackSession::IDLE;
        assert!(!ps.readout().start_queued());
        assert!(sa.pa.release_has_queued_start());
        ts::release_step_adapter(&mut sa.pa, &mut ps, &ReleaseEvent::Tick { now: std::time::Instant::now() }, &mut Vec::new());
        assert_eq!(ts::state(&ps), plx_media::player::PlaybackState::Resolving);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(!sa.pa.release_has_queued_start());
        assert!(!ps.readout().start_queued());
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while sa.pa.release_busy() {
            assert!(std::time::Instant::now() < give_up);
            ts::poll_release(&mut ps, &mut sa.pa, std::time::Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!sa.is_live());
    }

    #[test]
    fn a_foreground_start_over_a_held_unload_parks_without_blocking_then_lands() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        let _release = ReleaseUnloadOnDrop;
        playing_engine(&mut sa);
        ffi_host::hold_unload_for_test();
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        let t = std::time::Instant::now();
        assert_eq!(ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa), BufferfeedStartOutcome::Deferred);
        assert!(ps.readout().start_queued());
        sa.pa.watch_queued_start();
        assert_eq!(sa.pa.take_queued_landing(), plx_media::player::adapter::QueuedLanding::Waiting);
        ts::poll_release(&mut ps, &mut sa.pa, std::time::Instant::now());
        assert!(t.elapsed() < std::time::Duration::from_millis(50));
        assert_eq!(sa.pa.take_queued_landing(), plx_media::player::adapter::QueuedLanding::Waiting);
        ffi_host::release_unload_for_test();
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let landing = loop {
            ts::poll_release(&mut ps, &mut sa.pa, std::time::Instant::now());
            match sa.pa.take_queued_landing() {
                plx_media::player::adapter::QueuedLanding::Waiting => {
                    assert!(std::time::Instant::now() < give_up);
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                other => break other,
            }
        };
        assert!(!matches!(landing, plx_media::player::adapter::QueuedLanding::Waiting | plx_media::player::adapter::QueuedLanding::Stale), "{landing:?}");
        assert!(!ps.readout().start_queued());
    }

    #[test]
    fn a_deferred_preview_start_is_settled_when_it_runs_not_when_queued() {
        for refuse in [false, true] {
            let mut ps = PlaybackSession::IDLE;
            let _serial = plx_base::testlock::serial();
            let mut sa = arm(&ps);
            let _cleanup = Cleanup;
            let _release = ReleaseUnloadOnDrop;
            ts::reset_preview_for_test();
            playing_engine(&mut sa);
            ffi_host::hold_unload_for_test();
            ts::stop_bufferfeed(&mut ps, &mut sa.pa);
            ts::set_phase_for_test(PreviewPhase::Fetching);
            assert_eq!(ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa), BufferfeedStartOutcome::Deferred);
            sa.pa.admit_preview_at_launch(true);
            assert_eq!(ts::phase_for_test(), PreviewPhase::Fetching);
            if refuse {
                let later = std::time::Instant::now() + RELEASE_DEADLINE + std::time::Duration::from_secs(1);
                ts::poll_release(&mut ps, &mut sa.pa, later);
                assert_eq!(ts::phase_for_test(), PreviewPhase::Idle);
            } else {
                ffi_host::release_unload_for_test();
                let give_up = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while ts::phase_for_test() == PreviewPhase::Fetching {
                    assert!(std::time::Instant::now() < give_up);
                    ts::poll_release(&mut ps, &mut sa.pa, std::time::Instant::now());
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                assert_eq!(ts::phase_for_test(), PreviewPhase::Idle);
            }
            ts::reset_preview_for_test();
        }
    }

    #[test]
    fn a_foreground_start_over_an_overdue_unload_fails_typed() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        let _release = ReleaseUnloadOnDrop;
        playing_engine(&mut sa);
        ffi_host::hold_unload_for_test();
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert_eq!(ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa), BufferfeedStartOutcome::Deferred);
        sa.pa.watch_queued_start();
        let later = std::time::Instant::now() + RELEASE_DEADLINE + std::time::Duration::from_secs(1);
        ts::poll_release(&mut ps, &mut sa.pa, later);
        assert_eq!(sa.pa.take_queued_landing(), plx_media::player::adapter::QueuedLanding::Failed);
        assert_eq!(ts::error_for_test(&ps).kind, FailureKind::ReleaseTimeout);
    }

    #[test]
    fn exit_with_an_unload_that_never_returns_is_bounded_and_reports_a_worker_in_firmware() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        let _release = ReleaseUnloadOnDrop;
        playing_engine(&mut sa);
        ffi_host::hold_unload_for_test();
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(sa.has_pending_release());
        let t0 = std::time::Instant::now();
        let mut ticks = 0u64;
        let exit = ts::exit_native_with(
            &mut ps,
            &mut sa.pa,
            || {
                ticks += 1;
                t0 + std::time::Duration::from_secs(ticks)
            },
            || {},
        );
        assert_eq!(exit, NativeExit::WorkerInFirmware);
        assert!(ticks >= 10);
        assert!(!sa.has_pending_release());
        let dropped = plx_play_feed::feed_state::engines_dropped_for_test();
        drop(sa);
        assert_eq!(plx_play_feed::feed_state::engines_dropped_for_test(), dropped);
        ffi_host::release_unload_for_test();
    }

    #[test]
    fn the_lifecycle_reset_waits_out_a_released_unload_worker() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        let _release = ReleaseUnloadOnDrop;
        playing_engine(&mut sa);
        ffi_host::hold_unload_for_test();
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert_eq!(ffi_host::unload_workers_for_test(), 1);
        ffi_host::reset_native_lifecycle_for_test();
        assert_eq!(ffi_host::unload_workers_for_test(), 0);
    }

    #[test]
    fn an_unloadcompleted_from_the_wrong_epoch_during_the_release_is_not_evidence() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut sa = arm(&ps);
        let _cleanup = Cleanup;
        let epoch = playing_engine(&mut sa);
        ffi_host::delay_unload_for_test(UNLOAD_MS);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(sa.has_pending_release());
        let before = FEED_SHARED.dg_cb_count.load(Relaxed);
        sf_on_event(epoch + 1, 23, 0, std::ptr::null());
        sf_on_event(0, 23, 0, std::ptr::null());
        assert_eq!(FEED_SHARED.dg_cb_count.load(Relaxed), before);
        assert!(!FEED_SHARED.native_unload_completed(epoch));
        ts::finish_release_for_test(&mut sa.pa);
        assert!(!ffi_host::lifecycle_blocked_for_test());
    }
}

// =================================================================================================
// 3. load_in_flight_tests (21 tests)
// =================================================================================================
mod load_in_flight_tests {
    use super::*;

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            ffi_host::reset_native_lifecycle_for_test();
            ffi_host::force_clocksink_for_test(false);
            ffi_host::set_load_in_flight_for_test(false);
            FEED_SHARED.test_force_native_idle();
            reset_session();
            route::reset_player_control_for_test(route::idle_session_for_test());
        }
    }

    fn engine_loading(sa: &StarfishAdapter, epoch: u32) -> Engine {
        let mut eng = streaming_engine_with_sink(Arc::clone(&sa.starfish), epoch);
        sa.starfish.set_phase_for_test(SinkPhase::Opening);
        eng.stage = SinkPhase::Opening;
        eng.rebase_pending = true;
        eng.prime_play = false;
        eng.max_fed_video_pts = 0;
        eng.max_fed_audio_pts = 0;
        eng
    }

    fn wait_for_load_in_flight() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ffi_host::load_in_flight_for_test() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn nothing_reaches_the_seam_while_load_is_still_in_flight() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;

        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        let eng = engine_loading(&sa, epoch);
        sa.install(eng);

        {
            const V_STEP_NS: i64 = 41_666_666;
            const A_STEP_NS: i64 = 21_333_333;
            const VIDEO_AUS: i64 = 30;
            const AUDIO_AUS: i64 = 20;
            let mut eng = sa.engine().expect("engine installed above");
            let au = [0u8; 32];
            let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
            for i in 0..VIDEO_AUS {
                plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, i * V_STEP_NS, c_int::from(i == 0), 1);
            }
            let qa = &mut **eng.aq_audio.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
            for i in 0..AUDIO_AUS {
                plx_play_feed::aq::aq_push(qa, au.as_ptr(), au.len() as c_int, i * A_STEP_NS, 1, 2);
            }
        }

        ffi_host::hold_load_for_test();
        let payload = std::ffi::CString::new("{}").unwrap();
        let payload_ptr = native_load::SendPtr(payload.as_ptr() as *mut c_char);
        let load_th = std::thread::Builder::new()
            .name("test-load-thread".into())
            .spawn(move || load_thread(payload_ptr, epoch, PcmLead::Off))
            .expect("spawn load_thread");

        wait_for_load_in_flight();

        for _ in 0..5 {
            ts::pump(&mut ps, &mut sa.pa, 1_000);
        }
        assert_eq!(ffi_host::in_flight_calls_for_test(), 0);
        assert!(!FEED_SHARED.native_load_returned(epoch));
        assert!(sa.engine().is_some_and(|e| e.stage == SinkPhase::Opening));

        ffi_host::release_load_for_test();
        load_th.join().expect("load_thread joins");

        let mut advanced = false;
        for _ in 0..20 {
            ts::pump(&mut ps, &mut sa.pa, 1_000);
            if sa.engine().is_some_and(|e| e.stage != SinkPhase::Opening) {
                advanced = true;
                break;
            }
        }
        assert!(FEED_SHARED.native_load_returned(epoch));
        assert!(advanced);
        assert!(ffi_host::play_calls_for_test() > 0);
    }

    #[test]
    fn losing_the_active_phase_while_still_deferred_fires_the_budget_instead_of_hanging() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;

        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        let eng = engine_loading(&sa, epoch);
        sa.install(eng);

        ffi_host::hold_load_for_test();
        let payload = std::ffi::CString::new("{}").unwrap();
        let payload_ptr = native_load::SendPtr(payload.as_ptr() as *mut c_char);
        let load_th = std::thread::Builder::new()
            .name("test-load-thread-2".into())
            .spawn(move || load_thread(payload_ptr, epoch, PcmLead::Off))
            .expect("spawn load_thread");
        wait_for_load_in_flight();

        assert!(!FEED_SHARED.native_load_returned(epoch));
        FEED_SHARED.with_native_session(epoch, shared::NativeEventClass::UnloadCompleted, 23, || {});
        assert!(FEED_SHARED.native_load_elapsed(epoch).is_none());
        assert!(!FEED_SHARED.load_failed.load(Acquire));
        ts::pump(&mut ps, &mut sa.pa, 1_000);
        assert!(FEED_SHARED.load_failed.load(Acquire));

        ffi_host::release_load_for_test();
        load_th.join().expect("load_thread joins");
    }

    #[test]
    fn native_load_budget_expiry_fires_load_failed() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;

        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        let eng = engine_loading(&sa, epoch);
        sa.install(eng);

        ffi_host::hold_load_for_test();
        let payload = std::ffi::CString::new("{}").unwrap();
        let payload_ptr = native_load::SendPtr(payload.as_ptr() as *mut c_char);
        let load_th = std::thread::Builder::new()
            .name("test-load-thread-budget".into())
            .spawn(move || load_thread(payload_ptr, epoch, PcmLead::Off))
            .expect("spawn load_thread");
        wait_for_load_in_flight();

        assert!(FEED_SHARED.test_backdate_native_load_issued(epoch, plx_play_feed::feed_pump::NATIVE_LOAD_BUDGET));
        assert!(FEED_SHARED.native_load_elapsed(epoch).is_some_and(|e| e >= plx_play_feed::feed_pump::NATIVE_LOAD_BUDGET));
        assert!(!FEED_SHARED.load_failed.load(Acquire));
        ts::pump(&mut ps, &mut sa.pa, 1_000);
        assert!(FEED_SHARED.load_failed.load(Acquire));

        ffi_host::release_load_for_test();
        load_th.join().expect("load_thread joins");
    }

    #[test]
    fn the_constructor_gate_reports_the_load_timeout_once_the_feeds_clock_passes_the_budget() {
        use plx_playback_contract::feed::{CtorGate, LoadTimeout};
        let budget = plx_play_feed::feed_pump::NATIVE_LOAD_BUDGET;
        let ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        let _cleanup = Cleanup;

        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        let eng = engine_loading(&sa, epoch);
        sa.install(eng);

        assert_eq!(ts::feed_ctor_gate(&mut sa.pa), CtorGate::Awaiting { timeout: None });
        let second = std::time::Duration::from_secs(1);
        assert!(FEED_SHARED.test_backdate_native_load_issued(epoch, budget - second));
        assert!(FEED_SHARED.native_load_elapsed(epoch).is_some_and(|e| e < budget));
        assert_eq!(ts::feed_ctor_gate(&mut sa.pa), CtorGate::Awaiting { timeout: None });
        assert!(!FEED_SHARED.load_failed.load(Acquire));
        assert!(FEED_SHARED.test_backdate_native_load_issued(epoch, second * 2));
        assert!(FEED_SHARED.native_load_elapsed(epoch).is_some_and(|e| e >= budget));
        let verdict = ts::feed_ctor_gate(&mut sa.pa);
        assert!(matches!(verdict, CtorGate::Awaiting { timeout: Some(LoadTimeout::Elapsed(e)) } if e >= budget));
        assert!(FEED_SHARED.load_failed.load(Acquire));
    }

    #[test]
    fn native_load_returned_loadcompleted_never_arrives_fires_load_failed() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        ffi_host::force_object_ready_for_test(true);
        let _cleanup = Cleanup;

        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        let eng = engine_loading(&sa, epoch);
        sa.install(eng);

        assert!(FEED_SHARED.mark_native_load_returned(epoch, None).is_some());
        assert!(FEED_SHARED.native_load_returned(epoch));
        assert!(!FEED_SHARED.load_completed.load(Relaxed));
        assert_ne!(unsafe { sink().ready(sa.mt()) }, 0);
        assert_eq!(unsafe { sink().is_load_completed(sa.mt()) }, 0);
        assert!(FEED_SHARED.test_backdate_native_load_returned(epoch, plx_play_feed::feed_pump::NATIVE_LOAD_BUDGET));
        assert!(FEED_SHARED.native_load_returned_elapsed(epoch).is_some_and(|e| e >= plx_play_feed::feed_pump::NATIVE_LOAD_BUDGET));
        assert!(!FEED_SHARED.load_failed.load(Acquire));

        ts::pump(&mut ps, &mut sa.pa, 1_000);
        assert!(FEED_SHARED.load_failed.load(Acquire));
    }

    #[test]
    fn the_gate_is_epoch_scoped() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;

        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        let eng = engine_loading(&sa, epoch);
        sa.install(eng);

        let payload = std::ffi::CString::new("{}").unwrap();
        assert_eq!(unsafe { sink().load(payload.as_ptr(), epoch) }, 1);
        ffi_host::set_load_in_flight_for_test(true);
        sf_on_event(epoch, 2, 0, c"{\"loadCompleted\":true}".as_ptr());

        ts::pump(&mut ps, &mut sa.pa, 1_000);
        assert_eq!(ffi_host::in_flight_calls_for_test(), 0);
        assert!(sa.engine().is_some_and(|e| e.stage == SinkPhase::Opening));

        let other_epoch = epoch.wrapping_add(1).max(1);
        assert_ne!(other_epoch, epoch);
        assert!(FEED_SHARED.mark_native_load_returned(other_epoch, None).is_none());
        assert!(!FEED_SHARED.native_load_returned(epoch));

        ts::pump(&mut ps, &mut sa.pa, 1_000);
        assert_eq!(ffi_host::in_flight_calls_for_test(), 0);
        assert!(sa.engine().is_some_and(|e| e.stage == SinkPhase::Opening));
        ffi_host::set_load_in_flight_for_test(false);
    }

    #[test]
    fn native_source_correction_ctor_wait_has_an_issued_budget() {
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&PlaybackSession::IDLE);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let mut ps = PlaybackSession::IDLE;
        let epoch = FEED_SHARED.begin_native_session().unwrap();
        let eng = engine_loading(&sa, epoch);
        sa.install(eng);
        assert_eq!(unsafe { sink().ready(sa.mt()) }, 0);
        ts::pump(&mut ps, &mut sa.pa, 1000);
        assert!(!FEED_SHARED.load_failed.load(Acquire));
        assert!(FEED_SHARED.test_backdate_native_load_issued(epoch, plx_play_feed::feed_pump::NATIVE_LOAD_BUDGET));
        ts::pump(&mut ps, &mut sa.pa, 1001);
        assert!(FEED_SHARED.load_failed.load(Acquire));
    }

    #[test]
    fn native_source_correction_stale_load_refusal_cannot_fail_new_epoch() {
        let _serial = plx_base::testlock::serial();
        reset_session();
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let mt = unsafe { MainThread::assume() };
        unsafe { sink().quarantine(&mt); }
        let old = FEED_SHARED.begin_native_session().unwrap();
        assert!(FEED_SHARED.retire_native_session(old));
        let current = FEED_SHARED.begin_native_session().unwrap();
        load_thread(native_load::SendPtr(c"{}".as_ptr() as *mut c_char), old, PcmLead::Off);
        assert!(!FEED_SHARED.load_failed.load(Acquire));
        assert!(!FEED_SHARED.native_load_returned(current));
        load_thread(native_load::SendPtr(c"{}".as_ptr() as *mut c_char), current, PcmLead::Off);
        assert!(FEED_SHARED.load_failed.load(Acquire));
    }

    #[test]
    fn native_ready_demux_failure_keeps_precedence_over_the_load_wait() {
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&PlaybackSession::IDLE);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        ffi_host::force_object_ready_for_test(true);
        let _cleanup = Cleanup;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let mut ps = PlaybackSession::IDLE;
        ps.begin_attempt_view(RouteStartAttempt::fixture(), AttemptBackend::Feed);
        let epoch = FEED_SHARED.begin_native_session().unwrap();
        let eng = engine_loading(&sa, epoch);
        sa.install(eng);
        ts::pump(&mut ps, &mut sa.pa, 1000);
        assert_eq!(ts::state(&ps), plx_media::player::PlaybackState::Connecting);
        FEED_SHARED.demux_failed.store(true, Release);
        ts::pump(&mut ps, &mut sa.pa, 1001);
        assert_eq!(ts::state(&ps), plx_media::player::PlaybackState::Error);
    }

    #[test]
    fn server_stop_parks_a_native_load_that_has_not_returned() {
        let mut ps = PlaybackSession::IDLE;
        let _flight = FlightRig::start(&mut ps, Duration::ZERO);
        reset_session();
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;

        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        let eng = engine_loading(&sa, epoch);
        ffi_host::hold_load_for_test();
        let payload_c = std::ffi::CString::new("{}").unwrap();
        let payload_ptr = native_load::SendPtr(payload_c.as_ptr() as *mut c_char);
        let worker = plx_base::task::spawn("test-server-stopped-load", move || {
            let _keep = payload_c;
            load_thread(payload_ptr, epoch, PcmLead::Off);
        }).expect("spawn the held Load");
        sa.starfish.set_open_worker_for_test(worker);
        sa.install(eng);
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let (result, returned) = std::sync::mpsc::channel();
        let watchdog = plx_base::task::spawn("test-server-stop-watchdog", move || {
            let returned_in_time = wait.recv_timeout(Duration::from_secs(5)).is_ok();
            ffi_host::release_load_for_test();
            let _ = result.send(returned_in_time);
        }).expect("spawn the held Load watchdog");
        wait_for_load_in_flight();

        ts::note_server_stop(route::playback_session_id(&ps), "rig-1", "admin stop", 12_000);
        ts::pump(&mut ps, &mut sa.pa, 1_000);
        let parked = !sa.is_live() && sa.has_abandoned_load();
        let _ = done.send(());
        plx_base::task::join("test-server-stop-watchdog", watchdog);
        let returned = returned.recv().unwrap();
        if sa.is_live() {
            ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while sa.has_abandoned_load() && !sa.reap_abandoned_load() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(returned);
        assert!(parked);
        assert_eq!(ts::error_for_test(&ps).kind, FailureKind::ServerStopped);
    }

    #[test]
    fn teardown_after_a_load_timeout_does_not_block_on_the_hung_load() {
        const WATCHDOG: Duration = Duration::from_secs(3);
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;

        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        let eng = engine_loading(&sa, epoch);
        ffi_host::hold_load_for_test();
        let payload_c = std::ffi::CString::new("{}").unwrap();
        let payload_ptr = native_load::SendPtr(payload_c.as_ptr() as *mut c_char);
        let worker = std::thread::Builder::new()
            .name("test-load-thread-hung".into())
            .spawn(move || {
                let _keep = payload_c;
                load_thread(payload_ptr, epoch, PcmLead::Off);
            })
            .expect("spawn load_thread");
        sa.starfish.set_open_worker_for_test(worker);
        sa.install(eng);
        wait_for_load_in_flight();

        assert!(FEED_SHARED.test_backdate_native_load_issued(epoch, plx_play_feed::feed_pump::NATIVE_LOAD_BUDGET));
        ts::pump(&mut ps, &mut sa.pa, 1_000);
        assert!(FEED_SHARED.load_timed_out.load(Acquire));

        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watchdog = {
            let (done, fired) = (done.clone(), fired.clone());
            std::thread::Builder::new().name("test-load-watchdog".into()).spawn(move || {
                let deadline = std::time::Instant::now() + WATCHDOG;
                while std::time::Instant::now() < deadline {
                    if done.load(Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                fired.store(true, Release);
                ffi_host::release_load_for_test();
            }).expect("spawn watchdog")
        };

        let started = std::time::Instant::now();
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        let elapsed = started.elapsed();
        done.store(true, Release);
        watchdog.join().unwrap();

        assert!(!fired.load(Acquire) && elapsed < Duration::from_secs(1));
        assert_eq!(ffi_host::in_flight_calls_for_test(), 0);
        assert!(!sa.is_live());
        assert!(sa.has_abandoned_load());
        assert_ne!(unsafe { sink().ready(sa.mt()) }, 0);
        assert!(FEED_SHARED.begin_native_session().is_none());

        for _ in 0..3 {
            assert!(!sa.reap_abandoned_load());
        }
        assert!(sa.has_abandoned_load());
        route::set_url(&mut ps, "http://127.0.0.1:1/hls/start.m3u8");
        assert!(ps.qualify_resolved_feed_offer(route::backend_policy::OfferId::FEED_ORIGINAL,
            route::CandidatePurpose::NewCandidate));
        assert_eq!(
            ts::start_bufferfeed_inner_res(&mut ps, &mut sa.pa).err(),
            Some(route::RouteStartResult::StartFailed),
        );
        assert_eq!(ffi_host::in_flight_calls_for_test(), 0);

        ffi_host::release_load_for_test();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !sa.reap_abandoned_load() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!sa.has_abandoned_load());
        assert_eq!(unsafe { sink().ready(sa.mt()) }, 0);
        assert!(!ffi_host::lifecycle_blocked_for_test());
        let next = FEED_SHARED.begin_native_session().expect("native sessions resume");
        assert!(FEED_SHARED.retire_native_session(next));
    }

    struct ReleaseLoadOnDrop;
    impl Drop for ReleaseLoadOnDrop {
        fn drop(&mut self) {
            ffi_host::release_load_for_test();
        }
    }

    fn install_engine_with_timed_out_load(ps: &mut PlaybackSession, sa: &mut StarfishAdapter) {
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        ps.begin_attempt_view(RouteStartAttempt::fixture(), AttemptBackend::Feed);
        let eng = engine_loading(sa, epoch);
        ffi_host::hold_load_for_test();
        let payload_c = std::ffi::CString::new("{}").unwrap();
        let payload_ptr = native_load::SendPtr(payload_c.as_ptr() as *mut c_char);
        let worker = std::thread::Builder::new()
            .name("test-load-thread-hung".into())
            .spawn(move || {
                let _keep = payload_c;
                load_thread(payload_ptr, epoch, PcmLead::Off);
            })
            .expect("spawn load_thread");
        sa.starfish.set_open_worker_for_test(worker);
        sa.install(eng);
        wait_for_load_in_flight();
        assert!(FEED_SHARED.test_backdate_native_load_issued(epoch, plx_play_feed::feed_pump::NATIVE_LOAD_BUDGET));
        ts::pump(ps, &mut sa.pa, 1_000);
        assert!(FEED_SHARED.load_timed_out.load(Acquire));
    }

    #[test]
    fn exit_after_a_load_timeout_never_quits_the_display_under_a_hung_load() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        install_engine_with_timed_out_load(&mut ps, &mut sa);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        let exit = ts::exit_native(&mut ps, &mut sa.pa);
        assert!(exit == NativeExit::WorkerInFirmware || !ffi_host::load_in_flight_for_test());
        assert_eq!(exit, NativeExit::WorkerInFirmware);
        assert!(!sa.has_abandoned_load());
        ffi_host::release_load_for_test();
    }

    fn scripted_diag() -> FeedDiag {
        FeedDiag {
            place_rv: -3, placed_w: 3840, placed_h: 2160, load_completed: true, cb_count: 41,
            aq_video: 9_000_001, aq_audio: 9_000_002, fed_v_pts: 10_400_000_000,
            fed_a_pts: 10_300_000_000, load_v: 2, load_a: 5, feed_state: 4, cb_err: 18, cb_err_at: 7,
            net_rx: 13_000_000, load_at: 4_200, frame_at: 5_300, video_fps_milli: 23_976,
            fed_v: 5_000, fed_a: 4_800, pushed_any: true,
        }
    }

    fn store_mailboxes(diag: &FeedDiag) {
        FEED_SHARED.dg_place_rv.store(diag.place_rv, Relaxed);
        FEED_SHARED.dg_placed_w.store(diag.placed_w, Relaxed);
        FEED_SHARED.dg_placed_h.store(diag.placed_h, Relaxed);
        FEED_SHARED.load_completed.store(diag.load_completed, Relaxed);
        FEED_SHARED.dg_cb_count.store(diag.cb_count, Relaxed);
        FEED_SHARED.dg_aq_video.store(diag.aq_video, Relaxed);
        FEED_SHARED.dg_aq_audio.store(diag.aq_audio, Relaxed);
        FEED_SHARED.dg_fed_v_pts.store(diag.fed_v_pts, Relaxed);
        FEED_SHARED.dg_fed_a_pts.store(diag.fed_a_pts, Relaxed);
        FEED_SHARED.dg_load_v.store(diag.load_v, Relaxed);
        FEED_SHARED.dg_load_a.store(diag.load_a, Relaxed);
        FEED_SHARED.dg_feed_state.store(diag.feed_state, Relaxed);
        FEED_SHARED.dg_cb_err.store(diag.cb_err, Relaxed);
        FEED_SHARED.dg_cb_err_at.store(diag.cb_err_at, Relaxed);
        FEED_SHARED.dg_net_rx.store(diag.net_rx, Relaxed);
        FEED_SHARED.dg_load_at.store(diag.load_at, Relaxed);
        FEED_SHARED.dg_frame_at.store(diag.frame_at, Relaxed);
        FEED_SHARED.video_fps_milli.store(diag.video_fps_milli, Relaxed);
        plx_play_feed::ff_test_support::store_diag_counters(diag.fed_v, diag.fed_a, diag.pushed_any);
    }

    fn diag_rows(d: &plx_media::player::Diag) -> FeedDiag {
        FeedDiag {
            place_rv: d.place_rv, placed_w: d.placed_w, placed_h: d.placed_h,
            load_completed: d.load_completed, cb_count: d.cb_count, aq_video: d.aq_video,
            aq_audio: d.aq_audio, fed_v_pts: d.fed_v_pts, fed_a_pts: d.fed_a_pts, load_v: d.load_v,
            load_a: d.load_a, feed_state: d.feed_state, cb_err: d.cb_err, cb_err_at: d.cb_err_at,
            net_rx: d.net_rx, load_at: d.load_at, frame_at: d.frame_at,
            video_fps_milli: d.video_fps_milli, fed_v: d.fed_v, fed_a: d.fed_a, pushed_any: d.pushed_any,
        }
    }

    fn show_live_rows(ps: &mut PlaybackSession, sa: &mut StarfishAdapter) {
        route::set_url(ps, "http://127.0.0.1:1/hls/start.m3u8");
        assert!(ps.qualify_resolved_feed_offer(route::backend_policy::OfferId::FEED_ORIGINAL,
            route::CandidatePurpose::NewCandidate));
        install_engine_with_timed_out_load(ps, sa);
        let live = scripted_diag();
        store_mailboxes(&live);
        ts::publish_feed_attempt_view(&mut sa.pa, ps);
        assert_eq!(diag_rows(&diag(ps)), live);
    }

    #[test]
    fn the_rows_after_a_real_stop_are_the_idle_rows() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        show_live_rows(&mut ps, &mut sa);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        let d = diag(&ps);
        assert_eq!(diag_rows(&d), FeedDiag::IDLE);
        assert_eq!(d.place_rv, i32::MIN);
        ffi_host::release_load_for_test();
    }

    #[test]
    fn the_rows_after_a_real_reload_are_the_idle_rows() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        show_live_rows(&mut ps, &mut sa);
        let outcome = ts::reload_transcode(&mut ps, &mut sa.pa, 0);
        let _ = ts::settle_reload(outcome, "test reload", &mut ps);
        let d = diag(&ps);
        assert_eq!(diag_rows(&d), FeedDiag::IDLE);
        ffi_host::release_load_for_test();
    }

    fn show_original_failure(ps: &mut PlaybackSession, sa: &mut StarfishAdapter) {
        show_live_rows(ps, sa);
        ts::note_original_failure(ps, ABR_FAILURE_ORIGINAL_HTTP, 503);
        assert_eq!(ps.readout().original_failure(), Some((ABR_FAILURE_ORIGINAL_HTTP, 503)));
    }

    #[test]
    fn a_real_stop_clears_the_original_failure() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        show_original_failure(&mut ps, &mut sa);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert_eq!(ps.readout().original_failure(), None);
        let d = diag(&ps);
        assert_eq!((d.abr_failure_kind, d.abr_failure_status), (0, 0));
        ffi_host::release_load_for_test();
    }

    #[test]
    fn a_rollback_reload_keeps_the_original_failure() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        show_original_failure(&mut ps, &mut sa);
        let outcome = ts::reload_transcode(&mut ps, &mut sa.pa, 0);
        let _ = ts::settle_reload(outcome, "test rollback reload", &mut ps);
        assert_eq!(ps.readout().original_failure(), Some((ABR_FAILURE_ORIGINAL_HTTP, 503)));
        let d = diag(&ps);
        assert_eq!((d.abr_failure_kind, d.abr_failure_status), (ABR_FAILURE_ORIGINAL_HTTP, 503));
        ffi_host::release_load_for_test();
    }

    #[test]
    fn a_workers_note_survives_the_reload_that_follows_it_and_the_new_opens_idle_shipment() {
        use plx_playback_contract::adaptive::{AdaptiveEffects, FailureEdit};
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        show_live_rows(&mut ps, &mut sa);
        let attempt = RouteStartAttempt::fixture();
        let (tx, inbox) = ts::readout_channel();
        ts::bind_abr_inbox(&mut sa.pa, attempt, inbox);
        let mut worker = ts::PlayerAdaptiveEffects::new(tx);
        worker.failure(FailureEdit::Noted { kind: ABR_FAILURE_ORIGINAL_DEADLINE, status: 0 });
        assert_eq!(ps.readout().original_failure(), None);

        let outcome = ts::reload_transcode(&mut ps, &mut sa.pa, 0);
        let _ = ts::settle_reload(outcome, "test reload", &mut ps);
        assert_eq!(ps.readout().original_failure(), Some((ABR_FAILURE_ORIGINAL_DEADLINE, 0)));

        ps.begin_attempt_view(attempt, AttemptBackend::Feed);
        let (tx, inbox) = ts::readout_channel();
        ts::bind_abr_inbox(&mut sa.pa, attempt, inbox);
        let mut renewed = ts::PlayerAdaptiveEffects::new(tx);
        renewed.readout(plx_playback_contract::adaptive::AbrReadout::IDLE);
        ts::drain_abr(&mut sa.pa, &mut ps);
        assert_eq!(ps.readout().original_failure(), Some((ABR_FAILURE_ORIGINAL_DEADLINE, 0)));
        renewed.failure(FailureEdit::Cleared);
        ts::drain_abr(&mut sa.pa, &mut ps);
        assert_eq!(ps.readout().original_failure(), None);

        renewed.failure(FailureEdit::Noted { kind: ABR_FAILURE_ORIGINAL_HTTP, status: 503 });
        renewed.failure(FailureEdit::Cleared);
        ts::drain_abr(&mut sa.pa, &mut ps);
        assert_eq!(ps.readout().original_failure(), None);
        renewed.failure(FailureEdit::Cleared);
        renewed.failure(FailureEdit::Noted { kind: ABR_FAILURE_ORIGINAL_OPEN, status: 0 });
        ts::drain_abr(&mut sa.pa, &mut ps);
        assert_eq!(ps.readout().original_failure(), Some((ABR_FAILURE_ORIGINAL_OPEN, 0)));
        ffi_host::release_load_for_test();
    }

    #[test]
    fn a_workers_note_before_a_real_stop_is_taken_in_and_then_cleared() {
        use plx_playback_contract::adaptive::{AdaptiveEffects, FailureEdit};
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        show_live_rows(&mut ps, &mut sa);
        let (tx, inbox) = ts::readout_channel();
        ts::bind_abr_inbox(&mut sa.pa, RouteStartAttempt::fixture(), inbox);
        let mut worker = ts::PlayerAdaptiveEffects::new(tx);
        worker.failure(FailureEdit::Noted { kind: ABR_FAILURE_ORIGINAL_TRANSPORT, status: 0 });
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert_eq!(ps.readout().original_failure(), None);
        ffi_host::release_load_for_test();
    }

    #[test]
    fn a_recovery_reload_refused_for_an_abandoned_load_still_reports_the_timeout() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        route::set_url(&mut ps, "http://127.0.0.1:1/hls/start.m3u8");
        assert!(ps.qualify_resolved_feed_offer(route::backend_policy::OfferId::FEED_ORIGINAL,
            route::CandidatePurpose::NewCandidate));
        install_engine_with_timed_out_load(&mut ps, &mut sa);

        let outcome = ts::reload_transcode(&mut ps, &mut sa.pa, 0);
        let started = ts::settle_reload(outcome, "test HLS recovery", &mut ps);
        assert!(!started);
        assert!(sa.has_abandoned_load());

        ts::pump(&mut ps, &mut sa.pa, 1_000);
        assert_eq!(ts::state(&ps), plx_media::player::PlaybackState::Error);
        assert_eq!(ts::error_for_test(&ps).kind, FailureKind::LoadTimeout);
        assert_eq!(ps.native_start_refused, Some(route::StartRefusal::LoadTimeout));
        assert!(diag(&ps).load_failed);
    }

    #[test]
    fn a_fresh_start_refused_for_an_abandoned_load_shows_an_error_with_try_again() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        install_engine_with_timed_out_load(&mut ps, &mut sa);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(sa.has_abandoned_load());

        assert!(!ts::start_bufferfeed(&mut ps, &mut sa.pa));
        assert!(!sa.is_live());
        assert!(sa.has_abandoned_load());

        assert_eq!(ts::state(&ps), plx_media::player::PlaybackState::Error);
        let shape = ts::error_for_test(&ps);
        assert_eq!(shape.kind, FailureKind::LoadTimeout);
        let actions = ts::failure_actions(
            &PlaybackFailure::for_test(
                shape.kind,
                plx_plex::plex::session::DirectPlayMode::Auto,
                FrozenOffers { can_retry: true, quality_carriable: true },
            ),
            LiveOffers { repair_idle: true, tracks_available: false, versions_available: false },
        );
        assert!(actions.contains(&FailureAction::TryAgain), "{actions:?}");
        assert!(diag(&ps).load_failed);

        ffi_host::release_load_for_test();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !sa.reap_abandoned_load() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = ts::start_bufferfeed(&mut ps, &mut sa.pa);
        assert_ne!(ts::state(&ps), plx_media::player::PlaybackState::Error);
    }

    #[test]
    fn a_reload_that_starts_after_a_refused_fresh_start_does_not_keep_the_refusals_error() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _release = ReleaseLoadOnDrop;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        install_engine_with_timed_out_load(&mut ps, &mut sa);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        assert!(sa.has_abandoned_load());
        route::set_url(&mut ps, "http://127.0.0.1:1/hls/start.m3u8");
        assert!(ps.qualify_resolved_feed_offer(route::backend_policy::OfferId::FEED_ORIGINAL,
            route::CandidatePurpose::NewCandidate));
        route::set_stream_acodec(&mut ps, "aac");

        assert_eq!(ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa), BufferfeedStartOutcome::Failed);
        assert!(ps.native_start_refused.is_some());

        ffi_host::release_load_for_test();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !sa.reap_abandoned_load() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let reload = ts::reload_transcode_tracked(&mut ps, &mut sa.pa, 0);
        assert!(matches!(reload, BufferfeedStartOutcome::Launched(_)), "{reload:?}");
        assert!(sa.is_live());
        assert_ne!(ts::state(&ps), plx_media::player::PlaybackState::Error);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
    }
}

// =================================================================================================
// 4. load_refusal_tests (1 test)
// =================================================================================================
mod load_refusal_tests {
    use super::*;

    const ECHO_SINK: &std::ffi::CStr =
        c"0 video/x-h264 (null) (null) 3840 2160 (null) 60.000000 0 0 0";
    const REFUSAL: &std::ffi::CStr = c"Resource Allocation Error";

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            reset_session();
            route::reset_player_control_for_test(route::idle_session_for_test());
        }
    }

    #[test]
    fn an_asynchronous_load_refusal_is_a_verdict_not_a_black_screen() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        let _cleanup = Cleanup;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        ps.begin_attempt_view(RouteStartAttempt::fixture(), AttemptBackend::Feed);
        let mut eng = streaming_engine_with_sink(Arc::clone(&sa.starfish), epoch);
        eng.native_epoch = epoch;
        sa.install(eng);

        sf_on_event(epoch, 13, 1, c"".as_ptr());
        sf_on_event(epoch, 14, 0, c"1".as_ptr());
        sf_on_event(epoch, 5, 0, ECHO_SINK.as_ptr());
        sf_on_event(epoch, 15, 0, c"1".as_ptr());
        sf_on_event(epoch, 8, 0, c"audio/mpeg".as_ptr());
        sf_on_event(epoch, 18, 601, REFUSAL.as_ptr());

        ts::pump(&mut ps, &mut sa.pa, 1_000);

        assert!(FEED_SHARED.load_failed.load(Acquire));
        assert_eq!(ts::state(&ps), plx_media::player::PlaybackState::Error);
        assert_eq!(ts::error_for_test(&ps).kind, FailureKind::TvPipeline);
    }
}

// =================================================================================================
// 5. native_seek_tests (6 tests)
// =================================================================================================
mod native_seek_tests {
    use super::*;

    const V_STEP_NS: i64 = 41_708_333;
    const TARGET_NS: i64 = 905_000_000_000;

    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            ffi_host::force_clocksink_for_test(false);
            ffi_host::reset_seek_probe_for_test(None);
            seek::set_seek_mode(SeekMode::Segment);
            FEED_SHARED.pts_shift.store(0, Relaxed);
            FEED_SHARED.seek_target_ns.store(-1, Relaxed);
            FEED_SHARED.pres_fed.store(0, Relaxed);
            FEED_TX.seek_to_ns.store(-1, Relaxed);
        }
    }

    fn arm(force_seek: Option<c_int>) -> Restore {
        ffi_host::force_clocksink_for_test(true);
        ffi_host::reset_seek_probe_for_test(force_seek);
        FEED_SHARED.pres_fed.store(plx_playback_contract::feed::PRES_NONE, Relaxed);
        FEED_TX.seek_to_ns.store(-1, Relaxed);
        Restore
    }

    fn engine_seeking() -> Engine {
        let mut eng = streaming_engine_for_test(0);
        eng.flushed = true;
        eng.rebase_pending = true;
        FEED_SHARED.seek_target_ns.store(TARGET_NS, Relaxed);
        let au = [0u8; 64];
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        for i in 0..60 {
            plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, TARGET_NS + i * V_STEP_NS, c_int::from(i == 0), 1);
        }
        eng
    }

    fn tick(eng: &mut Engine) {
        let mt = unsafe { MainThread::assume() };
        feed_both_lanes(&mt, eng, &FEED_TX, test_clock_us);
    }

    #[test]
    fn a_webos5_session_seeks_natively_and_never_reloads() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm(None);
        let facts = sink().display_facts();
        assert_eq!(facts.mode_tag, "exported");
        let mode = sink().select_seek_mode_for_test(true, false);
        assert_eq!(mode, SeekMode::NativeSeek);
        assert!(!ts::seek_reloads(effective_seek_style(mode)));
    }

    #[test]
    fn only_the_reload_mode_reloads_the_pipeline_on_a_seek() {
        assert!(ts::seek_reloads(effective_seek_style(SeekMode::Reload)));
        assert!(!ts::seek_reloads(effective_seek_style(SeekMode::Segment)));
        assert!(!ts::seek_reloads(effective_seek_style(SeekMode::NativeSeek)));
    }

    #[test]
    fn a_speed_makes_every_direct_play_seek_a_reload() {
        for mode in [SeekMode::Reload, SeekMode::Segment, SeekMode::NativeSeek] {
            let style = effective_seek_style(mode);
            assert!(ts::seek_must_reload(style, 1500, false));
            assert!(ts::seek_must_reload(style, 500, false));
            assert!(ts::seek_must_reload(style, RATE_NORMAL, true));
            assert_eq!(ts::seek_must_reload(style, RATE_NORMAL, false), ts::seek_reloads(style));
        }
    }

    #[test]
    fn the_landed_keyframe_is_the_native_seek_and_nothing_flushes() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm(None);
        seek::set_seek_mode(SeekMode::NativeSeek);
        let mut eng = engine_seeking();
        tick(&mut eng);

        assert_eq!(ffi_host::seek_log_for_test(), vec![TARGET_NS / 1_000_000]);
        assert_eq!(ffi_host::flush_calls_for_test(), 0);
        assert!(!eng.flushed && !eng.rebase_pending);
        assert_eq!(FEED_SHARED.pts_shift.load(Relaxed), 0);
        assert!(eng.max_fed_video_pts >= TARGET_NS);
        assert_eq!(seek::seek_mode(), SeekMode::NativeSeek);
    }

    #[test]
    fn a_pre_zero_keyframe_seeks_to_zero_not_negative() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm(None);
        seek::set_seek_mode(SeekMode::NativeSeek);
        let mut eng = streaming_engine_for_test(0);
        eng.flushed = true;
        eng.rebase_pending = true;
        FEED_SHARED.seek_target_ns.store(0, Relaxed);
        let au = [0u8; 64];
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, -80_000_000, 1, 1);
        tick(&mut eng);
        assert_eq!(ffi_host::seek_log_for_test(), vec![0]);
    }

    #[test]
    fn a_refused_seek_reloads_this_one_and_every_later_one() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm(Some(0));
        seek::set_seek_mode(SeekMode::NativeSeek);
        let mut eng = engine_seeking();
        tick(&mut eng);

        assert_eq!(seek::seek_mode(), SeekMode::Reload);
        assert!(ts::seek_reloads(effective_seek_style(seek::seek_mode())));
        assert_eq!(FEED_TX.seek_to_ns.load(Acquire), TARGET_NS);
        assert_eq!(eng.max_fed_video_pts, 0);
        assert!(eng.pending_video.is_none());
        assert_eq!(ffi_host::flush_calls_for_test(), 0);
    }
}

// =================================================================================================
// 6. pcm_stack_wiring_tests (4 tests)
// =================================================================================================
mod pcm_stack_wiring_tests {
    use super::*;
    use plx_os::devcaps::audio_stack_on_this_thread_for_test;

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            ffi_host::reset_native_lifecycle_for_test();
            ffi_host::force_clocksink_for_test(false);
            FEED_SHARED.test_force_native_idle();
            reset_session();
            route::reset_player_control_for_test(route::idle_session_for_test());
        }
    }

    fn lead_of_a_flac_start_on(stack: AudioStack, unload_ms: u64, linger_ms: u64) -> (bool, i64) {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _stack = audio_stack_on_this_thread_for_test(stack);
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        route::set_url(&mut ps, "http://127.0.0.1:1/track.flac");
        assert!(ps.qualify_resolved_feed_offer(route::backend_policy::OfferId::FEED_ORIGINAL,
            route::CandidatePurpose::NewCandidate));
        route::set_stream_acodec(&mut ps, "flac");
        route::set_carried_audio_for_test(
            &mut ps,
            route::CarriedAudio {
                sid: 7, ordinal: 1, codec: "flac".into(), channels: 2,
                can_normalize_loudness: false, immersive: false, sample_rate: 48_000, bit_depth: 16,
                dts_extension: false,
            },
        );

        let started = ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa);
        assert!(matches!(started, BufferfeedStartOutcome::Launched(_)), "{started:?}");
        let mut eng = sa.engine().expect("a launched start installs its Engine");
        let payload = sa.starfish.peek_open_payload_str().expect("Starfish open payload");
        assert!(payload.contains("PCM"), "{payload}");
        let pending = eng.pcm_lead_pending;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !FEED_SHARED.native_load_returned(eng.native_epoch) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(settle_pcm_lead(&mut eng));
        let lead = eng.pcm_sink_lead_ns;
        std::thread::sleep(std::time::Duration::from_millis(linger_ms));
        assert!(FEED_SHARED.native_load_returned(eng.native_epoch));
        drop(eng);
        ffi_host::delay_unload_for_test(unload_ms);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        ts::finish_release_for_test(&mut sa.pa);
        (pending, lead)
    }

    fn flac_route(ps: &mut PlaybackSession) {
        route::set_url(ps, "http://127.0.0.1:1/track.flac");
        assert!(ps.qualify_resolved_feed_offer(route::backend_policy::OfferId::FEED_ORIGINAL,
            route::CandidatePurpose::NewCandidate));
        route::set_stream_acodec(ps, "flac");
        route::set_carried_audio_for_test(
            ps,
            route::CarriedAudio {
                sid: 7, ordinal: 1, codec: "flac".into(), channels: 2,
                can_normalize_loudness: false, immersive: false, sample_rate: 48_000, bit_depth: 16,
                dts_extension: false,
            },
        );
    }

    #[test]
    fn a_transcode_restarts_rebase_is_visible_to_the_next_position_read_in_the_same_frame() {
        const OFFSET_NS: i64 = 600_000_000_000;
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _stack = audio_stack_on_this_thread_for_test(AudioStack::Liblxa);
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        flac_route(&mut ps);
        assert_eq!(ps.readout().raw().playpos_ns, 0);

        let outcome = ts::reload_transcode(&mut ps, &mut sa.pa, OFFSET_NS);
        assert_eq!(outcome, ReloadOutcome::Started);
        assert_eq!(ps.readout().raw().playpos_ns, OFFSET_NS);
        assert_eq!(ps.readout().raw().disp_base, OFFSET_NS);
        assert_eq!(ts::capture_offset_ns(&ps), OFFSET_NS);

        ffi_host::delay_unload_for_test(0);
        ts::stop_bufferfeed(&mut ps, &mut sa.pa);
        ts::finish_release_for_test(&mut sa.pa);
        assert_eq!(ps.readout().open_disp_base_ns(), 0);
    }

    #[test]
    fn a_start_hands_the_feed_the_sessions_audio_choice_and_a_reload_keeps_it() {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = Cleanup;
        let _stack = audio_stack_on_this_thread_for_test(AudioStack::Liblxa);
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        flac_route(&mut ps);
        FEED_SHARED.desired_audio_idx.store(-1, Relaxed);

        plx_media::player::set_audio_track(&mut ps, 4);
        assert_eq!(ps.readout().audio_choice(), 4);
        assert_eq!(FEED_SHARED.desired_audio_idx.load(Relaxed), -1);

        let started = ts::start_bufferfeed_tracked(&mut ps, &mut sa.pa);
        assert!(matches!(started, BufferfeedStartOutcome::Launched(_)), "{started:?}");
        assert_eq!(FEED_SHARED.desired_audio_idx.load(Relaxed), 4);

        ffi_host::delay_unload_for_test(0);
        ts::suspend_bufferfeed(&mut ps, &mut sa.pa);
        ts::finish_release_for_test(&mut sa.pa);
        assert_eq!(ps.readout().audio_choice(), 4);
        assert_eq!(FEED_SHARED.desired_audio_idx.load(Relaxed), 4);
    }

    #[test]
    fn a_pcm_start_gets_the_lead_its_audio_stack_has_and_none_where_it_has_none() {
        assert_eq!(lead_of_a_flac_start_on(AudioStack::Liblxa, 0, 0), (true, PCM_SINK_LEAD_NS));
        assert_eq!(lead_of_a_flac_start_on(AudioStack::AudioSinkNew, 0, 0), (true, PCM_SINK_LEAD_NS));
        assert_eq!(lead_of_a_flac_start_on(AudioStack::LgAudioSink, 0, 0), (false, PCM_SINK_LEAD_NS));
        assert_eq!(lead_of_a_flac_start_on(AudioStack::AdecSink, 0, 0), (false, 0));
        assert_eq!(lead_of_a_flac_start_on(AudioStack::Other, 0, 0), (false, 0));
        assert_eq!(lead_of_a_flac_start_on(AudioStack::Unknown, 0, 0), (false, 0));
    }

    #[test]
    fn an_earlier_starts_late_unload_never_reaches_the_next_start() {
        const UNLOAD_MS: u64 = 150;
        assert_eq!(lead_of_a_flac_start_on(AudioStack::Liblxa, UNLOAD_MS, 0), (true, PCM_SINK_LEAD_NS));
        assert_eq!(lead_of_a_flac_start_on(AudioStack::Other, 0, 2 * UNLOAD_MS), (false, 0));
    }
}

// =================================================================================================
// 7. pcm_sink_lead_tests (7 tests)
// =================================================================================================
mod pcm_sink_lead_tests {
    use super::*;

    const V_STEP_NS: i64 = 41_708_333;
    const A_STEP_NS: i64 = 32_000_000;
    const VIDEO_AUS: i64 = 30;
    const AUDIO_AUS: i64 = 40;
    const T_NS: i64 = 905_000_000_000;

    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            ffi_host::force_clocksink_for_test(false);
            ffi_host::reset_seek_probe_for_test(None);
            seek::set_seek_mode(SeekMode::Segment);
            FEED_SHARED.pts_shift.store(0, Relaxed);
            FEED_SHARED.seek_target_ns.store(-1, Relaxed);
            FEED_SHARED.pres_fed.store(0, Relaxed);
            FEED_SHARED.first_audio_pts.store(i64::MIN, Relaxed);
            FEED_SHARED.applied_rate_permille.store(RATE_NORMAL, Relaxed);
        }
    }

    fn arm() -> Restore {
        ffi_host::force_clocksink_for_test(true);
        ffi_host::reset_seek_probe_for_test(None);
        seek::set_seek_mode(SeekMode::Segment);
        FEED_SHARED.pres_fed.store(plx_playback_contract::feed::PRES_NONE, Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Relaxed);
        FEED_SHARED.pts_shift.store(0, Relaxed);
        FEED_SHARED.first_audio_pts.store(i64::MIN, Relaxed);
        Restore
    }

    fn engine_at(at_ns: i64, lead: i64) -> Engine {
        let mut eng = streaming_engine_for_test(0);
        eng.prime_play = false;
        eng.pcm_sink_lead_ns = lead;
        let au = [0u8; 64];
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        for i in 0..VIDEO_AUS {
            plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, at_ns + i * V_STEP_NS, c_int::from(i == 0), 1);
        }
        let qa = &mut **eng.aq_audio.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        for i in 0..AUDIO_AUS {
            plx_play_feed::aq::aq_push(qa, au.as_ptr(), au.len() as c_int, at_ns + i * A_STEP_NS, 1, 2);
        }
        eng
    }

    fn tick(eng: &mut Engine) {
        let mt = unsafe { MainThread::assume() };
        feed_both_lanes(&mt, eng, &FEED_TX, test_clock_us);
    }

    fn first_feeds() -> (i64, i64, Vec<i64>) {
        let v = ffi_host::feed_log_for_test(1);
        let a = ffi_host::feed_log_for_test(2);
        assert!(!v.is_empty() && !a.is_empty(), "v={} a={}", v.len(), a.len());
        (v[0], a[0], a)
    }

    fn assert_lead(eng: &Engine, lead: i64, what: &str) {
        let (v0, a0, audio) = first_feeds();
        let gap = a0 - v0;
        assert!((gap - lead).abs() <= 1, "{what}: gap={gap} want={lead}");
        assert!(audio.windows(2).all(|w| w[1] - w[0] > 0), "{what}: {audio:?}");
        assert_eq!(eng.max_fed_audio_pts, audio.last().unwrap() - lead, "{what}");
    }

    fn pcm_first_load(lead: i64) -> Engine {
        let mut eng = engine_at(0, lead);
        tick(&mut eng);
        eng
    }

    #[test]
    fn a_pcm_load_plays_its_first_audio_a_lead_after_the_picture_on_a_first_load() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        let eng = pcm_first_load(PCM_SINK_LEAD_NS);
        assert_lead(&eng, PCM_SINK_LEAD_NS, "first Load");
    }

    #[test]
    fn a_pcm_load_keeps_the_lead_after_a_reload_rebase() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        let mut eng = engine_at(T_NS, PCM_SINK_LEAD_NS);
        eng.rebase_pending = true;
        tick(&mut eng);
        assert_eq!(FEED_SHARED.pts_shift.load(Relaxed), -T_NS);
        assert_lead(&eng, PCM_SINK_LEAD_NS, "reload rebase");
    }

    #[test]
    fn a_pcm_load_keeps_the_lead_after_an_in_place_segment_seek() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        seek::set_seek_mode(SeekMode::Segment);
        let mut eng = engine_at(T_NS, PCM_SINK_LEAD_NS);
        eng.flushed = true;
        eng.rebase_pending = true;
        FEED_SHARED.seek_target_ns.store(T_NS, Relaxed);
        tick(&mut eng);
        assert!(!eng.rebase_pending);
        assert_eq!(FEED_SHARED.pts_shift.load(Relaxed), 0);
        assert_lead(&eng, PCM_SINK_LEAD_NS, "in-place Segment seek");
    }

    #[test]
    fn a_compressed_load_gets_no_lead_anywhere() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        assert_lead(&pcm_first_load(0), 0, "first Load");
        ffi_host::reset_seek_probe_for_test(None);

        let mut eng = engine_at(T_NS, 0);
        eng.rebase_pending = true;
        tick(&mut eng);
        assert_lead(&eng, 0, "reload rebase");
        ffi_host::reset_seek_probe_for_test(None);

        let mut eng = engine_at(T_NS, 0);
        eng.flushed = true;
        eng.rebase_pending = true;
        FEED_SHARED.seek_target_ns.store(T_NS, Relaxed);
        tick(&mut eng);
        assert_lead(&eng, 0, "in-place Segment seek");
    }

    #[test]
    fn audio_waits_for_the_output_lead_then_takes_exactly_that() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        reset_session();
        let epoch = FEED_SHARED.begin_native_session().expect("native session");
        let mut eng = engine_at(0, 0);
        eng.native_epoch = epoch;
        eng.pcm_lead_pending = true;
        tick(&mut eng);
        assert!(!ffi_host::feed_log_for_test(1).is_empty());
        assert!(ffi_host::feed_log_for_test(2).is_empty());
        assert!(eng.pcm_lead_pending);

        assert!(FEED_SHARED.mark_native_load_returned(epoch, Some(250_000_000)).is_some());
        tick(&mut eng);
        assert!(!eng.pcm_lead_pending);
        assert_eq!(eng.pcm_sink_lead_ns, 250_000_000);
        assert_lead(&eng, 250_000_000, "a Bluetooth Load");
        reset_session();
    }

    #[test]
    fn the_load_thread_publishes_the_lead_it_resolved_with_the_loads_return() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        reset_session();
        ffi_host::reset_native_lifecycle_for_test();
        let load = |lead: PcmLead| {
            let epoch = FEED_SHARED.begin_native_session().expect("native session");
            assert_eq!(FEED_SHARED.native_load_pcm_lead(epoch), None);
            load_thread(native_load::SendPtr(c"{}".as_ptr() as *mut c_char), epoch, lead);
            assert!(FEED_SHARED.native_load_returned(epoch));
            let published = FEED_SHARED.native_load_pcm_lead(epoch);
            reset_session();
            ffi_host::reset_native_lifecycle_for_test();
            published
        };
        assert_eq!(load(PcmLead::FromOutput(AudioStack::Liblxa)), Some(PCM_SINK_LEAD_NS));
        assert_eq!(load(PcmLead::FromOutput(AudioStack::AudioSinkNew)), Some(PCM_SINK_LEAD_NS));
        assert_eq!(load(PcmLead::Off), None);
        assert_eq!(load(PcmLead::Override(330_000_000, AudioStack::Liblxa)), None);
        assert_eq!(load(PcmLead::NoLead(AudioStack::Other)), None);
        assert_eq!(load(PcmLead::NoLead(AudioStack::AdecSink)), None);
        assert_eq!(load(PcmLead::Fixed(AudioStack::LgAudioSink)), None);
    }

    #[test]
    fn the_lead_is_not_scaled_at_a_speed() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        FEED_SHARED.applied_rate_permille.store(1500, Relaxed);
        let mut eng = engine_at(T_NS, PCM_SINK_LEAD_NS);
        eng.flushed = true;
        eng.rebase_pending = true;
        FEED_SHARED.seek_target_ns.store(T_NS, Relaxed);
        tick(&mut eng);
        let (v0, a0, audio) = first_feeds();
        assert_eq!(a0, shared::to_sink_ns(T_NS) + PCM_SINK_LEAD_NS);
        assert!((a0 - v0 - PCM_SINK_LEAD_NS).abs() <= 1);
        let last_content = shared::from_sink_ns(audio.last().unwrap() - PCM_SINK_LEAD_NS);
        assert!((eng.max_fed_audio_pts - last_content).abs() <= 2);
    }
}

// =================================================================================================
// 8. explicit_source_start_tests (2 Starfish deferred-unload tests)
// =================================================================================================
mod explicit_source_start_tests {
    use super::*;

    const PLAYURL: &str = r#"{"vcodec":"h264","acodec":"aac","fps":24.0,"url":"http://127.0.0.1:1/__abr/ladder/master.m3u8"}"#;

    struct StarfishCleanup;
    impl Drop for StarfishCleanup {
        fn drop(&mut self) {
            ffi_host::reset_native_lifecycle_for_test();
            ffi_host::force_clocksink_for_test(false);
            FEED_SHARED.test_force_native_idle();
            reset_session();
            route::reset_player_control_for_test(route::idle_session_for_test());
        }
    }

    fn start_playurl(ps: &mut PlaybackSession, pa: &mut PlayerAdapter) -> BufferfeedStartOutcome {
        route::clear_url(ps);
        ts::start_bufferfeed_tracked(ps, pa)
    }

    fn stop(ps: &mut PlaybackSession, pa: &mut PlayerAdapter) {
        ts::stop_bufferfeed(ps, pa);
        ts::finish_release_for_test(pa);
    }

    fn with_playurl_armed_starfish(body: impl FnOnce(&mut PlaybackSession, &mut PlayerAdapter)) {
        let mut ps = PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        reset_session();
        route::reset_player_control_for_test(&ps);
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::force_clocksink_for_test(true);
        let _cleanup = StarfishCleanup;
        let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
        plx_base::devtrig::with_private_triggers(|| {
            plx_base::devtrig::write_test_file("playurl", PLAYURL);
            body(&mut ps, &mut sa.pa);
        });
    }

    #[test]
    fn a_playurl_replay_deferred_behind_the_unload_launches_when_the_release_completes() {
        with_playurl_armed_starfish(|ps, pa| {
            let first = start_playurl(ps, pa);
            assert!(matches!(first, BufferfeedStartOutcome::Launched(_)), "{first:?}");
            ffi_host::delay_unload_for_test(50);
            ts::stop_bufferfeed(ps, pa);
            assert!(pa.release_busy());
            let second = start_playurl(ps, pa);
            assert_eq!(second, BufferfeedStartOutcome::Deferred);
            pa.watch_queued_start();
            let give_up = std::time::Instant::now() + Duration::from_secs(5);
            let landing = loop {
                ts::poll_release(ps, pa, std::time::Instant::now());
                match pa.take_queued_landing() {
                    plx_media::player::adapter::QueuedLanding::Waiting => {
                        assert!(std::time::Instant::now() < give_up);
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    other => break other,
                }
            };
            assert!(matches!(landing, plx_media::player::adapter::QueuedLanding::Launched(_)), "{landing:?}");
            assert!(pa.is_live());
            stop(ps, pa);
        });
    }

    #[test]
    fn a_stopped_play_leaves_no_end_of_stream_for_the_deferred_replay_to_find() {
        with_playurl_armed_starfish(|ps, pa| {
            let first = start_playurl(ps, pa);
            assert!(matches!(first, BufferfeedStartOutcome::Launched(_)), "{first:?}");
            ps.step_readout(ReadoutEvent::StreamEnded);
            assert_eq!(ts::ended(ps), Some(true));
            ffi_host::delay_unload_for_test(50);
            ts::stop_bufferfeed(ps, pa);
            assert!(pa.release_busy());
            let second = start_playurl(ps, pa);
            assert_eq!(second, BufferfeedStartOutcome::Deferred);
            assert_ne!(ts::ended(ps), Some(true));
            stop(ps, pa);
        });
    }
}

// =================================================================================================
// 9. Starfish Payload / PCM Info / Sink Envelope / PCM Lead Pure Tests (migrated from engine.rs)
// =================================================================================================
mod payload_tests {
    use super::*;

    fn p5() -> Dovi {
        Dovi { present: true, profile: 5, bl_compat: 0, el_present: false, ..Dovi::NONE }
    }

    fn p8() -> Dovi {
        Dovi { present: true, profile: 8, bl_compat: 1, el_present: false, ..Dovi::NONE }
    }

    #[test]
    fn audio_video_declaration_matrix_is_well_formed() {
        let audio: &[(&str, &str)] = &[
            ("ac3", "AC3"),
            ("eac3", "AC3 PLUS"),
            ("aac", "AAC"),
            ("dts", "DTS"),
        ];
        let video: &[(&str, &str, plx_os::devcaps::dv::DvCapability)] = &[
            ("h264", "H264", plx_os::devcaps::dv::DvCapability::Unsupported),
            ("hevc", "H265", plx_os::devcaps::dv::DvCapability::Unsupported),
        ];
        let env = SinkEnvelope { w: 1920, h: 1080, fps: 60 };
        for &(vc, vdecl, cap) in video {
            for &(ac, adecl) in audio {
                for &immersive in &[false, true] {
                    let mut ps = PlaybackSession::IDLE;
                    assert!(route::set_stream_declaration_for_test(&mut ps, vc, ac, 23.976, Dovi::NONE, immersive, cap));
                    let payload = build_av_payload(&ps, vdecl, adecl, env);
                    assert!(payload.contains(&format!(r#""video":"{vdecl}""#)));
                    assert!(payload.contains(&format!(r#""audio":"{adecl}""#)));
                    assert_eq!(payload.contains(r#""immersive":"ATMOS""#), adecl == "AC3 PLUS" && immersive);
                    assert!(payload.contains(r#""maxWidth":1920"#));
                    assert!(payload.contains(r#""maxHeight":1080"#));
                    assert!(payload.contains(r#""maxFrameRate":60"#));
                    assert!(payload.contains(r#""audioSync":true"#));
                }
            }
        }
    }

    #[test]
    fn dv_payload_matches_frozen_route_decision() {
        let mut ps = PlaybackSession::IDLE;
        assert!(route::set_stream_declaration_for_test(&mut ps, "hevc", "eac3", 23.976, p8(), false, plx_os::devcaps::dv::DvCapability::Supported));
        let payload = build_av_payload(&ps, "H265", "AC3 PLUS", SinkEnvelope { w: 3840, h: 2160, fps: 60 });
        assert!(payload.contains("DolbyHdrInfo"));
        assert!(payload.contains(r#""profileId":8"#));

        assert!(route::set_stream_declaration_for_test(&mut ps, "hevc", "eac3", 23.976, p8(), false, plx_os::devcaps::dv::DvCapability::Unsupported));
        let payload = build_av_payload(&ps, "H265", "AC3 PLUS", SinkEnvelope { w: 3840, h: 2160, fps: 60 });
        assert!(!payload.contains("DolbyHdrInfo"));
    }

    #[test]
    fn dv_withdraw_payload_has_no_dolby_hdr_info() {
        let mut ps = PlaybackSession::IDLE;
        assert!(route::set_stream_declaration_for_test(&mut ps, "hevc", "eac3", 23.976, p8(), false, plx_os::devcaps::dv::DvCapability::Supported));
        let env = SinkEnvelope { w: 3840, h: 2160, fps: 60 };
        assert!(build_av_payload(&ps, "H265", "AC3 PLUS", env).contains("DolbyHdrInfo"));
        assert!(route::withdraw_dv_presentation(&mut ps, "test"));
        assert!(!build_av_payload(&ps, "H265", "AC3 PLUS", env).contains("DolbyHdrInfo"));
    }

    #[test]
    fn an_av1_profile_10_direct_play_declares_dolby_vision() {
        let p10 = Dovi { present: true, profile: 10, bl_compat: 1, el_present: false, ..Dovi::NONE };
        let mut ps = PlaybackSession::IDLE;
        assert!(route::set_stream_declaration_for_test(&mut ps, "av1", "eac3", 23.976, p10, false, plx_os::devcaps::dv::DvCapability::Supported));
        assert_eq!(route::stream_dovi(&ps).profile, 10);
        let payload = build_av_payload(&ps, "AV1", "AC3 PLUS", SinkEnvelope { w: 3840, h: 2160, fps: 60 });
        assert!(payload.contains(r#""video":"AV1""#));
        assert!(payload.contains(r#""DolbyHdrInfo":{"trackType":"single","encryptionType":"clear","profileId":10}"#));

        assert!(route::set_stream_declaration_for_test(&mut ps, "vp9", "eac3", 23.976, p10, false, plx_os::devcaps::dv::DvCapability::Supported));
        assert!(route::stream_dv_presentation(&ps).declared().is_none());
        let payload = build_av_payload(&ps, "VP9", "AC3 PLUS", SinkEnvelope { w: 3840, h: 2160, fps: 60 });
        assert!(!payload.contains("DolbyHdrInfo"));
    }

    #[test]
    fn late_capability_result_does_not_change_installed_decision() {
        let mut ps = PlaybackSession::IDLE;
        assert!(route::set_stream_declaration_for_test(&mut ps, "hevc", "eac3", 23.976, p8(), false, plx_os::devcaps::dv::DvCapability::Unknown));
        let fresh = p8().presentation(true, plx_os::devcaps::dv::DvCapability::Supported, true);
        assert!(fresh.declared().is_some());
        assert_eq!(route::stream_dv_presentation(&ps), plx_data::metadata::DvPresentation::NotDv);
        let payload = build_av_payload(&ps, "H265", "AC3 PLUS", SinkEnvelope { w: 3840, h: 2160, fps: 60 });
        assert!(!payload.contains("DolbyHdrInfo"));
    }

    #[test]
    fn every_load_payload_carries_the_app_id_placeholder_exactly_once() {
        for (name, p) in [("PAYLOAD_V", PAYLOAD_V), ("PAYLOAD_AV", PAYLOAD_AV), ("PAYLOAD_H265", PAYLOAD_H265)] {
            assert_eq!(p.matches(r#""appId":"@APPID@""#).count(), 1, "{name}");
        }
    }

    #[test]
    fn the_shipped_app_composes_the_payload_it_always_did() {
        let want = format!(r#""appId":"{}""#, plx_base::paths::STABLE_APP_ID);
        let want = want.as_str();
        for (name, p) in [("PAYLOAD_V", PAYLOAD_V), ("PAYLOAD_AV", PAYLOAD_AV), ("PAYLOAD_H265", PAYLOAD_H265)] {
            let composed = p.replace("@APPID@", plx_base::paths::STABLE_APP_ID);
            assert!(composed.contains(want), "{name}");
            assert!(composed.contains(&format!(r#""option":{{{want},"#)), "{name}");
        }
        assert_eq!(app_id_key(), format!(r#""appId":"{}""#, plx_base::paths::app_id()));
        assert!(with_app_id(PAYLOAD_V).contains(&app_id_key()));
        assert!(!with_app_id(PAYLOAD_V).contains("@APPID@"));
    }

    #[test]
    fn the_av_payload_carries_exactly_one_dolby_hdr_info_anchor() {
        assert_eq!(PAYLOAD_AV.matches(r#""provider":"plxnative""#).count(), 1);
        assert!(PAYLOAD_AV.contains(r#""provider":"plxnative"},"streamQualityInfo""#));
    }

    #[test]
    fn a_declared_profile_5_splices_the_node_into_contents() {
        let base = PAYLOAD_AV.replace(r#""video":"H264""#, r#""video":"H265""#);
        let out = with_dolby_hdr(&base, "H265", p5().presentation(true, plx_os::devcaps::dv::DvCapability::Supported, true));
        assert!(out.contains(r#""provider":"plxnative","DolbyHdrInfo":{"trackType":"single","encryptionType":"clear","profileId":5}}"#));
        assert!(out.contains(r#""DolbyHdrInfo":{"trackType":"single","encryptionType":"clear","profileId":5}},"streamQualityInfo""#));
        assert!(!out.contains(r#""profileId":"5""#));
        assert!(out.contains(r#""video":"H265""#));
        assert!(!out.contains("DVHE") && !out.contains("dvh1"));
        const NODE: &str = r#","DolbyHdrInfo":{"trackType":"single","encryptionType":"clear","profileId":5}"#;
        assert_eq!(out.replace(NODE, ""), base);
    }

    #[test]
    fn nothing_is_spliced_unless_the_stream_is_declared() {
        let unconvertible_p7 = Dovi { present: true, profile: 7, bl_compat: 0, el_present: true, ..Dovi::NONE };
        for dv in [
            Dovi::NONE.presentation(true, plx_os::devcaps::dv::DvCapability::Supported, true),
            unconvertible_p7.presentation(true, plx_os::devcaps::dv::DvCapability::Supported, true),
            p5().presentation(false, plx_os::devcaps::dv::DvCapability::Supported, true),
        ] {
            assert_eq!(with_dolby_hdr(PAYLOAD_AV, "H265", dv), PAYLOAD_AV);
        }
    }

    #[test]
    fn a_converted_profile_7_declares_profile_8_single() {
        let p7 = Dovi { present: true, profile: 7, bl_compat: 6, el_present: true, ..Dovi::NONE };
        let out = with_dolby_hdr(PAYLOAD_AV, "H265", p7.presentation(true, plx_os::devcaps::dv::DvCapability::Supported, true));
        const NODE: &str = r#","DolbyHdrInfo":{"trackType":"single","encryptionType":"clear","profileId":8}"#;
        assert!(out.contains(NODE));
        assert_eq!(out.replace(NODE, ""), PAYLOAD_AV);
    }

    #[test]
    fn an_atmos_track_splices_immersive_into_contents() {
        let out = with_imm(PAYLOAD_AV, "AC3 PLUS", true);
        assert!(out.contains(r#""provider":"plxnative","immersive":"ATMOS"}"#));
        assert!(out.contains(r#""immersive":"ATMOS"},"streamQualityInfo""#));
        assert_eq!(out.replace(r#","immersive":"ATMOS""#, ""), PAYLOAD_AV);
    }

    #[test]
    fn a_plain_track_splices_nothing() {
        assert_eq!(with_imm(PAYLOAD_AV, "AC3 PLUS", false), PAYLOAD_AV);
    }

    #[test]
    fn an_atmos_declaration_never_rides_a_non_eac3_payload() {
        for audio in ["AAC", "AC3"] {
            assert_eq!(with_imm(PAYLOAD_AV, audio, true), PAYLOAD_AV, "{audio}");
        }
    }

    #[test]
    fn dolby_vision_and_atmos_are_siblings_inside_contents() {
        let base = PAYLOAD_AV.replace(r#""video":"H264""#, r#""video":"H265""#);
        let out = with_imm(
            &with_dolby_hdr(&base, "H265", p5().presentation(true, plx_os::devcaps::dv::DvCapability::Supported, true)),
            "AC3 PLUS",
            true,
        );
        assert!(out.contains(r#""provider":"plxnative","immersive":"ATMOS","DolbyHdrInfo":{"trackType":"single","encryptionType":"clear","profileId":5}}"#));
        assert!(!out.contains(r#""profileId":5,"immersive""#));
        assert_eq!(out.matches(r#""immersive":"ATMOS""#).count(), 1);
        assert_eq!(out.matches("DolbyHdrInfo").count(), 1);
    }

    #[test]
    fn a_declaration_never_rides_a_non_hevc_payload() {
        assert_eq!(with_dolby_hdr(PAYLOAD_AV, "H264", p5().presentation(true, plx_os::devcaps::dv::DvCapability::Supported, true)), PAYLOAD_AV);
    }
}

mod pcm_info_tests {
    use super::*;
    use route::PcmFormat;

    const BASE: &str = r#"{"contents":{"codec":{"audio":"PCM"},"provider":"plxnative"}}"#;

    #[test]
    fn a_pcm_load_states_the_shape_the_decoder_produces() {
        let f = PcmFormat { sample_rate: 48_000, bits: 16, channels: 2, source_rate: 48_000 };
        let p = with_pcm_info(BASE, "PCM", Some(f.into()));
        assert!(p.contains(r#""pcmInfo":{"format":"S16LE","channelMode":"stereo","layout":"interleaved","sampleRate":48,"bitsPerSample":16}"#));
        let wide = with_pcm_info(BASE, "PCM", Some(PcmFormat { sample_rate: 48_000, bits: 32, channels: 1, source_rate: 96_000 }.into()));
        assert!(wide.contains(r#""format":"S32LE","channelMode":"mono""#) && wide.contains(r#""bitsPerSample":32"#));
        serde_json::from_str::<serde_json::Value>(&p).unwrap();
    }

    #[test]
    fn a_resampled_hi_res_track_declares_the_tables_rate_and_a_32_bit_sample() {
        let track = |rate: i64, bits: i64| route::CarriedAudio {
            sid: 7, ordinal: 4, codec: "flac".into(), channels: 2,
            can_normalize_loudness: false, immersive: false, sample_rate: rate, bit_depth: bits,
            dts_extension: false,
        };
        for (rate, bits, khz, never) in [(96_000, 24, "48", ["96", "192", "88.2"]), (192_000, 24, "48", ["96", "192", "88.2"]), (88_200, 16, "44.1", ["96", "192", "88.2"])] {
            let f = route::pcm_format_of(Some(&track(rate, bits)), "flac").unwrap();
            let p = with_pcm_info(BASE, "PCM", Some(f.into()));
            let v: serde_json::Value = serde_json::from_str(&p).unwrap();
            let info = &v["contents"]["pcmInfo"];
            assert_eq!(info["format"], "S32LE");
            assert_eq!(info["bitsPerSample"], 32);
            assert_eq!(info["sampleRate"].as_f64(), khz.parse::<f64>().ok());
            for n in never {
                assert!(!p.contains(&format!(r#""sampleRate":{n}"#)));
            }
        }
    }

    #[test]
    fn the_decode_log_line_names_the_source_rate_only_when_it_is_resampled() {
        let line = |codec: &str, format: &PcmFormat| {
            plx_feed_starfish::payload::pcm_decode_line(codec, &(*format).into())
        };
        let exact = PcmFormat { sample_rate: 48_000, bits: 16, channels: 2, source_rate: 48_000 };
        assert_eq!(line("flac", &exact), "pcm: flac decoded in-app -> 48000Hz 16-bit 2ch");
        let hires = PcmFormat { sample_rate: 48_000, bits: 32, channels: 2, source_rate: 96_000 };
        assert_eq!(line("flac", &hires), "pcm: flac decoded in-app -> 48000Hz 32-bit 2ch (resampled from 96000Hz)");
        assert_eq!(line("dca", &PcmFormat::STEREO_48K), "pcm: dca decoded in-app -> 48000Hz 16-bit 2ch");
    }

    #[test]
    fn the_sample_rate_is_declared_in_kilohertz() {
        let want = ["8", "12", "16", "22.05", "24", "32", "44.1", "48"];
        for (hz, khz) in plx_os::devcaps::PCM_SAMPLE_RATES.into_iter().zip(want) {
            assert_eq!(pcm_rate_khz(hz), khz);
            let p = with_pcm_info(BASE, "PCM", Some(PcmFormat { sample_rate: hz, bits: 16, channels: 2, source_rate: hz }.into()));
            let v: serde_json::Value = serde_json::from_str(&p).unwrap();
            let declared = v["contents"]["pcmInfo"]["sampleRate"].as_f64().unwrap();
            assert!((declared * 1000.0 - f64::from(hz)).abs() < 1e-6);
        }
        assert_eq!(pcm_rate_khz(11_025), "11.025");
    }

    #[test]
    fn a_speed_session_leaves_the_pcm_to_the_speed_decoder() {
        let f = || Some(Ok(PcmFormat { sample_rate: 44_100, bits: 16, channels: 2, source_rate: 44_100 }));
        assert_eq!(app_pcm_for_rate(RATE_NORMAL, f()), f());
        assert!(app_pcm_for_rate(1500, f()).is_none());
        let missing = || Some(Err::<PcmFormat, _>("unknown".to_string()));
        assert!(app_pcm_for_rate(RATE_NORMAL, missing()).is_some_and(|r| r.is_err()));
        assert!(app_pcm_for_rate(750, missing()).is_none());
    }

    #[test]
    fn app_decoded_dts_is_declared_as_pcm_and_native_dts_as_dts() {
        let mut ps = PlaybackSession::IDLE;
        route::set_stream_codecs(&mut ps, "h264", "dts");
        assert_eq!(audio_declaration("dts", route::stream_pcm(&ps).and_then(Result::ok).is_some()), Some(("DTS", 4)));
        let off = build_av_payload_at(&ps, "H264", "DTS", ENVELOPE_FHD60, RATE_NORMAL);
        assert!(off.contains(r#""audio":"DTS""#) && !off.contains("pcmInfo"));

        route::begin_attempt_for_test(&mut ps, Arc::new(plx_os::devcaps::Caps::assumed().with_app_lossy()));
        let shape = route::stream_pcm(&ps).and_then(Result::ok);
        assert_eq!(shape, Some(PcmFormat::STEREO_48K));
        assert_eq!(audio_declaration("dts", shape.is_some()), Some(("PCM", 5)));
        let on = build_av_payload_at(&ps, "H264", "PCM", ENVELOPE_FHD60, RATE_NORMAL);
        assert!(on.contains(r#""audio":"PCM""#));
        assert_eq!(on.matches("pcmInfo").count(), 1);
        assert!(on.contains(r#""format":"S16LE","channelMode":"stereo","layout":"interleaved","sampleRate":48,"bitsPerSample":16"#));
        let fast = build_av_payload_at(&ps, "H264", "PCM", ENVELOPE_FHD60, 1500);
        assert_eq!(fast.matches("pcmInfo").count(), 1);
        serde_json::from_str::<serde_json::Value>(&on).unwrap();
    }

    #[test]
    fn a_forced_dts_with_no_row_is_declared_as_stereo_48k_pcm() {
        let caps = Arc::new(plx_os::devcaps::Caps {
            app_lossy: plx_os::devcaps::AppLossy::Measured,
            ..plx_os::devcaps::Caps::assumed()
        });
        let mut ps = PlaybackSession::IDLE;
        route::begin_attempt_for_test(&mut ps, caps);
        route::set_stream_codecs(&mut ps, "h264", "dts");
        route::set_carried_audio_for_test(
            &mut ps,
            route::CarriedAudio {
                sid: 7, ordinal: 1, codec: "dts".into(), channels: 2,
                can_normalize_loudness: false, immersive: false, sample_rate: 48_000, bit_depth: 0,
                dts_extension: false,
            },
        );
        assert_eq!(route::stream_pcm(&ps).and_then(Result::ok), None);
        route::set_direct_play_mode_for_test(&mut ps, route::DirectPlayMode::Forced);
        let shape = route::stream_pcm(&ps).and_then(Result::ok);
        assert_eq!(shape, Some(PcmFormat::STEREO_48K));
        assert_eq!(audio_declaration("dts", shape.is_some()), Some(("PCM", 5)));
        let on = build_av_payload_at(&ps, "H264", "PCM", ENVELOPE_FHD60, RATE_NORMAL);
        assert!(on.contains(r#""audio":"PCM""#) && !on.contains(r#""audio":"DTS""#));
        assert_eq!(on.matches("pcmInfo").count(), 1);
        serde_json::from_str::<serde_json::Value>(&on).unwrap();
    }

    #[test]
    fn app_decoded_mp3_and_vorbis_are_declared_as_pcm_and_native_ones_are_refused() {
        let mut ps = PlaybackSession::IDLE;
        for codec in ["mp3", "vorbis"] {
            route::set_stream_codecs(&mut ps, "h264", codec);
            let off = route::stream_pcm(&ps).and_then(Result::ok);
            assert_eq!(off, None);
            assert_eq!(audio_declaration(codec, off.is_some()).map(|d| d.0).filter(|n| *n == "PCM"), None);
        }
        route::begin_attempt_for_test(&mut ps, Arc::new(plx_os::devcaps::Caps::assumed().with_app_lossy()));
        for codec in ["mp3", "vorbis"] {
            route::set_stream_codecs(&mut ps, "h264", codec);
            let shape = route::stream_pcm(&ps).and_then(Result::ok);
            assert_eq!(shape, Some(PcmFormat::STEREO_48K));
            assert_eq!(audio_declaration(codec, shape.is_some()), Some(("PCM", 5)));
            let on = build_av_payload_at(&ps, "H264", "PCM", ENVELOPE_FHD60, RATE_NORMAL);
            assert_eq!(on.matches("pcmInfo").count(), 1);
            let planned = load_audio(codec, RATE_NORMAL, shape.is_some(), None, AudioStack::Liblxa).unwrap();
            assert_eq!((planned.name, planned.lead), ("PCM", PcmLead::FromOutput(AudioStack::Liblxa)));
        }
    }

    #[test]
    fn app_decoded_truehd_is_declared_as_pcm() {
        let mut ps = PlaybackSession::IDLE;
        route::set_stream_codecs(&mut ps, "h264", "truehd");
        assert_eq!(route::stream_pcm(&ps).and_then(Result::ok), None);
        route::begin_attempt_for_test(&mut ps, Arc::new(plx_os::devcaps::Caps::assumed().with_app_lossy()));
        route::set_stream_codecs(&mut ps, "h264", "truehd");
        let shape = route::stream_pcm(&ps).and_then(Result::ok);
        assert_eq!(shape, Some(PcmFormat::STEREO_48K));
        assert_eq!(audio_declaration("truehd", shape.is_some()), Some(("PCM", 5)));
        let on = build_av_payload_at(&ps, "H264", "PCM", ENVELOPE_FHD60, RATE_NORMAL);
        assert_eq!(on.matches("pcmInfo").count(), 1);
        let planned = load_audio("truehd", RATE_NORMAL, shape.is_some(), None, AudioStack::Liblxa).unwrap();
        assert_eq!((planned.name, planned.lead), ("PCM", PcmLead::FromOutput(AudioStack::Liblxa)));
    }

    #[test]
    fn an_app_decoded_lossy_track_loads_as_pcm_at_a_speed() {
        let mut ps = PlaybackSession::IDLE;
        route::begin_attempt_for_test(&mut ps, Arc::new(plx_os::devcaps::Caps::assumed().with_app_lossy()));
        for codec in ["mp3", "vorbis", "truehd"] {
            route::set_stream_codecs(&mut ps, "h264", codec);
            for rate in [500, 1500, 2000] {
                let pcm = app_pcm_for_rate(rate, route::stream_pcm(&ps)).and_then(Result::ok);
                assert_eq!(pcm, None);
                let planned = load_audio(codec, rate, pcm.is_some(), None, AudioStack::Liblxa)
                    .map(|a| (a.name, a.diagnostic, a.lead));
                assert_eq!(planned, Some(("PCM", 5, PcmLead::FromOutput(AudioStack::Liblxa))));
            }
        }
    }

    #[test]
    fn only_a_pcm_load_carries_pcm_info() {
        let f = PcmFormat { sample_rate: 48_000, bits: 16, channels: 2, source_rate: 48_000 };
        assert_eq!(with_pcm_info(BASE, "AC3", Some(f.into())), BASE);
        assert_eq!(with_pcm_info(BASE, "PCM", None), BASE);
    }
}

mod sink_envelope_tests {
    use super::*;

    fn caps(h264: (u32, u32, u32), hevc: (u32, u32, u32)) -> plx_os::devcaps::Caps {
        let mut c = plx_os::devcaps::Caps::assumed();
        c.h264_row = h264;
        c.hevc_row = hevc;
        c
    }

    #[test]
    fn opus_head_matches_a_real_surround_track_and_refuses_unknown_widths() {
        let real_51: [u8; 27] = [
            0x4f, 0x70, 0x75, 0x73, 0x48, 0x65, 0x61, 0x64, 0x01, 0x06, 0x38, 0x01, 0x80, 0xbb,
            0x00, 0x00, 0x00, 0x00, 0x01, 0x04, 0x02, 0x00, 0x04, 0x01, 0x02, 0x03, 0x05,
        ];
        assert_eq!(opus_head(6).unwrap(), real_51);
        let stereo = opus_head(2).unwrap();
        assert_eq!(stereo.len(), 19);
        assert_eq!(&stereo[8..10], &[1, 2]);
        assert_eq!(stereo[18], 0);
        for channels in 1..=8 {
            let h = opus_head(channels).unwrap();
            assert_eq!(h.len(), if channels <= 2 { 19 } else { 21 + channels as usize });
        }
        for bad in [0, -1, 9, 255] {
            assert_eq!(opus_head(bad), None);
        }
    }

    #[test]
    fn an_opus_load_carries_one_opus_info_node() {
        assert_eq!(audio_payload_codec("opus"), Some(("OPUS", 6)));
        let ps = PlaybackSession::IDLE;
        let p = with_opus_info(&build_av_payload(&ps, "AV1", "OPUS", ENVELOPE_FHD60), 6).unwrap();
        assert_eq!(p.matches(r#""opusInfo""#).count(), 1);
        let v: serde_json::Value = serde_json::from_str(&p).expect("valid JSON");
        let contents = &v["args"][0]["option"]["externalStreamingInfo"]["contents"];
        assert_eq!(contents["codec"]["audio"], "OPUS");
        assert_eq!(contents["opusInfo"]["channels"], 6);
        assert_eq!(contents["opusInfo"]["streamHeader"], plx_base::b64::encode(&opus_head(6).unwrap()));
        assert_eq!(with_opus_info(&p, 0), None);
    }

    #[test]
    fn the_speed_offer_stops_at_the_measured_rows_frame_rate() {
        let row30 = plx_os::devcaps::Caps {
            h264_row: (3840, 2160, 30),
            ..plx_os::devcaps::Caps::assumed()
        };
        let offered = |fps: f64, video: Option<LoadVideo>, caps: &plx_os::devcaps::Caps, measured: bool| {
            ts::speeds_within(fps, plx_media::player::engine::speed_fps_ceiling(video, caps, measured))
        };
        assert_eq!(offered(24.0, Some(LoadVideo::H264), &row30, true), vec![500, 750, 1000, 1250]);
        assert_eq!(offered(29.97, Some(LoadVideo::H264), &row30, true), vec![500, 750, 1000]);
        assert_eq!(offered(24.0, Some(LoadVideo::H265), &row30, true), PLAY_RATES.to_vec());
        for (what, video, caps, measured) in [
            ("an unmeasured table", Some(LoadVideo::H264), &row30, false),
            ("a codec the Load cannot declare", None, &row30, true),
            ("a row with no rate", Some(LoadVideo::H264), &plx_os::devcaps::Caps { h264_row: (3840, 2160, 0), ..plx_os::devcaps::Caps::assumed() }, true),
        ] {
            assert_eq!(plx_media::player::engine::speed_fps_ceiling(video, caps, measured), SPEED_MAX_FPS, "{what}");
        }
        let row120 = plx_os::devcaps::Caps {
            h264_row: (3840, 2160, 120),
            ..plx_os::devcaps::Caps::assumed()
        };
        assert_eq!(plx_media::player::engine::speed_fps_ceiling(Some(LoadVideo::H264), &row120, true), SPEED_MAX_FPS);
    }

    #[test]
    fn audio_payload_names_dts_and_refuses_unsupported_formats() {
        assert_eq!(audio_payload_codec("dts"), Some(("DTS", 4)));
        assert_eq!(audio_payload_codec("eac3"), Some(("AC3 PLUS", 2)));
        assert_eq!(audio_payload_codec("dca"), Some(("DTS", 4)));
        assert_eq!(audio_payload_codec("DCA"), Some(("DTS", 4)));
        assert_eq!(audio_payload_codec("ec-3"), Some(("AC3 PLUS", 2)));
        assert_eq!(audio_payload_codec("flac"), Some(("PCM", 5)));
        assert_eq!(audio_payload_codec("FLAC"), Some(("PCM", 5)));
        for codec in ["alac", "ALAC", "pcm", "lpcm", "pcm_s16le", "pcm_s24le", "pcm_s32be"] {
            assert_eq!(audio_payload_codec(codec), Some(("PCM", 5)), "{codec}");
        }
        for codec in ["truehd", "", "unknown", "pcm_f32le", "pcm_bluray", "pcm_u8"] {
            assert_eq!(audio_payload_codec(codec), None);
        }
        let ps = PlaybackSession::IDLE;
        let payload = build_av_payload(&ps, "H264", "DTS", ENVELOPE_FHD60);
        assert!(payload.contains(r#""audio":"DTS""#));
    }

    const DEV_SET: ((u32, u32, u32), (u32, u32, u32)) = ((4096, 2304, 60), (4096, 2176, 60));
    const FHD_SET: ((u32, u32, u32), (u32, u32, u32)) = ((1920, 1088, 60), (1920, 1088, 60));

    #[test]
    fn h264_declares_fhd_only_when_the_widest_raster_fits_fhd() {
        let c = caps(DEV_SET.0, DEV_SET.1);
        for (raster, want) in [
            ((720, 480), ENVELOPE_FHD60),
            ((1280, 720), ENVELOPE_FHD60),
            ((1920, 1080), ENVELOPE_FHD60),
            ((1920, 1088), ENVELOPE_FHD60),
            ((1918, 802), ENVELOPE_FHD60),
            ((3840, 2160), ENVELOPE_UHD60),
            ((4096, 2176), ENVELOPE_UHD60),
            ((0, 0), ENVELOPE_UHD60),
            ((1920, 0), ENVELOPE_UHD60),
        ] {
            assert_eq!(sink_envelope(LoadVideo::H264, raster, 0.0, &c, true), want);
            assert_eq!(sink_envelope(LoadVideo::H264, raster, 0.0, &c, false), want);
        }
    }

    #[test]
    fn hevc_keeps_the_verified_4k60_on_a_4k_set_whatever_the_source() {
        let c = caps(DEV_SET.0, DEV_SET.1);
        for raster in [(720, 480), (1920, 1080), (3840, 2160), (0, 0)] {
            assert_eq!(sink_envelope(LoadVideo::H265, raster, 0.0, &c, true), ENVELOPE_UHD60);
            assert_eq!(sink_envelope(LoadVideo::H265, raster, 0.0, &c, false), ENVELOPE_UHD60);
        }
    }

    #[test]
    fn a_measured_full_hd_table_clamps_both_codecs_and_the_assumed_table_clamps_nothing() {
        let c = caps(FHD_SET.0, FHD_SET.1);
        assert_eq!(sink_envelope(LoadVideo::H265, (3840, 2160), 0.0, &c, true), ENVELOPE_FHD60);
        assert_eq!(sink_envelope(LoadVideo::H264, (3840, 2160), 0.0, &c, true), ENVELOPE_FHD60);
        assert_eq!(sink_envelope(LoadVideo::H265, (0, 0), 0.0, &c, true), ENVELOPE_FHD60);
        assert_eq!(sink_envelope(LoadVideo::H265, (3840, 2160), 0.0, &c, false), ENVELOPE_UHD60);
        assert_eq!(sink_envelope(LoadVideo::H265, (0, 0), 0.0, &plx_os::devcaps::Caps::assumed(), true), ENVELOPE_UHD60);
        let slow = caps((3840, 2160, 30), (3840, 2160, 120));
        assert_eq!(sink_envelope(LoadVideo::H264, (3840, 2160), 0.0, &slow, true).fps, 30);
        assert_eq!(sink_envelope(LoadVideo::H265, (3840, 2160), 0.0, &slow, true).fps, 60);
    }

    #[test]
    fn h264_declares_the_streams_rate_class_and_hevc_keeps_60() {
        let c = caps(DEV_SET.0, DEV_SET.1);
        for (fps, want) in [(24.0, 24), (23.976, 24), (25.0, 25), (29.97, 30), (30.0, 30), (50.0, 50), (59.94, 60), (60.0, 60), (120.0, 60), (0.0, 60)] {
            assert_eq!(sink_envelope(LoadVideo::H264, (3840, 2160), fps, &c, true).fps, want);
            assert_eq!(sink_envelope(LoadVideo::H264, (1920, 1080), fps, &c, true).fps, want);
            assert_eq!(sink_envelope(LoadVideo::H265, (3840, 2160), fps, &c, true).fps, 60);
        }
        let slow = caps((3840, 2160, 25), (3840, 2160, 60));
        assert_eq!(sink_envelope(LoadVideo::H264, (3840, 2160), 30.0, &slow, true).fps, 25);
    }

    #[test]
    fn a_millisecond_timebase_rate_snaps_to_its_class() {
        let c = caps(DEV_SET.0, DEV_SET.1);
        for (fps, want) in [
            (30.303, 30), (24.39, 24), (23.81, 24), (25.0, 25), (50.0, 50), (58.82, 60), (59.94, 60),
            (31.0, 50), (26.0, 30),
        ] {
            assert_eq!(sink_envelope(LoadVideo::H264, (3840, 2160), fps, &c, false).fps, want);
        }
    }

    #[test]
    fn a_480p_ceiling_on_a_4k_source_declares_fhd60_for_h264() {
        let c = caps(DEV_SET.0, DEV_SET.1);
        assert_eq!(sink_envelope(LoadVideo::H264, (854, 480), 0.0, &c, false), ENVELOPE_FHD60);
    }

    #[test]
    fn the_payload_carries_all_three_envelope_numbers() {
        let ps = PlaybackSession::IDLE;
        let p = build_av_payload(&ps, "H264", "AAC", ENVELOPE_FHD60);
        assert!(p.contains(r#""maxWidth":1920"#));
        assert!(p.contains(r#""maxHeight":1080"#));
        assert!(p.contains(r#""maxFrameRate":60"#));
        let p = build_av_payload(&ps, "H265", "AC3 PLUS", ENVELOPE_UHD60);
        assert!(p.contains(r#""maxWidth":3840"#) && p.contains(r#""maxHeight":2160"#));
        assert!(!p.contains(r#""maxFrameRate":30"#));
    }

    #[test]
    fn a_pcm_load_declares_its_format_and_compressed_audio_does_not() {
        let ps = PlaybackSession::IDLE;
        let p = build_av_payload(&ps, "H264", "PCM", ENVELOPE_FHD60);
        assert!(p.contains(r#""audio":"PCM""#));
        assert!(p.contains(r#""pcmInfo":{"bitsPerSample":16,"sampleRate":48,"channelMode":"stereo"},"esInfo":"#));
        assert_eq!(p.matches("pcmInfo").count(), 1);
        for audio in ["AAC", "AC3", "AC3 PLUS", "DTS"] {
            assert!(!build_av_payload(&ps, "H264", audio, ENVELOPE_FHD60).contains("pcmInfo"));
        }
    }

    fn flac_session() -> PlaybackSession {
        let mut ps = PlaybackSession::IDLE;
        assert!(route::set_stream_declaration_for_test(&mut ps, "h264", "flac", 0.0, Dovi::NONE, false, plx_os::devcaps::dv::DvCapability::Supported));
        route::set_carried_audio_for_test(
            &mut ps,
            route::CarriedAudio {
                sid: 7, ordinal: 1, codec: "flac".into(), channels: 2,
                can_normalize_loudness: false, immersive: false, sample_rate: 44_100, bit_depth: 16,
                dts_extension: false,
            },
        );
        ps
    }

    #[test]
    fn a_flac_load_at_1x_carries_only_its_own_pcm_info() {
        let p = build_av_payload_at(&flac_session(), "H264", "PCM", ENVELOPE_FHD60, RATE_NORMAL);
        assert_eq!(p.matches("pcmInfo").count(), 1);
        assert!(p.contains(r#""pcmInfo":{"format":"S16LE","channelMode":"stereo","layout":"interleaved","sampleRate":44.1,"bitsPerSample":16}"#));
        assert!(!p.contains(r#""sampleRate":48,"#));
        serde_json::from_str::<serde_json::Value>(&p).unwrap();
    }

    #[test]
    fn a_flac_load_at_a_speed_carries_the_speed_decoders_pcm_info() {
        for rate in [500, 1500, 2000] {
            let p = build_av_payload_at(&flac_session(), "H264", "PCM", ENVELOPE_FHD60, rate);
            assert_eq!(p.matches("pcmInfo").count(), 1);
            assert!(p.contains(r#""pcmInfo":{"bitsPerSample":16,"sampleRate":48,"channelMode":"stereo"},"esInfo":"#));
            assert!(!p.contains("S16LE"));
        }
    }

    #[test]
    fn compressed_audio_carries_no_pcm_info_even_on_a_flac_session() {
        for rate in [RATE_NORMAL, 1500] {
            for audio in ["AAC", "AC3", "AC3 PLUS", "DTS"] {
                let p = build_av_payload_at(&flac_session(), "H264", audio, ENVELOPE_FHD60, rate);
                assert!(!p.contains("pcmInfo"));
            }
        }
    }

    #[test]
    fn a_speed_declares_the_fed_frame_rate() {
        assert_eq!(fed_fps_rational(23.976, 1000), Some((24000, 1001)));
        assert_eq!(fed_fps_rational(23.976, 1500), Some((36000, 1001)));
        assert_eq!(fed_fps_rational(25.0, 2000), Some((50, 1)));
        assert_eq!(fed_fps_rational(29.97, 500), Some((15000, 1001)));
        assert_eq!(fed_fps_rational(0.0, 1500), None);
        assert!((fed_fps(30.0, 2000) - 60.0).abs() < 1e-9);
    }

    #[test]
    fn the_static_envelopes_are_the_static_payloads_own_numbers() {
        for (video, payload) in [(LoadVideo::H264, PAYLOAD_V), (LoadVideo::H265, PAYLOAD_H265)] {
            let e = static_envelope(video);
            assert!(payload.contains(&format!(r#""maxWidth":{}"#, e.w)));
            assert!(payload.contains(&format!(r#""maxHeight":{}"#, e.h)));
            assert!(payload.contains(&format!(r#""maxFrameRate":{}"#, e.fps)));
        }
    }

    #[test]
    fn the_sinkmax_override_parses_exactly_wxh_at_f() {
        assert_eq!(parse_sinkmax("1920x1080@30\n"), Some(SinkEnvelope { w: 1920, h: 1080, fps: 30 }));
        assert_eq!(parse_sinkmax("1920x1080"), None);
        assert_eq!(parse_sinkmax("0x1080@60"), None);
        assert_eq!(parse_sinkmax("abc"), None);
    }

    #[test]
    fn load_video_maps_exactly_today_plus_av1_and_vp9() {
        for (vcodec, want) in [
            ("hevc", LoadVideo::H265), ("h264", LoadVideo::H264), ("av1", LoadVideo::Av1),
            ("vp9", LoadVideo::Vp9), ("", LoadVideo::H264), ("HEVC", LoadVideo::H265),
            ("H264", LoadVideo::H264), ("h265", LoadVideo::H265),
        ] {
            assert_eq!(LoadVideo::of_stream(vcodec), Some(want));
        }
        for vcodec in ["mpeg2video", "vc1", "vp8", "theora", "mpeg4", "avc", "x"] {
            assert_eq!(LoadVideo::of_stream(vcodec), None);
        }
        let all = [LoadVideo::H264, LoadVideo::H265, LoadVideo::Av1, LoadVideo::Vp9];
        assert_eq!(all.map(LoadVideo::payload_name), ["H264", "H265", "AV1", "VP9"]);
        assert_eq!(all.map(LoadVideo::diag_code), [1, 2, 3, 4]);
    }

    #[test]
    fn vp9_envelope_follows_hevc_and_its_own_row() {
        let mut c = caps(DEV_SET.0, DEV_SET.1);
        c.vp9 = true;
        c.vp9_row = (3840, 2160, 30);
        assert_eq!(sink_envelope(LoadVideo::Vp9, (1920, 1080), 23.976, &c, false), ENVELOPE_UHD60);
        assert_eq!(sink_envelope(LoadVideo::Vp9, (1920, 1080), 23.976, &c, true), SinkEnvelope { w: 3840, h: 2160, fps: 30 });
        c.vp9_row = (0, 0, 0);
        assert_eq!(sink_envelope(LoadVideo::Vp9, (1920, 1080), 23.976, &c, true), ENVELOPE_UHD60);
    }

    #[test]
    fn av1_envelope_follows_hevc_and_its_own_row() {
        let mut c = caps(DEV_SET.0, DEV_SET.1);
        c.av1 = true;
        c.av1_row = (3840, 2160, 30);
        assert_eq!(sink_envelope(LoadVideo::Av1, (1920, 1080), 23.976, &c, false), ENVELOPE_UHD60);
        assert_eq!(sink_envelope(LoadVideo::Av1, (1920, 1080), 23.976, &c, true), SinkEnvelope { w: 3840, h: 2160, fps: 30 });
        c.av1_row = (0, 0, 0);
        assert_eq!(sink_envelope(LoadVideo::Av1, (1920, 1080), 23.976, &c, true), ENVELOPE_UHD60);
    }

    #[test]
    fn static_envelope_av1_and_vp9_are_uhd60() {
        assert_eq!(static_envelope(LoadVideo::Av1), ENVELOPE_UHD60);
        assert_eq!(static_envelope(LoadVideo::Vp9), ENVELOPE_UHD60);
        assert_eq!(static_envelope(LoadVideo::H265), ENVELOPE_UHD60);
        assert_eq!(static_envelope(LoadVideo::H264), SinkEnvelope { w: 1920, h: 1080, fps: 30 });
    }

    #[test]
    fn the_renamed_static_payloads_declare_their_codec() {
        assert_eq!(PAYLOAD_H265.matches(r#""video":"H265""#).count(), 1);
        for (video, name) in [(LoadVideo::Av1, "AV1"), (LoadVideo::Vp9, "VP9")] {
            let p = renamed_static_payload(video);
            assert!(p.contains(&format!(r#""video":"{name}""#)));
            assert!(!p.contains("H265"));
            assert!(p.contains(r#""maxWidth":3840"#) && p.contains(r#""maxHeight":2160"#));
        }
    }

    #[test]
    fn load_video_refused_only_for_av1_and_vp9_without_their_rows() {
        let assumed = plx_os::devcaps::Caps::assumed();
        assert!(load_video_refused(LoadVideo::Av1, &assumed));
        assert!(load_video_refused(LoadVideo::Vp9, &assumed));
        assert!(!load_video_refused(LoadVideo::H264, &assumed));
        assert!(!load_video_refused(LoadVideo::H265, &assumed));
        let with_row = plx_os::devcaps::Caps { av1: true, vp9: true, ..plx_os::devcaps::Caps::assumed() };
        for video in [LoadVideo::H264, LoadVideo::H265, LoadVideo::Av1, LoadVideo::Vp9] {
            assert!(!load_video_refused(video, &with_row));
        }
        let av1_only = plx_os::devcaps::Caps { av1: true, ..plx_os::devcaps::Caps::assumed() };
        assert!(load_video_refused(LoadVideo::Vp9, &av1_only));
    }

    #[test]
    fn a_refused_load_is_never_a_codec_the_profile_asked_for() {
        const CODECS: [&str; 4] = ["h264", "hevc", "vp9", "av1"];
        for bits in 0..8u8 {
            let c = plx_os::devcaps::Caps {
                hevc: bits & 1 != 0,
                vp9: bits & 2 != 0,
                av1: bits & 4 != 0,
                ..plx_os::devcaps::Caps::assumed()
            };
            let listed = plx_plex::plex::direct_play_video_codecs(&c);
            for codec in CODECS {
                let lv = LoadVideo::of_stream(codec).expect("a fed codec");
                if load_video_refused(lv, &c) {
                    assert!(
                        !listed.contains(&codec),
                        "{codec} is refused at Load but listed in the profile (hevc={} vp9={} av1={})",
                        c.hevc, c.vp9, c.av1,
                    );
                }
            }
        }
    }

    #[test]
    fn forced_mode_feeds_exactly_what_the_load_does_not_refuse() {
        const CODECS: [&str; 4] = ["h264", "hevc", "vp9", "av1"];
        let dp = plx_data::metadata::DvPresentation::NotDv;
        for bits in 0..8u8 {
            let c = plx_os::devcaps::Caps {
                hevc: bits & 1 != 0,
                vp9: bits & 2 != 0,
                av1: bits & 4 != 0,
                ..plx_os::devcaps::Caps::assumed()
            };
            for codec in CODECS {
                let lv = LoadVideo::of_stream(codec).unwrap();
                if plx_media::route::video_feed_supported(codec, dp, &c) {
                    assert!(
                        !load_video_refused(lv, &c),
                        "{codec}: forced mode feeds it but the Load refuses it"
                    );
                }
            }
        }
    }

    #[test]
    fn load_v_name_is_the_name_the_payload_declares() {
        assert_eq!(ts::load_v_name(1), "H264");
        assert_eq!(ts::load_v_name(2), "H265");
        assert_eq!(ts::load_v_name(3), "AV1");
        assert_eq!(ts::load_v_name(4), "VP9");
        assert_eq!(ts::load_v_name(0), "—");
        for video in [LoadVideo::H264, LoadVideo::H265, LoadVideo::Av1, LoadVideo::Vp9] {
            assert_eq!(ts::load_v_name(video.diag_code()), video.payload_name());
        }
    }
}

mod pcm_sink_lead_pure_tests {
    use super::*;

    const NO_LEAD_STACKS: [AudioStack; 3] = [AudioStack::AdecSink, AudioStack::Other, AudioStack::Unknown];
    const OUTPUT_STACKS: [AudioStack; 2] = [AudioStack::Liblxa, AudioStack::AudioSinkNew];
    const ALL_STACKS: [AudioStack; 6] = [
        AudioStack::Liblxa, AudioStack::LgAudioSink, AudioStack::AudioSinkNew,
        AudioStack::AdecSink, AudioStack::Other, AudioStack::Unknown,
    ];

    #[test]
    fn only_a_pcm_load_gets_a_lead_and_the_dev_override_moves_only_that() {
        let liblxa = AudioStack::Liblxa;
        assert_eq!(PCM_SINK_LEAD_NS, 400_000_000);
        assert_eq!(pcm_lead_plan("PCM", None, liblxa), PcmLead::FromOutput(liblxa));
        assert_eq!(pcm_lead_plan("PCM", Some("0"), liblxa), PcmLead::Override(0, liblxa));
        assert_eq!(pcm_lead_plan("PCM", Some(" 200\n"), liblxa), PcmLead::Override(200_000_000, liblxa));
        assert_eq!(pcm_lead_plan("PCM", Some("-50"), liblxa), PcmLead::Override(-50_000_000, liblxa));
        assert_eq!(pcm_lead_plan("PCM", Some("loud"), liblxa), PcmLead::FromOutput(liblxa));
        assert_eq!(pcm_lead_plan("PCM", Some(""), liblxa), PcmLead::FromOutput(liblxa));
        let new2018 = AudioStack::AudioSinkNew;
        assert_eq!(pcm_lead_plan("PCM", None, new2018), PcmLead::FromOutput(new2018));
        assert_eq!(pcm_lead_plan("PCM", Some("150"), new2018), PcmLead::Override(150_000_000, new2018));
        assert_eq!(pcm_lead_plan("PCM", Some("loud"), new2018), PcmLead::FromOutput(new2018));
        let adec = AudioStack::AdecSink;
        assert_eq!(pcm_lead_plan("PCM", None, adec), PcmLead::NoLead(adec));
        assert_eq!(pcm_lead_plan("PCM", Some("300"), adec), PcmLead::Override(300_000_000, adec));
        let lg = AudioStack::LgAudioSink;
        assert_eq!(pcm_lead_plan("PCM", None, lg), PcmLead::Fixed(lg));
        assert_eq!(pcm_lead_plan("PCM", Some("0"), lg), PcmLead::Override(0, lg));
        assert_eq!(pcm_lead_plan("PCM", Some("loud"), lg), PcmLead::Fixed(lg));
        for stack in ALL_STACKS {
            for compressed in ["DTS", "AC3", "AC3 PLUS", "AAC", "OPUS", "-"] {
                assert_eq!(pcm_lead_plan(compressed, None, stack), PcmLead::Off);
                assert_eq!(pcm_lead_plan(compressed, Some("400"), stack), PcmLead::Off);
            }
        }
    }

    #[test]
    fn the_lead_follows_the_stack_and_then_the_sound_output() {
        let liblxa = AudioStack::Liblxa;
        assert_eq!(pcm_output_lead(liblxa, Some("tv_speaker")), (400_000_000, true));
        assert_eq!(pcm_output_lead(liblxa, Some("bt_soundbar")), (250_000_000, true));
        for unmeasured in ["external_optical", "external_arc", "headphone", "lg_sound_sync_optical", "other"] {
            assert_eq!(pcm_output_lead(liblxa, Some(unmeasured)), (PCM_SINK_LEAD_NS, false));
        }
        assert_eq!(pcm_output_lead(liblxa, None), (PCM_SINK_LEAD_NS, false));

        let y2018 = AudioStack::AudioSinkNew;
        assert_eq!(pcm_output_lead(y2018, Some("tv_speaker")), (400_000_000, false));
        assert_eq!(pcm_output_lead(y2018, Some("bt_soundbar")), (250_000_000, false));
        for unmeasured in ["external_optical", "external_arc", "headphone", "lg_sound_sync_optical", "other"] {
            assert_eq!(pcm_output_lead(y2018, Some(unmeasured)), (PCM_SINK_LEAD_NS, false));
        }
        assert_eq!(pcm_output_lead(y2018, None), (PCM_SINK_LEAD_NS, false));

        for output in [Some("tv_speaker"), Some("bt_soundbar"), Some("external_arc"), None] {
            assert_eq!(pcm_output_lead(AudioStack::LgAudioSink, output), (PCM_SINK_LEAD_NS, false));
        }
        for stack in NO_LEAD_STACKS {
            for output in [Some("tv_speaker"), Some("bt_soundbar"), Some("external_arc"), None] {
                assert_eq!(pcm_output_lead(stack, output), (0, false));
            }
        }
        assert_eq!(PCM_LEAD_BY_OUTPUT.iter().filter(|(name, _)| *name == "tv_speaker").count(), 1);
    }

    #[test]
    fn the_output_is_read_only_for_a_load_that_needs_it() {
        let reads = std::cell::Cell::new(0);
        let read = |answer: Option<&str>| {
            let reads = &reads;
            let answer = answer.map(str::to_string);
            move || {
                reads.set(reads.get() + 1);
                answer
            }
        };
        let off = PcmLead::Off.resolve(read(Some("bt_soundbar")));
        assert_eq!((off.ns, off.output), (0, None));
        assert_eq!(reads.get(), 0);
        for stack in ALL_STACKS {
            let overridden = PcmLead::Override(330_000_000, stack).resolve(read(Some("bt_soundbar")));
            assert_eq!((overridden.ns, overridden.output), (330_000_000, None));
        }
        assert_eq!(reads.get(), 0);
        for stack in NO_LEAD_STACKS {
            let unmeasured = PcmLead::NoLead(stack).resolve(read(Some("bt_soundbar")));
            assert_eq!((unmeasured.ns, unmeasured.output), (0, None));
        }
        assert_eq!(reads.get(), 0);
        let lg = PcmLead::Fixed(AudioStack::LgAudioSink).resolve(|| panic!("never reads"));
        assert_eq!((lg.ns, lg.output), (PCM_SINK_LEAD_NS, None));

        for stack in OUTPUT_STACKS {
            let before = reads.get();
            let bt = PcmLead::FromOutput(stack).resolve(read(Some("bt_soundbar")));
            assert_eq!((bt.ns, bt.output.as_deref()), (250_000_000, Some("bt_soundbar")));
            assert_eq!(reads.get(), before + 1);
            assert_eq!(PcmLead::FromOutput(stack).resolve(read(Some("tv_speaker"))).ns, 400_000_000);
            let optical = PcmLead::FromOutput(stack).resolve(read(Some("external_optical")));
            assert_eq!((optical.ns, optical.output.as_deref()), (PCM_SINK_LEAD_NS, Some("external_optical")));
            let none = PcmLead::FromOutput(stack).resolve(read(None));
            assert_eq!((none.ns, none.output), (PCM_SINK_LEAD_NS, None));
            assert_eq!(reads.get(), before + 4);
        }
    }

    #[test]
    fn a_pcm_load_asks_for_the_output_only_on_a_stack_whose_lead_follows_it() {
        for stack in ALL_STACKS {
            let reads = std::cell::Cell::new(0);
            let lead = load_audio("flac", RATE_NORMAL, false, None, stack).unwrap().lead;
            let resolved = lead.resolve(|| {
                reads.set(reads.get() + 1);
                Some("bt_soundbar".to_string())
            });
            if OUTPUT_STACKS.contains(&stack) {
                assert_eq!((reads.get(), resolved.ns), (1, 250_000_000));
            } else if stack == AudioStack::LgAudioSink {
                assert_eq!((reads.get(), resolved.ns), (0, PCM_SINK_LEAD_NS));
            } else {
                assert_eq!((reads.get(), resolved.ns), (0, 0));
            }
        }
    }

    #[test]
    fn a_resolved_lead_says_what_it_decided_and_whether_it_was_measured() {
        let line = |plan: PcmLead, answer: Option<&str>| {
            plan.resolve(|| answer.map(str::to_string)).log_line()
        };
        let said = |text: &str| Some(text.to_string());
        let liblxa = AudioStack::Liblxa;
        assert_eq!(line(PcmLead::FromOutput(liblxa), Some("tv_speaker")), said("pcm: audio sink pts +400ms (stack liblxa, output tv_speaker, default 400ms)"));
        assert_eq!(line(PcmLead::FromOutput(liblxa), Some("bt_soundbar")), said("pcm: audio sink pts +250ms (stack liblxa, output bt_soundbar, default 400ms)"));
        assert_eq!(line(PcmLead::FromOutput(liblxa), Some("external_arc")), said("pcm: audio sink pts +400ms (stack liblxa, output external_arc, default 400ms, not measured)"));
        assert_eq!(line(PcmLead::FromOutput(liblxa), None), said("pcm: audio sink pts +400ms (stack liblxa, output unknown, default 400ms, not measured)"));
        let y2018 = PcmLead::FromOutput(AudioStack::AudioSinkNew);
        assert_eq!(line(y2018, Some("tv_speaker")), said("pcm: audio sink pts +400ms (stack audiosink_new, output tv_speaker, default 400ms, not measured)"));
        assert_eq!(line(y2018, Some("bt_soundbar")), said("pcm: audio sink pts +250ms (stack audiosink_new, output bt_soundbar, default 400ms, not measured)"));
        assert_eq!(line(y2018, None), said("pcm: audio sink pts +400ms (stack audiosink_new, output unknown, default 400ms, not measured)"));
        assert_eq!(line(PcmLead::NoLead(AudioStack::AdecSink), None), said("pcm: audio sink pts +0ms (stack adecsink, not measured on this chip)"));
        assert_eq!(line(PcmLead::Override(330_000_000, AudioStack::AudioSinkNew), None), said("pcm: audio sink pts +330ms (pcmavoffset override, stack audiosink_new)"));
        assert_eq!(line(PcmLead::Fixed(AudioStack::LgAudioSink), None), said("pcm: audio sink pts +400ms (stack lgaudiosink, every output, not measured)"));
        assert_eq!(line(PcmLead::NoLead(AudioStack::Other), None), said("pcm: audio sink pts +0ms (stack other, not measured on this chip)"));
        assert_eq!(line(PcmLead::NoLead(AudioStack::Unknown), None), said("pcm: audio sink pts +0ms (stack unknown, not measured on this chip)"));
        assert_eq!(line(PcmLead::Override(330_000_000, AudioStack::Other), None), said("pcm: audio sink pts +330ms (pcmavoffset override, stack other)"));
        assert_eq!(line(PcmLead::Override(330_000_000, AudioStack::Liblxa), None), said("pcm: audio sink pts +330ms (pcmavoffset override, stack liblxa)"));
        assert_eq!(line(PcmLead::Off, None), None);
        assert_eq!(PcmLead::Override(330_000_000, AudioStack::Other).start_log_line(), said("pcm: audio sink pts +330ms (pcmavoffset override, stack other)"));
        assert_eq!(PcmLead::NoLead(AudioStack::Other).start_log_line(), said("pcm: audio sink pts +0ms (stack other, not measured on this chip)"));
        assert_eq!(PcmLead::Fixed(AudioStack::LgAudioSink).start_log_line(), said("pcm: audio sink pts +400ms (stack lgaudiosink, every output, not measured)"));
        assert_eq!(PcmLead::NoLead(AudioStack::AdecSink).start_log_line(), said("pcm: audio sink pts +0ms (stack adecsink, not measured on this chip)"));
        for stack in OUTPUT_STACKS {
            assert_eq!(PcmLead::FromOutput(stack).start_log_line(), None);
        }
        assert_eq!(PcmLead::Off.start_log_line(), None);
    }

    #[test]
    fn the_engines_lead_follows_the_declared_audio_the_speed_override_and_the_stack() {
        let plan = |codec: &str, rate: i32| load_audio(codec, rate, false, None, AudioStack::Liblxa).map(|a| (a.name, a.lead));
        let from_output = PcmLead::FromOutput(AudioStack::Liblxa);
        assert_eq!(plan("flac", RATE_NORMAL), Some(("PCM", from_output)));
        assert_eq!(plan("alac", RATE_NORMAL), Some(("PCM", from_output)));
        assert_eq!(plan("ac3", RATE_NORMAL), Some(("AC3", PcmLead::Off)));
        assert_eq!(plan("dca", RATE_NORMAL), Some(("DTS", PcmLead::Off)));
        assert_eq!(plan("eac3", RATE_NORMAL), Some(("AC3 PLUS", PcmLead::Off)));
        assert_eq!(plan("ac3", 1500), Some(("PCM", from_output)));
        assert_eq!(plan("dca", 500), Some(("PCM", from_output)));
        assert_eq!(plan("flac", 1500), Some(("PCM", from_output)));
        assert_eq!(plan("not-a-codec", RATE_NORMAL), None);
        assert_eq!(plan("not-a-codec", 1500), Some(("PCM", from_output)));
        let lg = AudioStack::LgAudioSink;
        let on_lg = |codec: &str, rate: i32| load_audio(codec, rate, false, None, lg).map(|a| (a.name, a.lead));
        assert_eq!(on_lg("flac", RATE_NORMAL), Some(("PCM", PcmLead::Fixed(lg))));
        assert_eq!(on_lg("ac3", 1500), Some(("PCM", PcmLead::Fixed(lg))));
        assert_eq!(on_lg("ac3", RATE_NORMAL), Some(("AC3", PcmLead::Off)));
        let y2018 = AudioStack::AudioSinkNew;
        let on_2018 = |codec: &str, rate: i32| load_audio(codec, rate, false, None, y2018).map(|a| (a.name, a.lead));
        assert_eq!(on_2018("flac", RATE_NORMAL), Some(("PCM", PcmLead::FromOutput(y2018))));
        assert_eq!(on_2018("ac3", 1500), Some(("PCM", PcmLead::FromOutput(y2018))));
        assert_eq!(on_2018("ac3", RATE_NORMAL), Some(("AC3", PcmLead::Off)));
        for stack in NO_LEAD_STACKS {
            let on = |codec: &str, rate: i32| load_audio(codec, rate, false, None, stack).map(|a| (a.name, a.lead));
            assert_eq!(on("flac", RATE_NORMAL), Some(("PCM", PcmLead::NoLead(stack))));
            assert_eq!(on("ac3", 1500), Some(("PCM", PcmLead::NoLead(stack))));
            assert_eq!(on("ac3", RATE_NORMAL), Some(("AC3", PcmLead::Off)));
        }
    }

    #[test]
    fn app_decoded_dts_takes_the_stacks_lead_and_native_dts_none() {
        for stack in ALL_STACKS {
            let app = load_audio("dts", RATE_NORMAL, true, None, stack).unwrap();
            let like_flac = load_audio("flac", RATE_NORMAL, true, None, stack).unwrap();
            assert_eq!((app.name, app.diagnostic), ("PCM", 5));
            assert_eq!(app.lead, like_flac.lead);
            assert_eq!(app.lead, pcm_lead_plan("PCM", None, stack));
            let native = load_audio("dts", RATE_NORMAL, false, None, stack).unwrap();
            assert_eq!((native.name, native.lead), ("DTS", PcmLead::Off));
        }
        assert_eq!(load_audio("dts", RATE_NORMAL, true, None, AudioStack::Liblxa).unwrap().lead, PcmLead::FromOutput(AudioStack::Liblxa));
    }

    #[test]
    fn the_dev_override_reaches_the_engines_lead_through_the_declaration() {
        for stack in ALL_STACKS {
            assert_eq!(load_audio("flac", RATE_NORMAL, false, Some("330"), stack).unwrap().lead, PcmLead::Override(330_000_000, stack));
            assert_eq!(load_audio("ac3", 1500, false, Some("0"), stack).unwrap().lead, PcmLead::Override(0, stack));
            assert_eq!(load_audio("ac3", RATE_NORMAL, false, Some("330"), stack).unwrap().lead, PcmLead::Off);
        }
        let flac = load_audio("flac", RATE_NORMAL, false, None, AudioStack::Liblxa).unwrap();
        assert_eq!(flac.diagnostic, 5);
    }

    #[test]
    fn only_a_lead_that_follows_the_output_waits_for_the_load_thread() {
        assert_eq!(PcmLead::Off.at_engine_start(), (0, false));
        assert_eq!(PcmLead::Override(330_000_000, AudioStack::Other).at_engine_start(), (330_000_000, false));
        assert_eq!(PcmLead::NoLead(AudioStack::Other).at_engine_start(), (0, false));
        assert_eq!(PcmLead::Fixed(AudioStack::LgAudioSink).at_engine_start(), (PCM_SINK_LEAD_NS, false));
        for stack in OUTPUT_STACKS {
            assert_eq!(PcmLead::FromOutput(stack).at_engine_start(), (0, true));
        }
        for stack in NO_LEAD_STACKS {
            assert_eq!(PcmLead::NoLead(stack).at_engine_start(), (0, false));
        }
    }
}

// =================================================================================================
// 10. pump tests (18 tests: 1 app-decode PCM rung test + 17 native_seek_pump_tests)
// =================================================================================================
mod flight_dts_starfish_tests {
    use super::*;

    struct StarfishFlightRig {
        ps: PlaybackSession,
        sa: StarfishAdapter,
        flight: FlightRig,
        now: u32,
    }

    impl StarfishFlightRig {
        fn direct_starfish(delay_ms: u64) -> Self {
            let mut ps = PlaybackSession::IDLE;
            let flight = FlightRig::start_direct(&mut ps, Duration::from_millis(delay_ms));
            plx_plex::plex::session::clear_learned_audio_refusals();
            reset_session();
            FEED_TX.reset();
            ts::clear_claim_hold();
            ffi_host::reset_native_lifecycle_for_test();
            ffi_host::force_clocksink_for_test(true);
            let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
            let epoch = FEED_SHARED.begin_native_session().expect("native session");
            assert_eq!(unsafe { sink().load(c"{}".as_ptr(), epoch) }, 1);
            assert!(FEED_SHARED.mark_native_load_returned(epoch, None).is_some());
            let engine = streaming_engine_with_sink(Arc::clone(&sa.starfish), epoch);
            assert!(ps.qualify_installed_feed_offer(route::CandidatePurpose::NewCandidate));
            let offer = ps.planned_feed_offer().expect("installed Feed recipe");
            assert!(ps.backend_offer_admitted(plx_playback_contract::BackendKind::Feed, offer));
            ps.begin_attempt_view(RouteStartAttempt::fixture(), AttemptBackend::Feed);
            sa.install(engine);
            FEED_SHARED.duration_ns.store(7_200_000_000_000, Relaxed);
            FEED_SHARED.playpos_ns.store(60_000_000_000, Relaxed);
            Self { ps, sa, flight, now: 1_000 }
        }

        fn frame(&mut self) {
            let _frame = plx_base::task::FrameScope::enter();
            self.now += 16;
            ts::drain_engineless_rollback(&mut self.ps, &mut self.sa.pa);
            ts::pump(&mut self.ps, &mut self.sa.pa, self.now);
            let at = self.sa.pa.backend_tick();
            let _ = self.sa.pa.backend_poll_session_at(&mut self.ps, at);
        }

        fn frames_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !done(self) {
                assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(2));
                self.frame();
            }
        }
    }

    impl Drop for StarfishFlightRig {
        fn drop(&mut self) {
            if self.sa.is_live() {
                ts::suspend_bufferfeed(&mut self.ps, &mut self.sa.pa);
            }
            if self.sa.has_pending_release() {
                ts::finish_release_for_test(&mut self.sa.pa);
            }
            ts::clear_claim_hold();
            ffi_host::reset_native_lifecycle_for_test();
            ffi_host::force_clocksink_for_test(false);
            ffi_host::force_object_ready_for_test(false);
            FEED_SHARED.test_force_native_idle();
            reset_session();
            FEED_TX.reset();
            plx_play_feed::native_audio::reset();
            plx_play_feed::side_reader::set_active_for_test(false);
            plx_plex::plex::session::clear_learned_audio_refusals();
            route::reset_player_control_for_test(route::idle_session_for_test());
        }
    }

    #[test]
    fn the_app_decode_rungs_pcm_load_is_planned_its_stacks_lead() {
        use plx_os::devcaps::audio_stack_on_this_thread_for_test;
        for (stack, pending, lead_once_read) in
            [(AudioStack::Liblxa, true, 400_000_000), (AudioStack::Other, false, 0)]
        {
            let _stack = audio_stack_on_this_thread_for_test(stack);
            let mut rig = StarfishFlightRig::direct_starfish(40);
            rig.flight.begin_attempt(&rig.ps);
            let mut caps = plx_os::devcaps::Caps::assumed();
            caps.audio = format!("{},dts", caps.audio);
            caps.audio_channels.insert("dts".into(), 6);
            caps.app_lossy = plx_os::devcaps::AppLossy::Measured;
            FlightRig::plan_on(&mut rig.ps, Arc::new(caps));
            FlightRig::declare_audio(&mut rig.ps, "dca", 2);
            route::set_direct_play_mode_for_test(&mut rig.ps, route::DirectPlayMode::Forced);
            rig.frame();
            let epoch = rig.sa.engine().map(|e| e.native_epoch);
            let log = plx_base::eventlog::with_private_log(|| {
                rig.frame();
                let ep = rig.sa.engine().map(|e| e.native_epoch).expect("engine");
                sf_on_event(ep, 18, 601, std::ptr::null());
                rig.frame();
                rig.frames_until("the ladder to settle", |_| !route::flight_outstanding());
                std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default()
            });
            assert!(log.contains("open recovery: decoding dts in the app (stereo) after type=18 num=601"), "{log}");
            assert_ne!(rig.sa.engine().map(|e| e.native_epoch), epoch);
            let eng = rig.sa.engine().expect("the reloaded Engine");
            let payload = rig.sa.starfish.peek_open_payload_str().expect("Starfish payload");
            assert!(payload.contains(r#""audio":"PCM""#), "{stack:?}: {payload}");
            assert_eq!(eng.pcm_lead_pending, pending);
            assert_eq!(eng.pcm_sink_lead_ns, 0);
            if pending {
                let epoch = eng.native_epoch;
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while FEED_SHARED.native_load_pcm_lead(epoch).is_none() && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(2));
                }
                assert_eq!(FEED_SHARED.native_load_pcm_lead(epoch), Some(lead_once_read));
            }
        }
    }
}

mod native_seek_pump_tests {
    use super::*;

    const TARGET_NS: i64 = 905_000_000_000;
    const NEXT_NS: i64 = 1_200_000_000_000;
    const V_STEP_NS: i64 = 41_708_333;

    struct Rig {
        ps: PlaybackSession,
        sa: StarfishAdapter,
        now: u32,
    }

    impl Rig {
        fn new(force_seek: Option<c_int>) -> Self {
            reset_session();
            FEED_TX.reset();
            ts::clear_claim_hold();
            ffi_host::reset_native_lifecycle_for_test();
            ffi_host::force_clocksink_for_test(true);
            ffi_host::force_object_ready_for_test(true);
            ffi_host::reset_seek_probe_for_test(force_seek);
            ts::RELOAD_AT_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
            ts::RELOAD_PREROLL_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
            *ts::RELOAD_PREROLL_PROBE.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(|| FEED_TX.seek_preroll_active());
            seek::set_native_seek_refused(false);
            let mut sa = StarfishAdapter::new(unsafe { MainThread::assume() });
            let epoch = FEED_SHARED.begin_native_session().expect("native session");
            let mut eng = streaming_engine_with_sink(Arc::clone(&sa.starfish), epoch);
            eng.stage = SinkPhase::Priming;
            sa.starfish.set_phase_for_test(SinkPhase::Priming);
            sa.install(eng);
            FEED_SHARED.duration_ns.store(7_200_000_000_000, Relaxed);
            FEED_SHARED.file_size.store(50_000_000_000, Relaxed);
            FEED_SHARED.playpos_ns.store(60_000_000_000, Relaxed);
            seek::set_seek_mode(SeekMode::NativeSeek);
            let mut ps = PlaybackSession::IDLE;
            ps.begin_attempt_view(RouteStartAttempt::fixture(), AttemptBackend::Feed);
            Self { ps, sa, now: 1_000 }
        }

        fn frame(&mut self) {
            let _frame = plx_base::task::FrameScope::enter();
            self.now += 16;
            ts::pump(&mut self.ps, &mut self.sa.pa, self.now);
            assert_transport_copies_agree(&self.ps);
        }

        fn eng(&mut self) -> RefMut<'_, Engine> {
            self.sa.engine().expect("engine")
        }

        fn land_keyframe(&mut self, ns: i64) {
            self.land_keyframe_aus(ns, 60);
        }

        fn land_keyframe_aus(&mut self, ns: i64, n: i64) {
            FEED_SHARED.seek_to_ns.store(-1, Release);
            let au = [0u8; 64];
            let qv = &mut **self.eng().aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
            for i in 0..n {
                plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, ns + i * V_STEP_NS, c_int::from(i == 0), 1);
            }
        }

        fn arm(&mut self, ns: i64) {
            ts::request_seek(&mut self.ps, &mut self.sa.pa, ns);
            for _ in 0..20 {
                self.frame();
                if self.eng().flushed {
                    return;
                }
            }
            panic!("the pump never armed the seek");
        }

        fn viewer_pause(&mut self) {
            FEED_SHARED.reset_hls_clock_for_test();
            assert!(ts::pause(&mut self.ps, &mut self.sa.pa));
            assert!(FEED_TX.paused.load(Acquire));
        }

        fn complete_reload(&mut self, target: i64) {
            FEED_TX.reset_for_reload();
            reset_session_for_reload();
            self.ps.step_readout(ReadoutEvent::SessionReset);
            FEED_SHARED.reset_hls_clock_for_test();
            assert!(FEED_SHARED.arm_initial_clock_hold(FEED_TX.paused.load(Acquire), FEED_TX.seek_preroll_active()));
            ts::arm_open(&mut self.sa.pa, target);
            let epoch = FEED_SHARED.begin_native_session().unwrap_or(0);
            let mut fresh = streaming_engine_with_sink(Arc::clone(&self.sa.starfish), epoch);
            fresh.stage = SinkPhase::Priming;
            self.sa.starfish.set_phase_for_test(SinkPhase::Priming);
            fresh.rebase_pending = true;
            self.sa.install(fresh);
            FEED_SHARED.duration_ns.store(7_200_000_000_000, Relaxed);
            FEED_SHARED.file_size.store(50_000_000_000, Relaxed);
            FEED_SHARED.seeking.store(true, Relaxed);
        }

        fn frame_until_reload(&mut self) {
            for _ in 0..20 {
                if !reloads().is_empty() {
                    return;
                }
                self.frame();
            }
            panic!("the pump never dispatched a reload");
        }

        fn land_and_present(&mut self, ns: i64) -> u64 {
            let plays = ffi_host::play_calls_for_test();
            self.land_keyframe_aus(ns, 90);
            for _ in 0..8 {
                self.frame();
            }
            let now = ffi_host::play_calls_for_test();
            let issued = now - plays;
            FEED_SHARED.frames.store(1, Relaxed);
            self.frame();
            issued
        }

        fn assert_ended_paused(&self) {
            assert!(!FEED_TX.seek_preroll_active());
            assert!(FEED_TX.paused.load(Acquire));
            assert!(!ffi_host::clock_state_for_test().1);
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            seek::set_native_seek_refused(false);
            seek::set_seek_mode(SeekMode::Segment);
            ffi_host::reset_seek_probe_for_test(None);
            ffi_host::reset_native_lifecycle_for_test();
            ffi_host::force_clocksink_for_test(false);
            ffi_host::force_object_ready_for_test(false);
            FEED_SHARED.test_force_native_idle();
            reset_session();
            FEED_TX.reset();
            route::reset_player_control_for_test(route::idle_session_for_test());
        }
    }

    fn reloads() -> Vec<i64> {
        ts::RELOAD_AT_LOG.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn preroll_at_reload() -> Vec<bool> {
        ts::RELOAD_PREROLL_LOG.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn segment_seek_through_play(rig: &mut Rig, keyframe: i64, before_play: impl FnOnce(u32)) -> u32 {
        seek::set_seek_mode(SeekMode::Segment);
        FEED_SHARED.playpos_ns.store(2_220_000_000_000, Relaxed);
        rig.arm(keyframe);
        let epoch = rig.eng().native_epoch;
        before_play(epoch);
        rig.land_keyframe_aus(keyframe, 80);
        for _ in 0..20 {
            rig.frame();
            if !rig.eng().prime_play {
                break;
            }
        }
        assert!(!rig.eng().prime_play);
        assert!(ffi_host::segment_calls_for_test() > 0);
        epoch
    }

    fn deadline_lines(run: impl FnOnce()) -> Vec<String> {
        plx_base::eventlog::with_private_log(|| {
            run();
            std::fs::read_to_string(plx_base::eventlog::events_log())
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("Segment presentation deadline"))
                .map(str::to_owned)
                .collect()
        })
    }

    #[test]
    fn a_primed_segment_seek_with_only_stale_clock_samples_reloads_once() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        seek::set_seek_mode(SeekMode::Segment);
        FEED_SHARED.playpos_ns.store(2_220_000_000_000, Relaxed);
        let target = 2_118_000_000_000;
        let keyframe = 2_112_110_000_000;
        rig.arm(target);
        rig.land_keyframe_aus(keyframe, 80);
        let epoch = rig.eng().native_epoch;
        for _ in 0..20 {
            rig.frame();
            if !rig.eng().prime_play {
                break;
            }
        }
        assert!(!rig.eng().prime_play);
        assert!(ffi_host::segment_calls_for_test() > 0);
        sf_on_event(epoch, 47, 9, std::ptr::null());
        sf_on_event(epoch, 0, 9_000_000_000, std::ptr::null());
        rig.frame();
        assert_eq!(rig.ps.readout().raw().playpos_ns, 9_000_000_000);
        assert!(rig.ps.readout().seeking());
        assert!(ts::TimelineSnapshot::from_feed(
            rig.ps.readout(), 7_200_000_000_000, false,
            plx_media::player::transport::viewer_paused(&rig.ps),
        ).is_none());
        assert!(reloads().is_empty());
        rig.now += 10_000;
        for _ in 0..5 {
            rig.frame();
        }
        assert_eq!(reloads(), vec![target]);
    }

    #[test]
    fn a_segment_seek_with_no_displayed_counter_in_the_session_lands_on_the_clock_alone() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        let keyframe = 2_112_110_000_000;
        let epoch = segment_seek_through_play(&mut rig, keyframe, |_| {});
        assert_eq!(FEED_SHARED.dg_sink_displayed_cb.load(Relaxed), 0);
        let lines = deadline_lines(|| {
            sf_on_event(epoch, 0, keyframe, std::ptr::null());
            rig.frame();
            assert!(!rig.ps.readout().seeking());
            rig.now += 10_000;
            for _ in 0..5 {
                rig.frame();
            }
        });
        assert!(reloads().is_empty());
        assert!(lines.is_empty());
    }

    #[test]
    fn a_segment_seek_whose_session_sends_the_counter_still_needs_a_fresh_count() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        let keyframe = 2_112_110_000_000;
        let epoch = segment_seek_through_play(&mut rig, keyframe, |epoch| {
            sf_on_event(epoch, 47, 3, std::ptr::null());
        });
        assert!(FEED_SHARED.dg_sink_displayed_cb.load(Relaxed) > 0);
        sf_on_event(epoch, 0, keyframe, std::ptr::null());
        rig.frame();
        assert!(rig.ps.readout().seeking());
        assert!(reloads().is_empty());
        rig.now += 10_000;
        for _ in 0..5 {
            rig.frame();
        }
        assert_eq!(reloads(), vec![keyframe]);
    }

    #[test]
    fn a_counter_that_first_speaks_after_play_makes_the_segment_seek_need_a_fresh_count() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        let keyframe = 2_112_110_000_000;
        let epoch = segment_seek_through_play(&mut rig, keyframe, |_| {});
        assert_eq!(FEED_SHARED.dg_sink_displayed_cb.load(Relaxed), 0);
        sf_on_event(epoch, 47, 0, std::ptr::null());
        sf_on_event(epoch, 0, keyframe, std::ptr::null());
        rig.frame();
        assert!(rig.ps.readout().seeking());
        assert!(reloads().is_empty());
        sf_on_event(epoch, 47, 1, std::ptr::null());
        rig.frame();
        assert!(!rig.ps.readout().seeking());
        assert!(reloads().is_empty());
    }

    #[test]
    fn the_segment_presentation_deadline_names_the_missing_check_once() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        let keyframe = 2_112_110_000_000;
        let epoch = segment_seek_through_play(&mut rig, keyframe, |epoch| {
            sf_on_event(epoch, 47, 3, std::ptr::null());
        });
        sf_on_event(epoch, 0, keyframe, std::ptr::null());
        rig.frame();
        let lines = deadline_lines(|| {
            rig.now += 10_000;
            for _ in 0..20 {
                rig.frame();
            }
        });
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert!(line.contains("clock_advanced=true"));
        assert!(line.contains("in_runway=true"));
        assert!(line.contains("displayed=false"));
        assert!(line.contains("counter_present=true"));
    }

    #[test]
    fn an_old_segment_deadline_does_not_reload_a_newer_seek() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        seek::set_seek_mode(SeekMode::Segment);
        rig.arm(TARGET_NS);
        rig.land_keyframe_aus(TARGET_NS, 80);
        for _ in 0..20 {
            rig.frame();
        }
        assert!(!rig.eng().prime_play);
        rig.now += 10_000;
        rig.arm(NEXT_NS);
        assert_eq!(FEED_SHARED.seek_to_ns.load(Relaxed), NEXT_NS);
        assert!(reloads().is_empty());
    }

    #[test]
    fn a_native_seek_lands_on_the_keyframe_without_a_flush_or_a_reload() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        rig.arm(TARGET_NS);
        assert_eq!(FEED_SHARED.seek_to_ns.load(Relaxed), TARGET_NS);
        rig.land_keyframe(TARGET_NS);
        for _ in 0..5 {
            rig.frame();
        }
        assert_eq!(ffi_host::seek_log_for_test(), vec![TARGET_NS / 1_000_000]);
        assert_eq!(ffi_host::flush_calls_for_test(), 0);
        assert_eq!(ffi_host::segment_calls_for_test(), 0);
        assert!(reloads().is_empty());
        assert!(!rig.eng().flushed && !rig.eng().rebase_pending);
        assert_eq!(seek::seek_mode(), SeekMode::NativeSeek);
    }

    #[test]
    fn a_refused_seek_reloads_exactly_once_at_the_target_even_past_the_stuck_watchdog() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(Some(0));
        rig.arm(TARGET_NS);
        rig.land_keyframe(TARGET_NS);
        rig.frame();
        assert_eq!(ffi_host::seek_log_for_test().len(), 1);
        assert_eq!(FEED_TX.seek_to_ns.load(Relaxed), TARGET_NS);
        assert_eq!(rig.ps.readout().pending_seek(), Some(TARGET_NS));
        rig.now += 5_000;
        for _ in 0..6 {
            rig.frame();
            if !reloads().is_empty() {
                break;
            }
        }
        assert_eq!(ffi_host::seek_log_for_test().len(), 1);
        assert_eq!(reloads(), vec![TARGET_NS]);
        assert_eq!(FEED_SHARED.seek_to_ns.load(Relaxed), -1);
        assert_eq!(seek::seek_mode(), SeekMode::Reload);
        assert!(seek::native_seek_refused());

        rig.land_keyframe(TARGET_NS + 1_000_000_000);
        for _ in 0..3 {
            let mut eng = rig.eng();
            feed_both_lanes(unsafe { &MainThread::assume() }, &mut eng, &FEED_TX, test_clock_us);
        }
        assert_eq!(ffi_host::segment_calls_for_test(), 0);
        assert_eq!(ffi_host::flush_calls_for_test(), 0);
    }

    #[test]
    fn once_refused_the_same_playback_reloads_every_later_seek_without_calling_seek() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(Some(0));
        rig.arm(TARGET_NS);
        rig.land_keyframe(TARGET_NS);
        for _ in 0..3 {
            rig.frame();
        }
        assert_eq!(ffi_host::seek_log_for_test().len(), 1);
        assert_eq!(reloads(), vec![TARGET_NS]);

        let mode = sink().session_seek_mode_for_test(true, false);
        assert_eq!(mode, SeekMode::Reload);
        seek::set_seek_mode(mode);
        let epoch = FEED_SHARED.begin_native_session().unwrap_or(0);
        let mut fresh = streaming_engine_with_sink(Arc::clone(&rig.sa.starfish), epoch);
        fresh.stage = SinkPhase::Priming;
        rig.sa.starfish.set_phase_for_test(SinkPhase::Priming);
        rig.sa.install(fresh);
        ts::request_seek(&mut rig.ps, &mut rig.sa.pa, NEXT_NS);
        for _ in 0..4 {
            rig.frame();
        }
        assert_eq!(reloads(), vec![TARGET_NS, NEXT_NS]);
        assert_eq!(ffi_host::seek_log_for_test().len(), 1);
        assert_eq!(ffi_host::segment_calls_for_test(), 0);

        let mut other = StarfishAdapter::new(unsafe { MainThread::assume() });
        let _ = ts::start_bufferfeed_tracked(&mut rig.ps, &mut other.pa);
        assert!(!seek::native_seek_refused());
    }

    #[test]
    fn a_bare_segment_seek_while_viewer_paused_lands_in_place_and_ends_paused() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        seek::set_seek_mode(SeekMode::Segment);
        rig.viewer_pause();
        rig.arm(TARGET_NS);
        assert!(FEED_TX.seek_preroll_active());
        assert!(rig.ps.readout().feed_allowed() && FEED_TX.feed_allowed());
        rig.land_keyframe_aus(TARGET_NS, 80);
        for _ in 0..20 {
            rig.frame();
        }
        assert!(!rig.eng().flushed && !rig.eng().rebase_pending);
        assert!(!rig.eng().prime_play);
        assert!(ffi_host::segment_calls_for_test() > 0);
        let epoch = rig.eng().native_epoch;
        sf_on_event(epoch, 47, 1, std::ptr::null());
        sf_on_event(epoch, 0, TARGET_NS, std::ptr::null());
        rig.now += 5_000;
        for _ in 0..3 {
            rig.frame();
        }
        assert!(reloads().is_empty());
        FEED_SHARED.frames.store(1, Relaxed);
        rig.frame();
        assert!(!FEED_TX.seek_preroll_active());
        assert!(FEED_TX.paused.load(Acquire));
        assert!(!rig.ps.readout().feed_allowed() && !FEED_TX.feed_allowed());
        assert!(!ffi_host::clock_state_for_test().1);
        assert!(reloads().is_empty());
    }

    #[test]
    fn a_paused_scrub_in_reload_mode_holds_the_preroll_across_the_reload_and_ends_paused() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        seek::set_seek_mode(SeekMode::Reload);
        rig.viewer_pause();
        ts::request_seek(&mut rig.ps, &mut rig.sa.pa, TARGET_NS);
        rig.frame_until_reload();
        assert_eq!(reloads(), vec![TARGET_NS]);
        assert_eq!(preroll_at_reload(), vec![true]);
        rig.complete_reload(TARGET_NS);
        assert!(FEED_TX.feed_allowed());
        let plays = rig.land_and_present(TARGET_NS);
        assert!(plays >= 1);
        assert_eq!(reloads(), vec![TARGET_NS]);
        rig.assert_ended_paused();
    }

    #[test]
    fn two_consecutive_paused_reload_mode_seeks_each_open_the_preroll_and_end_paused() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(None);
        seek::set_seek_mode(SeekMode::Reload);
        rig.viewer_pause();
        for target in [TARGET_NS, NEXT_NS] {
            ts::RELOAD_AT_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
            ts::RELOAD_PREROLL_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
            *ts::RELOAD_PREROLL_PROBE.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(|| FEED_TX.seek_preroll_active());
            FEED_SHARED.frames.store(0, Relaxed);
            ts::request_seek(&mut rig.ps, &mut rig.sa.pa, target);
            rig.frame_until_reload();
            assert_eq!(reloads(), vec![target]);
            assert_eq!(preroll_at_reload(), vec![true]);
            rig.complete_reload(target);
            assert!(rig.land_and_present(target) >= 1);
            assert_eq!(reloads(), vec![target]);
            rig.assert_ended_paused();
        }
    }

    #[test]
    fn a_paused_scrub_whose_native_seek_is_refused_reloads_and_ends_paused() {
        let _serial = plx_base::testlock::serial();
        let mut rig = Rig::new(Some(0));
        rig.viewer_pause();
        rig.arm(TARGET_NS);
        rig.land_keyframe(TARGET_NS);
        rig.frame();
        rig.now += 5_000;
        rig.frame_until_reload();
        assert_eq!(reloads(), vec![TARGET_NS]);
        assert_eq!(preroll_at_reload(), vec![true]);
        rig.complete_reload(TARGET_NS);
        let plays = rig.land_and_present(TARGET_NS);
        assert!(plays >= 1);
        rig.assert_ended_paused();
    }

    struct AcbGuard;
    impl AcbGuard {
        fn arm() -> AcbGuard {
            plx_acb::plane::installed().boot(plx_acb::plane::PlaneFacts { handle: true, player_type: 0 });
            ffi_host::reset_acb_for_test(true);
            AcbGuard
        }
    }
    impl Drop for AcbGuard {
        fn drop(&mut self) {
            plx_acb::plane::installed().reset_for_test();
            ffi_host::reset_acb_for_test(false);
        }
    }

    impl Rig {
        fn unbound_acb_session(&mut self) {
            self.sa.starfish.set_display_mode_for_test(starfish::DisplayMode::Acb);
            *FEED_SHARED.media_id.lock().unwrap() = Some(std::ffi::CString::new("_media_id_").unwrap());
            *FEED_SHARED.source_info.lock().unwrap() = Some(b"{\"context\":\"x\",\"video\":{}}\0".to_vec());
            self.sa.starfish.set_phase_for_test(SinkPhase::Presenting);
            self.sa.starfish.bind_step(BindEvent::LoadCompleted { exported: false, raster: (0, 0) });
            let phase = self.sa.starfish.bind_phase();
            let mut e = self.eng();
            e.prime_play = true;
            e.stage = phase;
        }
    }

    #[test]
    fn a_paused_acb_preroll_does_not_re_pause_before_the_plane_is_bound() {
        let _serial = plx_base::testlock::serial();
        let _acb = AcbGuard::arm();
        let mut rig = Rig::new(None);
        rig.unbound_acb_session();
        rig.viewer_pause();
        FEED_SHARED.frames.store(0, Relaxed);
        rig.frame();
        rig.frame();
        assert!(FEED_TX.seek_preroll_active());
        ffi_host::reset_acb_for_test(true);
        let epoch = rig.eng().native_epoch;
        let mut closed_at = None;
        for tick in 1..=6 {
            sf_on_event(epoch, 0, i64::from(tick) * 200_000_000, std::ptr::null());
            rig.frame();
            rig.frame();
            if !FEED_TX.seek_preroll_active() {
                closed_at = Some(tick);
                break;
            }
        }
        let closed_at = closed_at.expect("the preroll closed");
        assert!(closed_at > 1, "tick {closed_at}");
        assert_eq!(rig.eng().stage, SinkPhase::Presenting);
        let (video_data, start, pause, _) = ffi_host::acb_calls_for_test();
        assert_eq!((video_data, start), (1, 1));
        assert_eq!(pause, 1);
        assert!(FEED_TX.paused.load(Acquire));
    }

    #[test]
    fn an_open_acb_preroll_binds_at_the_first_tick() {
        let _serial = plx_base::testlock::serial();
        let _acb = AcbGuard::arm();
        let mut rig = Rig::new(None);
        rig.unbound_acb_session();
        rig.viewer_pause();
        FEED_SHARED.frames.store(0, Relaxed);
        rig.frame();
        rig.frame();
        assert!(FEED_TX.seek_preroll_active());
        ffi_host::reset_acb_for_test(true);
        FEED_SHARED.frames.store(1, Relaxed);
        rig.frame();
        let (video_data, start, pause, _) = ffi_host::acb_calls_for_test();
        assert_eq!((video_data, start), (1, 1));
        assert_eq!(pause, 0);
        assert_eq!(rig.eng().stage, SinkPhase::Presenting);
    }

    #[test]
    fn a_normal_acb_start_still_waits_for_the_second_tick() {
        let _serial = plx_base::testlock::serial();
        let _acb = AcbGuard::arm();
        let mut rig = Rig::new(None);
        rig.unbound_acb_session();
        FEED_SHARED.frames.store(1, Relaxed);
        rig.frame();
        rig.frame();
        assert_eq!(ffi_host::acb_calls_for_test().1, 0);
        FEED_SHARED.frames.store(2, Relaxed);
        rig.frame();
        assert_eq!(ffi_host::acb_calls_for_test().1, 1);
        assert_eq!(ffi_host::acb_calls_for_test().2, 0);
    }

    #[test]
    fn an_acb_start_under_a_paused_pipeline_is_followed_by_the_acb_pause() {
        let _serial = plx_base::testlock::serial();
        let _acb = AcbGuard::arm();
        let mut rig = Rig::new(None);
        rig.unbound_acb_session();
        rig.eng().prime_play = false;
        rig.sa.starfish.bind_step(BindEvent::AcbBound);
        let phase = rig.sa.starfish.bind_phase();
        rig.eng().stage = phase;
        FEED_SHARED.frames.store(2, Relaxed);
        rig.viewer_pause();
        assert!(!FEED_TX.seek_preroll_active());
        ffi_host::reset_acb_for_test(true);
        rig.frame();
        let (_, start, pause, _) = ffi_host::acb_calls_for_test();
        assert_eq!(start, 1);
        assert_eq!(pause, 1);
    }
}

// =================================================================================================
// 11. Direct sf_on_event player integration tests (3 tests)
// =================================================================================================
mod direct_sf_event_player_tests {
    use super::*;
    use plx_telemetry::telemetry::consent::{self, Consent};
    use plx_telemetry::diag::schema::DiagEvent;

    fn consented<T>(body: impl FnOnce() -> T) -> T {
        let previous = consent::current();
        let mut granted = Consent::default();
        granted.errors = true;
        granted.asked_version = consent::POLICY_VERSION;
        consent::install(granted);
        ts::report_reset_latches();
        let out = body();
        ts::report_reset_latches();
        consent::install(previous.unwrap_or_default());
        out
    }

    #[test]
    fn a_pick_names_the_rebuild_through_the_reload_until_the_first_frame() {
        let _g = plx_base::testlock::serial();
        install_sf_event_hooks();
        reset_session();
        assert!(!ts::audio_switching());
        ts::note_audio_pick();
        assert!(ts::audio_switching());
        reset_session_for_reload();
        assert!(ts::audio_switching());
        let epoch = FEED_SHARED.begin_native_session().expect("session");
        FEED_SHARED.sink_mailbox.arm_epoch(SinkEpoch(epoch));
        sf_on_event(epoch, 0, 7_000_000_000, std::ptr::null());
        starfish::drain_shared_for_test();
        assert!(!ts::audio_switching());
        reset_session_for_reload();
        assert!(!ts::audio_switching());
        FEED_SHARED.retire_native_session(epoch);
        reset_session();
    }

    #[test]
    fn a_type_18_callback_number_reaches_the_error_context() {
        let _g = plx_base::testlock::serial();
        let mut ps = PlaybackSession::default();
        let attempt = RouteStartAttempt::fixture();
        ps.begin_attempt_view(attempt, AttemptBackend::Feed);
        reset_session();
        assert_eq!(ts::error_context_for_test(&ps).pipeline_error, 0);
        let epoch = FEED_SHARED.begin_native_session().expect("session");
        FEED_SHARED.sink_mailbox.arm_epoch(SinkEpoch(epoch));
        sf_on_event(epoch, 18, 601, c"Resource Allocation Error".as_ptr());
        starfish::drain_shared_for_test();
        assert!(ps.ingest_attempt_facts(attempt, AttemptBackend::Feed, AttemptFacts {
            pipeline_error: Some(FEED_SHARED.dg_cb_err_num.load(Relaxed)),
            refusal_path: Some(FEED_SHARED.refusal_path()),
            ..Default::default()
        }));
        assert_eq!(ts::error_context_for_test(&ps).pipeline_error, 601);
        FEED_SHARED.retire_native_session(epoch);
        reset_session();
        ps.begin_attempt_view(attempt, AttemptBackend::Feed);
        assert_eq!(ts::error_context_for_test(&ps).pipeline_error, 0);
    }

    #[test]
    fn a_failed_play_reports_codecs_the_pipeline_error_class_and_an_async_refusal() {
        let _g = plx_base::testlock::serial();
        consented(|| {
            let mut ps = PlaybackSession::default();
            assert!(route::set_stream_declaration_for_test(
                &mut ps,
                "h264",
                "dca",
                24.0,
                Default::default(),
                false,
                plx_os::devcaps::dv::DvCapability::Supported,
            ));
            ts::report_requested(&ps, plx_plex::plex::ServerId::UNSET, AttemptOrigin::Fresh);
            reset_session();
            let epoch = FEED_SHARED.begin_native_session().expect("session");
            FEED_SHARED.sink_mailbox.arm_epoch(SinkEpoch(epoch));
            sf_on_event(epoch, 18, 601, c"Resource Allocation Error".as_ptr());
            starfish::drain_shared_for_test();
            let attempt = RouteStartAttempt::fixture();
            ps.begin_attempt_view(attempt, AttemptBackend::Feed);
            assert!(ps.ingest_attempt_facts(attempt, AttemptBackend::Feed, AttemptFacts {
                pipeline_error: Some(FEED_SHARED.dg_cb_err_num.load(Relaxed)),
                refusal_path: Some(FEED_SHARED.refusal_path()),
                ..Default::default()
            }));
            ps.step_readout(ReadoutEvent::StateDerived(plx_media::player::PlaybackState::Resolving));
            ts::observe_failure(&mut ps, FailureTrigger::NONE, ts::report_attempt_id());
            ts::report_tick(&ps);
            let (_, events) = plx_telemetry::diag::test_events::capture(|| {
                ps.step_readout(ReadoutEvent::StateDerived(plx_media::player::PlaybackState::Error));
                ts::observe_failure(&mut ps, FailureTrigger::NONE, ts::report_attempt_id());
                ts::report_tick(&ps);
            });
            FEED_SHARED.retire_native_session(epoch);
            reset_session();
            match events.as_slice() {
                [DiagEvent::PlaybackFailed { video, audio, pipeline_error, refusal, .. }] => {
                    assert_eq!(*video, "h264");
                    assert_eq!(*audio, "dts");
                    assert_eq!(*pipeline_error, "601");
                    assert_eq!(*refusal, "async");
                }
                other => panic!("one playback.failed expected: {other:?}"),
            }
        });
    }
}

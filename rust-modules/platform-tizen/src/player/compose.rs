//! The Tizen media composition: what replaces `host::NO_MEDIA` when this crate is built with
//! `uri` and/or `play-feed`.
//!
//! [`MEDIA`] is the platform's [`MediaBoot`]: no early init (neither ES+ nor bundled FFmpeg boots
//! at app startup — FFmpeg loads lazily on the first Feed `open()`), and a `compose` that wires:
//! - [`EsPlusSink`] first via [`host::compose_feed_with`] when `play-feed` is enabled;
//! - [`TizenUriDriver`] second over the hosted contract when `uri` is enabled, returning its
//!   `ResolvePort` only when the adapter accepted the driver.
//!
//! When both `uri` and `play-feed` are enabled, `adapter.composed_backends()` becomes
//! [`BackendSet::BOTH`](plx_playback_contract::BackendSet::BOTH). A controlled run (replay or
//! scripted Home) touches no native port and installs nothing (`BackendSet::NONE`).
#[cfg(feature = "uri")]
use super::driver::{TizenUriDriver, Timing, CAPS};
#[cfg(feature = "play-feed")]
use super::feed::run::EsPlusSink;
#[cfg(feature = "uri")]
use super::port::{HostPlayer, HostedPlayer};
#[cfg(feature = "uri")]
use super::qualifier::TizenQualifier;
use plx_base::eventlog::log;
use plx_media::player::adapter::PlayerAdapter;
#[cfg(feature = "uri")]
use plx_media::route::uri_preflight::{ProductEvidence, ResolvePort};
#[cfg(feature = "play-feed")]
use plx_playback_contract::packet_sink::PacketSink;
#[cfg(feature = "uri")]
use plx_playback_contract::uri::{DisplayReadiness, UriDriver};
use plxnative_modules::host::{self, Composition, MainThread, MediaBoot};
use std::sync::Arc;

/// The platform's media boot.
pub(crate) const MEDIA: MediaBoot = MediaBoot { early_init: no_early_init, compose };

fn no_early_init(_: &MainThread) {}

fn compose(adapter: &mut PlayerAdapter, controlled: bool) -> Composition {
    if controlled {
        return Composition::default();
    }
    #[cfg(feature = "play-feed")]
    plx_media::ff::register_lazy_boot(crate::espp::RealEsPlusOps::boot_ffmpeg_shared);
    #[cfg(feature = "play-feed")]
    let feed_sink: Option<Arc<dyn PacketSink>> = Some(Arc::new(EsPlusSink::new()));
    #[cfg(not(feature = "play-feed"))]
    let feed_sink = ();

    #[cfg(feature = "uri")]
    return compose_with(adapter, feed_sink, Some(HostedPlayer::new(&crate::HOSTED)));
    #[cfg(not(feature = "uri"))]
    return compose_with_feed(adapter, feed_sink);
}

#[cfg(feature = "play-feed")]
fn compose_feed_sink(adapter: &mut PlayerAdapter, sink: Arc<dyn PacketSink>) {
    host::compose_feed_with(adapter, Some(sink));
    if adapter.composed_backends().feed {
        log("feed: ES+ packet sink composed");
    } else {
        log("feed: ES+ packet sink installation refused");
    }
}

#[cfg(all(feature = "play-feed", not(feature = "uri")))]
pub(crate) fn compose_with_feed(adapter: &mut PlayerAdapter, feed_sink: Option<Arc<dyn PacketSink>>) -> Composition {
    if let Some(sink) = feed_sink {
        compose_feed_sink(adapter, sink);
    } else {
        host::compose_feed_with(adapter, None);
    }
    Composition::default()
}

/// URI-only composition over `port`: used by existing URI composition tests in `player::tests`.
#[cfg(all(test, feature = "uri"))]
pub(crate) fn compose_over<P: HostPlayer + 'static>(
    adapter: &mut PlayerAdapter,
    controlled: bool,
    port: P,
) -> Composition {
    if controlled {
        return Composition::default();
    }
    install_uri_port(adapter, port)
}

/// Combined Feed + URI composition over injected sink/port: Feed FIRST (`host::compose_feed_with`),
/// then URI (`install_uri_port`), so `BackendSet::BOTH` installs cleanly without rejecting either.
#[cfg(feature = "uri")]
pub(crate) fn compose_with<P: HostPlayer + 'static>(
    adapter: &mut PlayerAdapter,
    #[cfg(feature = "play-feed")] feed_sink: Option<Arc<dyn PacketSink>>,
    #[cfg(not(feature = "play-feed"))] _feed_sink: (),
    uri_port: Option<P>,
) -> Composition {
    #[cfg(feature = "play-feed")]
    if let Some(sink) = feed_sink {
        compose_feed_sink(adapter, sink);
    } else {
        host::compose_feed_with(adapter, None);
    }
    #[cfg(not(feature = "play-feed"))]
    host::compose_feed_with(adapter, None);

    match uri_port {
        Some(port) => install_uri_port(adapter, port),
        None => Composition::default(),
    }
}

#[cfg(feature = "uri")]
fn install_uri_port<P: HostPlayer + 'static>(adapter: &mut PlayerAdapter, port: P) -> Composition {
    if let Err(why) = port.offered() {
        log(&format!("uri: no Tizen driver installed: {why}"));
        return Composition::default();
    }
    let driver = TizenUriDriver::new(port, Timing::PRODUCT);
    let display = driver.display();
    if adapter.install_uri_driver(Box::new(driver)).is_err() {
        log("uri: Tizen driver installation refused");
        return Composition::default();
    }
    let state = match display.readiness {
        DisplayReadiness::Ready => "ready".to_owned(),
        DisplayReadiness::NotReady(why) => format!("unavailable ({})", why.log_name()),
    };
    log(&format!("uri: display path={} {state}", display.tag));
    // The driver certifies itself: it is the platform's only path, so what it can call is what it certifies.
    let evidence = ProductEvidence { display, callable: CAPS, certified: CAPS };
    Composition { resolver: Some(ResolvePort::new(evidence, Arc::new(TizenQualifier))) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_playback_contract::BackendSet;

    fn mt() -> MainThread {
        // SAFETY: host unit test thread stands in for the main loop thread.
        unsafe { MainThread::assume() }
    }

    #[cfg(feature = "uri")]
    mod uri_fake {
        use super::super::super::port::{HostPlayer, Refusal, Verb};
        use crate::host_abi::{HostCue, PlayerEvent};
        use crate::hosted::Drained;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        pub struct FakeUriPort {
            pub unavailable: Option<&'static str>,
            pub verbs: Arc<Mutex<Vec<(u32, Verb)>>>,
        }

        impl HostPlayer for FakeUriPort {
            fn offered(&self) -> Result<(), &'static str> {
                self.unavailable.map_or(Ok(()), Err)
            }
            fn open(&mut self, _epoch: u32, _uri: &str, _area: [i32; 4]) -> Result<(), Refusal> {
                Ok(())
            }
            fn verb(&mut self, epoch: u32, verb: Verb) -> Result<(), Refusal> {
                self.verbs.lock().unwrap().push((epoch, verb));
                Ok(())
            }
            fn drain(&mut self, _out: &mut Vec<PlayerEvent>) -> Drained {
                Drained::default()
            }
            fn drain_cues(&mut self, _out: &mut Vec<HostCue>) -> usize {
                0
            }
            fn now_ms(&self) -> u64 {
                0
            }
        }
    }

    #[cfg(feature = "play-feed")]
    mod feed_stub {
        use crate::espp::{
            self, ApiLoadError, ApiReady, AudioStreamInfo, DisplayBindResult, EsHandle, EsPacket,
            EsPlusOps, VideoStreamInfo,
        };
        use std::ffi::{c_int, c_void};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Mutex};
        use std::time::Duration;

        pub struct StubEsPlusOps {
            pub boot_ffmpeg_calls: AtomicUsize,
            pub boot_ffmpeg_ok: AtomicBool,
            pub playing_time_ms: std::sync::atomic::AtomicU64,
            pub load_calls: AtomicUsize,
            pub create_calls: AtomicUsize,
            pub destroy_calls: AtomicUsize,
            pub bind_areas: Mutex<Vec<[c_int; 4]>>,
            pub user_ptrs: Mutex<Vec<usize>>,
            pub seek_targets: Mutex<Vec<u64>>,
        }

        impl StubEsPlusOps {
            pub fn new() -> Self {
                Self {
                    boot_ffmpeg_calls: AtomicUsize::new(0),
                    boot_ffmpeg_ok: AtomicBool::new(true),
                    playing_time_ms: std::sync::atomic::AtomicU64::new(0),
                    load_calls: AtomicUsize::new(0),
                    create_calls: AtomicUsize::new(0),
                    destroy_calls: AtomicUsize::new(0),
                    bind_areas: Mutex::new(Vec::new()),
                    user_ptrs: Mutex::new(Vec::new()),
                    seek_targets: Mutex::new(Vec::new()),
                }
            }

            pub fn last_user(&self) -> usize {
                *self.user_ptrs.lock().unwrap().last().expect("registered user_data")
            }
        }

        impl EsPlusOps for StubEsPlusOps {
            fn load_api(&self) -> Result<ApiReady, ApiLoadError> {
                self.load_calls.fetch_add(1, Ordering::AcqRel);
                Ok(ApiReady {
                    api_detail: "stub".into(),
                    layout_detail: "stub".into(),
                    first_frame: true,
                })
            }
            fn create(&self) -> EsHandle {
                let n = self.create_calls.fetch_add(1, Ordering::AcqRel) + 1;
                EsHandle(n)
            }
            fn register_callbacks(
                &self,
                _h: EsHandle,
                user: usize,
                _first_frame: bool,
            ) -> Result<(), (&'static str, c_int)> {
                self.user_ptrs.lock().unwrap().push(user);
                Ok(())
            }
            fn open(&self, _h: EsHandle) -> c_int {
                0
            }
            fn bind_display(&self, _h: EsHandle, area: [c_int; 4], _wait: Duration) -> DisplayBindResult {
                self.bind_areas.lock().unwrap().push(area);
                DisplayBindResult::Bound { rc: 0, mode: 0 }
            }
            fn set_video_stream_info(&self, _h: EsHandle, _info: &mut VideoStreamInfo) -> c_int {
                0
            }
            fn set_audio_stream_info(&self, _h: EsHandle, _info: &mut AudioStreamInfo) -> c_int {
                0
            }
            fn prepare_async(&self, _h: EsHandle) -> c_int {
                0
            }
            fn submit_packet(&self, _h: EsHandle, _pkt: &mut EsPacket) -> c_int {
                espp::SUBMIT_SUCCESS
            }
            fn submit_eos_packet(&self, _h: EsHandle, _stream_type: c_int) -> c_int {
                espp::SUBMIT_SUCCESS
            }
            fn start(&self, _h: EsHandle) -> c_int {
                0
            }
            fn pause(&self, _h: EsHandle) -> c_int {
                0
            }
            fn resume(&self, _h: EsHandle) -> c_int {
                0
            }
            fn seek(&self, _h: EsHandle, ms: u64) -> c_int {
                self.seek_targets.lock().unwrap().push(ms);
                0
            }
            fn get_playing_time(&self, _h: EsHandle, ms: &mut u64) -> c_int {
                *ms = self.playing_time_ms.load(Ordering::Acquire);
                0
            }
            fn stop(&self, _h: EsHandle) -> c_int {
                0
            }
            fn close(&self, _h: EsHandle) -> c_int {
                0
            }
            fn destroy(&self, _h: EsHandle) -> c_int {
                self.destroy_calls.fetch_add(1, Ordering::AcqRel);
                0
            }
            fn boot_ffmpeg(&self) -> bool {
                self.boot_ffmpeg_calls.fetch_add(1, Ordering::AcqRel);
                self.boot_ffmpeg_ok.load(Ordering::Acquire)
            }
        }

        pub unsafe fn post_ready_and_prepared(user: usize) {
            unsafe {
                espp::on_ready_to_prepare(espp::STREAM_VIDEO, user as *mut c_void);
                espp::on_ready_to_prepare(espp::STREAM_AUDIO, user as *mut c_void);
                espp::on_prepare_done(true, user as *mut c_void);
            }
        }
    }

    #[test]
    fn early_init_and_compose_never_boot_ffmpeg() {
        let _serial = plx_base::testlock::serial();
        let log_text = plx_base::eventlog::with_private_log(|| {
            let m = mt();
            (MEDIA.early_init)(&m);
            let mut adapter = PlayerAdapter::new(m);
            let _ = (MEDIA.compose)(&mut adapter, false);
            std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default()
        });
        assert!(
            !log_text.contains("ff: "),
            "Tizen early_init/compose must keep FFmpeg lazy until first Feed open: {log_text}"
        );
        #[cfg(feature = "play-feed")]
        assert!(
            plx_media::ff::lazy_boot_registered(),
            "Tizen compose must register the lazy FFmpeg booter without booting FFmpeg"
        );
    }

    #[cfg(all(feature = "uri", feature = "play-feed"))]
    #[test]
    fn uri_compose_and_speed_decoder_available_trigger_lazy_boot_without_prior_feed_open() {
        let _serial = plx_base::testlock::serial();

        // 1) MEDIA.compose registers Tizen's lazy FFmpeg booter with zero FFmpeg boot/IO.
        let mut compose_adapter = PlayerAdapter::new(mt());
        let log_text = plx_base::eventlog::with_private_log(|| {
            let _ = (MEDIA.compose)(&mut compose_adapter, false);
            std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default()
        });
        assert!(plx_media::ff::lazy_boot_registered());
        assert!(!log_text.contains("ff: "));

        // 2) URI-only compose + speed_decoder_available on an unbooted session returns false
        //    immediately without blocking the frame thread, while kicking off off-frame prewarm
        //    without any earlier EsPlusSink::open.
        let mut uri_adapter = PlayerAdapter::new(mt());
        let composed = compose_with(&mut uri_adapter, None, Some(uri_fake::FakeUriPort::default()));
        assert!(composed.resolver.is_some());
        assert_eq!(uri_adapter.composed_backends(), BackendSet::URI);
        assert!(!plx_media::ff::abi_ok());

        assert!(!plx_media::ff::speed_decoder_available("aac"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while plx_media::ff::lazy_boot_settled().is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "speed_decoder_available on URI session must kick off async lazy FFmpeg boot"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[cfg(feature = "play-feed")]
    #[test]
    fn esplus_compose_advertises_rate_support_none_and_withholds_speed_offer() {
        use plx_playback_contract::packet_sink::RateSupport;

        let ops = Arc::new(feed_stub::StubEsPlusOps::new());
        let sink: Arc<dyn PacketSink> = Arc::new(EsPlusSink::with_ops(ops));
        let mut adapter = PlayerAdapter::new(mt());
        host::compose_feed_with(&mut adapter, Some(sink));
        assert_eq!(adapter.composed_feed_rate(), RateSupport::None);

        let mut ps = plx_media::route::PlaybackSession::IDLE;
        ps.install_backends(adapter.composed_backends());
        ps.install_feed_rate(adapter.composed_feed_rate());
        assert!(plx_media::player::speed_offer(&ps).is_empty());
    }

    #[test]
    fn controlled_run_composes_no_backends_and_no_resolver() {
        let m = mt();
        let mut adapter = PlayerAdapter::new(m);
        let composed = (MEDIA.compose)(&mut adapter, true);
        assert!(composed.resolver.is_none());
        assert_eq!(adapter.composed_backends(), BackendSet::NONE);
    }

    #[cfg(all(feature = "uri", feature = "play-feed"))]
    #[test]
    fn compose_installs_both_feed_and_uri_backends_when_both_enabled() {
        use std::sync::atomic::Ordering;
        let m = mt();
        let ops = Arc::new(feed_stub::StubEsPlusOps::new());
        let sink: Arc<dyn PacketSink> = Arc::new(EsPlusSink::with_ops(ops.clone()));
        let mut adapter = PlayerAdapter::new(m);
        let composed = compose_with(&mut adapter, Some(sink), Some(uri_fake::FakeUriPort::default()));
        assert!(composed.resolver.is_some());
        assert_eq!(adapter.composed_backends(), BackendSet::BOTH);
        assert_eq!(ops.boot_ffmpeg_calls.load(Ordering::Acquire), 0, "compose must not boot FFmpeg");
        assert_eq!(ops.load_calls.load(Ordering::Acquire), 0, "compose must not load ES+ player");
    }

    #[cfg(all(feature = "play-feed", not(feature = "uri")))]
    #[test]
    fn feed_only_build_composes_feed_without_uri_resolver() {
        use std::sync::atomic::Ordering;
        let m = mt();
        let ops = Arc::new(feed_stub::StubEsPlusOps::new());
        let sink: Arc<dyn PacketSink> = Arc::new(EsPlusSink::with_ops(ops.clone()));
        let mut adapter = PlayerAdapter::new(m);
        let composed = compose_with_feed(&mut adapter, Some(sink));
        assert!(composed.resolver.is_none());
        assert_eq!(adapter.composed_backends(), BackendSet::FEED);
        assert_eq!(ops.boot_ffmpeg_calls.load(Ordering::Acquire), 0);
    }

    #[cfg(all(feature = "uri", not(feature = "play-feed")))]
    #[test]
    fn uri_only_build_composes_uri_without_feed() {
        let m = mt();
        let mut adapter = PlayerAdapter::new(m);
        let composed = compose_with(&mut adapter, (), Some(uri_fake::FakeUriPort::default()));
        assert!(composed.resolver.is_some());
        assert_eq!(adapter.composed_backends(), BackendSet::URI);
    }

    #[cfg(feature = "play-feed")]
    #[test]
    fn feed_hole_straight_alpha_and_lazy_boot_on_open_plus_home_suspend_resume() {
        use crate::hosted::{Hosted, Input};
        use plx_media::player::foreground::{
            drive_foreground, FlightLanding, ForegroundActivation, ForegroundActuator,
        };
        use plx_media::player::lifecycle::{
            ForegroundClock, ForegroundEvent, ForegroundInput, ForegroundLifecycle,
            ForegroundLoadStart, ForegroundLoadStatus,
        };
        use plx_media::player::{ResumeOutcome, ResumeStart};
        use plx_playback_contract::packet_sink::{
            AccessUnit, ClockSample, DisplayKind, OpenAnswer, PacketSink, Rect, ReleaseOutcome,
            ReleaseTail, ReleaseTicket, SeekAnswer, SeekPrepare, SeekStyle, SessionOpen, SinkEpoch,
            SinkEvent, SinkPhase, SinkTraits, Size, StreamConfig, StreamKind, Submit, Timestamp,
            Verb,
        };
        use plx_playback_contract::packet_sink_fake::{sample_session_open, sample_stream_config};
        use plxnative_modules::host::{Action, Edge, EventSink, Lifecycle, PointerEdge, RawKey};
        use std::sync::Mutex;
        use std::sync::atomic::Ordering;
        use std::task::Poll;
        use std::time::Duration;

        struct RecordingEsPlusSink {
            inner: Arc<EsPlusSink>,
            open_starts: Mutex<Vec<Timestamp>>,
        }

        impl RecordingEsPlusSink {
            fn new(inner: Arc<EsPlusSink>) -> Self {
                Self {
                    inner,
                    open_starts: Mutex::new(Vec::new()),
                }
            }

            fn open_starts(&self) -> Vec<Timestamp> {
                self.open_starts.lock().unwrap().clone()
            }
        }

        impl PacketSink for RecordingEsPlusSink {
            fn traits(&self) -> &SinkTraits { self.inner.traits() }
            fn open(&self, mt: &MainThread, session: &SessionOpen, epoch: SinkEpoch) -> OpenAnswer {
                self.open_starts.lock().unwrap().push(session.start);
                self.inner.open(mt, session, epoch)
            }
            fn configure(&self, mt: &MainThread, streams: &StreamConfig) -> Verb {
                self.inner.configure(mt, streams)
            }
            fn submit(&self, mt: &MainThread, au: &AccessUnit<'_>) -> Submit {
                self.inner.submit(mt, au)
            }
            fn start(&self, mt: &MainThread) -> Verb { self.inner.start(mt) }
            fn pause(&self, mt: &MainThread) -> Verb { self.inner.pause(mt) }
            fn resume(&self, mt: &MainThread) -> Verb { self.inner.resume(mt) }
            fn set_volume(&self, mt: &MainThread, percent: u8) -> Verb {
                self.inner.set_volume(mt, percent)
            }
            fn set_rate(&self, mt: &MainThread, permille: i32) -> Verb {
                self.inner.set_rate(mt, permille)
            }
            fn seek(&self, mt: &MainThread, target: Timestamp) -> SeekAnswer {
                self.inner.seek(mt, target)
            }
            fn end_of_stream(&self, mt: &MainThread, stream: StreamKind) -> Verb {
                self.inner.end_of_stream(mt, stream)
            }
            fn place(&self, mt: &MainThread, src: Size, dst: Rect) -> Verb {
                self.inner.place(mt, src, dst)
            }
            fn clock(&self) -> ClockSample { self.inner.clock() }
            fn drain_events(&self, mt: &MainThread, out: &mut Vec<SinkEvent>) {
                self.inner.drain_events(mt, out);
            }
            fn release(&self, ticket: ReleaseTicket) -> ReleaseOutcome {
                self.inner.release(ticket)
            }
            fn finish_release(&self, mt: &MainThread) -> Poll<ReleaseTail> {
                self.inner.finish_release(mt)
            }
            fn display_facts(&self) -> plx_playback_contract::feed::DisplayFacts {
                self.inner.display_facts()
            }
            fn phase(&self) -> SinkPhase { self.inner.phase() }
            fn ctor_ready(&self, mt: &MainThread) -> bool { self.inner.ctor_ready(mt) }
            fn open_worker_finished(&self) -> bool { self.inner.open_worker_finished() }
            fn ensure_demux_ready(&self) -> bool { self.inner.ensure_demux_ready() }
            fn join_open_worker(&self, may_abandon: bool) -> bool {
                self.inner.join_open_worker(may_abandon)
            }
            fn has_abandoned_open(&self) -> bool { self.inner.has_abandoned_open() }
            fn reap_abandoned_open(&self, mt: &MainThread) -> Option<plx_playback_contract::ReleaseStatus> {
                self.inner.reap_abandoned_open(mt)
            }
            fn prepare_release(&self, sync_only: bool) { self.inner.prepare_release(sync_only); }
            fn release_pending(&self) -> bool { self.inner.release_pending() }
            fn release_worker_finished(&self) -> bool { self.inner.release_worker_finished() }
            fn join_release_worker(&self) { self.inner.join_release_worker(); }
            fn prepare_seek(&self, mt: &MainThread) -> SeekPrepare { self.inner.prepare_seek(mt) }
            fn effective_seek_style(&self) -> SeekStyle { self.inner.effective_seek_style() }
            fn on_begin_playback(&self, mt: &MainThread, paused: bool, seek_preroll: bool) {
                self.inner.on_begin_playback(mt, paused, seek_preroll);
            }
            fn mirror_display_playstate(&self, mt: &MainThread, phase: SinkPhase, playing: bool) {
                self.inner.mirror_display_playstate(mt, phase, playing);
            }
            fn display_plane_ready(&self) -> bool { self.inner.display_plane_ready() }
            fn plane_active(&self) -> bool { self.inner.plane_active() }
            fn open_refusal_is_demux(&self) -> bool { self.inner.open_refusal_is_demux() }
            fn on_new_playback(&self) { self.inner.on_new_playback(); }
            fn leak_for_exit(&self) { self.inner.leak_for_exit(); }
        }

        struct TizenLifecycleActuator<'a> {
            mt: &'a MainThread,
            sink: &'a Arc<RecordingEsPlusSink>,
            prepared_resume_ns: Option<i64>,
            epoch: u32,
        }
        impl ForegroundActuator for TizenLifecycleActuator<'_> {
            type Attempt = u64;
            fn prepare_resume(
                &mut self,
                _ps: &mut plx_media::route::PlaybackSession,
                resume_ns: i64,
            ) -> ResumeStart {
                self.prepared_resume_ns = Some(resume_ns);
                ResumeStart::Settled(ResumeOutcome::Prepared)
            }
            fn land_prepare(
                &mut self,
                _ps: &mut plx_media::route::PlaybackSession,
            ) -> FlightLanding<ResumeOutcome> {
                FlightLanding::Stale
            }
            fn land_recovery(
                &mut self,
                _ps: &mut plx_media::route::PlaybackSession,
            ) -> FlightLanding<ForegroundLoadStart<Self::Attempt>> {
                FlightLanding::Stale
            }
            fn before_load(
                &mut self,
                _ps: &mut plx_media::route::PlaybackSession,
                resume_ns: i64,
                _clock: ForegroundClock,
            ) {
                self.prepared_resume_ns = Some(resume_ns);
            }
            fn start_load(
                &mut self,
                _ps: &mut plx_media::route::PlaybackSession,
            ) -> ForegroundLoadStart<Self::Attempt> {
                let start_ns = self.prepared_resume_ns.expect("prepare_resume/before_load sets resume_ns");
                self.epoch += 1;
                let mut session = sample_session_open();
                session.start = Timestamp(start_ns);
                assert_eq!(self.sink.open(self.mt, &session, SinkEpoch(self.epoch)), OpenAnswer::Started);
                ForegroundLoadStart::Launched(u64::from(self.epoch))
            }
            fn load_status(&mut self, _attempt: Self::Attempt) -> ForegroundLoadStatus<Self::Attempt> {
                ForegroundLoadStatus::Started
            }
            fn after_load(
                &mut self,
                _ps: &mut plx_media::route::PlaybackSession,
                _attempt: Option<Self::Attempt>,
                _clock: ForegroundClock,
                _started: bool,
            ) {
            }
            fn play_clock(&mut self, _ps: &mut plx_media::route::PlaybackSession) -> bool {
                true
            }
        }

        struct LifecycleSink<'a> {
            edges: Vec<Lifecycle>,
            mt: &'a MainThread,
            ps: &'a mut plx_media::route::PlaybackSession,
            lifecycle: &'a mut ForegroundLifecycle<u64>,
            es_sink: &'a Arc<EsPlusSink>,
            rec_sink: &'a Arc<RecordingEsPlusSink>,
            saved_ns: i64,
        }
        impl EventSink for LifecycleSink<'_> {
            fn key(&mut self, _: Option<Action>, _: Option<RawKey>, _: Edge) -> bool { true }
            fn text(&mut self, _: &str) {}
            fn keyboard_dismissed(&mut self) {}
            fn pointer(&mut self, _: f32, _: f32, _: PointerEdge) {}
            fn wheel(&mut self, _: i32) {}
            fn lifecycle(&mut self, edge: Lifecycle) {
                self.edges.push(edge);
                match edge {
                    Lifecycle::DidBackground => {
                        let _ = self.lifecycle.step(
                            &ForegroundEvent::Park {
                                saved_ns: self.saved_ns,
                                viewer_paused: false,
                            },
                            &mut Vec::new(),
                        );
                        assert_eq!(
                            self.rec_sink.release(ReleaseTicket::issue(self.mt)),
                            ReleaseOutcome::Released
                        );
                        assert!(self.es_sink.wait_idle(Duration::from_secs(2)));
                        assert!(matches!(self.rec_sink.finish_release(self.mt), Poll::Ready(_)));
                    }
                    Lifecycle::DidForeground => {
                        let mut actuator = TizenLifecycleActuator {
                            mt: self.mt,
                            sink: self.rec_sink,
                            prepared_resume_ns: None,
                            epoch: 1,
                        };
                        let activation = drive_foreground(
                            self.lifecycle,
                            self.ps,
                            ForegroundInput::DidForeground,
                            &mut actuator,
                        );
                        assert_eq!(activation, ForegroundActivation::Launched);
                    }
                    Lifecycle::WillBackground | Lifecycle::WillForeground => {}
                }
            }
            fn quit(&mut self) {}
        }

        let _serial = plx_base::testlock::serial();
        // 1) EsPlusSink reports hardware video hole + straight alpha pass (`W12b-2` hole check).
        let ops = Arc::new(feed_stub::StubEsPlusOps::new());
        let es_sink = Arc::new(EsPlusSink::with_ops(ops.clone()));
        let rec_sink = Arc::new(RecordingEsPlusSink::new(Arc::clone(&es_sink)));
        assert_eq!(
            es_sink.traits().display,
            DisplayKind::HardwarePlane { hole: true, straight_alpha: true },
            "Tizen ES+ must advertise HardwarePlane(hole=true, straight_alpha=true) for (0,0,0,0) clear + straight alpha"
        );
        assert_eq!(ops.boot_ffmpeg_calls.load(Ordering::Acquire), 0, "no FFmpeg boot before first open");

        let m = mt();
        let mut adapter = PlayerAdapter::new(mt());
        host::compose_feed_with(&mut adapter, Some(Arc::clone(&rec_sink) as Arc<dyn PacketSink>));
        assert!(adapter.composed_backends().feed);
        assert_eq!(ops.boot_ffmpeg_calls.load(Ordering::Acquire), 0, "compose must not boot FFmpeg");

        // 2) First open lazily boots FFmpeg, presents at 0s, and binds display area.
        assert_eq!(
            rec_sink.open(&m, &sample_session_open(), SinkEpoch(1)),
            OpenAnswer::Started
        );
        assert!(es_sink.wait_idle(Duration::from_secs(2)));
        assert_eq!(ops.boot_ffmpeg_calls.load(Ordering::Acquire), 1, "lazy FFmpeg boot runs on first open");
        assert_eq!(ops.load_calls.load(Ordering::Acquire), 1);

        let user = ops.last_user();
        let cfg = sample_stream_config(es_sink.traits());
        assert_eq!(es_sink.configure(&m, &cfg), Verb::Ok);
        assert!(es_sink.wait_idle(Duration::from_secs(2)));
        // SAFETY: `user` lives until release/destroy completes.
        unsafe { feed_stub::post_ready_and_prepared(user) };
        assert!(es_sink.wait_idle(Duration::from_secs(2)));
        ops.playing_time_ms.store(50_000, Ordering::Release);
        assert_eq!(es_sink.start(&m), Verb::Ok);
        assert!(es_sink.wait_idle(Duration::from_secs(2)));
        assert_eq!(es_sink.phase(), SinkPhase::Presenting);
        assert_eq!(*ops.bind_areas.lock().unwrap(), vec![crate::espp::DEFAULT_DISPLAY_AREA]);

        // 3) Hosted Home suspend/resume delivers DidBackground -> DidForeground through
        //    ForegroundLifecycle + drive_foreground, releasing and letting ForegroundLifecycle
        //    compute the 5s suspend rewind (50s -> 45s) for reopening.
        let hosted = Hosted::new();
        hosted.set_running_for_test(true);
        let mut ps = plx_media::route::PlaybackSession::IDLE;
        let mut lifecycle = ForegroundLifecycle::<u64>::IDLE;
        let mut recorded_edges = Vec::new();

        assert_eq!(hosted.push(Input::Pause), Ok(()));
        {
            let mut ev_sink = LifecycleSink {
                edges: Vec::new(),
                mt: &m,
                ps: &mut ps,
                lifecycle: &mut lifecycle,
                es_sink: &es_sink,
                rec_sink: &rec_sink,
                saved_ns: 50_000_000_000,
            };
            hosted.deliver(&mut ev_sink);
            recorded_edges.extend(ev_sink.edges);
        }
        assert_eq!(recorded_edges, [Lifecycle::DidBackground]);
        assert_eq!(ops.destroy_calls.load(Ordering::Acquire), 1, "Suspend must destroy the ES+ handle");
        assert_eq!(es_sink.phase(), SinkPhase::Idle);
        assert!(lifecycle.awaiting_load());

        assert_eq!(hosted.push(Input::Resume), Ok(()));
        {
            let mut ev_sink = LifecycleSink {
                edges: Vec::new(),
                mt: &m,
                ps: &mut ps,
                lifecycle: &mut lifecycle,
                es_sink: &es_sink,
                rec_sink: &rec_sink,
                saved_ns: 50_000_000_000,
            };
            hosted.deliver(&mut ev_sink);
            recorded_edges.extend(ev_sink.edges);
        }
        assert_eq!(recorded_edges, [Lifecycle::DidBackground, Lifecycle::DidForeground]);
        plx_base::task::watchdog::arm();

        assert!(es_sink.wait_idle(Duration::from_secs(2)));
        assert_eq!(ops.create_calls.load(Ordering::Acquire), 2, "Resume opens a fresh ES+ handle");
        assert_eq!(
            rec_sink.open_starts(),
            vec![Timestamp(0), Timestamp(45_000_000_000)],
            "DidForeground through ForegroundLifecycle must reopen EsPlusSink at the rewound 45s position"
        );

        assert_eq!(es_sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
        assert!(es_sink.wait_idle(Duration::from_secs(2)));
        assert!(matches!(es_sink.finish_release(&m), Poll::Ready(_)));
        assert_eq!(es_sink.phase(), SinkPhase::Idle);
    }
}

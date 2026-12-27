//! The application's shared Feed-install and bundled-FFmpeg boot machinery.
//!
//! Each platform crate owns its own playback composition (`plx_platform_webos::media`,
//! `plx_platform_desktop`, `plx_platform_tizen`): webOS composes `StarfishPacketSink` from
//! `plx_feed_starfish`, the ACB/exported-window plane owner, and the product URI driver, then
//! hands the concrete sink to [`compose_feed_with`]; the desktop simulator composes FFmpeg + Feed
//! over the neutral [`super::hostsim::HOST_SINK`]. What stays here is the neutral Feed executor
//! wiring (`FeedEngineHooks`, `TV_HOOKS`, `TEST_HOOKS`, `START_HOOKS`) so platform crates do not
//! name `plx_play_feed` directly.
use plx_base::eventlog::log;
#[cfg(any(all(feature = "play-feed", feature = "sim"), test, feature = "test-support"))]
use plx_base::task::MainThread;
use plx_media::player::adapter::PlayerAdapter;
#[cfg(feature = "play-feed")]
use plx_media::player::adapter::StartHooks;
#[cfg(feature = "play-feed")]
use plx_play_feed::{
    control::FeedBackend,
    feed_resources::FeedResources,
    native_executor::FeedEngineHooks,
    physical::FeedSet,
    shared::FEED_SHARED,
    sink_mailbox,
};

/// Boot bundled FFmpeg (`plx_media_codecs::ffi::boot`), once per process.
///
/// Called by webOS (`acb_init`, including `PLAYBACK_BACKENDS=uri` where FFmpeg still serves theme
/// music and dev MPEG capture) and by the desktop simulator. Platforms that do not bundle FFmpeg
/// (Tizen) never call it so they never log `ff: FFmpeg unavailable`.
pub(crate) fn boot_ffmpeg() {
    plx_media_codecs::ffi::boot();
}

/// Lazily boot bundled FFmpeg from an explicit absolute directory (such as Tizen `res/`),
/// returning whether the bundled ABI verified.
pub(crate) fn boot_ffmpeg_at(dir: &std::path::Path) -> bool {
    plx_media_codecs::ffi::boot_at(dir)
}

/// Compose the Feed into `adapter` using the simulator's neutral [`super::hostsim::HOST_SINK`]
/// when `sim` is enabled, or install display facts when no Feed sink is supplied.
pub(crate) fn compose_feed(adapter: &mut PlayerAdapter) {
    #[cfg(all(feature = "play-feed", feature = "sim"))]
    let sink: Option<std::sync::Arc<dyn plx_playback_contract::packet_sink::PacketSink>> =
        Some(std::sync::Arc::new(StaticPacketSink(&super::hostsim::HOST_SINK)));
    #[cfg(not(all(feature = "play-feed", feature = "sim")))]
    let sink: Option<std::sync::Arc<dyn plx_playback_contract::packet_sink::PacketSink>> = None;
    compose_feed_with(adapter, sink);
}

/// Compose the Feed into `adapter` over an explicit platform-supplied [`PacketSink`]
/// (`StarfishPacketSink` on webOS, `HostPacketSink` on desktop), or install default display facts
/// when `sink` is `None` or `play-feed` is off.
pub(crate) fn compose_feed_with(
    adapter: &mut PlayerAdapter,
    #[cfg_attr(not(feature = "play-feed"), allow(unused_variables))]
    sink: Option<std::sync::Arc<dyn plx_playback_contract::packet_sink::PacketSink>>,
) {
    #[cfg(feature = "play-feed")]
    if let Some(sink) = sink {
        if !adapter.composed_backends().feed
            && !install_feed_resources(
                adapter,
                FeedResources::new(&FEED_SHARED, &TV_HOOKS, sink),
            )
        {
            log("feed: installation refused");
        }
        return;
    }
    let facts = plx_playback_contract::feed::DisplayFacts {
        lacks_video_path: false,
        ..plx_playback_contract::feed::DisplayFacts::NONE
    };
    if !adapter.install_display_facts(facts) {
        log("player: display facts installation refused");
    }
}

/// Whether the Feed's native object is free of an earlier session (`NativeSessionStartGuard`).
/// A build with no Feed has no native session to wait on.
#[cfg(all(feature = "devtriggers", feature = "play-uri"))]
pub(crate) fn native_slot_available() -> bool {
    #[cfg(feature = "play-feed")]
    {
        plx_play_feed::native_executor::NativeSessionStartGuard::arm(&FEED_SHARED).is_some()
    }
    #[cfg(not(feature = "play-feed"))]
    {
        true
    }
}

// The HTTPS credential facade is media-owned (`curlio`); the Feed only calls this function.
#[cfg(feature = "play-feed")]
fn demux_transport() -> plx_play_feed::DemuxTransport {
    plx_play_feed::DemuxTransport::new(
        plx_media::curlio::range_factory(),
        plx_media::curlio::CREDENTIAL_GATE,
    )
}

/// The session one demux attempt is handed: the Feed's clock, adaptive actuator, observer and effect
/// sink over media's caption half and its two common-store hooks. The player asks for it at a start
/// ([`plx_media::player::adapter::StartHooks`]); it names the Feed, which media may not.
#[cfg(feature = "play-feed")]
fn demux_session(
    attempt: plx_playback_contract::AttemptId,
    native_epoch: u32,
) -> Box<dyn plx_playback_contract::demux::DemuxSession> {
    use plx_media::player::demux_session::{demux_exit_latch, replace_track_names, PlayerDemuxSubtitle};
    plx_play_feed::demux_clock::FeedDemuxSession::capture(
        attempt,
        native_epoch,
        plx_play_feed::demux_clock::DemuxMediaHooks { exit_latch: demux_exit_latch, replace_track_names },
        PlayerDemuxSubtitle::new,
    )
}

/// What the player's start path calls of the Feed: the demux session of an attempt and the
/// `plxnative-playurl` dev trigger's reader (`None` in a build without `devtriggers`).
#[cfg(feature = "play-feed")]
const START_HOOKS: StartHooks = StartHooks {
    demux_session,
    play_url: plx_play_feed::playurl::playurl,
};

#[cfg(feature = "play-feed")]
const TV_HOOKS: FeedEngineHooks = FeedEngineHooks {
    demux_transport,
    load_refusal_latch: plx_telemetry::telemetry::classes::DemuxExitClass::LoadRefused.latch(),
    receiver_lease_refused_latch:
        plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverLeaseRefused.latch(),
    receiver_seam_unavailable_latch:
        plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverSeamUnavailable.latch(),
    side_reader_job: plx_media::player::subside::JOB,
    feed_clock_us: plx_play_feed::shared::vclock_us,
};

#[cfg(all(any(test, feature = "test-support"), feature = "play-feed"))]
const TEST_HOOKS: FeedEngineHooks = FeedEngineHooks {
    demux_transport,
    load_refusal_latch: plx_telemetry::telemetry::classes::DemuxExitClass::LoadRefused.latch(),
    receiver_lease_refused_latch:
        plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverLeaseRefused.latch(),
    receiver_seam_unavailable_latch:
        plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverSeamUnavailable.latch(),
    side_reader_job: plx_media::player::subside::JOB,
    feed_clock_us: test_clock_us,
};

#[cfg(all(any(test, feature = "test-support"), feature = "play-feed"))]
fn test_clock_us() -> u64 { 0 }

#[cfg(all(feature = "play-feed", feature = "sim"))]
struct StaticPacketSink(&'static dyn plx_playback_contract::packet_sink::PacketSink);

#[cfg(all(feature = "play-feed", feature = "sim"))]
impl plx_playback_contract::packet_sink::PacketSink for StaticPacketSink {
    fn traits(&self) -> &plx_playback_contract::packet_sink::SinkTraits { self.0.traits() }
    fn open(&self, mt: &MainThread, session: &plx_playback_contract::packet_sink::SessionOpen,
        epoch: plx_playback_contract::packet_sink::SinkEpoch)
        -> plx_playback_contract::packet_sink::OpenAnswer {
        self.0.open(mt, session, epoch)
    }
    fn configure(&self, mt: &MainThread, stream: &plx_playback_contract::packet_sink::StreamConfig)
        -> plx_playback_contract::packet_sink::Verb {
        self.0.configure(mt, stream)
    }
    fn submit(&self, mt: &MainThread, au: &plx_playback_contract::packet_sink::AccessUnit<'_>)
        -> plx_playback_contract::packet_sink::Submit {
        self.0.submit(mt, au)
    }
    fn start(&self, mt: &MainThread) -> plx_playback_contract::packet_sink::Verb { self.0.start(mt) }
    fn pause(&self, mt: &MainThread) -> plx_playback_contract::packet_sink::Verb { self.0.pause(mt) }
    fn resume(&self, mt: &MainThread) -> plx_playback_contract::packet_sink::Verb { self.0.resume(mt) }
    fn set_volume(&self, mt: &MainThread, percent: u8) -> plx_playback_contract::packet_sink::Verb {
        self.0.set_volume(mt, percent)
    }
    fn set_rate(&self, mt: &MainThread, permille: i32) -> plx_playback_contract::packet_sink::Verb {
        self.0.set_rate(mt, permille)
    }
    fn seek(&self, mt: &MainThread, target: plx_playback_contract::packet_sink::Timestamp)
        -> plx_playback_contract::packet_sink::SeekAnswer {
        self.0.seek(mt, target)
    }
    fn end_of_stream(&self, mt: &MainThread, stream: plx_playback_contract::packet_sink::StreamKind)
        -> plx_playback_contract::packet_sink::Verb {
        self.0.end_of_stream(mt, stream)
    }
    fn place(&self, mt: &MainThread, src: plx_playback_contract::packet_sink::Size,
        dst: plx_playback_contract::packet_sink::Rect) -> plx_playback_contract::packet_sink::Verb {
        self.0.place(mt, src, dst)
    }
    fn clock(&self) -> plx_playback_contract::packet_sink::ClockSample { self.0.clock() }
    fn drain_events(&self, mt: &MainThread, out: &mut Vec<plx_playback_contract::packet_sink::SinkEvent>) {
        self.0.drain_events(mt, out);
    }
    fn release(&self, ticket: plx_playback_contract::packet_sink::ReleaseTicket)
        -> plx_playback_contract::packet_sink::ReleaseOutcome {
        self.0.release(ticket)
    }
    fn finish_release(&self, mt: &MainThread)
        -> std::task::Poll<plx_playback_contract::packet_sink::ReleaseTail> {
        self.0.finish_release(mt)
    }
    fn display_facts(&self) -> plx_playback_contract::feed::DisplayFacts {
        self.0.display_facts()
    }
    fn phase(&self) -> plx_playback_contract::packet_sink::SinkPhase {
        self.0.phase()
    }
    fn ctor_ready(&self, mt: &MainThread) -> bool {
        self.0.ctor_ready(mt)
    }
    fn open_worker_finished(&self) -> bool {
        self.0.open_worker_finished()
    }
    fn open_completes_by_event(&self) -> bool {
        self.0.open_completes_by_event()
    }
    fn ensure_demux_ready(&self) -> bool {
        self.0.ensure_demux_ready()
    }
    fn join_open_worker(&self, may_abandon: bool) -> bool {
        self.0.join_open_worker(may_abandon)
    }
    fn has_abandoned_open(&self) -> bool {
        self.0.has_abandoned_open()
    }
    fn reap_abandoned_open(&self, mt: &MainThread) -> Option<plx_playback_contract::ReleaseStatus> {
        self.0.reap_abandoned_open(mt)
    }
    fn prepare_release(&self, mt: &MainThread, sync_only: bool) {
        self.0.prepare_release(mt, sync_only);
    }
    fn release_pending(&self) -> bool {
        self.0.release_pending()
    }
    fn release_worker_finished(&self) -> bool {
        self.0.release_worker_finished()
    }
    fn join_release_worker(&self) {
        self.0.join_release_worker();
    }
    fn prepare_seek(&self, mt: &MainThread) -> plx_playback_contract::packet_sink::SeekPrepare {
        self.0.prepare_seek(mt)
    }
    fn effective_seek_style(&self) -> plx_playback_contract::packet_sink::SeekStyle {
        self.0.effective_seek_style()
    }
    fn on_begin_playback(&self, mt: &MainThread, paused: bool, seek_preroll: bool) {
        self.0.on_begin_playback(mt, paused, seek_preroll);
    }
    fn mirror_display_playstate(
        &self,
        mt: &MainThread,
        phase: plx_playback_contract::packet_sink::SinkPhase,
        playing: bool,
    ) {
        self.0.mirror_display_playstate(mt, phase, playing);
    }
    fn display_plane_ready(&self) -> bool {
        self.0.display_plane_ready()
    }
    fn plane_active(&self) -> bool {
        self.0.plane_active()
    }
    fn open_refusal_is_demux(&self) -> bool {
        self.0.open_refusal_is_demux()
    }
    fn on_new_playback(&self) {
        self.0.on_new_playback();
    }
    fn leak_for_exit(&self) {
        self.0.leak_for_exit();
    }
}

#[cfg(feature = "play-feed")]
fn install_feed_resources(adapter: &mut PlayerAdapter, resources: FeedResources) -> bool {
    let set = FeedSet::new(FeedBackend::new(resources));
    if adapter.install_physical(Box::new(set), START_HOOKS).is_err() {
        return false;
    }
    sink_mailbox::set_audio_rebuild_presented_hook(plx_media::player::audio_rebuild_presented);
    true
}

/// An adapter with the neutral host Feed composed in, as a desktop/host test composes it: what an
/// app test builds when the player's neutral packet-feed set is part of what it drives.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn test_adapter() -> PlayerAdapter {
    #[cfg_attr(not(feature = "play-feed"), allow(unused_mut))]
    let mut adapter = PlayerAdapter::new(unsafe { MainThread::assume() });
    #[cfg(feature = "play-feed")]
    {
        let host_sink = std::sync::Arc::new(plx_play_feed::host_sink::HostPacketSink::new(
            plx_play_feed::host_sink::HostHooks::over(&plx_play_feed::host_sink::NoFrames),
        ));
        host_sink.set_async_open_refusal(true);
        let sink: std::sync::Arc<dyn plx_playback_contract::packet_sink::PacketSink> = host_sink;
        assert!(
            install_feed_resources(&mut adapter, FeedResources::new(&FEED_SHARED, &TEST_HOOKS, sink)),
            "a fresh adapter takes the composed Feed set"
        );
    }
    adapter
}

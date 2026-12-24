//! The application's shared Feed-install and bundled-FFmpeg boot machinery.
//!
//! Each platform crate owns its own playback composition (`plx_platform_webos::media`,
//! `plx_platform_desktop`, `plx_platform_tizen`): webOS composes the ACB/exported-window plane
//! owner, the Feed, and the product URI driver; the desktop simulator composes FFmpeg + Feed over
//! the neutral [`super::hostsim::HOST_SINK`]. What stays here is the Feed executor wiring
//! (`native_hooks_over!`, `install_feed`, `TV_HOOKS`, `TEST_HOOKS`, `START_HOOKS`) so platform
//! crates do not name `plx_play_feed` directly.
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
    native_executor::NativeHooks,
    physical::FeedSet,
    sf_event::SfEventHooks,
    shared::FEED_SHARED,
};

/// Boot bundled FFmpeg (`plx_media_codecs::ffi::boot`), once per process.
///
/// Called by webOS (`acb_init`, including `PLAYBACK_BACKENDS=uri` where FFmpeg still serves theme
/// music and dev MPEG capture) and by the desktop simulator. Platforms that do not bundle FFmpeg
/// (Tizen) never call it so they never log `ff: FFmpeg unavailable`.
pub(crate) fn boot_ffmpeg() {
    plx_media_codecs::ffi::boot();
}

/// Compose the Feed into `adapter`, or, in a build with no Feed, hand `adapter` the platform's
/// installed display sink: the part of a composition webOS and the desktop simulator share.
/// Installs no URI driver and tells no session anything.
pub(crate) fn compose_feed(adapter: &mut PlayerAdapter) {
    #[cfg(all(feature = "play-feed", feature = "sim"))]
    if !adapter.composed_backends().feed
        && !install_feed_with_sink(adapter, &TV_HOOKS, &super::hostsim::HOST_SINK)
    {
        log("feed: simulator host sink installation refused");
    }
    #[cfg(all(feature = "play-feed", not(feature = "sim")))]
    if !adapter.composed_backends().feed && !install_feed(adapter, &TV_HOOKS) {
        log("feed: physical set installation refused");
    }
    // A build with no Feed has no off-frame `Unload` and assumes a hardware video path.
    #[cfg(not(feature = "play-feed"))]
    {
        let facts = plx_playback_contract::feed::DisplayFacts {
            lacks_video_path: false,
            ..plx_playback_contract::feed::DisplayFacts::NONE
        };
        if !adapter.install_display_facts(facts) {
            log("player: display facts installation refused");
        }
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

/// The television's (and the simulator's, whose platform table holds the host sink) hooks: the
/// installed port's sink and the Feed's own monotonic clock.
#[cfg(feature = "play-feed")]
const TV_HOOKS: NativeHooks = plx_play_feed::starfish::installed_hooks(
    demux_transport,
    plx_media::player::engine::exported_window_created,
    plx_telemetry::telemetry::classes::DemuxExitClass::LoadRefused.latch(),
    plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverLeaseRefused.latch(),
    plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverSeamUnavailable.latch(),
    plx_media::player::subside::JOB,
    plx_play_feed::shared::vclock_us,
    plx_media::player::engine::release_step,
    plx_media::player::engine::exported_window_destroyed,
);

/// The host tests' hooks: the host sink (a hostsim test binary installs no port) and a clock that
/// never moves, so the host seam's near-free `sf_feed` cannot run out a slice on a slow machine.
#[cfg(all(any(test, feature = "test-support"), feature = "play-feed", feature = "sim"))]
const TEST_HOOKS: NativeHooks = plx_play_feed::ffi_host::no_frames_test_hooks(
    demux_transport,
    plx_media::player::engine::exported_window_created,
    plx_telemetry::telemetry::classes::DemuxExitClass::LoadRefused.latch(),
    plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverLeaseRefused.latch(),
    plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverSeamUnavailable.latch(),
    plx_media::player::subside::JOB,
    test_clock_us,
    plx_media::player::engine::release_step,
    plx_media::player::engine::exported_window_destroyed,
);

#[cfg(all(any(test, feature = "test-support"), feature = "play-feed", not(feature = "sim")))]
const TEST_HOOKS: NativeHooks = plx_play_feed::starfish::installed_hooks(
    demux_transport,
    plx_media::player::engine::exported_window_created,
    plx_telemetry::telemetry::classes::DemuxExitClass::LoadRefused.latch(),
    plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverLeaseRefused.latch(),
    plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverSeamUnavailable.latch(),
    plx_media::player::subside::JOB,
    test_clock_us,
    plx_media::player::engine::release_step,
    plx_media::player::engine::exported_window_destroyed,
);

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
}

#[cfg(all(feature = "play-feed", feature = "sim"))]
fn install_feed_with_sink(
    adapter: &mut PlayerAdapter,
    hooks: &'static NativeHooks,
    sink: &'static dyn plx_playback_contract::packet_sink::PacketSink,
) -> bool {
    install_feed_resources(
        adapter,
        FeedResources::with_packet_sink(&FEED_SHARED, hooks, std::sync::Arc::new(StaticPacketSink(sink))),
    )
}

/// Compose the buffer-feed backend into the player's physical set: the Feed backend over the
/// process's shared feed state and `hooks`, and the sink the set's hooks go through handed to the
/// adapter beside it. The pipeline callback has no user-data pointer, so its hooks are installed
/// here too, once per process, before the first `Load`. This runs before the session is told the
/// set. False when the adapter refused the set.
#[cfg(all(feature = "play-feed", not(feature = "sim")))]
pub(crate) fn install_feed(adapter: &mut PlayerAdapter, hooks: &'static NativeHooks) -> bool {
    install_feed_resources(adapter, FeedResources::new(&FEED_SHARED, hooks))
}

#[cfg(feature = "play-feed")]
fn install_feed_resources(adapter: &mut PlayerAdapter, resources: FeedResources) -> bool {
    let set = FeedSet::new(FeedBackend::new(resources));
    if adapter.install_physical(Box::new(set), START_HOOKS).is_err() {
        return false;
    }
    let _ = plx_play_feed::sf_event::install(
        &SfEventHooks { audio_rebuild_presented: plx_media::player::audio_rebuild_presented },
    );
    true
}

/// An adapter with the Feed composed in, as the boot composes it: what an app test builds when
/// the player's own physical set is part of what it drives.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn test_adapter() -> PlayerAdapter {
    #[cfg_attr(not(feature = "play-feed"), allow(unused_mut))]
    let mut adapter = PlayerAdapter::new(unsafe { MainThread::assume() });
    #[cfg(feature = "play-feed")]
    assert!(
        install_feed_resources(&mut adapter, FeedResources::new(&FEED_SHARED, &TEST_HOOKS)),
        "a fresh adapter takes the composed Feed set"
    );
    adapter
}

#[cfg(test)]
mod tests {
    #[cfg(all(feature = "sim", feature = "play-feed"))]
    use super::*;

    /// The host drain (`ffi_host::reset_native_lifecycle_for_test`) waits out every `sf-unload` worker
    /// so none delivers UNLOADCOMPLETED into the next test's session; it can only wait for the
    /// workers it counts, and a worker is counted by the hooks' `spawn_unload` entering
    /// `UnloadWorker` before it spawns. The application's test hooks are the table the app's player
    /// tests run their Unload over, so their worker has to be one of those.
    #[cfg(all(feature = "sim", feature = "play-feed"))]
    #[test]
    fn the_test_hooks_unload_worker_is_counted_by_the_drain_wait() {
        use plx_play_feed::ffi_host;
        use plx_playback_contract::packet_sink::ReleaseTicket;
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { MainThread::assume() };
        ffi_host::reset_native_lifecycle_for_test();
        ffi_host::hold_unload_for_test();
        let worker = (TEST_HOOKS.release.spawn_unload)(ReleaseTicket::issue(&mt));
        let counted = ffi_host::unload_workers_for_test();
        ffi_host::release_unload_for_test();
        if let Some(worker) = worker {
            worker.join().unwrap();
        }
        ffi_host::reset_native_lifecycle_for_test();
        assert_eq!(counted, 1, "the held Unload's worker was not counted: the drain wait cannot wait it out");
        assert_eq!(ffi_host::unload_workers_for_test(), 0, "the worker ended with the release");
    }
}

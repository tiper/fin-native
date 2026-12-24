//! The application's shared Feed-install and bundled-FFmpeg boot machinery.
//!
//! Each platform crate owns its own playback composition (`plx_platform_webos::media`,
//! `plx_platform_desktop`, `plx_platform_tizen`): webOS composes the ACB/exported-window plane
//! owner, the Feed, and the product URI driver; the desktop simulator composes FFmpeg + Feed over
//! the neutral [`super::hostsim::HOST_SINK`]. What stays here is the Feed executor wiring
//! (`native_hooks_over!`, `install_feed`, `TV_HOOKS`, `TEST_HOOKS`, `START_HOOKS`) so platform
//! crates do not name `plx_play_feed` directly.
use plx_base::eventlog::log;
#[cfg(any(feature = "play-feed", test, feature = "test-support"))]
use plx_base::task::MainThread;
use plx_media::player::adapter::PlayerAdapter;
#[cfg(feature = "play-feed")]
use plx_media::player::adapter::StartHooks;
#[cfg(not(feature = "play-feed"))]
use plx_os::tv::sink;
#[cfg(feature = "play-feed")]
use plx_os::tv::sink::{self, RefusingSink, VideoSink};
#[cfg(feature = "play-feed")]
use plx_playback_contract::packet_sink::ReleaseTicket;
#[cfg(feature = "play-feed")]
use plx_play_feed::{
    control::FeedBackend,
    feed_resources::{FeedResources, LoadReceipt},
    native_executor::{FeedHooks, LaunchHooks, NativeHooks, PrepareHooks, ReleaseHooks},
    pcm_lead::PcmLead,
    physical::FeedSet,
    sf_event::SfEventHooks,
    shared::{SinkPhase, FEED_SHARED},
    sink_fence::SinkFence,
    SendPtr,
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
    // A build with no Feed has no off-frame `Unload` and reports only whether the platform sink
    // lacks a video path.
    #[cfg(not(feature = "play-feed"))]
    {
        let facts = plx_playback_contract::feed::DisplayFacts {
            lacks_video_path: sink::installed().lacks_video_path(),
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

/// The hooks table the Feed's native executor runs over, built over the raw sink, the slice
/// clock and the `sf-unload` worker's guard the composition names, as one value. A macro, not a
/// function, because a hook is a plain `fn` that can capture nothing: the raw sink has to be a path
/// the functions below can name. The television's table ([`TV_HOOKS`]) and the host tests'
/// (`TEST_HOOKS`) are two expansions, so what differs between them is exactly the three paths and
/// no `cfg` stands in the production one. The guard is what the Unload worker holds while it lives:
/// nothing on the television ([`no_unload_worker`]), the host drain's counter in a host test.
///
/// Every hook but the release takes the FENCED sink ([`SinkFence`]), which refuses each verb while
/// an off-frame `Unload` owns the native object; the release takes the raw one. The policy the
/// hooks run (the ACB mirror, the preroll mute, the window breadcrumbs, the HTTPS credential
/// facade) is `plx_media`'s; this table only says which sink it runs over.
#[cfg(feature = "play-feed")]
macro_rules! native_hooks_over {
    ($raw:path, $clock:path, $worker:path) => {{
        const FENCE: SinkFence = SinkFence::new($raw, &RefusingSink($raw));
        fn fenced() -> &'static dyn VideoSink { FENCE.current() }
        fn mirror_playstate(mt: &MainThread, stage: SinkPhase, playing: bool) {
            plx_play_feed::control::acb_mirror_playstate_on(
                fenced(),
                plx_os::tv::plane::installed(),
                mt,
                stage,
                playing,
            );
        }
        fn mute_for_preroll(mt: &MainThread) {
            plx_play_feed::control::mute_for_preroll_on(fenced(), mt);
        }
        fn load_thread(
            payload: SendPtr<std::os::raw::c_char>,
            native_epoch: u32,
            receipt: Option<LoadReceipt>,
            pcm_lead: PcmLead,
        ) {
            plx_play_feed::native_load::load_thread(fenced, payload, native_epoch, receipt, pcm_lead);
        }
        // The HTTPS credential facade is media-owned (`curlio`); the Feed only calls this function.
        fn demux_transport() -> plx_play_feed::DemuxTransport {
            plx_play_feed::DemuxTransport::new(
                plx_media::curlio::range_factory(),
                plx_media::curlio::CREDENTIAL_GATE,
            )
        }
        fn spawn_unload(ticket: ReleaseTicket) -> Option<std::thread::JoinHandle<()>> {
            let worker = $worker();
            plx_base::task::spawn("sf-unload", move || {
                let _worker = worker;
                unsafe { $raw().unload(&ticket) }
            })
        }
        NativeHooks {
            prepare: PrepareHooks {
                sink: fenced,
                on_exported_window_create: plx_media::player::engine::exported_window_created,
                load_refusal_latch: plx_telemetry::telemetry::classes::DemuxExitClass::LoadRefused.latch(),
                receiver_lease_refused_latch:
                    plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverLeaseRefused.latch(),
                receiver_seam_unavailable_latch:
                    plx_telemetry::telemetry::classes::DemuxExitClass::ReceiverSeamUnavailable.latch(),
                side_reader_job: plx_media::player::subside::JOB,
            },
            launch: LaunchHooks {
                demux_transport,
                load_thread,
                sink: fenced,
            },
            feed: FeedHooks { sink: fenced, mirror_playstate, mute_for_preroll, feed_clock_us: $clock },
            release: ReleaseHooks {
                raw_sink: $raw,
                plane: plx_os::tv::plane::installed(),
                on_release_step: plx_media::player::engine::release_step,
                on_exported_window_destroy: plx_media::player::engine::exported_window_destroyed,
                spawn_unload,
            },
        }
    }};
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
const TV_HOOKS: NativeHooks =
    native_hooks_over!(sink::installed, plx_play_feed::shared::vclock_us, no_unload_worker);

/// What the television's `sf-unload` worker holds while it lives: nothing.
#[cfg(feature = "play-feed")]
struct NoWorker;

#[cfg(feature = "play-feed")]
fn no_unload_worker() -> NoWorker { NoWorker }

/// The host tests' hooks: the host sink (a hostsim test binary installs no port) and a clock that
/// never moves, so the host seam's near-free `sf_feed` cannot run out a slice on a slow machine.
#[cfg(all(any(test, feature = "test-support"), feature = "play-feed"))]
const TEST_HOOKS: NativeHooks = native_hooks_over!(test_raw_sink, test_clock_us, test_unload_worker);

/// The host drain counts each `sf-unload` worker from before it is spawned until it ends, so a
/// test's reset can wait it out (`ffi_host::UnloadWorker`); a build with no host sink has no drain.
#[cfg(all(any(test, feature = "test-support"), feature = "play-feed"))]
fn test_unload_worker() -> impl Send + 'static {
    #[cfg(feature = "sim")]
    {
        plx_play_feed::ffi_host::UnloadWorker::enter()
    }
    #[cfg(not(feature = "sim"))]
    {
        NoWorker
    }
}

#[cfg(all(any(test, feature = "test-support"), feature = "play-feed"))]
fn test_raw_sink() -> &'static dyn VideoSink {
    #[cfg(feature = "sim")]
    {
        plx_play_feed::ffi_host::raw_no_frames_sink()
    }
    #[cfg(not(feature = "sim"))]
    {
        sink::installed()
    }
}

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

//! The tests' composition of the player's physical set: what the application's boot composes
//! (`app::adapters::backends`) from the same hook functions, for the fixtures that drive a Feed,
//! over the host sink.
//!
//! [`PlayerAdapter::new`] starts with the contract's `UriOnlySet` and an inert sink, so a test that
//! starts, feeds or stops a Feed builds its adapter with [`PlayerAdapter::new_fed`] (or
//! `new_probed`, which keeps a handle on the set), and a test that never touches one keeps `new`.

use super::adapter::PlayerAdapter;
use plx_base::task::MainThread;
use plx_play_feed::control::FeedBackend;
use plx_play_feed::feed_resources::{FeedResources, LoadReceipt};
use plx_play_feed::ffi_host::HostSinkProxy;
use plx_play_feed::host_sink::HostPacketSink;
use plx_play_feed::native_executor::NativeHooks;
use plx_play_feed::pcm_lead::PcmLead;
use plx_play_feed::physical::FeedSet;
use plx_play_feed::sf_event::SfEventHooks;
use plx_play_feed::shared::FEED_SHARED;
use plx_playback_contract::packet_sink::PacketSink;
use plx_telemetry::telemetry::classes::DemuxExitClass;
use std::os::raw::c_char;
use std::sync::Arc;

/// Neutral [`DisplayFacts`](plx_playback_contract::feed::DisplayFacts) reported by [`HostPacketSink`].
pub(crate) fn neutral_display_facts() -> plx_playback_contract::feed::DisplayFacts {
    HostPacketSink::new_test().display_facts()
}

/// The Starfish seam itself, unfenced: only for isolated Starfish-only tests until W11b-4.
pub(crate) fn raw_sink() -> HostSinkProxy {
    HostSinkProxy(plx_play_feed::ffi_host::raw_no_frames_sink)
}

/// The Starfish sink the isolated Starfish-only fixtures reach through, fenced while an off-frame
/// `Unload` owns the native object.
pub(crate) fn sink() -> HostSinkProxy {
    HostSinkProxy(plx_play_feed::ffi_host::fenced_no_frames_sink)
}

/// [`super::diag`] over neutral [`HostPacketSink`] facts, for a test that holds no adapter.
pub(crate) fn diag(ps: &crate::route::PlaybackSession) -> super::Diag {
    super::diag_with(ps, neutral_display_facts(), false)
}

thread_local! {
    /// The test feed clock: each read advances it by `FEED_TEST_CLOCK_STEP_US`, which is 0 unless
    /// a test sets it. At 0, the host seam's near-free `sf_feed` never runs out the slice, so a
    /// slow or preempted test machine cannot change what one tick feeds.
    static FEED_TEST_CLOCK_US: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static FEED_TEST_CLOCK_STEP_US: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Monotonic µs for the executor's slice; only ever differenced.
fn feed_clock_us() -> u64 {
    let step = FEED_TEST_CLOCK_STEP_US.with(|s| s.get());
    FEED_TEST_CLOCK_US.with(|c| {
        c.set(c.get() + step);
        c.get()
    })
}

/// The Load worker over the fixtures' fenced sink.
pub(crate) fn load_thread(payload: plx_play_feed::SendPtr<c_char>, native_epoch: u32,
    receipt: Option<LoadReceipt>, pcm_lead: PcmLead) {
    plx_play_feed::ffi_host::fenced_load_thread(payload, native_epoch, receipt, pcm_lead);
}

/// The HTTPS credential facade is media's (`curlio`); the Feed only calls this function. The
/// application's table builds the same value.
fn demux_transport() -> plx_play_feed::DemuxTransport {
    plx_play_feed::DemuxTransport::new(crate::curlio::range_factory(), crate::curlio::CREDENTIAL_GATE)
}

/// The hooks the fixtures' Feed runs over: the application's table (`app::adapters::backends`)
/// with the host sink and the stepped test clock in place of the television's.
pub(super) const TEST_HOOKS: NativeHooks = plx_play_feed::ffi_host::no_frames_test_hooks(
    demux_transport,
    super::engine::exported_window_created,
    DemuxExitClass::LoadRefused.latch(),
    DemuxExitClass::ReceiverLeaseRefused.latch(),
    DemuxExitClass::ReceiverSeamUnavailable.latch(),
    super::subside::JOB,
    feed_clock_us,
    super::engine::release_step,
    super::engine::exported_window_destroyed,
);

/// Hand the pipeline callback its hooks, as the application's boot does before the first `Load`.
pub(super) fn install_sf_event_hooks() {
    let _ = plx_play_feed::sf_event::install(
        &SfEventHooks { audio_rebuild_presented: super::audio_rebuild_presented });
}

/// A neutral Feed set backed by a fresh [`HostPacketSink`] instance (no `ffi_host`).
pub(super) fn neutral_feed_set() -> (FeedSet, Arc<HostPacketSink>) {
    let sink = Arc::new(HostPacketSink::new_test());
    let set = FeedSet::new(FeedBackend::new(FeedResources::with_packet_sink(
        &FEED_SHARED,
        &TEST_HOOKS,
        Arc::clone(&sink) as Arc<dyn PacketSink>,
    )));
    (set, sink)
}

/// A Starfish Feed set over the process's shared feed state and `ffi_host` hooks (kept only for
/// genuine Starfish-only tests until W11b-4 moves them to `plx_feed_starfish`).
pub(super) fn starfish_feed_set() -> FeedSet {
    FeedSet::new(FeedBackend::new(FeedResources::new(&FEED_SHARED, &TEST_HOOKS)))
}

/// The start path's hooks over the real Feed, as the application composes them (`app::adapters::backends`).
pub(super) fn start_hooks() -> super::adapter::StartHooks {
    super::adapter::StartHooks {
        demux_session: super::demux_session::capture,
        play_url: plx_play_feed::playurl::playurl,
    }
}

impl PlayerAdapter {
    /// [`Self::new`] with a neutral [`HostPacketSink`] Feed set installed.
    pub fn new_fed(mt: MainThread) -> Self {
        let mut adapter = Self::new(mt);
        {
            let (set, host_sink) = neutral_feed_set();
            assert!(adapter.install_physical(Box::new(set), start_hooks()).is_ok(),
                "a fresh adapter takes its physical set");
            adapter.set_host_sink_for_test(host_sink);
        }
        adapter
    }
}

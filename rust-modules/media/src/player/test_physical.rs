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
use plx_play_feed::feed_resources::FeedResources;
use plx_play_feed::host_sink::HostPacketSink;
use plx_play_feed::native_executor::FeedEngineHooks;
use plx_play_feed::physical::FeedSet;
use plx_play_feed::shared::FEED_SHARED;
use plx_playback_contract::packet_sink::PacketSink;
use plx_telemetry::telemetry::classes::DemuxExitClass;
use std::sync::Arc;

/// Neutral [`DisplayFacts`](plx_playback_contract::feed::DisplayFacts) reported by [`HostPacketSink`].
pub(crate) fn neutral_display_facts() -> plx_playback_contract::feed::DisplayFacts {
    HostPacketSink::new_test().display_facts()
}

/// [`super::diag`] over neutral [`HostPacketSink`] facts, for a test that holds no adapter.
pub(crate) fn diag(ps: &crate::route::PlaybackSession) -> super::Diag {
    super::diag_with(ps, neutral_display_facts(), false)
}

thread_local! {
    /// The test feed clock: each read advances it by `FEED_TEST_CLOCK_STEP_US`, which is 0 unless
    /// a test sets it. At 0, the host sink never runs out the slice, so a slow or preempted test
    /// machine cannot change what one tick feeds.
    static FEED_TEST_CLOCK_US: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static FEED_TEST_CLOCK_STEP_US: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Monotonic µs for the executor's slice; only ever differenced.
pub(crate) fn feed_clock_us() -> u64 {
    let step = FEED_TEST_CLOCK_STEP_US.with(|s| s.get());
    FEED_TEST_CLOCK_US.with(|c| {
        c.set(c.get() + step);
        c.get()
    })
}

/// The HTTPS credential facade is media's (`curlio`); the Feed only calls this function. The
/// application's table builds the same value.
fn demux_transport() -> plx_play_feed::DemuxTransport {
    plx_play_feed::DemuxTransport::new(crate::curlio::range_factory(), crate::curlio::CREDENTIAL_GATE)
}

/// The hooks the fixtures' Feed runs over: neutral executor hooks with the stepped test clock.
pub(super) const TEST_HOOKS: FeedEngineHooks = FeedEngineHooks {
    demux_transport,
    load_refusal_latch: DemuxExitClass::LoadRefused.latch(),
    receiver_lease_refused_latch: DemuxExitClass::ReceiverLeaseRefused.latch(),
    receiver_seam_unavailable_latch: DemuxExitClass::ReceiverSeamUnavailable.latch(),
    side_reader_job: super::subside::JOB,
    feed_clock_us,
};

/// A neutral Feed set backed by a fresh [`HostPacketSink`] instance (no `ffi_host`).
pub(super) fn neutral_feed_set() -> (FeedSet, Arc<HostPacketSink>) {
    let sink = Arc::new(HostPacketSink::new_test());
    let set = FeedSet::new(FeedBackend::new(FeedResources::new(
        &FEED_SHARED,
        &TEST_HOOKS,
        Arc::clone(&sink) as Arc<dyn PacketSink>,
    )));
    (set, sink)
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

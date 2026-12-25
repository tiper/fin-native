//! Buffer-feed execution, guarded transport, and FFmpeg demux over [`plx_playback_contract::packet_sink::PacketSink`].

pub mod aq;
pub mod configure_machine;
pub mod control;
pub mod dv_start;
pub mod demux_clock;
pub mod feed_driver;
pub mod feed_resources;
pub mod feed_pump;
pub mod feed_state;

/// Neutral `PacketSink` implementation for the desktop simulator and host unit tests.
/// Uses the non-overlapping split-`cfg` declaration so no single `cfg` mixes `sim` with `test`
/// (avoiding a `ci/allow/forks/` entry).
#[cfg(feature = "sim")]
pub mod host_sink;
#[cfg(all(any(test, feature = "test-support"), not(feature = "sim")))]
#[path = "host_sink.rs"]
pub mod host_sink;
pub mod ff_pcm;
mod ff;
pub use ff::{boot, demux, publish_audio_converter, pushed_any, set_convert_audio, set_feed_audio, set_pcm_out, DemuxTransport};
pub use ff::native_audio;

/// Physical mechanisms exercised by media's integration fixtures. This module exports no raw
/// callback state; the feed's process-lifetime owners are `shared::{FEED_SHARED, FEED_TX}`.
#[cfg(feature = "test-support")]
pub mod ff_test_support {
    pub mod acquisition {
        pub use crate::ff::acquisition::{AcquisitionRuntime, Phase, SegmentAcquisition,
            CHECK_SLICE};
        pub mod observe {
            pub use crate::ff::acquisition::observe::{on_nth_continue, unwatch, watch_this_thread};
        }
    }
    pub use acquisition::{AcquisitionRuntime, Phase, SegmentAcquisition};
    /// The diag sample's counters that live outside the mailboxes: the access units fed per lane
    /// and whether the demuxer has handed over a video one.
    pub fn store_diag_counters(fed_v: i64, fed_a: i64, pushed_any: bool) {
        crate::native_executor::store_fed_totals(fed_v, fed_a);
        crate::ff::store_pushed_any(pushed_any);
    }
    /// The Feed's half of a whole-session reset (`FeedStop::reset` with `ResetScope::Stop`): its
    /// mirrors and the diag counters, with `common` (the caller's own stores) run inside the
    /// callback/reset barrier.
    pub fn reset_session_for_test(common: &mut dyn FnMut()) {
        reset_scoped_for_test(plx_playback_contract::feed::ResetScope::Stop, common);
    }
    /// [`reset_session_for_test`] for a reload of the same item (`ResetScope::Reload`).
    pub fn reset_session_for_reload_for_test(common: &mut dyn FnMut()) {
        reset_scoped_for_test(plx_playback_contract::feed::ResetScope::Reload, common);
    }
    fn reset_scoped_for_test(scope: plx_playback_contract::feed::ResetScope, common: &mut dyn FnMut()) {
        crate::shared::FEED_SHARED.reset_scoped(scope, common);
        // The counters the diag sample reads outside the mailboxes: a fresh session's are zero.
        store_diag_counters(0, 0, false);
    }
    pub use crate::ff::subs::{live_stream, SubTracks};
    pub use crate::ff::{annexb_start, arm_active_stall_guard, candidate_reserve_deadline,
        classify_curl_open_err, classify_hls_avio_facts, classify_hls_deadline,
        classify_plaintext_open_failure, drain_keep_polling,
        exploration_snapshot, exploration_timeout_is_final,
        frame_read_failed, hls_acquisition, hls_body_complete, hls_buffer_fact_at, hls_buffer_fact,
        hls_cursor_open, hls_demux_segment, hls_duration_obligation_ms, hls_feed_failure,
        hls_open_source, hls_prefetch_is_fatal, hls_prefetch_same_encoder_with,
        hls_should_prefetch_after_abr, hls_source_read, hls_stall_abort_outcome, hls_wait,
        observe_hls_deadline, open_input_failure_note,
        open_plain_progressive, packet_has_adts, park_read_fails_closed,
        read_cb, seek_cb, unproductive_exit_failed, AvioState, BlockingDeadline, BlockingDeadlineOwner, BlockingWake,
        HealBudget, HlsAu, HlsCursor, HlsExit, HlsNet, HlsSegmentOutput, LiveStartSkipBudget,
        MediaOpenFail, ReserveDeadlineState, SegmentTransfer,
        Src, StallAction, StallGuard, TransportWatchdog, VideoFraming,
        AUDIO_AHEAD_HEADROOM, AVSEEK_SIZE, BODY_HEAL_ATTEMPTS,
        FEED_AUDIO, PRE_AUDIO_VIDEO_HEADROOM, SEEK_END, SEEK_SET,
        push_test_elapsed, drain_test_elapsed};
}
pub mod hls;
pub mod native_gate;
pub mod native_stall;
pub mod native_executor;
pub mod open;
pub mod physical;
pub mod playurl;
pub mod readout;
pub mod side_reader;
pub mod shared;
pub mod sink_mailbox;
pub mod vp9_hdr;
mod send_ptr;
pub use send_ptr::SendPtr;

pub use plx_os::devcaps::LoadVideo;
pub use plx_playback_contract::feed::PcmFormat;
pub use plx_playback_contract::packet_sink::{
    DoviConfig, OpenHints, RouteAudio, RouteAudioKind, RouteVideo, SessionOpen, SinkEnvelope,
};

/// Diagnostic `dg_load_a` code (`1..=6`) for a stream audio codec ID.
pub fn audio_diag_code(codec: &str) -> Option<u8> {
    match plx_os::devcaps::audio_codec_id(codec).as_ref() {
        "ac3" => Some(1),
        "eac3" => Some(2),
        "aac" => Some(3),
        "dts" => Some(4),
        "opus" => Some(6),
        c if plx_os::devcaps::PCM_AUDIO_CODECS.split(',').any(|p| p == c) => Some(5),
        _ => None,
    }
}

/// App-decoded PCM is replaced by speed-decoder PCM off normal speed.
pub fn app_pcm_for_rate<T>(
    session_rate: i32,
    pcm: Option<Result<T, String>>,
) -> Option<Result<T, String>> {
    if session_rate == 1000 {
        pcm
    } else {
        None
    }
}

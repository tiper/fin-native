//! player::engine — the common route and telemetry bridge for the physical Feed
//! executor in `plx_play_feed::native_executor`. The lower Engine owns its stream
//! and AU queues, hands their raw pointers to workers, and outlives the workers.
//! No worker names an Engine field through the common player's slot.
//!
//! That confinement is **enforced, not just asserted**: the slot is `App.adapters.player`, a
//! [`crate::player::adapter::PlayerAdapter`] that consumes a [`MainThread`] at construction, so a
//! `&mut PlayerAdapter` borrow is what confines it now (see `player::adapter`). Which is also the
//! rule for the rest of this file — a function here takes the token **iff** it reaches the slot
//! or the ACB/Starfish seam, so the parameter carries information. `FeedCommand::ArmOpen` (the Feed's
//! `FEED_SHARED.arm_open`) runs on the main thread too and deliberately takes none: it only
//! publishes to the Feed's own state.
#[cfg(test)]
use plx_play_feed::shared::FEED_SHARED;
#[cfg(test)]
use super::feed_open::install_synthetic_playurl;
pub(crate) use plx_os::devcaps::LoadVideo;
#[cfg(test)]
use plx_playback_contract::feed::SinkPhase;
#[cfg(test)]
use plx_base::task::MainThread;
use plx_telemetry::telemetry::window::Stage as WindowStage;
#[cfg(test)]
use std::os::raw::c_int;
use std::sync::atomic::Ordering;

/// The AU queues' BASE byte caps — the denominators the read-out shows `dg_aq_*` against, so a viewer
/// can see backpressure (a video lane pinned at its cap is the demuxer outrunning the decoder;
/// both lanes empty while Stage is Playing is the opposite).
///
/// **Base, not the cap in force.** For the first seconds of a file whose audio starts so late that
/// the video lane fills to this cap before the first audio packet, the demuxer lifts the video
/// lane's cap by `ff::PRE_AUDIO_VIDEO_HEADROOM` (24 MiB) and then walks it back down as the
/// consumer drains, so the read-out can show a video lane ABOVE this number then. That is the
/// headroom doing its job, not an accounting error. An ordinary file never sees it: the grant is
/// taken only when a video push would park at this cap with no audio yet. The reachable-reserve
/// model (`abr::plant::b_max_est_ms`) wants exactly this steady-state number: the headroom is a
/// transient of the start of one kind of file, gone before the buffer-driven controller acts.
/// The audio lane's base cap is soft in the other direction: a file that stores more audio than
/// this ahead of its video (issue #600) runs the lane up to `ff::AUDIO_AHEAD_HEADROOM` (16 MiB)
/// beyond it for as long as the video lane holds less than `MAX_FEED_AHEAD_NS` of media.
pub const fn aq_caps() -> (i64, i64) {
    plx_playback_contract::feed::aq_caps()
}

/// **The feed-ahead throttle's two leads, milliseconds** — video, then audio.
///
/// The other half of the reachable-reserve geometry. `B_max = lead + queue_bytes/rate` and
/// `aq_caps` above exposes only the `queue_bytes`; `abr/sim.rs` — the closed-loop plant the ABR
/// controller is graded against — carried these two BY VALUE with a comment, so half of `B_max`
/// could move here and nothing anywhere would fail.
///
/// That is not hypothetical. The same shape had already happened one level up: `sim.rs`'s
/// operating-point table was hand-transcribed, the fixture pack was rebuilt under it, and the
/// plant modelled a television that no longer existed at two of its three points for a month
/// without a single test going red. This closes the identical hole in the geometry.
pub const fn feed_leads_ms() -> (i64, i64) {
    (
        MAX_FEED_AHEAD_NS / 1_000_000,
        (MAX_FEED_AHEAD_NS + AUDIO_SLACK_NS) / 1_000_000,
    )
}

// Per-lane queue byte caps (two-lane feed). Audio is kept small (the TV is RAM-tight and audio
// frames are tiny) yet large enough to cushion the single demux thread briefly blocking on a full
// video lane.
//
// **The video cap is 10 MiB, and it stopped matching the Load payload's `srcBufferLevelVideo`
// (8 MiB) on purpose.** Those are two different buffers: this one sits between our demux thread
// and our pump, and that one is what Starfish will hold. They were equal because 8 MiB was copied
// from the payload, not because anything requires it — feeding past Starfish's own level returns
// `'B'` and the pump retries, which is the backpressure path every playback already uses.
//
// **What the 2 MiB buys, and why it is not a guess.** The reserve the adaptive controller can ever
// see is `B_max = feed_lead + queue_bytes*8 / R_elementary` — a queue term that falls as `1/R`
// while the upshift guard it has to clear is `Omega(D)`. R2 of the plan of record showed those
// crossing at about 15.7 Mbit/s of media at 8 MiB, i.e. **the top of the ladder is unreachable for
// any guard of that shape**, and no control law fixes a plant that cannot hold the reserve its own
// guard demands. `tools/abr-plant-sweep.py` prices this at +555 ms of climbable ceiling WITH the
// graded-reject feed and **+17 ms without it** — inside a measured 167 ms noise floor — so the two
// levers are one decision and neither is worth landing alone.
// `docs/measurements/p0-plant-sizing.md` is the record; `requiredMemory` is 160 MB, so +2 MiB RSS
// on a 32-bit set is inside the budget already declared.
#[cfg(test)]
use plx_play_feed::feed_state::{AQ_VIDEO_BYTES, AQ_AUDIO_BYTES};

#[cfg(test)]
use plx_play_feed::feed_state::{Engine, FeedPace, Source};

// The `ENGINE` slot is `App.adapters.player` since phase 9 — a field, reached as
// `pa: &mut PlayerAdapter` from the loop. `player::adapter` carries the confinement argument the
// four `static mut` accessors used to carry here, and says what the owned slot proves that the
// `&MainThread` argument could only assert.

/// The `on_release_step` hook: the release's breadcrumbs belong to the common telemetry owner.
pub fn release_step(step: plx_playback_contract::feed::ReleaseStep) {
    use plx_playback_contract::feed::ReleaseStep;
    window_step(match step {
        ReleaseStep::NativeUnload => WindowStage::NativeUnload,
        ReleaseStep::AcbPlaneUnload => WindowStage::AcbPlaneUnload,
        ReleaseStep::NativeQuarantined => WindowStage::NativeQuarantined,
        ReleaseStep::NativeDestroyed => WindowStage::NativeDestroyed,
    });
}

/// The `on_exported_window_destroy` hook.
pub fn exported_window_destroyed() {
    window_step(WindowStage::ExportedWindowDestroy);
}

/// Release breadcrumbs belong to the common telemetry owner, not the physical executor.
fn window_step(stage: WindowStage) {
    plx_telemetry::telemetry::window::record_in_cycle(
        plx_telemetry::telemetry::window::Observation::step(stage, None),
    );
}

/// **The frame rate a playback speed may feed this stream at**: [`super::SPEED_MAX_FPS`], or the
/// measured decoder row's rate when that is lower. A speed feeds every frame `rate` times closer
/// together and the Load declares that fed rate, which [`plx_play_feed::sink_envelope`] then clamps to the row; a
/// speed whose fed rate passes the row is one the Load cannot declare, so the menu does not offer
/// it. Only a table that was actually READ bounds anything (`measured`,
/// the same condition [`sink_envelope_now`] clamps under), a stream whose codec the Load cannot
/// declare has no row, and a row with no rate (0) is no bound. The `+ 0.5` is the 60.5 ceiling's own
/// tolerance, so a 29.97 stream is not turned away from a 30 row. Pure; the wrapper feeds it the
/// route.
pub fn speed_fps_ceiling(
    video: Option<LoadVideo>,
    caps: &plx_os::devcaps::Caps,
    measured: bool,
) -> f64 {
    let row_fps = match video {
        Some(video) if measured => video.decoder_row(caps).2,
        _ => 0,
    };
    if row_fps == 0 {
        return super::SPEED_MAX_FPS;
    }
    (f64::from(row_fps) + 0.5).min(super::SPEED_MAX_FPS)
}

/// The `on_exported_window_create` hook.
pub fn exported_window_created() {
    window_step(WindowStage::ExportedWindowCreate);
}

pub use super::route_start::{reload_at, reload_transcode, reload_transcode_tracked,
    stop_bufferfeed, suspend_bufferfeed, switch_audio_native, ReloadOutcome};
#[cfg(test)]
pub(super) use super::route_start::{RELOAD_AT_LOG, RELOAD_PREROLL_LOG};

pub use super::route_start::{start_bufferfeed, start_bufferfeed_tracked, BufferfeedStartOutcome};

#[cfg(test)]
use plx_play_feed::native_executor::stream_open_log_line;

/// Set where the pump ends an Engine for good under the failure read-out; spent by
/// [`super::route_start::release_failed_engine`] or by any teardown.
static FAILED_ENGINE_RELEASE_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The pump just failed the Engine for good ([`crate::route::fail_current_engine`] and the Error
/// state): release it next frame. Armed, not done here, because the pump still holds the Engine.
pub(super) fn arm_failed_engine_release() {
    FAILED_ENGINE_RELEASE_ARMED.store(true, Ordering::Release);
}

pub(super) fn failed_engine_release_armed() -> bool {
    FAILED_ENGINE_RELEASE_ARMED.load(Ordering::Acquire)
}

pub(super) fn clear_failed_engine_release_arm() {
    FAILED_ENGINE_RELEASE_ARMED.store(false, Ordering::Release);
}

pub(crate) use plx_playback_contract::feed::MAX_FEED_AHEAD_NS;
#[cfg(test)]
pub(crate) use plx_play_feed::feed_state::{AUDIO_LEAD_IN_NS, PRIME_VIDEO_MAX_NS};
pub use plx_playback_contract::feed::PRES_NONE;
pub(crate) use plx_playback_contract::feed::AUDIO_SLACK_NS;
#[cfg(test)]
use plx_play_feed::native_executor::{
    AUDIO_STALE_AHEAD_NS, FEED_LANE_SLICE_US, FEED_LOW_WATER_NS, PRIME_AUDIO_NS, PRIME_NS,
};

/// VIDEO lane feeder (aq_video is video-only). Owns the seek rebase + in-place-seek handshake + prime→Play, all of
/// which key off the first post-seek VIDEO keyframe. A BufferFull/over-budget breaks THIS lane
/// only — the audio lane (feed_audio_lane) keeps flowing so the audioSync master clock advances.
#[cfg(test)]
fn audio_sink_pts(fp: i64, pcm_lead_ns: i64) -> i64 {
    plx_play_feed::native_executor::audio_sink_pts(fp, pcm_lead_ns, FEED_SHARED.applied_rate_permille.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(test)]
use plx_play_feed::native_executor::{arm_live_clock_prime, hls_candidate_snapshot_stable};

#[cfg(test)]
pub(super) fn try_prime(mt: &MainThread, eng: &mut Engine) {
    plx_play_feed::native_executor::try_prime(mt, eng, &plx_play_feed::shared::FEED_TX, crate::player::test_physical::feed_clock_us);
}

#[cfg(test)]
pub(super) fn feed_both_lanes(mt: &MainThread, eng: &mut Engine) {
    plx_play_feed::native_executor::feed_both_lanes(mt, eng, &plx_play_feed::shared::FEED_TX, crate::player::test_physical::feed_clock_us);
}

#[cfg(test)]
use plx_play_feed::native_executor::audio_lead_in;

#[cfg(test)]
mod synthetic_playurl_tests {
    #[test]
    fn refused_synthetic_p5_start_cannot_be_retried_past_validation() {
        let mut ps = crate::route::PlaybackSession::IDLE;
        let play = plx_playback_contract::playurl::PlayUrl {
            url: "http://192.0.2.1/refused-p5.mkv".into(),
            vcodec: "hevc".into(),
            acodec: "eac3".into(),
            fps: 23.976,
            dovi: plx_playback_contract::playurl::PlayDovi {
                profile: 5,
                bl_compat: 0,
                el_present: false,
            },
            atmos: false,
            auto_source_kbps: 0,
            auto_hls_base: String::new(),
            auto_start_hls: false,
            source_raster: None,
        };

        for retry in 0..2 {
            assert_eq!(
                super::install_synthetic_playurl(&mut ps, &play),
                Err(crate::route::RouteStartResult::StartFailed),
                "retry {retry} must stop before Load",
            );
            assert!(
                !crate::route::has_url(&ps),
                "retry {retry} left the rejected URL installed",
            );
        }
    }
}

/// A cropped diagnostic line cannot report what it never wrote down. `op_audio_enhancement_burn`
/// in `tests/run.py` proves a Burn actually happened by grepping the app's own
/// `stream: <origin> path=...` line for `subtitleStreamID=` and `subtitles=burn` — the only
/// on-device evidence of the query PMS actually received. Device runs of
/// `audio_enhancement_burns_embedded_subtitle` (rk 1804, 2026-09) show the grader failing even
/// though [`crate::route::decision`]'s own tests prove the Burn route is chosen correctly: the
/// line was cut to 80 characters, which lands inside `mediaIndex=`/`partIndex=`/`protocol=...`
/// for a realistic transcode URL, well before either marker.
#[cfg(test)]
mod stream_open_log_line_tests {
    use super::stream_open_log_line;

    /// A transcode URL shaped like the one PMS returns for this project's Burn route: video
    /// re-encode params, then `audioStreamID`, then `boostDialog`/`normalizeLoudness`, then
    /// `subtitleStreamID`/`subtitles=burn` last — matching `transcoder::transcode_query`'s actual
    /// build order — followed by the `X-Plex-Token` `Client::with_token` always appends last.
    fn burn_path() -> String {
        "/video/:/transcode/universal/start.mkv?path=%2Flibrary%2Fmetadata%2F1804&mediaIndex=0&\
         partIndex=0&protocol=http&directPlay=0&directStream=0&videoResolution=3840x2160&\
         maxVideoBitrate=40000&videoCodec=hevc&audioCodec=eac3&audioStreamID=10976&\
         boostDialog=0&normalizeLoudness=1&subtitleStreamID=10980&subtitleSize=100&\
         subtitles=burn"
            .to_string()
    }

    #[test]
    fn logged_line_carries_the_burn_evidence_the_grader_looks_for() {
        let path = burn_path();
        let line = stream_open_log_line("plex.direct:32400", &path);
        assert!(
            line.contains("subtitleStreamID=10980"),
            "log line dropped subtitleStreamID before the grader could see it: {line}"
        );
        assert!(
            line.contains("subtitles=burn"),
            "log line dropped subtitles=burn before the grader could see it: {line}"
        );
    }

    /// The un-truncated path still passes through `plx_base::eventlog::log`'s `scrub_local` pass, which is
    /// the ONLY place a token may be redacted — so leaving the full path in is safe precisely
    /// because `Client::with_token` always appends `X-Plex-Token=` last and `scrub_local` already
    /// redacts it by value. This is the end-to-end check that removing the truncation did not
    /// also remove the credential backstop.
    #[test]
    fn full_path_still_has_its_token_redacted_by_the_existing_scrub_pass() {
        let path = format!("{}&X-Plex-Token=aBcD1234xyzQ", burn_path());
        let line = stream_open_log_line("plex.direct:32400", &path);
        let scrubbed = plx_base::eventlog::scrub::scrub_local(&line);
        assert!(
            !scrubbed.contains("aBcD1234xyzQ"),
            "token leaked into the event log: {scrubbed}"
        );
        assert!(
            scrubbed.contains("subtitleStreamID=10980") && scrubbed.contains("subtitles=burn"),
            "scrub pass ate the burn evidence along with the token: {scrubbed}"
        );
    }
}

/// **The 94-second freeze of 2026-08-29, reduced to the mechanism that caused it.**
///
/// A viewer on a remote 4K Dolby Vision stream was downshifted into HLS, and the picture then did
/// not start for 94 seconds. The event log shows the reason plainly once you know where to look:
/// `primed: v=1999ms a=1962ms -> Play` was eventually printed with EXACTLY the fed extents of the
/// segment that had landed 94 seconds earlier — so the condition Play waits on had been satisfied
/// the whole time and was simply never EVALUATED.
///
/// The evaluation lived in one place only: inside [`feed_stream`]'s per-AU loop, after each
/// `sf_feed` — accepted or not, which was a second bug in the same lines. A pump tick runs the video lane and then the audio lane
/// ([`super::pump::pump`]), so when a whole HLS segment lands at once the video lane drains all of
/// it with `abuf` still at zero — `vbuf` tops out below [`PRIME_VIDEO_MAX_NS`] and the
/// `abuf >= PRIME_AUDIO_NS` arm cannot be true yet. The audio lane then fills, but it deliberately
/// carries no prime check. On every later tick `aq_pop` returns null and the loop breaks BEFORE
/// the check is reached. Play is now waiting for a video AU that only the next segment can supply.
///
/// That is why direct play is unaffected and HLS is not: direct play trickles AUs in over many
/// ticks, so audio keeps pace and the check passes on an ordinary tick. A segment arriving whole
/// is the shape that breaks it — and since [`PRIME_VIDEO_MAX_NS`] is 2500 ms, a 2-second segment
/// can never take the video-only escape, which makes this structural for every 2 s-segment reload
/// rather than a rare race.
///
/// **This test drives the real [`feed_stream`] and [`feed_audio_lane`] against the real host feed
/// seam** — it is not a restatement of the predicate, which is correct and would pass on the
/// broken build. What it grades is WHERE the predicate is evaluated.
#[cfg(test)]
mod prime_livelock_tests {
    use plx_play_feed::shared::{FEED_SHARED, FEED_TX};
    use super::*;

    /// One 2-second HLS segment, as the device delivered it: 48 video AUs at 24 fps and 93 AAC
    /// frames. These are the counts the failing run's `hls: segment=458 … v=48 a=93` line records.
    const VIDEO_AUS: i64 = 48;
    const AUDIO_AUS: i64 = 93;
    const V_STEP_NS: i64 = 41_666_666; // 24 fps
    const A_STEP_NS: i64 = 21_333_333; // 1024 samples at 48 kHz

    /// An engine in the state a fresh `Load` leaves behind: streaming, nothing fed yet, and
    /// `prime_play` armed so the next sufficient buffer starts the clock.
    pub(super) fn neutral_engine_after_reload(
        sink: std::sync::Arc<plx_play_feed::host_sink::HostPacketSink>,
        native_epoch: u32,
    ) -> Engine {
        use plx_playback_contract::packet_sink::{
            OpenHints, PacketSink, SessionOpen, SinkEpoch, Timestamp,
        };
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let open = SessionOpen {
            start: Timestamp(0),
            rate_permille: 1000,
            video: None,
            audio: None,
            hints: OpenHints {
                app_id: String::new(),
                with_fps: true,
                suppress_dv_node: false,
                start_paused: false,
                seek_preroll: false,
                no_audio: true,
                is_sample: true,
                force_direct_play: false,
                envelope_override: None,
                original_dv: Default::default(),
            },
        };
        let _ = sink.open(&mt, &open, SinkEpoch(native_epoch));
        FEED_SHARED.ensure_initial_clock_hold_for_test();
        Engine {
            shared: &FEED_SHARED,
            attempt: crate::route::RouteStartAttempt::fixture().contract_id(),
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
            hs: plx_net::stream::http_stream_boxed(),
            pending_video: None,
            pending_audio: None,
            source: Source::Stream,
            stream_th: None,
            side_reader: Box::new(plx_play_feed::side_reader::SideReaderOpen::new(
                Default::default(), super::super::subside::JOB)),
            preview_abandon: false,
            dv_start: plx_play_feed::dv_start::Guard::inert(),
            hbr_carrier: false,
            packet_sink: sink,
        }
    }

    /// Neutral test-only engine backed by [`HostPacketSink::new_test()`] (no `ffi_host`).
    pub(super) fn new_neutral_engine() -> (std::sync::Arc<plx_play_feed::host_sink::HostPacketSink>, Engine) {
        let sink = std::sync::Arc::new(plx_play_feed::host_sink::HostPacketSink::new_test());
        let eng = neutral_engine_after_reload(sink.clone(), 1);
        (sink, eng)
    }

    /// Push one whole segment into both lanes before any tick runs — which is what a segmented
    /// demux does, and the entire difference from direct play.
    fn push_one_segment(eng: &mut Engine) {
        push_segment_at(eng, 0);
    }

    fn push_segment_at(eng: &mut Engine, base_ns: i64) {
        let au = [0u8; 64];
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        for i in 0..VIDEO_AUS {
            plx_play_feed::aq::aq_push(
                qv,
                au.as_ptr(),
                au.len() as c_int,
                base_ns + i * V_STEP_NS,
                c_int::from(i == 0),
                1,
            );
        }
        let qa = &mut **eng.aq_audio.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        for i in 0..AUDIO_AUS {
            plx_play_feed::aq::aq_push(
                qa,
                au.as_ptr(),
                au.len() as c_int,
                base_ns + i * A_STEP_NS,
                1,
                2,
            );
        }
    }

    /// One pump tick — the real one. [`super::pump::pump`] calls exactly this.
    ///
    /// **This comment used to claim the test therefore "cannot drift from the shipped ordering",
    /// and that was false**: the test calls the wrapper, so a `pump` reverted to two separate lane
    /// calls would have restored the bug with this test still green. What actually enforces it is
    /// that [`feed_stream`] and [`feed_audio_lane`] are private — the revert no longer compiles.
    /// The test pins the BEHAVIOUR; the visibility pins the dispatch.
    fn tick(mt: &plx_base::task::MainThread, eng: &mut Engine) {
        feed_both_lanes(mt, eng);
    }

    #[test]
    fn late_video_start_gets_one_feed_window_from_the_first_keyframe() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (sink, mut eng) = new_neutral_engine();
        plx_play_feed::native_executor::reset_fed_counters();
        eng.prime_play = false; // Play ran before the demuxer found the first keyframe.
        let first = 10_385_000_000;
        push_segment_at(&mut eng, first);
        tick(&mt, &mut eng);
        assert_eq!(plx_play_feed::native_executor::fed_totals().0, 1 + MAX_FEED_AHEAD_NS / V_STEP_NS);
        assert!(eng.pending_video.is_some(), "frames beyond the window must wait");
        sink.set_clock_position_ns(first + 500_000_000);
        tick(&mt, &mut eng);
        assert_eq!(plx_play_feed::native_executor::fed_totals().0, VIDEO_AUS);
    }

    #[test]
    fn a_segment_that_lands_whole_still_starts_the_picture() {
        let _serial = plx_base::testlock::serial();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);

        let (_sink, mut eng) = new_neutral_engine();
        push_one_segment(&mut eng);

        // Tick 1: the segment is there in full. Tick 2: the next segment has not arrived, so both
        // queues are empty — the state the device sat in for 94 seconds.
        tick(&mt, &mut eng);
        tick(&mt, &mut eng);

        let vbuf = eng.max_fed_video_pts - eng.seek_base_pts;
        let abuf = eng.max_fed_audio_pts - eng.seek_base_pts;

        // **Precondition, asserted rather than assumed.** If the host feed seam refused the AUs
        // then nothing was fed, and a `prime_play` that is still armed would mean "the sink was
        // not armed", not "the bug". Distinguishing those is the whole lesson of this project's
        // silent-instrument traps, so it gets its own message.
        assert!(
            vbuf > 0 && abuf > 0,
            "PRECONDITION FAILED, not the defect: the host feed seam accepted nothing \
             (v={vbuf}ns a={abuf}ns). The clock sink is not armed, so this test graded nothing."
        );
        assert!(
            vbuf >= PRIME_NS,
            "video lane should hold a whole segment, got {vbuf}ns"
        );
        assert!(
            abuf >= PRIME_AUDIO_NS,
            "audio lane should hold a whole segment, got {abuf}ns"
        );

        assert!(
            !eng.prime_play,
            "the picture never started: both lanes hold enough to play \
             (v={}ms >= {}ms, a={}ms >= {}ms) but Play was never called. \
             The prime check is only reachable from inside feed_stream's per-AU loop, and by the \
             time the audio lane has caught up the video queue is empty, so the check is never \
             evaluated again. This is the 94-second freeze.",
            vbuf / 1_000_000,
            PRIME_NS / 1_000_000,
            abuf / 1_000_000,
            PRIME_AUDIO_NS / 1_000_000,
        );
    }

    /// Returns the clock to the state a fresh session leaves.
    struct StallRig;
    impl StallRig {
        fn arm() -> Self {
            FEED_SHARED.reset_hls_clock_for_test();
            FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
            FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);
            StallRig
        }
    }
    impl Drop for StallRig {
        fn drop(&mut self) {
            FEED_SHARED.reset_hls_clock_for_test();
        }
    }

    /// A progressive stream mid-playback whose clock was Running and is now held by the PROGRESSIVE
    /// stall hold, exactly as `maybe_begin_rebuffer` leaves it: Paused, `prime_play` armed at the
    /// presented point, Buffering mirror up.
    fn engine_in_a_stall_hold(mt: &plx_base::task::MainThread) -> Engine {
        let (sink, mut eng) = new_neutral_engine();
        push_one_segment(&mut eng);
        tick(mt, &mut eng);
        assert!(!eng.prime_play, "PRECONDITION: the initial prime started the clock");
        let token = FEED_SHARED
            .prepare_progressive_rebuffer_pause(plx_play_feed::shared::vclock_ms())
            .expect("a running clock takes the hold");
        assert_eq!(
            FEED_SHARED.complete_hls_rebuffer_pause(token, true),
            plx_playback_contract::feed::HlsPauseCompletion::Accepted,
        );
        eng.prime_play = true;
        eng.seek_base_pts = eng.max_fed_video_pts; // `arm_live_clock_prime` at the presented point
        eng.audio_start_fp = Some(0);
        assert!(FEED_SHARED.hls_rebuffering.load(Ordering::Acquire), "Buffering is up for the hold");
        assert!(
            matches!(
                FEED_SHARED.hls_prime_kind(),
                Some(plx_play_feed::shared::HlsPrimeKind::ProgressiveRebuffer { .. })
            ),
            "the hold owns its own certificate"
        );
        sink.hush_clock(true);
        eng
    }

    /// A progressive hold has no HLS segments to credit and no runway constant: media
    /// arriving during it does not release it, only a full queue or the end of the stream does
    /// (the two tests below). Under the HLS certificate (`recovery.ready`, which needs a credited
    /// segment) it would hold forever, so this pins that it is NOT that certificate either.
    #[test]
    fn progressive_rebuffer_a_stall_hold_stays_on_arriving_media_short_of_a_full_queue() {
        let _serial = plx_base::testlock::serial();
        let _rig = StallRig::arm();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut eng = engine_in_a_stall_hold(&mt);

        push_segment_at(&mut eng, 2 * 1_000_000_000);
        tick(&mt, &mut eng);
        assert!(eng.prime_play, "about 2 s buffered: no runway constant, the hold stays");
        assert!(FEED_SHARED.hls_rebuffering.load(Ordering::Acquire), "still Buffering");

        push_segment_at(&mut eng, 4 * 1_000_000_000);
        tick(&mt, &mut eng);
        assert!(eng.prime_play, "about 4 s buffered: a queue with room is still holding");
        assert!(FEED_SHARED.hls_rebuffering.load(Ordering::Acquire), "still Buffering");
    }

    #[test]
    fn progressive_rebuffer_the_end_of_the_stream_releases_a_hold_without_the_decoder_prime() {
        let _serial = plx_base::testlock::serial();
        let _rig = StallRig::arm();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut eng = engine_in_a_stall_hold(&mt);

        // The last 0.4 s of the film: under the 700 ms the decoder prime wants, and never more.
        let au = [0u8; 64];
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        let base = eng.max_fed_video_pts + V_STEP_NS;
        for i in 0..10 {
            plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, base + i * V_STEP_NS, c_int::from(i == 0), 1);
        }
        plx_play_feed::aq::aq_set_eof(qv);
        tick(&mt, &mut eng);
        assert!(!eng.prime_play, "the stream ended: playing out the rest is the only thing left");
        assert!(!FEED_SHARED.hls_rebuffering.load(Ordering::Acquire));
        // ... and the release is not the end of the story: the rest drains and the pipeline is told
        // the stream is over, once, or the film would hang on its last frames.
        for _ in 0..20 {
            if eng.eos_pushed {
                break;
            }
            tick(&mt, &mut eng);
        }
        assert!(eng.eos_pushed, "pushEOS must follow the EOF release once the video lane drains");
    }

    /// Issue #1746: when the demuxer exits early for a route handoff (`aq_set_stopped`, e.g. Auto
    /// Original -> HLS), draining the remaining buffered video AUs must NOT push Starfish EOS.
    #[test]
    fn a_stopped_producer_for_route_handoff_drains_without_pushing_eos() {
        let _serial = plx_base::testlock::serial();
        let _rig = StallRig::arm();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut eng = engine_in_a_stall_hold(&mt);

        let au = [0u8; 64];
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        let base = eng.max_fed_video_pts + V_STEP_NS;
        for i in 0..5 {
            plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, base + i * V_STEP_NS, c_int::from(i == 0), 1);
        }
        plx_play_feed::aq::aq_set_stopped(qv);
        for _ in 0..20 {
            tick(&mt, &mut eng);
        }
        assert!(!eng.prime_play, "stopped producer must still release the stall hold");
        assert_eq!(plx_play_feed::aq::aq_bytes(qv), 0, "remaining video AUs must actually drain");
        assert!(!eng.eos_pushed, "route handoff stop must not push EOS when the video lane drains");
    }

    /// The video queue at its byte cap parks the demuxer: the stream is back to the reserve it
    /// played with when healthy, and nothing more can be read until the clock plays. That releases
    /// the hold, naming why.
    #[test]
    fn progressive_rebuffer_a_full_video_queue_releases_a_hold() {
        let _serial = plx_base::testlock::serial();
        let _rig = StallRig::arm();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut eng = engine_in_a_stall_hold(&mt);
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        let base = eng.max_fed_video_pts + V_STEP_NS;
        let au = [0u8; 64];
        plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, base, 1, 1);
        tick(&mt, &mut eng);
        assert!(eng.prime_play, "PRECONDITION FAILED, not the defect: one frame released the hold");
        assert!(!plx_play_feed::aq::aq_would_park(qv), "PRECONDITION FAILED, not the defect: the queue is full");

        // One access unit larger than the whole cap: the queue is now at its producer-park
        // predicate (`queued_bytes > max_bytes`), the demuxer parked on it.
        let big = vec![0u8; plx_play_feed::aq::aq_cap(qv) as usize + 1];
        plx_play_feed::aq::aq_push(qv, big.as_ptr(), big.len() as c_int, base + V_STEP_NS, 0, 1);
        assert!(plx_play_feed::aq::aq_would_park(qv), "PRECONDITION FAILED, not the defect: the queue did not fill");
        // The prime check alone, without a feed pass first: the host sink takes every access unit,
        // so a feed pass would drain the queue the real sink (full native buffers, which is why the
        // demuxer parked) would have left standing.
        let text = plx_base::eventlog::with_private_log(|| {
            try_prime(&mt, &mut eng);
            std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default()
        });
        assert!(!eng.prime_play, "the full queue did not release the hold");
        assert!(
            text.contains("progressive rebuffer resume n=0 reason=full"),
            "the full queue did not release the hold, or did not say why: {text}"
        );
    }

    /// One reader feeds both lanes, so the demuxer parks on whichever queue fills first, and the audio
    /// queue is the smaller (1 MiB): a lossless track fills it long before the video queue reaches its
    /// cap. A hold that waited on the video queue alone would then wait for media the parked demuxer
    /// cannot read (permanent Buffering), so a full AUDIO queue releases it too.
    #[test]
    fn progressive_rebuffer_a_full_audio_queue_releases_a_hold_too() {
        let _serial = plx_base::testlock::serial();
        let _rig = StallRig::arm();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut eng = engine_in_a_stall_hold(&mt);
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        let qa = &mut **eng.aq_audio.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        assert!(!plx_play_feed::aq::aq_would_park(qv) && !plx_play_feed::aq::aq_would_park(qa));
        let big = vec![0u8; plx_play_feed::aq::aq_cap(qa) as usize + 1];
        let base = eng.max_fed_audio_pts + A_STEP_NS;
        plx_play_feed::aq::aq_push(qa, big.as_ptr(), big.len() as c_int, base, 1, 2);
        assert!(plx_play_feed::aq::aq_would_park(qa), "PRECONDITION FAILED, not the defect: the audio queue did not fill");
        assert!(!plx_play_feed::aq::aq_would_park(qv), "PRECONDITION FAILED, not the defect: the video queue is full too");
        let text = plx_base::eventlog::with_private_log(|| {
            try_prime(&mt, &mut eng);
            std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default()
        });
        assert!(!eng.prime_play, "the full audio queue did not release the hold");
        assert!(text.contains("progressive rebuffer resume n=0 reason=full"), "no full resume line: {text}");
    }

    /// The HLS hold's certificate is untouched: a Rebuffer hold with no credited segment still
    /// does not resume on queued media alone.
    #[test]
    fn progressive_rebuffer_leaves_the_hls_hold_waiting_for_its_own_certificate() {
        let _serial = plx_base::testlock::serial();
        let _rig = StallRig::arm();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (_sink, mut eng) = new_neutral_engine();
        push_one_segment(&mut eng);
        tick(&mt, &mut eng);
        assert!(!eng.prime_play);
        let token = FEED_SHARED.prepare_hls_rebuffer_pause().expect("running");
        FEED_SHARED.complete_hls_rebuffer_pause(token, true);
        eng.prime_play = true;
        eng.seek_base_pts = eng.max_fed_video_pts;
        assert_eq!(
            FEED_SHARED.hls_prime_kind(),
            Some(plx_play_feed::shared::HlsPrimeKind::Rebuffer),
            "an HLS hold is not a progressive stall hold"
        );
        push_segment_at(&mut eng, 2 * 1_000_000_000);
        push_segment_at(&mut eng, 4 * 1_000_000_000);
        tick(&mt, &mut eng);
        assert!(eng.prime_play, "no credited HLS segment: the recovery certificate is not met");
    }

    /// A progressive A/V file whose audio is absent past a seek still starts on video alone: the
    /// stall hold's own audio rule never reaches `try_prime`'s Fresh decision.
    #[test]
    fn progressive_rebuffer_a_start_with_no_audio_still_takes_the_video_only_escape() {
        let _serial = plx_base::testlock::serial();
        let _rig = StallRig::arm();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (_sink, mut eng) = new_neutral_engine();
        let au = [0u8; 64];
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        // 3.2 s of video, no audio at all: past PRIME_VIDEO_MAX_NS.
        for i in 0..77 {
            plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, i * V_STEP_NS, c_int::from(i == 0), 1);
        }
        tick(&mt, &mut eng);
        assert!(!eng.prime_play, "video alone past the escape starts the clock, as on main");
        assert!(
            !FEED_SHARED.hls_audio_expected.load(Ordering::Acquire),
            "the hold's audio rule must not publish the flag try_prime reads"
        );
    }

    /// Arm a per-read feed-clock cost; restored on drop.
    struct SlowFeed;
    impl SlowFeed {
        fn arm(step_us: u64) -> Self {
            crate::player::test_physical::FEED_TEST_CLOCK_STEP_US.with(|s| s.set(step_us));
            SlowFeed
        }
    }
    impl Drop for SlowFeed {
        fn drop(&mut self) {
            crate::player::test_physical::FEED_TEST_CLOCK_STEP_US.with(|s| s.set(0));
        }
    }

    /// Ticks a freshly reloaded engine takes to start the clock on one whole segment.
    fn ticks_to_prime(step_us: u64) -> (u32, Engine) {
        let _slow = SlowFeed::arm(step_us);
        let mt = unsafe { plx_base::task::MainThread::assume() };
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);
        let (_sink, mut eng) = new_neutral_engine();
        push_one_segment(&mut eng);
        let mut ticks = 0;
        while eng.prime_play && ticks < 100 {
            tick(&mt, &mut eng);
            ticks += 1;
        }
        (ticks, eng)
    }

    /// **A slow `Feed()` does not stretch the prime.** With each feed-clock read costing 4 ms
    /// (past [`FEED_LANE_SLICE_US`]) a sliced lane feeds one AU a tick, and the prime's 17 video
    /// and ~15 audio AUs took that many ticks to first frame. A lane short of its prime depth is
    /// exempt, so the prime takes the same ticks as a greedy feed, and still on BOTH lanes.
    #[test]
    fn a_slow_feed_does_not_stretch_the_prime() {
        let _serial = plx_base::testlock::serial();
        let (greedy, _) = ticks_to_prime(0);
        let (slow, eng) = ticks_to_prime(4_000);
        assert!(!eng.prime_play, "the prime never completed in {slow} ticks");
        assert!(
            slow <= greedy + 1,
            "a 4 ms Feed() took {slow} ticks to prime; greedy feeding takes {greedy}"
        );
        assert!(
            eng.max_fed_video_pts - eng.seek_base_pts >= PRIME_NS
                && eng.max_fed_audio_pts - eng.seek_base_pts >= PRIME_AUDIO_NS,
            "Play started without both lanes primed"
        );
    }

    /// **Once a lane holds its prime depth, the rest of the backlog is fed a slice per lane per
    /// tick, not all in one frame.** On the TV every `Feed()` blocks the frame thread, and the
    /// first tick of a playback fed 62 video and 120 audio AUs at once (an 89 ms frame). Each
    /// feed-clock read costs 1 ms here, so a lane above low-water may feed only up to
    /// [`FEED_LANE_SLICE_US`] worth per tick: the first tick primes (exempt, to the prime depth)
    /// and the clock starts on both lanes, then the leftover backlog drains a slice a tick.
    #[test]
    fn a_post_prime_backlog_is_fed_a_slice_per_lane_per_tick() {
        let _serial = plx_base::testlock::serial();
        let _slow = SlowFeed::arm(1_000);
        let mt = unsafe { plx_base::task::MainThread::assume() };
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);

        let (_sink, mut eng) = new_neutral_engine();
        push_one_segment(&mut eng);
        let per_lane_max = (FEED_LANE_SLICE_US / 1_000) as i64 + 1;

        tick(&mt, &mut eng);
        assert!(!eng.prime_play, "the first tick primes: both lanes reach their depth");
        let vbuf = eng.max_fed_video_pts - eng.seek_base_pts;
        let abuf = eng.max_fed_audio_pts - eng.seek_base_pts;
        assert!(
            vbuf >= PRIME_NS && abuf >= PRIME_AUDIO_NS,
            "Play started without both lanes primed (v={}ms a={}ms)",
            vbuf / 1_000_000,
            abuf / 1_000_000,
        );
        let v_after_prime = (vbuf + V_STEP_NS - 1) / V_STEP_NS;
        assert!(
            v_after_prime <= PRIME_NS / V_STEP_NS + per_lane_max,
            "the video lane fed {v_after_prime} AUs: the slice must apply past the prime depth"
        );

        // The presented position sits at the base, so the lead (>= the prime depth) is healthy.
        FEED_SHARED.pres_fed.store(0, Ordering::Relaxed);
        let (v0, a0) = (eng.max_fed_video_pts, eng.max_fed_audio_pts);
        tick(&mt, &mut eng);
        let v_fed = (eng.max_fed_video_pts - v0) / V_STEP_NS;
        let a_fed = (eng.max_fed_audio_pts - a0) / A_STEP_NS;
        assert!(
            eng.max_fed_video_pts > v0 && eng.max_fed_audio_pts > a0,
            "both lanes must keep draining the backlog"
        );
        assert!(
            v_fed <= per_lane_max && a_fed <= per_lane_max,
            "one tick fed {v_fed} video and {a_fed} audio AUs; the slice allows {per_lane_max} per lane",
        );
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
    }

    /// **A playing lane below low-water is fed past its slice**: at 4 ms a `Feed()` the slice
    /// alone would feed one AU a tick, which at a 50 Hz present rate cannot keep 60 fps content's
    /// lead. Below [`FEED_LOW_WATER_NS`] the lane is topped up in one tick; above it, the slice.
    #[test]
    fn a_playing_lane_below_low_water_is_fed_past_its_slice() {
        let _serial = plx_base::testlock::serial();
        let _slow = SlowFeed::arm(4_000);
        let mt = unsafe { plx_base::task::MainThread::assume() };
        const PRES: i64 = 10_000_000_000;
        FEED_SHARED.pres_fed.store(PRES, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);

        let (sink, mut eng) = new_neutral_engine();
        sink.set_clock_position_ns(PRES);
        eng.prime_play = false;
        eng.seek_base_pts = 0;
        let lead0 = 100_000_000;
        eng.max_fed_video_pts = PRES + lead0;
        eng.max_fed_audio_pts = PRES + lead0;
        // This fixture holds the presented position fixed. Keep FeedPace's existing anchor
        // ahead of the real clock so host preemption cannot extrapolate that position while
        // the simulated feed clock is testing the slice. FeedPace's run-on has its own tests.
        assert_eq!(eng.feed_pace.reference(PRES, u32::MAX), PRES);
        push_segment_at(&mut eng, PRES + lead0 + 1);

        tick(&mt, &mut eng);
        let v_fed = (eng.max_fed_video_pts - (PRES + lead0)) / V_STEP_NS;
        let want = (FEED_LOW_WATER_NS - lead0 + V_STEP_NS - 1) / V_STEP_NS;
        assert_eq!(v_fed, want, "the video lane is topped up to low-water in one tick, not one AU");
        assert!(eng.max_fed_video_pts - PRES >= FEED_LOW_WATER_NS);

        // Above low-water the slice is back in force: one AU a tick at 4 ms a Feed().
        let v0 = eng.max_fed_video_pts;
        tick(&mt, &mut eng);
        assert_eq!((eng.max_fed_video_pts - v0) / V_STEP_NS, 1, "a healthy lane is sliced");
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
    }

    /// Starting with less playable media than the next observed acquisition costs recreates the
    /// freeze/catch-up loop: the clock empties the segment before its replacement can be credited.
    /// The demuxer's runway is a measured duration, so it must raise the decoder-only prime floor.
    #[test]
    fn an_hls_clock_waits_for_the_observed_acquisition_runway() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED
                    .hls_prime_runway_ms
                    .store(self.runway, Ordering::Relaxed);
            }
        }
        let old = FEED_SHARED.hls_prime_runway_ms.swap(3_000, Ordering::Relaxed);
        let _restore = Restore { runway: old };
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (_sink, mut eng) = new_neutral_engine();
        push_one_segment(&mut eng);
        tick(&mt, &mut eng);

        let vbuf = eng.max_fed_video_pts - eng.seek_base_pts;
        let abuf = eng.max_fed_audio_pts - eng.seek_base_pts;
        assert!(
            vbuf > PRIME_NS && abuf > PRIME_AUDIO_NS,
            "the decoder prime is satisfied"
        );
        assert!(
            vbuf < 3_000_000_000 && abuf < 3_000_000_000,
            "the measured runway is not"
        );
        assert!(
            eng.prime_play,
            "Play started on decoder latency alone even though the next acquisition costs 3000ms",
        );
    }

    #[test]
    fn automatic_rebuffer_cannot_resume_without_fresh_media() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            rebuffering: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED
                    .hls_prime_runway_ms
                    .store(self.runway, Ordering::Relaxed);
                FEED_SHARED
                    .hls_rebuffering
                    .store(self.rebuffering, Ordering::Relaxed);
                FEED_SHARED.finish_hls_recovery();
            }
        }
        let restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(500, Ordering::Relaxed),
            rebuffering: FEED_SHARED.hls_rebuffering.swap(false, Ordering::Relaxed),
        };
        let _restore = restore;
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (_sink, mut eng) = new_neutral_engine();
        push_one_segment(&mut eng);
        tick(&mt, &mut eng);
        assert!(
            !eng.prime_play,
            "ordinary initial prime should have started"
        );

        eng.prime_play = true;
        FEED_SHARED.begin_hls_recovery();
        FEED_SHARED.hls_rebuffering.store(true, Ordering::Relaxed);
        tick(&mt, &mut eng);
        assert!(
            eng.prime_play,
            "the old high-water is not newly buffered media"
        );

        FEED_SHARED.observe_hls_recovery(500_000, std::time::Duration::from_secs(2));
        push_segment_at(&mut eng, 2_000_000_000);
        tick(&mt, &mut eng);
        assert!(
            !eng.prime_play,
            "a fresh segment covering the measured runway may resume"
        );
        assert!(!FEED_SHARED.hls_rebuffering.load(Ordering::Relaxed));
    }

    /// A candidate transaction owns the discretionary reserve its deadline is currently spending.
    /// Starting an already-held native clock in the middle would spend the same balance at the
    /// playhead too. The transaction must reach commit/reject before already-buffered media may
    /// release an initial or internal prime; a running clock is never stopped by this marker.
    #[test]
    fn an_inflight_hls_trial_cannot_release_the_prime_hold() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            trial_reserve: i64,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED
                    .hls_prime_runway_ms
                    .store(self.runway, Ordering::Relaxed);
                FEED_SHARED
                    .hls_trial_reserve_ms
                    .store(self.trial_reserve, Ordering::Relaxed);
            }
        }

        let _restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(500, Ordering::Relaxed),
            trial_reserve: FEED_SHARED.hls_trial_reserve_ms.swap(500, Ordering::Relaxed),
        };
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (_sink, mut eng) = new_neutral_engine();
        push_one_segment(&mut eng);
        tick(&mt, &mut eng);
        assert!(
            eng.prime_play,
            "Play started while the candidate still owned its measured reserve",
        );

        FEED_SHARED.hls_trial_reserve_ms.store(-1, Ordering::Relaxed);
        tick(&mt, &mut eng);
        assert!(
            !eng.prime_play,
            "the completed transaction did not release an otherwise-ready prime",
        );
    }

    #[test]
    fn a_complete_candidate_cycle_invalidates_an_even_prime_snapshot() {
        assert!(hls_candidate_snapshot_stable(40, 40));
        assert!(
            !hls_candidate_snapshot_stable(40, 42),
            "an even->odd->next-even cycle is not the same stable snapshot",
        );
        assert!(!hls_candidate_snapshot_stable(41, 41));
    }

    /// A recovery downshift has no discretionary up-trial reserve. Its first queued candidate
    /// AUs can nevertheless make the shared tails satisfy the OLD rung's recovery certificate
    /// before controller and route ownership commit. The structural publication fence must hold
    /// Play across that window, and a successful transition must begin a fresh actuator epoch
    /// rather than releasing from the mixed snapshot.
    #[test]
    fn a_downshift_candidate_cannot_release_an_old_recovery_epoch_mid_commit() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            trial_reserve: i64,
            settled_generation: u64,
            rebuffering: bool,
            video_tail: i64,
            audio_tail: i64,
            audio_expected: bool,
            pts_shift: i64,
            paused: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED
                    .hls_prime_runway_ms
                    .store(self.runway, Ordering::Relaxed);
                FEED_SHARED
                    .hls_trial_reserve_ms
                    .store(self.trial_reserve, Ordering::Relaxed);
                FEED_SHARED
                    .hls_candidate_generation
                    .store(self.settled_generation, Ordering::Release);
                FEED_SHARED
                    .hls_rebuffering
                    .store(self.rebuffering, Ordering::Relaxed);
                FEED_SHARED
                    .hls_video_tail_ns
                    .store(self.video_tail, Ordering::Relaxed);
                FEED_SHARED
                    .hls_audio_tail_ns
                    .store(self.audio_tail, Ordering::Relaxed);
                FEED_SHARED
                    .hls_audio_expected
                    .store(self.audio_expected, Ordering::Relaxed);
                FEED_SHARED.pts_shift.store(self.pts_shift, Ordering::Relaxed);
                FEED_TX.commit_paused(self.paused);
                FEED_SHARED.finish_hls_recovery();
            }
        }

        let old_paused = FEED_TX.paused.load(Ordering::Acquire);
        FEED_TX.commit_paused(false);
        let stable_generation = FEED_SHARED.hls_candidate_generation.load(Ordering::Acquire);
        assert_eq!(stable_generation & 1, 0, "test starts outside a transition");
        let active_generation = stable_generation.wrapping_add(1);
        let settled_generation = active_generation.wrapping_add(1);
        FEED_SHARED
            .hls_candidate_generation
            .compare_exchange(
                stable_generation,
                active_generation,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .expect("test arms one candidate generation");
        let _restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(500, Ordering::Relaxed),
            trial_reserve: FEED_SHARED.hls_trial_reserve_ms.swap(-1, Ordering::Relaxed),
            settled_generation,
            rebuffering: FEED_SHARED.hls_rebuffering.swap(true, Ordering::Relaxed),
            video_tail: FEED_SHARED
                .hls_video_tail_ns
                .swap(2_000_000_000, Ordering::Relaxed),
            audio_tail: FEED_SHARED
                .hls_audio_tail_ns
                .swap(2_000_000_000, Ordering::Relaxed),
            audio_expected: FEED_SHARED.hls_audio_expected.swap(true, Ordering::Relaxed),
            pts_shift: FEED_SHARED.pts_shift.swap(0, Ordering::Relaxed),
            paused: old_paused,
        };
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);
        FEED_SHARED.begin_hls_recovery();
        FEED_SHARED.observe_hls_recovery(500_000, std::time::Duration::from_secs(2));

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (_sink, mut eng) = new_neutral_engine();
        push_one_segment(&mut eng);
        tick(&mt, &mut eng);
        assert!(
            eng.prime_play,
            "candidate tails released Play before their ownership transition committed",
        );

        // The successful commit publishes a fresh new-rung epoch before the release store.
        FEED_SHARED.begin_hls_recovery();
        FEED_SHARED
            .hls_candidate_generation
            .store(settled_generation, Ordering::Release);
        tick(&mt, &mut eng);
        assert!(
            eng.prime_play,
            "clearing the fence reused the old actuator's completed recovery sample",
        );

        FEED_SHARED.observe_hls_recovery(500_000, std::time::Duration::from_secs(2));
        FEED_SHARED
            .hls_video_tail_ns
            .store(4_000_000_000, Ordering::Release);
        FEED_SHARED
            .hls_audio_tail_ns
            .store(4_000_000_000, Ordering::Release);
        push_segment_at(&mut eng, 2_000_000_000);
        tick(&mt, &mut eng);
        assert!(
            !eng.prime_play,
            "one complete active-rung acquisition should now release the fresh exact epoch",
        );
    }

    /// Paused Starfish source buffers are finite. Media already demuxed into our AU queues is
    /// nonetheless guaranteed playable, so a pause-local recovery certificate may span both
    /// layers once the native decoder itself has its ordinary prime. Otherwise a full native
    /// buffer plus a full application queue can never release the hold.
    #[test]
    fn internal_rebuffer_certificate_counts_the_whole_playable_pipeline() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            rebuffering: bool,
            video_tail: i64,
            audio_tail: i64,
            audio_expected: bool,
            pts_shift: i64,
            seeking: bool,
            paused: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED
                    .hls_prime_runway_ms
                    .store(self.runway, Ordering::Relaxed);
                FEED_SHARED
                    .hls_rebuffering
                    .store(self.rebuffering, Ordering::Relaxed);
                FEED_SHARED
                    .hls_video_tail_ns
                    .store(self.video_tail, Ordering::Relaxed);
                FEED_SHARED
                    .hls_audio_tail_ns
                    .store(self.audio_tail, Ordering::Relaxed);
                FEED_SHARED
                    .hls_audio_expected
                    .store(self.audio_expected, Ordering::Relaxed);
                FEED_SHARED.pts_shift.store(self.pts_shift, Ordering::Relaxed);
                FEED_SHARED.seeking.store(self.seeking, Ordering::Relaxed);
                FEED_TX.paused.store(self.paused, Ordering::Relaxed);
                FEED_SHARED.finish_hls_recovery();
            }
        }
        let _restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(3_000, Ordering::Relaxed),
            rebuffering: FEED_SHARED.hls_rebuffering.swap(true, Ordering::Relaxed),
            video_tail: FEED_SHARED
                .hls_video_tail_ns
                .swap(3_500_000_000, Ordering::Relaxed),
            audio_tail: FEED_SHARED
                .hls_audio_tail_ns
                .swap(3_500_000_000, Ordering::Relaxed),
            audio_expected: FEED_SHARED.hls_audio_expected.swap(true, Ordering::Relaxed),
            pts_shift: FEED_SHARED.pts_shift.swap(0, Ordering::Relaxed),
            seeking: FEED_SHARED.seeking.swap(false, Ordering::Relaxed),
            paused: FEED_TX.paused.swap(false, Ordering::Relaxed),
        };

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (_sink, mut eng) = new_neutral_engine();
        eng.max_fed_video_pts = PRIME_NS;
        eng.max_fed_audio_pts = PRIME_AUDIO_NS;
        FEED_SHARED.begin_hls_recovery();
        FEED_SHARED.observe_hls_recovery(3_000_000, std::time::Duration::from_secs(3));
        try_prime(&mt, &mut eng);

        assert!(
            !eng.prime_play,
            "three seconds already demuxed behind a decoder-prime must release a 3s runway hold",
        );
        assert!(!FEED_SHARED.hls_rebuffering.load(Ordering::Relaxed));
    }

    /// Reproduces the device sequence: Pause, let the demux queues fill, then Resume. The user
    /// intent may reopen feeding, but it must not run the native/ACB clock until Starfish has
    /// accepted a balanced decoder prime. Historical stress runway is not a runtime Resume floor.
    #[test]
    fn pause_to_fill_resume_primes_both_lanes_before_native_play() {
        assert_viewer_resume_primes(3_000, 3_500_000_000);
    }

    /// Issue #1216: 14.754 s of historical runway, but the paused native pipeline and
    /// validated queues can hold only 10.8 s. Neither tail grows until Play.
    #[test]
    fn a_resume_prime_whose_runway_exceeds_the_queue_capacity_still_plays() {
        assert_viewer_resume_primes(14_754, 10_800_000_000);
    }

    #[test]
    fn an_hls_rebuffer_hold_releases_when_the_queue_parks_before_runway_is_reached() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            live_drawdown: u64,
            rebuffering: bool,
            video_tail: i64,
            audio_tail: i64,
            audio_expected: bool,
            pts_shift: i64,
            seeking: bool,
            paused: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED.hls_prime_runway_ms.store(self.runway, Ordering::Relaxed);
                FEED_SHARED.hls_live_drawdown_us.store(self.live_drawdown, Ordering::Relaxed);
                FEED_SHARED.hls_rebuffering.store(self.rebuffering, Ordering::Relaxed);
                FEED_SHARED.hls_video_tail_ns.store(self.video_tail, Ordering::Relaxed);
                FEED_SHARED.hls_audio_tail_ns.store(self.audio_tail, Ordering::Relaxed);
                FEED_SHARED.hls_audio_expected.store(self.audio_expected, Ordering::Relaxed);
                FEED_SHARED.pts_shift.store(self.pts_shift, Ordering::Relaxed);
                FEED_SHARED.seeking.store(self.seeking, Ordering::Relaxed);
                FEED_TX.paused.store(self.paused, Ordering::Relaxed);
                FEED_SHARED.finish_hls_recovery();
            }
        }
        let _restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(12_000, Ordering::Relaxed),
            live_drawdown: FEED_SHARED.hls_live_drawdown_us.swap(12_000_000, Ordering::Relaxed),
            rebuffering: FEED_SHARED.hls_rebuffering.swap(true, Ordering::Relaxed),
            video_tail: FEED_SHARED.hls_video_tail_ns.swap(4_000_000_000, Ordering::Relaxed),
            audio_tail: FEED_SHARED.hls_audio_tail_ns.swap(4_000_000_000, Ordering::Relaxed),
            audio_expected: FEED_SHARED.hls_audio_expected.swap(true, Ordering::Relaxed),
            pts_shift: FEED_SHARED.pts_shift.swap(0, Ordering::Relaxed),
            seeking: FEED_SHARED.seeking.swap(false, Ordering::Relaxed),
            paused: FEED_TX.paused.swap(false, Ordering::Relaxed),
        };

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (_sink, mut eng) = new_neutral_engine();
        eng.max_fed_video_pts = PRIME_NS;
        eng.max_fed_audio_pts = PRIME_AUDIO_NS;
        FEED_SHARED.begin_hls_recovery();
        FEED_SHARED.observe_hls_recovery(96_000, std::time::Duration::from_secs(2));

        // With 4 s playable and queue not full, the 12.7 s live drawdown floor keeps the hold armed.
        try_prime(&mt, &mut eng);
        assert!(eng.prime_play, "must hold below 12.7 s runway while queue has headroom");

        // Reaching the 10 MiB base video cap grants PRE_AUDIO_VIDEO_HEADROOM (10 MiB -> 34 MiB)
        // instead of releasing prematurely at a low reserve.
        let vq = plx_play_feed::aq::queue_ptr(&mut eng.aq_video);
        let base_cap = plx_play_feed::feed_state::AQ_VIDEO_BYTES as usize;
        let fill = vec![0u8; base_cap + 1];
        assert_eq!(plx_play_feed::aq::aq_push(vq, fill.as_ptr(), fill.len() as std::os::raw::c_int, 4_000_000_000, 1, 1), 0);
        assert!(plx_play_feed::aq::aq_would_park(vq), "base 10 MiB queue is full");

        try_prime(&mt, &mut eng);
        assert!(eng.prime_play, "lazy video headroom keeps hold armed so more segments can arrive");
        assert!(eng.hls_video_headroom_granted);
        assert_eq!(
            plx_play_feed::aq::aq_cap(vq),
            plx_play_feed::feed_state::AQ_VIDEO_BYTES + plx_play_feed::ff_test_support::PRE_AUDIO_VIDEO_HEADROOM
        );
        assert!(!plx_play_feed::aq::aq_would_park(vq));

        // Once the 34 MiB ceiling itself fills, the demuxer is parked and Play releases without deadlock,
        // releasing headroom smoothly back on drain.
        let ceiling_fill = vec![0u8; plx_play_feed::ff_test_support::PRE_AUDIO_VIDEO_HEADROOM as usize];
        assert_eq!(plx_play_feed::aq::aq_push(vq, ceiling_fill.as_ptr(), ceiling_fill.len() as std::os::raw::c_int, 5_000_000_000, 0, 1), 0);
        assert!(plx_play_feed::aq::aq_would_park(vq), "queue must be at the 34 MiB hard ceiling");

        try_prime(&mt, &mut eng);
        assert!(!eng.prime_play, "hard 34 MiB ceiling must release an HLS rebuffer hold instead of deadlocking");
        assert!(!eng.hls_video_headroom_granted);
        assert!(!FEED_SHARED.hls_rebuffering.load(Ordering::Relaxed));
        // Releasing headroom never lifts max_bytes above the ceiling and walks it down as pops drain.
        assert_eq!(
            plx_play_feed::aq::aq_cap(vq),
            plx_play_feed::feed_state::AQ_VIDEO_BYTES + plx_play_feed::ff_test_support::PRE_AUDIO_VIDEO_HEADROOM
        );
        let n = plx_play_feed::aq::aq_pop(vq, std::ptr::null_mut());
        assert!(!n.is_null());
        unsafe { libc::free(n as *mut std::ffi::c_void) };
        let n = plx_play_feed::aq::aq_pop(vq, std::ptr::null_mut());
        assert!(!n.is_null());
        unsafe { libc::free(n as *mut std::ffi::c_void) };
        assert_eq!(plx_play_feed::aq::aq_cap(vq), plx_play_feed::feed_state::AQ_VIDEO_BYTES);
    }

    #[test]
    fn an_hls_rebuffer_hold_releases_lazy_video_headroom_when_runway_closes() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            live_drawdown: u64,
            rebuffering: bool,
            video_tail: i64,
            audio_tail: i64,
            audio_expected: bool,
            pts_shift: i64,
            seeking: bool,
            paused: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED.hls_prime_runway_ms.store(self.runway, Ordering::Relaxed);
                FEED_SHARED.hls_live_drawdown_us.store(self.live_drawdown, Ordering::Relaxed);
                FEED_SHARED.hls_rebuffering.store(self.rebuffering, Ordering::Relaxed);
                FEED_SHARED.hls_video_tail_ns.store(self.video_tail, Ordering::Relaxed);
                FEED_SHARED.hls_audio_tail_ns.store(self.audio_tail, Ordering::Relaxed);
                FEED_SHARED.hls_audio_expected.store(self.audio_expected, Ordering::Relaxed);
                FEED_SHARED.pts_shift.store(self.pts_shift, Ordering::Relaxed);
                FEED_SHARED.seeking.store(self.seeking, Ordering::Relaxed);
                FEED_TX.paused.store(self.paused, Ordering::Relaxed);
                FEED_SHARED.finish_hls_recovery();
            }
        }
        let _restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(12_000, Ordering::Relaxed),
            live_drawdown: FEED_SHARED.hls_live_drawdown_us.swap(12_000_000, Ordering::Relaxed),
            rebuffering: FEED_SHARED.hls_rebuffering.swap(true, Ordering::Relaxed),
            video_tail: FEED_SHARED.hls_video_tail_ns.swap(5_000_000_000, Ordering::Relaxed),
            audio_tail: FEED_SHARED.hls_audio_tail_ns.swap(13_000_000_000, Ordering::Relaxed),
            audio_expected: FEED_SHARED.hls_audio_expected.swap(true, Ordering::Relaxed),
            pts_shift: FEED_SHARED.pts_shift.swap(0, Ordering::Relaxed),
            seeking: FEED_SHARED.seeking.swap(false, Ordering::Relaxed),
            paused: FEED_TX.paused.swap(false, Ordering::Relaxed),
        };

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (_sink, mut eng) = new_neutral_engine();
        eng.max_fed_video_pts = PRIME_NS;
        eng.max_fed_audio_pts = PRIME_AUDIO_NS;
        FEED_SHARED.begin_hls_recovery();
        FEED_SHARED.observe_hls_recovery(96_000, std::time::Duration::from_secs(2));

        let vq = plx_play_feed::aq::queue_ptr(&mut eng.aq_video);
        let fill = vec![0u8; plx_play_feed::feed_state::AQ_VIDEO_BYTES as usize + 1];
        assert_eq!(plx_play_feed::aq::aq_push(vq, fill.as_ptr(), fill.len() as std::os::raw::c_int, 5_000_000_000, 1, 1), 0);
        try_prime(&mt, &mut eng);
        assert!(eng.hls_video_headroom_granted);
        assert!(eng.prime_play);

        // Next high-bitrate segments arrive inside the 34 MiB grant and cross the 12.7 s runway.
        FEED_SHARED.hls_video_tail_ns.store(13_000_000_000, Ordering::Relaxed);
        try_prime(&mt, &mut eng);
        assert!(!eng.prime_play);
        assert!(!eng.hls_video_headroom_granted, "Play must release headroom back down on drain");
        assert_eq!(plx_play_feed::aq::aq_cap(vq), plx_play_feed::aq::aq_bytes(vq));
    }

    #[test]
    fn rebuffer_hold_caps_audio_feed_lead_when_video_sink_is_full() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            live_drawdown: u64,
            rebuffering: bool,
            video_tail: i64,
            audio_tail: i64,
            audio_expected: bool,
            pts_shift: i64,
            pres_fed: i64,
            first_audio: i64,
            seek_to: i64,
            seeking: bool,
            paused: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED.hls_prime_runway_ms.store(self.runway, Ordering::Relaxed);
                FEED_SHARED.hls_live_drawdown_us.store(self.live_drawdown, Ordering::Relaxed);
                FEED_SHARED.hls_rebuffering.store(self.rebuffering, Ordering::Relaxed);
                FEED_SHARED.hls_video_tail_ns.store(self.video_tail, Ordering::Relaxed);
                FEED_SHARED.hls_audio_tail_ns.store(self.audio_tail, Ordering::Relaxed);
                FEED_SHARED.hls_audio_expected.store(self.audio_expected, Ordering::Relaxed);
                FEED_SHARED.pts_shift.store(self.pts_shift, Ordering::Relaxed);
                FEED_SHARED.pres_fed.store(self.pres_fed, Ordering::Relaxed);
                FEED_SHARED.first_audio_pts.store(self.first_audio, Ordering::Relaxed);
                FEED_SHARED.seek_to_ns.store(self.seek_to, Ordering::Relaxed);
                FEED_SHARED.seeking.store(self.seeking, Ordering::Relaxed);
                FEED_TX.paused.store(self.paused, Ordering::Relaxed);
                FEED_SHARED.finish_hls_recovery();
            }
        }
        let _restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(100_000, Ordering::Relaxed),
            live_drawdown: FEED_SHARED.hls_live_drawdown_us.swap(100_000_000, Ordering::Relaxed),
            rebuffering: FEED_SHARED.hls_rebuffering.swap(true, Ordering::Relaxed),
            video_tail: FEED_SHARED.hls_video_tail_ns.swap(50_000_000_000, Ordering::Relaxed),
            audio_tail: FEED_SHARED.hls_audio_tail_ns.swap(50_000_000_000, Ordering::Relaxed),
            audio_expected: FEED_SHARED.hls_audio_expected.swap(true, Ordering::Relaxed),
            pts_shift: FEED_SHARED.pts_shift.swap(0, Ordering::Relaxed),
            pres_fed: FEED_SHARED.pres_fed.swap(6_600_000_000, Ordering::Relaxed),
            first_audio: FEED_SHARED.first_audio_pts.swap(i64::MIN, Ordering::Relaxed),
            seek_to: FEED_SHARED.seek_to_ns.swap(-1, Ordering::Relaxed),
            seeking: FEED_SHARED.seeking.swap(false, Ordering::Relaxed),
            paused: FEED_TX.paused.swap(false, Ordering::Relaxed),
        };

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (sink, mut eng) = new_neutral_engine();
        sink.set_clock_position_ns(6_600_000_000);
        eng.seek_base_pts = 6_600_000_000;
        eng.max_fed_video_pts = 42_000_000_000;
        eng.max_fed_audio_pts = 42_000_000_000;
        eng.audio_start_fp = Some(0);
        eng.prime_play = true;
        FEED_SHARED.begin_hls_recovery();
        FEED_SHARED.observe_hls_recovery(96_000, std::time::Duration::from_secs(2));

        let qa = plx_play_feed::aq::queue_ptr(&mut eng.aq_audio);
        let au = [0u8; 64];
        for i in 1..=400 {
            let pts = 42_000_000_000 + i * 20_000_000;
            assert_eq!(
                plx_play_feed::aq::aq_push(qa, au.as_ptr(), au.len() as std::os::raw::c_int, pts, 1, 2),
                0
            );
        }

        for _ in 0..8 {
            feed_both_lanes(&mt, &mut eng);
        }

        assert!(eng.prime_play, "hold stays armed below the 100.7 s runway");
        assert!(
            eng.max_fed_audio_pts <= 42_000_000_000 + AUDIO_SLACK_NS,
            "audio must stay capped within AUDIO_SLACK_NS past accepted video during a prime hold, got {}ns",
            eng.max_fed_audio_pts
        );
        assert!(
            plx_play_feed::aq::aq_bytes(qa) > 0 && eng.pending_audio.is_some(),
            "excess audio must wait in aq_audio rather than being dropped or flooding Starfish"
        );
    }

    #[test]
    fn rebuffer_hold_does_not_deadlock_when_audio_gap_exceeds_slack_past_full_video_sink() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            live_drawdown: u64,
            rebuffering: bool,
            video_tail: i64,
            audio_tail: i64,
            audio_expected: bool,
            pts_shift: i64,
            pres_fed: i64,
            first_audio: i64,
            seek_to: i64,
            seeking: bool,
            paused: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED.hls_prime_runway_ms.store(self.runway, Ordering::Relaxed);
                FEED_SHARED.hls_live_drawdown_us.store(self.live_drawdown, Ordering::Relaxed);
                FEED_SHARED.hls_rebuffering.store(self.rebuffering, Ordering::Relaxed);
                FEED_SHARED.hls_video_tail_ns.store(self.video_tail, Ordering::Relaxed);
                FEED_SHARED.hls_audio_tail_ns.store(self.audio_tail, Ordering::Relaxed);
                FEED_SHARED.hls_audio_expected.store(self.audio_expected, Ordering::Relaxed);
                FEED_SHARED.pts_shift.store(self.pts_shift, Ordering::Relaxed);
                FEED_SHARED.pres_fed.store(self.pres_fed, Ordering::Relaxed);
                FEED_SHARED.first_audio_pts.store(self.first_audio, Ordering::Relaxed);
                FEED_SHARED.seek_to_ns.store(self.seek_to, Ordering::Relaxed);
                FEED_SHARED.seeking.store(self.seeking, Ordering::Relaxed);
                FEED_TX.paused.store(self.paused, Ordering::Relaxed);
                FEED_SHARED.finish_hls_recovery();
                FEED_SHARED.reset_hls_clock_for_test();
            }
        }
        FEED_SHARED.reset_hls_clock_for_test();
        let _restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(2_700, Ordering::Relaxed),
            live_drawdown: FEED_SHARED.hls_live_drawdown_us.swap(2_000_000, Ordering::Relaxed),
            rebuffering: FEED_SHARED.hls_rebuffering.swap(true, Ordering::Relaxed),
            video_tail: FEED_SHARED.hls_video_tail_ns.swap(50_000_000_000, Ordering::Relaxed),
            audio_tail: FEED_SHARED.hls_audio_tail_ns.swap(50_000_000_000, Ordering::Relaxed),
            audio_expected: FEED_SHARED.hls_audio_expected.swap(true, Ordering::Relaxed),
            pts_shift: FEED_SHARED.pts_shift.swap(0, Ordering::Relaxed),
            pres_fed: FEED_SHARED.pres_fed.swap(41_000_000_000, Ordering::Relaxed),
            first_audio: FEED_SHARED.first_audio_pts.swap(i64::MIN, Ordering::Relaxed),
            seek_to: FEED_SHARED.seek_to_ns.swap(-1, Ordering::Relaxed),
            seeking: FEED_SHARED.seeking.swap(false, Ordering::Relaxed),
            paused: FEED_TX.paused.swap(false, Ordering::Relaxed),
        };

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (sink, mut eng) = new_neutral_engine();
        sink.set_clock_position_ns(41_000_000_000);
        // Video sink is full/stopped at 42 s (`accepted_vbuf = 1.0 s >= PRIME_NS`), audio was
        // starved at 41 s (`accepted_abuf = 0 < PRIME_AUDIO_NS`), and a live splice creates a 4 s
        // audio gap starting at 46 s (`> AUDIO_SLACK_NS = 2 s` past accepted video).
        eng.seek_base_pts = 41_000_000_000;
        eng.max_fed_video_pts = 42_000_000_000;
        eng.max_fed_audio_pts = 41_000_000_000;
        eng.audio_start_fp = Some(0);
        eng.prime_play = true;
        FEED_SHARED.begin_hls_recovery();
        FEED_SHARED.observe_hls_recovery(96_000, std::time::Duration::from_secs(6));

        let qa = plx_play_feed::aq::queue_ptr(&mut eng.aq_audio);
        let au = [0u8; 64];
        for i in 0..100 {
            let pts = 46_000_000_000 + i * 20_000_000;
            assert_eq!(
                plx_play_feed::aq::aq_push(qa, au.as_ptr(), au.len() as std::os::raw::c_int, pts, 1, 2),
                0
            );
        }

        feed_both_lanes(&mt, &mut eng);
        assert!(
            eng.max_fed_audio_pts >= eng.seek_base_pts + PRIME_AUDIO_NS,
            "audio must feed past the splice gap to satisfy PRIME_AUDIO_NS, got {}ns",
            eng.max_fed_audio_pts
        );
        assert!(
            eng.max_fed_audio_pts <= 46_000_000_000,
            "excess post-prime audio past AUDIO_SLACK_NS must stay held while video is capped, got {}ns",
            eng.max_fed_audio_pts
        );
        assert!(
            plx_play_feed::aq::aq_bytes(qa) > 0 && eng.pending_audio.is_some(),
            "excess audio past AUDIO_SLACK_NS remains queued during hold"
        );

        try_prime(&mt, &mut eng);
        assert!(!eng.prime_play, "rebuffer hold must release cleanly to Play without deadlocking");
    }

    fn assert_viewer_resume_primes(runway_ms: i64, playable_ns: i64) {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            video_tail: i64,
            audio_tail: i64,
            audio_expected: bool,
            pts_shift: i64,
            presented: i64,
            paused: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED
                    .hls_prime_runway_ms
                    .store(self.runway, Ordering::Relaxed);
                FEED_SHARED
                    .hls_video_tail_ns
                    .store(self.video_tail, Ordering::Relaxed);
                FEED_SHARED
                    .hls_audio_tail_ns
                    .store(self.audio_tail, Ordering::Relaxed);
                FEED_SHARED
                    .hls_audio_expected
                    .store(self.audio_expected, Ordering::Relaxed);
                FEED_SHARED.pts_shift.store(self.pts_shift, Ordering::Relaxed);
                FEED_SHARED.pres_fed.store(self.presented, Ordering::Relaxed);
                FEED_TX.commit_paused(self.paused);
                FEED_SHARED.reset_hls_clock_for_test();
            }
        }

        FEED_SHARED.reset_hls_clock_for_test();
        let base = 10_000_000_000;
        let _restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(runway_ms, Ordering::Relaxed),
            video_tail: FEED_SHARED
                .hls_video_tail_ns
                .swap(base + playable_ns, Ordering::Relaxed),
            audio_tail: FEED_SHARED
                .hls_audio_tail_ns
                .swap(base + playable_ns, Ordering::Relaxed),
            audio_expected: FEED_SHARED.hls_audio_expected.swap(true, Ordering::Relaxed),
            pts_shift: FEED_SHARED.pts_shift.swap(0, Ordering::Relaxed),
            presented: FEED_SHARED.pres_fed.swap(base, Ordering::Relaxed),
            paused: FEED_TX.paused.swap(true, Ordering::Relaxed),
        };
        let pause = FEED_SHARED.prepare_hls_user_pause().expect("reserve user Pause");
        let pause = match pause {
            plx_playback_contract::feed::HlsUserPause::Issue(token) => token,
            other => panic!("unexpected Pause reservation: {other:?}"),
        };
        assert_eq!(
            FEED_SHARED.complete_hls_user_pause(pause, true),
            plx_playback_contract::feed::HlsPauseCompletion::Accepted
        );
        assert_eq!(
            FEED_SHARED.prepare_hls_user_resume(true),
            Some(plx_playback_contract::feed::HlsUserResume::Prime)
        );

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (sink, mut eng) = new_neutral_engine();
        eng.prime_play = false;
        arm_live_clock_prime(&mut eng);
        assert_eq!(eng.seek_base_pts, base);
        push_segment_at(&mut eng, base);
        let before = sink.play_calls();
        try_prime(&mt, &mut eng);
        assert_eq!(
            sink.play_calls(),
            before,
            "Resume intent itself issued Play before feeding reopened",
        );

        FEED_TX.commit_paused(false);
        // Balanced decoder prime is still mandatory even when historical runway is ignored.
        eng.max_fed_video_pts = base + PRIME_NS;
        eng.max_fed_audio_pts = base;
        try_prime(&mt, &mut eng);
        assert_eq!(sink.play_calls(), before);
        for _ in 0..600 {
            tick(&mt, &mut eng);
        }

        let accepted_video = eng.max_fed_video_pts - base;
        let accepted_audio = eng.max_fed_audio_pts - base;
        assert!(accepted_video >= PRIME_NS && accepted_audio >= PRIME_AUDIO_NS);
        assert!(
            accepted_video < runway_ms * 1_000_000 && accepted_audio < runway_ms * 1_000_000,
            "the fixture must leave part of the measured runway in the application queues",
        );
        assert_eq!(sink.play_calls(), before + 1);
        assert!(
            !eng.prime_play,
            "viewer Resume stayed fenced after a balanced decoder prime",
        );
    }

    /// A `Play` request is an actuator command, not confirmation that the media clock moved. If
    /// Starfish refuses it, clearing the internal hold would publish smooth playback while the
    /// clock is still stopped and leave no path that retries the command.
    #[test]
    fn a_refused_play_keeps_the_internal_rebuffer_hold_armed() {
        let _serial = plx_base::testlock::serial();
        struct Restore {
            runway: i64,
            rebuffering: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED
                    .hls_prime_runway_ms
                    .store(self.runway, Ordering::Relaxed);
                FEED_SHARED
                    .hls_rebuffering
                    .store(self.rebuffering, Ordering::Relaxed);
                FEED_SHARED.finish_hls_recovery();
            }
        }

        let _restore = Restore {
            runway: FEED_SHARED.hls_prime_runway_ms.swap(500, Ordering::Relaxed),
            rebuffering: FEED_SHARED.hls_rebuffering.swap(true, Ordering::Relaxed),
        };
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);

        let mt = unsafe { plx_base::task::MainThread::assume() };
        let (sink, mut eng) = new_neutral_engine();
        sink.set_play_refusal(true);
        FEED_SHARED.begin_hls_recovery();
        FEED_SHARED.observe_hls_recovery(500_000, std::time::Duration::from_secs(2));
        push_one_segment(&mut eng);
        tick(&mt, &mut eng);

        assert!(
            eng.prime_play,
            "a refused Play must remain pending for the next pump tick"
        );
        assert!(
            FEED_SHARED.hls_rebuffering.load(Ordering::Relaxed),
            "the UI/runtime hold was cleared without a successful clock transition",
        );
    }
}

#[cfg(test)]
mod lifecycle_clock_tests {
    use super::*;

    #[test]
    fn stop_without_an_engine_cannot_poison_the_next_initial_hold() {
        let mut ps = crate::route::PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut pa = crate::player::adapter::PlayerAdapter::new_fed(unsafe {
            plx_base::task::MainThread::assume()
        });
        assert!(
            !pa.is_live(),
            "test requires an empty native-session slot"
        );
        FEED_SHARED.reset_hls_clock_for_test();

        stop_bufferfeed(&mut ps, &mut pa);

        assert!(
            FEED_SHARED.arm_initial_clock_hold(false, false),
            "a no-op stop left ClockState in Stopping"
        );
        FEED_SHARED.cancel_clock_session_start();
    }
}

/// **LG App Self Checklist #46 — replay after completion.** A `plxnative-playurl` stream that
/// reaches EOS is started AGAIN, and that second start does not travel the UI's asynchronous
/// request path: `app.rs` re-arms `auto_tried`, the fixture entry calls `start_playback`, and
/// `start_bufferfeed_tracked` asks the reducer for a start owner directly. So the phase a
/// completed stop leaves behind is the whole contract between the two halves.
/// Runs over the host sink for the same reason [`lifecycle_clock_tests`] does: `stop_bufferfeed`
/// reaches the video sink, and only the host stand-in (`ffi_host::HostSink`) keeps the state this
/// asserts; a `NoSink` answers every verb with nothing.
#[cfg(test)]
mod replay_after_stop_tests {
    use super::*;

    /// Device-observed 2026-09-02 (`pipe_replay_after_eos`): `stop_bufferfeed: torn down` was
    /// followed by `replay: starting the finished stream again (0 left)` and then
    /// `start_bufferfeed: route reducer refused a start owner` — one Load and one HTTP fetch
    /// where the case requires two. The stop parks the reducer in `Stopping`, which is the fence
    /// for the *duration* of the synchronous main-thread teardown; nothing moved it out once that
    /// teardown returned, and `begin_route_start` mints a transaction only from a phase which owns
    /// no live Engine to preserve.
    #[test]
    fn a_completed_stop_grants_the_next_start_a_route_owner() {
        let mut ps = crate::route::PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        let mut pa = crate::player::adapter::PlayerAdapter::new_fed(unsafe {
            plx_base::task::MainThread::assume()
        });
        crate::route::reset_player_control_for_test(&ps);
        assert!(
            !pa.is_live(),
            "test requires an empty native-session slot"
        );

        stop_bufferfeed(&mut ps, &mut pa);

        let start = crate::route::begin_route_start()
            .expect("a completed stop must grant the replay a start owner");
        assert!(
            crate::route::prepare_route_start(start),
            "the replay owns the transaction it was just granted"
        );
        let attempt = crate::route::claim_route_start_attempt(start)
            .expect("a granted transaction must mint one physical Load attempt");
        assert!(crate::route::settle_route_start(&mut ps, 
            attempt,
            crate::route::RouteStartResult::Started
        ));

        crate::route::reset_player_control_for_test(&ps);
    }
}

/// Test-only: an Engine parked at `SinkPhase::Presenting` on a neutral [`HostPacketSink`], for
/// the pump-level rigs that live outside this module (`pump::flight_tests`).
#[cfg(test)]
pub(super) fn streaming_neutral_engine_for_test(
    native_epoch: u32,
    sink: std::sync::Arc<plx_play_feed::host_sink::HostPacketSink>,
) -> Engine {
    prime_livelock_tests::neutral_engine_after_reload(sink, native_epoch)
}

#[cfg(test)]
mod audio_lead_in_tests {
    use super::{audio_lead_in, AUDIO_LEAD_IN_NS};

    #[test]
    fn the_opening_au_and_the_window_after_it_are_lead_in_and_nothing_else_is() {
        let start = 11_008_000_000;
        assert!(audio_lead_in(start, true, None), "the marked first AU opens the timeline");
        assert!(!audio_lead_in(start, false, None), "an unmarked AU with no start is not");
        assert!(audio_lead_in(start + AUDIO_LEAD_IN_NS - 1, false, Some(start)));
        assert!(!audio_lead_in(start + AUDIO_LEAD_IN_NS, false, Some(start)), "the window ends");
        assert!(!audio_lead_in(start - 1, false, Some(start)), "nothing before the start");
    }
}

/// **A film whose audio starts 11 s after its video must still start.** The device log of the
/// failing WEB-DL (E-AC-3 with an MKV `Delay` of 11.008 s): `SMP Play`, `feed v#1..v#4`, the
/// demuxer's `first audio at 11008ms`, then no `feed a#` line at all and `timeline playing t=0s`
/// for good. Starfish's clock waits for audio, so `pres_fed` stays 0 and the video lane stops
/// [`MAX_FEED_AHEAD_NS`] in; the audio lane dropped every AU as stale because each was more than
/// [`AUDIO_STALE_AHEAD_NS`] past that video. These tests drive the real lanes through
/// [`feed_both_lanes`] against the host feed seam, in the state a progressive start leaves:
/// Play already issued, nothing presented (`pres_fed` 0, not [`PRES_NONE`]).
#[cfg(test)]
mod late_audio_start_tests {
    use super::*;

    const V_STEP_NS: i64 = 41_708_333; // 23.976 fps
    const A_STEP_NS: i64 = 32_000_000; // E-AC-3: 1536 samples at 48 kHz
    const AUDIO_DELAY_NS: i64 = 11_008_000_000;

    /// Process-wide state these tests set, restored on the way out, panic or not.
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            FEED_SHARED.first_audio_pts.store(i64::MIN, Ordering::Relaxed);
            FEED_SHARED.pres_fed.store(0, Ordering::Relaxed);
        }
    }

    /// An engine past `SMP Play` at offset 0 holding the film's first 12 s: video from 0, audio
    /// from [`AUDIO_DELAY_NS`]. `first_audio` is what the demuxer published as its first audio.
    fn started_with_late_audio(first_audio: i64) -> Engine {
        let (_sink, mut eng) = super::prime_livelock_tests::new_neutral_engine();
        eng.prime_play = false;
        let au = [0u8; 64];
        let qv = &mut **eng.aq_video.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        for i in 0..(12_000_000_000 / V_STEP_NS) {
            plx_play_feed::aq::aq_push(qv, au.as_ptr(), au.len() as c_int, i * V_STEP_NS, c_int::from(i == 0), 1);
        }
        let qa = &mut **eng.aq_audio.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        for i in 0..200 {
            plx_play_feed::aq::aq_push(qa, au.as_ptr(), au.len() as c_int, AUDIO_DELAY_NS + i * A_STEP_NS, 1, 2);
        }
        FEED_SHARED.first_audio_pts.store(first_audio, Ordering::Relaxed);
        eng
    }

    fn run_ticks(eng: &mut Engine) {
        let mt = unsafe { plx_base::task::MainThread::assume() };
        for _ in 0..8 {
            feed_both_lanes(&mt, eng);
        }
    }

    fn arm() -> Restore {
        FEED_SHARED.pres_fed.store(0, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);
        Restore
    }

    #[test]
    fn a_track_whose_audio_starts_late_reaches_the_sink() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        let mut eng = started_with_late_audio(AUDIO_DELAY_NS);
        run_ticks(&mut eng);

        // Precondition: the video lane fed and then stopped at the throttle, as on the device.
        assert!(
            eng.max_fed_video_pts > 0 && eng.max_fed_video_pts < AUDIO_DELAY_NS - AUDIO_STALE_AHEAD_NS,
            "PRECONDITION FAILED, not the defect: video fed to {}ns — the host sink is not armed \
             or the throttle did not hold the video lane short of the audio",
            eng.max_fed_video_pts
        );
        assert_eq!(eng.audio_start_fp, Some(AUDIO_DELAY_NS), "the first audio AU was fed");
        assert!(
            eng.max_fed_audio_pts >= AUDIO_DELAY_NS + AUDIO_LEAD_IN_NS - A_STEP_NS,
            "the lead-in was fed ahead of the clock (audio to {}ns)",
            eng.max_fed_audio_pts
        );
        // Past the lead-in the throttle holds the audio — held, not dropped as stale.
        let next = eng.pending_audio.as_ref().map(|n| unsafe { plx_play_feed::aq::au_fields(n.0) }.2);
        assert_eq!(next, Some(eng.max_fed_audio_pts + A_STEP_NS), "the next AU waits for the clock");
    }

    #[test]
    fn audio_far_ahead_that_does_not_open_the_timeline_is_still_dropped_as_stale() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        // The demuxer has not marked these AUs: stale pre-seek audio looks exactly like this.
        let mut eng = started_with_late_audio(i64::MIN);
        run_ticks(&mut eng);

        assert!(eng.max_fed_video_pts > 0, "PRECONDITION FAILED: the host sink fed no video");
        assert_eq!(eng.max_fed_audio_pts, 0, "stale audio must not reach the sink");
        assert_eq!(eng.audio_start_fp, None);
        assert!(eng.audio_stale_dropped > 0, "the drops are counted, for the log line that reports them");
    }

    #[test]
    fn late_audio_hls_start_primes_real_audio_and_keeps_feeding_after_play() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        const FIRST_AUDIO_NS: i64 = 4_928_000_000;
        const CH2000_A_STEP_NS: i64 = 21_000_000;

        let (_sink, mut eng) = super::prime_livelock_tests::new_neutral_engine();
        eng.seek_base_pts = 0;
        eng.max_fed_video_pts = 5_132_000_000;
        eng.prime_play = true;
        FEED_SHARED.first_audio_pts.store(FIRST_AUDIO_NS, Ordering::Relaxed);

        let qa = &mut **eng.aq_audio.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        let au = [0u8; 64];
        let mt = unsafe { plx_base::task::MainThread::assume() };

        // First two late audio AUs (42 ms of audio) must NOT satisfy PRIME_AUDIO_NS (300 ms).
        for i in 0..2 {
            let pts = FIRST_AUDIO_NS + i * CH2000_A_STEP_NS;
            assert_eq!(plx_play_feed::aq::aq_push(qa, au.as_ptr(), au.len() as c_int, pts, 1, 2), 0);
        }
        feed_both_lanes(&mt, &mut eng);
        assert!(
            eng.prime_play,
            "Play must NOT fire after only 2 late audio AUs (42 ms); max_fed_audio_pts={}ns",
            eng.max_fed_audio_pts
        );

        // Once >= PRIME_AUDIO_NS of real audio arrives past first_audio_pts, Play fires.
        for i in 2..100 {
            let pts = FIRST_AUDIO_NS + i * CH2000_A_STEP_NS;
            assert_eq!(plx_play_feed::aq::aq_push(qa, au.as_ptr(), au.len() as c_int, pts, 1, 2), 0);
        }
        feed_both_lanes(&mt, &mut eng);
        assert!(
            !eng.prime_play,
            "Play must fire once >= PRIME_AUDIO_NS of real audio past audio_start_fp is accepted"
        );
        assert!(
            eng.max_fed_audio_pts >= FIRST_AUDIO_NS + PRIME_AUDIO_NS,
            "at least PRIME_AUDIO_NS past audio_start_fp accepted at Play, got {}ns",
            eng.max_fed_audio_pts
        );

        // With pres_fed = 0 while Starfish awaits audio lead-in, post-Play ticks must still feed
        // the AUDIO_LEAD_IN_NS lead-in rather than stalling at 4.949 s.
        for _ in 0..4 {
            feed_both_lanes(&mt, &mut eng);
        }
        assert!(
            eng.max_fed_audio_pts >= FIRST_AUDIO_NS + 1_500_000_000,
            "lead-in must keep feeding after Play with pres_fed=0, got {}ns",
            eng.max_fed_audio_pts
        );
    }
}

/// **Audio that the demuxer interleaved AHEAD of a backpressured video sink is fed, not dropped.**
/// The device log of the failing remux (4K HEVC, E-AC-3 1024 kbps, a subtitle pick turned it into a
/// PMS `start.mkv`): `feed a#400 fed=12.85s`, then `feed a#600 fed=94.7s` while the server's own
/// stream has `#600` at 19.3 s. While Starfish answered BufferFull to video, the demuxer had read a
/// full video queue (4 to 6.6 s of content) ahead of what the sink accepted, and the audio read with
/// it sat that far ahead of `max_fed_video_pts`; the stale-ahead guard, written for pre-seek audio,
/// dropped every AU past 5 s of it, silently. The host sink never answers BufferFull, so the state
/// a full sink leaves is built directly: the video lane parked at [`FED_VIDEO_NS`], the AUs the
/// demuxer read past it queued for audio.
#[cfg(test)]
mod audio_under_video_backpressure_tests {
    use super::*;

    const A_STEP_NS: i64 = 32_000_000; // E-AC-3: 1536 samples at 48 kHz
    /// The video the sink accepted before it began to answer BufferFull.
    const FED_VIDEO_NS: i64 = 20_000_000_000;
    /// The first queued audio AU: the demuxer read past the sink's video, so it is further ahead
    /// than [`AUDIO_STALE_AHEAD_NS`].
    const FIRST_QUEUED_NS: i64 = FED_VIDEO_NS + 5_500_000_000;
    const QUEUED: i64 = 15;

    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            FEED_SHARED.pres_fed.store(0, Ordering::Relaxed);
            FEED_SHARED.first_audio_pts.store(i64::MIN, Ordering::Relaxed);
        }
    }

    fn arm() -> Restore {
        FEED_SHARED.pres_fed.store(PRES_NONE, Ordering::Relaxed);
        FEED_SHARED.seek_to_ns.store(-1, Ordering::Relaxed);
        FEED_SHARED.first_audio_pts.store(i64::MIN, Ordering::Relaxed);
        Restore
    }

    /// A playing engine whose audio has been flowing for a while (its timeline opened at 1 s and
    /// audio was fed to the AU before the first queued one), whose video lane is parked at
    /// [`FED_VIDEO_NS`], and whose audio queue holds [`QUEUED`] AUs the demuxer read past it.
    fn parked_video_engine() -> (std::sync::Arc<plx_play_feed::host_sink::HostPacketSink>, Engine) {
        let queued: Vec<i64> = (0..QUEUED).map(|i| FIRST_QUEUED_NS + i * A_STEP_NS).collect();
        parked_video_engine_with(&queued)
    }

    /// [`parked_video_engine`] with the audio AUs at `audio_pts` queued instead.
    fn parked_video_engine_with(
        audio_pts: &[i64],
    ) -> (std::sync::Arc<plx_play_feed::host_sink::HostPacketSink>, Engine) {
        let (sink, mut eng) = super::prime_livelock_tests::new_neutral_engine();
        sink.set_stream_backpressure(plx_playback_contract::packet_sink::StreamKind::Video, true);
        eng.prime_play = false;
        eng.max_fed_video_pts = FED_VIDEO_NS;
        eng.audio_start_fp = Some(1_000_000_000);
        eng.max_fed_audio_pts = FIRST_QUEUED_NS - A_STEP_NS;
        let au = [0u8; 64];
        let qa = &mut **eng.aq_audio.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        for pts in audio_pts {
            plx_play_feed::aq::aq_push(qa, au.as_ptr(), au.len() as c_int, *pts, 1, 2);
        }
        (sink, eng)
    }

    fn tick(eng: &mut Engine) {
        let mt = unsafe { plx_base::task::MainThread::assume() };
        feed_both_lanes(&mt, eng);
    }

    #[test]
    fn audio_read_past_a_parked_video_lane_reaches_the_sink_while_the_clock_primes() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        let (sink, mut eng) = parked_video_engine();
        eng.prime_play = true; // a prime hold feeds audio ahead of the clock, as the late-start track's lead-in does
        tick(&mut eng);

        assert_eq!(sink.audio_feed_count(), QUEUED as usize, "every queued AU was fed, none dropped as stale");
        assert_eq!(eng.max_fed_audio_pts, FIRST_QUEUED_NS + (QUEUED - 1) * A_STEP_NS);
        assert!(eng.pending_audio.is_none(), "nothing is left held either");
        assert_eq!(eng.audio_stale_dropped, 0, "and the drop counter, which the device log reports, saw none");
    }

    /// The case the guard exists for still holds: after a seek, the AUs the demuxer pushed before it
    /// took the seek head the audio queue, far ahead of the freshly-anchored video, and are dropped
    /// (counted, for the log line). The first real AU opens the audio; what the demuxer reads past
    /// the video from then on is fed.
    #[test]
    fn a_seeks_stale_audio_is_dropped_and_the_audio_after_it_is_not() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        let stale = [FED_VIDEO_NS + 14_000_000_000, FED_VIDEO_NS + 14_032_000_000, FED_VIDEO_NS + 14_064_000_000];
        let real = [FED_VIDEO_NS + 500_000_000, FED_VIDEO_NS + 532_000_000, FIRST_QUEUED_NS];
        let queued: Vec<i64> = stale.iter().chain(real.iter()).copied().collect();
        let (sink, mut eng) = parked_video_engine_with(&queued);
        eng.prime_play = true;
        // The state `apply_inplace_seek_post` leaves: no audio since the seek.
        eng.audio_start_fp = None;
        eng.max_fed_audio_pts = 0;
        tick(&mut eng);

        assert_eq!(eng.audio_stale_dropped, 3, "the three pre-seek AUs were dropped and counted");
        assert_eq!(sink.audio_feed_count(), real.len(), "all three real AUs were fed, the last one 5.5 s past the video");
        assert_eq!(eng.max_fed_audio_pts, FIRST_QUEUED_NS);
    }

    #[test]
    fn audio_read_past_a_parked_video_lane_waits_for_the_clock_instead_of_being_dropped() {
        let _serial = plx_base::testlock::serial();
        let _restore = arm();
        let (sink, mut eng) = parked_video_engine();
        // The decoder presents what the sink took: the clock sits just behind the fed video.
        FEED_SHARED.pres_fed.store(FED_VIDEO_NS - 200_000_000, Ordering::Relaxed);
        sink.set_clock_position_ns(FED_VIDEO_NS - 200_000_000);
        tick(&mut eng);

        let held = eng.pending_audio.as_ref().map(|n| unsafe { plx_play_feed::aq::au_fields(n.0) }.2);
        assert_eq!(held, Some(FIRST_QUEUED_NS), "the first AU is held by the feed-ahead throttle, not dropped");
        let qa = &mut **eng.aq_audio.as_mut().unwrap() as *mut plx_play_feed::aq::AuQueue;
        assert_eq!(plx_play_feed::aq::aq_bytes(qa), 64 * (QUEUED - 1) as std::os::raw::c_long, "the rest stay queued behind it");
        assert_eq!(sink.audio_feed_count(), 0, "and nothing ran ahead of the clock");
    }
}

/// **Issue #568: on webOS 5+ (exported window) every direct-play seek was a full fresh Starfish
/// `Load` (black screen, the DV/HDR badge re-popping).** `scrub: tap commit 905s` was followed by
/// `reload_at: fresh Load at 905s`, because the Kodi in-place path reaches LG-private objects and
/// was switched off there. The seek now goes through LG's public `StarfishMediaAPIs::Seek`.
///
/// These drive the real mode selection, the pump's reload-or-in-place decision and the real
/// [`feed_stream`] re-anchor against the host sink with the clock sink armed, which reports
/// exported-window mode exactly as a webOS 5+ set does.
/// #1088): the set renders a PCM Load through a mixer channel that lacks the lip sync its own
/// decoder gets (400 ms, less the active output's own delay: [`400_000_000`]). The correction
/// is the audio lane's sink pts and nothing else.
#[cfg(test)]
mod pcm_sink_lead_pure_tests {
    use super::*;

    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            FEED_SHARED.applied_rate_permille.store(crate::player::RATE_NORMAL, Ordering::Relaxed);
        }
    }

    #[test]
    fn no_lead_is_the_pipeline_timeline_and_a_lead_is_real_time_after_the_speed_division() {
        let _serial = plx_base::testlock::serial();
        let _restore = Restore;
        FEED_SHARED.applied_rate_permille.store(crate::player::RATE_NORMAL, Ordering::Relaxed);
        assert_eq!(audio_sink_pts(7_000_000_000, 0), plx_play_feed::shared::to_sink_ns(7_000_000_000));
        assert_eq!(audio_sink_pts(7_000_000_000, 400_000_000), 7_000_000_000 + 400_000_000);

        FEED_SHARED.applied_rate_permille.store(1500, Ordering::Relaxed);
        assert_eq!(audio_sink_pts(3_000_000_000, 0), plx_play_feed::shared::to_sink_ns(3_000_000_000));
        assert_eq!(
            audio_sink_pts(3_000_000_000, 400_000_000),
            2_000_000_000 + 400_000_000,
            "film time is divided by the speed, the set's 400 ms is not"
        );
        FEED_SHARED.applied_rate_permille.store(500, Ordering::Relaxed);
        assert_eq!(audio_sink_pts(3_000_000_000, 400_000_000), 6_000_000_000 + 400_000_000);
    }

    #[test]
    fn a_sink_pts_never_goes_below_zero_or_overflows() {
        let _serial = plx_base::testlock::serial();
        let _restore = Restore;
        FEED_SHARED.applied_rate_permille.store(crate::player::RATE_NORMAL, Ordering::Relaxed);
        assert_eq!(audio_sink_pts(0, 0), 0);
        assert_eq!(audio_sink_pts(-500_000_000, 400_000_000), 0, "a unit before the origin is not sent negative");
        assert_eq!(audio_sink_pts(100_000_000, -400_000_000), 0, "a negative dev override clamps too");
        assert_eq!(audio_sink_pts(i64::MAX - 1, 400_000_000), i64::MAX);
    }

}

/// ever qualified a Feed recipe for it, while `start_bufferfeed_inner` refuses a Start without one
/// ("no qualified feed offer for this resolved route"). These tests drive the production start the
/// way the dev arm does (`route::clear_url`, then the start) and read what it answered. Every other
/// start test in this file qualifies its recipe BY HAND (`qualify_resolved_feed_offer`) before it
/// starts, which is why none of them could see the hole.
#[cfg(test)]
mod explicit_source_start_tests {
    use super::*;
    use crate::route::backend_policy::OfferId;

    /// The pipeline tier's own playurl content (`tests/run.py`), verbatim but for the host.
    const PLAYURL: &str = r#"{"vcodec":"h264","acodec":"aac","fps":24.0,"url":"http://127.0.0.1:1/__abr/ladder/master.m3u8"}"#;

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            FEED_SHARED.test_force_native_idle();
            crate::player::reset_session_for_test();
            crate::route::reset_player_control_for_test(crate::route::idle_session_for_test());
        }
    }

    /// One dev start of the armed `playurl`, as `dev::scenarios::autoplay_arm` makes it.
    fn start_playurl(ps: &mut crate::route::PlaybackSession,
        pa: &mut crate::player::adapter::PlayerAdapter) -> BufferfeedStartOutcome {
        crate::route::clear_url(ps);
        start_bufferfeed_tracked(ps, pa)
    }

    fn stop(ps: &mut crate::route::PlaybackSession, pa: &mut crate::player::adapter::PlayerAdapter) {
        stop_bufferfeed(ps, pa);
        crate::player::route_start::finish_release_for_test(pa);
    }

    /// Run `body` over a fresh neutral session and adapter with the `playurl` trigger armed.
    fn with_playurl_armed(body: impl FnOnce(&mut crate::route::PlaybackSession,
        &mut crate::player::adapter::PlayerAdapter)) {
        let mut ps = crate::route::PlaybackSession::IDLE;
        let _serial = plx_base::testlock::serial();
        crate::player::reset_session_for_test();
        crate::route::reset_player_control_for_test(&ps);
        let _cleanup = Cleanup;
        let mut pa = crate::player::adapter::PlayerAdapter::new_probed(unsafe { plx_base::task::MainThread::assume() });
        plx_base::devtrig::with_private_triggers(|| {
            plx_base::devtrig::write_test_file("playurl", PLAYURL);
            body(&mut ps, &mut pa);
        });
    }

    /// clears the route's URL and starts, and the start was refused before the trigger was read.
    #[test]
    fn a_playurl_start_no_route_plan_resolved_still_launches() {
        with_playurl_armed(|ps, pa| {
            let started = start_playurl(ps, pa);
            assert!(matches!(started, BufferfeedStartOutcome::Launched(_)),
                "the playurl fixture's start was refused ({started:?})");
            assert!(pa.is_live(), "a launched start builds the Engine");
            assert_eq!(ps.planned_feed_offer(), Some(OfferId::FEED_ORIGINAL),
                "an explicit source hands its bytes over as they are: the original recipe");
            stop(ps, pa);
        });
    }

    /// **`is_live` is the adapter's bound attempt, so a start that returns before it binds must
    /// leave no Engine installed.** `start_bufferfeed_prepared` returns early on any `Rejected` or
    /// `CommandRefused` for its attempt. A `Rejected` Start never reaches the driver; a refused
    /// dispatch (the Feed driver's `dispatch`: no staged open, a busy slot, a failed launch) returns
    /// before `launch_native_open` installs, which is its last step; and one `send_at(Start)`
    /// dispatches no follow-on command (the startup plan waits at `Ready` for the Load's own
    /// observation), so no refusal of a later command can reach that exit with an Engine standing.
    /// This drives the refused dispatch through the adapter, as the start does, with nothing
    /// staged for it.
    #[test]
    fn a_start_the_driver_refuses_leaves_no_engine_installed() {
        with_playurl_armed(|ps, pa| {
            let attempt = crate::route::RouteStartAttempt::fixture().contract_id();
            let source = pa.next_source_key();
            let at = pa.backend_tick();
            let result = pa.backend_send_at(ps, plx_playback_contract::Intent::Start {
                backend: plx_playback_contract::BackendKind::Feed,
                attempt,
                source,
                requirements: plx_playback_contract::Requirements {
                    source: plx_playback_contract::SourceKind::PacketFeed,
                    video: plx_playback_contract::Fidelity::Exact,
                    audio: plx_playback_contract::Fidelity::Exact,
                    audio_track: plx_playback_contract::TrackChoice::Unspecified,
                    subtitle_track: plx_playback_contract::TrackChoice::Unspecified,
                },
                initial: plx_playback_contract::InitialPlayback { position: None, paused: false },
            }, crate::player::attempt_metrics::Origin::Fresh, at);
            assert!(result.playback.iter().any(|fx| matches!(fx,
                plx_playback_contract::Fx::Rejected { attempt: id, .. }
                | plx_playback_contract::Fx::CommandRefused { attempt: id, .. } if *id == attempt)),
                "PRECONDITION FAILED: the Start must be refused: {:?}", result.playback);
            assert!(result.controls.is_empty(), "a refused Start dispatches nothing after it");
            assert!(pa.engine().is_none(), "a refused Start installs no Engine");
            assert!(!pa.is_live(), "and binds no attempt");
        });
    }

    /// LG App Self Checklist #46: the finished stream starts again (`maybe_replay_after_eos`: the
    /// arm re-fires and clears the URL). The first play spent the catalog's original recipe; the
    /// second is a new request and begins its own.
    #[test]
    fn a_playurl_replay_after_the_first_play_launches_again() {
        with_playurl_armed(|ps, pa| {
            let first = start_playurl(ps, pa);
            assert!(matches!(first, BufferfeedStartOutcome::Launched(_)), "first start {first:?}");
            stop(ps, pa);
            let second = start_playurl(ps, pa);
            assert!(matches!(second, BufferfeedStartOutcome::Launched(_)),
                "the replay was refused ({second:?}): the first play's spent catalog outlived it");
            stop(ps, pa);
        });
    }

    /// A seek that escalates (or any reload) comes back through the same door with the route's URL
    /// already installed: it reopens the recipe the start admitted, and must not qualify a new
    /// candidate (that would clear the admission it reopens from).
    #[test]
    fn a_reload_of_a_playurl_source_reopens_the_admitted_recipe() {
        with_playurl_armed(|ps, pa| {
            let first = start_playurl(ps, pa);
            assert!(matches!(first, BufferfeedStartOutcome::Launched(_)), "first start {first:?}");
            assert!(ps.backend_planned_feed_allowed(), "the admitted recipe stays reopenable");
            let epoch = pa.engine().map(|eng| eng.native_epoch);
            assert_eq!(reload_at(ps, pa, 5_000_000_000), ReloadOutcome::Started);
            assert_eq!(ps.planned_feed_offer(), Some(OfferId::FEED_ORIGINAL));
            let reloaded = pa.engine().map(|eng| eng.native_epoch);
            assert!(reloaded.is_some() && reloaded != epoch, "the reload built a new Engine ({epoch:?} -> {reloaded:?})");
            stop(ps, pa);
        });
    }
}

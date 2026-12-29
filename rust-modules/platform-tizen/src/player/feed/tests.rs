//! Unit and `PacketSink` conformance tests for [`EsPlusSink`] and [`EsPlusMachine`].

use super::machine::{EsPlusMachine, FeedUnavailableReason};
use super::run::{EsPlusSink, MAX_QUEUED_AUS};
use crate::espp::{
    self, ApiLoadError, ApiReady, AudioStreamInfo, DisplayBindResult, EsHandle, EsPacket, EsPlusOps,
    VideoStreamInfo,
};
use plx_base::task::MainThread;
use plx_playback_contract::feed::PcmFormat;
use plx_playback_contract::packet_sink::{
    AccessUnit, AuSide, BitstreamFormat, ClockSample, ConfigureTiming, KeyKind, OpenAnswer,
    PacketSink, PictureSignal, Rect, ReleaseOutcome, ReleaseTail, ReleaseTicket, RouteAudioKind,
    SeekAnswer, SessionOpen, SinkEpoch, SinkErrorClass, SinkEvent, SinkPhase, Size, StreamKind,
    Submit, Timestamp, Verb,
};
use plx_playback_contract::packet_sink_fake::{
    run_packet_sink_conformance, sample_session_open, sample_stream_config, PacketSinkProbe,
};
use plx_playback_contract::video::{ContainerHdr, Mastering};
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::Poll;
use std::time::Duration;

fn mt() -> MainThread {
    // SAFETY: host unit test thread stands in for the main loop thread.
    unsafe { MainThread::assume() }
}

fn sample_video_au(pts: Timestamp, _format: BitstreamFormat) -> AccessUnit<'static> {
    static ANNEXB_AU: [u8; 8] = [0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00];
    AccessUnit {
        stream: StreamKind::Video,
        data: &ANNEXB_AU,
        pts,
        duration: Some(Duration::from_millis(41)),
        key: KeyKind::Key,
        side: AuSide::None,
    }
}

#[derive(Clone, Debug)]
struct RecordedPacket {
    stream_type: c_int,
    pts_ms: u64,
    has_color: bool,
}

#[derive(Default)]
struct FakeScript {
    load_error: Option<ApiLoadError>,
    has_first_frame: bool,
    open_rc: c_int,
    bind_display_timeout: bool,
    destroy_rc: c_int,
    hold_destroy: bool,
    hold_boot_ffmpeg: bool,
    hold_boot_ffmpeg_entered: bool,
    hold_submit: bool,
    hold_submit_entered: bool,
    submit_full_count: usize,
    video_always_full: bool,
    submit_not_prepared_count: usize,
    eos_not_prepared_count: usize,
    eos_full_count: usize,
    eos_calls: usize,
    submit_calls: usize,
    playing_time_ms: u64,
    auto_advance_ms: u64,
    playing_time_reads: usize,
    bind_display_calls: usize,
    video_codec_data_lens: Vec<u32>,
    video_fps: Vec<(u32, u32)>,
    audio_codec_data_lens: Vec<u32>,
    audio_bitrates: Vec<u32>,
    audio_infos: Vec<(c_int, u32, u32)>,
    set_audio_rc: c_int,
    prepare_async_calls: usize,
    seek_targets: Vec<u64>,
    ops_log: Vec<String>,
}

struct FakeEsPlusOps {
    script: Mutex<FakeScript>,
    cond: Condvar,
    next_handle: AtomicUsize,
    load_calls: AtomicUsize,
    create_calls: AtomicUsize,
    destroy_calls: AtomicUsize,
    submit_full_hint: AtomicBool,
    ffmpeg_boot_ok: AtomicBool,
    ffmpeg_boot_calls: AtomicUsize,
    matroska_color_verified: AtomicBool,
    user_ptrs: Mutex<Vec<(usize, usize)>>, // (handle, user_ptr)
    submitted: Mutex<Vec<RecordedPacket>>,
}

impl FakeEsPlusOps {
    fn new() -> Self {
        Self {
            script: Mutex::new(FakeScript::default()),
            cond: Condvar::new(),
            next_handle: AtomicUsize::new(100),
            load_calls: AtomicUsize::new(0),
            create_calls: AtomicUsize::new(0),
            destroy_calls: AtomicUsize::new(0),
            submit_full_hint: AtomicBool::new(false),
            ffmpeg_boot_ok: AtomicBool::new(true),
            ffmpeg_boot_calls: AtomicUsize::new(0),
            matroska_color_verified: AtomicBool::new(true),
            user_ptrs: Mutex::new(Vec::new()),
            submitted: Mutex::new(Vec::new()),
        }
    }

    fn current_user_ptr(&self) -> Option<usize> {
        self.user_ptrs.lock().unwrap().last().map(|&(_, u)| u)
    }

    fn submitted_packets(&self) -> Vec<RecordedPacket> {
        self.submitted.lock().unwrap().clone()
    }

    fn set_hold_destroy(&self, hold: bool) {
        self.script.lock().unwrap().hold_destroy = hold;
        self.cond.notify_all();
    }

    fn set_hold_boot_ffmpeg(&self, hold: bool) {
        let mut s = self.script.lock().unwrap();
        s.hold_boot_ffmpeg = hold;
        if !hold {
            s.hold_boot_ffmpeg_entered = false;
        }
        self.cond.notify_all();
    }

    fn wait_boot_ffmpeg_held(&self) {
        let mut s = self.script.lock().unwrap();
        while !s.hold_boot_ffmpeg_entered {
            s = self.cond.wait(s).unwrap();
        }
    }

    fn set_hold_submit(&self, hold: bool) {
        let mut s = self.script.lock().unwrap();
        s.hold_submit = hold;
        if !hold {
            s.hold_submit_entered = false;
        }
        self.cond.notify_all();
    }

    fn wait_submit_held(&self) {
        let mut s = self.script.lock().unwrap();
        while !s.hold_submit_entered {
            s = self.cond.wait(s).unwrap();
        }
    }

    fn set_submit_full_count(&self, count: usize) {
        self.script.lock().unwrap().submit_full_count = count;
    }

    fn set_destroy_rc(&self, rc: c_int) {
        self.script.lock().unwrap().destroy_rc = rc;
    }

    fn set_playing_time_ms(&self, ms: u64) {
        self.script.lock().unwrap().playing_time_ms = ms;
    }
}

impl EsPlusOps for FakeEsPlusOps {
    fn load_api(&self) -> Result<ApiReady, ApiLoadError> {
        self.load_calls.fetch_add(1, Ordering::AcqRel);
        let script = self.script.lock().unwrap();
        if let Some(err) = script.load_error.clone() {
            return Err(err);
        }
        Ok(ApiReady {
            api_detail: "the player API bound from fake".to_owned(),
            layout_detail: "es_packet 64 / 64 (fake)".to_owned(),
            first_frame: script.has_first_frame,
            matroska_color: self.matroska_color_verified.load(Ordering::Acquire),
        })
    }

    fn create(&self) -> EsHandle {
        self.create_calls.fetch_add(1, Ordering::AcqRel);
        EsHandle(self.next_handle.fetch_add(1, Ordering::AcqRel))
    }

    fn register_callbacks(
        &self,
        h: EsHandle,
        user: usize,
        _first_frame: bool,
    ) -> Result<(), (&'static str, c_int)> {
        self.user_ptrs.lock().unwrap().push((h.0, user));
        Ok(())
    }

    fn open(&self, _h: EsHandle) -> c_int {
        self.script.lock().unwrap().open_rc
    }

    fn bind_display(&self, _h: EsHandle, _area: [c_int; 4], _wait: Duration) -> DisplayBindResult {
        let mut s = self.script.lock().unwrap();
        s.bind_display_calls += 1;
        if s.bind_display_timeout {
            DisplayBindResult::TimedOut
        } else {
            DisplayBindResult::Bound { rc: 0, mode: 0 }
        }
    }

    fn set_video_stream_info(&self, _h: EsHandle, info: &mut VideoStreamInfo) -> c_int {
        let mut s = self.script.lock().unwrap();
        s.video_codec_data_lens.push(info.codec_data_length);
        s.video_fps.push((info.framerate_num, info.framerate_den));
        0
    }

    fn set_audio_stream_info(&self, _h: EsHandle, info: &mut AudioStreamInfo) -> c_int {
        let mut s = self.script.lock().unwrap();
        s.audio_codec_data_lens.push(info.codec_data_length);
        s.audio_bitrates.push(info.bitrate);
        s.audio_infos.push((info.mime_type, info.channels, info.sample_rate));
        s.set_audio_rc
    }

    fn prepare_async(&self, _h: EsHandle) -> c_int {
        self.script.lock().unwrap().prepare_async_calls += 1;
        0
    }

    fn submit_packet(&self, _h: EsHandle, pkt: &mut EsPacket) -> c_int {
        let mut s = self.script.lock().unwrap();
        while s.hold_submit {
            s.hold_submit_entered = true;
            self.cond.notify_all();
            s = self.cond.wait(s).unwrap();
        }
        s.submit_calls += 1;
        if s.submit_not_prepared_count > 0 {
            s.submit_not_prepared_count -= 1;
            return espp::SUBMIT_NOT_PREPARED;
        }
        if s.video_always_full && pkt.stream_type == espp::STREAM_VIDEO {
            return espp::SUBMIT_FULL;
        }
        if s.submit_full_count > 0 {
            s.submit_full_count -= 1;
            return espp::SUBMIT_FULL;
        }
        s.ops_log.push(format!("pkt:{}:{}", pkt.stream_type, pkt.pts));
        drop(s);
        self.submitted.lock().unwrap().push(RecordedPacket {
            stream_type: pkt.stream_type,
            pts_ms: pkt.pts,
            has_color: !pkt.matroska_color_info.is_null(),
        });
        espp::SUBMIT_SUCCESS
    }

    fn submit_eos_packet(&self, _h: EsHandle, stream_type: c_int) -> c_int {
        let mut s = self.script.lock().unwrap();
        s.eos_calls += 1;
        if s.eos_not_prepared_count > 0 {
            s.eos_not_prepared_count -= 1;
            return espp::SUBMIT_NOT_PREPARED;
        }
        if s.eos_full_count > 0 {
            s.eos_full_count -= 1;
            return espp::SUBMIT_FULL;
        }
        s.ops_log.push(format!("eos:{stream_type}"));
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
        let mut s = self.script.lock().unwrap();
        s.seek_targets.push(ms);
        s.ops_log.push(format!("seek:{ms}"));
        0
    }

    fn get_playing_time(&self, _h: EsHandle, ms: &mut u64) -> c_int {
        let mut s = self.script.lock().unwrap();
        s.playing_time_reads += 1;
        if s.auto_advance_ms > 0 {
            s.playing_time_ms += s.auto_advance_ms;
        }
        *ms = s.playing_time_ms;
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
        let mut s = self.script.lock().unwrap();
        while s.hold_destroy {
            s = self.cond.wait(s).unwrap();
        }
        s.destroy_rc
    }

    fn boot_ffmpeg(&self) -> bool {
        self.ffmpeg_boot_calls.fetch_add(1, Ordering::AcqRel);
        let mut s = self.script.lock().unwrap();
        while s.hold_boot_ffmpeg {
            s.hold_boot_ffmpeg_entered = true;
            self.cond.notify_all();
            s = self.cond.wait(s).unwrap();
        }
        self.ffmpeg_boot_ok.load(Ordering::Acquire)
    }

    fn submit_hint_full(&self) -> bool {
        self.submit_full_hint.load(Ordering::Acquire)
    }

    fn matroska_color_verified(&self) -> bool {
        self.matroska_color_verified.load(Ordering::Acquire)
    }
}

struct EsPlusProbe {
    ops: Arc<FakeEsPlusOps>,
}

impl EsPlusProbe {
    fn wait_user_ptr(&self, sink: &EsPlusSink) -> usize {
        assert!(sink.wait_idle(Duration::from_secs(2)), "esplus-worker timed out waiting for open");
        self.ops.current_user_ptr().expect("user_data registered")
    }
}

impl PacketSinkProbe<EsPlusSink> for EsPlusProbe {
    fn post_event(&self, sink: &EsPlusSink, epoch: SinkEpoch, event: SinkEvent) {
        sink.push_test_event(epoch, event);
    }

    fn native_opened(&self, sink: &EsPlusSink, _epoch: SinkEpoch) {
        assert!(sink.wait_idle(Duration::from_secs(2)), "open did not settle");
    }

    fn native_ready_for_data(&self, sink: &EsPlusSink, _epoch: SinkEpoch, stream: StreamKind) {
        let user = self.wait_user_ptr(sink);
        let st = match stream {
            StreamKind::Video => espp::STREAM_VIDEO,
            StreamKind::Audio => espp::STREAM_AUDIO,
        };
        // SAFETY: `user` is alive until `destroy == 0`.
        unsafe { espp::on_ready_to_prepare(st, user as *mut c_void) };
        assert!(sink.wait_idle(Duration::from_secs(2)), "ready_to_prepare did not settle");
    }

    fn native_prepared(&self, sink: &EsPlusSink, _epoch: SinkEpoch) {
        let user = self.wait_user_ptr(sink);
        // SAFETY: `user` is alive until `destroy == 0`.
        unsafe { espp::on_prepare_done(true, user as *mut c_void) };
        assert!(sink.wait_idle(Duration::from_secs(2)), "prepare_done did not settle");
    }

    fn arm_backpressure(&self, sink: &EsPlusSink) {
        self.ops.submit_full_hint.store(true, Ordering::Release);
        sink.set_test_backpressure(true);
    }

    fn clear_backpressure(&self, sink: &EsPlusSink) {
        self.ops.submit_full_hint.store(false, Ordering::Release);
        sink.set_test_backpressure(false);
    }

    fn accepted_au_count(&self, sink: &EsPlusSink) -> Option<usize> {
        assert!(sink.wait_idle(Duration::from_secs(2)), "au drain did not settle");
        Some(self.ops.submitted_packets().len())
    }

    fn complete_seek(&self, sink: &EsPlusSink, _epoch: SinkEpoch, target: Timestamp) {
        let user = self.wait_user_ptr(sink);
        let ms = if target.0 <= 0 { 0 } else { (target.0 as u64) / 1_000_000 };
        // SAFETY: `user` is alive until `destroy == 0`.
        unsafe {
            espp::on_ready_to_seek(espp::STREAM_VIDEO, ms, user as *mut c_void);
            espp::on_seek_done(user as *mut c_void);
        }
        assert!(sink.wait_idle(Duration::from_secs(2)), "seek callbacks did not settle");
    }

    fn complete_release(&self, sink: &EsPlusSink, _epoch: SinkEpoch) {
        self.ops.set_hold_destroy(false);
        assert!(sink.wait_idle(Duration::from_secs(2)), "release did not settle");
    }
}

fn new_fake_sink() -> (EsPlusSink, Arc<FakeEsPlusOps>, EsPlusProbe) {
    let ops = Arc::new(FakeEsPlusOps::new());
    let sink = EsPlusSink::with_ops(Arc::clone(&ops) as Arc<dyn EsPlusOps>);
    let probe = EsPlusProbe { ops: Arc::clone(&ops) };
    (sink, ops, probe)
}

#[test]
fn conformance_suite_passes_against_esplus_sink() {
    let shared_ops: Mutex<Option<Arc<FakeEsPlusOps>>> = Mutex::new(None);
    // Run each conformance test with its own fresh FakeEsPlusOps bound to the shared probe slot.
    let probe = SharedProbe { slot: &shared_ops };
    run_packet_sink_conformance(
        || {
            let ops = Arc::new(FakeEsPlusOps::new());
            *shared_ops.lock().unwrap() = Some(Arc::clone(&ops));
            EsPlusSink::with_ops(ops)
        },
        &probe,
    );
}

struct SharedProbe<'a> {
    slot: &'a Mutex<Option<Arc<FakeEsPlusOps>>>,
}

impl<'a> SharedProbe<'a> {
    fn current(&self) -> EsPlusProbe {
        EsPlusProbe {
            ops: Arc::clone(self.slot.lock().unwrap().as_ref().expect("ops created")),
        }
    }
}

impl<'a> PacketSinkProbe<EsPlusSink> for SharedProbe<'a> {
    fn post_event(&self, sink: &EsPlusSink, epoch: SinkEpoch, event: SinkEvent) {
        self.current().post_event(sink, epoch, event);
    }
    fn native_opened(&self, sink: &EsPlusSink, epoch: SinkEpoch) {
        self.current().native_opened(sink, epoch);
    }
    fn native_ready_for_data(&self, sink: &EsPlusSink, epoch: SinkEpoch, stream: StreamKind) {
        self.current().native_ready_for_data(sink, epoch, stream);
    }
    fn native_prepared(&self, sink: &EsPlusSink, epoch: SinkEpoch) {
        self.current().native_prepared(sink, epoch);
    }
    fn arm_backpressure(&self, sink: &EsPlusSink) {
        self.current().arm_backpressure(sink);
    }
    fn clear_backpressure(&self, sink: &EsPlusSink) {
        self.current().clear_backpressure(sink);
    }
    fn accepted_au_count(&self, sink: &EsPlusSink) -> Option<usize> {
        self.current().accepted_au_count(sink)
    }
    fn complete_seek(&self, sink: &EsPlusSink, epoch: SinkEpoch, target: Timestamp) {
        self.current().complete_seek(sink, epoch, target);
    }
    fn complete_release(&self, sink: &EsPlusSink, epoch: SinkEpoch) {
        self.current().complete_release(sink, epoch);
    }
}

#[test]
fn lazy_dlopen_failure_sets_sticky_unavailable_and_skips_retries() {
    let m = mt();
    let (sink, ops, _probe) = new_fake_sink();
    ops.script.lock().unwrap().load_error = Some(ApiLoadError::Api("missing libesplusplayer.so".into()));

    // No dlopen at construction/boot time.
    assert_eq!(ops.load_calls.load(Ordering::Acquire), 0);
    assert_eq!(sink.feed_unavailable(), None);

    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.load_calls.load(Ordering::Acquire), 1);

    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(events.iter().any(|e| matches!(e, SinkEvent::Opened(Err(_)))));
    assert_eq!(sink.feed_unavailable(), Some(FeedUnavailableReason::DlopenFailed));
    assert_eq!(sink.phase(), SinkPhase::Idle);

    // Sticky FeedUnavailable: second open fails fast without retrying broken dlopen.
    assert_eq!(sink.open(&m, &session, SinkEpoch(2)), OpenAnswer::Refused);
    assert_eq!(ops.load_calls.load(Ordering::Acquire), 1);
    assert!(sink.display_facts().lacks_video_path);
}

#[test]
fn lazy_layout_mismatch_sets_sticky_unavailable() {
    let m = mt();
    let (sink, ops, _probe) = new_fake_sink();
    ops.script.lock().unwrap().load_error = Some(ApiLoadError::Layout {
        api_detail: "bound".into(),
        detail: "es_packet 72 / 64".into(),
    });

    assert_eq!(ops.load_calls.load(Ordering::Acquire), 0);
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.load_calls.load(Ordering::Acquire), 1);

    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(events.iter().any(|e| matches!(e, SinkEvent::Opened(Err(_)))));
    assert_eq!(sink.feed_unavailable(), Some(FeedUnavailableReason::LayoutMismatch));
    assert_eq!(sink.open(&m, &session, SinkEpoch(2)), OpenAnswer::Refused);
    assert_eq!(ops.load_calls.load(Ordering::Acquire), 1);
}

#[test]
fn bounded_au_queue_returns_submit_full_and_recovers_without_au_loss() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);

    // Hold worker inside the first native `submit_packet` so the bounded queue saturates deterministically.
    ops.set_hold_submit(true);
    let mut au0 = sample_video_au(Timestamp(1_000_000), sink.traits().bitstream.h264);
    assert_eq!(sink.submit(&m, &au0), Submit::Accepted);
    ops.wait_submit_held();

    let mut accepted = 1usize;
    for i in 1..=MAX_QUEUED_AUS {
        let au = sample_video_au(
            Timestamp((i as i64 + 1) * 1_000_000),
            sink.traits().bitstream.h264,
        );
        if i <= MAX_QUEUED_AUS {
            assert_eq!(sink.submit(&m, &au), Submit::Accepted, "slot {i} must fit");
            accepted += 1;
        }
    }
    // Queue is at `MAX_QUEUED_AUS`: next submission returns `Submit::Full` cleanly without errors.
    au0.pts = Timestamp(999_000_000);
    assert_eq!(sink.submit(&m, &au0), Submit::Full);
    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(!events.iter().any(|e| matches!(e, SinkEvent::Error { .. })));

    // Also inject native `SUBMIT_FULL` on retry to prove front-requeue loses zero AUs.
    ops.set_submit_full_count(2);
    ops.set_hold_submit(false);
    assert!(sink.wait_idle(Duration::from_secs(3)));

    // After worker recovers from native `SUBMIT_FULL` and drains queue, `submit` succeeds again.
    assert_eq!(sink.submit(&m, &au0), Submit::Accepted);
    accepted += 1;
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.submitted_packets().len(), accepted);

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn destroy_zero_releases_userdata_while_nonzero_quarantines_and_keeps_late_callbacks_safe() {
    let m = mt();
    let session = sample_session_open();

    // Case 1: `esplusplayer_destroy == 0` releases `UserData`.
    let (sink_ok, ops_ok, probe_ok) = new_fake_sink();
    assert_eq!(sink_ok.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    let _user_ok = probe_ok.wait_user_ptr(&sink_ok);
    assert_eq!(sink_ok.live_user_data_count(), 1);
    assert_eq!(sink_ok.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink_ok.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_ok.finish_release(&m), Poll::Ready(ReleaseTail::Done));
    assert_eq!(sink_ok.phase(), SinkPhase::Idle);
    assert_eq!(sink_ok.live_user_data_count(), 0);
    assert_eq!(ops_ok.destroy_calls.load(Ordering::Acquire), 1);

    // Case 2: `esplusplayer_destroy != 0` retains `UserData`, transitions to `Quarantined`,
    // returns `ReleaseOutcome::Leaked`, and late C callbacks remain completely safe.
    let (sink_leak, ops_leak, probe_leak) = new_fake_sink();
    ops_leak.set_destroy_rc(-38);
    assert_eq!(sink_leak.open(&m, &session, SinkEpoch(2)), OpenAnswer::Started);
    let leaked_user_ptr = probe_leak.wait_user_ptr(&sink_leak);
    assert_eq!(sink_leak.live_user_data_count(), 1);
    assert_eq!(sink_leak.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink_leak.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_leak.finish_release(&m), Poll::Ready(ReleaseTail::Quarantined));
    assert_eq!(sink_leak.phase(), SinkPhase::Quarantined);
    assert_eq!(sink_leak.live_user_data_count(), 1, "UserData MUST remain alive after failed destroy");
    assert!(matches!(
        sink_leak.release(ReleaseTicket::issue(&m)),
        ReleaseOutcome::Leaked(_)
    ));
    assert_eq!(sink_leak.open(&m, &session, SinkEpoch(3)), OpenAnswer::Refused);

    // Fire late C callbacks straight at the retained `UserData` pointer after quarantine.
    // SAFETY: `UserData` was intentionally retained because `destroy != 0`.
    unsafe {
        espp::on_eos(leaked_user_ptr as *mut c_void);
        espp::on_error(-22, leaked_user_ptr as *mut c_void);
        espp::on_ready_to_seek(espp::STREAM_VIDEO, 500, leaked_user_ptr as *mut c_void);
    }
    let mut events = Vec::new();
    sink_leak.drain_events(&m, &mut events);
    assert!(events.is_empty(), "late callbacks from quarantined epoch must not surface");
}

#[test]
fn configure_after_probe_and_ready_for_data_ordering_enforced() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    assert_eq!(sink.traits().configure, ConfigureTiming::AfterProbe);
    assert!(sink.traits().bitstream.aac_adts);

    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.phase(), SinkPhase::Configuring);

    // Submitting before `configure` is rejected.
    let vau = sample_video_au(Timestamp(10_000_000), BitstreamFormat::AnnexB { in_band_params: true });
    assert!(matches!(sink.submit(&m, &vau), Submit::Rejected(_)));

    // `configure` moves to `Priming` and configures HDR10 color delivery on first video AU.
    let mut cfg = sample_stream_config(sink.traits());
    cfg.video.as_mut().unwrap().bit_depth = 10;
    cfg.video.as_mut().unwrap().color = Some(ContainerHdr {
        trc: 16,
        pri: 9,
        mc: 9,
        mastering: Some(Mastering {
            primaries: [
                [(34000, 50000), (16000, 50000)],
                [(13250, 50000), (34500, 50000)],
                [(7500, 50000), (3000, 50000)],
            ],
            white_point: [(15635, 50000), (16450, 50000)],
            min_luminance: (1, 10_000),
            max_luminance: (1000, 1),
            has_primaries: true,
            has_luminance: true,
        }),
        cll: Some((1000, 400)),
    });
    assert_eq!(sink.configure(&m, &cfg), Verb::Ok);
    assert_eq!(sink.phase(), SinkPhase::Priming);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.script.lock().unwrap().prepare_async_calls, 1);

    // Before `ReadyForData(Video)`, video AU is rejected with `SUBMIT_NOT_PREPARED`.
    assert_eq!(sink.submit(&m, &vau), Submit::Rejected(espp::SUBMIT_NOT_PREPARED));

    // Only video becomes ready -> video accepted, audio still rejected until `ReadyForData(Audio)`.
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    assert_eq!(sink.submit(&m, &vau), Submit::Accepted);
    let aau = AccessUnit {
        stream: StreamKind::Audio,
        data: &[0xFF, 0xF1, 0x4C, 0x80, 0x01, 0x1F, 0xFC, 0xDE],
        pts: Timestamp(10_000_000),
        duration: Some(Duration::from_millis(21)),
        key: KeyKind::Key,
        side: AuSide::None,
    };
    assert_eq!(sink.submit(&m, &aau), Submit::Rejected(espp::SUBMIT_NOT_PREPARED));

    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    assert_eq!(sink.submit(&m, &aau), Submit::Accepted);
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.phase(), SinkPhase::Prepared);
    ops.set_playing_time_ms(1234);
    assert_eq!(sink.start(&m), Verb::Ok);
    assert_eq!(sink.phase(), SinkPhase::Presenting);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert!(
        matches!(sink.clock(), ClockSample::Known { media: Timestamp(1_234_000_000), .. }),
        "lock-free AtomicClockSample must mirror esplusplayer_get_playing_time: {:?}",
        sink.clock()
    );

    let mut c_events = Vec::new();
    sink.drain_events(&m, &mut c_events);
    assert!(c_events.iter().any(|e| matches!(e, SinkEvent::Prepared { ok: true })));

    assert_eq!(sink.seek(&m, Timestamp(5_000_000_000)), SeekAnswer::Accepted);
    assert_eq!(sink.clock(), ClockSample::Unknown);
    assert_eq!(sink.submit(&m, &vau), Submit::Full);
    probe.complete_seek(&sink, SinkEpoch(1), Timestamp(5_000_000_000));
    assert_eq!(sink.submit(&m, &vau), Submit::Accepted);

    assert!(sink.wait_idle(Duration::from_secs(2)));
    let pkts = ops.submitted_packets();
    assert_eq!(pkts.len(), 3);
    assert!(pkts[0].has_color, "first video AU after configure carries container HDR");
    assert!(!pkts[1].has_color, "audio AU carries no MatroskaColor");
    assert!(pkts[2].has_color, "first video AU after seek re-arms container HDR");

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
    let _unused = EsPlusMachine::new();
    let _unused_s: SessionOpen = session;
}

#[test]
fn epoch_scoping_drops_stale_native_callbacks_across_reopen() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    let _user_e1 = probe.wait_user_ptr(&sink);
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    // Release epoch 1 cleanly, then open epoch 2.
    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
    let mut stale = Vec::new();
    sink.drain_events(&m, &mut stale);

    // Reopen as epoch 2, fire epoch 2 callback + post stale epoch 1 SinkEvent.
    assert_eq!(sink.open(&m, &session, SinkEpoch(2)), OpenAnswer::Started);
    let user_e2 = probe.wait_user_ptr(&sink);
    sink.push_test_event(SinkEpoch(1), SinkEvent::Eos);
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    // SAFETY: `user_e2` is live in epoch 2.
    unsafe { espp::on_ready_to_prepare(espp::STREAM_VIDEO, user_e2 as *mut c_void) };
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(!events.iter().any(|e| matches!(e, SinkEvent::Eos)), "epoch 1 event must not leak into epoch 2: {events:?}");
    assert!(events.iter().any(|e| matches!(e, SinkEvent::ReadyForData { stream: StreamKind::Video })));

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
    assert_eq!(ops.destroy_calls.load(Ordering::Acquire), 2);
}


#[test]
fn eos_waits_strictly_behind_already_queued_aus() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);

    ops.set_hold_submit(true);
    assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(10_000_000), sink.traits().bitstream.h264)), Submit::Accepted);
    ops.wait_submit_held();
    assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(20_000_000), sink.traits().bitstream.h264)), Submit::Accepted);
    assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(30_000_000), sink.traits().bitstream.h264)), Submit::Accepted);
    assert_eq!(sink.end_of_stream(&m, StreamKind::Video), Verb::Ok);
    ops.set_hold_submit(false);

    assert!(sink.wait_idle(Duration::from_secs(2)));
    let ops_log = ops.script.lock().unwrap().ops_log.clone();
    assert_eq!(
        ops_log,
        vec![
            format!("pkt:{}:10", espp::STREAM_VIDEO),
            format!("pkt:{}:20", espp::STREAM_VIDEO),
            format!("pkt:{}:30", espp::STREAM_VIDEO),
            format!("eos:{}", espp::STREAM_VIDEO),
        ],
        "EOS must flush strictly after all earlier queued AUs"
    );

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn failed_open_from_display_timeout_or_leaked_destroy_quarantines_sink() {
    let m = mt();
    let session = sample_session_open();

    // Case A: bind_display times out during open -> must quarantine immediately.
    let (sink_timeout, _ops_t, _probe_t) = new_fake_sink();
    _ops_t.script.lock().unwrap().bind_display_timeout = true;
    assert_eq!(sink_timeout.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    assert!(sink_timeout.wait_idle(Duration::from_secs(2)));
    let mut ev_t = Vec::new();
    sink_timeout.drain_events(&m, &mut ev_t);
    assert!(ev_t.iter().any(|e| matches!(e, SinkEvent::Opened(Err(_)))));
    assert_eq!(sink_timeout.phase(), SinkPhase::Quarantined);
    assert_eq!(sink_timeout.live_user_data_count(), 1);
    assert_eq!(sink_timeout.open(&m, &session, SinkEpoch(2)), OpenAnswer::Refused);
    assert!(matches!(sink_timeout.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Leaked(_)));
    assert_eq!(sink_timeout.finish_release(&m), Poll::Ready(ReleaseTail::Quarantined));

    // Case B: ops.open fails and teardown's esplusplayer_destroy returns non-zero -> must quarantine.
    let (sink_bad, ops_b, _probe_b) = new_fake_sink();
    {
        let mut s = ops_b.script.lock().unwrap();
        s.open_rc = -13;
        s.destroy_rc = -38;
    }
    assert_eq!(sink_bad.open(&m, &session, SinkEpoch(3)), OpenAnswer::Started);
    assert!(sink_bad.wait_idle(Duration::from_secs(2)));
    let mut ev_b = Vec::new();
    sink_bad.drain_events(&m, &mut ev_b);
    assert!(ev_b.iter().any(|e| matches!(e, SinkEvent::Opened(Err(_)))));
    assert_eq!(sink_bad.phase(), SinkPhase::Quarantined);
    assert_eq!(sink_bad.live_user_data_count(), 1);
    assert_eq!(sink_bad.open(&m, &session, SinkEpoch(4)), OpenAnswer::Refused);
    assert!(matches!(sink_bad.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Leaked(_)));
    assert_eq!(sink_bad.finish_release(&m), Poll::Ready(ReleaseTail::Quarantined));
}

#[test]
fn atomic_clock_sample_concurrent_invalidation_and_reads_never_hang() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let sink = Arc::new(sink);
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    probe.native_prepared(&sink, SinkEpoch(1));
    ops.script.lock().unwrap().auto_advance_ms = 10;
    assert_eq!(sink.start(&m), Verb::Ok);

    let stop_readers = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..4 {
        let s = Arc::clone(&sink);
        let flag = Arc::clone(&stop_readers);
        readers.push(std::thread::spawn(move || {
            let mut reads = 0usize;
            while !flag.load(Ordering::Relaxed) {
                let sample = s.clock();
                if let ClockSample::Known { media, .. } = sample {
                    assert!(media.0 >= 0);
                }
                reads += 1;
            }
            reads
        }));
    }

    for i in 1..=20 {
        assert_eq!(sink.seek(&m, Timestamp(i * 100_000_000)), SeekAnswer::Accepted);
        assert_eq!(sink.clock(), ClockSample::Unknown);
        std::thread::sleep(Duration::from_millis(5));
    }

    stop_readers.store(true, Ordering::Release);
    for r in readers {
        assert!(r.join().unwrap() > 0);
    }

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn submit_full_during_concurrent_seek_drops_stale_packet_without_refeed() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    // Hold worker inside submit_packet on pre-seek packet (pts=11ms), and arm SUBMIT_FULL.
    ops.set_hold_submit(true);
    ops.set_submit_full_count(1);
    assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(11_000_000), sink.traits().bitstream.h264)), Submit::Accepted);
    ops.wait_submit_held();

    // Seek mid-submit_packet, then release submit_packet so it returns SUBMIT_FULL for pre-seek AU.
    assert_eq!(sink.seek(&m, Timestamp(5_000_000_000)), SeekAnswer::Accepted);
    ops.set_hold_submit(false);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    // Pre-seek AU must NOT have been re-queued, and video_full must NOT stay armed.
    assert_eq!(ops.submitted_packets().len(), 0, "stale pre-seek SUBMIT_FULL packet must be discarded");
    probe.complete_seek(&sink, SinkEpoch(1), Timestamp(5_000_000_000));
    assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(5_000_000_000), sink.traits().bitstream.h264)), Submit::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    let pkts = ops.submitted_packets();
    assert_eq!(pkts.len(), 1);
    assert_eq!(pkts[0].pts_ms, 5_000);

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn configure_honors_pcm_format_and_rejects_err_or_non_16bit() {
    let m = mt();
    let session = sample_session_open();

    // Valid 16-bit PCM uses PcmFormat's channels & sample_rate, overriding outer AudioConfig.
    let (sink_ok, ops_ok, probe_ok) = new_fake_sink();
    assert_eq!(sink_ok.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe_ok.native_opened(&sink_ok, SinkEpoch(1));
    let mut cfg = sample_stream_config(sink_ok.traits());
    let audio = cfg.audio.as_mut().unwrap();
    audio.channels = 2;
    audio.sample_rate = 48_000;
    audio.kind = RouteAudioKind::Pcm(Ok(PcmFormat {
        sample_rate: 44_100,
        bits: 16,
        channels: 6,
        source_rate: 96_000,
    }));
    assert_eq!(sink_ok.configure(&m, &cfg), Verb::Ok);
    assert!(sink_ok.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        ops_ok.script.lock().unwrap().audio_infos,
        vec![(espp::AUDIO_MIME_PCM_S16LE, 6, 44_100)]
    );
    assert_eq!(sink_ok.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink_ok.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_ok.finish_release(&m), Poll::Ready(ReleaseTail::Done));

    // Non-16-bit PCM and Err(msg) are refused cleanly with Verb::Refused(-22).
    let (sink_bad, _ops_bad, probe_bad) = new_fake_sink();
    assert_eq!(sink_bad.open(&m, &session, SinkEpoch(2)), OpenAnswer::Started);
    probe_bad.native_opened(&sink_bad, SinkEpoch(2));

    let mut cfg32 = sample_stream_config(sink_bad.traits());
    cfg32.audio.as_mut().unwrap().kind = RouteAudioKind::Pcm(Ok(PcmFormat {
        sample_rate: 48_000,
        bits: 32,
        channels: 2,
        source_rate: 48_000,
    }));
    assert_eq!(sink_bad.configure(&m, &cfg32), Verb::Refused(-22));

    let mut cfg_err = sample_stream_config(sink_bad.traits());
    cfg_err.audio.as_mut().unwrap().kind = RouteAudioKind::Pcm(Err("unsupported".into()));
    assert_eq!(sink_bad.configure(&m, &cfg_err), Verb::Refused(-22));

    assert_eq!(sink_bad.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink_bad.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_bad.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn drop_detaches_promptly_when_worker_blocked_in_ffi() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);

    ops.set_hold_submit(true);
    assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(1_000_000), sink.traits().bitstream.h264)), Submit::Accepted);
    ops.wait_submit_held();

    // Run `drop(sink)` on a helper thread with a bounded wait so a regression that blocks on
    // `handle.join()` fails cleanly instead of deadlocking the test binary, and leave enough
    // headroom above `DROP_JOIN_WAIT` (250 ms) for noisy shared CI runners.
    let started = std::time::Instant::now();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(sink);
        let _ = done_tx.send(());
    });
    let detached = done_rx.recv_timeout(Duration::from_secs(10)).is_ok();
    let elapsed = started.elapsed();
    let still_blocked_in_ffi = ops.script.lock().unwrap().submit_calls == 0
        && ops.destroy_calls.load(Ordering::Acquire) == 0;
    // Always release the blocked FFI call before asserting so a failure does not leak a stuck worker.
    ops.set_hold_submit(false);
    let _ = dropper.join();
    assert!(
        detached,
        "drop(sink) must detach rather than hanging forever on blocked FFI (waited {:?})",
        elapsed
    );
    assert!(
        still_blocked_in_ffi,
        "worker must still be blocked in FFI when drop(sink) detaches"
    );
}

#[test]
fn place_display_timeout_quarantines_and_stops_subsequent_work() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    ops.script.lock().unwrap().bind_display_timeout = true;
    let calls_before = ops.script.lock().unwrap().bind_display_calls;
    assert_eq!(
        sink.place(&m, Size { w: 1920, h: 1080 }, Rect { x: 0, y: 0, w: 1280, h: 720 }),
        Verb::Ok
    );
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.script.lock().unwrap().bind_display_calls, calls_before + 1);
    assert_eq!(sink.phase(), SinkPhase::Quarantined);
    assert_eq!(sink.live_user_data_count(), 1);

    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(
        events.iter().any(|e| matches!(e, SinkEvent::Error { class: SinkErrorClass::Pipeline, .. })),
        "place timeout must surface fatal SinkEvent::Error: {events:?}"
    );

    assert!(matches!(
        sink.submit(&m, &sample_video_au(Timestamp(2_000_000), sink.traits().bitstream.h264)),
        Submit::Rejected(_)
    ));
    assert_eq!(
        sink.place(&m, Size { w: 1920, h: 1080 }, Rect { x: 0, y: 0, w: 1920, h: 1080 }),
        Verb::Refused(-38)
    );
    assert!(matches!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Leaked(_)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Quarantined));
}

#[test]
fn continuous_au_feeding_does_not_starve_clock_updates() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    probe.native_prepared(&sink, SinkEpoch(1));
    ops.script.lock().unwrap().playing_time_ms = 100;
    ops.script.lock().unwrap().auto_advance_ms = 50;
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    let reads_at_start = ops.script.lock().unwrap().playing_time_reads;

    // Continuously keep `au_queue` non-empty across >120 ms so worker stays busy feeding AUs.
    let started = std::time::Instant::now();
    let mut seq = 0i64;
    while started.elapsed() < Duration::from_millis(140) {
        let au = sample_video_au(Timestamp(seq * 1_000_000), sink.traits().bitstream.h264);
        let _ = sink.submit(&m, &au);
        seq += 1;
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));
    let reads_after = ops.script.lock().unwrap().playing_time_reads;
    assert!(
        reads_after >= reads_at_start + 2,
        "clock polling must continue during sustained feeding (before={reads_at_start}, after={reads_after})"
    );
    assert!(matches!(
        sink.clock(),
        ClockSample::Known { media, .. } if media.0 > 150_000_000
    ));

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}


#[test]
fn seek_closes_streams_until_ready_to_seek_and_holds_not_prepared_without_drop() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let vau = sample_video_au(Timestamp(5_000_000_000), sink.traits().bitstream.h264);
    let aau = AccessUnit {
        stream: StreamKind::Audio,
        data: &[0xFF, 0xF1, 0x4C, 0x80, 0x01, 0x1F, 0xFC, 0xDE],
        pts: Timestamp(5_000_000_000),
        duration: Some(Duration::from_millis(21)),
        key: KeyKind::Key,
        side: AuSide::None,
    };

    let calls_before_seek = ops.script.lock().unwrap().submit_calls;
    assert_eq!(sink.seek(&m, Timestamp(5_000_000_000)), SeekAnswer::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    // Before ReadyToSeek arrives, both streams stay gated -> Submit::Full with zero native submits.
    assert_eq!(sink.submit(&m, &vau), Submit::Full);
    assert_eq!(sink.submit(&m, &aau), Submit::Full);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        ops.script.lock().unwrap().submit_calls,
        calls_before_seek,
        "must not call submit_packet before ReadyToSeek"
    );

    let user = probe.wait_user_ptr(&sink);
    // Open ONLY Video via ReadyToSeek -> Video submits cleanly while Audio stays gated.
    // SAFETY: `user` is live in epoch 1.
    unsafe { espp::on_ready_to_seek(espp::STREAM_VIDEO, 5_000, user as *mut c_void) };
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.submit(&m, &vau), Submit::Accepted);
    assert_eq!(sink.submit(&m, &aau), Submit::Full);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.submitted_packets().len(), 1);

    // Even if native returns SUBMIT_NOT_PREPARED asynchronously, packet is retained cleanly
    // without SinkEvent::Error until ReadyToSeek re-opens the stream.
    ops.script.lock().unwrap().submit_not_prepared_count = 1;
    let vau2 = sample_video_au(Timestamp(5_040_000_000), sink.traits().bitstream.h264);
    assert_eq!(sink.submit(&m, &vau2), Submit::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.submitted_packets().len(), 1, "not-prepared packet stays queued, not dropped");
    // SAFETY: `user` is live in epoch 1.
    unsafe {
        espp::on_ready_to_seek(espp::STREAM_VIDEO, 5_040, user as *mut c_void);
        espp::on_ready_to_seek(espp::STREAM_AUDIO, 5_000, user as *mut c_void);
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.submit(&m, &aau), Submit::Accepted);
    // SAFETY: `user` is live in epoch 1.
    unsafe { espp::on_seek_done(user as *mut c_void) };
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let pkts = ops.submitted_packets();
    assert_eq!(pkts.len(), 3, "all three post-seek AUs must arrive with zero drops");
    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(
        !events.iter().any(|e| matches!(e, SinkEvent::Error { .. })),
        "no SUBMIT_NOT_PREPARED error expected across seek: {events:?}"
    );
    assert!(events.iter().any(|e| matches!(e, SinkEvent::SeekReady { stream: StreamKind::Video, .. })));
    assert!(events.iter().any(|e| matches!(e, SinkEvent::SeekReady { stream: StreamKind::Audio, .. })));
    assert!(events.iter().any(|e| matches!(e, SinkEvent::SeekDone)));

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}


#[test]
fn full_video_stream_does_not_block_audio_submission() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);

    // Arm persistent SUBMIT_FULL for video only.
    ops.script.lock().unwrap().video_always_full = true;
    let vau = sample_video_au(Timestamp(10_000_000), sink.traits().bitstream.h264);
    assert_eq!(sink.submit(&m, &vau), Submit::Accepted);

    // Wait until worker hits SUBMIT_FULL on video at least once.
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while ops.script.lock().unwrap().submit_calls == 0 {
        assert!(std::time::Instant::now() < wait_deadline, "worker never attempted video submit");
        std::thread::sleep(Duration::from_millis(2));
    }

    // Even with video blocked at front of video_queue, subsequent video submits return Full
    // while audio submits accept AND drain immediately!
    assert_eq!(sink.submit(&m, &vau), Submit::Full);
    for i in 0..3i64 {
        let aau = AccessUnit {
            stream: StreamKind::Audio,
            data: &[0xFF, 0xF1, 0x4C, 0x80, 0x01, 0x1F, 0xFC, 0xDE],
            pts: Timestamp((i + 1) * 21_000_000),
            duration: Some(Duration::from_millis(21)),
            key: KeyKind::Key,
            side: AuSide::None,
        };
        assert_eq!(sink.submit(&m, &aau), Submit::Accepted);
    }

    let audio_deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let audio_count = ops
            .submitted_packets()
            .iter()
            .filter(|p| p.stream_type == espp::STREAM_AUDIO)
            .count();
        if audio_count == 3 {
            break;
        }
        assert!(
            std::time::Instant::now() < audio_deadline,
            "full video must not starve audio packets (audio_count={audio_count})"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        ops.submitted_packets()
            .iter()
            .filter(|p| p.stream_type == espp::STREAM_VIDEO)
            .count(),
        0
    );

    // Clear video backpressure -> queued video AU drains cleanly without dropping.
    ops.script.lock().unwrap().video_always_full = false;
    assert!(sink.wait_idle(Duration::from_secs(2)));
    let pkts = ops.submitted_packets();
    assert_eq!(
        pkts.iter()
            .filter(|p| p.stream_type == espp::STREAM_VIDEO)
            .count(),
        1
    );
    assert_eq!(
        pkts.iter()
            .filter(|p| p.stream_type == espp::STREAM_AUDIO)
            .count(),
        3
    );

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn release_worker_finished_tracks_async_destroy_completion() {
    let m = mt();
    for (destroy_rc, expected_tail) in [(0, ReleaseTail::Done), (-38, ReleaseTail::Quarantined)] {
        let ops = Arc::new(FakeEsPlusOps::new());
        ops.set_destroy_rc(destroy_rc);
        let sink = EsPlusSink::with_ops(Arc::clone(&ops) as Arc<dyn EsPlusOps>);
        assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
        assert!(sink.wait_idle(Duration::from_secs(2)));
        assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
        assert!(sink.wait_idle(Duration::from_secs(2)));

        ops.set_hold_destroy(true);
        assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);

        let wait_destroy = std::time::Instant::now() + Duration::from_secs(2);
        while ops.destroy_calls.load(Ordering::Acquire) == 0 {
            assert!(
                std::time::Instant::now() < wait_destroy,
                "worker never entered ops.destroy"
            );
            std::thread::sleep(Duration::from_millis(1));
        }

        // While native teardown (`destroy`) is still in flight, the contract MUST NOT report
        // `release_worker_finished() == true` (otherwise `FeedBackend::run_release_tail` hits
        // `unreachable!` on `Poll::Pending`).
        assert!(sink.release_pending());
        assert!(!sink.release_worker_finished());
        assert_eq!(sink.finish_release(&m), Poll::Pending);

        ops.set_hold_destroy(false);
        assert!(sink.wait_idle(Duration::from_secs(2)));
        assert!(!sink.release_pending());
        assert!(sink.release_worker_finished());
        assert_eq!(sink.finish_release(&m), Poll::Ready(expected_tail));
    }
}

#[test]
fn first_frame_callback_emits_first_picture_once() {
    let m = mt();
    let ops = Arc::new(FakeEsPlusOps::new());
    ops.script.lock().unwrap().has_first_frame = true;
    let sink = EsPlusSink::with_ops(Arc::clone(&ops) as Arc<dyn EsPlusOps>);
    assert_eq!(sink.traits().first_picture, PictureSignal::Event);

    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let user = ops.current_user_ptr().expect("user_data registered");
    // SAFETY: `user` is owned by the open handle until `destroy == 0`.
    unsafe {
        espp::on_ready_to_prepare(espp::STREAM_VIDEO, user as *mut c_void);
        espp::on_ready_to_prepare(espp::STREAM_AUDIO, user as *mut c_void);
        espp::on_prepare_done(true, user as *mut c_void);
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(
        !events.iter().any(|ev| matches!(ev, SinkEvent::FirstPicture)),
        "FirstPicture should wait for callback while clock has not advanced: {events:?}"
    );

    // Fire the native first-frame callback twice -> emit SinkEvent::FirstPicture exactly once.
    // SAFETY: `user` stays valid until `release()`.
    unsafe {
        espp::on_first_frame(user as *mut c_void);
        espp::on_first_frame(user as *mut c_void);
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let mut after = Vec::new();
    sink.drain_events(&m, &mut after);
    let first_pic_count =
        after.iter().filter(|ev| matches!(ev, SinkEvent::FirstPicture)).count();
    assert_eq!(first_pic_count, 1, "expected exactly one FirstPicture event: {after:?}");

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn first_picture_fallback_emits_when_first_frame_export_absent_and_clock_advances() {
    let m = mt();
    let ops = Arc::new(FakeEsPlusOps::new());
    ops.script.lock().unwrap().has_first_frame = false;
    ops.set_playing_time_ms(0);
    let sink = EsPlusSink::with_ops(Arc::clone(&ops) as Arc<dyn EsPlusOps>);

    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let user = ops.current_user_ptr().expect("user_data registered");
    // SAFETY: `user` stays valid until `release()`.
    unsafe {
        espp::on_ready_to_prepare(espp::STREAM_VIDEO, user as *mut c_void);
        espp::on_ready_to_prepare(espp::STREAM_AUDIO, user as *mut c_void);
        espp::on_prepare_done(true, user as *mut c_void);
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let mut before = Vec::new();
    sink.drain_events(&m, &mut before);
    assert!(
        !before.iter().any(|ev| matches!(ev, SinkEvent::FirstPicture)),
        "FirstPicture must not fire at 0ms before clock advances: {before:?}"
    );

    // Advance playing time without raising `on_first_frame` -> fallback emits FirstPicture once.
    ops.set_playing_time_ms(120);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut first_pic_count = 0usize;
    loop {
        let mut drained = Vec::new();
        sink.drain_events(&m, &mut drained);
        first_pic_count +=
            drained.iter().filter(|ev| matches!(ev, SinkEvent::FirstPicture)).count();
        if first_pic_count > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "clock fallback did not emit SinkEvent::FirstPicture"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(first_pic_count, 1);

    // Subsequent clock polls must NOT emit duplicate FirstPicture events.
    ops.set_playing_time_ms(240);
    std::thread::sleep(Duration::from_millis(75));
    let mut extra = Vec::new();
    sink.drain_events(&m, &mut extra);
    let extra_count = extra.iter().filter(|ev| matches!(ev, SinkEvent::FirstPicture)).count();
    assert_eq!(extra_count, 0, "fallback must emit FirstPicture at most once");

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn clock_stays_unknown_and_first_picture_suppressed_while_seeking() {
    let m = mt();
    let ops = Arc::new(FakeEsPlusOps::new());
    ops.script.lock().unwrap().has_first_frame = false;
    ops.set_playing_time_ms(42_000);
    let sink = EsPlusSink::with_ops(Arc::clone(&ops) as Arc<dyn EsPlusOps>);

    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let user = ops.current_user_ptr().expect("user_data registered");
    // SAFETY: `user` stays valid until `release()`.
    unsafe {
        espp::on_ready_to_prepare(espp::STREAM_VIDEO, user as *mut c_void);
        espp::on_ready_to_prepare(espp::STREAM_AUDIO, user as *mut c_void);
        espp::on_prepare_done(true, user as *mut c_void);
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    match sink.clock() {
        ClockSample::Known { media, .. } => assert_eq!(media, Timestamp(42_000_000_000)),
        other => panic!("expected Known pre-seek clock at 42s, got {other:?}"),
    }
    let mut pre_seek_events = Vec::new();
    sink.drain_events(&m, &mut pre_seek_events);

    // Seek to 10s while native `get_playing_time` still reports pre-seek 42s.
    assert_eq!(sink.seek(&m, Timestamp(10_000_000_000)), SeekAnswer::Accepted);
    assert_eq!(sink.clock(), ClockSample::Unknown);

    // Pause + resume + wait past CLOCK_POLL_INTERVAL while SeekDone has NOT fired yet.
    assert_eq!(sink.pause(&m), Verb::Ok);
    assert_eq!(sink.resume(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    std::thread::sleep(Duration::from_millis(75));

    assert_eq!(
        sink.clock(),
        ClockSample::Unknown,
        "stale pre-seek clock must never publish during pending seek"
    );
    let mut during_seek = Vec::new();
    sink.drain_events(&m, &mut during_seek);
    assert!(
        !during_seek.iter().any(|ev| matches!(ev, SinkEvent::FirstPicture)),
        "FirstPicture must not re-emit during pending seek: {during_seek:?}"
    );

    // Complete seek and expose the post-seek 10s position -> clock publishes 10s cleanly.
    ops.set_playing_time_ms(10_000);
    // SAFETY: `user` stays valid until `release()`.
    unsafe {
        espp::on_ready_to_seek(espp::STREAM_VIDEO, 10_000, user as *mut c_void);
        espp::on_ready_to_seek(espp::STREAM_AUDIO, 10_000, user as *mut c_void);
        espp::on_seek_done(user as *mut c_void);
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let ClockSample::Known { media, .. } = sink.clock() {
            assert_eq!(media, Timestamp(10_000_000_000));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "clock never resumed after SeekDone");
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn eos_not_prepared_and_full_retry_without_dropping_or_erroring() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    {
        let mut s = ops.script.lock().unwrap();
        s.eos_not_prepared_count = 1;
        s.eos_full_count = 1;
    }

    assert_eq!(sink.end_of_stream(&m, StreamKind::Video), Verb::Ok);
    // First attempt returns SUBMIT_NOT_PREPARED (0), closing Video gate and keeping EOS queued.
    assert!(sink.wait_idle(Duration::from_secs(2)));
    {
        let s = ops.script.lock().unwrap();
        assert_eq!(s.eos_calls, 1);
        assert!(s.ops_log.is_empty(), "EOS must not succeed on SUBMIT_NOT_PREPARED: {:?}", s.ops_log);
    }
    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(
        !events.iter().any(|ev| matches!(ev, SinkEvent::Error { .. })),
        "temporary EOS refusals must not emit SinkEvent::Error: {events:?}"
    );

    // Re-opening Video readiness triggers EOS retry -> SUBMIT_FULL (3) -> backpressure retry ->
    // SUBMIT_SUCCESS (4).
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    {
        let s = ops.script.lock().unwrap();
        assert_eq!(s.eos_calls, 3);
        assert_eq!(s.ops_log, vec![format!("eos:{}", espp::STREAM_VIDEO)]);
    }
    let mut after = Vec::new();
    sink.drain_events(&m, &mut after);
    assert!(
        !after.iter().any(|ev| matches!(ev, SinkEvent::Error { .. })),
        "SUBMIT_FULL EOS retry must not emit SinkEvent::Error: {after:?}"
    );

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn first_picture_not_emitted_on_unchanged_positive_clock_without_first_frame_cb() {
    let m = mt();
    let ops = Arc::new(FakeEsPlusOps::new());
    ops.script.lock().unwrap().has_first_frame = false;
    ops.set_playing_time_ms(30_000);
    let sink = EsPlusSink::with_ops(Arc::clone(&ops) as Arc<dyn EsPlusOps>);

    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let user = ops.current_user_ptr().expect("user_data registered");
    // SAFETY: `user` stays valid until `release()`.
    unsafe {
        espp::on_ready_to_prepare(espp::STREAM_VIDEO, user as *mut c_void);
        espp::on_ready_to_prepare(espp::STREAM_AUDIO, user as *mut c_void);
        espp::on_prepare_done(true, user as *mut c_void);
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    // Wait across multiple clock poll intervals while playing_time remains unchanged at 30_000ms.
    std::thread::sleep(Duration::from_millis(80));
    match sink.clock() {
        ClockSample::Known { media, .. } => assert_eq!(media, Timestamp(30_000_000_000)),
        other => panic!("expected Known clock at 30s, got {other:?}"),
    }
    let mut unchanged_events = Vec::new();
    sink.drain_events(&m, &mut unchanged_events);
    assert!(
        !unchanged_events.iter().any(|ev| matches!(ev, SinkEvent::FirstPicture)),
        "unchanged positive clock must not emit FirstPicture: {unchanged_events:?}"
    );

    // Advance strictly past 30_000ms -> emits FirstPicture once.
    ops.set_playing_time_ms(30_050);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut first_pic_count = 0usize;
    loop {
        let mut drained = Vec::new();
        sink.drain_events(&m, &mut drained);
        first_pic_count +=
            drained.iter().filter(|ev| matches!(ev, SinkEvent::FirstPicture)).count();
        if first_pic_count > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "clock advance past baseline did not emit FirstPicture"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(first_pic_count, 1);

    ops.set_playing_time_ms(30_100);
    std::thread::sleep(Duration::from_millis(75));
    let mut extra = Vec::new();
    sink.drain_events(&m, &mut extra);
    assert_eq!(
        extra.iter().filter(|ev| matches!(ev, SinkEvent::FirstPicture)).count(),
        0,
        "FirstPicture must emit only once"
    );

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn stream_not_prepared_during_playback_does_not_freeze_clock() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    ops.set_playing_time_ms(1_000);
    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    // Trigger SUBMIT_NOT_PREPARED during normal playback (`SeekPhase::Idle`).
    ops.script.lock().unwrap().submit_not_prepared_count = 1;
    let vau = sample_video_au(Timestamp(50_000_000), sink.traits().bitstream.h264);
    assert_eq!(sink.submit(&m, &vau), Submit::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.submit(&m, &vau), Submit::Rejected(espp::SUBMIT_NOT_PREPARED));

    // Clock MUST keep publishing even while Video is temporarily waiting on ReadyToPrepare.
    ops.set_playing_time_ms(1_500);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let ClockSample::Known { media, .. } = sink.clock() {
            if media == Timestamp(1_500_000_000) {
                break;
            }
        }
        assert!(std::time::Instant::now() < deadline, "clock froze after StreamNotPrepared");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Recover stream readiness via ReadyToPrepare -> queued AU drains and clock stays live.
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.submitted_packets().len(), 1);

    ops.set_playing_time_ms(2_000);
    let deadline2 = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let ClockSample::Known { media, .. } = sink.clock() {
            if media == Timestamp(2_000_000_000) {
                break;
            }
        }
        assert!(std::time::Instant::now() < deadline2, "clock failed to advance after recovery");
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn overlapping_seeks_serialize_and_coalesce_to_latest_target() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    ops.set_playing_time_ms(5_000);
    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    // First seek runs esplusplayer_seek(10_000).
    assert_eq!(sink.seek(&m, Timestamp(10_000_000_000)), SeekAnswer::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.script.lock().unwrap().seek_targets, vec![10_000]);

    // Second seek while 10_000 is still in flight coalesces WITHOUT launching a second seek yet.
    assert_eq!(sink.seek(&m, Timestamp(20_000_000_000)), SeekAnswer::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.script.lock().unwrap().seek_targets, vec![10_000]);
    let vau = sample_video_au(Timestamp(20_000_000_000), sink.traits().bitstream.h264);
    assert_eq!(sink.submit(&m, &vau), Submit::Full);

    let mut clear_pre = Vec::new();
    sink.drain_events(&m, &mut clear_pre);

    // Late ReadyToSeek + SeekDone for superseded 10_000 triggers seek(20_000), keeps streams closed,
    // emits NO SeekReady/SeekDone, and keeps clock Unknown!
    let user = ops.current_user_ptr().expect("user_data registered");
    // SAFETY: `user` stays valid until `release()`.
    unsafe {
        espp::on_ready_to_seek(espp::STREAM_VIDEO, 10_000, user as *mut c_void);
        espp::on_seek_done(user as *mut c_void);
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.script.lock().unwrap().seek_targets, vec![10_000, 20_000]);
    assert_eq!(sink.submit(&m, &vau), Submit::Full);

    let mut mid_events = Vec::new();
    sink.drain_events(&m, &mut mid_events);
    assert!(
        !mid_events
            .iter()
            .any(|ev| matches!(ev, SinkEvent::SeekReady { .. } | SinkEvent::SeekDone)),
        "superseded seek must not emit SeekReady or SeekDone: {mid_events:?}"
    );
    std::thread::sleep(Duration::from_millis(75));
    assert_eq!(sink.clock(), ClockSample::Unknown);

    // Now complete seek(20_000) -> emits SeekReady(20_000), SeekDone, reopens submit, resumes clock.
    ops.set_playing_time_ms(20_000);
    // SAFETY: `user` stays valid until `release()`.
    unsafe {
        espp::on_ready_to_seek(espp::STREAM_VIDEO, 20_000, user as *mut c_void);
        espp::on_ready_to_seek(espp::STREAM_AUDIO, 20_000, user as *mut c_void);
        espp::on_seek_done(user as *mut c_void);
    }
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let mut final_events = Vec::new();
    sink.drain_events(&m, &mut final_events);
    assert!(final_events.iter().any(|ev| matches!(
        ev,
        SinkEvent::SeekReady { stream: StreamKind::Video, resume_from: Timestamp(20_000_000_000) }
    )));
    assert!(final_events.iter().any(|ev| matches!(ev, SinkEvent::SeekDone)));
    assert_eq!(sink.submit(&m, &vau), Submit::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let ClockSample::Known { media, .. } = sink.clock() {
            assert_eq!(media, Timestamp(20_000_000_000));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "clock never resumed after final SeekDone");
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn open_never_blocks_frame_on_ffmpeg_boot_and_demux_readiness_awaits_result() {
    let m = mt();
    let ops = Arc::new(FakeEsPlusOps::new());
    ops.set_hold_boot_ffmpeg(true);
    let sink = Arc::new(EsPlusSink::with_ops(ops.clone()));
    assert_eq!(ops.ffmpeg_boot_calls.load(Ordering::Acquire), 0, "no FFmpeg boot at sink creation");

    // 1) Frame thread returns OpenAnswer::Started immediately even while esplus-worker blocks in boot_ffmpeg().
    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    ops.wait_boot_ffmpeg_held();
    assert_eq!(sink.phase(), SinkPhase::Opening);
    assert_eq!(ops.load_calls.load(Ordering::Acquire), 0);

    // 2) Off-frame ensure_demux_ready() blocks until boot_ffmpeg() resolves and returns its exact bool.
    let (tx, rx) = std::sync::mpsc::channel();
    let demux_sink = Arc::clone(&sink);
    let waiter = std::thread::spawn(move || {
        let ready = demux_sink.ensure_demux_ready();
        let _ = tx.send(ready);
    });
    assert!(
        matches!(rx.recv_timeout(Duration::from_millis(30)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
        "ensure_demux_ready must block while boot_ffmpeg() is in flight"
    );

    ops.ffmpeg_boot_ok.store(true, Ordering::Release);
    ops.set_hold_boot_ffmpeg(false);
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), true);
    waiter.join().unwrap();
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops.load_calls.load(Ordering::Acquire), 1);

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));

    // 3) When boot_ffmpeg() returns false inside esplus-worker: ensure_demux_ready() returns false,
    //    load/create are never called, SinkEvent::Error + Opened(Err) are emitted, and sink returns to Idle.
    ops.ffmpeg_boot_ok.store(false, Ordering::Release);
    ops.set_hold_boot_ffmpeg(true);
    assert_eq!(sink.open(&m, &session, SinkEpoch(2)), OpenAnswer::Started);
    ops.wait_boot_ffmpeg_held();

    let (tx2, rx2) = std::sync::mpsc::channel();
    let demux_sink2 = Arc::clone(&sink);
    let waiter2 = std::thread::spawn(move || {
        let ready = demux_sink2.ensure_demux_ready();
        let _ = tx2.send(ready);
    });
    ops.set_hold_boot_ffmpeg(false);
    assert_eq!(rx2.recv_timeout(Duration::from_secs(2)).unwrap(), false);
    waiter2.join().unwrap();
    assert!(sink.wait_idle(Duration::from_secs(2)));

    assert_eq!(ops.load_calls.load(Ordering::Acquire), 1, "no libesplusplayer load after FFmpeg boot failure");
    assert_eq!(ops.create_calls.load(Ordering::Acquire), 1, "no esplusplayer_create after FFmpeg boot failure");
    assert_eq!(sink.phase(), SinkPhase::Idle);

    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(
        events.iter().any(|e| matches!(e, SinkEvent::Error { class: SinkErrorClass::Pipeline, code: -2 })),
        "expected SinkEvent::Error on FFmpeg boot failure: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(e, SinkEvent::Opened(Err(_)))),
        "expected SinkEvent::Opened(Err) on FFmpeg boot failure: {events:?}"
    );
}

#[test]
fn supported_at_open_rates_succeed_with_speed_audio_ok_and_unsupported_rates_refuse() {
    use plx_playback_contract::packet_sink::{OpenFacts, RateSupport};

    let _serial = plx_base::testlock::serial();
    let m = mt();
    assert_eq!(
        super::run::ESPLUS_TRAITS.rate,
        RateSupport::AtOpen { min_permille: 500, max_permille: 2000 }
    );

    // 1) Out-of-range rates are refused cleanly without touching worker/FFmpeg.
    let ops = Arc::new(FakeEsPlusOps::new());
    let sink = Arc::new(EsPlusSink::with_ops(ops.clone()));
    for bad in [250, 3000] {
        let mut bad_rate = sample_session_open();
        bad_rate.rate_permille = bad;
        assert_eq!(sink.open(&m, &bad_rate, SinkEpoch(1)), OpenAnswer::Refused);
        assert_eq!(sink.phase(), SinkPhase::Idle);
    }
    assert_eq!(ops.ffmpeg_boot_calls.load(Ordering::Acquire), 0);
    assert_eq!(ops.load_calls.load(Ordering::Acquire), 0);

    // 2) rate_permille == 0 normalizes to RATE_NORMAL (1000) and surfaces OpenFacts { applied_rate_permille: 1000 }.
    let mut default_rate = sample_session_open();
    default_rate.rate_permille = 0;
    assert_eq!(sink.open(&m, &default_rate, SinkEpoch(2)), OpenAnswer::Started);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert!(
        events.iter().any(|e| matches!(
            e,
            SinkEvent::Opened(Ok(OpenFacts { applied_rate_permille: 1000, .. }))
        )),
        "expected applied_rate_permille=1000 in Opened(Ok): {events:?}"
    );

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));

    // 3) Supported non-1x rate (1500 permille) scales video fps and emits SpeedAudioOk(true) on PrepareDone(true).
    let (sink_fast, ops_fast, probe_fast) = new_fake_sink();
    let mut fast_open = sample_session_open();
    fast_open.rate_permille = 1500;
    assert_eq!(sink_fast.open(&m, &fast_open, SinkEpoch(3)), OpenAnswer::Started);
    assert!(sink_fast.wait_idle(Duration::from_secs(2)));
    events.clear();
    sink_fast.drain_events(&m, &mut events);
    assert!(
        events.iter().any(|e| matches!(
            e,
            SinkEvent::Opened(Ok(OpenFacts { applied_rate_permille: 1500, .. }))
        )),
        "expected applied_rate_permille=1500 in Opened(Ok): {events:?}"
    );

    let mut cfg = sample_stream_config(sink_fast.traits());
    cfg.video.as_mut().unwrap().fps_num = 24_000;
    cfg.video.as_mut().unwrap().fps_den = 1_001;
    cfg.audio.as_mut().unwrap().kind = RouteAudioKind::Pcm(Ok(PcmFormat {
        sample_rate: 48_000,
        bits: 16,
        channels: 2,
        source_rate: 48_000,
    }));
    assert_eq!(sink_fast.configure(&m, &cfg), Verb::Ok);
    assert!(sink_fast.wait_idle(Duration::from_secs(2)));
    assert_eq!(ops_fast.script.lock().unwrap().video_fps, vec![(36_000, 1_001)]);
    probe_fast.native_prepared(&sink_fast, SinkEpoch(3));
    events.clear();
    sink_fast.drain_events(&m, &mut events);
    assert!(
        events.iter().any(|e| matches!(e, SinkEvent::SpeedAudioOk(true))),
        "expected SpeedAudioOk(true) on prepared 1.5x session: {events:?}"
    );
    assert_eq!(sink_fast.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink_fast.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_fast.finish_release(&m), Poll::Ready(ReleaseTail::Done));

    // 4) Non-1x audio codec rejection (set_audio_stream_info, PrepareDone(false), or -26476498)
    //    emits SpeedAudioOk(false) WITHOUT Error or Prepared(false) so load_failed never shadows 1x fallback;
    //    1x -26476498 before first picture emits AudioRefused + Error.
    let (sink_rej, ops_rej, _probe_rej) = new_fake_sink();
    assert_eq!(sink_rej.open(&m, &fast_open, SinkEpoch(4)), OpenAnswer::Started);
    assert!(sink_rej.wait_idle(Duration::from_secs(2)));
    ops_rej.script.lock().unwrap().set_audio_rc = -26476498;
    assert_eq!(sink_rej.configure(&m, &cfg), Verb::Ok);
    assert!(sink_rej.wait_idle(Duration::from_secs(2)));
    events.clear();
    sink_rej.drain_events(&m, &mut events);
    assert!(
        events.iter().any(|e| matches!(e, SinkEvent::SpeedAudioOk(false))),
        "expected SpeedAudioOk(false) on 1.5x audio setup refusal: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, SinkEvent::Error { .. } | SinkEvent::Prepared { ok: false })),
        "1.5x set_audio_stream_info refusal must not emit Error or Prepared(false): {events:?}"
    );
    assert_eq!(sink_rej.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink_rej.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_rej.finish_release(&m), Poll::Ready(ReleaseTail::Done));

    // PrepareDone(false) during 1.5x Priming emits SpeedAudioOk(false) without Prepared(false).
    let (sink_prep, _ops_prep, probe_prep) = new_fake_sink();
    assert_eq!(sink_prep.open(&m, &fast_open, SinkEpoch(5)), OpenAnswer::Started);
    assert!(sink_prep.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_prep.configure(&m, &cfg), Verb::Ok);
    assert!(sink_prep.wait_idle(Duration::from_secs(2)));
    let user_prep = probe_prep.wait_user_ptr(&sink_prep);
    // SAFETY: `user_prep` is valid until destroy == 0.
    unsafe { espp::on_prepare_done(false, user_prep as *mut c_void) };
    assert!(sink_prep.wait_idle(Duration::from_secs(2)));
    events.clear();
    sink_prep.drain_events(&m, &mut events);
    assert!(
        events.iter().any(|e| matches!(e, SinkEvent::SpeedAudioOk(false))),
        "expected SpeedAudioOk(false) on 1.5x PrepareDone(false): {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, SinkEvent::Prepared { ok: false } | SinkEvent::Error { .. })),
        "1.5x PrepareDone(false) must not emit Prepared(false) or Error: {events:?}"
    );
    assert_eq!(sink_prep.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink_prep.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_prep.finish_release(&m), Poll::Ready(ReleaseTail::Done));

    // Async Error(-26476498) during 1.5x Priming emits SpeedAudioOk(false) without Error.
    let (sink_async, _ops_async, probe_async) = new_fake_sink();
    assert_eq!(sink_async.open(&m, &fast_open, SinkEpoch(6)), OpenAnswer::Started);
    assert!(sink_async.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_async.configure(&m, &cfg), Verb::Ok);
    assert!(sink_async.wait_idle(Duration::from_secs(2)));
    let user_async = probe_async.wait_user_ptr(&sink_async);
    // SAFETY: `user_async` is valid until destroy == 0.
    unsafe { espp::on_error(-26476498, user_async as *mut c_void) };
    assert!(sink_async.wait_idle(Duration::from_secs(2)));
    events.clear();
    sink_async.drain_events(&m, &mut events);
    assert!(
        events.iter().any(|e| matches!(e, SinkEvent::SpeedAudioOk(false))),
        "expected SpeedAudioOk(false) on 1.5x -26476498: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, SinkEvent::Error { .. })),
        "1.5x -26476498 must not emit Error alongside SpeedAudioOk(false): {events:?}"
    );
    assert_eq!(sink_async.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink_async.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_async.finish_release(&m), Poll::Ready(ReleaseTail::Done));

    let (sink_1x, ops_1x, _probe_1x) = new_fake_sink();
    assert_eq!(sink_1x.open(&m, &sample_session_open(), SinkEpoch(7)), OpenAnswer::Started);
    assert!(sink_1x.wait_idle(Duration::from_secs(2)));
    ops_1x.script.lock().unwrap().set_audio_rc = -26476498;
    assert_eq!(sink_1x.configure(&m, &cfg), Verb::Ok);
    assert!(sink_1x.wait_idle(Duration::from_secs(2)));
    events.clear();
    sink_1x.drain_events(&m, &mut events);
    assert!(
        events.iter().any(|e| matches!(e, SinkEvent::AudioRefused)),
        "expected AudioRefused on 1x audio setup refusal: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(e, SinkEvent::Error { .. })),
        "1x audio setup refusal must still emit Error: {events:?}"
    );
    assert_eq!(sink_1x.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink_1x.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink_1x.finish_release(&m), Poll::Ready(ReleaseTail::Done));

    // 5) ES+ media ms -> content ns scales linearly with rate_permille (e.g. 60s media at 1.5x == 90s content).
    assert_eq!(super::run::esplus_media_ms_to_content_ns(60_000, 1000), 60_000_000_000);
    assert_eq!(super::run::esplus_media_ms_to_content_ns(60_000, 1500), 90_000_000_000);
    assert_eq!(super::run::esplus_media_ms_to_content_ns(60_000, 500), 30_000_000_000);
    assert_eq!(super::run::esplus_media_ms_to_content_ns(45_000, 2000), 90_000_000_000);
}

#[test]
fn pcm_s16le_clears_codec_data_computes_bitrate_and_submits_pcm_au() {
    let m = mt();
    let (sink, ops, probe) = new_fake_sink();
    assert!(sink.traits().pcm_s16le_only);
    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));

    let mut cfg = sample_stream_config(sink.traits());
    let audio = cfg.audio.as_mut().unwrap();
    audio.kind = RouteAudioKind::Pcm(Ok(PcmFormat {
        sample_rate: 48_000,
        bits: 16,
        channels: 2,
        source_rate: 96_000,
    }));
    audio.bitrate = 0;
    audio.codec_data = Some(vec![0xde, 0xad, 0xbe, 0xef]);

    assert_eq!(sink.configure(&m, &cfg), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    {
        let s = ops.script.lock().unwrap();
        assert_eq!(s.audio_infos, vec![(espp::AUDIO_MIME_PCM_S16LE, 2, 48_000)]);
        assert_eq!(s.audio_codec_data_lens, vec![0], "PCM S16LE must never forward compressed extradata");
        assert_eq!(s.audio_bitrates, vec![48_000 * 2 * 16], "zero bitrate normalized to PCM bit rate");
    }

    probe.native_prepared(&sink, SinkEpoch(1));
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    static PCM_BYTES: [u8; 64] = [0x12; 64];
    let audio_au = AccessUnit {
        stream: StreamKind::Audio,
        data: &PCM_BYTES,
        pts: Timestamp(40_000_000),
        duration: Some(Duration::from_millis(10)),
        key: KeyKind::Key,
        side: AuSide::None,
    };
    assert_eq!(sink.submit(&m, &audio_au), Submit::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let submitted = ops.submitted.lock().unwrap();
    assert_eq!(submitted.len(), 1);
    assert_eq!(submitted[0].stream_type, espp::STREAM_AUDIO);
    assert_eq!(submitted[0].pts_ms, 40);

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn picture_subtitles_route_to_feed_over_transparent_hole_display() {
    use plx_media::player::SubRect;
    use plx_playback_contract::packet_sink::DisplayKind;

    let m = mt();
    let (sink, _ops, probe) = new_fake_sink();
    assert_eq!(
        sink.traits().display,
        DisplayKind::HardwarePlane { hole: true, straight_alpha: true },
        "Tizen ES+ composites picture subtitles over a straight-alpha (0,0,0,0) GL video hole"
    );
    let facts = sink.display_facts();
    assert!(!facts.lacks_video_path);
    assert_eq!(facts.mode_tag, "esplus-overlay");

    let mut palette = Box::new([[0u8; 4]; 256]);
    palette[1] = [200, 100, 50, 128]; // straight-alpha translucent glyph texel
    let rect = SubRect { x: 10, y: 20, w: 2, h: 1, index: vec![0, 1], palette };
    assert_eq!(
        rect.to_rgba(),
        vec![0, 0, 0, 0, 200, 100, 50, 128],
        "straight-alpha RGBA overlay matches EsPlusSink DisplayKind::HardwarePlane {{ straight_alpha: true }}"
    );

    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.start(&m), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.phase(), SinkPhase::Presenting);

    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
}

#[test]
fn load_api_failure_unblocks_ensure_demux_ready_with_false() {
    let m = mt();
    let ops = Arc::new(FakeEsPlusOps::new());
    ops.script.lock().unwrap().load_error = Some(ApiLoadError::Api("missing libesplusplayer.so".into()));
    let sink = Arc::new(EsPlusSink::with_ops(ops.clone()));

    let (tx, rx) = std::sync::mpsc::channel();
    let demux_sink = Arc::clone(&sink);
    let waiter = std::thread::spawn(move || {
        let _ = tx.send(demux_sink.ensure_demux_ready());
    });

    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        false,
        "ops.load_api() failure must unblock ensure_demux_ready() returning false"
    );
    waiter.join().unwrap();
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.feed_unavailable(), Some(FeedUnavailableReason::DlopenFailed));
    assert_eq!(ops.create_calls.load(Ordering::Acquire), 0);
}

#[test]
fn machine_rejects_start_and_seek_in_priming_and_honors_start_paused() {
    use super::machine::{EsPlusEffect, EsPlusEvent};

    let m = mt();
    let (sink, _ops, probe) = new_fake_sink();
    assert!(sink.open_completes_by_event());
    assert_eq!(sink.effective_seek_style(), plx_playback_contract::packet_sink::SeekStyle::ReopenOnly);
    assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
    assert_eq!(sink.effective_seek_style(), plx_playback_contract::packet_sink::SeekStyle::ReopenOnly);
    probe.native_opened(&sink, SinkEpoch(1));
    assert_eq!(sink.effective_seek_style(), plx_playback_contract::packet_sink::SeekStyle::ReopenOnly);
    assert_eq!(sink.configure(&m, &sample_stream_config(sink.traits())), Verb::Ok);
    assert_eq!(sink.phase(), SinkPhase::Priming);
    assert_eq!(sink.effective_seek_style(), plx_playback_contract::packet_sink::SeekStyle::ReopenOnly);

    // Priming refuses start() and resume(), accepts pause(), and returns NeedsReopen for seek().
    assert_eq!(sink.start(&m), Verb::Refused(-38));
    assert_eq!(sink.resume(&m), Verb::Refused(-38));
    assert_eq!(sink.seek(&m, Timestamp(5_000_000_000)), SeekAnswer::NeedsReopen);
    assert_eq!(sink.phase(), SinkPhase::Priming);
    assert_eq!(sink.pause(&m), Verb::Ok);
    assert_eq!(sink.phase(), SinkPhase::Priming);

    // Prepared still refuses resume() and returns NeedsReopen for seek(), while start() succeeds.
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.phase(), SinkPhase::Prepared);
    assert_eq!(sink.effective_seek_style(), plx_playback_contract::packet_sink::SeekStyle::ReopenOnly);
    assert_eq!(sink.resume(&m), Verb::Refused(-38));
    assert_eq!(sink.seek(&m, Timestamp(5_000_000_000)), SeekAnswer::NeedsReopen);
    assert_eq!(sink.start(&m), Verb::Ok);
    assert_eq!(sink.phase(), SinkPhase::Presenting);
    assert_eq!(
        sink.effective_seek_style(),
        plx_playback_contract::packet_sink::SeekStyle::FlushAndRefeed
    );
    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));
    assert_eq!(sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));

    // Verify pure machine effects directly: StartRequested rejected in Priming;
    // PauseRequested in Priming/Prepared triggers RunWorkerStart + RunWorkerPause at Start.
    let mut machine = EsPlusMachine::new();
    let mut fx = Vec::new();
    let ep = SinkEpoch(9);
    machine.step_into(
        EsPlusEvent::OpenRequested { epoch: ep, has_video: true, has_audio: true, rate_permille: 1000 },
        &mut fx,
    );
    machine.step_into(
        EsPlusEvent::OpenCompleted { epoch: ep, bound: true, rc: 0, leaked: false },
        &mut fx,
    );
    machine.step_into(
        EsPlusEvent::ConfigureApplied { epoch: ep, has_video: true, has_audio: true, has_hdr_color: false },
        &mut fx,
    );
    fx.clear();
    machine.step_into(EsPlusEvent::StartRequested { epoch: ep }, &mut fx);
    assert!(fx.is_empty(), "StartRequested in Priming must be rejected: {fx:?}");
    assert_eq!(machine.phase(), SinkPhase::Priming);
    machine.step_into(EsPlusEvent::SeekRequested { epoch: ep, target_ms: 5_000 }, &mut fx);
    assert!(fx.is_empty(), "SeekRequested in Priming must be rejected: {fx:?}");
    assert_eq!(machine.phase(), SinkPhase::Priming);

    machine.step_into(EsPlusEvent::PauseRequested { epoch: ep }, &mut fx);
    assert!(fx.is_empty(), "PauseRequested in Priming records start_paused without RunWorkerPause");
    machine.step_into(
        EsPlusEvent::NativeCallback { epoch: ep, cb: espp::EsCallback::PrepareDone(true) },
        &mut fx,
    );
    assert_eq!(machine.phase(), SinkPhase::Prepared);
    fx.clear();
    machine.step_into(EsPlusEvent::SeekRequested { epoch: ep, target_ms: 5_000 }, &mut fx);
    assert!(fx.is_empty(), "SeekRequested in Prepared must be rejected: {fx:?}");
    assert_eq!(machine.phase(), SinkPhase::Prepared);

    machine.step_into(EsPlusEvent::StartRequested { epoch: ep }, &mut fx);
    assert_eq!(machine.phase(), SinkPhase::Presenting);
    assert_eq!(
        fx,
        vec![
            EsPlusEffect::RunWorkerStart { epoch: ep },
            EsPlusEffect::RunWorkerPause { epoch: ep },
        ]
    );
}

#[test]
fn unverified_matroska_color_omits_color_metadata_and_logs_once() {
    assert_eq!(std::mem::size_of::<espp::MatroskaColor>(), 136);
    let m = mt();
    let ops = Arc::new(FakeEsPlusOps::new());
    ops.matroska_color_verified.store(false, Ordering::Release);
    let sink = EsPlusSink::with_ops(Arc::clone(&ops) as Arc<dyn EsPlusOps>);
    let probe = EsPlusProbe { ops: Arc::clone(&ops) };

    let session = sample_session_open();
    assert_eq!(sink.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(&sink, SinkEpoch(1));

    let mut cfg = sample_stream_config(sink.traits());
    cfg.video.as_mut().unwrap().bit_depth = 10;
    cfg.video.as_mut().unwrap().color = Some(ContainerHdr {
        trc: 16,
        pri: 9,
        mc: 9,
        mastering: None,
        cll: Some((1000, 400)),
    });
    assert_eq!(sink.configure(&m, &cfg), Verb::Ok);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Video);
    probe.native_ready_for_data(&sink, SinkEpoch(1), StreamKind::Audio);
    probe.native_prepared(&sink, SinkEpoch(1));
    assert_eq!(sink.start(&m), Verb::Ok);

    let vau = sample_video_au(Timestamp(10_000_000), BitstreamFormat::AnnexB { in_band_params: true });
    assert_eq!(sink.submit(&m, &vau), Submit::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    // Seek re-arms HDR color on the sink machine, which must still be omitted and not re-emitted.
    assert_eq!(sink.seek(&m, Timestamp(5_000_000_000)), SeekAnswer::Accepted);
    probe.complete_seek(&sink, SinkEpoch(1), Timestamp(5_000_000_000));
    assert_eq!(sink.submit(&m, &vau), Submit::Accepted);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let mut events = Vec::new();
    sink.drain_events(&m, &mut events);
    assert_eq!(sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
    assert!(sink.wait_idle(Duration::from_secs(2)));

    let pkts = ops.submitted_packets();
    assert_eq!(pkts.len(), 2);
    assert!(pkts.iter().all(|p| !p.has_color), "unverified MatroskaColor must be omitted: {pkts:?}");
    let diag_count = events
        .iter()
        .filter(|ev| matches!(ev, SinkEvent::Diagnostic("matroska_color", _)))
        .count();
    assert_eq!(diag_count, 1, "expected exactly one matroska_color diagnostic event, got: {events:?}");
}

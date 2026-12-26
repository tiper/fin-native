//! Scriptable [`PacketSink`] test double and conformance suite.
//!
//! Compiled only for this crate's own tests and for dependents that enable `test-support` in
//! `[dev-dependencies]`.
#![deny(clippy::wildcard_enum_match_arm)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use plx_base::task::MainThread;

use crate::packet_sink::{
    AccessUnit, AuSide, AudioConfig, BitstreamFormat, BitstreamPrefs, ClockKind, ClockSample,
    ConfigureTiming, DisplayFacts, DisplayKind, KeyKind, OpenAnswer, OpenFacts, OpenHints,
    PacketSink, PictureSignal, RateSupport, Rect, ReleaseOutcome, ReleaseStyle, ReleaseTail,
    ReleaseTicket, RouteAudio, RouteAudioKind, RouteVideo, SeekAnswer, SeekResume, SeekStyle,
    SessionOpen, SinkEpoch, SinkEvent, SinkPhase, SinkTraits, Size, StreamConfig,
    StreamKind, Submit, Timestamp, TrackSwitch, Verb, VideoConfig, PrerollStyle,
};

/// One verb the engine forwarded to [`FakePacketSink`], with its scalar/summary arguments.
#[derive(Clone, Debug, PartialEq)]
pub enum FakeSinkCall {
    Open { start: Timestamp, rate_permille: i32, epoch: SinkEpoch },
    Configure { has_video: bool, has_audio: bool },
    Submit { stream: StreamKind, len: usize, pts: Timestamp, key: KeyKind },
    Start,
    Pause,
    Resume,
    SetVolume { percent: u8 },
    SetRate { permille: i32 },
    Seek { target: Timestamp },
    EndOfStream { stream: StreamKind },
    Place { src: Size, dst: Rect },
    Clock,
    DrainEvents,
    Release,
    FinishRelease,
    DisplayFacts,
}

/// Summary of an access unit accepted by [`FakePacketSink::submit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordedAu {
    pub stream: StreamKind,
    pub len: usize,
    pub pts: Timestamp,
    pub key: KeyKind,
}

/// Scripted responses for [`FakePacketSink`].
#[derive(Clone, Debug)]
pub struct FakeSinkScript {
    pub open_answer: OpenAnswer,
    pub configure_verb: Verb,
    pub start_verb: Verb,
    pub pause_verb: Verb,
    pub resume_verb: Verb,
    pub set_volume_verb: Verb,
    pub set_rate_verb: Verb,
    pub end_of_stream_verb: Verb,
    pub place_verb: Verb,
    /// When `None`, `seek` returns `NeedsReopen` for `SeekStyle::ReopenOnly` and `Accepted`
    /// otherwise.
    pub seek_answer: Option<SeekAnswer>,
    /// When `true`, `submit` returns [`Submit::Full`] without accepting the AU or emitting errors.
    pub backpressure: bool,
    /// Optional explicit override for `submit`.
    pub submit_override: Option<Submit>,
    pub clock: ClockSample,
    pub release_outcome: ReleaseOutcome,
    pub release_tail: ReleaseTail,
    /// When `true` and `traits.release == ReleaseStyle::Async`, `finish_release` returns
    /// `Poll::Pending` until [`FakeSinkHandle::complete_release`] is called.
    pub async_release_pending: bool,
    pub open_in_flight: bool,
    pub open_completes_by_event: bool,
    pub display_facts: DisplayFacts,
}

impl Default for FakeSinkScript {
    fn default() -> Self {
        Self {
            open_answer: OpenAnswer::Started,
            configure_verb: Verb::Ok,
            start_verb: Verb::Ok,
            pause_verb: Verb::Ok,
            resume_verb: Verb::Ok,
            set_volume_verb: Verb::Ok,
            set_rate_verb: Verb::Ok,
            end_of_stream_verb: Verb::Ok,
            place_verb: Verb::Ok,
            seek_answer: None,
            backpressure: false,
            submit_override: None,
            clock: ClockSample::Unknown,
            release_outcome: ReleaseOutcome::Released,
            release_tail: ReleaseTail::Done,
            async_release_pending: false,
            open_in_flight: false,
            open_completes_by_event: false,
            display_facts: DisplayFacts::NONE,
        }
    }
}

struct State {
    traits: SinkTraits,
    script: FakeSinkScript,
    calls: Vec<FakeSinkCall>,
    accepted_aus: Vec<RecordedAu>,
    mailbox: VecDeque<(SinkEpoch, SinkEvent)>,
    current_epoch: Option<SinkEpoch>,
    phase: SinkPhase,
    release_pending: bool,
}

impl State {
    fn new(traits: SinkTraits) -> Self {
        Self {
            traits,
            script: FakeSinkScript::default(),
            calls: Vec::new(),
            accepted_aus: Vec::new(),
            mailbox: VecDeque::new(),
            current_epoch: None,
            phase: SinkPhase::Idle,
            release_pending: false,
        }
    }
}

/// Test-side handle to a [`FakePacketSink`]: scripts answers, posts epoch-tagged events, and
/// reads the call and accepted-AU logs.
#[derive(Clone)]
pub struct FakeSinkHandle(Arc<Mutex<State>>);

impl FakeSinkHandle {
    pub fn script(&self, edit: impl FnOnce(&mut FakeSinkScript)) {
        edit(&mut self.0.lock().unwrap().script);
    }

    pub fn calls(&self) -> Vec<FakeSinkCall> {
        self.0.lock().unwrap().calls.clone()
    }

    pub fn clear_calls(&self) {
        self.0.lock().unwrap().calls.clear();
    }

    pub fn accepted_aus(&self) -> Vec<RecordedAu> {
        self.0.lock().unwrap().accepted_aus.clone()
    }

    pub fn clear_accepted_aus(&self) {
        self.0.lock().unwrap().accepted_aus.clear();
    }

    pub fn phase(&self) -> SinkPhase {
        self.0.lock().unwrap().phase
    }

    pub fn current_epoch(&self) -> Option<SinkEpoch> {
        self.0.lock().unwrap().current_epoch
    }

    /// Simulates a native/callback thread posting an epoch-tagged event into the sink's mailbox.
    /// Events carrying a stale epoch are fenced before `drain_events`.
    pub fn post_event(&self, epoch: SinkEpoch, event: SinkEvent) {
        let mut st = self.0.lock().unwrap();
        if st.current_epoch == Some(epoch) {
            if st.phase == SinkPhase::Opening {
                match &event {
                    SinkEvent::Opened(Ok(_)) => {
                        st.phase = match st.traits.configure {
                            ConfigureTiming::AtOpen => SinkPhase::Priming,
                            ConfigureTiming::AfterProbe => SinkPhase::Configuring,
                        };
                    }
                    SinkEvent::Opened(Err(_)) => {
                        st.phase = SinkPhase::Idle;
                    }
                    SinkEvent::ReadyForData { .. }
                    | SinkEvent::Prepared { .. }
                    | SinkEvent::PictureRouted
                    | SinkEvent::FirstPicture
                    | SinkEvent::Position { .. }
                    | SinkEvent::Presented { .. }
                    | SinkEvent::Dropped { .. }
                    | SinkEvent::SeekReady { .. }
                    | SinkEvent::SeekDone
                    | SinkEvent::Underrun { .. }
                    | SinkEvent::Eos
                    | SinkEvent::DecoderRevoked
                    | SinkEvent::AudioRefused
                    | SinkEvent::SourceFacts { .. }
                    | SinkEvent::SpeedAudioOk(_)
                    | SinkEvent::Error { .. }
                    | SinkEvent::Diagnostic(_, _) => {}
                }
            }
            st.mailbox.push_back((epoch, event));
        }
    }

    /// Simulates an asynchronous native release completing so the next `finish_release` returns
    /// `Poll::Ready`.
    pub fn complete_release(&self) {
        self.0.lock().unwrap().release_pending = false;
    }
}

/// Scriptable [`PacketSink`] implementation for contract and engine tests.
pub struct FakePacketSink {
    traits: SinkTraits,
    state: Arc<Mutex<State>>,
}

impl FakePacketSink {
    pub fn new(traits: SinkTraits) -> (Self, FakeSinkHandle) {
        let state = Arc::new(Mutex::new(State::new(traits)));
        (
            Self {
                traits,
                state: Arc::clone(&state),
            },
            FakeSinkHandle(state),
        )
    }

    pub fn with_traits(traits: SinkTraits) -> Self {
        Self::new(traits).0
    }

    pub fn handle(&self) -> FakeSinkHandle {
        FakeSinkHandle(Arc::clone(&self.state))
    }

    /// Preset traits matching Starfish (`AtOpen`, `Pushed` clock, `InPlace` seek, `Blocking` release).
    pub const fn starfish_like_traits() -> SinkTraits {
        SinkTraits {
            bitstream: BitstreamPrefs {
                h264: BitstreamFormat::AnnexB { in_band_params: true },
                hevc: BitstreamFormat::AnnexB { in_band_params: true },
                av1: BitstreamFormat::LengthPrefixed { needs_codec_data: false },
                aac_adts: true,
            },
            clock: ClockKind::Pushed { nominal_hz: 5 },
            first_picture: PictureSignal::Event,
            presented_counter: true,
            seek: SeekStyle::InPlace { resume: SeekResume::SameTarget },
            preroll: PrerollStyle::PlayAtOpenUnlessPriming,
            configure: ConfigureTiming::AtOpen,
            release: ReleaseStyle::Blocking { off_frame: true },
            display: DisplayKind::HardwarePlane { hole: false, straight_alpha: true },
            rate: RateSupport::AtOpen { min_permille: 500, max_permille: 2000 },
            audio_pts_offset: true,
            track_switch: TrackSwitch::Reopen,
            pcm_s16le_only: false,
        }
    }

    /// Preset traits matching Tizen `esplusplayer` (`AfterProbe`, `Polled` clock, `FlushAndRefeed`, `Async` release).
    pub const fn esplus_like_traits() -> SinkTraits {
        SinkTraits {
            bitstream: BitstreamPrefs {
                h264: BitstreamFormat::AnnexB { in_band_params: true },
                hevc: BitstreamFormat::AnnexB { in_band_params: true },
                av1: BitstreamFormat::LengthPrefixed { needs_codec_data: true },
                aac_adts: false,
            },
            clock: ClockKind::Polled,
            first_picture: PictureSignal::None,
            presented_counter: false,
            seek: SeekStyle::FlushAndRefeed,
            preroll: PrerollStyle::FeedUntilPrepared { per_stream: true },
            configure: ConfigureTiming::AfterProbe,
            release: ReleaseStyle::Async,
            display: DisplayKind::HardwarePlane { hole: true, straight_alpha: true },
            rate: RateSupport::None,
            audio_pts_offset: false,
            track_switch: TrackSwitch::Reopen,
            pcm_s16le_only: true,
        }
    }

    /// Preset traits matching desktop host sink (`AtOpen`, `Polled` clock, `ReopenOnly`, `Blocking` release).
    pub const fn host_like_traits() -> SinkTraits {
        SinkTraits {
            bitstream: BitstreamPrefs {
                h264: BitstreamFormat::LengthPrefixed { needs_codec_data: false },
                hevc: BitstreamFormat::LengthPrefixed { needs_codec_data: false },
                av1: BitstreamFormat::LengthPrefixed { needs_codec_data: false },
                aac_adts: false,
            },
            clock: ClockKind::Polled,
            first_picture: PictureSignal::Event,
            presented_counter: false,
            seek: SeekStyle::ReopenOnly,
            preroll: PrerollStyle::PlayAtOpenUnlessPriming,
            configure: ConfigureTiming::AtOpen,
            release: ReleaseStyle::Blocking { off_frame: false },
            display: DisplayKind::AppComposited,
            rate: RateSupport::AtOpen { min_permille: 500, max_permille: 2000 },
            audio_pts_offset: false,
            track_switch: TrackSwitch::Reopen,
            pcm_s16le_only: false,
        }
    }
}

impl PacketSink for FakePacketSink {
    fn traits(&self) -> &SinkTraits {
        &self.traits
    }

    fn open(&self, _mt: &MainThread, session: &SessionOpen, epoch: SinkEpoch) -> OpenAnswer {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Open {
            start: session.start,
            rate_permille: session.rate_permille,
            epoch,
        });
        let ans = st.script.open_answer;
        if ans == OpenAnswer::Started {
            st.current_epoch = Some(epoch);
            // Drop any events left from an earlier epoch so they never reach drain_events.
            st.mailbox.retain(|(ev_epoch, _)| *ev_epoch == epoch);
            st.release_pending = false;
            st.phase = if st.script.open_in_flight {
                SinkPhase::Opening
            } else {
                match st.traits.configure {
                    ConfigureTiming::AtOpen => SinkPhase::Priming,
                    ConfigureTiming::AfterProbe => SinkPhase::Configuring,
                }
            };
        }
        ans
    }

    fn configure(&self, _mt: &MainThread, streams: &StreamConfig) -> Verb {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Configure {
            has_video: streams.video.is_some(),
            has_audio: streams.audio.is_some(),
        });
        let verb = st.script.configure_verb;
        if verb == Verb::Ok && st.phase == SinkPhase::Configuring {
            st.phase = SinkPhase::Priming;
        }
        verb
    }

    fn submit(&self, _mt: &MainThread, au: &AccessUnit<'_>) -> Submit {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Submit {
            stream: au.stream,
            len: au.data.len(),
            pts: au.pts,
            key: au.key,
        });
        let outcome = if let Some(override_submit) = st.script.submit_override {
            override_submit
        } else if st.script.backpressure {
            Submit::Full
        } else {
            Submit::Accepted
        };
        if outcome == Submit::Accepted {
            st.accepted_aus.push(RecordedAu {
                stream: au.stream,
                len: au.data.len(),
                pts: au.pts,
                key: au.key,
            });
        }
        outcome
    }

    fn start(&self, _mt: &MainThread) -> Verb {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Start);
        let verb = st.script.start_verb;
        if verb == Verb::Ok {
            st.phase = SinkPhase::Presenting;
        }
        verb
    }

    fn pause(&self, _mt: &MainThread) -> Verb {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Pause);
        st.script.pause_verb
    }

    fn resume(&self, _mt: &MainThread) -> Verb {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Resume);
        st.script.resume_verb
    }

    fn set_volume(&self, _mt: &MainThread, percent: u8) -> Verb {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::SetVolume { percent });
        st.script.set_volume_verb
    }

    fn set_rate(&self, _mt: &MainThread, permille: i32) -> Verb {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::SetRate { permille });
        st.script.set_rate_verb
    }

    fn seek(&self, _mt: &MainThread, target: Timestamp) -> SeekAnswer {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Seek { target });
        if let Some(ans) = st.script.seek_answer {
            return ans;
        }
        match st.traits.seek {
            SeekStyle::InPlace { .. } | SeekStyle::FlushAndRefeed => SeekAnswer::Accepted,
            SeekStyle::ReopenOnly => SeekAnswer::NeedsReopen,
        }
    }

    fn end_of_stream(&self, _mt: &MainThread, stream: StreamKind) -> Verb {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::EndOfStream { stream });
        st.script.end_of_stream_verb
    }

    fn place(&self, _mt: &MainThread, src: Size, dst: Rect) -> Verb {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Place { src, dst });
        st.script.place_verb
    }

    fn clock(&self) -> ClockSample {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Clock);
        st.script.clock
    }

    fn drain_events(&self, _mt: &MainThread, out: &mut Vec<SinkEvent>) {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::DrainEvents);
        let active = st.current_epoch;
        while let Some((ev_epoch, ev)) = st.mailbox.pop_front() {
            if Some(ev_epoch) == active {
                if matches!(ev, SinkEvent::Prepared { ok: true }) && st.phase == SinkPhase::Priming {
                    st.phase = SinkPhase::Prepared;
                }
                out.push(ev);
            }
        }
    }

    fn release(&self, _ticket: ReleaseTicket) -> ReleaseOutcome {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::Release);
        st.current_epoch = None;
        st.mailbox.clear();
        st.phase = SinkPhase::Releasing;
        st.release_pending = matches!(st.traits.release, ReleaseStyle::Async)
            && st.script.async_release_pending;
        st.script.release_outcome.clone()
    }

    fn finish_release(&self, _mt: &MainThread) -> Poll<ReleaseTail> {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::FinishRelease);
        if st.release_pending {
            return Poll::Pending;
        }
        let tail = st.script.release_tail;
        st.phase = match tail {
            ReleaseTail::Done => SinkPhase::Idle,
            ReleaseTail::Quarantined => SinkPhase::Quarantined,
        };
        Poll::Ready(tail)
    }

    fn display_facts(&self) -> DisplayFacts {
        let mut st = self.state.lock().unwrap();
        st.calls.push(FakeSinkCall::DisplayFacts);
        st.script.display_facts
    }

    fn phase(&self) -> SinkPhase {
        self.state.lock().unwrap().phase
    }

    fn open_worker_finished(&self) -> bool {
        self.state.lock().unwrap().phase != SinkPhase::Opening
    }

    fn open_completes_by_event(&self) -> bool {
        self.state.lock().unwrap().script.open_completes_by_event
    }
}

/// Native-side probe hooks allowing [`run_packet_sink_conformance`] to drive any [`PacketSink`]
/// (both [`FakePacketSink`] and real platform sinks under a host double).
pub trait PacketSinkProbe<S: PacketSink> {
    /// Post a native callback event tagged with `epoch`.
    fn post_event(&self, sink: &S, epoch: SinkEpoch, event: SinkEvent);

    /// Complete the native open for `epoch`.
    fn native_opened(&self, sink: &S, epoch: SinkEpoch) {
        self.post_event(
            sink,
            epoch,
            SinkEvent::Opened(Ok(OpenFacts {
                audio_pts_offset_ns: 0,
                applied_rate_permille: crate::RATE_NORMAL,
            })),
        );
    }

    /// Signal that the sink can accept access units for `stream`.
    fn native_ready_for_data(&self, sink: &S, epoch: SinkEpoch, stream: StreamKind) {
        self.post_event(sink, epoch, SinkEvent::ReadyForData { stream });
    }

    /// Signal that preroll succeeded and the sink is prepared to start.
    fn native_prepared(&self, sink: &S, epoch: SinkEpoch) {
        self.post_event(sink, epoch, SinkEvent::Prepared { ok: true });
    }

    /// Put the sink into backpressure so the next `submit` returns [`Submit::Full`].
    fn arm_backpressure(&self, sink: &S);

    /// Clear backpressure so `submit` accepts AUs again.
    fn clear_backpressure(&self, sink: &S);

    /// Optional count of AUs accepted by the sink (used to verify `Submit::Full` did not drop or
    /// duplicate).
    fn accepted_au_count(&self, _sink: &S) -> Option<usize> {
        None
    }

    /// Complete an in-flight seek natively for `epoch`.
    fn complete_seek(&self, sink: &S, epoch: SinkEpoch, target: Timestamp);

    /// Complete an async release when `traits().release == ReleaseStyle::Async`.
    fn complete_release(&self, sink: &S, epoch: SinkEpoch);
}

/// Conformance probe for [`FakePacketSink`].
pub struct FakeSinkProbe;

impl PacketSinkProbe<FakePacketSink> for FakeSinkProbe {
    fn post_event(&self, sink: &FakePacketSink, epoch: SinkEpoch, event: SinkEvent) {
        sink.handle().post_event(epoch, event);
    }

    fn arm_backpressure(&self, sink: &FakePacketSink) {
        sink.handle().script(|s| s.backpressure = true);
    }

    fn clear_backpressure(&self, sink: &FakePacketSink) {
        sink.handle().script(|s| s.backpressure = false);
    }

    fn accepted_au_count(&self, sink: &FakePacketSink) -> Option<usize> {
        Some(sink.handle().accepted_aus().len())
    }

    fn complete_seek(&self, sink: &FakePacketSink, epoch: SinkEpoch, target: Timestamp) {
        let h = sink.handle();
        match sink.traits().seek {
            SeekStyle::InPlace { .. } => {
                h.post_event(epoch, SinkEvent::SeekReady { stream: StreamKind::Video, resume_from: target });
                h.post_event(epoch, SinkEvent::SeekDone);
            }
            SeekStyle::FlushAndRefeed => {
                h.post_event(epoch, SinkEvent::SeekDone);
            }
            SeekStyle::ReopenOnly => {}
        }
    }

    fn complete_release(&self, sink: &FakePacketSink, _epoch: SinkEpoch) {
        sink.handle().complete_release();
    }
}

fn mt() -> MainThread {
    // SAFETY: host test thread stands in for the main loop thread.
    unsafe { MainThread::assume() }
}

/// Minimal [`SessionOpen`] fixture for conformance tests.
pub fn sample_session_open() -> SessionOpen {
    SessionOpen {
        start: Timestamp(0),
        rate_permille: crate::RATE_NORMAL,
        video: Some(RouteVideo {
            codec: "h264".into(),
            max_raster: (1920, 1080),
            fps: 24.0,
            bit_depth: 8,
            dovi: None,
            force_direct_play: false,
        }),
        audio: Some(RouteAudio {
            kind: RouteAudioKind::Codec("aac".into()),
            codec: "aac".into(),
            channels: 2,
            atmos: false,
            pcm_is_lossy: false,
        }),
        hints: OpenHints {
            app_id: "com.beb.plxnative".into(),
            with_fps: true,
            suppress_dv_node: false,
            start_paused: false,
            seek_preroll: false,
            no_audio: false,
            is_sample: false,
            force_direct_play: false,
            envelope_override: None,
            original_dv: Default::default(),
        },
    }
}

const SAMPLE_H264_SPS: [u8; 27] = [
    0x67, 0x64, 0x00, 0x28, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0xc0, 0x44, 0x00, 0x00,
    0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xc0, 0x3c, 0x60, 0xc6, 0x58,
];
const SAMPLE_H264_PPS: [u8; 6] = [0x68, 0xeb, 0xe0, 0x65, 0x2c, 0x8b];

const fn build_sample_h264_idr() -> [u8; 558] {
    const HEAD: [u8; 51] = [
        0x65, 0x88, 0x84, 0x00, 0xff, 0xf0, 0x7b, 0xe1, 0xa0, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0xc3, 0xe0, 0x00, 0x00, 0x03, 0x00, 0x01,
        0x32, 0xc0, 0x00, 0x00, 0x03, 0x00, 0x03, 0xc8, 0x00, 0x00, 0x03, 0x00, 0x00, 0x14, 0x48,
        0x00, 0x00, 0x03, 0x00, 0x00, 0x94,
    ];
    let mut out = [0u8; 558];
    let mut i = 0;
    while i < HEAD.len() {
        out[i] = HEAD[i];
        i += 1;
    }
    let mut c = 0;
    while c < 168 {
        out[i] = 0x00;
        out[i + 1] = 0x00;
        out[i + 2] = 0x03;
        i += 3;
        c += 1;
    }
    out[i] = 0x00;
    out[i + 1] = 0x09;
    out[i + 2] = 0x99;
    out
}

const fn build_sample_h264_avcc() -> [u8; 48] {
    let mut out = [0u8; 48];
    out[0] = 0x01; // configurationVersion
    out[1] = 0x64; // High profile (100)
    out[2] = 0x00; // profile_compatibility
    out[3] = 0x28; // level 4.0 (40)
    out[4] = 0xff; // lengthSizeMinusOne = 3 (4-byte NALU length)
    out[5] = 0xe1; // numOfSequenceParameterSets = 1
    out[6] = 0x00;
    out[7] = SAMPLE_H264_SPS.len() as u8;
    let mut i = 0;
    while i < SAMPLE_H264_SPS.len() {
        out[8 + i] = SAMPLE_H264_SPS[i];
        i += 1;
    }
    let pps_off = 8 + SAMPLE_H264_SPS.len();
    out[pps_off] = 0x01; // numOfPictureParameterSets = 1
    out[pps_off + 1] = 0x00;
    out[pps_off + 2] = SAMPLE_H264_PPS.len() as u8;
    let mut j = 0;
    while j < SAMPLE_H264_PPS.len() {
        out[pps_off + 3 + j] = SAMPLE_H264_PPS[j];
        j += 1;
    }
    let ext = pps_off + 3 + SAMPLE_H264_PPS.len();
    out[ext] = 0xfd;
    out[ext + 1] = 0xf8;
    out[ext + 2] = 0xf8;
    out[ext + 3] = 0x00;
    out
}

const fn build_sample_h264_annexb_in_band() -> [u8; 603] {
    let idr = build_sample_h264_idr();
    let mut out = [0u8; 603];
    let mut p = 0;
    out[p + 3] = 0x01;
    p += 4;
    let mut i = 0;
    while i < SAMPLE_H264_SPS.len() {
        out[p + i] = SAMPLE_H264_SPS[i];
        i += 1;
    }
    p += SAMPLE_H264_SPS.len();
    out[p + 3] = 0x01;
    p += 4;
    let mut j = 0;
    while j < SAMPLE_H264_PPS.len() {
        out[p + j] = SAMPLE_H264_PPS[j];
        j += 1;
    }
    p += SAMPLE_H264_PPS.len();
    out[p + 3] = 0x01;
    p += 4;
    let mut k = 0;
    while k < idr.len() {
        out[p + k] = idr[k];
        k += 1;
    }
    out
}

const fn build_sample_h264_annexb_idr() -> [u8; 562] {
    let idr = build_sample_h264_idr();
    let mut out = [0u8; 562];
    out[3] = 0x01;
    let mut k = 0;
    while k < idr.len() {
        out[4 + k] = idr[k];
        k += 1;
    }
    out
}

const fn build_sample_h264_length_prefixed_idr() -> [u8; 562] {
    let idr = build_sample_h264_idr();
    let len = (idr.len() as u32).to_be_bytes();
    let mut out = [0u8; 562];
    out[0] = len[0];
    out[1] = len[1];
    out[2] = len[2];
    out[3] = len[3];
    let mut k = 0;
    while k < idr.len() {
        out[4 + k] = idr[k];
        k += 1;
    }
    out
}

/// Minimal [`StreamConfig`] fixture for conformance tests.
pub fn sample_stream_config(traits: &SinkTraits) -> StreamConfig {
    static AVCC: [u8; 48] = build_sample_h264_avcc();
    let video_codec_data = match traits.bitstream.h264 {
        BitstreamFormat::LengthPrefixed { needs_codec_data: true } => Some(AVCC.to_vec()),
        BitstreamFormat::LengthPrefixed { needs_codec_data: false }
        | BitstreamFormat::AnnexB { .. } => None,
    };
    let audio_codec_data = if traits.bitstream.aac_adts {
        None
    } else {
        // 48 kHz stereo AAC-LC AudioSpecificConfig (objectType=2, freqIdx=3, ch=2).
        Some(vec![0x11, 0x90])
    };
    StreamConfig {
        video: Some(VideoConfig {
            codec: "h264".into(),
            codec_data: video_codec_data,
            bitstream: traits.bitstream.h264,
            coded_size: Size { w: 1920, h: 1080 },
            fps_num: 24,
            fps_den: 1,
            bit_depth: 8,
            color: None,
        }),
        audio: Some(AudioConfig {
            kind: RouteAudioKind::Codec("aac".into()),
            sample_rate: 48_000,
            channels: 2,
            bitrate: 128_000,
            codec_data: audio_codec_data,
        }),
    }
}

fn sample_video_au(pts: Timestamp, format: BitstreamFormat) -> AccessUnit<'static> {
    // Valid 1920x1080 High@L4.0 H.264 IDR frame matching `sample_stream_config`'s SPS/PPS/avcC.
    static ANNEX_B_IN_BAND: [u8; 603] = build_sample_h264_annexb_in_band();
    static ANNEX_B_IDR: [u8; 562] = build_sample_h264_annexb_idr();
    static LENGTH_PREFIXED_IDR: [u8; 562] = build_sample_h264_length_prefixed_idr();
    let data: &'static [u8] = match format {
        BitstreamFormat::AnnexB { in_band_params: true } => &ANNEX_B_IN_BAND,
        BitstreamFormat::AnnexB { in_band_params: false } => &ANNEX_B_IDR,
        BitstreamFormat::LengthPrefixed { .. } => &LENGTH_PREFIXED_IDR,
    };
    AccessUnit {
        stream: StreamKind::Video,
        data,
        pts,
        duration: Some(Duration::from_millis(41)),
        key: KeyKind::Key,
        side: AuSide::None,
    }
}

fn sample_audio_au(pts: Timestamp, adts: bool) -> AccessUnit<'static> {
    static ADTS_DATA: [u8; 8] = [0xFF, 0xF1, 0x4C, 0x80, 0x01, 0x1F, 0xFC, 0xDE];
    static RAW_DATA: [u8; 6] = [0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C];
    AccessUnit {
        stream: StreamKind::Audio,
        data: if adts { &ADTS_DATA } else { &RAW_DATA },
        pts,
        duration: Some(Duration::from_millis(21)),
        key: KeyKind::Key,
        side: AuSide::None,
    }
}

fn settle_release<S: PacketSink, P: PacketSinkProbe<S> + ?Sized>(
    sink: &S,
    probe: &P,
    epoch: SinkEpoch,
) {
    let mt = mt();
    assert_eq!(sink.release(ReleaseTicket::issue(&mt)), ReleaseOutcome::Released);
    match sink.traits().release {
        ReleaseStyle::Blocking { .. } => {
            assert_eq!(sink.finish_release(&mt), Poll::Ready(ReleaseTail::Done));
        }
        ReleaseStyle::Async => {
            let poll = sink.finish_release(&mt);
            assert!(matches!(poll, Poll::Pending | Poll::Ready(ReleaseTail::Done)));
            if poll.is_pending() {
                probe.complete_release(sink, epoch);
                assert_eq!(sink.finish_release(&mt), Poll::Ready(ReleaseTail::Done));
            }
        }
    }
}

fn open_and_prime<S: PacketSink, P: PacketSinkProbe<S> + ?Sized>(
    sink: &S,
    probe: &P,
    epoch: SinkEpoch,
) {
    let mt = mt();
    let session = sample_session_open();
    assert_eq!(sink.open(&mt, &session, epoch), OpenAnswer::Started);
    probe.native_opened(sink, epoch);
    if sink.traits().configure == ConfigureTiming::AfterProbe {
        assert_eq!(sink.configure(&mt, &sample_stream_config(sink.traits())), Verb::Ok);
    }
    probe.native_ready_for_data(sink, epoch, StreamKind::Video);
    if matches!(sink.traits().preroll, PrerollStyle::FeedUntilPrepared { per_stream: true }) {
        probe.native_ready_for_data(sink, epoch, StreamKind::Audio);
    }
    let mut setup_events = Vec::new();
    sink.drain_events(&mt, &mut setup_events);
    assert!(
        setup_events.iter().any(|e| matches!(e, SinkEvent::Opened(Ok(_)))),
        "expected Opened(Ok) during open_and_prime: {setup_events:?}"
    );
    assert!(
        setup_events
            .iter()
            .any(|e| matches!(e, SinkEvent::ReadyForData { stream: StreamKind::Video })),
        "expected ReadyForData(Video) during open_and_prime: {setup_events:?}"
    );
}

fn open_and_start_for_seek<S: PacketSink, P: PacketSinkProbe<S> + ?Sized>(
    sink: &S,
    probe: &P,
    epoch: SinkEpoch,
) {
    let mt = mt();
    open_and_prime(sink, probe, epoch);
    match sink.traits().preroll {
        PrerollStyle::PlayAtOpenUnlessPriming => {
            assert!(matches!(sink.start(&mt), Verb::Ok | Verb::NoOp));
        }
        PrerollStyle::FeedUntilPrepared { per_stream } => {
            assert_eq!(
                sink.submit(&mt, &sample_video_au(Timestamp(0), sink.traits().bitstream.h264)),
                Submit::Accepted
            );
            if per_stream {
                assert_eq!(
                    sink.submit(&mt, &sample_audio_au(Timestamp(0), sink.traits().bitstream.aac_adts)),
                    Submit::Accepted
                );
            }
            probe.native_prepared(sink, epoch);
            let mut events = Vec::new();
            sink.drain_events(&mt, &mut events);
            assert!(
                events.iter().any(|e| matches!(e, SinkEvent::Prepared { ok: true })),
                "FeedUntilPrepared requires Prepared {{ ok: true }} before start(): {events:?}"
            );
            assert_eq!(sink.start(&mt), Verb::Ok);
        }
    }
    let mut trailing = Vec::new();
    sink.drain_events(&mt, &mut trailing);
}

/// Runs the shared `PacketSink` conformance invariants against a fresh sink per test case.
///
/// Covers:
/// 1. Epoch scoping across `open` and `release` (stale-epoch events never reach `drain_events`);
/// 2. `Submit::Full` backpressure drops no AUs and emits no spurious `SinkEvent::Error`;
/// 3. Seek protocol (`SeekReady` precedes `SeekDone` for `InPlace`, consistent with `traits().seek`);
/// 4. `ReleaseTicket` issued via `&MainThread` and `release` + `finish_release` lifecycle;
/// 5. `submit()` never invokes `drain_events` or corrupts pending drained events.
pub fn run_packet_sink_conformance<S: PacketSink, P: PacketSinkProbe<S> + ?Sized>(
    make: impl Fn() -> S,
    probe: &P,
) {
    conformance_epoch_scoping(&make(), probe);
    conformance_backpressure_preserves_aus_and_emits_no_error(&make(), probe);
    conformance_seek_protocol(&make(), probe);
    conformance_release_lifecycle(&make(), probe);
    conformance_submit_does_not_drain_or_corrupt_events(&make(), probe);
}

fn conformance_epoch_scoping<S: PacketSink, P: PacketSinkProbe<S> + ?Sized>(sink: &S, probe: &P) {
    let mt = mt();
    let session = sample_session_open();
    assert_eq!(sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);

    let live_e1 = SinkEvent::Diagnostic("epoch1", "live".into());
    probe.post_event(sink, SinkEpoch(1), live_e1.clone());
    let mut events = Vec::new();
    sink.drain_events(&mt, &mut events);
    assert!(events.contains(&live_e1), "current-epoch event must surface: {events:?}");

    let stale_before = SinkEvent::Diagnostic("stale", "before_release".into());
    probe.post_event(sink, SinkEpoch(1), stale_before.clone());

    settle_release(sink, probe, SinkEpoch(1));

    assert_eq!(sink.open(&mt, &session, SinkEpoch(2)), OpenAnswer::Started);
    let stale_after = SinkEvent::Diagnostic("stale", "after_reopen".into());
    let live_e2 = SinkEvent::Diagnostic("epoch2", "fresh".into());
    probe.post_event(sink, SinkEpoch(1), stale_after.clone());
    probe.post_event(sink, SinkEpoch(2), live_e2.clone());

    events.clear();
    sink.drain_events(&mt, &mut events);
    assert!(!events.contains(&stale_before), "stale pre-release event leaked: {events:?}");
    assert!(!events.contains(&stale_after), "stale post-reopen event leaked: {events:?}");
    assert!(events.contains(&live_e2), "new-epoch event missing: {events:?}");

    events.clear();
    sink.drain_events(&mt, &mut events);
    assert!(events.is_empty(), "drain_events must consume events once: {events:?}");
    settle_release(sink, probe, SinkEpoch(2));
}

fn conformance_backpressure_preserves_aus_and_emits_no_error<
    S: PacketSink,
    P: PacketSinkProbe<S> + ?Sized,
>(
    sink: &S,
    probe: &P,
) {
    let mt = mt();
    open_and_prime(sink, probe, SinkEpoch(1));

    let au = sample_video_au(Timestamp(1_000_000), sink.traits().bitstream.h264);
    probe.arm_backpressure(sink);
    assert_eq!(sink.submit(&mt, &au), Submit::Full);

    let mut events = Vec::new();
    sink.drain_events(&mt, &mut events);
    assert!(
        !events.iter().any(|e| matches!(e, SinkEvent::Error { .. })),
        "Submit::Full backpressure must not emit SinkEvent::Error: {events:?}"
    );

    probe.clear_backpressure(sink);
    assert_eq!(sink.submit(&mt, &au), Submit::Accepted);
    if let Some(count) = probe.accepted_au_count(sink) {
        assert_eq!(count, 1, "rejected/full submission must neither drop nor duplicate the AU");
    }
    settle_release(sink, probe, SinkEpoch(1));
}

fn conformance_seek_protocol<S: PacketSink, P: PacketSinkProbe<S> + ?Sized>(sink: &S, probe: &P) {
    let mt = mt();
    open_and_start_for_seek(sink, probe, SinkEpoch(1));

    let target = Timestamp(5_000_000_000);
    let answer = sink.seek(&mt, target);
    let mut events = Vec::new();
    match sink.traits().seek {
        SeekStyle::ReopenOnly => {
            assert_eq!(answer, SeekAnswer::NeedsReopen);
            sink.drain_events(&mt, &mut events);
            assert!(
                !events.iter().any(|e| matches!(e, SinkEvent::SeekDone)),
                "ReopenOnly seek must not emit SeekDone: {events:?}"
            );
        }
        SeekStyle::InPlace { .. } => {
            assert!(matches!(answer, SeekAnswer::Accepted | SeekAnswer::NeedsReopen));
            if answer == SeekAnswer::Accepted {
                probe.complete_seek(sink, SinkEpoch(1), target);
                sink.drain_events(&mt, &mut events);
                let ready_pos = events
                    .iter()
                    .position(|e| matches!(e, SinkEvent::SeekReady { .. }));
                let done_pos = events.iter().position(|e| matches!(e, SinkEvent::SeekDone));
                let (Some(r), Some(d)) = (ready_pos, done_pos) else {
                    panic!("InPlace accepted seek must emit SeekReady before SeekDone: {events:?}");
                };
                assert!(r < d, "SeekReady ({r}) must precede SeekDone ({d}): {events:?}");
            }
        }
        SeekStyle::FlushAndRefeed => {
            assert!(matches!(answer, SeekAnswer::Accepted | SeekAnswer::NeedsReopen));
            if answer == SeekAnswer::Accepted {
                probe.complete_seek(sink, SinkEpoch(1), target);
                sink.drain_events(&mt, &mut events);
                assert!(
                    events.iter().any(|e| matches!(e, SinkEvent::SeekDone)),
                    "FlushAndRefeed accepted seek must complete with SeekDone: {events:?}"
                );
                if let (Some(r), Some(d)) = (
                    events.iter().position(|e| matches!(e, SinkEvent::SeekReady { .. })),
                    events.iter().position(|e| matches!(e, SinkEvent::SeekDone)),
                ) {
                    assert!(r < d, "if SeekReady is emitted it must precede SeekDone: {events:?}");
                }
            }
        }
    }
    settle_release(sink, probe, SinkEpoch(1));
}

fn conformance_release_lifecycle<S: PacketSink, P: PacketSinkProbe<S> + ?Sized>(
    sink: &S,
    probe: &P,
) {
    let mt = mt();
    let session = sample_session_open();
    assert_eq!(sink.open(&mt, &session, SinkEpoch(1)), OpenAnswer::Started);
    probe.native_opened(sink, SinkEpoch(1));

    let facts = sink.display_facts();
    assert!(!facts.mode_tag.is_empty() && !facts.diag_label.is_empty());

    settle_release(sink, probe, SinkEpoch(1));
    assert_eq!(sink.open(&mt, &session, SinkEpoch(2)), OpenAnswer::Started);
    settle_release(sink, probe, SinkEpoch(2));
}

fn conformance_submit_does_not_drain_or_corrupt_events<
    S: PacketSink,
    P: PacketSinkProbe<S> + ?Sized,
>(
    sink: &S,
    probe: &P,
) {
    let mt = mt();
    open_and_prime(sink, probe, SinkEpoch(1));

    let e1 = SinkEvent::Diagnostic("pending_1", "alpha".into());
    let e2 = SinkEvent::Diagnostic("pending_2", "beta".into());
    probe.post_event(sink, SinkEpoch(1), e1.clone());
    probe.post_event(sink, SinkEpoch(1), e2.clone());

    assert_eq!(
        sink.submit(&mt, &sample_video_au(Timestamp(2_000_000), sink.traits().bitstream.h264)),
        Submit::Accepted
    );
    probe.arm_backpressure(sink);
    assert_eq!(
        sink.submit(&mt, &sample_video_au(Timestamp(3_000_000), sink.traits().bitstream.h264)),
        Submit::Full
    );
    probe.clear_backpressure(sink);

    let mut events = Vec::new();
    sink.drain_events(&mt, &mut events);
    let p1 = events.iter().position(|e| e == &e1);
    let p2 = events.iter().position(|e| e == &e2);
    match (p1, p2) {
        (Some(i1), Some(i2)) => assert!(i1 < i2, "pending event order corrupted: {events:?}"),
        _ => panic!("submit drained or corrupted pending events: {events:?}"),
    }
    settle_release(sink, probe, SinkEpoch(1));
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::packet_sink::SinkErrorClass;

    #[test]
    fn conformance_passes_across_all_sink_trait_profiles() {
        for traits in [
            FakePacketSink::starfish_like_traits(),
            FakePacketSink::esplus_like_traits(),
            FakePacketSink::host_like_traits(),
        ] {
            let handles = std::cell::RefCell::new(Vec::new());
            run_packet_sink_conformance(
                || {
                    let (sink, handle) = FakePacketSink::new(traits);
                    if matches!(traits.release, ReleaseStyle::Async) {
                        handle.script(|s| s.async_release_pending = true);
                    }
                    handles.borrow_mut().push(handle);
                    sink
                },
                &FakeSinkProbe,
            );
            let handles = handles.into_inner();
            assert_eq!(handles.len(), 5);
            for (idx, h) in handles.iter().enumerate() {
                assert_eq!(
                    h.phase(),
                    SinkPhase::Idle,
                    "conformance case {idx} left sink open in {:?}",
                    h.phase()
                );
                assert_eq!(
                    h.current_epoch(),
                    None,
                    "conformance case {idx} left epoch active"
                );
            }
            // Case 2 is conformance_seek_protocol: verify full startup precedes seek.
            let seek_calls = handles[2].calls();
            let start_pos = seek_calls
                .iter()
                .position(|c| matches!(c, FakeSinkCall::Start))
                .expect("seek conformance case must call start()");
            let seek_pos = seek_calls
                .iter()
                .position(|c| matches!(c, FakeSinkCall::Seek { .. }))
                .expect("seek conformance case must call seek()");
            assert!(
                start_pos < seek_pos,
                "start() ({start_pos}) must precede seek() ({seek_pos}): {seek_calls:?}"
            );
            if matches!(traits.preroll, PrerollStyle::FeedUntilPrepared { .. }) {
                let submit_pos = seek_calls
                    .iter()
                    .position(|c| matches!(c, FakeSinkCall::Submit { .. }))
                    .expect("FeedUntilPrepared seek conformance must submit AUs before start()");
                assert!(
                    submit_pos < start_pos,
                    "submit() ({submit_pos}) must precede start() ({start_pos}): {seek_calls:?}"
                );
            }
        }
    }

    #[test]
    fn sample_stream_config_supplies_audio_specific_config_for_raw_aac() {
        let adts = sample_stream_config(&FakePacketSink::starfish_like_traits());
        assert_eq!(adts.audio.as_ref().unwrap().codec_data, None);

        let raw = sample_stream_config(&FakePacketSink::esplus_like_traits());
        assert_eq!(raw.audio.as_ref().unwrap().codec_data, Some(vec![0x11, 0x90]));
    }

    #[test]
    fn conformance_supplies_avcc_and_length_prefixed_nalu_for_after_probe_avcc_sink() {
        let mut traits = FakePacketSink::esplus_like_traits();
        traits.bitstream.h264 = BitstreamFormat::LengthPrefixed { needs_codec_data: true };

        let cfg = sample_stream_config(&traits);
        let avcc = cfg
            .video
            .as_ref()
            .expect("video config")
            .codec_data
            .as_ref()
            .expect("LengthPrefixed { needs_codec_data: true } must populate avcC codec_data");
        assert_eq!(avcc.len(), 48);
        assert_eq!(avcc[0], 0x01, "avcC version must be 1");
        assert_eq!(avcc[1], 0x64, "High profile_idc=100");
        assert_eq!(avcc[3], 0x28, "Level 4.0");
        assert_eq!(avcc[4] & 0x03, 0x03, "4-byte NALU lengthSizeMinusOne=3");
        let sps_len = u16::from_be_bytes([avcc[6], avcc[7]]) as usize;
        assert_eq!(sps_len, SAMPLE_H264_SPS.len());
        assert_eq!(avcc[8] & 0x1f, 7, "SPS NALU");
        let pps_off = 8 + sps_len;
        let pps_len = u16::from_be_bytes([avcc[pps_off + 1], avcc[pps_off + 2]]) as usize;
        assert_eq!(pps_len, SAMPLE_H264_PPS.len());
        assert_eq!(avcc[pps_off + 3] & 0x1f, 8, "PPS NALU");

        let annex_b = sample_video_au(Timestamp(0), BitstreamFormat::AnnexB { in_band_params: true });
        assert!(annex_b.data.starts_with(&[0x00, 0x00, 0x00, 0x01, 0x67]));
        assert_eq!(annex_b.data.len(), 603);

        struct AvccInspectingSink {
            inner: FakePacketSink,
            saw_avcc: std::sync::atomic::AtomicBool,
            saw_length_prefixed_au: std::sync::atomic::AtomicBool,
        }
        struct ArcSink(std::sync::Arc<AvccInspectingSink>);
        impl PacketSink for ArcSink {
            fn traits(&self) -> &SinkTraits { self.0.inner.traits() }
            fn open(&self, mt: &MainThread, session: &SessionOpen, epoch: SinkEpoch) -> OpenAnswer {
                self.0.inner.open(mt, session, epoch)
            }
            fn configure(&self, mt: &MainThread, streams: &StreamConfig) -> Verb {
                let video = streams.video.as_ref().expect("video stream");
                assert!(
                    video.codec_data.as_ref().is_some_and(|b| b.first() == Some(&0x01)),
                    "configure() must receive valid avcC codec_data: {:?}",
                    video.codec_data
                );
                self.0.saw_avcc.store(true, std::sync::atomic::Ordering::Relaxed);
                self.0.inner.configure(mt, streams)
            }
            fn submit(&self, mt: &MainThread, au: &AccessUnit<'_>) -> Submit {
                if au.stream == StreamKind::Video {
                    assert!(au.data.len() > 4);
                    let nal_len = u32::from_be_bytes([au.data[0], au.data[1], au.data[2], au.data[3]]) as usize;
                    assert_eq!(
                        nal_len,
                        au.data.len() - 4,
                        "sample_video_au must use 4-byte BE length prefix, got {:?}",
                        au.data
                    );
                    assert_eq!(au.data[4] & 0x1f, 5, "sample video AU should carry IDR slice NALU");
                    self.0.saw_length_prefixed_au.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                self.0.inner.submit(mt, au)
            }
            fn start(&self, mt: &MainThread) -> Verb { self.0.inner.start(mt) }
            fn pause(&self, mt: &MainThread) -> Verb { self.0.inner.pause(mt) }
            fn resume(&self, mt: &MainThread) -> Verb { self.0.inner.resume(mt) }
            fn set_volume(&self, mt: &MainThread, percent: u8) -> Verb { self.0.inner.set_volume(mt, percent) }
            fn set_rate(&self, mt: &MainThread, permille: i32) -> Verb { self.0.inner.set_rate(mt, permille) }
            fn seek(&self, mt: &MainThread, target: Timestamp) -> SeekAnswer { self.0.inner.seek(mt, target) }
            fn end_of_stream(&self, mt: &MainThread, stream: StreamKind) -> Verb {
                self.0.inner.end_of_stream(mt, stream)
            }
            fn place(&self, mt: &MainThread, src: Size, dst: Rect) -> Verb { self.0.inner.place(mt, src, dst) }
            fn clock(&self) -> ClockSample { self.0.inner.clock() }
            fn drain_events(&self, mt: &MainThread, out: &mut Vec<SinkEvent>) {
                self.0.inner.drain_events(mt, out)
            }
            fn release(&self, ticket: ReleaseTicket) -> ReleaseOutcome { self.0.inner.release(ticket) }
            fn finish_release(&self, mt: &MainThread) -> Poll<ReleaseTail> { self.0.inner.finish_release(mt) }
            fn display_facts(&self) -> DisplayFacts { self.0.inner.display_facts() }
        }
        struct ArcProbe;
        impl PacketSinkProbe<ArcSink> for ArcProbe {
            fn post_event(&self, sink: &ArcSink, epoch: SinkEpoch, event: SinkEvent) {
                FakeSinkProbe.post_event(&sink.0.inner, epoch, event);
            }
            fn arm_backpressure(&self, sink: &ArcSink) {
                FakeSinkProbe.arm_backpressure(&sink.0.inner);
            }
            fn clear_backpressure(&self, sink: &ArcSink) {
                FakeSinkProbe.clear_backpressure(&sink.0.inner);
            }
            fn accepted_au_count(&self, sink: &ArcSink) -> Option<usize> {
                FakeSinkProbe.accepted_au_count(&sink.0.inner)
            }
            fn complete_seek(&self, sink: &ArcSink, epoch: SinkEpoch, target: Timestamp) {
                FakeSinkProbe.complete_seek(&sink.0.inner, epoch, target);
            }
            fn complete_release(&self, sink: &ArcSink, epoch: SinkEpoch) {
                FakeSinkProbe.complete_release(&sink.0.inner, epoch);
            }
        }

        let created = std::cell::RefCell::new(Vec::new());
        run_packet_sink_conformance(
            || {
                let (inner, h) = FakePacketSink::new(traits);
                h.script(|s| s.async_release_pending = true);
                let wrapper = std::sync::Arc::new(AvccInspectingSink {
                    inner,
                    saw_avcc: std::sync::atomic::AtomicBool::new(false),
                    saw_length_prefixed_au: std::sync::atomic::AtomicBool::new(false),
                });
                created.borrow_mut().push(std::sync::Arc::clone(&wrapper));
                ArcSink(wrapper)
            },
            &ArcProbe,
        );
        let created = created.into_inner();
        assert_eq!(created.len(), 5);
        // Case 2 is conformance_seek_protocol (FeedUntilPrepared calls configure + submit).
        assert!(created[2].saw_avcc.load(std::sync::atomic::Ordering::Relaxed));
        assert!(created[2].saw_length_prefixed_au.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn configure_timing_at_open_vs_after_probe_tracks_phase() {
        let m = mt();
        let session = sample_session_open();

        let (at_open, h1) = FakePacketSink::new(FakePacketSink::starfish_like_traits());
        assert_eq!(h1.phase(), SinkPhase::Idle);
        assert_eq!(at_open.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(h1.phase(), SinkPhase::Priming);
        assert_eq!(at_open.start(&m), Verb::Ok);
        assert_eq!(h1.phase(), SinkPhase::Presenting);

        let (after_probe, h2) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        assert_eq!(after_probe.open(&m, &session, SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(h2.phase(), SinkPhase::Configuring);
        assert_eq!(
            after_probe.configure(&m, &sample_stream_config(after_probe.traits())),
            Verb::Ok
        );
        assert_eq!(h2.phase(), SinkPhase::Priming);
        assert_eq!(after_probe.start(&m), Verb::Ok);
        assert_eq!(h2.phase(), SinkPhase::Presenting);
    }

    #[test]
    fn pushed_vs_polled_clock_behavior() {
        let m = mt();
        let (pushed, hp) = FakePacketSink::new(FakePacketSink::starfish_like_traits());
        assert_eq!(pushed.traits().clock, ClockKind::Pushed { nominal_hz: 5 });
        assert_eq!(pushed.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
        hp.post_event(SinkEpoch(1), SinkEvent::Position { media: Timestamp(42_000_000) });
        let mut out = Vec::new();
        pushed.drain_events(&m, &mut out);
        assert_eq!(out, [SinkEvent::Position { media: Timestamp(42_000_000) }]);
        assert_eq!(pushed.clock(), ClockSample::Unknown);

        let (polled, hq) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        assert_eq!(polled.traits().clock, ClockKind::Polled);
        let now = Instant::now();
        hq.script(|s| {
            s.clock = ClockSample::Known {
                media: Timestamp(99_000_000),
                at: now,
            };
        });
        assert_eq!(
            polled.clock(),
            ClockSample::Known {
                media: Timestamp(99_000_000),
                at: now,
            }
        );
    }

    #[test]
    fn in_place_vs_needs_reopen_seek_behavior() {
        let m = mt();
        let (in_place, hi) = FakePacketSink::new(FakePacketSink::starfish_like_traits());
        assert_eq!(in_place.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(in_place.seek(&m, Timestamp(12_000_000_000)), SeekAnswer::Accepted);
        hi.script(|s| s.seek_answer = Some(SeekAnswer::NeedsReopen));
        assert_eq!(in_place.seek(&m, Timestamp(13_000_000_000)), SeekAnswer::NeedsReopen);

        let (reopen_only, _hr) = FakePacketSink::new(FakePacketSink::host_like_traits());
        assert_eq!(reopen_only.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(reopen_only.seek(&m, Timestamp(12_000_000_000)), SeekAnswer::NeedsReopen);
    }

    #[test]
    fn submit_full_backpressure_and_stale_epoch_suppression() {
        let m = mt();
        let (sink, handle) = FakePacketSink::new(FakePacketSink::starfish_like_traits());
        assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(7)), OpenAnswer::Started);

        // Stale epoch is ignored even while epoch 7 is active.
        handle.post_event(SinkEpoch(6), SinkEvent::Error { class: SinkErrorClass::Pipeline, code: -1 });
        handle.post_event(SinkEpoch(7), SinkEvent::FirstPicture);

        handle.script(|s| s.backpressure = true);
        assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(1_000), sink.traits().bitstream.h264)), Submit::Full);
        assert!(handle.accepted_aus().is_empty());

        handle.script(|s| s.backpressure = false);
        assert_eq!(sink.submit(&m, &sample_video_au(Timestamp(1_000), sink.traits().bitstream.h264)), Submit::Accepted);
        assert_eq!(handle.accepted_aus().len(), 1);

        let mut events = Vec::new();
        sink.drain_events(&m, &mut events);
        assert_eq!(events, [SinkEvent::FirstPicture]);
    }

    #[test]
    fn async_vs_blocking_release_and_quarantine() {
        let m = mt();

        let (blocking, hb) = FakePacketSink::new(FakePacketSink::starfish_like_traits());
        assert_eq!(blocking.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(blocking.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
        assert_eq!(hb.phase(), SinkPhase::Releasing);
        assert_eq!(blocking.finish_release(&m), Poll::Ready(ReleaseTail::Done));
        assert_eq!(hb.phase(), SinkPhase::Idle);

        let (async_sink, ha) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        ha.script(|s| s.async_release_pending = true);
        assert_eq!(async_sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(async_sink.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Released);
        assert_eq!(async_sink.finish_release(&m), Poll::Pending);
        assert_eq!(ha.phase(), SinkPhase::Releasing);
        ha.complete_release();
        assert_eq!(async_sink.finish_release(&m), Poll::Ready(ReleaseTail::Done));
        assert_eq!(ha.phase(), SinkPhase::Idle);

        let (leaked, hl) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        hl.script(|s| {
            s.release_outcome = ReleaseOutcome::Leaked("worker stuck");
            s.release_tail = ReleaseTail::Quarantined;
        });
        assert_eq!(leaked.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(leaked.release(ReleaseTicket::issue(&m)), ReleaseOutcome::Leaked("worker stuck"));
        assert_eq!(leaked.finish_release(&m), Poll::Ready(ReleaseTail::Quarantined));
        assert_eq!(hl.phase(), SinkPhase::Quarantined);
    }

    #[test]
    fn all_verbs_and_display_facts_are_logged() {
        let m = mt();
        let (sink, handle) = FakePacketSink::new(FakePacketSink::starfish_like_traits());
        let facts = DisplayFacts {
            lacks_video_path: false,
            mode_tag: "acb",
            diag_label: "ACB plane",
            window_id_present: false,
        };
        handle.script(|s| s.display_facts = facts);
        assert_eq!(sink.open(&m, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
        assert_eq!(sink.pause(&m), Verb::Ok);
        assert_eq!(sink.resume(&m), Verb::Ok);
        assert_eq!(sink.set_volume(&m, 50), Verb::Ok);
        assert_eq!(sink.set_rate(&m, 1500), Verb::Ok);
        assert_eq!(sink.end_of_stream(&m, StreamKind::Audio), Verb::Ok);
        assert_eq!(
            sink.place(&m, Size { w: 1920, h: 1080 }, Rect { x: 0, y: 0, w: 1920, h: 1080 }),
            Verb::Ok
        );
        assert_eq!(sink.display_facts(), facts);
        assert_eq!(handle.calls().len(), 8);
    }
}

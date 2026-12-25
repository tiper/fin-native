//! Pure Sans-IO state machine for the Tizen ES+ `PacketSink` lifecycle (`W12b-1`).
//!
//! Lifecycle data lives directly in [`EsPlusPhase`] variants: inactive phases (`Idle`,
//! `Unavailable`, `Releasing`, `Quarantined`) carry no live-session flags, and only live handle
//! phases (`Configuring`, `Priming`, `Prepared`, `Presenting`) carry [`ActiveSession`].
#![deny(clippy::wildcard_enum_match_arm)]

use crate::espp::{self, EsCallback, EsStream};
use plx_playback_contract::packet_sink::{
    OpenFailure, OpenFailureKind, OpenFacts, SinkEpoch, SinkErrorClass, SinkEvent, SinkPhase,
    StreamKind, Timestamp,
};

/// Sticky failure recorded on the first `open()` when `libesplusplayer.so` cannot be bound or its
/// exported struct sizes disagree with this build's `#[repr(C)]` layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedUnavailableReason {
    DlopenFailed,
    LayoutMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeardownOutcome {
    Clean,
    Leaked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitGate {
    Allow,
    NotReady,
    WaitSeekReady,
    BadPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamReady {
    pub has_video: bool,
    pub has_audio: bool,
    pub video_ready: bool,
    pub audio_ready: bool,
    pub video_eos: bool,
    pub audio_eos: bool,
}

impl StreamReady {
    pub const NONE: Self = Self {
        has_video: false,
        has_audio: false,
        video_ready: false,
        audio_ready: false,
        video_eos: false,
        audio_eos: false,
    };

    pub fn is_ready(self, stream: StreamKind) -> bool {
        match stream {
            StreamKind::Video => self.has_video && self.video_ready,
            StreamKind::Audio => self.has_audio && self.audio_ready,
        }
    }
}

/// Facts belonging exclusively to a live native player handle (`Configuring`..`Presenting`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveSession {
    pub epoch: SinkEpoch,
    pub display_bound: bool,
    pub send_color_next_video: bool,
    pub first_picture_emitted: bool,
    pub start_paused: bool,
    pub rate_permille: i32,
    pub streams: StreamReady,
}

/// In-flight seek state inside [`EsPlusPhase::Presenting`], serializing native seeks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekPhase {
    Idle,
    InFlight { pending_next: Option<u64> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EsPlusPhase {
    #[default]
    Idle,
    /// Lazy `dlopen` or `layout_matches` failed once; sticky across subsequent `open()` attempts.
    Unavailable(FeedUnavailableReason),
    /// Native library load/layout + create + callbacks + open + ecore display bind in flight.
    Opening {
        epoch: SinkEpoch,
        has_video: bool,
        has_audio: bool,
        rate_permille: i32,
    },
    /// Opened cleanly; waiting for `configure(&StreamConfig)` (`ConfigureTiming::AfterProbe`).
    Configuring {
        session: ActiveSession,
    },
    /// `set_*_stream_info` + `prepare_async` issued; gating per stream until `Prepared(true)`.
    Priming {
        session: ActiveSession,
    },
    /// `prepare_async_done(true)` received; waiting for `start()`.
    Prepared {
        session: ActiveSession,
    },
    /// `start()` succeeded; playing / paused / seeking.
    Presenting {
        session: ActiveSession,
        paused: bool,
        seek: SeekPhase,
        eos_emitted: bool,
    },
    /// `release(ticket)` started async teardown (`stop` / `close` / `destroy`).
    Releasing {
        epoch: SinkEpoch,
    },
    /// `esplusplayer_destroy` returned non-zero or display bind hung: handle and `UserData` remain intentionally retained (leaked).
    Quarantined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EsPlusEvent {
    OpenRequested {
        epoch: SinkEpoch,
        has_video: bool,
        has_audio: bool,
        rate_permille: i32,
    },
    ApiLoadFailed {
        epoch: SinkEpoch,
        reason: FeedUnavailableReason,
    },
    OpenCompleted {
        epoch: SinkEpoch,
        bound: bool,
        rc: i32,
        leaked: bool,
    },
    ConfigureApplied {
        epoch: SinkEpoch,
        has_video: bool,
        has_audio: bool,
        has_hdr_color: bool,
    },
    NativeCallback {
        epoch: SinkEpoch,
        cb: EsCallback,
    },
    StartRequested {
        epoch: SinkEpoch,
    },
    PauseRequested {
        epoch: SinkEpoch,
    },
    ResumeRequested {
        epoch: SinkEpoch,
    },
    SeekRequested {
        epoch: SinkEpoch,
        target_ms: u64,
    },
    StreamNotPrepared {
        epoch: SinkEpoch,
        stream: StreamKind,
    },
    EosRequested {
        epoch: SinkEpoch,
        stream: StreamKind,
    },
    ColorSent {
        epoch: SinkEpoch,
    },
    ClockSampled {
        epoch: SinkEpoch,
        media_ms: u64,
        baseline_ms: Option<u64>,
    },
    ReleaseRequested,
    TeardownCompleted {
        epoch: SinkEpoch,
        outcome: TeardownOutcome,
    },
    PlaceTimedOut {
        epoch: SinkEpoch,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EsPlusEffect {
    RunWorkerOpen { epoch: SinkEpoch },
    RunWorkerConfigure { epoch: SinkEpoch },
    RunWorkerStart { epoch: SinkEpoch },
    RunWorkerPause { epoch: SinkEpoch },
    RunWorkerResume { epoch: SinkEpoch },
    RunWorkerSeek { epoch: SinkEpoch, target_ms: u64 },
    RunWorkerEos { epoch: SinkEpoch, stream: StreamKind },
    RunWorkerTeardown { epoch: SinkEpoch },
    EmitSink { epoch: SinkEpoch, kind: EmittedSinkEvent },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmittedSinkEvent {
    OpenedOk { applied_rate_permille: i32 },
    OpenedErr { code: i64 },
    ReadyForData { stream: StreamKind },
    Prepared { ok: bool },
    FirstPicture,
    SeekReady { stream: StreamKind, resume_from_ms: u64 },
    SeekDone,
    Underrun { stream: StreamKind },
    Eos,
    DecoderRevoked,
    AudioRefused,
    SpeedAudioOk { ok: bool },
    Error { class: SinkErrorClass, code: i64 },
}

impl EmittedSinkEvent {
    pub fn into_sink_event(self) -> SinkEvent {
        match self {
            Self::OpenedOk { applied_rate_permille } => SinkEvent::Opened(Ok(OpenFacts {
                audio_pts_offset_ns: 0,
                applied_rate_permille,
            })),
            Self::OpenedErr { code } => SinkEvent::Opened(Err(OpenFailure {
                kind: OpenFailureKind::Refused,
                code,
            })),
            Self::ReadyForData { stream } => SinkEvent::ReadyForData { stream },
            Self::Prepared { ok } => SinkEvent::Prepared { ok },
            Self::FirstPicture => SinkEvent::FirstPicture,
            Self::SeekReady { stream, resume_from_ms } => {
                let ns = i64::try_from(resume_from_ms)
                    .ok()
                    .and_then(|ms| ms.checked_mul(1_000_000))
                    .unwrap_or(i64::MAX);
                SinkEvent::SeekReady { stream, resume_from: Timestamp(ns) }
            }
            Self::SeekDone => SinkEvent::SeekDone,
            Self::Underrun { stream } => SinkEvent::Underrun { stream },
            Self::Eos => SinkEvent::Eos,
            Self::DecoderRevoked => SinkEvent::DecoderRevoked,
            Self::AudioRefused => SinkEvent::AudioRefused,
            Self::SpeedAudioOk { ok } => SinkEvent::SpeedAudioOk(ok),
            Self::Error { class, code } => SinkEvent::Error { class, code },
        }
    }
}

pub fn stream_kind(stream: EsStream) -> StreamKind {
    match stream {
        EsStream::Video => StreamKind::Video,
        EsStream::Audio => StreamKind::Audio,
    }
}

pub fn classify_esplus_error(code: i32) -> SinkErrorClass {
    match code {
        -12 | -105 | -13 | -26476500 => SinkErrorClass::Resource,
        -26476506 => SinkErrorClass::Network,
        -26476498 | -26476497 | -26476509 | -26472440 => SinkErrorClass::Codec,
        -22 | -38 | -26476511 | -26476510 => SinkErrorClass::Pipeline,
        _ => SinkErrorClass::Unknown,
    }
}

/// Pure single-writer Sans-IO machine for the Tizen `EsPlusSink` lifecycle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EsPlusMachine {
    state: EsPlusPhase,
}

impl EsPlusMachine {
    pub fn new() -> Self {
        Self { state: EsPlusPhase::Idle }
    }

    pub fn step_into(&mut self, event: EsPlusEvent, fx: &mut Vec<EsPlusEffect>) {
        self.transition(event, fx);
    }

    pub fn phase(&self) -> SinkPhase {
        match self.state {
            EsPlusPhase::Idle | EsPlusPhase::Unavailable(_) => SinkPhase::Idle,
            EsPlusPhase::Opening { .. } => SinkPhase::Opening,
            EsPlusPhase::Configuring { .. } => SinkPhase::Configuring,
            EsPlusPhase::Priming { .. } => SinkPhase::Priming,
            EsPlusPhase::Prepared { .. } => SinkPhase::Prepared,
            EsPlusPhase::Presenting { .. } => SinkPhase::Presenting,
            EsPlusPhase::Releasing { .. } => SinkPhase::Releasing,
            EsPlusPhase::Quarantined => SinkPhase::Quarantined,
        }
    }

    pub fn current_epoch(&self) -> Option<SinkEpoch> {
        match self.state {
            EsPlusPhase::Idle | EsPlusPhase::Unavailable(_) | EsPlusPhase::Quarantined => None,
            EsPlusPhase::Opening { epoch, .. } | EsPlusPhase::Releasing { epoch } => Some(epoch),
            EsPlusPhase::Configuring { session }
            | EsPlusPhase::Priming { session }
            | EsPlusPhase::Prepared { session }
            | EsPlusPhase::Presenting { session, .. } => Some(session.epoch),
        }
    }

    pub fn unavailable(&self) -> Option<FeedUnavailableReason> {
        match self.state {
            EsPlusPhase::Unavailable(reason) => Some(reason),
            EsPlusPhase::Idle
            | EsPlusPhase::Opening { .. }
            | EsPlusPhase::Configuring { .. }
            | EsPlusPhase::Priming { .. }
            | EsPlusPhase::Prepared { .. }
            | EsPlusPhase::Presenting { .. }
            | EsPlusPhase::Releasing { .. }
            | EsPlusPhase::Quarantined => None,
        }
    }

    pub fn display_bound(&self) -> bool {
        match self.state {
            EsPlusPhase::Configuring { session }
            | EsPlusPhase::Priming { session }
            | EsPlusPhase::Prepared { session }
            | EsPlusPhase::Presenting { session, .. } => session.display_bound,
            EsPlusPhase::Idle
            | EsPlusPhase::Unavailable(_)
            | EsPlusPhase::Opening { .. }
            | EsPlusPhase::Releasing { .. }
            | EsPlusPhase::Quarantined => false,
        }
    }

    pub fn is_quarantined(&self) -> bool {
        matches!(self.state, EsPlusPhase::Quarantined)
    }

    pub fn current_rate_permille(&self) -> i32 {
        match self.state {
            EsPlusPhase::Opening { rate_permille, .. } => rate_permille,
            EsPlusPhase::Configuring { session }
            | EsPlusPhase::Priming { session }
            | EsPlusPhase::Prepared { session }
            | EsPlusPhase::Presenting { session, .. } => session.rate_permille,
            EsPlusPhase::Idle
            | EsPlusPhase::Unavailable(_)
            | EsPlusPhase::Releasing { .. }
            | EsPlusPhase::Quarantined => plx_playback_contract::RATE_NORMAL,
        }
    }

    pub fn can_publish_clock(&self) -> bool {
        match self.state {
            EsPlusPhase::Presenting { seek: SeekPhase::Idle, .. } => true,
            EsPlusPhase::Presenting { seek: SeekPhase::InFlight { .. }, .. }
            | EsPlusPhase::Idle
            | EsPlusPhase::Unavailable(_)
            | EsPlusPhase::Opening { .. }
            | EsPlusPhase::Configuring { .. }
            | EsPlusPhase::Priming { .. }
            | EsPlusPhase::Prepared { .. }
            | EsPlusPhase::Releasing { .. }
            | EsPlusPhase::Quarantined => false,
        }
    }

    pub fn should_send_color_on_video(&self) -> bool {
        match self.state {
            EsPlusPhase::Priming { session }
            | EsPlusPhase::Prepared { session }
            | EsPlusPhase::Presenting { session, .. } => session.send_color_next_video,
            EsPlusPhase::Idle
            | EsPlusPhase::Unavailable(_)
            | EsPlusPhase::Opening { .. }
            | EsPlusPhase::Configuring { .. }
            | EsPlusPhase::Releasing { .. }
            | EsPlusPhase::Quarantined => false,
        }
    }

    pub fn can_accept_submit(&self, stream: StreamKind) -> SubmitGate {
        match self.state {
            EsPlusPhase::Priming { session } | EsPlusPhase::Prepared { session } => {
                if session.streams.is_ready(stream) {
                    SubmitGate::Allow
                } else {
                    SubmitGate::NotReady
                }
            }
            EsPlusPhase::Presenting { session, seek, .. } => {
                if session.streams.is_ready(stream) {
                    SubmitGate::Allow
                } else {
                    match seek {
                        SeekPhase::InFlight { .. } => SubmitGate::WaitSeekReady,
                        SeekPhase::Idle => SubmitGate::NotReady,
                    }
                }
            }
            EsPlusPhase::Idle
            | EsPlusPhase::Unavailable(_)
            | EsPlusPhase::Opening { .. }
            | EsPlusPhase::Configuring { .. }
            | EsPlusPhase::Releasing { .. }
            | EsPlusPhase::Quarantined => SubmitGate::BadPhase,
        }
    }

    fn transition(&mut self, event: EsPlusEvent, fx: &mut Vec<EsPlusEffect>) {
        match event {
            EsPlusEvent::OpenRequested { epoch, has_video, has_audio, rate_permille } => match self.state {
                EsPlusPhase::Idle => {
                    self.state = EsPlusPhase::Opening { epoch, has_video, has_audio, rate_permille };
                    fx.push(EsPlusEffect::RunWorkerOpen { epoch });
                }
                EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Opening { .. }
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Priming { .. }
                | EsPlusPhase::Prepared { .. }
                | EsPlusPhase::Presenting { .. }
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::ApiLoadFailed { epoch, reason } => {
                if let EsPlusPhase::Opening { epoch: active, .. } = self.state {
                    if active == epoch {
                        self.state = EsPlusPhase::Unavailable(reason);
                        fx.push(EsPlusEffect::EmitSink {
                            epoch,
                            kind: EmittedSinkEvent::OpenedErr { code: -1 },
                        });
                    }
                }
            }
            EsPlusEvent::OpenCompleted { epoch, bound, rc, leaked } => match self.state {
                EsPlusPhase::Opening { epoch: active, has_video, has_audio, rate_permille } => {
                    if active == epoch {
                        if rc == 0 && !leaked {
                            self.state = EsPlusPhase::Configuring {
                                session: ActiveSession {
                                    epoch,
                                    display_bound: bound,
                                    send_color_next_video: false,
                                    first_picture_emitted: false,
                                    start_paused: false,
                                    rate_permille,
                                    streams: StreamReady {
                                        has_video,
                                        has_audio,
                                        ..StreamReady::NONE
                                    },
                                },
                            };
                            fx.push(EsPlusEffect::EmitSink {
                                epoch,
                                kind: EmittedSinkEvent::OpenedOk {
                                    applied_rate_permille: rate_permille,
                                },
                            });
                        } else {
                            self.state =
                                if leaked { EsPlusPhase::Quarantined } else { EsPlusPhase::Idle };
                            fx.push(EsPlusEffect::EmitSink {
                                epoch,
                                kind: EmittedSinkEvent::OpenedErr {
                                    code: i64::from(if rc == 0 { -1 } else { rc }),
                                },
                            });
                        }
                    }
                }
                EsPlusPhase::Releasing { epoch: active } => {
                    if active == epoch && leaked {
                        self.state = EsPlusPhase::Quarantined;
                    }
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Priming { .. }
                | EsPlusPhase::Prepared { .. }
                | EsPlusPhase::Presenting { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::PlaceTimedOut { epoch } => match self.state {
                EsPlusPhase::Opening { epoch: active, .. } | EsPlusPhase::Releasing { epoch: active } => {
                    if active == epoch {
                        self.state = EsPlusPhase::Quarantined;
                        fx.push(EsPlusEffect::EmitSink {
                            epoch,
                            kind: EmittedSinkEvent::Error {
                                class: SinkErrorClass::Pipeline,
                                code: -110,
                            },
                        });
                    }
                }
                EsPlusPhase::Configuring { session }
                | EsPlusPhase::Priming { session }
                | EsPlusPhase::Prepared { session }
                | EsPlusPhase::Presenting { session, .. } => {
                    if session.epoch == epoch {
                        self.state = EsPlusPhase::Quarantined;
                        fx.push(EsPlusEffect::EmitSink {
                            epoch,
                            kind: EmittedSinkEvent::Error {
                                class: SinkErrorClass::Pipeline,
                                code: -110,
                            },
                        });
                    }
                }
                EsPlusPhase::Idle | EsPlusPhase::Unavailable(_) | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::ConfigureApplied { epoch, has_video, has_audio, has_hdr_color } => {
                match self.state {
                    EsPlusPhase::Opening { epoch: active, rate_permille, .. } => {
                        if active == epoch {
                            self.state = EsPlusPhase::Priming {
                                session: ActiveSession {
                                    epoch,
                                    display_bound: false,
                                    send_color_next_video: has_hdr_color,
                                    first_picture_emitted: false,
                                    start_paused: false,
                                    rate_permille,
                                    streams: StreamReady {
                                        has_video,
                                        has_audio,
                                        ..StreamReady::NONE
                                    },
                                },
                            };
                            fx.push(EsPlusEffect::RunWorkerConfigure { epoch });
                        }
                    }
                    EsPlusPhase::Configuring { mut session } => {
                        if session.epoch == epoch {
                            session.send_color_next_video = has_hdr_color;
                            session.streams = StreamReady {
                                has_video,
                                has_audio,
                                ..StreamReady::NONE
                            };
                            self.state = EsPlusPhase::Priming { session };
                            fx.push(EsPlusEffect::RunWorkerConfigure { epoch });
                        }
                    }
                    EsPlusPhase::Idle
                    | EsPlusPhase::Unavailable(_)
                    | EsPlusPhase::Priming { .. }
                    | EsPlusPhase::Prepared { .. }
                    | EsPlusPhase::Presenting { .. }
                    | EsPlusPhase::Releasing { .. }
                    | EsPlusPhase::Quarantined => {}
                }
            }
            EsPlusEvent::NativeCallback { epoch, cb } => {
                let active_matches = match self.state {
                    EsPlusPhase::Opening { epoch: active, .. } => active == epoch,
                    EsPlusPhase::Configuring { session }
                    | EsPlusPhase::Priming { session }
                    | EsPlusPhase::Prepared { session }
                    | EsPlusPhase::Presenting { session, .. } => session.epoch == epoch,
                    EsPlusPhase::Idle
                    | EsPlusPhase::Unavailable(_)
                    | EsPlusPhase::Releasing { .. }
                    | EsPlusPhase::Quarantined => false,
                };
                if !active_matches {
                    return;
                }
                match cb {
                    EsCallback::ReadyToPrepare(s) => {
                        let stream = stream_kind(s);
                        match self.state {
                            EsPlusPhase::Priming { mut session } => {
                                match stream {
                                    StreamKind::Video => session.streams.video_ready = true,
                                    StreamKind::Audio => session.streams.audio_ready = true,
                                }
                                self.state = EsPlusPhase::Priming { session };
                                fx.push(EsPlusEffect::EmitSink {
                                    epoch,
                                    kind: EmittedSinkEvent::ReadyForData { stream },
                                });
                            }
                            EsPlusPhase::Prepared { mut session } => {
                                match stream {
                                    StreamKind::Video => session.streams.video_ready = true,
                                    StreamKind::Audio => session.streams.audio_ready = true,
                                }
                                self.state = EsPlusPhase::Prepared { session };
                                fx.push(EsPlusEffect::EmitSink {
                                    epoch,
                                    kind: EmittedSinkEvent::ReadyForData { stream },
                                });
                            }
                            EsPlusPhase::Presenting { mut session, paused, seek, eos_emitted } => {
                                match seek {
                                    SeekPhase::InFlight { pending_next: Some(_) } => {}
                                    SeekPhase::Idle | SeekPhase::InFlight { pending_next: None } => {
                                        match stream {
                                            StreamKind::Video => session.streams.video_ready = true,
                                            StreamKind::Audio => session.streams.audio_ready = true,
                                        }
                                        self.state = EsPlusPhase::Presenting {
                                            session,
                                            paused,
                                            seek,
                                            eos_emitted,
                                        };
                                        fx.push(EsPlusEffect::EmitSink {
                                            epoch,
                                            kind: EmittedSinkEvent::ReadyForData { stream },
                                        });
                                    }
                                }
                            }
                            EsPlusPhase::Opening { .. }
                            | EsPlusPhase::Configuring { .. }
                            | EsPlusPhase::Idle
                            | EsPlusPhase::Unavailable(_)
                            | EsPlusPhase::Releasing { .. }
                            | EsPlusPhase::Quarantined => {}
                        }
                    }
                    EsCallback::PrepareDone(ok) => {
                        if let EsPlusPhase::Priming { session } = self.state {
                            if ok {
                                self.state = EsPlusPhase::Prepared { session };
                            }
                            let speed_with_audio = session.rate_permille
                                != plx_playback_contract::RATE_NORMAL
                                && session.streams.has_audio;
                            if speed_with_audio {
                                fx.push(EsPlusEffect::EmitSink {
                                    epoch,
                                    kind: EmittedSinkEvent::SpeedAudioOk { ok },
                                });
                            }
                            if ok || !speed_with_audio {
                                fx.push(EsPlusEffect::EmitSink {
                                    epoch,
                                    kind: EmittedSinkEvent::Prepared { ok },
                                });
                            }
                        }
                    }
                    EsCallback::Buffer(s, status) => {
                        if status == espp::BUFFER_UNDERRUN {
                            fx.push(EsPlusEffect::EmitSink {
                                epoch,
                                kind: EmittedSinkEvent::Underrun { stream: stream_kind(s) },
                            });
                        }
                    }
                    EsCallback::Eos => match self.state {
                        EsPlusPhase::Presenting { session, paused, seek, eos_emitted } => {
                            if !eos_emitted {
                                self.state = EsPlusPhase::Presenting {
                                    session,
                                    paused,
                                    seek,
                                    eos_emitted: true,
                                };
                                fx.push(EsPlusEffect::EmitSink { epoch, kind: EmittedSinkEvent::Eos });
                            }
                        }
                        EsPlusPhase::Prepared { .. } | EsPlusPhase::Priming { .. } => {
                            fx.push(EsPlusEffect::EmitSink { epoch, kind: EmittedSinkEvent::Eos });
                        }
                        EsPlusPhase::Idle
                        | EsPlusPhase::Unavailable(_)
                        | EsPlusPhase::Opening { .. }
                        | EsPlusPhase::Configuring { .. }
                        | EsPlusPhase::Releasing { .. }
                        | EsPlusPhase::Quarantined => {}
                    },
                    EsCallback::SeekDone => {
                        if let EsPlusPhase::Presenting {
                            mut session,
                            paused,
                            seek,
                            eos_emitted,
                        } = self.state
                        {
                            match seek {
                                SeekPhase::InFlight { pending_next: Some(next_target_ms) } => {
                                    session.streams.video_ready = false;
                                    session.streams.audio_ready = false;
                                    self.state = EsPlusPhase::Presenting {
                                        session,
                                        paused,
                                        seek: SeekPhase::InFlight { pending_next: None },
                                        eos_emitted,
                                    };
                                    fx.push(EsPlusEffect::RunWorkerSeek {
                                        epoch,
                                        target_ms: next_target_ms,
                                    });
                                }
                                SeekPhase::InFlight { pending_next: None } | SeekPhase::Idle => {
                                    if session.streams.has_video {
                                        session.streams.video_ready = true;
                                    }
                                    if session.streams.has_audio {
                                        session.streams.audio_ready = true;
                                    }
                                    self.state = EsPlusPhase::Presenting {
                                        session,
                                        paused,
                                        seek: SeekPhase::Idle,
                                        eos_emitted,
                                    };
                                    fx.push(EsPlusEffect::EmitSink {
                                        epoch,
                                        kind: EmittedSinkEvent::SeekDone,
                                    });
                                }
                            }
                        }
                    }
                    EsCallback::ReadyToSeek(s, resume_from_ms) => {
                        let stream = stream_kind(s);
                        match self.state {
                            EsPlusPhase::Presenting {
                                mut session,
                                paused,
                                seek,
                                eos_emitted,
                            } => match seek {
                                SeekPhase::InFlight { pending_next: Some(_) } => {}
                                SeekPhase::Idle | SeekPhase::InFlight { pending_next: None } => {
                                    match stream {
                                        StreamKind::Video => session.streams.video_ready = true,
                                        StreamKind::Audio => session.streams.audio_ready = true,
                                    }
                                    self.state = EsPlusPhase::Presenting {
                                        session,
                                        paused,
                                        seek,
                                        eos_emitted,
                                    };
                                    fx.push(EsPlusEffect::EmitSink {
                                        epoch,
                                        kind: EmittedSinkEvent::SeekReady { stream, resume_from_ms },
                                    });
                                }
                            },
                            EsPlusPhase::Idle
                            | EsPlusPhase::Unavailable(_)
                            | EsPlusPhase::Opening { .. }
                            | EsPlusPhase::Configuring { .. }
                            | EsPlusPhase::Priming { .. }
                            | EsPlusPhase::Prepared { .. }
                            | EsPlusPhase::Releasing { .. }
                            | EsPlusPhase::Quarantined => {
                                fx.push(EsPlusEffect::EmitSink {
                                    epoch,
                                    kind: EmittedSinkEvent::SeekReady { stream, resume_from_ms },
                                });
                            }
                        }
                    }
                    EsCallback::ResourceConflicted => {
                        fx.push(EsPlusEffect::EmitSink {
                            epoch,
                            kind: EmittedSinkEvent::DecoderRevoked,
                        });
                    }
                    EsCallback::Error(code) => {
                        let mut suppressed_by_speed = false;
                        if code == -26476498 {
                            match self.state {
                                EsPlusPhase::Configuring { session }
                                | EsPlusPhase::Priming { session }
                                | EsPlusPhase::Prepared { session }
                                | EsPlusPhase::Presenting { session, .. }
                                    if session.epoch == epoch
                                        && !session.first_picture_emitted
                                        && session.streams.has_audio =>
                                {
                                    if session.rate_permille
                                        != plx_playback_contract::RATE_NORMAL
                                    {
                                        suppressed_by_speed = true;
                                        fx.push(EsPlusEffect::EmitSink {
                                            epoch,
                                            kind: EmittedSinkEvent::SpeedAudioOk { ok: false },
                                        });
                                    } else {
                                        fx.push(EsPlusEffect::EmitSink {
                                            epoch,
                                            kind: EmittedSinkEvent::AudioRefused,
                                        });
                                    }
                                }
                                EsPlusPhase::Idle
                                | EsPlusPhase::Unavailable(_)
                                | EsPlusPhase::Opening { .. }
                                | EsPlusPhase::Configuring { .. }
                                | EsPlusPhase::Priming { .. }
                                | EsPlusPhase::Prepared { .. }
                                | EsPlusPhase::Presenting { .. }
                                | EsPlusPhase::Releasing { .. }
                                | EsPlusPhase::Quarantined => {}
                            }
                        }
                        if !suppressed_by_speed {
                            fx.push(EsPlusEffect::EmitSink {
                                epoch,
                                kind: EmittedSinkEvent::Error {
                                    class: classify_esplus_error(code),
                                    code: i64::from(code),
                                },
                            });
                        }
                    }
                    EsCallback::FirstFrame => match self.state {
                        EsPlusPhase::Priming { mut session } => {
                            if !session.first_picture_emitted {
                                session.first_picture_emitted = true;
                                self.state = EsPlusPhase::Priming { session };
                                fx.push(EsPlusEffect::EmitSink {
                                    epoch,
                                    kind: EmittedSinkEvent::FirstPicture,
                                });
                            }
                        }
                        EsPlusPhase::Prepared { mut session } => {
                            if !session.first_picture_emitted {
                                session.first_picture_emitted = true;
                                self.state = EsPlusPhase::Prepared { session };
                                fx.push(EsPlusEffect::EmitSink {
                                    epoch,
                                    kind: EmittedSinkEvent::FirstPicture,
                                });
                            }
                        }
                        EsPlusPhase::Presenting {
                            mut session,
                            paused,
                            seek,
                            eos_emitted,
                        } => {
                            if !session.first_picture_emitted {
                                session.first_picture_emitted = true;
                                self.state = EsPlusPhase::Presenting {
                                    session,
                                    paused,
                                    seek,
                                    eos_emitted,
                                };
                                fx.push(EsPlusEffect::EmitSink {
                                    epoch,
                                    kind: EmittedSinkEvent::FirstPicture,
                                });
                            }
                        }
                        EsPlusPhase::Idle
                        | EsPlusPhase::Unavailable(_)
                        | EsPlusPhase::Opening { .. }
                        | EsPlusPhase::Configuring { .. }
                        | EsPlusPhase::Releasing { .. }
                        | EsPlusPhase::Quarantined => {}
                    },
                }
            }
            EsPlusEvent::StartRequested { epoch } => match self.state {
                EsPlusPhase::Prepared { session } => {
                    if session.epoch == epoch {
                        let paused = session.start_paused;
                        self.state = EsPlusPhase::Presenting {
                            session,
                            paused,
                            seek: SeekPhase::Idle,
                            eos_emitted: false,
                        };
                        fx.push(EsPlusEffect::RunWorkerStart { epoch });
                        if paused {
                            fx.push(EsPlusEffect::RunWorkerPause { epoch });
                        }
                    }
                }
                EsPlusPhase::Presenting { session, .. } => {
                    if session.epoch == epoch {
                        fx.push(EsPlusEffect::RunWorkerStart { epoch });
                    }
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Opening { .. }
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Priming { .. }
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::PauseRequested { epoch } => match self.state {
                EsPlusPhase::Priming { mut session } => {
                    if session.epoch == epoch {
                        session.start_paused = true;
                        self.state = EsPlusPhase::Priming { session };
                    }
                }
                EsPlusPhase::Prepared { mut session } => {
                    if session.epoch == epoch {
                        session.start_paused = true;
                        self.state = EsPlusPhase::Prepared { session };
                    }
                }
                EsPlusPhase::Presenting { session, paused: _, seek, eos_emitted } => {
                    if session.epoch == epoch {
                        self.state = EsPlusPhase::Presenting {
                            session,
                            paused: true,
                            seek,
                            eos_emitted,
                        };
                        fx.push(EsPlusEffect::RunWorkerPause { epoch });
                    }
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Opening { .. }
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::ResumeRequested { epoch } => match self.state {
                EsPlusPhase::Priming { mut session } => {
                    if session.epoch == epoch {
                        session.start_paused = false;
                        self.state = EsPlusPhase::Priming { session };
                    }
                }
                EsPlusPhase::Prepared { mut session } => {
                    if session.epoch == epoch {
                        session.start_paused = false;
                        self.state = EsPlusPhase::Prepared { session };
                    }
                }
                EsPlusPhase::Presenting { session, paused: _, seek, eos_emitted } => {
                    if session.epoch == epoch {
                        self.state = EsPlusPhase::Presenting {
                            session,
                            paused: false,
                            seek,
                            eos_emitted,
                        };
                        fx.push(EsPlusEffect::RunWorkerResume { epoch });
                    }
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Opening { .. }
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::SeekRequested { epoch, target_ms } => match self.state {
                EsPlusPhase::Presenting {
                    mut session,
                    paused,
                    seek,
                    eos_emitted: _,
                } => {
                    if session.epoch == epoch {
                        session.streams.video_ready = false;
                        session.streams.audio_ready = false;
                        session.streams.video_eos = false;
                        session.streams.audio_eos = false;
                        session.send_color_next_video = true;
                        match seek {
                            SeekPhase::Idle => {
                                self.state = EsPlusPhase::Presenting {
                                    session,
                                    paused,
                                    seek: SeekPhase::InFlight { pending_next: None },
                                    eos_emitted: false,
                                };
                                fx.push(EsPlusEffect::RunWorkerSeek { epoch, target_ms });
                            }
                            SeekPhase::InFlight { pending_next: _ } => {
                                self.state = EsPlusPhase::Presenting {
                                    session,
                                    paused,
                                    seek: SeekPhase::InFlight { pending_next: Some(target_ms) },
                                    eos_emitted: false,
                                };
                            }
                        }
                    }
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Opening { .. }
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Priming { .. }
                | EsPlusPhase::Prepared { .. }
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::StreamNotPrepared { epoch, stream } => match self.state {
                EsPlusPhase::Priming { mut session } => {
                    if session.epoch == epoch {
                        match stream {
                            StreamKind::Video => session.streams.video_ready = false,
                            StreamKind::Audio => session.streams.audio_ready = false,
                        }
                        self.state = EsPlusPhase::Priming { session };
                    }
                }
                EsPlusPhase::Prepared { mut session } => {
                    if session.epoch == epoch {
                        match stream {
                            StreamKind::Video => session.streams.video_ready = false,
                            StreamKind::Audio => session.streams.audio_ready = false,
                        }
                        self.state = EsPlusPhase::Prepared { session };
                    }
                }
                EsPlusPhase::Presenting {
                    mut session,
                    paused,
                    seek,
                    eos_emitted,
                } => {
                    if session.epoch == epoch {
                        match stream {
                            StreamKind::Video => session.streams.video_ready = false,
                            StreamKind::Audio => session.streams.audio_ready = false,
                        }
                        self.state = EsPlusPhase::Presenting {
                            session,
                            paused,
                            seek,
                            eos_emitted,
                        };
                    }
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Opening { .. }
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::EosRequested { epoch, stream } => match self.state {
                EsPlusPhase::Priming { mut session } => {
                    if session.epoch == epoch {
                        match stream {
                            StreamKind::Video => session.streams.video_eos = true,
                            StreamKind::Audio => session.streams.audio_eos = true,
                        }
                        self.state = EsPlusPhase::Priming { session };
                        fx.push(EsPlusEffect::RunWorkerEos { epoch, stream });
                    }
                }
                EsPlusPhase::Prepared { mut session } => {
                    if session.epoch == epoch {
                        match stream {
                            StreamKind::Video => session.streams.video_eos = true,
                            StreamKind::Audio => session.streams.audio_eos = true,
                        }
                        self.state = EsPlusPhase::Prepared { session };
                        fx.push(EsPlusEffect::RunWorkerEos { epoch, stream });
                    }
                }
                EsPlusPhase::Presenting { mut session, paused, seek, eos_emitted } => {
                    if session.epoch == epoch {
                        match stream {
                            StreamKind::Video => session.streams.video_eos = true,
                            StreamKind::Audio => session.streams.audio_eos = true,
                        }
                        self.state = EsPlusPhase::Presenting {
                            session,
                            paused,
                            seek,
                            eos_emitted,
                        };
                        fx.push(EsPlusEffect::RunWorkerEos { epoch, stream });
                    }
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Opening { .. }
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::ColorSent { epoch } => match self.state {
                EsPlusPhase::Priming { mut session } => {
                    if session.epoch == epoch {
                        session.send_color_next_video = false;
                        self.state = EsPlusPhase::Priming { session };
                    }
                }
                EsPlusPhase::Prepared { mut session } => {
                    if session.epoch == epoch {
                        session.send_color_next_video = false;
                        self.state = EsPlusPhase::Prepared { session };
                    }
                }
                EsPlusPhase::Presenting { mut session, paused, seek, eos_emitted } => {
                    if session.epoch == epoch {
                        session.send_color_next_video = false;
                        self.state = EsPlusPhase::Presenting {
                            session,
                            paused,
                            seek,
                            eos_emitted,
                        };
                    }
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Opening { .. }
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::ClockSampled {
                epoch,
                media_ms,
                baseline_ms,
            } => match self.state {
                EsPlusPhase::Presenting {
                    mut session,
                    paused,
                    seek,
                    eos_emitted,
                } => {
                    if session.epoch == epoch
                        && !paused
                        && seek == SeekPhase::Idle
                        && !session.first_picture_emitted
                    {
                        let advanced_from_start = baseline_ms.is_some_and(|b| media_ms > b);
                        if advanced_from_start {
                            session.first_picture_emitted = true;
                            self.state = EsPlusPhase::Presenting {
                                session,
                                paused,
                                seek,
                                eos_emitted,
                            };
                            fx.push(EsPlusEffect::EmitSink {
                                epoch,
                                kind: EmittedSinkEvent::FirstPicture,
                            });
                        }
                    }
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Opening { .. }
                | EsPlusPhase::Configuring { .. }
                | EsPlusPhase::Priming { .. }
                | EsPlusPhase::Prepared { .. }
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::ReleaseRequested => match self.state {
                EsPlusPhase::Opening { epoch, .. } => {
                    self.state = EsPlusPhase::Releasing { epoch };
                    fx.push(EsPlusEffect::RunWorkerTeardown { epoch });
                }
                EsPlusPhase::Configuring { session }
                | EsPlusPhase::Priming { session }
                | EsPlusPhase::Prepared { session }
                | EsPlusPhase::Presenting { session, .. } => {
                    let epoch = session.epoch;
                    self.state = EsPlusPhase::Releasing { epoch };
                    fx.push(EsPlusEffect::RunWorkerTeardown { epoch });
                }
                EsPlusPhase::Idle
                | EsPlusPhase::Unavailable(_)
                | EsPlusPhase::Releasing { .. }
                | EsPlusPhase::Quarantined => {}
            },
            EsPlusEvent::TeardownCompleted { epoch, outcome } => {
                if let EsPlusPhase::Releasing { epoch: active } = self.state {
                    if active == epoch {
                        self.state = match outcome {
                            TeardownOutcome::Clean => EsPlusPhase::Idle,
                            TeardownOutcome::Leaked => EsPlusPhase::Quarantined,
                        };
                    }
                }
            }
        }
    }
}

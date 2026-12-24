//! Pure Sans-IO state machine for the `PacketSink::configure` probe/open join.
//!
//! Tracks `SinkEvent::Opened(Ok|Err)` and `StreamFacts` per open epoch:
//! - For `ConfigureTiming::AtOpen`: emits [`ConfigureEffect::Configure`] as soon as
//!   `StreamFacts` arrives (unless already aborted).
//! - For `ConfigureTiming::AfterProbe`: emits [`ConfigureEffect::Configure`] only once both
//!   `Opened(Ok)` and `StreamFacts` have arrived, and gates per-stream `submit()` via
//!   [`ConfigureJoinMachine::can_submit`] until `ConfigureVerdict(Ok|NoOp)` and
//!   `ReadyForData { stream }` have both arrived.
//! - Aborts immediately on `Opened(Err)` (whether before or after `StreamFacts`), preventing any
//!   later `ConfigureEffect::Configure` emission or submission.
#![deny(clippy::wildcard_enum_match_arm)]

use plx_base::task::MainThread;
use plx_playback_contract::packet_sink::{
    ConfigureTiming, OpenFacts, OpenFailure, PacketSink, SinkEpoch, SinkEvent, StreamConfig,
    StreamKind, Verb,
};

/// State of [`ConfigureJoinMachine`], carrying phase-scoped data inside enum variants.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ConfigureJoinPhase {
    #[default]
    Idle,
    Armed {
        epoch: SinkEpoch,
        timing: ConfigureTiming,
        open_facts: Option<OpenFacts>,
        probed: Option<StreamConfig>,
        video_ready: bool,
        audio_ready: bool,
    },
    Configuring {
        epoch: SinkEpoch,
        timing: ConfigureTiming,
        open_facts: Option<OpenFacts>,
        probed: StreamConfig,
        video_ready: bool,
        audio_ready: bool,
    },
    Configured {
        epoch: SinkEpoch,
        timing: ConfigureTiming,
        open_facts: Option<OpenFacts>,
        video_ready: bool,
        audio_ready: bool,
    },
    Aborted(OpenFailure),
}

/// Inputs advancing [`ConfigureJoinMachine`].
#[derive(Clone, Debug, PartialEq)]
pub enum ConfigureEvent {
    Reset,
    Arm {
        epoch: SinkEpoch,
        timing: ConfigureTiming,
    },
    OpenedOk(OpenFacts),
    OpenedErr(OpenFailure),
    ReadyForData(StreamKind),
    StreamFacts(StreamConfig),
    ConfigureVerdict(Verb),
}

/// Side effects emitted by [`ConfigureJoinMachine::transition`].
#[derive(Clone, Debug, PartialEq)]
pub enum ConfigureEffect {
    Configure(StreamConfig),
}

/// Pure single-writer Sans-IO machine for the open/probe `PacketSink::configure` join.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigureJoinMachine {
    phase: ConfigureJoinPhase,
}

impl ConfigureJoinMachine {
    pub fn new() -> Self {
        Self {
            phase: ConfigureJoinPhase::Idle,
        }
    }

    pub fn step(&mut self, event: ConfigureEvent) -> Vec<ConfigureEffect> {
        let mut fx = Vec::new();
        self.transition(event, &mut fx);
        fx
    }

    pub fn step_into(&mut self, event: ConfigureEvent, fx: &mut Vec<ConfigureEffect>) {
        self.transition(event, fx);
    }

    pub fn phase(&self) -> &ConfigureJoinPhase {
        &self.phase
    }

    pub fn aborted(&self) -> Option<OpenFailure> {
        match self.phase {
            ConfigureJoinPhase::Aborted(fail) => Some(fail),
            ConfigureJoinPhase::Idle
            | ConfigureJoinPhase::Armed { .. }
            | ConfigureJoinPhase::Configuring { .. }
            | ConfigureJoinPhase::Configured { .. } => None,
        }
    }

    pub fn configured(&self) -> bool {
        matches!(self.phase, ConfigureJoinPhase::Configured { .. })
    }

    /// True once `stream` may accept access units (`AfterProbe` holds until `configure` succeeded
    /// and `ReadyForData { stream }` arrived).
    pub fn can_submit(&self, timing: ConfigureTiming, stream: StreamKind) -> bool {
        match &self.phase {
            ConfigureJoinPhase::Aborted(_) => false,
            ConfigureJoinPhase::Idle
            | ConfigureJoinPhase::Armed { .. }
            | ConfigureJoinPhase::Configuring { .. } => matches!(timing, ConfigureTiming::AtOpen),
            ConfigureJoinPhase::Configured {
                video_ready,
                audio_ready,
                ..
            } => match timing {
                ConfigureTiming::AtOpen => true,
                ConfigureTiming::AfterProbe => match stream {
                    StreamKind::Video => *video_ready,
                    StreamKind::Audio => *audio_ready,
                },
            },
        }
    }

    fn transition(&mut self, event: ConfigureEvent, effects: &mut Vec<ConfigureEffect>) {
        let prev = std::mem::replace(&mut self.phase, ConfigureJoinPhase::Idle);
        self.phase = match event {
            ConfigureEvent::Reset => ConfigureJoinPhase::Idle,
            ConfigureEvent::Arm { epoch, timing } => ConfigureJoinPhase::Armed {
                epoch,
                timing,
                open_facts: None,
                probed: None,
                video_ready: false,
                audio_ready: false,
            },
            ConfigureEvent::OpenedOk(facts) => match prev {
                ConfigureJoinPhase::Idle => ConfigureJoinPhase::Idle,
                ConfigureJoinPhase::Aborted(fail) => ConfigureJoinPhase::Aborted(fail),
                ConfigureJoinPhase::Armed {
                    epoch,
                    timing,
                    open_facts: _,
                    probed,
                    video_ready,
                    audio_ready,
                } => match probed {
                    Some(cfg) => {
                        effects.push(ConfigureEffect::Configure(cfg.clone()));
                        ConfigureJoinPhase::Configuring {
                            epoch,
                            timing,
                            open_facts: Some(facts),
                            probed: cfg,
                            video_ready,
                            audio_ready,
                        }
                    }
                    None => ConfigureJoinPhase::Armed {
                        epoch,
                        timing,
                        open_facts: Some(facts),
                        probed: None,
                        video_ready,
                        audio_ready,
                    },
                },
                ConfigureJoinPhase::Configuring {
                    epoch,
                    timing,
                    open_facts: _,
                    probed,
                    video_ready,
                    audio_ready,
                } => ConfigureJoinPhase::Configuring {
                    epoch,
                    timing,
                    open_facts: Some(facts),
                    probed,
                    video_ready,
                    audio_ready,
                },
                ConfigureJoinPhase::Configured {
                    epoch,
                    timing,
                    open_facts: _,
                    video_ready,
                    audio_ready,
                } => ConfigureJoinPhase::Configured {
                    epoch,
                    timing,
                    open_facts: Some(facts),
                    video_ready,
                    audio_ready,
                },
            },
            ConfigureEvent::OpenedErr(fail) => match prev {
                ConfigureJoinPhase::Idle => ConfigureJoinPhase::Idle,
                ConfigureJoinPhase::Aborted(existing) => ConfigureJoinPhase::Aborted(existing),
                ConfigureJoinPhase::Armed { .. }
                | ConfigureJoinPhase::Configuring { .. }
                | ConfigureJoinPhase::Configured { .. } => ConfigureJoinPhase::Aborted(fail),
            },
            ConfigureEvent::ReadyForData(stream) => match prev {
                ConfigureJoinPhase::Idle => ConfigureJoinPhase::Idle,
                ConfigureJoinPhase::Aborted(fail) => ConfigureJoinPhase::Aborted(fail),
                ConfigureJoinPhase::Armed {
                    epoch,
                    timing,
                    open_facts,
                    probed,
                    video_ready,
                    audio_ready,
                } => ConfigureJoinPhase::Armed {
                    epoch,
                    timing,
                    open_facts,
                    probed,
                    video_ready: video_ready || matches!(stream, StreamKind::Video),
                    audio_ready: audio_ready || matches!(stream, StreamKind::Audio),
                },
                ConfigureJoinPhase::Configuring {
                    epoch,
                    timing,
                    open_facts,
                    probed,
                    video_ready,
                    audio_ready,
                } => ConfigureJoinPhase::Configuring {
                    epoch,
                    timing,
                    open_facts,
                    probed,
                    video_ready: video_ready || matches!(stream, StreamKind::Video),
                    audio_ready: audio_ready || matches!(stream, StreamKind::Audio),
                },
                ConfigureJoinPhase::Configured {
                    epoch,
                    timing,
                    open_facts,
                    video_ready,
                    audio_ready,
                } => ConfigureJoinPhase::Configured {
                    epoch,
                    timing,
                    open_facts,
                    video_ready: video_ready || matches!(stream, StreamKind::Video),
                    audio_ready: audio_ready || matches!(stream, StreamKind::Audio),
                },
            },
            ConfigureEvent::StreamFacts(cfg) => match prev {
                ConfigureJoinPhase::Idle => ConfigureJoinPhase::Idle,
                ConfigureJoinPhase::Aborted(fail) => ConfigureJoinPhase::Aborted(fail),
                ConfigureJoinPhase::Armed {
                    epoch,
                    timing,
                    open_facts,
                    probed: _,
                    video_ready,
                    audio_ready,
                } => {
                    let ready = match timing {
                        ConfigureTiming::AtOpen => true,
                        ConfigureTiming::AfterProbe => open_facts.is_some(),
                    };
                    if ready {
                        effects.push(ConfigureEffect::Configure(cfg.clone()));
                        ConfigureJoinPhase::Configuring {
                            epoch,
                            timing,
                            open_facts,
                            probed: cfg,
                            video_ready,
                            audio_ready,
                        }
                    } else {
                        ConfigureJoinPhase::Armed {
                            epoch,
                            timing,
                            open_facts,
                            probed: Some(cfg),
                            video_ready,
                            audio_ready,
                        }
                    }
                }
                ConfigureJoinPhase::Configuring {
                    epoch,
                    timing,
                    open_facts,
                    probed,
                    video_ready,
                    audio_ready,
                } => ConfigureJoinPhase::Configuring {
                    epoch,
                    timing,
                    open_facts,
                    probed,
                    video_ready,
                    audio_ready,
                },
                ConfigureJoinPhase::Configured {
                    epoch,
                    timing,
                    open_facts,
                    video_ready,
                    audio_ready,
                } => ConfigureJoinPhase::Configured {
                    epoch,
                    timing,
                    open_facts,
                    video_ready,
                    audio_ready,
                },
            },
            ConfigureEvent::ConfigureVerdict(verb) => match prev {
                ConfigureJoinPhase::Idle => ConfigureJoinPhase::Idle,
                ConfigureJoinPhase::Aborted(fail) => ConfigureJoinPhase::Aborted(fail),
                ConfigureJoinPhase::Armed {
                    epoch,
                    timing,
                    open_facts,
                    probed,
                    video_ready,
                    audio_ready,
                } => ConfigureJoinPhase::Armed {
                    epoch,
                    timing,
                    open_facts,
                    probed,
                    video_ready,
                    audio_ready,
                },
                ConfigureJoinPhase::Configuring {
                    epoch,
                    timing,
                    open_facts,
                    probed,
                    video_ready,
                    audio_ready,
                } => match verb {
                    Verb::Ok | Verb::NoOp => ConfigureJoinPhase::Configured {
                        epoch,
                        timing,
                        open_facts,
                        video_ready,
                        audio_ready,
                    },
                    Verb::Refused(_) => ConfigureJoinPhase::Armed {
                        epoch,
                        timing,
                        open_facts,
                        probed: Some(probed),
                        video_ready,
                        audio_ready,
                    },
                },
                ConfigureJoinPhase::Configured {
                    epoch,
                    timing,
                    open_facts,
                    video_ready,
                    audio_ready,
                } => ConfigureJoinPhase::Configured {
                    epoch,
                    timing,
                    open_facts,
                    video_ready,
                    audio_ready,
                },
            },
        };
    }
}

/// Coordinates [`ConfigureTiming::AfterProbe`] and [`ConfigureTiming::AtOpen`] open/probe join
/// invariants (`SPEC.md §4.2`) for `FeedBackend` and tests.
#[derive(Clone, Debug, Default)]
pub struct ConfigureJoin {
    machine: ConfigureJoinMachine,
    pending: Vec<ConfigureEffect>,
}

impl ConfigureJoin {
    pub fn new() -> Self {
        Self {
            machine: ConfigureJoinMachine::new(),
            pending: Vec::new(),
        }
    }

    pub fn arm(&mut self, epoch: SinkEpoch, timing: ConfigureTiming) {
        self.pending.clear();
        self.machine
            .step_into(ConfigureEvent::Arm { epoch, timing }, &mut self.pending);
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.machine
            .step_into(ConfigureEvent::Reset, &mut self.pending);
    }

    pub fn on_sink_events(&mut self, events: &[SinkEvent]) {
        for ev in events {
            let cev = match ev {
                SinkEvent::Opened(Ok(facts)) => Some(ConfigureEvent::OpenedOk(*facts)),
                SinkEvent::Opened(Err(fail)) => Some(ConfigureEvent::OpenedErr(*fail)),
                SinkEvent::ReadyForData { stream } => Some(ConfigureEvent::ReadyForData(*stream)),
                SinkEvent::Prepared { .. }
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
                | SinkEvent::Diagnostic(_, _) => None,
            };
            if let Some(cev) = cev {
                self.machine.step_into(cev, &mut self.pending);
            }
        }
        if self.machine.aborted().is_some() {
            self.pending.clear();
        }
    }

    pub fn on_stream_facts(&mut self, config: StreamConfig) {
        self.machine
            .step_into(ConfigureEvent::StreamFacts(config), &mut self.pending);
    }

    pub fn aborted(&self) -> Option<OpenFailure> {
        self.machine.aborted()
    }

    pub fn configured(&self) -> bool {
        self.machine.configured()
    }

    pub fn maybe_configure(&mut self, sink: &dyn PacketSink, mt: &MainThread) -> Option<Verb> {
        if self.machine.aborted().is_some() {
            self.pending.clear();
            return None;
        }
        let pending = std::mem::take(&mut self.pending);
        let mut last = None;
        for fx in pending {
            match fx {
                ConfigureEffect::Configure(cfg) => {
                    let verb = sink.configure(mt, &cfg);
                    self.machine.step_into(
                        ConfigureEvent::ConfigureVerdict(verb),
                        &mut self.pending,
                    );
                    last = Some(verb);
                }
            }
        }
        last
    }

    pub fn can_submit(&self, sink: &dyn PacketSink, stream: StreamKind) -> bool {
        self.machine.can_submit(sink.traits().configure, stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_playback_contract::packet_sink::OpenFailureKind;
    use plx_playback_contract::packet_sink_fake::{sample_stream_config, FakePacketSink};

    #[test]
    fn after_probe_joins_open_and_stream_facts_and_gates_per_stream_submit() {
        let mut m = ConfigureJoinMachine::new();
        let cfg = sample_stream_config(&FakePacketSink::esplus_like_traits());
        let open_ok = OpenFacts {
            audio_pts_offset_ns: 0,
            applied_rate_permille: 1000,
        };

        assert!(m
            .step(ConfigureEvent::Arm {
                epoch: SinkEpoch(1),
                timing: ConfigureTiming::AfterProbe,
            })
            .is_empty());
        assert!(!m.can_submit(ConfigureTiming::AfterProbe, StreamKind::Video));

        assert!(m.step(ConfigureEvent::OpenedOk(open_ok)).is_empty());
        let fx = m.step(ConfigureEvent::StreamFacts(cfg.clone()));
        assert_eq!(fx, vec![ConfigureEffect::Configure(cfg)]);
        assert!(!m.configured());

        // Refused verdict returns to Armed without claiming Configured.
        assert!(m
            .step(ConfigureEvent::ConfigureVerdict(Verb::Refused(-1)))
            .is_empty());
        assert!(!m.configured());

        // Re-arm and complete ConfigureVerdict(Ok) + ReadyForData per stream.
        m.step(ConfigureEvent::Arm {
            epoch: SinkEpoch(2),
            timing: ConfigureTiming::AfterProbe,
        });
        let cfg2 = sample_stream_config(&FakePacketSink::esplus_like_traits());
        assert!(m.step(ConfigureEvent::StreamFacts(cfg2.clone())).is_empty());
        assert_eq!(
            m.step(ConfigureEvent::OpenedOk(open_ok)),
            vec![ConfigureEffect::Configure(cfg2)]
        );
        assert!(m
            .step(ConfigureEvent::ConfigureVerdict(Verb::Ok))
            .is_empty());
        assert!(m.configured());
        assert!(!m.can_submit(ConfigureTiming::AfterProbe, StreamKind::Video));
        m.step(ConfigureEvent::ReadyForData(StreamKind::Video));
        assert!(m.can_submit(ConfigureTiming::AfterProbe, StreamKind::Video));
        assert!(!m.can_submit(ConfigureTiming::AfterProbe, StreamKind::Audio));
        m.step(ConfigureEvent::ReadyForData(StreamKind::Audio));
        assert!(m.can_submit(ConfigureTiming::AfterProbe, StreamKind::Audio));
    }

    #[test]
    fn at_open_emits_configure_immediately_and_abort_stops_all_submits() {
        let mut m = ConfigureJoinMachine::new();
        let cfg = sample_stream_config(&FakePacketSink::starfish_like_traits());
        m.step(ConfigureEvent::Arm {
            epoch: SinkEpoch(3),
            timing: ConfigureTiming::AtOpen,
        });
        assert!(m.can_submit(ConfigureTiming::AtOpen, StreamKind::Video));
        assert_eq!(
            m.step(ConfigureEvent::StreamFacts(cfg.clone())),
            vec![ConfigureEffect::Configure(cfg)]
        );
        m.step(ConfigureEvent::ConfigureVerdict(Verb::Ok));
        assert!(m.configured());

        let fail = OpenFailure {
            kind: OpenFailureKind::Refused,
            code: 601,
        };
        assert!(m.step(ConfigureEvent::OpenedErr(fail)).is_empty());
        assert_eq!(m.aborted(), Some(fail));
        assert!(!m.can_submit(ConfigureTiming::AtOpen, StreamKind::Video));
        assert!(m.step(ConfigureEvent::Reset).is_empty());
        assert_eq!(m.aborted(), None);
    }

    #[test]
    fn configure_timing_after_probe_join_and_abort_invariants() {
        use plx_playback_contract::packet_sink::OpenAnswer;
        use plx_playback_contract::packet_sink_fake::{sample_session_open, FakeSinkCall};

        let mt = unsafe { MainThread::assume() };
        let open_ok = SinkEvent::Opened(Ok(OpenFacts {
            audio_pts_offset_ns: 0,
            applied_rate_permille: 1000,
        }));
        let open_err = SinkEvent::Opened(Err(OpenFailure {
            kind: OpenFailureKind::Refused,
            code: 601,
        }));

        let (sink, handle) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        let cfg = sample_stream_config(sink.traits());
        let mut join = ConfigureJoin::new();
        assert_eq!(sink.open(&mt, &sample_session_open(), SinkEpoch(1)), OpenAnswer::Started);
        join.arm(SinkEpoch(1), sink.traits().configure);

        join.on_sink_events(&[open_ok.clone()]);
        assert_eq!(join.maybe_configure(&sink, &mt), None);
        assert!(!join.can_submit(&sink, StreamKind::Video));
        assert!(!join.can_submit(&sink, StreamKind::Audio));

        join.on_stream_facts(cfg.clone());
        assert_eq!(join.maybe_configure(&sink, &mt), Some(Verb::Ok));
        assert!(join.configured());
        assert!(!join.can_submit(&sink, StreamKind::Video));
        assert!(!join.can_submit(&sink, StreamKind::Audio));

        join.on_sink_events(&[SinkEvent::ReadyForData { stream: StreamKind::Video }]);
        assert!(join.can_submit(&sink, StreamKind::Video));
        assert!(!join.can_submit(&sink, StreamKind::Audio));
        join.on_sink_events(&[SinkEvent::ReadyForData { stream: StreamKind::Audio }]);
        assert!(join.can_submit(&sink, StreamKind::Audio));
        assert!(handle.calls().iter().any(|c| matches!(c, FakeSinkCall::Configure { .. })));

        let (sink2, handle2) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        let mut join2 = ConfigureJoin::new();
        assert_eq!(sink2.open(&mt, &sample_session_open(), SinkEpoch(2)), OpenAnswer::Started);
        join2.arm(SinkEpoch(2), sink2.traits().configure);
        join2.on_stream_facts(cfg.clone());
        assert_eq!(join2.maybe_configure(&sink2, &mt), None);
        join2.on_sink_events(&[open_ok.clone()]);
        assert_eq!(join2.maybe_configure(&sink2, &mt), Some(Verb::Ok));
        assert_eq!(
            handle2.calls().iter().filter(|c| matches!(c, FakeSinkCall::Configure { .. })).count(),
            1
        );

        for err_first in [true, false] {
            let (sink3, handle3) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
            let mut join3 = ConfigureJoin::new();
            assert_eq!(sink3.open(&mt, &sample_session_open(), SinkEpoch(3)), OpenAnswer::Started);
            join3.arm(SinkEpoch(3), sink3.traits().configure);
            if err_first {
                join3.on_sink_events(&[open_err.clone()]);
                join3.on_stream_facts(cfg.clone());
            } else {
                join3.on_stream_facts(cfg.clone());
                join3.on_sink_events(&[open_err.clone()]);
            }
            assert_eq!(join3.maybe_configure(&sink3, &mt), None);
            assert!(join3.aborted().is_some());
            assert!(!join3.can_submit(&sink3, StreamKind::Video));
            assert!(!handle3.calls().iter().any(|c| matches!(c, FakeSinkCall::Configure { .. })));
        }

        let (sink4, handle4) = FakePacketSink::new(FakePacketSink::esplus_like_traits());
        let mut join4 = ConfigureJoin::new();
        assert_eq!(sink4.open(&mt, &sample_session_open(), SinkEpoch(4)), OpenAnswer::Started);
        join4.arm(SinkEpoch(4), sink4.traits().configure);
        join4.on_stream_facts(cfg);
        join4.on_sink_events(&[open_ok, open_err]);
        assert_eq!(join4.maybe_configure(&sink4, &mt), None);
        assert!(join4.aborted().is_some());
        assert!(!join4.configured());
        assert!(!handle4.calls().iter().any(|c| matches!(c, FakeSinkCall::Configure { .. })));
    }
}

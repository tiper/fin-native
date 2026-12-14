//! Pure state machine governing the hero trailer preview lifecycle, cycle budget,
//! and circuit breaker.
//!
//! Sans-IO (`ci/check-deps.sh`): starts no threads, performs no network or engine IO,
//! and reads no clocks. Driven by `super::preview`.
#![deny(clippy::wildcard_enum_match_arm)]

use plx_plex::plex::ServerId;

/// Admitted Loads per process, from source arithmetic (`preview.rs` doc). Not a device measurement.
pub const CYCLE_BUDGET: u32 = 14;

/// Per-item negative facts capacity.
pub(super) const CACHE_CAP: usize = 64;

/// How much a bound preview multiplies the hero scrim curve: the [`View::field`] of a picture that
/// is up. 1.35 is the video-bound row the legibility table grades.
///
/// `ui::landing_hero::PREVIEW_FIELD` is the same number from the other side: the scrim curve
/// that consumes it is `ui`'s, and `ui` may not name `player` (nor `player` name `ui`), so each
/// owns a copy and `screens::detail`'s `preview_plane_tests` pin them equal.
pub const PREVIEW_FIELD: f32 = 1.35;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fact {
    NoExtra,
    RefusedDirect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Fetching,
    Loading,
    Abandoning,
    Binding,
    Playing,
    Stopping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Accepted,
    Disabled,
    Cached(Fact),
    BreakerOpen,
    BudgetSpent,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// Art texture alpha over the plane. 1 is a still, 0 is picture only.
    pub art: f32,
    /// Meta line and synopsis. Logo, title and the control row do not use this.
    pub prose: f32,
    /// Raised field strength. 1 until a picture is bound, then [`PREVIEW_FIELD`].
    pub field: f32,
    /// True once a frame has been presented, so hero chrome must not sample the framebuffer.
    pub picture: bool,
    pub playing: bool,
}

impl View {
    pub const STILL: Self = Self {
        art: 1.0,
        prose: 1.0,
        field: 1.0,
        picture: false,
        playing: false,
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    sid: u32,
    rk: String,
    fact: Fact,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Fetching {
        key: (u32, String),
        started_ms: u32,
    },
    Loading {
        key: Option<(u32, String)>,
        admitted: bool,
        started_ms: u32,
    },
    Abandoning {
        key: Option<(u32, String)>,
        admitted: bool,
        started_ms: u32,
    },
    Binding {
        key: Option<(u32, String)>,
        admitted: bool,
        started_ms: u32,
    },
    Playing {
        key: Option<(u32, String)>,
        admitted: bool,
        started_ms: u32,
    },
    Stopping {
        key: Option<(u32, String)>,
        admitted: bool,
        started_ms: u32,
    },
}

pub enum PreviewInput {
    Start {
        sid: ServerId,
        rk: String,
        now_ms: u32,
        enabled: bool,
    },
    CheckBlocked {
        sid: ServerId,
        rk: String,
        enabled: bool,
    },
    Admit,
    AdmitSeek,
    RefuseAdmission,
    RefuseDirect {
        sid: ServerId,
        rk: String,
    },
    RefuseLanding,
    NoExtra {
        sid: ServerId,
        rk: String,
    },
    FailAdmitted {
        num: u32,
    },
    Abandon,
    Bound,
    Picture {
        now_ms: u32,
    },
    Eos,
    Stopped,
    Halted {
        still_live: bool,
    },
    /// Stop initiated before any preview landing was installed on `PlaybackSession`.
    /// If the preview resolve is still `Fetching`, emits [`PreviewFx::CancelResolve`].
    HaltBeforeLanding,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewFx {
    StartResult {
        start: Start,
        phase: Phase,
    },
    PhaseChanged {
        from: Phase,
        to: Phase,
        rk: String,
    },
    FirstPictureLine(String),
    LogBlocked {
        rk: String,
        reason: Start,
    },
    CancelResolve,
}

fn phase_of(state: &State) -> Phase {
    match state {
        State::Idle => Phase::Idle,
        State::Fetching { .. } => Phase::Fetching,
        State::Loading { .. } => Phase::Loading,
        State::Abandoning { .. } => Phase::Abandoning,
        State::Binding { .. } => Phase::Binding,
        State::Playing { .. } => Phase::Playing,
        State::Stopping { .. } => Phase::Stopping,
    }
}

fn key_rk_of(state: &State) -> String {
    match state {
        State::Idle => String::new(),
        State::Fetching { key, .. } => key.1.clone(),
        State::Loading { key, .. }
        | State::Abandoning { key, .. }
        | State::Binding { key, .. }
        | State::Playing { key, .. }
        | State::Stopping { key, .. } => key.as_ref().map(|(_, rk)| rk.clone()).unwrap_or_default(),
    }
}

fn block_reason(
    breaker: bool,
    cycles: u32,
    cache: &[Entry],
    sid: ServerId,
    rk: &str,
    enabled: bool,
) -> Option<Start> {
    if !enabled {
        Some(Start::Disabled)
    } else if breaker {
        Some(Start::BreakerOpen)
    } else if cycles >= CYCLE_BUDGET {
        Some(Start::BudgetSpent)
    } else {
        let sid = u32::from(sid.raw());
        cache
            .iter()
            .find(|e| e.sid == sid && e.rk == rk)
            .map(|e| Start::Cached(e.fact))
    }
}

fn cache_remember(cache: &mut Vec<Entry>, sid: u32, rk: &str, fact: Fact) {
    if let Some(existing) = cache.iter_mut().find(|e| e.sid == sid && e.rk == rk) {
        existing.fact = fact;
        return;
    }
    if cache.len() >= CACHE_CAP {
        cache.remove(0);
    }
    cache.push(Entry {
        sid,
        rk: rk.to_owned(),
        fact,
    });
}

/// Host-testable machine. `super::preview` drives it; tests drive it via [`PreviewMachine::step`].
#[derive(Debug)]
pub struct PreviewMachine {
    state: State,
    cycles: u32,
    breaker: bool,
    nops: u32,
    cache: Vec<Entry>,
    picture_ms: Option<u32>,
    last_num: u32,
    /// The last `blocked` answer that was logged, so the reason is written once per change.
    told: Option<(u32, String, Option<Start>)>,
}

impl Default for PreviewMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewMachine {
    pub fn new() -> Self {
        Self {
            state: State::Idle,
            cycles: 0,
            breaker: false,
            nops: 0,
            cache: Vec::new(),
            picture_ms: None,
            last_num: 0,
            told: None,
        }
    }

    pub fn phase(&self) -> Phase {
        phase_of(&self.state)
    }

    pub fn breaker_open(&self) -> bool {
        self.breaker
    }

    pub fn cycles(&self) -> u32 {
        self.cycles
    }

    pub fn picture_shown(&self) -> bool {
        matches!(self.picture_ms, Some(_))
    }

    pub fn expects_landing(&self) -> bool {
        matches!(self.state, State::Fetching { .. })
    }

    pub fn seek_budget_ok(&self) -> bool {
        self.cycles < CYCLE_BUDGET
    }

    pub fn fact(&self, sid: ServerId, rk: &str) -> Option<Fact> {
        let sid = u32::from(sid.raw());
        self.cache
            .iter()
            .find(|e| e.sid == sid && e.rk == rk)
            .map(|e| e.fact)
    }

    /// Zero-allocation frame check: returns `(reason, changed_from_last_told)`.
    pub fn peek_blocked(&self, sid: ServerId, rk: &str, enabled: bool) -> (Option<Start>, bool) {
        let reason = block_reason(self.breaker, self.cycles, &self.cache, sid, rk, enabled);
        let sid = u32::from(sid.raw());
        let same = matches!(
            &self.told,
            Some((s, r, why)) if *s == sid && r == rk && *why == reason
        );
        (reason, !same)
    }

    /// **`Loading`/`Binding` count as "picture up" too, once this session has shown one before.**
    pub fn view(&self) -> View {
        let picture = matches!(self.picture_ms, Some(_))
            && matches!(
                self.state,
                State::Loading { .. } | State::Binding { .. } | State::Playing { .. }
            );
        if !picture {
            return View::STILL;
        }
        View {
            art: 0.0,
            prose: 0.0,
            field: PREVIEW_FIELD,
            picture: true,
            playing: true,
        }
    }

    pub fn step(&mut self, input: PreviewInput) -> Vec<PreviewFx> {
        let mut fx = Vec::new();
        self.transition(input, &mut fx);
        fx
    }

    fn transition(&mut self, input: PreviewInput, fx: &mut Vec<PreviewFx>) {
        let from = phase_of(&self.state);
        let rk_before = key_rk_of(&self.state);
        let mut suppress_phase_fx = false;
        match input {
            PreviewInput::Start {
                sid,
                rk,
                now_ms,
                enabled,
            } => {
                suppress_phase_fx = true;
                if let Some(refusal) =
                    block_reason(self.breaker, self.cycles, &self.cache, sid, &rk, enabled)
                {
                    self.nops += 1;
                    fx.push(PreviewFx::StartResult {
                        start: refusal,
                        phase: from,
                    });
                    return;
                }
                if !matches!(self.state, State::Idle) {
                    fx.push(PreviewFx::StartResult {
                        start: Start::Busy,
                        phase: from,
                    });
                    return;
                }
                self.state = State::Fetching {
                    key: (u32::from(sid.raw()), rk),
                    started_ms: now_ms,
                };
                self.picture_ms = None;
                self.last_num = 0;
                fx.push(PreviewFx::StartResult {
                    start: Start::Accepted,
                    phase: Phase::Fetching,
                });
            }
            PreviewInput::CheckBlocked { sid, rk, enabled } => {
                suppress_phase_fx = true;
                let reason = block_reason(self.breaker, self.cycles, &self.cache, sid, &rk, enabled);
                let sid = u32::from(sid.raw());
                let changed = !matches!(
                    &self.told,
                    Some((s, r, why)) if *s == sid && r == &rk && *why == reason
                );
                if changed {
                    self.told = Some((sid, rk.clone(), reason));
                    if let Some(reason) = reason {
                        fx.push(PreviewFx::LogBlocked { rk, reason });
                    }
                }
            }
            PreviewInput::Admit => {
                match std::mem::replace(&mut self.state, State::Idle) {
                    State::Fetching { key, started_ms } => {
                        self.cycles = self.cycles.saturating_add(1);
                        self.state = State::Loading {
                            key: Some(key),
                            admitted: true,
                            started_ms,
                        };
                    }
                    State::Loading {
                        key,
                        admitted,
                        started_ms,
                    } => {
                        if !admitted {
                            self.cycles = self.cycles.saturating_add(1);
                        }
                        self.state = State::Loading {
                            key,
                            admitted: true,
                            started_ms,
                        };
                    }
                    other @ (State::Idle
                    | State::Abandoning { .. }
                    | State::Binding { .. }
                    | State::Playing { .. }
                    | State::Stopping { .. }) => {
                        self.state = other;
                    }
                }
            }
            PreviewInput::AdmitSeek => {
                suppress_phase_fx = true;
                let (key, started_ms) = match std::mem::replace(&mut self.state, State::Idle) {
                    State::Idle => (None, 0),
                    State::Fetching { key, started_ms } => (Some(key), started_ms),
                    State::Loading { key, started_ms, .. }
                    | State::Abandoning { key, started_ms, .. }
                    | State::Binding { key, started_ms, .. }
                    | State::Playing { key, started_ms, .. }
                    | State::Stopping { key, started_ms, .. } => (key, started_ms),
                };
                self.state = State::Loading {
                    key,
                    admitted: true,
                    started_ms,
                };
                self.cycles = self.cycles.saturating_add(1);
            }
            PreviewInput::RefuseAdmission => {
                self.nops += 1;
                self.state = State::Idle;
            }
            PreviewInput::RefuseDirect { sid, rk } => {
                let mut cache = std::mem::replace(&mut self.cache, Vec::new());
                cache_remember(&mut cache, u32::from(sid.raw()), &rk, Fact::RefusedDirect);
                self.cache = cache;
                self.nops += 1;
                self.state = State::Idle;
            }
            PreviewInput::RefuseLanding => {
                if let State::Fetching { key, .. } =
                    std::mem::replace(&mut self.state, State::Idle)
                {
                    let mut cache = std::mem::replace(&mut self.cache, Vec::new());
                    cache_remember(&mut cache, key.0, &key.1, Fact::RefusedDirect);
                    self.cache = cache;
                }
                self.nops += 1;
            }
            PreviewInput::NoExtra { sid, rk } => {
                let mut cache = std::mem::replace(&mut self.cache, Vec::new());
                cache_remember(&mut cache, u32::from(sid.raw()), &rk, Fact::NoExtra);
                self.cache = cache;
                self.nops += 1;
                self.state = State::Idle;
            }
            PreviewInput::FailAdmitted { num } => {
                let admitted = match std::mem::replace(&mut self.state, State::Idle) {
                    State::Idle | State::Fetching { .. } => false,
                    State::Loading { admitted, .. }
                    | State::Abandoning { admitted, .. }
                    | State::Binding { admitted, .. }
                    | State::Playing { admitted, .. }
                    | State::Stopping { admitted, .. } => admitted,
                };
                if admitted && !self.breaker && matches!(self.picture_ms, None) {
                    self.breaker = true;
                }
                self.last_num = num;
                self.nops += 1;
            }
            PreviewInput::Abandon => {
                match std::mem::replace(&mut self.state, State::Idle) {
                    State::Idle => {}
                    State::Fetching { key, started_ms } => {
                        self.state = State::Abandoning {
                            key: Some(key),
                            admitted: false,
                            started_ms,
                        };
                    }
                    State::Loading {
                        key,
                        admitted,
                        started_ms,
                    }
                    | State::Binding {
                        key,
                        admitted,
                        started_ms,
                    } => {
                        self.state = State::Abandoning {
                            key,
                            admitted,
                            started_ms,
                        };
                    }
                    State::Abandoning {
                        key,
                        admitted,
                        started_ms,
                    }
                    | State::Playing {
                        key,
                        admitted,
                        started_ms,
                    }
                    | State::Stopping {
                        key,
                        admitted,
                        started_ms,
                    } => {
                        self.state = State::Stopping {
                            key,
                            admitted,
                            started_ms,
                        };
                    }
                }
            }
            PreviewInput::Bound => {
                match std::mem::replace(&mut self.state, State::Idle) {
                    State::Loading {
                        key,
                        admitted,
                        started_ms,
                    } => {
                        self.state = State::Binding {
                            key,
                            admitted,
                            started_ms,
                        };
                    }
                    other @ (State::Idle
                    | State::Fetching { .. }
                    | State::Abandoning { .. }
                    | State::Binding { .. }
                    | State::Playing { .. }
                    | State::Stopping { .. }) => {
                        self.state = other;
                    }
                }
            }
            PreviewInput::Picture { now_ms } => {
                match std::mem::replace(&mut self.state, State::Idle) {
                    State::Loading {
                        key,
                        admitted,
                        started_ms,
                    }
                    | State::Binding {
                        key,
                        admitted,
                        started_ms,
                    }
                    | State::Playing {
                        key,
                        admitted,
                        started_ms,
                    } => {
                        self.state = State::Playing {
                            key,
                            admitted,
                            started_ms,
                        };
                        if matches!(self.picture_ms, None) {
                            self.picture_ms = Some(now_ms);
                            let dwell_ms = now_ms.saturating_sub(started_ms);
                            fx.push(PreviewFx::FirstPictureLine(format!(
                                "preview= dwell_ms={dwell_ms} nop={} num={}",
                                self.nops, self.last_num
                            )));
                        }
                    }
                    other @ (State::Idle
                    | State::Fetching { .. }
                    | State::Abandoning { .. }
                    | State::Stopping { .. }) => {
                        self.state = other;
                    }
                }
            }
            PreviewInput::Eos => {
                match std::mem::replace(&mut self.state, State::Idle) {
                    State::Playing {
                        key,
                        admitted,
                        started_ms,
                    } => {
                        self.state = State::Stopping {
                            key,
                            admitted,
                            started_ms,
                        };
                    }
                    other @ (State::Idle
                    | State::Fetching { .. }
                    | State::Loading { .. }
                    | State::Abandoning { .. }
                    | State::Binding { .. }
                    | State::Stopping { .. }) => {
                        self.state = other;
                    }
                }
            }
            PreviewInput::Stopped => {
                self.state = State::Idle;
            }
            PreviewInput::Halted { still_live } => {
                if still_live {
                    let (key, admitted, started_ms) =
                        match std::mem::replace(&mut self.state, State::Idle) {
                            State::Idle => (None, false, 0),
                            State::Fetching { key, started_ms } => (Some(key), false, started_ms),
                            State::Loading {
                                key,
                                admitted,
                                started_ms,
                            }
                            | State::Abandoning {
                                key,
                                admitted,
                                started_ms,
                            }
                            | State::Binding {
                                key,
                                admitted,
                                started_ms,
                            }
                            | State::Playing {
                                key,
                                admitted,
                                started_ms,
                            }
                            | State::Stopping {
                                key,
                                admitted,
                                started_ms,
                            } => (key, admitted, started_ms),
                        };
                    self.state = State::Abandoning {
                        key,
                        admitted,
                        started_ms,
                    };
                } else {
                    self.state = State::Idle;
                }
            }
            PreviewInput::HaltBeforeLanding => {
                match std::mem::replace(&mut self.state, State::Idle) {
                    State::Fetching { .. } => {
                        fx.push(PreviewFx::CancelResolve);
                    }
                    State::Idle
                    | State::Loading { .. }
                    | State::Abandoning { .. }
                    | State::Binding { .. }
                    | State::Playing { .. }
                    | State::Stopping { .. } => {}
                }
            }
        }
        let to = phase_of(&self.state);
        if !suppress_phase_fx && from != to {
            fx.push(PreviewFx::PhaseChanged {
                from,
                to,
                rk: rk_before,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid() -> ServerId {
        ServerId::from_raw(3)
    }

    #[test]
    fn halt_before_landing_cancels_resolve_only_when_fetching() {
        let mut m = PreviewMachine::new();
        assert!(m.step(PreviewInput::HaltBeforeLanding).is_empty());

        let fx = m.step(PreviewInput::Start {
            sid: sid(),
            rk: "rk".into(),
            now_ms: 10,
            enabled: true,
        });
        assert!(matches!(
            fx.as_slice(),
            [PreviewFx::StartResult {
                start: Start::Accepted,
                phase: Phase::Fetching
            }]
        ));
        assert!(m.expects_landing());

        let fx_halt = m.step(PreviewInput::HaltBeforeLanding);
        assert_eq!(m.phase(), Phase::Idle);
        assert!(!m.expects_landing());
        assert_eq!(
            fx_halt,
            vec![
                PreviewFx::CancelResolve,
                PreviewFx::PhaseChanged {
                    from: Phase::Fetching,
                    to: Phase::Idle,
                    rk: "rk".into(),
                }
            ]
        );
    }
}

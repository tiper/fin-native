#![deny(clippy::wildcard_enum_match_arm)]

use super::{HostError, ResolveError};
use crate::json::Json;
use crate::matching::{self, Candidate, Outcome, ProbeRun, Progress, Walk};

#[derive(Debug, Clone, PartialEq)]
enum Search {
    Idle,
    Resolving { search: u64, walk: bool, media: Json },
    Walking { walk: Walk, ranked: Vec<Candidate>, probe: u64, started_ms: i64 },
}

#[derive(Debug, Clone, PartialEq)]
enum Choosing {
    Idle,
    Probing { probe: u64, call: u64, candidate: Candidate },
}

#[derive(Debug, Clone, PartialEq)]
pub enum MatchingEvent {
    Start { search: u64, media: Json, walk: bool },
    Resolved { now_ms: i64, search: u64, answer: Result<Vec<Candidate>, HostError>, next: u64 },
    ResolveTimedOut { now_ms: i64, search: u64, next: u64 },
    Probed { now_ms: i64, probe: u64, duration_ms: Option<i64>, next: u64 },
    ProbeTimedOut { now_ms: i64, probe: u64, next: u64 },
    Choose { call: u64, candidate: Candidate, probe: u64 },
    Cancel,
    Clear,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MatchingEffect {
    Resolve { search: u64, media: Json },
    CancelResolve { search: u64 },
    ArmResolve { search: u64 },
    DisarmResolve { search: u64 },
    Probe { probe: u64, candidate: String },
    CancelProbe { probe: u64 },
    ArmProbe { probe: u64, delay_ms: i64 },
    DisarmProbe { probe: u64 },
    ResolveFailed { error: ResolveError },
    Walked { outcome: Outcome, ranked: Vec<Candidate> },
    Chosen { call: u64, candidate: Candidate, duration_ms: i64 },
    Refused { call: u64 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Matching {
    search: Search,
    choosing: Choosing,
    candidates: Vec<(Candidate, Option<i64>)>,
}

fn published(ranked: &[Candidate], walk: &Walk) -> Vec<(Candidate, Option<i64>)> {
    ranked.iter().cloned().zip(walk.deltas().iter().copied()).collect()
}

fn walk_on(walk: Walk, ranked: Vec<Candidate>, now_ms: i64, next: u64, effects: &mut Vec<MatchingEffect>) -> Search {
    match walk.progress() {
        Progress::Probing { index, deadline_ms } => {
            effects.push(MatchingEffect::Probe { probe: next, candidate: ranked.get(index).map(|candidate| candidate.id.clone()).unwrap_or_default() });
            effects.push(MatchingEffect::ArmProbe { probe: next, delay_ms: deadline_ms.max(0) + 1 });
            Search::Walking { walk, ranked, probe: next, started_ms: now_ms }
        }
        Progress::Done(outcome) => {
            effects.push(MatchingEffect::Walked { outcome, ranked });
            Search::Idle
        }
    }
}

fn resolved(media: &Json, answer: Vec<Candidate>, walk: bool, now_ms: i64, next: u64, effects: &mut Vec<MatchingEffect>) -> (Search, Vec<(Candidate, Option<i64>)>) {
    let ranked = matching::rank(media, answer);
    let started = Walk::new(media, &ranked);
    let candidates = published(&ranked, &started);
    let search = if walk { walk_on(started, ranked, now_ms, next, effects) } else { Search::Idle };
    (search, candidates)
}

impl Matching {
    pub fn new() -> Matching {
        Matching { search: Search::Idle, choosing: Choosing::Idle, candidates: Vec::new() }
    }

    pub fn step(&mut self, event: MatchingEvent, effects: &mut Vec<MatchingEffect>) {
        self.transition(event, effects);
    }

    pub fn candidates(&self) -> &[(Candidate, Option<i64>)] {
        &self.candidates
    }

    fn transition(&mut self, event: MatchingEvent, effects: &mut Vec<MatchingEffect>) {
        match event {
            MatchingEvent::Start { search, media, walk } => {
                effects.push(MatchingEffect::ArmResolve { search });
                effects.push(MatchingEffect::Resolve { search, media: media.clone() });
                self.search = Search::Resolving { search, walk, media };
            }
            MatchingEvent::Resolved { now_ms, search, answer, next } => match std::mem::replace(&mut self.search, Search::Idle) {
                Search::Resolving { search: running, walk, media } if running == search => {
                    effects.push(MatchingEffect::DisarmResolve { search });
                    let answer = answer.unwrap_or_else(|error| {
                        effects.push(MatchingEffect::ResolveFailed { error: ResolveError::Threw(error) });
                        Vec::new()
                    });
                    let (next_search, candidates) = resolved(&media, answer, walk, now_ms, next, effects);
                    self.candidates = candidates;
                    self.search = next_search;
                }
                other @ (Search::Idle | Search::Resolving { .. } | Search::Walking { .. }) => self.search = other,
            },
            MatchingEvent::ResolveTimedOut { now_ms, search, next } => match std::mem::replace(&mut self.search, Search::Idle) {
                Search::Resolving { search: running, walk, media } if running == search => {
                    effects.push(MatchingEffect::CancelResolve { search });
                    effects.push(MatchingEffect::ResolveFailed { error: ResolveError::TimedOut });
                    let (next_search, candidates) = resolved(&media, Vec::new(), walk, now_ms, next, effects);
                    self.candidates = candidates;
                    self.search = next_search;
                }
                other @ (Search::Idle | Search::Resolving { .. } | Search::Walking { .. }) => self.search = other,
            },
            MatchingEvent::Probed { now_ms, probe, duration_ms, next } => match std::mem::replace(&mut self.search, Search::Idle) {
                Search::Walking { walk, ranked, probe: running, started_ms } if running == probe => {
                    effects.push(MatchingEffect::DisarmProbe { probe });
                    let walk = walk.answered(ProbeRun { duration_ms, took_ms: now_ms - started_ms });
                    self.candidates = published(&ranked, &walk);
                    self.search = walk_on(walk, ranked, now_ms, next, effects);
                }
                other @ (Search::Idle | Search::Resolving { .. } | Search::Walking { .. }) => {
                    self.search = other;
                    match std::mem::replace(&mut self.choosing, Choosing::Idle) {
                        Choosing::Probing { probe: running, call, candidate } if running == probe => match matching::counting(duration_ms) {
                            Some(duration_ms) => effects.push(MatchingEffect::Chosen { call, candidate, duration_ms }),
                            None => effects.push(MatchingEffect::Refused { call }),
                        },
                        other @ (Choosing::Idle | Choosing::Probing { .. }) => self.choosing = other,
                    }
                }
            },
            MatchingEvent::ProbeTimedOut { now_ms, probe, next } => match std::mem::replace(&mut self.search, Search::Idle) {
                Search::Walking { walk, ranked, probe: running, started_ms } if running == probe => {
                    effects.push(MatchingEffect::CancelProbe { probe });
                    let walk = walk.answered(ProbeRun { duration_ms: None, took_ms: now_ms - started_ms });
                    self.candidates = published(&ranked, &walk);
                    self.search = walk_on(walk, ranked, now_ms, next, effects);
                }
                other @ (Search::Idle | Search::Resolving { .. } | Search::Walking { .. }) => self.search = other,
            },
            MatchingEvent::Choose { call, candidate, probe } => {
                if let Choosing::Probing { probe: earlier, call: waiting, .. } = std::mem::replace(&mut self.choosing, Choosing::Idle) {
                    effects.push(MatchingEffect::CancelProbe { probe: earlier });
                    effects.push(MatchingEffect::Refused { call: waiting });
                }
                match (matching::counting(candidate.duration_ms), candidate.probe) {
                    (Some(duration_ms), _) => effects.push(MatchingEffect::Chosen { call, candidate, duration_ms }),
                    (None, true) => {
                        effects.push(MatchingEffect::Probe { probe, candidate: candidate.id.clone() });
                        self.choosing = Choosing::Probing { probe, call, candidate };
                    }
                    (None, false) => effects.push(MatchingEffect::Refused { call }),
                }
            }
            MatchingEvent::Cancel => {
                match std::mem::replace(&mut self.search, Search::Idle) {
                    Search::Resolving { search, .. } => {
                        effects.push(MatchingEffect::DisarmResolve { search });
                        effects.push(MatchingEffect::CancelResolve { search });
                    }
                    Search::Walking { probe, .. } => {
                        effects.push(MatchingEffect::DisarmProbe { probe });
                        effects.push(MatchingEffect::CancelProbe { probe });
                    }
                    Search::Idle => {}
                }
                if let Choosing::Probing { probe, call, .. } = std::mem::replace(&mut self.choosing, Choosing::Idle) {
                    effects.push(MatchingEffect::CancelProbe { probe });
                    effects.push(MatchingEffect::Refused { call });
                }
            }
            MatchingEvent::Clear => self.candidates = Vec::new(),
        }
    }
}

impl Default for Matching {
    fn default() -> Matching {
        Matching::new()
    }
}

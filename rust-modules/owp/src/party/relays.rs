#![deny(clippy::wildcard_enum_match_arm)]

use super::deadlines::{Deadlines, Ids, Timer};
use super::{PartyError, FETCH_TIMEOUT_MS, REFRESH_AFTER_MS};
use crate::code;
use crate::json;
use crate::relays::{self as list, Relay};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelaySource {
    Public,
    At(Relay),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Public { list: Vec<Relay>, refreshed_ms: Option<i64> },
    At { list: Vec<Relay> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fetch {
    Forced { call: u64 },
    Background,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelaysInput {
    Refresh { now_ms: i64, call: u64 },
    RefreshIfDue { now_ms: i64 },
    Got { now_ms: i64, get: u64, body: Option<String> },
    Wake { now_ms: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelaysEffect {
    Get { get: u64, url: String },
    AbortGet { get: u64 },
    Done { call: u64, valid: bool },
}

#[derive(Debug)]
pub struct Relays {
    source: Source,
    now_ms: i64,
    fetches: BTreeMap<u64, Fetch>,
    deadlines: Deadlines,
    ids: Ids,
}

pub fn relay_at(base_url: &str) -> Result<Relay, PartyError> {
    let base = base_url.trim_end_matches('/');
    let (secure, rest) = match (base.strip_prefix("https://"), base.strip_prefix("http://")) {
        (Some(rest), _) => (true, rest),
        (None, Some(rest)) => (false, rest),
        (None, None) => return Err(PartyError::new("invalid_message", "not an http(s) base URL")),
    };
    if rest.is_empty() || rest.starts_with(['/', '?', '#']) {
        return Err(PartyError::new("invalid_message", "not an http(s) base URL"));
    }
    let url = format!("{}{rest}/v1/ws", if secure { "wss://" } else { "ws://" });
    if !list::valid_url(&url, !secure) {
        return Err(PartyError::new("invalid_message", "not a relay base URL"));
    }
    Ok(Relay { id: "custom".to_owned(), name: base.to_owned(), url, prefixes: code::CODE_ALPHABET.to_owned() })
}

impl Relays {
    pub fn new(source: RelaySource) -> Relays {
        let source = match source {
            RelaySource::Public => Source::Public { list: list::embedded_public_list().unwrap_or_default(), refreshed_ms: None },
            RelaySource::At(relay) => Source::At { list: vec![relay] },
        };
        Relays { source, now_ms: i64::MIN, fetches: BTreeMap::new(), deadlines: Deadlines::default(), ids: Ids::default() }
    }

    pub fn public() -> Relays {
        Relays::new(RelaySource::Public)
    }

    pub fn at(base_url: &str) -> Result<Relays, PartyError> {
        relay_at(base_url).map(|relay| Relays::new(RelaySource::At(relay)))
    }

    pub fn list(&self) -> &[Relay] {
        match &self.source {
            Source::Public { list, .. } | Source::At { list } => list,
        }
    }

    pub fn relay_for(&self, code: &str) -> Option<&Relay> {
        code::relay_for(code, self.list())
    }

    pub fn next_wake_ms(&self) -> Option<i64> {
        self.deadlines.next_ms()
    }

    pub fn next_wake_order(&self) -> Option<(i64, u64)> {
        self.deadlines.next_key()
    }

    pub fn step(&mut self, input: RelaysInput, effects: &mut Vec<RelaysEffect>) {
        self.transition(input, effects);
    }

    fn transition(&mut self, input: RelaysInput, effects: &mut Vec<RelaysEffect>) {
        let at_ms = match &input {
            RelaysInput::Refresh { now_ms, .. } | RelaysInput::RefreshIfDue { now_ms } | RelaysInput::Got { now_ms, .. } | RelaysInput::Wake { now_ms } => *now_ms,
        };
        self.now_ms = self.now_ms.max(at_ms);
        let now = self.now_ms;
        let mut start = None;
        match input {
            RelaysInput::Refresh { call, .. } => match self.source {
                Source::Public { .. } => start = Some(Fetch::Forced { call }),
                Source::At { .. } => effects.push(RelaysEffect::Done { call, valid: true }),
            },
            RelaysInput::RefreshIfDue { .. } => {
                let due = match &self.source {
                    Source::Public { refreshed_ms, .. } => refreshed_ms.is_none_or(|last| now.saturating_sub(last) >= REFRESH_AFTER_MS),
                    Source::At { .. } => false,
                };
                let running = self.fetches.values().any(|fetch| *fetch == Fetch::Background);
                if due && !running {
                    start = Some(Fetch::Background);
                }
            }
            RelaysInput::Got { get, body, .. } => {
                if let Some(fetch) = self.fetches.remove(&get) {
                    self.deadlines.cancel(Timer::Fetch { get });
                    let fresh = body.as_deref().and_then(|body| json::read(body).ok()).and_then(|read| list::validate(&read.value));
                    let valid = fresh.is_some();
                    if let (Some(fresh), Source::Public { .. }) = (fresh, &self.source) {
                        self.source = Source::Public { list: fresh, refreshed_ms: Some(now) };
                    }
                    if let Fetch::Forced { call } = fetch {
                        effects.push(RelaysEffect::Done { call, valid });
                    }
                }
            }
            RelaysInput::Wake { .. } => {
                if let Some((_, Timer::Fetch { get })) = self.deadlines.take_due(now) {
                    effects.push(RelaysEffect::AbortGet { get });
                    if let Some(Fetch::Forced { call }) = self.fetches.remove(&get) {
                        effects.push(RelaysEffect::Done { call, valid: false });
                    }
                }
            }
        }
        if let Some(fetch) = start {
            let get = self.ids.mint();
            self.fetches.insert(get, fetch);
            self.deadlines.set(now, FETCH_TIMEOUT_MS, Timer::Fetch { get });
            effects.push(RelaysEffect::Get { get, url: list::PUBLIC_LIST_URL.to_owned() });
        }
    }
}

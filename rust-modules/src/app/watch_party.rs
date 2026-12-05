use super::adapters::watch_party::{Arrival, WatchPartyAdapter};
#[cfg(any(test, feature = "devtriggers"))]
use plx_owp::party::{PartyError, PartyState};
use plx_owp::party::{
    HostError, Moment, Outcome, Party, PartyEffect, PartyEvent, PartyInput, Relays, RelaysEffect, RelaysInput, Request,
};
use std::collections::{BTreeMap, VecDeque};

pub(crate) const EXIT_WAIT_MS: u32 = 1000;

#[derive(Default)]
pub(crate) struct Monotonic {
    last: Option<u32>,
    ms: i64,
}

impl Monotonic {
    pub(crate) fn at(&mut self, tick: u32) -> i64 {
        match self.last {
            None => {
                self.ms = i64::from(tick);
                self.last = Some(tick);
            }
            Some(last) => {
                let step = tick.wrapping_sub(last);
                if step < 1 << 31 {
                    self.ms += i64::from(step);
                    self.last = Some(tick);
                }
            }
        }
        self.ms
    }
}

#[cfg(any(test, feature = "devtriggers"))]
pub(crate) fn client() -> String {
    format!("{}/{}", plx_plex::plex::identity::PRODUCT, plx_plex::plex::identity::version())
}

pub(crate) struct WatchParty {
    adapter: WatchPartyAdapter,
    relays: Option<Relays>,
    party: Option<Party>,
    generation: u64,
    clock: Monotonic,
    now_ms: i64,
    calls: u64,
    refreshes: BTreeMap<u64, u64>,
    outcomes: Vec<(u64, Outcome)>,
    events: Vec<PartyEvent>,
    unanswerable: usize,
}

impl WatchParty {
    pub(crate) fn new(adapter: WatchPartyAdapter) -> Self {
        Self {
            adapter,
            relays: None,
            party: None,
            generation: 0,
            clock: Monotonic::default(),
            now_ms: 0,
            calls: 0,
            refreshes: BTreeMap::new(),
            outcomes: Vec::new(),
            events: Vec::new(),
            unanswerable: 0,
        }
    }

    pub(crate) fn live() -> Self {
        Self::new(WatchPartyAdapter::live())
    }

    pub(crate) fn started(&self) -> bool {
        self.party.is_some()
    }

    #[cfg(any(test, feature = "devtriggers"))]
    pub(crate) fn start(&mut self, name: &str, base: Option<&str>) -> Result<(), PartyError> {
        if !self.settled() {
            return Err(PartyError::new("already_in_room", "the current party has not closed every connection and deadline"));
        }
        let relays = match base {
            Some(base) => Relays::at(base)?,
            None => Relays::public(),
        };
        let party = Party::checked(name, &client(), false)?;
        self.relays = Some(relays);
        self.party = Some(party);
        self.generation += 1;
        self.refreshes.clear();
        Ok(())
    }

    #[cfg(any(test, feature = "devtriggers"))]
    pub(crate) fn from_trigger(&mut self, tick: u32, name: &str, base: &str, request: Request) -> Result<Option<u64>, PartyError> {
        if request != Request::Leave {
            self.start(name, Some(base))?;
        }
        Ok(self.call(tick, request))
    }

    #[cfg(any(test, feature = "devtriggers"))]
    pub(crate) fn state(&self) -> Option<&PartyState> {
        self.party.as_ref().map(Party::state)
    }

    #[cfg(any(test, feature = "devtriggers"))]
    pub(crate) fn take_outcomes(&mut self) -> Vec<(u64, Outcome)> {
        std::mem::take(&mut self.outcomes)
    }

    #[cfg(any(test, feature = "devtriggers"))]
    pub(crate) fn take_events(&mut self) -> Vec<PartyEvent> {
        std::mem::take(&mut self.events)
    }

    #[cfg(test)]
    pub(crate) fn unanswerable(&self) -> usize {
        self.unanswerable
    }

    #[cfg(test)]
    pub(crate) fn next_wake_ms(&self) -> Option<i64> {
        let party = self.party.as_ref().and_then(Party::next_wake_ms);
        let relays = self.relays.as_ref().and_then(Relays::next_wake_ms);
        party.into_iter().chain(relays).min()
    }

    #[cfg(test)]
    pub(crate) fn adapter_mut(&mut self) -> &mut WatchPartyAdapter {
        &mut self.adapter
    }

    pub(crate) fn connections_closed(&self) -> bool {
        self.adapter.idle()
    }

    #[cfg(any(test, feature = "devtriggers"))]
    fn settled(&self) -> bool {
        self.adapter.idle() && self.party.as_ref().is_none_or(|party| party.next_wake_ms().is_none())
    }

    pub(crate) fn call(&mut self, tick: u32, request: Request) -> Option<u64> {
        self.party.as_ref()?;
        self.now_ms = self.clock.at(tick);
        self.calls += 1;
        let call = self.calls;
        self.run(PartyInput::Call { at: self.moment(), call, request });
        Some(call)
    }

    pub(crate) fn leave_for_exit(&mut self, now: impl Fn() -> u32, pause: impl Fn()) {
        if !self.started() {
            return;
        }
        let began = now();
        self.call(began, Request::Close);
        loop {
            let tick = now();
            self.pump(tick);
            if self.connections_closed() {
                return;
            }
            if tick.wrapping_sub(began) >= EXIT_WAIT_MS {
                plx_base::eventlog::log("watchparty: a relay connection was still open at exit; abandoned");
                self.adapter.abandon();
                return;
            }
            pause();
        }
    }

    pub(crate) fn pump(&mut self, tick: u32) {
        if self.party.is_none() {
            return;
        }
        self.now_ms = self.clock.at(tick);
        while let Some(arrival) = self.adapter.poll() {
            match arrival {
                Arrival::Net { key: (generation, conn), event } => {
                    if generation == self.generation {
                        self.run(PartyInput::Net { at: self.moment(), conn, event });
                    }
                }
                Arrival::Got { key: (generation, get), body } => {
                    if generation == self.generation {
                        let mut inputs = VecDeque::new();
                        self.relays_step(RelaysInput::Got { now_ms: self.now_ms, get, body }, &mut inputs);
                        self.run_all(inputs);
                    }
                }
            }
        }
        loop {
            let party_due = self.party.as_ref().and_then(Party::next_wake_ms).is_some_and(|at| at <= self.now_ms);
            let relays_due = self.relays.as_ref().and_then(Relays::next_wake_ms).is_some_and(|at| at <= self.now_ms);
            if party_due {
                self.run(PartyInput::Wake { at: self.moment() });
            } else if relays_due {
                let mut inputs = VecDeque::new();
                self.relays_step(RelaysInput::Wake { now_ms: self.now_ms }, &mut inputs);
                self.run_all(inputs);
            } else {
                break;
            }
        }
    }

    fn moment(&self) -> Moment {
        Moment { now_ms: self.now_ms, player: None }
    }

    fn run(&mut self, input: PartyInput) {
        self.run_all(VecDeque::from([input]));
    }

    fn run_all(&mut self, mut inputs: VecDeque<PartyInput>) {
        while let Some(input) = inputs.pop_front() {
            let (Some(party), Some(relays)) = (self.party.as_mut(), self.relays.as_ref()) else { return };
            let mut effects = Vec::new();
            party.step(relays, input, &mut effects);
            for effect in effects {
                self.effect(effect, &mut inputs);
            }
        }
    }

    fn effect(&mut self, effect: PartyEffect, inputs: &mut VecDeque<PartyInput>) {
        let at = self.moment();
        let generation = self.generation;
        match effect {
            PartyEffect::Open { conn, url } => self.adapter.open((generation, conn), url),
            PartyEffect::Send { conn, text } => self.adapter.send((generation, conn), text),
            PartyEffect::Close { conn, code } => self.adapter.close((generation, conn), code),
            PartyEffect::Refresh { refresh } => {
                self.calls += 1;
                let call = self.calls;
                self.refreshes.insert(call, refresh);
                self.relays_step(RelaysInput::Refresh { now_ms: self.now_ms, call }, inputs);
            }
            PartyEffect::RefreshIfDue => self.relays_step(RelaysInput::RefreshIfDue { now_ms: self.now_ms }, inputs),
            PartyEffect::Command { cmd, .. } => {
                self.unanswerable += 1;
                inputs.push_back(PartyInput::CommandDone { at, cmd, result: Err(HostError::new("no player is attached")) });
            }
            PartyEffect::Resolve { search, .. } => {
                self.unanswerable += 1;
                inputs.push_back(PartyInput::Resolved { at, search, answer: Err(HostError::new("no resolver")) });
            }
            PartyEffect::Probe { probe, .. } => {
                self.unanswerable += 1;
                inputs.push_back(PartyInput::Probed { at, probe, duration_ms: None });
            }
            PartyEffect::CancelResolve { .. } | PartyEffect::CancelProbe { .. } => {}
            PartyEffect::Done { call, outcome } => self.outcomes.push((call, outcome)),
            PartyEffect::Event(event) => self.events.push(event),
            PartyEffect::Draw => inputs.push_back(PartyInput::Drawn { at, u: self.adapter.draw() }),
        }
    }

    fn relays_step(&mut self, input: RelaysInput, inputs: &mut VecDeque<PartyInput>) {
        let Some(relays) = self.relays.as_mut() else { return };
        let mut effects = Vec::new();
        relays.step(input, &mut effects);
        for effect in effects {
            match effect {
                RelaysEffect::Get { get, url } => self.adapter.get((self.generation, get), url),
                RelaysEffect::AbortGet { .. } => {}
                RelaysEffect::Done { call, .. } => {
                    if let Some(refresh) = self.refreshes.remove(&call) {
                        inputs.push_back(PartyInput::Refreshed { at: self.moment(), refresh });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "watch_party_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "watch_party_scenarios_tests.rs"]
mod scenarios;

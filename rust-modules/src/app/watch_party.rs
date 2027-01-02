use super::adapters::watch_party::{Arrival, WatchPartyAdapter};
use super::watch_party_follow::{FollowEffect, FollowEvent, RoomFollow};
use super::watch_party_media as copies;
use super::watch_party_player::{NoPlayer, PlayerPort, PlayingFile};
use super::watch_party_seek::{SeekEffect, SeekEvent, SeekLanding};
use super::watch_party_tracker::{CommandTracker, TrackerEffect, TrackerEvent, COMMAND_LIMIT_MS};
use plx_appkit::watch_party::Asked;
use plx_owp::party::{
    HostError, Moment, Outcome, Party, PartyEffect, PartyError, PartyEvent, PartyInput, PartyState, PlayerAction, Reads,
    Relays, RelaysEffect, RelaysInput, Request,
};
use plx_owp::reconcile::{END_MARGIN_MS, SEEK_LEAD_MS};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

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

pub(crate) fn client() -> String {
    format!("{}/{}", plx_plex::plex::identity::PRODUCT, plx_plex::plex::identity::version())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Press {
    Play,
    Pause,
    Seek { position_ns: i64 },
    Rate { permille: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seat {
    Alone,
    Host,
    Guest { can_control: bool },
}

fn request_of(press: Press) -> Request {
    match press {
        Press::Play => Request::Play,
        Press::Pause => Request::Pause,
        Press::Seek { position_ns } => Request::Seek { position_ms: position_ns.max(0) / 1_000_000 },
        Press::Rate { permille } => Request::SetRate { rate: f64::from(permille) / 1000.0 },
    }
}

fn ahead_ms(position_ms: i64, landing_ms: i64, rate: f64, duration_ms: Option<i64>) -> i64 {
    let lead_ms = ((landing_ms as f64 * rate).round() as i64 - SEEK_LEAD_MS).max(0);
    let ahead_ms = position_ms.saturating_add(lead_ms);
    let end_ms = duration_ms.filter(|ms| *ms > 0).map(|ms| (ms - END_MARGIN_MS).max(position_ms));
    end_ms.map_or(ahead_ms, |end_ms| ahead_ms.min(end_ms))
}

struct Attached {
    player: u64,
    file: PlayingFile,
    reference: String,
}

struct Hosting {
    file: PlayingFile,
    reference: String,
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
    cancelled_searches: BTreeSet<u64>,
    cancelled_probes: BTreeSet<u64>,
    version_parts: BTreeMap<String, Vec<i64>>,
    tracker: CommandTracker,
    commands: Vec<(u64, u64, PlayerAction)>,
    attached: Option<Attached>,
    players: u64,
    reads: Option<Reads>,
    hosting: Option<Hosting>,
    describing: Option<PlayingFile>,
    unshared: Option<PlayingFile>,
    last_seat: Seat,
    describes: u64,
    position_ms: Option<i64>,
    suspended: bool,
    rejoin: bool,
    away_in_room: bool,
    gone: bool,
    landing_ms: i64,
    seek: SeekLanding,
    room_rate_set: Option<f64>,
    rate_landing_ms: Option<i64>,
    rate_reload_started: Option<i64>,
    pressed: VecDeque<(u64, i64)>,
    room_rate_refused: Option<f64>,
    feed: super::watch_party_feed::PartyFeed,
    pub(crate) group: Option<super::finnative::syncplay::SyncPlay>,
    follow: RoomFollow,
    following: Vec<FollowEffect>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Launch {
    pub(crate) machine: String,
    pub(crate) rating_key: String,
    pub(crate) version: i64,
    pub(crate) resume_ns: Option<i64>,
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
            cancelled_searches: BTreeSet::new(),
            cancelled_probes: BTreeSet::new(),
            version_parts: BTreeMap::new(),
            tracker: CommandTracker::new(),
            commands: Vec::new(),
            attached: None,
            players: 0,
            reads: None,
            hosting: None,
            describing: None,
            unshared: None,
            last_seat: Seat::Alone,
            describes: 0,
            position_ms: None,
            suspended: false,
            rejoin: false,
            away_in_room: false,
            gone: false,
            landing_ms: 0,
            seek: SeekLanding::new(),
            room_rate_set: None,
            rate_landing_ms: None,
            rate_reload_started: None,
            pressed: VecDeque::new(),
            room_rate_refused: None,
            feed: super::watch_party_feed::PartyFeed::default(),
            group: super::finnative::syncplay::SyncPlay::when_offered(),
            follow: RoomFollow::new(),
            following: Vec::new(),
        }
    }

    pub(crate) fn live() -> Self {
        Self::new(WatchPartyAdapter::live())
    }

    pub(crate) fn started(&self) -> bool {
        self.party.is_some()
    }

    pub(crate) fn start(&mut self, name: &str, base: Option<&str>) -> Result<(), PartyError> {
        if !self.settled() {
            return Err(PartyError::new("already_in_room", "the current party has not closed every connection and deadline"));
        }
        let relays = match base {
            Some(base) => Relays::at(base)?,
            None => Relays::public(),
        };
        let party = Party::checked(name, &client(), true)?;
        self.relays = Some(relays);
        self.party = Some(party);
        self.generation += 1;
        self.refreshes.clear();
        self.cancelled_searches.clear();
        self.cancelled_probes.clear();
        self.tracker = CommandTracker::new();
        self.commands.clear();
        self.attached = None;
        self.reads = None;
        self.hosting = None;
        self.describing = None;
        self.unshared = None;
        self.last_seat = Seat::Alone;
        self.rejoin = false;
        self.landing_ms = 0;
        self.seek = SeekLanding::new();
        self.room_rate_set = None;
        self.rate_landing_ms = None;
        self.rate_reload_started = None;
        self.pressed.clear();
        self.follow = RoomFollow::new();
        self.following.clear();
        Ok(())
    }

    #[cfg(any(test, feature = "devtriggers"))]
    pub(crate) fn from_trigger(&mut self, tick: u32, name: &str, base: &str, request: Request) -> Result<Option<u64>, PartyError> {
        if request != Request::Leave {
            self.start(name, Some(base))?;
        }
        Ok(self.call(tick, request))
    }

    pub(crate) fn state(&self) -> Option<&PartyState> {
        self.party.as_ref().map(Party::state)
    }

    pub(crate) fn take_outcomes(&mut self) -> Vec<(u64, Outcome)> {
        std::mem::take(&mut self.outcomes)
    }

    pub(crate) fn take_events(&mut self) -> Vec<PartyEvent> {
        std::mem::take(&mut self.events)
    }

    pub(crate) fn take_following(&mut self) -> Vec<FollowEffect> {
        std::mem::take(&mut self.following)
    }

    pub(crate) fn view(&mut self, tick: u32) -> plx_appkit::watch_party::PartyView {
        if let Some(group) = &mut self.group { return group.view(tick); }
        let now_ms = self.clock.at(tick);
        let playing = self.attached.as_ref().map(|attached| attached.reference.clone());
        let mut view = self
            .state()
            .map(|state| super::watch_party_view::view_of(state, now_ms, tick, playing.as_deref()))
            .unwrap_or_default();
        view.failure = self.feed.failure();
        view.line = self.feed.line().cloned();
        view.gone = self.gone;
        view.chosen_key = self
            .state()
            .and_then(|state| state.choice.as_ref().or(state.mismatch.as_ref().map(|(offered, _)| offered)))
            .and_then(|choice| copies::parse_reference(&choice.reference))
            .map(|(_, rating_key, _)| rating_key.to_owned());
        view
    }

    pub(crate) fn open(&mut self, tick: u32, name: &str, base: Option<&str>, asked: Asked, request: Request) {
        if let Err(error) = self.start(name, base) {
            return self.refuse(asked, &error.code);
        }
        self.ask(tick, asked, request);
    }

    pub(crate) fn ask(&mut self, tick: u32, asked: Asked, request: Request) {
        self.gone = false;
        match self.call(tick, request) {
            Some(call) => self.feed.ask(call, asked),
            None => self.refuse(asked, "no_room"),
        }
    }

    pub(crate) fn refuse(&mut self, asked: Asked, code: &str) {
        plx_base::eventlog::log(&super::watch_party_feed::refusal_line(asked, code));
        self.feed.refuse(asked, code);
    }

    pub(crate) fn forget_failure(&mut self) {
        self.feed.forget_failure();
    }

    pub(crate) fn drain_feed(&mut self) {
        let outcomes = self.take_outcomes();
        let events = self.take_events();
        let state = self.party.as_ref().map(Party::state);
        let ended = state.map(super::watch_party_view::phase_of).is_some_and(|phase| matches!(phase, plx_appkit::watch_party::Phase::Ended(_)));
        if self.away_in_room && (ended || (!self.suspended && self.attached.is_some())) {
            self.away_in_room = false;
            self.gone = ended;
        }
        self.feed.absorb_lines(&outcomes, &events, state, self.now_ms);
        self.feed.absorb(&outcomes);
        for line in super::watch_party_feed::lines(&outcomes, &events, self.state()) {
            plx_base::eventlog::log(&line);
        }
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

    pub(crate) fn seat(&self) -> Seat {
        if let Some(group) = &self.group { return group.seat(); }
        let Some(state) = self.party.as_ref().map(Party::state).filter(|state| state.room.is_some()) else {
            return Seat::Alone;
        };
        if state.is_host {
            Seat::Host
        } else {
            Seat::Guest { can_control: state.can_control }
        }
    }

    #[cfg(test)]
    pub(crate) fn guest_for_test(control: &str) -> WatchParty {
        let mut party = WatchParty::new(WatchPartyAdapter::fixture());
        party.start("Ann", Some("http://relay.test")).expect("Ann and this build's client pass the checks");
        party.call(1000, Request::Join { code: "K7MQ2X".to_owned(), create: false });
        let key = party.adapter.fixture_mut().opened.last().expect("a join opens a connection").0;
        party.adapter.fixture_mut().arrive(Arrival::Net { key, event: plx_owp::party::NetEvent::Opened });
        party.pump(1000);
        let joined = format!(
            r#"{{"type":"joined","code":"K7MQ2X","you":{{"peerId":"ann","token":"ann-ttttttttttttttttttttttttttttttttttttttt"}},"room":{{"rev":7,"code":"K7MQ2X","epoch":2,"phase":"paused","positionMs":60000,"atMs":1000000,"rate":1,"control":"{control}","locked":false,"waitingOn":[],"participants":[{{"peerId":"ben","name":"Ben","client":"Example/1.0","host":true,"connected":true,"player":"ready","match":{{"state":"matched","deltaMs":0}},"offsetMs":0}},{{"peerId":"ann","name":"Ann","client":"PlxNative/0.0.0-test","host":false,"connected":true,"player":"idle","match":null,"offsetMs":0}}]}},"media":{{"kind":"movie","title":"Sintel","year":2010,"durationMs":888000}},"serverTime":1000000}}"#
        );
        party.adapter.fixture_mut().arrive(Arrival::Net { key, event: plx_owp::party::NetEvent::Text(joined) });
        party.pump(1000);
        let pong = r#"{"type":"pong","id":1,"serverTime":1000000}"#.to_owned();
        party.adapter.fixture_mut().arrive(Arrival::Net { key, event: plx_owp::party::NetEvent::Text(pong) });
        party.pump(1000);
        party.attached = Some(Attached {
            player: 1,
            file: PlayingFile { machine: "m1".to_owned(), rating_key: "11".to_owned(), part_id: 1011 },
            reference: "m1:11:101".to_owned(),
        });
        party
    }

    #[cfg(all(test, feature = "sim", feature = "play-feed"))]
    pub(crate) fn guest_choosing_for_test(reference: &str) -> WatchParty {
        let mut party = WatchParty::guest_for_test("everyone");
        party.attached = None;
        let (search, _) = party.adapter.fixture_mut().resolves.last().expect("a room with media is resolved").clone();
        let candidate = plx_owp::matching::Candidate {
            id: reference.to_owned(),
            reference: reference.to_owned(),
            duration_ms: Some(888_000),
            ..plx_owp::matching::Candidate::default()
        };
        let resolution = copies::Resolution { answer: Ok(vec![candidate]), via: Some(copies::Via::Guid), unanswered: 0, parts: Vec::new() };
        party.adapter.fixture_mut().arrive(Arrival::Resolved { key: search, resolution });
        party.take_outcomes();
        party
    }

    #[cfg(all(test, feature = "sim", feature = "play-feed"))]
    pub(crate) fn clear_media_for_test(&mut self) {
        let key = self.adapter.fixture_mut().opened.last().expect("a joined room has a connection").0;
        let room = r#"{"type":"room","rev":9,"code":"K7MQ2X","epoch":3,"phase":"paused","positionMs":0,"atMs":1000000,"rate":1,"control":"everyone","locked":false,"waitingOn":[],"participants":[{"peerId":"ben","name":"Ben","client":"Example/1.0","host":true,"connected":true,"player":"idle","match":null,"offsetMs":0},{"peerId":"ann","name":"Ann","client":"PlxNative/0.0.0-test","host":false,"connected":true,"player":"idle","match":null,"offsetMs":0}],"media":null}"#;
        self.adapter.fixture_mut().arrive(Arrival::Net { key, event: plx_owp::party::NetEvent::Text(room.to_owned()) });
    }

    pub(crate) fn background(&mut self, tick: u32) {
        if let Some(group) = &mut self.group { return group.background(); }
        self.suspended = true;
        self.rejoin |= self.attached.is_some();
        self.away_in_room |= self.attached.is_some();
        self.detach(tick);
    }

    pub(crate) fn foreground(&mut self, tick: u32) -> Option<i64> {
        if let Some(group) = &mut self.group { return group.foreground(tick); }
        self.suspended = false;
        if !std::mem::take(&mut self.rejoin) {
            return None;
        }
        let now_ms = self.clock.at(tick);
        let state = self.party.as_ref()?.state();
        let local_ms = state.room_position_ms(now_ms)?.saturating_add(state.offset_ms).max(0);
        Some(local_ms.saturating_mul(1_000_000))
    }

    pub(crate) fn launch(&mut self, tick: u32) -> Option<Launch> {
        if let Some(group) = &mut self.group { return group.launch(tick); }
        let now_ms = self.clock.at(tick);
        let state = self.party.as_ref()?.state();
        let (machine, rating_key, version) = copies::parse_reference(&state.choice.as_ref()?.reference)?;
        let resume_ns = state
            .room_position_ms(now_ms)
            .map(|room_ms| room_ms.saturating_add(state.offset_ms).max(0).saturating_mul(1_000_000));
        Some(Launch { machine: machine.to_owned(), rating_key: rating_key.to_owned(), version, resume_ns })
    }

    pub(crate) fn leave(&mut self, tick: u32) {
        if let Some(group) = &mut self.group { return group.leave(tick); }
        if self.started() {
            self.call(tick, Request::Leave);
        }
    }

    pub(crate) fn route(&mut self, tick: u32, press: Press) -> bool {
        if let Some(group) = &mut self.group { return group.route(tick, press); }
        if !self.takes_presses() {
            return false;
        }
        let request = request_of(press);
        let seek = match &request {
            Request::Seek { position_ms } => Some(*position_ms),
            _ => None,
        };
        let call = self.call(tick, request);
        if let Some(call) = call {
            self.feed.ask(call, Asked::Press);
        }
        let refused = |call: u64| self.outcomes.iter().any(|(done, outcome)| *done == call && matches!(outcome, Outcome::Failed(_)));
        if let (Some(call), Some(position_ms)) = (call.filter(|call| !refused(*call)), seek) {
            self.pressed.push_back((call, position_ms));
        }
        true
    }

    pub(crate) fn takes_presses(&self) -> bool {
        if let Some(group) = &self.group { return group.takes_presses(); }
        self.attached.is_some() && self.seat() != Seat::Alone
    }

    #[cfg(test)]
    pub(crate) fn drop_connection_for_test(&mut self, now: u32) {
        let key = self.adapter.fixture_mut().opened.last().expect("a room has a connection").0;
        self.adapter.fixture_mut().draws.push_back(0.25);
        self.adapter.fixture_mut().arrive(Arrival::Net { key, event: plx_owp::party::NetEvent::Closed(Some(1006)) });
        self.pump(now);
    }

    #[cfg(test)]
    pub(crate) fn in_room_for_test() -> WatchParty {
        let mut party = WatchParty::guest_for_test("everyone");
        party.take_outcomes();
        party
    }

    #[cfg(all(test, feature = "sim", feature = "play-feed"))]
    pub(crate) fn detach_for_test(&mut self) {
        self.attached = None;
    }

    pub(crate) fn leave_for_exit(&mut self, now: impl Fn() -> u32, pause: impl Fn()) {
        if let Some(group) = &mut self.group { return group.leave_for_exit(now, pause); }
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
        self.pump_with(tick, &mut NoPlayer);
    }

    pub(crate) fn pump_with(&mut self, tick: u32, player: &mut impl PlayerPort) {
        if let Some(group) = &mut self.group { return group.pump(tick, player); }
        if self.party.is_none() {
            return;
        }
        self.now_ms = self.clock.at(tick);
        self.follow(tick, player);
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
                arrival @ (Arrival::Resolved { .. } | Arrival::Probed { .. } | Arrival::Described { .. }) => {
                    if let Some(input) = self.answered(arrival) {
                        self.run(input);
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
        self.execute(player);
        if !self.suspended {
            self.follow_room(self.seat(), player.file().as_ref());
        }
    }

    fn follow(&mut self, tick: u32, player: &mut impl PlayerPort) {
        let file = player.file();
        self.position_ms = file.as_ref().map(|_| player.observe().reads.position_ms);
        let seat = self.seat();
        if seat == Seat::Alone || file.as_ref() != self.unshared.as_ref() {
            self.unshared = None;
        }
        if seat == Seat::Alone {
            self.hosting = None;
            self.describing = None;
        }
        if matches!(self.last_seat, Seat::Guest { .. }) && seat == Seat::Host {
            self.promoted(file.as_ref());
        }
        self.last_seat = seat;
        if self.attached.as_ref().is_some_and(|attached| seat == Seat::Alone || file.as_ref() != Some(&attached.file)) {
            self.detach(tick);
        }
        if file.is_none() && !player.in_player() {
            self.describing = None;
            if self.hosting.take().is_some() {
                self.call(tick, Request::ClearMedia);
            }
        }
        if let Some(file) = file.as_ref().filter(|_| self.is_host()) {
            self.describe_if_new(file, player.observe().reads.duration_ms);
        }
        if self.attached.is_none() && !self.suspended {
            if let (Some(file), Some(reference)) = (file, self.wanted_reference()) {
                if self.plays(&file, &reference) {
                    self.players += 1;
                    let id = self.players;
                    self.attached = Some(Attached { player: id, file, reference: reference.clone() });
                    self.reads = Some(player.observe().reads);
                    self.room_rate_set = None;
                    self.call(tick, Request::AttachPlayer { player: id, reference, can_set_rate: false });
                }
            }
        }
        if self.attached.is_some() {
            let observed = player.observe();
            self.reads = Some(self.with_accuracy(observed.reads));
            self.measure(SeekEvent::Observed { shown_at_ms: self.shown_at_ms(), seeks_abandoned: player.seeks_abandoned() });
            self.track(TrackerEvent::Observed { now_ms: self.now_ms, progress: observed.progress });
            self.rate_reload_landed(observed.progress.settled);
            self.follow_room_rate(player);
        }
    }

    fn plays(&self, file: &PlayingFile, reference: &str) -> bool {
        file.is(reference) && self.version_parts.get(reference).is_none_or(|parts| parts.contains(&file.part_id))
    }

    fn follow_room(&mut self, seat: Seat, file: Option<&PlayingFile>) {
        let on = |reference: &str| file.is_some_and(|file| self.plays(file, reference));
        let state = self.party.as_ref().map(Party::state);
        let event = match state.and_then(|state| Some((state, state.room.as_ref()?))) {
            Some((state, room)) => {
                let choice = state.choice.as_ref().map(|choice| choice.reference.clone());
                FollowEvent::Room {
                    epoch: plx_owp::party::view::epoch(room),
                    media: state.media.is_some(),
                    on_choice: choice.as_deref().is_some_and(on),
                    on_chosen: self.follow.chosen().is_some_and(on),
                    choice,
                    guest: matches!(seat, Seat::Guest { .. }),
                    showing: file.is_some(),
                }
            }
            None => FollowEvent::Outside,
        };
        self.follow.step(event, &mut self.following);
    }

    fn follow_room_rate(&mut self, player: &mut impl PlayerPort) {
        let Some(rate) = self.room_rate() else { return };
        if self.room_rate_set == Some(rate) || self.tracker.running().is_some() || !player.can_set_rate() {
            return;
        }
        match player.run(PlayerAction::SetRate { rate }) {
            Ok(Some(_)) => {
                self.room_rate_set = Some(rate);
                self.rate_reload_started = Some(self.now_ms);
                self.join_the_room(player);
            }
            Ok(None) => self.room_rate_set = Some(rate),
            Err(_) => {
                self.room_rate_set = None;
                if self.room_rate_refused.replace(rate) != Some(rate) {
                    plx_base::eventlog::log("watchparty: this playback cannot play the room's speed");
                }
            }
        }
    }

    fn join_the_room(&mut self, player: &mut impl PlayerPort) {
        let Some(state) = self.party.as_ref().map(Party::state).filter(|_| self.room_moves()) else { return };
        let Some(room_ms) = state.room_position_ms(self.now_ms) else { return };
        let target_ms = room_ms.saturating_add(state.offset_ms).saturating_add(SEEK_LEAD_MS).max(0);
        let landing_ms = self.rate_landing_ms.unwrap_or(self.landing_ms);
        let duration_ms = self.reads.as_ref().and_then(|reads| reads.duration_ms);
        let rate = self.room_rate().unwrap_or(1.0);
        let seek = PlayerAction::Seek { position_ms: ahead_ms(target_ms, landing_ms, rate, duration_ms) };
        if player.run(seek).is_err() {
            plx_base::eventlog::log("watchparty: the speed reload could not move to the room position");
        }
    }

    fn rate_reload_landed(&mut self, settled: bool) {
        let Some(since_ms) = self.rate_reload_started.filter(|_| settled) else { return };
        self.rate_reload_started = None;
        let took_ms = self.now_ms - since_ms;
        if took_ms < COMMAND_LIMIT_MS {
            self.rate_landing_ms = Some(took_ms);
            plx_base::eventlog::log(&format!("watchparty: speed reload landed in {took_ms} ms"));
        }
    }

    fn room_rate(&self) -> Option<f64> {
        self.party.as_ref()?.state().room.as_ref()?.get("rate")?.as_number()
    }

    fn promoted(&mut self, file: Option<&PlayingFile>) {
        let Some(file) = file else { return };
        match self.attached.as_ref().filter(|attached| &attached.file == file) {
            Some(attached) => self.hosting = Some(Hosting { file: file.clone(), reference: attached.reference.clone() }),
            None => self.unshared = Some(file.clone()),
        }
    }

    fn detach(&mut self, tick: u32) {
        let Some(attached) = self.attached.take() else { return };
        self.reads = None;
        self.measure(SeekEvent::Detached);
        self.rate_reload_started = None;
        self.pressed.clear();
        self.track(TrackerEvent::Detached);
        self.call(tick, Request::DetachPlayer { player: Some(attached.player) });
    }

    fn wanted_reference(&self) -> Option<String> {
        if let Some(hosting) = &self.hosting {
            return Some(hosting.reference.clone());
        }
        self.party.as_ref()?.state().choice.as_ref().map(|choice| choice.reference.clone())
    }

    fn is_host(&self) -> bool {
        self.party.as_ref().is_some_and(|party| party.state().is_host && party.state().room.is_some())
    }

    fn describe_if_new(&mut self, file: &PlayingFile, duration_ms: Option<i64>) {
        let known = self.hosting.as_ref().is_some_and(|hosting| &hosting.file == file)
            || self.describing.as_ref() == Some(file)
            || self.unshared.as_ref() == Some(file);
        if known {
            return;
        }
        self.describes += 1;
        self.describing = Some(file.clone());
        self.adapter.describe((self.generation, self.describes), file.clone(), duration_ms);
    }

    fn track(&mut self, event: TrackerEvent) {
        let mut effects = Vec::new();
        self.tracker.step(event, &mut effects);
        for TrackerEffect::Done { cmd } in effects {
            self.measure(SeekEvent::Done { cmd, now_ms: self.now_ms, shown_at_ms: self.shown_at_ms() });
            self.run(PartyInput::CommandDone { at: self.moment(), cmd, result: Ok(()) });
        }
    }

    fn measure(&mut self, event: SeekEvent) {
        let mut effects = Vec::new();
        self.seek.step(event, &mut effects);
        for effect in effects {
            match effect {
                SeekEffect::Landed { cmd, took_ms } => {
                    self.landing_ms = took_ms;
                    plx_base::eventlog::log(&format!("watchparty: seek {cmd} landed in {took_ms} ms"));
                }
                SeekEffect::Missed { cmd, off_ms } => {
                    if let Some(reads) = self.reads.take() {
                        self.reads = Some(self.with_accuracy(reads));
                    }
                    plx_base::eventlog::log(&format!("watchparty: seek {cmd} off by {off_ms} ms"));
                }
            }
        }
    }

    fn shown_at_ms(&self) -> Option<i64> {
        self.reads.as_ref().filter(|reads| reads.first_frame_shown).map(|reads| reads.position_ms)
    }

    fn with_accuracy(&self, reads: Reads) -> Reads {
        Reads { seek_accuracy_ms: self.seek.accuracy_ms(), ..reads }
    }

    fn ahead_of_landing(&self, action: PlayerAction) -> PlayerAction {
        let PlayerAction::Seek { position_ms } = action else { return action };
        let duration_ms = self.reads.as_ref().and_then(|reads| reads.duration_ms);
        PlayerAction::Seek { position_ms: ahead_ms(position_ms, self.landing_ms, self.room_rate().unwrap_or(1.0), duration_ms) }
    }

    fn room_moves(&self) -> bool {
        let Some(state) = self.party.as_ref().map(Party::state) else { return false };
        state.room_running(self.now_ms)
            && state.room_position_ms(self.now_ms).is_some_and(|room_ms| room_ms.saturating_add(state.offset_ms) >= 0)
    }

    fn was_pressed(&mut self, action: PlayerAction) -> bool {
        let PlayerAction::Seek { position_ms } = action else { return false };
        let Some(index) = self.pressed.iter().position(|(_, pressed)| *pressed == position_ms) else { return false };
        self.pressed.remove(index);
        true
    }

    fn execute(&mut self, player: &mut impl PlayerPort) {
        while !self.commands.is_empty() {
            for (cmd, target, action) in std::mem::take(&mut self.commands) {
                let attached = self.attached.as_ref().is_some_and(|attached| attached.player == target);
                let led = !self.was_pressed(action) && self.room_moves();
                let action = if led { self.ahead_of_landing(action) } else { action };
                let seeks_abandoned = player.seeks_abandoned();
                let result = if attached {
                    player.run(action)
                } else {
                    self.unanswerable += 1;
                    Err(HostError::new("no player is attached"))
                };
                match result {
                    Ok(Some(expect)) => {
                        self.track(TrackerEvent::Started { cmd, expect, now_ms: self.now_ms });
                        if let PlayerAction::Seek { position_ms } = action {
                            self.measure(SeekEvent::Started { cmd, now_ms: self.now_ms, target_ms: position_ms, seeks_abandoned });
                        }
                    }
                    Ok(None) => self.run(PartyInput::CommandDone { at: self.moment(), cmd, result: Ok(()) }),
                    Err(error) => self.run(PartyInput::CommandDone { at: self.moment(), cmd, result: Err(error) }),
                }
            }
        }
    }

    fn answered(&mut self, arrival: Arrival) -> Option<PartyInput> {
        let at = self.moment();
        match arrival {
            Arrival::Resolved { key: (generation, search), resolution } => {
                if generation != self.generation || self.cancelled_searches.remove(&search) {
                    return None;
                }
                plx_base::eventlog::log(&copies::resolve_line(search, &resolution));
                self.version_parts = resolution.parts.into_iter().collect();
                Some(PartyInput::Resolved { at, search, answer: resolution.answer })
            }
            Arrival::Probed { key: (generation, probe), duration_ms } => {
                if generation != self.generation || self.cancelled_probes.remove(&probe) {
                    return None;
                }
                plx_base::eventlog::log(&copies::probe_line(probe, duration_ms));
                Some(PartyInput::Probed { at, probe, duration_ms })
            }
            Arrival::Described { key: (generation, describe), described } => {
                if generation != self.generation || describe != self.describes {
                    return None;
                }
                let file = self.describing.take()?;
                plx_base::eventlog::log(&copies::describe_line(describe, described.is_some()));
                let Some((media, reference)) = described else {
                    self.unshared = Some(file);
                    return None;
                };
                self.hosting = Some(Hosting { file, reference: reference.clone() });
                self.calls += 1;
                let request = Request::SetMedia { media, reference, position_ms: self.position_ms.unwrap_or(0).max(0) };
                Some(PartyInput::Call { at, call: self.calls, request })
            }
            Arrival::Net { .. } | Arrival::Got { .. } => None,
        }
    }

    fn moment(&self) -> Moment {
        Moment { now_ms: self.now_ms, player: self.reads.clone() }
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
            PartyEffect::Command { cmd, player, action } => self.commands.push((cmd, player, action)),
            PartyEffect::Resolve { search, media } => self.adapter.resolve((generation, search), media),
            PartyEffect::Probe { probe, candidate } => self.adapter.probe((generation, probe), candidate),
            PartyEffect::CancelResolve { search } => {
                self.cancelled_searches.insert(search);
            }
            PartyEffect::CancelProbe { probe } => {
                self.cancelled_probes.insert(probe);
            }
            PartyEffect::Done { call, outcome } => {
                if matches!(outcome, Outcome::Failed(_)) {
                    self.pressed.retain(|(pressed, _)| *pressed != call);
                }
                self.outcomes.push((call, outcome));
            }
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

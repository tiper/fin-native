//! **Watch Party on Jellyfin: SyncPlay.** FinNative's Watch Party runs on the server's own groups
//! instead of the Open Watch Party relays (`app/watch_party.rs` hands every call here while a
//! Jellyfin backend is installed). The page, the player's room panel and the press routing are
//! upstream's; this is the engine behind them.
//!
//! The server decides; this follows ([`plx_jellyfin::jellyfin::syncplay`] speaks its language):
//!
//! * **Rooms are groups.** *Create room* asks for a group named after the profile, *Join room*
//!   picks one from the server's list. Everyone in a group controls it, so there is no host, lock
//!   or "everyone controls", and everyone plays the same item from the same server, so there is no
//!   copy to look for.
//! * **What the group plays** comes as its play queue. A new entry opens on the television by
//!   itself, once, through the Watch row's own launch (`take_launch`); a title the person starts
//!   while in a group becomes the group's (`SetNewQueue`).
//! * **Presses are requests.** Play, pause and seek in the player go to the server
//!   ([`SyncPlay::route`]) and come back to every member as commands with a moment on the server's
//!   clock. The commands make the room's timeline; upstream's reconciler (`plx_owp::reconcile`)
//!   moves the player onto it, one command at a time (`watch_party_tracker`). The server's clock is
//!   read with `GetUtcTime` (`plx_owp::clock`).
//! * **Ready and buffering.** After a new entry, a seek, or a stall of the player's own, the
//!   group waits for every member: this one says `Ready` once its player sits where the timeline
//!   says. A member that is not watching says the group need not wait for it (`SetIgnoreWait`).

use super::super::watch_party::{Launch, Monotonic, Press, Seat};
use super::super::watch_party_player::{PlayerPort, PlayingFile};
use super::super::watch_party_tracker::{CommandTracker, TrackerEvent};
pub(crate) use super::syncplay_io::{Arrival, Described, Io};
use plx_appkit::watch_party::finnative::{Room, Rooms};
use plx_appkit::watch_party::{Asked, Failure, Here, LineKind, PartyView, Person, Phase, Refusal, RoomClock, RoomLine, WatchPartyReq};
use plx_jellyfin::jellyfin::syncplay::{Answer, Command, Entry, Heard, Order, Report, Request, Update};
use plx_owp::clock::{ClockEvent, ClockSync};
use plx_owp::party::PlayerAction;
use plx_owp::reconcile::{self, Action, StepInput};
use plx_owp::timeline::{Phase as Course, Timeline};
use std::collections::BTreeMap;

/// How long a create or join waits for the server to say this client is in the group.
pub(crate) const ANSWER_MS: i64 = 10_000;
/// The first clock reads, a second apart; then one every [`SYNC_EVERY_MS`].
const SYNC_BURST: u32 = 4;
const SYNC_BURST_MS: i64 = 1000;
const SYNC_EVERY_MS: i64 = 30_000;
/// A launch the player has not shown the item for in this long has failed.
pub(crate) const LAUNCH_MS: i64 = 30_000;
/// A stall of the player's own this long while the group plays makes the group wait.
pub(crate) const STALL_MS: i64 = 1000;
/// The longest an exit waits for the server to take the leave.
const EXIT_WAIT_MS: u32 = 1000;

struct Joined {
    id: String,
    name: String,
    people: Vec<String>,
}

/// What a request in flight was for.
enum Pending {
    Ask(Asked),
    Time { sent_ms: i64 },
    Rooms,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Launching {
    Idle,
    /// The group's entry is new here: open it once it is described.
    Due,
    /// Opened for `item` at `since_ms`; it ends when the player shows it, or after [`LAUNCH_MS`].
    Opened { item: String, since_ms: i64 },
}

pub(crate) struct SyncPlay {
    io: Io,
    clock: Monotonic,
    now_ms: i64,
    requests: u64,
    pending: BTreeMap<u64, Pending>,
    /// The profile's name, as the group lists this member.
    me: String,
    asking: Option<(Asked, i64)>,
    failure: Option<Failure>,
    group: Option<Joined>,
    sync: ClockSync,
    samples: u32,
    next_sync_ms: i64,
    timeline: Timeline,
    entry: Option<Entry>,
    described: Option<(String, Described)>,
    line: Option<RoomLine>,
    last_item: Option<String>,
    attached: Option<PlayingFile>,
    tracker: CommandTracker,
    commands: u64,
    seeked_ms: Option<i64>,
    owed_ready: bool,
    stalled_ms: Option<i64>,
    ignoring: Option<bool>,
    launching: Launching,
    rooms: Rooms,
}

const IDLE: Timeline = Timeline { phase: Course::Idle, position_ms: 0, at_ms: 0, rate: 1.0 };

impl SyncPlay {
    pub(crate) fn new(io: Io) -> Self {
        Self {
            io,
            clock: Monotonic::default(),
            now_ms: 0,
            requests: 0,
            pending: BTreeMap::new(),
            me: String::new(),
            asking: None,
            failure: None,
            group: None,
            sync: ClockSync::new(),
            samples: 0,
            next_sync_ms: 0,
            timeline: IDLE,
            entry: None,
            described: None,
            line: None,
            last_item: None,
            attached: None,
            tracker: CommandTracker::new(),
            commands: 0,
            seeked_ms: None,
            owed_ready: false,
            stalled_ms: None,
            ignoring: None,
            launching: Launching::Idle,
            rooms: Rooms::Loading,
        }
    }

    /// The engine Watch Party runs on while a Jellyfin backend is installed; `None` keeps upstream's.
    pub(crate) fn when_offered() -> Option<Self> {
        plx_plex::plex::alt_installed().then(|| Self::new(Io::live()))
    }

    /// A request from the Watch Party pages; `name` is the profile's, for a new group.
    pub(crate) fn request(&mut self, tick: u32, request: WatchPartyReq, name: Option<String>) {
        self.now_ms = self.clock.at(tick);
        let asked = request.asked();
        match request {
            WatchPartyReq::Create | WatchPartyReq::Join { .. } | WatchPartyReq::Rejoin { .. } if self.group.is_some() => {
                self.refuse(asked, Refusal::Busy);
            }
            WatchPartyReq::Create => match name {
                Some(name) => self.open(asked, name.clone(), Request::Create { name }),
                None => self.refuse(asked, Refusal::Other),
            },
            WatchPartyReq::Join { code } | WatchPartyReq::Rejoin { code } => {
                self.open(asked, name.unwrap_or_default(), Request::Join { group: code });
            }
            WatchPartyReq::Leave | WatchPartyReq::End => self.leave(tick),
            WatchPartyReq::ListRooms => {
                if self.rooms == Rooms::Failed {
                    self.rooms = Rooms::Loading;
                }
                if !self.pending.values().any(|pending| matches!(pending, Pending::Rooms)) {
                    self.send(Request::List, Pending::Rooms);
                }
            }
            WatchPartyReq::EveryoneControls(_)
            | WatchPartyReq::Lock(_)
            | WatchPartyReq::MakeHost { .. }
            | WatchPartyReq::AcceptMismatch
            | WatchPartyReq::DeclineMismatch
            | WatchPartyReq::SearchAgain
            | WatchPartyReq::AcceptNotice => {
                plx_base::eventlog::log(&format!("syncplay: {asked:?} has no meaning in a group; ignored"));
            }
        }
    }

    fn open(&mut self, asked: Asked, me: String, request: Request) {
        self.me = me;
        self.failure = None;
        self.asking = Some((asked, self.now_ms + ANSWER_MS));
        self.send(request, Pending::Ask(asked));
    }

    fn refuse(&mut self, asked: Asked, refusal: Refusal) {
        plx_base::eventlog::log(&format!("syncplay: {asked:?} refused ({refusal:?})"));
        self.asking = None;
        self.failure = Some(Failure { asked, refusal });
    }

    fn send(&mut self, request: Request, pending: Pending) -> u64 {
        self.requests += 1;
        let id = self.requests;
        self.pending.insert(id, pending);
        self.io.send(id, request);
        id
    }

    pub(crate) fn seat(&self) -> Seat {
        if self.group.is_some() { Seat::Guest { can_control: true } } else { Seat::Alone }
    }

    pub(crate) fn takes_presses(&self) -> bool {
        self.group.is_some() && self.attached.is_some()
    }

    /// A transport press in the player: the group's to decide. Speed is not the group's, and stays
    /// as it is.
    pub(crate) fn route(&mut self, tick: u32, press: Press) -> bool {
        if !self.takes_presses() {
            return false;
        }
        self.now_ms = self.clock.at(tick);
        let request = match press {
            Press::Play => Request::Unpause,
            Press::Pause => Request::Pause,
            Press::Seek { position_ns } => Request::Seek { position_ms: position_ns.max(0) / 1_000_000 },
            Press::Rate { .. } => {
                plx_base::eventlog::log("syncplay: a group plays at normal speed; the speed press is dropped");
                return true;
            }
        };
        self.send(request, Pending::Other);
        true
    }

    pub(crate) fn leave(&mut self, tick: u32) {
        self.now_ms = self.clock.at(tick);
        if self.group.is_some() || self.asking.is_some() {
            self.send(Request::Leave, Pending::Other);
            self.part();
        }
    }

    /// The leave at exit, waiting a moment for the server to take it.
    pub(crate) fn leave_for_exit(&mut self, now: impl Fn() -> u32, pause: impl Fn()) {
        if self.group.is_none() {
            return;
        }
        let began = now();
        let id = self.send(Request::Leave, Pending::Other);
        self.part();
        while now().wrapping_sub(began) < EXIT_WAIT_MS {
            if self.io.arrivals().iter().any(|arrival| matches!(arrival, Arrival::Answer(done, _) if *done == id)) {
                return;
            }
            pause();
        }
        plx_base::eventlog::log("syncplay: the leave was not answered before exit");
    }

    /// Out of the group: everything about it goes.
    fn part(&mut self) {
        self.asking = None;
        self.group = None;
        self.timeline = IDLE;
        self.entry = None;
        self.described = None;
        self.line = None;
        self.owed_ready = false;
        self.stalled_ms = None;
        self.ignoring = None;
        self.launching = Launching::Idle;
        if self.attached.take().is_some() {
            self.tracker.step(TrackerEvent::Detached, &mut Vec::new());
        }
    }

    /// Whether the group's entry should open on its own now. Once per entry: leaving the player
    /// afterwards leaves it closed (the Watch row opens it again).
    pub(crate) fn take_launch(&mut self) -> bool {
        let described = self.entry.as_ref().zip(self.described.as_ref()).is_some_and(|(entry, (item, _))| entry.item == *item);
        if self.launching != Launching::Due || !described {
            return false;
        }
        self.launching = Launching::Idle;
        true
    }

    /// The group's entry where the group is: what the Watch row and [`Self::take_launch`] open.
    pub(crate) fn launch(&mut self, tick: u32) -> Option<Launch> {
        self.now_ms = self.clock.at(tick);
        let entry = self.entry.as_ref()?;
        let (item, described) = self.described.as_ref().filter(|(item, _)| *item == entry.item)?;
        let sid = plx_plex::plex::id_of_machine(&described.machine);
        let chosen = sid.and_then(|sid| plx_media::route::chosen_version(plx_media::route::item_sid(sid), item));
        let resume_ns = self.server_now().map(|now| self.room_ms(now).max(0).saturating_mul(1_000_000));
        let launch = Launch { machine: described.machine.clone(), rating_key: item.clone(), version: chosen.map_or(described.version, |m| m.0), resume_ns };
        self.launching = Launching::Opened { item: item.clone(), since_ms: self.now_ms };
        Some(launch)
    }

    pub(crate) fn view(&mut self, tick: u32) -> PartyView {
        self.now_ms = self.clock.at(tick);
        let phase = match (&self.group, &self.asking) {
            (Some(_), _) => Phase::Room,
            (None, Some(_)) => Phase::Connecting,
            (None, None) => Phase::Outside,
        };
        let mut view = PartyView { phase, failure: self.failure, rooms: self.rooms.clone(), ..PartyView::default() };
        let Some(group) = &self.group else { return view };
        view.code = group.name.clone();
        view.everyone_controls = true;
        view.can_control = true;
        let mut you = false;
        view.people = group
            .people
            .iter()
            .map(|name| {
                let me = !you && *name == self.me;
                you |= me;
                Person { peer: name.clone(), name: name.clone(), you: me, host: false, status: None }
            })
            .collect();
        view.media = self.described.as_ref().filter(|(item, _)| self.entry.as_ref().is_some_and(|e| e.item == *item)).map(|(_, d)| d.media.clone());
        view.chosen_key = self.entry.as_ref().map(|entry| entry.item.clone());
        view.here = match (&self.entry, &self.launching) {
            (None, _) => Here::NoMedia,
            (Some(_), _) if self.attached.is_some() => Here::Watching,
            (Some(entry), Launching::Opened { item, .. }) if *item == entry.item => Here::Looking,
            (Some(_), _) => Here::Away,
        };
        view.clock = self.server_now().filter(|_| self.entry.is_some()).map(|now| {
            let at = self.timeline.at(i64::MAX, now);
            RoomClock { position_ms: at.position_ms, running: at.running, rate: 1.0, at_tick: tick }
        });
        view.line = self.line.clone();
        view.attached = self.attached.is_some();
        view
    }

    /// One frame: what the server said, what came back, the clock, and the player.
    pub(crate) fn pump(&mut self, tick: u32, player: &mut impl PlayerPort) {
        self.now_ms = self.clock.at(tick);
        for heard in self.io.heard() {
            self.hear(heard);
        }
        for arrival in self.io.arrivals() {
            self.arrive(arrival);
        }
        if let Some((asked, _)) = self.asking.filter(|(_, deadline_ms)| self.now_ms >= *deadline_ms) {
            self.refuse(asked, Refusal::Unreachable);
        }
        if self.group.is_some() {
            self.keep_time();
        }
        self.follow(player);
    }

    fn hear(&mut self, heard: Heard) {
        match heard {
            Heard::Command(command) => self.command(command),
            Heard::Update(update) => self.update(update),
        }
    }

    fn command(&mut self, command: Command) {
        if self.group.as_ref().is_none_or(|group| group.id != command.group) {
            return;
        }
        // A command for an entry the queue has moved past (sent before the new queue reached here).
        if !command.entry.is_empty() && self.entry.as_ref().is_some_and(|entry| entry.entry != command.entry) {
            return;
        }
        let position_ms = command.position_ms.unwrap_or(self.timeline.position_ms);
        let was = self.timeline.phase;
        let (phase, line) = match command.order {
            Order::Unpause => (Course::Playing, (was != Course::Playing).then_some(LineKind::Play)),
            Order::Pause => (Course::Paused, (was == Course::Playing).then_some(LineKind::Pause)),
            Order::Seek => {
                self.owed_ready = true;
                (Course::Waiting, Some(LineKind::Seek { position_ms }))
            }
            Order::Stop => (Course::Idle, None),
        };
        plx_base::eventlog::log(&format!("syncplay: {:?} from {position_ms} ms", command.order));
        self.timeline = Timeline { phase, position_ms, at_ms: command.when_ms, rate: 1.0 };
        if let Some(kind) = line {
            self.say(kind);
        }
    }

    fn update(&mut self, update: Update) {
        match update {
            Update::Joined(_) if self.group.is_none() && self.asking.is_none() => {
                // The server took a create or join after this side gave up on it: out again, so
                // the television is never in a room the page said it could not reach.
                plx_base::eventlog::log("syncplay: a group joined after the ask was given up; leaving it");
                self.send(Request::Leave, Pending::Other);
            }
            Update::Joined(group) => {
                plx_base::eventlog::log(&format!("syncplay: in a group of {}", group.people.len()));
                self.part();
                self.failure = None;
                self.group = Some(Joined { id: group.id, name: group.name, people: group.people });
                self.sync = ClockSync::new();
                self.samples = 0;
                self.next_sync_ms = self.now_ms;
            }
            Update::Left => {
                plx_base::eventlog::log("syncplay: out of the group");
                self.part();
            }
            Update::UserJoined(name) => {
                if let Some(group) = &mut self.group {
                    group.people.push(name);
                }
            }
            Update::UserLeft(name) => {
                if let Some(group) = &mut self.group {
                    if let Some(at) = group.people.iter().position(|person| *person == name) {
                        group.people.remove(at);
                    }
                }
            }
            Update::Queue(queue) => self.queue(queue.playing, queue.start_ms),
            Update::NotInGroup | Update::Gone => {
                if let Some((asked, _)) = self.asking.filter(|_| self.group.is_none()) {
                    self.refuse(asked, Refusal::NotFound);
                }
                self.part();
            }
            Update::State(_) => {}
            Update::Denied => plx_base::eventlog::log("syncplay: this user may not play the group's item"),
        }
    }

    fn queue(&mut self, playing: Option<Entry>, start_ms: i64) {
        if self.group.is_none() || playing == self.entry {
            return;
        }
        self.entry = playing;
        self.timeline = Timeline { phase: Course::Waiting, position_ms: start_ms, at_ms: self.server_now().unwrap_or(0), rate: 1.0 };
        self.owed_ready = true;
        self.launching = Launching::Idle;
        let Some(item) = self.entry.as_ref().map(|entry| entry.item.clone()) else { return };
        plx_base::eventlog::log(&format!("syncplay: the group plays {item} from {start_ms} ms"));
        if self.attached.as_ref().is_none_or(|file| file.rating_key != item) {
            self.launching = Launching::Due;
        }
        if self.described.as_ref().is_none_or(|(described, _)| *described != item) {
            self.described = None;
            self.io.describe(&item);
        }
    }

    fn arrive(&mut self, arrival: Arrival) {
        match arrival {
            Arrival::Answer(id, answer) => self.answered(id, &answer),
            Arrival::Described(item, described) => {
                if self.entry.as_ref().is_some_and(|entry| entry.item == item) {
                    match described {
                        Some(described) => {
                            self.described = Some((item, described));
                            self.say(LineKind::Media);
                        }
                        None => {
                            plx_base::eventlog::log("syncplay: the group's item could not be read; it does not open here");
                            self.launching = Launching::Idle;
                        }
                    }
                }
            }
        }
    }

    fn answered(&mut self, id: u64, answer: &Answer) {
        match self.pending.remove(&id) {
            Some(Pending::Time { sent_ms }) => {
                if let Answer::Time(Some(server_ms)) = *answer {
                    let mut outcomes = Vec::new();
                    self.sync.step(ClockEvent::PingSent { id: id as i64, at_ms: sent_ms }, &mut outcomes);
                    self.sync.step(ClockEvent::PongReceived { id: id as i64, server_time: server_ms, at_ms: self.now_ms }, &mut outcomes);
                    self.samples += 1;
                    if let Some(best) = self.sync.best().filter(|_| self.samples == SYNC_BURST) {
                        self.send(Request::Ping { ms: best.rtt_ms }, Pending::Other);
                    }
                }
                let every = if self.samples < SYNC_BURST { SYNC_BURST_MS } else { SYNC_EVERY_MS };
                self.next_sync_ms = self.now_ms + every;
            }
            Some(Pending::Ask(asked)) if !answer.took() => {
                let refusal = match answer {
                    Answer::Done(Some(401 | 403)) => Refusal::NotAllowed,
                    Answer::Done(None) => Refusal::Unreachable,
                    _ => Refusal::Other,
                };
                if self.asking.is_some_and(|(asking, _)| asking == asked) {
                    self.refuse(asked, refusal);
                }
            }
            Some(Pending::Rooms) => {
                self.rooms = match answer {
                    Answer::Groups(Some(groups)) => Rooms::Ready(
                        groups.iter().map(|g| Room { id: g.id.clone(), name: g.name.clone(), people: g.people.len() }).collect(),
                    ),
                    Answer::Groups(None) | Answer::Done(_) | Answer::Time(_) => Rooms::Failed,
                };
            }
            Some(Pending::Other) if !answer.took() => plx_base::eventlog::log(&format!("syncplay: request {id} refused: {answer:?}")),
            Some(Pending::Ask(_) | Pending::Other) | None => {}
        }
    }

    /// Read the server's clock when it is due: a burst at first, then now and then.
    fn keep_time(&mut self) {
        let waiting = self.pending.values().any(|pending| matches!(pending, Pending::Time { .. }));
        if !waiting && self.now_ms >= self.next_sync_ms {
            self.send(Request::Time, Pending::Time { sent_ms: self.now_ms });
        }
    }

    fn server_now(&self) -> Option<i64> {
        self.sync.best().map(|best| self.now_ms + best.offset_ms)
    }

    /// Where the group's timeline is at `server_now`.
    fn room_ms(&self, server_now: i64) -> i64 {
        self.timeline.at(i64::MAX, server_now).position_ms
    }

    fn say(&mut self, kind: LineKind) {
        let serial = self.line.as_ref().map_or(1, |line| line.serial.wrapping_add(1));
        self.line = Some(RoomLine { serial, kind, by: None });
    }

    fn follow(&mut self, player: &mut impl PlayerPort) {
        let file = player.file();
        let item = file.as_ref().map(|file| file.rating_key.clone());
        let chose = item.is_some() && item != self.last_item;
        self.last_item.clone_from(&item);
        if self.group.is_none() {
            return;
        }
        let group_item = self.entry.as_ref().map(|entry| entry.item.clone());
        let opening = matches!(&self.launching, Launching::Opened { item: opened, .. } if Some(opened) == item.as_ref());
        if let Some(chosen) = item.clone().filter(|chosen| chose && Some(chosen) != group_item.as_ref() && !opening) {
            // The person started another title: the group plays it now.
            let position_ms = player.observe().reads.position_ms.max(0);
            plx_base::eventlog::log(&format!("syncplay: {chosen} chosen here; the group plays it"));
            self.launching = Launching::Opened { item: chosen.clone(), since_ms: self.now_ms };
            self.send(Request::Play { item: chosen, position_ms }, Pending::Other);
        }
        match file.filter(|file| Some(&file.rating_key) == group_item.as_ref()) {
            Some(file) if self.attached.is_none() => {
                self.attached = Some(file);
                self.owed_ready = true;
                self.launching = Launching::Idle;
            }
            Some(_) => {}
            None => {
                if self.attached.take().is_some() {
                    self.tracker.step(TrackerEvent::Detached, &mut Vec::new());
                }
            }
        }
        if matches!(self.launching, Launching::Opened { since_ms, .. } if self.now_ms - since_ms >= LAUNCH_MS) {
            plx_base::eventlog::log("syncplay: the launch never showed the item");
            self.launching = Launching::Idle;
        }
        let ignoring = self.attached.is_none() && self.launching == Launching::Idle;
        if self.ignoring != Some(ignoring) {
            self.ignoring = Some(ignoring);
            self.send(Request::IgnoreWait(ignoring), Pending::Other);
        }
        if self.attached.is_some() {
            self.reconcile(player);
        }
    }

    /// Move the attached player onto the group's timeline, and tell the group when it can go on.
    fn reconcile(&mut self, player: &mut impl PlayerPort) {
        let observed = player.observe();
        self.tracker.step(TrackerEvent::Observed { now_ms: self.now_ms, progress: observed.progress }, &mut Vec::new());
        let Some(server_now) = self.server_now() else { return };
        let reads = observed.reads;
        let idle = self.tracker.running().is_none();
        let actions = if self.timeline.phase == Course::Idle {
            // Stopped by the group: the player rests where it is.
            if reads.paused { Vec::new() } else { vec![Action::Pause] }
        } else {
            reconcile::step(&StepInput {
                room: self.timeline,
                duration_ms: reads.duration_ms.unwrap_or(i64::MAX),
                relay_now_ms: server_now,
                offset_ms: 0,
                player: reconcile::Player {
                    position_ms: reads.position_ms,
                    paused: reads.paused,
                    buffering: reads.buffering,
                    duration_ms: reads.duration_ms,
                    can_set_rate: false,
                    applied_rate: 1.0,
                    seek_accuracy_ms: reads.seek_accuracy_ms,
                },
                nudging: false,
                since_seek_ms: self.seeked_ms.map(|at| self.now_ms - at),
            })
            .actions()
        };
        if let Some(action) = actions.first().filter(|_| idle) {
            self.run(player, *action);
        }
        let Some(entry) = self.entry.clone() else { return };
        let report = Report { when_ms: server_now, position_ms: reads.position_ms.max(0), playing: !reads.paused, entry: entry.entry };
        if self.owed_ready {
            if idle && actions.is_empty() && !reads.buffering && self.timeline.phase != Course::Idle {
                // In place by the reconcile's measure, which allows for where a seek can land (a key
                // frame before the mark): say the group's position, or the server, which allows half a
                // second, would send the same seek again and again.
                self.owed_ready = false;
                self.send(Request::Ready(Report { position_ms: self.room_ms(server_now), ..report }), Pending::Other);
            }
            return;
        }
        // A stall of the player's own, not one of the moves above, while the group plays.
        let stalled = self.timeline.phase == Course::Playing && reads.buffering && idle;
        self.stalled_ms = if stalled { self.stalled_ms.or(Some(self.now_ms)) } else { None };
        if self.stalled_ms.is_some_and(|since_ms| self.now_ms - since_ms >= STALL_MS) {
            self.stalled_ms = None;
            self.owed_ready = true;
            self.send(Request::Buffering(report), Pending::Other);
        }
    }

    fn run(&mut self, player: &mut impl PlayerPort, action: Action) {
        let action = match action {
            Action::Play => PlayerAction::Play,
            Action::Pause => PlayerAction::Pause,
            Action::Seek { position_ms } => PlayerAction::Seek { position_ms },
            Action::SetRate { .. } => return,
        };
        match player.run(action) {
            Ok(Some(expect)) => {
                self.commands += 1;
                self.tracker.step(TrackerEvent::Started { cmd: self.commands, expect, now_ms: self.now_ms }, &mut Vec::new());
                if matches!(action, PlayerAction::Seek { .. }) {
                    self.seeked_ms = Some(self.now_ms);
                }
            }
            Ok(None) => {}
            Err(error) => plx_base::eventlog::log(&format!("syncplay: the player refused {action:?}: {error:?}")),
        }
    }

    #[cfg(test)]
    pub(crate) fn io(&mut self) -> &mut super::syncplay_io::Fixture {
        self.io.fixture()
    }
}

#[cfg(test)]
#[path = "syncplay_tests.rs"]
mod tests;

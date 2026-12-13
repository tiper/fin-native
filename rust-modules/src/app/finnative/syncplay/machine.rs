//! The group as a machine: what the server says and what the player does go in; every request and
//! item lookup comes out as a [`GroupFx`] the driver (`super::SyncPlay`) runs, and a frame returns
//! the player's move. It performs no IO and reads no clock: every input carries its moment.

use super::io::Described;
use crate::app::watch_party::{Launch, Press, Seat};
use crate::app::watch_party_player::Observed;
use crate::app::watch_party_tracker::{CommandTracker, Expect, TrackerEvent};
use plx_appkit::watch_party::finnative::{Room, Rooms};
use plx_appkit::watch_party::{
    Asked, Failure, Here, LineKind, PartyView, Person, Phase, Refusal, RoomClock, RoomLine, WatchPartyReq, LINE_MS,
};
use plx_jellyfin::jellyfin::syncplay::{Answer, Command, Entry, Group, Heard, Order, Queue, Report, Request, Update};
use plx_owp::clock::{ClockEvent, ClockSync, PongOutcome};
use plx_owp::party::{HostError, PlayerAction, Reads};
use plx_owp::reconcile::{self, Action, StepInput};
use plx_owp::timeline::{Phase as Course, Position, Timeline};

/// How long a create or join waits for the server to say this client is in the group.
pub(crate) const ANSWER_MS: i64 = 10_000;
/// The first clock reads, a second apart; then one every [`SYNC_EVERY_MS`]. Fewer and further
/// apart than a relay's pings: each read is an HTTP request to the server, not a socket frame.
const SYNC_BURST: u32 = 4;
const SYNC_BURST_MS: i64 = 1000;
const SYNC_EVERY_MS: i64 = 30_000;
/// A launch the player has not shown the item for in this long has failed.
pub(crate) const LAUNCH_MS: i64 = 30_000;
/// A stall of the player's own this long while the group plays makes the group wait.
pub(crate) const STALL_MS: i64 = 1000;
/// The furthest before its mark a seek is taken to land: a key frame gap, never a stream's whole
/// stretch without one.
const WIDEST_KEY_FRAME_GAP_MS: i64 = 10_000;
/// How long a player that opened for the group is left to start on its own before its first frame:
/// a backend that never says it showed one (the URI engine) must not hold the group for ever.
const FRAME_WAIT_MS: i64 = 10_000;

const IDLE: Timeline = Timeline { phase: Course::Idle, position_ms: 0, at_ms: 0, rate: 1.0 };

/// What the driver runs for the machine.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum GroupFx {
    /// Send `request`; its answer comes back to [`Machine::answered`] under `id`.
    Send { id: u64, request: Request },
    /// Read what `item` is; it comes back to [`Machine::described`].
    Describe(String),
}

/// The effects waiting for the driver, and the last request's id.
#[derive(Default)]
struct Out {
    requests: u64,
    effects: Vec<GroupFx>,
}

impl Out {
    fn send(&mut self, request: Request) -> u64 {
        self.requests += 1;
        self.effects.push(GroupFx::Send { id: self.requests, request });
        self.requests
    }
}

/// The player as one frame finds it: the item it shows, and how it plays.
pub(crate) struct Seen<'a> {
    pub item: &'a str,
    pub observed: Observed,
}

#[derive(Default)]
enum Stage {
    #[default]
    Outside,
    /// A create or join is on its way; `id` is its request.
    Asking { asked: Asked, id: u64, until_ms: i64 },
    In(Box<InGroup>),
}

/// The group's entry, and what its item is once read.
struct Playing {
    entry: Entry,
    described: Option<Described>,
}

/// Whether the group waits for this member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    Free,
    /// It owes the group a `Ready` once its player sits where the timeline says.
    Owed,
    /// The player has buffered on its own since `since_ms`, while the group plays.
    Stalled { since_ms: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Launching {
    Idle,
    /// The group's entry is new here: open it once it is described.
    Due,
    /// Opened for `item` at `since_ms`; it ends when the player shows it, or after [`LAUNCH_MS`].
    Opened { item: String, since_ms: i64 },
}

/// Everything that lasts as long as the group does.
struct InGroup {
    group: Group,
    sync: ClockSync,
    /// Clock reads taken; the first [`SYNC_BURST`] come a second apart.
    samples: u32,
    next_sync_ms: i64,
    /// The clock read in flight.
    timing: Option<u64>,
    timeline: Timeline,
    playing: Option<Playing>,
    /// The item the player showed at the last frame; `None` before the first frame in the group.
    shown: Option<Option<String>>,
    attached: bool,
    /// Since when the attached player has been left to start on its own, until its first frame.
    framing: Option<i64>,
    /// The player's position at the last frame, which a seek's landing must move off.
    seen_ms: i64,
    /// The player was in the group when the app went to the background.
    rejoin: bool,
    tracker: CommandTracker,
    commands: u64,
    seeked_ms: Option<i64>,
    /// The seek in flight, to measure where it lands: its mark, and the position it left.
    seeking: Option<(i64, i64)>,
    /// How far before its mark a seek has landed in the attached player: it starts at the key frame before
    /// it, so a gap that size is where a seek can take it, not a drift to correct (chasing it
    /// seeks again and again, each seek throwing away what was buffered).
    lands_short_ms: i64,
    wait: Wait,
    ignoring: Option<bool>,
    launching: Launching,
    /// The room's last line, and when it was said.
    line: Option<(RoomLine, i64)>,
}

#[derive(Default)]
pub(crate) struct Machine {
    /// The profile's name, as the group lists this member.
    me: String,
    stage: Stage,
    failure: Option<Failure>,
    rooms: Rooms,
    /// The room list's read in flight.
    listing: Option<u64>,
    /// The app is in the background: no player joins the group until it is back.
    away: bool,
    out: Out,
}

impl Machine {
    /// What to run, in order. The driver takes them after every call.
    pub(crate) fn take_effects(&mut self) -> Vec<GroupFx> {
        std::mem::take(&mut self.out.effects)
    }

    pub(crate) fn in_group(&self) -> bool {
        self.room().is_some()
    }

    pub(crate) fn seat(&self) -> Seat {
        if self.in_group() { Seat::Guest { can_control: true } } else { Seat::Alone }
    }

    pub(crate) fn takes_presses(&self) -> bool {
        self.room().is_some_and(|room| room.attached)
    }

    /// A request from the Watch Party pages; `name` is the profile's, for a new group.
    pub(crate) fn request(&mut self, now_ms: i64, request: WatchPartyReq, name: Option<String>) {
        let asked = request.asked();
        match request {
            WatchPartyReq::Create | WatchPartyReq::Join { .. } | WatchPartyReq::Rejoin { .. } if self.in_group() => {
                self.refuse(asked, Refusal::Busy);
            }
            WatchPartyReq::Create => match name {
                Some(name) => self.ask(now_ms, asked, name.clone(), Request::Create { name }),
                None => self.refuse(asked, Refusal::Other),
            },
            WatchPartyReq::Join { code } | WatchPartyReq::Rejoin { code } => {
                self.ask(now_ms, asked, name.unwrap_or_default(), Request::Join { group: code });
            }
            WatchPartyReq::Leave | WatchPartyReq::End => {
                self.leave();
            }
            // On a server, "search again" reads its rooms again (the join page asks as it opens).
            WatchPartyReq::SearchAgain => self.list_rooms(),
            WatchPartyReq::EveryoneControls(_)
            | WatchPartyReq::Lock(_)
            | WatchPartyReq::MakeHost { .. }
            | WatchPartyReq::AcceptMismatch
            | WatchPartyReq::DeclineMismatch
            | WatchPartyReq::AcceptNotice => {
                plx_base::eventlog::log(&format!("syncplay: {asked:?} has no meaning in a group; ignored"));
            }
        }
    }

    /// A transport press in the player: the group's to decide. Speed is not the group's, and stays
    /// as it is.
    pub(crate) fn route(&mut self, press: Press) -> bool {
        if !self.takes_presses() {
            return false;
        }
        let request = match press {
            Press::Play => Request::Unpause,
            Press::Pause => Request::Pause,
            Press::Seek { position_ns } => Request::Seek { position_ms: position_ns.max(0) / 1_000_000 },
            Press::Rate { .. } => {
                plx_base::eventlog::log("syncplay: a group plays at normal speed; the speed press is dropped");
                return true;
            }
        };
        self.out.send(request);
        true
    }

    /// Out of the group, or of the ask on its way: `Some` names the request that tells the server.
    pub(crate) fn leave(&mut self) -> Option<u64> {
        if matches!(self.stage, Stage::Outside) {
            return None;
        }
        plx_base::eventlog::log("syncplay: leaving the group");
        self.stage = Stage::Outside;
        Some(self.out.send(Request::Leave))
    }

    /// Whether the group's entry should open on its own now. Once per entry: leaving the player
    /// afterwards leaves it closed (the Watch row opens it again).
    pub(crate) fn take_launch(&mut self) -> bool {
        let Some(room) = self.room_mut() else { return false };
        let due = room.launching == Launching::Due && room.playing.as_ref().is_some_and(|playing| playing.described.is_some());
        if due {
            room.launching = Launching::Idle;
        }
        due
    }

    /// The group's entry where the group is: what the Watch row and [`Self::take_launch`] open, in
    /// the item's first version (the driver applies the one the person chose).
    pub(crate) fn launch(&mut self, now_ms: i64) -> Option<Launch> {
        let room = self.room_mut()?;
        let playing = room.playing.as_ref()?;
        let described = playing.described.as_ref()?;
        let resume_ns = room.resume_ns(now_ms);
        if room.past_the_end(resume_ns) {
            plx_base::eventlog::log("syncplay: the group's moment is past the title's end; not opened");
            return None;
        }
        let launch = Launch { machine: described.machine.clone(), rating_key: playing.entry.item.clone(), version: described.version, resume_ns };
        room.launching = Launching::Opened { item: launch.rating_key.clone(), since_ms: now_ms };
        Some(launch)
    }

    pub(crate) fn view(&self, now_ms: i64, tick: u32) -> PartyView {
        let phase = match self.stage {
            Stage::In(_) => Phase::Room,
            Stage::Asking { .. } => Phase::Connecting,
            Stage::Outside => Phase::Outside,
        };
        let mut view = PartyView { phase, failure: self.failure, rooms: self.rooms.clone(), ..PartyView::default() };
        let Some(room) = self.room() else { return view };
        let mine = room.group.people.iter().position(|name| *name == self.me);
        view.code = room.group.name.clone();
        view.everyone_controls = true;
        view.can_control = true;
        view.people = room
            .group
            .people
            .iter()
            .enumerate()
            .map(|(at, name)| Person { peer: name.clone(), name: name.clone(), you: Some(at) == mine, host: false, status: None })
            .collect();
        view.media = room.playing.as_ref().and_then(|playing| playing.described.as_ref()).map(|described| described.media.clone());
        view.chosen_key = room.playing.as_ref().map(|playing| playing.entry.item.clone());
        view.here = match (&room.playing, &room.launching) {
            (None, _) => Here::NoMedia,
            (Some(_), _) if room.attached => Here::Watching,
            (Some(playing), Launching::Opened { item, .. }) if *item == playing.entry.item => Here::Looking,
            (Some(_), _) => Here::Away,
        };
        view.clock = room.server_now(now_ms).filter(|_| room.playing.is_some()).map(|now| {
            let at = room.at(now);
            RoomClock { position_ms: at.position_ms, running: at.running, rate: 1.0, at_tick: tick }
        });
        view.line = room.line.as_ref().map(|(line, _)| line.clone());
        view.attached = room.attached;
        view
    }

    /// A message from the server's socket.
    pub(crate) fn hear(&mut self, now_ms: i64, heard: Heard) {
        match heard {
            Heard::Command(command) => self.command(now_ms, command),
            Heard::Update(update) => self.update(now_ms, update),
        }
    }

    /// The answer to request `id`.
    pub(crate) fn answered(&mut self, now_ms: i64, id: u64, answer: Answer) {
        if self.listing == Some(id) {
            self.listing = None;
            self.rooms = match answer {
                Answer::Groups(Some(groups)) => {
                    if let Some(room) = self.room_mut() {
                        if let Some(listed) = groups.iter().find(|g| g.id == room.group.id) {
                            room.group.people.clone_from(&listed.people);
                        }
                    }
                    Rooms::Ready(groups.into_iter().map(|g| Room { people: g.people.len(), id: g.id, name: g.name }).collect())
                }
                Answer::Groups(None) | Answer::Done(_) | Answer::Time(_) => Rooms::Failed,
            };
            return;
        }
        if let Stage::Asking { asked, id: asking, .. } = self.stage {
            if asking == id && !answer.took() {
                let refusal = match answer {
                    Answer::Done(Some(401 | 403)) => Refusal::NotAllowed,
                    Answer::Done(None) => Refusal::Unreachable,
                    Answer::Done(Some(_)) | Answer::Groups(_) | Answer::Time(_) => Refusal::Other,
                };
                self.refuse(asked, refusal);
                return;
            }
        }
        if let Some((room, out)) = self.room_and_out().filter(|(room, _)| room.timing == Some(id)) {
            if let Some(rtt_ms) = room.clock_read(id, &answer, now_ms) {
                out.send(Request::Ping { ms: rtt_ms });
            }
        } else if !answer.took() {
            plx_base::eventlog::log(&format!("syncplay: request {id} refused: {answer:?}"));
        }
    }

    /// What `item` is, or `None` when it could not be read.
    pub(crate) fn described(&mut self, now_ms: i64, item: String, described: Option<Described>) {
        let Some(room) = self.room_mut() else { return };
        let Some(playing) = room.playing.as_mut().filter(|playing| playing.entry.item == item) else { return };
        match described {
            Some(described) => {
                playing.described = Some(described);
                room.say(LineKind::Media, now_ms);
            }
            None => {
                plx_base::eventlog::log("syncplay: the group's item could not be read; it does not open here");
                room.launching = Launching::Idle;
            }
        }
    }

    /// One frame: the ask's deadline, the clock, and the player (`None` when it shows nothing).
    /// `Some` is the move the player makes now; how it went comes back to [`Self::ran`].
    pub(crate) fn frame(&mut self, now_ms: i64, seen: Option<Seen<'_>>) -> Option<PlayerAction> {
        if let Stage::Asking { asked, until_ms, .. } = self.stage {
            if now_ms >= until_ms {
                self.refuse(asked, Refusal::Unreachable);
            }
        }
        self.keep_time(now_ms);
        self.follow(now_ms, seen.as_ref());
        self.reconcile(now_ms, &seen.filter(|_| self.takes_presses())?.observed)
    }

    /// How a move [`Self::frame`] returned went.
    pub(crate) fn ran(&mut self, now_ms: i64, action: PlayerAction, result: Result<Option<Expect>, HostError>) {
        let Some(room) = self.room_mut() else { return };
        match result {
            Ok(Some(expect)) => {
                room.commands += 1;
                room.tracker.step(TrackerEvent::Started { cmd: room.commands, expect, now_ms }, &mut Vec::new());
                if let PlayerAction::Seek { position_ms } = action {
                    room.seeked_ms = Some(now_ms);
                    room.seeking = Some((position_ms, room.seen_ms));
                }
            }
            Ok(None) => {}
            Err(error) => plx_base::eventlog::log(&format!("syncplay: the player refused {action:?}: {error:?}")),
        }
    }

    /// The app goes to the background, where it may be closed: the group stops waiting for this
    /// player at once rather than at a frame that may never come. Called on both edges of the
    /// move, so the second keeps what the first saw.
    pub(crate) fn background(&mut self) {
        self.away = true;
        let Some((room, out)) = self.room_and_out() else { return };
        room.rejoin |= room.attached;
        room.detach();
        if room.ignoring.replace(true) != Some(true) {
            out.send(Request::IgnoreWait(true));
        }
    }

    /// Back from the background: where the player that was in the group resumes, once.
    ///
    /// The server feed's socket closes in the background, and the server ends a session whose
    /// socket closes, which takes it out of its group. Joining the same group again restores the
    /// membership (the server answers with the group as it is now), and what this side last told
    /// it about waiting is told again.
    pub(crate) fn foreground(&mut self, now_ms: i64) -> Option<i64> {
        let returning = std::mem::take(&mut self.away);
        let (room, out) = self.room_and_out()?;
        if returning {
            out.send(Request::Join { group: room.group.id.clone() });
            room.ignoring = None;
        }
        let resume_ns = std::mem::take(&mut room.rejoin).then(|| room.resume_ns(now_ms)).flatten();
        resume_ns.filter(|_| !room.past_the_end(resume_ns))
    }

    fn room(&self) -> Option<&InGroup> {
        match &self.stage {
            Stage::In(room) => Some(room),
            Stage::Outside | Stage::Asking { .. } => None,
        }
    }

    fn room_mut(&mut self) -> Option<&mut InGroup> {
        self.room_and_out().map(|(room, _)| room)
    }

    fn room_and_out(&mut self) -> Option<(&mut InGroup, &mut Out)> {
        match &mut self.stage {
            Stage::In(room) => Some((room, &mut self.out)),
            Stage::Outside | Stage::Asking { .. } => None,
        }
    }

    /// Read the server's rooms; the last list stands meanwhile, and a failed one reads as loading.
    fn list_rooms(&mut self) {
        if self.rooms == Rooms::Failed {
            self.rooms = Rooms::Loading;
        }
        if self.listing.is_none() {
            self.listing = Some(self.out.send(Request::List));
        }
    }

    fn ask(&mut self, now_ms: i64, asked: Asked, me: String, request: Request) {
        self.me = me;
        self.failure = None;
        let id = self.out.send(request);
        self.stage = Stage::Asking { asked, id, until_ms: now_ms + ANSWER_MS };
    }

    fn refuse(&mut self, asked: Asked, refusal: Refusal) {
        plx_base::eventlog::log(&format!("syncplay: {asked:?} refused ({refusal:?})"));
        if matches!(self.stage, Stage::Asking { .. }) {
            self.stage = Stage::Outside;
        }
        self.failure = Some(Failure { asked, refusal });
    }

    fn command(&mut self, now_ms: i64, command: Command) {
        let Some(room) = self.room_mut().filter(|room| room.group.id == command.group) else { return };
        // A command for an entry the queue has moved past (sent before the new queue reached here).
        let current = room.playing.as_ref().map(|playing| &playing.entry.entry);
        if command.entry.as_ref().is_some_and(|entry| current.is_some_and(|current| current != entry)) {
            return;
        }
        let position_ms = command.position_ms.unwrap_or(room.timeline.position_ms);
        let was = room.timeline.phase;
        let (phase, line) = match command.order {
            Order::Unpause => (Course::Playing, (was != Course::Playing).then_some(LineKind::Play)),
            Order::Pause => (Course::Paused, (was == Course::Playing).then_some(LineKind::Pause)),
            Order::Seek => {
                room.wait = Wait::Owed;
                (Course::Waiting, Some(LineKind::Seek { position_ms }))
            }
            Order::Stop => (Course::Idle, None),
        };
        plx_base::eventlog::log(&format!("syncplay: {:?} from {position_ms} ms", command.order));
        room.timeline = Timeline { phase, position_ms, at_ms: command.when_ms, rate: 1.0 };
        if let Some(kind) = line {
            room.say(kind, now_ms);
        }
    }

    fn update(&mut self, now_ms: i64, update: Update) {
        match update {
            Update::Joined(group) if matches!(self.stage, Stage::Outside) => {
                // The server took a create or join after this side gave up on it: out again, so
                // the television is never in a room the page said it could not reach.
                plx_base::eventlog::log(&format!("syncplay: group {} joined after the ask was given up; leaving it", group.id));
                self.out.send(Request::Leave);
            }
            // The same group again, after the background: the room goes on, with its members now.
            Update::Joined(group) if self.room().is_some_and(|room| room.group.id == group.id) => {
                plx_base::eventlog::log(&format!("syncplay: back in the group of {}", group.people.len()));
                if let Some(room) = self.room_mut() {
                    room.group = group;
                }
            }
            Update::Joined(group) => {
                plx_base::eventlog::log(&format!("syncplay: in a group of {}", group.people.len()));
                self.failure = None;
                self.stage = Stage::In(Box::new(InGroup::new(group, now_ms)));
            }
            // A leave is one group's: a late one must not end the group joined since.
            Update::Left(id) => {
                if self.room().is_some_and(|room| room.group.id == id) {
                    plx_base::eventlog::log("syncplay: out of the group");
                    self.stage = Stage::Outside;
                }
            }
            // The server lists a group's people by user name, once each, and says who joined or
            // left by name too: one person on two televisions leaving one is still in the group.
            // So the list is read again rather than kept here.
            Update::UserJoined(_) | Update::UserLeft(_) => {
                if self.in_group() {
                    self.list_rooms();
                }
            }
            Update::Queue(queue) => self.queue(now_ms, queue),
            // The server has this client in no group: the group is gone for it too. (Before a join
            // is taken it is the answer to an earlier request, and changes nothing.)
            Update::NotInGroup => {
                if self.in_group() {
                    plx_base::eventlog::log("syncplay: the server has this client in no group");
                    self.stage = Stage::Outside;
                }
            }
            // The room is gone from the list too.
            Update::Gone => {
                // The group ended while this side was away from it, and the join back found nothing.
                if self.in_group() {
                    plx_base::eventlog::log("syncplay: the group is gone");
                    self.stage = Stage::Outside;
                }
                self.join_refused(Refusal::NotFound);
                self.list_rooms();
            }
            Update::Denied => self.join_refused(Refusal::NotAllowed),
        }
    }

    /// The server's refusal of a join, which comes on the socket rather than as the answer.
    fn join_refused(&mut self, refusal: Refusal) {
        if let Stage::Asking { asked, .. } = self.stage {
            self.refuse(asked, refusal);
        }
    }

    fn queue(&mut self, now_ms: i64, Queue { playing, start_ms }: Queue) {
        let Some((room, out)) = self.room_and_out() else { return };
        if playing.as_ref() == room.playing.as_ref().map(|current| &current.entry) {
            return;
        }
        // The same item queued again keeps what it is.
        let kept = room.playing.take().filter(|current| playing.as_ref().is_some_and(|entry| entry.item == current.entry.item));
        room.timeline = Timeline { phase: Course::Waiting, position_ms: start_ms, at_ms: room.server_now(now_ms).unwrap_or(0), rate: 1.0 };
        room.wait = Wait::Owed;
        room.launching = Launching::Idle;
        room.seeking = None;
        let Some(entry) = playing else { return };
        plx_base::eventlog::log(&format!("syncplay: the group plays {} from {start_ms} ms", entry.item));
        if room.shown.as_ref().and_then(Option::as_deref) != Some(entry.item.as_str()) {
            room.launching = Launching::Due;
        }
        let described = kept.and_then(|kept| kept.described);
        if described.is_none() {
            out.effects.push(GroupFx::Describe(entry.item.clone()));
        }
        room.playing = Some(Playing { entry, described });
    }

    /// Read the server's clock when it is due: a burst at first, then now and then.
    fn keep_time(&mut self, now_ms: i64) {
        if self.away {
            return;
        }
        let Some((room, out)) = self.room_and_out().filter(|(room, _)| room.timing.is_none() && now_ms >= room.next_sync_ms) else { return };
        let id = out.send(Request::Time);
        room.timing = Some(id);
        room.sync.step(ClockEvent::PingSent { id: id as i64, at_ms: now_ms }, &mut Vec::new());
    }

    fn follow(&mut self, now_ms: i64, seen: Option<&Seen<'_>>) {
        let away = self.away;
        let Some((room, out)) = self.room_and_out() else { return };
        let item = seen.map(|seen| seen.item);
        let before = room.shown.as_ref().map(Option::as_deref);
        let chose = before.is_some_and(|before| before != item) && item.is_some();
        if before != Some(item) {
            room.shown = Some(item.map(str::to_owned));
        }
        let group_item = room.playing.as_ref().map(|playing| playing.entry.item.as_str());
        let on_entry = item.is_some() && item == group_item;
        let opening = matches!(&room.launching, Launching::Opened { item: opened, .. } if Some(opened.as_str()) == item);
        if let Some(seen) = seen.filter(|_| chose && !on_entry && !opening) {
            // The person started another title: the group plays it now.
            plx_base::eventlog::log(&format!("syncplay: {} chosen here; the group plays it", seen.item));
            room.launching = Launching::Opened { item: seen.item.to_owned(), since_ms: now_ms };
            out.send(Request::Play { item: seen.item.to_owned(), position_ms: seen.observed.reads.position_ms.max(0) });
        }
        match (on_entry && !away, room.attached) {
            (true, false) => {
                plx_base::eventlog::log("syncplay: the player shows the group's title");
                room.attached = true;
                room.framing = Some(now_ms);
                room.seeking = None;
                room.lands_short_ms = 0;
                room.wait = Wait::Owed;
                room.launching = Launching::Idle;
            }
            (false, true) => room.detach(),
            (true, true) | (false, false) => {}
        }
        if matches!(room.launching, Launching::Opened { since_ms, .. } if now_ms - since_ms >= LAUNCH_MS) {
            plx_base::eventlog::log("syncplay: the launch never showed the item");
            room.launching = Launching::Idle;
        }
        let ignoring = away || (!room.attached && room.launching == Launching::Idle);
        if room.ignoring.replace(ignoring) != Some(ignoring) {
            out.send(Request::IgnoreWait(ignoring));
        }
    }

    /// Move the attached player onto the group's timeline, and tell the group when it can go on.
    fn reconcile(&mut self, now_ms: i64, observed: &Observed) -> Option<PlayerAction> {
        let (room, out) = self.room_and_out()?;
        room.tracker.step(TrackerEvent::Observed { now_ms, progress: observed.progress }, &mut Vec::new());
        let server_now = room.server_now(now_ms)?;
        let reads = &observed.reads;
        let idle = room.tracker.running().is_none();
        // A title just opened is its player's own until its first frame: a Pause before the first
        // Play only turns the start into a paused one, which on the set never primes its lanes and
        // never shows a frame. So the player starts as it was opened, and only then follows the
        // group or says it is ready. Once: a seek or a stall later hides the frame for a while,
        // and is the reconcile's.
        if let Some(since_ms) = room.framing {
            if !reads.first_frame_shown && now_ms - since_ms < FRAME_WAIT_MS {
                return None;
            }
            room.framing = None;
        }
        let landed = |&(_, left): &(i64, i64)| idle && !reads.buffering && reads.position_ms != left;
        if let Some((mark, _)) = room.seeking.take_if(|seek| landed(seek)) {
            let short = (mark - reads.position_ms).clamp(0, WIDEST_KEY_FRAME_GAP_MS);
            room.lands_short_ms = room.lands_short_ms.max(short);
        }
        room.seen_ms = reads.position_ms;
        let actions = room.actions(reads, server_now, now_ms);
        let action = actions.first().filter(|_| idle).and_then(|action| match *action {
            Action::Play => Some(PlayerAction::Play),
            Action::Pause => Some(PlayerAction::Pause),
            Action::Seek { position_ms } => Some(PlayerAction::Seek { position_ms }),
            Action::SetRate { .. } => None,
        });
        let in_place = idle && actions.is_empty() && !reads.buffering;
        if let Some(report) = room.report(reads, server_now, now_ms, idle, in_place) {
            out.send(report);
        }
        action
    }
}

impl InGroup {
    fn new(group: Group, now_ms: i64) -> Self {
        Self {
            group,
            sync: ClockSync::new(),
            samples: 0,
            next_sync_ms: now_ms,
            timing: None,
            timeline: IDLE,
            playing: None,
            shown: None,
            attached: false,
            framing: None,
            seen_ms: 0,
            rejoin: false,
            tracker: CommandTracker::new(),
            commands: 0,
            seeked_ms: None,
            seeking: None,
            lands_short_ms: 0,
            wait: Wait::Free,
            ignoring: None,
            launching: Launching::Idle,
            line: None,
        }
    }

    fn server_now(&self, now_ms: i64) -> Option<i64> {
        self.sync.best().map(|best| now_ms + best.offset_ms)
    }

    /// Where the group's timeline is at `server_now`.
    fn at(&self, server_now: i64) -> Position {
        self.timeline.at(i64::MAX, server_now)
    }

    fn room_ms(&self, server_now: i64) -> i64 {
        self.at(server_now).position_ms
    }

    /// Where a player opened now starts, once the server's clock is known.
    fn resume_ns(&self, now_ms: i64) -> Option<i64> {
        self.server_now(now_ms).map(|now| self.room_ms(now).max(0).saturating_mul(1_000_000))
    }

    /// A group nobody watched for hours still runs its clock on the server: past the title's end
    /// there is nothing to open.
    fn past_the_end(&self, at_ns: Option<i64>) -> bool {
        let described = self.playing.as_ref().and_then(|playing| playing.described.as_ref());
        let end_ns = described.and_then(|described| described.media.duration_ms).map(|ms| ms.saturating_mul(1_000_000));
        at_ns.zip(end_ns).is_some_and(|(at, end)| at >= end)
    }

    fn detach(&mut self) {
        plx_base::eventlog::log("syncplay: the player left the group's title");
        self.attached = false;
        self.seeking = None;
        self.tracker.step(TrackerEvent::Detached, &mut Vec::new());
    }

    /// Take the clock read `id`'s answer; `Some` is the round trip to tell the server, once the
    /// first burst is in.
    fn clock_read(&mut self, id: u64, answer: &Answer, now_ms: i64) -> Option<i64> {
        self.timing = None;
        let mut outcomes = Vec::new();
        if let Answer::Time(Some(server_time)) = *answer {
            self.sync.step(ClockEvent::PongReceived { id: id as i64, server_time, at_ms: now_ms }, &mut outcomes);
        }
        let taken = outcomes.iter().any(|outcome| matches!(outcome, PongOutcome::Accepted | PongOutcome::Stepped));
        self.samples += u32::from(taken);
        self.next_sync_ms = now_ms + if self.samples < SYNC_BURST { SYNC_BURST_MS } else { SYNC_EVERY_MS };
        self.sync.best().filter(|_| taken && self.samples >= SYNC_BURST).map(|best| best.rtt_ms)
    }

    /// A run of seeks is one line that moves, as in a relay's room.
    fn say(&mut self, kind: LineKind, now_ms: i64) {
        let serial = match &self.line {
            Some((line, at_ms)) if matches!((line.kind, kind), (LineKind::Seek { .. }, LineKind::Seek { .. })) && now_ms - at_ms < LINE_MS => {
                line.serial
            }
            Some((line, _)) => line.serial.wrapping_add(1),
            None => 1,
        };
        self.line = Some((RoomLine { serial, kind, by: None }, now_ms));
    }

    /// The player's moves onto the timeline (upstream's reconciler; a stop leaves it paused where
    /// it is).
    fn actions(&self, reads: &Reads, server_now: i64, now_ms: i64) -> Vec<Action> {
        if self.timeline.phase == Course::Idle {
            return if reads.paused { Vec::new() } else { vec![Action::Pause] };
        }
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
                seek_accuracy_ms: reads.seek_accuracy_ms.max(self.lands_short_ms),
            },
            nudging: false,
            since_seek_ms: self.seeked_ms.map(|at| now_ms - at),
        })
        .actions()
    }

    /// What the group hears of this player: `Ready` once it is in place after a wait, `Buffering`
    /// after a stall of its own while the group plays.
    fn report(&mut self, reads: &Reads, server_now: i64, now_ms: i64, idle: bool, in_place: bool) -> Option<Request> {
        let entry = &self.playing.as_ref()?.entry.entry;
        match self.wait {
            Wait::Owed if in_place && self.timeline.phase != Course::Idle => {
                // In place by the reconcile's measure, which allows for where a seek can land (a key
                // frame before the mark): say the group's position, or the server, which allows half a
                // second, would send the same seek again and again.
                self.wait = Wait::Free;
                Some(Request::Ready(Report { when_ms: server_now, position_ms: self.room_ms(server_now), playing: !reads.paused, entry: entry.clone() }))
            }
            Wait::Owed => None,
            Wait::Free | Wait::Stalled { .. } => {
                if !(self.timeline.phase == Course::Playing && reads.buffering && idle) {
                    self.wait = Wait::Free;
                    return None;
                }
                let since_ms = if let Wait::Stalled { since_ms } = self.wait { since_ms } else { now_ms };
                if now_ms - since_ms < STALL_MS {
                    self.wait = Wait::Stalled { since_ms };
                    return None;
                }
                // The server pauses the others where this one stalled; the timeline here waits
                // there too, or the reconcile would seek ahead and the server back.
                let position_ms = reads.position_ms.max(0);
                self.timeline = Timeline { phase: Course::Waiting, position_ms, at_ms: server_now, rate: 1.0 };
                self.wait = Wait::Owed;
                Some(Request::Buffering(Report { when_ms: server_now, position_ms, playing: !reads.paused, entry: entry.clone() }))
            }
        }
    }
}

#[cfg(test)]
#[path = "machine_tests.rs"]
mod tests;

//! **SyncPlay**: the server's watch-together groups, which FinNative's Watch Party runs on
//! (`app/finnative/syncplay.rs` decides; this module speaks the server's language).
//!
//! A group lives on the Jellyfin server. Its members ask for what they want (`POST /SyncPlay/...`,
//! [`Request`]) and the server answers everyone over the session's socket ([`super::live`]):
//!
//! * `SyncPlayCommand` orders a member's player: unpause at a moment, pause, seek, stop. A moment
//!   is the server's UTC clock, which a member keeps in step with `GET /GetUtcTime`.
//! * `SyncPlayGroupUpdate` says what changed in the group: who joined or left, its state, and its
//!   play queue (the item everyone plays and where it starts).
//!
//! The socket thread parses each message ([`read`]) and queues it ([`hear`]); the frame takes them
//! ([`take`]). [`send`] runs one request against the signed-in server and blocks: call it on a
//! worker.

use super::client::Verb;
use super::ids::normalize;
use super::time::{iso_to_unix_ms, ms_to_ticks, ticks_to_ms, unix_ms_to_iso};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// The most messages waiting for a frame; a stalled frame thread drops the oldest.
const HEARD_MAX: usize = 64;

static HEARD: Mutex<VecDeque<Heard>> = Mutex::new(VecDeque::new());
static WAITING: AtomicBool = AtomicBool::new(false);

/// A group on the server, as listed or joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub state: State,
    /// The members' user names.
    pub people: Vec<String>,
}

/// What a group is doing (`GroupStateType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    /// Waiting for every member to be ready (after a new item, a seek, or a member buffering).
    Waiting,
    Paused,
    Playing,
}

/// A command's order (`SendCommandType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Unpause,
    Pause,
    Stop,
    Seek,
}

/// The server orders this member's player: `order` at `when_ms` (server time, unix ms), from
/// `position_ms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub group: String,
    pub entry: String,
    pub order: Order,
    pub when_ms: i64,
    pub position_ms: Option<i64>,
}

/// The group's play queue, as far as this client plays it: the entry everyone plays, from where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queue {
    pub playing: Option<Entry>,
    pub start_ms: i64,
    /// Whether the group plays once everyone is ready.
    pub resumes: bool,
}

/// One entry of the queue: the item (a rating key) and the entry's own id, new for every queueing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub item: String,
    pub entry: String,
}

/// A change to the group this client is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// This client is in `Group` now (after `New` or `Join`).
    Joined(Group),
    /// This client is out of the group.
    Left,
    UserJoined(String),
    UserLeft(String),
    State(State),
    Queue(Queue),
    /// A request named a group this client is not in, or one that is gone.
    NotInGroup,
    Gone,
    /// This user may not play what the group plays.
    Denied,
}

/// One message from the socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    Command(Command),
    Update(Update),
}

/// The SyncPlay message in a socket message of type `kind`, if it is one.
pub fn read(kind: &str, data: &serde_json::Value) -> Option<Heard> {
    match kind {
        "SyncPlayCommand" => command(data).map(Heard::Command),
        "SyncPlayGroupUpdate" => update(data).map(Heard::Update),
        _ => None,
    }
}

fn command(data: &serde_json::Value) -> Option<Command> {
    let order = match data["Command"].as_str()? {
        "Unpause" => Order::Unpause,
        "Pause" => Order::Pause,
        "Stop" => Order::Stop,
        "Seek" => Order::Seek,
        _ => return None,
    };
    Some(Command {
        group: data["GroupId"].as_str()?.to_owned(),
        entry: normalize(data["PlaylistItemId"].as_str().unwrap_or("")),
        order,
        when_ms: iso_to_unix_ms(data["When"].as_str()?)?,
        position_ms: data["PositionTicks"].as_i64().map(|ticks| ticks_to_ms(Some(ticks))),
    })
}

fn update(update: &serde_json::Value) -> Option<Update> {
    let data = &update["Data"];
    let name = || data.as_str().map(str::to_owned);
    Some(match update["Type"].as_str()? {
        "GroupJoined" => Update::Joined(group(data)?),
        "GroupLeft" => Update::Left,
        "UserJoined" => Update::UserJoined(name()?),
        "UserLeft" => Update::UserLeft(name()?),
        "StateUpdate" => Update::State(state(data["State"].as_str()?)?),
        "PlayQueue" => Update::Queue(queue(data)),
        "NotInGroup" => Update::NotInGroup,
        "GroupDoesNotExist" => Update::Gone,
        "LibraryAccessDenied" => Update::Denied,
        _ => return None,
    })
}

fn state(name: &str) -> Option<State> {
    Some(match name {
        "Idle" => State::Idle,
        "Waiting" => State::Waiting,
        "Paused" => State::Paused,
        "Playing" => State::Playing,
        _ => return None,
    })
}

/// A `GroupInfoDto`.
fn group(data: &serde_json::Value) -> Option<Group> {
    Some(Group {
        id: data["GroupId"].as_str()?.to_owned(),
        name: data["GroupName"].as_str().unwrap_or("").to_owned(),
        state: data["State"].as_str().and_then(state).unwrap_or(State::Idle),
        people: data["Participants"]
            .as_array()
            .map(|names| names.iter().filter_map(|n| n.as_str().map(str::to_owned)).collect())
            .unwrap_or_default(),
    })
}

/// A `PlayQueueUpdate`.
fn queue(data: &serde_json::Value) -> Queue {
    let playing = data["PlayingItemIndex"].as_u64().and_then(|i| data["Playlist"].get(usize::try_from(i).ok()?)).and_then(|entry| {
        let item = normalize(entry["ItemId"].as_str()?);
        let id = normalize(entry["PlaylistItemId"].as_str()?);
        (!item.is_empty()).then_some(Entry { item, entry: id })
    });
    Queue {
        playing,
        start_ms: ticks_to_ms(data["StartPositionTicks"].as_i64()),
        resumes: data["IsPlaying"].as_bool().unwrap_or(false),
    }
}

/// Queue a message for the frame. SOCKET THREAD.
pub fn hear(heard: Heard) {
    let mut queue = HEARD.lock().unwrap_or_else(|p| p.into_inner());
    if queue.len() == HEARD_MAX {
        queue.pop_front();
    }
    queue.push_back(heard);
    WAITING.store(true, Ordering::Release);
}

/// Every message heard since the last call, oldest first. FRAME THREAD; one atomic swap when there
/// are none.
pub fn take() -> Vec<Heard> {
    if !WAITING.swap(false, Ordering::Acquire) {
        return Vec::new();
    }
    std::mem::take(&mut *HEARD.lock().unwrap_or_else(|p| p.into_inner())).into()
}

/// The groups the Watch Party's join page lists, as last read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    Loading,
    Failed,
    Ready(Vec<Group>),
}

static LISTING: Mutex<(Listing, bool)> = Mutex::new((Listing::Loading, false));

/// The groups as last read; `again` starts a read on a worker (never two at once), and what is held
/// stays until it answers. FRAME THREAD.
pub fn groups(again: bool) -> Listing {
    let mut held = LISTING.lock().unwrap_or_else(|p| p.into_inner());
    if !again || held.1 {
        return held.0.clone();
    }
    held.1 = true;
    drop(held);
    let started = plx_base::task::spawn_off_frame("syncplay-list", |_| {
        let read = match send(&Request::List) {
            Answer::Groups(Some(groups)) => Listing::Ready(groups),
            _ => Listing::Failed,
        };
        *LISTING.lock().unwrap_or_else(|p| p.into_inner()) = (read, false);
        plx_machine::present::wake_from_worker();
    });
    let mut held = LISTING.lock().unwrap_or_else(|p| p.into_inner());
    if !started {
        *held = (Listing::Failed, false);
    }
    held.0.clone()
}

/// Where this member's player is, for `Buffering` and `Ready`: at `when_ms` (server time) it was at
/// `position_ms` of `entry`, playing or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub when_ms: i64,
    pub position_ms: i64,
    pub playing: bool,
    pub entry: String,
}

/// What this client asks of the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// The groups this user may join.
    List,
    Create { name: String },
    Join { group: String },
    Leave,
    Unpause,
    Pause,
    Seek { position_ms: i64 },
    /// This member's player is loading.
    Buffering(Report),
    /// This member's player can play.
    Ready(Report),
    /// Play `item` for the group, from `position_ms`.
    Play { item: String, position_ms: i64 },
    /// Whether the group goes on without waiting for this member.
    IgnoreWait(bool),
    /// This member's round trip to the server, which the server adds to an unpause's moment.
    Ping { ms: i64 },
    /// The server's clock.
    Time,
}

impl Request {
    fn verb_path(&self) -> (Verb, String) {
        let action = match self {
            Request::List => return (Verb::Get, super::paths::syncplay("List")),
            Request::Time => return (Verb::Get, super::paths::UTC_TIME.to_owned()),
            Request::Create { .. } => "New",
            Request::Join { .. } => "Join",
            Request::Leave => "Leave",
            Request::Unpause => "Unpause",
            Request::Pause => "Pause",
            Request::Seek { .. } => "Seek",
            Request::Buffering(_) => "Buffering",
            Request::Ready(_) => "Ready",
            Request::Play { .. } => "SetNewQueue",
            Request::IgnoreWait(_) => "SetIgnoreWait",
            Request::Ping { .. } => "Ping",
        };
        (Verb::Post, super::paths::syncplay(action))
    }

    /// The JSON body, for a `POST` that takes one.
    pub fn body(&self) -> Option<String> {
        let report = |r: &Report| {
            serde_json::json!({
                "When": unix_ms_to_iso(r.when_ms),
                "PositionTicks": ms_to_ticks(r.position_ms),
                "IsPlaying": r.playing,
                "PlaylistItemId": r.entry,
            })
        };
        let body = match self {
            Request::List | Request::Time | Request::Leave | Request::Unpause | Request::Pause => return None,
            Request::Create { name } => serde_json::json!({ "GroupName": name }),
            Request::Join { group } => serde_json::json!({ "GroupId": group }),
            Request::Seek { position_ms } => serde_json::json!({ "PositionTicks": ms_to_ticks(*position_ms) }),
            Request::Buffering(r) | Request::Ready(r) => report(r),
            Request::Play { item, position_ms } => serde_json::json!({
                "PlayingQueue": [item],
                "PlayingItemPosition": 0,
                "StartPositionTicks": ms_to_ticks(*position_ms),
            }),
            Request::IgnoreWait(ignore) => serde_json::json!({ "IgnoreWait": ignore }),
            Request::Ping { ms } => serde_json::json!({ "Ping": ms }),
        };
        Some(body.to_string())
    }
}

/// How a request went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The server's status, or `None` when nothing answered.
    Done(Option<u16>),
    /// [`Request::List`]: the groups, or `None` when the list could not be read.
    Groups(Option<Vec<Group>>),
    /// [`Request::Time`]: the server's clock while it answered (unix ms), or `None`.
    Time(Option<i64>),
}

/// The answer `status` and `body` make to `request`.
pub fn answer(request: &Request, status: Option<u16>, body: &[u8]) -> Answer {
    let ok = status.is_some_and(|s| (200..300).contains(&s));
    let json = || serde_json::from_slice::<serde_json::Value>(body).ok().filter(|_| ok);
    match request {
        Request::List => Answer::Groups(json().and_then(|v| v.as_array().map(|groups| groups.iter().filter_map(group).collect()))),
        // Its middle: the server stamps the request's arrival and its answer's departure.
        Request::Time => Answer::Time(json().and_then(|v| {
            let at = |key: &str| iso_to_unix_ms(v[key].as_str()?);
            let (received, sent) = (at("RequestReceptionTime")?, at("ResponseTransmissionTime")?);
            Some(received + (sent - received) / 2)
        })),
        _ => Answer::Done(status),
    }
}

impl Answer {
    /// Whether the server took the request.
    pub fn took(&self) -> bool {
        match self {
            Answer::Done(status) => status.is_some_and(|s| (200..300).contains(&s)),
            Answer::Groups(groups) => groups.is_some(),
            Answer::Time(time) => time.is_some(),
        }
    }
}

/// Run `request` against the signed-in server. Blocks: call it on a worker.
pub fn send(request: &Request) -> Answer {
    match super::backend::instance().and_then(|backend| backend.client()) {
        Some(client) => send_by(&client, request),
        None => answer(request, None, &[]),
    }
}

/// Run `request` through `client`. Blocks.
pub(crate) fn send_by(client: &super::client::JfClient, request: &Request) -> Answer {
    let (verb, path) = request.verb_path();
    let reply = client.request(verb, &path, request.body().as_deref());
    answer(request, reply.as_ref().map(|r| r.status), reply.as_ref().map_or(&[], |r| &r.body))
}

#[cfg(test)]
#[path = "syncplay_tests.rs"]
mod tests;

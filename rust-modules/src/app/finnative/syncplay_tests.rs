use super::*;
use crate::app::watch_party_player::Observed;
use crate::app::watch_party_tracker::{Expect, Progress};
use plx_appkit::watch_party::finnative::{Room, Rooms};
use plx_jellyfin::jellyfin::syncplay::{Command, Group, Order, Queue, State};
use plx_owp::party::{HostError, Reads};

const SERVER_AHEAD_MS: i64 = 5_000_000;
const ITEM: &str = "aaaa1111";

#[derive(Default)]
struct FakePlayer {
    item: Option<&'static str>,
    position_ms: i64,
    paused: bool,
    buffering: bool,
    /// How far before the mark a seek lands (the key frame before it).
    lands_short_ms: i64,
    ran: Vec<PlayerAction>,
}

impl PlayerPort for FakePlayer {
    fn file(&self) -> Option<PlayingFile> {
        self.item.map(|item| PlayingFile { machine: "srv".into(), rating_key: item.into(), part_id: 1 })
    }

    fn observe(&self) -> Observed {
        Observed {
            reads: Reads {
                position_ms: self.position_ms,
                paused: self.paused,
                buffering: self.buffering,
                duration_ms: Some(3_600_000),
                first_frame_shown: true,
                seek_accuracy_ms: 0,
            },
            progress: Progress { settled: !self.buffering, paused: self.paused, rate_permille: None },
        }
    }

    fn run(&mut self, action: PlayerAction) -> Result<Option<Expect>, HostError> {
        self.ran.push(action);
        Ok(Some(match action {
            PlayerAction::Play => {
                self.paused = false;
                Expect::Unpaused
            }
            PlayerAction::Pause => {
                self.paused = true;
                Expect::Paused
            }
            PlayerAction::Seek { position_ms } => {
                self.position_ms = position_ms - self.lands_short_ms;
                Expect::Settled
            }
            PlayerAction::SetRate { .. } => return Err(HostError::new("no speed")),
        }))
    }

    fn can_set_rate(&self) -> bool {
        false
    }

    fn in_player(&self) -> bool {
        self.item.is_some()
    }
}

fn fresh() -> SyncPlay {
    SyncPlay::new(Io::Fixture(Default::default()))
}

fn sent(sp: &mut SyncPlay) -> Vec<Request> {
    sp.io().sent.drain(..).map(|(_, request)| request).collect()
}

fn hear(sp: &mut SyncPlay, update: Update) {
    sp.io().heard.push_back(Heard::Update(update));
}

fn group() -> Group {
    Group { id: "g1".into(), name: "Ana".into(), state: State::Idle, people: vec!["Ana".into(), "Ben".into()] }
}

/// Ana in group g1 at `tick`, the server's clock read once (it runs [`SERVER_AHEAD_MS`] ahead).
fn in_group(tick: u32, player: &mut FakePlayer) -> SyncPlay {
    let mut sp = fresh();
    sp.request(tick, WatchPartyReq::Create, Some("Ana".into()));
    hear(&mut sp, Update::Joined(group()));
    sp.pump(tick, player);
    answer_time(&mut sp, tick, player);
    sp.io().sent.clear();
    sp
}

fn answer_time(sp: &mut SyncPlay, tick: u32, player: &mut FakePlayer) {
    let id = sp.io().sent.iter().rev().find(|(_, request)| *request == Request::Time).expect("a clock read").0;
    sp.io().arrivals.push_back(Arrival::Answer(id, Answer::Time(Some(i64::from(tick) + SERVER_AHEAD_MS))));
    sp.pump(tick, player);
}

fn queue(sp: &mut SyncPlay, item: &str, entry: &str, start_ms: i64) {
    let playing = Some(Entry { item: item.into(), entry: entry.into() });
    hear(sp, Update::Queue(Queue { playing, start_ms, resumes: true }));
}

fn described(sp: &mut SyncPlay, item: &str) {
    let media = plx_appkit::watch_party::RoomMedia { title: "Sintel".into(), year: Some(2010), episode: None, duration_ms: Some(888_000) };
    sp.io().arrivals.push_back(Arrival::Described(item.into(), Some(Described { media, machine: "srv".into(), version: 7 })));
}

fn command(sp: &mut SyncPlay, order: Order, when_tick: u32, position_ms: i64) {
    let when_ms = i64::from(when_tick) + SERVER_AHEAD_MS;
    sp.io().heard.push_back(Heard::Command(Command { group: "g1".into(), entry: "e1".into(), order, when_ms, position_ms: Some(position_ms) }));
}

#[test]
fn creating_a_room_asks_for_a_group_named_after_the_profile_and_enters_it_when_the_server_says() {
    let mut sp = fresh();
    let mut player = FakePlayer::default();
    sp.request(1000, WatchPartyReq::Create, Some("Ana".into()));
    assert_eq!(sent(&mut sp), [Request::Create { name: "Ana".into() }]);
    assert_eq!(sp.view(1000).phase, Phase::Connecting);
    hear(&mut sp, Update::Joined(group()));
    sp.pump(1100, &mut player);
    let view = sp.view(1100);
    assert_eq!((view.phase, view.code.as_str(), view.host, view.can_control), (Phase::Room, "Ana", false, true));
    assert_eq!(view.people.iter().map(|p| (p.name.as_str(), p.you)).collect::<Vec<_>>(), [("Ana", true), ("Ben", false)]);
    assert_eq!(sp.seat(), Seat::Guest { can_control: true });
    assert_eq!(sent(&mut sp), [Request::Time, Request::IgnoreWait(true)], "the clock is read, and nothing is watched yet");
}

#[test]
fn a_refused_or_unanswered_join_says_why() {
    let mut player = FakePlayer::default();
    let mut sp = fresh();
    sp.request(1000, WatchPartyReq::Join { code: "g9".into() }, Some("Ana".into()));
    assert_eq!(sent(&mut sp), [Request::Join { group: "g9".into() }]);
    sp.io().arrivals.push_back(Arrival::Answer(1, Answer::Done(Some(403))));
    sp.pump(1100, &mut player);
    assert_eq!(sp.view(1100).failure, Some(Failure { asked: Asked::Join, refusal: Refusal::NotAllowed }));
    assert_eq!(sp.view(1100).phase, Phase::Outside);

    sp.request(2000, WatchPartyReq::Join { code: "g9".into() }, None);
    hear(&mut sp, Update::Gone);
    sp.pump(2100, &mut player);
    assert_eq!(sp.view(2100).failure, Some(Failure { asked: Asked::Join, refusal: Refusal::NotFound }));

    sp.request(3000, WatchPartyReq::Join { code: "g9".into() }, None);
    sp.pump(3000 + ANSWER_MS as u32, &mut player);
    assert_eq!(sp.view(3000 + ANSWER_MS as u32).failure, Some(Failure { asked: Asked::Join, refusal: Refusal::Unreachable }));
}

#[test]
fn the_groups_new_title_opens_once_where_the_group_is() {
    let mut player = FakePlayer::default();
    let mut sp = in_group(1000, &mut player);
    queue(&mut sp, ITEM, "e1", 60_000);
    sp.pump(1100, &mut player);
    assert_eq!(sp.io().described, [ITEM]);
    assert!(!sp.take_launch(), "not before the title is known");
    assert_eq!(sp.view(1100).here, Here::Away);
    assert_eq!(sent(&mut sp), [Request::IgnoreWait(false)], "the group waits while the title opens");
    described(&mut sp, ITEM);
    sp.pump(1200, &mut player);
    assert_eq!(sp.view(1200).media.map(|m| m.title), Some("Sintel".into()));
    assert!(sp.take_launch());
    assert!(!sp.take_launch(), "once");
    let launch = sp.launch(1200).expect("a launch");
    assert_eq!((launch.rating_key.as_str(), launch.version, launch.resume_ns), (ITEM, 7, Some(60_000_000_000)));
    assert_eq!(sp.view(1200).here, Here::Looking);
}

#[test]
fn the_player_waits_where_the_group_starts_then_says_it_is_ready() {
    let mut player = FakePlayer { item: None, position_ms: 5000, paused: false, ..Default::default() };
    let mut sp = in_group(1000, &mut player);
    queue(&mut sp, ITEM, "e1", 60_000);
    sp.pump(1100, &mut player);
    sp.io().sent.clear();
    player.item = Some(ITEM);
    sp.pump(1200, &mut player);
    assert!(sp.view(1200).attached && sp.takes_presses());
    assert_eq!(player.ran, [PlayerAction::Pause]);
    sp.pump(1300, &mut player);
    assert_eq!(player.ran, [PlayerAction::Pause, PlayerAction::Seek { position_ms: 60_000 }]);
    assert!(!sent(&mut sp).iter().any(|r| matches!(r, Request::Ready(_))), "not while the seek runs");
    sp.pump(1400, &mut player);
    let ready = sent(&mut sp).into_iter().find(|r| matches!(r, Request::Ready(_)));
    let Some(Request::Ready(report)) = ready else { panic!("no Ready") };
    assert_eq!((report.position_ms, report.playing, report.entry.as_str()), (60_000, false, "e1"));
    assert_eq!(report.when_ms, 1400 + SERVER_AHEAD_MS);
}

#[test]
fn a_seek_that_lands_on_the_key_frame_before_the_mark_is_ready_at_the_mark() {
    let mut player = FakePlayer { item: Some(ITEM), position_ms: 5000, paused: true, lands_short_ms: 300, ..Default::default() };
    let mut sp = in_group(1000, &mut player);
    queue(&mut sp, ITEM, "e1", 60_000);
    for tick in [1100, 1200, 1300, 1400] {
        sp.pump(tick, &mut player);
    }
    assert_eq!(player.position_ms, 59_700);
    let ready = sent(&mut sp).into_iter().find(|r| matches!(r, Request::Ready(_)));
    let Some(Request::Ready(report)) = ready else { panic!("no Ready") };
    assert_eq!(report.position_ms, 60_000, "the server would send the seek again for 300 ms");
}

#[test]
fn an_unpause_starts_the_player_at_its_moment_on_the_servers_clock() {
    let mut player = FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..Default::default() };
    let mut sp = in_group(1000, &mut player);
    queue(&mut sp, ITEM, "e1", 60_000);
    sp.pump(1100, &mut player);
    sp.pump(1200, &mut player);
    player.ran.clear();
    command(&mut sp, Order::Unpause, 2000, 60_000);
    sp.pump(1500, &mut player);
    assert!(player.ran.is_empty(), "not before its moment");
    assert_eq!(sp.view(1500).line.map(|l| l.kind), Some(LineKind::Play));
    sp.pump(2000, &mut player);
    assert_eq!(player.ran, [PlayerAction::Play]);
}

#[test]
fn presses_in_the_player_are_the_groups_requests() {
    let mut player = FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..Default::default() };
    let mut sp = in_group(1000, &mut player);
    assert!(!sp.route(1000, Press::Pause), "nothing the group plays is open");
    queue(&mut sp, ITEM, "e1", 60_000);
    sp.pump(1100, &mut player);
    sp.io().sent.clear();
    assert!(sp.route(1200, Press::Pause));
    assert!(sp.route(1200, Press::Play));
    assert!(sp.route(1200, Press::Seek { position_ns: 90_000_000_000 }));
    assert!(sp.route(1200, Press::Rate { permille: 1500 }), "speed is swallowed");
    assert_eq!(sent(&mut sp), [Request::Pause, Request::Unpause, Request::Seek { position_ms: 90_000 }]);
}

#[test]
fn a_title_started_here_becomes_the_groups() {
    let mut player = FakePlayer { item: Some(ITEM), position_ms: 60_000, ..Default::default() };
    let mut sp = in_group(1000, &mut player);
    queue(&mut sp, ITEM, "e1", 60_000);
    sp.pump(1100, &mut player);
    sp.io().sent.clear();
    player.item = Some("bbbb2222");
    player.position_ms = 1000;
    sp.pump(1200, &mut player);
    let sent = sent(&mut sp);
    assert!(sent.contains(&Request::Play { item: "bbbb2222".into(), position_ms: 1000 }), "{sent:?}");
    assert!(!sent.contains(&Request::IgnoreWait(true)), "the group waits for the title it was given: {sent:?}");
}

#[test]
fn a_title_playing_before_the_join_stays_its_own() {
    let mut player = FakePlayer { item: Some("bbbb2222"), position_ms: 1000, ..Default::default() };
    let mut sp = fresh();
    sp.pump(900, &mut player);
    sp.request(1000, WatchPartyReq::Join { code: "g1".into() }, Some("Ana".into()));
    hear(&mut sp, Update::Joined(group()));
    sp.pump(1000, &mut player);
    assert!(!sent(&mut sp).iter().any(|r| matches!(r, Request::Play { .. })));
}

#[test]
fn a_stall_of_its_own_makes_the_playing_group_wait() {
    let mut player = FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..Default::default() };
    let mut sp = in_group(1000, &mut player);
    queue(&mut sp, ITEM, "e1", 60_000);
    for tick in [1100, 1200] {
        sp.pump(tick, &mut player);
    }
    command(&mut sp, Order::Unpause, 1300, 60_000);
    sp.pump(1300, &mut player);
    sp.io().sent.clear();
    player.buffering = true;
    sp.pump(1400, &mut player);
    sp.pump(1400 + STALL_MS as u32, &mut player);
    assert!(sent(&mut sp).iter().any(|r| matches!(r, Request::Buffering(_))));
}

#[test]
fn leaving_the_player_lets_the_group_go_on_and_leaving_the_room_tells_the_server() {
    let mut player = FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..Default::default() };
    let mut sp = in_group(1000, &mut player);
    queue(&mut sp, ITEM, "e1", 60_000);
    sp.pump(1100, &mut player);
    sp.io().sent.clear();
    player.item = None;
    sp.pump(1200, &mut player);
    assert_eq!(sent(&mut sp), [Request::IgnoreWait(true)]);
    assert_eq!(sp.view(1200).here, Here::Away, "the Watch row opens it again");
    sp.leave(1300);
    assert_eq!(sent(&mut sp), [Request::Leave]);
    assert_eq!((sp.view(1300).phase, sp.seat()), (Phase::Outside, Seat::Alone));
}

#[test]
fn a_stop_from_the_group_pauses_the_player() {
    let mut player = FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: false, ..Default::default() };
    let mut sp = in_group(1000, &mut player);
    queue(&mut sp, ITEM, "e1", 60_000);
    sp.pump(1100, &mut player);
    sp.pump(1150, &mut player);
    player.ran.clear();
    player.paused = false;
    command(&mut sp, Order::Stop, 1200, 60_000);
    sp.pump(1300, &mut player);
    assert_eq!(player.ran, [PlayerAction::Pause]);
}

#[test]
fn the_rooms_are_read_once_at_a_time_and_published_on_the_view() {
    let mut player = FakePlayer::default();
    let mut sp = fresh();
    sp.request(1000, WatchPartyReq::ListRooms, None);
    sp.request(1000, WatchPartyReq::ListRooms, None);
    assert_eq!(sent(&mut sp), [Request::List], "one read in flight");
    assert_eq!(sp.view(1000).rooms, Rooms::Loading);
    sp.io().arrivals.push_back(Arrival::Answer(1, Answer::Groups(Some(vec![group()]))));
    sp.pump(1100, &mut player);
    assert_eq!(sp.view(1100).rooms, Rooms::Ready(vec![Room { id: "g1".into(), name: "Ana".into(), people: 2 }]));
    sp.request(1200, WatchPartyReq::ListRooms, None);
    sp.io().arrivals.push_back(Arrival::Answer(2, Answer::Groups(None)));
    sp.pump(1300, &mut player);
    assert_eq!(sp.view(1300).rooms, Rooms::Failed);
    sp.request(1400, WatchPartyReq::ListRooms, None);
    assert_eq!(sp.view(1400).rooms, Rooms::Loading, "a failed read says Loading while it is tried again");
}

#[test]
fn a_command_for_an_entry_the_queue_moved_past_is_dropped() {
    let mut player = FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..Default::default() };
    let mut sp = in_group(1000, &mut player);
    queue(&mut sp, ITEM, "e2", 60_000);
    sp.pump(1100, &mut player);
    sp.pump(1200, &mut player);
    let before = sp.view(1200).clock;
    sp.io().heard.push_back(Heard::Command(Command {
        group: "g1".into(),
        entry: "e1".into(),
        order: Order::Seek,
        when_ms: 1200 + SERVER_AHEAD_MS,
        position_ms: Some(5_000),
    }));
    sp.pump(1300, &mut player);
    assert_eq!(sp.view(1300).clock.map(|c| c.position_ms), before.map(|c| c.position_ms));
}

#[test]
fn a_group_the_server_joined_after_the_ask_was_given_up_is_left() {
    let mut player = FakePlayer::default();
    let mut sp = fresh();
    sp.request(1000, WatchPartyReq::Join { code: "g1".into() }, Some("Ana".into()));
    sp.pump(1000 + ANSWER_MS as u32 + 1, &mut player);
    assert_eq!(sp.view(1000 + ANSWER_MS as u32 + 1).failure.map(|f| f.refusal), Some(Refusal::Unreachable));
    sp.io().sent.clear();
    hear(&mut sp, Update::Joined(group()));
    sp.pump(20_000, &mut player);
    assert_eq!(sent(&mut sp), [Request::Leave]);
    assert_eq!(sp.view(20_000).phase, Phase::Outside);
}

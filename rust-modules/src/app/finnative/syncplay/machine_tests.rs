use super::*;
use super::super::follower::FRAME_WAIT_MS;
use crate::app::watch_party_player::{PlayerPort, PlayingFile};
use plx_appkit::watch_party::RoomMedia;
use plx_jellyfin::jellyfin::syncplay::Queue;

const SERVER_AHEAD_MS: i64 = 5_000_000;
const ITEM: &str = "aaaa1111";

#[derive(Default)]
struct FakePlayer {
    item: Option<&'static str>,
    position_ms: i64,
    paused: bool,
    buffering: bool,
    /// Whether the player has not shown its first frame yet.
    no_frame: bool,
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
                first_frame_shown: !self.no_frame,
                seek_accuracy_ms: 0,
            },
            progress: crate::app::watch_party_tracker::Progress { settled: !self.buffering, paused: self.paused, rate_permille: None },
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

/// The machine with a player, running its effects as the driver does: requests and lookups are
/// kept for the test to read, player moves run on the fake.
#[derive(Default)]
struct Rig {
    m: Machine,
    player: FakePlayer,
    sent: Vec<(u64, Request)>,
    looked_up: Vec<String>,
}

impl Rig {
    fn new(player: FakePlayer) -> Rig {
        Rig { player, ..Rig::default() }
    }

    fn m(&mut self) -> &mut Machine {
        &mut self.m
    }

    fn run(&mut self) {
        for effect in self.m.take_effects() {
            match effect {
                GroupFx::Send { id, request } => self.sent.push((id, request)),
                GroupFx::Describe(item) => self.looked_up.push(item),
            }
        }
    }

    fn frame(&mut self, now_ms: i64) {
        let file = if self.m.in_group() { self.player.file() } else { None };
        let seen = file.as_ref().map(|file| Seen { item: &file.rating_key, observed: self.player.observe() });
        if let Some(action) = self.m.frame(now_ms, seen) {
            let result = self.player.run(action);
            self.m.ran(now_ms, action, result);
        }
        self.run();
    }

    fn request(&mut self, now_ms: i64, request: WatchPartyReq) {
        self.m().request(now_ms, request, Some("Ana".into()));
        self.run();
    }

    fn hear(&mut self, now_ms: i64, update: Update) {
        self.m().hear(now_ms, Heard::Update(update));
        self.run();
    }

    fn answer(&mut self, now_ms: i64, id: u64, answer: Answer) {
        self.m().answered(now_ms, id, answer);
        self.run();
    }

    fn command(&mut self, now_ms: i64, order: Order, when_ms: i64, position_ms: i64) {
        let command = Command { group: "g1".into(), entry: Some("e1".into()), order, when_ms: when_ms + SERVER_AHEAD_MS, position_ms: Some(position_ms) };
        self.m().hear(now_ms, Heard::Command(command));
        self.run();
    }

    fn queue(&mut self, now_ms: i64, item: &str, entry: &str, start_ms: i64) {
        self.hear(now_ms, Update::Queue(Queue { playing: Some(Entry { item: item.into(), entry: entry.into() }), start_ms }));
    }

    fn described(&mut self, item: &str) {
        let media = RoomMedia { title: "Sintel".into(), year: Some(2010), episode: None, duration_ms: Some(888_000) };
        self.m().described(0, item.into(), Some(Described { media, machine: "srv".into(), version: 7 }));
    }

    /// Answer the last clock read at `now_ms`.
    fn time(&mut self, now_ms: i64) {
        let id = self.sent.iter().rev().find(|(_, request)| *request == Request::Time).expect("a clock read").0;
        self.answer(now_ms, id, Answer::Time(Some(now_ms + SERVER_AHEAD_MS)));
    }

    fn sent(&mut self) -> Vec<Request> {
        self.sent.drain(..).map(|(_, request)| request).collect()
    }

    fn view(&mut self, now_ms: i64) -> PartyView {
        self.m().view(now_ms, 0)
    }

    fn reported(&mut self) -> Option<Report> {
        self.sent().into_iter().find_map(|request| match request {
            Request::Ready(report) | Request::Buffering(report) => Some(report),
            _ => None,
        })
    }
}

fn group() -> Group {
    Group { id: "g1".into(), name: "Ana".into(), people: vec!["Ana".into(), "Ben".into()] }
}

/// Ana in group g1 at `now_ms`, the server's clock read once (it runs [`SERVER_AHEAD_MS`] ahead).
fn in_group(now_ms: i64, player: FakePlayer) -> Rig {
    let mut rig = Rig::new(player);
    rig.request(now_ms, WatchPartyReq::Create);
    rig.hear(now_ms, Update::Joined(group()));
    rig.frame(now_ms);
    rig.time(now_ms);
    rig.sent.clear();
    rig
}

/// In group g1, the group playing [`ITEM`] (entry e1) from a minute in, and the player on it and in
/// place, its `Ready` said.
fn watching(player: FakePlayer) -> Rig {
    let mut rig = in_group(1000, player);
    rig.queue(1000, ITEM, "e1", 60_000);
    for now_ms in [1100, 1200, 1300] {
        rig.frame(now_ms);
    }
    rig.sent.clear();
    rig.player.ran.clear();
    rig
}

#[test]
fn creating_a_room_asks_for_a_group_named_after_the_profile_and_enters_it_when_the_server_says() {
    let mut rig = Rig::new(FakePlayer::default());
    rig.request(1000, WatchPartyReq::Create);
    assert_eq!(rig.sent(), [Request::Create { name: "Ana".into() }]);
    assert_eq!(rig.view(1000).phase, Phase::Connecting);
    rig.hear(1100, Update::Joined(group()));
    rig.frame(1100);
    let view = rig.view(1100);
    assert_eq!((view.phase, view.code.as_str(), view.host, view.can_control), (Phase::Room, "Ana", false, true));
    assert_eq!(view.people.iter().map(|p| (p.name.as_str(), p.you)).collect::<Vec<_>>(), [("Ana", true), ("Ben", false)]);
    assert_eq!(rig.m().seat(), Seat::Guest { can_control: true });
    assert_eq!(rig.sent(), [Request::Time, Request::IgnoreWait(true)], "the clock is read, and nothing is watched yet");
}

#[test]
fn a_refused_or_unanswered_join_says_why() {
    let mut rig = Rig::new(FakePlayer::default());
    let join = || WatchPartyReq::Join { code: "g9".into() };
    let refusal = |rig: &mut Rig, now_ms| rig.view(now_ms).failure.map(|failure| failure.refusal);
    rig.request(1000, join());
    assert_eq!(rig.sent(), [Request::Join { group: "g9".into() }]);
    rig.answer(1100, 1, Answer::Done(Some(403)));
    assert_eq!(rig.view(1100).failure, Some(Failure { asked: Asked::Join, refusal: Refusal::NotAllowed }));
    assert_eq!(rig.view(1100).phase, Phase::Outside);

    rig.request(2000, join());
    rig.sent.clear();
    rig.hear(2100, Update::Gone);
    assert_eq!(refusal(&mut rig, 2100), Some(Refusal::NotFound));
    assert_eq!(rig.sent(), [Request::List], "the list is read again without the room");

    rig.request(3000, join());
    rig.hear(3100, Update::Denied);
    assert_eq!(refusal(&mut rig, 3100), Some(Refusal::NotAllowed), "a group whose title this user may not play");

    rig.request(4000, join());
    rig.frame(4000 + ANSWER_MS);
    assert_eq!(refusal(&mut rig, 4000 + ANSWER_MS), Some(Refusal::Unreachable));
}

#[test]
fn not_in_a_group_before_a_join_is_taken_is_an_earlier_requests_answer() {
    let mut rig = Rig::new(FakePlayer::default());
    rig.request(1000, WatchPartyReq::Join { code: "g1".into() });
    rig.hear(1050, Update::NotInGroup);
    assert_eq!((rig.view(1050).phase, rig.view(1050).failure), (Phase::Connecting, None));
    rig.hear(1100, Update::Joined(group()));
    assert_eq!(rig.view(1100).phase, Phase::Room);
    rig.hear(1200, Update::NotInGroup);
    assert_eq!(rig.view(1200).phase, Phase::Outside, "in a group, the server's word ends it");
}

#[test]
fn a_late_leave_from_the_group_left_before_does_not_end_the_next() {
    let mut rig = in_group(1000, FakePlayer::default());
    rig.m().leave();
    rig.request(1200, WatchPartyReq::Join { code: "g2".into() });
    rig.hear(1300, Update::Left("g1".into()));
    rig.hear(1400, Update::Joined(Group { id: "g2".into(), ..group() }));
    rig.hear(1500, Update::Left("g1".into()));
    assert_eq!(rig.view(1500).phase, Phase::Room);
    assert!(!rig.sent().iter().skip(2).any(|request| *request == Request::Leave), "the new group is kept");
    rig.hear(1600, Update::Left("g2".into()));
    assert_eq!(rig.view(1600).phase, Phase::Outside);
}

#[test]
fn the_groups_new_title_opens_once_where_the_group_is() {
    let mut rig = in_group(1000, FakePlayer::default());
    rig.queue(1100, ITEM, "e1", 60_000);
    rig.frame(1100);
    assert_eq!(rig.looked_up, [ITEM]);
    assert!(!rig.m().take_launch(), "not before the title is known");
    assert_eq!(rig.view(1100).here, Here::Away);
    assert_eq!(rig.sent(), [Request::IgnoreWait(false)], "the group waits while the title opens");
    rig.described(ITEM);
    assert_eq!(rig.view(1200).media.map(|m| m.title), Some("Sintel".into()));
    assert!(rig.m().take_launch());
    assert!(!rig.m().take_launch(), "once");
    let launch = rig.m().launch(1200).expect("a launch");
    assert_eq!((launch.rating_key.as_str(), launch.version, launch.resume_ns), (ITEM, 7, Some(60_000_000_000)));
    assert_eq!(rig.view(1200).here, Here::Looking);
}

#[test]
fn the_same_title_queued_again_keeps_what_it_is() {
    let mut rig = in_group(1000, FakePlayer::default());
    rig.queue(1100, ITEM, "e1", 0);
    rig.described(ITEM);
    rig.queue(1200, ITEM, "e2", 30_000);
    assert_eq!(rig.looked_up, [ITEM], "read once");
    assert!(rig.view(1200).media.is_some());
}

#[test]
fn the_player_waits_where_the_group_starts_then_says_it_is_ready() {
    let mut rig = in_group(1000, FakePlayer { position_ms: 5000, ..FakePlayer::default() });
    rig.queue(1100, ITEM, "e1", 60_000);
    rig.frame(1100);
    rig.sent.clear();
    rig.player.item = Some(ITEM);
    rig.frame(1200);
    assert!(rig.view(1200).attached && rig.m().takes_presses());
    assert_eq!(rig.player.ran, [PlayerAction::Pause]);
    rig.frame(1300);
    assert_eq!(rig.player.ran, [PlayerAction::Pause, PlayerAction::Seek { position_ms: 60_000 }]);
    assert_eq!(rig.reported(), None, "not while the seek runs");
    rig.frame(1400);
    let sent = rig.sent();
    let Some(Request::Ready(report)) = sent.iter().find(|r| matches!(r, Request::Ready(_))) else { panic!("no Ready: {sent:?}") };
    assert_eq!((report.position_ms, report.playing, report.entry.as_str()), (60_000, false, "e1"));
    assert_eq!(report.when_ms, 1400 + SERVER_AHEAD_MS);
}

#[test]
fn a_seek_that_lands_on_the_key_frame_before_the_mark_is_ready_at_the_mark() {
    let mut rig = in_group(1000, FakePlayer { item: Some(ITEM), position_ms: 5000, paused: true, lands_short_ms: 300, ..FakePlayer::default() });
    rig.queue(1000, ITEM, "e1", 60_000);
    for now_ms in [1100, 1200, 1300, 1400] {
        rig.frame(now_ms);
    }
    assert_eq!(rig.player.position_ms, 59_700);
    let Some(report) = rig.reported() else { panic!("no Ready") };
    assert_eq!(report.position_ms, 60_000, "the server would send the seek again for 300 ms");
}

#[test]
fn an_unpause_starts_the_player_at_its_moment_on_the_servers_clock() {
    let mut rig = watching(FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..FakePlayer::default() });
    rig.command(1400, Order::Unpause, 2000, 60_000);
    rig.frame(1500);
    assert!(rig.player.ran.is_empty(), "not before its moment");
    assert_eq!(rig.view(1500).line.map(|l| l.kind), Some(LineKind::Play));
    rig.frame(2000);
    assert_eq!(rig.player.ran, [PlayerAction::Play]);
}

#[test]
fn a_run_of_seeks_is_one_line() {
    let mut rig = watching(FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..FakePlayer::default() });
    rig.command(1400, Order::Seek, 1400, 70_000);
    let first = rig.view(1400).line.expect("a line");
    rig.command(1500, Order::Seek, 1500, 80_000);
    let second = rig.view(1500).line.expect("a line");
    assert_eq!((second.serial, second.kind), (first.serial, LineKind::Seek { position_ms: 80_000 }));
    rig.command(1500 + LINE_MS, Order::Seek, 1500 + LINE_MS, 90_000);
    assert_eq!(rig.view(1500 + LINE_MS).line.map(|l| l.serial), Some(first.serial + 1), "a seek later is a new line");
}

#[test]
fn presses_in_the_player_are_the_groups_requests() {
    let mut rig = in_group(1000, FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..FakePlayer::default() });
    assert!(!rig.m().route(Press::Pause), "nothing the group plays is open");
    rig.queue(1100, ITEM, "e1", 60_000);
    rig.frame(1100);
    rig.sent.clear();
    for press in [Press::Pause, Press::Play, Press::Seek { position_ns: 90_000_000_000 }, Press::Rate { permille: 1500 }] {
        assert!(rig.m().route(press), "{press:?} is the group's (speed is swallowed)");
    }
    rig.run();
    assert_eq!(rig.sent(), [Request::Pause, Request::Unpause, Request::Seek { position_ms: 90_000 }]);
}

#[test]
fn a_title_started_here_becomes_the_groups() {
    let mut rig = watching(FakePlayer { item: Some(ITEM), position_ms: 60_000, ..FakePlayer::default() });
    rig.player.item = Some("bbbb2222");
    rig.player.position_ms = 1000;
    rig.frame(1400);
    let sent = rig.sent();
    assert!(sent.contains(&Request::Play { item: "bbbb2222".into(), position_ms: 1000 }), "{sent:?}");
    assert!(!sent.contains(&Request::IgnoreWait(true)), "the group waits for the title it was given: {sent:?}");
}

#[test]
fn a_title_playing_before_the_join_stays_its_own() {
    let mut rig = Rig::new(FakePlayer { item: Some("bbbb2222"), position_ms: 1000, ..FakePlayer::default() });
    rig.frame(900);
    rig.request(1000, WatchPartyReq::Join { code: "g1".into() });
    rig.hear(1000, Update::Joined(group()));
    rig.frame(1000);
    rig.frame(1100);
    assert!(!rig.sent().iter().any(|r| matches!(r, Request::Play { .. })));
}

#[test]
fn a_stall_of_its_own_makes_the_playing_group_wait_where_it_stalled() {
    let mut rig = watching(FakePlayer { item: Some(ITEM), position_ms: 60_000, ..FakePlayer::default() });
    rig.command(1400, Order::Unpause, 1400, 60_000);
    rig.frame(1400);
    rig.player.position_ms = 62_000;
    rig.player.buffering = true;
    rig.frame(3400);
    rig.frame(3400 + STALL_MS);
    let sent = rig.sent();
    let Some(Request::Buffering(report)) = sent.iter().find(|r| matches!(r, Request::Buffering(_))) else { panic!("no Buffering: {sent:?}") };
    assert_eq!(report.position_ms, 62_000);
    rig.player.ran.clear();
    rig.player.buffering = false;
    rig.player.paused = true;
    rig.frame(5000);
    rig.frame(5100);
    assert!(!rig.player.ran.iter().any(|a| matches!(a, PlayerAction::Seek { .. })), "no seek ahead while the others wait: {:?}", rig.player.ran);
    assert_eq!(rig.reported().map(|r| r.position_ms), Some(62_000), "ready where it stalled, so the server sends no seek back");
}

#[test]
fn a_stall_timer_does_not_outlive_a_seek() {
    let mut rig = watching(FakePlayer { item: Some(ITEM), position_ms: 60_000, ..FakePlayer::default() });
    rig.command(1400, Order::Unpause, 1400, 60_000);
    rig.frame(1400);
    rig.player.buffering = true;
    rig.frame(1500);
    rig.command(1600, Order::Seek, 1600, 60_000);
    rig.player.buffering = false;
    rig.player.paused = true;
    for now_ms in [1700, 1800, 1900] {
        rig.frame(now_ms);
    }
    assert!(rig.sent().iter().any(|r| matches!(r, Request::Ready(_))));
    rig.command(2000, Order::Unpause, 2000, 60_000);
    rig.frame(2000);
    rig.player.buffering = true;
    rig.frame(2100);
    assert!(!rig.sent().iter().any(|r| matches!(r, Request::Buffering(_))), "a stall starts its own second");
}

#[test]
fn leaving_the_player_lets_the_group_go_on_and_leaving_the_room_tells_the_server() {
    let mut rig = watching(FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..FakePlayer::default() });
    rig.player.item = None;
    rig.frame(1400);
    assert_eq!(rig.sent(), [Request::IgnoreWait(true)]);
    assert_eq!(rig.view(1400).here, Here::Away, "the Watch row opens it again");
    assert!(rig.m().leave().is_some());
    rig.run();
    assert_eq!(rig.sent(), [Request::Leave]);
    assert_eq!((rig.view(1500).phase, rig.m().seat()), (Phase::Outside, Seat::Alone));
    assert_eq!(rig.m().leave(), None, "nothing to leave");
}

#[test]
fn the_background_lets_the_group_go_on_at_once_and_the_return_resumes_where_the_group_is() {
    let mut rig = watching(FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..FakePlayer::default() });
    rig.m().background();
    rig.m().background();
    rig.run();
    assert_eq!(rig.sent(), [Request::IgnoreWait(true)], "said once, before a frame that may never come");
    rig.frame(1500);
    rig.frame(120_000);
    assert_eq!(rig.sent(), [], "the player stays out of the group, and the clock unread, while the app is away");
    assert_eq!(rig.m().foreground(121_000), Some(60_000_000_000), "the group waits at a minute in");
    rig.run();
    assert_eq!(rig.sent(), [Request::Join { group: "g1".into() }], "the server took the away session out of the group");
    assert_eq!(rig.m().foreground(121_100), None, "once");
    rig.run();
    assert_eq!(rig.sent(), [], "and joined once, though both edges of the return come");
    rig.hear(121_200, Update::Joined(Group { people: vec!["Ana".into()], ..group() }));
    assert_eq!(rig.view(121_200).people.len(), 1, "the same room, with its members now");
    rig.frame(121_300);
    let sent = rig.sent();
    assert!(sent.contains(&Request::IgnoreWait(false)), "back in the group: {sent:?}");
    assert!(sent.iter().any(|r| matches!(r, Request::Ready(report) if report.position_ms == 60_000)), "and ready where it waits: {sent:?}");
}

#[test]
fn a_group_that_ended_while_the_app_was_away_puts_it_out_on_the_return() {
    let mut rig = in_group(1000, FakePlayer::default());
    rig.m().background();
    rig.m().foreground(2000);
    rig.hear(2100, Update::Gone);
    assert_eq!(rig.view(2100).phase, Phase::Outside);
}

#[test]
fn a_launch_cut_short_by_the_background_does_not_hold_the_group() {
    let mut rig = in_group(1000, FakePlayer::default());
    rig.queue(1000, ITEM, "e1", 60_000);
    rig.described(ITEM);
    assert!(rig.m().launch(1100).is_some());
    rig.frame(1100);
    rig.sent.clear();
    rig.m().background();
    rig.frame(1200);
    assert_eq!(rig.sent(), [Request::IgnoreWait(true)], "the group does not wait for a launch on a television that is away");
}

#[test]
fn a_stop_from_the_group_pauses_the_player() {
    let mut rig = watching(FakePlayer { item: Some(ITEM), position_ms: 60_000, ..FakePlayer::default() });
    rig.player.paused = false;
    rig.command(1400, Order::Stop, 1400, 60_000);
    rig.frame(1500);
    assert_eq!(rig.player.ran, [PlayerAction::Pause]);
}

#[test]
fn the_rooms_are_read_one_at_a_time_and_published_on_the_view() {
    let mut rig = Rig::new(FakePlayer::default());
    rig.request(1000, WatchPartyReq::SearchAgain);
    rig.request(1000, WatchPartyReq::SearchAgain);
    assert_eq!(rig.sent(), [Request::List], "one read in flight");
    assert_eq!(rig.view(1000).rooms, Some(Rooms::Loading));
    rig.answer(1100, 1, Answer::Groups(Some(vec![group()])));
    assert_eq!(rig.view(1100).rooms, Some(Rooms::Ready(vec![Room { id: "g1".into(), name: "Ana".into(), people: 2 }].into())));
    rig.request(1200, WatchPartyReq::SearchAgain);
    assert!(matches!(rig.view(1200).rooms, Some(Rooms::Ready(_))), "the last list stands while it is read again");
    rig.answer(1300, 2, Answer::Groups(None));
    assert_eq!(rig.view(1300).rooms, Some(Rooms::Failed));
    rig.request(1400, WatchPartyReq::SearchAgain);
    assert_eq!(rig.view(1400).rooms, Some(Rooms::Failed), "a failed read still says so while it is tried again");
}

#[test]
fn a_command_for_an_entry_the_queue_moved_past_is_dropped() {
    let mut rig = in_group(1000, FakePlayer { item: Some(ITEM), position_ms: 60_000, paused: true, ..FakePlayer::default() });
    rig.queue(1100, ITEM, "e2", 60_000);
    rig.frame(1200);
    let before = rig.view(1200).clock.map(|c| c.position_ms);
    rig.command(1300, Order::Seek, 1200, 5_000);
    assert_eq!(rig.view(1300).clock.map(|c| c.position_ms), before);
}

#[test]
fn a_group_the_server_joined_after_the_ask_was_given_up_is_left() {
    let mut rig = Rig::new(FakePlayer::default());
    rig.request(1000, WatchPartyReq::Join { code: "g1".into() });
    rig.frame(1000 + ANSWER_MS);
    assert_eq!(rig.view(1000 + ANSWER_MS).failure.map(|f| f.refusal), Some(Refusal::Unreachable));
    rig.sent.clear();
    rig.hear(20_000, Update::Joined(group()));
    assert_eq!(rig.sent(), [Request::Leave]);
    assert_eq!(rig.view(20_000).phase, Phase::Outside);
}

#[test]
fn the_round_trip_is_told_once_the_first_clock_reads_are_in() {
    let mut rig = in_group(1000, FakePlayer::default());
    for at in 1..SYNC_BURST as i64 {
        rig.frame(1000 + at * SYNC_BURST_MS);
        rig.time(1000 + at * SYNC_BURST_MS);
    }
    let pings = rig.sent().into_iter().filter(|r| matches!(r, Request::Ping { .. })).count();
    assert_eq!(pings, 1);
    rig.frame(1000 + SYNC_BURST as i64 * SYNC_BURST_MS);
    assert!(!rig.sent().contains(&Request::Time), "then one read every {SYNC_EVERY_MS} ms");
}

#[test]
fn a_title_opened_for_the_group_is_left_to_start_until_its_first_frame() {
    // On the set, a Pause before the first Play makes the start a paused one that never primes.
    let mut rig = in_group(1000, FakePlayer { item: Some(ITEM), position_ms: 60_000, no_frame: true, ..FakePlayer::default() });
    rig.queue(1000, ITEM, "e1", 60_000);
    rig.command(1000, Order::Pause, 1000, 60_000);
    rig.frame(1100);
    rig.frame(1200);
    assert_eq!(rig.player.ran, [], "no move while it has no picture, though the group is paused");
    assert_eq!(rig.reported(), None, "and not ready");
    rig.player.no_frame = false;
    rig.frame(1300);
    rig.frame(1400);
    assert_eq!(rig.player.ran, [PlayerAction::Pause], "the group is paused, so the player is once its frame shows");
}

#[test]
fn a_seek_that_lands_a_key_frame_gap_short_is_not_chased() {
    let mut rig = in_group(1000, FakePlayer { item: Some(ITEM), position_ms: 5000, paused: true, lands_short_ms: 4300, ..FakePlayer::default() });
    rig.queue(1000, ITEM, "e1", 60_000);
    for now_ms in (1100..=20_000).step_by(100) {
        rig.frame(now_ms);
    }
    let seeks = rig.player.ran.iter().filter(|a| matches!(a, PlayerAction::Seek { .. })).count();
    assert_eq!(seeks, 2, "paused, a seek to the mark and one past it by how short it landed: {:?}", rig.player.ran);
    assert!(rig.sent().iter().any(|r| matches!(r, Request::Ready(_))), "and ready where it landed");
    rig.command(20_000, Order::Unpause, 20_000, 60_000);
    for now_ms in (20_100..=40_000).step_by(100) {
        rig.frame(now_ms);
        if !rig.player.paused {
            rig.player.position_ms += 100;
        }
    }
    let seeks = rig.player.ran.iter().filter(|a| matches!(a, PlayerAction::Seek { .. })).count();
    assert!(seeks <= 2, "playing a key frame gap behind, no seek every cooldown either: {:?}", rig.player.ran);
}

#[test]
fn a_group_whose_clock_ran_past_the_titles_end_opens_nothing() {
    let mut rig = in_group(1000, FakePlayer::default());
    rig.queue(1000, ITEM, "e1", 900_000);
    rig.command(1000, Order::Unpause, 1000, 900_000);
    rig.described(ITEM);
    assert_eq!(rig.m().launch(1100), None, "Sintel is 888 s long");
}

#[test]
fn a_player_that_never_says_it_showed_a_frame_holds_the_group_only_a_while() {
    let mut rig = in_group(1000, FakePlayer { item: Some(ITEM), position_ms: 60_000, no_frame: true, ..FakePlayer::default() });
    rig.queue(1000, ITEM, "e1", 60_000);
    rig.frame(1100);
    rig.sent.clear();
    rig.frame(1100 + FRAME_WAIT_MS);
    rig.frame(1200 + FRAME_WAIT_MS);
    assert!(rig.sent().iter().any(|r| matches!(r, Request::Ready(_))), "ready where it waits after the hold");
}

#[test]
fn how_short_one_titles_seeks_land_is_not_carried_to_the_next() {
    let mut rig = in_group(1000, FakePlayer { item: Some(ITEM), position_ms: 5000, paused: true, lands_short_ms: 4000, ..FakePlayer::default() });
    rig.queue(1000, ITEM, "e1", 60_000);
    for now_ms in (1100..=2000).step_by(100) {
        rig.frame(now_ms);
    }
    assert!(rig.player.ran.contains(&PlayerAction::Seek { position_ms: 64_000 }), "{:?}", rig.player.ran);
    rig.queue(2100, "bbbb2222", "e2", 10_000);
    rig.player = FakePlayer { item: Some("bbbb2222"), paused: true, ..FakePlayer::default() };
    for now_ms in (2200..=3000).step_by(100) {
        rig.frame(now_ms);
    }
    assert_eq!(rig.player.ran.first(), Some(&PlayerAction::Seek { position_ms: 10_000 }), "{:?}", rig.player.ran);
}

#[test]
fn who_is_in_the_group_is_read_from_the_server_when_someone_joins_or_leaves() {
    let mut rig = in_group(1000, FakePlayer::default());
    rig.hear(1100, Update::UserJoined("Ana".into()));
    let [(id, Request::List)] = rig.sent.as_slice() else { panic!("one read: {:?}", rig.sent) };
    let id = *id;
    rig.answer(1200, id, Answer::Groups(Some(vec![group()])));
    assert_eq!(rig.view(1200).people.len(), 2, "Ana on a second television is still one person");
}

#[test]
fn a_title_opened_into_a_playing_group_makes_the_group_wait_then_is_ready_where_it_waits() {
    let mut rig = in_group(1000, FakePlayer { item: None, ..FakePlayer::default() });
    rig.queue(1000, ITEM, "e1", 60_000);
    rig.command(1000, Order::Unpause, 1000, 60_000);
    rig.frame(1100);
    rig.sent.clear();
    rig.player = FakePlayer { item: Some(ITEM), position_ms: 62_000, no_frame: true, ..FakePlayer::default() };
    rig.frame(3000);
    let Some(Request::Buffering(report)) = rig.sent().into_iter().find(|r| matches!(r, Request::Buffering(_))) else {
        panic!("the group waits for the player that opened")
    };
    assert_eq!(report.position_ms, 62_000, "where the group is now");
    rig.player.no_frame = false;
    for now_ms in (3100..=4000).step_by(100) {
        rig.frame(now_ms);
    }
    assert_eq!(rig.player.ran, [PlayerAction::Pause], "held where the group waits");
    let Some(Request::Ready(ready)) = rig.sent().into_iter().find(|r| matches!(r, Request::Ready(_))) else { panic!("no Ready") };
    assert_eq!((ready.position_ms, ready.playing), (62_000, false));
}

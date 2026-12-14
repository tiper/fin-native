use super::*;
use crate::app::adapters::watch_party::{Arrival, Key, Fixture, WatchPartyAdapter};
use plx_owp::party::{Connection, NetEvent, Outcome, Request};

const BASE: &str = "http://relay.test";
const URL: &str = "ws://relay.test/v1/ws";
const LIST_URL: &str = "https://openwatch.party/relays.json";

fn rig(base: Option<&str>) -> WatchParty {
    let mut party = WatchParty::new(WatchPartyAdapter::fixture());
    party.start("Ann", base).expect("Ann and this build's client pass the checks");
    party
}

fn fixture(party: &mut WatchParty) -> &mut Fixture {
    party.adapter_mut().fixture_mut()
}

fn joined_text(code: &str, at_ms: i64) -> String {
    format!(
        r#"{{"type":"joined","code":"{code}","you":{{"peerId":"ann","token":"ann-ttttttttttttttttttttttttttttttttttttttt"}},"room":{{"rev":1,"code":"{code}","epoch":0,"phase":"idle","positionMs":0,"atMs":{at_ms},"rate":1,"control":"host","locked":false,"waitingOn":[],"participants":[{{"peerId":"ann","name":"Ann","client":"PlxNative/0.0.0-test","host":true,"connected":true,"player":"idle","match":null,"offsetMs":0}}]}},"media":null,"serverTime":{at_ms}}}"#
    )
}

fn code_on(url: &str) -> String {
    let first = [("://na.", '2'), ("://eu.", '9'), ("://asia.", 'G')]
        .iter()
        .find(|(host, _)| url.contains(host))
        .map_or('K', |(_, first)| *first);
    format!("{first}7MQ2X")
}

fn create_and_join(party: &mut WatchParty, tick: u32) -> (u64, Key) {
    let call = party.call(tick, Request::Create).expect("a started party takes calls");
    let (key, url) = fixture(party).opened.last().expect("create opens a connection").clone();
    fixture(party).arrive(Arrival::Net { key, event: NetEvent::Opened });
    party.pump(tick);
    fixture(party).arrive(Arrival::Net { key, event: NetEvent::Text(joined_text(&code_on(&url), 1_000_000)) });
    party.pump(tick);
    (call, key)
}

fn outcome_of(outcomes: &[(u64, Outcome)], call: u64) -> Option<&Outcome> {
    outcomes.iter().find(|(id, _)| *id == call).map(|(_, outcome)| outcome)
}

fn movie() -> plx_owp::json::Json {
    plx_owp::json::read(r#"{"kind":"movie","title":"Sintel","year":2010,"durationMs":888000}"#)
        .expect("a valid descriptor")
        .value
}

#[test]
fn create_opens_the_relay_sends_create_and_completes_with_the_code() {
    let mut party = rig(Some(BASE));
    let (call, key) = create_and_join(&mut party, 1000);
    assert_eq!(fixture(&mut party).opened, vec![((1, key.1), URL.to_owned())]);
    let sent = fixture(&mut party).sent.clone();
    let create = &sent.iter().find(|(_, text)| text.contains(r#""type":"create""#)).expect("create is sent").1;
    assert!(create.contains(r#""name":"Ann""#), "{create}");
    assert!(create.contains(&format!(r#""client":"{}""#, client())), "{create}");
    assert_eq!(outcome_of(&party.take_outcomes(), call), Some(&Outcome::Code("K7MQ2X".to_owned())));
    let state = party.state().expect("started");
    assert_eq!((state.connection, state.is_host), (Connection::Connected, true));
}

#[test]
fn a_late_pump_fires_every_deadline_that_is_due() {
    let mut party = rig(Some(BASE));
    create_and_join(&mut party, 1000);
    party.pump(61_000);
    assert!(party.next_wake_ms().is_some_and(|at| at > 61_000), "{:?}", party.next_wake_ms());
}

#[test]
fn a_dropped_connection_draws_the_backoff_in_the_same_pump() {
    let mut party = rig(Some(BASE));
    let (_, key) = create_and_join(&mut party, 1000);
    fixture(&mut party).draws.push_back(0.25);
    fixture(&mut party).arrive(Arrival::Net { key, event: NetEvent::Closed(Some(1006)) });
    party.pump(2000);
    assert_eq!(party.state().map(|state| state.connection), Some(Connection::Reconnecting));
    assert_eq!(fixture(&mut party).drawn, 1);
    party.pump(2000 + plx_owp::party::BACKOFF_CEILING_MS as u32);
    assert_eq!(fixture(&mut party).opened.len(), 2, "the drawn backoff schedules the next attempt");
}

fn close_and_drain(party: &mut WatchParty, key: Key) {
    party.call(1000, Request::Close);
    fixture(party).arrive(Arrival::Net { key, event: NetEvent::Closed(Some(1000)) });
    party.pump(1000);
    party.pump(60_000);
}

#[test]
fn a_party_is_replaced_only_once_the_last_one_has_closed() {
    let mut party = rig(Some(BASE));
    party.call(1000, Request::Create);
    let key = fixture(&mut party).opened[0].0;
    let refused = party.start("Ann", Some(BASE)).expect_err("a connection is still open");
    assert_eq!(refused.code, "already_in_room");
    close_and_drain(&mut party, key);
    party.start("Ann", Some(BASE)).expect("everything has closed");
}

#[test]
fn the_trigger_starts_a_party_for_each_create_or_join_and_none_for_leave() {
    let other = "http://other.test";
    let mut party = WatchParty::new(WatchPartyAdapter::fixture());
    assert_eq!(party.from_trigger(1000, "Ann", BASE, Request::Leave), Ok(None));
    assert!(!party.started(), "leave must not start a party");
    party.from_trigger(1000, "Ann", BASE, Request::Create).expect("the first create starts a party");
    let first = fixture(&mut party).opened[0].0;
    let refused = party.from_trigger(1000, "Ann", other, Request::Create).expect_err("a connection is still open");
    assert_eq!(refused.code, "already_in_room");
    close_and_drain(&mut party, first);
    party.from_trigger(61_000, "Ann", other, Request::Join { code: "K7M-Q2X".to_owned(), create: false })
        .expect("everything has closed");
    let (later, url) = fixture(&mut party).opened.last().expect("join opens a connection").clone();
    assert_ne!(later.0, first.0, "a join after a closed room runs in a new party");
    assert_eq!(url, "ws://other.test/v1/ws");
}

#[test]
fn an_arrival_for_an_earlier_party_never_reaches_the_new_one() {
    let mut party = rig(Some(BASE));
    party.call(1000, Request::Create);
    let earlier = fixture(&mut party).opened[0].0;
    close_and_drain(&mut party, earlier);
    party.start("Ann", Some(BASE)).expect("a second start");
    party.call(61_000, Request::Create);
    let later = fixture(&mut party).opened[1].0;
    assert_eq!(earlier.1, later.1, "the two parties name their first connection alike");
    assert_ne!(earlier.0, later.0);
    fixture(&mut party).arrive(Arrival::Net { key: earlier, event: NetEvent::Opened });
    fixture(&mut party).arrive(Arrival::Got { key: (earlier.0, 1), body: None });
    party.pump(61_000);
    assert!(fixture(&mut party).sent.is_empty(), "the earlier socket opening must not send the later create");
    fixture(&mut party).arrive(Arrival::Net { key: later, event: NetEvent::Opened });
    party.pump(61_000);
    let sent = fixture(&mut party).sent.clone();
    assert!(!sent.is_empty() && sent.iter().all(|(key, _)| *key == later), "{sent:?}");
}

#[test]
fn late_answers_change_nothing() {
    let mut party = rig(Some(BASE));
    let (_, key) = create_and_join(&mut party, 1000);
    fixture(&mut party).arrive(Arrival::Net { key, event: NetEvent::Closed(Some(1000)) });
    party.pump(1000);
    let sent = fixture(&mut party).sent.len();
    fixture(&mut party).arrive(Arrival::Net { key, event: NetEvent::Text(joined_text("K7MQ2X", 1_000_000)) });
    fixture(&mut party).arrive(Arrival::Got { key: (1, 99), body: Some("{}".to_owned()) });
    party.pump(1000);
    assert_eq!(fixture(&mut party).sent.len(), sent);
}

#[test]
fn close_ends_every_connection_and_every_deadline() {
    let mut party = rig(Some(BASE));
    let (_, key) = create_and_join(&mut party, 1000);
    let call = party.call(1000, Request::Close).expect("a started party takes calls");
    assert_eq!(fixture(&mut party).closed.iter().map(|(closed, _)| *closed).collect::<Vec<_>>(), vec![key]);
    fixture(&mut party).arrive(Arrival::Net { key, event: NetEvent::Closed(Some(1000)) });
    party.pump(1000);
    party.pump(30_000);
    assert_eq!(party.next_wake_ms(), None);
    assert!(party.connections_closed());
    assert_eq!(outcome_of(&party.take_outcomes(), call), Some(&Outcome::Done));
}

#[test]
fn the_public_list_is_fetched_in_the_background_once_joined() {
    let mut party = rig(None);
    party.call(1000, Request::Join { code: "97MQ2X".to_owned(), create: false });
    let (key, url) = fixture(&mut party).opened.last().expect("join opens the code's relay").clone();
    assert_eq!(url, "wss://eu.relay.openwatch.party/v1/ws");
    fixture(&mut party).arrive(Arrival::Net { key, event: NetEvent::Opened });
    fixture(&mut party).arrive(Arrival::Net { key, event: NetEvent::Text(joined_text("97MQ2X", 1_000_000)) });
    party.pump(1000);
    let fetched = fixture(&mut party).fetched.clone();
    assert_eq!(fetched.iter().map(|(_, url)| url.as_str()).collect::<Vec<_>>(), vec![LIST_URL]);
    let list = r#"{"relays":[{"id":"eu","name":"Europe","url":"wss://eu.relay.example/v1/ws","prefixes":"23456789ABCDEFGHJKMNPQRSTUVWXYZ"}]}"#;
    fixture(&mut party).arrive(Arrival::Got { key: fetched[0].0, body: Some(list.to_owned()) });
    party.pump(1000);
    assert_eq!(fixture(&mut party).fetched.len(), 1);
}

#[test]
fn room_commands_need_a_room_and_a_media_but_never_a_player_or_a_resolver() {
    let mut party = rig(Some(BASE));
    let early = party.call(1000, Request::Play).expect("a call");
    let early_failure = match outcome_of(&party.take_outcomes(), early) {
        Some(Outcome::Failed(error)) => error.code.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(early_failure, "not_in_room");
    create_and_join(&mut party, 1000);
    party.take_outcomes();
    let bare = party.call(1000, Request::Pause).expect("a call");
    let bare_failure = match outcome_of(&party.take_outcomes(), bare) {
        Some(Outcome::Failed(error)) => error.code.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(bare_failure, "invalid_message");
    let media = party.call(1000, Request::SetMedia { media: movie(), reference: "sintel".to_owned(), position_ms: 0 });
    assert_eq!(outcome_of(&party.take_outcomes(), media.expect("a call")), Some(&Outcome::Done));
    assert_eq!(party.unanswerable(), 0);
}

#[test]
fn the_clock_runs_on_across_the_u32_wrap_and_never_back() {
    let mut clock = Monotonic::default();
    assert_eq!(clock.at(u32::MAX - 10), i64::from(u32::MAX - 10));
    assert_eq!(clock.at(5), i64::from(u32::MAX - 10) + 16);
    assert_eq!(clock.at(3), i64::from(u32::MAX - 10) + 16);
    assert_eq!(clock.at(9), i64::from(u32::MAX - 10) + 20);
}

#[test]
fn leaving_at_exit_waits_for_the_close_and_gives_up_after_the_bound() {
    let mut party = rig(Some(BASE));
    let (_, key) = create_and_join(&mut party, 1000);
    let ticks = std::cell::Cell::new(1000u32);
    party.leave_for_exit(|| ticks.get(), || ticks.set(ticks.get() + 100));
    assert!(fixture(&mut party).abandoned, "nobody answered the close");
    assert!(fixture(&mut party).closed.iter().any(|(closed, _)| *closed == key));

    let mut party = rig(Some(BASE));
    let (_, key) = create_and_join(&mut party, 1000);
    fixture(&mut party).arrive(Arrival::Net { key, event: NetEvent::Closed(Some(1000)) });
    party.leave_for_exit(|| 1000, || panic!("the close had its answer already"));
    assert!(!fixture(&mut party).abandoned);
}

#[test]
fn a_resolve_and_a_probe_go_to_the_library_and_only_live_answers_come_back() {
    use super::copies::{Resolution, Via};
    use plx_owp::matching::Candidate;
    use plx_owp::party::{PartyEffect, PartyInput};
    let mut party = rig(Some(BASE));
    let mut inputs = VecDeque::new();
    party.effect(PartyEffect::Resolve { search: 3, media: movie() }, &mut inputs);
    party.effect(PartyEffect::Probe { probe: 4, candidate: "m1:11:101".to_owned() }, &mut inputs);
    assert!(inputs.is_empty(), "{inputs:?}");
    assert_eq!(fixture(&mut party).resolves, vec![((1, 3), movie())]);
    assert_eq!(fixture(&mut party).probes, vec![((1, 4), "m1:11:101".to_owned())]);

    let candidate = Candidate { id: "m1:11:101".to_owned(), reference: "m1:11:101".to_owned(), ..Candidate::default() };
    let found = Resolution { answer: Ok(vec![candidate]), via: Some(Via::Guid), unanswered: 0, parts: Vec::new() };
    let at = party.moment();
    assert_eq!(
        party.answered(Arrival::Resolved { key: (1, 3), resolution: found.clone() }),
        Some(PartyInput::Resolved { at: at.clone(), search: 3, answer: found.answer.clone() })
    );
    assert_eq!(party.answered(Arrival::Resolved { key: (0, 3), resolution: found.clone() }), None, "an earlier party's answer");
    party.effect(PartyEffect::CancelResolve { search: 5 }, &mut inputs);
    assert_eq!(party.answered(Arrival::Resolved { key: (1, 5), resolution: found }), None, "a cancelled search");

    assert_eq!(
        party.answered(Arrival::Probed { key: (1, 4), duration_ms: Some(5000) }),
        Some(PartyInput::Probed { at, probe: 4, duration_ms: Some(5000) })
    );
    party.effect(PartyEffect::CancelProbe { probe: 6 }, &mut inputs);
    assert_eq!(party.answered(Arrival::Probed { key: (1, 6), duration_ms: Some(1) }), None, "a cancelled probe");
    assert!(inputs.is_empty(), "{inputs:?}");
    assert_eq!(party.unanswerable(), 0);
}

mod room_player {
    use super::*;
    use crate::app::watch_party_follow::FollowEffect;
    use crate::app::watch_party_media::{Resolution, Via};
    use crate::app::watch_party_player::{nearest_rate, Observed, PlayerPort, PlayingFile};
    use crate::app::watch_party_seek::{SeekEvent, SEEK_ACCURACY_LIMIT_MS};
    use crate::app::watch_party_tracker::{Expect, Progress};
    use plx_owp::matching::Candidate;
    use plx_owp::message::PlayerState;
    use plx_owp::party::{HostError, PlayerAction, Reads};

    const CHOSEN: &str = "m1:11:101";
    const OFFER: [i32; 7] = [500, 750, 1000, 1250, 1500, 1750, 2000];

    fn joined_guest_text(code: &str, at_ms: i64) -> String {
        format!(
            r#"{{"type":"joined","code":"{code}","you":{{"peerId":"ann","token":"ann-ttttttttttttttttttttttttttttttttttttttt"}},"room":{{"rev":7,"code":"{code}","epoch":2,"phase":"paused","positionMs":60000,"atMs":{at_ms},"rate":1,"control":"host","locked":false,"waitingOn":[],"participants":[{{"peerId":"ben","name":"Ben","client":"Example/1.0","host":true,"connected":true,"player":"ready","match":{{"state":"matched","deltaMs":0}},"offsetMs":0}},{{"peerId":"ann","name":"Ann","client":"PlxNative/0.0.0-test","host":false,"connected":true,"player":"idle","match":null,"offsetMs":0}}]}},"media":{{"kind":"movie","title":"Sintel","year":2010,"durationMs":888000}},"serverTime":{at_ms}}}"#
        )
    }

    fn guest_finding(party: &mut WatchParty, tick: u32, duration_ms: i64) {
        finding(party, tick, duration_ms, false);
    }

    fn finding(party: &mut WatchParty, tick: u32, duration_ms: i64, host: bool) {
        found_arrives(party, tick, duration_ms, host, Vec::new());
        party.pump(tick);
    }

    fn choice_arrives(party: &mut WatchParty, tick: u32) {
        found_arrives(party, tick, 888_000, false, Vec::new());
    }

    fn versions_arrive(party: &mut WatchParty, tick: u32) {
        found_arrives(party, tick, 888_000, false, vec![(CHOSEN.to_owned(), vec![1011]), ("m1:11:102".to_owned(), vec![1022])]);
    }

    fn found_arrives(party: &mut WatchParty, tick: u32, duration_ms: i64, host: bool, parts: Vec<(String, Vec<i64>)>) {
        party.call(tick, Request::Join { code: "K7MQ2X".to_owned(), create: false }).expect("a started party takes calls");
        let (key, url) = fixture(party).opened.last().expect("join opens a connection").clone();
        fixture(party).arrive(Arrival::Net { key, event: NetEvent::Opened });
        party.pump(tick);
        let mut joined = joined_guest_text(&code_on(&url), 1_000_000);
        if host {
            joined = joined
                .replace(r#""client":"Example/1.0","host":true"#, r#""client":"Example/1.0","host":false"#)
                .replace(r#""client":"PlxNative/0.0.0-test","host":false"#, r#""client":"PlxNative/0.0.0-test","host":true"#);
        }
        fixture(party).arrive(Arrival::Net { key, event: NetEvent::Text(joined) });
        party.pump(tick);
        let (search, _) = fixture(party).resolves.last().expect("a room with media is resolved").clone();
        let candidate = Candidate { id: CHOSEN.to_owned(), reference: CHOSEN.to_owned(), duration_ms: Some(duration_ms), ..Candidate::default() };
        let resolution = Resolution { answer: Ok(vec![candidate]), via: Some(Via::Guid), unanswered: 0, parts };
        fixture(party).arrive(Arrival::Resolved { key: search, resolution });
    }

    fn guest_with_choice(party: &mut WatchParty, tick: u32) {
        guest_finding(party, tick, 888_000);
        let choice = party.state().and_then(|state| state.choice.as_ref()).map(|choice| choice.reference.clone());
        assert_eq!(choice.as_deref(), Some(CHOSEN));
    }

    fn promote(party: &mut WatchParty, tick: u32, player: &mut FakePlayer) {
        let (key, url) = fixture(party).opened.last().expect("joined").clone();
        let code = code_on(&url);
        let room = format!(
            r#"{{"type":"room","rev":8,"code":"{code}","epoch":2,"phase":"paused","positionMs":60000,"atMs":1000000,"rate":1,"control":"host","locked":false,"waitingOn":[],"participants":[{{"peerId":"ben","name":"Ben","client":"Example/1.0","host":false,"connected":true,"player":"ready","match":{{"state":"matched","deltaMs":0}},"offsetMs":0}},{{"peerId":"ann","name":"Ann","client":"PlxNative/0.0.0-test","host":true,"connected":true,"player":"idle","match":null,"offsetMs":0}}]}}"#
        );
        fixture(party).arrive(Arrival::Net { key, event: NetEvent::Text(room) });
        party.pump_with(tick, player);
        assert_eq!(party.seat(), Seat::Host);
    }

    fn room_update(party: &mut WatchParty, rev: u32, phase: &str, rate: &str, at_ms: i64) {
        let (key, url) = fixture(party).opened.last().expect("joined").clone();
        let code = code_on(&url);
        let room = format!(
            r#"{{"type":"room","rev":{rev},"code":"{code}","epoch":2,"phase":"{phase}","positionMs":60000,"atMs":{at_ms},"rate":{rate},"control":"everyone","locked":false,"waitingOn":[],"participants":[{{"peerId":"ben","name":"Ben","client":"Example/1.0","host":true,"connected":true,"player":"ready","match":{{"state":"matched","deltaMs":0}},"offsetMs":0}},{{"peerId":"ann","name":"Ann","client":"PlxNative/0.0.0-test","host":false,"connected":true,"player":"idle","match":null,"offsetMs":0}}]}}"#
        );
        fixture(party).arrive(Arrival::Net { key, event: NetEvent::Text(room) });
    }

    fn sped(player: &FakePlayer, rate: f64) -> usize {
        player.runs.iter().filter(|action| **action == PlayerAction::SetRate { rate }).count()
    }

    struct FakePlayer {
        file: Option<PlayingFile>,
        progress: Progress,
        position_ms: i64,
        runs: Vec<PlayerAction>,
        refuse: bool,
        in_player: bool,
        speeds: bool,
        keyframe_ms: Option<i64>,
        frame_shown: bool,
        seeds_target: bool,
        shows_in: Option<(u32, i64)>,
        gives_up: bool,
        seeks_abandoned: u32,
    }

    impl FakePlayer {
        fn present_after_pump(&mut self) {
            self.shows_in = match self.shows_in.take() {
                Some((0, landed_ms)) => {
                    self.position_ms = landed_ms;
                    self.frame_shown = true;
                    None
                }
                Some((pumps, landed_ms)) => Some((pumps - 1, landed_ms)),
                None => None,
            };
        }

        fn on(machine: &str, rating_key: &str) -> FakePlayer {
            FakePlayer {
                file: Some(PlayingFile { machine: machine.to_owned(), rating_key: rating_key.to_owned(), part_id: 1011 }),
                in_player: true,
                progress: Progress { settled: true, paused: false, rate_permille: Some(1000) },
                position_ms: 60_000,
                runs: Vec::new(),
                refuse: false,
                speeds: true,
                keyframe_ms: None,
                frame_shown: true,
                seeds_target: false,
                shows_in: None,
                gives_up: false,
                seeks_abandoned: 0,
            }
        }
    }

    impl PlayerPort for FakePlayer {
        fn file(&self) -> Option<PlayingFile> {
            self.file.clone()
        }

        fn observe(&self) -> Observed {
            Observed {
                reads: Reads {
                    position_ms: self.position_ms,
                    paused: self.progress.paused,
                    buffering: !self.progress.settled,
                    duration_ms: Some(888_000),
                    first_frame_shown: self.frame_shown,
                    seek_accuracy_ms: 0,
                },
                progress: self.progress,
            }
        }

        fn seeks_abandoned(&self) -> u32 {
            self.seeks_abandoned
        }

        fn run(&mut self, action: PlayerAction) -> Result<Option<Expect>, HostError> {
            self.runs.push(action);
            if self.refuse {
                return Err(HostError::new("refused"));
            }
            if let (PlayerAction::Seek { .. }, true) = (action, self.gives_up) {
                self.seeks_abandoned += 1;
            } else if let (PlayerAction::Seek { position_ms }, Some(keyframe_ms)) = (action, self.keyframe_ms) {
                let landed_ms = position_ms - position_ms.rem_euclid(keyframe_ms);
                if self.seeds_target {
                    self.position_ms = position_ms;
                    self.frame_shown = false;
                    self.shows_in = Some((2, landed_ms));
                } else {
                    self.position_ms = landed_ms;
                }
            }
            Ok(match action {
                PlayerAction::Play => Some(Expect::Unpaused),
                PlayerAction::Pause => Some(Expect::Paused),
                PlayerAction::Seek { .. } => Some(Expect::Settled),
                PlayerAction::SetRate { rate } => match nearest_rate(&OFFER, rate) {
                    Some(permille) if Some(permille) == self.progress.rate_permille => None,
                    Some(permille) => Some(Expect::Rate(permille)),
                    None => return Err(HostError::new("no speed")),
                },
            })
        }

        fn can_set_rate(&self) -> bool {
            self.speeds
        }

        fn in_player(&self) -> bool {
            self.in_player
        }
    }

    #[test]
    fn a_player_on_the_chosen_copy_is_attached_once_and_detached_when_it_closes() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        assert_eq!(party.moment().player, None);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        assert_eq!(party.attached.as_ref().map(|attached| attached.player), Some(1));
        assert_eq!(party.moment().player.map(|reads| reads.position_ms), Some(60_000));
        assert_ne!(party.state().map(|state| state.player), Some(PlayerState::Idle));
        party.pump_with(1200, &mut player);
        assert_eq!(party.players, 1, "a player still on its file is not attached again");
        player.file = None;
        party.pump_with(1300, &mut player);
        assert!(party.attached.is_none());
        assert_eq!(party.moment().player, None);
        assert_eq!(party.state().map(|state| state.player), Some(PlayerState::Idle));
    }

    #[test]
    fn the_end_of_the_room_detaches_the_player_and_nothing_attaches_again() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        assert!(party.attached.is_some());
        party.leave(1200);
        for tick in [1300, 1400] {
            party.pump_with(tick, &mut player);
            assert!(party.attached.is_none(), "{tick}");
        }
        assert_eq!(party.moment().player, None);
    }

    #[test]
    fn a_guest_made_host_keeps_the_room_s_media_and_shares_only_what_it_opens_next() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        promote(&mut party, 1200, &mut player);
        party.pump_with(1300, &mut player);
        assert!(fixture(&mut party).describes.is_empty(), "the room's own copy is not shared again");
        assert_eq!(party.hosting.as_ref().map(|hosting| hosting.reference.as_str()), Some(CHOSEN));
        assert!(party.attached.is_some());

        let mut elsewhere = rig(Some(BASE));
        guest_with_choice(&mut elsewhere, 1000);
        let mut other = FakePlayer::on("m1", "12");
        elsewhere.pump_with(1100, &mut other);
        promote(&mut elsewhere, 1200, &mut other);
        elsewhere.pump_with(1300, &mut other);
        assert!(fixture(&mut elsewhere).describes.is_empty(), "a file on screen when made host is not shared");
        elsewhere.pump_with(1400, &mut FakePlayer::on("m1", "13"));
        assert_eq!(fixture(&mut elsewhere).describes.len(), 1, "the next file it opens is");
    }

    fn closed(party: &mut WatchParty, reason: &str) {
        let (key, _) = fixture(party).opened.last().expect("joined").clone();
        let closed = format!(r#"{{"type":"closed","reason":"{reason}"}}"#);
        fixture(party).arrive(Arrival::Net { key, event: NetEvent::Text(closed) });
    }

    #[test]
    fn a_room_that_ends_while_away_is_gone_until_the_next_request() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        assert!(party.attached.is_some());
        assert!(party.view(1100).attached);
        party.background(1200);
        closed(&mut party, "ended");
        party.pump_with(1300, &mut player);
        party.drain_feed();
        party.foreground(1400);
        party.pump_with(1400, &mut player);
        party.drain_feed();
        let view = party.view(1400);
        assert!(view.gone && !view.attached, "{view:?}");
        party.ask(1500, plx_appkit::watch_party::Asked::Leave, Request::Leave);
        assert!(!party.view(1500).gone, "a request answers it");
    }

    #[test]
    fn a_room_that_ends_after_the_return_is_not_gone() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        party.background(1200);
        party.foreground(1300);
        party.pump_with(1400, &mut player);
        party.drain_feed();
        assert!(party.attached.is_some(), "the parked session attaches again");
        closed(&mut party, "ended");
        party.pump_with(1500, &mut player);
        party.drain_feed();
        assert!(!party.view(1500).gone);
    }

    #[test]
    fn a_new_host_is_a_line_and_the_first_one_is_not() {
        use plx_appkit::watch_party::LineKind;
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        party.drain_feed();
        assert_eq!(party.view(1100).line, None, "Ben hosted from the start");
        promote(&mut party, 1200, &mut player);
        party.drain_feed();
        let line = party.view(1200).line.expect("a line");
        assert_eq!((line.kind, line.by.as_deref()), (LineKind::Host { you: true }, Some("Ann")));
    }

    #[test]
    fn a_file_left_unshared_is_shared_once_it_is_opened_again() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut other = FakePlayer::on("m1", "12");
        party.pump_with(1100, &mut other);
        promote(&mut party, 1200, &mut other);
        party.pump_with(1300, &mut other);
        assert!(fixture(&mut party).describes.is_empty(), "a file on screen when made host is not shared");
        other.file = None;
        other.in_player = false;
        party.pump_with(1400, &mut other);
        party.pump_with(1500, &mut FakePlayer::on("m1", "12"));
        assert_eq!(fixture(&mut party).describes.len(), 1, "closed and opened again, it is");
    }

    #[test]
    fn a_player_on_another_file_or_in_a_room_without_a_choice_is_never_attached() {
        let mut host = rig(Some(BASE));
        create_and_join(&mut host, 1000);
        host.pump_with(1100, &mut FakePlayer::on("m1", "11"));
        assert!(host.attached.is_none(), "no media, no choice");

        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        for (machine, rating_key) in [("m1", "12"), ("m2", "11")] {
            party.pump_with(1100, &mut FakePlayer::on(machine, rating_key));
            assert!(party.attached.is_none(), "{machine} {rating_key}");
        }
    }

    #[test]
    fn a_room_command_runs_on_the_attached_player_and_finishes_when_its_reads_confirm_it() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        assert_eq!(player.runs.first(), Some(&PlayerAction::SetRate { rate: 1.0 }), "the runtime sets the room's speed on attaching");
        let attached = party.attached.as_ref().map(|attached| attached.player).expect("attached");
        party.commands.push((904, attached, PlayerAction::Pause));
        party.pump_with(1140, &mut player);
        assert_eq!(player.runs.last(), Some(&PlayerAction::Pause));
        assert_eq!(party.tracker.running(), Some(904));
        for tick in 1..=50 {
            party.pump_with(1140 + tick * 40, &mut player);
            assert_eq!(party.tracker.running(), Some(904), "no read confirms the pause yet");
        }
        player.progress.paused = true;
        party.pump_with(3200, &mut player);
        assert_ne!(party.tracker.running(), Some(904));
    }

    #[test]
    fn a_command_for_no_attached_player_or_one_the_player_refuses_ends_at_once() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        party.commands.push((901, 99, PlayerAction::Pause));
        let mut player = FakePlayer::on("m1", "12");
        party.pump_with(1100, &mut player);
        assert_eq!(party.unanswerable(), 1);
        assert!(player.runs.is_empty());

        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        party.pump_with(1200, &mut player);
        player.refuse = true;
        let attached = party.attached.as_ref().map(|attached| attached.player).expect("attached");
        party.commands.push((902, attached, PlayerAction::Seek { position_ms: 1_000 }));
        party.pump_with(1300, &mut player);
        assert_eq!(player.runs.last(), Some(&PlayerAction::Seek { position_ms: 1_000 }));
        assert_ne!(party.tracker.running(), Some(902), "a refusal is not tracked");
    }

    #[test]
    fn the_launch_is_the_chosen_copy_and_its_version_at_the_room_position() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let launch = Launch { machine: "m1".to_owned(), rating_key: "11".to_owned(), version: 101, resume_ns: None };
        assert_eq!(party.launch(1100), Some(launch.clone()), "the room clock is not known yet");
        assert_eq!(party.launch(1200), Some(launch), "asked again, the same copy");
        assert_eq!(party.view(1200).chosen_key.as_deref(), Some("11"), "the view names the copy a press would play");
        let mut alone = rig(Some(BASE));
        assert_eq!(alone.launch(1100), None, "no room, no choice");
        assert_eq!(alone.view(1100).chosen_key, None);
    }

    #[test]
    fn a_copy_of_another_length_is_named_while_it_is_offered() {
        let mut party = rig(Some(BASE));
        guest_finding(&mut party, 1000, 868_000);
        assert!(party.state().is_some_and(|state| state.choice.is_none() && state.mismatch.is_some()), "offered, not chosen");
        assert_eq!(party.view(1000).chosen_key.as_deref(), Some("11"), "Play anyway would play this copy");
    }

    #[test]
    fn a_seek_is_timed_from_its_command_to_the_reads_that_confirm_it() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        let attached = party.attached.as_ref().map(|attached| attached.player).expect("attached");
        party.commands.push((901, attached, PlayerAction::Seek { position_ms: 70_000 }));
        player.progress.settled = false;
        party.pump_with(1200, &mut player);
        assert_eq!(player.runs.last(), Some(&PlayerAction::Seek { position_ms: 70_000 }), "nothing measured yet");
        party.pump_with(2500, &mut player);
        player.progress.settled = true;
        party.pump_with(3200, &mut player);
        assert_eq!(party.landing_ms, 2000);
    }

    #[test]
    fn the_lead_is_the_landing_at_the_room_speed_less_the_sdk_lead_and_stops_at_the_end_margin() {
        assert_eq!(ahead_ms(70_000, 2000, 1.0, Some(888_000)), 71_750);
        assert_eq!(ahead_ms(70_000, 2000, 2.0, Some(888_000)), 73_750, "the room covers twice the landing at 2x");
        assert_eq!(ahead_ms(70_000, 2000, 0.5, Some(888_000)), 70_750);
        assert_eq!(ahead_ms(70_000, 100, 1.0, Some(888_000)), 70_000, "a landing under the SDK's lead adds nothing");
        assert_eq!(ahead_ms(886_000, 2000, 1.0, Some(888_000)), 887_000, "the 888 s file stops 1 s short");
        assert_eq!(ahead_ms(887_500, 2000, 1.0, Some(888_000)), 887_500, "never behind the asked position");
        assert_eq!(ahead_ms(70_000, 2000, 1.0, None), 71_750);
    }

    fn clocked(party: &mut WatchParty, tick: u32) {
        let (key, _) = fixture(party).opened.last().expect("joined").clone();
        let pong = r#"{"type":"pong","id":1,"serverTime":1000000}"#.to_owned();
        fixture(party).arrive(Arrival::Net { key, event: NetEvent::Text(pong) });
        party.pump(tick);
    }

    fn last_seek(player: &FakePlayer) -> Option<i64> {
        player.runs.iter().rev().find_map(|action| match action {
            PlayerAction::Seek { position_ms } => Some(*position_ms),
            PlayerAction::Play | PlayerAction::Pause | PlayerAction::SetRate { .. } => None,
        })
    }

    fn playing_from(party: &mut WatchParty, player: &mut FakePlayer, rev: u32, rate: &str) {
        room_update(party, rev, "playing", rate, 1_000_200);
        party.pump_with(1200, player);
    }

    #[test]
    fn a_seek_the_sdk_runs_while_the_room_plays_is_led_even_from_a_paused_player() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        party.pump_with(1100, &mut player);
        party.landing_ms = 2000;
        player.position_ms = 57_000;
        playing_from(&mut party, &mut player, 8, "1");
        let room_ms = party.state().and_then(|state| state.room_position_ms(1200)).expect("clocked");
        assert_eq!(last_seek(&player), Some(room_ms + 2000), "{:?}", player.runs);
    }

    #[test]
    fn a_seek_while_the_room_waits_lands_where_it_was_asked() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        player.position_ms = 58_000;
        party.landing_ms = 2000;
        party.pump_with(1100, &mut player);
        assert_eq!(last_seek(&player), Some(60_000), "the paused room holds at 60 s: {:?}", player.runs);
    }

    #[test]
    fn the_viewer_s_own_seek_is_never_led_since_the_room_waits_there() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        party.pump_with(1100, &mut player);
        party.landing_ms = 2000;
        playing_from(&mut party, &mut player, 8, "1");
        assert!(party.route(1220, Press::Seek { position_ns: 70_000_000_000 }), "pressed while the play runs");
        player.progress.paused = false;
        party.pump_with(1250, &mut player);
        assert_eq!(last_seek(&player), Some(70_000), "queued behind the play: {:?}", player.runs);
        party.pump_with(1300, &mut player);
        assert!(party.route(1350, Press::Seek { position_ns: 80_000_000_000 }));
        party.pump_with(1350, &mut player);
        assert_eq!(player.runs.last(), Some(&PlayerAction::Seek { position_ms: 80_000 }), "{:?}", player.runs);
    }

    #[test]
    fn a_detach_forgets_a_viewer_seek_the_lane_dropped() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        party.pump_with(1100, &mut player);
        playing_from(&mut party, &mut player, 8, "1");
        assert!(party.route(1220, Press::Pause), "queued behind the play");
        assert!(party.route(1230, Press::Seek { position_ns: 70_000_000_000 }), "queued behind the pause");
        player.file = None;
        party.pump_with(1250, &mut player);
        assert!(party.pressed.is_empty(), "the release dropped the seek: {:?}", party.pressed);
    }

    #[test]
    fn a_seek_while_the_viewer_s_offset_still_holds_the_player_is_not_led() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        party.call(1050, Request::SetOffset { offset_ms: -70_000 });
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        player.position_ms = 5_000;
        party.pump_with(1100, &mut player);
        playing_from(&mut party, &mut player, 8, "1");
        party.landing_ms = 2000;
        for tick in (1300..=3600).step_by(100) {
            party.pump_with(tick, &mut player);
        }
        let seeks: Vec<i64> = player.runs.iter().filter_map(|action| match action {
            PlayerAction::Seek { position_ms } => Some(*position_ms),
            PlayerAction::Play | PlayerAction::Pause | PlayerAction::SetRate { .. } => None,
        }).collect();
        assert!(!seeks.is_empty() && seeks.iter().all(|ms| *ms == 0), "the room is 10 s before this file starts: {seeks:?}");
    }

    #[test]
    fn a_speed_reload_is_timed_apart_from_seeks_and_leads_the_next_speed_change() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        party.pump_with(1100, &mut player);
        playing_from(&mut party, &mut player, 8, "1");
        player.progress.paused = false;
        party.pump_with(1250, &mut player);
        party.landing_ms = 600;
        room_update(&mut party, 9, "playing", "1.5", 1_000_300);
        party.pump_with(1300, &mut player);
        party.pump_with(1350, &mut player);
        assert_eq!(sped(&player, 1.5), 1);
        player.progress.settled = false;
        party.pump_with(2000, &mut player);
        assert_eq!(party.rate_landing_ms, None, "still reloading");
        player.progress.settled = true;
        party.pump_with(3950, &mut player);
        assert_eq!(party.rate_landing_ms, Some(2600));
        for tick in [4000, 4050] {
            party.pump_with(tick, &mut player);
        }
        room_update(&mut party, 10, "playing", "2", 1_003_100);
        party.pump_with(4100, &mut player);
        party.pump_with(4150, &mut player);
        let room_ms = party.state().and_then(|state| state.room_position_ms(4150)).expect("clocked");
        let at = player.runs.iter().rposition(|action| *action == PlayerAction::SetRate { rate: 2.0 }).expect("the room speed was set");
        assert_eq!(player.runs.get(at + 1), Some(&PlayerAction::Seek { position_ms: room_ms + 250 + 2600 * 2 - 250 }), "{:?}", player.runs);
    }

    #[test]
    fn a_speed_reload_cut_short_or_out_of_time_is_not_a_landing() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        party.pump_with(1100, &mut player);
        playing_from(&mut party, &mut player, 8, "1");
        player.progress.paused = false;
        party.pump_with(1250, &mut player);
        room_update(&mut party, 9, "playing", "1.5", 1_000_300);
        party.pump_with(1300, &mut player);
        party.pump_with(1350, &mut player);
        player.progress.settled = false;
        party.pump_with(11_400, &mut player);
        player.progress.settled = true;
        party.pump_with(11_450, &mut player);
        assert_eq!(party.rate_landing_ms, None, "past the 10 s limit");

        room_update(&mut party, 10, "playing", "2", 1_010_500);
        party.pump_with(11_500, &mut player);
        party.pump_with(11_550, &mut player);
        assert_eq!(sped(&player, 2.0), 1);
        player.progress.settled = false;
        let file = player.file.take();
        party.pump_with(11_600, &mut player);
        player.file = file;
        player.progress.settled = true;
        party.pump_with(11_700, &mut player);
        assert_eq!(party.rate_landing_ms, None, "the file closed under it");
    }

    #[test]
    fn a_room_speed_change_while_it_plays_reloads_once_at_the_room_position() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        party.pump_with(1100, &mut player);
        party.landing_ms = 2000;
        playing_from(&mut party, &mut player, 8, "1");
        player.progress.paused = false;
        party.pump_with(1250, &mut player);
        party.call(1260, Request::SetOffset { offset_ms: 400 });
        room_update(&mut party, 9, "playing", "1.5", 1_000_300);
        party.pump_with(1300, &mut player);
        party.pump_with(1350, &mut player);
        let room_ms = party.state().and_then(|state| state.room_position_ms(1350)).expect("clocked");
        let tail = &player.runs[player.runs.len() - 2..];
        let at_ms = room_ms + 400 + 3000;
        assert_eq!(tail, [PlayerAction::SetRate { rate: 1.5 }, PlayerAction::Seek { position_ms: at_ms }], "{:?}", player.runs);
    }

    #[test]
    fn a_seek_cut_short_or_out_of_time_is_not_a_landing() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        let attached = party.attached.as_ref().map(|attached| attached.player).expect("attached");
        party.commands.push((901, attached, PlayerAction::Seek { position_ms: 70_000 }));
        player.progress.settled = false;
        party.pump_with(1200, &mut player);
        party.pump_with(11_300, &mut player);
        assert_eq!(party.landing_ms, 0, "the 10 s limit closed it");
        assert_eq!(party.seek.accuracy_ms(), 0, "nor is its miss measured");

        party.commands.push((902, attached, PlayerAction::Seek { position_ms: 70_000 }));
        party.pump_with(11_400, &mut player);
        player.file = None;
        party.pump_with(13_400, &mut player);
        assert_eq!(party.landing_ms, 0, "the file closed under it");
    }

    fn accuracy_after(party: &mut WatchParty, target_ms: i64, landed_ms: i64) -> Option<i64> {
        party.measure(SeekEvent::Started { cmd: 1, now_ms: party.now_ms, target_ms, seeks_abandoned: 0 });
        if let Some(reads) = party.reads.as_mut() {
            reads.position_ms = landed_ms;
        }
        party.measure(SeekEvent::Done { cmd: 1, now_ms: party.now_ms, shown_at_ms: party.shown_at_ms() });
        party.moment().player.map(|reads| reads.seek_accuracy_ms)
    }

    #[test]
    fn the_seek_accuracy_is_the_worst_miss_on_the_file_up_to_the_limit() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        assert_eq!(party.moment().player.map(|reads| reads.seek_accuracy_ms), Some(0), "nothing measured yet");
        assert_eq!(accuracy_after(&mut party, 64_000, 64_000), Some(0), "an exact landing");
        assert_eq!(accuracy_after(&mut party, 64_000, 65_500), Some(1500), "a late landing counts like an early one");
        assert_eq!(accuracy_after(&mut party, 70_000, 66_000), Some(4000));
        assert_eq!(accuracy_after(&mut party, 80_000, 79_500), Some(4000), "the worst miss stays");
        assert_eq!(accuracy_after(&mut party, 200_000, 100_000), Some(SEEK_ACCURACY_LIMIT_MS));
        player.position_ms = 1000;
        party.pump_with(1200, &mut player);
        assert_eq!(party.moment().player.map(|reads| reads.seek_accuracy_ms), Some(SEEK_ACCURACY_LIMIT_MS), "each read keeps it");
    }

    #[test]
    fn another_file_starts_again_from_an_exact_seek() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        assert_eq!(accuracy_after(&mut party, 70_000, 66_000), Some(4000));
        let file = player.file.take();
        party.pump_with(1200, &mut player);
        assert_eq!(party.seek.accuracy_ms(), 0, "detached with its file");
        player.file = file;
        party.pump_with(1300, &mut player);
        assert!(party.attached.is_some(), "attached again");
        assert_eq!(party.moment().player.map(|reads| reads.seek_accuracy_ms), Some(0));
    }

    #[test]
    fn a_landing_still_waiting_for_its_picture_is_not_measured_on_the_next_file() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        party.measure(SeekEvent::Started { cmd: 900, now_ms: 1100, target_ms: 60_000, seeks_abandoned: 0 });
        party.measure(SeekEvent::Done { cmd: 900, now_ms: 1100, shown_at_ms: None });
        player.frame_shown = false;
        let file = player.file.take();
        party.pump_with(1200, &mut player);
        player.file = file;
        player.frame_shown = true;
        player.position_ms = 20_000;
        party.pump_with(1300, &mut player);
        assert!(party.attached.is_some(), "attached again");
        assert_eq!(party.seek.accuracy_ms(), 0, "the old file's target is not measured on this one");
    }

    #[test]
    fn a_newer_seek_drops_the_landing_still_waiting_for_its_picture() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        let attached = party.attached.as_ref().map(|attached| attached.player).expect("attached");
        party.measure(SeekEvent::Started { cmd: 900, now_ms: 1100, target_ms: 60_000, seeks_abandoned: 0 });
        party.measure(SeekEvent::Done { cmd: 900, now_ms: 1100, shown_at_ms: None });
        player.frame_shown = false;
        player.progress.settled = false;
        party.commands.push((901, attached, PlayerAction::Seek { position_ms: 120_000 }));
        party.pump_with(1200, &mut player);
        player.position_ms = 120_000;
        player.frame_shown = true;
        party.pump_with(1300, &mut player);
        assert_eq!(party.seek.accuracy_ms(), 0, "the old target is not measured against the new seek's position");
    }

    fn paused_room_on_keyframes(seeds_target: bool) -> (WatchParty, FakePlayer) {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        player.position_ms = 50_000;
        player.keyframe_ms = Some(7000);
        player.seeds_target = seeds_target;
        for tick in (1100..=12_000).step_by(100) {
            party.pump_with(tick, &mut player);
            player.present_after_pump();
        }
        (party, player)
    }

    #[test]
    fn a_paused_room_seeks_a_keyframe_player_once_and_then_counts_it_ready() {
        let (party, player) = paused_room_on_keyframes(false);
        let seeks = player.runs.iter().filter(|action| matches!(action, PlayerAction::Seek { .. })).count();
        assert_eq!(seeks, 1, "the room holds at 60 s and the keyframe is at 56 s: {:?}", player.runs);
        assert_eq!(player.position_ms, 56_000);
        assert_eq!(party.state().map(|state| state.player), Some(PlayerState::Ready));
    }

    #[test]
    fn a_reload_that_reads_its_target_until_its_picture_shows_is_measured_at_the_picture() {
        let (party, player) = paused_room_on_keyframes(true);
        let seeks = player.runs.iter().filter(|action| matches!(action, PlayerAction::Seek { .. })).count();
        assert_eq!(seeks, 1, "the landing read 60 s, the picture 56 s: {:?}", player.runs);
        assert_eq!((player.position_ms, player.frame_shown), (56_000, true));
        assert_eq!(party.seek.accuracy_ms(), 4000);
        assert_eq!(party.state().map(|state| state.player), Some(PlayerState::Ready));
    }

    #[test]
    fn a_seek_the_player_gave_up_on_is_not_measured_and_the_room_seeks_again() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        clocked(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.progress.paused = true;
        player.position_ms = 50_000;
        player.gives_up = true;
        for tick in (1100..=6_000).step_by(100) {
            party.pump_with(tick, &mut player);
        }
        let seeks = player.runs.iter().filter(|action| matches!(action, PlayerAction::Seek { .. })).count();
        assert!(seeks >= 2, "a seek given up on is tried again: {:?}", player.runs);
        assert_eq!((player.position_ms, party.seek.accuracy_ms()), (50_000, 0), "the old picture is no landing");
        player.gives_up = false;
        player.keyframe_ms = Some(7000);
        for tick in (6_100..=12_000).step_by(100) {
            party.pump_with(tick, &mut player);
        }
        assert_eq!((player.position_ms, party.seek.accuracy_ms()), (56_000, 4000));
        assert_eq!(party.state().map(|state| state.player), Some(PlayerState::Ready));
    }

    #[test]
    fn a_refused_room_speed_is_tried_again_and_said_once() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        player.refuse = true;
        room_update(&mut party, 8, "paused", "1.5", 1_000_000);
        party.pump_with(1200, &mut player);
        party.pump_with(1300, &mut player);
        assert_eq!(sped(&player, 1.5), 1);
        assert_eq!(party.room_rate_set, None, "a refusal latches nothing");
        player.refuse = false;
        party.pump_with(1400, &mut player);
        party.pump_with(1500, &mut player);
        assert_eq!(sped(&player, 1.5), 2, "and is asked again: {:?}", player.runs);
        assert_eq!(party.room_rate_set, Some(1.5));
        party.pump_with(1600, &mut player);
        assert_eq!(sped(&player, 1.5), 2, "once taken it is not asked again");
    }

    #[test]
    fn the_room_speed_is_set_once_when_it_changes_and_never_under_a_running_command() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        party.pump_with(1100, &mut player);
        let attached = party.attached.as_ref().map(|attached| attached.player).expect("attached");
        party.commands.push((901, attached, PlayerAction::Seek { position_ms: 70_000 }));
        player.progress.settled = false;
        party.pump_with(1200, &mut player);
        room_update(&mut party, 8, "paused", "1.5", 1_000_000);
        party.pump_with(1300, &mut player);
        party.pump_with(1400, &mut player);
        assert_eq!(sped(&player, 1.5), 0, "a seek is reloading");
        player.progress.settled = true;
        party.pump_with(1500, &mut player);
        party.pump_with(1600, &mut player);
        assert_eq!(sped(&player, 1.5), 1);
        room_update(&mut party, 9, "paused", "1", 1_000_000);
        party.pump_with(1700, &mut player);
        party.pump_with(1800, &mut player);
        assert_eq!(sped(&player, 1.0), 2, "once on attaching and once on the change back");
        room_update(&mut party, 10, "paused", "1.5", 1_000_000);
        party.pump_with(1900, &mut player);
        party.pump_with(2000, &mut player);
        let file = player.file.take();
        party.pump_with(2100, &mut player);
        player.file = file;
        party.pump_with(2200, &mut player);
        assert_eq!(sped(&player, 1.5), 3, "a new attachment sets the room speed again");

        let mut fixed = rig(Some(BASE));
        guest_with_choice(&mut fixed, 1000);
        let mut plain = FakePlayer::on("m1", "11");
        plain.speeds = false;
        fixed.pump_with(1100, &mut plain);
        room_update(&mut fixed, 8, "paused", "1.5", 1_000_000);
        fixed.pump_with(1200, &mut plain);
        fixed.pump_with(1300, &mut plain);
        assert!(plain.runs.is_empty(), "a playback with no speeds is not asked: {:?}", plain.runs);
    }

    #[test]
    fn drift_is_followed_by_seeking_and_never_by_nudging_the_speed() {
        let mut party = rig(Some(BASE));
        guest_with_choice(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        player.position_ms = 58_500;
        player.progress.paused = true;
        party.pump_with(1100, &mut player);
        let (key, _) = fixture(&mut party).opened.last().expect("joined").clone();
        let pong = r#"{"type":"pong","id":1,"serverTime":1000000}"#.to_owned();
        fixture(&mut party).arrive(Arrival::Net { key, event: NetEvent::Text(pong) });
        party.pump_with(1150, &mut player);
        party.pump_with(1200, &mut player);
        room_update(&mut party, 8, "playing", "1", 1_000_000);
        for tick in [1300, 1400, 1500] {
            party.pump_with(tick, &mut player);
        }
        assert!(player.runs.iter().any(|action| matches!(action, PlayerAction::Seek { .. })), "{:?}", player.runs);
        let nudged = player.runs.iter().any(|action| matches!(action, PlayerAction::SetRate { rate } if (rate - 1.0).abs() > 0.001));
        assert!(!nudged, "{:?}", player.runs);
    }

    #[test]
    fn a_speed_rounds_to_the_nearest_one_the_player_offers() {
        for (rate, permille) in [(0.96, 1000), (1.04, 1000), (1.5, 1500), (1.44, 1500), (0.3, 500), (2.5, 2000), (1.0, 1000), (1.13, 1250), (0.63, 750)] {
            assert_eq!(nearest_rate(&OFFER, rate), Some(permille), "{rate}");
        }
        assert_eq!(nearest_rate(&[], 1.5), None);
    }

    const NEXT: &str = "m1:12:102";

    fn away() -> FakePlayer {
        FakePlayer { file: None, in_player: false, ..FakePlayer::on("m1", "11") }
    }

    fn following(party: &mut WatchParty, tick: u32, player: &mut FakePlayer) -> Vec<FollowEffect> {
        party.pump_with(tick, player);
        party.take_following()
    }

    fn new_epoch(party: &mut WatchParty, media: &str) {
        let (key, url) = fixture(party).opened.last().expect("joined").clone();
        let code = code_on(&url);
        let room = format!(
            r#"{{"type":"room","rev":8,"code":"{code}","epoch":3,"phase":"paused","positionMs":0,"atMs":1000000,"rate":1,"control":"host","locked":false,"waitingOn":[],"participants":[{{"peerId":"ben","name":"Ben","client":"Example/1.0","host":true,"connected":true,"player":"idle","match":null,"offsetMs":0}},{{"peerId":"ann","name":"Ann","client":"PlxNative/0.0.0-test","host":false,"connected":true,"player":"idle","match":null,"offsetMs":0}}],"media":{media}}}"#
        );
        fixture(party).arrive(Arrival::Net { key, event: NetEvent::Text(room) });
    }

    #[test]
    fn a_guest_away_from_the_room_s_choice_opens_it_once() {
        let mut party = rig(Some(BASE));
        choice_arrives(&mut party, 1000);
        let mut player = away();
        assert_eq!(following(&mut party, 1100, &mut player), [FollowEffect::Open]);
        for tick in 0..100 {
            assert_eq!(following(&mut party, 1200 + tick, &mut player), [], "a copy that did not open is not asked for again");
        }
        let mut on_it = rig(Some(BASE));
        choice_arrives(&mut on_it, 1000);
        assert_eq!(following(&mut on_it, 1100, &mut FakePlayer::on("m1", "11")), [], "a player already on the copy");
    }

    #[test]
    fn a_guest_on_another_version_of_the_title_opens_the_chosen_one_and_is_not_attached_meanwhile() {
        let mut party = rig(Some(BASE));
        versions_arrive(&mut party, 1000);
        let other = PlayingFile { machine: "m1".to_owned(), rating_key: "11".to_owned(), part_id: 1022 };
        let mut player = FakePlayer { file: Some(other), ..FakePlayer::on("m1", "11") };
        assert_eq!(following(&mut party, 1100, &mut player), [FollowEffect::Open]);
        assert_eq!(following(&mut party, 1200, &mut player), []);
        assert!(party.attached.is_none(), "another version is not the room's copy");
        let mut chosen = rig(Some(BASE));
        versions_arrive(&mut chosen, 1000);
        let mut player = FakePlayer::on("m1", "11");
        assert_eq!(following(&mut chosen, 1100, &mut player), [], "the chosen version is not opened again");
        assert_eq!(following(&mut chosen, 1200, &mut player), []);
        assert!(chosen.attached.is_some(), "the chosen version attaches");
    }

    #[test]
    fn a_host_never_opens_the_room_s_choice() {
        let mut party = rig(Some(BASE));
        finding(&mut party, 1000, 888_000, true);
        assert_eq!(party.seat(), Seat::Host);
        assert!(party.state().is_some_and(|state| state.choice.is_some()), "the host's resolver chose a copy");
        assert_eq!(following(&mut party, 1100, &mut away()), []);
    }

    #[test]
    fn play_anyway_opens_the_accepted_copy_once() {
        let mut party = rig(Some(BASE));
        guest_finding(&mut party, 1000, 868_000);
        let mut player = away();
        assert_eq!(following(&mut party, 1100, &mut player), [], "offered, not chosen");
        party.call(1200, Request::AcceptMismatch);
        assert_eq!(following(&mut party, 1300, &mut player), [FollowEffect::Open]);
        assert_eq!(following(&mut party, 1400, &mut player), []);
    }

    #[test]
    fn nothing_opens_while_the_app_is_away() {
        let mut party = rig(Some(BASE));
        choice_arrives(&mut party, 1000);
        let mut player = away();
        party.background(1050);
        assert_eq!(following(&mut party, 1100, &mut player), []);
        party.foreground(1150);
        assert_eq!(following(&mut party, 1200, &mut player), [FollowEffect::Open]);
    }

    #[test]
    fn cleared_media_closes_the_guest_s_player_on_the_room_s_copy_only() {
        for (file, closes) in [(Some("11"), true), (Some("12"), false), (None, false)] {
            let mut party = rig(Some(BASE));
            choice_arrives(&mut party, 1000);
            let mut player = match file {
                Some(rating_key) => FakePlayer::on("m1", rating_key),
                None => away(),
            };
            party.pump_with(1100, &mut player);
            party.take_following();
            new_epoch(&mut party, "null");
            party.pump_with(1200, &mut player);
            assert!(party.state().is_some_and(|state| state.media.is_none()), "the room cleared its media");
            let exits = following(&mut party, 1300, &mut player);
            assert_eq!(exits == [FollowEffect::Exit], closes, "{file:?}: {exits:?}");
            assert_eq!(following(&mut party, 1400, &mut player), [], "{file:?}: once");
        }
    }

    #[test]
    fn a_clear_while_the_opened_copy_loads_closes_it_once_it_shows() {
        for (shows, closes) in [("11", true), ("12", false)] {
            let mut party = rig(Some(BASE));
            choice_arrives(&mut party, 1000);
            let mut player = away();
            assert_eq!(following(&mut party, 1100, &mut player), [FollowEffect::Open]);
            new_epoch(&mut party, "null");
            party.pump_with(1200, &mut player);
            for tick in [1300, 1350] {
                assert_eq!(following(&mut party, tick, &mut player), [], "still loading");
            }
            let mut player = FakePlayer::on("m1", shows);
            let exits = following(&mut party, 1400, &mut player);
            assert_eq!(exits == [FollowEffect::Exit], closes, "{shows}: {exits:?}");
            assert_eq!(following(&mut party, 1500, &mut player), [], "{shows}: once");
        }
    }

    #[test]
    fn a_new_episode_opens_once_its_copy_is_chosen_and_closes_nothing() {
        let mut party = rig(Some(BASE));
        choice_arrives(&mut party, 1000);
        let mut player = FakePlayer::on("m1", "11");
        assert_eq!(following(&mut party, 1100, &mut player), []);
        new_epoch(&mut party, r#"{"kind":"movie","title":"Sintel","year":2010,"durationMs":900000}"#);
        party.pump_with(1200, &mut player);
        assert_eq!(following(&mut party, 1300, &mut player), [], "the next copy is still looked for");
        let (search, _) = fixture(&mut party).resolves.last().expect("the new media is resolved").clone();
        let candidate = Candidate { id: NEXT.to_owned(), reference: NEXT.to_owned(), duration_ms: Some(900_000), ..Candidate::default() };
        let resolution = Resolution { answer: Ok(vec![candidate]), via: Some(Via::Guid), unanswered: 0, parts: Vec::new() };
        fixture(&mut party).arrive(Arrival::Resolved { key: search, resolution });
        party.pump_with(1400, &mut player);
        assert_eq!(party.state().and_then(|state| state.choice.as_ref()).map(|choice| choice.reference.as_str()), Some(NEXT));
        assert_eq!(following(&mut party, 1500, &mut player), [FollowEffect::Open]);
    }
}

mod room_presses {
    use super::*;

    #[test]
    fn a_press_goes_to_the_room_only_while_a_player_is_attached_in_a_room_and_a_refusal_is_kept() {
        let mut party = WatchParty::in_room_for_test();
        for press in [Press::Play, Press::Pause, Press::Seek { position_ns: 61_500_000_000 }, Press::Rate { permille: 1500 }] {
            assert!(party.route(1000, press), "{press:?}");
        }
        let outcomes = party.take_outcomes();
        assert_eq!(outcomes.len(), 4, "{outcomes:?}");

        let mut guest = WatchParty::guest_for_test("host");
        guest.take_outcomes();
        assert!(guest.route(1000, Press::Pause));
        let outcomes = guest.take_outcomes();
        assert!(matches!(outcomes.as_slice(), [(_, Outcome::Failed(_))]), "{outcomes:?}");
        guest.leave(1100);
        guest.take_outcomes();
        assert!(!guest.route(1200, Press::Pause), "the room is gone");
        assert!(guest.take_outcomes().is_empty());

        let mut free = rig(Some(BASE));
        assert!(!free.route(1000, Press::Pause));
        assert!(free.take_outcomes().is_empty());
    }

    #[test]
    fn a_guest_s_refused_press_is_the_line_that_only_the_host_controls() {
        use plx_appkit::watch_party::LineKind;
        let mut guest = WatchParty::guest_for_test("host");
        guest.drain_feed();
        assert_eq!(guest.view(1000).line, None);
        assert!(guest.route(1000, Press::Pause));
        guest.drain_feed();
        assert_eq!(guest.view(1000).line.map(|line| line.kind), Some(LineKind::Forbidden));
        assert_eq!(guest.view(1000).failure, None, "the page keeps its own failures");
    }

    #[test]
    fn only_a_seek_the_room_takes_is_remembered_as_the_viewer_s_own() {
        let mut guest = WatchParty::guest_for_test("host");
        guest.take_outcomes();
        assert!(guest.route(1000, Press::Seek { position_ns: 61_500_000_000 }));
        assert!(guest.pressed.is_empty(), "a guest without control is refused: {:?}", guest.pressed);
        let mut party = WatchParty::in_room_for_test();
        assert!(party.route(1000, Press::Seek { position_ns: 61_500_000_000 }));
        assert_eq!(party.pressed.iter().map(|(_, position_ms)| *position_ms).collect::<Vec<_>>(), [61_500]);
        let (call, _) = party.pressed[0];
        party.effect(PartyEffect::Done { call, outcome: Outcome::Failed(plx_owp::party::PartyError::new("forbidden", "no")) }, &mut std::collections::VecDeque::new());
        assert!(party.pressed.is_empty(), "a later refusal forgets it");
    }

    #[test]
    fn a_press_becomes_the_room_request_in_milliseconds_and_as_a_rate() {
        assert_eq!(request_of(Press::Seek { position_ns: 61_500_999_999 }), Request::Seek { position_ms: 61_500 });
        assert_eq!(request_of(Press::Seek { position_ns: -5_000_000_000 }), Request::Seek { position_ms: 0 });
        assert_eq!(request_of(Press::Rate { permille: 1500 }), Request::SetRate { rate: 1.5 });
        assert_eq!(request_of(Press::Play), Request::Play);
        assert_eq!(request_of(Press::Pause), Request::Pause);
    }
}

mod hosting {
    use super::*;
    use crate::app::watch_party_player::{Observed, PlayerPort, PlayingFile};
    use crate::app::watch_party_tracker::{Expect, Progress};
    use plx_owp::party::{HostError, PlayerAction, Reads};

    struct HostPlayer {
        file: Option<PlayingFile>,
        in_player: bool,
    }

    impl PlayerPort for HostPlayer {
        fn file(&self) -> Option<PlayingFile> {
            self.file.clone()
        }

        fn observe(&self) -> Observed {
            Observed {
                reads: Reads {
                    position_ms: 3_120_000,
                    paused: false,
                    buffering: false,
                    duration_ms: Some(8_889_000),
                    first_frame_shown: true,
                    seek_accuracy_ms: 0,
                },
                progress: Progress { settled: true, paused: false, rate_permille: Some(1000) },
            }
        }

        fn run(&mut self, _action: PlayerAction) -> Result<Option<Expect>, HostError> {
            Ok(None)
        }

        fn can_set_rate(&self) -> bool {
            false
        }

        fn in_player(&self) -> bool {
            self.in_player
        }
    }

    fn on(rating_key: &str, part_id: i64) -> HostPlayer {
        HostPlayer {
            file: Some(PlayingFile { machine: "m1".to_owned(), rating_key: rating_key.to_owned(), part_id }),
            in_player: true,
        }
    }

    fn sent(party: &mut WatchParty, kind: &str) -> Vec<String> {
        let marker = format!("\"type\":\"{kind}\"");
        fixture(party).sent.iter().filter(|(_, text)| text.contains(&marker)).map(|(_, text)| text.clone()).collect()
    }

    fn shared(party: &mut WatchParty, tick: u32, player: &mut HostPlayer, reference: &str) {
        party.pump_with(tick, player);
        let (key, _) = fixture(party).describes.last().expect("the file is described").clone();
        fixture(party).arrive(Arrival::Described { key, described: Some((movie(), reference.to_owned())) });
        party.pump_with(tick + 10, player);
        party.pump_with(tick + 20, player);
    }

    #[test]
    fn the_host_shares_each_new_file_at_its_position_and_clears_the_room_only_when_it_leaves() {
        let mut party = rig(Some(BASE));
        create_and_join(&mut party, 1000);
        let mut player = on("11", 1011);
        party.pump_with(1050, &mut player);
        shared(&mut party, 1100, &mut player, "m1:11:101");
        assert_eq!(fixture(&mut party).describes.len(), 1, "one description per file");
        let set_media = sent(&mut party, "setMedia");
        assert_eq!(set_media.len(), 1);
        assert!(set_media[0].contains("\"positionMs\":3120000"), "{}", set_media[0]);
        assert_eq!(party.attached.as_ref().map(|attached| attached.file.rating_key.clone()), Some("11".to_owned()));

        let mut next = on("12", 1021);
        party.pump_with(1300, &mut next);
        assert!(party.attached.is_none(), "the earlier file is detached");
        assert_eq!(fixture(&mut party).describes.len(), 2, "the next file is described");
        assert!(sent(&mut party, "clearMedia").is_empty(), "a continuing host never clears");

        party.pump_with(1400, &mut HostPlayer { file: None, in_player: false });
        assert_eq!(sent(&mut party, "clearMedia").len(), 1);
        let (late, _) = fixture(&mut party).describes.last().expect("described").clone();
        fixture(&mut party).arrive(Arrival::Described { key: late, described: Some((movie(), "m1:12:121".to_owned())) });
        party.pump_with(1500, &mut HostPlayer { file: None, in_player: false });
        assert_eq!(sent(&mut party, "setMedia").len(), 1, "a description that lands after the host left is dropped");
    }

    #[test]
    fn a_description_that_lands_after_the_room_ended_shares_nothing() {
        let mut party = rig(Some(BASE));
        create_and_join(&mut party, 1000);
        let mut player = on("11", 1011);
        party.pump_with(1100, &mut player);
        let (key, _) = fixture(&mut party).describes.last().expect("described").clone();
        party.leave(1200);
        party.pump_with(1300, &mut player);
        fixture(&mut party).arrive(Arrival::Described { key, described: Some((movie(), "m1:11:101".to_owned())) });
        party.pump_with(1400, &mut player);
        assert!(party.hosting.is_none());
        assert!(party.attached.is_none());
    }

    #[test]
    fn a_failed_file_detaches_but_the_room_keeps_its_media() {
        let mut party = rig(Some(BASE));
        create_and_join(&mut party, 1000);
        let mut player = on("11", 1011);
        shared(&mut party, 1100, &mut player, "m1:11:101");
        assert!(party.attached.is_some());
        party.pump_with(1300, &mut HostPlayer { file: None, in_player: true });
        assert!(party.attached.is_none());
        assert!(sent(&mut party, "clearMedia").is_empty());
    }

    #[test]
    fn nothing_is_described_outside_a_room_or_twice_after_a_refusal() {
        let mut alone = rig(Some(BASE));
        alone.pump_with(1100, &mut on("11", 1011));
        assert!(fixture(&mut alone).describes.is_empty());

        let mut party = rig(Some(BASE));
        create_and_join(&mut party, 1000);
        let mut player = on("11", 1011);
        party.pump_with(1100, &mut player);
        let (key, _) = fixture(&mut party).describes.last().expect("described").clone();
        fixture(&mut party).arrive(Arrival::Described { key, described: None });
        for tick in 0..5 {
            party.pump_with(1200 + tick * 40, &mut player);
        }
        assert_eq!(fixture(&mut party).describes.len(), 1);
        assert!(sent(&mut party, "setMedia").is_empty());
    }
}

mod lifecycle_rules {
    use super::*;
    use crate::app::watch_party_player::{Observed, PlayerPort, PlayingFile};
    use crate::app::watch_party_tracker::{Expect, Progress};
    use plx_owp::party::{HostError, PlayerAction, Reads};

    struct Screen;

    impl PlayerPort for Screen {
        fn file(&self) -> Option<PlayingFile> {
            Some(PlayingFile { machine: "m1".to_owned(), rating_key: "11".to_owned(), part_id: 1011 })
        }

        fn observe(&self) -> Observed {
            Observed {
                reads: Reads { position_ms: 1_000, paused: true, buffering: false, duration_ms: Some(888_000), first_frame_shown: true, seek_accuracy_ms: 0 },
                progress: Progress { settled: true, paused: true, rate_permille: Some(1000) },
            }
        }

        fn run(&mut self, _action: PlayerAction) -> Result<Option<Expect>, HostError> {
            Ok(None)
        }

        fn can_set_rate(&self) -> bool {
            false
        }

        fn in_player(&self) -> bool {
            true
        }
    }

    fn hosting_and_attached() -> WatchParty {
        let mut party = rig(Some(BASE));
        create_and_join(&mut party, 1000);
        party.pump_with(1100, &mut Screen);
        let (key, _) = fixture(&mut party).describes.last().expect("described").clone();
        fixture(&mut party).arrive(Arrival::Described { key, described: Some((movie(), "m1:11:101".to_owned())) });
        party.pump_with(1110, &mut Screen);
        party.pump_with(1120, &mut Screen);
        assert!(party.attached.is_some());
        party
    }

    #[test]
    fn the_background_detaches_and_nothing_attaches_until_the_return() {
        let mut party = hosting_and_attached();
        party.background(1200);
        assert!(party.attached.is_none());
        party.pump_with(1300, &mut Screen);
        assert!(party.attached.is_none(), "a parked player is not attached again");
        let _ = party.foreground(1400);
        party.pump_with(1500, &mut Screen);
        assert!(party.attached.is_some());
        assert_eq!(party.foreground(1600), None, "a return with nothing attached before it rejoins nothing");
    }

    #[test]
    fn the_end_of_the_room_detaches_the_host_and_forgets_its_shared_file() {
        let mut party = hosting_and_attached();
        party.leave(1200);
        for tick in [1300, 1400] {
            party.pump_with(tick, &mut Screen);
            assert!(party.attached.is_none(), "{tick}");
            assert!(party.hosting.is_none(), "{tick}");
        }
    }

    #[test]
    fn leaving_a_profile_or_the_account_leaves_the_room() {
        let mut party = rig(Some(BASE));
        create_and_join(&mut party, 1000);
        party.take_outcomes();
        party.leave(1100);
        assert_eq!(party.take_outcomes().len(), 1, "the room got the leave");
        let mut idle = WatchParty::new(WatchPartyAdapter::fixture());
        idle.leave(1100);
        assert!(idle.take_outcomes().is_empty());
    }
}

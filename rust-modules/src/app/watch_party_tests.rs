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

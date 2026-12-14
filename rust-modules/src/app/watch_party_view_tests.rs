use super::*;
use crate::app::adapters::watch_party::{Arrival, WatchPartyAdapter};
use crate::app::watch_party::WatchParty;
use plx_owp::party::{NetEvent, Request};

const MOVIE: &str = r#"{"kind":"movie","title":"Sintel","year":2010,"durationMs":888000}"#;
const EPISODE: &str = r#"{"kind":"episode","title":"Pilot","series":{"title":"The Show"},"season":1,"episode":2,"durationMs":1500000}"#;

fn entry(peer: &str, host: bool, connected: bool, player: &str, matched: &str) -> String {
    let name = format!("{}{}", peer[..1].to_uppercase(), &peer[1..]);
    format!(
        r#"{{"peerId":"{peer}","name":"{name}","client":"Example/1.0","host":{host},"connected":{connected},"player":"{player}","match":{matched},"offsetMs":0}}"#
    )
}

fn room(phase: &str, control: &str, locked: bool, waiting: &[&str], people: &[String]) -> String {
    let waiting: Vec<String> = waiting.iter().map(|peer| format!("\"{peer}\"")).collect();
    let position_ms = if phase == "idle" { 0 } else { 60_000 };
    format!(
        r#"{{"rev":7,"code":"K7MQ2X","epoch":2,"phase":"{phase}","positionMs":{position_ms},"atMs":1000000,"rate":1.5,"control":"{control}","locked":{locked},"waitingOn":[{}],"participants":[{}]}}"#,
        waiting.join(","),
        people.join(",")
    )
}

fn joined(room: &str, media: &str) -> String {
    format!(
        r#"{{"type":"joined","code":"K7MQ2X","you":{{"peerId":"ann","token":"ann-ttttttttttttttttttttttttttttttttttttttt"}},"room":{room},"media":{media},"serverTime":1000000}}"#
    )
}

fn party_after(texts: &[String]) -> WatchParty {
    let mut party = WatchParty::new(WatchPartyAdapter::fixture());
    party.start("Ann", Some("http://relay.test")).expect("Ann and this build's client pass the checks");
    party.call(1000, Request::Join { code: "K7MQ2X".to_owned(), create: false });
    let key = party.adapter_mut().fixture_mut().opened.last().expect("a join opens a connection").0;
    party.adapter_mut().fixture_mut().arrive(Arrival::Net { key, event: NetEvent::Opened });
    party.pump(1000);
    for text in texts {
        party.adapter_mut().fixture_mut().arrive(Arrival::Net { key, event: NetEvent::Text(text.clone()) });
        party.pump(1000);
    }
    party
}

fn pong() -> String {
    r#"{"type":"pong","id":1,"serverTime":1000000}"#.to_owned()
}

fn a_room() -> Vec<String> {
    let people = [
        entry("ben", true, true, "ready", r#"{"state":"matched","deltaMs":0}"#),
        entry("ann", false, true, "idle", "null"),
        entry("cat", false, false, "idle", "null"),
    ];
    vec![joined(&room("waiting", "everyone", true, &["ann", "cat"], &people), MOVIE), pong()]
}

#[test]
fn a_room_reads_into_the_view() {
    let mut party = party_after(&a_room());
    let view = party.view(1000);
    assert_eq!(view.phase, Phase::Room);
    assert_eq!(view.code, "K7M-Q2X");
    assert!(!view.host);
    assert!(view.everyone_controls && view.locked && view.can_control);
    assert_eq!(view.host_name(), Some("Ben"));
    let people: Vec<(&str, bool, Option<Status>)> = view.people.iter().map(|p| (p.name.as_str(), p.you, p.status)).collect();
    assert_eq!(
        people,
        [("Ben", false, Some(Status::Playing)), ("Ann", true, Some(Status::Choosing)), ("Cat", false, Some(Status::Joining))]
    );
    assert_eq!(view.waiting_on, ["Cat"], "the viewer is never waited on by name");
    assert_eq!(
        view.media,
        Some(RoomMedia { title: "Sintel".to_owned(), year: Some(2010), episode: None, duration_ms: Some(888_000) })
    );
    assert_eq!(view.here, Here::Looking);
    assert_eq!(view.clock, Some(RoomClock { position_ms: 60_000, running: false, rate: 1.5, at_tick: 1000 }));
}

#[test]
fn an_episode_names_its_show_season_and_number() {
    let people = [entry("ann", true, true, "idle", "null")];
    let mut party = party_after(&[joined(&room("playing", "host", false, &[], &people), EPISODE), pong()]);
    let view = party.view(1000);
    assert_eq!(view.clock, Some(RoomClock { position_ms: 60_000, running: true, rate: 1.5, at_tick: 1000 }));
    let media = view.media.expect("the room has media");
    assert_eq!(media.title, "Pilot");
    assert_eq!(media.episode, Some(Episode { show: "The Show".to_owned(), season: Some(1), episode: Some(2) }));
}

#[test]
fn without_media_nobody_has_a_status_but_a_disconnected_one_and_there_is_no_clock() {
    let people = [entry("ann", true, true, "idle", "null"), entry("ben", false, false, "idle", "null")];
    let mut party = party_after(&[joined(&room("idle", "host", false, &[], &people), "null"), pong()]);
    let view = party.view(1000);
    let statuses: Vec<Option<Status>> = view.people.iter().map(|p| p.status).collect();
    assert_eq!(statuses, [None, Some(Status::Joining)]);
    assert!(view.host);
    assert_eq!(view.here, Here::NoMedia);
    assert_eq!(view.clock, None);
    assert_eq!(view.media, None);
}

#[test]
fn a_participant_s_status_follows_its_connection_match_and_player() {
    let status = |connected: bool, player: &str, matched: &str, has_media: bool| {
        let text = entry("ben", false, connected, player, matched);
        status_of(&plx_owp::json::read(&text).expect("an entry").value, has_media)
    };
    let matched = r#"{"state":"matched","deltaMs":0}"#;
    let mismatched = r#"{"state":"mismatched","deltaMs":134000}"#;
    assert_eq!(status(true, "ready", matched, true), Some(Status::Playing));
    assert_eq!(status(true, "buffering", mismatched, true), Some(Status::Playing));
    assert_eq!(status(true, "idle", matched, true), Some(Status::NotWatching));
    assert_eq!(status(true, "idle", mismatched, true), Some(Status::NotWatching));
    assert_eq!(status(true, "loading", r#"{"state":"searching"}"#, true), Some(Status::Choosing));
    assert_eq!(status(true, "idle", r#"{"state":"unavailable"}"#, true), Some(Status::Choosing));
    assert_eq!(status(true, "idle", "null", true), Some(Status::Choosing));
    assert_eq!(status(false, "ready", matched, true), Some(Status::Joining));
    assert_eq!(status(false, "idle", "null", false), Some(Status::Joining));
    assert_eq!(status(true, "ready", matched, false), None);
}

#[test]
fn the_phase_follows_the_connection_and_a_left_room_is_outside() {
    let mut idle = WatchParty::new(WatchPartyAdapter::fixture());
    assert_eq!(idle.view(1000), PartyView::default());
    let mut connecting = party_after(&[]);
    assert_eq!(connecting.view(1000).phase, Phase::Connecting);
    for (reason, ending) in [("kicked", Ending::Kicked), ("expired", Ending::Expired), ("host_left", Ending::Ended)] {
        let mut texts = a_room();
        texts.push(format!(r#"{{"type":"closed","reason":"{reason}"}}"#));
        let mut party = party_after(&texts);
        let view = party.view(1000);
        assert_eq!(view.phase, Phase::Ended(ending), "{reason}");
    }
    let mut left = party_after(&a_room());
    left.leave(1000);
    left.pump(1000);
    assert_eq!(left.view(1000).phase, Phase::Outside);
}

fn answered(candidates: Vec<plx_owp::matching::Candidate>) -> WatchParty {
    use crate::app::watch_party_media::{Resolution, Via};
    let mut party = party_after(&a_room());
    let (search, _) = party.adapter_mut().fixture_mut().resolves.last().expect("a room with media is resolved").clone();
    let resolution = Resolution { answer: Ok(candidates), via: Some(Via::Guid), unanswered: 0, parts: Vec::new() };
    party.adapter_mut().fixture_mut().arrive(Arrival::Resolved { key: search, resolution });
    party.pump(1000);
    party
}

fn copy(duration_ms: i64) -> plx_owp::matching::Candidate {
    plx_owp::matching::Candidate { id: "m1:11:101".to_owned(), reference: "m1:11:101".to_owned(), duration_ms: Some(duration_ms), ..Default::default() }
}

#[test]
fn here_says_where_the_viewer_stands_with_the_room_s_media() {
    let party = answered(vec![copy(888_000)]);
    let state = party.state().expect("a party");
    assert_eq!(here_of(state, None), Here::Away);
    assert_eq!(here_of(state, Some("m1:11:101")), Here::Watching);
    assert_eq!(here_of(state, Some("m1:12:202")), Here::Away, "the player still plays the copy of the room's last media");
    let shorter = answered(vec![copy(754_000)]);
    assert_eq!(here_of(shorter.state().expect("a party"), None), Here::Mismatch { delta_ms: -134_000 });
    let none = answered(Vec::new());
    assert_eq!(here_of(none.state().expect("a party"), None), Here::NoCopy);
    let looking = party_after(&a_room());
    assert_eq!(here_of(looking.state().expect("a party"), Some("m1:11:101")), Here::Looking);
}

#[test]
fn a_dropped_connection_keeps_the_room_while_it_reconnects() {
    let mut party = party_after(&a_room());
    let key = party.adapter_mut().fixture_mut().opened.last().expect("joined").0;
    party.adapter_mut().fixture_mut().arrive(Arrival::Net { key, event: NetEvent::Closed(Some(1006)) });
    party.pump(1000);
    let view = party.view(1000);
    assert_eq!(view.phase, Phase::Reconnecting);
    assert_eq!(view.code, "K7M-Q2X");
    assert!(view.in_room());
}

use super::*;
use plx_owp::json::Json;
use plx_owp::party::{EndReason, HostError, PartyError, ResolveError};

const CODE: &str = "K7MQ2X";

fn named(peer: &str, name: &str) -> Json {
    plx_owp::json::read(&format!(r#"{{"peerId":"{peer}","name":"{name}","client":"Example/1.0","host":false}}"#))
        .expect("a participant entry")
        .value
}

fn every_event() -> Vec<PartyEvent> {
    let room = plx_owp::json::read(&format!(r#"{{"code":"{CODE}","participants":[{{"peerId":"peer-ben","name":"Ben"}}]}}"#))
        .expect("a room")
        .value;
    let failure = PartyError { code: "room_not_found".to_owned(), re: Some(CODE.to_owned()), message: format!("no room {CODE} for Ben") };
    vec![
        PartyEvent::Action { kind: "pause".to_owned(), by_peer_id: Some("peer-ben".to_owned()), by: Some(named("peer-ben", "Ben")), by_me: false, room: room.clone() },
        PartyEvent::Action { kind: "seek".to_owned(), by_peer_id: Some("peer-ann".to_owned()), by: Some(named("peer-ann", "Ann")), by_me: true, room },
        PartyEvent::ParticipantJoined { participant: named("peer-ben", "Ben") },
        PartyEvent::ParticipantLeft { participant: named("peer-ben", "Ben") },
        PartyEvent::Error { error: failure.clone() },
        PartyEvent::ResolveFailed { error: ResolveError::Threw(HostError::new("Sintel was not found for Ben")) },
        PartyEvent::PlayBlocked { error: HostError::new("Sintel is blocked for Ben") },
        PartyEvent::Ended { reason: EndReason::Kicked, error: Some(failure) },
    ]
}

fn every_outcome() -> Vec<(u64, Outcome)> {
    vec![
        (1, Outcome::Code(CODE.to_owned())),
        (2, Outcome::Done),
        (3, Outcome::Answer(true)),
        (4, Outcome::Failed(PartyError { code: "room_full".to_owned(), re: Some(CODE.to_owned()), message: format!("{CODE} is full") })),
    ]
}

#[test]
fn no_line_carries_the_code_a_name_a_peer_or_a_title() {
    let lines = lines(&every_outcome(), &every_event(), None);
    assert_eq!(lines.len(), 12);
    for line in &lines {
        for secret in [CODE, "Ben", "Ann", "peer-", "Sintel"] {
            assert!(!line.contains(secret), "{line:?} carries {secret:?}");
        }
    }
}

#[test]
fn the_lines_say_what_happened() {
    let lines = lines(&every_outcome(), &every_event(), None);
    assert_eq!(
        lines,
        [
            "watchparty: call 1 room ok",
            "watchparty: call 2 done",
            "watchparty: call 3 answer true",
            "watchparty: call 4 failed: room_full",
            "watchparty: action pause",
            "watchparty: action seek (mine)",
            "watchparty: a participant joined",
            "watchparty: a participant left",
            "watchparty: error room_not_found",
            "watchparty: resolve failed",
            "watchparty: play blocked",
            "watchparty: ended: kicked (room_not_found)",
        ]
    );
}

#[test]
fn text_from_the_network_reaches_the_log_only_as_a_word_it_knows() {
    let forged = format!("Sintel {CODE}\nwatchparty: forged");
    let error = PartyError { code: forged.clone(), re: None, message: String::new() };
    let room = plx_owp::json::read("{}").expect("a room").value;
    let events = [
        PartyEvent::Action { kind: forged, by_peer_id: None, by: None, by_me: false, room: room.clone() },
        PartyEvent::Error { error: error.clone() },
        PartyEvent::Ended { reason: EndReason::Kicked, error: Some(error.clone()) },
    ];
    assert_eq!(
        lines(&[(5, Outcome::Failed(error))], &events, None),
        ["watchparty: call 5 failed: other", "watchparty: action other", "watchparty: error other", "watchparty: ended: kicked (other)"]
    );
    assert_eq!(refusal_line(Asked::Create, &format!("Sintel {CODE}")), "watchparty: Create refused by the app: other");
    for kind in ["play", "pause", "seek", "rate", "media", "stall", "ended", "host"] {
        let event = PartyEvent::Action { kind: kind.to_owned(), by_peer_id: None, by: None, by_me: false, room: room.clone() };
        assert_eq!(event_line(&event), format!("watchparty: action {kind}"));
    }
    let codes = [
        "invalid_message",
        "unsupported",
        "rate_limited",
        "relay_full",
        "room_not_found",
        "room_full",
        "room_locked",
        "forbidden",
        "not_in_room",
        "already_in_room",
        "resume_failed",
        "client_blocked",
        "queue_full",
        "invalid_code",
        "unreachable",
        "no_room",
        "no_name",
        "no_relay",
    ];
    for code in codes {
        let failed = Outcome::Failed(PartyError { code: code.to_owned(), re: None, message: String::new() });
        assert_eq!(outcome_line(1, &failed), format!("watchparty: call 1 failed: {code}"));
    }
}

#[test]
fn the_state_follows_only_a_pass_that_said_something() {
    let party = super::super::watch_party::WatchParty::in_room_for_test();
    let state = party.state();
    assert!(lines(&[], &[], state).is_empty());
    let said = lines(&[(9, Outcome::Done)], &[], state);
    assert_eq!(said.last().map(String::as_str), Some("watchparty: connected host=false control=true"));
}

#[test]
fn each_relay_code_has_its_refusal_and_any_other_is_other() {
    use plx_appkit::watch_party::Refusal;
    let cases = [
        ("room_not_found", Refusal::NotFound),
        ("room_full", Refusal::Full),
        ("room_locked", Refusal::Locked),
        ("invalid_code", Refusal::InvalidCode),
        ("relay_full", Refusal::RelayFull),
        ("unreachable", Refusal::Unreachable),
        ("already_in_room", Refusal::Busy),
        ("forbidden", Refusal::NotAllowed),
        ("no_relay", Refusal::Other),
        ("", Refusal::Other),
    ];
    for (code, refusal) in cases {
        assert_eq!(refusal_of(code), refusal, "{code}");
    }
}

#[test]
fn only_an_asked_call_that_failed_is_a_failure_and_a_new_ask_clears_it() {
    use plx_appkit::watch_party::{Asked, Failure, Refusal};
    use plx_owp::party::PartyError;
    let mut feed = PartyFeed::default();
    feed.ask(3, Asked::Join);
    let failed = Outcome::Failed(PartyError::new("room_full", "full"));
    feed.absorb(&[(2, failed.clone()), (3, Outcome::Done)]);
    assert_eq!(feed.failure(), None, "call 2 was never asked and call 3 succeeded");
    feed.ask(4, Asked::Create);
    feed.absorb(&[(4, failed.clone())]);
    assert_eq!(feed.failure(), Some(Failure { asked: Asked::Create, refusal: Refusal::Full }));
    feed.absorb(&[(4, Outcome::Done)]);
    assert_eq!(feed.failure(), Some(Failure { asked: Asked::Create, refusal: Refusal::Full }), "an answered call is forgotten");
    feed.ask(5, Asked::Leave);
    assert_eq!(feed.failure(), None);
    feed.refuse(Asked::Lock, "forbidden");
    assert_eq!(feed.failure(), Some(Failure { asked: Asked::Lock, refusal: Refusal::NotAllowed }));
}

#[test]
fn others_actions_become_lines_and_consecutive_seeks_keep_theirs() {
    use plx_appkit::watch_party::{LineKind, LINE_MS};
    let room = plx_owp::json::read(r#"{"positionMs":754000,"rate":1.5}"#).expect("a room").value;
    let by = |kind: &str, by_me: bool, name: &str| PartyEvent::Action {
        kind: kind.to_owned(),
        by_peer_id: Some(format!("peer-{name}")),
        by: Some(named(&format!("peer-{name}"), name)),
        by_me,
        room: room.clone(),
    };
    let action = |kind: &str, by_me: bool| by(kind, by_me, "Ann");
    let mut feed = PartyFeed::default();
    feed.absorb_lines(&[], &[action("pause", true)], None, 1_000);
    assert_eq!(feed.line(), None, "the viewer's own press is not news");
    feed.absorb_lines(&[], &[action("pause", false)], None, 1_000);
    let first = feed.line().cloned().expect("a line");
    assert_eq!((first.kind, first.by.as_deref()), (LineKind::Pause, Some("Ann")));
    feed.absorb_lines(&[], &[action("seek", false)], None, 2_000);
    let seek = feed.line().cloned().expect("a line");
    assert_eq!(seek.kind, LineKind::Seek { position_ms: 754_000 });
    assert_ne!(seek.serial, first.serial);
    feed.absorb_lines(&[], &[action("seek", false)], None, 2_000 + LINE_MS - 1);
    assert_eq!(feed.line().map(|line| line.serial), Some(seek.serial), "a seek on the heels of the last keeps its line");
    feed.absorb_lines(&[], &[action("seek", false)], None, 2_000 + 2 * LINE_MS - 2);
    assert_eq!(feed.line().map(|line| line.serial), Some(seek.serial), "each seek holds the line open from itself");
    feed.absorb_lines(&[], &[action("seek", false)], None, 2_000 + 3 * LINE_MS - 2);
    let later = feed.line().map(|line| line.serial);
    assert_ne!(later, Some(seek.serial), "a seek after a full quiet line is a line of its own");
    feed.absorb_lines(&[], &[by("seek", false, "Ben")], None, 2_000 + 3 * LINE_MS - 1);
    assert_ne!(feed.line().map(|line| line.serial), later, "and so is someone else's");
    feed.absorb_lines(&[], &[action("rate", false)], None, 20_000);
    assert_eq!(feed.line().map(|line| line.kind), Some(LineKind::Rate { permille: 1500 }));
    feed.absorb_lines(&[], &[action("stall", false)], None, 21_000);
    assert_eq!(feed.line().map(|line| line.kind), Some(LineKind::Rate { permille: 1500 }), "an unknown action says nothing");
}

#[test]
fn only_a_refused_press_says_only_the_host_controls() {
    use plx_appkit::watch_party::{Asked, LineKind};
    let mut feed = PartyFeed::default();
    feed.ask(7, Asked::Press);
    feed.ask(8, Asked::Lock);
    feed.ask(9, Asked::Press);
    let refused = Outcome::Failed(PartyError::new("forbidden", "only the host"));
    feed.absorb_lines(&[(8, refused.clone())], &[], None, 1_000);
    assert_eq!(feed.line(), None, "a refused switch is the page's");
    feed.absorb_lines(&[(9, Outcome::Failed(PartyError::new("room_full", "full")))], &[], None, 1_000);
    assert_eq!(feed.line(), None, "a press refused for another reason is not the host's rule");
    feed.absorb_lines(&[(7, refused)], &[], None, 1_000);
    assert_eq!(feed.line().map(|line| line.kind), Some(LineKind::Forbidden));
}

#[test]
fn a_press_neither_clears_nor_sets_the_page_s_failure() {
    use plx_appkit::watch_party::{Asked, Failure, Refusal};
    let mut feed = PartyFeed::default();
    let locked = Some(Failure { asked: Asked::Lock, refusal: Refusal::NotAllowed });
    feed.refuse(Asked::Lock, "forbidden");
    feed.ask(10, Asked::Press);
    assert_eq!(feed.failure(), locked);
    feed.absorb(&[(10, Outcome::Failed(PartyError::new("forbidden", "only the host")))]);
    assert_eq!(feed.failure(), locked);
    feed.ask(11, Asked::Press);
    feed.refuse(Asked::Lock, "forbidden");
    feed.absorb(&[(11, Outcome::Failed(PartyError::new("room_full", "full")))]);
    assert_eq!(feed.failure(), locked);
}

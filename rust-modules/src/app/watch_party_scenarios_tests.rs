use super::*;
use plx_owp::party::{Connection, EndReason, Outcome, PartyEvent, Request};
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(30);

fn env(name: &str, shape: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name}={shape}"))
}

fn ready() {
    assert!(plx_net::net::global_init() && plx_net::net::available() && plx_net::net::threaded_tls_ready());
}

struct Peer {
    party: WatchParty,
    began: Instant,
    outcomes: Vec<(u64, Outcome)>,
    events: Vec<PartyEvent>,
}

impl Peer {
    fn new(name: &str, base: &str) -> Peer {
        let mut party = WatchParty::live();
        party.start(name, Some(base)).expect("a valid name and relay base");
        Peer { party, began: Instant::now(), outcomes: Vec::new(), events: Vec::new() }
    }

    fn tick(&self) -> u32 {
        u32::try_from(self.began.elapsed().as_millis()).expect("a scenario lasts minutes, not weeks")
    }

    fn pump(&mut self) {
        let tick = self.tick();
        self.party.pump(tick);
        self.outcomes.extend(self.party.take_outcomes());
        self.events.extend(self.party.take_events());
    }

    fn call(&mut self, request: Request) -> u64 {
        let tick = self.tick();
        let call = self.party.call(tick, request).expect("a started party takes calls");
        self.outcomes.extend(self.party.take_outcomes());
        self.events.extend(self.party.take_events());
        call
    }

    fn outcome(&self, call: u64) -> Option<&Outcome> {
        self.outcomes.iter().find(|(id, _)| *id == call).map(|(_, outcome)| outcome)
    }

    fn connection(&self) -> Connection {
        self.party.state().map_or(Connection::Idle, |state| state.connection)
    }

    fn acted(&self, kind: &str) -> bool {
        self.events.iter().any(|event| matches!(event, PartyEvent::Action { kind: seen, by_me: false, .. } if seen == kind))
    }

    fn ended(&self, reason: EndReason) -> bool {
        self.events.iter().any(|event| matches!(event, PartyEvent::Ended { reason: seen, .. } if *seen == reason))
    }

    fn participants(&self) -> usize {
        let room = self.party.state().and_then(|state| state.room.clone());
        match room.as_ref().and_then(|room| room.get("participants")) {
            Some(plx_owp::json::Json::Array(list)) => list.len(),
            _ => 0,
        }
    }

    fn close(mut self) {
        let began = self.tick();
        self.call(Request::Close);
        while !self.party.connections_closed() && self.tick().wrapping_sub(began) < 6000 {
            self.pump();
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn until(peers: &mut [&mut Peer], what: &str, done: impl Fn(&[&mut Peer]) -> bool) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        for peer in peers.iter_mut() {
            peer.pump();
        }
        if done(peers) {
            return;
        }
        assert!(Instant::now() < deadline, "no {what} within {PATIENCE:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn code_of(peer: &Peer, call: u64) -> String {
    match peer.outcome(call) {
        Some(Outcome::Code(code)) => code.clone(),
        other => panic!("create answered {other:?}"),
    }
}

fn typed(code: &str) -> String {
    let lower = code.to_lowercase();
    format!("{}-{}", &lower[..3], &lower[3..])
}

fn a_room(ann: &mut Peer, ben: &mut Peer) -> String {
    let create = ann.call(Request::Create);
    until(&mut [&mut *ann], "create answer", |peers| peers[0].outcome(create).is_some());
    let code = code_of(ann, create);
    let join = ben.call(Request::Join { code: typed(&code), create: false });
    until(&mut [&mut *ann, &mut *ben], "join answer and both in the room", |peers| {
        peers[1].outcome(join).is_some() && peers[0].participants() == 2 && peers[1].connection() == Connection::Connected
    });
    assert!(matches!(ben.outcome(join), Some(Outcome::Code(_) | Outcome::Done)), "{:?}", ben.outcome(join));
    code
}

fn movie() -> plx_owp::json::Json {
    plx_owp::json::read(r#"{"kind":"movie","title":"Sintel","year":2010,"durationMs":888000}"#).expect("a descriptor").value
}

#[test]
#[ignore = "needs a local Open Watch Party relay, OWP_RELAY=http://127.0.0.1:<port>"]
fn scenario_1_create_join_by_typed_code_end_and_create_again() {
    let _serial = plx_base::testlock::serial();
    ready();
    let base = env("OWP_RELAY", "http://127.0.0.1:<port>");
    let mut ann = Peer::new("Ann", &base);
    let mut ben = Peer::new("Ben", &base);
    a_room(&mut ann, &mut ben);
    let end = ann.call(Request::End);
    until(&mut [&mut ann, &mut ben], "end of the room on both sides", |peers| {
        peers[0].outcome(end).is_some() && peers[0].ended(EndReason::Ended) && peers[1].ended(EndReason::Ended)
    });
    let again = ann.call(Request::Create);
    until(&mut [&mut ann], "second create answer", |peers| peers[0].outcome(again).is_some());
    code_of(&ann, again);
    assert_eq!(ann.connection(), Connection::Connected);
    ann.close();
    ben.close();
}

#[test]
#[ignore = "needs a local Open Watch Party relay, OWP_RELAY=http://127.0.0.1:<port>"]
fn scenario_3_pause_seek_and_rate_reach_the_other_room_state() {
    let _serial = plx_base::testlock::serial();
    ready();
    let base = env("OWP_RELAY", "http://127.0.0.1:<port>");
    let mut ann = Peer::new("Ann", &base);
    let mut ben = Peer::new("Ben", &base);
    a_room(&mut ann, &mut ben);
    let media = ann.call(Request::SetMedia { media: movie(), reference: "sintel".to_owned(), position_ms: 0 });
    until(&mut [&mut ann, &mut ben], "the media on both sides", |peers| {
        peers[0].outcome(media).is_some() && peers[1].party.state().is_some_and(|state| state.media.is_some())
    });
    for (request, kind) in [
        (Request::Pause, "pause"),
        (Request::Seek { position_ms: 446_000 }, "seek"),
        (Request::SetRate { rate: 1.5 }, "rate"),
    ] {
        let call = ann.call(request);
        until(&mut [&mut ann, &mut ben], kind, |peers| {
            matches!(peers[0].outcome(call), Some(Outcome::Done)) && peers[1].acted(kind)
        });
    }
    assert_eq!(ann.party.unanswerable() + ben.party.unanswerable(), 0);
    ann.close();
    ben.close();
}

fn proxy_mode(control: &str, mode: &str) {
    let body = format!(r#"{{"mode":"{mode}"}}"#);
    let answer = plx_net::net::request(
        &format!("{control}/_proxy/mode"),
        &["Content-Type: application/json".to_owned()],
        "POST",
        Some(body.as_bytes()),
        plx_net::net::API,
        false,
        None,
        None,
    );
    assert!(answer.is_some_and(|resp| resp.ok()), "the proxy took mode {mode}");
}

#[test]
#[ignore = "needs a local relay and tools/netloss-proxy.py in front of it: OWP_RELAY, OWP_PROXY, OWP_PROXY_CONTROL"]
fn scenario_4_a_dropped_connection_resumes_into_the_same_room() {
    let _serial = plx_base::testlock::serial();
    ready();
    let base = env("OWP_RELAY", "http://127.0.0.1:<port>");
    let proxied = env("OWP_PROXY", "http://127.0.0.1:<proxy port>");
    let control = env("OWP_PROXY_CONTROL", "http://127.0.0.1:<control port>");
    proxy_mode(&control, "pass");
    let mut ann = Peer::new("Ann", &proxied);
    let mut ben = Peer::new("Ben", &base);
    let code = a_room(&mut ann, &mut ben);
    proxy_mode(&control, "reset");
    until(&mut [&mut ann, &mut ben], "the drop", |peers| peers[0].connection() == Connection::Reconnecting);
    proxy_mode(&control, "pass");
    until(&mut [&mut ann, &mut ben], "the resume", |peers| peers[0].connection() == Connection::Connected);
    let room = ann.party.state().and_then(|state| state.room.clone()).expect("a room");
    assert_eq!(room.get("code").and_then(|code| code.as_text()).map(|text| text.value.as_str()), Some(code.as_str()));
    assert!(!ann.ended(EndReason::Lost) && !ben.events.iter().any(|event| matches!(event, PartyEvent::ParticipantLeft { .. })));
    ann.close();
    ben.close();
}

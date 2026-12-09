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
    player: Option<Follower>,
    began: Instant,
    outcomes: Vec<(u64, Outcome)>,
    events: Vec<PartyEvent>,
}

impl Peer {
    fn new(name: &str, base: &str) -> Peer {
        let mut party = WatchParty::live();
        party.start(name, Some(base)).expect("a valid name and relay base");
        Peer { party, player: None, began: Instant::now(), outcomes: Vec::new(), events: Vec::new() }
    }

    fn shelved(name: &str, base: &str) -> Peer {
        let shelf: std::sync::Arc<dyn crate::app::watch_party_media::Library + Send + Sync> = std::sync::Arc::new(DemoShelf);
        let mut party = WatchParty::new(crate::app::adapters::watch_party::WatchPartyAdapter::live_with_shelf(shelf));
        party.start(name, Some(base)).expect("a valid name and relay base");
        Peer { party, player: None, began: Instant::now(), outcomes: Vec::new(), events: Vec::new() }
    }

    fn tick(&self) -> u32 {
        u32::try_from(self.began.elapsed().as_millis()).expect("a scenario lasts minutes, not weeks")
    }

    fn pump(&mut self) {
        let tick = self.tick();
        match self.player.as_mut() {
            Some(player) => self.party.pump_with(tick, player),
            None => self.party.pump(tick),
        }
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

const SINTEL_ROW: &str = r#"{"ratingKey":"11","type":"movie","guid":"plex://movie/000000000000000000000011","title":"Sintel","year":2010,"Guid":[{"id":"imdb://tt0000011"}],"Media":[{"id":101,"Part":[{"id":1011,"duration":888000,"size":100,"file":"/demo/Sintel.mkv"}]}]}"#;

fn sintel() -> plx_plex::plex::Metadata {
    let json = format!(r#"{{"MediaContainer":{{"size":1,"Metadata":[{SINTEL_ROW}]}}}}"#);
    let mut container = serde_json::from_slice::<plx_plex::plex::Envelope>(json.as_bytes()).expect("parse").media_container;
    container.metadata.remove(0)
}

struct DemoShelf;

impl crate::app::watch_party_media::Library for DemoShelf {
    fn servers(&self) -> Vec<String> {
        vec!["m1".to_owned()]
    }

    fn item(&self, machine: &str, rating_key: &str) -> Option<plx_plex::plex::Metadata> {
        (machine == "m1" && rating_key == "11").then(sintel)
    }

    fn copies(
        &self,
        machine: &str,
        _query: &plx_plex::plex::TitleQuery,
    ) -> Result<plx_plex::plex::TitleCopies, plx_plex::plex::GuidLookupError> {
        let rows = if machine == "m1" { vec![sintel()] } else { Vec::new() };
        Ok(plx_plex::plex::TitleCopies { rows, route: Some(plx_plex::plex::FoundBy::Id) })
    }
}

struct Follower {
    playing: bool,
    base_ms: i64,
    since: Instant,
}

impl Follower {
    fn new() -> Follower {
        Follower { playing: false, base_ms: 0, since: Instant::now() }
    }

    fn position_ms(&self) -> i64 {
        let ran = if self.playing { i64::try_from(self.since.elapsed().as_millis()).unwrap_or(i64::MAX) } else { 0 };
        self.base_ms.saturating_add(ran)
    }
}

impl crate::app::watch_party_player::PlayerPort for Follower {
    fn file(&self) -> Option<crate::app::watch_party_player::PlayingFile> {
        Some(crate::app::watch_party_player::PlayingFile { machine: "m1".to_owned(), rating_key: "11".to_owned(), part_id: 1011 })
    }

    fn observe(&self) -> crate::app::watch_party_player::Observed {
        crate::app::watch_party_player::Observed {
            reads: plx_owp::party::Reads {
                position_ms: self.position_ms(),
                paused: !self.playing,
                buffering: false,
                duration_ms: Some(888_000),
                first_frame_shown: true,
                seek_accuracy_ms: 0,
            },
            progress: crate::app::watch_party_tracker::Progress { settled: true, paused: !self.playing, rate_permille: Some(1000) },
        }
    }

    fn run(
        &mut self,
        action: plx_owp::party::PlayerAction,
    ) -> Result<Option<crate::app::watch_party_tracker::Expect>, plx_owp::party::HostError> {
        let now = self.position_ms();
        match action {
            plx_owp::party::PlayerAction::Play => {
                self.base_ms = now;
                self.since = Instant::now();
                self.playing = true;
            }
            plx_owp::party::PlayerAction::Pause => {
                self.base_ms = now;
                self.playing = false;
            }
            plx_owp::party::PlayerAction::Seek { position_ms } => {
                self.base_ms = position_ms;
                self.since = Instant::now();
            }
            plx_owp::party::PlayerAction::SetRate { .. } => {}
        }
        Ok(None)
    }

    fn can_set_rate(&self) -> bool {
        false
    }

    fn in_player(&self) -> bool {
        true
    }
}

fn reported(peer: &Peer) -> plx_owp::message::PlayerState {
    peer.party.state().map_or(plx_owp::message::PlayerState::Idle, |state| state.player)
}

#[test]
#[ignore = "needs a local Open Watch Party relay, OWP_RELAY=http://127.0.0.1:<port>"]
fn scenario_2_set_media_the_other_finds_its_copy_both_ready_and_both_players_follow() {
    let _serial = plx_base::testlock::serial();
    ready();
    let base = env("OWP_RELAY", "http://127.0.0.1:<port>");
    let mut ann = Peer::shelved("Ann", &base);
    let mut ben = Peer::shelved("Ben", &base);
    a_room(&mut ann, &mut ben);
    ann.player = Some(Follower::new());
    until(&mut [&mut ann, &mut ben], "the shared media and the copy chosen on the other side", |peers| {
        peers[1].party.state().is_some_and(|state| state.choice.as_ref().is_some_and(|choice| choice.reference == "m1:11:101"))
    });
    ben.player = Some(Follower::new());
    until(&mut [&mut ann, &mut ben], "both players ready", |peers| {
        peers.iter().all(|peer| reported(peer) == plx_owp::message::PlayerState::Ready)
    });
    let play = ann.call(Request::Play);
    until(&mut [&mut ann, &mut ben], "both players playing", |peers| {
        matches!(peers[0].outcome(play), Some(Outcome::Done)) && peers.iter().all(|peer| peer.player.as_ref().is_some_and(|player| player.playing))
    });
    let pause = ann.call(Request::Pause);
    until(&mut [&mut ann, &mut ben], "both players paused", |peers| {
        matches!(peers[0].outcome(pause), Some(Outcome::Done)) && peers.iter().all(|peer| peer.player.as_ref().is_some_and(|player| !player.playing))
    });
    let (at_ann, at_ben) = (ann.player.as_ref().map_or(0, Follower::position_ms), ben.player.as_ref().map_or(0, Follower::position_ms));
    assert!((at_ann - at_ben).abs() < 1000, "Ann at {at_ann} ms, Ben at {at_ben} ms");
    assert_eq!(ann.party.unanswerable() + ben.party.unanswerable(), 0);
    ann.close();
    ben.close();
}

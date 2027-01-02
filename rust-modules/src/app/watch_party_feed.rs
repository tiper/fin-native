#![deny(clippy::wildcard_enum_match_arm)]

use plx_appkit::watch_party::{Asked, Failure, LineKind, Refusal, RoomLine, LINE_MS};
use plx_owp::json::Json;
use plx_owp::party::{view, Outcome, PartyEvent, PartyState};
use std::collections::BTreeMap;

pub(crate) fn refusal_of(code: &str) -> Refusal {
    match code {
        "room_not_found" => Refusal::NotFound,
        "room_full" => Refusal::Full,
        "room_locked" => Refusal::Locked,
        "invalid_code" => Refusal::InvalidCode,
        "relay_full" => Refusal::RelayFull,
        "unreachable" => Refusal::Unreachable,
        "already_in_room" => Refusal::Busy,
        "forbidden" => Refusal::NotAllowed,
        _ => Refusal::Other,
    }
}

pub(crate) fn line_kind(kind: &str, room: &Json) -> Option<LineKind> {
    Some(match kind {
        "play" => LineKind::Play,
        "pause" => LineKind::Pause,
        "seek" => LineKind::Seek { position_ms: view::int(room, "positionMs") },
        "rate" => LineKind::Rate { permille: (view::rate(room) * 1000.0).round() as i64 },
        "media" => LineKind::Media,
        _ => return None,
    })
}

fn host_of(state: &PartyState) -> Option<(String, String)> {
    let room = state.room.as_ref()?;
    let peer = view::peer_ids(room).into_iter().find(|peer| view::is_host(room, peer))?;
    let name = view::entry(room, &peer).and_then(|entry| view::text(&entry, "name")).unwrap_or_default();
    Some((peer, name))
}

#[derive(Default)]
pub(crate) struct PartyFeed {
    asked: BTreeMap<u64, Asked>,
    failure: Option<Failure>,
    line: Option<RoomLine>,
    line_at_ms: i64,
    serial: u32,
    host: Option<String>,
}

impl PartyFeed {
    pub(crate) fn ask(&mut self, call: u64, asked: Asked) {
        if asked != Asked::Press {
            self.failure = None;
        }
        self.asked.insert(call, asked);
    }

    pub(crate) fn refuse(&mut self, asked: Asked, code: &str) {
        self.failure = Some(Failure { asked, refusal: refusal_of(code) });
    }

    pub(crate) fn forget_failure(&mut self) {
        self.failure = None;
    }

    pub(crate) fn absorb(&mut self, outcomes: &[(u64, Outcome)]) {
        for (call, outcome) in outcomes {
            let Some(asked) = self.asked.remove(call) else { continue };
            match outcome {
                Outcome::Failed(error) if asked != Asked::Press => self.refuse(asked, &error.code),
                Outcome::Failed(_) | Outcome::Done | Outcome::Code(_) | Outcome::Answer(_) => {}
            }
        }
    }

    pub(crate) fn absorb_lines(&mut self, outcomes: &[(u64, Outcome)], events: &[PartyEvent], state: Option<&PartyState>, now_ms: i64) {
        for (call, outcome) in outcomes {
            if let (Some(Asked::Press), Outcome::Failed(error)) = (self.asked.get(call), outcome) {
                if error.code == "forbidden" {
                    self.show(LineKind::Forbidden, None, now_ms);
                }
            }
        }
        for event in events {
            if let PartyEvent::Action { kind, by, by_me: false, room, .. } = event {
                if let Some(kind) = line_kind(kind, room) {
                    let name = by.as_ref().and_then(|entry| view::text(entry, "name"));
                    self.show(kind, name, now_ms);
                }
            }
        }
        let Some(state) = state else { return };
        let host = host_of(state);
        let peer = host.as_ref().map(|(peer, _)| peer.clone());
        if let (Some(before), Some((now_peer, name))) = (self.host.as_ref(), host) {
            if *before != now_peer {
                let you = state.peer_id.as_deref() == Some(now_peer.as_str());
                self.show(LineKind::Host { you }, Some(name), now_ms);
            }
        }
        self.host = peer;
    }

    fn show(&mut self, kind: LineKind, by: Option<String>, now_ms: i64) {
        let seeking_on = matches!(
            (&self.line, kind),
            (Some(RoomLine { kind: LineKind::Seek { .. }, by: last, .. }), LineKind::Seek { .. }) if *last == by
        ) && now_ms - self.line_at_ms < LINE_MS;
        if !seeking_on {
            self.serial = self.serial.wrapping_add(1);
        }
        self.line = Some(RoomLine { serial: self.serial, kind, by });
        self.line_at_ms = now_ms;
    }

    pub(crate) fn line(&self) -> Option<&RoomLine> {
        self.line.as_ref()
    }

    pub(crate) fn failure(&self) -> Option<Failure> {
        self.failure
    }
}

const LOGGED_KINDS: [&str; 8] = ["play", "pause", "seek", "rate", "media", "stall", "ended", "host"];

const LOGGED_CODES: [&str; 19] = [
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
    "not_saved",
];

fn logged(text: &str, known: &[&'static str]) -> &'static str {
    known.iter().copied().find(|word| *word == text).unwrap_or("other")
}

pub(crate) fn outcome_line(call: u64, outcome: &Outcome) -> String {
    let said = match outcome {
        Outcome::Done => "done".to_owned(),
        Outcome::Code(_) => "room ok".to_owned(),
        Outcome::Answer(answer) => format!("answer {answer}"),
        Outcome::Failed(error) => format!("failed: {}", logged(&error.code, &LOGGED_CODES)),
    };
    format!("watchparty: call {call} {said}")
}

pub(crate) fn refusal_line(asked: Asked, code: &str) -> String {
    format!("watchparty: {asked:?} refused by the app: {}", logged(code, &LOGGED_CODES))
}

pub(crate) fn event_line(event: &PartyEvent) -> String {
    let said = match event {
        PartyEvent::Action { kind, by_me, .. } => format!("action {}{}", logged(kind, &LOGGED_KINDS), if *by_me { " (mine)" } else { "" }),
        PartyEvent::ParticipantJoined { .. } => "a participant joined".to_owned(),
        PartyEvent::ParticipantLeft { .. } => "a participant left".to_owned(),
        PartyEvent::Error { error } => format!("error {}", logged(&error.code, &LOGGED_CODES)),
        PartyEvent::ResolveFailed { .. } => "resolve failed".to_owned(),
        PartyEvent::PlayBlocked { .. } => "play blocked".to_owned(),
        PartyEvent::Ended { reason, error } => format!(
            "ended: {}{}",
            reason.name(),
            error.as_ref().map(|error| format!(" ({})", logged(&error.code, &LOGGED_CODES))).unwrap_or_default()
        ),
    };
    format!("watchparty: {said}")
}

pub(crate) fn state_line(state: &PartyState) -> String {
    format!("watchparty: {} host={} control={}", state.connection.name(), state.is_host, state.can_control)
}

pub(crate) fn lines(outcomes: &[(u64, Outcome)], events: &[PartyEvent], state: Option<&PartyState>) -> Vec<String> {
    let mut lines: Vec<String> = outcomes.iter().map(|(call, outcome)| outcome_line(*call, outcome)).collect();
    lines.extend(events.iter().map(event_line));
    if !lines.is_empty() {
        lines.extend(state.map(state_line));
    }
    lines
}

#[cfg(test)]
#[path = "watch_party_feed_tests.rs"]
mod tests;

#![deny(clippy::wildcard_enum_match_arm)]

use plx_appkit::watch_party::{Ending, Episode, Here, PartyView, Person, Phase, RoomClock, RoomMedia, Status};
use plx_owp::json::Json;
use plx_owp::message::MatchState;
use plx_owp::party::{view, Connection, EndReason, PartyState};

pub(crate) fn phase_of(state: &PartyState) -> Phase {
    let room = state.room.is_some();
    match state.connection {
        Connection::Idle => Phase::Outside,
        Connection::Connecting => Phase::Connecting,
        Connection::Connected if room => Phase::Room,
        Connection::Reconnecting if room => Phase::Reconnecting,
        Connection::Connected | Connection::Reconnecting => Phase::Connecting,
        Connection::Ended => match state.end_reason {
            None | Some(EndReason::Left) => Phase::Outside,
            Some(EndReason::Ended) => Phase::Ended(Ending::Ended),
            Some(EndReason::Kicked) => Phase::Ended(Ending::Kicked),
            Some(EndReason::Expired) => Phase::Ended(Ending::Expired),
            Some(EndReason::Replaced) => Phase::Ended(Ending::Replaced),
            Some(EndReason::Lost) => Phase::Ended(Ending::Lost),
        },
    }
}

pub(crate) fn status_of(entry: &Json, has_media: bool) -> Option<Status> {
    if !matches!(entry.get("connected"), Some(Json::Bool(true))) {
        return Some(Status::Joining);
    }
    if !has_media {
        return None;
    }
    let matched = entry.get("match").and_then(|report| view::text(report, "state"));
    match matched.as_deref() {
        Some("matched" | "mismatched") if view::text(entry, "player").as_deref() == Some("idle") => Some(Status::NotWatching),
        Some("matched" | "mismatched") => Some(Status::Playing),
        Some(_) | None => Some(Status::Choosing),
    }
}

pub(crate) fn here_of(state: &PartyState, playing: Option<&str>) -> Here {
    if state.media.is_none() {
        return Here::NoMedia;
    }
    if let Some((_, delta_ms)) = &state.mismatch {
        return Here::Mismatch { delta_ms: *delta_ms };
    }
    if let Some(choice) = &state.choice {
        return if playing == Some(choice.reference.as_str()) { Here::Watching } else { Here::Away };
    }
    match state.report.map(|report| report.state) {
        Some(MatchState::Unavailable) => Here::NoCopy,
        Some(MatchState::Searching | MatchState::Matched | MatchState::Mismatched) | None => Here::Looking,
    }
}

pub(crate) fn media_of(media: &Json) -> RoomMedia {
    let episode = media.get("series").map(|series| Episode {
        show: view::text(series, "title").unwrap_or_default(),
        season: media.get("season").and_then(Json::as_int),
        episode: media.get("episode").and_then(Json::as_int),
    });
    RoomMedia {
        title: view::text(media, "title").unwrap_or_default(),
        year: media.get("year").and_then(Json::as_int),
        episode,
        duration_ms: media.get("durationMs").and_then(Json::as_int),
    }
}

fn participants(room: &Json) -> &[Json] {
    let Some(Json::Array(entries)) = room.get("participants") else { return &[] };
    entries
}

fn person_of(entry: &Json, me: Option<&str>, has_media: bool) -> Person {
    let peer = view::text(entry, "peerId").unwrap_or_default();
    Person {
        you: me == Some(peer.as_str()),
        name: view::text(entry, "name").unwrap_or_default(),
        host: matches!(entry.get("host"), Some(Json::Bool(true))),
        status: status_of(entry, has_media),
        peer,
    }
}

fn waiting_on(room: &Json, people: &[Person]) -> Vec<String> {
    let Some(Json::Array(waiting)) = room.get("waitingOn") else { return Vec::new() };
    waiting
        .iter()
        .filter_map(Json::as_text)
        .filter_map(|peer| people.iter().find(|person| person.peer == peer.value && !person.you))
        .map(|person| person.name.clone())
        .collect()
}

fn clock_of(state: &PartyState, now_ms: i64, tick: u32) -> Option<RoomClock> {
    let room = state.room.as_ref()?;
    state.media.as_ref()?;
    Some(RoomClock {
        position_ms: state.room_position_ms(now_ms)?,
        running: state.room_running(now_ms),
        rate: view::rate(room),
        at_tick: tick,
    })
}

pub(crate) fn view_of(state: &PartyState, now_ms: i64, tick: u32, playing: Option<&str>) -> PartyView {
    let phase = phase_of(state);
    let Some(room) = state.room.as_ref().filter(|_| phase != Phase::Outside) else {
        return PartyView { phase, ..PartyView::default() };
    };
    let has_media = state.media.is_some();
    let me = state.peer_id.as_deref();
    let people: Vec<Person> = participants(room).iter().map(|entry| person_of(entry, me, has_media)).collect();
    PartyView {
        phase,
        code: view::text(room, "code").and_then(|code| plx_owp::code::format(&code)).unwrap_or_default(),
        host: state.is_host,
        everyone_controls: view::everyone_controls(room),
        locked: matches!(room.get("locked"), Some(Json::Bool(true))),
        can_control: state.can_control,
        waiting_on: waiting_on(room, &people),
        people,
        media: state.media.as_ref().map(media_of),
        here: here_of(state, playing),
        chosen_key: None,
        clock: clock_of(state, now_ms, tick),
        failure: None,
        name: String::new(),
        relay: None,
        notice_due: false,
        offered: false,
        line: None,
        attached: playing.is_some(),
        gone: false,
        rooms: Default::default(),
    }
}

#[cfg(test)]
#[path = "watch_party_view_tests.rs"]
mod tests;

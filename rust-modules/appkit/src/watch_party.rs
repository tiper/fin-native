#![deny(clippy::wildcard_enum_match_arm)]

pub mod finnative;

pub const CLOCK_SLACK_MS: i64 = 250;
pub const LINE_MS: i64 = 4000;
pub const CODE_LETTERS: &str = "23456789ABCDEFGHJKMNPQRSTUVWXYZ";
pub const CODE_LENGTH: usize = 6;

pub fn code_from(typed: &str) -> String {
    typed
        .chars()
        .map(|c| c.to_ascii_uppercase())
        .filter(|c| CODE_LETTERS.contains(*c))
        .take(CODE_LENGTH)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Outside,
    Connecting,
    Room,
    Reconnecting,
    Ended(Ending),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Ended,
    Kicked,
    Expired,
    Replaced,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Joining,
    Playing,
    Choosing,
    NotWatching,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub peer: String,
    pub name: String,
    pub you: bool,
    pub host: bool,
    pub status: Option<Status>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    pub show: String,
    pub season: Option<i64>,
    pub episode: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomMedia {
    pub title: String,
    pub year: Option<i64>,
    pub episode: Option<Episode>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Here {
    #[default]
    NoMedia,
    Looking,
    Watching,
    Away,
    Mismatch { delta_ms: i64 },
    NoCopy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    Create,
    Join,
    Leave,
    End,
    Control,
    Lock,
    MakeHost,
    Accept,
    Decline,
    SearchAgain,
    Notice,
    Relay,
    Press,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    NotFound,
    Full,
    Locked,
    InvalidCode,
    RelayFull,
    Unreachable,
    Busy,
    NotAllowed,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub asked: Asked,
    pub refusal: Refusal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchPartyReq {
    Create,
    Join { code: String },
    Leave,
    End,
    EveryoneControls(bool),
    Lock(bool),
    MakeHost { peer: String },
    AcceptMismatch,
    DeclineMismatch,
    SearchAgain,
    AcceptNotice,
    UseRelay { base: Option<String> },
    Rejoin { code: String },
}

impl WatchPartyReq {
    pub fn asked(&self) -> Asked {
        match self {
            WatchPartyReq::Create => Asked::Create,
            WatchPartyReq::Join { .. } | WatchPartyReq::Rejoin { .. } => Asked::Join,
            WatchPartyReq::Leave => Asked::Leave,
            WatchPartyReq::End => Asked::End,
            WatchPartyReq::EveryoneControls(_) => Asked::Control,
            WatchPartyReq::Lock(_) => Asked::Lock,
            WatchPartyReq::MakeHost { .. } => Asked::MakeHost,
            WatchPartyReq::AcceptMismatch => Asked::Accept,
            WatchPartyReq::DeclineMismatch => Asked::Decline,
            WatchPartyReq::SearchAgain => Asked::SearchAgain,
            WatchPartyReq::AcceptNotice => Asked::Notice,
            WatchPartyReq::UseRelay { .. } => Asked::Relay,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Play,
    Pause,
    Seek { position_ms: i64 },
    Rate { permille: i64 },
    Media,
    Host { you: bool },
    Forbidden,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomLine {
    pub serial: u32,
    pub kind: LineKind,
    pub by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoomClock {
    pub position_ms: i64,
    pub running: bool,
    pub rate: f64,
    pub at_tick: u32,
}

impl RoomClock {
    pub fn at(&self, tick: u32) -> i64 {
        if !self.running {
            return self.position_ms;
        }
        let elapsed = i64::from(tick.wrapping_sub(self.at_tick));
        self.position_ms.saturating_add((elapsed as f64 * self.rate).round() as i64)
    }

    pub fn same_course(&self, other: &RoomClock) -> bool {
        self.running == other.running && self.rate == other.rate && (self.at(other.at_tick) - other.position_ms).abs() <= CLOCK_SLACK_MS
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PartyView {
    pub phase: Phase,
    pub code: String,
    pub host: bool,
    pub everyone_controls: bool,
    pub locked: bool,
    pub can_control: bool,
    pub people: Vec<Person>,
    pub media: Option<RoomMedia>,
    pub here: Here,
    pub chosen_key: Option<String>,
    pub clock: Option<RoomClock>,
    pub waiting_on: Vec<String>,
    pub failure: Option<Failure>,
    pub name: String,
    pub relay: Option<String>,
    pub notice_due: bool,
    pub offered: bool,
    pub line: Option<RoomLine>,
    pub attached: bool,
    pub gone: bool,
    pub rooms: Option<finnative::Rooms>,
}

pub fn speed_text(permille: i64) -> String {
    format!("{}×", plx_os::i18n::current().decimal(permille / 10, 2).trim_end_matches('0').trim_end_matches(['.', ',']))
}

pub fn line_text(line: &RoomLine, title: &str) -> String {
    use plx_os::i18n::msg;
    let by = line.by.as_deref().filter(|name| !name.is_empty());
    match (line.kind, by) {
        (LineKind::Play, Some(name)) => msg::watch_party_line_play(name),
        (LineKind::Play, None) => msg::watch_party_line_play_room().to_owned(),
        (LineKind::Pause, Some(name)) => msg::watch_party_line_pause(name),
        (LineKind::Pause, None) => msg::watch_party_line_pause_room().to_owned(),
        (LineKind::Seek { position_ms }, Some(name)) => msg::watch_party_line_seek(name, &plx_ui::fmt::clock(position_ms)),
        (LineKind::Seek { position_ms }, None) => msg::watch_party_line_seek_room(&plx_ui::fmt::clock(position_ms)),
        (LineKind::Rate { permille }, Some(name)) => msg::watch_party_line_rate(name, &speed_text(permille)),
        (LineKind::Rate { permille }, None) => msg::watch_party_line_rate_room(&speed_text(permille)),
        (LineKind::Media, Some(name)) => msg::watch_party_line_media(name, title),
        (LineKind::Media, None) => msg::watch_party_line_media_room(title),
        (LineKind::Host { you: true }, _) => msg::watch_party_line_host_you().to_owned(),
        (LineKind::Host { you: false }, Some(name)) => msg::watch_party_line_host(name),
        (LineKind::Host { you: false }, None) => String::new(),
        (LineKind::Forbidden, _) => msg::watch_party_line_forbidden().to_owned(),
    }
}

pub fn status_text(status: Status) -> &'static str {
    use plx_os::i18n::msg;
    match status {
        Status::Joining => msg::watch_party_status_joining(),
        Status::Playing => msg::watch_party_status_playing(),
        Status::Choosing => msg::watch_party_status_choosing(),
        Status::NotWatching => msg::watch_party_status_not_watching(),
    }
}

pub fn person_label(person: &Person) -> String {
    if person.you {
        plx_os::i18n::msg::watch_party_you(&person.name)
    } else {
        person.name.clone()
    }
}

pub fn makes_host(view: &PartyView, person: &Person) -> bool {
    view.host && !person.you && person.status != Some(Status::Joining)
}

pub fn mismatch_body(delta_ms: i64) -> String {
    use plx_os::i18n::msg;
    let delta = plx_ui::fmt::clock(delta_ms.abs());
    if delta_ms < 0 {
        msg::watch_party_mismatch_shorter(&delta)
    } else {
        msg::watch_party_mismatch_longer(&delta)
    }
}

pub fn notice_paragraphs(name: &str) -> Vec<std::borrow::Cow<'static, str>> {
    use plx_os::i18n::msg;
    vec![
        std::borrow::Cow::Borrowed(msg::watch_party_notice_body()),
        std::borrow::Cow::Owned(msg::watch_party_seen_as(name)),
        std::borrow::Cow::Borrowed(msg::watch_party_notice_link()),
    ]
}

pub fn party_row(view: &PartyView) -> Option<Option<usize>> {
    (view.offered || view.in_room()).then(|| view.people_in_room())
}

pub fn shareable(ps: &plx_media::route::PlaybackSession) -> bool {
    !plx_media::route::is_live(ps)
        && !plx_media::route::is_preview(ps)
        && matches!(plx_media::route::cur_kind(ps), "movie" | "episode" | "clip")
        && plx_media::player::state(ps) != plx_media::player::PlaybackState::Error
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomAsk {
    Notice,
    MakeHost { peer: String, name: String },
    StopForEveryone,
    Mismatch { delta_ms: i64 },
    Ended { by: String },
    Gone { code: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Seen {
    watching: bool,
    host: bool,
    host_name: String,
    mismatch: bool,
    gone: bool,
}

impl Seen {
    fn of(view: &PartyView) -> Seen {
        Seen {
            watching: view.in_room() && view.attached,
            host: view.host,
            host_name: view.people.iter().find(|person| person.host).map(|person| person.name.clone()).unwrap_or_default(),
            mismatch: matches!(view.here, Here::Mismatch { .. }),
            gone: view.gone,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AskWatch {
    seen: Option<Seen>,
}

impl AskWatch {
    pub fn follow(&mut self, view: &PartyView) -> Option<RoomAsk> {
        let before = self.seen.replace(Seen::of(view))?;
        if view.gone && !before.gone {
            return Some(RoomAsk::Gone { code: view.code.clone() });
        }
        if before.watching && !before.host && view.phase == Phase::Ended(Ending::Ended) {
            return Some(RoomAsk::Ended { by: before.host_name });
        }
        match view.here {
            Here::Mismatch { delta_ms } if !before.mismatch && view.in_room() => Some(RoomAsk::Mismatch { delta_ms }),
            Here::NoMedia | Here::Looking | Here::Watching | Here::Away | Here::NoCopy | Here::Mismatch { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LineShown {
    primed: bool,
    last: Option<RoomLine>,
    text: String,
    until: u32,
    waiting: Option<String>,
}

impl LineShown {
    pub fn follow(&mut self, view: &PartyView, now: u32) -> bool {
        self.waiting = view.waiting_text();
        let primed = std::mem::replace(&mut self.primed, true);
        let last = std::mem::replace(&mut self.last, view.line.clone());
        let Some(line) = view.line.as_ref() else { return false };
        if !primed || last.as_ref() == Some(line) {
            return false;
        }
        let title = view.media.as_ref().map_or("", |media| media.title.as_str());
        self.text = line_text(line, title);
        let new = last.is_none_or(|last| last.serial != line.serial);
        if new || now < self.until {
            self.until = now.wrapping_add(LINE_MS as u32).max(1);
        }
        new
    }

    pub fn shown(&self, now: u32) -> Option<&str> {
        let live = self.until != 0 && (self.until.wrapping_sub(now) as i32) > 0;
        if live && !self.text.is_empty() {
            return Some(self.text.as_str());
        }
        self.waiting.as_deref()
    }

    pub fn busy(&self, busy: crate::player_hud::Busy) -> crate::player_hud::Busy {
        match busy {
            crate::player_hud::Busy::None if self.waiting.is_some() => crate::player_hud::Busy::Transport,
            crate::player_hud::Busy::None | crate::player_hud::Busy::Readout(..) | crate::player_hud::Busy::Transport => busy,
        }
    }
}

impl PartyView {
    pub fn waiting_text(&self) -> Option<String> {
        let first = self.waiting_on.first().filter(|_| self.in_room())?;
        Some(plx_os::i18n::msg::watch_party_line_waiting(first))
    }

    pub fn leaving_stops_others(&self) -> bool {
        self.in_room() && self.host && self.attached && self.people.len() > 1
    }

    pub fn in_room(&self) -> bool {
        matches!(self.phase, Phase::Room | Phase::Reconnecting)
    }

    pub fn people_in_room(&self) -> Option<usize> {
        self.in_room().then_some(self.people.len())
    }

    pub fn host_name(&self) -> Option<&str> {
        self.people.iter().find(|person| person.host).map(|person| person.name.as_str())
    }

    pub fn carry_from(&mut self, before: &PartyView) {
        if let (Some(now), Some(then)) = (self.clock, before.clock) {
            if then.same_course(&now) {
                self.clock = Some(then);
            }
        }
        if matches!(self.phase, Phase::Ended(_)) && self.code.is_empty() {
            self.code.clone_from(&before.code);
        }
    }
}

#[cfg(test)]
#[path = "watch_party_tests.rs"]
mod tests;

use plx_net::net::{self, Tls};
use plx_net::ws::{self, Dial, End, Event, Outbox};
use crate::app::watch_party_media::{self as copies, Resolution};
use crate::app::watch_party_player::PlayingFile;
use plx_owp::json::Json;
use plx_owp::party::NetEvent;
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

pub(crate) type Key = (u64, u64);

pub(crate) const RELAY_SILENCE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Arrival {
    Net { key: Key, event: NetEvent },
    Got { key: Key, body: Option<String> },
    Resolved { key: Key, resolution: Resolution },
    Probed { key: Key, duration_ms: Option<i64> },
    Described { key: Key, described: Option<(Json, String)> },
}

pub(crate) fn ending(end: &End, opened: bool) -> Option<NetEvent> {
    match (end, opened) {
        (End::Cancelled, _) => None,
        (End::Refused(_), _) | (_, false) => Some(NetEvent::OpenFailed),
        (End::Closed { code, .. }, true) => Some(NetEvent::Closed(*code)),
        (End::Failed(fault), true) => Some(NetEvent::Closed(fault.close_code())),
        (End::NoEntropy | End::Lost | End::TimedOut | End::Idle, true) => Some(NetEvent::Closed(None)),
    }
}

pub(crate) fn unit_from(bytes: [u8; 8]) -> f64 {
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}

fn urandom_unit() -> Option<f64> {
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes)).ok()?;
    Some(unit_from(bytes))
}

struct Conn {
    outbox: Option<Outbox>,
    cancel: Arc<AtomicBool>,
}

type Shelf = std::sync::Arc<dyn copies::Library + Send + Sync>;

struct Live {
    sender: Sender<Arrival>,
    receiver: Receiver<Arrival>,
    conns: BTreeMap<Key, Conn>,
    shelf: Option<Shelf>,
}

impl Live {
    fn new() -> Live {
        let (sender, receiver) = mpsc::channel();
        Live { sender, receiver, conns: BTreeMap::new(), shelf: None }
    }

    fn open(&mut self, key: Key, url: String) {
        let cancel = Arc::new(AtomicBool::new(false));
        let Some((outbox, inbox)) = ws::channel() else {
            let _ = self.sender.send(Arrival::Net { key, event: NetEvent::OpenFailed });
            return;
        };
        let sender = self.sender.clone();
        let stop = Arc::clone(&cancel);
        let started = plx_base::task::spawn_off_frame("watch-party", move |off| {
            let mut opened = false;
            let mut on = |event: Event| {
                let event = match event {
                    Event::Opened => {
                        opened = true;
                        NetEvent::Opened
                    }
                    Event::Text(text) => NetEvent::Text(text),
                    Event::Binary(_) | Event::Closed { .. } | Event::Failed(_) => return,
                };
                let _ = sender.send(Arrival::Net { key, event });
                plx_machine::present::wake_from_worker();
            };
            let dial = Dial { url: &url, trust: Tls::Ca, limit: plx_owp::message::MAX_RELAY_MESSAGE_BYTES, idle: RELAY_SILENCE };
            let end = ws::run(off, dial, &stop, inbox, &mut on);
            if let Some(event) = ending(&end, opened) {
                let _ = sender.send(Arrival::Net { key, event });
            }
            plx_machine::present::wake_from_worker();
        });
        if started {
            self.conns.insert(key, Conn { outbox: Some(outbox), cancel });
        } else {
            let _ = self.sender.send(Arrival::Net { key, event: NetEvent::OpenFailed });
        }
    }

    fn send(&mut self, key: Key, text: String) {
        if let Some(outbox) = self.conns.get(&key).and_then(|conn| conn.outbox.as_ref()) {
            let _ = outbox.text(text);
        }
    }

    fn close(&mut self, key: Key, code: u16) {
        if let Some(outbox) = self.conns.get_mut(&key).and_then(|conn| conn.outbox.take()) {
            let _ = outbox.close(code, String::new());
        }
    }

    fn get(&mut self, key: Key, url: String) {
        let sender = self.sender.clone();
        let started = plx_base::task::spawn_off_frame("watch-party-list", move |_off| {
            let body = match net::strict_get(&url) {
                Ok(body) => Some(body),
                Err(failure) => {
                    plx_base::eventlog::log(&format!("watchparty: relay list fetch failed: {failure:?}"));
                    None
                }
            };
            let _ = sender.send(Arrival::Got { key, body });
            plx_machine::present::wake_from_worker();
        });
        if !started {
            let _ = self.sender.send(Arrival::Got { key, body: None });
        }
    }

    fn library(&self) -> Shelf {
        self.shelf.clone().unwrap_or_else(|| std::sync::Arc::new(copies::Servers::now()))
    }

    fn resolve(&mut self, key: Key, media: Json) {
        let servers = self.library();
        let sender = self.sender.clone();
        let started = plx_base::task::spawn_off_frame("watch-party-resolve", move |_off| {
            let resolution = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| copies::resolve(&media, &*servers)))
                .unwrap_or_else(|_| Resolution::failed("the resolver failed"));
            let _ = sender.send(Arrival::Resolved { key, resolution });
            plx_machine::present::wake_from_worker();
        });
        if !started {
            let _ = self.sender.send(Arrival::Resolved { key, resolution: Resolution::failed("the resolver could not start") });
        }
    }

    fn probe(&mut self, key: Key, candidate: String) {
        let servers = self.library();
        let sender = self.sender.clone();
        let started = plx_base::task::spawn_off_frame("watch-party-probe", move |_off| {
            let duration_ms =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| copies::probe(&candidate, &*servers))).unwrap_or(None);
            let _ = sender.send(Arrival::Probed { key, duration_ms });
            plx_machine::present::wake_from_worker();
        });
        if !started {
            let _ = self.sender.send(Arrival::Probed { key, duration_ms: None });
        }
    }

    fn describe(&mut self, key: Key, file: PlayingFile, duration_ms: Option<i64>) {
        let servers = self.library();
        let sender = self.sender.clone();
        let started = plx_base::task::spawn_off_frame("watch-party-describe", move |_off| {
            let described = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                copies::describe_playing(&file.machine, &file.rating_key, file.part_id, duration_ms, &*servers)
            }))
            .unwrap_or(None);
            let _ = sender.send(Arrival::Described { key, described });
            plx_machine::present::wake_from_worker();
        });
        if !started {
            let _ = self.sender.send(Arrival::Described { key, described: None });
        }
    }

    fn poll(&mut self) -> Option<Arrival> {
        let arrival = match self.receiver.try_recv() {
            Ok(arrival) => arrival,
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return None,
        };
        if let Arrival::Net { key, event: NetEvent::OpenFailed | NetEvent::Closed(_) } = &arrival {
            self.conns.remove(key);
        }
        Some(arrival)
    }

    fn abandon(&mut self) {
        for conn in self.conns.values() {
            conn.cancel.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct Fixture {
    pub opened: Vec<(Key, String)>,
    pub sent: Vec<(Key, String)>,
    pub closed: Vec<(Key, u16)>,
    pub fetched: Vec<(Key, String)>,
    pub resolves: Vec<(Key, Json)>,
    pub probes: Vec<(Key, String)>,
    pub describes: Vec<(Key, PlayingFile)>,
    pub draws: std::collections::VecDeque<f64>,
    pub drawn: usize,
    pub arrivals: std::collections::VecDeque<Arrival>,
    pub abandoned: bool,
    live: std::collections::BTreeSet<Key>,
}

#[cfg(test)]
impl Fixture {
    pub fn arrive(&mut self, arrival: Arrival) {
        self.arrivals.push_back(arrival);
    }
}

enum Resources {
    Live(Live),
    #[cfg(test)]
    Fixture(Fixture),
}

pub(crate) struct WatchPartyAdapter {
    resources: Resources,
}

impl WatchPartyAdapter {
    #[cfg(test)]
    pub(crate) fn live_with_shelf(shelf: Shelf) -> Self {
        let mut live = Live::new();
        live.shelf = Some(shelf);
        Self { resources: Resources::Live(live) }
    }

    pub(crate) fn live() -> Self {
        Self { resources: Resources::Live(Live::new()) }
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self { resources: Resources::Fixture(Fixture::default()) }
    }

    #[cfg(test)]
    pub(crate) fn fixture_mut(&mut self) -> &mut Fixture {
        match &mut self.resources {
            Resources::Fixture(fixture) => fixture,
            Resources::Live(_) => panic!("a live WatchPartyAdapter has no fixture"),
        }
    }

    pub(crate) fn open(&mut self, key: Key, url: String) {
        match &mut self.resources {
            Resources::Live(live) => live.open(key, url),
            #[cfg(test)]
            Resources::Fixture(fixture) => {
                fixture.live.insert(key);
                fixture.opened.push((key, url));
            }
        }
    }

    pub(crate) fn send(&mut self, key: Key, text: String) {
        match &mut self.resources {
            Resources::Live(live) => live.send(key, text),
            #[cfg(test)]
            Resources::Fixture(fixture) => fixture.sent.push((key, text)),
        }
    }

    pub(crate) fn close(&mut self, key: Key, code: u16) {
        match &mut self.resources {
            Resources::Live(live) => live.close(key, code),
            #[cfg(test)]
            Resources::Fixture(fixture) => fixture.closed.push((key, code)),
        }
    }

    pub(crate) fn get(&mut self, key: Key, url: String) {
        match &mut self.resources {
            Resources::Live(live) => live.get(key, url),
            #[cfg(test)]
            Resources::Fixture(fixture) => fixture.fetched.push((key, url)),
        }
    }

    pub(crate) fn resolve(&mut self, key: Key, media: Json) {
        match &mut self.resources {
            Resources::Live(live) => live.resolve(key, media),
            #[cfg(test)]
            Resources::Fixture(fixture) => fixture.resolves.push((key, media)),
        }
    }

    pub(crate) fn probe(&mut self, key: Key, candidate: String) {
        match &mut self.resources {
            Resources::Live(live) => live.probe(key, candidate),
            #[cfg(test)]
            Resources::Fixture(fixture) => fixture.probes.push((key, candidate)),
        }
    }

    pub(crate) fn describe(&mut self, key: Key, file: PlayingFile, duration_ms: Option<i64>) {
        match &mut self.resources {
            Resources::Live(live) => live.describe(key, file, duration_ms),
            #[cfg(test)]
            Resources::Fixture(fixture) => fixture.describes.push((key, file)),
        }
    }

    pub(crate) fn draw(&mut self) -> f64 {
        let drawn = match &mut self.resources {
            Resources::Live(_) => urandom_unit(),
            #[cfg(test)]
            Resources::Fixture(fixture) => {
                fixture.drawn += 1;
                fixture.draws.pop_front()
            }
        };
        drawn.unwrap_or_else(|| {
            plx_base::eventlog::log("watchparty: no random number for the reconnect backoff; it waits without jitter");
            0.5
        })
    }

    pub(crate) fn poll(&mut self) -> Option<Arrival> {
        match &mut self.resources {
            Resources::Live(live) => live.poll(),
            #[cfg(test)]
            Resources::Fixture(fixture) => {
                let arrival = fixture.arrivals.pop_front()?;
                if let Arrival::Net { key, event: NetEvent::OpenFailed | NetEvent::Closed(_) } = &arrival {
                    fixture.live.remove(key);
                }
                Some(arrival)
            }
        }
    }

    pub(crate) fn idle(&self) -> bool {
        match &self.resources {
            Resources::Live(live) => live.conns.is_empty(),
            #[cfg(test)]
            Resources::Fixture(fixture) => fixture.live.is_empty(),
        }
    }

    pub(crate) fn abandon(&mut self) {
        match &mut self.resources {
            Resources::Live(live) => live.abandon(),
            #[cfg(test)]
            Resources::Fixture(fixture) => fixture.abandoned = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_net::ws::{Fault, Refusal};

    #[test]
    fn every_end_of_a_socket_reads_as_the_party_expects() {
        let closed = |code| End::Closed { code, reason: String::new() };
        let table = [
            (End::Refused(Refusal::Url), false, Some(NetEvent::OpenFailed)),
            (End::NoEntropy, false, Some(NetEvent::OpenFailed)),
            (closed(Some(1000)), false, Some(NetEvent::OpenFailed)),
            (End::Failed(Fault::TooBig), false, Some(NetEvent::OpenFailed)),
            (End::Lost, false, Some(NetEvent::OpenFailed)),
            (End::TimedOut, false, Some(NetEvent::OpenFailed)),
            (End::Idle, false, Some(NetEvent::OpenFailed)),
            (End::Cancelled, false, None),
            (closed(Some(1000)), true, Some(NetEvent::Closed(Some(1000)))),
            (closed(None), true, Some(NetEvent::Closed(None))),
            (End::Failed(Fault::TooBig), true, Some(NetEvent::Closed(Some(1009)))),
            (End::Failed(Fault::InvalidText), true, Some(NetEvent::Closed(Some(1007)))),
            (End::Lost, true, Some(NetEvent::Closed(None))),
            (End::TimedOut, true, Some(NetEvent::Closed(None))),
            (End::Idle, true, Some(NetEvent::Closed(None))),
            (End::NoEntropy, true, Some(NetEvent::Closed(None))),
            (End::Cancelled, true, None),
        ];
        for (end, opened, expected) in table {
            assert_eq!(ending(&end, opened), expected, "{end:?} opened={opened}");
        }
    }

    #[test]
    fn a_draw_is_a_unit_interval_number() {
        assert_eq!(unit_from([0; 8]), 0.0);
        let top = unit_from([0xff; 8]);
        assert!(top < 1.0 && top > 0.999_999, "{top}");
    }

    #[test]
    fn a_close_leaves_the_cancel_flag_down_so_the_relay_gets_the_code() {
        let mut live = Live::new();
        let (outbox, _inbox) = ws::channel().expect("a channel");
        let cancel = Arc::new(AtomicBool::new(false));
        live.conns.insert((1, 1), Conn { outbox: Some(outbox), cancel: Arc::clone(&cancel) });
        live.close((1, 1), 1000);
        assert!(!cancel.load(Ordering::Acquire));
        assert!(live.conns.get(&(1, 1)).is_some_and(|conn| conn.outbox.is_none()));
        live.send((1, 1), "late".to_owned());
        live.abandon();
        assert!(cancel.load(Ordering::Acquire));
    }
}

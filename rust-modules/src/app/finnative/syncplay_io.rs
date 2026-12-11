//! The SyncPlay driver's IO ([`super::syncplay`]): its requests run on workers and come back as
//! addressed [`Arrival`]s (the group's own requests one at a time, in the order sent, so the server
//! never reads a `Ready` before the `Buffering` it answers, or a `New` before the `Leave`), the socket's messages come from `plx_jellyfin::jellyfin::syncplay`'s queue,
//! and a fixture stands in for both in tests.

use plx_appkit::watch_party::{Episode, RoomMedia};
use plx_jellyfin::jellyfin::syncplay::{self, Answer, Heard, Request};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

/// What the group's item is, for the Watch Party page and the launch that opens it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Described {
    pub media: RoomMedia,
    /// The server's machine identifier.
    pub machine: String,
    /// The item's first version, which a launch opens unless the viewer chose another.
    pub version: i64,
}

impl Described {
    pub(crate) fn of(machine: String, m: &plx_plex::plex::Metadata) -> Described {
        let episode = (m.kind == "episode").then(|| Episode {
            show: m.grandparent_title.clone(),
            season: m.parent_index,
            episode: Some(m.index).filter(|i| *i > 0),
        });
        Described {
            media: RoomMedia {
                title: m.title.clone(),
                year: Some(m.year).filter(|y| *y > 0),
                episode,
                duration_ms: Some(m.duration).filter(|ms| *ms > 0),
            },
            machine,
            version: m.media.first().map_or(0, |media| media.id.0),
        }
    }
}

/// What came back.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Arrival {
    /// The answer to request `id`.
    Answer(u64, Answer),
    /// What `item` is, or `None` when it could not be read.
    Described(String, Option<Described>),
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct Fixture {
    pub sent: Vec<(u64, Request)>,
    pub described: Vec<String>,
    pub arrivals: VecDeque<Arrival>,
    pub heard: VecDeque<Heard>,
}

pub(crate) enum Io {
    Live(Live),
    #[cfg(test)]
    Fixture(Fixture),
}

impl Io {
    pub(crate) fn live() -> Io {
        Io::Live(Live::default())
    }

    /// Run `request` on a worker; its answer arrives as [`Arrival::Answer`] under `id`.
    pub(crate) fn send(&mut self, id: u64, request: Request) {
        match self {
            // Reads change nothing on the server, so they need no turn.
            Io::Live(live) if matches!(request, Request::List | Request::Time) => {
                let unanswered = Arrival::Answer(id, syncplay::answer(&request, None, &[]));
                live.spawn("syncplay-read", unanswered, move || Arrival::Answer(id, syncplay::send(&request)));
            }
            Io::Live(live) => live.queue(id, request),
            #[cfg(test)]
            Io::Fixture(fixture) => fixture.sent.push((id, request)),
        }
    }

    /// Read what `item` is on a worker; it arrives as [`Arrival::Described`].
    pub(crate) fn describe(&mut self, item: &str) {
        match self {
            Io::Live(live) => {
                let item = item.to_owned();
                let unread = Arrival::Described(item.clone(), None);
                live.spawn("syncplay-describe", unread, move || {
                    let client = plx_jellyfin::jellyfin::backend::instance().and_then(|backend| backend.client());
                    let described = client.and_then(|c| {
                        let machine = c.session()?.server_id.clone();
                        Some(Described::of(machine, &c.metadata(&item)?))
                    });
                    Arrival::Described(item, described)
                });
            }
            #[cfg(test)]
            Io::Fixture(fixture) => fixture.described.push(item.to_owned()),
        }
    }

    /// Everything that came back since the last call, oldest first.
    pub(crate) fn arrivals(&mut self) -> Vec<Arrival> {
        match self {
            Io::Live(live) => std::mem::take(&mut *lock(&live.arrivals)).into(),
            #[cfg(test)]
            Io::Fixture(fixture) => fixture.arrivals.drain(..).collect(),
        }
    }

    /// The group's socket messages since the last call, oldest first.
    pub(crate) fn heard(&mut self) -> Vec<Heard> {
        match self {
            Io::Live(_) => syncplay::take(),
            #[cfg(test)]
            Io::Fixture(fixture) => fixture.heard.drain(..).collect(),
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture(&mut self) -> &mut Fixture {
        match self {
            Io::Fixture(fixture) => fixture,
            Io::Live(_) => panic!("a live SyncPlay IO has no fixture"),
        }
    }
}

/// The live side: what came back, and the group's requests waiting their turn.
#[derive(Default)]
pub(crate) struct Live {
    arrivals: Arc<Mutex<VecDeque<Arrival>>>,
    outbox: Arc<Mutex<Outbox>>,
}

#[derive(Default)]
struct Outbox {
    waiting: VecDeque<(u64, Request)>,
    /// A worker is sending them; it ends when none is left.
    sending: bool,
}

impl Live {
    /// Send `request` after every request queued before it, on one worker for the lot.
    fn queue(&self, id: u64, request: Request) {
        let mut outbox = lock(&self.outbox);
        outbox.waiting.push_back((id, request));
        if std::mem::replace(&mut outbox.sending, true) {
            return;
        }
        drop(outbox);
        let (queued, arrivals) = (Arc::clone(&self.outbox), Arc::clone(&self.arrivals));
        let started = plx_base::task::spawn_off_frame("syncplay", move |_| loop {
            let next = {
                let mut outbox = lock(&queued);
                let next = outbox.waiting.pop_front();
                outbox.sending = next.is_some();
                next
            };
            let Some((id, request)) = next else { return };
            let answer = syncplay::send(&request);
            arrive(&arrivals, Arrival::Answer(id, answer));
        });
        if !started {
            plx_base::eventlog::log("syncplay: no worker for the group's requests");
            let mut outbox = lock(&self.outbox);
            outbox.sending = false;
            for (id, request) in outbox.waiting.drain(..) {
                lock(&self.arrivals).push_back(Arrival::Answer(id, syncplay::answer(&request, None, &[])));
            }
        }
    }

    /// Run `work` on a worker and queue what it returns; `failed` arrives at once when no worker starts.
    fn spawn(&self, what: &'static str, failed: Arrival, work: impl FnOnce() -> Arrival + Send + 'static) {
        let arrivals = Arc::clone(&self.arrivals);
        if !plx_base::task::spawn_off_frame(what, move |_| arrive(&arrivals, work())) {
            plx_base::eventlog::log(&format!("syncplay: no worker for {what}"));
            lock(&self.arrivals).push_back(failed);
        }
    }
}

fn arrive(arrivals: &Mutex<VecDeque<Arrival>>, arrival: Arrival) {
    lock(arrivals).push_back(arrival);
    plx_machine::present::wake_from_worker();
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

//! The SyncPlay driver's IO (`super::SyncPlay`): requests and item lookups run on workers and come
//! back as addressed [`Arrival`]s, and the socket's messages come from
//! `plx_jellyfin::jellyfin::syncplay`'s queue. The group's own requests go one at a time, in the
//! order sent, so the server never reads a `Ready` before the `Buffering` it answers, or a `New`
//! before the `Leave`; reads (the room list, the clock), which change nothing, go at once.

use plx_appkit::watch_party::{Episode, RoomMedia};
use plx_jellyfin::jellyfin::syncplay::{self, Answer, Heard, Request};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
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

#[derive(Default)]
pub(crate) struct Io {
    arrivals: Arc<Arrivals>,
    outbox: Arc<Mutex<Outbox>>,
}

#[derive(Default)]
struct Arrivals {
    queue: Mutex<VecDeque<Arrival>>,
    /// Set with every push, so a frame with nothing back takes no lock.
    waiting: AtomicBool,
}

#[derive(Default)]
struct Outbox {
    waiting: VecDeque<(u64, Request)>,
    /// A worker is sending them; it ends when none is left.
    sending: bool,
}

impl Io {
    /// Run `request` on a worker; its answer arrives as [`Arrival::Answer`] under `id`.
    pub(crate) fn send(&self, id: u64, request: Request) {
        if matches!(request, Request::List | Request::Time) {
            let unanswered = Arrival::Answer(id, syncplay::answer(&request, None, &[]));
            self.spawn("syncplay-read", unanswered, move || Arrival::Answer(id, syncplay::send(&request)));
        } else {
            self.queue(id, request);
        }
    }

    /// Read what `item` is on a worker; it arrives as [`Arrival::Described`].
    pub(crate) fn describe(&self, item: &str) {
        let item = item.to_owned();
        let unread = Arrival::Described(item.clone(), None);
        self.spawn("syncplay-describe", unread, move || {
            let client = plx_jellyfin::jellyfin::backend::instance().and_then(|backend| backend.client());
            let described = client.and_then(|c| {
                let machine = c.session()?.server_id.clone();
                Some(Described::of(machine, &c.metadata(&item)?))
            });
            Arrival::Described(item, described)
        });
    }

    /// Everything that came back since the last call, oldest first.
    pub(crate) fn arrivals(&self) -> Vec<Arrival> {
        if !self.arrivals.waiting.swap(false, Ordering::Acquire) {
            return Vec::new();
        }
        lock(&self.arrivals.queue).drain(..).collect()
    }

    /// The group's socket messages since the last call, oldest first.
    pub(crate) fn heard(&self) -> Vec<Heard> {
        syncplay::take()
    }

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
            arrivals.push(Arrival::Answer(id, answer));
        });
        if !started {
            plx_base::eventlog::log("syncplay: no worker for the group's requests");
            let mut outbox = lock(&self.outbox);
            outbox.sending = false;
            for (id, request) in outbox.waiting.drain(..) {
                self.arrivals.push(Arrival::Answer(id, syncplay::answer(&request, None, &[])));
            }
        }
    }

    /// Run `work` on a worker and queue what it returns; `failed` arrives at once when no worker starts.
    fn spawn(&self, what: &'static str, failed: Arrival, work: impl FnOnce() -> Arrival + Send + 'static) {
        let arrivals = Arc::clone(&self.arrivals);
        if !plx_base::task::spawn_off_frame(what, move |_| arrivals.push(work())) {
            plx_base::eventlog::log(&format!("syncplay: no worker for {what}"));
            self.arrivals.push(failed);
        }
    }
}

impl Arrivals {
    fn push(&self, arrival: Arrival) {
        lock(&self.queue).push_back(arrival);
        self.waiting.store(true, Ordering::Release);
        plx_machine::present::wake_from_worker();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

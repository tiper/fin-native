//! The SyncPlay driver's IO ([`super::syncplay`]): its requests run on workers and come back as
//! addressed [`Arrival`]s, the socket's messages come from `plx_jellyfin::jellyfin::syncplay`'s queue,
//! and a fixture stands in for both in tests.

use plx_appkit::watch_party::{Episode, RoomMedia};
use plx_jellyfin::jellyfin::syncplay::{self, Answer, Heard, Request};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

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
    Live(Arc<Mutex<VecDeque<Arrival>>>),
    #[cfg(test)]
    Fixture(Fixture),
}

impl Io {
    pub(crate) fn live() -> Io {
        Io::Live(Arc::default())
    }

    /// Run `request` on a worker; its answer arrives as [`Arrival::Answer`] under `id`.
    pub(crate) fn send(&mut self, id: u64, request: Request) {
        match self {
            Io::Live(arrivals) => {
                let unanswered = Arrival::Answer(id, syncplay::answer(&request, None, &[]));
                Self::spawn(arrivals, "syncplay", unanswered, move || Arrival::Answer(id, syncplay::send(&request)));
            }
            #[cfg(test)]
            Io::Fixture(fixture) => fixture.sent.push((id, request)),
        }
    }

    /// Read what `item` is on a worker; it arrives as [`Arrival::Described`].
    pub(crate) fn describe(&mut self, item: &str) {
        match self {
            Io::Live(arrivals) => {
                let item = item.to_owned();
                let unread = Arrival::Described(item.clone(), None);
                Self::spawn(arrivals, "syncplay-describe", unread, move || {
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
            Io::Live(arrivals) => std::mem::take(&mut *arrivals.lock().unwrap_or_else(|p| p.into_inner())).into(),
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

    /// Run `work` on a worker and queue what it returns; `failed` arrives at once when no worker starts.
    fn spawn(arrivals: &Arc<Mutex<VecDeque<Arrival>>>, what: &'static str, failed: Arrival, work: impl FnOnce() -> Arrival + Send + 'static) {
        let queue = Arc::clone(arrivals);
        let started = plx_base::task::spawn_off_frame(what, move |_| {
            let arrival = work();
            queue.lock().unwrap_or_else(|p| p.into_inner()).push_back(arrival);
            plx_machine::present::wake_from_worker();
        });
        if !started {
            plx_base::eventlog::log(&format!("syncplay: no worker for {what}"));
            arrivals.lock().unwrap_or_else(|p| p.into_inner()).push_back(failed);
        }
    }
}

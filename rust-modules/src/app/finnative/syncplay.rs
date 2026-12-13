//! **Watch Party on Jellyfin: SyncPlay.** FinNative's Watch Party runs on the server's own groups
//! instead of the Open Watch Party relays (`app/watch_party.rs` hands every call here while a
//! Jellyfin backend is installed). The page, the player's room panel and the press routing are
//! upstream's; this is the engine behind them.
//!
//! The server decides; this follows ([`plx_jellyfin::jellyfin::syncplay`] speaks its language):
//!
//! * **Rooms are groups.** *Create room* asks for a group named after the profile, *Join room*
//!   picks one from the server's list. Everyone in a group controls it, so there is no host, lock
//!   or "everyone controls", and everyone plays the same item from the same server, so there is no
//!   copy to look for.
//! * **What the group plays** comes as its play queue. A new entry opens on the television by
//!   itself, once, through the Watch row's own launch (`take_launch`); a title the person starts
//!   while in a group becomes the group's (`SetNewQueue`).
//! * **Presses are requests.** Play, pause and seek in the player go to the server
//!   ([`SyncPlay::route`]) and come back to every member as commands with a moment on the server's
//!   clock. The commands make the room's timeline; `follower` puts the player on it while the
//!   group waits and leaves it alone while it plays, one command at a time (`watch_party_tracker`):
//!   upstream's relay reconciler is not used, because every seek, pause or speed change restarts
//!   the set's player. The server's clock is read with `GetUtcTime` (`plx_owp::clock`).
//! * **Ready and buffering.** After a new entry, a seek, a stall of the player's own, a title
//!   opened into a playing group, or a player fallen behind it, the group waits for every member:
//!   this one says `Ready` once its player sits where the timeline says. A member that is not watching says the group need not wait for it (`SetIgnoreWait`).
//!
//! The decisions are `machine::Machine`'s, which performs no IO; this driver feeds it the socket,
//! the answers and the player, runs the requests and lookups it asks for (`machine::GroupFx`)
//! through `io::Io`, and makes the player move a frame returns.

mod io;
mod follower;
mod machine;

use super::super::watch_party::{Launch, Monotonic, Press, Seat};
use super::super::watch_party_player::PlayerPort;
use io::{Arrival, Io};
use machine::{GroupFx, Machine, Seen};
use plx_appkit::watch_party::{PartyView, WatchPartyReq};

/// The longest an exit waits for the server to take the leave.
const EXIT_WAIT_MS: u32 = 1000;

pub(crate) struct SyncPlay {
    machine: Machine,
    io: Io,
    clock: Monotonic,
}

impl SyncPlay {
    /// The engine Watch Party runs on while a Jellyfin backend is installed; `None` keeps upstream's.
    /// It asks at the app's construction, after the backend's seams are installed.
    pub(crate) fn when_offered() -> Option<Self> {
        plx_plex::plex::alt_installed().then(|| Self { machine: Machine::default(), io: Io::default(), clock: Monotonic::default() })
    }

    /// A request from the Watch Party pages; `name` is the profile's, for a new group.
    pub(crate) fn request(&mut self, tick: u32, request: WatchPartyReq, name: Option<String>) {
        self.machine.request(self.clock.at(tick), request, name);
        self.send();
    }

    pub(crate) fn seat(&self) -> Seat {
        self.machine.seat()
    }

    pub(crate) fn takes_presses(&self) -> bool {
        self.machine.takes_presses()
    }

    /// A transport press in the player: `true` when the group took it.
    pub(crate) fn route(&mut self, _tick: u32, press: Press) -> bool {
        let taken = self.machine.route(press);
        self.send();
        taken
    }

    pub(crate) fn leave(&mut self, _tick: u32) {
        self.machine.leave();
        self.send();
    }

    pub(crate) fn background(&mut self) {
        self.machine.background();
        self.send();
    }

    pub(crate) fn foreground(&mut self, tick: u32) -> Option<i64> {
        self.machine.foreground(self.clock.at(tick))
    }

    /// The leave at exit, waiting a moment for the server to take it.
    pub(crate) fn leave_for_exit(&mut self, now: impl Fn() -> u32, pause: impl Fn()) {
        let began = now();
        let Some(id) = self.machine.leave() else { return };
        self.send();
        while now().wrapping_sub(began) < EXIT_WAIT_MS {
            if self.io.arrivals().iter().any(|arrival| matches!(arrival, Arrival::Answer(done, _) if *done == id)) {
                return;
            }
            pause();
        }
        plx_base::eventlog::log("syncplay: the leave was not answered before exit");
    }

    pub(crate) fn take_launch(&mut self) -> bool {
        self.machine.take_launch()
    }

    /// The group's entry where the group is, in the version the person chose for it.
    pub(crate) fn launch(&mut self, tick: u32) -> Option<Launch> {
        let mut launch = self.machine.launch(self.clock.at(tick))?;
        let sid = plx_plex::plex::id_of_machine(&launch.machine);
        if let Some(chosen) = sid.and_then(|sid| plx_media::route::chosen_version(plx_media::route::item_sid(sid), &launch.rating_key)) {
            launch.version = chosen.0;
        }
        Some(launch)
    }

    pub(crate) fn view(&mut self, tick: u32) -> PartyView {
        self.machine.view(self.clock.at(tick), tick)
    }

    /// One frame: what the server said, what came back, the clock, and the player.
    pub(crate) fn pump(&mut self, tick: u32, player: &mut impl PlayerPort) {
        let now_ms = self.clock.at(tick);
        for heard in self.io.heard() {
            self.machine.hear(now_ms, heard);
        }
        for arrival in self.io.arrivals() {
            match arrival {
                Arrival::Answer(id, answer) => self.machine.answered(now_ms, id, answer),
                Arrival::Described(item, described) => self.machine.described(now_ms, item, described),
            }
        }
        let file = if self.machine.in_group() { player.file() } else { None };
        let seen = file.as_ref().map(|file| Seen { item: &file.rating_key, observed: player.observe() });
        if let Some(action) = self.machine.frame(now_ms, seen) {
            let result = player.run(action);
            self.machine.ran(now_ms, action, result);
        }
        self.send();
    }

    /// Run the requests and lookups the machine asked for.
    fn send(&mut self) {
        for effect in self.machine.take_effects() {
            match effect {
                GroupFx::Send { id, request } => self.io.send(id, request),
                GroupFx::Describe(item) => self.io.describe(&item),
            }
        }
    }
}

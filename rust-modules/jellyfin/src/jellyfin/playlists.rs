//! **Playlists**: what the app's `plx_plex::plex::playlists` answers for a Jellyfin server.
//!
//! The frame thread asks for the user's playlists and a playlist's entries as often as it draws, and
//! gets what is held ([`Read`]); the first ask, a [`Playlists::refresh`] and every edit that lands
//! start a read on a worker. An edit runs on a worker too and is followed by its ticket
//! ([`EditState`]). Everything held is one user's: a sign-in of another user starts over.
//!
//! [`note`] records which items are playlists as listings pass through [`super::translate`], so the
//! Collection page lists a playlist's members through its own endpoint, in its own order, and the
//! item menu knows a playlist's card.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use plx_plex::plex::{EditState, EditTicket, Playlist, PlaylistEdit, PlaylistEntry, Playlists, Read};

use super::bounded::Bounded;

/// Playlist ids kept (up to twice as many are held), oldest forgotten first.
const KEPT_IDS: usize = 1024;
/// Edit tickets kept, oldest forgotten first: a page follows its latest edit only.
const KEPT_EDITS: usize = 64;

static IDS: LazyLock<Mutex<Bounded<String, ()>>> = LazyLock::new(|| Mutex::new(Bounded::new(KEPT_IDS)));

/// Record that `rating_key` is a playlist.
pub fn note(rating_key: &str) {
    if !rating_key.is_empty() {
        IDS.lock().unwrap_or_else(|p| p.into_inner()).insert(rating_key.to_string(), ());
    }
}

/// Whether listings have shown `rating_key` to be a playlist.
pub fn known(rating_key: &str) -> bool {
    IDS.lock().unwrap_or_else(|p| p.into_inner()).get(rating_key).is_some()
}

/// What the store asks of the server. Each call but [`Server::user`] blocks and runs on a worker.
pub trait Server: Send + Sync + 'static {
    /// The signed-in user, without a request (`None`: nobody is). FRAME THREAD.
    fn user(&self) -> Option<String>;
    fn list(&self) -> Option<Vec<Playlist>>;
    fn entries(&self, playlist: &str) -> Option<Vec<PlaylistEntry>>;
    /// Perform `edit`; `true` when the server took it.
    fn apply(&self, edit: &PlaylistEdit) -> bool;
}

/// One list the store reads: what is held, and whether a read is out for it.
struct Slot<T> {
    read: Read<T>,
    reading: bool,
}

impl<T: Clone> Slot<T> {
    const fn new() -> Self {
        Slot { read: Read::Loading, reading: false }
    }
    /// What is held; `true` when a read must start (nothing held and none out).
    fn ask(&mut self) -> (Read<T>, bool) {
        let start = matches!(self.read, Read::Loading) && !self.reading;
        self.reading |= start;
        (self.read.clone(), start)
    }
    /// Start a read unless one is out; what is held stays until it answers.
    fn again(&mut self) -> bool {
        !std::mem::replace(&mut self.reading, true)
    }
    fn answered(&mut self, rows: Option<T>) {
        self.reading = false;
        self.read = rows.map_or(Read::Failed, Read::Ready);
    }
}

struct State {
    /// Whose lists these are.
    user: String,
    list: Option<Slot<Arc<[Playlist]>>>,
    entries: HashMap<String, Slot<Arc<[PlaylistEntry]>>>,
    edits: Bounded<u32, EditState>,
    next: u32,
}

impl Default for State {
    fn default() -> Self {
        State { user: String::new(), list: None, entries: HashMap::new(), edits: Bounded::new(KEPT_EDITS), next: 0 }
    }
}

/// The store a backend hands the app: the user's playlists over `S`.
pub struct Store<S: Server> {
    server: Arc<S>,
    state: Arc<Mutex<State>>,
    changed: Arc<AtomicBool>,
}

impl<S: Server> Store<S> {
    pub fn new(server: S) -> Self {
        Store { server: Arc::new(server), state: Arc::default(), changed: Arc::default() }
    }

    /// The state, emptied first when the signed-in user is no longer the one it holds.
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let user = self.server.user().unwrap_or_default();
        if st.user != user {
            let next = st.next;
            *st = State { user, next, ..State::default() };
        }
        st
    }

    /// Run `f` on a worker; its answer lands in the state if the same user is still signed in.
    fn read<T: Send + 'static>(
        &self,
        what: &'static str,
        user: String,
        f: impl FnOnce(&S) -> T + Send + 'static,
        land: impl FnOnce(&mut State, T) + Send + 'static,
    ) {
        let (server, state) = (self.server.clone(), self.state.clone());
        let spawned = plx_base::task::spawn_off_frame(what, move |_| {
            let answer = f(&server);
            let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
            if st.user == user {
                land(&mut st, answer);
            }
            drop(st);
            plx_machine::present::wake_from_worker();
        });
        if !spawned {
            plx_base::eventlog::log("jellyfin: playlists not read (no thread)");
        }
    }

    fn read_list(&self, user: String) {
        self.read("playlists", user, |s| s.list().map(Arc::from), |st, rows| {
            st.list.get_or_insert_with(Slot::new).answered(rows);
        });
    }

    fn read_entries(&self, user: String, playlist: &str) {
        let id = playlist.to_string();
        self.read("playlist-items", user, {
            let id = id.clone();
            move |s| s.entries(&id).map(Arc::from)
        }, move |st, rows| {
            st.entries.entry(id).or_insert_with(Slot::new).answered(rows);
        });
    }
}

impl<S: Server> Playlists for Store<S> {
    fn list(&self) -> Read<Arc<[Playlist]>> {
        let mut st = self.state();
        let (read, start) = st.list.get_or_insert_with(Slot::new).ask();
        if start {
            let user = st.user.clone();
            drop(st);
            self.read_list(user);
        }
        read
    }

    fn refresh(&self) {
        let mut st = self.state();
        if st.list.get_or_insert_with(Slot::new).again() {
            let user = st.user.clone();
            drop(st);
            self.read_list(user);
        }
    }

    fn entries(&self, playlist: &str) -> Read<Arc<[PlaylistEntry]>> {
        let mut st = self.state();
        let (read, start) = st.entries.entry(playlist.to_string()).or_insert_with(Slot::new).ask();
        if start {
            let user = st.user.clone();
            drop(st);
            self.read_entries(user, playlist);
        }
        read
    }

    fn refresh_entries(&self, playlist: &str) {
        let mut st = self.state();
        if st.entries.entry(playlist.to_string()).or_insert_with(Slot::new).again() {
            let user = st.user.clone();
            drop(st);
            self.read_entries(user, playlist);
        }
    }

    fn edit(&self, edit: PlaylistEdit) -> EditTicket {
        let mut st = self.state();
        st.next = st.next.wrapping_add(1);
        let ticket = st.next;
        st.edits.insert(ticket, EditState::Pending);
        let user = st.user.clone();
        drop(st);
        let changed = self.changed.clone();
        let (server, state) = (self.server.clone(), self.state.clone());
        let spawned = plx_base::task::spawn_off_frame("playlist-edit", move |_| {
            let ok = server.apply(&edit);
            let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
            st.edits.insert(ticket, if ok { EditState::Done } else { EditState::Failed });
            // What the edit changed is read again on the next ask; a deleted playlist's entries are
            // not (there is nothing left to read).
            if st.user == user {
                st.list = None;
                if let (Some(p), false) = (edit.playlist(), matches!(edit, PlaylistEdit::Delete { .. })) {
                    st.entries.remove(p);
                }
            }
            drop(st);
            changed.fetch_or(ok, Ordering::AcqRel);
            plx_machine::present::wake_from_worker();
        });
        if !spawned {
            self.state.lock().unwrap_or_else(|p| p.into_inner()).edits.insert(ticket, EditState::Failed);
        }
        EditTicket(ticket)
    }

    fn edit_state(&self, ticket: EditTicket) -> EditState {
        self.state().edits.get(&ticket.0).copied().unwrap_or(EditState::Failed)
    }

    fn is_playlist(&self, rk: &str) -> bool {
        known(rk)
    }

    fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

/// The distinct ids of `items`, in their order: a show picked twice is added once.
pub fn distinct(items: &[String]) -> Vec<&str> {
    let mut seen = HashSet::new();
    items.iter().map(String::as_str).filter(|i| seen.insert(*i)).collect()
}

#[cfg(test)]
#[path = "playlists_tests.rs"]
mod tests;

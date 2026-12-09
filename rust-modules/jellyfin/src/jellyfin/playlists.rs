//! **Playlists**: what the app's `plx_plex::plex::playlists` answers for a Jellyfin server.
//!
//! The frame thread asks for the user's playlists and a playlist's entries as often as it draws, and
//! gets what is held ([`Read`]); the first ask and a [`Playlists::refresh`] start a read on a worker. An
//! edit that lands starts none: it marks what it changed stale (still shown), and the next ask reads it
//! again. An edit runs on a worker too and is followed by its ticket
//! ([`EditState`]). Everything held is one user's: a sign-in of another user starts over.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use plx_plex::plex::{EditState, EditTicket, Playlist, PlaylistEdit, PlaylistEntry, Playlists, Read};

use super::bounded::Bounded;

/// Edit tickets kept, oldest forgotten first: a page follows its latest edit only.
const KEPT_EDITS: usize = 64;
/// Playlists whose entries are kept, oldest forgotten first: the Edit page reads one at a time.
const KEPT_ENTRIES: usize = 16;

/// What the store asks of the server. Each call but [`Server::user`] blocks and runs on a worker.
pub trait Server: Send + Sync + 'static {
    /// `f` of the signed-in user's id (`""`: nobody is), lent without a request or a copy. FRAME THREAD.
    fn user<R>(&self, f: impl FnOnce(&str) -> R) -> R;
    fn list(&self) -> Option<Vec<Playlist>>;
    fn entries(&self, playlist: &str) -> Option<Vec<PlaylistEntry>>;
    /// Perform `edit`; `true` when the server took it (Home then owes a re-read of its Playlists shelf).
    fn apply(&self, edit: &PlaylistEdit) -> bool;
}

/// One list the store reads: what is held, whether a read is out for it, and whether what is held is
/// older than an edit that landed (it is still shown, and read again on the next ask).
struct Slot<T> {
    read: Read<T>,
    reading: bool,
    stale: bool,
}

impl<T: Clone> Slot<T> {
    const fn new() -> Self {
        Slot { read: Read::Loading, reading: false, stale: false }
    }
    /// What is held, and `true` when a read must start: nothing is held yet, what is held is stale, or
    /// `again` (a refresh) asks for one; never while one is out. What is held stays until it answers.
    fn ask(&mut self, again: bool) -> (Read<T>, bool) {
        let start = (again || self.stale || matches!(self.read, Read::Loading)) && !self.reading;
        if start {
            self.reading = true;
            self.stale = false;
        }
        (self.read.clone(), start)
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
    entries: Bounded<String, Slot<Arc<[PlaylistEntry]>>>,
    edits: Bounded<u32, EditState>,
    next: u32,
}

impl Default for State {
    fn default() -> Self {
        State {
            user: String::new(),
            list: None,
            entries: Bounded::new(KEPT_ENTRIES),
            edits: Bounded::new(KEPT_EDITS),
            next: 0,
        }
    }
}

impl State {
    fn list(&mut self) -> &mut Slot<Arc<[Playlist]>> {
        self.list.get_or_insert_with(Slot::new)
    }
}

/// The store a backend hands the app: the user's playlists over `S`.
pub struct Store<S: Server> {
    server: Arc<S>,
    state: Arc<Mutex<State>>,
}

impl<S: Server> Store<S> {
    pub fn new(server: S) -> Self {
        Store { server: Arc::new(server), state: Arc::default() }
    }

    /// The state, emptied first when the signed-in user is no longer the one it holds.
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let st = &mut *guard;
        self.server.user(|user| {
            if st.user != user {
                *st = State { user: user.to_owned(), next: st.next, ..State::default() };
            }
        });
        guard
    }

    /// Run `f` on a worker and `land` its answer in the state, then wake the frame. `false` when no
    /// worker could start (nothing runs).
    fn spawn<T: Send + 'static>(
        &self,
        what: &'static str,
        f: impl FnOnce(&S) -> T + Send + 'static,
        land: impl FnOnce(&mut State, T) + Send + 'static,
    ) -> bool {
        let (server, state) = (self.server.clone(), self.state.clone());
        plx_base::task::spawn_off_frame(what, move |_| {
            let answer = f(&server);
            land(&mut state.lock().unwrap_or_else(|p| p.into_inner()), answer);
            plx_machine::present::wake_from_worker();
        })
    }

    /// **Every ask's one body** (`list`, `refresh`, `entries`, `refresh_entries`): ask the state's `slot`
    /// (`again`: a refresh) and, when it calls for a read, `start` it for the signed-in user. What is
    /// held is answered at once.
    fn ask<T: Clone>(
        &self,
        again: bool,
        slot: impl FnOnce(&mut State) -> &mut Slot<T>,
        start: impl FnOnce(&Self, String),
    ) -> Read<T> {
        let mut st = self.state();
        let (held, go) = slot(&mut st).ask(again);
        if go {
            let user = st.user.clone();
            drop(st);
            start(self, user);
        }
        held
    }

    /// Read `f` on a worker; its answer lands in the state's `slot` if `user` is still signed in.
    fn read<T: Clone + Send + 'static>(
        &self,
        user: String,
        what: &'static str,
        f: impl FnOnce(&S) -> Option<T> + Send + 'static,
        slot: impl FnOnce(&mut State) -> &mut Slot<T> + Send + 'static,
    ) {
        let spawned = self.spawn(what, f, move |st, rows| {
            if st.user == user {
                slot(st).answered(rows);
            }
        });
        if !spawned {
            plx_base::eventlog::log("jellyfin: playlists not read (no thread)");
        }
    }

    /// The user's playlists (`again`: a refresh).
    fn ask_list(&self, again: bool) -> Read<Arc<[Playlist]>> {
        self.ask(again, State::list, |s, user| s.read(user, "playlists", |s| s.list().map(Arc::from), State::list))
    }

    /// `playlist`'s entries (`again`: a refresh).
    fn ask_entries(&self, playlist: &str, again: bool) -> Read<Arc<[PlaylistEntry]>> {
        self.ask(again, |st| st.entries.get_or_insert_with(playlist, Slot::new), |s, user| {
            let (id, key) = (playlist.to_owned(), playlist.to_owned());
            s.read(
                user,
                "playlist-items",
                move |s| s.entries(&id).map(Arc::from),
                move |st| st.entries.get_or_insert_with(key.as_str(), Slot::new),
            );
        })
    }
}

impl<S: Server> Playlists for Store<S> {
    fn list(&self) -> Read<Arc<[Playlist]>> {
        self.ask_list(false)
    }

    fn refresh(&self) {
        self.ask_list(true);
    }

    fn entries(&self, playlist: &str) -> Read<Arc<[PlaylistEntry]>> {
        self.ask_entries(playlist, false)
    }

    fn refresh_entries(&self, playlist: &str) {
        self.ask_entries(playlist, true);
    }

    fn edit(&self, edit: PlaylistEdit) -> EditTicket {
        let mut st = self.state();
        st.next = st.next.wrapping_add(1);
        let ticket = st.next;
        st.edits.insert(ticket, EditState::Pending);
        let user = st.user.clone();
        drop(st);
        let spawned = self.spawn("playlist-edit", move |server| (server.apply(&edit), edit), move |st, (ok, edit)| {
            st.edits.insert(ticket, if ok { EditState::Done } else { EditState::Failed });
            // What the edit changed stays shown and is read again on the next ask: the list's names and
            // counts (a move changes neither) and the playlist's entries (a deleted one has none left).
            if st.user == user {
                if let Some(list) = st.list.as_mut().filter(|_| !matches!(edit, PlaylistEdit::Move { .. })) {
                    list.stale = true;
                }
                let kept = edit.playlist().filter(|_| !matches!(edit, PlaylistEdit::Delete { .. }));
                if let Some(entries) = kept.and_then(|p| st.entries.get_mut(p)) {
                    entries.stale = true;
                }
            }
        });
        if !spawned {
            self.state.lock().unwrap_or_else(|p| p.into_inner()).edits.insert(ticket, EditState::Failed);
        }
        EditTicket(ticket)
    }

    fn edit_state(&self, ticket: EditTicket) -> EditState {
        self.state().edits.get(&ticket.0).copied().unwrap_or(EditState::Failed)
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

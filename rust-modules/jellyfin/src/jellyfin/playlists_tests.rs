use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A server whose answers the test sets, and which records every edit it is asked to perform.
#[derive(Default)]
struct Fake {
    user: Mutex<Option<String>>,
    lists: Mutex<Vec<Vec<Playlist>>>,
    reads: Mutex<usize>,
    edits: Mutex<Vec<PlaylistEdit>>,
    refuse: AtomicBool,
}

impl Server for Arc<Fake> {
    fn user<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        f(self.user.lock().unwrap().as_deref().unwrap_or(""))
    }
    fn list(&self) -> Option<Vec<Playlist>> {
        *self.reads.lock().unwrap() += 1;
        let mut lists = self.lists.lock().unwrap();
        (!lists.is_empty()).then(|| lists.remove(0))
    }
    fn entries(&self, _: &str) -> Option<Vec<PlaylistEntry>> {
        Some(Vec::new())
    }
    fn apply(&self, edit: &PlaylistEdit) -> bool {
        self.edits.lock().unwrap().push(edit.clone());
        !self.refuse.load(Ordering::Relaxed)
    }
}

fn playlist(rk: &str) -> Playlist {
    Playlist { rk: rk.into(), title: rk.to_uppercase(), count: 1 }
}

fn fake(lists: Vec<Vec<Playlist>>) -> (Arc<Fake>, Store<Arc<Fake>>) {
    let f = Arc::new(Fake { user: Mutex::new(Some("u1".into())), lists: Mutex::new(lists), ..Fake::default() });
    (f.clone(), Store::new(f))
}

/// Ask `f` until it answers `Some`, as the frame thread does each frame.
fn settle<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(t) = f() {
            return t;
        }
        assert!(Instant::now() < until, "no answer");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn ready(store: &Store<Arc<Fake>>) -> Vec<String> {
    settle(|| match store.list() {
        Read::Ready(rows) => Some(rows.iter().map(|p| p.rk.clone()).collect()),
        Read::Failed => Some(vec!["<failed>".into()]),
        Read::Loading => None,
    })
}

#[test]
fn the_first_ask_reads_once_and_later_asks_answer_from_what_is_held() {
    let (f, store) = fake(vec![vec![playlist("a"), playlist("b")]]);
    assert!(matches!(store.list(), Read::Loading));
    assert_eq!(ready(&store), ["a", "b"]);
    assert_eq!(ready(&store), ["a", "b"]);
    assert_eq!(*f.reads.lock().unwrap(), 1);
}

#[test]
fn a_refresh_keeps_the_rows_shown_until_the_new_read_answers() {
    let (_f, store) = fake(vec![vec![playlist("a")], vec![playlist("a"), playlist("c")]]);
    assert_eq!(ready(&store), ["a"]);
    store.refresh();
    assert!(matches!(store.list(), Read::Ready(_)), "what is held stays while the read runs");
    settle(|| matches!(store.list(), Read::Ready(rows) if rows.len() == 2).then_some(()));
}

#[test]
fn a_read_with_no_answer_fails_and_a_refresh_tries_again() {
    let (f, store) = fake(Vec::new());
    assert_eq!(ready(&store), ["<failed>"]);
    f.lists.lock().unwrap().push(vec![playlist("z")]);
    store.refresh();
    settle(|| matches!(store.list(), Read::Ready(_)).then_some(()));
}

#[test]
fn an_edit_is_followed_by_its_ticket_and_owes_the_lists_a_read() {
    let (f, store) = fake(vec![vec![playlist("a")], vec![playlist("a"), playlist("n")]]);
    assert_eq!(ready(&store), ["a"]);
    let t = store.edit(PlaylistEdit::Create { title: "N".into(), items: vec!["m".into(), "m".into()] });
    settle(|| (store.edit_state(t) != EditState::Pending).then_some(()));
    assert_eq!(store.edit_state(t), EditState::Done);
    assert!(store.take_changed() && !store.take_changed(), "Home owes one refetch");
    settle(|| matches!(store.list(), Read::Ready(rows) if rows.len() == 2).then_some(()));
    assert_eq!(ready(&store), ["a", "n"], "the list is read again");
    assert_eq!(f.edits.lock().unwrap().len(), 1);
}

#[test]
fn a_refused_edit_fails_and_owes_home_nothing() {
    let (f, store) = fake(Vec::new());
    f.refuse.store(true, Ordering::Relaxed);
    let t = store.edit(PlaylistEdit::Delete { playlist: "a".into() });
    settle(|| (store.edit_state(t) != EditState::Pending).then_some(()));
    assert_eq!(store.edit_state(t), EditState::Failed);
    assert!(!store.take_changed());
    assert_eq!(store.edit_state(EditTicket(9999)), EditState::Failed, "a ticket never issued");
}

#[test]
fn another_user_signing_in_starts_over() {
    let (f, store) = fake(vec![vec![playlist("a")], vec![playlist("b")]]);
    assert_eq!(ready(&store), ["a"]);
    *f.user.lock().unwrap() = Some("u2".into());
    assert!(matches!(store.list(), Read::Loading), "the first user's playlists are not the second's");
    assert_eq!(ready(&store), ["b"]);
}

#[test]
fn a_noted_playlist_is_known_and_an_item_shown_twice_is_added_once() {
    note("pl-known");
    assert!(known("pl-known") && !known("pl-never"));
    let items: Vec<String> = ["a", "b", "a"].map(String::from).to_vec();
    assert_eq!(distinct(&items), ["a", "b"]);
}

#[test]
fn an_edit_keeps_the_held_rows_shown_while_they_are_read_again() {
    let (f, store) = fake(vec![vec![playlist("a")], vec![playlist("a"), playlist("n")]]);
    assert_eq!(ready(&store), ["a"]);
    let t = store.edit(PlaylistEdit::Rename { playlist: "a".into(), title: "B".into() });
    settle(|| (store.edit_state(t) != EditState::Pending).then_some(()));
    assert!(matches!(store.list(), Read::Ready(rows) if rows.len() == 1), "the held rows stay while the read runs");
    settle(|| matches!(store.list(), Read::Ready(rows) if rows.len() == 2).then_some(()));
    assert_eq!(*f.reads.lock().unwrap(), 2, "one read after the edit, not one per ask");
}

#[test]
fn the_entries_of_many_playlists_are_bounded() {
    let (_f, store) = fake(Vec::new());
    for i in 0..KEPT_ENTRIES * 3 {
        let _ = store.entries(&format!("p{i}"));
    }
    let st = store.state.lock().unwrap();
    assert!(st.entries.len() <= KEPT_ENTRIES * 2);
}

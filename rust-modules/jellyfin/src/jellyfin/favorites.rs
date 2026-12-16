//! **Favourite marks**: what the app's `plx_plex::plex::favorite_mark` and friends answer for a
//! Jellyfin server.
//!
//! The mark travels beside the item model rather than in it: [`super::translate`] records each
//! item's mark as it reads the item ([`listed`]), and the item menu and the detail page read it back
//! by ratingKey ([`state`]). A press flips the mark at once and writes it on a worker ([`set`]); a
//! write the server refuses flips it back, and one it takes leaves Home owing a refetch
//! ([`take_landed`]) so its Favorites shelf gains or loses the item.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};

use super::bounded::Bounded;

/// Marks always kept (up to twice as many are held). Every listing the backend reads notes its
/// items, so this bounds a long browse; the oldest is forgotten first, and reads as "not a favourite" until
/// the item is read again.
const KEPT: usize = 4096;

static MARKS: LazyLock<Mutex<Bounded<String, bool>>> = LazyLock::new(|| Mutex::new(Bounded::new(KEPT)));

/// The marks whose write is out, one entry a write ([`slot`]).
static WRITING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A write the server took since the frame thread last asked ([`take_landed`]).
static LANDED: AtomicBool = AtomicBool::new(false);

/// Moves with every piece of news that can change what the Favorites tab shows ([`moved`]).
static REVISION: AtomicU32 = AtomicU32::new(0);

/// The user's favourites, or something the Favorites tab draws of them, may have changed on the server:
/// a mark, a watched mark or progress, an item deleted.
pub fn moved() {
    REVISION.fetch_add(1, Ordering::AcqRel);
    plx_machine::present::wake_from_worker();
}

/// `took` as it came, saying [`moved`] when the server took the write.
pub fn moving(took: bool) -> bool {
    if took {
        moved();
    }
    took
}

/// How many times [`moved`] was said: a listing read at one answer is out of date at another.
pub fn revision() -> u32 {
    REVISION.load(Ordering::Acquire)
}

/// Where `user`'s mark of `rating_key` is kept: marks are one user's, so a listing still in flight
/// from the previous sign-in can only note into that user's own.
fn slot(user: &str, rating_key: &str) -> String {
    format!("{user}/{rating_key}")
}

/// Record `rating_key`'s mark for `user` as the server stated it, returning the mark held before,
/// if any.
pub fn note(user: &str, rating_key: &str, favourite: bool) -> Option<bool> {
    if rating_key.is_empty() {
        return None;
    }
    MARKS.lock().unwrap_or_else(|p| p.into_inner()).insert(slot(user, rating_key), favourite)
}

/// [`note`] for a listing: one read while a press is still being written may predate it, so the press stands.
pub fn listed(user: &str, rating_key: &str, favourite: bool) {
    let writing = WRITING.lock().unwrap_or_else(|p| p.into_inner());
    if !writing.contains(&slot(user, rating_key)) {
        note(user, rating_key, favourite);
    }
}

/// Is `rating_key` a favourite of `user`, as last read or pressed?
pub fn state(user: &str, rating_key: &str) -> bool {
    MARKS.lock().unwrap_or_else(|p| p.into_inner()).get(&slot(user, rating_key)).copied().unwrap_or(false)
}

/// Make `rating_key` a favourite (or not) with `write`, the server's own call: the mark flips now,
/// the server is told on a worker, and a refusal puts back the mark held before the press (unless
/// a later press has since changed it). Never blocks the caller.
pub fn set(user: &str, rating_key: &str, favourite: bool, write: impl FnOnce(&str, bool) -> bool + Send + 'static) {
    WRITING.lock().unwrap_or_else(|p| p.into_inner()).push(slot(user, rating_key));
    let was = note(user, rating_key, favourite).unwrap_or(false);
    let (owner, rk) = (user.to_string(), rating_key.to_string());
    let spawned = plx_base::task::spawn_off_frame("favourite", move |_| {
        let ok = write(&rk, favourite);
        landed(&owner, &rk, favourite, was, ok);
    });
    if !spawned {
        written(user, rating_key);
        revert(user, rating_key, favourite, was);
    }
}

/// One write of `rating_key`'s mark is over, taken or refused.
fn written(user: &str, rating_key: &str) {
    let mut writing = WRITING.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(i) = writing.iter().position(|s| *s == slot(user, rating_key)) {
        writing.swap_remove(i);
    }
}

/// Put `was` back as `rating_key`'s mark if it still reads `wrote`, the mark of the write that
/// failed: a press made since holds its own mark, which a failure of the earlier one must not undo.
fn revert(user: &str, rating_key: &str, wrote: bool, was: bool) {
    MARKS.lock().unwrap_or_else(|p| p.into_inner()).replace_if(&slot(user, rating_key), &wrote, was);
}

/// The worker's answer for one write: taken, Home owes a refetch; refused, the mark goes back to
/// what it was before the press.
fn landed(user: &str, rating_key: &str, favourite: bool, was: bool, ok: bool) {
    written(user, rating_key);
    if ok {
        LANDED.store(true, Ordering::Release);
    } else {
        revert(user, rating_key, favourite, was);
    }
    moved();
}

/// The server says `rating_key` is, or is not, a favourite (the socket's report of this user's
/// data changing, [`super::live`]). A mark that differs from the one held was made elsewhere, on
/// another device: it is taken, and Home owes the same refetch a write of this app's owes. This
/// app's own press already holds the mark it wrote, so its echo owes nothing more. Returns whether
/// the mark changed.
pub fn heard(user: &str, rating_key: &str, favourite: bool) -> bool {
    if rating_key.is_empty() || state(user, rating_key) == favourite {
        return false;
    }
    note(user, rating_key, favourite);
    owe_home();
    true
}

/// Home's rows are out of date for a reason the viewer should see at once: a favourite made
/// elsewhere ([`heard`]), a playlist edit the server took (the Playlists shelf), or this user's Home
/// settings edited (`UserUpdated`: the order of the libraries, the ones left out of Recently Added,
/// whether played items show there). The app re-reads Home as it does after a favourite of its own.
pub fn owe_home() {
    LANDED.store(true, Ordering::Release);
    moved();
}

/// Has a favourite write (or any other [`owe_home`]) landed since the last call? FRAME THREAD: the app
/// refetches Home's hubs when it has, which is what puts the item on (or takes it off) the Favorites
/// shelf; a mark is in no listing the app already holds, so nothing short of the server's own answer
/// can.
pub fn take_landed() -> bool {
    LANDED.swap(false, Ordering::AcqRel)
}

#[cfg(test)]
mod tests {
    use super::*;

    const U: &str = "u1";

    #[test]
    fn a_noted_mark_reads_back_and_an_unknown_item_is_not_a_favourite() {
        note(U, "fav-a", true);
        note(U, "fav-b", false);
        assert!(state(U, "fav-a") && !state(U, "fav-b") && !state(U, "fav-never-read"));
        note(U, "fav-a", false);
        assert!(!state(U, "fav-a"));
    }

    /// The landed flag is one per process: the tests that read it take turns.
    static FLAG: Mutex<()> = Mutex::new(());

    #[test]
    fn a_taken_write_owes_home_one_refetch_and_a_refused_one_flips_back() {
        let _turn = FLAG.lock().unwrap_or_else(|p| p.into_inner());
        note(U, "fav-c", true);
        landed(U, "fav-c", true, false, false);
        assert!(!state(U, "fav-c"), "refused: the mark flips back");
        assert!(!take_landed(), "refused: Home's shelf did not change");
        note(U, "fav-c", true);
        landed(U, "fav-c", true, false, true);
        assert!(state(U, "fav-c"));
        assert!(take_landed(), "taken: Home refetches");
        assert!(!take_landed(), "once");
    }

    #[test]
    fn a_mark_made_elsewhere_is_taken_and_owes_home_a_refetch_and_this_apps_echo_owes_nothing() {
        let _turn = FLAG.lock().unwrap_or_else(|p| p.into_inner());
        let _ = take_landed();
        assert!(heard(U, "fav-d", true), "unknown here, a favourite there");
        assert!(state(U, "fav-d") && take_landed());
        assert!(!heard(U, "fav-d", true), "the echo of a mark already held");
        assert!(!heard(U, "fav-e", false), "never a favourite, still not one");
        assert!(!take_landed());
        assert!(heard(U, "fav-d", false) && !state(U, "fav-d") && take_landed());
    }

    #[test]
    fn marks_are_one_users_and_a_late_note_of_the_previous_user_leaves_the_next_alone() {
        note("u-old", "fav-g", true);
        assert!(state("u-old", "fav-g") && !state("u-new", "fav-g"));
    }

    #[test]
    fn a_listing_read_while_a_press_is_written_leaves_the_press_alone() {
        listed(U, "fav-h", true);
        let (go, wait) = std::sync::mpsc::channel::<()>();
        set(U, "fav-h", false, move |_, _| wait.recv().is_ok());
        listed(U, "fav-h", true);
        assert!(!state(U, "fav-h"), "the listing may predate the press");
        written(U, "fav-h");
        listed(U, "fav-h", true);
        assert!(state(U, "fav-h"), "no write out: the server's word stands");
        drop(go);
    }

    #[test]
    fn a_failed_write_does_not_undo_a_later_press() {
        note(U, "fav-f", false);
        let was = note(U, "fav-f", true).unwrap_or(false);
        note(U, "fav-f", false);
        landed(U, "fav-f", true, was, false);
        assert!(!state(U, "fav-f"), "the first press failed after a second had set the mark");
        let was = note(U, "fav-f", true).unwrap_or(false);
        landed(U, "fav-f", true, was, false);
        assert!(!state(U, "fav-f"), "a lone refusal puts back what was held");
    }
}

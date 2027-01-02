//! FinNative: the questions shared code asks about the installed backend. Each answers as Plex
//! does unless an alternative backend (`backend.rs`, the `alt-backend` feature) is installed.

/// Another kind of media server behind the `Client` surface. Only the `alt-backend` feature
/// compiles it.
#[cfg(feature = "alt-backend")]
#[path = "backend.rs"]
pub mod backend;

#[path = "alt_playlists.rs"]
mod playlists;
pub use playlists::*;

/// Hand a `Client` method's call to the installed backend: `alt!(b => b.sections());` at the top of
/// `Client::sections` returns the backend's answer when one is installed. Without the
/// `alt-backend` feature it expands to nothing.
#[macro_export]
#[doc(hidden)]
macro_rules! alt {
    ($b:ident => $call:expr) => {
        #[cfg(feature = "alt-backend")]
        if let Some($b) = $crate::plex::backend::active() {
            return $call;
        }
    };
}

/// Hand a `Client` method's call to the installed backend when it has an answer: `alt_some!(b =>
/// b.direct_play_url(..))` returns the backend's `Some`, and a `None` (or no backend) goes on to
/// the Plex code below it.
#[macro_export]
#[doc(hidden)]
macro_rules! alt_some {
    ($b:ident => $call:expr) => {
        #[cfg(feature = "alt-backend")]
        if let Some(answer) = $crate::plex::backend::active().and_then(|$b| $call) {
            return answer;
        }
    };
}

/// Whether an alternative backend answers instead of Plex.
pub fn alt_installed() -> bool {
    #[cfg(feature = "alt-backend")]
    if backend::active().is_some() {
        return true;
    }
    false
}

/// Whether a listing row may lack its file (`Part.key`) and still be played: the route then looks
/// the item up by its key. A Plex listing always carries the part, so an empty one there means
/// nothing playable; an alternative backend's listings may leave media out to stay small.
pub fn rows_resolve_by_key() -> bool {
    alt_installed()
}

/// Whether a library's title listing can be asked to carry its collections among the titles, as a Plex
/// server is (`includeCollections`), which makes its total more than the library's titles. An
/// alternative backend is never asked: what its listing holds is the same under every sort.
pub fn titles_list_collections() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if TITLES_ALONE.get() {
        return false;
    }
    !alt_installed()
}

/// Whether a conversion started at an offset keeps the file's timestamps, so its first keyframe
/// carries film time ([`backend::Backend::conversion_keeps_file_time`]); a Plex transcode restarts
/// them at 0. Cheap: no request.
pub fn conversion_keeps_file_time() -> bool {
    #[cfg(feature = "alt-backend")]
    if let Some(b) = backend::active() {
        return b.conversion_keeps_file_time();
    }
    false
}

/// Whether an alternative backend's conversion carries the subtitle the app draws as a stream of its
/// own ([`backend::Backend::conversion_carries_subtitles`]). `false` on Plex, which is only ever asked
/// for a text track. Cheap: no request.
pub fn conversion_carries_subtitles() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if CARRIES_SUBTITLES.get() {
        return true;
    }
    #[cfg(feature = "alt-backend")]
    if let Some(b) = backend::active() {
        return b.conversion_carries_subtitles();
    }
    false
}

/// Whether an alternative backend's server sends every picture as it is, whatever it is asked to
/// convert ([`backend::Backend::video_transcoding_off`]). `false` on Plex, whose server refuses what
/// it may not convert. Cheap: no request.
pub fn video_only_copied() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if VIDEO_ONLY_COPIED.get() {
        return true;
    }
    crate::alt!(b => b.video_transcoding_off());
    false
}

/// Whether a play asks again when the server was last known not to convert video, so that one it
/// refused can pass when tried again. A Plex server says so once, for the server.
pub fn video_policy_asked_each_play() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if VIDEO_ONLY_COPIED.get() {
        return true;
    }
    alt_installed()
}

/// Bring [`video_only_copied`] up to date before a play is planned from it. A request at most, so
/// never on a frame.
pub fn refresh_video_only_copied(_off: &plx_base::task::OffFrame) {
    #[cfg(feature = "alt-backend")]
    if let Some(b) = backend::active() {
        b.refresh_video_transcoding();
    }
}

/// The signed-in user's name and avatar path from an alternative backend, for the account chip
/// when no Plex Home profile is active; `None` on Plex. Cheap: no request.
pub fn signed_in_user() -> Option<(String, String)> {
    #[cfg(feature = "alt-backend")]
    if let Some(b) = backend::active() {
        return b.signed_in_user();
    }
    None
}

/// See [`backend::Backend::signed_in_generation`]; always 0 on Plex. One atomic read.
pub fn signed_in_generation() -> u32 {
    #[cfg(feature = "alt-backend")]
    if let Some(b) = backend::active() {
        return b.signed_in_generation();
    }
    0
}

/// Whether the signed-in account has plex.tv's Plex Home behind it: the profile roster and every
/// profile's own token come from plex.tv. An alternative backend has no plex.tv account (its
/// sign-in stores a marker, not a credential), so it has no profiles of plex.tv's to switch between;
/// its own users are [`can_switch_profiles`]'.
pub fn has_plex_home() -> bool {
    !alt_installed()
}

/// Whether *Change profile* can switch between the people signed in on this set, with `roster`
/// of them saved: a Plex Home's profiles, or an alternative backend's own users, each a sign-in of
/// its own that "Add user" saved beside the others. One saved user has nobody to switch to.
pub fn can_switch_profiles(roster: usize) -> bool {
    !alt_installed() || roster > 1
}

/// Whether the account menu offers *Add user*: another person signed in beside the saved ones.
/// Only an alternative backend; a Plex Home's members come from plex.tv.
pub fn can_add_users() -> bool {
    alt_installed()
}

/// Whether Watch Party is offered. A party finds each member's copy by the title's catalogue ids
/// through Plex's library search, which an alternative backend does not answer.
pub fn watch_party_available() -> bool {
    #[cfg(feature = "alt-backend")]
    if let Some(b) = backend::active() {
        return b.runs_watch_party();
    }
    !alt_installed()
}

/// Whether the server can run the fixed-HLS transcode the Auto quality controller adapts with.
/// Every Plex server can; an alternative backend cannot in the shape the player's HLS reader
/// takes, and the route then keeps to progressive Matroska.
pub fn fixed_hls_available() -> bool {
    !alt_installed()
}

/// `rating_key`'s favourite mark, as last read or pressed; `None` when the server keeps no
/// favourites (PMS keeps none per user), and the item menu and the detail page offer no toggle.
pub fn favorite_mark(rating_key: &str) -> Option<bool> {
    crate::alt!(b => b.favorite_mark(rating_key));
    let _ = rating_key;
    None
}

/// Make `rating_key` a favourite, or not, where the server keeps them: the mark flips at once and
/// the server's answer arrives later; a refusal flips it back. Never blocks the caller.
pub fn set_favorite_mark(rating_key: &str, favourite: bool) {
    crate::alt!(b => b.set_favorite_mark(rating_key, favourite));
    let _ = (rating_key, favourite);
}

/// Has Home been left out of date since the last call: a favourite or a playlist edit the server took,
/// a favourite made elsewhere, or the user's Home settings edited? FRAME THREAD: the app then re-reads
/// Home, whose Favorites and Playlists shelves are the server's own listings. A playlist edit owes it
/// here: `Playlists` has no flag of its own.
pub fn take_favorite_landed() -> bool {
    crate::alt!(b => b.take_favorite_landed());
    false
}

/// Keys another device pressed on this one (a phone app's remote) since the last call, oldest
/// first, as remote FIFO tokens. FRAME THREAD: the app presses them as the FIFO's own.
pub fn take_remote_keys() -> Vec<String> {
    crate::alt!(b => b.take_remote_keys());
    Vec::new()
}

/// Whether other devices may control this one (Settings > Playback > Remote control). FRAME
/// THREAD; no request: the server hears of a change on the backend's own thread.
pub fn allow_remote_control(allowed: bool) {
    crate::alt!(b => b.allow_remote_control(allowed));
    let _ = allowed;
}

/// End the seated user's session on the alternative backend's server (a sign-out), before the
/// credentials go. FRAME THREAD; no request is made on it.
pub fn end_session() {
    crate::alt!(b => b.end_session());
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static CARRIES_SUBTITLES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static VIDEO_ONLY_COPIED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TITLES_ALONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// An alternative backend's answer, `true` on this thread while it lives, for a test of what the
/// route does on such a server.
#[cfg(any(test, feature = "test-support"))]
pub struct AltAnswer(&'static std::thread::LocalKey<std::cell::Cell<bool>>);

#[cfg(any(test, feature = "test-support"))]
impl AltAnswer {
    /// [`conversion_carries_subtitles`].
    pub fn carries_subtitles() -> Self {
        Self::hold(&CARRIES_SUBTITLES)
    }
    /// [`video_only_copied`].
    pub fn video_only_copied() -> Self {
        Self::hold(&VIDEO_ONLY_COPIED)
    }
    /// The opposite of [`titles_list_collections`].
    pub fn titles_alone() -> Self {
        Self::hold(&TITLES_ALONE)
    }
    fn hold(answer: &'static std::thread::LocalKey<std::cell::Cell<bool>>) -> Self {
        answer.set(true);
        Self(answer)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for AltAnswer {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

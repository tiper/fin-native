//! The display sink: the window and ACB plane verbs the player speaks to the television's
//! display layer (`DisplaySink`). Starfish's buffer-feed verbs (`StarfishSeam`) live in
//! `plx_feed_starfish`.
use plx_base::task::MainThread;
pub use plx_base::task::ReleaseTicket;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_long};
pub use super::plane::PlaneCompletion;

/// Which video-plane binding this television has. See `src/starfish.h`'s `VP_*` and the long
/// comment at the top of `src/video_plane.c`.
pub const VP_NONE: c_int = 0;
/// The legacy ACB plane; controlled URI experiments require this mode.
pub const VP_ACB: c_int = 1;
pub const VP_EXPORTED: c_int = 2;

/// **Exclusive ownership of the constructed native object for its `Unload`, movable off the main
/// thread.** `unload` is the one control verb that takes [`ReleaseTicket`] instead of a `&MainThread`: on the dev
/// set it blocks for 110-150 ms (measured 2026-10-15, release build: a ~35 ms driver `ioctl` in D
/// state, then a ~70 ms wait for the pipeline thread), so a real stop issues it on a worker
/// (`player::engine`'s off-frame release) rather than on the frame that handled BACK.
///
/// Only the main thread can [`issue`](ReleaseTicket::issue) one, and it does so at the moment it gives the
/// object up: the Engine has been taken out of the adapter, every worker that touched the object has
/// been joined, the Rust callback epoch is closed to all but UNLOADCOMPLETED, and nothing else may
/// reach the seam until the release is finished (the adapter is that fence). The precedent is
/// `load`, which already runs on a worker with the object exclusively its own. Not `Clone`: one
/// ticket is one Unload.

/// The volume a freshly loaded pipeline starts at (libpf's `CustomPipeline::getVolume` defaults to
/// 100 when the property is absent): what the paused preroll restores after muting.
pub const PIPELINE_DEFAULT_VOLUME: c_int = 100;

/// What `setState(UNLOADED)` answered (`src/starfish.h`, `acb_unload`). `rv` is the library's own
/// return value: 1 accepted (a completion callback will carry `task`), -2 not registered (nothing
/// was sent, no callback comes), 0 no ACB handle or refused. `task` is the id the call wrote and
/// is meaningful ONLY when `rv == 1`; the seam writes it from a local, never from the slot the
/// other verbs share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneUnload {
    pub rv: c_int,
    pub task: c_long,
}

impl PlaneUnload {
    /// A sink with no plane to unload: nothing was sent, nothing will complete.
    pub const NOT_REGISTERED: Self = Self { rv: super::plane::UNLOAD_NOT_REGISTERED, task: 0 };
}

/// What the paced URI bind's last step answered (`src/starfish.h`, `acb_finish`): the full-screen
/// `setDisplayWindow` and `setState(PLAYING)`. `rv` is 1 only when BOTH calls were accepted, and
/// then each call's firmware task id is in `display_task` / `playing_task`; the firmware completes
/// each call with its own id, and `crate::plane::Plane` matches those two completions (its `Shown`).
/// The ids are meaningful ONLY when `rv == 1`: the seam copies each id out of the library's task
/// slot only for a call that answered 1, and writes 0 otherwise, as [`PlaneUnload::task`] is
/// meaningful only for an answered unload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneFinish {
    pub rv: c_int,
    pub display_task: c_long,
    pub playing_task: c_long,
}

impl PlaneFinish {
    /// A sink with no plane to show: nothing was sent, nothing will complete.
    pub const REFUSED: Self = Self { rv: 0, display_task: 0, playing_task: 0 };
    /// Both calls were accepted and carry the task ids to wait for.
    pub fn accepted(&self) -> bool { self.rv == 1 }
}

/// Shared display surface for URI playback and the buffer-feed player. Window and ACB verbs
/// retain their original main-thread token and native call order. Only the two memoized window
/// queries are token-free; neither mutates the pipeline.
///
/// # Safety
/// Pointer arguments must satisfy the C seam's NUL-termination and lifetime requirements.
/// Every mutating method requires `&MainThread` and is called in the player's bind order.
pub trait DisplaySink: Sync {
    fn window_mode(&self) -> c_int;
    /// The exported windowId the sink holds, or `""` when none was created. Never null. The
    /// storage is the sink's own long-lived buffer (the C seam's `g_window_id`), rewritten only by
    /// `create_window`/`destroy_window` on the main thread, so a caller copies it at once.
    fn window_id(&self) -> &'static CStr;
    /// # Safety
    /// Returns null when no window could be created (or the mode is not `VP_EXPORTED`); callers
    /// must check before reading the id. A non-null pointer is the sink's own buffer, valid until
    /// `destroy_window`.
    unsafe fn create_window(&self, mt: &MainThread) -> *const c_char;
    #[allow(clippy::too_many_arguments)]
    unsafe fn place_window(&self, mt: &MainThread, src_w: c_int, src_h: c_int, dst_x: c_int,
        dst_y: c_int, dst_w: c_int, dst_h: c_int) -> c_int;
    unsafe fn destroy_window(&self, mt: &MainThread);
    unsafe fn plane_create(&self, mt: &MainThread, app_id: *const c_char, player_type: c_int) -> c_long;
    /// Make `handle` (a value [`plane_create`](Self::plane_create) returned) the one every other
    /// `plane_*` verb addresses; true when the sink knows it. A process creates up to two handles
    /// (`crate::plane::PlaneHandle`: Feed's at the boot, the URI engine's on demand), and only the plane owner calls this, when it grants a bind: one
    /// binding at a time makes the current handle the bound one. A sink that holds one handle has
    /// nothing to select, and says so.
    unsafe fn plane_select(&self, _mt: &MainThread, _handle: c_long) -> bool { false }
    /// The library confirmed `AcbAPI_initialize` (its answer was exactly 1) for the CURRENT handle. A
    /// created handle alone is not that. Only meaningful right after that handle's create: the plane
    /// owner reads it once per handle (`PlaneOwner::ensure_handle`: at the boot for Feed's, when its
    /// first source is offered, for the URI engine's) into `HandleSeat::initialized`, which is what the paced URI
    /// bind's gate and the product binding read afterwards.
    unsafe fn plane_initialized(&self, mt: &MainThread) -> bool;
    #[cfg(feature = "devtriggers")]
    unsafe fn plane_probe_dass_available(&self, mt: &MainThread) -> bool;
    /// `setSinkType(MAIN)` + `setMediaId`, as `plane_bind`'s first half: 1 when `setMediaId` was
    /// accepted and the handle's sink is pinned (first bind requires `setSinkType == 1`; repeat
    /// binds on an already-pinned handle accept `setSinkType == 0`). The paced URI bind calls it
    /// once the service has loaded the media.
    unsafe fn plane_media_id(&self, mt: &MainThread, media_id: *const c_char) -> c_int;
    /// `setState(FOREGROUND, LOADED)`: `plane_bind`'s second half, `setState`'s own answer.
    unsafe fn plane_loaded(&self, mt: &MainThread) -> c_int;
    #[cfg(feature = "devtriggers")]
    unsafe fn plane_probe_connect_dass(&self, mt: &MainThread) -> c_int;
    /// The full-screen `setDisplayWindow` and `setState(PLAYING)` of the paced URI bind; `rv` is 1
    /// only when both were accepted (`plane_start`, Feed's, does not check), and then the answer
    /// carries both calls' task ids. Dispatch only: a call is complete when its completion arrives
    /// through [`plane_completions`](Self::plane_completions); route it through
    /// `crate::plane::PlaneOwner::show`, which is the only caller of both.
    unsafe fn plane_finish(&self, mt: &MainThread) -> PlaneFinish;
    unsafe fn plane_bind(&self, mt: &MainThread, media_id: *const c_char);
    unsafe fn plane_send_video_data(&self, mt: &MainThread, source_info: *const c_char) -> c_int;
    unsafe fn plane_send_atmos(&self, mt: &MainThread, media_id: *const c_char) -> c_int;
    unsafe fn plane_start(&self, mt: &MainThread, x: c_long, y: c_long, w: c_long, h: c_long);
    /// `setState(UNLOADED)`: dispatch only. The release is complete when the completion carrying
    /// the returned task arrives through [`plane_completions`](Self::plane_completions); route it
    /// through `crate::plane::PlaneOwner`, which is the only caller of both.
    unsafe fn plane_unload(&self, mt: &MainThread) -> PlaneUnload;
    /// Drain the completion callbacks the firmware delivered on its own thread since the last
    /// call, oldest first, with a `Dropped` marker if the mailbox overflowed. One consumer only:
    /// `PlaneOwner::pump`.
    fn plane_completions(&self, mt: &MainThread) -> Vec<PlaneCompletion>;
    unsafe fn plane_pause(&self, mt: &MainThread);
    unsafe fn plane_resume(&self, mt: &MainThread);
}

macro_rules! refuse_window_verbs {
    () => {
        unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char { std::ptr::null() }
        #[allow(clippy::too_many_arguments)]
        unsafe fn place_window(&self, _mt: &MainThread, _src_w: c_int, _src_h: c_int, _dst_x: c_int,
            _dst_y: c_int, _dst_w: c_int, _dst_h: c_int) -> c_int { 0 }
        unsafe fn destroy_window(&self, _mt: &MainThread) {}
        unsafe fn plane_create(&self, _mt: &MainThread, _app_id: *const c_char, _player_type: c_int) -> c_long { 0 }
    };
}

/// The developer-only `connectDass` experiment verbs, refused.
macro_rules! refuse_dev_plane_verbs {
    () => {
        #[cfg(feature = "devtriggers")]
        unsafe fn plane_probe_dass_available(&self, _mt: &MainThread) -> bool { false }
        #[cfg(feature = "devtriggers")]
        unsafe fn plane_probe_connect_dass(&self, _mt: &MainThread) -> c_int { 0 }
    };
}

macro_rules! refuse_plane_verbs {
    () => {
        unsafe fn plane_initialized(&self, _mt: &MainThread) -> bool { false }
        unsafe fn plane_media_id(&self, _mt: &MainThread, _media_id: *const c_char) -> c_int { 0 }
        unsafe fn plane_loaded(&self, _mt: &MainThread) -> c_int { 0 }
        unsafe fn plane_finish(&self, _mt: &MainThread) -> PlaneFinish { PlaneFinish::REFUSED }
        unsafe fn plane_bind(&self, _mt: &MainThread, _media_id: *const c_char) {}
        unsafe fn plane_send_video_data(&self, _mt: &MainThread, _source_info: *const c_char) -> c_int { -1 }
        unsafe fn plane_send_atmos(&self, _mt: &MainThread, _media_id: *const c_char) -> c_int { 0 }
        unsafe fn plane_start(&self, _mt: &MainThread, _x: c_long, _y: c_long, _w: c_long, _h: c_long) {}
        unsafe fn plane_pause(&self, _mt: &MainThread) {}
        unsafe fn plane_resume(&self, _mt: &MainThread) {}
    };
}

macro_rules! refuse_display_verbs {
    () => {
        refuse_window_verbs!();
        refuse_dev_plane_verbs!();
        refuse_plane_verbs!();
    };
}

/// The two plane verbs a refusing sink answers with nothing to unload and nothing completed.
/// Separate from [`refuse_display_verbs`] so a test double can script just these.
macro_rules! refuse_plane_unload {
    () => {
        unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload { PlaneUnload::NOT_REGISTERED }
        fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> { Vec::new() }
    };
}

/// No display sink: every display/window/plane verb is refused.
pub struct NoSink;

impl DisplaySink for NoSink {
    refuse_display_verbs!();
    refuse_plane_unload!();
    fn window_mode(&self) -> c_int { VP_NONE }
    fn window_id(&self) -> &'static CStr { c"" }
}

/// The task ids [`ScriptedPlaneSink`] answers `plane_finish` with: the device log's own (LOADED,
/// video data, window and PLAYING are tasks 1 to 4 on a fresh handle, `docs/measurements/
/// acb-release-fence-2026-11-04.md`), so a test completes them with `mailbox.push(task, 1)`.
#[cfg(any(test, feature = "test-support"))]
pub const SCRIPTED_DISPLAY_TASK: c_long = 3;
#[cfg(any(test, feature = "test-support"))]
pub const SCRIPTED_PLAYING_TASK: c_long = 4;

/// A display sink for tests of the plane owner and of the backends that use it. Every verb is
/// refused as `NoSink` does except the plane unload (whose answer a test scripts), the completion
/// mailbox (which a test, or the unload itself with `complete_at_once`, fills), the handle create
/// (which answers `create_ids` in order, the last repeating, and 0 when none is scripted), and the
/// ACB bind verbs, which answer success unless a test lists them in `failing` and record each call
/// in `calls` (`plane_send_video_data` records the length of its payload, never its content).
#[cfg(any(test, feature = "test-support"))]
pub struct ScriptedPlaneSink {
    pub unload_answer: std::sync::Mutex<PlaneUnload>,
    /// When set, `plane_unload` queues `(task, 1)` as the firmware would, before it returns.
    pub complete_at_once: std::sync::atomic::AtomicBool,
    pub mailbox: super::plane::CompletionQueue,
    pub unloads: std::sync::atomic::AtomicUsize,
    /// What `plane_initialized` answers.
    pub initialized: std::sync::atomic::AtomicBool,
    /// What each `plane_create` answers: the handle id, one per call, the last repeating.
    pub create_ids: std::sync::Mutex<Vec<c_long>>,
    /// Verb names (`"plane_media_id"`, ...) that answer failure.
    pub failing: std::sync::Mutex<Vec<&'static str>>,
    /// Every ACB verb called, in order.
    pub calls: std::sync::Mutex<Vec<String>>,
}

#[cfg(any(test, feature = "test-support"))]
impl ScriptedPlaneSink {
    pub fn new(unload_answer: PlaneUnload) -> Self {
        Self {
            unload_answer: std::sync::Mutex::new(unload_answer),
            complete_at_once: std::sync::atomic::AtomicBool::new(false),
            mailbox: super::plane::CompletionQueue::new(8),
            unloads: std::sync::atomic::AtomicUsize::new(0),
            initialized: std::sync::atomic::AtomicBool::new(true),
            create_ids: std::sync::Mutex::new(Vec::new()),
            failing: std::sync::Mutex::new(Vec::new()),
            calls: std::sync::Mutex::new(Vec::new()),
        }
    }
    pub fn unload_count(&self) -> usize { self.unloads.load(std::sync::atomic::Ordering::Relaxed) }
    /// The ACB verbs called so far, in order.
    pub fn calls(&self) -> Vec<String> { self.calls.lock().unwrap().clone() }
    /// The player types `plane_create` was asked for so far, in order.
    pub fn created_player_types(&self) -> Vec<c_int> {
        self.calls().iter().filter_map(|call| call.strip_prefix("plane_create ")?.parse().ok()).collect()
    }
    /// Record `verb` and answer 1 (accepted) unless it is listed in `failing`.
    fn answer(&self, verb: &'static str, detail: String) -> c_int {
        self.calls.lock().unwrap().push(if detail.is_empty() { verb.to_owned() } else { format!("{verb} {detail}") });
        c_int::from(!self.failing.lock().unwrap().contains(&verb))
    }
}

#[cfg(any(test, feature = "test-support"))]
impl DisplaySink for ScriptedPlaneSink {
    unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char { std::ptr::null() }
    #[allow(clippy::too_many_arguments)]
    unsafe fn place_window(&self, _mt: &MainThread, _src_w: c_int, _src_h: c_int, _dst_x: c_int,
        _dst_y: c_int, _dst_w: c_int, _dst_h: c_int) -> c_int { 0 }
    unsafe fn destroy_window(&self, _mt: &MainThread) {}
    refuse_dev_plane_verbs!();
    fn window_mode(&self) -> c_int { VP_ACB }
    fn window_id(&self) -> &'static CStr { c"" }
    unsafe fn plane_create(&self, _mt: &MainThread, _app_id: *const c_char, player_type: c_int) -> c_long {
        let asked = self.calls.lock().unwrap().iter().filter(|call| call.starts_with("plane_create ")).count();
        self.calls.lock().unwrap().push(format!("plane_create {player_type}"));
        let ids = self.create_ids.lock().unwrap();
        ids.get(asked).or(ids.last()).copied().unwrap_or(0)
    }
    unsafe fn plane_initialized(&self, _mt: &MainThread) -> bool {
        self.initialized.load(std::sync::atomic::Ordering::Relaxed)
    }
    unsafe fn plane_select(&self, _mt: &MainThread, handle: c_long) -> bool {
        self.answer("plane_select", handle.to_string()) == 1
    }
    unsafe fn plane_media_id(&self, _mt: &MainThread, media_id: *const c_char) -> c_int {
        self.answer("plane_media_id", unsafe { CStr::from_ptr(media_id) }.to_string_lossy().into_owned())
    }
    unsafe fn plane_loaded(&self, _mt: &MainThread) -> c_int { self.answer("plane_loaded", String::new()) }
    unsafe fn plane_finish(&self, _mt: &MainThread) -> PlaneFinish {
        if self.answer("plane_finish", String::new()) == 1 {
            PlaneFinish { rv: 1, display_task: SCRIPTED_DISPLAY_TASK, playing_task: SCRIPTED_PLAYING_TASK }
        } else {
            PlaneFinish::REFUSED
        }
    }
    unsafe fn plane_bind(&self, _mt: &MainThread, _media_id: *const c_char) {
        self.answer("plane_bind", String::new());
    }
    unsafe fn plane_send_video_data(&self, _mt: &MainThread, source_info: *const c_char) -> c_int {
        self.answer("plane_send_video_data", format!("len={}", unsafe { CStr::from_ptr(source_info) }.to_bytes().len()))
    }
    unsafe fn plane_send_atmos(&self, _mt: &MainThread, _media_id: *const c_char) -> c_int { 0 }
    unsafe fn plane_start(&self, _mt: &MainThread, _x: c_long, _y: c_long, _w: c_long, _h: c_long) {}
    unsafe fn plane_pause(&self, _mt: &MainThread) { self.answer("plane_pause", String::new()); }
    unsafe fn plane_resume(&self, _mt: &MainThread) { self.answer("plane_resume", String::new()); }
    unsafe fn plane_unload(&self, _mt: &MainThread) -> PlaneUnload {
        self.unloads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.calls.lock().unwrap().push("plane_unload".to_owned());
        let answer = *self.unload_answer.lock().unwrap();
        if answer.rv == 1 && self.complete_at_once.load(std::sync::atomic::Ordering::Relaxed) {
            self.mailbox.push(i64::from(answer.task), 1);
        }
        answer
    }
    fn plane_completions(&self, _mt: &MainThread) -> Vec<PlaneCompletion> { self.mailbox.drain() }
}

/// One exported-window verb [`ScriptedWindowSink`] was asked for, in the order it was asked.
/// `Place` carries the source size and the whole destination rectangle `(x, y, w, h)`.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowCall {
    Create,
    Place { src: (c_int, c_int), dst: (c_int, c_int, c_int, c_int) },
    Destroy,
}

/// A display sink in `VP_EXPORTED` mode for tests of a backend that owns an exported window (webOS
/// 5+): it hands out one window id, answers every placement with `place_rv`, and records each
/// window verb in `calls`. Every other verb is refused as `NoSink` does.
#[cfg(any(test, feature = "test-support"))]
pub struct ScriptedWindowSink {
    /// What `place_window` answers.
    pub place_rv: c_int,
    /// Every window verb called, in order.
    pub calls: std::sync::Mutex<Vec<WindowCall>>,
}

#[cfg(any(test, feature = "test-support"))]
impl ScriptedWindowSink {
    pub fn new(place_rv: c_int) -> Self { Self { place_rv, calls: std::sync::Mutex::new(Vec::new()) } }
    /// The window verbs called so far, in order.
    pub fn calls(&self) -> Vec<WindowCall> { self.calls.lock().unwrap().clone() }
    /// How many times a window was destroyed.
    pub fn destroys(&self) -> usize { self.calls().iter().filter(|call| **call == WindowCall::Destroy).count() }
}

#[cfg(any(test, feature = "test-support"))]
impl DisplaySink for ScriptedWindowSink {
    refuse_dev_plane_verbs!();
    refuse_plane_verbs!();
    refuse_plane_unload!();
    fn window_mode(&self) -> c_int { VP_EXPORTED }
    fn window_id(&self) -> &'static CStr { c"scripted-window" }
    unsafe fn create_window(&self, _mt: &MainThread) -> *const c_char {
        self.calls.lock().unwrap().push(WindowCall::Create);
        c"scripted-window".as_ptr()
    }
    unsafe fn place_window(&self, _mt: &MainThread, src_w: c_int, src_h: c_int, dst_x: c_int,
        dst_y: c_int, dst_w: c_int, dst_h: c_int) -> c_int {
        self.calls.lock().unwrap().push(WindowCall::Place {
            src: (src_w, src_h), dst: (dst_x, dst_y, dst_w, dst_h) });
        self.place_rv
    }
    unsafe fn destroy_window(&self, _mt: &MainThread) { self.calls.lock().unwrap().push(WindowCall::Destroy); }
    unsafe fn plane_create(&self, _mt: &MainThread, _app_id: *const c_char, _player_type: c_int) -> c_long { 0 }
}

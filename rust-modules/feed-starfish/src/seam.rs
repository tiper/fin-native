//! The Starfish media pipeline seam: the C-level BUFFERSTREAM/codec verbs that sit beside
//! [`plx_acb::sink::DisplaySink`] (`src/starfish.h`).

use plx_acb::sink::{DisplaySink, NoSink, PlaneCompletion, PlaneFinish, PlaneUnload};
use plx_base::task::{MainThread, ReleaseTicket};
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_long, c_uint};
use std::sync::OnceLock;

/// Buffer-feed controls over the Starfish seam (`src/starfish.h`), extending
/// [`plx_acb::sink::DisplaySink`] with native load, feed, seek, and lifecycle verbs.
///
/// Same arguments and C return values as the seam; `&MainThread` on every method but `load` (the
/// media worker calls it) and `unload` (a [`ReleaseTicket`], so a worker may issue it).
///
/// # Safety
/// Every `unsafe fn` here forwards to a C verb that wants the arguments `src/starfish.h` documents:
/// a payload or id pointer must be a valid NUL-terminated string for the call, and `feed`'s
/// `p`/`size` a readable buffer. Apart from `load` and `unload`, the verbs must be called on the
/// main thread (which `&MainThread` witnesses), in the order the player's pump drives them.
pub trait StarfishSeam: DisplaySink + Sync {
    /// True when this sink has no video path at all, so a `Load` it refuses says nothing about what
    /// the television's pipeline would have admitted.
    fn lacks_video_path(&self) -> bool;
    /// Positive proof that a joined Load never left a native object behind.
    fn no_object_proof(&self, _mt: &MainThread) -> bool {
        false
    }
    /// # Safety
    /// Runs off the main thread on the media worker. `payload` must remain valid for the call.
    unsafe fn load(&self, payload: *const c_char, epoch: u32) -> c_int;
    unsafe fn ready(&self, mt: &MainThread) -> c_int;
    unsafe fn is_load_completed(&self, mt: &MainThread) -> c_int;
    unsafe fn play(&self, mt: &MainThread) -> c_int;
    unsafe fn pause(&self, mt: &MainThread) -> c_int;
    unsafe fn set_volume(&self, mt: &MainThread, volume: c_int) -> c_int;
    unsafe fn flush(&self, mt: &MainThread) -> c_int;
    unsafe fn push_eos(&self, mt: &MainThread) -> c_int;
    unsafe fn set_time_to_decode(&self, mt: &MainThread, position_ns: i64) -> c_int;
    unsafe fn set_content_info(&self, mt: &MainThread, position_ns: i64) -> c_int;
    unsafe fn send_segment(&self, mt: &MainThread) -> c_int;
    unsafe fn seek(&self, mt: &MainThread, ms: i64) -> c_int;
    fn feed_abi_is_cow(&self) -> bool;
    unsafe fn feed(&self, mt: &MainThread, p: *const u8, size: c_uint, pts: i64, es_data: c_int) -> c_char;
    /// # Safety
    /// May run off the main thread on the strength of `owner`.
    unsafe fn unload(&self, owner: &ReleaseTicket);
    unsafe fn callback_gate_retire(&self, mt: &MainThread) -> c_int;
    unsafe fn callback_intercepts(&self, mt: &MainThread) -> u32;
    unsafe fn destroy(&self, mt: &MainThread) -> c_int;
    unsafe fn quarantine(&self, mt: &MainThread);
}

static INSTALLED: OnceLock<&'static dyn StarfishSeam> = OnceLock::new();

/// Register the webOS [`StarfishSeam`] once at boot (`plx_platform_webos`).
pub fn install(seam: &'static dyn StarfishSeam) -> Result<(), &'static dyn StarfishSeam> {
    INSTALLED.set(seam)
}

/// The installed Starfish seam, defaulting to [`NoStarfish`] when none is installed.
pub fn installed() -> &'static dyn StarfishSeam {
    INSTALLED.get().copied().unwrap_or(&NoStarfish)
}

macro_rules! refuse_starfish_verbs {
    () => {
        unsafe fn load(&self, _payload: *const c_char, _epoch: u32) -> c_int {
            0
        }
        unsafe fn ready(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn is_load_completed(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn play(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn pause(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn set_volume(&self, _mt: &MainThread, _volume: c_int) -> c_int {
            0
        }
        unsafe fn flush(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn push_eos(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn set_time_to_decode(&self, _mt: &MainThread, _position_ns: i64) -> c_int {
            0
        }
        unsafe fn set_content_info(&self, _mt: &MainThread, _position_ns: i64) -> c_int {
            0
        }
        unsafe fn send_segment(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn seek(&self, _mt: &MainThread, _ms: i64) -> c_int {
            0
        }
        unsafe fn feed(
            &self,
            _mt: &MainThread,
            _p: *const u8,
            _size: c_uint,
            _pts: i64,
            _es_data: c_int,
        ) -> c_char {
            b'e' as c_char
        }
        unsafe fn unload(&self, _owner: &ReleaseTicket) {}
        unsafe fn callback_gate_retire(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn callback_intercepts(&self, _mt: &MainThread) -> u32 {
            0
        }
        unsafe fn destroy(&self, _mt: &MainThread) -> c_int {
            0
        }
        unsafe fn quarantine(&self, _mt: &MainThread) {}
    };
}

macro_rules! refuse_display_verbs {
    () => {
        fn window_mode(&self) -> c_int {
            NoSink.window_mode()
        }
        fn window_id(&self) -> &'static CStr {
            NoSink.window_id()
        }
        unsafe fn create_window(&self, mt: &MainThread) -> *const c_char {
            NoSink.create_window(mt)
        }
        unsafe fn place_window(
            &self,
            mt: &MainThread,
            sw: c_int,
            sh: c_int,
            dx: c_int,
            dy: c_int,
            dw: c_int,
            dh: c_int,
        ) -> c_int {
            NoSink.place_window(mt, sw, sh, dx, dy, dw, dh)
        }
        unsafe fn destroy_window(&self, mt: &MainThread) {
            NoSink.destroy_window(mt)
        }
        unsafe fn plane_create(&self, mt: &MainThread, app_id: *const c_char, player_type: c_int) -> c_long {
            NoSink.plane_create(mt, app_id, player_type)
        }
        unsafe fn plane_initialized(&self, mt: &MainThread) -> bool {
            NoSink.plane_initialized(mt)
        }
        #[cfg(feature = "devtriggers")]
        unsafe fn plane_probe_dass_available(&self, mt: &MainThread) -> bool {
            NoSink.plane_probe_dass_available(mt)
        }
        unsafe fn plane_media_id(&self, mt: &MainThread, media_id: *const c_char) -> c_int {
            NoSink.plane_media_id(mt, media_id)
        }
        unsafe fn plane_loaded(&self, mt: &MainThread) -> c_int {
            NoSink.plane_loaded(mt)
        }
        #[cfg(feature = "devtriggers")]
        unsafe fn plane_probe_connect_dass(&self, mt: &MainThread) -> c_int {
            NoSink.plane_probe_connect_dass(mt)
        }
        unsafe fn plane_finish(&self, mt: &MainThread) -> PlaneFinish {
            NoSink.plane_finish(mt)
        }
        unsafe fn plane_bind(&self, mt: &MainThread, media_id: *const c_char) {
            NoSink.plane_bind(mt, media_id)
        }
        unsafe fn plane_send_video_data(&self, mt: &MainThread, source_info: *const c_char) -> c_int {
            NoSink.plane_send_video_data(mt, source_info)
        }
        unsafe fn plane_send_atmos(&self, mt: &MainThread, media_id: *const c_char) -> c_int {
            NoSink.plane_send_atmos(mt, media_id)
        }
        unsafe fn plane_start(&self, mt: &MainThread, x: c_long, y: c_long, w: c_long, h: c_long) {
            NoSink.plane_start(mt, x, y, w, h)
        }
        unsafe fn plane_unload(&self, mt: &MainThread) -> PlaneUnload {
            NoSink.plane_unload(mt)
        }
        fn plane_completions(&self, mt: &MainThread) -> Vec<PlaneCompletion> {
            NoSink.plane_completions(mt)
        }
        unsafe fn plane_pause(&self, mt: &MainThread) {
            NoSink.plane_pause(mt)
        }
        unsafe fn plane_resume(&self, mt: &MainThread) {
            NoSink.plane_resume(mt)
        }
    };
}

/// Refusing Starfish seam for configurations without an active packet-feed pipeline.
pub struct NoStarfish;

pub static NO_STARFISH: NoStarfish = NoStarfish;

impl DisplaySink for NoStarfish {
    refuse_display_verbs!();
}

impl StarfishSeam for NoStarfish {
    fn lacks_video_path(&self) -> bool {
        false
    }
    refuse_starfish_verbs!();
    fn feed_abi_is_cow(&self) -> bool {
        false
    }
}

/// A fence in front of a real [`StarfishSeam`] while an off-frame `Unload` owns the native object.
pub struct RefusingStarfish(pub fn() -> &'static dyn StarfishSeam);

impl DisplaySink for RefusingStarfish {
    refuse_display_verbs!();
}

impl StarfishSeam for RefusingStarfish {
    fn lacks_video_path(&self) -> bool {
        (self.0)().lacks_video_path()
    }
    refuse_starfish_verbs!();
    fn feed_abi_is_cow(&self) -> bool {
        (self.0)().feed_abi_is_cow()
    }
}

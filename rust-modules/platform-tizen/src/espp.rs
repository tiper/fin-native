//! Shared `libesplusplayer.so` C ABI bindings, dynamic loader seam, callback mailbox/user-data
//! lifetime guard, and Ecore display bind shared between `esprobe` and `player::feed`.
//!
//! **Where every declaration comes from.** No header for `libesplusplayer.so` ships in the Tizen
//! SDK this repository uses, so nothing here is written from a header. Each function, struct and
//! constant is the firmware's own managed binding, `Tizen.TV.Multimedia.ESPlayer.dll`
//! (`csapi-tv-multimedia 1.1.18`, read from the TV 10.0 emulator image's
//! `/usr/share/dotnet.tizen/framework/`): its `Interop.NativeESPlusPlayer` P/Invokes name the symbol
//! and argument types, its `Native*` structs give field order, and its enums give the native
//! constants. The library itself (`esplusplayer 1.11.3` on that image, SONAME `libesplusplayer.so`)
//! exports `get_size_of_esplusplayer_{es_packet,video_stream_info,audio_stream_info}` (`64`, `40`,
//! and `32` bytes), which [`probe_api`] / [`layout_matches`] verifies lazily before anything is
//! submitted, so a set (armv7 included) whose packet or stream-info struct sizes differ from this
//! build's is a logged refusal, never a misread buffer. It has no mandatory `get_size_of_*` export
//! for [`MatroskaColor`] (`136` bytes here, from the binding's `ESMatroskaColor`), so [`probe_api`]
//! checks the optional `get_size_of_esplusplayer_matroska_color_info` export (`esplus_color_size`)
//! and sets `ApiReady::matroska_color` (and [`EsPlusOps::matroska_color_verified`]) `true` ONLY
//! when exported and equal to `size_of::<MatroskaColor>()`; otherwise callers omit
//! `matroska_color_info` (`null`) rather than risking an out-of-bounds read on unknown firmware.

use crate::hosted::Hosted;
use plx_base::dynlib::Loaded;
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

#[cfg(feature = "play-feed")]
use plx_playback_contract::video::ContainerHdr;

/// The default screen rectangle (`ecore::Window::create`).
pub const DEFAULT_DISPLAY_AREA: [c_int; 4] = [0, 0, 1920, 1080];
/// How long the worker waits for the host's main thread to bind the Ecore display.
pub const DISPLAY_WAIT: Duration = Duration::from_secs(5);

/// `esplusplayer_es_packet` (the binding's `NativePacket`).
#[repr(C)]
pub struct EsPacket {
    pub stream_type: c_int,
    pub buffer: *mut c_char,
    pub buffer_size: u32,
    pub pts: u64,
    pub duration: u64,
    pub matroska_color_info: *mut c_void,
    pub hdr10p_metadata_size: u32,
    pub hdr10p_metadata: *mut c_char,
}

/// `esplusplayer_video_stream_info` (the binding's `NativeVideoStreamInfo`).
#[repr(C)]
pub struct VideoStreamInfo {
    pub codec_data: *mut c_char,
    pub codec_data_length: u32,
    pub mime_type: c_int,
    pub width: u32,
    pub height: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub framerate_num: u32,
    pub framerate_den: u32,
}

/// `esplusplayer_audio_stream_info` (the binding's `NativeAudioStreamInfo`).
#[repr(C)]
pub struct AudioStreamInfo {
    pub codec_data: *mut c_char,
    pub codec_data_length: u32,
    pub mime_type: c_int,
    pub bitrate: u32,
    pub channels: u32,
    pub sample_rate: u32,
}

/// The mastering display metadata inside [`MatroskaColor`] (`ESMatroskaMasteringMetadata`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MasteringMetadata {
    pub primary_r_x: f64,
    pub primary_r_y: f64,
    pub primary_g_x: f64,
    pub primary_g_y: f64,
    pub primary_b_x: f64,
    pub primary_b_y: f64,
    pub white_x: f64,
    pub white_y: f64,
    pub luminance_max: f64,
    pub luminance_min: f64,
}

/// The colour description a video packet may carry (`ESMatroskaColor`, Matroska `Colour`, `136`
/// bytes in `csapi-tv-multimedia 1.1.18` / `Tizen.TV.Multimedia.ESPlayer.dll`).
///
/// Unlike `EsPacket`, `VideoStreamInfo`, and `AudioStreamInfo`, `libesplusplayer.so` has no
/// mandatory `get_size_of_*` export for this struct, so callers attach it only when
/// [`EsPlusOps::matroska_color_verified`] proves the optional
/// `get_size_of_esplusplayer_matroska_color_info` symbol is exported and matches
/// `size_of::<MatroskaColor>()`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MatroskaColor {
    pub matrix_coefficients: u32,
    pub bits_per_channel: u32,
    pub chroma_subsampling_horz: u32,
    pub chroma_subsampling_vert: u32,
    pub cb_subsampling_horz: u32,
    pub cb_subsampling_vert: u32,
    pub chroma_siting_horz: u32,
    pub chroma_siting_vert: u32,
    pub range: u32,
    pub transfer_characteristics: u32,
    pub primaries: u32,
    pub max_cll: u32,
    pub max_fall: u32,
    pub metadata: MasteringMetadata,
}

/// The HDR10 colour of the bundled `hevc10` probe clip.
pub fn hdr10_colour() -> MatroskaColor {
    MatroskaColor {
        matrix_coefficients: 9,
        bits_per_channel: 10,
        range: 1,
        transfer_characteristics: 16,
        primaries: 9,
        max_cll: 1000,
        max_fall: 400,
        metadata: MasteringMetadata {
            primary_r_x: 0.680,
            primary_r_y: 0.320,
            primary_g_x: 0.265,
            primary_g_y: 0.690,
            primary_b_x: 0.150,
            primary_b_y: 0.060,
            white_x: 0.3127,
            white_y: 0.3290,
            luminance_max: 1000.0,
            luminance_min: 0.0001,
        },
        ..MatroskaColor::default()
    }
}

#[cfg(feature = "play-feed")]
pub fn matroska_color_of(hdr: &ContainerHdr, bit_depth: u8) -> MatroskaColor {
    let rat = |(num, den): (i32, i32)| -> f64 {
        if den != 0 {
            f64::from(num) / f64::from(den)
        } else {
            0.0
        }
    };
    let (max_cll, max_fall) = hdr.cll.unwrap_or((0, 0));
    let mut metadata = MasteringMetadata::default();
    if let Some(m) = hdr.mastering {
        if m.has_primaries {
            metadata.primary_r_x = rat(m.primaries[0][0]);
            metadata.primary_r_y = rat(m.primaries[0][1]);
            metadata.primary_g_x = rat(m.primaries[1][0]);
            metadata.primary_g_y = rat(m.primaries[1][1]);
            metadata.primary_b_x = rat(m.primaries[2][0]);
            metadata.primary_b_y = rat(m.primaries[2][1]);
            metadata.white_x = rat(m.white_point[0]);
            metadata.white_y = rat(m.white_point[1]);
        }
        if m.has_luminance {
            metadata.luminance_max = rat(m.max_luminance);
            metadata.luminance_min = rat(m.min_luminance);
        }
    }
    MatroskaColor {
        matrix_coefficients: hdr.mc.max(0) as u32,
        bits_per_channel: u32::from(if bit_depth == 0 { 10 } else { bit_depth }),
        range: 1,
        transfer_characteristics: hdr.trc.max(0) as u32,
        primaries: hdr.pri.max(0) as u32,
        max_cll,
        max_fall,
        metadata,
        ..MatroskaColor::default()
    }
}

/// `esplusplayer_stream_type`.
pub const STREAM_AUDIO: c_int = 0;
pub const STREAM_VIDEO: c_int = 1;
/// `esplusplayer_display_type`: OVERLAY is 1 here (the capi player's OVERLAY is 0).
pub const DISPLAY_OVERLAY: c_int = 1;
/// `esplusplayer_display_mode`.
pub const DISPLAY_MODE_LETTER_BOX: c_int = 0;

/// `esplusplayer_submit_status`.
pub const SUBMIT_NOT_PREPARED: c_int = 0;
pub const SUBMIT_INVALID_PACKET: c_int = 1;
pub const SUBMIT_OUT_OF_MEMORY: c_int = 2;
pub const SUBMIT_FULL: c_int = 3;
pub const SUBMIT_SUCCESS: c_int = 4;

/// `esplusplayer_buffer_status`.
pub const BUFFER_UNDERRUN: c_int = 0;

/// `esplusplayer_video_mime_type` / `esplusplayer_audio_mime_type` numeric codes.
pub const VIDEO_MIME_H264: c_int = 2;
pub const VIDEO_MIME_HEVC: c_int = 3;
pub const VIDEO_MIME_VP9: c_int = 8;
pub const VIDEO_MIME_AV1: c_int = 10;

pub const AUDIO_MIME_AAC: c_int = 1;
pub const AUDIO_MIME_AC3: c_int = 4;
pub const AUDIO_MIME_EAC3: c_int = 5;
pub const AUDIO_MIME_PCM_S16LE: c_int = 8;

#[cfg(feature = "play-feed")]
pub fn video_mime(codec: &str) -> Option<c_int> {
    if codec.eq_ignore_ascii_case("h264") {
        Some(VIDEO_MIME_H264)
    } else if codec.eq_ignore_ascii_case("hevc") || codec.eq_ignore_ascii_case("h265") {
        Some(VIDEO_MIME_HEVC)
    } else if codec.eq_ignore_ascii_case("vp9") {
        Some(VIDEO_MIME_VP9)
    } else if codec.eq_ignore_ascii_case("av1") {
        Some(VIDEO_MIME_AV1)
    } else {
        None
    }
}

#[cfg(feature = "play-feed")]
pub fn audio_mime(codec: &str) -> Option<c_int> {
    if codec.eq_ignore_ascii_case("aac") {
        Some(AUDIO_MIME_AAC)
    } else if codec.eq_ignore_ascii_case("ac3") {
        Some(AUDIO_MIME_AC3)
    } else if codec.eq_ignore_ascii_case("eac3") {
        Some(AUDIO_MIME_EAC3)
    } else if codec.eq_ignore_ascii_case("pcm_s16le") || codec.eq_ignore_ascii_case("pcm") {
        Some(AUDIO_MIME_PCM_S16LE)
    } else {
        None
    }
}

/// `esplusplayer_error_type` names for the values the binding lists (`ErrorType`), for logs.
pub fn error_name(code: c_int) -> &'static str {
    match code {
        0 => "none",
        -12 => "out_of_memory",
        -105 => "buffer_space",
        -13 => "permission_denied",
        -22 => "invalid_parameter",
        -38 => "invalid_operation",
        -26476511 => "seek_failed",
        -26476510 => "invalid_state",
        -26476509 => "not_supported_file",
        -26476506 => "connection_failed",
        -26476500 => "resource_limit",
        -26476498 => "not_supported_audio_codec",
        -26476497 => "not_supported_video_codec",
        -26472440 => "not_supported_format",
        -26472439 => "unknown",
        _ => "?",
    }
}

pub fn submit_name(status: c_int) -> &'static str {
    match status {
        SUBMIT_NOT_PREPARED => "not_prepared",
        SUBMIT_INVALID_PACKET => "invalid_packet",
        SUBMIT_OUT_OF_MEMORY => "out_of_memory",
        SUBMIT_FULL => "full",
        SUBMIT_SUCCESS => "success",
        _ => "?",
    }
}

pub type VoidCb = unsafe extern "C" fn(*mut c_void);
pub type ErrorCb = unsafe extern "C" fn(c_int, *mut c_void);
pub type BufferCb = unsafe extern "C" fn(c_int, c_int, *mut c_void);
pub type TypeCb = unsafe extern "C" fn(c_int, *mut c_void);
pub type BoolCb = unsafe extern "C" fn(bool, *mut c_void);
pub type SeekCb = unsafe extern "C" fn(c_int, u64, *mut c_void);

plx_base::dynlib! {
    /// The player: every call the ES+ player makes, as the firmware's binding declares it.
    pub esplus: ["libesplusplayer.so"] {
        fn esplusplayer_create() -> *mut c_void;
        fn esplusplayer_destroy(h: *mut c_void) -> c_int;
        fn esplusplayer_open(h: *mut c_void) -> c_int;
        fn esplusplayer_close(h: *mut c_void) -> c_int;
        fn esplusplayer_prepare_async(h: *mut c_void) -> c_int;
        fn esplusplayer_start(h: *mut c_void) -> c_int;
        fn esplusplayer_stop(h: *mut c_void) -> c_int;
        fn esplusplayer_pause(h: *mut c_void) -> c_int;
        fn esplusplayer_resume(h: *mut c_void) -> c_int;
        fn esplusplayer_seek(h: *mut c_void, ms: u64) -> c_int;
        fn esplusplayer_set_ecore_display(h: *mut c_void, kind: c_int, window: *mut c_void, x: c_int, y: c_int, w: c_int, hgt: c_int) -> c_int;
        fn esplusplayer_set_display_mode(h: *mut c_void, mode: c_int) -> c_int;
        fn esplusplayer_get_state(h: *mut c_void) -> c_int;
        fn esplusplayer_submit_packet(h: *mut c_void, packet: *mut EsPacket) -> c_int;
        fn esplusplayer_submit_eos_packet(h: *mut c_void, stream_type: c_int) -> c_int;
        fn esplusplayer_set_audio_stream_info(h: *mut c_void, info: *mut AudioStreamInfo) -> c_int;
        fn esplusplayer_set_video_stream_info(h: *mut c_void, info: *mut VideoStreamInfo) -> c_int;
        fn esplusplayer_get_playing_time(h: *mut c_void, ms: *mut u64) -> c_int;
        fn esplusplayer_set_error_cb(h: *mut c_void, cb: ErrorCb, user: *mut c_void) -> c_int;
        fn esplusplayer_set_buffer_status_cb(h: *mut c_void, cb: BufferCb, user: *mut c_void) -> c_int;
        fn esplusplayer_set_resource_conflicted_cb(h: *mut c_void, cb: VoidCb, user: *mut c_void) -> c_int;
        fn esplusplayer_set_eos_cb(h: *mut c_void, cb: VoidCb, user: *mut c_void) -> c_int;
        fn esplusplayer_set_ready_to_prepare_cb(h: *mut c_void, cb: TypeCb, user: *mut c_void) -> c_int;
        fn esplusplayer_set_prepare_async_done_cb(h: *mut c_void, cb: BoolCb, user: *mut c_void) -> c_int;
        fn esplusplayer_set_seek_done_cb(h: *mut c_void, cb: VoidCb, user: *mut c_void) -> c_int;
        fn esplusplayer_set_ready_to_seek_cb(h: *mut c_void, cb: SeekCb, user: *mut c_void) -> c_int;
    }
}

plx_base::dynlib! {
    /// The library's own sizes of the three structs handed to `libesplusplayer.so`.
    pub esplus_sizes: ["libesplusplayer.so"] {
        fn get_size_of_esplusplayer_es_packet() -> c_int;
        fn get_size_of_esplusplayer_video_stream_info() -> c_int;
        fn get_size_of_esplusplayer_audio_stream_info() -> c_int;
    }
}

plx_base::dynlib! {
    /// Optional size export for [`MatroskaColor`] (`ESMatroskaColor`). Absent on firmwares like
    /// `esplusplayer 1.11.3`; when missing or mismatched, `matroska_color_info` is omitted (`null`).
    pub esplus_color_size: ["libesplusplayer.so"] {
        fn get_size_of_esplusplayer_matroska_color_info() -> c_int;
    }
}

plx_base::dynlib! {
    /// The optional first-decoded-picture callback export.
    pub esplus_first_frame: ["libesplusplayer.so"] {
        fn esplusplayer_set_first_video_decoding_done_cb(h: *mut c_void, cb: VoidCb, user: *mut c_void) -> c_int;
    }
}

plx_base::dynlib! {
    /// The library's Ecore Wayland2 window lookup (`HOST THREAD`).
    pub ecore_find: ["libecore_wl2.so.1"] {
        fn ecore_wl2_connected_display_get(name: *const c_char) -> *mut c_void;
        fn ecore_wl2_display_window_find(display: *mut c_void, id: u32) -> *mut c_void;
    }
}

/// This build's sizes of the three structs, in the order the library's `get_size_of_*` report them.
pub fn compiled_sizes() -> [usize; 3] {
    [
        std::mem::size_of::<EsPacket>(),
        std::mem::size_of::<VideoStreamInfo>(),
        std::mem::size_of::<AudioStreamInfo>(),
    ]
}

/// Whether the library's sizes match this build's, exactly.
pub fn layout_matches(native: [i64; 3]) -> bool {
    native.iter().zip(compiled_sizes()).all(|(n, c)| *n >= 0 && *n as usize == c)
}

/// Opaque native player handle token (`0` is null). Stored as `usize` so the worker owner can pass
/// it to `Hosted::on_host` without raw-pointer `!Send` wrappers.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EsHandle(pub usize);

impl EsHandle {
    pub const NULL: Self = Self(0);

    pub fn is_null(self) -> bool {
        self.0 == 0
    }

    pub fn as_ptr(self) -> *mut c_void {
        self.0 as *mut c_void
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EsStream {
    Video,
    Audio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EsCallback {
    Error(c_int),
    Buffer(EsStream, c_int),
    ResourceConflicted,
    Eos,
    ReadyToPrepare(EsStream),
    PrepareDone(bool),
    FirstFrame,
    SeekDone,
    ReadyToSeek(EsStream, u64),
}

/// Receiver for native C callbacks marshalled out of `libesplusplayer.so`.
pub trait CallbackTarget: Send + Sync + 'static {
    fn push(&self, cb: EsCallback);
}

struct CallbackBox {
    target: Arc<dyn CallbackTarget>,
}

/// Counted callback `user_data` handed to `libesplusplayer.so` (`Arc::into_raw`).
///
/// Dropping `UserData` leaks the reference deliberately so late C callbacks never touch freed
/// memory; ONLY [`UserData::release`] (called strictly after `esplusplayer_destroy == 0`) frees it.
pub struct UserData(*const CallbackBox);

// SAFETY: `CallbackBox` holds an `Arc<dyn CallbackTarget>` where `CallbackTarget: Send + Sync`.
unsafe impl Send for UserData {}
// SAFETY: `CallbackBox` is immutable after construction.
unsafe impl Sync for UserData {}

impl UserData {
    pub fn new(target: Arc<dyn CallbackTarget>) -> Self {
        let boxed = Arc::new(CallbackBox { target });
        Self(Arc::into_raw(boxed))
    }

    pub fn ptr_usize(&self) -> usize {
        self.0 as usize
    }

    /// Free the `libesplusplayer.so` reference to the callback target.
    ///
    /// # Safety
    /// Caller guarantees `esplusplayer_destroy` returned `0`, so no further callback will fire with
    /// this pointer.
    pub unsafe fn release(self) {
        // SAFETY: constructed by `Arc::into_raw` in `UserData::new`.
        drop(Arc::from_raw(self.0));
    }
}

/// Shared worker mailbox counting callback thread origin (used by `esprobe` and tests).
pub struct Mailbox {
    queue: Mutex<VecDeque<EsCallback>>,
    wake: Condvar,
    worker: ThreadId,
    pub on_worker: AtomicU32,
    pub elsewhere: AtomicU32,
}

impl Mailbox {
    pub fn new(worker: ThreadId) -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            worker,
            on_worker: AtomicU32::new(0),
            elsewhere: AtomicU32::new(0),
        }
    }

    pub fn drain(&self, wait: Duration) -> Vec<EsCallback> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() && !wait.is_zero() {
            q = self.wake.wait_timeout(q, wait).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
        }
        q.drain(..).collect()
    }
}

impl CallbackTarget for Mailbox {
    fn push(&self, cb: EsCallback) {
        if std::thread::current().id() == self.worker {
            self.on_worker.fetch_add(1, Ordering::Relaxed);
        } else {
            self.elsewhere.fetch_add(1, Ordering::Relaxed);
        }
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).push_back(cb);
        self.wake.notify_one();
    }
}

/// Deliver one `EsCallback` into the `CallbackBox` addressed by `user` (safe across unwinds).
///
/// # Safety
/// `user` must be null or a pointer returned by [`UserData::ptr`] whose `UserData::release` has not run.
pub unsafe fn post_callback(user: *mut c_void, cb: EsCallback) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(target) = (user as *const CallbackBox).as_ref() {
            target.target.push(cb);
        }
    }));
}

fn stream_of(t: c_int) -> EsStream {
    if t == STREAM_VIDEO {
        EsStream::Video
    } else {
        EsStream::Audio
    }
}

pub unsafe extern "C" fn on_error(code: c_int, user: *mut c_void) {
    post_callback(user, EsCallback::Error(code));
}
pub unsafe extern "C" fn on_buffer(t: c_int, status: c_int, user: *mut c_void) {
    post_callback(user, EsCallback::Buffer(stream_of(t), status));
}
pub unsafe extern "C" fn on_conflict(user: *mut c_void) {
    post_callback(user, EsCallback::ResourceConflicted);
}
pub unsafe extern "C" fn on_eos(user: *mut c_void) {
    post_callback(user, EsCallback::Eos);
}
pub unsafe extern "C" fn on_ready_to_prepare(t: c_int, user: *mut c_void) {
    post_callback(user, EsCallback::ReadyToPrepare(stream_of(t)));
}
pub unsafe extern "C" fn on_prepare_done(ok: bool, user: *mut c_void) {
    post_callback(user, EsCallback::PrepareDone(ok));
}
pub unsafe extern "C" fn on_first_frame(user: *mut c_void) {
    post_callback(user, EsCallback::FirstFrame);
}
pub unsafe extern "C" fn on_seek_done(user: *mut c_void) {
    post_callback(user, EsCallback::SeekDone);
}
pub unsafe extern "C" fn on_ready_to_seek(t: c_int, offset: u64, user: *mut c_void) {
    post_callback(user, EsCallback::ReadyToSeek(stream_of(t), offset));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiReady {
    pub api_detail: String,
    pub layout_detail: String,
    pub first_frame: bool,
    pub matroska_color: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiLoadError {
    Api(String),
    Layout { api_detail: String, detail: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayBindResult {
    Bound { rc: c_int, mode: c_int },
    Failed(&'static str),
    TimedOut,
}

pub fn describe_loaded(what: &str, loaded: Loaded) -> Result<String, String> {
    match loaded {
        Loaded::Ok(soname) => Ok(format!("{what} bound from {soname}")),
        Loaded::NoLibrary => Err(format!("{what}: libesplusplayer.so did not open")),
        Loaded::Incomplete(soname, n) => Err(format!("{what}: {soname} lacks {n} symbol(s) (named above)")),
    }
}

/// Verify the optional `MatroskaColor` native size export against `size_of::<MatroskaColor>()`.
///
/// Returns `false` immediately when `loaded` is `Err(_)` without invoking `query_size`.
pub(crate) fn verify_matroska_color_size<E>(
    loaded: Result<(), E>,
    query_size: impl FnOnce() -> c_int,
) -> bool {
    if loaded.is_err() {
        return false;
    }
    c_int::try_from(std::mem::size_of::<MatroskaColor>()).ok() == Some(query_size())
}

/// Lazy `dlopen("libesplusplayer.so")` + struct size verification (`layout_matches`).
pub fn probe_api() -> Result<ApiReady, ApiLoadError> {
    let api_detail = describe_loaded("the player API", esplus::load(None)).map_err(ApiLoadError::Api)?;
    let sizes = match describe_loaded("the size exports", esplus_sizes::load(None)) {
        // SAFETY: `esplus_sizes` just bound cleanly; these functions take no args.
        Ok(_) => unsafe {
            [
                i64::from(get_size_of_esplusplayer_es_packet()),
                i64::from(get_size_of_esplusplayer_video_stream_info()),
                i64::from(get_size_of_esplusplayer_audio_stream_info()),
            ]
        },
        Err(detail) => {
            return Err(ApiLoadError::Layout { api_detail, detail });
        }
    };
    let ours = compiled_sizes();
    let layout_detail = format!(
        "es_packet {} / {}, video_stream_info {} / {}, audio_stream_info {} / {} (library / this build)",
        sizes[0], ours[0], sizes[1], ours[1], sizes[2], ours[2]
    );
    if !layout_matches(sizes) {
        return Err(ApiLoadError::Layout { api_detail, detail: layout_detail });
    }
    let first_frame = esplus_first_frame::load(None).ok();
    let matroska_color = verify_matroska_color_size(
        describe_loaded("the MatroskaColor size export", esplus_color_size::load(None)).map(|_| ()),
        || {
            // SAFETY: `esplus_color_size` just bound cleanly; this function takes no args.
            unsafe { get_size_of_esplusplayer_matroska_color_info() }
        },
    );
    Ok(ApiReady { api_detail, layout_detail, first_frame, matroska_color })
}

/// Register all ES+ callbacks before `esplusplayer_open`.
///
/// # Safety
/// `h` must be a live player handle; `user` must live until `esplusplayer_destroy` returns `0`.
pub unsafe fn register_callbacks(
    h: EsHandle,
    user: *mut c_void,
    first_frame: bool,
) -> Result<(), (&'static str, c_int)> {
    let ptr = h.as_ptr();
    let steps: [(&'static str, c_int); 8] = [
        ("set_error_cb", esplusplayer_set_error_cb(ptr, on_error, user)),
        ("set_buffer_status_cb", esplusplayer_set_buffer_status_cb(ptr, on_buffer, user)),
        ("set_resource_conflicted_cb", esplusplayer_set_resource_conflicted_cb(ptr, on_conflict, user)),
        ("set_eos_cb", esplusplayer_set_eos_cb(ptr, on_eos, user)),
        ("set_ready_to_prepare_cb", esplusplayer_set_ready_to_prepare_cb(ptr, on_ready_to_prepare, user)),
        ("set_prepare_async_done_cb", esplusplayer_set_prepare_async_done_cb(ptr, on_prepare_done, user)),
        ("set_seek_done_cb", esplusplayer_set_seek_done_cb(ptr, on_seek_done, user)),
        ("set_ready_to_seek_cb", esplusplayer_set_ready_to_seek_cb(ptr, on_ready_to_seek, user)),
    ];
    if let Some(&(step, rc)) = steps.iter().find(|(_, rc)| *rc != 0) {
        return Err((step, rc));
    }
    if first_frame {
        let rc = esplusplayer_set_first_video_decoding_done_cb(ptr, on_first_frame, user);
        if rc != 0 {
            return Err(("set_first_video_decoding_done_cb", rc));
        }
    }
    Ok(())
}

/// HOST THREAD. Find the Ecore Wayland2 window and bind the player handle as an overlay.
///
/// # Safety
/// Must run on the Ecore main thread against a live player handle.
pub unsafe fn bind_ecore_display(handle: *mut c_void, area: [c_int; 4]) -> Result<(c_int, c_int), &'static str> {
    if !ecore_find::load(None).ok() {
        return Err("libecore_wl2.so.1 lacks the window lookup");
    }
    let display = ecore_wl2_connected_display_get(std::ptr::null());
    if display.is_null() {
        return Err("no connected Ecore display");
    }
    let window = ecore_wl2_display_window_find(display, 1);
    if window.is_null() {
        return Err("Ecore window 1 not found");
    }
    let [x, y, w, h] = area;
    let rc = esplusplayer_set_ecore_display(handle, DISPLAY_OVERLAY, window, x, y, w, h);
    let mode = if rc == 0 { esplusplayer_set_display_mode(handle, DISPLAY_MODE_LETTER_BOX) } else { 0 };
    Ok((rc, mode))
}

/// Dispatch `bind_ecore_display` to the host's main thread and wait up to `wait`.
pub fn bind_display_on_host(
    hosted: &'static Hosted,
    h: EsHandle,
    area: [c_int; 4],
    wait: Duration,
) -> DisplayBindResult {
    let raw = h.0;
    let (tx, rx) = mpsc::channel::<Result<(c_int, c_int), &'static str>>();
    let job = Box::new(move || {
        // SAFETY: runs on the Ecore main thread; the caller owns `h` until this replies or marks `display_pending`.
        let answer = catch_unwind(AssertUnwindSafe(|| unsafe { bind_ecore_display(raw as *mut c_void, area) }))
            .unwrap_or(Err("the bind panicked"));
        let _ = tx.send(answer);
    });
    if !hosted.on_host(job) {
        return DisplayBindResult::Failed("the host refused the main-thread job");
    }
    match rx.recv_timeout(wait) {
        Ok(Ok((rc, mode))) => DisplayBindResult::Bound { rc, mode },
        Ok(Err(why)) => DisplayBindResult::Failed(why),
        Err(_) => DisplayBindResult::TimedOut,
    }
}

/// Operations seam over `libesplusplayer.so` and host display binding (real device vs test fake).
pub trait EsPlusOps: Send + Sync {
    fn load_api(&self) -> Result<ApiReady, ApiLoadError>;
    fn create(&self) -> EsHandle;
    fn register_callbacks(&self, h: EsHandle, user: usize, first_frame: bool) -> Result<(), (&'static str, c_int)>;
    fn open(&self, h: EsHandle) -> c_int;
    fn bind_display(&self, h: EsHandle, area: [c_int; 4], wait: Duration) -> DisplayBindResult;
    fn set_video_stream_info(&self, h: EsHandle, info: &mut VideoStreamInfo) -> c_int;
    fn set_audio_stream_info(&self, h: EsHandle, info: &mut AudioStreamInfo) -> c_int;
    fn prepare_async(&self, h: EsHandle) -> c_int;
    fn submit_packet(&self, h: EsHandle, pkt: &mut EsPacket) -> c_int;
    fn submit_eos_packet(&self, h: EsHandle, stream_type: c_int) -> c_int;
    fn start(&self, h: EsHandle) -> c_int;
    fn pause(&self, h: EsHandle) -> c_int;
    fn resume(&self, h: EsHandle) -> c_int;
    fn seek(&self, h: EsHandle, ms: u64) -> c_int;
    fn get_playing_time(&self, h: EsHandle, ms: &mut u64) -> c_int;
    fn stop(&self, h: EsHandle) -> c_int;
    fn close(&self, h: EsHandle) -> c_int;
    fn destroy(&self, h: EsHandle) -> c_int;
    #[cfg(feature = "play-feed")]
    fn boot_ffmpeg(&self) -> bool {
        true
    }
    #[cfg(feature = "play-feed")]
    fn submit_hint_full(&self) -> bool {
        false
    }
    fn matroska_color_verified(&self) -> bool {
        false
    }
}

/// Real `libesplusplayer.so` implementation backed by `plx_base::dynlib!` and [`Hosted::on_host`].
pub struct RealEsPlusOps {
    hosted: &'static Hosted,
    matroska_color: AtomicBool,
}

impl RealEsPlusOps {
    pub const fn new(hosted: &'static Hosted) -> Self {
        Self { hosted, matroska_color: AtomicBool::new(false) }
    }

    #[cfg(feature = "play-feed")]
    pub(crate) fn boot_ffmpeg_shared() -> bool {
        static FFMPEG_BOOTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *FFMPEG_BOOTED.get_or_init(|| {
            plxnative_modules::host::boot_ffmpeg_at(&crate::layout::payload_dir())
        })
    }
}

impl EsPlusOps for RealEsPlusOps {
    fn load_api(&self) -> Result<ApiReady, ApiLoadError> {
        let ready = probe_api()?;
        self.matroska_color.store(ready.matroska_color, Ordering::Release);
        Ok(ready)
    }

    fn create(&self) -> EsHandle {
        // SAFETY: `load_api` bound `esplus` before any call to `create`.
        EsHandle(unsafe { esplusplayer_create() } as usize)
    }

    fn register_callbacks(&self, h: EsHandle, user: usize, first_frame: bool) -> Result<(), (&'static str, c_int)> {
        // SAFETY: `h` is a live handle and `user` is a `UserData::ptr_usize()` kept until `destroy == 0`.
        unsafe { register_callbacks(h, user as *mut c_void, first_frame) }
    }

    fn open(&self, h: EsHandle) -> c_int {
        // SAFETY: `h` is a live handle with callbacks registered.
        unsafe { esplusplayer_open(h.as_ptr()) }
    }

    fn bind_display(&self, h: EsHandle, area: [c_int; 4], wait: Duration) -> DisplayBindResult {
        bind_display_on_host(self.hosted, h, area, wait)
    }

    fn set_video_stream_info(&self, h: EsHandle, info: &mut VideoStreamInfo) -> c_int {
        // SAFETY: `h` is a live handle and `info` + `codec_data` stay valid across the call.
        unsafe { esplusplayer_set_video_stream_info(h.as_ptr(), info) }
    }

    fn set_audio_stream_info(&self, h: EsHandle, info: &mut AudioStreamInfo) -> c_int {
        // SAFETY: `h` is a live handle and `info` + `codec_data` stay valid across the call.
        unsafe { esplusplayer_set_audio_stream_info(h.as_ptr(), info) }
    }

    fn prepare_async(&self, h: EsHandle) -> c_int {
        // SAFETY: `h` is a live handle.
        unsafe { esplusplayer_prepare_async(h.as_ptr()) }
    }

    fn submit_packet(&self, h: EsHandle, pkt: &mut EsPacket) -> c_int {
        // SAFETY: `h` is a live handle and packet pointers stay valid across the call.
        unsafe { esplusplayer_submit_packet(h.as_ptr(), pkt) }
    }

    fn submit_eos_packet(&self, h: EsHandle, stream_type: c_int) -> c_int {
        // SAFETY: `h` is a live handle.
        unsafe { esplusplayer_submit_eos_packet(h.as_ptr(), stream_type) }
    }

    fn start(&self, h: EsHandle) -> c_int {
        // SAFETY: `h` is a live handle.
        unsafe { esplusplayer_start(h.as_ptr()) }
    }

    fn pause(&self, h: EsHandle) -> c_int {
        // SAFETY: `h` is a live handle.
        unsafe { esplusplayer_pause(h.as_ptr()) }
    }

    fn resume(&self, h: EsHandle) -> c_int {
        // SAFETY: `h` is a live handle.
        unsafe { esplusplayer_resume(h.as_ptr()) }
    }

    fn seek(&self, h: EsHandle, ms: u64) -> c_int {
        // SAFETY: `h` is a live handle.
        unsafe { esplusplayer_seek(h.as_ptr(), ms) }
    }

    fn get_playing_time(&self, h: EsHandle, ms: &mut u64) -> c_int {
        // SAFETY: `h` is a live handle and `ms` is a valid out pointer.
        unsafe { esplusplayer_get_playing_time(h.as_ptr(), ms) }
    }

    fn stop(&self, h: EsHandle) -> c_int {
        // SAFETY: `h` is a live handle.
        unsafe { esplusplayer_stop(h.as_ptr()) }
    }

    fn close(&self, h: EsHandle) -> c_int {
        // SAFETY: `h` is a live handle.
        unsafe { esplusplayer_close(h.as_ptr()) }
    }

    fn destroy(&self, h: EsHandle) -> c_int {
        // SAFETY: `h` is a live handle, torn down once.
        unsafe { esplusplayer_destroy(h.as_ptr()) }
    }

    #[cfg(feature = "play-feed")]
    fn boot_ffmpeg(&self) -> bool {
        Self::boot_ffmpeg_shared()
    }

    fn matroska_color_verified(&self) -> bool {
        self.matroska_color.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matroska_color_size_check_requires_present_and_matching_export() {
        assert_eq!(std::mem::size_of::<MatroskaColor>(), 136);

        let mut called = false;
        assert!(!verify_matroska_color_size(Err("missing symbol"), || {
            called = true;
            136
        }));
        assert!(!called, "missing export must not invoke size query");

        for bad in [132, 140, 0, -1] {
            assert!(
                !verify_matroska_color_size::<()>(Ok(()), || bad),
                "mismatched export size {bad} must fail verification"
            );
        }

        let expected = c_int::try_from(std::mem::size_of::<MatroskaColor>()).unwrap();
        assert!(verify_matroska_color_size::<()>(Ok(()), || expected));
    }
}

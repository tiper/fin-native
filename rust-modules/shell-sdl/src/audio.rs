//! Callback-driven SDL2 stereo 48 kHz PCM audio sink for detail theme music.
//!
//! Uses `SDL_OpenAudioDevice` with a pull callback rather than `SDL_QueueAudio` (absent on
//! older SDL 2.0.2 targets), opens the audio subsystem lazily on `play`, and closes both the
//! device and subsystem on stop/completion so playback never keeps a background audio handle alive.

use std::os::raw::{c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::sys::{self, SDL_AudioSpec, AUDIO_S16LSB, SDL_INIT_AUDIO};
use crate::SdlFlavor;

/// Output sample rate in Hz (matches `plx_media_codecs::mp3_pcm::decode_mp3_to_stereo_48k`).
pub const SAMPLE_RATE: usize = 48_000;
/// Stereo channel count.
pub const CHANNELS: usize = 2;
/// Stereo interleaved signed 16-bit PCM byte stride per frame.
pub const BYTES_PER_FRAME: usize = 4;
/// Fixed theme music playback gain in permille (50%).
pub const GAIN_PERMILLE: i32 = 500;
/// Linear fade-out duration in stereo frames (2000 ms at 48 kHz).
pub const FADE_OUT_FRAMES: usize = SAMPLE_RATE * 2;
/// Buffer size requested from `SDL_OpenAudioDevice` (~42.7 ms at 48 kHz).
const CALLBACK_SAMPLES: u16 = 2048;

/// Mix `pcm` (interleaved stereo 48 kHz S16LE) starting at `*cursor_frame` into `dst`, applying
/// [`GAIN_PERMILLE`], an automatic 2000 ms linear tail fade-out, and an optional leave fade
/// starting at `fade_start_frame`. Returns `true` when playback has finished.
pub fn mix_theme_frames(
    pcm: &[u8],
    cursor_frame: &mut usize,
    fade_start_frame: Option<usize>,
    dst: &mut [u8],
) -> bool {
    let total_frames = pcm.len() / BYTES_PER_FRAME;
    let out_frames = dst.len() / BYTES_PER_FRAME;
    if total_frames == 0 {
        dst.fill(0);
        return true;
    }

    let tail_fade_frames = FADE_OUT_FRAMES.min(total_frames / 2);
    let tail_start = total_frames - tail_fade_frames;
    let mut i = 0usize;
    while i < out_frames {
        let f = *cursor_frame;
        if f >= total_frames
            || fade_start_frame.is_some_and(|fs| f >= fs.saturating_add(FADE_OUT_FRAMES))
        {
            dst[i * BYTES_PER_FRAME..].fill(0);
            return true;
        }

        let tail_mul: i64 = if tail_fade_frames > 0 && f >= tail_start {
            ((total_frames - f) as i64 * 1000) / (tail_fade_frames as i64)
        } else {
            1000
        };
        let leave_mul: i64 = match fade_start_frame {
            Some(fs) if f >= fs => {
                let rem = fs.saturating_add(FADE_OUT_FRAMES).saturating_sub(f);
                (rem as i64 * 1000) / (FADE_OUT_FRAMES as i64)
            }
            _ => 1000,
        };
        let env = (i64::from(GAIN_PERMILLE) * tail_mul.min(leave_mul)) / 1000;

        let src_off = f * BYTES_PER_FRAME;
        let dst_off = i * BYTES_PER_FRAME;
        let l = i16::from_le_bytes([pcm[src_off], pcm[src_off + 1]]);
        let r = i16::from_le_bytes([pcm[src_off + 2], pcm[src_off + 3]]);
        let l_out = ((i64::from(l) * env) / 1000).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        let r_out = ((i64::from(r) * env) / 1000).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        dst[dst_off..dst_off + 2].copy_from_slice(&l_out.to_le_bytes());
        dst[dst_off + 2..dst_off + 4].copy_from_slice(&r_out.to_le_bytes());

        *cursor_frame = f + 1;
        i += 1;
    }

    if out_frames * BYTES_PER_FRAME < dst.len() {
        dst[out_frames * BYTES_PER_FRAME..].fill(0);
    }

    *cursor_frame >= total_frames
        || fade_start_frame.is_some_and(|fs| *cursor_frame >= fs.saturating_add(FADE_OUT_FRAMES))
}

struct SharedPlayback {
    pcm: Arc<[u8]>,
    cursor_frame: usize,
    fade_start_frame: Option<usize>,
    finished: bool,
}

impl SharedPlayback {
    fn new(pcm: Arc<[u8]>) -> Self {
        let finished = pcm.len() < BYTES_PER_FRAME;
        Self { pcm, cursor_frame: 0, fade_start_frame: None, finished }
    }

    fn mix(&mut self, dst: &mut [u8]) -> bool {
        if self.finished {
            dst.fill(0);
            return true;
        }
        let done = mix_theme_frames(&self.pcm, &mut self.cursor_frame, self.fade_start_frame, dst);
        if done {
            self.finished = true;
        }
        done
    }

    fn begin_fade_out(&mut self) {
        if self.fade_start_frame.is_none() {
            self.fade_start_frame = Some(self.cursor_frame);
        }
    }
}

unsafe extern "C" fn sdl_audio_callback(userdata: *mut c_void, stream: *mut u8, len: c_int) {
    if stream.is_null() || len <= 0 {
        return;
    }
    let dst = std::slice::from_raw_parts_mut(stream, len as usize);
    if userdata.is_null() {
        dst.fill(0);
        return;
    }
    let shared = &*(userdata as *const Mutex<SharedPlayback>);
    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    guard.mix(dst);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SubsystemTeardown {
    AudioQuit,
    QuitSubSystem,
    Preexisting,
}

struct OpenSdlDevice {
    dev: u32,
    raw_userdata: *const Mutex<SharedPlayback>,
    teardown: SubsystemTeardown,
}

impl OpenSdlDevice {
    fn open(flavor: SdlFlavor, shared: &Arc<Mutex<SharedPlayback>>) -> Option<Self> {
        let raw_userdata = Arc::into_raw(Arc::clone(shared));
        let desired = SDL_AudioSpec {
            freq: SAMPLE_RATE as c_int,
            format: AUDIO_S16LSB,
            channels: CHANNELS as u8,
            silence: 0,
            samples: CALLBACK_SAMPLES,
            padding: 0,
            size: 0,
            callback: Some(sdl_audio_callback),
            userdata: raw_userdata as *mut c_void,
        };
        let mut obtained = SDL_AudioSpec {
            freq: 0,
            format: 0,
            channels: 0,
            silence: 0,
            samples: 0,
            padding: 0,
            size: 0,
            callback: None,
            userdata: null_mut(),
        };

        let mut dev = 0u32;
        let mut teardown = SubsystemTeardown::Preexisting;
        let driver_already_up = !unsafe { sys::SDL_GetCurrentAudioDriver() }.is_null();

        if !driver_already_up && matches!(flavor, SdlFlavor::Lg) {
            if unsafe { sys::SDL_AudioInit(c"pulseaudio".as_ptr()) } == 0 {
                dev = unsafe { sys::SDL_OpenAudioDevice(null(), 0, &desired, &mut obtained, 0) };
                if dev != 0 {
                    teardown = SubsystemTeardown::AudioQuit;
                } else {
                    unsafe { sys::SDL_AudioQuit() };
                }
            }
        }

        if dev == 0 {
            let had_driver = !unsafe { sys::SDL_GetCurrentAudioDriver() }.is_null();
            let sub_ok = had_driver || unsafe { sys::SDL_InitSubSystem(SDL_INIT_AUDIO) } == 0;
            if sub_ok {
                dev = unsafe { sys::SDL_OpenAudioDevice(null(), 0, &desired, &mut obtained, 0) };
                if dev != 0 {
                    teardown = if had_driver {
                        SubsystemTeardown::Preexisting
                    } else {
                        SubsystemTeardown::QuitSubSystem
                    };
                } else if !had_driver {
                    unsafe { sys::SDL_QuitSubSystem(SDL_INIT_AUDIO) };
                }
            }
        }

        if dev == 0 {
            // Reclaim the extra ref handed to userdata so nothing leaks on failure.
            unsafe { drop(Arc::from_raw(raw_userdata)) };
            return None;
        }

        Some(OpenSdlDevice { dev, raw_userdata, teardown })
    }

    fn activate(&self) {
        unsafe { sys::SDL_PauseAudioDevice(self.dev, 0) };
    }

    fn close(self) {
        unsafe {
            sys::SDL_PauseAudioDevice(self.dev, 1);
            // Guarantee the audio thread has joined and cannot dereference `raw_userdata` again.
            sys::SDL_CloseAudioDevice(self.dev);
            drop(Arc::from_raw(self.raw_userdata));
            match self.teardown {
                SubsystemTeardown::AudioQuit => sys::SDL_AudioQuit(),
                SubsystemTeardown::QuitSubSystem => sys::SDL_QuitSubSystem(SDL_INIT_AUDIO),
                SubsystemTeardown::Preexisting => {}
            }
        }
        plx_base::eventlog::log("theme-music: audio device closed");
    }
}

enum AudioCmd {
    Play(Arc<Mutex<SharedPlayback>>),
    Stop,
}

fn run_audio_worker<D>(
    rx: Receiver<AudioCmd>,
    mut open_fn: impl FnMut(&Arc<Mutex<SharedPlayback>>) -> Option<D>,
    mut activate_fn: impl FnMut(&D),
    mut close_fn: impl FnMut(D),
    mut on_open_fail: impl FnMut(),
) {
    let mut active: Option<D> = None;
    while let Ok(mut cmd) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            cmd = newer;
        }
        if let Some(prev) = active.take() {
            close_fn(prev);
        }
        if let AudioCmd::Play(shared) = cmd {
            // Bind outside `if` under Edition 2021 so the MutexGuard drops before SDL calls.
            let already_cancelled = shared.lock().unwrap_or_else(|e| e.into_inner()).finished;
            if already_cancelled {
                continue;
            }
            if let Some(dev) = open_fn(&shared) {
                let cancelled = shared.lock().unwrap_or_else(|e| e.into_inner()).finished;
                if cancelled {
                    close_fn(dev);
                } else {
                    activate_fn(&dev);
                    active = Some(dev);
                }
            } else {
                on_open_fail();
                shared.lock().unwrap_or_else(|e| e.into_inner()).finished = true;
            }
        }
    }
    if let Some(prev) = active.take() {
        close_fn(prev);
    }
}

struct SdlWorker {
    tx: Option<Sender<AudioCmd>>,
    handle: Option<JoinHandle<()>>,
}

impl SdlWorker {
    fn spawn(flavor: SdlFlavor) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let handle = plx_base::task::spawn("theme-audio", move || {
            run_audio_worker(
                rx,
                |shared| OpenSdlDevice::open(flavor, shared),
                |dev| {
                    plx_base::eventlog::log("theme-music: audio device opened");
                    dev.activate();
                },
                OpenSdlDevice::close,
                || plx_base::eventlog::log("theme-music: audio open failed"),
            );
        })?;
        Some(Self { tx: Some(tx), handle: Some(handle) })
    }

    fn send(&self, cmd: AudioCmd) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(cmd);
        }
    }

    fn shutdown(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SdlWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum Backend {
    Sdl {
        flavor: SdlFlavor,
        worker: Option<SdlWorker>,
        current: Option<Arc<Mutex<SharedPlayback>>>,
    },
    Stub {
        open: Option<SharedPlayback>,
    },
}

/// Lazy, callback-driven theme music sink.
pub struct ThemeAudioSink {
    backend: Backend,
}

impl ThemeAudioSink {
    /// Production SDL2 sink for real targets and desktop simulator.
    pub fn sdl(flavor: SdlFlavor) -> Self {
        Self { backend: Backend::Sdl { flavor, worker: None, current: None } }
    }

    /// Headless in-memory sink with zero SDL calls (for tests, Tizen, and replay runs).
    pub fn stub() -> Self {
        Self { backend: Backend::Stub { open: None } }
    }

    /// Start playing `pcm` (stereo 48 kHz S16LE). Closes any previous playback asynchronously.
    pub fn play(&mut self, pcm: Arc<[u8]>) -> bool {
        self.stop_immediate();
        if pcm.len() < BYTES_PER_FRAME {
            return false;
        }
        match &mut self.backend {
            Backend::Sdl { flavor, worker, current } => {
                if worker.is_none() {
                    *worker = SdlWorker::spawn(*flavor);
                }
                let Some(ref w) = *worker else {
                    return false;
                };
                let shared = Arc::new(Mutex::new(SharedPlayback::new(pcm)));
                w.send(AudioCmd::Play(Arc::clone(&shared)));
                *current = Some(shared);
                true
            }
            Backend::Stub { open } => {
                *open = Some(SharedPlayback::new(pcm));
                true
            }
        }
    }

    /// Start a linear 2000 ms fade-out from the current playback cursor.
    pub fn begin_fade_out(&mut self) {
        match &mut self.backend {
            Backend::Sdl { current: Some(shared), .. } => {
                if let Ok(mut g) = shared.lock() {
                    g.begin_fade_out();
                }
            }
            Backend::Sdl { current: None, .. } => {}
            Backend::Stub { open: Some(st) } => st.begin_fade_out(),
            Backend::Stub { open: None } => {}
        }
    }

    /// Cut playback immediately (silences callback at once and closes audio device off-thread).
    pub fn stop_immediate(&mut self) {
        match &mut self.backend {
            Backend::Sdl { worker, current, .. } => {
                if let Some(shared) = current.take() {
                    shared.lock().unwrap_or_else(|e| e.into_inner()).finished = true;
                    if let Some(ref w) = *worker {
                        w.send(AudioCmd::Stop);
                    }
                }
            }
            Backend::Stub { open } => {
                *open = None;
            }
        }
    }

    /// Poll once per frame; returns `true` and queues off-thread device close when playback finishes.
    pub fn poll_finished(&mut self) -> bool {
        match &mut self.backend {
            Backend::Sdl { worker, current, .. } => {
                let done = current
                    .as_ref()
                    .is_some_and(|shared| shared.lock().unwrap_or_else(|e| e.into_inner()).finished);
                if done {
                    *current = None;
                    if let Some(ref w) = *worker {
                        w.send(AudioCmd::Stop);
                    }
                    true
                } else {
                    false
                }
            }
            Backend::Stub { open } => {
                let done = open.as_ref().is_some_and(|st| st.finished);
                if done {
                    *open = None;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Stop playback immediately and join the audio worker so no SDL audio calls race `SDL_Quit`.
    pub fn shutdown(&mut self) {
        self.stop_immediate();
        if let Backend::Sdl { worker, .. } = &mut self.backend {
            if let Some(mut w) = worker.take() {
                w.shutdown();
            }
        }
    }

    /// Whether an active track or fade is currently open.
    pub fn is_active(&self) -> bool {
        match &self.backend {
            Backend::Sdl { current, .. } => current.is_some(),
            Backend::Stub { open } => open.is_some(),
        }
    }

    /// Advance the in-memory stub sink by `frames` stereo frames (for unit tests).
    pub fn step_stub_for_test(&mut self, frames: usize) -> Vec<u8> {
        let mut out = vec![0u8; frames * BYTES_PER_FRAME];
        if let Backend::Stub { open: Some(st) } = &mut self.backend {
            st.mix(&mut out);
        }
        out
    }
}

impl Drop for ThemeAudioSink {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constant_pcm(frames: usize, sample: i16) -> Arc<[u8]> {
        let mut buf = Vec::with_capacity(frames * BYTES_PER_FRAME);
        let bytes = sample.to_le_bytes();
        for _ in 0..frames {
            buf.extend_from_slice(&bytes);
            buf.extend_from_slice(&bytes);
        }
        Arc::from(buf)
    }

    fn read_left(buf: &[u8], frame: usize) -> i16 {
        let o = frame * BYTES_PER_FRAME;
        i16::from_le_bytes([buf[o], buf[o + 1]])
    }

    #[test]
    fn mix_applies_50_percent_gain_and_linear_2000ms_tail_fade() {
        // 10 seconds at 48 kHz = 480_000 frames. Last 96_000 frames fade linearly.
        let total = SAMPLE_RATE * 10;
        let pcm = constant_pcm(total, 20_000);
        let mut cursor = 0usize;

        let mut head = vec![0u8; 400];
        assert!(!mix_theme_frames(&pcm, &mut cursor, None, &mut head));
        assert_eq!(cursor, 100);
        assert_eq!(read_left(&head, 0), 10_000);

        cursor = total - FADE_OUT_FRAMES;
        let mut mid = vec![0u8; (FADE_OUT_FRAMES / 2) * BYTES_PER_FRAME];
        assert!(!mix_theme_frames(&pcm, &mut cursor, None, &mut mid));
        // Frame at start of fade = 10_000; halfway through = ~5_000.
        assert_eq!(read_left(&mid, 0), 10_000);
        assert!((read_left(&mid, (FADE_OUT_FRAMES / 2) - 1) - 5_000).abs() <= 2);

        let mut tail = vec![0u8; FADE_OUT_FRAMES * BYTES_PER_FRAME];
        assert!(mix_theme_frames(&pcm, &mut cursor, None, &mut tail));
        assert_eq!(cursor, total);
        assert_eq!(read_left(&tail, (FADE_OUT_FRAMES / 2) - 1), 0);
        assert_eq!(read_left(&tail, FADE_OUT_FRAMES - 1), 0);
    }

    #[test]
    fn mix_leave_fade_finishes_2000ms_after_fade_start_and_zero_fills() {
        let pcm = constant_pcm(SAMPLE_RATE * 12, 16_000);
        let mut cursor = SAMPLE_RATE; // 1s in
        let fade_start = Some(cursor);

        let mut first_sec = vec![0u8; SAMPLE_RATE * BYTES_PER_FRAME];
        assert!(!mix_theme_frames(&pcm, &mut cursor, fade_start, &mut first_sec));
        assert_eq!(read_left(&first_sec, 0), 8_000);
        assert!((read_left(&first_sec, SAMPLE_RATE - 1) - 4_000).abs() <= 2);

        let mut rest = vec![0x77u8; (SAMPLE_RATE + 500) * BYTES_PER_FRAME];
        assert!(mix_theme_frames(&pcm, &mut cursor, fade_start, &mut rest));
        assert_eq!(cursor, SAMPLE_RATE * 3);
        assert!(read_left(&rest, SAMPLE_RATE - 1) <= 10);
        assert_eq!(read_left(&rest, SAMPLE_RATE + 100), 0);
    }

    #[test]
    fn stub_sink_plays_fades_and_polled_finish_deactivates_it() {
        let mut sink = ThemeAudioSink::stub();
        assert!(!sink.is_active());
        assert!(!sink.play(Arc::from(&[][..])));
        assert!(sink.play(constant_pcm(SAMPLE_RATE * 5, 10_000)));
        assert!(sink.is_active());

        let first = sink.step_stub_for_test(10);
        assert_eq!(read_left(&first, 0), 5_000);
        assert!(!sink.poll_finished());

        sink.begin_fade_out();
        let _ = sink.step_stub_for_test(FADE_OUT_FRAMES + 1);
        assert!(sink.poll_finished());
        assert!(!sink.is_active());
    }

    #[test]
    fn worker_coalesces_bursts_cancels_slow_open_and_marks_open_failure_finished() {
        let cancelled = Arc::new(Mutex::new(SharedPlayback::new(constant_pcm(SAMPLE_RATE, 100))));
        let winner = Arc::new(Mutex::new(SharedPlayback::new(constant_pcm(SAMPLE_RATE, 200))));
        let slow_cancel = Arc::new(Mutex::new(SharedPlayback::new(constant_pcm(SAMPLE_RATE, 400))));
        let failing = Arc::new(Mutex::new(SharedPlayback::new(constant_pcm(SAMPLE_RATE, 300))));

        let (tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        // Phase 1: pre-filled burst `[Play(cancelled), Stop, Play(winner)]` coalesces to `winner`.
        tx.send(AudioCmd::Play(Arc::clone(&cancelled))).unwrap();
        tx.send(AudioCmd::Stop).unwrap();
        tx.send(AudioCmd::Play(Arc::clone(&winner))).unwrap();
        cancelled.lock().unwrap().finished = true;

        let winner_c = Arc::clone(&winner);
        let slow_c = Arc::clone(&slow_cancel);
        let failing_c = Arc::clone(&failing);
        let join = std::thread::spawn(move || {
            let events = std::cell::RefCell::new(Vec::new());
            let mut next_id = 0usize;
            run_audio_worker(
                rx,
                |s| {
                    next_id += 1;
                    if Arc::ptr_eq(s, &failing_c) {
                        events.borrow_mut().push("open:fail");
                        let _ = done_tx.send(3);
                        return None;
                    }
                    if Arc::ptr_eq(s, &slow_c) {
                        s.lock().unwrap().finished = true;
                        events.borrow_mut().push("open:slow");
                    } else {
                        assert!(Arc::ptr_eq(s, &winner_c));
                        events.borrow_mut().push("open:winner");
                    }
                    Some(next_id)
                },
                |_dev| {
                    events.borrow_mut().push("activate");
                    let _ = done_tx.send(1);
                },
                |dev| {
                    events.borrow_mut().push("close");
                    if dev == 2 {
                        let _ = done_tx.send(2);
                    }
                },
                || events.borrow_mut().push("on_fail"),
            );
            events.into_inner()
        });

        assert_eq!(done_rx.recv().unwrap(), 1);
        tx.send(AudioCmd::Play(Arc::clone(&slow_cancel))).unwrap();
        assert_eq!(done_rx.recv().unwrap(), 2);
        tx.send(AudioCmd::Play(Arc::clone(&failing))).unwrap();
        assert_eq!(done_rx.recv().unwrap(), 3);
        drop(tx);

        let events = join.join().unwrap();
        assert_eq!(
            events,
            vec!["open:winner", "activate", "close", "open:slow", "close", "open:fail", "on_fail"]
        );
        assert!(failing.lock().unwrap().finished);
    }
}

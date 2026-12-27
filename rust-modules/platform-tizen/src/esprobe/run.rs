//! The probe's runner: the one worker thread that performs the machine's commands against `libesplusplayer.so`, moves
//! the player's callbacks into the machine, and writes the lines.
//!
//! **Threads.** Every player call is made on this worker, in order, except the display bind, which runs on the host's
//! main thread (the Ecore main loop owns the window; the URI player's bind is made there too) while the worker waits
//! for it. The player's callbacks arrive on threads of its own (the runner counts which: the log says so): each one only
//! pushes a [`Callback`] into the scenario's [`Mailbox`] and wakes the worker.
//!
//! **The callbacks' memory.** The mailbox is the callbacks' `user_data`, handed to the library as a counted reference
//! ([`UserData`]) that is given back only once `esplusplayer_destroy` has returned 0. A player that is not destroyed (its
//! display bind never answered, its destroy was refused, or the worker unwound with it open) keeps its mailbox for the
//! rest of the process, so a callback that comes late always finds the memory it was given; the cost is one small
//! mailbox per such player. A player whose bind is still pending is not stopped or closed either: the host's job may be
//! calling into it on the main thread.
//!
//! **Ending early.** Between calls the worker checks the probe's deadline ([`PROBE_DEADLINE`]) and whether the app went
//! to the background or is stopping ([`Hosted::backgrounded`]); either cancels the probe ([`Probe::cancel`]), which tears
//! the current player down through the ordinary teardown and starts nothing more, so no tone plays behind Home and no
//! decoder stays held. A native call that never returns is not interrupted; [`super::command`] then reports the run done.

use super::api::{self, AudioStreamInfo, EsPacket, VideoStreamInfo};
use super::clip::Clip;
use super::machine::{Callback, Cmd, Outcome, Probe, Stream};
use crate::espp::{
    self, ApiLoadError, DisplayBindResult, EsCallback, EsHandle, EsPlusOps, EsStream, Mailbox, RealEsPlusOps, UserData,
};
use crate::hosted::Hosted;
use plx_base::eventlog::log;
use std::ffi::c_char;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

/// The whole probe's budget, checked between calls: past it the current player is torn down and the rest is not run. It
/// cannot interrupt a call that never returns; [`super::command`] reports such a run done a grace period later.
pub(super) const PROBE_DEADLINE: Duration = Duration::from_secs(180);
/// How long the worker waits for the host's main thread to bind the display.
const DISPLAY_WAIT: Duration = espp::DISPLAY_WAIT;
/// The worker's longest sleep between commands.
const IDLE_WAIT: Duration = Duration::from_millis(10);

fn stream_of(s: EsStream) -> Stream {
    match s {
        EsStream::Video => Stream::Video,
        EsStream::Audio => Stream::Audio,
    }
}

fn callback_of(cb: EsCallback) -> Callback {
    match cb {
        EsCallback::Error(code) => Callback::Error(code),
        EsCallback::Buffer(s, status) => Callback::Buffer(stream_of(s), status),
        EsCallback::ResourceConflicted => Callback::ResourceConflicted,
        EsCallback::Eos => Callback::Eos,
        EsCallback::ReadyToPrepare(s) => Callback::ReadyToPrepare(stream_of(s)),
        EsCallback::PrepareDone(ok) => Callback::PrepareDone(ok),
        EsCallback::FirstFrame => Callback::FirstFrame,
        EsCallback::SeekDone => Callback::SeekDone,
        EsCallback::ReadyToSeek(s, offset) => Callback::ReadyToSeek(stream_of(s), offset),
    }
}

struct Player {
    handle: EsHandle,
    mailbox: Arc<Mailbox>,
    /// The library's reference to `mailbox`: given back only after a destroy that returned 0.
    user: UserData,
    /// The display bind was asked of the host and never answered: the host may still touch the handle, so it is never
    /// stopped, closed or destroyed.
    display_pending: bool,
}

struct Runner<'a> {
    ops: &'a dyn EsPlusOps,
    player: Option<Player>,
    worker: ThreadId,
    /// The optional first-decoded-picture export is bound.
    first_frame: bool,
}

impl<'a> Runner<'a> {
    fn open(&mut self) -> Outcome {
        let handle = self.ops.create();
        if handle.is_null() {
            return Outcome::Open(Err(("create", 0)));
        }
        let mailbox = Arc::new(Mailbox::new(self.worker));
        let data = UserData::new(mailbox.clone());
        let user = data.ptr_usize();
        self.player = Some(Player { handle, mailbox, user: data, display_pending: false });
        if let Err((step, rc)) = self.ops.register_callbacks(handle, user, self.first_frame) {
            return Outcome::Open(Err((step, rc)));
        }
        let rc = self.ops.open(handle);
        if rc != 0 {
            return Outcome::Open(Err(("open", rc)));
        }
        Outcome::Open(Ok(()))
    }

    fn display(&mut self) -> Outcome {
        let Some(player) = self.player.as_mut() else { return Outcome::NoDisplay("no player") };
        match self.ops.bind_display(player.handle, espp::DEFAULT_DISPLAY_AREA, DISPLAY_WAIT) {
            DisplayBindResult::Bound { rc, mode } => {
                log(&format!("esprobe: set_ecore_display -> {rc}, set_display_mode(letter box) -> {mode}"));
                Outcome::Rc(rc)
            }
            DisplayBindResult::Failed(why) => Outcome::NoDisplay(why),
            DisplayBindResult::TimedOut => {
                player.display_pending = true;
                Outcome::NoDisplay("no answer from the host's main thread")
            }
        }
    }

    fn handle(&self) -> EsHandle {
        self.player.as_ref().map_or(EsHandle::NULL, |p| p.handle)
    }

    fn stream_info(&self, probe: &Probe, s: Stream) -> Outcome {
        let Some(clip) = probe.clip(s) else { return Outcome::Rc(-22) };
        let (cd, cd_len) = codec_data(clip);
        let h = self.handle();
        let rc = match s {
            Stream::Video => {
                let mut info = VideoStreamInfo {
                    codec_data: cd,
                    codec_data_length: cd_len,
                    mime_type: api::mime(clip.codec),
                    width: clip.a,
                    height: clip.b,
                    max_width: clip.a,
                    max_height: clip.b,
                    framerate_num: clip.c,
                    framerate_den: clip.d.max(1),
                };
                self.ops.set_video_stream_info(h, &mut info)
            }
            Stream::Audio => {
                let mut info = AudioStreamInfo {
                    codec_data: cd,
                    codec_data_length: cd_len,
                    mime_type: api::mime(clip.codec),
                    bitrate: clip.c,
                    channels: clip.a,
                    sample_rate: clip.b,
                };
                self.ops.set_audio_stream_info(h, &mut info)
            }
        };
        Outcome::Rc(rc)
    }

    fn submit(&self, probe: &Probe, s: Stream, index: usize) -> Outcome {
        let Some((packet, clip)) = probe.packet(s, index) else { return Outcome::Rc(api::SUBMIT_INVALID_PACKET) };
        let mut colour = api::hdr10_colour();
        let with_colour = clip.hdr10 && index == 0 && self.ops.matroska_color_verified();
        let mut es = EsPacket {
            stream_type: if s == Stream::Video { api::STREAM_VIDEO } else { api::STREAM_AUDIO },
            buffer: packet.data.as_ptr() as *mut c_char,
            buffer_size: packet.data.len() as u32,
            pts: packet.pts_ms,
            duration: packet.duration_ms,
            matroska_color_info: if with_colour { (&mut colour as *mut espp::MatroskaColor).cast() } else { std::ptr::null_mut() },
            hdr10p_metadata_size: 0,
            hdr10p_metadata: std::ptr::null_mut(),
        };
        Outcome::Rc(self.ops.submit_packet(self.handle(), &mut es))
    }

    fn time(&self) -> Outcome {
        let mut ms: u64 = 0;
        let rc = self.ops.get_playing_time(self.handle(), &mut ms);
        Outcome::Time(if rc == 0 { Ok(ms) } else { Err(rc) })
    }

    fn teardown(&mut self) -> (Outcome, Option<Arc<Mailbox>>) {
        let Some(player) = self.player.take() else { return (Outcome::Teardown(0, 0, 0), None) };
        if player.display_pending {
            // The host's job may be inside `set_ecore_display` on this handle right now: no call is made on it, and its
            // mailbox is kept (`player.user` is dropped without being released).
            log("esprobe: the display bind never answered: the player is not stopped, closed or destroyed, and its callbacks' mailbox is kept");
            return (Outcome::Teardown(-1, -1, -1), Some(player.mailbox));
        }
        let h = player.handle;
        let (stop, close, destroy) = (self.ops.stop(h), self.ops.close(h), self.ops.destroy(h));
        if destroy == 0 {
            // SAFETY: the player is destroyed, so no callback of it can come later.
            unsafe { player.user.release() };
        } else {
            log("esprobe: destroy refused: the callbacks' mailbox is kept");
        }
        (Outcome::Teardown(stop, close, destroy), Some(player.mailbox))
    }

    fn perform(&mut self, probe: &Probe, cmd: Cmd) -> (Outcome, Option<Arc<Mailbox>>) {
        let h = self.handle();
        let outcome = match cmd {
            Cmd::Open => self.open(),
            Cmd::Display => self.display(),
            Cmd::StreamInfo(s) => self.stream_info(probe, s),
            Cmd::Prepare => Outcome::Rc(self.ops.prepare_async(h)),
            Cmd::Submit(s, i) => self.submit(probe, s, i),
            Cmd::Eos(s) => {
                let t = if s == Stream::Video { api::STREAM_VIDEO } else { api::STREAM_AUDIO };
                Outcome::Rc(self.ops.submit_eos_packet(h, t))
            }
            Cmd::Start => Outcome::Rc(self.ops.start(h)),
            Cmd::Pause => Outcome::Rc(self.ops.pause(h)),
            Cmd::Resume => Outcome::Rc(self.ops.resume(h)),
            Cmd::Seek(ms) => Outcome::Rc(self.ops.seek(h, ms)),
            Cmd::Time => self.time(),
            Cmd::Teardown => return self.teardown(),
        };
        (outcome, None)
    }
}

fn codec_data(clip: &Clip) -> (*mut c_char, u32) {
    if clip.codec_data.is_empty() {
        (std::ptr::null_mut(), 0)
    } else {
        (clip.codec_data.as_ptr() as *mut c_char, clip.codec_data.len() as u32)
    }
}

/// The public fallback's presence, as a note (no PASS or FAIL: nothing of it is called): whether the native media
/// player library opens and exports its elementary-stream push family (`player_set_media_stream_info`,
/// `player_push_media_stream`, `player_foreach_media_stream_supported_format`; Tizen 3.0+ public API, present in the
/// TV 10.0 emulator's `libcapi-media-player.so.0.4.0`). If the set refuses `libesplusplayer.so`, this line says whether
/// the second route is there to try, without a second round with the tester.
fn fallback_presence() -> String {
    const LIB: &str = "libcapi-media-player.so.0";
    const SYMBOLS: [&str; 3] = ["player_set_media_stream_info", "player_push_media_stream", "player_foreach_media_stream_supported_format"];
    let Some((handle, _)) = plx_base::dynlib::Handle::open(&[LIB]) else {
        return format!("fallback {LIB} did not open");
    };
    let missing: Vec<&str> = SYMBOLS.iter().copied().filter(|s| handle.sym(s).is_none()).collect();
    if missing.is_empty() {
        format!("fallback {LIB}: the media-stream push family is present ({})", SYMBOLS.join(", "))
    } else {
        format!("fallback {LIB}: lacks {}", missing.join(", "))
    }
}

fn flush_lines(probe: &mut Probe) {
    for line in probe.take_lines() {
        log(&line);
    }
}

/// The API and layout checks, then every scenario. Returns the tally; `progress` is told the tally so far after every
/// step, on this thread.
pub fn run(
    hosted: &'static Hosted,
    scenarios: Vec<super::machine::Scenario>,
    preface: Vec<(bool, String, String)>,
    progress: &dyn Fn(u32, u32),
) -> (u32, u32) {
    let mut probe = Probe::new(Vec::new());
    for (pass, step, detail) in preface {
        probe.record(pass, &step, &detail);
    }
    probe.note(fallback_presence());
    let ops = RealEsPlusOps::new(hosted);
    let ready = match ops.load_api() {
        Ok(ready) => ready,
        Err(ApiLoadError::Api(detail)) => {
            probe.record(false, "api", &detail);
            flush_lines(&mut probe);
            return (probe.pass, probe.fail);
        }
        Err(ApiLoadError::Layout { api_detail, detail }) => {
            probe.record(true, "api", &api_detail);
            probe.record(false, "layout", &detail);
            flush_lines(&mut probe);
            return (probe.pass, probe.fail);
        }
    };
    probe.record(true, "api", &ready.api_detail);
    probe.record(true, "layout", &ready.layout_detail);

    let first_frame = ready.first_frame;
    if !first_frame {
        probe.note("the first-decoded-picture export is missing: no first-frame step".to_owned());
    }
    if !ready.matroska_color {
        probe.note("matroska_color_info size export missing or mismatched: HDR10 packets omit colour metadata".to_owned());
    }
    let mut probe = probe.with_scenarios(scenarios);
    probe.watch_first_frame(first_frame);
    let mut runner = Runner { ops: &ops, player: None, worker: std::thread::current().id(), first_frame };
    let started = Instant::now();
    let now = || started.elapsed().as_millis() as u64;
    let mut current: Option<Arc<Mailbox>> = None;
    loop {
        flush_lines(&mut probe);
        progress(probe.pass, probe.fail);
        if probe.finished() {
            break;
        }
        // Both end the probe through the machine (`cancel` is once only), so the open player gets its ordinary teardown.
        if started.elapsed() > PROBE_DEADLINE {
            probe.cancel(&format!("the probe ran past {} s; the current player is torn down and the rest is not run", PROBE_DEADLINE.as_secs()));
        } else if hosted.backgrounded() {
            probe.cancel("the app went to the background or is stopping; the current player is torn down and the rest is not run");
        }
        let mailbox = runner.player.as_ref().map(|p| Arc::clone(&p.mailbox)).or_else(|| current.clone());
        if let Some(m) = &mailbox {
            for cb in m.drain(Duration::ZERO) {
                probe.callback(callback_of(cb), now());
            }
        }
        match probe.next(now()) {
            Some(cmd) => {
                let t0 = Instant::now();
                let (outcome, ended) = runner.perform(&probe, cmd);
                let took = t0.elapsed().as_millis() as u64;
                if let Some(m) = ended {
                    let (here, there) = (m.on_worker.load(Ordering::Relaxed), m.elsewhere.load(Ordering::Relaxed));
                    probe.note(format!("{} callbacks: {there} on the player's own threads, {here} on the calling thread", probe.scenario_name()));
                    current = None;
                } else if runner.player.is_some() {
                    current = runner.player.as_ref().map(|p| Arc::clone(&p.mailbox));
                }
                probe.done(cmd, outcome, now(), took);
            }
            None => {
                if let Some(m) = &mailbox {
                    for cb in m.drain(IDLE_WAIT) {
                        probe.callback(callback_of(cb), now());
                    }
                } else {
                    std::thread::sleep(IDLE_WAIT);
                }
            }
        }
    }
    flush_lines(&mut probe);
    progress(probe.pass, probe.fail);
    drop(runner);
    (probe.pass, probe.fail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    /// **A player's mailbox outlives every end but a destroy.** The library holds the mailbox as `user_data`; a worker
    /// that unwinds with the player open, or a player left undestroyed, must leave that memory alive for a late
    /// callback, and only a destroyed player's reference is given back.
    #[test]
    fn a_players_mailbox_outlives_every_end_but_a_destroy() {
        let mailbox = Arc::new(Mailbox::new(std::thread::current().id()));
        let unwound = UserData::new(mailbox.clone());
        let user = unwound.ptr_usize() as *mut std::ffi::c_void;
        assert_eq!(Arc::strong_count(&mailbox), 2);
        let _ = catch_unwind(AssertUnwindSafe(move || {
            let _held = unwound;
            panic!("the worker unwinds with a player open");
        }));
        assert_eq!(Arc::strong_count(&mailbox), 2, "the unwind kept the library's reference");
        // SAFETY: `unwound` deliberately leaked `user` without calling `release()`.
        unsafe { espp::post_callback(user, EsCallback::Eos) };
        assert!(matches!(mailbox.drain(Duration::ZERO)[..], [EsCallback::Eos]), "a late callback still lands");

        let destroyed = UserData::new(mailbox.clone());
        assert_eq!(Arc::strong_count(&mailbox), 3);
        // SAFETY: no player was ever given this reference.
        unsafe { destroyed.release() };
        assert_eq!(Arc::strong_count(&mailbox), 2, "a destroyed player's reference is given back");
    }
}

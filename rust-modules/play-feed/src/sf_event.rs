//! The pipeline's event callback, `sf_on_event`: the one entry LG's library thread (and the
//! simulator's clock sink, [`crate::ffi_host`]) calls with `(epoch, type, num, text)`.
//!
//! It runs on the LIBRARY thread, is `#[no_mangle]` because `src/starfish.c` calls it by name, has no
//! user-data pointer (the firmware hands back only the epoch the `Load` carried), and touches ONLY
//! [`FEED_SHARED`]. Everything it publishes is read back by the main thread through that mailbox.
//! The one thing it needs from the player's common state, which this crate may not name, arrives as
//! an [`SfEventHooks`] value the composition installs once ([`install`]): a callback with no
//! user-data pointer cannot be handed a reference, so a process-lifetime value is the only way in.

use crate::shared::{self, FEED_SHARED};
use plx_base::eventlog::log;
use plx_playback_contract::packet_sink::{OpenFacts, SinkEpoch, SinkErrorClass, SinkEvent, Timestamp};
use plx_playback_contract::RATE_NORMAL;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_uint};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Once, OnceLock};

/// What [`sf_on_event`] reads or writes in the player's common state, which this crate may not name.
pub struct SfEventHooks {
    /// A picture arrived: if a viewer's audio pick had a rebuild in flight, it has put its picture
    /// up and the switch is over (the common player's `AudioSwitch::Reloading` -> `None`).
    pub audio_rebuild_presented: fn(),
}

static HOOKS: OnceLock<&'static SfEventHooks> = OnceLock::new();
static HOOK_ABSENT: Once = Once::new();

/// Install the composition's hooks, once, before the first `Load`. A second call is refused and
/// changes nothing. Without one the callback runs, says so once in the event log, and leaves the
/// common player's audio-switch state alone.
pub fn install(hooks: &'static SfEventHooks) -> Result<(), &'static SfEventHooks> {
    HOOKS.set(hooks)
}

/// `type=18`'s `num` when the pipeline releases the video decoder from an established session
/// (`"VDEC resource is released by policy action"`). See `Shared::decoder_revocations`.
const DECODER_REVOKED_BY_POLICY: i64 = 600;

/// `type=18`'s `num` for `"Audio Codec Not Supported"`: libpf's `handleBusWarningMessage` raises it
/// when a gst stream warning (`GST_STREAM_ERROR_CODEC_NOT_FOUND`) names audio. Every native Vorbis
/// Load on a C1 ended in it (2026-10-21).
const AUDIO_CODEC_NOT_SUPPORTED: i64 = 200;

/// `PF_EVENT_TYPE_STR_STATE_UPDATE__ENDOFSTREAM` (0x1c): the last numbered type before the
/// renumbering between webOS 4 and 5+, so the same on both. See `Shared::pipeline_eos`.
const PIPELINE_END_OF_STREAM: c_int = 28;

fn find(h: &[u8], n: &[u8]) -> bool {
    !n.is_empty() && h.windows(n.len()).any(|w| w == n)
}
/// bytes between `prefix` and the next `term`, or None if `prefix` absent.
fn between(h: &[u8], prefix: &[u8], term: u8) -> Option<Vec<u8>> {
    let start = h.windows(prefix.len()).position(|w| w == prefix)? + prefix.len();
    let rest = &h[start..];
    let end = rest.iter().position(|&b| b == term).unwrap_or(rest.len());
    Some(rest[..end].to_vec())
}

/// Parse one JSON number into thousandths without allocating a JSON tree on the pipeline callback
/// thread. SourceInfo is firmware-owned and may contain integer (`24`) or fractional (`23.976`)
/// frame rates; malformed, zero and non-finite values remain "not reported".
fn source_fps_milli(h: &[u8]) -> Option<i64> {
    let prefix = b"\"frameRate\":";
    let start = h.windows(prefix.len()).position(|w| w == prefix)? + prefix.len();
    let rest = &h[start..];
    let first = rest.iter().position(|b| !b.is_ascii_whitespace())?;
    let number = &rest[first..];
    let end = number
        .iter()
        .position(|b| !b.is_ascii_digit() && !matches!(*b, b'.' | b'-' | b'+'))
        .unwrap_or(number.len());
    let value = std::str::from_utf8(&number[..end])
        .ok()?
        .parse::<f64>()
        .ok()?;
    let milli = value * 1_000.0;
    (value.is_finite() && value > 0.0 && milli <= i64::MAX as f64).then(|| milli.round() as i64)
}

/// The picture's display aspect as a reduced `(numerator, denominator)`: the sourceInfo video object's
/// raster times its pixel aspect ratio. Parses only the `video` object, never a similarly named nested
/// field. Observed on the TV as `video:{width,height,pixelAspectRatio:{width,height}}`. This runs only on
/// metadata callbacks, not on the frame/position callback path.
pub fn source_aspect(bytes: &[u8]) -> Option<(u32, u32)> {
    let root: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let video = root.get("video")?;
    let positive = |v: &serde_json::Value| v.as_u64().filter(|&n| n > 0 && n <= 65_536);
    let w = positive(video.get("width")?)?;
    let h = positive(video.get("height")?)?;
    let (pw, ph) = match video.get("pixelAspectRatio") {
        Some(par) => (positive(par.get("width")?)?, positive(par.get("height")?)?),
        None => (1, 1),
    };
    let (num, den) = (w * pw, h * ph);
    let (mut a, mut b) = (num, den);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    Some((u32::try_from(num / a).ok()?, u32::try_from(den / a).ok()?))
}

/// What the pipeline said it set up for a speed session's audio, from its audio-info callback
/// (`audio/x-raw … <kHz> <channels> …`). 48 kHz stereo is what the payload declared; anything
/// else means the declaration was not understood — measured: `"sampleRate":48000` came back as
/// 44.099998 and the audio drifted and resynced every few seconds.
fn speed_audio_report_verdict(applied_rate_permille: i32, b: &[u8]) -> Option<bool> {
    if applied_rate_permille == RATE_NORMAL || !b.starts_with(b"audio/") {
        return None;
    }
    let text = String::from_utf8_lossy(b);
    let mut f = text.split_whitespace();
    let kind = f.next().unwrap_or("");
    let khz: f64 = f.nth(2).and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let channels: i32 = f.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let ok = kind == "audio/x-raw" && (khz - 48.0).abs() < 0.01 && channels == 2;
    log(&format!("speed: pipeline audio {kind} {khz} kHz x{channels} -> {}", if ok { "ok" } else { "NOT what was declared" }));
    Some(ok)
}

#[cfg(test)]
fn note_speed_audio_report(b: &[u8]) {
    if let Some(ok) = speed_audio_report_verdict(FEED_SHARED.applied_rate_permille.load(Relaxed), b) {
        FEED_SHARED.speed_audio_verdict.store(
            if ok { shared::SPEED_AUDIO_OK } else { shared::SPEED_AUDIO_BAD },
            Relaxed,
        );
    }
}

pub(crate) fn notify_audio_rebuild_presented() {
    match HOOKS.get() {
        Some(hooks) => (hooks.audio_rebuild_presented)(),
        None => HOOK_ABSENT.call_once(|| log("smp: no SfEventHooks installed - an audio pick's rebuild is never marked finished")),
    }
}

/// pipeline event on the LIBRARY thread. type 0 = `PF_EVENT_TYPE_FRAMEREADY` (num = fed pts).
///
/// **`FRAMEREADY` is NOT one callback per decoded frame on this firmware, and reading it that way
/// is how a stutter investigation gets the wrong answer.** Kodi's Starfish path treats it as one
/// picture per event, which is where the old "frame presented" gloss here came from. Measured on
/// webOS 4.10.2 (2026-08-21), it is a **~5 Hz position tick**: a 1080p H264 direct play, a 4K HEVC
/// direct play and a visibly stuttering Dolby Vision direct play all deliver it 5 times a second,
/// 201 ms apart, to the millisecond. So `frames` counts
/// TICKS, not frames — which is what `pump`'s ACB bind gate (`frames >= 2`, one tick while a
/// paused preroll is open) really means (≈400 ms of playback, not two pictures) and what `app::diagnostics` really shows.
///
/// The consequence for diagnosis: this callback can say the pipeline still believes it is
/// presenting, and cannot say the picture is smooth. The video plane's real cadence is not
/// observable from this process at all — the evidence for that lives in the TV's own kernel log
/// (`kad-hdr`).
/// Panic-guarded (unwinding into C is UB); touches only FEED_SHARED.
#[no_mangle]
pub extern "C" fn sf_on_event(epoch: c_uint, ty: c_int, num: i64, s: *const c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // The mutex is deliberately held through the complete callback. A bare equality check
        // would let teardown retire A, reset the process-long FEED_SHARED storage for B, and then let
        // a callback which had already validated A publish into B. Firmware supplies `epoch`
        // through the device-proven callback-context overload of StarfishMediaAPIs::Load.
        let class = match ty {
            0 => shared::NativeEventClass::Presentation,
            23 => shared::NativeEventClass::UnloadCompleted,
            _ => shared::NativeEventClass::Other,
        };
        FEED_SHARED.with_native_session_scoped(epoch, class, num, |scope| {
            sf_on_event_into(&FEED_SHARED, epoch, ty, num, s, scope);
        });
    }));
}
/// The two libpf frame counters a callback type can name, once the webOS 4 vs 5+ numbering
/// shift is taken out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkCounter {
    Dropped,
    Displayed,
}

/// The inverse of the rebase `sf_on_event_inner` applies to a reported position (`playpos = fed -
/// pts_shift + disp_base`): the fed PTS at which the app reads `media_ns`. The simulator's sink asks
/// it from its own clock thread, which holds no session, so it reads the feed's two members here,
/// beside the forward rebase, instead of the player carrying copies.
pub fn media_to_fed(media_ns: i64) -> i64 {
    media_ns
        .saturating_add(FEED_SHARED.pts_shift.load(Relaxed))
        .saturating_sub(FEED_SHARED.disp_base.load(Relaxed))
}

/// PURE: which sink counter a raw callback type is, on a firmware of this major. Decompiled from
/// libpf on webOS 4.10 (`CustomPipeline::updateDroppedFrame` → 0x2e = 46,
/// `updateDisplayedFrame` → 0x2f = 47); every type above 0x1c is two higher on webOS 5+
/// (Kodi's `if (webOSVersion < 5 && type > ENDOFSTREAM) type += 2`), so 48/49 there. An unknown
/// major (0: neither `os_info.json` nor `/usr/lib/os-release` named a release) is read as the
/// numbering this project has actually measured.
pub fn sink_counter_kind(ty: c_int, major: u32) -> Option<SinkCounter> {
    let normalised = if major == 0 || major < 5 { ty + 2 } else { ty };
    match normalised {
        48 => Some(SinkCounter::Dropped),
        49 => Some(SinkCounter::Displayed),
        _ => None,
    }
}

/// The raw callback type [`sink_counter_kind`] reads as the displayed-frame counter on this major,
/// found through it so the two cannot drift apart.
pub fn displayed_counter_type(major: u32) -> c_int {
    (46..=49)
        .find(|&ty| sink_counter_kind(ty, major) == Some(SinkCounter::Displayed))
        .unwrap_or(0)
}

/// The raw callback type [`sink_counter_kind`] reads as the dropped-frame counter on this major.
pub fn dropped_counter_type(major: u32) -> c_int {
    (46..=49)
        .find(|&ty| sink_counter_kind(ty, major) == Some(SinkCounter::Dropped))
        .unwrap_or(0)
}

/// Account one callback type 46 to 49 against `shared`, reading the numbering shift through
/// `major` (the callback thread passes the device's own). A displayed-frame counter with a
/// positive `num` is the only presentation instrument measured on the device (`presented: 24.1
/// fps` in `docs/measurements/`); `FRAMEREADY` (type 0) is a 5 Hz position tick and never counts.
#[cfg(test)]
pub(crate) fn note_sink_counter(shared: &shared::Shared, ty: c_int, num: i64, major: u32) {
    match sink_counter_kind(ty, major) {
        Some(SinkCounter::Displayed) => {
            shared.dg_sink_displayed_cb.fetch_add(1, Relaxed);
            shared.note_displayed_frames(num);
            log(&format!("sink: displayed={num} (type={ty})"));
        }
        Some(SinkCounter::Dropped) => log(&format!("sink: dropped={num} (type={ty})")),
        None if (46..=49).contains(&ty) => {
            shared.dg_sink_other_cb.fetch_add(1, Relaxed);
        }
        None => {}
    }
}

pub fn sf_on_event_inner(ty: c_int, num: i64, s: *const c_char, scope: shared::EventScope) {
    let epoch = FEED_SHARED
        .starfish_mailbox
        .current_epoch()
        .map_or(0, |e| e.0);
    sf_on_event_into(&FEED_SHARED, epoch, ty, num, s, scope);
}

/// Post one pipeline callback onto `shared.starfish_mailbox` without mutating [`Shared`] directly;
/// main-thread `PacketSink::drain_events` + `apply_events_to_shared` drains and applies the events.
pub fn sf_on_event_into(
    shared: &shared::Shared,
    epoch: u32,
    ty: c_int,
    num: i64,
    s: *const c_char,
    scope: shared::EventScope,
) {
    if scope == shared::EventScope::Release {
        // The lifecycle evidence of an object being released after the main thread reset the
        // session state (`UNLOADCOMPLETED` arrives ~110 ms into the off-frame Unload): log it, but
        // let nothing reach the census, error latch or load verdict the NEXT session owns.
        log(&format!("smp_cb type={ty} num={num} (release evidence, not counted)"));
        return;
    }
    let sink_epoch = SinkEpoch(epoch);
    let seen_picture =
        shared.starfish_mailbox.seen_first_frame(sink_epoch) || shared.seen_frame.load(Relaxed);

    if ty != 0 {
        let preview = if s.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(s) }
                .to_string_lossy()
                .chars()
                .take(1400)
                .collect()
        };
        log(&format!("smp_cb type={ty} num={num} str={preview}"));

        let major = plx_os::tv::device::info().major;
        if ty == 18 {
            shared.starfish_mailbox.post(
                sink_epoch,
                SinkEvent::Error {
                    class: SinkErrorClass::Pipeline,
                    code: num,
                },
            );
            if !seen_picture
                && num == AUDIO_CODEC_NOT_SUPPORTED
                && crate::ff::native_audio::fed().is_some()
            {
                shared.starfish_mailbox.post(sink_epoch, SinkEvent::AudioRefused);
            } else if seen_picture && num == DECODER_REVOKED_BY_POLICY {
                shared.starfish_mailbox.post(sink_epoch, SinkEvent::DecoderRevoked);
            }
        } else {
            match sink_counter_kind(ty, major) {
                Some(SinkCounter::Displayed) => {
                    shared
                        .starfish_mailbox
                        .post(sink_epoch, SinkEvent::Presented { displayed: num });
                }
                Some(SinkCounter::Dropped) => {
                    shared
                        .starfish_mailbox
                        .post(sink_epoch, SinkEvent::Dropped { n: num });
                }
                None if (46..=49).contains(&ty) => {
                    shared.starfish_mailbox.post(
                        sink_epoch,
                        SinkEvent::Diagnostic("sink_other_cb", ty.to_string()),
                    );
                }
                None => {
                    if ty == PIPELINE_END_OF_STREAM
                        && seen_picture
                        && !shared.starfish_mailbox.seen_eos(sink_epoch)
                        && !shared.pipeline_eos.load(Relaxed)
                    {
                        shared.starfish_mailbox.post(sink_epoch, SinkEvent::Eos);
                    } else {
                        shared.starfish_mailbox.post(
                            sink_epoch,
                            SinkEvent::Diagnostic("cb", ty.to_string()),
                        );
                    }
                }
            }
        }
    } else {
        // a POSITION UPDATE — post callback arrival timestamp, FirstPicture (once), and fed PTS.
        let t = shared::vclock_ms();
        shared.starfish_mailbox.post(
            sink_epoch,
            SinkEvent::Diagnostic("vpres_ms", t.to_string()),
        );
        if !seen_picture {
            shared.starfish_mailbox.post(sink_epoch, SinkEvent::FirstPicture);
        }
        let fed_ns = shared.from_sink_ns_local(num);
        shared.starfish_mailbox.post(
            sink_epoch,
            SinkEvent::Position {
                media: Timestamp(fed_ns),
            },
        );
    }

    if s.is_null() {
        return;
    }
    let b = unsafe { CStr::from_ptr(s) }.to_bytes();

    let fps_milli = source_fps_milli(b);
    let aspect = if find(b, b"\"video\"") {
        source_aspect(b)
    } else {
        None
    };
    if fps_milli.is_some() || aspect.is_some() {
        shared
            .starfish_mailbox
            .post(sink_epoch, SinkEvent::SourceFacts { aspect, fps_milli });
    }
    if let Some(ok) = speed_audio_report_verdict(shared.applied_rate_permille.load(Relaxed), b) {
        shared
            .starfish_mailbox
            .post(sink_epoch, SinkEvent::SpeedAudioOk(ok));
    }

    if !shared.starfish_mailbox.has_media_id(sink_epoch)
        && shared.media_id.lock().unwrap_or_else(|e| e.into_inner()).is_none()
    {
        if let Some(id) =
            between(b, b"\"context\":\"", b'"').or_else(|| between(b, b"\"mediaId\":\"", b'"'))
        {
            if let Ok(c) = std::ffi::CString::new(id.clone()) {
                log(&format!(
                    "SMP context/mediaId={}",
                    String::from_utf8_lossy(&id)
                ));
                shared.starfish_mailbox.post_raw_media_id(sink_epoch, c);
            }
        }
    }

    if !shared.starfish_mailbox.seen_load_completed(sink_epoch)
        && !shared.load_completed.load(Relaxed)
        && (find(b, b"loadCompleted") || find(b, b"\"loaded\""))
    {
        shared.starfish_mailbox.post(
            sink_epoch,
            SinkEvent::Opened(Ok(OpenFacts {
                audio_pts_offset_ns: 0,
                applied_rate_permille: shared.applied_rate_permille.load(Relaxed),
            })),
        );
    }

    if !shared.starfish_mailbox.has_source_info(sink_epoch)
        && shared.source_info.lock().unwrap_or_else(|e| e.into_inner()).is_none()
        && find(b, b"\"video\":")
        && find(b, b"\"context\":")
    {
        // capture the WHOLE sourceInfo envelope VERBATIM (byte-for-byte + NUL), never re-encoded
        let mut v = Vec::with_capacity(b.len() + 1);
        v.extend_from_slice(b);
        v.push(0);
        log(&format!("SMP sourceInfoRaw captured ({} bytes)", b.len()));
        shared.starfish_mailbox.post_raw_source_info(sink_epoch, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::{SPEED_AUDIO_BAD, SPEED_AUDIO_OK, SPEED_AUDIO_UNKNOWN};

    #[test]
    fn source_info_reports_the_stream_fps_not_the_position_tick_rate() {
        assert_eq!(
            source_fps_milli(br#"{"video":{"frameRate":24,"width":3840}}"#),
            Some(24_000),
        );
        assert_eq!(
            source_fps_milli(br#"{"video":{"frameRate": 23.976,"width":1920}}"#),
            Some(23_976),
        );
        assert_eq!(source_fps_milli(br#"{"video":{"frameRate":0}}"#), None);
        assert_eq!(source_fps_milli(br#"{"video":{"width":1920}}"#), None);
    }


    #[test]
    fn the_sink_counters_are_read_through_the_numbering_shift() {
        use SinkCounter::{Displayed, Dropped};
        assert_eq!(sink_counter_kind(46, 4), Some(Dropped));
        assert_eq!(sink_counter_kind(47, 4), Some(Displayed));
        assert_eq!(sink_counter_kind(47, 0), Some(Displayed), "unknown major reads as measured");
        assert_eq!(sink_counter_kind(48, 5), Some(Dropped));
        assert_eq!(sink_counter_kind(49, 10), Some(Displayed));
        assert_eq!(sink_counter_kind(47, 10), None, "47 is something else on webOS 5+");
        assert_eq!(sink_counter_kind(49, 4), None);
        assert_eq!(sink_counter_kind(18, 4), None);
    }


    /// The safety net's evidence: the pipeline's audio-info report for a speed session. 48 kHz
    /// stereo raw is what the payload declared; the 44.1 a mis-declared rate produced, or any
    /// compressed type, is not. At 1x the report is not judged at all.
    #[test]
    fn the_pipeline_audio_report_judges_a_speed_session() {
        let _serial = plx_base::testlock::serial();
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                FEED_SHARED.applied_rate_permille.store(RATE_NORMAL, Relaxed);
                FEED_SHARED.speed_audio_verdict.store(SPEED_AUDIO_UNKNOWN, Relaxed);
            }
        }
        let _restore = Restore;
        let verdict = |rate: i32, report: &[u8]| {
            FEED_SHARED.applied_rate_permille.store(rate, Relaxed);
            FEED_SHARED.speed_audio_verdict.store(SPEED_AUDIO_UNKNOWN, Relaxed);
            note_speed_audio_report(report);
            FEED_SHARED.speed_audio_verdict.load(Relaxed)
        };
        // both are the 3.9.3 set's own strings, from its event log
        let good = b"audio/x-raw (null) (null) 48.000000 2 (null) 0 0 0 0 (null) 0 (null) 0 ";
        let drift = b"audio/x-raw (null) (null) 44.099998 2 (null) 0 0 0 0 (null) 0 (null) 0 ";
        assert_eq!(verdict(1500, good), SPEED_AUDIO_OK);
        assert_eq!(verdict(1500, drift), SPEED_AUDIO_BAD);
        assert_eq!(verdict(1500, b"audio/mpeg (null) (null) 0.000000 0 (null)"), SPEED_AUDIO_BAD);
        assert_eq!(verdict(RATE_NORMAL, drift), SPEED_AUDIO_UNKNOWN, "1x is never judged");
        assert_eq!(verdict(1500, b"{\"video\":1}"), SPEED_AUDIO_UNKNOWN, "not an audio report");
    }

    #[test]
    fn missing_or_invalid_geometry_does_not_publish_an_aspect() {
        for value in [
            br#"{}"#.as_slice(),
            br#"{"video":{"width":0,"height":1080}}"#,
            br#"{"video":{"width":1920,"height":1080,"pixelAspectRatio":{"width":0,"height":1}}}"#,
            br#"{"video":{"width":-1,"height":1080}}"#,
            br#"{"video":{"width":4294967295,"height":1080}}"#,
        ] {
            assert_eq!(source_aspect(value), None);
        }
        assert_eq!(source_aspect(br#"{"video":{"width":1440,"height":1080}}"#), Some((4, 3)));
        assert_eq!(
            source_aspect(br#"{"video":{"width":720,"height":576,"pixelAspectRatio":{"width":64,"height":45}}}"#),
            Some((16, 9))
        );
    }
}

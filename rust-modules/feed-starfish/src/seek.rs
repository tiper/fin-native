//! How a direct-play seek re-anchors the Starfish pipeline, and the per-session state that says
//! so (`Segment`, `NativeSeek`, `Reload`).
//!
//! Callers above `plx_feed_starfish` see only neutral [`SeekStyle`](plx_playback_contract::packet_sink::SeekStyle)
//! (`InPlace` vs `ReopenOnly`).

use crate::seam::StarfishSeam;
use plx_acb::sink::{DisplaySink, VP_ACB, VP_EXPORTED};
use std::os::raw::c_int;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

/// How a direct-play seek re-anchors the Starfish pipeline for THIS session (issue #568).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeekMode {
    Segment,
    NativeSeek,
    Reload,
}

/// Project Starfish's internal [`SeekMode`] into neutral [`SeekStyle`](plx_playback_contract::packet_sink::SeekStyle).
pub const fn effective_seek_style(mode: SeekMode) -> plx_playback_contract::packet_sink::SeekStyle {
    match mode {
        SeekMode::Segment | SeekMode::NativeSeek => plx_playback_contract::packet_sink::SeekStyle::InPlace {
            resume: plx_playback_contract::packet_sink::SeekResume::SameTarget,
        },
        SeekMode::Reload => plx_playback_contract::packet_sink::SeekStyle::ReopenOnly,
    }
}

pub(crate) const fn seek_mode_to_u8(mode: SeekMode) -> u8 {
    match mode {
        SeekMode::Segment => 0,
        SeekMode::NativeSeek => 1,
        SeekMode::Reload => 2,
    }
}

pub(crate) const fn seek_mode_from_u8(v: u8) -> SeekMode {
    match v {
        0 => SeekMode::Segment,
        1 => SeekMode::NativeSeek,
        _ => SeekMode::Reload,
    }
}

static SEEK_MODE: AtomicU8 = AtomicU8::new(seek_mode_to_u8(SeekMode::Segment));
static NATIVE_SEEK_REFUSED: AtomicBool = AtomicBool::new(false);

/// Whether this playback's native `Seek` was refused.
pub fn native_seek_refused() -> bool {
    NATIVE_SEEK_REFUSED.load(Relaxed)
}

pub fn set_native_seek_refused(refused: bool) {
    NATIVE_SEEK_REFUSED.store(refused, Relaxed);
}

/// This session's direct-play seek mode.
pub fn seek_mode() -> SeekMode {
    seek_mode_from_u8(SEEK_MODE.load(Relaxed))
}

/// Set this session's direct-play seek mode.
pub fn set_seek_mode(mode: SeekMode) {
    SEEK_MODE.store(seek_mode_to_u8(mode), Relaxed);
}

/// Select this session's seek mode from the device and the installed Starfish seam + display mode.
pub fn select_seek_mode_for_load(seam: &dyn StarfishSeam, display: &dyn DisplaySink) {
    let major = plx_os::tv::device::info().major;
    let layout_known = inplace_layout_known(major, seam.feed_abi_is_cow());
    let old_abi_seek = old_abi_seek_tested(major);
    let mode = session_seek_mode(layout_known, old_abi_seek, display.window_mode(), dev_seek_mode());
    plx_base::eventlog::log(&format!(
        "seek mode: {mode:?} (layout_known={layout_known} old_abi_seek={old_abi_seek})"));
    set_seek_mode(mode);
}

pub fn select_seek_mode_for_load_with_receiver(
    seam: &dyn StarfishSeam,
    display: &dyn DisplaySink,
    hbr_carrier: bool,
) {
    if hbr_carrier {
        plx_base::eventlog::log("seek mode: Reload (HBR eARC carrier requires full reload)");
        set_seek_mode(SeekMode::Reload);
        return;
    }
    select_seek_mode_for_load(seam, display);
}

pub fn inplace_layout_known(major: u32, feed_abi_is_cow: bool) -> bool {
    !feed_abi_is_cow && (major == 0 || major >= 4)
}

pub fn old_abi_seek_tested(major: u32) -> bool {
    major == 3
}

/// Select this session's seek mode from `seam`, `window_mode`, `hbr_carrier`, and an explicit
/// `native_refused` latch without touching the global atomics.
pub fn select_seek_mode_for_sink(
    seam: &dyn StarfishSeam,
    window_mode: c_int,
    hbr_carrier: bool,
    native_refused: bool,
) -> SeekMode {
    if hbr_carrier {
        return SeekMode::Reload;
    }
    let major = plx_os::tv::device::info().major;
    let layout_known = inplace_layout_known(major, seam.feed_abi_is_cow());
    let old_abi_seek = old_abi_seek_tested(major);
    session_seek_mode_with_refused(
        layout_known,
        old_abi_seek,
        window_mode,
        dev_seek_mode(),
        native_refused,
    )
}

pub fn session_seek_mode_with_refused(
    layout_known: bool,
    old_abi_seek: bool,
    window_mode: c_int,
    dev: Option<SeekMode>,
    native_refused: bool,
) -> SeekMode {
    match select_seek_mode(layout_known, old_abi_seek, window_mode, dev) {
        SeekMode::NativeSeek if native_refused => SeekMode::Reload,
        mode => mode,
    }
}

pub fn session_seek_mode(
    layout_known: bool,
    old_abi_seek: bool,
    window_mode: c_int,
    dev: Option<SeekMode>,
) -> SeekMode {
    session_seek_mode_with_refused(
        layout_known,
        old_abi_seek,
        window_mode,
        dev,
        native_seek_refused(),
    )
}

pub fn select_seek_mode(
    layout_known: bool,
    old_abi_seek: bool,
    window_mode: c_int,
    dev: Option<SeekMode>,
) -> SeekMode {
    if let Some(forced) = dev {
        return forced;
    }
    if window_mode == VP_EXPORTED {
        SeekMode::NativeSeek
    } else if layout_known {
        SeekMode::Segment
    } else if old_abi_seek && window_mode == VP_ACB {
        SeekMode::NativeSeek
    } else {
        SeekMode::Reload
    }
}

fn dev_seek_mode() -> Option<SeekMode> {
    match plx_base::devtrig::read("seekmode")?.trim() {
        "native" => Some(SeekMode::NativeSeek),
        "segment" => Some(SeekMode::Segment),
        "reload" => Some(SeekMode::Reload),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_acb::sink::VP_NONE;

    fn mode_for(major: u32, cow: bool, window_mode: c_int) -> SeekMode {
        select_seek_mode(inplace_layout_known(major, cow), old_abi_seek_tested(major), window_mode, None)
    }

    #[test]
    fn in_place_seek_needs_the_cxx11_feed_and_a_release_that_is_unknown_or_4_plus() {
        assert!(inplace_layout_known(4, false));
        assert!(inplace_layout_known(0, false));
        assert!(inplace_layout_known(11, false));
        assert!(!inplace_layout_known(3, false));
        assert!(!inplace_layout_known(3, true));
        assert!(!inplace_layout_known(4, true));
        assert!(!inplace_layout_known(0, true));
    }

    #[test]
    fn each_firmware_gets_its_seek_mode() {
        assert_eq!(mode_for(4, false, VP_ACB), SeekMode::Segment, "webOS 4.x is unchanged");
        assert_eq!(mode_for(5, false, VP_EXPORTED), SeekMode::NativeSeek, "webOS 5+ is unchanged");
        assert_eq!(mode_for(3, true, VP_ACB), SeekMode::NativeSeek, "webOS 3 (a 3.9.3 set: COW Feed) uses LG's public Seek");
        assert_eq!(mode_for(2, true, VP_ACB), SeekMode::Reload, "webOS 2 is untested and reloads, as before");
        assert_eq!(mode_for(4, true, VP_ACB), SeekMode::Reload, "an old-ABI 4.x build is untested and reloads");
        assert_eq!(mode_for(0, true, VP_ACB), SeekMode::Reload, "an unknown release with the old ABI reloads");
        assert_eq!(mode_for(3, true, VP_NONE), SeekMode::Reload, "no video plane, nothing to seek in place");
        assert_eq!(select_seek_mode(true, false, VP_ACB, Some(SeekMode::NativeSeek)), SeekMode::NativeSeek, "the dev trigger wins");
    }

    #[test]
    fn a_refused_seek_on_webos3_keeps_the_playback_on_reload() {
        let _serial = plx_base::testlock::serial();
        let webos3 = || session_seek_mode(inplace_layout_known(3, true), old_abi_seek_tested(3), VP_ACB, None);
        set_native_seek_refused(true);
        assert_eq!(webos3(), SeekMode::Reload, "the downgrade survives reload_at");
        set_native_seek_refused(false);
        assert_eq!(webos3(), SeekMode::NativeSeek, "a fresh play offers Seek again");
    }
}

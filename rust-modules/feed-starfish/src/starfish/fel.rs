//! Only the Load worker probes the LG runtime and constructs a parser.
use std::ffi::CString;
use std::sync::Arc;
use plx_play_feed::shared::FelMode;
use plx_playback_contract::packet_sink::{DoviConfig, SessionOpen};

pub(super) fn candidate(session: &SessionOpen) -> Option<DoviConfig> {
    let source = session.hints.original_dv;
    let video = session.video.as_ref()?;
    let node = video.dovi?;
    (node.profile_id == 7 && source.profile == 7 && source.el_present
        && !session.hints.suppress_dv_node && !session.hints.is_sample
        && matches!(crate::payload::LoadVideo::of_stream(&video.codec), Some(crate::payload::LoadVideo::H265)))
        .then_some(node)
}

pub(super) fn prepare(
    template: &CString, mut node: DoviConfig, reserve: impl FnOnce() -> bool,
) -> (Arc<CString>, FelMode) {
    let mode = if reserve() { FelMode::Preserve } else { FelMode::Convert };
    node.profile_id = mode.profile();
    let (json, notice) = crate::payload::with_dolby_hdr_info(
        template.to_str().expect("UTF-8 Load payload"), "H265", Some(node), false,
    );
    if let Some(line) = notice { plx_base::eventlog::log(&line); }
    (Arc::new(CString::new(json).expect("Load payload without NUL")), mode)
}

#[cfg(all(target_os = "linux", target_arch = "arm"))]
const ENABLED: bool = matches!(option_env!("PLX_FEL"), Some(v) if matches!(v.as_bytes(), b"1"));

pub(super) fn reserve() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "arm"))]
    if ENABLED {
        unsafe extern "C" { fn plx_fel_prepare() -> std::ffi::c_int; }
        // SAFETY: this worker owns the exclusive native session until Load returns.
        return unsafe { plx_fel_prepare() } != 0;
    }
    false
}

pub(super) fn reset() {
    #[cfg(all(target_os = "linux", target_arch = "arm"))]
    if ENABLED {
        unsafe extern "C" { fn plx_fel_reset(); }
        // SAFETY: an abandoned worker still owns the slot until it is reaped.
        unsafe { plx_fel_reset() };
    }
}

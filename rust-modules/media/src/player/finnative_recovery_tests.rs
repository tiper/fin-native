//! FinNative: the reload after a refused audio the app converts on the TV (`flight_tests`' rig).

use std::sync::atomic::Ordering::Relaxed;

use super::flight_tests::{dts_rig, pipeline_refuses_601, Rig};
use super::FEED_SHARED;

/// "Convert audio: on the TV" for one test.
struct OnTheTv;

impl OnTheTv {
    fn on() -> Self {
        Self::set(true);
        OnTheTv
    }
    fn set(on: bool) {
        plx_os::devcaps::set_tv_audio_converter(on);
        plx_os::devcaps::set_tv_audio_conversion(on);
    }
}

impl Drop for OnTheTv {
    fn drop(&mut self) {
        Self::set(false);
    }
}

/// **A direct play reloaded for the app to convert its audio is still the file**: the demuxer has
/// to seek it to the position the refused open was at. Taken for a server's conversion, it reads
/// from the first frame while the position says where the viewer left off.
#[test]
fn a_direct_play_converted_on_the_tv_reopens_at_the_resume_position() {
    // The set announces DTS, so the file is offered natively and the refusal is the pipeline's.
    let mut rig = dts_rig(Rig::direct(0));
    // Declared after the rig: the switches are the process's, so they move under its test lock.
    let _on_the_tv = OnTheTv::on();
    rig.frame();
    pipeline_refuses_601(&mut rig);
    rig.frame();
    rig.frames_until("the reload", |_| !crate::route::flight_outstanding());

    assert_eq!(rig.flight.decisions(), 0, "the server is not asked to convert");
    assert_eq!(FEED_SHARED.seek_to_ns.load(Relaxed), 60_000_000_000, "the demuxer opens at the position");
    assert_eq!(FEED_SHARED.disp_base.load(Relaxed), 0, "the file's own time needs no base");
}

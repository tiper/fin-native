//! FinNative's `prepare_native_open` cases, beside upstream's in `neutral_open_tests`.
use super::*;

/// A track the app converts opens the sink as AC3 and names itself so in the
/// read-out, which is also what the demuxer checks its source codec against. Off 1x it is PCM.
#[test]
fn a_converted_track_opens_as_the_apps_own_ac3() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            plx_os::devcaps::set_tv_audio_conversion(false);
            plx_os::devcaps::set_tv_audio_converter(false);
            crate::set_convert_audio(false);
            TEST_SHARED.reset_session();
        }
    }
    let _serial = plx_base::testlock::serial();
    let _reset = Reset;
    plx_os::devcaps::set_tv_audio_converter(true);
    plx_os::devcaps::set_tv_audio_conversion(true);
    let mt = unsafe { MainThread::assume() };
    for (rate, declared) in [
        (crate::shared::RATE_NORMAL, plx_playback_contract::feed::DG_LOAD_A_CONVERTED_AC3),
        (crate::shared::RATE_NORMAL * 3 / 2, 5),
    ] {
        TEST_SHARED.reset_session();
        let mut open = dts_core_open();
        let audio = open.sink_open.audio.as_mut().expect("audio");
        audio.codec = "truehd".into();
        audio.kind = crate::RouteAudioKind::Codec("truehd".into());
        let sink: Arc<dyn PacketSink> = Arc::new(crate::host_sink::HostPacketSink::new(
            crate::host_sink::HostHooks::over(&crate::host_sink::NoFrames),
        ));
        let prepared = prepare_native_open(
            &mt,
            &TEST_SHARED,
            false,
            false,
            Some(open),
            None,
            true,
            rate,
            Box::new(NoSideReader),
            false,
            plx_playback_contract::feed::DvLandingPlan::INERT,
            &HOOKS,
            &sink,
        );
        assert!(prepared.is_ok(), "rate {rate}");
        assert_eq!(TEST_SHARED.dg_load_a.load(Ordering::Relaxed), declared, "rate {rate}");
    }
}

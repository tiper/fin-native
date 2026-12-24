use super::flight_tests::{cold_start_rig, fill_both_lanes, Rig};
use crate::route::flight_rig::FlightRig;
use plx_play_feed::ffi_host::{clock_state_for_test, host_volume_for_test, play_calls_for_test,
    reset_volume_probe_for_test, verb_order_for_test};
use plx_play_feed::shared::{FEED_SHARED, FEED_TX};
use plx_playback_contract::feed::SinkPhase;
use plx_playback_contract::Phase;
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::time::{Duration, Instant};

fn press(rig: &mut Rig, paused: bool) -> bool {
    crate::player::transport::set_transport_paused(&mut rig.ps, &mut rig.pa, paused)
}

fn frames_while(rig: &mut Rig, mut waiting: impl FnMut(&mut Rig) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while waiting(rig) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
        rig.frame();
    }
    true
}

fn loaded(rig: &mut Rig) -> bool {
    rig.pa.engine().is_some_and(|eng| eng.stage >= SinkPhase::Priming)
}

fn a_pause_during_the_first_load_primes_one_frame_and_ends_paused(mut rig: Rig, what: &str) {
    assert_eq!(rig.pa.backend_snapshot().phase, Phase::Starting,
        "{what}: PRECONDITION: the common runner is starting the first play");
    assert!(!loaded(&mut rig), "{what}: PRECONDITION: the Load has not completed");
    assert!(!FEED_TX.paused.load(Acquire), "{what}: PRECONDITION: a playing viewer's first play holds no pause");

    reset_volume_probe_for_test();
    assert!(press(&mut rig, true), "{what}: the Pause is accepted");
    assert_eq!(rig.pa.backend_viewer_paused(), Some(true), "{what}: PRECONDITION: the startup took the Pause");
    assert_eq!(verb_order_for_test(), Vec::<String>::new(), "{what}: no native verb while the Load is in flight");

    assert!(frames_while(&mut rig, |r| !loaded(r)), "{what}: the Load never completed");
    FEED_SHARED.frames.store(0, Relaxed);
    let plays = play_calls_for_test();
    reset_volume_probe_for_test();
    fill_both_lanes(&mut rig);
    let primed = frames_while(&mut rig, |_| play_calls_for_test() == plays);
    let (commanded, prime) = {
        let eng = rig.pa.engine().expect("the Engine");
        (eng.startup_play_commanded, eng.prime_play)
    };
    assert!(primed,
        "{what}: a Pause the startup took before the first Play left the stream with no first frame \
         (FEED_TX.paused={}, preroll={}, feed_allowed={}, startup_play_commanded={commanded}, prime_play={prime}): \
         nothing reaches the sink and the room waits for a picture that never comes",
        FEED_TX.paused.load(Acquire), FEED_TX.seek_preroll_active(), FEED_TX.feed_allowed());
    assert_eq!(host_volume_for_test(), 0, "{what}: muted while the preroll plays");

    FEED_SHARED.frames.store(1, Relaxed);
    for _ in 0..4 {
        rig.frame();
    }
    assert!(!FEED_TX.seek_preroll_active(), "{what}: the preroll closed on the first frame");
    assert!(FEED_TX.paused.load(Acquire), "{what}: the viewer is still paused");
    assert!(!clock_state_for_test().1, "{what}: the film is not playing");
    let verbs = verb_order_for_test();
    let at = |verb: &str| verbs.iter().position(|seen| seen == verb)
        .unwrap_or_else(|| panic!("{what}: no {verb} in {verbs:?}"));
    let restored = format!("volume:{}", plx_play_feed::ffi_host::PIPELINE_DEFAULT_VOLUME);
    assert!(at("volume:0") < at("play") && at("play") < at("pause") && at("pause") < at(&restored),
        "{what}: muted before the prime Play, restored after the re-pause: {verbs:?}");
    assert_eq!(host_volume_for_test(), plx_play_feed::ffi_host::PIPELINE_DEFAULT_VOLUME, "{what}: the volume is back");
    assert!(!rig.pa.engine().expect("the Engine").startup_play_commanded,
        "{what}: the preroll invents no viewer Play");
    assert_eq!(rig.pa.backend_viewer_paused(), Some(true), "{what}: the goal is still paused");

    assert!(press(&mut rig, false), "{what}: the Play is accepted");
    assert!(frames_while(&mut rig, |_| !clock_state_for_test().1),
        "{what}: the Play after the paused start never ran the clock (FEED_TX.paused={})",
        FEED_TX.paused.load(Acquire));
    assert!(!FEED_TX.paused.load(Acquire), "{what}: the feed gate is open once the film plays");
}

#[test]
fn a_pause_during_the_first_load_of_a_transcode_primes_one_frame_and_ends_paused() {
    a_pause_during_the_first_load_primes_one_frame_and_ends_paused(
        cold_start_rig(20, FlightRig::start), "transcode");
}

#[test]
fn a_pause_during_the_first_load_of_an_hls_transcode_primes_one_frame_and_ends_paused() {
    a_pause_during_the_first_load_primes_one_frame_and_ends_paused(
        cold_start_rig(20, FlightRig::start_hls), "HLS transcode");
}

#[test]
fn a_pause_during_the_first_load_of_a_direct_play_primes_one_frame_and_ends_paused() {
    a_pause_during_the_first_load_primes_one_frame_and_ends_paused(
        cold_start_rig(20, FlightRig::start_direct), "direct play");
}

fn a_pause_and_a_play_during_the_first_load_play_the_film(mut rig: Rig, what: &str) {
    assert_eq!(rig.pa.backend_snapshot().phase, Phase::Starting,
        "{what}: PRECONDITION: the common runner is starting the first play");
    assert!(!loaded(&mut rig), "{what}: PRECONDITION: the Load has not completed");

    assert!(press(&mut rig, true), "{what}: the Pause is accepted");
    assert!(press(&mut rig, false), "{what}: the Play is accepted");
    assert_eq!(rig.pa.backend_viewer_paused(), Some(false), "{what}: PRECONDITION: the startup took both");

    assert!(frames_while(&mut rig, |r| !loaded(r)), "{what}: the Load never completed");
    fill_both_lanes(&mut rig);
    assert!(frames_while(&mut rig, |_| !clock_state_for_test().1),
        "{what}: a Pause taken back before the first Play left the film paused (FEED_TX.paused={}, preroll={})",
        FEED_TX.paused.load(Acquire), FEED_TX.seek_preroll_active());
    assert!(!FEED_TX.paused.load(Acquire), "{what}: the feed gate is open once the film plays");
    assert_eq!(rig.pa.backend_viewer_paused(), Some(false), "{what}: the goal is playing");
}

#[test]
fn a_pause_and_a_play_during_the_first_load_of_a_transcode_play_the_film() {
    a_pause_and_a_play_during_the_first_load_play_the_film(
        cold_start_rig(20, FlightRig::start), "transcode");
}

#[test]
fn a_pause_and_a_play_during_the_first_load_of_an_hls_transcode_play_the_film() {
    a_pause_and_a_play_during_the_first_load_play_the_film(
        cold_start_rig(20, FlightRig::start_hls), "HLS transcode");
}

fn a_pause_after_the_first_play_is_the_driver_s_alone(mut rig: Rig, what: &str) {
    assert!(frames_while(&mut rig, |r| !loaded(r)), "{what}: the Load never completed");
    fill_both_lanes(&mut rig);
    assert!(frames_while(&mut rig, |_| !clock_state_for_test().1), "{what}: PRECONDITION: the film plays");
    assert_eq!(rig.pa.backend_viewer_paused(), Some(false), "{what}: PRECONDITION: the goal is playing");
    assert_eq!(rig.pa.backend_snapshot().phase, Phase::Active, "{what}: PRECONDITION: the startup is over");

    reset_volume_probe_for_test();
    assert!(press(&mut rig, true), "{what}: the Pause is accepted");
    assert!(FEED_TX.paused.load(Acquire), "{what}: the viewer is paused");
    assert!(!clock_state_for_test().1, "{what}: the film is not playing");
    assert_eq!(verb_order_for_test(), vec!["pause".to_owned()], "{what}: one native Pause");
    assert!(!rig.pa.engine().expect("the Engine").startup_user_held,
        "{what}: a Pause after the first Play holds no startup");

    assert!(press(&mut rig, false), "{what}: the Play is accepted");
    assert!(frames_while(&mut rig, |_| !clock_state_for_test().1), "{what}: the Play ran the clock");
    assert!(!FEED_TX.paused.load(Acquire), "{what}: the feed gate is open once the film plays");
}

#[test]
fn a_pause_after_the_first_play_of_a_transcode_is_the_driver_s_alone() {
    a_pause_after_the_first_play_is_the_driver_s_alone(cold_start_rig(20, FlightRig::start), "transcode");
}

#[test]
fn a_pause_after_the_first_play_of_an_hls_transcode_is_the_driver_s_alone() {
    a_pause_after_the_first_play_is_the_driver_s_alone(cold_start_rig(20, FlightRig::start_hls), "HLS transcode");
}

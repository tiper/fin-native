use super::*;

const LOADING: Progress = Progress { settled: false, paused: false, rate_permille: Some(1000) };
const PLAYING: Progress = Progress { settled: true, paused: false, rate_permille: Some(1000) };
const PAUSED: Progress = Progress { settled: true, paused: true, rate_permille: Some(1000) };

fn started(expect: Expect) -> CommandTracker {
    let mut tracker = CommandTracker::new();
    let mut effects = Vec::new();
    tracker.step(TrackerEvent::Started { cmd: 7, expect, now_ms: 1_000 }, &mut effects);
    assert!(effects.is_empty());
    tracker
}

fn observe(tracker: &mut CommandTracker, now_ms: i64, progress: Progress) -> Vec<TrackerEffect> {
    let mut effects = Vec::new();
    tracker.step(TrackerEvent::Observed { now_ms, progress }, &mut effects);
    effects
}

#[test]
fn each_command_closes_on_the_read_that_confirms_it() {
    for (expect, before, after) in [
        (Expect::Unpaused, PAUSED, PLAYING),
        (Expect::Unpaused, PAUSED, Progress { settled: false, ..PLAYING }),
        (Expect::Paused, PLAYING, PAUSED),
        (Expect::Settled, LOADING, PLAYING),
        (Expect::Settled, LOADING, PAUSED),
        (Expect::Rate(1500), PLAYING, Progress { rate_permille: Some(1500), ..PLAYING }),
    ] {
        let mut tracker = started(expect);
        assert_eq!(observe(&mut tracker, 1_100, before), Vec::new(), "{expect:?} before");
        assert_eq!(observe(&mut tracker, 1_200, after), vec![TrackerEffect::Done { cmd: 7 }], "{expect:?} after");
        assert_eq!(tracker.running(), None);
        assert_eq!(observe(&mut tracker, 1_300, after), Vec::new(), "{expect:?} closes once");
    }
}

#[test]
fn a_seek_held_through_a_long_reload_stays_open_until_it_lands() {
    let mut tracker = started(Expect::Settled);
    for tick in 1..=200 {
        assert_eq!(observe(&mut tracker, 1_000 + tick * 40, LOADING), Vec::new(), "tick {tick}");
    }
    assert_eq!(tracker.running(), Some(7));
    assert_eq!(observe(&mut tracker, 9_100, PLAYING), vec![TrackerEffect::Done { cmd: 7 }]);
}

#[test]
fn a_new_rate_needs_the_reload_to_finish_as_well_as_the_rate() {
    let mut tracker = started(Expect::Rate(1500));
    let reloading = Progress { settled: false, rate_permille: Some(1500), ..PLAYING };
    assert_eq!(observe(&mut tracker, 1_100, reloading), Vec::new());
    assert_eq!(observe(&mut tracker, 1_200, Progress { rate_permille: Some(1500), ..PLAYING }), vec![TrackerEffect::Done { cmd: 7 }]);
}

#[test]
fn a_command_no_read_confirms_closes_at_the_limit_and_not_before() {
    let mut tracker = started(Expect::Settled);
    assert_eq!(observe(&mut tracker, 1_000 + COMMAND_LIMIT_MS - 1, LOADING), Vec::new());
    assert_eq!(observe(&mut tracker, 1_000 + COMMAND_LIMIT_MS, LOADING), vec![TrackerEffect::Done { cmd: 7 }]);
    assert_eq!(COMMAND_LIMIT_MS, 10_000);
}

#[test]
fn a_detach_or_a_newer_command_closes_the_running_one() {
    let mut tracker = started(Expect::Settled);
    let mut effects = Vec::new();
    tracker.step(TrackerEvent::Detached, &mut effects);
    assert_eq!(effects, vec![TrackerEffect::Done { cmd: 7 }]);
    effects.clear();
    tracker.step(TrackerEvent::Detached, &mut effects);
    assert!(effects.is_empty());

    let mut tracker = started(Expect::Settled);
    tracker.step(TrackerEvent::Started { cmd: 8, expect: Expect::Paused, now_ms: 2_000 }, &mut effects);
    assert_eq!(effects, vec![TrackerEffect::Done { cmd: 7 }]);
    assert_eq!(tracker.running(), Some(8));
    assert_eq!(observe(&mut tracker, 2_000 + COMMAND_LIMIT_MS - 1, PLAYING), Vec::new(), "the limit counts from the newer start");
}

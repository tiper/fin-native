use super::*;

fn step(seek: &mut SeekLanding, event: SeekEvent) -> Vec<SeekEffect> {
    let mut effects = Vec::new();
    seek.step(event, &mut effects);
    effects
}

fn seek_to(seek: &mut SeekLanding, cmd: u64, target_ms: i64) {
    assert!(step(seek, SeekEvent::Started { cmd, now_ms: 1_000, target_ms, seeks_abandoned: 0 }).is_empty());
}

fn land(seek: &mut SeekLanding, target_ms: i64, position_ms: i64) -> i64 {
    seek_to(seek, 7, target_ms);
    let effects = step(seek, SeekEvent::Done { cmd: 7, now_ms: 1_300, shown_at_ms: Some(position_ms) });
    assert_eq!(effects, [SeekEffect::Landed { cmd: 7, took_ms: 300 }, SeekEffect::Missed { cmd: 7, off_ms: (position_ms - target_ms).abs() }]);
    seek.accuracy_ms()
}

#[test]
fn the_accuracy_is_the_widest_miss_early_or_late_up_to_the_limit() {
    let mut seek = SeekLanding::new();
    assert_eq!(seek.accuracy_ms(), 0);
    assert_eq!(land(&mut seek, 64_000, 64_000), 0, "an exact landing");
    assert_eq!(land(&mut seek, 64_000, 65_500), 1500, "a late landing counts like an early one");
    assert_eq!(land(&mut seek, 70_000, 66_000), 4000);
    assert_eq!(land(&mut seek, 80_000, 79_500), 4000, "the widest miss stays");
    assert_eq!(land(&mut seek, 200_000, 100_000), SEEK_ACCURACY_LIMIT_MS);
}

#[test]
fn a_landing_waits_for_its_picture() {
    let mut seek = SeekLanding::new();
    seek_to(&mut seek, 7, 60_000);
    assert_eq!(step(&mut seek, SeekEvent::Done { cmd: 7, now_ms: 1_300, shown_at_ms: None }), [SeekEffect::Landed { cmd: 7, took_ms: 300 }]);
    assert!(step(&mut seek, SeekEvent::Observed { shown_at_ms: None, seeks_abandoned: 0 }).is_empty());
    assert_eq!(step(&mut seek, SeekEvent::Observed { shown_at_ms: Some(56_000), seeks_abandoned: 0 }), [SeekEffect::Missed { cmd: 7, off_ms: 4000 }]);
    assert_eq!(seek.accuracy_ms(), 4000);
    assert!(step(&mut seek, SeekEvent::Observed { shown_at_ms: Some(10_000), seeks_abandoned: 0 }).is_empty(), "measured once");
    assert_eq!(seek.accuracy_ms(), 4000);
}

#[test]
fn a_seek_closed_by_the_limit_is_neither_a_landing_nor_a_miss() {
    let mut seek = SeekLanding::new();
    seek_to(&mut seek, 7, 60_000);
    let late_ms = 1_000 + COMMAND_LIMIT_MS;
    assert!(step(&mut seek, SeekEvent::Done { cmd: 7, now_ms: late_ms, shown_at_ms: Some(50_000) }).is_empty());
    assert!(step(&mut seek, SeekEvent::Observed { shown_at_ms: Some(50_000), seeks_abandoned: 0 }).is_empty());
    assert_eq!(seek.accuracy_ms(), 0);
}

#[test]
fn another_command_s_done_leaves_the_seek_running() {
    let mut seek = SeekLanding::new();
    seek_to(&mut seek, 7, 60_000);
    assert!(step(&mut seek, SeekEvent::Done { cmd: 6, now_ms: 1_200, shown_at_ms: Some(10_000) }).is_empty());
    assert_eq!(step(&mut seek, SeekEvent::Done { cmd: 7, now_ms: 1_300, shown_at_ms: Some(58_000) }).len(), 2);
    assert_eq!(seek.accuracy_ms(), 2000);
}

#[test]
fn a_newer_seek_drops_the_landing_waiting_for_its_picture() {
    let mut seek = SeekLanding::new();
    seek_to(&mut seek, 7, 60_000);
    step(&mut seek, SeekEvent::Done { cmd: 7, now_ms: 1_300, shown_at_ms: None });
    seek_to(&mut seek, 8, 120_000);
    assert!(step(&mut seek, SeekEvent::Observed { shown_at_ms: Some(120_000), seeks_abandoned: 0 }).is_empty(), "seek 8 is still running");
    assert_eq!(seek.accuracy_ms(), 0);
}

#[test]
fn a_seek_the_player_gave_up_on_is_neither_a_landing_nor_a_miss() {
    let mut seek = SeekLanding::new();
    assert!(step(&mut seek, SeekEvent::Started { cmd: 7, now_ms: 1_000, target_ms: 60_000, seeks_abandoned: 2 }).is_empty());
    assert!(step(&mut seek, SeekEvent::Observed { shown_at_ms: Some(50_000), seeks_abandoned: 2 }).is_empty(), "still in flight");
    assert!(step(&mut seek, SeekEvent::Observed { shown_at_ms: Some(50_000), seeks_abandoned: 3 }).is_empty());
    assert!(step(&mut seek, SeekEvent::Done { cmd: 7, now_ms: 1_300, shown_at_ms: Some(50_000) }).is_empty(), "the old picture is no landing");
    assert_eq!(seek.accuracy_ms(), 0);
    assert_eq!(land(&mut seek, 70_000, 66_000), 4000, "the next seek is measured");
}

#[test]
fn a_detach_forgets_the_file_s_accuracy_and_its_pending_landing() {
    let mut seek = SeekLanding::new();
    assert_eq!(land(&mut seek, 70_000, 66_000), 4000);
    seek_to(&mut seek, 8, 60_000);
    step(&mut seek, SeekEvent::Done { cmd: 8, now_ms: 1_300, shown_at_ms: None });
    assert!(step(&mut seek, SeekEvent::Detached).is_empty());
    assert_eq!(seek.accuracy_ms(), 0);
    assert!(step(&mut seek, SeekEvent::Observed { shown_at_ms: Some(20_000), seeks_abandoned: 0 }).is_empty());
    assert_eq!(seek.accuracy_ms(), 0);
}

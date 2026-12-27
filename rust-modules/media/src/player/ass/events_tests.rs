use super::*;

fn event(n: i64, start_ms: i64, duration_ms: i64) -> Event {
    Event { start_ms, duration_ms, payload: format!("{n},0,Default,,0,0,0,,line").into_bytes().into() }
}

fn list<'a>(events: impl Iterator<Item = &'a Event>) -> Vec<Event> {
    events.cloned().collect()
}

/// What a renderer holds: libass prunes what ends strictly before a deadline, and is sent chunks.
#[derive(Default)]
struct Renderer {
    at: Events,
    held: Vec<Event>,
    loads: usize,
}

impl Renderer {
    fn follow(&mut self, new: &Events) {
        match new.appended_to(&self.at) {
            Some(append) => {
                if let Some(deadline_ms) = append.prune_before_ms {
                    self.held.retain(|e| e.end_ms() >= deadline_ms);
                }
                self.held.extend(new.from_seq(append.from_seq).cloned());
            }
            None => {
                self.loads += 1;
                self.held = list(new.iter());
            }
        }
        self.at = new.clone();
    }
}

#[test]
fn a_packet_copies_one_chunk_and_leaves_the_snapshots_alone() {
    let mut log: EventLog = (0..1000).map(|n| event(n, n, 100)).collect();
    let before = log.snapshot();
    log.push(event(1000, 1000, 100));
    let after = log.snapshot();
    let shared = before.chunks.iter().zip(after.chunks.iter()).filter(|(a, b)| Arc::ptr_eq(a, b)).count();
    assert_eq!((before.chunks.len(), shared), (8, 7), "only the last chunk was copied");
    assert_eq!((before.len(), after.len()), (1000, 1001));
    // With no snapshot of it alive a chunk is written in place.
    drop((before, after));
    let last = Arc::as_ptr(log.chunks.last().unwrap());
    log.push(event(1001, 1001, 100));
    assert_eq!(last, Arc::as_ptr(log.chunks.last().unwrap()));
}

/// Every renderer that follows a log holds exactly the snapshot it was last given, whether it took each
/// one or skipped some, and through packets that end before a deadline already passed.
#[test]
fn renderers_that_skip_different_snapshots_hold_the_same_events() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut random = |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below) as i64
    };
    let mut log = EventLog::default();
    let mut renderers = [Renderer::default(), Renderer::default(), Renderer::default()];
    for n in 0..6000 {
        // typesetting: ends fall on a coarse grid, so groups end together; some signs are long
        let start = n * 10 - random(400);
        let duration = if random(40) == 0 { 9000 } else { 1 + random(1500) };
        log.push(event(n, start, (start + duration) / 200 * 200 + 200 - start));
        if random(20) == 0 {
            log.retire_before(n * 10 - 2000 + random(2500));
        }
        if random(1500) == 0 {
            let retire: Vec<bool> = (0..log.len()).map(|i| i % 3 == 0).collect();
            log.cut(&retire);
        }
        let snapshot = log.snapshot();
        for (every, renderer) in [1, 7, 90].into_iter().zip(&mut renderers) {
            if random(every) == 0 {
                renderer.follow(&snapshot);
                assert!(renderer.held.iter().eq(snapshot.iter()), "packet {n}, one snapshot in {every}");
            }
        }
        assert_eq!(snapshot.len(), snapshot.iter().count());
        assert_eq!(snapshot.bytes(), snapshot.iter().map(|e| e.payload.len()).sum::<usize>());
    }
    assert!(renderers.iter().all(|r| r.loads < 12), "only a cut makes a renderer load the track");
}

#[test]
fn retirement_takes_whole_groups_and_a_deadline_only_moves_on() {
    let mut log: EventLog = [event(0, 0, 100), event(1, 50, 50), event(2, 0, 500)].into_iter().collect();
    assert!(log.retire_before(100).is_empty(), "nothing ends before it");
    assert_eq!(log.pruned_before_ms(), i64::MIN);
    assert_eq!(log.retire_before(101), [event(0, 0, 100), event(1, 50, 50)]);
    log.push(event(3, 60, 20));
    assert!(log.retire_before(90).is_empty(), "an earlier deadline would not reach the renderers");
    assert_eq!(list(log.iter()), [event(2, 0, 500), event(3, 60, 20)]);
    assert_eq!(log.retire_before(102), [event(3, 60, 20)]);
}

#[test]
fn long_events_do_not_leave_a_trail_of_empty_chunks() {
    let mut log = EventLog::default();
    let held = log.snapshot();
    for n in 0..40_000 {
        log.push(event(n, n, if n % 128 == 0 { 100_000 } else { 100 }));
        log.retire_before(n - 200);
    }
    assert!(log.chunks.len() < 32, "{} events in {} chunks", log.len(), log.chunks.len());
    assert!(log.snapshot().appended_to(&held).is_some(), "packing them again is no new layout");
}

/// A text track's view: a cue that only adds to it is an append, one that clips an earlier cue is not.
#[test]
fn replacing_the_events_keeps_the_layout_when_they_only_expired_and_grew() {
    let (a, b, c) = (event(0, 0, 100), event(1, 200, 100), event(2, 400, 100));
    let mut log: EventLog = [a, b.clone()].into_iter().collect();
    let old = log.snapshot();
    log.replace(vec![b.clone(), c.clone()]);
    let new = log.snapshot();
    let append = new.appended_to(&old).expect("one cue expired and one is new");
    assert_eq!((append.prune_before_ms, list(new.from_seq(append.from_seq))), (Some(300), vec![c.clone()]));
    let clipped = Event { duration_ms: 50, ..b };
    log.replace(vec![clipped.clone(), c.clone()]);
    assert!(log.snapshot().appended_to(&new).is_none());
    assert_eq!(list(log.iter()), [clipped, c]);
    log.replace(Vec::new());
    assert_eq!(log.len(), 0);
}

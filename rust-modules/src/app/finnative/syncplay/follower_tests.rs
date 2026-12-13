//! The follower against a model of the set's player: a seek lands on the key frame before its mark
//! and takes a while, a play takes a while before the picture moves, and a pause before the first
//! frame strands the start (the media startup turns it into a paused start that never primes).

use super::*;

const GOP_MS: i64 = 4_000;
const SEEK_TAKES_MS: i64 = 600;
const START_TAKES_MS: i64 = 700;
const FIRST_FRAME_MS: i64 = 1_500;

/// The set's player, on a 100 ms frame clock.
struct SetPlayer {
    now_ms: i64,
    position_ms: i64,
    paused: bool,
    /// Busy until then: a seek landing or a start priming.
    busy_until_ms: i64,
    first_frame_ms: Option<i64>,
    stranded: bool,
    moves: Vec<PlayerAction>,
}

impl SetPlayer {
    fn opened_playing_at(position_ms: i64) -> Self {
        Self { now_ms: 0, position_ms, paused: false, busy_until_ms: FIRST_FRAME_MS, first_frame_ms: None, stranded: false, moves: Vec::new() }
    }

    fn reads(&self) -> Reads {
        Reads {
            position_ms: self.position_ms,
            paused: self.paused,
            buffering: self.now_ms < self.busy_until_ms || self.first_frame_ms.is_none(),
            duration_ms: Some(3_600_000),
            first_frame_shown: self.first_frame_ms.is_some(),
            seek_accuracy_ms: 0,
        }
    }

    fn run(&mut self, action: PlayerAction) {
        self.moves.push(action);
        match action {
            PlayerAction::Pause if self.first_frame_ms.is_none() => {
                self.stranded = true;
                self.paused = true;
            }
            PlayerAction::Pause => self.paused = true,
            PlayerAction::Play => {
                self.paused = false;
                self.busy_until_ms = self.now_ms + START_TAKES_MS;
            }
            PlayerAction::Seek { position_ms } => {
                self.position_ms = position_ms - position_ms.rem_euclid(GOP_MS);
                self.busy_until_ms = self.now_ms + SEEK_TAKES_MS;
            }
            PlayerAction::SetRate { .. } => panic!("a speed change reloads the set's player"),
        }
    }

    fn tick(&mut self) {
        self.now_ms += 100;
        if self.first_frame_ms.is_none() && !self.stranded && self.now_ms >= FIRST_FRAME_MS {
            self.first_frame_ms = Some(self.now_ms);
        }
        if !self.paused && self.now_ms >= self.busy_until_ms && self.first_frame_ms.is_some() {
            self.position_ms += 100;
        }
    }
}

/// The group: a phase and where it is, which runs while it plays.
struct GroupClock {
    phase: Course,
    position_ms: i64,
    at_ms: i64,
}

impl GroupClock {
    fn at(&self, now_ms: i64) -> i64 {
        self.position_ms + if self.phase == Course::Playing { now_ms - self.at_ms } else { 0 }
    }
}

/// Run `ms` of frames; returns what the follower said besides moves.
fn run(f: &mut Follower, p: &mut SetPlayer, g: &GroupClock, ms: i64) -> Vec<Step> {
    let mut said = Vec::new();
    for _ in 0..ms / 100 {
        p.tick();
        let idle = p.now_ms >= p.busy_until_ms;
        match f.step(g.phase, g.at(p.now_ms), &p.reads(), idle, p.now_ms) {
            Step::Move(action) => {
                p.run(action);
                f.ran(p.now_ms, action, true);
            }
            Step::Hold => {}
            step => said.push(step),
        }
    }
    said
}

#[test]
fn a_title_opened_into_a_waiting_group_starts_then_is_put_in_place_and_ready() {
    let mut f = Follower::opened(0);
    let mut p = SetPlayer::opened_playing_at(61_000);
    let g = GroupClock { phase: Course::Waiting, position_ms: 61_000, at_ms: 0 };
    let said = run(&mut f, &mut p, &g, 10_000);
    assert!(!p.stranded, "no pause before its first frame: {:?}", p.moves);
    assert!(said.contains(&Step::InPlace), "ready once paused in place: {:?} {:?}", said, p.moves);
    assert!(p.paused);
    let off = p.position_ms - 61_000;
    assert!((-READY_WITHIN_MS..=AHEAD_ALLOWED_MS).contains(&off), "in place: {off} ms off, {:?}", p.moves);
}

#[test]
fn a_seek_that_lands_short_aims_past_its_mark_and_is_never_chased() {
    let mut f = Follower::opened(0);
    let mut p = SetPlayer::opened_playing_at(10_000);
    let g = GroupClock { phase: Course::Waiting, position_ms: 63_000, at_ms: 0 };
    let said = run(&mut f, &mut p, &g, 20_000);
    let seeks = p.moves.iter().filter(|m| matches!(m, PlayerAction::Seek { .. })).count();
    assert!(seeks <= SEEKS_PER_WAIT as usize, "{:?}", p.moves);
    assert!(p.position_ms >= 63_000 - READY_WITHIN_MS, "landed at {}, {:?}", p.position_ms, p.moves);
    assert_eq!(said.iter().filter(|s| **s == Step::InPlace).count() > 0, true);
}

#[test]
fn the_group_starting_plays_a_player_put_ahead_when_the_group_reaches_it_and_stays_in_step() {
    let mut f = Follower::opened(0);
    let mut p = SetPlayer::opened_playing_at(10_000);
    let mut g = GroupClock { phase: Course::Waiting, position_ms: 63_000, at_ms: 0 };
    run(&mut f, &mut p, &g, 20_000);
    g = GroupClock { phase: Course::Playing, position_ms: 63_000, at_ms: p.now_ms + 500 };
    let said = run(&mut f, &mut p, &g, 60_000);
    assert!(!said.contains(&Step::Lost), "{said:?}");
    let off = p.position_ms - g.at(p.now_ms);
    assert!(off.abs() <= DRIFT_MS, "in step after a minute: {off} ms off, {:?}", p.moves);
    let plays = p.moves.iter().filter(|m| **m == PlayerAction::Play).count();
    assert!(plays <= 2, "no pause and play loop: {:?}", p.moves);
}

#[test]
fn a_start_that_takes_a_while_is_made_early_the_next_time() {
    let mut f = Follower::opened(0);
    let mut p = SetPlayer::opened_playing_at(60_000);
    let mut g = GroupClock { phase: Course::Waiting, position_ms: 60_000, at_ms: 0 };
    run(&mut f, &mut p, &g, 5_000);
    g = GroupClock { phase: Course::Playing, position_ms: 60_000, at_ms: p.now_ms };
    run(&mut f, &mut p, &g, 5_000);
    assert!(f.start_lag_ms >= START_TAKES_MS - 200, "the start's lag is learnt: {}", f.start_lag_ms);
    let paused_at = g.at(p.now_ms);
    g = GroupClock { phase: Course::Paused, position_ms: paused_at, at_ms: p.now_ms };
    run(&mut f, &mut p, &g, 3_000);
    g = GroupClock { phase: Course::Playing, position_ms: g.position_ms, at_ms: p.now_ms + 1_000 };
    run(&mut f, &mut p, &g, 4_000);
    let off = p.position_ms - g.at(p.now_ms);
    assert!(off.abs() <= 300, "the second start lands in step: {off} ms off");
}

#[test]
fn a_player_far_behind_the_playing_group_asks_the_group_to_wait_once() {
    let mut f = Follower::opened(0);
    let mut p = SetPlayer::opened_playing_at(60_000);
    p.first_frame_ms = Some(0);
    p.busy_until_ms = 0;
    f.opened_ms = None;
    let g = GroupClock { phase: Course::Playing, position_ms: 70_000, at_ms: 0 };
    let said = run(&mut f, &mut p, &g, 3_000);
    assert_eq!(said.first(), Some(&Step::Lost), "the machine's group then waits");
    assert!(p.moves.is_empty(), "no seek while the group plays on: {:?}", p.moves);
}

#[test]
fn a_refused_move_is_not_tried_again_every_frame() {
    let mut f = Follower::opened(0);
    f.opened_ms = None;
    let reads = Reads { position_ms: 0, paused: false, buffering: false, duration_ms: None, first_frame_shown: true, seek_accuracy_ms: 0 };
    let mut tries = 0;
    for now_ms in (0..2_000).step_by(100) {
        if let Step::Move(action) = f.step(Course::Idle, 0, &reads, true, now_ms) {
            tries += 1;
            f.ran(now_ms, action, false);
        }
    }
    assert_eq!(tries, 2, "once, and again after the back-off");
}

#[test]
fn a_slow_open_is_never_paused_before_its_first_frame() {
    let mut f = Follower::opened(0);
    let mut p = SetPlayer::opened_playing_at(60_000);
    p.busy_until_ms = 15_000;
    let g = GroupClock { phase: Course::Waiting, position_ms: 60_000, at_ms: 0 };
    let mut moves_before_frame = 0;
    for _ in 0..200 {
        p.tick();
        if p.now_ms < 15_000 {
            p.first_frame_ms = None;
        }
        // The command tracker is idle through an open: no move of the group's is in flight.
        if let Step::Move(action) = f.step(g.phase, g.at(p.now_ms), &p.reads(), true, p.now_ms) {
            moves_before_frame += usize::from(p.first_frame_ms.is_none());
            p.run(action);
            f.ran(p.now_ms, action, true);
        }
    }
    assert_eq!(moves_before_frame, 0, "{:?}", p.moves);
    assert!(!p.stranded);
}

#[test]
fn every_seek_of_a_paused_group_puts_the_player_there() {
    let mut f = Follower::opened(0);
    let mut p = SetPlayer::opened_playing_at(60_000);
    let mut g = GroupClock { phase: Course::Paused, position_ms: 60_000, at_ms: 0 };
    run(&mut f, &mut p, &g, 4_000);
    for mark in [120_000, 180_000, 240_000, 300_000] {
        g = GroupClock { phase: Course::Waiting, position_ms: mark, at_ms: p.now_ms };
        run(&mut f, &mut p, &g, 5_000);
        let off = p.position_ms - mark;
        assert!((-READY_WITHIN_MS..=AHEAD_ALLOWED_MS).contains(&off), "seek to {mark}: landed {off} ms off, {:?}", p.moves);
    }
}

#[test]
fn a_start_from_behind_learns_only_the_players_own_lag() {
    let mut f = Follower::opened(0);
    f.opened_ms = None;
    let mut p = SetPlayer::opened_playing_at(59_600);
    p.first_frame_ms = Some(0);
    p.busy_until_ms = 0;
    p.paused = true;
    let g = GroupClock { phase: Course::Playing, position_ms: 60_000, at_ms: 0 };
    run(&mut f, &mut p, &g, 4_000);
    assert!((f.start_lag_ms - START_TAKES_MS).abs() <= 200, "learnt {} ms", f.start_lag_ms);
}

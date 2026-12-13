//! How the attached player follows the group's timeline, made for what the set's player can do.
//!
//! The server's group is a readiness protocol: it waits for every member to say it is ready, then
//! names a moment at which everyone starts. A member that falls behind says it is buffering, and the
//! group waits for it again. This follower keeps to that, because every correction the set's player
//! can make costs it a restart: a pause or a play reprimes its pipeline, a seek reloads it and lands
//! on the key frame before its mark, and a speed change is a full reload too (`set_play_rate`), so it
//! is never used here. So the player is put in place while the group waits, a seek aims past its mark
//! by how far the title's seeks have landed short, a player that landed ahead waits on its frame
//! for the group to reach it, and a start is made early by how long the player's starts take.
//! While the group plays, drift is left alone up to [`DRIFT_MS`]: ahead, the player waits on its
//! frame; behind, or further ahead than such a wait, the group waits for it to be put in place.

use plx_owp::party::{PlayerAction, Reads};
use plx_owp::timeline::Phase as Course;

/// How long a player that opened for the group is left to start on its own before its first frame:
/// a backend that never says it showed one (the URI engine) must not hold the group for ever.
pub(super) const FRAME_WAIT_MS: i64 = 10_000;
/// The server takes a ready member within half a second of the group (its `MaxPlaybackOffset`).
const READY_WITHIN_MS: i64 = 500;
/// How far ahead of the group a player may be put: it waits that long on its frame at the start.
const AHEAD_ALLOWED_MS: i64 = 5_000;
/// Seeks while the group waits; then the player is ready where it is, rather than holding the group.
const SEEKS_PER_WAIT: u32 = 3;
/// The furthest before its mark a seek is taken to land, and the furthest a start is made early: a
/// key frame gap, a pipeline's restart, never a stream's whole stretch without a key frame.
const WIDEST_GAP_MS: i64 = 10_000;
/// Off the group by this much while it plays, the player is corrected.
pub(super) const DRIFT_MS: i64 = 1_000;
/// A move's effect is not judged before this: the player restarts after each one.
const SETTLE_MS: i64 = 2_000;
/// A refused move is not tried again before this.
const BACKOFF_MS: i64 = 1_000;

/// What the follower wants this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Step {
    /// Nothing to do yet.
    Hold,
    Move(PlayerAction),
    /// In place while the group waits: the member can say it is ready.
    InPlace,
    /// Too far off the playing group to follow it: the group should wait for this member to be put in place.
    Lost,
}

/// The follower of one title opened in the group, from its attach.
#[derive(Debug, Clone)]
pub(super) struct Follower {
    /// Since when the player has been left to start on its own, until its first frame.
    opened_ms: Option<i64>,
    /// When the last accepted move was made.
    moved_ms: i64,
    backoff_until_ms: i64,
    /// Seeks made toward the current wait's position, and that position.
    seeks: u32,
    waiting_at: Option<i64>,
    /// The mark of the seek in flight.
    seeking: Option<i64>,
    /// How far before its mark a seek lands in this title (the key frame before it).
    lands_short_ms: i64,
    /// How long the player takes from a play to its picture moving.
    start_lag_ms: i64,
    /// A start to measure: how far ahead of the group the player was when its play was made.
    started_off_ms: Option<i64>,
    /// How far behind the group the player was taken as ready, which is not drift to correct.
    behind_ms: i64,
}

impl Follower {
    pub(super) fn opened(now_ms: i64) -> Self {
        Self {
            opened_ms: Some(now_ms),
            moved_ms: i64::MIN / 2,
            backoff_until_ms: i64::MIN,
            seeks: 0,
            waiting_at: None,
            seeking: None,
            lands_short_ms: 0,
            start_lag_ms: 0,
            started_off_ms: None,
            behind_ms: 0,
        }
    }

    /// The move for this frame, toward `target_ms`, where the group is now.
    pub(super) fn step(&mut self, phase: Course, target_ms: i64, reads: &Reads, idle: bool, now_ms: i64) -> Step {
        if let Some(since_ms) = self.opened_ms {
            // A Pause before the first Play only turns the start into a paused one, which on the set
            // never primes its lanes and never shows a frame: the player starts as it was opened. A
            // player that never says it showed a frame (the URI engine) is let go once it is past
            // loading, a slow open never.
            if !reads.first_frame_shown && (reads.buffering || now_ms - since_ms < FRAME_WAIT_MS) {
                return Step::Hold;
            }
            self.opened_ms = None;
        }
        if !idle || now_ms < self.backoff_until_ms {
            return Step::Hold;
        }
        self.landing(reads);
        match phase {
            Course::Idle if reads.paused => Step::Hold,
            Course::Idle => Step::Move(PlayerAction::Pause),
            Course::Waiting | Course::Paused => self.placed(target_ms, reads),
            Course::Playing => self.playing(target_ms, reads, now_ms),
        }
    }

    /// Whether the player is still restarting after the last move, when its stalls are its own doing.
    pub(super) fn settling(&self, now_ms: i64) -> bool {
        now_ms - self.moved_ms < SETTLE_MS
    }

    /// How a move went.
    pub(super) fn ran(&mut self, now_ms: i64, action: PlayerAction, taken: bool) {
        if !taken {
            self.backoff_until_ms = now_ms + BACKOFF_MS;
            self.started_off_ms = None;
            return;
        }
        self.moved_ms = now_ms;
        if let PlayerAction::Seek { position_ms } = action {
            self.seeking = Some(position_ms);
        }
    }

    /// A seek that has landed says how far short this title's seeks land.
    fn landing(&mut self, reads: &Reads) {
        if reads.buffering {
            return;
        }
        if let Some(mark) = self.seeking.take() {
            let short = (mark - reads.position_ms).clamp(0, WIDEST_GAP_MS);
            self.lands_short_ms = self.lands_short_ms.max(short);
        }
    }

    /// The group waits or is paused: the player paused at its moment, or ahead of it.
    fn placed(&mut self, target_ms: i64, reads: &Reads) -> Step {
        self.started_off_ms = None;
        if self.waiting_at.replace(target_ms) != Some(target_ms) {
            // A new wait: a seek, a pause or a stall somewhere else.
            self.seeks = 0;
        }
        if !reads.paused {
            return Step::Move(PlayerAction::Pause);
        }
        if reads.buffering {
            return Step::Hold;
        }
        let off_ms = reads.position_ms - target_ms;
        if (-READY_WITHIN_MS..=AHEAD_ALLOWED_MS).contains(&off_ms) || self.seeks >= SEEKS_PER_WAIT {
            self.behind_ms = (-off_ms).max(0);
            return Step::InPlace;
        }
        self.seeks += 1;
        Step::Move(PlayerAction::Seek { position_ms: target_ms + self.lands_short_ms.max(reads.seek_accuracy_ms) })
    }

    /// The group plays: start when it reaches the player's frame, and correct only real drift.
    fn playing(&mut self, target_ms: i64, reads: &Reads, now_ms: i64) -> Step {
        self.waiting_at = None;
        let off_ms = reads.position_ms - target_ms;
        if off_ms > AHEAD_ALLOWED_MS {
            // Further ahead than a wait on its frame: put in place while the group waits.
            return Step::Lost;
        }
        if reads.paused {
            // Ahead, the group reaches this frame later; the play goes early by the player's start.
            if off_ms > self.start_lag_ms {
                return Step::Hold;
            }
            self.started_off_ms = Some(off_ms);
            return Step::Move(PlayerAction::Play);
        }
        if reads.buffering || now_ms - self.moved_ms < SETTLE_MS {
            return Step::Hold;
        }
        if let Some(at_play_ms) = self.started_off_ms.take() {
            // The first settled read after a play: what the player lost on the group since is how
            // late its picture moved, the next start's lead.
            self.start_lag_ms = (at_play_ms - off_ms).clamp(0, WIDEST_GAP_MS);
        }
        if off_ms > DRIFT_MS {
            Step::Move(PlayerAction::Pause)
        } else if -off_ms > DRIFT_MS + self.behind_ms {
            self.behind_ms = 0;
            Step::Lost
        } else {
            Step::Hold
        }
    }
}

#[cfg(test)]
#[path = "follower_tests.rs"]
mod tests;

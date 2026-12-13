#![deny(clippy::wildcard_enum_match_arm)]

use super::watch_party_tracker::COMMAND_LIMIT_MS;

pub(crate) const SEEK_ACCURACY_LIMIT_MS: i64 = 15_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeekState {
    Idle,
    Running { cmd: u64, since_ms: i64, target_ms: i64, seeks_abandoned: u32 },
    Landed { cmd: u64, target_ms: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeekEvent {
    Started { cmd: u64, now_ms: i64, target_ms: i64, seeks_abandoned: u32 },
    Done { cmd: u64, now_ms: i64, shown_at_ms: Option<i64> },
    Observed { shown_at_ms: Option<i64>, seeks_abandoned: u32 },
    Detached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeekEffect {
    Landed { cmd: u64, took_ms: i64 },
    Missed { cmd: u64, off_ms: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SeekLanding {
    state: SeekState,
    accuracy_ms: i64,
}

impl SeekLanding {
    pub(crate) fn new() -> SeekLanding {
        SeekLanding { state: SeekState::Idle, accuracy_ms: 0 }
    }

    pub(crate) fn step(&mut self, event: SeekEvent, effects: &mut Vec<SeekEffect>) {
        self.transition(event, effects);
    }

    pub(crate) fn accuracy_ms(&self) -> i64 {
        self.accuracy_ms
    }

    fn transition(&mut self, event: SeekEvent, effects: &mut Vec<SeekEffect>) {
        match (event, self.state) {
            (SeekEvent::Started { cmd, now_ms, target_ms, seeks_abandoned }, SeekState::Idle | SeekState::Running { .. } | SeekState::Landed { .. }) => {
                self.state = SeekState::Running { cmd, since_ms: now_ms, target_ms, seeks_abandoned };
            }
            (SeekEvent::Done { cmd, now_ms, shown_at_ms }, SeekState::Running { cmd: running, since_ms, target_ms, .. }) if cmd == running => {
                let took_ms = now_ms - since_ms;
                if took_ms >= COMMAND_LIMIT_MS {
                    self.state = SeekState::Idle;
                    return;
                }
                effects.push(SeekEffect::Landed { cmd, took_ms });
                self.state = SeekState::Landed { cmd, target_ms };
                if let Some(position_ms) = shown_at_ms {
                    let off_ms = off_by(target_ms, position_ms);
                    self.accuracy_ms = widest(self.accuracy_ms, off_ms);
                    self.state = SeekState::Idle;
                    effects.push(SeekEffect::Missed { cmd, off_ms });
                }
            }
            (SeekEvent::Observed { seeks_abandoned, .. }, SeekState::Running { seeks_abandoned: at_start, .. }) if seeks_abandoned != at_start => {
                self.state = SeekState::Idle;
            }
            (SeekEvent::Observed { shown_at_ms: Some(position_ms), .. }, SeekState::Landed { cmd, target_ms }) => {
                let off_ms = off_by(target_ms, position_ms);
                self.accuracy_ms = widest(self.accuracy_ms, off_ms);
                self.state = SeekState::Idle;
                effects.push(SeekEffect::Missed { cmd, off_ms });
            }
            (SeekEvent::Detached, SeekState::Idle | SeekState::Running { .. } | SeekState::Landed { .. }) => {
                self.state = SeekState::Idle;
                self.accuracy_ms = 0;
            }
            (SeekEvent::Done { .. }, SeekState::Idle | SeekState::Running { .. } | SeekState::Landed { .. })
            | (SeekEvent::Observed { .. }, SeekState::Idle | SeekState::Running { .. } | SeekState::Landed { .. }) => {}
        }
    }

}

impl Default for SeekLanding {
    fn default() -> SeekLanding {
        SeekLanding::new()
    }
}

fn off_by(target_ms: i64, position_ms: i64) -> i64 {
    position_ms.saturating_sub(target_ms).saturating_abs()
}

fn widest(accuracy_ms: i64, off_ms: i64) -> i64 {
    accuracy_ms.max(off_ms.min(SEEK_ACCURACY_LIMIT_MS))
}

#[cfg(test)]
#[path = "watch_party_seek_tests.rs"]
mod tests;

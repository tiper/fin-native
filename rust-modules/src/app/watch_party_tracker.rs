#![deny(clippy::wildcard_enum_match_arm)]

pub(crate) const COMMAND_LIMIT_MS: i64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expect {
    Unpaused,
    Paused,
    Settled,
    Rate(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Progress {
    pub settled: bool,
    pub paused: bool,
    pub rate_permille: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackerState {
    Idle,
    Running { cmd: u64, expect: Expect, since_ms: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackerEvent {
    Started { cmd: u64, expect: Expect, now_ms: i64 },
    Observed { now_ms: i64, progress: Progress },
    Detached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackerEffect {
    Done { cmd: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CommandTracker {
    state: TrackerState,
}

impl CommandTracker {
    pub(crate) fn new() -> CommandTracker {
        CommandTracker { state: TrackerState::Idle }
    }

    pub(crate) fn step(&mut self, event: TrackerEvent, effects: &mut Vec<TrackerEffect>) {
        self.transition(event, effects);
    }

    pub(crate) fn running(&self) -> Option<u64> {
        match self.state {
            TrackerState::Running { cmd, .. } => Some(cmd),
            TrackerState::Idle => None,
        }
    }

    fn transition(&mut self, event: TrackerEvent, effects: &mut Vec<TrackerEffect>) {
        match (event, self.state) {
            (TrackerEvent::Started { cmd, expect, now_ms }, TrackerState::Idle) => {
                self.state = TrackerState::Running { cmd, expect, since_ms: now_ms };
            }
            (TrackerEvent::Started { cmd, expect, now_ms }, TrackerState::Running { cmd: earlier, .. }) => {
                effects.push(TrackerEffect::Done { cmd: earlier });
                self.state = TrackerState::Running { cmd, expect, since_ms: now_ms };
            }
            (TrackerEvent::Observed { now_ms, progress }, TrackerState::Running { cmd, expect, since_ms }) => {
                if confirmed(expect, progress) || now_ms - since_ms >= COMMAND_LIMIT_MS {
                    effects.push(TrackerEffect::Done { cmd });
                    self.state = TrackerState::Idle;
                }
            }
            (TrackerEvent::Detached, TrackerState::Running { cmd, .. }) => {
                effects.push(TrackerEffect::Done { cmd });
                self.state = TrackerState::Idle;
            }
            (TrackerEvent::Observed { .. } | TrackerEvent::Detached, TrackerState::Idle) => {}
        }
    }
}

impl Default for CommandTracker {
    fn default() -> CommandTracker {
        CommandTracker::new()
    }
}

fn confirmed(expect: Expect, progress: Progress) -> bool {
    match expect {
        Expect::Unpaused => !progress.paused,
        Expect::Paused => progress.paused,
        Expect::Settled => progress.settled,
        Expect::Rate(permille) => progress.settled && progress.rate_permille == Some(permille),
    }
}

#[cfg(test)]
#[path = "watch_party_tracker_tests.rs"]
mod tests;

//! Pure per-server Live TV presence state machine.
//!
//! Tracks whether a server is visible as a Live TV provider (from per-profile Frame-0 seed or
//! live discovery), keeping presence stable across partial scans, retokens, re-points, and
//! transient network failures until a complete discovery or revocation settles it.
#![deny(clippy::wildcard_enum_match_arm)]

/// Current presence belief for a single registered server slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Unknown,
    Seeded { channels: u32 },
    Partial { channels: u32 },
    Absent,
    Present { channels: u32 },
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Unknown => "unknown",
            State::Seeded { .. } => "seeded",
            State::Partial { .. } => "partial",
            State::Absent => "absent",
            State::Present { .. } => "present",
        }
    }
}

/// Inputs driving [`LiveTvPresence::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceEvent {
    Seed(u32),
    Discovered { channels: u32, complete: bool },
    TransientFailure,
    Revoked,
}

/// Typed effects emitted by [`LiveTvPresence::step`] (executed by the store/app boundary).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceEffect {
    Transitioned { from: State, to: State, cause: &'static str },
}

/// Sans-IO machine governing Live TV presence per registered server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveTvPresence {
    state: State,
}

impl Default for LiveTvPresence {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTvPresence {
    pub fn new() -> Self {
        Self { state: State::Unknown }
    }

    pub fn step(&mut self, event: PresenceEvent) -> Vec<PresenceEffect> {
        let mut fx = Vec::new();
        self.transition(event, &mut fx);
        fx
    }

    pub fn visible_channels(&self) -> Option<u32> {
        match self.state {
            State::Seeded { channels } | State::Partial { channels } | State::Present { channels } => {
                Some(channels)
            }
            State::Unknown | State::Absent => None,
        }
    }

    pub fn definitive_channels(&self) -> Option<u32> {
        match self.state {
            State::Present { channels } => Some(channels),
            State::Absent => Some(0),
            State::Unknown | State::Seeded { .. } | State::Partial { .. } => None,
        }
    }

    #[cfg(test)]
    pub fn state(&self) -> State {
        self.state
    }

    fn transition(&mut self, event: PresenceEvent, fx: &mut Vec<PresenceEffect>) {
        let prev = self.state;
        match event {
            PresenceEvent::Seed(channels) => match prev {
                State::Unknown if channels > 0 => {
                    let next = State::Seeded { channels };
                    self.state = next;
                    fx.push(PresenceEffect::Transitioned { from: prev, to: next, cause: "seed" });
                }
                State::Unknown
                | State::Seeded { .. }
                | State::Partial { .. }
                | State::Absent
                | State::Present { .. } => {}
            },
            PresenceEvent::Discovered { channels, complete: true } => {
                if channels > 0 {
                    let next = State::Present { channels };
                    if prev != next {
                        self.state = next;
                        fx.push(PresenceEffect::Transitioned {
                            from: prev,
                            to: next,
                            cause: "discovered",
                        });
                    }
                } else {
                    let next = State::Absent;
                    if prev != next {
                        self.state = next;
                        fx.push(PresenceEffect::Transitioned {
                            from: prev,
                            to: next,
                            cause: "discovered_empty",
                        });
                    }
                }
            }
            PresenceEvent::Discovered { channels, complete: false } => {
                if channels > 0 {
                    match prev {
                        State::Unknown | State::Absent => {
                            let next = State::Partial { channels };
                            self.state = next;
                            fx.push(PresenceEffect::Transitioned {
                                from: prev,
                                to: next,
                                cause: "partial",
                            });
                        }
                        State::Partial { channels: old } if old != channels => {
                            let next = State::Partial { channels };
                            self.state = next;
                            fx.push(PresenceEffect::Transitioned {
                                from: prev,
                                to: next,
                                cause: "partial",
                            });
                        }
                        State::Seeded { channels: old } => {
                            let merged = old.max(channels);
                            if merged != old {
                                let next = State::Seeded { channels: merged };
                                self.state = next;
                                fx.push(PresenceEffect::Transitioned {
                                    from: prev,
                                    to: next,
                                    cause: "partial_seed_merge",
                                });
                            }
                        }
                        State::Present { channels: old } => {
                            let merged = old.max(channels);
                            if merged != old {
                                let next = State::Present { channels: merged };
                                self.state = next;
                                fx.push(PresenceEffect::Transitioned {
                                    from: prev,
                                    to: next,
                                    cause: "partial_present_merge",
                                });
                            }
                        }
                        State::Partial { .. } => {}
                    }
                }
            }
            PresenceEvent::TransientFailure => match prev {
                State::Unknown
                | State::Seeded { .. }
                | State::Partial { .. }
                | State::Absent
                | State::Present { .. } => {}
            },
            PresenceEvent::Revoked => match prev {
                State::Unknown => {}
                State::Seeded { .. }
                | State::Partial { .. }
                | State::Absent
                | State::Present { .. } => {
                    self.state = State::Unknown;
                    fx.push(PresenceEffect::Transitioned {
                        from: prev,
                        to: State::Unknown,
                        cause: "revoked",
                    });
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_from_unknown_only_when_nonzero_and_leaves_definitive_none() {
        let mut m = LiveTvPresence::new();
        assert_eq!(m.state(), State::Unknown);
        assert_eq!(m.visible_channels(), None);
        assert_eq!(m.definitive_channels(), None);

        assert!(m.step(PresenceEvent::Seed(0)).is_empty());
        assert_eq!(m.state(), State::Unknown);

        let fx = m.step(PresenceEvent::Seed(12));
        assert_eq!(
            fx,
            vec![PresenceEffect::Transitioned {
                from: State::Unknown,
                to: State::Seeded { channels: 12 },
                cause: "seed"
            }]
        );
        assert_eq!(m.visible_channels(), Some(12));
        assert_eq!(m.definitive_channels(), None);

        // Idempotent / live truth always beats cache.
        assert!(m.step(PresenceEvent::Seed(99)).is_empty());
        assert_eq!(m.visible_channels(), Some(12));

        let mut absent = LiveTvPresence::new();
        absent.step(PresenceEvent::Discovered { channels: 0, complete: true });
        assert!(absent.step(PresenceEvent::Seed(12)).is_empty(), "Seed must never override Absent");
        assert_eq!(absent.state(), State::Absent);

        let mut present = LiveTvPresence::new();
        present.step(PresenceEvent::Discovered { channels: 5, complete: true });
        assert!(present.step(PresenceEvent::Seed(99)).is_empty(), "Seed must never override Present");
        assert_eq!(present.visible_channels(), Some(5));
    }

    #[test]
    fn complete_discovery_transitions_definitive_and_deduplicates_unchanged() {
        let mut m = LiveTvPresence::new();
        m.step(PresenceEvent::Seed(12));

        let fx = m.step(PresenceEvent::Discovered { channels: 14, complete: true });
        assert_eq!(
            fx,
            vec![PresenceEffect::Transitioned {
                from: State::Seeded { channels: 12 },
                to: State::Present { channels: 14 },
                cause: "discovered",
            }]
        );
        assert_eq!(m.visible_channels(), Some(14));
        assert_eq!(m.definitive_channels(), Some(14));

        // Same complete count emits nothing.
        assert!(m.step(PresenceEvent::Discovered { channels: 14, complete: true }).is_empty());

        // Complete 0 -> Absent (definitive 0).
        let fx = m.step(PresenceEvent::Discovered { channels: 0, complete: true });
        assert_eq!(
            fx,
            vec![PresenceEffect::Transitioned {
                from: State::Present { channels: 14 },
                to: State::Absent,
                cause: "discovered_empty",
            }]
        );
        assert_eq!(m.visible_channels(), None);
        assert_eq!(m.definitive_channels(), Some(0));
        assert!(m.step(PresenceEvent::Discovered { channels: 0, complete: true }).is_empty());
    }

    #[test]
    fn partial_discovery_and_transient_failures_never_drop_presence_or_set_definitive() {
        let mut m = LiveTvPresence::new();
        let fx = m.step(PresenceEvent::Discovered { channels: 4, complete: false });
        assert_eq!(m.state(), State::Partial { channels: 4 });
        assert_eq!(m.visible_channels(), Some(4));
        assert_eq!(m.definitive_channels(), None);
        assert_eq!(
            fx,
            vec![PresenceEffect::Transitioned {
                from: State::Unknown,
                to: State::Partial { channels: 4 },
                cause: "partial",
            }]
        );

        // Partial 0 keeps Partial(4), Seeded, and Present intact.
        assert!(m.step(PresenceEvent::Discovered { channels: 0, complete: false }).is_empty());
        assert!(m.step(PresenceEvent::TransientFailure).is_empty());
        assert_eq!(m.visible_channels(), Some(4));
        assert_eq!(m.definitive_channels(), None);

        // Partial growth updates Partial(6).
        let fx = m.step(PresenceEvent::Discovered { channels: 6, complete: false });
        assert_eq!(m.state(), State::Partial { channels: 6 });
        assert_eq!(fx.len(), 1);
        assert_eq!(m.definitive_channels(), None);

        // Seeded + partial growth preserves Seeded without definitive presence.
        let mut seeded = LiveTvPresence::new();
        seeded.step(PresenceEvent::Seed(10));
        assert!(seeded.step(PresenceEvent::Discovered { channels: 0, complete: false }).is_empty());
        assert!(seeded.step(PresenceEvent::TransientFailure).is_empty());
        assert_eq!(seeded.state(), State::Seeded { channels: 10 });
        seeded.step(PresenceEvent::Discovered { channels: 15, complete: false });
        assert_eq!(seeded.state(), State::Seeded { channels: 15 });
        assert_eq!(seeded.definitive_channels(), None);
    }

    #[test]
    fn revocation_resets_every_non_unknown_state_without_persisting() {
        for initial in [
            State::Seeded { channels: 3 },
            State::Partial { channels: 4 },
            State::Absent,
            State::Present { channels: 7 },
        ] {
            let mut m = LiveTvPresence::new();
            match initial {
                State::Seeded { channels } => { m.step(PresenceEvent::Seed(channels)); }
                State::Partial { channels } => { m.step(PresenceEvent::Discovered { channels, complete: false }); }
                State::Absent => { m.step(PresenceEvent::Discovered { channels: 0, complete: true }); }
                State::Present { channels } => { m.step(PresenceEvent::Discovered { channels, complete: true }); }
                State::Unknown => unreachable!(),
            }
            let fx = m.step(PresenceEvent::Revoked);
            assert_eq!(
                fx,
                vec![PresenceEffect::Transitioned { from: initial, to: State::Unknown, cause: "revoked" }]
            );
            assert_eq!(m.state(), State::Unknown);
            assert!(m.step(PresenceEvent::Revoked).is_empty());
        }
    }
}

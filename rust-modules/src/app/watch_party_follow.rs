#![deny(clippy::wildcard_enum_match_arm)]

#[derive(Debug, Clone, PartialEq, Eq)]
enum FollowState {
    Outside,
    Epoch { epoch: i64, chosen: Option<String>, loading: bool },
    Cleared { epoch: i64, reference: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FollowEvent {
    Room { epoch: i64, media: bool, choice: Option<String>, guest: bool, on_choice: bool, on_chosen: bool, showing: bool },
    Outside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FollowEffect {
    Open,
    Exit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomFollow {
    state: FollowState,
}

impl RoomFollow {
    pub(crate) fn new() -> RoomFollow {
        RoomFollow { state: FollowState::Outside }
    }

    pub(crate) fn step(&mut self, event: FollowEvent, effects: &mut Vec<FollowEffect>) {
        self.transition(event, effects);
    }

    pub(crate) fn chosen(&self) -> Option<&str> {
        match &self.state {
            FollowState::Epoch { chosen, .. } => chosen.as_deref(),
            FollowState::Cleared { reference, .. } => Some(reference),
            FollowState::Outside => None,
        }
    }

    fn transition(&mut self, event: FollowEvent, effects: &mut Vec<FollowEffect>) {
        match event {
            FollowEvent::Outside => self.state = FollowState::Outside,
            FollowEvent::Room { epoch, media, choice, guest, on_choice, on_chosen, showing } => {
                let (kept, loading) = match &self.state {
                    FollowState::Epoch { epoch: seen, chosen, loading } if *seen == epoch => (chosen.clone(), *loading && !on_chosen),
                    FollowState::Cleared { epoch: seen, .. } if *seen == epoch => {
                        if !showing {
                            return;
                        }
                        if guest && on_chosen {
                            effects.push(FollowEffect::Exit);
                        }
                        (None, false)
                    }
                    FollowState::Epoch { chosen: Some(reference), loading, .. } if guest && !media => {
                        if on_chosen {
                            effects.push(FollowEffect::Exit);
                        } else if *loading {
                            self.state = FollowState::Cleared { epoch, reference: reference.clone() };
                            return;
                        }
                        (None, false)
                    }
                    FollowState::Epoch { .. } | FollowState::Cleared { .. } | FollowState::Outside => (None, false),
                };
                let fresh = choice.filter(|choice| kept.as_ref() != Some(choice));
                let open = fresh.is_some() && guest && !on_choice;
                if open {
                    effects.push(FollowEffect::Open);
                }
                let loading = if fresh.is_some() { open } else { loading };
                self.state = FollowState::Epoch { epoch, chosen: fresh.or(kept), loading };
            }
        }
    }
}

impl Default for RoomFollow {
    fn default() -> RoomFollow {
        RoomFollow::new()
    }
}

#[cfg(test)]
#[path = "watch_party_follow_tests.rs"]
mod tests;

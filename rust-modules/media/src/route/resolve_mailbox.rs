//! Sans-IO single-writer state machine owning the playback resolve generation,
//! pending landing slot, attached resume point, and retiring hero preview fence.
//!
//! Driven by `super::decision`: every superseding resolve or cancellation from
//! `Landed` returns the displaced `Plan` via [`MailboxFx::RetirePlan`] so its
//! PMS resources are always closed, and every cancelled/stopped preview arms a
//! targeted wait for the next viewer playback resolve.
#![deny(clippy::wildcard_enum_match_arm)]

use super::decision::CandidatePurpose;
use super::plan::Plan;

pub(super) struct PlayLanding {
    pub(super) gen: u32,
    pub(super) trace_generation: u32,
    /// Desired route contract captured before `ResolveEnv` was projected on the main thread.
    pub(super) contract_revision: u64,
    pub(super) candidate_purpose: CandidatePurpose,
    pub(super) plan: Plan,
    pub(super) rk: String,
}

enum MailboxState {
    Idle,
    Resolving {
        gen: u32,
        resume_ns: Option<i64>,
        is_preview: bool,
    },
    Landed {
        landing: PlayLanding,
        resume_ns: Option<i64>,
        is_preview: bool,
    },
}

pub(super) enum MailboxInput {
    BeginResolve {
        is_preview: bool,
        resume_ns: Option<i64>,
    },
    SpawnFailed {
        gen: u32,
    },
    Publish {
        landing: PlayLanding,
    },
    Cancel,
    NotePreviewStopping,
    ArmResume {
        resume_ns: i64,
    },
    TakeLanding,
}

pub(super) enum MailboxFx {
    Accepted {
        gen: u32,
        wait_preview: bool,
    },
    RetirePlan(Plan),
    DeliverLanding {
        landing: PlayLanding,
        resume_ns: i64,
    },
    ResumeArmed(bool),
}

pub(super) struct ResolveMailbox {
    state: MailboxState,
    current_gen: u32,
    retiring_preview: bool,
}

impl ResolveMailbox {
    pub(super) fn new() -> Self {
        Self {
            state: MailboxState::Idle,
            current_gen: 0,
            retiring_preview: false,
        }
    }

    pub(super) fn busy(&self) -> bool {
        match self.state {
            MailboxState::Idle => false,
            MailboxState::Resolving { .. } | MailboxState::Landed { .. } => true,
        }
    }

    pub(super) fn current_gen(&self) -> u32 {
        self.current_gen
    }

    pub(super) fn is_current_gen(&self, gen: u32) -> bool {
        self.current_gen == gen
    }

    #[cfg(test)]
    pub(super) fn has_resume(&self) -> bool {
        match &self.state {
            MailboxState::Resolving { resume_ns, .. }
            | MailboxState::Landed { resume_ns, .. } => resume_ns.is_some(),
            MailboxState::Idle => false,
        }
    }

    #[cfg(test)]
    pub(super) fn peek_landing_mut(&mut self) -> Option<&mut PlayLanding> {
        match &mut self.state {
            MailboxState::Landed { landing, .. } => Some(landing),
            MailboxState::Idle | MailboxState::Resolving { .. } => None,
        }
    }

    pub(super) fn step(&mut self, ev: MailboxInput) -> Vec<MailboxFx> {
        let mut fx = Vec::new();
        self.transition(ev, &mut fx);
        fx
    }

    fn transition(&mut self, ev: MailboxInput, fx: &mut Vec<MailboxFx>) {
        match ev {
            MailboxInput::BeginResolve {
                is_preview,
                resume_ns,
            } => {
                self.current_gen = self.current_gen.wrapping_add(1);
                let prev_preview = match std::mem::replace(&mut self.state, MailboxState::Idle) {
                    MailboxState::Idle => false,
                    MailboxState::Resolving { is_preview: was_preview, .. } => was_preview,
                    MailboxState::Landed {
                        landing,
                        is_preview: was_preview,
                        ..
                    } => {
                        fx.push(MailboxFx::RetirePlan(landing.plan));
                        was_preview
                    }
                };
                if prev_preview {
                    self.retiring_preview = true;
                }
                let wait_preview = if !is_preview {
                    let wait = self.retiring_preview;
                    self.retiring_preview = false;
                    wait
                } else {
                    false
                };
                self.state = MailboxState::Resolving {
                    gen: self.current_gen,
                    resume_ns: resume_ns.filter(|ns| *ns > 0),
                    is_preview,
                };
                fx.push(MailboxFx::Accepted {
                    gen: self.current_gen,
                    wait_preview,
                });
            }
            MailboxInput::SpawnFailed { gen } => {
                match std::mem::replace(&mut self.state, MailboxState::Idle) {
                    MailboxState::Idle => {}
                    MailboxState::Resolving { gen: active, .. } if active == gen => {}
                    other @ (MailboxState::Resolving { .. } | MailboxState::Landed { .. }) => {
                        self.state = other;
                    }
                }
            }
            MailboxInput::Publish { landing } => {
                match std::mem::replace(&mut self.state, MailboxState::Idle) {
                    MailboxState::Resolving {
                        gen,
                        resume_ns,
                        is_preview,
                    } if gen == landing.gen => {
                        self.state = MailboxState::Landed {
                            landing,
                            resume_ns,
                            is_preview,
                        };
                    }
                    other @ (MailboxState::Idle
                    | MailboxState::Resolving { .. }
                    | MailboxState::Landed { .. }) => {
                        self.state = other;
                        fx.push(MailboxFx::RetirePlan(landing.plan));
                    }
                }
            }
            MailboxInput::Cancel => {
                self.current_gen = self.current_gen.wrapping_add(1);
                match std::mem::replace(&mut self.state, MailboxState::Idle) {
                    MailboxState::Idle => {}
                    MailboxState::Resolving { is_preview, .. } => {
                        if is_preview {
                            self.retiring_preview = true;
                        }
                    }
                    MailboxState::Landed {
                        landing,
                        is_preview,
                        ..
                    } => {
                        if is_preview {
                            self.retiring_preview = true;
                        }
                        fx.push(MailboxFx::RetirePlan(landing.plan));
                    }
                }
            }
            MailboxInput::NotePreviewStopping => {
                self.retiring_preview = true;
            }
            MailboxInput::ArmResume { resume_ns } => {
                if resume_ns <= 0 {
                    fx.push(MailboxFx::ResumeArmed(false));
                    return;
                }
                match std::mem::replace(&mut self.state, MailboxState::Idle) {
                    MailboxState::Idle => fx.push(MailboxFx::ResumeArmed(false)),
                    MailboxState::Resolving {
                        gen, is_preview, ..
                    } => {
                        self.state = MailboxState::Resolving {
                            gen,
                            resume_ns: Some(resume_ns),
                            is_preview,
                        };
                        fx.push(MailboxFx::ResumeArmed(true));
                    }
                    MailboxState::Landed {
                        landing,
                        is_preview,
                        ..
                    } => {
                        self.state = MailboxState::Landed {
                            landing,
                            resume_ns: Some(resume_ns),
                            is_preview,
                        };
                        fx.push(MailboxFx::ResumeArmed(true));
                    }
                }
            }
            MailboxInput::TakeLanding => {
                match std::mem::replace(&mut self.state, MailboxState::Idle) {
                    MailboxState::Landed {
                        landing, resume_ns, ..
                    } => {
                        fx.push(MailboxFx::DeliverLanding {
                            landing,
                            resume_ns: resume_ns.unwrap_or(0),
                        });
                    }
                    other @ (MailboxState::Idle | MailboxState::Resolving { .. }) => {
                        self.state = other;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_landing(gen: u32, sess: &str, rk: &str) -> PlayLanding {
        PlayLanding {
            gen,
            trace_generation: 0,
            contract_revision: 1,
            candidate_purpose: CandidatePurpose::NewCandidate,
            plan: Plan {
                sess: sess.to_owned(),
                ..Default::default()
            },
            rk: rk.to_owned(),
        }
    }

    #[test]
    fn displacing_an_unconsumed_landing_emits_retire_plan() {
        let mut m = ResolveMailbox::new();
        assert!(!m.busy());

        let fx = m.step(MailboxInput::BeginResolve {
            is_preview: false,
            resume_ns: None,
        });
        let [MailboxFx::Accepted { gen: g1, wait_preview }] = fx.as_slice() else {
            panic!("expected Accepted")
        };
        assert!(!wait_preview);
        assert!(m.busy());

        assert!(m
            .step(MailboxInput::Publish {
                landing: test_landing(*g1, "sess-1", "rk-1"),
            })
            .is_empty());
        assert!(m.busy());

        // Superseding Play while Landed MUST retire the unconsumed landing's plan.
        let fx2 = m.step(MailboxInput::BeginResolve {
            is_preview: false,
            resume_ns: None,
        });
        assert_eq!(fx2.len(), 2);
        assert!(matches!(&fx2[0], MailboxFx::RetirePlan(p) if p.sess == "sess-1"));
        assert!(matches!(
            &fx2[1],
            MailboxFx::Accepted { gen: g2, wait_preview: false } if *g2 > *g1
        ));
    }

    #[test]
    fn cancelling_or_displacing_a_preview_arms_fence_for_next_feature_resolve() {
        let mut m = ResolveMailbox::new();

        // 1. Halted while Resolving.
        let fx = m.step(MailboxInput::BeginResolve {
            is_preview: true,
            resume_ns: None,
        });
        let [MailboxFx::Accepted { gen: g1, wait_preview: false }] = fx.as_slice() else {
            panic!()
        };
        assert!(m.step(MailboxInput::Cancel).is_empty());
        assert!(!m.busy());
        assert!(m.current_gen() > *g1);

        // Next non-preview resolve consumes the fence once.
        let fx = m.step(MailboxInput::BeginResolve {
            is_preview: false,
            resume_ns: None,
        });
        assert!(matches!(
            fx.as_slice(),
            [MailboxFx::Accepted { wait_preview: true, .. }]
        ));
        let fx = m.step(MailboxInput::BeginResolve {
            is_preview: false,
            resume_ns: None,
        });
        assert!(matches!(
            fx.as_slice(),
            [MailboxFx::Accepted { wait_preview: false, .. }]
        ));

        // 2. Preview already Landed when displaced/cancelled -> retires plan AND arms fence.
        let fx = m.step(MailboxInput::BeginResolve {
            is_preview: true,
            resume_ns: None,
        });
        let [MailboxFx::Accepted { gen: gp, .. }] = fx.as_slice() else {
            panic!()
        };
        m.step(MailboxInput::Publish {
            landing: test_landing(*gp, "prev-sess", "prev-rk"),
        });
        let fx_cancel = m.step(MailboxInput::Cancel);
        assert!(matches!(
            fx_cancel.as_slice(),
            [MailboxFx::RetirePlan(p)] if p.sess == "prev-sess"
        ));
        let fx_feature = m.step(MailboxInput::BeginResolve {
            is_preview: false,
            resume_ns: None,
        });
        assert!(matches!(
            fx_feature.as_slice(),
            [MailboxFx::Accepted { wait_preview: true, .. }]
        ));

        // 3. Playing preview stopping also arms the fence.
        assert!(m.step(MailboxInput::NotePreviewStopping).is_empty());
        let fx_next = m.step(MailboxInput::BeginResolve {
            is_preview: false,
            resume_ns: None,
        });
        assert!(matches!(
            fx_next.as_slice(),
            [MailboxFx::Accepted { wait_preview: true, .. }]
        ));
    }

    #[test]
    fn stale_publish_retires_plan_and_resume_stays_generation_bound() {
        let mut m = ResolveMailbox::new();

        // Arming resume while Idle is refused.
        assert!(matches!(
            m.step(MailboxInput::ArmResume { resume_ns: 90_000 }).as_slice(),
            [MailboxFx::ResumeArmed(false)]
        ));

        let fx = m.step(MailboxInput::BeginResolve {
            is_preview: false,
            resume_ns: None,
        });
        let [MailboxFx::Accepted { gen: g1, .. }] = fx.as_slice() else {
            panic!()
        };
        assert!(matches!(
            m.step(MailboxInput::ArmResume { resume_ns: 3_600_000_000_000 }).as_slice(),
            [MailboxFx::ResumeArmed(true)]
        ));

        // Cancel drops the resume and bumps gen.
        m.step(MailboxInput::Cancel);
        assert!(m.current_gen() > *g1);
        assert!(!m.busy());

        // Stale publish for g1 is retired immediately.
        let fx_stale = m.step(MailboxInput::Publish {
            landing: test_landing(*g1, "stale-sess", "rk"),
        });
        assert!(matches!(
            fx_stale.as_slice(),
            [MailboxFx::RetirePlan(p)] if p.sess == "stale-sess"
        ));

        // Fresh resolve without resume receives resume_ns == 0 on TakeLanding.
        let fx2 = m.step(MailboxInput::BeginResolve {
            is_preview: false,
            resume_ns: None,
        });
        let [MailboxFx::Accepted { gen: g2, .. }] = fx2.as_slice() else {
            panic!()
        };
        m.step(MailboxInput::Publish {
            landing: test_landing(*g2, "fresh-sess", "rk"),
        });
        let delivered = m.step(MailboxInput::TakeLanding);
        assert!(matches!(
            delivered.as_slice(),
            [MailboxFx::DeliverLanding { landing, resume_ns: 0 }] if landing.plan.sess == "fresh-sess"
        ));
        assert!(!m.busy());
    }
}

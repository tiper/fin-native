//! Pure receiver passthrough admission, planning, watch-status classification, and
//! single-writer session lifecycle machine ([`ReceiverMachine`]).
//!
//! No IO, no globals, no `cfg(test)` forks: the resolve worker supplies the initial
//! `WatchStart` answer (and HBR lease/seam probe result) and the pump supplies each
//! `WatchStatus` poll; this module decides `ReceiverAdmission`, `ReceiverAudioPlan`,
//! withdrawal/downgrade transitions, and [`ReceiverEffect::StopWatch`] effects once.
#![deny(clippy::wildcard_enum_match_arm)]

use plx_os::devcaps::{ReceiverAdmission, AUDIO_RATE_CEILING, DTS_HD_CHANNELS};
use plx_os::tv::sound::{arc_output, receiver_output, ReceiverOffer, WatchStart, WatchStatus};
use plx_playback_contract::feed::ReceiverAudioPlan;
use plx_playback_contract::RATE_NORMAL;
use plx_plex::plex::session::{DirectPlayMode, PlaybackQuality, ReceiverAudio, UriEngine};

/// Press-time gates that must all hold before starting the sound-output watch or admitting
/// receiver passthrough on `Caps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdmissionGates {
    pub pref: ReceiverAudio,
    pub offer: ReceiverOffer,
    pub uri_engine: UriEngine,
    pub feed_original_eligible: bool,
    pub is_live: bool,
    pub is_preview: bool,
    pub direct_play_mode: DirectPlayMode,
    pub quality: PlaybackQuality,
    pub rate_permille: i32,
    /// Resolve-time IO result: `/dev/earc_route` validated (and `es_*` not wrong) AND
    /// `KADP_AUDIO_FeedRenderer` seam resolved `libkadaptor.so.2`.
    pub hbr_ready: bool,
}

/// Pure check of all non-IO press gates for receiver passthrough admission.
pub fn eligible_for_admission(gates: AdmissionGates) -> bool {
    let dts_core = gates.pref.allows_dts_core() && gates.offer.supports_dts_core();
    let hbr = gates.pref.allows_hbr() && gates.offer.supports_hbr();
    (dts_core || hbr)
        && gates.uri_engine == UriEngine::Off
        && gates.feed_original_eligible
        && !gates.is_live
        && !gates.is_preview
        && gates.direct_play_mode == DirectPlayMode::Auto
        && matches!(gates.quality, PlaybackQuality::Auto | PlaybackQuality::Original)
        && gates.rate_permille == RATE_NORMAL
}

/// Whether the resolve worker should probe `/dev/earc_route` and the KADP seam once the
/// sound-output watch confirms an ARC/eARC output.
pub fn eligible_for_hbr_probe(gates: AdmissionGates) -> bool {
    eligible_for_admission(gates) && gates.pref.allows_hbr() && gates.offer.supports_hbr()
}

/// Combine the press gates with the sound-output watch's initial reply to produce the
/// session's typed [`ReceiverAdmission`] and confirmed receiver output name.
/// Fails closed on any non-receiver output or watch failure/refusal; HBR requires `arc_output`
/// plus `hbr_ready`. When HBR is active over eARC, `dts_core` is left off (`!hbr`) because
/// webOS 6 outputs `PCM`-declared bursts over eARC as LPCM (`ct(1), cn(2)`), which eARC
/// receivers/extractors treat as 2-channel PCM rather than DTS bitstream (#1784); plain DTS
/// stays on `Standard` (native TV decode where restored, or server conversion on stock codecs).
/// Optical and non-HBR outputs still admit `dts_core`.
pub fn admit_from_watch(
    gates: AdmissionGates,
    watch: &WatchStart,
) -> (ReceiverAdmission, Option<String>) {
    if !eligible_for_admission(gates) {
        return (ReceiverAdmission::NONE, None);
    }
    match watch {
        WatchStart::Active(output) if receiver_output(output) => {
            let hbr = gates.pref.allows_hbr()
                && gates.offer.supports_hbr()
                && gates.hbr_ready
                && arc_output(output);
            match gates.offer.admission(hbr) {
                ReceiverAdmission::NONE => (ReceiverAdmission::NONE, None),
                admission => (admission, Some(output.clone())),
            }
        }
        WatchStart::Active(_)
        | WatchStart::Refused
        | WatchStart::Disconnected
        | WatchStart::Unavailable => (ReceiverAdmission::NONE, None),
    }
}

/// Inputs to the pure per-track receiver passthrough planner.
#[derive(Clone, Copy, Debug)]
pub struct PlanInput<'a> {
    pub pref: ReceiverAudio,
    pub offer: ReceiverOffer,
    pub hbr_admitted: bool,
    pub output: Option<&'a str>,
    pub feed_engine: bool,
    pub direct_play: bool,
    pub direct_play_mode: DirectPlayMode,
    pub rate_permille: i32,
    pub codec: &'a str,
    pub channels: i64,
    pub sample_rate: i64,
    pub dts_extension: bool,
}

/// Decide the receiver passthrough plan for one chosen audio track.
pub fn plan(input: PlanInput<'_>) -> ReceiverAudioPlan {
    if !input.pref.allows_dts_core()
        || !input.offer.is_offered()
        || !input.feed_engine
        || !input.direct_play
        || input.direct_play_mode != DirectPlayMode::Auto
        || input.rate_permille != RATE_NORMAL
    {
        return ReceiverAudioPlan::Standard;
    }
    let Some(output) = input.output.filter(|o| receiver_output(o)) else {
        return ReceiverAudioPlan::Standard;
    };
    if !(0..=i64::from(DTS_HD_CHANNELS)).contains(&input.channels) {
        return ReceiverAudioPlan::Standard;
    }
    let id = plx_os::devcaps::audio_codec_id(input.codec);
    let hbr_allowed = input.hbr_admitted
        && input.pref.allows_hbr()
        && input.offer.supports_hbr()
        && arc_output(output);
    if hbr_allowed && id == "truehd" {
        return ReceiverAudioPlan::HbrTrueHd { output: output.to_string() };
    }
    if hbr_allowed
        && input.offer.supports_hbr_dts()
        && id == "dts"
        && input.dts_extension
        && matches!(input.sample_rate, 48_000 | 96_000 | 192_000)
    {
        return ReceiverAudioPlan::HbrDts { output: output.to_string() };
    }
    // When HBR is active over eARC, do not wrap plain DTS in 48 kHz PCM (`DtsCore`): webOS 6
    // marks PCM output over eARC as LPCM (`ct(1), cn(2)`), so plain DTS stays on `Standard`
    // (native TV decode where restored, or server conversion on stock codecs; #1784).
    if !hbr_allowed
        && input.offer.supports_dts_core()
        && id == "dts"
        && input.sample_rate == i64::from(AUDIO_RATE_CEILING) {
        ReceiverAudioPlan::DtsCore { output: output.to_string() }
    } else {
        ReceiverAudioPlan::Standard
    }
}

/// Session-owned receiver passthrough lifecycle state (one enum with data, no loose flags or
/// parallel watch-token field).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ReceiverState {
    /// Receiver passthrough was not admitted for this session.
    #[default]
    Off,
    /// Receiver passthrough was admitted for this session and a sound-output watch is active.
    /// `plan` tracks the currently playing audio track (`HbrTrueHd`, `HbrDts`, `DtsCore`, or
    /// `Standard` for e.g. AC-3 so native AC-3 <-> DTS/TrueHD switches re-plan cleanly).
    Planned {
        plan: ReceiverAudioPlan,
        output: String,
        pref: ReceiverAudio,
        offer: ReceiverOffer,
        hbr_admitted: bool,
        watch_token: Option<u64>,
    },
    /// HBR downgrade to `DtsCore` deferred while a native `Load` thread is still running
    /// (`!load_thread_finished`) after an ARC -> optical output switch. Keeps the sound-output
    /// watch alive, strips HBR admission, and enables `dts_core` on optical so once `Load`
    /// returns, the pump downgrades to `DtsCore` (`ReloadDtsCore`) — or escalates to
    /// `PendingWithdraw` if the watch leaves optical (e.g. TV speakers or back to ARC) before
    /// `Load` finishes.
    PendingDowngrade {
        why: &'static str,
        output: String,
        pref: ReceiverAudio,
        offer: ReceiverOffer,
        watch_token: Option<u64>,
    },
    /// Withdrawal triggered while a native `Load` thread was still running (`!load_thread_finished`).
    /// The sound-output watch is already stopped and receiver admission is stripped; the pump
    /// completes teardown and Standard reopen on the first frame `Load` returns, without blocking
    /// the frame thread or feeding any IEC 61937 burst.
    PendingWithdraw {
        why: &'static str,
        was_passthrough: bool,
    },
    /// Receiver passthrough was withdrawn for the remainder of this play request.
    Refused {
        why: &'static str,
    },
}

impl ReceiverState {
    pub fn admission(&self) -> ReceiverAdmission {
        match self {
            Self::Planned { output, offer, hbr_admitted, .. } => {
                offer.admission(*hbr_admitted && arc_output(output))
            }
            Self::PendingDowngrade { output, offer, .. } if !arc_output(output) => {
                offer.admission(false)
            }
            Self::PendingDowngrade { .. } => ReceiverAdmission::NONE,
            Self::Off | Self::PendingWithdraw { .. } | Self::Refused { .. } => {
                ReceiverAdmission::NONE
            }
        }
    }

    pub fn plan(&self) -> ReceiverAudioPlan {
        match self {
            Self::Planned { plan, .. } => plan.clone(),
            Self::Off
            | Self::PendingDowngrade { .. }
            | Self::PendingWithdraw { .. }
            | Self::Refused { .. } => ReceiverAudioPlan::Standard,
        }
    }

    pub fn is_watch_active(&self) -> bool {
        match self {
            Self::Planned { .. } | Self::PendingDowngrade { .. } => true,
            Self::Off | Self::PendingWithdraw { .. } | Self::Refused { .. } => false,
        }
    }

    pub fn hbr_admitted(&self) -> bool {
        match self {
            Self::Planned { hbr_admitted, .. } => *hbr_admitted,
            Self::Off
            | Self::PendingDowngrade { .. }
            | Self::PendingWithdraw { .. }
            | Self::Refused { .. } => false,
        }
    }

    pub fn pending_withdrawal(&self) -> Option<&'static str> {
        match self {
            Self::PendingWithdraw { why, .. } => Some(*why),
            Self::Off
            | Self::Planned { .. }
            | Self::PendingDowngrade { .. }
            | Self::Refused { .. } => None,
        }
    }

    pub fn pending_downgrade(&self) -> Option<(&'static str, &str)> {
        match self {
            Self::PendingDowngrade { why, output, .. } => Some((*why, output.as_str())),
            Self::Off
            | Self::Planned { .. }
            | Self::PendingWithdraw { .. }
            | Self::Refused { .. } => None,
        }
    }

    pub fn watch_token(&self) -> Option<u64> {
        match self {
            Self::Planned { watch_token, .. } | Self::PendingDowngrade { watch_token, .. } => {
                *watch_token
            }
            Self::Off | Self::PendingWithdraw { .. } | Self::Refused { .. } => None,
        }
    }
}

/// Inputs that advance [`ReceiverMachine`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReceiverEvent {
    /// Install a resolved plan's receiver state, stopping any displaced session watch whose
    /// token differs from the incoming state's token.
    Install(ReceiverState),
    /// End or reset the play attempt, stopping any active sound-output watch.
    Reset,
    /// Update the active receiver output name while staying on a valid receiver output.
    UpdateOutput(String),
    /// Update the per-track plan (`HbrTrueHd` / `HbrDts` / `DtsCore` / `Standard`) while `Planned`.
    SetPlan(ReceiverAudioPlan),
    /// Strip HBR admission while enabling `dts_core` on a non-ARC receiver output and keeping
    /// the live sound-output watch (ARC -> optical output switch; runtime HBR refusals while
    /// still on ARC/eARC withdraw instead).
    DowngradeHbr {
        why: &'static str,
        output: String,
        next_plan: ReceiverAudioPlan,
    },
    /// Defer an HBR -> `DtsCore` downgrade while an in-flight native `Load` thread has not
    /// finished yet. Keeps the sound-output watch alive and strips HBR admission.
    DeferDowngrade {
        why: &'static str,
        output: String,
    },
    /// Defer withdrawal while an in-flight native `Load` thread has not finished yet.
    /// Stops the watch immediately and strips receiver admission.
    DeferWithdraw {
        why: &'static str,
        was_passthrough: bool,
    },
    /// Abandon a live or deferred watch (e.g. Load timeout/failure or `DecodeInApp` fallback).
    /// Stops any active watch and moves to `Refused`.
    Abandon {
        why: &'static str,
    },
    /// Complete withdrawal from `Planned` or `PendingWithdraw`, stopping any active watch,
    /// moving to `Refused`, and emitting [`ReceiverEffect::Withdrawn`].
    Withdraw {
        why: &'static str,
        was_passthrough: bool,
    },
}

/// Effects emitted by [`ReceiverMachine::transition`] for `route::decision` to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReceiverEffect {
    /// Stop the platform sound-output subscription owned by `token`.
    StopWatch(u64),
    /// A live (`Planned`) or deferred (`PendingWithdraw`) session completed withdrawal.
    Withdrawn {
        why: &'static str,
        was_passthrough: bool,
    },
    /// HBR was downgraded to core passthrough (`DtsCore`) without stopping the sound-output watch.
    Downgraded {
        why: &'static str,
    },
}

/// Single-writer Sans-IO machine owning a session's receiver passthrough lifecycle and active
/// sound-output watch token.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiverMachine {
    state: ReceiverState,
}

impl ReceiverMachine {
    pub const fn new() -> Self {
        Self { state: ReceiverState::Off }
    }

    pub fn admission(&self) -> ReceiverAdmission {
        self.state.admission()
    }

    pub fn plan(&self) -> ReceiverAudioPlan {
        self.state.plan()
    }

    pub fn is_watch_active(&self) -> bool {
        self.state.is_watch_active()
    }

    pub fn hbr_admitted(&self) -> bool {
        self.state.hbr_admitted()
    }

    pub fn pending_withdrawal(&self) -> Option<&'static str> {
        self.state.pending_withdrawal()
    }

    pub fn pending_downgrade(&self) -> Option<(&'static str, &str)> {
        self.state.pending_downgrade()
    }

    pub fn watch_token(&self) -> Option<u64> {
        self.state.watch_token()
    }

    pub fn planned_config(&self) -> Option<(&str, ReceiverAudio, ReceiverOffer, bool)> {
        match &self.state {
            ReceiverState::Planned { output, pref, offer, hbr_admitted, .. } => {
                Some((output.as_str(), *pref, *offer, *hbr_admitted))
            }
            ReceiverState::Off
            | ReceiverState::PendingDowngrade { .. }
            | ReceiverState::PendingWithdraw { .. }
            | ReceiverState::Refused { .. } => None,
        }
    }

    pub fn pending_downgrade_config(
        &self,
    ) -> Option<(&'static str, &str, ReceiverAudio, ReceiverOffer)> {
        match &self.state {
            ReceiverState::PendingDowngrade { why, output, pref, offer, .. } => {
                Some((*why, output.as_str(), *pref, *offer))
            }
            ReceiverState::Off
            | ReceiverState::Planned { .. }
            | ReceiverState::PendingWithdraw { .. }
            | ReceiverState::Refused { .. } => None,
        }
    }

    pub fn step(&mut self, ev: ReceiverEvent) -> Vec<ReceiverEffect> {
        let mut fx = Vec::new();
        self.transition(ev, &mut fx);
        fx
    }

    fn transition(&mut self, ev: ReceiverEvent, fx: &mut Vec<ReceiverEffect>) {
        match ev {
            ReceiverEvent::Install(next) => {
                let old_token = self.state.watch_token();
                let next_token = next.watch_token();
                if let Some(old) = old_token {
                    if next_token != Some(old) {
                        fx.push(ReceiverEffect::StopWatch(old));
                    }
                }
                self.state = next;
            }
            ReceiverEvent::Reset => {
                if let Some(token) = self.state.watch_token() {
                    fx.push(ReceiverEffect::StopWatch(token));
                }
                self.state = ReceiverState::Off;
            }
            ReceiverEvent::UpdateOutput(new_output) => {
                self.state = match std::mem::replace(&mut self.state, ReceiverState::Off) {
                    ReceiverState::Planned {
                        plan,
                        output: _,
                        pref,
                        offer,
                        hbr_admitted,
                        watch_token,
                    } => {
                        let next_hbr = hbr_admitted && arc_output(&new_output);
                        let next_plan = match plan {
                            ReceiverAudioPlan::DtsCore { output: _ } => {
                                ReceiverAudioPlan::DtsCore { output: new_output.clone() }
                            }
                            ReceiverAudioPlan::HbrDts { output: _ } => {
                                if next_hbr {
                                    ReceiverAudioPlan::HbrDts { output: new_output.clone() }
                                } else {
                                    ReceiverAudioPlan::DtsCore { output: new_output.clone() }
                                }
                            }
                            ReceiverAudioPlan::HbrTrueHd { output: _ } => {
                                if next_hbr {
                                    ReceiverAudioPlan::HbrTrueHd { output: new_output.clone() }
                                } else {
                                    ReceiverAudioPlan::Standard
                                }
                            }
                            ReceiverAudioPlan::Standard => ReceiverAudioPlan::Standard,
                        };
                        ReceiverState::Planned {
                            plan: next_plan,
                            output: new_output,
                            pref,
                            offer,
                            hbr_admitted: next_hbr,
                            watch_token,
                        }
                    }
                    ReceiverState::PendingDowngrade {
                        why,
                        output: _,
                        pref,
                        offer,
                        watch_token,
                    } => ReceiverState::PendingDowngrade {
                        why,
                        output: new_output,
                        pref,
                        offer,
                        watch_token,
                    },
                    other @ (ReceiverState::Off
                    | ReceiverState::PendingWithdraw { .. }
                    | ReceiverState::Refused { .. }) => other,
                };
            }
            ReceiverEvent::SetPlan(next_plan) => {
                self.state = match std::mem::replace(&mut self.state, ReceiverState::Off) {
                    ReceiverState::Planned {
                        plan: _,
                        output,
                        pref,
                        offer,
                        hbr_admitted,
                        watch_token,
                    } => ReceiverState::Planned {
                        plan: next_plan,
                        output,
                        pref,
                        offer,
                        hbr_admitted,
                        watch_token,
                    },
                    other @ (ReceiverState::Off
                    | ReceiverState::PendingDowngrade { .. }
                    | ReceiverState::PendingWithdraw { .. }
                    | ReceiverState::Refused { .. }) => other,
                };
            }
            ReceiverEvent::DowngradeHbr { why, output, next_plan } => {
                self.state = match std::mem::replace(&mut self.state, ReceiverState::Off) {
                    ReceiverState::Planned {
                        plan: _,
                        output: _,
                        pref,
                        offer,
                        hbr_admitted: _,
                        watch_token,
                    } => {
                        fx.push(ReceiverEffect::Downgraded { why });
                        ReceiverState::Planned {
                            plan: next_plan,
                            output,
                            pref,
                            offer,
                            hbr_admitted: false,
                            watch_token,
                        }
                    }
                    ReceiverState::PendingDowngrade {
                        why: orig_why,
                        output: _,
                        pref,
                        offer,
                        watch_token,
                    } => {
                        fx.push(ReceiverEffect::Downgraded { why: orig_why });
                        ReceiverState::Planned {
                            plan: next_plan,
                            output,
                            pref,
                            offer,
                            hbr_admitted: false,
                            watch_token,
                        }
                    }
                    other @ (ReceiverState::Off
                    | ReceiverState::PendingWithdraw { .. }
                    | ReceiverState::Refused { .. }) => other,
                };
            }
            ReceiverEvent::DeferDowngrade { why, output } => {
                self.state = match std::mem::replace(&mut self.state, ReceiverState::Off) {
                    ReceiverState::Planned {
                        plan: _,
                        output: _,
                        pref,
                        offer,
                        hbr_admitted: _,
                        watch_token,
                    } => ReceiverState::PendingDowngrade {
                        why,
                        output,
                        pref,
                        offer,
                        watch_token,
                    },
                    ReceiverState::PendingDowngrade {
                        why: orig_why,
                        output: _,
                        pref,
                        offer,
                        watch_token,
                    } => ReceiverState::PendingDowngrade {
                        why: orig_why,
                        output,
                        pref,
                        offer,
                        watch_token,
                    },
                    other @ (ReceiverState::Off
                    | ReceiverState::PendingWithdraw { .. }
                    | ReceiverState::Refused { .. }) => other,
                };
            }
            ReceiverEvent::DeferWithdraw { why, was_passthrough } => {
                match &self.state {
                    ReceiverState::Planned { watch_token, .. } => {
                        if let Some(token) = *watch_token {
                            fx.push(ReceiverEffect::StopWatch(token));
                        }
                        self.state = ReceiverState::PendingWithdraw { why, was_passthrough };
                    }
                    ReceiverState::PendingDowngrade { watch_token, .. } => {
                        if let Some(token) = *watch_token {
                            fx.push(ReceiverEffect::StopWatch(token));
                        }
                        // `PendingDowngrade` only exists while an in-flight HBR passthrough Load
                        // is still running (its `plan()` returns `Standard` solely to stop further
                        // HBR feeds), so escalating to `PendingWithdraw` must always keep
                        // `was_passthrough = true` to tear down and replace the armed HBR engine.
                        self.state = ReceiverState::PendingWithdraw {
                            why,
                            was_passthrough: true,
                        };
                    }
                    ReceiverState::Off
                    | ReceiverState::PendingWithdraw { .. }
                    | ReceiverState::Refused { .. } => {}
                }
            }
            ReceiverEvent::Abandon { why } => {
                match &self.state {
                    ReceiverState::Planned { watch_token, .. }
                    | ReceiverState::PendingDowngrade { watch_token, .. } => {
                        if let Some(token) = *watch_token {
                            fx.push(ReceiverEffect::StopWatch(token));
                        }
                        self.state = ReceiverState::Refused { why };
                    }
                    ReceiverState::PendingWithdraw { .. } => {
                        self.state = ReceiverState::Refused { why };
                    }
                    ReceiverState::Off | ReceiverState::Refused { .. } => {}
                }
            }
            ReceiverEvent::Withdraw { why, was_passthrough } => {
                match &self.state {
                    ReceiverState::Planned { watch_token, .. } => {
                        if let Some(token) = *watch_token {
                            fx.push(ReceiverEffect::StopWatch(token));
                        }
                        self.state = ReceiverState::Refused { why };
                        fx.push(ReceiverEffect::Withdrawn { why, was_passthrough });
                    }
                    ReceiverState::PendingDowngrade { watch_token, .. } => {
                        if let Some(token) = *watch_token {
                            fx.push(ReceiverEffect::StopWatch(token));
                        }
                        self.state = ReceiverState::Refused { why };
                        fx.push(ReceiverEffect::Withdrawn {
                            why,
                            was_passthrough: true,
                        });
                    }
                    ReceiverState::PendingWithdraw {
                        why: orig_why,
                        was_passthrough: orig_passthrough,
                    } => {
                        let reason = *orig_why;
                        let was = *orig_passthrough;
                        self.state = ReceiverState::Refused { why: reason };
                        fx.push(ReceiverEffect::Withdrawn {
                            why: reason,
                            was_passthrough: was,
                        });
                    }
                    ReceiverState::Off | ReceiverState::Refused { .. } => {}
                }
            }
        }
    }
}

/// Outcome of polling the sound-output watch while in [`ReceiverState::Planned`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchAction {
    /// No change needed.
    Keep,
    /// Output changed to another valid receiver output (e.g. ARC variant or optical).
    UpdateOutput(String),
    /// Output left receiver or watcher failed/refused: withdraw passthrough immediately.
    Withdraw(&'static str),
}

/// Classify a [`WatchStatus`] poll result. Fails closed on non-receiver, refused, or disconnected.
pub fn classify_watch_status(status: WatchStatus) -> WatchAction {
    match status {
        WatchStatus::Unchanged => WatchAction::Keep,
        WatchStatus::Active(output) if receiver_output(&output) => WatchAction::UpdateOutput(output),
        WatchStatus::Active(_) => WatchAction::Withdraw("sound output switched away from receiver"),
        WatchStatus::Refused => WatchAction::Withdraw("sound output watch refused"),
        WatchStatus::Disconnected => WatchAction::Withdraw("sound output watch disconnected"),
    }
}

/// What the player pump should do after [`super::withdraw_receiver`] withdraws or downgrades passthrough.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiverWithdrawal {
    /// Session was not in `Planned` state; nothing changed.
    NotActive,
    /// Session was `Planned` but current track was already `Standard` (e.g. AC-3); no reload needed.
    Quiet,
    /// HBR was downgraded to `DtsCore` (watch stays active): tear down HBR and reload locally as `DtsCore`.
    ReloadDtsCore,
    /// Current track was passthrough and still direct-plays under stripped caps (native or app-decode):
    /// tear down and reload locally as `Standard`.
    ReloadStandard,
    /// Current track was passthrough and stripped caps cannot play it locally: tear down immediately
    /// and rebuild via server audio conversion.
    RebuildServer,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible_gates() -> AdmissionGates {
        AdmissionGates {
            pref: ReceiverAudio::DtsCore,
            offer: ReceiverOffer::DtsCore,
            uri_engine: UriEngine::Off,
            feed_original_eligible: true,
            is_live: false,
            is_preview: false,
            direct_play_mode: DirectPlayMode::Auto,
            quality: PlaybackQuality::Original,
            rate_permille: RATE_NORMAL,
            hbr_ready: false,
        }
    }

    #[test]
    fn admission_gates_require_every_precondition_and_confirmed_receiver_output() {
        let base = eligible_gates();
        assert!(eligible_for_admission(base));
        assert!(!eligible_for_hbr_probe(base));
        assert!(eligible_for_admission(AdmissionGates { quality: PlaybackQuality::Auto, ..base }));

        assert!(!eligible_for_admission(AdmissionGates { pref: ReceiverAudio::Off, ..base }));
        assert!(!eligible_for_admission(AdmissionGates { offer: ReceiverOffer::None, ..base }));
        assert!(!eligible_for_admission(AdmissionGates { uri_engine: UriEngine::On, ..base }));
        assert!(!eligible_for_admission(AdmissionGates { feed_original_eligible: false, ..base }));
        assert!(!eligible_for_admission(AdmissionGates { is_live: true, ..base }));
        assert!(!eligible_for_admission(AdmissionGates { is_preview: true, ..base }));
        assert!(!eligible_for_admission(AdmissionGates { direct_play_mode: DirectPlayMode::Forced, ..base }));
        assert!(!eligible_for_admission(AdmissionGates { direct_play_mode: DirectPlayMode::Disabled, ..base }));
        assert!(!eligible_for_admission(AdmissionGates { quality: PlaybackQuality::P1080High, ..base }));
        assert!(!eligible_for_admission(AdmissionGates { rate_permille: 1250, ..base }));

        let (admit, out) = admit_from_watch(base, &WatchStart::Active("external_arc".into()));
        assert_eq!(admit, ReceiverAdmission { dts_core: true, hbr: false, hbr_dts: false });
        assert_eq!(out.as_deref(), Some("external_arc"));

        let (admit_opt, out_opt) = admit_from_watch(base, &WatchStart::Active("external_optical".into()));
        assert_eq!(admit_opt, ReceiverAdmission { dts_core: true, hbr: false, hbr_dts: false });
        assert_eq!(out_opt.as_deref(), Some("external_optical"));

        // HBR requires pref==Hbr, offer==DtsCoreAndHbr, hbr_ready, and arc_output (not optical).
        // When HBR is active over eARC, dts_core is left off (#1784) so plain DTS stays on
        // Standard instead of PCM-wrapped DtsCore; optical and non-HBR outputs still admit dts_core.
        let hbr_gates = AdmissionGates {
            pref: ReceiverAudio::Hbr,
            offer: ReceiverOffer::DtsCoreAndHbr,
            hbr_ready: true,
            ..base
        };
        assert!(eligible_for_hbr_probe(hbr_gates));
        let (admit_hbr, _) = admit_from_watch(hbr_gates, &WatchStart::Active("external_arc_sound_alive".into()));
        assert_eq!(admit_hbr, ReceiverAdmission { dts_core: false, hbr: true, hbr_dts: true });
        let (admit_opt_hbr, _) = admit_from_watch(hbr_gates, &WatchStart::Active("external_optical".into()));
        assert_eq!(admit_opt_hbr, ReceiverAdmission { dts_core: true, hbr: false, hbr_dts: false });
        let (admit_unready, _) = admit_from_watch(
            AdmissionGates { hbr_ready: false, ..hbr_gates },
            &WatchStart::Active("external_arc".into()),
        );
        assert_eq!(admit_unready, ReceiverAdmission { dts_core: true, hbr: false, hbr_dts: false });

        for fail in [
            WatchStart::Active("tv_speaker".into()),
            WatchStart::Active("tv_speaker_optical_arc".into()),
            WatchStart::Active("bt_soundbar".into()),
            WatchStart::Refused,
            WatchStart::Disconnected,
            WatchStart::Unavailable,
        ] {
            let (admit, out) = admit_from_watch(hbr_gates, &fail);
            assert_eq!(admit, ReceiverAdmission::NONE, "{fail:?} must fail closed");
            assert!(out.is_none());
        }
    }

    #[test]
    fn a_truehd_only_offer_carries_truehd_over_arc_and_leaves_dts_alone() {
        let gates = AdmissionGates {
            pref: ReceiverAudio::Hbr,
            offer: ReceiverOffer::TrueHdHbr,
            hbr_ready: true,
            ..eligible_gates()
        };
        assert!(eligible_for_hbr_probe(gates));
        assert!(!eligible_for_admission(AdmissionGates { pref: ReceiverAudio::DtsCore, ..gates }));
        let arc = WatchStart::Active("external_arc".into());
        let (admitted, output) = admit_from_watch(gates, &arc);
        assert_eq!(admitted, ReceiverAdmission { dts_core: false, hbr: true, hbr_dts: false });
        assert_eq!(output.as_deref(), Some("external_arc"));
        let nothing = (ReceiverAdmission::NONE, None);
        assert_eq!(admit_from_watch(AdmissionGates { hbr_ready: false, ..gates }, &arc), nothing);
        assert_eq!(admit_from_watch(gates, &WatchStart::Active("external_optical".into())), nothing);

        let truehd = PlanInput {
            pref: ReceiverAudio::Hbr,
            offer: ReceiverOffer::TrueHdHbr,
            hbr_admitted: true,
            output: Some("external_arc"),
            feed_engine: true,
            direct_play: true,
            direct_play_mode: DirectPlayMode::Auto,
            rate_permille: RATE_NORMAL,
            codec: "truehd",
            channels: 8,
            sample_rate: 48_000,
            dts_extension: false,
        };
        assert_eq!(plan(truehd), ReceiverAudioPlan::HbrTrueHd { output: "external_arc".into() });
        for dts_extension in [false, true] {
            for (output, hbr_admitted) in [("external_arc", true), ("external_arc", false), ("external_optical", false)] {
                let dts = PlanInput { codec: "dts", dts_extension, output: Some(output), hbr_admitted, ..truehd };
                assert_eq!(plan(dts), ReceiverAudioPlan::Standard, "{output} extension={dts_extension}");
            }
        }

        let mut session = ReceiverMachine::new();
        session.step(ReceiverEvent::Install(ReceiverState::Planned {
            plan: plan(truehd),
            output: "external_arc".into(),
            pref: ReceiverAudio::Hbr,
            offer: ReceiverOffer::TrueHdHbr,
            hbr_admitted: true,
            watch_token: Some(1),
        }));
        assert_eq!(session.admission(), ReceiverAdmission { dts_core: false, hbr: true, hbr_dts: false });
        session.step(ReceiverEvent::UpdateOutput("external_optical".into()));
        assert_eq!(session.admission(), ReceiverAdmission::NONE, "no DTS core on optical either");
        assert_eq!(session.plan(), ReceiverAudioPlan::Standard);
    }

    #[test]
    fn planner_matrix_covers_dts_core_plain_dts_under_hbr_hbr_dts_and_truehd() {
        let core_base = PlanInput {
            pref: ReceiverAudio::DtsCore,
            offer: ReceiverOffer::DtsCore,
            hbr_admitted: false,
            output: Some("external_arc_bno"),
            feed_engine: true,
            direct_play: true,
            direct_play_mode: DirectPlayMode::Auto,
            rate_permille: RATE_NORMAL,
            codec: "dca",
            channels: 8,
            sample_rate: 48_000,
            dts_extension: false,
        };
        assert_eq!(
            plan(core_base),
            ReceiverAudioPlan::DtsCore { output: "external_arc_bno".into() }
        );
        assert_eq!(
            plan(PlanInput { codec: "dts", channels: 6, ..core_base }),
            ReceiverAudioPlan::DtsCore { output: "external_arc_bno".into() }
        );
        assert_eq!(plan(PlanInput { sample_rate: 44_100, ..core_base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { sample_rate: 96_000, ..core_base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { channels: 10, ..core_base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { codec: "ac3", ..core_base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { codec: "truehd", ..core_base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { direct_play: false, ..core_base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { feed_engine: false, ..core_base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { direct_play_mode: DirectPlayMode::Forced, ..core_base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { rate_permille: 1500, ..core_base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { output: Some("tv_speaker_optical_arc"), ..core_base }), ReceiverAudioPlan::Standard);

        // HBR admitted on ARC:
        let hbr_base = PlanInput {
            pref: ReceiverAudio::Hbr,
            offer: ReceiverOffer::DtsCoreAndHbr,
            hbr_admitted: true,
            output: Some("external_arc"),
            ..core_base
        };
        // Plain DTS under active HBR on eARC -> Standard (#1784: webOS 6 outputs PCM as LPCM
        // ct(1), cn(2) over eARC; native decode where restored or server conversion on stock codecs).
        assert_eq!(
            plan(PlanInput { dts_extension: false, ..hbr_base }),
            ReceiverAudioPlan::Standard
        );
        // Plain DTS under HBR pref on optical or without HBR admission still takes DtsCore.
        assert_eq!(
            plan(PlanInput {
                dts_extension: false,
                output: Some("external_optical"),
                ..hbr_base
            }),
            ReceiverAudioPlan::DtsCore { output: "external_optical".into() }
        );
        assert_eq!(
            plan(PlanInput {
                dts_extension: false,
                hbr_admitted: false,
                ..hbr_base
            }),
            ReceiverAudioPlan::DtsCore { output: "external_arc".into() }
        );
        // DTS-HD MA / DTS:X (48/96/192 kHz, including `dtshd`/`dtsma` codec aliases) -> HbrDts.
        for rate in [48_000, 96_000, 192_000] {
            assert_eq!(
                plan(PlanInput { dts_extension: true, sample_rate: rate, ..hbr_base }),
                ReceiverAudioPlan::HbrDts { output: "external_arc".into() }
            );
        }
        for alias in ["dtshd", "dtsma"] {
            assert_eq!(
                plan(PlanInput { codec: alias, dts_extension: true, sample_rate: 96_000, ..hbr_base }),
                ReceiverAudioPlan::HbrDts { output: "external_arc".into() }
            );
        }
        // TrueHD / Atmos -> HbrTrueHd on ARC, Standard on optical.
        assert_eq!(
            plan(PlanInput { codec: "truehd", channels: 8, ..hbr_base }),
            ReceiverAudioPlan::HbrTrueHd { output: "external_arc".into() }
        );
        assert_eq!(
            plan(PlanInput { codec: "truehd", output: Some("external_optical"), ..hbr_base }),
            ReceiverAudioPlan::Standard
        );
        // DTS-HD on optical -> falls back to DtsCore for 48 kHz, Standard for 96 kHz.
        assert_eq!(
            plan(PlanInput { dts_extension: true, output: Some("external_optical"), ..hbr_base }),
            ReceiverAudioPlan::DtsCore { output: "external_optical".into() }
        );
        assert_eq!(
            plan(PlanInput {
                dts_extension: true,
                sample_rate: 96_000,
                output: Some("external_optical"),
                ..hbr_base
            }),
            ReceiverAudioPlan::Standard
        );
    }

    #[test]
    fn watch_status_classification_fails_closed() {
        assert_eq!(classify_watch_status(WatchStatus::Unchanged), WatchAction::Keep);
        assert_eq!(
            classify_watch_status(WatchStatus::Active("external_optical".into())),
            WatchAction::UpdateOutput("external_optical".into())
        );
        assert!(matches!(
            classify_watch_status(WatchStatus::Active("tv_speaker".into())),
            WatchAction::Withdraw(_)
        ));
        assert!(matches!(
            classify_watch_status(WatchStatus::Active("tv_speaker_optical_arc".into())),
            WatchAction::Withdraw(_)
        ));
        assert!(matches!(
            classify_watch_status(WatchStatus::Refused),
            WatchAction::Withdraw(_)
        ));
        assert!(matches!(
            classify_watch_status(WatchStatus::Disconnected),
            WatchAction::Withdraw(_)
        ));
    }

    #[test]
    fn session_receiver_state_drives_pcm_plan_attempt_caps_and_withdrawal() {
        use crate::route::{
            audio_track_direct_plays, audio_track_direct_plays_ext, begin_attempt_for_test,
            receiver_plan, receiver_watch_active, set_carried_audio_for_test,
            set_direct_play_mode_for_test, set_receiver_state_for_test, stream_pcm,
            stream_pcm_is_lossy, update_receiver_output, withdraw_receiver,
            withdraw_receiver_with_fallback, CarriedAudio, DirectPlayMode, PcmFormat,
            PlaybackSession,
        };
        use plx_os::devcaps::Caps;

        // A webOS 5/6-like set with NO native DTS decoder in Caps::audio.
        let mut ps = PlaybackSession::default();
        begin_attempt_for_test(&mut ps, std::sync::Arc::new(Caps::assumed()));
        set_direct_play_mode_for_test(&mut ps, DirectPlayMode::Auto);
        let dts_48k = CarriedAudio {
            sid: 10,
            ordinal: 0,
            codec: "dca".into(),
            channels: 6,
            can_normalize_loudness: false,
            immersive: false,
            sample_rate: 48_000,
            bit_depth: 0,
            dts_extension: false,
        };
        set_carried_audio_for_test(&mut ps, dts_48k.clone());
        assert!(!audio_track_direct_plays(&ps, "dca", 6, 48_000), "without receiver admission, DTS is not direct-playable");

        // Install Planned(DtsCore) -> attempt_caps admits 48 kHz DTS, stream_pcm is STEREO_48K, lossy is false.
        set_receiver_state_for_test(
            &mut ps,
            ReceiverState::Planned {
                plan: ReceiverAudioPlan::DtsCore { output: "external_arc".into() },
                output: "external_arc".into(),
                pref: ReceiverAudio::DtsCore,
                offer: ReceiverOffer::DtsCore,
                hbr_admitted: false,
                watch_token: None,
            },
        );
        assert!(receiver_watch_active(&ps));
        assert!(audio_track_direct_plays(&ps, "dca", 6, 48_000), "admitted 48 kHz DTS direct-plays in Auto");
        assert!(!audio_track_direct_plays(&ps, "dca", 6, 96_000), "96 kHz DTS must not be admitted");
        assert_eq!(receiver_plan(&ps), ReceiverAudioPlan::DtsCore { output: "external_arc".into() });
        assert_eq!(stream_pcm(&ps), Some(Ok(PcmFormat::STEREO_48K)));
        assert!(!stream_pcm_is_lossy(&ps), "passthrough is not app lossy decode");

        // Switching to another valid receiver output updates the plan in place without withdrawing.
        update_receiver_output(&mut ps, "external_optical".into());
        assert_eq!(receiver_plan(&ps), ReceiverAudioPlan::DtsCore { output: "external_optical".into() });

        // Withdrawing on a set without native DTS strips admission and requests server rebuild.
        assert_eq!(withdraw_receiver(&mut ps, "switched to tv_speaker"), ReceiverWithdrawal::RebuildServer);
        assert!(!receiver_watch_active(&ps));
        assert_eq!(receiver_plan(&ps), ReceiverAudioPlan::Standard);
        assert!(!audio_track_direct_plays(&ps, "dca", 6, 48_000));
        assert_eq!(stream_pcm(&ps), None);
        assert_eq!(withdraw_receiver(&mut ps, "second call"), ReceiverWithdrawal::NotActive);

        // HBR DTS-HD on ARC -> plain DTS is NOT admitted when HBR is active on eARC (#1784);
        // ARC -> optical switch downgrades to DtsCore while keeping watch alive!
        let dts_hd_48k = CarriedAudio { dts_extension: true, channels: 8, ..dts_48k.clone() };
        crate::route::set_stream_acodec(&mut ps, "dca");
        set_carried_audio_for_test(&mut ps, dts_hd_48k);
        set_receiver_state_for_test(
            &mut ps,
            ReceiverState::Planned {
                plan: ReceiverAudioPlan::HbrDts { output: "external_arc".into() },
                output: "external_arc".into(),
                pref: ReceiverAudio::Hbr,
                offer: ReceiverOffer::DtsCoreAndHbr,
                hbr_admitted: true,
                watch_token: None,
            },
        );
        assert_eq!(stream_pcm(&ps), None, "HBR carrier must NOT set fake PCM");
        assert!(!stream_pcm_is_lossy(&ps));
        assert!(audio_track_direct_plays_ext(&ps, "dca", 8, 96_000, true));
        assert!(
            !audio_track_direct_plays_ext(&ps, "dca", 6, 48_000, false),
            "plain DTS 5.1 must not be receiver-admitted while HBR is active on eARC (#1784)"
        );
        assert_eq!(
            withdraw_receiver_with_fallback(
                &mut ps,
                "sound output switched from ARC to optical",
                Some("external_optical".into()),
                true,
            ),
            ReceiverWithdrawal::ReloadDtsCore
        );
        assert!(receiver_watch_active(&ps), "watch stays active after ARC -> optical downgrade");
        assert_eq!(receiver_plan(&ps), ReceiverAudioPlan::DtsCore { output: "external_optical".into() });
        assert_eq!(stream_pcm(&ps), Some(Ok(PcmFormat::STEREO_48K)));
        assert!(!audio_track_direct_plays_ext(&ps, "dca", 8, 96_000, true), "HBR stripped");
        assert!(audio_track_direct_plays_ext(&ps, "dca", 8, 48_000, true), "core admitted on optical");

        // Withdrawing while playing an AC-3 track (Planned with Standard plan) is quiet (no reload).
        let ac3_48k = CarriedAudio { codec: "ac3".into(), ..dts_48k.clone() };
        crate::route::set_stream_acodec(&mut ps, "ac3");
        set_carried_audio_for_test(&mut ps, ac3_48k);
        set_receiver_state_for_test(
            &mut ps,
            ReceiverState::Planned {
                plan: ReceiverAudioPlan::Standard,
                output: "external_arc".into(),
                pref: ReceiverAudio::DtsCore,
                offer: ReceiverOffer::DtsCore,
                hbr_admitted: false,
                watch_token: None,
            },
        );
        assert_eq!(withdraw_receiver(&mut ps, "switched to tv_speaker"), ReceiverWithdrawal::Quiet);
        assert!(!receiver_watch_active(&ps));

        // Withdrawing on a set that DOES decode DTS natively reloads locally as Standard.
        let mut native_dts = Caps::assumed();
        native_dts.audio.push_str(",dts");
        native_dts.audio_channels.insert("dts".into(), 6);
        begin_attempt_for_test(&mut ps, std::sync::Arc::new(native_dts));
        crate::route::set_stream_acodec(&mut ps, "dca");
        set_carried_audio_for_test(&mut ps, dts_48k);
        set_receiver_state_for_test(
            &mut ps,
            ReceiverState::Planned {
                plan: ReceiverAudioPlan::DtsCore { output: "external_arc".into() },
                output: "external_arc".into(),
                pref: ReceiverAudio::DtsCore,
                offer: ReceiverOffer::DtsCore,
                hbr_admitted: false,
                watch_token: None,
            },
        );
        assert_eq!(withdraw_receiver(&mut ps, "demuxer refused"), ReceiverWithdrawal::ReloadStandard);
        assert_eq!(receiver_plan(&ps), ReceiverAudioPlan::Standard);
    }

    #[test]
    fn receiver_machine_emits_stop_watch_effects_for_every_retirement_path() {
        let mut m = ReceiverMachine::new();
        assert_eq!(m.watch_token(), None);
        assert_eq!(
            m.step(ReceiverEvent::Install(ReceiverState::Planned {
                plan: ReceiverAudioPlan::HbrDts { output: "external_arc".into() },
                output: "external_arc".into(),
                pref: ReceiverAudio::Hbr,
                offer: ReceiverOffer::DtsCoreAndHbr,
                hbr_admitted: true,
                watch_token: Some(7),
            })),
            Vec::new()
        );
        assert_eq!(m.watch_token(), Some(7));
        assert_eq!(m.admission(), ReceiverAdmission { dts_core: false, hbr: true, hbr_dts: true });

        // Downgrading HBR on ARC -> optical keeps token 7 alive, strips hbr, and enables dts_core.
        assert_eq!(
            m.step(ReceiverEvent::DowngradeHbr {
                why: "switched to optical",
                output: "external_optical".into(),
                next_plan: ReceiverAudioPlan::DtsCore { output: "external_optical".into() },
            }),
            vec![ReceiverEffect::Downgraded { why: "switched to optical" }]
        );
        assert_eq!(m.watch_token(), Some(7));
        assert_eq!(m.admission(), ReceiverAdmission { dts_core: true, hbr: false, hbr_dts: false });

        // Installing a new token stops the displaced watch token.
        assert_eq!(
            m.step(ReceiverEvent::Install(ReceiverState::Planned {
                plan: ReceiverAudioPlan::DtsCore { output: "external_arc".into() },
                output: "external_arc".into(),
                pref: ReceiverAudio::DtsCore,
                offer: ReceiverOffer::DtsCore,
                hbr_admitted: false,
                watch_token: Some(9),
            })),
            vec![ReceiverEffect::StopWatch(7)]
        );
        assert_eq!(m.watch_token(), Some(9));

        // Deferring withdrawal stops token 9 once and retains reason until Withdraw completes.
        assert_eq!(
            m.step(ReceiverEvent::DeferWithdraw {
                why: "switched away",
                was_passthrough: true,
            }),
            vec![ReceiverEffect::StopWatch(9)]
        );
        assert_eq!(m.watch_token(), None);
        assert_eq!(m.pending_withdrawal(), Some("switched away"));
        assert_eq!(
            m.step(ReceiverEvent::Withdraw {
                why: "later",
                was_passthrough: false,
            }),
            vec![ReceiverEffect::Withdrawn {
                why: "switched away",
                was_passthrough: true,
            }]
        );
        assert_eq!(m.pending_withdrawal(), None);
        assert_eq!(m.step(ReceiverEvent::Reset), Vec::new());
    }

    #[test]
    fn receiver_machine_deferred_downgrade_preserves_watch_and_escalates_cleanly() {
        let mut m = ReceiverMachine::new();
        assert_eq!(
            m.step(ReceiverEvent::Install(ReceiverState::Planned {
                plan: ReceiverAudioPlan::HbrDts { output: "external_arc".into() },
                output: "external_arc".into(),
                pref: ReceiverAudio::Hbr,
                offer: ReceiverOffer::DtsCoreAndHbr,
                hbr_admitted: true,
                watch_token: Some(15),
            })),
            Vec::new()
        );
        // Deferring HBR downgrade on ARC -> optical keeps watch token 15 alive and strips HBR admission.
        assert_eq!(
            m.step(ReceiverEvent::DeferDowngrade {
                why: "switched to optical",
                output: "external_optical".into(),
            }),
            Vec::new()
        );
        assert!(m.is_watch_active());
        assert_eq!(m.watch_token(), Some(15));
        assert_eq!(m.admission(), ReceiverAdmission { dts_core: true, hbr: false, hbr_dts: false });
        assert_eq!(m.plan(), ReceiverAudioPlan::Standard);
        assert_eq!(m.pending_downgrade(), Some(("switched to optical", "external_optical")));

        // Completing the deferred downgrade preserves watch token 15 and moves to DtsCore on optical.
        assert_eq!(
            m.step(ReceiverEvent::DowngradeHbr {
                why: "later",
                output: "external_optical".into(),
                next_plan: ReceiverAudioPlan::DtsCore { output: "external_optical".into() },
            }),
            vec![ReceiverEffect::Downgraded { why: "switched to optical" }]
        );
        assert_eq!(m.watch_token(), Some(15));
        assert_eq!(m.plan(), ReceiverAudioPlan::DtsCore { output: "external_optical".into() });
        assert_eq!(m.pending_downgrade(), None);

        // Escalation: if DeferWithdraw arrives during PendingDowngrade (e.g. switched to
        // tv_speaker before Load returns), watch token 15 is stopped immediately AND
        // `was_passthrough = true` is preserved even if the caller passed `false` (because
        // `PendingDowngrade::plan()` returns `Standard`).
        assert_eq!(
            m.step(ReceiverEvent::DeferDowngrade {
                why: "switched to optical",
                output: "external_optical".into(),
            }),
            Vec::new()
        );
        assert_eq!(
            m.step(ReceiverEvent::DeferWithdraw {
                why: "switched to tv_speaker",
                was_passthrough: false,
            }),
            vec![ReceiverEffect::StopWatch(15)]
        );
        assert!(!m.is_watch_active());
        assert_eq!(m.watch_token(), None);
        assert_eq!(m.pending_downgrade(), None);
        assert_eq!(m.pending_withdrawal(), Some("switched to tv_speaker"));
        assert_eq!(
            m.step(ReceiverEvent::Withdraw {
                why: "after load",
                was_passthrough: false,
            }),
            vec![ReceiverEffect::Withdrawn {
                why: "switched to tv_speaker",
                was_passthrough: true,
            }]
        );
    }
}

//! Pure receiver passthrough admission, planning, watch-status classification, and
//! single-writer session lifecycle machine ([`ReceiverMachine`]).
//!
//! No IO, no globals, no `cfg(test)` forks: the resolve worker supplies the initial
//! `WatchStart` answer and the pump supplies each `WatchStatus` poll; this module
//! decides `ReceiverAdmission`, `ReceiverAudioPlan`, withdrawal reasons, and
//! [`ReceiverEffect::StopWatch`] effects once.
#![deny(clippy::wildcard_enum_match_arm)]

use plx_os::devcaps::{ReceiverAdmission, AUDIO_RATE_CEILING, DTS_HD_CHANNELS};
use plx_os::tv::sound::{receiver_output, ReceiverOffer, WatchStart, WatchStatus};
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
}

/// Pure check of all non-IO press gates for receiver passthrough admission.
pub fn eligible_for_admission(gates: AdmissionGates) -> bool {
    gates.pref.allows_dts_core()
        && gates.offer.supports_dts_core()
        && gates.uri_engine == UriEngine::Off
        && gates.feed_original_eligible
        && !gates.is_live
        && !gates.is_preview
        && gates.direct_play_mode == DirectPlayMode::Auto
        && matches!(gates.quality, PlaybackQuality::Auto | PlaybackQuality::Original)
        && gates.rate_permille == RATE_NORMAL
}

/// Combine the press gates with the sound-output watch's initial reply to produce the
/// session's typed [`ReceiverAdmission`] and confirmed receiver output name.
/// Fails closed on any non-receiver output or watch failure/refusal.
pub fn admit_from_watch(
    gates: AdmissionGates,
    watch: &WatchStart,
) -> (ReceiverAdmission, Option<String>) {
    if !eligible_for_admission(gates) {
        return (ReceiverAdmission::NONE, None);
    }
    match watch {
        WatchStart::Active(output) if receiver_output(output) => {
            (ReceiverAdmission { dts_core: true }, Some(output.clone()))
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
    pub output: Option<&'a str>,
    pub feed_engine: bool,
    pub direct_play: bool,
    pub direct_play_mode: DirectPlayMode,
    pub rate_permille: i32,
    pub codec: &'a str,
    pub channels: i64,
    pub sample_rate: i64,
}

/// Decide the receiver passthrough plan for one chosen audio track.
pub fn plan(input: PlanInput<'_>) -> ReceiverAudioPlan {
    if !input.pref.allows_dts_core()
        || !input.offer.supports_dts_core()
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
    if plx_os::devcaps::audio_codec_id(input.codec) == "dts"
        && input.sample_rate == i64::from(AUDIO_RATE_CEILING)
        && (0..=i64::from(DTS_HD_CHANNELS)).contains(&input.channels)
    {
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
    /// `plan` tracks the currently playing audio track (`DtsCore` for 48 kHz DTS, `Standard`
    /// for e.g. AC-3 so native AC-3 <-> DTS switches re-plan cleanly).
    Planned {
        plan: ReceiverAudioPlan,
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
            Self::Planned { .. } => ReceiverAdmission { dts_core: true },
            Self::Off | Self::PendingWithdraw { .. } | Self::Refused { .. } => {
                ReceiverAdmission::NONE
            }
        }
    }

    pub fn plan(&self) -> ReceiverAudioPlan {
        match self {
            Self::Planned { plan, .. } => plan.clone(),
            Self::Off | Self::PendingWithdraw { .. } | Self::Refused { .. } => {
                ReceiverAudioPlan::Standard
            }
        }
    }

    pub fn is_watch_active(&self) -> bool {
        match self {
            Self::Planned { .. } => true,
            Self::Off | Self::PendingWithdraw { .. } | Self::Refused { .. } => false,
        }
    }

    pub fn pending_withdrawal(&self) -> Option<&'static str> {
        match self {
            Self::PendingWithdraw { why, .. } => Some(*why),
            Self::Off | Self::Planned { .. } | Self::Refused { .. } => None,
        }
    }

    pub fn watch_token(&self) -> Option<u64> {
        match self {
            Self::Planned { watch_token, .. } => *watch_token,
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
    /// Update the per-track plan (`DtsCore` vs `Standard`) while `Planned`.
    SetPlan(ReceiverAudioPlan),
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

    pub fn pending_withdrawal(&self) -> Option<&'static str> {
        self.state.pending_withdrawal()
    }

    pub fn watch_token(&self) -> Option<u64> {
        self.state.watch_token()
    }

    pub fn planned_config(&self) -> Option<(&str, ReceiverAudio, ReceiverOffer)> {
        match &self.state {
            ReceiverState::Planned { output, pref, offer, .. } => {
                Some((output.as_str(), *pref, *offer))
            }
            ReceiverState::Off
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
                        watch_token,
                    } => {
                        let next_plan = match plan {
                            ReceiverAudioPlan::DtsCore { output: _ } => {
                                ReceiverAudioPlan::DtsCore { output: new_output.clone() }
                            }
                            ReceiverAudioPlan::Standard => ReceiverAudioPlan::Standard,
                        };
                        ReceiverState::Planned {
                            plan: next_plan,
                            output: new_output,
                            pref,
                            offer,
                            watch_token,
                        }
                    }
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
                        watch_token,
                    } => ReceiverState::Planned {
                        plan: next_plan,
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
                    ReceiverState::Off
                    | ReceiverState::PendingWithdraw { .. }
                    | ReceiverState::Refused { .. } => {}
                }
            }
            ReceiverEvent::Abandon { why } => {
                match &self.state {
                    ReceiverState::Planned { watch_token, .. } => {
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

/// What the player pump should do after [`super::withdraw_receiver`] withdraws passthrough.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiverWithdrawal {
    /// Session was not in `Planned` state; nothing changed.
    NotActive,
    /// Session was `Planned` but current track was already `Standard` (e.g. AC-3); no reload needed.
    Quiet,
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
        }
    }

    #[test]
    fn admission_gates_require_every_precondition_and_confirmed_receiver_output() {
        let base = eligible_gates();
        assert!(eligible_for_admission(base));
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
        assert!(admit.dts_core);
        assert_eq!(out.as_deref(), Some("external_arc"));

        let (admit_opt, out_opt) = admit_from_watch(base, &WatchStart::Active("external_optical".into()));
        assert!(admit_opt.dts_core);
        assert_eq!(out_opt.as_deref(), Some("external_optical"));

        for fail in [
            WatchStart::Active("tv_speaker".into()),
            WatchStart::Active("tv_speaker_optical_arc".into()),
            WatchStart::Active("bt_soundbar".into()),
            WatchStart::Refused,
            WatchStart::Disconnected,
            WatchStart::Unavailable,
        ] {
            let (admit, out) = admit_from_watch(base, &fail);
            assert!(!admit.dts_core, "{fail:?} must fail closed");
            assert!(out.is_none());
        }
    }

    #[test]
    fn planner_picks_dts_core_only_for_48k_dts_on_feed_auto_direct_play() {
        let base = PlanInput {
            pref: ReceiverAudio::DtsCore,
            offer: ReceiverOffer::DtsCore,
            output: Some("external_arc_bno"),
            feed_engine: true,
            direct_play: true,
            direct_play_mode: DirectPlayMode::Auto,
            rate_permille: RATE_NORMAL,
            codec: "dca",
            channels: 8,
            sample_rate: 48_000,
        };
        assert_eq!(
            plan(base),
            ReceiverAudioPlan::DtsCore { output: "external_arc_bno".into() }
        );
        assert_eq!(
            plan(PlanInput { codec: "dts", channels: 6, ..base }),
            ReceiverAudioPlan::DtsCore { output: "external_arc_bno".into() }
        );
        assert_eq!(plan(PlanInput { sample_rate: 44_100, ..base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { sample_rate: 96_000, ..base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { channels: 10, ..base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { codec: "ac3", ..base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { codec: "truehd", ..base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { direct_play: false, ..base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { feed_engine: false, ..base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { direct_play_mode: DirectPlayMode::Forced, ..base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { rate_permille: 1500, ..base }), ReceiverAudioPlan::Standard);
        assert_eq!(plan(PlanInput { output: Some("tv_speaker_optical_arc"), ..base }), ReceiverAudioPlan::Standard);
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
            audio_track_direct_plays, begin_attempt_for_test, receiver_plan, receiver_watch_active,
            set_carried_audio_for_test, set_direct_play_mode_for_test, set_receiver_state_for_test,
            stream_pcm, stream_pcm_is_lossy, update_receiver_output, withdraw_receiver, CarriedAudio,
            DirectPlayMode, PcmFormat, PlaybackSession,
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
                plan: ReceiverAudioPlan::DtsCore { output: "external_arc".into() },
                output: "external_arc".into(),
                pref: ReceiverAudio::DtsCore,
                offer: ReceiverOffer::DtsCore,
                watch_token: Some(7),
            })),
            Vec::new()
        );
        assert_eq!(m.watch_token(), Some(7));

        // Installing a new token stops the displaced watch token.
        assert_eq!(
            m.step(ReceiverEvent::Install(ReceiverState::Planned {
                plan: ReceiverAudioPlan::DtsCore { output: "external_arc".into() },
                output: "external_arc".into(),
                pref: ReceiverAudio::DtsCore,
                offer: ReceiverOffer::DtsCore,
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
}

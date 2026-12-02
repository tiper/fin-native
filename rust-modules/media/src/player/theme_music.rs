//! Pure state machine governing background theme music on Detail pages.
//!
//! Sans-IO (`ci/check-deps.sh`): this module starts no threads, touches no clocks or audio
//! hardware, and performs no HTTP/FFmpeg calls. The app loop feeds [`ThemeInput`] events and
//! executes the returned [`ThemeFx`] effects.
#![deny(clippy::wildcard_enum_match_arm)]

use std::sync::Arc;

use plx_plex::plex::session::DetailAutoplay;
use plx_plex::plex::ServerId;

/// Uniquely identifies a theme song for continuity and play-once suppression.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThemeKey {
    pub sid: ServerId,
    pub path: String,
}

/// What theme music the top UI stack wants right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesiredTheme {
    /// Not on a Detail page with theme music (or covered by an opaque screen such as Settings).
    None,
    /// Detail page is on top while its metadata slot is still loading (e.g. Show <-> Episode).
    Hold,
    /// Active Detail page wants this `(sid, theme_path)` played once per continuous visit.
    Theme(ThemeKey),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeInput {
    Sync {
        desired: DesiredTheme,
        pref: DetailAutoplay,
        player_idle: bool,
        preview_active: bool,
        foreground: bool,
    },
    /// Immediate cut triggered by video/trailer start, suspend, profile switch, or sign-out.
    StopImmediate,
    FetchDone {
        gen: u64,
        key: ThemeKey,
        pcm: Result<Arc<[u8]>, String>,
    },
    /// Emitted when the audio sink finishes natural playback (with tail fade) or a leave fade-out.
    PlaybackFinished,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeFx {
    StartFetch { gen: u64, key: ThemeKey },
    PlayPcm { pcm: Arc<[u8]> },
    BeginFadeOut,
    StopSink,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading { gen: u64, key: ThemeKey },
    Playing { key: ThemeKey },
    FadingOut { key: ThemeKey },
}

/// Sans-IO machine managing detail theme playback, cross-episode continuity, play-once per
/// visit suppression, fade-outs, and immediate cuts.
pub struct ThemeMusicMachine {
    phase: Phase,
    next_gen: u64,
    completed_visit: Option<ThemeKey>,
}

impl Default for ThemeMusicMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl ThemeMusicMachine {
    pub fn new() -> Self {
        Self { phase: Phase::Idle, next_gen: 1, completed_visit: None }
    }

    pub fn step(&mut self, input: ThemeInput) -> Vec<ThemeFx> {
        let mut fx = Vec::new();
        self.transition(input, &mut fx);
        fx
    }

    fn transition(&mut self, input: ThemeInput, fx: &mut Vec<ThemeFx>) {
        match input {
            ThemeInput::StopImmediate => {
                self.completed_visit = None;
                match &self.phase {
                    Phase::Idle => {}
                    Phase::Loading { .. } => {
                        self.phase = Phase::Idle;
                        self.next_gen = self.next_gen.wrapping_add(1).max(1);
                    }
                    Phase::Playing { .. } | Phase::FadingOut { .. } => {
                        self.phase = Phase::Idle;
                        fx.push(ThemeFx::StopSink);
                    }
                }
            }
            ThemeInput::PlaybackFinished => match &self.phase {
                Phase::Idle | Phase::Loading { .. } => {}
                Phase::Playing { key } => {
                    self.completed_visit = Some(key.clone());
                    self.phase = Phase::Idle;
                }
                Phase::FadingOut { .. } => {
                    self.phase = Phase::Idle;
                }
            },
            ThemeInput::FetchDone { gen, key, pcm } => {
                let matches = matches!(&self.phase, Phase::Loading { gen: g, .. } if *g == gen);
                if matches {
                    match pcm {
                        Ok(bytes) => {
                            self.phase = Phase::Playing { key };
                            fx.push(ThemeFx::PlayPcm { pcm: bytes });
                        }
                        Err(_) => {
                            // Suppress retries for the rest of this continuous Detail visit.
                            self.completed_visit = Some(key);
                            self.phase = Phase::Idle;
                        }
                    }
                }
            }
            ThemeInput::Sync { desired, pref, player_idle, preview_active, foreground } => {
                if !player_idle || preview_active || !foreground {
                    self.completed_visit = None;
                    match &self.phase {
                        Phase::Idle => {}
                        Phase::Loading { .. } => {
                            self.phase = Phase::Idle;
                            self.next_gen = self.next_gen.wrapping_add(1).max(1);
                        }
                        Phase::Playing { .. } | Phase::FadingOut { .. } => {
                            self.phase = Phase::Idle;
                            fx.push(ThemeFx::StopSink);
                        }
                    }
                    return;
                }
                if pref != DetailAutoplay::ThemeMusic {
                    self.completed_visit = None;
                    match &self.phase {
                        Phase::Idle | Phase::FadingOut { .. } => {}
                        Phase::Loading { .. } => {
                            self.phase = Phase::Idle;
                            self.next_gen = self.next_gen.wrapping_add(1).max(1);
                        }
                        Phase::Playing { key } => {
                            self.phase = Phase::FadingOut { key: key.clone() };
                            fx.push(ThemeFx::BeginFadeOut);
                        }
                    }
                    return;
                }

                match desired {
                    DesiredTheme::Hold => {}
                    DesiredTheme::None => {
                        self.completed_visit = None;
                        match &self.phase {
                            Phase::Idle | Phase::FadingOut { .. } => {}
                            Phase::Loading { .. } => {
                                self.phase = Phase::Idle;
                                self.next_gen = self.next_gen.wrapping_add(1).max(1);
                            }
                            Phase::Playing { key } => {
                                self.phase = Phase::FadingOut { key: key.clone() };
                                fx.push(ThemeFx::BeginFadeOut);
                            }
                        }
                    }
                    DesiredTheme::Theme(want) => {
                        if self.completed_visit.as_ref() == Some(&want) {
                            return;
                        }
                        self.completed_visit = None;
                        match &self.phase {
                            Phase::Loading { key, .. } | Phase::Playing { key } if *key == want => {}
                            Phase::Idle | Phase::Loading { .. } => {
                                let gen = self.next_gen;
                                self.next_gen = self.next_gen.wrapping_add(1).max(1);
                                self.phase = Phase::Loading { gen, key: want.clone() };
                                fx.push(ThemeFx::StartFetch { gen, key: want });
                            }
                            Phase::Playing { .. } | Phase::FadingOut { .. } => {
                                let gen = self.next_gen;
                                self.next_gen = self.next_gen.wrapping_add(1).max(1);
                                self.phase = Phase::Loading { gen, key: want.clone() };
                                fx.push(ThemeFx::StopSink);
                                fx.push(ThemeFx::StartFetch { gen, key: want });
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(path: &str) -> ThemeKey {
        ThemeKey { sid: ServerId::from_raw(1), path: path.into() }
    }

    fn sync_theme(desired: DesiredTheme, pref: DetailAutoplay) -> ThemeInput {
        ThemeInput::Sync { desired, pref, player_idle: true, preview_active: false, foreground: true }
    }

    #[test]
    fn plays_once_per_visit_and_replays_after_leaving_or_playback_cut() {
        let mut m = ThemeMusicMachine::new();
        let show = key("/library/metadata/10/theme/1");
        let pcm: Arc<[u8]> = Arc::from(vec![1u8; 64]);

        // 1. Enter Detail with ThemeMusic enabled -> fetches then plays.
        let fx = m.step(sync_theme(DesiredTheme::Theme(show.clone()), DetailAutoplay::ThemeMusic));
        let [ThemeFx::StartFetch { gen, key: k }] = fx.as_slice() else { panic!("{fx:?}") };
        assert_eq!(k, &show);
        let gen = *gen;

        let fx = m.step(ThemeInput::FetchDone { gen, key: show.clone(), pcm: Ok(Arc::clone(&pcm)) });
        assert_eq!(fx, vec![ThemeFx::PlayPcm { pcm: Arc::clone(&pcm) }]);

        // 2. Staying on Detail doesn't re-trigger even after natural completion.
        assert!(m.step(sync_theme(DesiredTheme::Theme(show.clone()), DetailAutoplay::ThemeMusic)).is_empty());
        assert!(m.step(ThemeInput::PlaybackFinished).is_empty());
        assert!(m.step(sync_theme(DesiredTheme::Theme(show.clone()), DetailAutoplay::ThemeMusic)).is_empty());

        // 3. Leaving Detail clears play-once suppression; returning plays again.
        assert!(m.step(sync_theme(DesiredTheme::None, DetailAutoplay::ThemeMusic)).is_empty());
        let fx = m.step(sync_theme(DesiredTheme::Theme(show.clone()), DetailAutoplay::ThemeMusic));
        assert!(matches!(fx.as_slice(), [ThemeFx::StartFetch { .. }]));

        // 4. StopImmediate (e.g. Play / Play Trailer) cuts immediately & allows replay on return.
        let [ThemeFx::StartFetch { gen, .. }] = fx.as_slice() else { unreachable!() };
        m.step(ThemeInput::FetchDone { gen: *gen, key: show.clone(), pcm: Ok(Arc::clone(&pcm)) });
        assert_eq!(m.step(ThemeInput::StopImmediate), vec![ThemeFx::StopSink]);
        assert!(m.step(ThemeInput::PlaybackFinished).is_empty());
        let fx = m.step(sync_theme(DesiredTheme::Theme(show), DetailAutoplay::ThemeMusic));
        assert!(matches!(fx.as_slice(), [ThemeFx::StartFetch { .. }]));
    }

    #[test]
    fn show_episode_hold_continues_seamlessly_without_restart() {
        let mut m = ThemeMusicMachine::new();
        let theme = key("/library/metadata/10/theme/1");
        let pcm: Arc<[u8]> = Arc::from(vec![2u8; 64]);

        let fx = m.step(sync_theme(DesiredTheme::Theme(theme.clone()), DetailAutoplay::ThemeMusic));
        let [ThemeFx::StartFetch { gen, .. }] = fx.as_slice() else { unreachable!() };
        m.step(ThemeInput::FetchDone { gen: *gen, key: theme.clone(), pcm: Ok(pcm) });

        // Pushing Episode while DetailSlot::Waiting keeps playing cleanly.
        assert!(m.step(sync_theme(DesiredTheme::Hold, DetailAutoplay::ThemeMusic)).is_empty());
        // Episode loads with grandparentTheme matching the show's theme -> still no restart.
        assert!(m.step(sync_theme(DesiredTheme::Theme(theme), DetailAutoplay::ThemeMusic)).is_empty());
    }

    #[test]
    fn leaving_fades_out_and_returning_early_restarts_cleanly() {
        let mut m = ThemeMusicMachine::new();
        let theme = key("/library/metadata/10/theme/1");
        let pcm: Arc<[u8]> = Arc::from(vec![3u8; 64]);

        let fx = m.step(sync_theme(DesiredTheme::Theme(theme.clone()), DetailAutoplay::ThemeMusic));
        let [ThemeFx::StartFetch { gen, .. }] = fx.as_slice() else { unreachable!() };
        m.step(ThemeInput::FetchDone { gen: *gen, key: theme.clone(), pcm: Ok(pcm) });

        // Open opaque Settings -> fade out.
        assert_eq!(m.step(sync_theme(DesiredTheme::None, DetailAutoplay::ThemeMusic)), vec![ThemeFx::BeginFadeOut]);
        // Re-sync while still fading stays in fade-out.
        assert!(m.step(sync_theme(DesiredTheme::None, DetailAutoplay::ThemeMusic)).is_empty());
        // Return to Detail before fade ended -> stops sink and fetches again cleanly.
        let fx = m.step(sync_theme(DesiredTheme::Theme(theme), DetailAutoplay::ThemeMusic));
        assert!(matches!(fx.as_slice(), [ThemeFx::StopSink, ThemeFx::StartFetch { .. }]));
    }

    #[test]
    fn stale_fetch_after_leave_or_switch_is_ignored() {
        let mut m = ThemeMusicMachine::new();
        let a = key("/library/metadata/10/theme/1");
        let b = key("/library/metadata/20/theme/2");
        let pcm: Arc<[u8]> = Arc::from(vec![4u8; 32]);

        let fx = m.step(sync_theme(DesiredTheme::Theme(a.clone()), DetailAutoplay::ThemeMusic));
        let [ThemeFx::StartFetch { gen: gen_a, .. }] = fx[..] else { panic!("{fx:?}") };

        // User moves quickly to show B before A finished fetching.
        let fx_b = m.step(sync_theme(DesiredTheme::Theme(b), DetailAutoplay::ThemeMusic));
        assert!(matches!(fx_b.as_slice(), [ThemeFx::StartFetch { .. }]));

        // Stale A arrival must not start playback.
        assert!(m.step(ThemeInput::FetchDone { gen: gen_a, key: a, pcm: Ok(pcm) }).is_empty());
    }

    #[test]
    fn setting_other_than_theme_music_fades_out_and_never_starts() {
        let mut m = ThemeMusicMachine::new();
        let a = key("/library/metadata/10/theme/1");
        let pcm: Arc<[u8]> = Arc::from(vec![5u8; 32]);

        assert!(m.step(sync_theme(DesiredTheme::Theme(a.clone()), DetailAutoplay::Trailers)).is_empty());
        assert!(m.step(sync_theme(DesiredTheme::Theme(a.clone()), DetailAutoplay::Off)).is_empty());

        let fx = m.step(sync_theme(DesiredTheme::Theme(a.clone()), DetailAutoplay::ThemeMusic));
        let [ThemeFx::StartFetch { gen, .. }] = fx.as_slice() else { panic!("{fx:?}") };
        m.step(ThemeInput::FetchDone { gen: *gen, key: a.clone(), pcm: Ok(pcm) });

        // Flipping setting off while active triggers fade-out.
        assert_eq!(m.step(sync_theme(DesiredTheme::Theme(a), DetailAutoplay::Trailers)), vec![ThemeFx::BeginFadeOut]);
    }
}

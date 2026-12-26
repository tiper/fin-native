//! Pure Sans-IO state machine for the Starfish video-plane bind lifecycle.
//!
//! Owns the platform transition between `SinkPhase::Opening` (`Opening`), `SinkPhase::Priming`
//! (`Priming`), `SinkPhase::Prepared` (`Bound`), and `SinkPhase::Presenting` (`Streaming`):
//!
//! - webOS 4 (`VP_ACB`): `Opening -> Priming -> Bound -> Streaming` (`bound_at_frames` waits for a
//!   tick after `plane_start` before `plane_shows` reports the picture on panel).
//! - webOS 5+ (`VP_EXPORTED`): `Opening -> Streaming` directly on `LoadCompleted`, emitting
//!   `BindEffect::PlaceExported` immediately and re-emitting it if the coded raster updates later.
#![deny(clippy::wildcard_enum_match_arm)]

use plx_playback_contract::packet_sink::SinkPhase;

/// Lifecycle state of the Starfish plane bind sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BindState {
    #[default]
    Opening,
    /// Load completed on the ACB route (`VP_ACB`); waiting for `media_id` and plane ownership grant.
    Priming,
    /// ACB `plane_bind` (and optional Atmos metadata) completed; waiting for frames and
    /// `sourceInfo` before calling `setMediaVideoData` and starting the plane window.
    Bound,
    /// Plane is presenting (`VP_EXPORTED` skipped `Bound`; `VP_ACB` entered after `setMediaVideoData`
    /// and `plane_start`).
    Streaming {
        /// ACB route: `frames` at the instant `plane_start` ran; cleared once a later tick differs.
        bound_at_frames: Option<i32>,
        /// webOS 5+ (`VP_EXPORTED`): last source raster handed to `place_window`; `(0, 0)` on ACB.
        placed_src: (i32, i32),
    },
}

/// Inputs advancing [`StarfishAcbBindMachine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindEvent {
    Reset,
    LoadCompleted { exported: bool, raster: (i32, i32) },
    PlaneAbsent,
    AcbBound,
    VideoDataSent {
        accepted: bool,
        frames: i32,
        paused: bool,
        seek_preroll: bool,
    },
    FramesUpdated { frames: i32 },
    ExportedRasterUpdated { raster: (i32, i32) },
}

/// Side effects emitted by [`StarfishAcbBindMachine::transition`] for the runtime shell to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindEffect {
    PlaceExported { src: (i32, i32) },
    StartAcbWindow,
    ForgetDisplayedBeforeBind,
    PauseAcb,
}

/// Pure single-writer Sans-IO machine for the Starfish ACB / Exported plane bind sequence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StarfishAcbBindMachine {
    state: BindState,
}

impl StarfishAcbBindMachine {
    pub fn new() -> Self {
        Self { state: BindState::Opening }
    }

    pub fn step(&mut self, event: BindEvent) -> Vec<BindEffect> {
        let mut fx = Vec::new();
        self.transition(event, &mut fx);
        fx
    }

    pub fn step_into(&mut self, event: BindEvent, fx: &mut Vec<BindEffect>) {
        self.transition(event, fx);
    }

    pub fn state(&self) -> BindState {
        self.state
    }

    pub fn is_opening(&self) -> bool {
        matches!(self.state, BindState::Opening)
    }

    pub fn phase(&self) -> SinkPhase {
        match self.state {
            BindState::Opening => SinkPhase::Opening,
            BindState::Priming => SinkPhase::Priming,
            BindState::Bound => SinkPhase::Prepared,
            BindState::Streaming { .. } => SinkPhase::Presenting,
        }
    }

    pub fn bound_at_frames(&self) -> Option<i32> {
        match self.state {
            BindState::Streaming { bound_at_frames, .. } => bound_at_frames,
            BindState::Opening | BindState::Priming | BindState::Bound => None,
        }
    }

    pub fn placed_src(&self) -> (i32, i32) {
        match self.state {
            BindState::Streaming { placed_src, .. } => placed_src,
            BindState::Opening | BindState::Priming | BindState::Bound => (0, 0),
        }
    }

    pub fn plane_shows(&self, acb_plane: bool, frames: i32) -> bool {
        if !acb_plane {
            return true;
        }
        matches!(
            self.state,
            BindState::Streaming { bound_at_frames, .. }
                if bound_at_frames.is_none_or(|at| frames != at)
        )
    }

    fn transition(&mut self, event: BindEvent, fx: &mut Vec<BindEffect>) {
        match event {
            BindEvent::Reset => {
                self.state = BindState::Opening;
            }
            BindEvent::LoadCompleted { exported, raster } => match self.state {
                BindState::Opening => {
                    if exported {
                        let src = if raster.0 > 0 && raster.1 > 0 {
                            raster
                        } else {
                            (1920, 1080)
                        };
                        fx.push(BindEffect::PlaceExported { src });
                        self.state = BindState::Streaming {
                            bound_at_frames: None,
                            placed_src: src,
                        };
                    } else {
                        self.state = BindState::Priming;
                    }
                }
                BindState::Priming | BindState::Bound | BindState::Streaming { .. } => {}
            },
            BindEvent::PlaneAbsent => match self.state {
                BindState::Opening | BindState::Priming => {
                    self.state = BindState::Streaming {
                        bound_at_frames: None,
                        placed_src: (0, 0),
                    };
                }
                BindState::Bound | BindState::Streaming { .. } => {}
            },
            BindEvent::AcbBound => match self.state {
                BindState::Priming => {
                    self.state = BindState::Bound;
                }
                BindState::Opening | BindState::Bound | BindState::Streaming { .. } => {}
            },
            BindEvent::VideoDataSent {
                accepted,
                frames,
                paused,
                seek_preroll,
            } => match self.state {
                BindState::Bound => {
                    if accepted {
                        fx.push(BindEffect::StartAcbWindow);
                        fx.push(BindEffect::ForgetDisplayedBeforeBind);
                        if paused && !seek_preroll {
                            fx.push(BindEffect::PauseAcb);
                        }
                        self.state = BindState::Streaming {
                            bound_at_frames: Some(frames),
                            placed_src: (0, 0),
                        };
                    }
                }
                BindState::Opening | BindState::Priming | BindState::Streaming { .. } => {}
            },
            BindEvent::FramesUpdated { frames } => match self.state {
                BindState::Streaming {
                    bound_at_frames: Some(at),
                    placed_src,
                } => {
                    if frames != at {
                        self.state = BindState::Streaming {
                            bound_at_frames: None,
                            placed_src,
                        };
                    }
                }
                BindState::Opening
                | BindState::Priming
                | BindState::Bound
                | BindState::Streaming { bound_at_frames: None, .. } => {}
            },
            BindEvent::ExportedRasterUpdated { raster } => match self.state {
                BindState::Streaming {
                    bound_at_frames,
                    placed_src,
                } => {
                    if placed_src != (0, 0)
                        && raster.0 > 0
                        && raster.1 > 0
                        && raster != placed_src
                    {
                        fx.push(BindEffect::PlaceExported { src: raster });
                        self.state = BindState::Streaming {
                            bound_at_frames,
                            placed_src: raster,
                        };
                    }
                }
                BindState::Opening | BindState::Priming | BindState::Bound => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acb_route_walks_opening_priming_bound_streaming_and_clears_tick_gate() {
        let mut m = StarfishAcbBindMachine::new();
        assert_eq!(m.phase(), SinkPhase::Opening);

        assert!(m.step(BindEvent::LoadCompleted { exported: false, raster: (0, 0) }).is_empty());
        assert_eq!(m.phase(), SinkPhase::Priming);

        assert!(m.step(BindEvent::AcbBound).is_empty());
        assert_eq!(m.phase(), SinkPhase::Prepared);
        assert!(!m.plane_shows(true, 2));

        // Rejected setMediaVideoData keeps Prepared.
        assert!(m
            .step(BindEvent::VideoDataSent {
                accepted: false,
                frames: 2,
                paused: false,
                seek_preroll: false,
            })
            .is_empty());
        assert_eq!(m.phase(), SinkPhase::Prepared);

        // Accepted setMediaVideoData while paused mirrors pause after starting window.
        let fx = m.step(BindEvent::VideoDataSent {
            accepted: true,
            frames: 2,
            paused: true,
            seek_preroll: false,
        });
        assert_eq!(
            fx,
            vec![
                BindEffect::StartAcbWindow,
                BindEffect::ForgetDisplayedBeforeBind,
                BindEffect::PauseAcb,
            ]
        );
        assert_eq!(m.phase(), SinkPhase::Presenting);
        assert_eq!(m.bound_at_frames(), Some(2));
        assert!(!m.plane_shows(true, 2));

        // Next frame clears bound_at_frames gate.
        assert!(m.step(BindEvent::FramesUpdated { frames: 3 }).is_empty());
        assert_eq!(m.bound_at_frames(), None);
        assert!(m.plane_shows(true, 3));
    }

    #[test]
    fn exported_route_skips_prepared_and_updates_raster_in_place() {
        let mut m = StarfishAcbBindMachine::new();
        let fx = m.step(BindEvent::LoadCompleted {
            exported: true,
            raster: (0, 0),
        });
        assert_eq!(fx, vec![BindEffect::PlaceExported { src: (1920, 1080) }]);
        assert_eq!(m.phase(), SinkPhase::Presenting);
        assert_eq!(m.placed_src(), (1920, 1080));
        assert!(m.plane_shows(false, 0));

        let fx = m.step(BindEvent::ExportedRasterUpdated { raster: (3840, 2160) });
        assert_eq!(fx, vec![BindEffect::PlaceExported { src: (3840, 2160) }]);
        assert_eq!(m.placed_src(), (3840, 2160));
    }

    #[test]
    fn absent_plane_advances_to_presenting_without_window_or_acb_effects() {
        let mut m = StarfishAcbBindMachine::new();
        assert!(m.step(BindEvent::PlaneAbsent).is_empty());
        assert_eq!(m.phase(), SinkPhase::Presenting);
        assert_eq!(m.bound_at_frames(), None);
        assert_eq!(m.placed_src(), (0, 0));
        assert!(m.plane_shows(false, 0));

        // Also recovers from Priming if PlaneAbsent arrives after LoadCompleted.
        m.step(BindEvent::Reset);
        assert!(m.step(BindEvent::LoadCompleted { exported: false, raster: (0, 0) }).is_empty());
        assert_eq!(m.phase(), SinkPhase::Priming);
        assert!(m.step(BindEvent::PlaneAbsent).is_empty());
        assert_eq!(m.phase(), SinkPhase::Presenting);
    }
}

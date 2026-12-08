use super::watch_party_media::parse_reference;
use super::watch_party_tracker::{Expect, Progress};
use plx_media::player::adapter::PlayerAdapter;
use plx_media::player::PlaybackState;
use plx_media::route::PlaybackSession;
use plx_owp::party::{HostError, PlayerAction, Reads};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlayingFile {
    pub machine: String,
    pub rating_key: String,
    pub part_id: i64,
}

impl PlayingFile {
    pub(crate) fn is(&self, reference: &str) -> bool {
        parse_reference(reference).is_some_and(|(machine, rating_key, _)| machine == self.machine && rating_key == self.rating_key)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Observed {
    pub reads: Reads,
    pub progress: Progress,
}

pub(crate) trait PlayerPort {
    fn file(&self) -> Option<PlayingFile>;
    fn observe(&self) -> Observed;
    fn run(&mut self, action: PlayerAction) -> Result<Option<Expect>, HostError>;
    fn can_set_rate(&self) -> bool;
    fn in_player(&self) -> bool;
}

pub(crate) struct NoPlayer;

impl PlayerPort for NoPlayer {
    fn file(&self) -> Option<PlayingFile> {
        None
    }

    fn observe(&self) -> Observed {
        Observed {
            reads: Reads { position_ms: 0, paused: true, buffering: true, duration_ms: None, first_frame_shown: false, seek_accuracy_ms: 0 },
            progress: Progress { settled: false, paused: true, rate_permille: None },
        }
    }

    fn run(&mut self, _action: PlayerAction) -> Result<Option<Expect>, HostError> {
        Err(HostError::new("no player is open"))
    }

    fn can_set_rate(&self) -> bool {
        false
    }

    fn in_player(&self) -> bool {
        false
    }
}

pub(crate) struct LivePlayer<'a> {
    pub session: &'a mut PlaybackSession,
    pub adapter: &'a mut PlayerAdapter,
    pub in_player: bool,
}

impl PlayerPort for LivePlayer<'_> {
    fn file(&self) -> Option<PlayingFile> {
        let ps = &*self.session;
        let watchable = self.in_player
            && !plx_media::route::is_live(ps)
            && !plx_media::route::is_preview(ps)
            && matches!(plx_media::route::cur_kind(ps), "movie" | "episode" | "clip")
            && !matches!(plx_media::player::state(ps), PlaybackState::Error | PlaybackState::Resolving)
            && !plx_media::route::play_pending();
        if !watchable {
            return None;
        }
        let rating_key = plx_media::route::cur_rk(ps);
        let machine = plx_plex::plex::client_for(plx_media::route::cur_sid(ps))?.machine_id().to_owned();
        let part_id = plx_media::route::cur_part_id(ps);
        (!rating_key.is_empty() && !machine.is_empty()).then_some(PlayingFile { machine, rating_key, part_id })
    }

    fn observe(&self) -> Observed {
        let ps = &*self.session;
        let shown = matches!(plx_media::player::state(ps), PlaybackState::Playing | PlaybackState::Paused);
        let rebuffering = plx_media::player::rebuffering(ps).unwrap_or(false);
        let paused = plx_media::player::transport::viewer_paused_for(ps, self.adapter);
        Observed {
            reads: Reads {
                position_ms: plx_media::player::intended_pos_ns(ps) / 1_000_000,
                paused,
                buffering: !shown || rebuffering,
                duration_ms: plx_media::player::duration_ns(ps).filter(|ns| *ns > 0).map(|ns| ns / 1_000_000),
                first_frame_shown: shown && plx_media::player::seen_frame(ps).unwrap_or(false),
                seek_accuracy_ms: 0,
            },
            progress: Progress {
                settled: shown && !rebuffering && plx_media::player::seek_pending(ps).is_none(),
                paused,
                rate_permille: plx_media::player::applied_rate(ps),
            },
        }
    }

    fn run(&mut self, action: PlayerAction) -> Result<Option<Expect>, HostError> {
        let (ps, pa) = (&mut *self.session, &mut *self.adapter);
        let (accepted, expect, refusal) = match action {
            PlayerAction::Play => {
                (plx_media::player::transport::set_transport_paused(ps, pa, false), Expect::Unpaused, "the player refused to play")
            }
            PlayerAction::Pause => {
                (plx_media::player::transport::set_transport_paused(ps, pa, true), Expect::Paused, "the player refused to pause")
            }
            PlayerAction::Seek { position_ms } => {
                (pa.request_seek(ps, position_ms.max(0).saturating_mul(1_000_000)), Expect::Settled, "the player refused the seek")
            }
            PlayerAction::SetRate { rate } => {
                let offer = plx_media::player::speed_offer(ps);
                let ladder: &[i32] = if offer.is_empty() { &plx_media::player::PLAY_RATES } else { &offer };
                let permille = nearest_rate(ladder, rate).ok_or_else(|| HostError::new("this playback offers no speed"))?;
                if permille == ps.requested_rate_permille() {
                    return Ok(None);
                }
                if offer.is_empty() {
                    return Err(HostError::new("this playback offers no speed"));
                }
                if !pa.set_play_rate(ps, permille) {
                    return Err(HostError::new("the player refused the speed"));
                }
                if plx_media::player::is_started(ps) != Some(true) {
                    return Ok(None);
                }
                (true, Expect::Rate(permille), "")
            }
        };
        if accepted {
            Ok(Some(expect))
        } else {
            Err(HostError::new(refusal))
        }
    }

    fn can_set_rate(&self) -> bool {
        !feed_offer(self.session).is_empty()
    }

    fn in_player(&self) -> bool {
        self.in_player
    }
}

pub(crate) fn applies_rate(ps: &PlaybackSession, permille: i32) -> bool {
    feed_offer(ps).contains(&permille)
}

fn feed_offer(ps: &PlaybackSession) -> Vec<i32> {
    if ps.attempt_view().backend() == Some(plx_media::player::attempt_view::Backend::Uri) {
        return Vec::new();
    }
    plx_media::player::speed_offer(ps)
}

pub(crate) fn nearest_rate(offer: &[i32], rate: f64) -> Option<i32> {
    let wanted = (rate * 1000.0).round();
    offer.iter().copied().min_by(|a, b| (f64::from(*a) - wanted).abs().total_cmp(&(f64::from(*b) - wanted).abs()))
}

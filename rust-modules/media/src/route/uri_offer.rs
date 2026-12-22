//! The finite URI offer the route owner prepares for a resolved source: one qualified recipe, its
//! owned source and the requirements it was certified against. It is route data: the player
//! adapter stages it into whichever URI driver the composition supplies, and no driver crate is
//! named here.

use plx_playback_contract::uri::UriSource;
use plx_playback_contract::Failure;

/// An external IO qualifier's verdict for one resolved Part and its exact selected streams.
/// The owned URL and native track map never enter the route machine or a Debug value. Production
/// supplies `OriginalPart` only for a viewer who opted in (`OriginalRequest::uri_opt_in`), only for
/// an original Standard would direct-play (`OriginalRequest::standard`: its video, Dolby Vision, audio
/// and container verdicts, not the server's own decision, which the offer is made before) and never a
/// converted PMS output; for everyone else absence preserves the Feed choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UriSourceRecipe {
    OriginalPart,
    PmsRemux { applied_audio: plx_plex::plex::AudioEnhancements },
    PmsEncode { applied_audio: plx_plex::plex::AudioEnhancements },
    PmsHls { applied_audio: plx_plex::plex::AudioEnhancements },
}

impl UriSourceRecipe {
    pub fn offer_id(self) -> super::backend_policy::OfferId {
        use super::backend_policy::OfferId;
        match self {
            Self::OriginalPart => OfferId::URI_ORIGINAL,
            Self::PmsRemux { .. } => OfferId::URI_PMS_REMUX,
            Self::PmsEncode { .. } => OfferId::URI_PMS_ENCODE,
            Self::PmsHls { .. } => OfferId::URI_PMS_HLS,
        }
    }

    pub fn audio(self) -> plx_plex::plex::AudioEnhancements {
        match self {
            Self::OriginalPart => plx_plex::plex::AudioEnhancements::NONE,
            Self::PmsRemux { applied_audio } | Self::PmsEncode { applied_audio }
            | Self::PmsHls { applied_audio } => applied_audio,
        }
    }
}

pub struct QualifiedUriOffer {
    pub offer_id: super::backend_policy::OfferId,
    pub recipe: UriSourceRecipe,
    pub route_start: super::RouteStartTransaction,
    pub selection: super::UriSelection,
    pub source: UriSource,
    pub requirements: plx_playback_contract::Requirements,
    pub initial: plx_playback_contract::InitialPlayback,
    /// The resolved item's PMS metadata duration, supplied with this source-specific offer.
    pub pms_duration_ns: i64,
    pub expires_at: std::time::Instant,
}

/// One physical URI failure awaiting an exact native release verdict before a Feed resolve.
/// This records evidence about the canonical attempt; it does not queue or admit a successor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UriRecoveryNotice {
    pub attempt: super::RouteStartAttempt,
    pub offer_id: super::backend_policy::OfferId,
    pub phase: super::UriFailurePhase,
    pub known_position_ns: Option<i64>,
    pub viewer_paused: bool,
}

impl QualifiedUriOffer {
    /// Stable recipe identity retained when an addressed offer cannot be installed.
    pub fn offer_id(&self) -> super::backend_policy::OfferId { self.offer_id }

    /// Construct a `URI_ORIGINAL` offer from a preflight-certified [`KnownSource`], carrying its
    /// certified subtitle placement so an external (client-sidecar) subtitle may pair a positive
    /// `selection.subtitle_sid` with `TrackChoice::Off` (embedded siblings present) or
    /// `TrackChoice::Unspecified` (sidecar-only Part) while embedded and uncertified subtitles
    /// keep requiring `TrackChoice::Selected(sid)`.
    pub fn new_original(
        route_start: super::RouteStartTransaction,
        selection: super::UriSelection,
        known: super::uri_preflight::KnownSource,
        initial: plx_playback_contract::InitialPlayback,
        pms_duration_ms: u64,
    ) -> Result<Self, Failure> {
        if known.selection != selection {
            return Err(Failure::Unsupported);
        }
        Self::build(
            super::backend_policy::OfferId::URI_ORIGINAL,
            UriSourceRecipe::OriginalPart,
            route_start,
            selection,
            known.source,
            known.requirements,
            known.certified_subtitle_source.as_ref(),
            initial,
            pms_duration_ms,
            known.expires_at,
        )
    }

    pub fn new(offer_id: super::backend_policy::OfferId,
        recipe: UriSourceRecipe,
        route_start: super::RouteStartTransaction,
        selection: super::UriSelection, source: UriSource,
        requirements: plx_playback_contract::Requirements,
        initial: plx_playback_contract::InitialPlayback,
        pms_duration_ms: u64,
        expires_at: std::time::Instant) -> Result<Self, Failure> {
        Self::build(offer_id, recipe, route_start, selection, source, requirements, None,
            initial, pms_duration_ms, expires_at)
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        offer_id: super::backend_policy::OfferId,
        recipe: UriSourceRecipe,
        route_start: super::RouteStartTransaction,
        selection: super::UriSelection,
        source: UriSource,
        requirements: plx_playback_contract::Requirements,
        certified_subtitle_source: Option<&super::uri_preflight::SourceSubtitle>,
        initial: plx_playback_contract::InitialPlayback,
        pms_duration_ms: u64,
        expires_at: std::time::Instant,
    ) -> Result<Self, Failure> {
        use super::backend_policy::OfferId;
        let required_fidelity = match offer_id {
            OfferId::URI_ORIGINAL => plx_playback_contract::Fidelity::Exact,
            OfferId::URI_PMS_REMUX | OfferId::URI_PMS_ENCODE | OfferId::URI_PMS_HLS =>
                plx_playback_contract::Fidelity::Compatible,
            _ => return Err(Failure::Unsupported),
        };
        if recipe.offer_id() != offer_id || recipe.audio() != selection.audio_contract
            || requirements.source == plx_playback_contract::SourceKind::PacketFeed
            || requirements.video != required_fidelity
            || requirements.audio != required_fidelity
            || (offer_id == OfferId::URI_PMS_HLS
                && requirements.source != plx_playback_contract::SourceKind::HlsUri)
            || (matches!(offer_id, OfferId::URI_PMS_REMUX | OfferId::URI_PMS_ENCODE)
                && requirements.source != plx_playback_contract::SourceKind::ProgressiveUri) {
            return Err(Failure::Unsupported);
        }
        let pms_duration_ns = pms_duration_ms.checked_mul(1_000_000)
            .and_then(|ns| i64::try_from(ns).ok()).filter(|ns| *ns > 0)
            .ok_or(Failure::Unsupported)?;
        if initial.position.is_some_and(|position| position.as_millis()
            .checked_mul(1_000_000)
            .and_then(|ns| i64::try_from(ns).ok())
            .is_none_or(|ns| ns > pms_duration_ns)) {
            return Err(Failure::Unsupported);
        }
        let selected_audio = (selection.audio_sid > 0).then(||
            plx_playback_contract::TrackChoice::Selected(selection.audio_sid as u64));
        let selected_subtitle = (selection.subtitle_sid > 0).then(||
            plx_playback_contract::TrackChoice::Selected(selection.subtitle_sid as u64));
        let client_sidecar = offer_id == OfferId::URI_ORIGINAL
            && certified_subtitle_source.is_some_and(|sub| !sub.embedded && !sub.codec.is_empty());
        let original_subtitle_mismatch = selected_subtitle.is_some_and(|choice| {
            if client_sidecar {
                !matches!(
                    requirements.subtitle_track,
                    plx_playback_contract::TrackChoice::Off
                        | plx_playback_contract::TrackChoice::Unspecified
                )
            } else {
                requirements.subtitle_track != choice
            }
        });
        if (offer_id == OfferId::URI_ORIGINAL
                && (selected_audio.is_some_and(|choice| requirements.audio_track != choice)
                    || original_subtitle_mismatch))
            || selected_audio.is_some_and(|choice| matches!(requirements.audio_track,
                plx_playback_contract::TrackChoice::Selected(_) if requirements.audio_track != choice))
            || selected_subtitle.is_some_and(|choice| matches!(requirements.subtitle_track,
                plx_playback_contract::TrackChoice::Selected(_) if requirements.subtitle_track != choice))
            || (selection.audio_sid <= 0 && matches!(requirements.audio_track,
                plx_playback_contract::TrackChoice::Selected(_)))
            || (selection.subtitle_sid <= 0 && (matches!(requirements.subtitle_track,
                plx_playback_contract::TrackChoice::Selected(_))
                || certified_subtitle_source.is_some())) {
            return Err(Failure::Unsupported);
        }
        Ok(Self { offer_id, recipe, route_start, selection, source, requirements, initial,
            pms_duration_ns, expires_at })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::uri_preflight::{KnownSource, SourceSubtitle};
    use plx_playback_contract::{Fidelity, InitialPlayback, Requirements, SourceKind, TrackChoice};

    fn base_selection(subtitle_sid: i64) -> super::super::UriSelection {
        super::super::UriSelection {
            server: plx_plex::plex::ServerId::from_raw(1),
            part_id: 17,
            audio_sid: 41,
            subtitle_sid,
            audio_contract: plx_plex::plex::AudioEnhancements::NONE,
        }
    }

    fn known_source(
        selection: super::super::UriSelection,
        subtitle_track: TrackChoice,
        certified_subtitle_source: Option<SourceSubtitle>,
    ) -> KnownSource {
        KnownSource {
            selection,
            source: UriSource::new("https://example.invalid/part.mkv".to_owned(), Vec::new()),
            requirements: Requirements {
                source: SourceKind::ProgressiveUri,
                video: Fidelity::Exact,
                audio: Fidelity::Exact,
                audio_track: TrackChoice::Selected(41),
                subtitle_track,
            },
            certified_dolby_vision: None,
            certified_subtitle_source,
            expires_at: std::time::Instant::now() + std::time::Duration::from_secs(30),
        }
    }

    #[test]
    fn original_offer_accepts_certified_external_sidecar_and_rejects_uncertified_or_embedded_mismatch() {
        let ticket = super::super::RouteStartTransaction::fixture(17);
        let initial = InitialPlayback { position: None, paused: false };
        let selection = base_selection(11_782_920);
        let external = SourceSubtitle { codec: "srt".to_owned(), embedded: false };
        let embedded = SourceSubtitle { codec: "srt".to_owned(), embedded: true };

        // Certified external sidecar accepts both Unspecified (sidecar-only) and Off (embedded siblings).
        for choice in [TrackChoice::Unspecified, TrackChoice::Off] {
            let offer = QualifiedUriOffer::new_original(
                ticket,
                selection,
                known_source(selection, choice, Some(external.clone())),
                initial,
                60_000,
            )
            .expect("certified external sidecar should produce a playable offer");
            assert_eq!(offer.selection.subtitle_sid, 11_782_920);
            assert_eq!(offer.requirements.subtitle_track, choice);
        }

        // Certified external sidecar must never select a native subtitle track.
        assert!(matches!(
            QualifiedUriOffer::new_original(
                ticket,
                selection,
                known_source(selection, TrackChoice::Selected(11_782_920), Some(external.clone())),
                initial,
                60_000,
            ),
            Err(Failure::Unsupported)
        ));

        // Embedded subtitle still requires Selected(sid), never Off or Unspecified.
        assert!(QualifiedUriOffer::new_original(
            ticket,
            selection,
            known_source(selection, TrackChoice::Selected(11_782_920), Some(embedded.clone())),
            initial,
            60_000,
        )
        .is_ok());
        for choice in [TrackChoice::Unspecified, TrackChoice::Off] {
            assert!(matches!(
                QualifiedUriOffer::new_original(
                    ticket,
                    selection,
                    known_source(selection, choice, Some(embedded.clone())),
                    initial,
                    60_000,
                ),
                Err(Failure::Unsupported)
            ));
            // Uncertified (None) also remains Unsupported.
            assert!(matches!(
                QualifiedUriOffer::new_original(
                    ticket,
                    selection,
                    known_source(selection, choice, None),
                    initial,
                    60_000,
                ),
                Err(Failure::Unsupported)
            ));
        }

        // Empty codec, missing subtitle selection, or mismatched KnownSource selection are refused.
        assert!(matches!(
            QualifiedUriOffer::new_original(
                ticket,
                selection,
                known_source(
                    selection,
                    TrackChoice::Unspecified,
                    Some(SourceSubtitle { codec: String::new(), embedded: false }),
                ),
                initial,
                60_000,
            ),
            Err(Failure::Unsupported)
        ));
        let no_sub = base_selection(0);
        assert!(matches!(
            QualifiedUriOffer::new_original(
                ticket,
                no_sub,
                known_source(no_sub, TrackChoice::Unspecified, Some(external.clone())),
                initial,
                60_000,
            ),
            Err(Failure::Unsupported)
        ));
        assert!(matches!(
            QualifiedUriOffer::new_original(
                ticket,
                selection,
                known_source(base_selection(999), TrackChoice::Unspecified, Some(external)),
                initial,
                60_000,
            ),
            Err(Failure::Unsupported)
        ));
    }
}


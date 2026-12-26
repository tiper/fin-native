//! Owned, resolved facts for one physical buffer-feed open. Route selection and credential
//! authorization finish before this reaches the native constructor. URLs have no Debug surface.

pub struct PhysicalOpen {
    pub origin: plx_net::net::origin::Origin,
    pub path: String,
    pub sink_open: crate::SessionOpen,
    pub audio_converts_on_tv: bool,
    pub duration_hint_ns: i64,
    pub original_dv: OriginalDvFacts,
    /// [`plx_playback_contract::feed::OpenStream::asked_carried_ordinal`].
    pub asked_carried_ordinal: Option<i32>,
    /// [`plx_playback_contract::feed::OpenStream::wanted_carried_ordinal`].
    pub wanted_carried_ordinal: Option<i32>,
    pub session: Option<Box<dyn plx_playback_contract::demux::DemuxSession>>,
    pub hls_abr: Option<Box<dyn plx_playback_contract::adaptive::AdaptiveSession>>,
    pub auto_original: Option<Box<dyn plx_playback_contract::adaptive::OriginalSession>>,
}

impl PhysicalOpen {
    pub fn video_codec(&self) -> &str {
        self.sink_open.video.as_ref().map_or("", |v| v.codec.as_str())
    }

    pub fn audio_codec(&self) -> &str {
        self.sink_open.audio.as_ref().map_or("", |a| a.codec.as_str())
    }

    pub fn pcm_is_lossy(&self) -> bool {
        self.sink_open.audio.as_ref().is_some_and(|a| a.pcm_is_lossy)
    }

    pub fn audio_channels(&self) -> i64 {
        self.sink_open.audio.as_ref().map_or(0, |a| a.channels)
    }

    pub fn receiver(&self) -> plx_playback_contract::feed::ReceiverAudioPlan {
        self.sink_open.audio.as_ref().map_or(
            plx_playback_contract::feed::ReceiverAudioPlan::Standard,
            |a| match &a.kind {
                crate::RouteAudioKind::Iec61937(plan) => plan.clone(),
                crate::RouteAudioKind::Codec(_) | crate::RouteAudioKind::Pcm(_) => {
                    plx_playback_contract::feed::ReceiverAudioPlan::Standard
                }
            },
        )
    }

    pub fn pcm(&self) -> Option<Result<crate::PcmFormat, String>> {
        self.sink_open.audio.as_ref().and_then(|a| match &a.kind {
            crate::RouteAudioKind::Pcm(r) => Some(r.clone()),
            crate::RouteAudioKind::Codec(_) | crate::RouteAudioKind::Iec61937(_) => None,
        })
    }
}

pub use plx_playback_contract::feed::OriginalDvFacts;

impl From<plx_playback_contract::feed::OpenStream> for PhysicalOpen {
    /// The feed's plain request becomes the executor's open; the demux session is bound later
    /// ([`crate::native_executor::NativePrepared::bind_demux_session`]).
    fn from(stream: plx_playback_contract::feed::OpenStream) -> Self {
        use plx_net::net::origin::{Origin, Scheme};
        let scheme = if stream.origin.tls { Scheme::Https } else { Scheme::Http };
        Self {
            origin: Origin::new(scheme, &stream.origin.host, stream.origin.port),
            path: stream.path,
            sink_open: stream.sink_open,
            audio_converts_on_tv: stream.audio_converts_on_tv,
            duration_hint_ns: stream.duration_hint_ns,
            original_dv: stream.original_dv,
            asked_carried_ordinal: stream.asked_carried_ordinal,
            wanted_carried_ordinal: stream.wanted_carried_ordinal,
            session: None,
            hls_abr: stream.hls_abr,
            auto_original: stream.auto_original,
        }
    }
}

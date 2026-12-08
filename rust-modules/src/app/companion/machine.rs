//! Sans-IO Plex Companion receiver state machine.
#![deny(clippy::wildcard_enum_match_arm)]

use plx_plex::plex::ServerId;

use super::wire::{
    decode_endpoint, format_ack_xml, format_disconnected_xml, format_gdm_bye, format_gdm_hello,
    format_gdm_response, format_resources_xml, format_timeline_xml, is_known_route,
    parse_command_id, parse_http_head, parse_proxy_envelope, CompanionEndpoint, CompanionIdentity,
    LanIp, Method, MirrorCommand, NavAction, PlayMediaCommand, PlaybackWireCmd, TextCommand,
    TimelinePlaybackState, TimelineState, MAX_HTTP_BODY_BYTES,
};
use super::wire::HttpResponse;

pub(crate) const MAX_COMPANION_CONTROLLERS: usize = 16;
pub(crate) const MAX_COMPANION_SUBSCRIBERS: usize = 8;
pub(crate) const MAX_PENDING_POLL_WAITERS: usize = 16;
pub(crate) const POLL_HOLD_MS: u64 = 15_000;
pub(crate) const SUBSCRIBER_TTL_MS: u64 = 90_000;
pub(crate) const SUBSCRIBER_PUSH_INTERVAL_MS: u64 = 1_000;
pub(crate) const GDM_ANNOUNCE_INTERVAL_MS: u64 = 60_000;
pub(crate) const SEEK_EDGE_THRESHOLD_MS: i64 = 1_500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Disabled,
    Active,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PolicyState {
    remote_control_on: bool,
    session_ready: bool,
    foreground: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransportScope {
    Lan,
    Remote,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ControllerEntry {
    scope: TransportScope,
    client_id: String,
    last_command_id: i64,
    last_seen_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ControllerBook {
    entries: Vec<ControllerEntry>,
}

impl ControllerBook {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    fn command_id(&self, scope: TransportScope, client_id: &str) -> Option<i64> {
        for entry in &self.entries {
            if entry.scope == scope && entry.client_id == client_id {
                return Some(entry.last_command_id);
            }
        }
        None
    }

    fn record(
        &mut self,
        scope: TransportScope,
        client_id: &str,
        incoming_cmd_id: Option<i64>,
        now_ms: u64,
    ) -> (i64, bool) {
        for entry in &mut self.entries {
            if entry.scope == scope && entry.client_id == client_id {
                entry.last_seen_ms = now_ms;
                if let Some(id) = incoming_cmd_id {
                    if id > entry.last_command_id {
                        entry.last_command_id = id;
                        return (id, true);
                    }
                }
                return (entry.last_command_id, false);
            }
        }
        let scope_count = self.entries.iter().filter(|e| e.scope == scope).count();
        if scope_count >= MAX_COMPANION_CONTROLLERS {
            let mut oldest: Option<(usize, u64)> = None;
            for (idx, entry) in self.entries.iter().enumerate() {
                if entry.scope == scope
                    && match oldest {
                        Some((_, best_seen)) => entry.last_seen_ms < best_seen,
                        None => true,
                    }
                {
                    oldest = Some((idx, entry.last_seen_ms));
                }
            }
            if let Some((oldest_idx, _)) = oldest {
                self.entries.swap_remove(oldest_idx);
            }
        }
        let initial = incoming_cmd_id.unwrap_or(0).max(0);
        self.entries.push(ControllerEntry {
            scope,
            client_id: client_id.to_owned(),
            last_command_id: initial,
            last_seen_ms: now_ms,
        });
        (initial, false)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SubscriberEntry {
    client_id: String,
    peer_ip: LanIp,
    port: u16,
    command_id: i64,
    expires_at_ms: u64,
    next_push_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProxySubscription {
    origin_sid: ServerId,
    origin_epoch: u64,
    origin_grant: u32,
    command_id: i64,
    next_push_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SubscriberBook {
    entries: Vec<SubscriberEntry>,
}

impl SubscriberBook {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    #[allow(dead_code)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    fn prune_expired(&mut self, now_ms: u64) {
        self.entries.retain(|e| e.expires_at_ms > now_ms);
    }

    fn remove(&mut self, client_id: &str) {
        self.entries.retain(|e| e.client_id != client_id);
    }

    fn upsert(&mut self, client_id: &str, peer_ip: LanIp, port: u16, command_id: i64, now_ms: u64) {
        let expires_at_ms = now_ms.saturating_add(SUBSCRIBER_TTL_MS);
        let next_push_ms = now_ms.saturating_add(SUBSCRIBER_PUSH_INTERVAL_MS);
        for entry in &mut self.entries {
            if entry.client_id == client_id {
                entry.peer_ip = peer_ip;
                entry.port = port;
                entry.command_id = command_id;
                entry.expires_at_ms = expires_at_ms;
                entry.next_push_ms = next_push_ms;
                return;
            }
        }
        if self.entries.len() >= MAX_COMPANION_SUBSCRIBERS {
            self.prune_expired(now_ms);
        }
        if self.entries.len() >= MAX_COMPANION_SUBSCRIBERS {
            let mut oldest_idx = 0;
            let mut oldest_exp = self.entries[0].expires_at_ms;
            for (idx, entry) in self.entries.iter().enumerate().skip(1) {
                if entry.expires_at_ms < oldest_exp {
                    oldest_exp = entry.expires_at_ms;
                    oldest_idx = idx;
                }
            }
            self.entries.swap_remove(oldest_idx);
        }
        self.entries.push(SubscriberEntry {
            client_id: client_id.to_owned(),
            peer_ip,
            port,
            command_id,
            expires_at_ms,
            next_push_ms,
        });
    }

    fn due_pushes(&mut self, now_ms: u64) -> Vec<(String, String, i64)> {
        let mut out = Vec::new();
        for sub in &mut self.entries {
            if sub.expires_at_ms > now_ms && now_ms >= sub.next_push_ms {
                sub.next_push_ms = now_ms.saturating_add(SUBSCRIBER_PUSH_INTERVAL_MS);
                out.push((
                    sub.client_id.clone(),
                    sub.peer_ip.timeline_url(sub.port),
                    sub.command_id,
                ));
            }
        }
        out
    }

    fn reset_all_push_deadlines(&mut self, now_ms: u64) -> Vec<(String, String, i64)> {
        let mut out = Vec::new();
        for sub in &mut self.entries {
            if sub.expires_at_ms > now_ms {
                sub.next_push_ms = now_ms.saturating_add(SUBSCRIBER_PUSH_INTERVAL_MS);
                out.push((
                    sub.client_id.clone(),
                    sub.peer_ip.timeline_url(sub.port),
                    sub.command_id,
                ));
            }
        }
        out
    }

    fn earliest_expiry(&self) -> Option<u64> {
        let mut best: Option<u64> = None;
        for sub in &self.entries {
            best = Some(match best {
                Some(b) => b.min(sub.expires_at_ms),
                None => sub.expires_at_ms,
            });
        }
        best
    }

    fn earliest_push(&self) -> Option<u64> {
        let mut best: Option<u64> = None;
        for sub in &self.entries {
            best = Some(match best {
                Some(b) => b.min(sub.next_push_ms),
                None => sub.next_push_ms,
            });
        }
        best
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReplyTarget {
    Http { conn_id: u64 },
    Proxy {
        origin_sid: ServerId,
        origin_epoch: u64,
        origin_grant: u32,
        proxy_cmd_id: Option<String>,
        client_id: Option<String>,
    },
    None,
}

impl ReplyTarget {
    fn transport_scope(&self) -> TransportScope {
        match self {
            Self::Http { .. } => TransportScope::Lan,
            Self::Proxy { .. } | Self::None => TransportScope::Remote,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PollWaiter {
    target: ReplyTarget,
    client_id: String,
    command_id: i64,
    cors_origin: Option<String>,
    include_metadata: bool,
    filter_type: Option<String>,
    deadline_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WaiterBook {
    entries: Vec<PollWaiter>,
}

impl WaiterBook {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    #[allow(dead_code)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn earliest_deadline(&self) -> Option<u64> {
        let mut best: Option<u64> = None;
        for w in &self.entries {
            best = Some(match best {
                Some(b) => b.min(w.deadline_ms),
                None => w.deadline_ms,
            });
        }
        best
    }

    fn push(&mut self, waiter: PollWaiter) {
        self.entries.push(waiter);
    }

    fn drain_all(&mut self) -> Vec<PollWaiter> {
        std::mem::take(&mut self.entries)
    }

    fn take_for_client(&mut self, scope: TransportScope, client_id: &str) -> Vec<PollWaiter> {
        let mut taken = Vec::new();
        let mut kept = Vec::with_capacity(self.entries.len());
        for w in std::mem::take(&mut self.entries) {
            if w.target.transport_scope() == scope && w.client_id == client_id {
                taken.push(w);
            } else {
                kept.push(w);
            }
        }
        self.entries = kept;
        taken
    }

    fn count_in_scope(&self, scope: TransportScope) -> usize {
        self.entries
            .iter()
            .filter(|w| w.target.transport_scope() == scope)
            .count()
    }

    fn take_oldest_in_scope(&mut self, scope: TransportScope) -> Option<PollWaiter> {
        let mut oldest: Option<(usize, u64)> = None;
        for (idx, w) in self.entries.iter().enumerate() {
            if w.target.transport_scope() == scope
                && match oldest {
                    Some((_, best_deadline)) => w.deadline_ms < best_deadline,
                    None => true,
                }
            {
                oldest = Some((idx, w.deadline_ms));
            }
        }
        oldest.map(|(idx, _)| self.entries.remove(idx))
    }

    fn take_expired(&mut self, now_ms: u64) -> Vec<PollWaiter> {
        let mut expired = Vec::new();
        let mut kept = Vec::with_capacity(self.entries.len());
        for w in std::mem::take(&mut self.entries) {
            if w.deadline_ms <= now_ms {
                expired.push(w);
            } else {
                kept.push(w);
            }
        }
        self.entries = kept;
        expired
    }

    fn remove_http(&mut self, conn_id: u64) {
        self.entries.retain(|w| match w.target {
            ReplyTarget::Http { conn_id: id } => id != conn_id,
            ReplyTarget::Proxy { .. } | ReplyTarget::None => true,
        });
    }

    fn update_command_id(&mut self, scope: TransportScope, client_id: &str, command_id: i64) {
        for w in &mut self.entries {
            if w.target.transport_scope() == scope
                && w.client_id == client_id
                && command_id > w.command_id
            {
                w.command_id = command_id;
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompanionEvent {
    /// Update identity metadata (called at startup and if version/name changes).
    SetIdentity {
        now_ms: u64,
        identity: CompanionIdentity,
    },
    /// Update enablement inputs: `remote_control_on && session_ready && foreground`.
    SetPolicy {
        now_ms: u64,
        remote_control_on: bool,
        session_ready: bool,
        foreground: bool,
    },
    /// Local HTTP listener bound (or closed with port 0).
    HttpBound { now_ms: u64, port: u16 },
    /// Normalized player readout from `PlaybackSession`.
    PlayerReadout {
        now_ms: u64,
        timeline: TimelineState,
    },
    /// Incoming UDP GDM datagram.
    GdmDatagram {
        now_ms: u64,
        peer_ip: String,
        peer_port: u16,
        bytes: Vec<u8>,
    },
    /// Incoming local HTTP request (head + body already framed by adapter).
    HttpRequest {
        now_ms: u64,
        conn_id: u64,
        peer_ip: Option<LanIp>,
        raw_head: Vec<u8>,
        body: Vec<u8>,
    },
    /// TCP connection closed while a `wait=1` poll was parked.
    HttpWaiterClosed { conn_id: u64 },
    /// Incoming PMS `/player/proxy/poll` XML command envelope.
    ProxyEnvelope {
        now_ms: u64,
        origin_sid: ServerId,
        origin_epoch: u64,
        origin_grant: u32,
        xml_bytes: Vec<u8>,
    },
    /// Incoming Cloud PubSub XML command envelope (one-way push).
    PubsubEnvelope { now_ms: u64, xml_bytes: Vec<u8> },
    /// Monotonic wake timer expired (`next_wake_ms()`).
    Wake { now_ms: u64 },
    /// Clean app shutdown teardown (emits BYE + disconnected="1" + StopListeners).
    Shutdown { now_ms: u64 },
    /// Suppress multicast GDM `HELLO` / `BYE` / `M-SEARCH` replies while an owned local PMS proxy is healthy.
    SetGdmSuppressed { now_ms: u64, suppressed: bool },
    /// Clear active proxy timeline subscription when a proxy worker stops or rotates.
    ProxyOriginClosed {
        origin_sid: ServerId,
        origin_epoch: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlaybackCommand {
    Play,
    Pause,
    Stop,
    SeekTo { offset_ms: i64 },
    SkipNext,
    SkipPrevious,
    StepForward,
    StepBack,
    SkipTo {
        play_queue_item_id: Option<i64>,
        rating_key: Option<String>,
    },
    SetStreams {
        audio_stream_id: Option<i64>,
        subtitle_stream_id: Option<i64>,
    },
    RefreshPlayQueue {
        play_queue_id: i64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompanionEffect {
    StartListeners,
    StopListeners,
    HttpReply {
        conn_id: u64,
        reply: HttpResponse,
    },
    SendGdmMulticast {
        packet: Vec<u8>,
    },
    SendGdmUnicast {
        peer_ip: String,
        peer_port: u16,
        packet: Vec<u8>,
    },
    PostSubscriberTimeline {
        client_id: String,
        url: String,
        xml: String,
        client_identifier: String,
    },
    ProxyReply {
        origin_sid: ServerId,
        origin_epoch: u64,
        origin_grant: u32,
        is_disconnect: bool,
        proxy_cmd_id: Option<String>,
        client_id: Option<String>,
        reply: HttpResponse,
    },
    PostProxyTimeline {
        origin_sid: ServerId,
        origin_epoch: u64,
        origin_grant: u32,
        is_disconnect: bool,
        command_id: i64,
        xml: String,
    },
    PlayMedia(PlayMediaCommand),
    MirrorDetails(MirrorCommand),
    Playback(PlaybackCommand),
    Navigation(NavAction),
    TextInput(TextCommand),
}

struct DispatchRequest {
    target: ReplyTarget,
    method: Method,
    path: String,
    params: Vec<(String, String)>,
    cors_origin: Option<String>,
    client_id: Option<String>,
    target_client_id: Option<String>,
    peer_ip: Option<LanIp>,
    proxy_cmd_id_attr: Option<i64>,
}

pub(crate) struct CompanionMachine {
    state: State,
    policy: PolicyState,
    identity: CompanionIdentity,
    bound_port: u16,
    gdm_suppressed: bool,
    timeline: TimelineState,
    timeline_rev: u64,
    last_readout_ms: u64,
    controllers: ControllerBook,
    subscribers: SubscriberBook,
    proxy_sub: Option<ProxySubscription>,
    waiters: WaiterBook,
    next_announce_ms: Option<u64>,
}

fn want_active(policy: PolicyState, identity: &CompanionIdentity) -> bool {
    policy.remote_control_on
        && policy.session_ready
        && policy.foreground
        && !identity.client_id.is_empty()
}

fn emit_reply(
    target: ReplyTarget,
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    own_client_id: &str,
    cors_origin: Option<String>,
    cors_preflight: bool,
    is_disconnect: bool,
    body: Vec<u8>,
    fx: &mut Vec<CompanionEffect>,
) {
    let reply = HttpResponse {
        status,
        reason,
        content_type,
        client_identifier: own_client_id.to_owned(),
        cors_origin,
        cors_preflight,
        body,
    };
    match target {
        ReplyTarget::Http { conn_id } => {
            fx.push(CompanionEffect::HttpReply { conn_id, reply });
        }
        ReplyTarget::Proxy {
            origin_sid,
            origin_epoch,
            origin_grant,
            proxy_cmd_id,
            client_id,
        } => {
            fx.push(CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch,
                origin_grant,
                is_disconnect,
                proxy_cmd_id,
                client_id,
                reply,
            });
        }
        ReplyTarget::None => {}
    }
}

fn defer_proxy_timeline_for_readout(
    endpoint: &CompanionEndpoint,
    state: TimelinePlaybackState,
) -> bool {
    match endpoint {
        CompanionEndpoint::Playback(cmd) => match cmd {
            PlaybackWireCmd::PlayMedia(_) => true,
            PlaybackWireCmd::Pause => state == TimelinePlaybackState::Playing,
            PlaybackWireCmd::Play => state == TimelinePlaybackState::Paused,
            PlaybackWireCmd::Stop
            | PlaybackWireCmd::SeekTo { .. }
            | PlaybackWireCmd::SkipNext
            | PlaybackWireCmd::SkipPrevious
            | PlaybackWireCmd::StepForward
            | PlaybackWireCmd::StepBack
            | PlaybackWireCmd::SkipTo { .. }
            | PlaybackWireCmd::SetStreams { .. } => state != TimelinePlaybackState::Stopped,
            PlaybackWireCmd::SetParametersIgnored
            | PlaybackWireCmd::RefreshPlayQueue { .. } => false,
        },
        CompanionEndpoint::Resources
        | CompanionEndpoint::TimelinePoll { .. }
        | CompanionEndpoint::TimelineSubscribe { .. }
        | CompanionEndpoint::TimelineUnsubscribe
        | CompanionEndpoint::Navigation(_)
        | CompanionEndpoint::Text(_)
        | CompanionEndpoint::MirrorDetails(_) => false,
    }
}

fn emit_proxy_timeline_push(
    sub: &ProxySubscription,
    timeline: &TimelineState,
    fx: &mut Vec<CompanionEffect>,
) {
    let xml = format_timeline_xml(sub.command_id, timeline, None, false);
    fx.push(CompanionEffect::PostProxyTimeline {
        origin_sid: sub.origin_sid,
        origin_epoch: sub.origin_epoch,
        origin_grant: sub.origin_grant,
        is_disconnect: false,
        command_id: sub.command_id,
        xml,
    });
}

fn is_significant_readout_edge(
    prev: &TimelineState,
    prev_ms: u64,
    next: &TimelineState,
    now_ms: u64,
) -> bool {
    if next.state != prev.state
        || next.continuing != prev.continuing
        || next.machine_id != prev.machine_id
        || next.rk != prev.rk
        || next.key != prev.key
        || next.duration_ms != prev.duration_ms
        || next.first_frame_shown != prev.first_frame_shown
        || next.pq_id != prev.pq_id
        || next.pq_item_id != prev.pq_item_id
        || next.pq_version != prev.pq_version
        || next.audio_stream_id != prev.audio_stream_id
        || next.subtitle_stream_id != prev.subtitle_stream_id
        || next.has_prev != prev.has_prev
        || next.has_next != prev.has_next
        || next.live != prev.live
        || next.rate_permille != prev.rate_permille
    {
        return true;
    }
    let dt_ms = i128::from(now_ms.saturating_sub(prev_ms));
    match next.state {
        TimelinePlaybackState::Playing => {
            let expected_delta = dt_ms.saturating_mul(i128::from(next.rate_permille)) / 1000;
            (i128::from(next.time_ms) - i128::from(prev.time_ms) - expected_delta).unsigned_abs()
                > (SEEK_EDGE_THRESHOLD_MS as u128)
        }
        TimelinePlaybackState::Paused | TimelinePlaybackState::Buffering => {
            (i128::from(next.time_ms) - i128::from(prev.time_ms)).unsigned_abs() > 250
        }
        TimelinePlaybackState::Stopped => false,
    }
}

impl CompanionMachine {
    pub(crate) fn new() -> Self {
        Self {
            state: State::Disabled,
            policy: PolicyState {
                remote_control_on: true,
                session_ready: false,
                foreground: false,
            },
            identity: CompanionIdentity::default(),
            bound_port: 0,
            gdm_suppressed: false,
            timeline: TimelineState::stopped(),
            timeline_rev: 0,
            last_readout_ms: 0,
            controllers: ControllerBook::new(),
            subscribers: SubscriberBook::new(),
            proxy_sub: None,
            waiters: WaiterBook::new(),
            next_announce_ms: None,
        }
    }

    pub(crate) fn step(&mut self, event: CompanionEvent) -> Vec<CompanionEffect> {
        let mut fx = Vec::new();
        self.transition(event, &mut fx);
        fx
    }

    pub(crate) fn step_into(&mut self, event: CompanionEvent, fx: &mut Vec<CompanionEffect>) {
        self.transition(event, fx);
    }

    #[allow(dead_code)]
    pub(crate) fn state(&self) -> State {
        self.state
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.state == State::Active
    }

    #[allow(dead_code)]
    pub(crate) fn http_port(&self) -> u16 {
        self.bound_port
    }

    #[allow(dead_code)]
    pub(crate) fn active_waiter_count(&self) -> usize {
        self.waiters.len()
    }

    pub(crate) fn proxy_waiter_count(&self) -> usize {
        self.waiters
            .entries
            .iter()
            .filter(|w| match w.target {
                ReplyTarget::Proxy { .. } => true,
                ReplyTarget::Http { .. } | ReplyTarget::None => false,
            })
            .count()
    }

    #[allow(dead_code)]
    pub(crate) fn subscriber_count(&self) -> usize {
        self.subscribers.len()
    }

    #[allow(dead_code)]
    pub(crate) fn controller_command_id(&self, client_id: &str) -> Option<i64> {
        self.controllers
            .command_id(TransportScope::Lan, client_id)
            .or_else(|| self.controllers.command_id(TransportScope::Remote, client_id))
    }

    #[cfg(test)]
    fn controller_command_id_in_scope(
        &self,
        scope: TransportScope,
        client_id: &str,
    ) -> Option<i64> {
        self.controllers.command_id(scope, client_id)
    }

    #[allow(dead_code)]
    pub(crate) fn timeline_rev(&self) -> u64 {
        self.timeline_rev
    }

    pub(crate) fn next_wake_ms(&self) -> Option<u64> {
        if self.state != State::Active {
            return None;
        }
        let mut best = self.next_announce_ms;
        if let Some(d) = self.waiters.earliest_deadline() {
            best = Some(match best {
                Some(b) => b.min(d),
                None => d,
            });
        }
        if let Some(e) = self.subscribers.earliest_expiry() {
            best = Some(match best {
                Some(b) => b.min(e),
                None => e,
            });
        }
        if self.timeline.state != TimelinePlaybackState::Stopped {
            if let Some(p) = self.subscribers.earliest_push() {
                best = Some(match best {
                    Some(b) => b.min(p),
                    None => p,
                });
            }
            if let Some(sub) = &self.proxy_sub {
                best = Some(match best {
                    Some(b) => b.min(sub.next_push_ms),
                    None => sub.next_push_ms,
                });
            }
        }
        best
    }

    fn transition(&mut self, event: CompanionEvent, fx: &mut Vec<CompanionEffect>) {
        let mut dispatch_queue: Vec<DispatchRequest> = Vec::new();
        let mut dispatch_now_ms: u64 = 0;

        match event {
            CompanionEvent::SetIdentity {
                now_ms,
                mut identity,
            } => {
                identity.http_port = self.bound_port;
                let teardown_identity = std::mem::replace(&mut self.identity, identity);
                let active_desired = want_active(self.policy, &self.identity);
                match (self.state, active_desired) {
                    (State::Disabled, true) => {
                        self.state = State::Active;
                        fx.push(CompanionEffect::StartListeners);
                        if self.bound_port > 0 && !self.gdm_suppressed {
                            fx.push(CompanionEffect::SendGdmMulticast {
                                packet: format_gdm_hello(&self.identity),
                            });
                            self.next_announce_ms =
                                Some(now_ms.saturating_add(GDM_ANNOUNCE_INTERVAL_MS));
                        }
                    }
                    (State::Active, false) => {
                        let parked = self.waiters.drain_all();
                        for waiter in parked {
                            emit_reply(
                                waiter.target,
                                200,
                                "OK",
                                "application/xml; charset=utf-8",
                                &teardown_identity.client_id,
                                waiter.cors_origin,
                                false,
                                true,
                                format_disconnected_xml(waiter.command_id).into_bytes(),
                                fx,
                            );
                        }
                        if let Some(sub) = self.proxy_sub.take() {
                            fx.push(CompanionEffect::PostProxyTimeline {
                                origin_sid: sub.origin_sid,
                                origin_epoch: sub.origin_epoch,
                                origin_grant: sub.origin_grant,
                                is_disconnect: true,
                                command_id: sub.command_id,
                                xml: format_disconnected_xml(sub.command_id),
                            });
                        }
                        if self.bound_port > 0 && !self.gdm_suppressed {
                            fx.push(CompanionEffect::SendGdmMulticast {
                                packet: format_gdm_bye(&teardown_identity),
                            });
                        }
                        self.state = State::Disabled;
                        self.next_announce_ms = None;
                        self.bound_port = 0;
                        self.identity.http_port = 0;
                        self.subscribers.clear();
                        if !self.policy.session_ready {
                            self.controllers.clear();
                        }
                        fx.push(CompanionEffect::StopListeners);
                    }
                    (State::Disabled, false) | (State::Active, true) => {}
                }
            }
            CompanionEvent::SetPolicy {
                now_ms,
                remote_control_on,
                session_ready,
                foreground,
            } => {
                self.policy = PolicyState {
                    remote_control_on,
                    session_ready,
                    foreground,
                };
                let active_desired = want_active(self.policy, &self.identity);
                match (self.state, active_desired) {
                    (State::Disabled, true) => {
                        self.state = State::Active;
                        fx.push(CompanionEffect::StartListeners);
                        if self.bound_port > 0 && !self.gdm_suppressed {
                            fx.push(CompanionEffect::SendGdmMulticast {
                                packet: format_gdm_hello(&self.identity),
                            });
                            self.next_announce_ms =
                                Some(now_ms.saturating_add(GDM_ANNOUNCE_INTERVAL_MS));
                        }
                    }
                    (State::Active, false) => {
                        let parked = self.waiters.drain_all();
                        for waiter in parked {
                            emit_reply(
                                waiter.target,
                                200,
                                "OK",
                                "application/xml; charset=utf-8",
                                &self.identity.client_id,
                                waiter.cors_origin,
                                false,
                                true,
                                format_disconnected_xml(waiter.command_id).into_bytes(),
                                fx,
                            );
                        }
                        if let Some(sub) = self.proxy_sub.take() {
                            fx.push(CompanionEffect::PostProxyTimeline {
                                origin_sid: sub.origin_sid,
                                origin_epoch: sub.origin_epoch,
                                origin_grant: sub.origin_grant,
                                is_disconnect: true,
                                command_id: sub.command_id,
                                xml: format_disconnected_xml(sub.command_id),
                            });
                        }
                        if self.bound_port > 0 && !self.gdm_suppressed {
                            fx.push(CompanionEffect::SendGdmMulticast {
                                packet: format_gdm_bye(&self.identity),
                            });
                        }
                        self.state = State::Disabled;
                        self.next_announce_ms = None;
                        self.bound_port = 0;
                        self.identity.http_port = 0;
                        self.subscribers.clear();
                        if !self.policy.session_ready {
                            self.controllers.clear();
                            self.timeline = TimelineState::stopped();
                            self.timeline_rev = 0;
                            self.last_readout_ms = now_ms;
                        }
                        fx.push(CompanionEffect::StopListeners);
                    }
                    (State::Disabled, false) => {
                        if !self.policy.session_ready {
                            self.controllers.clear();
                            self.timeline = TimelineState::stopped();
                            self.timeline_rev = 0;
                            self.last_readout_ms = now_ms;
                        }
                    }
                    (State::Active, true) => {}
                }
            }
            CompanionEvent::HttpBound { now_ms, port } => {
                if self.state == State::Disabled && port > 0 {
                    return;
                }
                self.bound_port = port;
                self.identity.http_port = port;
                if port == 0 {
                    self.next_announce_ms = None;
                } else if self.state == State::Active && !self.gdm_suppressed {
                    fx.push(CompanionEffect::SendGdmMulticast {
                        packet: format_gdm_hello(&self.identity),
                    });
                    self.next_announce_ms = Some(now_ms.saturating_add(GDM_ANNOUNCE_INTERVAL_MS));
                }
            }
            CompanionEvent::SetGdmSuppressed { now_ms, suppressed } => {
                if self.gdm_suppressed == suppressed {
                    return;
                }
                self.gdm_suppressed = suppressed;
                if self.state == State::Active && self.bound_port > 0 {
                    if suppressed {
                        fx.push(CompanionEffect::SendGdmMulticast {
                            packet: format_gdm_bye(&self.identity),
                        });
                        self.next_announce_ms = None;
                    } else {
                        fx.push(CompanionEffect::SendGdmMulticast {
                            packet: format_gdm_hello(&self.identity),
                        });
                        self.next_announce_ms =
                            Some(now_ms.saturating_add(GDM_ANNOUNCE_INTERVAL_MS));
                    }
                }
            }
            CompanionEvent::ProxyOriginClosed {
                origin_sid,
                origin_epoch,
            } => {
                if self
                    .proxy_sub
                    .as_ref()
                    .is_some_and(|s| s.origin_sid == origin_sid && s.origin_epoch == origin_epoch)
                {
                    self.proxy_sub = None;
                }
            }
            CompanionEvent::PlayerReadout { now_ms, timeline } => {
                let edge = is_significant_readout_edge(
                    &self.timeline,
                    self.last_readout_ms,
                    &timeline,
                    now_ms,
                );
                self.timeline = timeline;
                self.last_readout_ms = now_ms;
                if edge && self.state == State::Active {
                    self.timeline_rev = self.timeline_rev.wrapping_add(1);
                    let parked = self.waiters.drain_all();
                    for waiter in parked {
                        let xml = format_timeline_xml(
                            waiter.command_id,
                            &self.timeline,
                            waiter.filter_type.as_deref(),
                            waiter.include_metadata,
                        );
                        emit_reply(
                            waiter.target,
                            200,
                            "OK",
                            "application/xml; charset=utf-8",
                            &self.identity.client_id,
                            waiter.cors_origin,
                            false,
                            false,
                            xml.into_bytes(),
                            fx,
                        );
                    }
                    self.subscribers.prune_expired(now_ms);
                    let pushes = self.subscribers.reset_all_push_deadlines(now_ms);
                    for (sub_cid, url, sub_cmd_id) in pushes {
                        let cmd_id = self
                            .controllers
                            .command_id(TransportScope::Lan, &sub_cid)
                            .unwrap_or(sub_cmd_id);
                        let xml = format_timeline_xml(cmd_id, &self.timeline, None, false);
                        fx.push(CompanionEffect::PostSubscriberTimeline {
                            client_id: sub_cid,
                            url,
                            xml,
                            client_identifier: self.identity.client_id.clone(),
                        });
                    }
                    if let Some(sub) = self.proxy_sub.as_mut() {
                        sub.next_push_ms = now_ms.saturating_add(SUBSCRIBER_PUSH_INTERVAL_MS);
                        emit_proxy_timeline_push(sub, &self.timeline, fx);
                    }
                }
            }
            CompanionEvent::GdmDatagram {
                now_ms: _,
                peer_ip,
                peer_port,
                bytes,
            } => {
                if self.state != State::Active || self.bound_port == 0 || self.gdm_suppressed {
                    return;
                }
                if let Some(super::wire::GdmPacket::Search) = super::wire::parse_gdm_packet(&bytes)
                {
                    fx.push(CompanionEffect::SendGdmUnicast {
                        peer_ip,
                        peer_port,
                        packet: format_gdm_response(&self.identity),
                    });
                }
            }
            CompanionEvent::HttpRequest {
                now_ms,
                conn_id,
                peer_ip,
                raw_head,
                body,
            } => {
                let target = ReplyTarget::Http { conn_id };
                let head = match parse_http_head(&raw_head) {
                    Ok(h) => h,
                    Err(reject) => {
                        emit_reply(
                            target,
                            reject.status,
                            reject.reason,
                            "text/plain; charset=utf-8",
                            &self.identity.client_id,
                            reject.cors_origin,
                            false,
                            false,
                            Vec::new(),
                            fx,
                        );
                        return;
                    }
                };
                if body.len() > MAX_HTTP_BODY_BYTES || body.len() != head.content_length {
                    emit_reply(
                        target,
                        400,
                        "Bad Request",
                        "text/plain; charset=utf-8",
                        &self.identity.client_id,
                        head.cors_origin,
                        false,
                        false,
                        Vec::new(),
                        fx,
                    );
                    return;
                }
                if head.method == Method::Options {
                    if self.state == State::Disabled {
                        emit_reply(
                            target,
                            503,
                            "Service Unavailable",
                            "text/plain; charset=utf-8",
                            &self.identity.client_id,
                            head.cors_origin,
                            false,
                            false,
                            Vec::new(),
                            fx,
                        );
                    } else {
                        emit_reply(
                            target,
                            204,
                            "No Content",
                            "text/plain; charset=utf-8",
                            &self.identity.client_id,
                            head.cors_origin,
                            true,
                            false,
                            Vec::new(),
                            fx,
                        );
                    }
                    return;
                }
                dispatch_now_ms = now_ms;
                dispatch_queue.push(DispatchRequest {
                    target,
                    method: head.method,
                    path: head.path,
                    params: head.query,
                    cors_origin: head.cors_origin,
                    client_id: head.client_id,
                    target_client_id: head.target_client_id,
                    peer_ip,
                    proxy_cmd_id_attr: None,
                });
            }
            CompanionEvent::HttpWaiterClosed { conn_id } => {
                self.waiters.remove_http(conn_id);
            }
            CompanionEvent::ProxyEnvelope {
                now_ms,
                origin_sid,
                origin_epoch,
                origin_grant,
                xml_bytes,
            } => {
                if let Ok(cmds) = parse_proxy_envelope(&xml_bytes) {
                    dispatch_now_ms = now_ms;
                    for cmd in cmds {
                        let proxy_cmd_id =
                            cmd.proxy_id.or_else(|| Some(cmd.command_id.to_string()));
                        let client_id = cmd.client_id.or_else(|| Some("ServerProxy".to_owned()));
                        dispatch_queue.push(DispatchRequest {
                            target: ReplyTarget::Proxy {
                                origin_sid,
                                origin_epoch,
                                origin_grant,
                                proxy_cmd_id,
                                client_id: client_id.clone(),
                            },
                            method: Method::Get,
                            path: cmd.path,
                            params: cmd.params,
                            cors_origin: None,
                            client_id,
                            target_client_id: cmd.target_client_id,
                            peer_ip: None,
                            proxy_cmd_id_attr: Some(cmd.command_id),
                        });
                    }
                }
            }
            CompanionEvent::PubsubEnvelope { now_ms, xml_bytes } => {
                if let Ok(cmds) = parse_proxy_envelope(&xml_bytes) {
                    dispatch_now_ms = now_ms;
                    for cmd in cmds {
                        dispatch_queue.push(DispatchRequest {
                            target: ReplyTarget::None,
                            method: Method::Get,
                            path: cmd.path,
                            params: cmd.params,
                            cors_origin: None,
                            client_id: cmd.client_id,
                            target_client_id: cmd.target_client_id,
                            peer_ip: None,
                            proxy_cmd_id_attr: Some(cmd.command_id),
                        });
                    }
                }
            }
            CompanionEvent::Wake { now_ms } => {
                if self.state != State::Active {
                    return;
                }
                self.subscribers.prune_expired(now_ms);
                let expired = self.waiters.take_expired(now_ms);
                for waiter in expired {
                    let xml = format_timeline_xml(
                        waiter.command_id,
                        &self.timeline,
                        waiter.filter_type.as_deref(),
                        waiter.include_metadata,
                    );
                    emit_reply(
                        waiter.target,
                        200,
                        "OK",
                        "application/xml; charset=utf-8",
                        &self.identity.client_id,
                        waiter.cors_origin,
                        false,
                        false,
                        xml.into_bytes(),
                        fx,
                    );
                }
                if self.timeline.state != TimelinePlaybackState::Stopped {
                    let due = self.subscribers.due_pushes(now_ms);
                    for (sub_cid, url, sub_cmd_id) in due {
                        let cmd_id = self
                            .controllers
                            .command_id(TransportScope::Lan, &sub_cid)
                            .unwrap_or(sub_cmd_id);
                        let xml = format_timeline_xml(cmd_id, &self.timeline, None, false);
                        fx.push(CompanionEffect::PostSubscriberTimeline {
                            client_id: sub_cid,
                            url,
                            xml,
                            client_identifier: self.identity.client_id.clone(),
                        });
                    }
                    if let Some(sub) = self.proxy_sub.as_mut() {
                        if now_ms >= sub.next_push_ms {
                            sub.next_push_ms = now_ms.saturating_add(SUBSCRIBER_PUSH_INTERVAL_MS);
                            emit_proxy_timeline_push(sub, &self.timeline, fx);
                        }
                    }
                }
                if !self.gdm_suppressed
                    && self.next_announce_ms.is_some_and(|at| now_ms >= at)
                    && self.bound_port > 0
                {
                    fx.push(CompanionEffect::SendGdmMulticast {
                        packet: format_gdm_hello(&self.identity),
                    });
                    self.next_announce_ms = Some(now_ms.saturating_add(GDM_ANNOUNCE_INTERVAL_MS));
                }
            }
            CompanionEvent::Shutdown { now_ms: _ } => {
                self.policy = PolicyState {
                    remote_control_on: false,
                    session_ready: false,
                    foreground: false,
                };
                if self.state == State::Active {
                    let parked = self.waiters.drain_all();
                    for waiter in parked {
                        emit_reply(
                            waiter.target,
                            200,
                            "OK",
                            "application/xml; charset=utf-8",
                            &self.identity.client_id,
                            waiter.cors_origin,
                            false,
                            true,
                            format_disconnected_xml(waiter.command_id).into_bytes(),
                            fx,
                        );
                    }
                    if let Some(sub) = self.proxy_sub.take() {
                        fx.push(CompanionEffect::PostProxyTimeline {
                            origin_sid: sub.origin_sid,
                            origin_epoch: sub.origin_epoch,
                            origin_grant: sub.origin_grant,
                            is_disconnect: true,
                            command_id: sub.command_id,
                            xml: format_disconnected_xml(sub.command_id),
                        });
                    }
                    if self.bound_port > 0 && !self.gdm_suppressed {
                        fx.push(CompanionEffect::SendGdmMulticast {
                            packet: format_gdm_bye(&self.identity),
                        });
                    }
                    self.state = State::Disabled;
                }
                self.gdm_suppressed = false;
                self.next_announce_ms = None;
                self.bound_port = 0;
                self.identity.http_port = 0;
                self.subscribers.clear();
                self.controllers.clear();
                fx.push(CompanionEffect::StopListeners);
            }
        }

        for req in dispatch_queue {
            if self.state == State::Disabled {
                emit_reply(
                    req.target,
                    503,
                    "Service Unavailable",
                    "text/plain; charset=utf-8",
                    &self.identity.client_id,
                    req.cors_origin,
                    false,
                    false,
                    Vec::new(),
                    fx,
                );
                continue;
            }
            if let Some(ref target_id) = req.target_client_id {
                if !target_id.is_empty() && target_id != &self.identity.client_id {
                    emit_reply(
                        req.target,
                        404,
                        "Not Found",
                        "text/plain; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        Vec::new(),
                        fx,
                    );
                    continue;
                }
            }
            if !is_known_route(&req.path) {
                emit_reply(
                    req.target,
                    404,
                    "Not Found",
                    "text/plain; charset=utf-8",
                    &self.identity.client_id,
                    req.cors_origin,
                    false,
                    false,
                    Vec::new(),
                    fx,
                );
                continue;
            }
            if req.path == "/resources" {
                if req.method != Method::Get {
                    emit_reply(
                        req.target,
                        405,
                        "Method Not Allowed",
                        "text/plain; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        Vec::new(),
                        fx,
                    );
                    continue;
                }
                let xml = format_resources_xml(&self.identity);
                emit_reply(
                    req.target,
                    200,
                    "OK",
                    "application/xml; charset=utf-8",
                    &self.identity.client_id,
                    req.cors_origin,
                    false,
                    false,
                    xml.into_bytes(),
                    fx,
                );
                continue;
            }
            let Some(client_id) = req.client_id.filter(|s| !s.is_empty()) else {
                emit_reply(
                    req.target,
                    400,
                    "Bad Request",
                    "text/plain; charset=utf-8",
                    &self.identity.client_id,
                    req.cors_origin,
                    false,
                    false,
                    Vec::new(),
                    fx,
                );
                continue;
            };
            let endpoint = match decode_endpoint(req.method, &req.path, &req.params) {
                Ok(Some(ep)) => ep,
                Ok(None) => {
                    emit_reply(
                        req.target,
                        404,
                        "Not Found",
                        "text/plain; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        Vec::new(),
                        fx,
                    );
                    continue;
                }
                Err(_) => {
                    emit_reply(
                        req.target,
                        400,
                        "Bad Request",
                        "text/plain; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        Vec::new(),
                        fx,
                    );
                    continue;
                }
            };
            let sub_reject = match (&req.target, &endpoint) {
                (
                    ReplyTarget::None,
                    CompanionEndpoint::TimelineSubscribe { .. }
                    | CompanionEndpoint::TimelineUnsubscribe,
                ) => Some((403, "Forbidden")),
                (ReplyTarget::Http { .. }, CompanionEndpoint::TimelineSubscribe { port }) => {
                    if !req.peer_ip.is_some_and(|ip| !ip.is_ipv6_link_local()) {
                        Some((403, "Forbidden"))
                    } else if port.is_none() {
                        Some((400, "Bad Request"))
                    } else {
                        None
                    }
                }
                (ReplyTarget::Http { .. }, CompanionEndpoint::TimelineUnsubscribe) => {
                    if req.peer_ip.is_none() {
                        Some((403, "Forbidden"))
                    } else {
                        None
                    }
                }
                (
                    ReplyTarget::Proxy { .. },
                    CompanionEndpoint::TimelineSubscribe { .. }
                    | CompanionEndpoint::TimelineUnsubscribe,
                )
                | (
                    _,
                    CompanionEndpoint::Resources
                    | CompanionEndpoint::TimelinePoll { .. }
                    | CompanionEndpoint::Playback(_)
                    | CompanionEndpoint::Navigation(_)
                    | CompanionEndpoint::Text(_)
                    | CompanionEndpoint::MirrorDetails(_),
                ) => None,
            };
            if let Some((status, reason)) = sub_reject {
                emit_reply(
                    req.target,
                    status,
                    reason,
                    "text/plain; charset=utf-8",
                    &self.identity.client_id,
                    req.cors_origin,
                    false,
                    false,
                    Vec::new(),
                    fx,
                );
                continue;
            }
            let scope = req.target.transport_scope();
            let incoming_cmd_id = parse_command_id(&req.params).or(req.proxy_cmd_id_attr);
            let (cmd_id, bumped) =
                self.controllers
                    .record(scope, &client_id, incoming_cmd_id, dispatch_now_ms);
            if bumped {
                if matches!(
                    endpoint,
                    CompanionEndpoint::TimelinePoll { wait: false, .. }
                ) {
                    self.waiters.update_command_id(scope, &client_id, cmd_id);
                } else if !matches!(endpoint, CompanionEndpoint::TimelinePoll { .. }) {
                    let superseded = self.waiters.take_for_client(scope, &client_id);
                    for waiter in superseded {
                        let xml = format_timeline_xml(
                            cmd_id,
                            &self.timeline,
                            waiter.filter_type.as_deref(),
                            waiter.include_metadata,
                        );
                        emit_reply(
                            waiter.target,
                            200,
                            "OK",
                            "application/xml; charset=utf-8",
                            &self.identity.client_id,
                            waiter.cors_origin,
                            false,
                            false,
                            xml.into_bytes(),
                            fx,
                        );
                    }
                }
            }

            let proxy_origin = match req.target {
                ReplyTarget::Proxy {
                    origin_sid,
                    origin_epoch,
                    origin_grant,
                    ..
                } => Some((origin_sid, origin_epoch, origin_grant)),
                ReplyTarget::Http { .. } | ReplyTarget::None => None,
            };
            let is_proxy_command = !matches!(
                endpoint,
                CompanionEndpoint::Resources
                    | CompanionEndpoint::TimelinePoll { .. }
                    | CompanionEndpoint::TimelineSubscribe { .. }
                    | CompanionEndpoint::TimelineUnsubscribe
            );
            let should_push_proxy_timeline = is_proxy_command
                && !defer_proxy_timeline_for_readout(&endpoint, self.timeline.state);

            match endpoint {
                CompanionEndpoint::Resources => {
                    let xml = format_resources_xml(&self.identity);
                    emit_reply(
                        req.target,
                        200,
                        "OK",
                        "application/xml; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        xml.into_bytes(),
                        fx,
                    );
                }
                CompanionEndpoint::TimelinePoll {
                    wait,
                    include_metadata,
                    filter_type,
                } => {
                    if !wait {
                        let xml = format_timeline_xml(
                            cmd_id,
                            &self.timeline,
                            filter_type.as_deref(),
                            include_metadata,
                        );
                        emit_reply(
                            req.target,
                            200,
                            "OK",
                            "application/xml; charset=utf-8",
                            &self.identity.client_id,
                            req.cors_origin,
                            false,
                            false,
                            xml.into_bytes(),
                            fx,
                        );
                    } else if match req.target {
                        ReplyTarget::Http { .. } | ReplyTarget::Proxy { .. } => true,
                        ReplyTarget::None => false,
                    } {
                        let replaced = self.waiters.take_for_client(scope, &client_id);
                        for old in replaced {
                            let xml = format_timeline_xml(
                                cmd_id,
                                &self.timeline,
                                old.filter_type.as_deref(),
                                old.include_metadata,
                            );
                            emit_reply(
                                old.target,
                                200,
                                "OK",
                                "application/xml; charset=utf-8",
                                &self.identity.client_id,
                                old.cors_origin,
                                false,
                                false,
                                xml.into_bytes(),
                                fx,
                            );
                        }
                        if self.waiters.count_in_scope(scope) >= MAX_PENDING_POLL_WAITERS {
                            if let Some(oldest) = self.waiters.take_oldest_in_scope(scope) {
                                let xml = format_timeline_xml(
                                    oldest.command_id,
                                    &self.timeline,
                                    oldest.filter_type.as_deref(),
                                    oldest.include_metadata,
                                );
                                emit_reply(
                                    oldest.target,
                                    200,
                                    "OK",
                                    "application/xml; charset=utf-8",
                                    &self.identity.client_id,
                                    oldest.cors_origin,
                                    false,
                                    false,
                                    xml.into_bytes(),
                                    fx,
                                );
                            }
                        }
                        self.waiters.push(PollWaiter {
                            target: req.target,
                            client_id,
                            command_id: cmd_id,
                            cors_origin: req.cors_origin,
                            include_metadata,
                            filter_type,
                            deadline_ms: dispatch_now_ms.saturating_add(POLL_HOLD_MS),
                        });
                    }
                }
                CompanionEndpoint::TimelineSubscribe { port } => {
                    match req.target {
                        ReplyTarget::Http { .. } => {
                            let (Some(port), Some(ip)) =
                                (port, req.peer_ip.filter(|ip| !ip.is_ipv6_link_local()))
                            else {
                                emit_reply(
                                    req.target,
                                    403,
                                    "Forbidden",
                                    "text/plain; charset=utf-8",
                                    &self.identity.client_id,
                                    req.cors_origin,
                                    false,
                                    false,
                                    Vec::new(),
                                    fx,
                                );
                                continue;
                            };
                            self.subscribers
                                .upsert(&client_id, ip, port, cmd_id, dispatch_now_ms);
                            emit_reply(
                                req.target,
                                200,
                                "OK",
                                "application/xml; charset=utf-8",
                                &self.identity.client_id,
                                req.cors_origin,
                                false,
                                false,
                                format_ack_xml(cmd_id).into_bytes(),
                                fx,
                            );
                            let xml = format_timeline_xml(cmd_id, &self.timeline, None, false);
                            fx.push(CompanionEffect::PostSubscriberTimeline {
                                client_id,
                                url: ip.timeline_url(port),
                                xml,
                                client_identifier: self.identity.client_id.clone(),
                            });
                        }
                        ReplyTarget::Proxy {
                            origin_sid,
                            origin_epoch,
                            origin_grant,
                            ..
                        } => {
                            let sub_cmd_id = req
                                .proxy_cmd_id_attr
                                .filter(|&id| id > 0)
                                .or(incoming_cmd_id)
                                .unwrap_or(cmd_id);
                            let sub = ProxySubscription {
                                origin_sid,
                                origin_epoch,
                                origin_grant,
                                command_id: sub_cmd_id,
                                next_push_ms: dispatch_now_ms
                                    .saturating_add(SUBSCRIBER_PUSH_INTERVAL_MS),
                            };
                            self.proxy_sub = Some(sub.clone());
                            emit_reply(
                                req.target,
                                200,
                                "OK",
                                "application/xml; charset=utf-8",
                                &self.identity.client_id,
                                req.cors_origin,
                                false,
                                false,
                                format_ack_xml(sub_cmd_id).into_bytes(),
                                fx,
                            );
                            emit_proxy_timeline_push(&sub, &self.timeline, fx);
                        }
                        ReplyTarget::None => {
                            emit_reply(
                                req.target,
                                403,
                                "Forbidden",
                                "text/plain; charset=utf-8",
                                &self.identity.client_id,
                                req.cors_origin,
                                false,
                                false,
                                Vec::new(),
                                fx,
                            );
                        }
                    }
                }
                CompanionEndpoint::TimelineUnsubscribe => {
                    match req.target {
                        ReplyTarget::Http { .. } => {
                            self.subscribers.remove(&client_id);
                        }
                        ReplyTarget::Proxy {
                            origin_sid,
                            origin_epoch,
                            ..
                        } => {
                            if self.proxy_sub.as_ref().is_some_and(|s| {
                                s.origin_sid == origin_sid && s.origin_epoch == origin_epoch
                            }) {
                                self.proxy_sub = None;
                            }
                        }
                        ReplyTarget::None => {}
                    }
                    emit_reply(
                        req.target,
                        200,
                        "OK",
                        "application/xml; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        format_ack_xml(cmd_id).into_bytes(),
                        fx,
                    );
                }
                CompanionEndpoint::Playback(cmd) => {
                    emit_reply(
                        req.target,
                        200,
                        "OK",
                        "application/xml; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        format_ack_xml(cmd_id).into_bytes(),
                        fx,
                    );
                    match cmd {
                        PlaybackWireCmd::Play => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::Play));
                        }
                        PlaybackWireCmd::Pause => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::Pause));
                        }
                        PlaybackWireCmd::Stop => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::Stop));
                        }
                        PlaybackWireCmd::SeekTo { offset_ms } => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::SeekTo {
                                offset_ms,
                            }));
                        }
                        PlaybackWireCmd::SkipNext => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::SkipNext));
                        }
                        PlaybackWireCmd::SkipPrevious => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::SkipPrevious));
                        }
                        PlaybackWireCmd::StepForward => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::StepForward));
                        }
                        PlaybackWireCmd::StepBack => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::StepBack));
                        }
                        PlaybackWireCmd::SkipTo {
                            play_queue_item_id,
                            rating_key,
                        } => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::SkipTo {
                                play_queue_item_id,
                                rating_key,
                            }));
                        }
                        PlaybackWireCmd::SetParametersIgnored => {}
                        PlaybackWireCmd::SetStreams {
                            audio_stream_id,
                            subtitle_stream_id,
                        } => {
                            fx.push(CompanionEffect::Playback(PlaybackCommand::SetStreams {
                                audio_stream_id,
                                subtitle_stream_id,
                            }));
                        }
                        PlaybackWireCmd::RefreshPlayQueue { play_queue_id } => {
                            fx.push(CompanionEffect::Playback(
                                PlaybackCommand::RefreshPlayQueue { play_queue_id },
                            ));
                        }
                        PlaybackWireCmd::PlayMedia(pm) => {
                            fx.push(CompanionEffect::PlayMedia(pm));
                        }
                    }
                }
                CompanionEndpoint::Navigation(action) => {
                    emit_reply(
                        req.target,
                        200,
                        "OK",
                        "application/xml; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        format_ack_xml(cmd_id).into_bytes(),
                        fx,
                    );
                    fx.push(CompanionEffect::Navigation(action));
                }
                CompanionEndpoint::Text(text_cmd) => {
                    emit_reply(
                        req.target,
                        200,
                        "OK",
                        "application/xml; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        format_ack_xml(cmd_id).into_bytes(),
                        fx,
                    );
                    fx.push(CompanionEffect::TextInput(text_cmd));
                }
                CompanionEndpoint::MirrorDetails(mirror) => {
                    emit_reply(
                        req.target,
                        200,
                        "OK",
                        "application/xml; charset=utf-8",
                        &self.identity.client_id,
                        req.cors_origin,
                        false,
                        false,
                        format_ack_xml(cmd_id).into_bytes(),
                        fx,
                    );
                    fx.push(CompanionEffect::MirrorDetails(mirror));
                }
            }
            if is_proxy_command {
                if let Some((origin_sid, origin_epoch, origin_grant)) = proxy_origin {
                    if let Some(sub) = self.proxy_sub.as_mut() {
                        if sub.origin_sid == origin_sid && sub.origin_epoch == origin_epoch {
                            sub.origin_grant = origin_grant;
                            if let Some(env_cmd_id) = req.proxy_cmd_id_attr {
                                sub.command_id = sub.command_id.max(env_cmd_id);
                            }
                            sub.next_push_ms =
                                dispatch_now_ms.saturating_add(SUBSCRIBER_PUSH_INTERVAL_MS);
                            if should_push_proxy_timeline {
                                emit_proxy_timeline_push(sub, &self.timeline, fx);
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
    use std::net::IpAddr;

    fn sample_identity() -> CompanionIdentity {
        CompanionIdentity {
            client_id: "tv-1".to_owned(),
            device_name: "Living Room TV".to_owned(),
            product: "PlxNative".to_owned(),
            version: "0.10.0".to_owned(),
            platform: "webOS".to_owned(),
            platform_version: "4.5.0".to_owned(),
            http_port: 0,
        }
    }

    fn boot_active_machine() -> CompanionMachine {
        let mut m = CompanionMachine::new();
        assert_eq!(m.state(), State::Disabled);
        let fx = m.step(CompanionEvent::SetIdentity {
            now_ms: 100,
            identity: sample_identity(),
        });
        assert!(fx.is_empty());
        let fx = m.step(CompanionEvent::SetPolicy {
            now_ms: 100,
            remote_control_on: true,
            session_ready: true,
            foreground: true,
        });
        assert_eq!(m.state(), State::Active);
        assert_eq!(fx, vec![CompanionEffect::StartListeners]);
        let fx = m.step(CompanionEvent::HttpBound {
            now_ms: 110,
            port: 32501,
        });
        assert_eq!(m.http_port(), 32501);
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::SendGdmMulticast { .. }]
        ));
        m
    }

    fn http_get(
        m: &mut CompanionMachine,
        now_ms: u64,
        conn_id: u64,
        peer_ip: Option<LanIp>,
        path_and_query: &str,
        extra_headers: &str,
    ) -> Vec<CompanionEffect> {
        let raw = format!("GET {path_and_query} HTTP/1.1\r\n{extra_headers}\r\n");
        m.step(CompanionEvent::HttpRequest {
            now_ms,
            conn_id,
            peer_ip,
            raw_head: raw.into_bytes(),
            body: Vec::new(),
        })
    }

    #[test]
    fn policy_gating_and_teardown_flushes_waiters_and_bye() {
        let mut m = CompanionMachine::new();
        assert!(!m.is_enabled());
        assert_eq!(m.next_wake_ms(), None);

        // Disabled while !session_ready or !foreground or !remote_control_on
        m.step(CompanionEvent::SetIdentity {
            now_ms: 10,
            identity: sample_identity(),
        });
        let fx = m.step(CompanionEvent::SetPolicy {
            now_ms: 10,
            remote_control_on: true,
            session_ready: false,
            foreground: true,
        });
        assert!(fx.is_empty());
        assert!(!m.is_enabled());

        // Late HttpBound while disabled is ignored
        let fx = m.step(CompanionEvent::HttpBound {
            now_ms: 15,
            port: 32501,
        });
        assert!(fx.is_empty());
        assert_eq!(m.http_port(), 0);

        // Activate
        let mut m = boot_active_machine();

        // Park a wait=1 poll with commandID=7
        let fx = http_get(
            &mut m,
            200,
            10,
            None,
            "/player/timeline/poll?wait=1&commandID=7",
            "X-Plex-Client-Identifier: ctrl-a\r\n",
        );
        assert!(fx.is_empty());
        assert_eq!(m.active_waiter_count(), 1);

        // Flip RemoteControl::Off -> BYE + disconnected="1" + StopListeners
        let fx = m.step(CompanionEvent::SetPolicy {
            now_ms: 300,
            remote_control_on: false,
            session_ready: true,
            foreground: true,
        });
        assert!(!m.is_enabled());
        assert_eq!(m.active_waiter_count(), 0);
        assert_eq!(m.http_port(), 0);
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 10, reply } = e {
                let body = String::from_utf8_lossy(&reply.body);
                reply.status == 200
                    && reply.client_identifier == "tv-1"
                    && body.contains("commandID=\"7\"")
                    && body.contains("disconnected=\"1\"")
            } else {
                false
            }
        }));
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::SendGdmMulticast { packet } = e {
                packet.starts_with(b"BYE * HTTP/1.1")
            } else {
                false
            }
        }));
        assert!(fx.iter().any(|e| matches!(e, CompanionEffect::StopListeners)));

        // Subsequent HTTP commands return 503 while disabled
        let fx = http_get(
            &mut m,
            400,
            11,
            None,
            "/player/playback/play?commandID=8",
            "X-Plex-Client-Identifier: ctrl-a\r\n",
        );
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::HttpReply {
                conn_id: 11,
                reply: HttpResponse { status: 503, .. }
            }]
        ));
    }

    #[test]
    fn per_controller_command_id_isolation_and_eviction() {
        let mut m = boot_active_machine();

        http_get(
            &mut m,
            100,
            1,
            None,
            "/player/playback/play?commandID=50",
            "X-Plex-Client-Identifier: ctrl-A\r\n",
        );
        http_get(
            &mut m,
            101,
            2,
            None,
            "/player/playback/pause?commandID=2",
            "X-Plex-Client-Identifier: ctrl-B\r\n",
        );
        assert_eq!(m.controller_command_id("ctrl-A"), Some(50));
        assert_eq!(m.controller_command_id("ctrl-B"), Some(2));

        // Park a wait=1 poll on ctrl-A at commandID=50, then bump ctrl-A with commandID=51
        let fx = http_get(
            &mut m,
            110,
            3,
            None,
            "/player/timeline/poll?wait=1&commandID=50",
            "X-Plex-Client-Identifier: ctrl-A\r\n",
        );
        assert!(fx.is_empty());
        let fx = http_get(
            &mut m,
            120,
            4,
            None,
            "/player/playback/play?commandID=51",
            "X-Plex-Client-Identifier: ctrl-A\r\n",
        );
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 3, reply } = e {
                String::from_utf8_lossy(&reply.body).contains("commandID=\"51\"")
            } else {
                false
            }
        }));

        // Fill remaining controller slots and evict LRU (ctrl-B has last_seen_ms=101)
        for i in 0..(MAX_COMPANION_CONTROLLERS - 1) {
            let cid = format!("extra-{i}");
            http_get(
                &mut m,
                200 + i as u64,
                100 + i as u64,
                None,
                "/player/playback/play?commandID=1",
                &format!("X-Plex-Client-Identifier: {cid}\r\n"),
            );
        }
        assert_eq!(m.controller_command_id("ctrl-B"), None);
        assert!(m.controller_command_id("extra-0").is_some());
    }

    #[test]
    fn long_poll_hold_normal_tick_stability_and_edge_wakeups() {
        let mut m = boot_active_machine();
        let mut t = TimelineState::stopped();
        t.state = TimelinePlaybackState::Playing;
        t.rk = "55".to_owned();
        t.time_ms = 10_000;
        t.duration_ms = 60_000;
        m.step(CompanionEvent::PlayerReadout {
            now_ms: 1_000,
            timeline: t.clone(),
        });

        let fx = http_get(
            &mut m,
            1_000,
            20,
            None,
            "/player/timeline/poll?wait=1&commandID=3",
            "X-Plex-Client-Identifier: web-1\r\n",
        );
        assert!(fx.is_empty());
        assert_eq!(m.next_wake_ms(), Some(1_000 + POLL_HOLD_MS));

        // 120 frames at ~16ms = 1920ms (> 1500ms total!) should NOT trigger a false seek edge
        for frame in 1..=120u64 {
            t.time_ms = 10_000 + (frame as i64) * 16;
            let fx = m.step(CompanionEvent::PlayerReadout {
                now_ms: 1_000 + frame * 16,
                timeline: t.clone(),
            });
            assert!(fx.is_empty(), "frame {frame} unexpectedly woke poll");
        }

        // Same at 2x speed (rate_permille = 2000)
        t.rate_permille = 2000;
        m.step(CompanionEvent::PlayerReadout {
            now_ms: 3_000,
            timeline: t.clone(),
        });
        let fx = http_get(
            &mut m,
            3_000,
            21,
            None,
            "/player/timeline/poll?wait=1&commandID=4",
            "X-Plex-Client-Identifier: web-1\r\n",
        );
        assert!(fx.is_empty());
        for frame in 1..=100u64 {
            t.time_ms += 32;
            let fx = m.step(CompanionEvent::PlayerReadout {
                now_ms: 3_000 + frame * 16,
                timeline: t.clone(),
            });
            assert!(fx.is_empty(), "2x frame {frame} unexpectedly woke poll");
        }

        // Timeout flush at POLL_HOLD_MS
        let fx = m.step(CompanionEvent::Wake {
            now_ms: 3_000 + POLL_HOLD_MS,
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 21, reply } = e {
                reply.status == 200
            } else {
                false
            }
        }));
        assert_eq!(m.active_waiter_count(), 0);

        // Seek jump > 1500ms wakes parked poll immediately
        http_get(
            &mut m,
            20_000,
            22,
            None,
            "/player/timeline/poll?wait=1&commandID=5",
            "X-Plex-Client-Identifier: web-1\r\n",
        );
        t.time_ms += 5_000;
        let fx = m.step(CompanionEvent::PlayerReadout {
            now_ms: 20_016,
            timeline: t.clone(),
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 22, reply } = e {
                reply.status == 200
            } else {
                false
            }
        }));

        // HttpWaiterClosed removes waiter silently
        http_get(
            &mut m,
            21_000,
            23,
            None,
            "/player/timeline/poll?wait=1&commandID=6",
            "X-Plex-Client-Identifier: web-1\r\n",
        );
        assert_eq!(m.active_waiter_count(), 1);
        let fx = m.step(CompanionEvent::HttpWaiterClosed { conn_id: 23 });
        assert!(fx.is_empty());
        assert_eq!(m.active_waiter_count(), 0);
    }

    #[test]
    fn subscriber_security_ttl_and_bound() {
        let mut m = boot_active_machine();
        let lan = LanIp::from_ip("192.168.1.25".parse::<IpAddr>().unwrap()).unwrap();

        // Non-LAN peer_ip: None rejected with 403
        let fx = http_get(
            &mut m,
            500,
            1,
            None,
            "/player/timeline/subscribe?protocol=http&port=32400&commandID=1",
            "X-Plex-Client-Identifier: sub-1\r\n",
        );
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::HttpReply {
                conn_id: 1,
                reply: HttpResponse { status: 403, .. }
            }]
        ));

        // Port < 1024 rejected with 400
        let fx = http_get(
            &mut m,
            500,
            2,
            Some(lan),
            "/player/timeline/subscribe?protocol=http&port=80&commandID=1",
            "X-Plex-Client-Identifier: sub-1\r\n",
        );
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::HttpReply {
                conn_id: 2,
                reply: HttpResponse { status: 400, .. }
            }]
        ));

        // Valid subscribe uses socket peer_ip, ignores address param, pushes immediately
        let fx = http_get(
            &mut m,
            500,
            3,
            Some(lan),
            "/player/timeline/subscribe?protocol=http&port=32400&address=8.8.8.8&commandID=9",
            "X-Plex-Client-Identifier: sub-1\r\n",
        );
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::PostSubscriberTimeline { url, xml, .. } = e {
                url == "http://192.168.1.25:32400/:/timeline" && xml.contains("commandID=\"9\"")
            } else {
                false
            }
        }));

        // Playing pushes at 1 Hz
        let mut t = TimelineState::stopped();
        t.state = TimelinePlaybackState::Playing;
        m.step(CompanionEvent::PlayerReadout {
            now_ms: 600,
            timeline: t,
        });
        let fx = m.step(CompanionEvent::Wake {
            now_ms: 600 + SUBSCRIBER_PUSH_INTERVAL_MS,
        });
        assert!(fx
            .iter()
            .any(|e| matches!(e, CompanionEffect::PostSubscriberTimeline { .. })));

        // Bound at MAX_COMPANION_SUBSCRIBERS (8)
        for i in 0..10 {
            http_get(
                &mut m,
                700 + i as u64,
                50 + i as u64,
                Some(lan),
                "/player/timeline/subscribe?protocol=http&port=32400&commandID=1",
                &format!("X-Plex-Client-Identifier: sub-x-{i}\r\n"),
            );
        }
        assert_eq!(m.subscriber_count(), MAX_COMPANION_SUBSCRIBERS);

        // Expires at SUBSCRIBER_TTL_MS
        m.step(CompanionEvent::Wake {
            now_ms: 710 + SUBSCRIBER_TTL_MS,
        });
        assert_eq!(m.subscriber_count(), 0);
    }

    #[test]
    fn gdm_msearch_and_periodic_hello() {
        let mut m = CompanionMachine::new();
        let fx = m.step(CompanionEvent::GdmDatagram {
            now_ms: 100,
            peer_ip: "192.168.1.9".to_owned(),
            peer_port: 32412,
            bytes: b"M-SEARCH * HTTP/1.1\r\n\r\n".to_vec(),
        });
        assert!(fx.is_empty());

        let mut m = boot_active_machine();
        let fx = m.step(CompanionEvent::GdmDatagram {
            now_ms: 200,
            peer_ip: "192.168.1.9".to_owned(),
            peer_port: 32412,
            bytes: b"M-SEARCH * HTTP/1.1\r\n\r\n".to_vec(),
        });
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::SendGdmUnicast {
                peer_port: 32412,
                ..
            }]
        ));

        let fx = m.step(CompanionEvent::Wake {
            now_ms: 110 + GDM_ANNOUNCE_INTERVAL_MS,
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::SendGdmMulticast { packet } = e {
                packet.starts_with(b"HELLO * HTTP/1.1")
            } else {
                false
            }
        }));
    }

    #[test]
    fn proxy_envelope_lifecycle_and_next_wake_ms() {
        let mut m = boot_active_machine();

        // Stopped omits subscriber push wakeups
        assert_eq!(m.next_wake_ms(), Some(110 + GDM_ANNOUNCE_INTERVAL_MS));

        // Proxy target mismatch -> 404
        let sid_1 = ServerId::from_raw(1);
        let mismatch = br#"<MediaContainer commandID="1"><Command id="p0" targetClientIdentifier="other" clientIdentifier="c1" context="/player/playback/play"/></MediaContainer>"#;
        let fx = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 500,
            origin_sid: sid_1,
            origin_epoch: 7,
            origin_grant: 1,
            xml_bytes: mismatch.to_vec(),
        });
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 7,
                origin_grant: 1,
                is_disconnect: false,
                proxy_cmd_id: Some(_),
                reply: HttpResponse { status: 404, .. },
                ..
            }] if *origin_sid == sid_1
        ));

        // Proxy wait=1 poll parks and wakes on edge
        let poll = br#"<MediaContainer commandID="4"><Command id="p1" clientIdentifier="c1" type="timeline" command="poll" wait="1"/></MediaContainer>"#;
        let fx = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 600,
            origin_sid: sid_1,
            origin_epoch: 7,
            origin_grant: 1,
            xml_bytes: poll.to_vec(),
        });
        assert!(fx.is_empty());
        assert_eq!(m.active_waiter_count(), 1);

        let mut playing = TimelineState::stopped();
        playing.state = TimelinePlaybackState::Playing;
        let fx = m.step(CompanionEvent::PlayerReadout {
            now_ms: 700,
            timeline: playing,
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 7,
                origin_grant: 1,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                reply,
                ..
            } = e
            {
                *origin_sid == sid_1 && pid == "p1" && reply.status == 200
            } else {
                false
            }
        }));

        // SetIdentity preserves bound_port and re-evaluates want_active
        let mut id2 = sample_identity();
        id2.device_name = "Bedroom TV".to_owned();
        m.step(CompanionEvent::SetIdentity {
            now_ms: 800,
            identity: id2,
        });
        assert_eq!(m.http_port(), 32501);

        // HttpBound { port: 0 } clears next_announce_ms
        m.step(CompanionEvent::HttpBound {
            now_ms: 900,
            port: 0,
        });
        assert_eq!(m.next_wake_ms(), None);

        // Shutdown from Active emits StopListeners and clears state; Shutdown from Disabled also emits StopListeners
        let fx = m.step(CompanionEvent::Shutdown { now_ms: 1_000 });
        assert!(fx.iter().any(|e| matches!(e, CompanionEffect::StopListeners)));
        assert!(!m.is_enabled());
        let fx = m.step(CompanionEvent::Shutdown { now_ms: 1_100 });
        assert_eq!(fx, vec![CompanionEffect::StopListeners]);
    }

    #[test]
    fn overflow_safe_deadlines_command_id_monotonicity_and_waiter_cap() {
        let mut m = CompanionMachine::new();
        let near_max = u64::MAX - 5;
        m.step(CompanionEvent::SetIdentity {
            now_ms: near_max,
            identity: sample_identity(),
        });
        m.step(CompanionEvent::SetPolicy {
            now_ms: near_max,
            remote_control_on: true,
            session_ready: true,
            foreground: true,
        });
        m.step(CompanionEvent::HttpBound {
            now_ms: near_max,
            port: 32501,
        });
        assert_eq!(m.next_wake_ms(), Some(u64::MAX));

        let lan = LanIp::from_ip("192.168.1.25".parse::<IpAddr>().unwrap()).unwrap();
        let fx = http_get(
            &mut m,
            near_max,
            1,
            Some(lan),
            "/player/timeline/subscribe?protocol=http&port=32400&commandID=10",
            "X-Plex-Client-Identifier: ctrl-max\r\n",
        );
        assert!(fx
            .iter()
            .any(|e| matches!(e, CompanionEffect::PostSubscriberTimeline { .. })));

        // Park wait=1 at commandID=10
        let fx = http_get(
            &mut m,
            near_max,
            2,
            None,
            "/player/timeline/poll?wait=1&commandID=10",
            "X-Plex-Client-Identifier: ctrl-max\r\n",
        );
        assert!(fx.is_empty());
        assert_eq!(m.next_wake_ms(), Some(u64::MAX));

        // Equal or decreased commandID must keep 10 and NOT wake parked waiter
        let fx = http_get(
            &mut m,
            near_max,
            3,
            None,
            "/player/playback/play?commandID=10",
            "X-Plex-Client-Identifier: ctrl-max\r\n",
        );
        assert!(!fx
            .iter()
            .any(|e| matches!(e, CompanionEffect::HttpReply { conn_id: 2, .. })));
        let fx = http_get(
            &mut m,
            near_max,
            4,
            None,
            "/player/playback/pause?commandID=5",
            "X-Plex-Client-Identifier: ctrl-max\r\n",
        );
        assert!(!fx
            .iter()
            .any(|e| matches!(e, CompanionEffect::HttpReply { conn_id: 2, .. })));
        assert_eq!(m.controller_command_id("ctrl-max"), Some(10));

        // Increase wakes parked waiter with new commandID=11
        let fx = http_get(
            &mut m,
            near_max,
            5,
            None,
            "/player/playback/play?commandID=11",
            "X-Plex-Client-Identifier: ctrl-max\r\n",
        );
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 2, reply } = e {
                String::from_utf8_lossy(&reply.body).contains("commandID=\"11\"")
            } else {
                false
            }
        }));

        // Controller eviction with equal last_seen_ms ties stays bounded
        let mut m2 = boot_active_machine();
        for i in 0..(MAX_COMPANION_CONTROLLERS + 4) {
            http_get(
                &mut m2,
                500,
                100 + i as u64,
                None,
                "/player/playback/play?commandID=1",
                &format!("X-Plex-Client-Identifier: tie-{i}\r\n"),
            );
        }
        assert_eq!(m2.controller_command_id("tie-0"), None);
        assert!(m2
            .controller_command_id(&format!("tie-{}", MAX_COMPANION_CONTROLLERS + 3))
            .is_some());

        // MAX_PENDING_POLL_WAITERS overflow flushes oldest (min deadline) immediately
        let mut m3 = boot_active_machine();
        for i in 0..MAX_PENDING_POLL_WAITERS {
            let fx = http_get(
                &mut m3,
                1_000 + i as u64,
                200 + i as u64,
                None,
                "/player/timeline/poll?wait=1&commandID=1",
                &format!("X-Plex-Client-Identifier: w-{i}\r\n"),
            );
            assert!(fx.is_empty());
        }
        assert_eq!(m3.active_waiter_count(), MAX_PENDING_POLL_WAITERS);

        let fx = http_get(
            &mut m3,
            2_000,
            999,
            None,
            "/player/timeline/poll?wait=1&commandID=1",
            "X-Plex-Client-Identifier: w-overflow\r\n",
        );
        assert_eq!(m3.active_waiter_count(), MAX_PENDING_POLL_WAITERS);
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::HttpReply {
                conn_id: 200,
                reply: HttpResponse { status: 200, .. }
            }]
        ));
    }

    #[test]
    fn teardown_preserves_command_ids_and_sustained_ticks_stay_quiet() {
        let mut m = boot_active_machine();

        // Proxy wait=1 waiter at commandID=14
        let sid_1 = ServerId::from_raw(1);
        let poll = br#"<MediaContainer commandID="14"><Command id="pw1" clientIdentifier="proxy-c" type="timeline" command="poll" wait="1"/></MediaContainer>"#;
        let fx = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 100,
            origin_sid: sid_1,
            origin_epoch: 3,
            origin_grant: 2,
            xml_bytes: poll.to_vec(),
        });
        assert!(fx.is_empty());
        assert_eq!(m.controller_command_id("proxy-c"), Some(14));

        // Active -> Disabled via RemoteControl::Off preserves last_command_id and flushes proxy waiter with disconnected="1"
        let fx = m.step(CompanionEvent::SetPolicy {
            now_ms: 200,
            remote_control_on: false,
            session_ready: true,
            foreground: true,
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 3,
                origin_grant: 2,
                is_disconnect: true,
                proxy_cmd_id: Some(pid),
                reply,
                ..
            } = e
            {
                let body = String::from_utf8_lossy(&reply.body);
                *origin_sid == sid_1
                    && pid == "pw1"
                    && body.contains("commandID=\"14\"")
                    && body.contains("disconnected=\"1\"")
            } else {
                false
            }
        }));
        assert_eq!(m.controller_command_id("proxy-c"), Some(14));

        // ProxyEnvelope while Disabled emits 503 without executing commands
        let play = br#"<MediaContainer commandID="15"><Command id="pw2" clientIdentifier="proxy-c" context="/player/playback/play"/></MediaContainer>"#;
        let fx = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 250,
            origin_sid: sid_1,
            origin_epoch: 3,
            origin_grant: 2,
            xml_bytes: play.to_vec(),
        });
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 3,
                origin_grant: 2,
                is_disconnect: false,
                proxy_cmd_id: Some(_),
                reply: HttpResponse { status: 503, .. },
                ..
            }] if *origin_sid == sid_1
        ));

        // Re-enable still remembers commandID=14
        m.step(CompanionEvent::SetPolicy {
            now_ms: 300,
            remote_control_on: true,
            session_ready: true,
            foreground: true,
        });
        m.step(CompanionEvent::HttpBound {
            now_ms: 310,
            port: 32501,
        });
        let repoll = br#"<MediaContainer><Command id="pw3" clientIdentifier="proxy-c" type="timeline" command="poll" wait="0"/></MediaContainer>"#;
        let fx = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 320,
            origin_sid: sid_1,
            origin_epoch: 3,
            origin_grant: 2,
            xml_bytes: repoll.to_vec(),
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 3,
                origin_grant: 2,
                proxy_cmd_id: Some(pid),
                reply,
                ..
            } = e
            {
                *origin_sid == sid_1
                    && pid == "pw3"
                    && String::from_utf8_lossy(&reply.body).contains("commandID=\"14\"")
            } else {
                false
            }
        }));

        // Sustained playback ticks > 5 seconds at 1000 and 2000 permille do NOT trigger false seek edges
        let mut t = TimelineState::stopped();
        t.state = TimelinePlaybackState::Playing;
        t.rk = "55".to_owned();
        t.time_ms = 10_000;
        t.duration_ms = 120_000;
        m.step(CompanionEvent::PlayerReadout {
            now_ms: 1_000,
            timeline: t.clone(),
        });
        http_get(
            &mut m,
            1_000,
            11,
            None,
            "/player/timeline/poll?wait=1&commandID=1",
            "X-Plex-Client-Identifier: tick-c\r\n",
        );
        for frame in 1..=350u64 {
            t.time_ms += 16;
            let fx = m.step(CompanionEvent::PlayerReadout {
                now_ms: 1_000 + frame * 16,
                timeline: t.clone(),
            });
            assert!(fx.is_empty(), "1x frame {frame} (>5s) falsely woke poll");
        }

        // Rate change triggers immediate edge
        t.rate_permille = 2000;
        let fx = m.step(CompanionEvent::PlayerReadout {
            now_ms: 7_000,
            timeline: t.clone(),
        });
        assert!(fx
            .iter()
            .any(|e| matches!(e, CompanionEffect::HttpReply { conn_id: 11, .. })));

        // > 5 seconds at 2000 permille also stays quiet
        http_get(
            &mut m,
            7_000,
            12,
            None,
            "/player/timeline/poll?wait=1&commandID=2",
            "X-Plex-Client-Identifier: tick-c\r\n",
        );
        for frame in 1..=350u64 {
            t.time_ms += 32;
            let fx = m.step(CompanionEvent::PlayerReadout {
                now_ms: 7_000 + frame * 16,
                timeline: t.clone(),
            });
            assert!(fx.is_empty(), "2x frame {frame} (>5s) falsely woke poll");
        }

        // Playing -> Paused triggers edge
        t.state = TimelinePlaybackState::Paused;
        let fx = m.step(CompanionEvent::PlayerReadout {
            now_ms: 13_000,
            timeline: t.clone(),
        });
        assert!(fx
            .iter()
            .any(|e| matches!(e, CompanionEffect::HttpReply { conn_id: 12, .. })));

        // Extreme i64::MIN / i64::MAX readout time jump never panics or wraps
        http_get(
            &mut m,
            13_000,
            13,
            None,
            "/player/timeline/poll?wait=1&commandID=3",
            "X-Plex-Client-Identifier: tick-c\r\n",
        );
        t.state = TimelinePlaybackState::Playing;
        t.time_ms = i64::MIN;
        m.step(CompanionEvent::PlayerReadout {
            now_ms: 13_016,
            timeline: t.clone(),
        });
        http_get(
            &mut m,
            13_016,
            14,
            None,
            "/player/timeline/poll?wait=1&commandID=4",
            "X-Plex-Client-Identifier: tick-c\r\n",
        );
        t.time_ms = i64::MAX;
        let fx = m.step(CompanionEvent::PlayerReadout {
            now_ms: 13_032,
            timeline: t,
        });
        assert!(fx
            .iter()
            .any(|e| matches!(e, CompanionEffect::HttpReply { conn_id: 14, .. })));

        // Non-empty body with absent Content-Length (0) is rejected with 400
        let fx = m.step(CompanionEvent::HttpRequest {
            now_ms: 13_100,
            conn_id: 15,
            peer_ip: None,
            raw_head: b"POST /player/playback/play HTTP/1.1\r\nX-Plex-Client-Identifier: tick-c\r\n\r\n".to_vec(),
            body: b"unexpected-smuggled-body".to_vec(),
        });
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::HttpReply {
                conn_id: 15,
                reply: HttpResponse { status: 400, .. }
            }]
        ));
    }

    #[test]
    fn set_identity_empty_client_id_teardown_uses_previous_identity() {
        let mut m = boot_active_machine();
        assert_eq!(m.http_port(), 32501);

        let fx = http_get(
            &mut m,
            200,
            77,
            None,
            "/player/timeline/poll?wait=1&commandID=19",
            "X-Plex-Client-Identifier: ctrl-prev\r\n",
        );
        assert!(fx.is_empty());
        assert_eq!(m.active_waiter_count(), 1);

        let mut cleared = sample_identity();
        cleared.client_id.clear();
        let fx = m.step(CompanionEvent::SetIdentity {
            now_ms: 250,
            identity: cleared,
        });

        assert_eq!(m.state(), State::Disabled);
        assert_eq!(m.http_port(), 0);
        assert_eq!(m.active_waiter_count(), 0);
        assert_eq!(m.next_wake_ms(), None);

        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 77, reply } = e {
                let body = String::from_utf8_lossy(&reply.body);
                reply.status == 200
                    && reply.client_identifier == "tv-1"
                    && body.contains("commandID=\"19\"")
                    && body.contains("disconnected=\"1\"")
            } else {
                false
            }
        }));
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::SendGdmMulticast { packet } = e {
                let s = String::from_utf8_lossy(packet);
                s.starts_with("BYE * HTTP/1.1")
                    && s.contains("Resource-Identifier: tv-1\r\n")
                    && s.contains("Port: 32501\r\n")
            } else {
                false
            }
        }));
        assert!(fx
            .iter()
            .any(|e| matches!(e, CompanionEffect::StopListeners)));
    }

    #[test]
    fn parked_waiter_retains_command_id_after_controller_eviction() {
        let mut m = boot_active_machine();

        // Controller A parks wait=1 at commandID=42
        let fx = http_get(
            &mut m,
            100,
            501,
            None,
            "/player/timeline/poll?wait=1&commandID=42",
            "X-Plex-Client-Identifier: ctrl-a\r\n",
        );
        assert!(fx.is_empty());
        assert_eq!(m.controller_command_id("ctrl-a"), Some(42));

        // 16 other controllers arrive and evict ctrl-a from ControllerBook
        for i in 0..MAX_COMPANION_CONTROLLERS {
            let cid = format!("evictor-{i}");
            http_get(
                &mut m,
                200 + i as u64,
                600 + i as u64,
                None,
                "/player/playback/play?commandID=1",
                &format!("X-Plex-Client-Identifier: {cid}\r\n"),
            );
        }
        assert_eq!(m.controller_command_id("ctrl-a"), None);
        assert_eq!(m.active_waiter_count(), 1);

        // Waking A's parked poll (timeout) still emits commandID="42"
        let fx = m.step(CompanionEvent::Wake {
            now_ms: 100 + POLL_HOLD_MS,
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 501, reply } = e {
                String::from_utf8_lossy(&reply.body).contains("commandID=\"42\"")
            } else {
                false
            }
        }));

        // Also verify edge flush and teardown preserve commandID="42" after eviction
        let mut m = boot_active_machine();
        http_get(
            &mut m,
            100,
            502,
            None,
            "/player/timeline/poll?wait=1&commandID=42",
            "X-Plex-Client-Identifier: ctrl-a\r\n",
        );
        for i in 0..MAX_COMPANION_CONTROLLERS {
            let cid = format!("evictor-{i}");
            http_get(
                &mut m,
                200 + i as u64,
                700 + i as u64,
                None,
                "/player/playback/play?commandID=1",
                &format!("X-Plex-Client-Identifier: {cid}\r\n"),
            );
        }
        let mut t = TimelineState::stopped();
        t.state = TimelinePlaybackState::Playing;
        let fx = m.step(CompanionEvent::PlayerReadout {
            now_ms: 300,
            timeline: t,
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 502, reply } = e {
                String::from_utf8_lossy(&reply.body).contains("commandID=\"42\"")
            } else {
                false
            }
        }));

        http_get(
            &mut m,
            400,
            503,
            None,
            "/player/timeline/poll?wait=1&commandID=42",
            "X-Plex-Client-Identifier: ctrl-a\r\n",
        );
        for i in 0..MAX_COMPANION_CONTROLLERS {
            let cid = format!("evictor-b-{i}");
            http_get(
                &mut m,
                500 + i as u64,
                800 + i as u64,
                None,
                "/player/playback/play?commandID=1",
                &format!("X-Plex-Client-Identifier: {cid}\r\n"),
            );
        }
        let fx = m.step(CompanionEvent::Shutdown { now_ms: 600 });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 503, reply } = e {
                let body = String::from_utf8_lossy(&reply.body);
                body.contains("commandID=\"42\"") && body.contains("disconnected=\"1\"")
            } else {
                false
            }
        }));
    }

    #[test]
    fn subscribe_rejects_ineligible_peer_before_recording_controller_and_allows_ula_and_loopback() {
        let mut m = boot_active_machine();

        // Park wait=1 for sub-ctrl at commandID=5
        http_get(
            &mut m,
            100,
            900,
            None,
            "/player/timeline/poll?wait=1&commandID=5",
            "X-Plex-Client-Identifier: sub-ctrl\r\n",
        );
        assert_eq!(m.controller_command_id("sub-ctrl"), Some(5));
        assert_eq!(m.active_waiter_count(), 1);

        // Rejected subscribe (peer_ip: None and link-local fe80::1) must return 403 WITHOUT
        // advancing commandID, flushing the parked poll, or adding a subscriber
        let link_local = LanIp::parse("fe80::1").unwrap();
        assert!(link_local.is_ipv6_link_local());

        for (conn_id, peer) in [(901, None), (902, Some(link_local))] {
            let fx = http_get(
                &mut m,
                200,
                conn_id,
                peer,
                "/player/timeline/subscribe?protocol=http&port=32400&commandID=99",
                "X-Plex-Client-Identifier: sub-ctrl\r\n",
            );
            assert!(fx.iter().any(|e| {
                if let CompanionEffect::HttpReply {
                    conn_id: c,
                    reply: HttpResponse { status: 403, .. },
                } = e
                {
                    *c == conn_id
                } else {
                    false
                }
            }));
            assert_eq!(m.controller_command_id("sub-ctrl"), Some(5));
            assert_eq!(m.active_waiter_count(), 1);
            assert_eq!(m.subscriber_count(), 0);
        }

        // IPv6 ULA (fc00::1), IPv6 loopback (::1), and IPv4 loopback (127.0.0.1) succeed
        for (idx, addr) in ["fc00::1", "::1", "127.0.0.1"].into_iter().enumerate() {
            let ip = LanIp::parse(addr).unwrap();
            assert!(!ip.is_ipv6_link_local());
            let fx = http_get(
                &mut m,
                300 + idx as u64,
                910 + idx as u64,
                Some(ip),
                "/player/timeline/subscribe?protocol=http&port=32400&commandID=7",
                &format!("X-Plex-Client-Identifier: valid-sub-{idx}\r\n"),
            );
            assert!(fx.iter().any(|e| {
                if let CompanionEffect::HttpReply {
                    conn_id: c,
                    reply: HttpResponse { status: 200, .. },
                } = e
                {
                    *c == 910 + idx as u64
                } else {
                    false
                }
            }));
            assert!(fx
                .iter()
                .any(|e| matches!(e, CompanionEffect::PostSubscriberTimeline { .. })));
        }
        assert_eq!(m.subscriber_count(), 3);
    }

    #[test]
    fn wait_zero_poll_updates_parked_waiter_command_id() {
        let mut m = boot_active_machine();

        // Park wait=1 at commandID=7
        let fx = http_get(
            &mut m,
            100,
            1001,
            None,
            "/player/timeline/poll?wait=1&commandID=7",
            "X-Plex-Client-Identifier: ctrl-a\r\n",
        );
        assert!(fx.is_empty());
        assert_eq!(m.active_waiter_count(), 1);

        // Send wait=0 poll with commandID=9 (advances watermark without flushing wait=1)
        let fx = http_get(
            &mut m,
            200,
            1002,
            None,
            "/player/timeline/poll?wait=0&commandID=9",
            "X-Plex-Client-Identifier: ctrl-a\r\n",
        );
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 1002, reply } = e {
                String::from_utf8_lossy(&reply.body).contains("commandID=\"9\"")
            } else {
                false
            }
        }));
        assert_eq!(m.active_waiter_count(), 1);

        // When parked waiter later flushes on timeout, it uses commandID="9"
        let fx = m.step(CompanionEvent::Wake {
            now_ms: 100 + POLL_HOLD_MS,
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 1001, reply } = e {
                String::from_utf8_lossy(&reply.body).contains("commandID=\"9\"")
            } else {
                false
            }
        }));
    }

    #[test]
    fn session_not_ready_clears_cached_timeline_before_reactivation() {
        let mut m = boot_active_machine();

        let mut playing = TimelineState::stopped();
        playing.state = TimelinePlaybackState::Playing;
        playing.machine_id = "prev-server".to_owned();
        playing.rk = "98765".to_owned();
        playing.key = "/library/metadata/98765".to_owned();
        playing.time_ms = 45_000;
        playing.duration_ms = 120_000;
        m.step(CompanionEvent::PlayerReadout {
            now_ms: 200,
            timeline: playing,
        });

        // Sign out / profile switch (!session_ready)
        m.step(CompanionEvent::SetPolicy {
            now_ms: 300,
            remote_control_on: true,
            session_ready: false,
            foreground: true,
        });
        assert_eq!(m.state(), State::Disabled);
        assert_eq!(m.timeline_rev(), 0);

        // Reactivate before any new PlayerReadout arrives
        m.step(CompanionEvent::SetPolicy {
            now_ms: 400,
            remote_control_on: true,
            session_ready: true,
            foreground: true,
        });
        assert_eq!(m.state(), State::Active);

        let fx = http_get(
            &mut m,
            500,
            1100,
            None,
            "/player/timeline/poll?wait=0&type=video&commandID=1",
            "X-Plex-Client-Identifier: new-ctrl\r\n",
        );
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::HttpReply { conn_id: 1100, reply } = e {
                let body = String::from_utf8_lossy(&reply.body);
                reply.status == 200
                    && body.contains("state=\"stopped\"")
                    && !body.contains("98765")
                    && !body.contains("prev-server")
            } else {
                false
            }
        }));
    }

    #[test]
    fn pms_proxy_command_id_correlates_without_id_attr_and_preserves_inner_query_command_id() {
        let mut m = boot_active_machine();
        let sid_1 = ServerId::from_raw(42);

        // Real PMS <Command commandID="42" path="/player/timeline/poll" query="wait=1&commandID=7" clientIdentifier="ctrl-1"/>
        let poll = br#"<MediaContainer><Command commandID="42" path="/player/timeline/poll" query="wait=1&amp;commandID=7" clientIdentifier="ctrl-1"/></MediaContainer>"#;
        let fx = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 500,
            origin_sid: sid_1,
            origin_epoch: 11,
            origin_grant: 5,
            xml_bytes: poll.to_vec(),
        });
        assert!(fx.is_empty());
        assert_eq!(m.active_waiter_count(), 1);
        assert_eq!(m.controller_command_id("ctrl-1"), Some(7));

        let mut playing = TimelineState::stopped();
        playing.state = TimelinePlaybackState::Playing;
        let fx = m.step(CompanionEvent::PlayerReadout {
            now_ms: 600,
            timeline: playing,
        });
        assert!(fx.iter().any(|e| {
            if let CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 11,
                origin_grant: 5,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply,
            } = e
            {
                let body = String::from_utf8_lossy(&reply.body);
                *origin_sid == sid_1
                    && pid == "42"
                    && cid == "ctrl-1"
                    && reply.status == 200
                    && body.contains("commandID=\"7\"")
            } else {
                false
            }
        }));

        // Real PMS playback command without id="..." correlates ProxyReply via Some("99")
        let play = br#"<MediaContainer><Command commandID="99" path="/player/playback/play" clientIdentifier="ctrl-1"/></MediaContainer>"#;
        let fx = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 700,
            origin_sid: sid_1,
            origin_epoch: 11,
            origin_grant: 5,
            xml_bytes: play.to_vec(),
        });
        assert_eq!(m.controller_command_id("ctrl-1"), Some(99));
        assert!(fx.iter().any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Play))));
        assert!(fx.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 11,
                origin_grant: 5,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_1 && pid == "99" && cid == "ctrl-1"
        )));
    }

    #[test]
    fn identical_proxy_command_ids_across_origin_sids_and_epochs_route_strictly_and_only_teardown_sets_is_disconnect() {
        let mut m = boot_active_machine();
        let sid_a = ServerId::from_raw(10);
        let sid_b = ServerId::from_raw(20);
        let sid_c = ServerId::from_raw(30);

        // Two distinct (origin_sid, origin_epoch) hosts both send commandID="1" (no id attr) as wait=1 polls.
        let poll_a = br#"<MediaContainer><Command commandID="1" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-a"/></MediaContainer>"#;
        let poll_b = br#"<MediaContainer><Command commandID="1" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-b"/></MediaContainer>"#;
        assert!(m
            .step(CompanionEvent::ProxyEnvelope {
                now_ms: 500,
                origin_sid: sid_a,
                origin_epoch: 100,
                origin_grant: 1,
                xml_bytes: poll_a.to_vec(),
            })
            .is_empty());
        assert!(m
            .step(CompanionEvent::ProxyEnvelope {
                now_ms: 510,
                origin_sid: sid_b,
                origin_epoch: 200,
                origin_grant: 2,
                xml_bytes: poll_b.to_vec(),
            })
            .is_empty());
        assert_eq!(m.active_waiter_count(), 2);

        // A third host also uses commandID="1" for an immediate playback command while both waiters remain parked.
        let play_c = br#"<MediaContainer><Command commandID="1" path="/player/playback/play" clientIdentifier="ctrl-c"/></MediaContainer>"#;
        let fx_c = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 520,
            origin_sid: sid_c,
            origin_epoch: 300,
            origin_grant: 3,
            xml_bytes: play_c.to_vec(),
        });
        assert!(fx_c.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 300,
                origin_grant: 3,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_c && pid == "1" && cid == "ctrl-c"
        )));
        assert_eq!(m.active_waiter_count(), 2);

        // Significant readout edge wakes both parked waiters: each keeps its own (origin_sid, origin_epoch, origin_grant) and is_disconnect == false.
        let mut playing = TimelineState::stopped();
        playing.state = TimelinePlaybackState::Playing;
        let fx_edge = m.step(CompanionEvent::PlayerReadout {
            now_ms: 600,
            timeline: playing,
        });
        assert_eq!(
            fx_edge
                .iter()
                .filter(|e| matches!(e, CompanionEffect::ProxyReply { .. }))
                .count(),
            2
        );
        assert!(fx_edge.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 100,
                origin_grant: 1,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_a && pid == "1" && cid == "ctrl-a"
        )));
        assert!(fx_edge.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 200,
                origin_grant: 2,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_b && pid == "1" && cid == "ctrl-b"
        )));

        // Expired Wake drain must keep is_disconnect == false.
        assert!(m
            .step(CompanionEvent::ProxyEnvelope {
                now_ms: 700,
                origin_sid: sid_a,
                origin_epoch: 101,
                origin_grant: 1,
                xml_bytes: poll_a.to_vec(),
            })
            .is_empty());
        let fx_wake = m.step(CompanionEvent::Wake {
            now_ms: 700 + POLL_HOLD_MS,
        });
        assert!(fx_wake.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 101,
                origin_grant: 1,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_a && pid == "1" && cid == "ctrl-a"
        )));

        // SetPolicy(remote_control_on: false) drain marks is_disconnect == true on every flushed waiter.
        assert!(m
            .step(CompanionEvent::ProxyEnvelope {
                now_ms: 1_000 + POLL_HOLD_MS,
                origin_sid: sid_a,
                origin_epoch: 102,
                origin_grant: 1,
                xml_bytes: poll_a.to_vec(),
            })
            .is_empty());
        assert!(m
            .step(CompanionEvent::ProxyEnvelope {
                now_ms: 1_010 + POLL_HOLD_MS,
                origin_sid: sid_b,
                origin_epoch: 202,
                origin_grant: 2,
                xml_bytes: poll_b.to_vec(),
            })
            .is_empty());
        let fx_off = m.step(CompanionEvent::SetPolicy {
            now_ms: 1_020 + POLL_HOLD_MS,
            remote_control_on: false,
            session_ready: true,
            foreground: true,
        });
        assert!(fx_off.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 102,
                origin_grant: 1,
                is_disconnect: true,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_a && pid == "1" && cid == "ctrl-a"
        )));
        assert!(fx_off.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 202,
                origin_grant: 2,
                is_disconnect: true,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_b && pid == "1" && cid == "ctrl-b"
        )));

        // Re-enable and verify Shutdown drain also marks is_disconnect == true.
        m.step(CompanionEvent::SetPolicy {
            now_ms: 2_000 + POLL_HOLD_MS,
            remote_control_on: true,
            session_ready: true,
            foreground: true,
        });
        assert!(m
            .step(CompanionEvent::ProxyEnvelope {
                now_ms: 2_010 + POLL_HOLD_MS,
                origin_sid: sid_b,
                origin_epoch: 203,
                origin_grant: 2,
                xml_bytes: poll_b.to_vec(),
            })
            .is_empty());
        let fx_shut = m.step(CompanionEvent::Shutdown {
            now_ms: 2_020 + POLL_HOLD_MS,
        });
        assert!(fx_shut.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 203,
                origin_grant: 2,
                is_disconnect: true,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_b && pid == "1" && cid == "ctrl-b"
        )));
    }

    #[test]
    fn pubsub_envelope_executes_commands_and_never_emits_proxy_reply_or_parks_waiter() {
        let mut m = boot_active_machine();

        let xml = br#"<MediaContainer commandID="77"><Command commandID="77" clientIdentifier="ctrl-ps" type="playback" command="pause"/></MediaContainer>"#;
        let fx = m.step(CompanionEvent::PubsubEnvelope {
            now_ms: 500,
            xml_bytes: xml.to_vec(),
        });
        assert_eq!(m.controller_command_id("ctrl-ps"), Some(77));
        assert!(fx.iter().any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Pause))));
        assert!(!fx.iter().any(|e| matches!(e, CompanionEffect::ProxyReply { .. })));

        // Even a wait=1 timeline/poll delivered over PubSub neither emits ProxyReply nor parks a waiter.
        let poll = br#"<MediaContainer commandID="78"><Command commandID="78" clientIdentifier="ctrl-ps" type="timeline" command="poll" wait="1"/></MediaContainer>"#;
        let fx = m.step(CompanionEvent::PubsubEnvelope {
            now_ms: 600,
            xml_bytes: poll.to_vec(),
        });
        assert!(fx.is_empty());
        assert_eq!(m.active_waiter_count(), 0);
    }

    #[test]
    fn proxy_waiter_count_excludes_lan_http_waiters_and_remote_unsubscribe_is_forbidden() {
        let mut m = boot_active_machine();
        let lan = LanIp::from_ip(IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 50))).unwrap();

        // Register a LAN HTTP subscriber ("sub-c") and park a LAN HTTP wait=1 poll ("http-c").
        let fx_sub = http_get(
            &mut m,
            150,
            10,
            Some(lan),
            "/player/timeline/subscribe?port=32550&commandID=1",
            "X-Plex-Client-Identifier: sub-c\r\n",
        );
        assert!(fx_sub.iter().any(|e| matches!(
            e,
            CompanionEffect::HttpReply {
                conn_id: 10,
                reply: HttpResponse { status: 200, .. },
            }
        )));
        assert_eq!(m.subscriber_count(), 1);

        let fx_http_poll = http_get(
            &mut m,
            160,
            11,
            Some(lan),
            "/player/timeline/poll?wait=1&commandID=2",
            "X-Plex-Client-Identifier: http-c\r\n",
        );
        assert!(fx_http_poll.is_empty());
        assert_eq!(m.active_waiter_count(), 1);
        assert_eq!(m.proxy_waiter_count(), 0);

        // Park one PMS proxy wait=1 poll ("proxy-c") and verify proxy_waiter_count() counts only it.
        let sid_1 = ServerId::from_raw(7);
        let proxy_poll = br#"<MediaContainer><Command commandID="5" path="/player/timeline/poll" query="wait=1&amp;commandID=5" clientIdentifier="proxy-c"/></MediaContainer>"#;
        assert!(m
            .step(CompanionEvent::ProxyEnvelope {
                now_ms: 170,
                origin_sid: sid_1,
                origin_epoch: 1,
                origin_grant: 1,
                xml_bytes: proxy_poll.to_vec(),
            })
            .is_empty());
        assert_eq!(m.active_waiter_count(), 2);
        assert_eq!(m.proxy_waiter_count(), 1);

        // Remote ProxyEnvelope /player/timeline/unsubscribe succeeds for proxy_sub ONLY:
        // it never removes LAN subscriber ("sub-c") and never bumps LAN commandID ("sub-c" at 1).
        let remote_unsub = br#"<MediaContainer><Command commandID="6" path="/player/timeline/unsubscribe" clientIdentifier="sub-c"/></MediaContainer>"#;
        let fx_remote = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 180,
            origin_sid: sid_1,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: remote_unsub.to_vec(),
        });
        assert!(matches!(
            fx_remote.as_slice(),
            [CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 1,
                origin_grant: 1,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                reply: HttpResponse { status: 200, .. },
                ..
            }] if *origin_sid == sid_1 && pid == "6"
        ));
        assert_eq!(m.subscriber_count(), 1);
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Lan, "sub-c"),
            Some(1)
        );
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Remote, "sub-c"),
            Some(6)
        );

        // Same clientIdentifier ("http-c") over Remote unsubscribe and Remote /player/playback/play
        // never bumps the LAN controller watermark or flushes the parked LAN HTTP wait=1 waiter,
        // while link-local LAN /player/timeline/subscribe is still rejected with 403 before controller tracking.
        let remote_unsub_waiter = br#"<MediaContainer><Command commandID="90" path="/player/timeline/unsubscribe" clientIdentifier="http-c"/></MediaContainer>"#;
        let fx_unsub_waiter = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 182,
            origin_sid: sid_1,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: remote_unsub_waiter.to_vec(),
        });
        assert!(matches!(
            fx_unsub_waiter.as_slice(),
            [CompanionEffect::ProxyReply {
                reply: HttpResponse { status: 200, .. },
                ..
            }]
        ));
        assert_eq!(m.active_waiter_count(), 2);
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Lan, "http-c"),
            Some(2)
        );
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Remote, "http-c"),
            Some(90)
        );
        let ll = LanIp::parse("fe80::1").unwrap();
        let fx_ll = http_get(
            &mut m,
            183,
            99,
            Some(ll),
            "/player/timeline/subscribe?port=32550&commandID=500",
            "X-Plex-Client-Identifier: http-c\r\n",
        );
        assert!(matches!(
            fx_ll.as_slice(),
            [CompanionEffect::HttpReply {
                conn_id: 99,
                reply: HttpResponse { status: 403, .. },
            }]
        ));
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Lan, "http-c"),
            Some(2)
        );

        let remote_play_same_cid = br#"<MediaContainer><Command commandID="200" path="/player/playback/play" clientIdentifier="http-c"/></MediaContainer>"#;
        let fx_remote_play = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 185,
            origin_sid: sid_1,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: remote_play_same_cid.to_vec(),
        });
        assert_eq!(m.active_waiter_count(), 2);
        assert!(!fx_remote_play.iter().any(|e| matches!(e, CompanionEffect::HttpReply { .. })));
        assert!(fx_remote_play.iter().any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Play))));
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Lan, "http-c"),
            Some(2)
        );
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Remote, "http-c"),
            Some(200)
        );

        // LAN HTTP /player/timeline/unsubscribe removes "sub-c" cleanly.
        let fx_lan_unsub = http_get(
            &mut m,
            190,
            12,
            Some(lan),
            "/player/timeline/unsubscribe?commandID=7",
            "X-Plex-Client-Identifier: sub-c\r\n",
        );
        assert!(matches!(
            fx_lan_unsub.as_slice(),
            [CompanionEffect::HttpReply {
                conn_id: 12,
                reply: HttpResponse { status: 200, .. },
            }]
        ));
        assert_eq!(m.subscriber_count(), 0);
    }

    #[test]
    fn remote_controller_burst_does_not_evict_lan_subscriber_watermark() {
        let mut m = boot_active_machine();
        let lan = LanIp::from_ip(IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 50))).unwrap();

        let fx_sub = http_get(
            &mut m,
            150,
            10,
            Some(lan),
            "/player/timeline/subscribe?port=32550&commandID=7",
            "X-Plex-Client-Identifier: lan-sub\r\n",
        );
        assert!(fx_sub.iter().any(|e| matches!(
            e,
            CompanionEffect::HttpReply {
                conn_id: 10,
                reply: HttpResponse { status: 200, .. },
            }
        )));
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Lan, "lan-sub"),
            Some(7)
        );

        // Fill and overflow MAX_COMPANION_CONTROLLERS in Remote scope.
        let sid_1 = ServerId::from_raw(9);
        for i in 0..=MAX_COMPANION_CONTROLLERS + 2 {
            let xml = format!(
                "<MediaContainer><Command commandID=\"{}\" path=\"/player/playback/play\" clientIdentifier=\"rem-{i}\"/></MediaContainer>",
                i + 100
            );
            m.step(CompanionEvent::ProxyEnvelope {
                now_ms: 200 + i as u64,
                origin_sid: sid_1,
                origin_epoch: 1,
                origin_grant: 1,
                xml_bytes: xml.into_bytes(),
            });
        }

        // Oldest Remote entries evicted within Remote scope, while LAN watermark remains intact.
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Remote, "rem-0"),
            None
        );
        assert_eq!(
            m.controller_command_id_in_scope(
                TransportScope::Remote,
                &format!("rem-{}", MAX_COMPANION_CONTROLLERS + 2),
            ),
            Some((MAX_COMPANION_CONTROLLERS + 2 + 100) as i64)
        );
        assert_eq!(
            m.controller_command_id_in_scope(TransportScope::Lan, "lan-sub"),
            Some(7)
        );

        let mut playing = TimelineState::stopped();
        playing.state = TimelinePlaybackState::Playing;
        let fx_edge = m.step(CompanionEvent::PlayerReadout {
            now_ms: 500,
            timeline: playing,
        });
        assert!(fx_edge.iter().any(|e| {
            if let CompanionEffect::PostSubscriberTimeline { client_id, xml, .. } = e {
                client_id == "lan-sub" && xml.contains("commandID=\"7\"")
            } else {
                false
            }
        }));
    }

    #[test]
    fn remote_waiter_does_not_evict_full_lan_waiter_book_and_caps_enforce_per_scope() {
        let mut m = boot_active_machine();
        let lan = LanIp::from_ip(IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 50))).unwrap();

        for i in 0..MAX_PENDING_POLL_WAITERS {
            let fx = http_get(
                &mut m,
                200 + i as u64,
                100 + i as u64,
                Some(lan),
                &format!("/player/timeline/poll?wait=1&commandID={}", i + 1),
                &format!("X-Plex-Client-Identifier: lan-w-{i}\r\n"),
            );
            assert!(fx.is_empty());
        }
        assert_eq!(m.active_waiter_count(), MAX_PENDING_POLL_WAITERS);
        assert_eq!(m.proxy_waiter_count(), 0);

        // An incoming Proxy wait=1 poll must NOT evict any parked LAN waiter.
        let sid_1 = ServerId::from_raw(11);
        let proxy_poll = br#"<MediaContainer><Command commandID="50" path="/player/timeline/poll" query="wait=1&amp;commandID=50" clientIdentifier="remote-w-0"/></MediaContainer>"#;
        let fx_proxy = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 300,
            origin_sid: sid_1,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: proxy_poll.to_vec(),
        });
        assert!(fx_proxy.is_empty());
        assert_eq!(m.active_waiter_count(), MAX_PENDING_POLL_WAITERS + 1);
        assert_eq!(m.proxy_waiter_count(), 1);

        // Another LAN wait=1 poll evicts only the oldest LAN waiter (conn_id 100), preserving the Remote waiter.
        let fx_lan_over = http_get(
            &mut m,
            310,
            999,
            Some(lan),
            "/player/timeline/poll?wait=1&commandID=99",
            "X-Plex-Client-Identifier: lan-w-overflow\r\n",
        );
        assert!(matches!(
            fx_lan_over.as_slice(),
            [CompanionEffect::HttpReply {
                conn_id: 100,
                reply: HttpResponse { status: 200, .. },
            }]
        ));
        assert_eq!(m.active_waiter_count(), MAX_PENDING_POLL_WAITERS + 1);
        assert_eq!(m.proxy_waiter_count(), 1);
    }

    #[test]
    fn parked_proxy_waiter_retains_original_origin_grant_into_reply_effects() {
        let mut m = boot_active_machine();
        let sid_1 = ServerId::from_raw(5);

        // Admit a wait=1 poll under (sid_1, epoch=7, origin_grant=41).
        let poll_1 = br#"<MediaContainer><Command commandID="1" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-grant-1"/></MediaContainer>"#;
        assert!(m
            .step(CompanionEvent::ProxyEnvelope {
                now_ms: 500,
                origin_sid: sid_1,
                origin_epoch: 7,
                origin_grant: 41,
                xml_bytes: poll_1.to_vec(),
            })
            .is_empty());
        assert_eq!(m.proxy_waiter_count(), 1);

        // Even after a replacement grant (99) arrives on the same (sid_1, epoch=7),
        // the immediate reply uses 99 while the parked waiter keeps original origin_grant=41.
        let immediate = br#"<MediaContainer><Command commandID="2" path="/player/playback/play" clientIdentifier="ctrl-grant-2"/></MediaContainer>"#;
        let fx_imm = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 510,
            origin_sid: sid_1,
            origin_epoch: 7,
            origin_grant: 99,
            xml_bytes: immediate.to_vec(),
        });
        assert!(fx_imm.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 7,
                origin_grant: 99,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_1 && pid == "2" && cid == "ctrl-grant-2"
        )));

        let mut playing = TimelineState::stopped();
        playing.state = TimelinePlaybackState::Playing;
        let fx_edge = m.step(CompanionEvent::PlayerReadout {
            now_ms: 600,
            timeline: playing,
        });
        assert!(fx_edge.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 7,
                origin_grant: 41,
                is_disconnect: false,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_1 && pid == "1" && cid == "ctrl-grant-1"
        )));

        // Disconnect flush also preserves the parked waiter's original origin_grant=55.
        let poll_2 = br#"<MediaContainer><Command commandID="3" path="/player/timeline/poll" query="wait=1&amp;commandID=3" clientIdentifier="ctrl-grant-1"/></MediaContainer>"#;
        assert!(m
            .step(CompanionEvent::ProxyEnvelope {
                now_ms: 650,
                origin_sid: sid_1,
                origin_epoch: 7,
                origin_grant: 55,
                xml_bytes: poll_2.to_vec(),
            })
            .is_empty());
        let fx_off = m.step(CompanionEvent::SetPolicy {
            now_ms: 660,
            remote_control_on: false,
            session_ready: true,
            foreground: true,
        });
        assert!(fx_off.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 7,
                origin_grant: 55,
                is_disconnect: true,
                proxy_cmd_id: Some(pid),
                client_id: Some(cid),
                reply: HttpResponse { status: 200, .. },
            } if *origin_sid == sid_1 && pid == "3" && cid == "ctrl-grant-1"
        )));
    }

    #[test]
    fn gdm_suppressed_suppresses_hello_msearch_and_avoids_double_bye() {
        let mut m = CompanionMachine::new();
        m.step(CompanionEvent::SetIdentity {
            now_ms: 100,
            identity: sample_identity(),
        });
        m.step(CompanionEvent::SetGdmSuppressed {
            now_ms: 100,
            suppressed: true,
        });
        m.step(CompanionEvent::SetPolicy {
            now_ms: 100,
            remote_control_on: true,
            session_ready: true,
            foreground: true,
        });
        // HttpBound while suppressed must NOT emit HELLO and must NOT schedule announce wakeups.
        let fx = m.step(CompanionEvent::HttpBound {
            now_ms: 110,
            port: 32501,
        });
        assert!(fx.is_empty(), "{fx:?}");
        assert_eq!(m.next_wake_ms(), None);

        // M-SEARCH while suppressed is ignored.
        let fx = m.step(CompanionEvent::GdmDatagram {
            now_ms: 120,
            peer_ip: "192.168.1.9".to_owned(),
            peer_port: 32412,
            bytes: b"M-SEARCH * HTTP/1.1\r\n\r\n".to_vec(),
        });
        assert!(fx.is_empty(), "{fx:?}");

        // Unsuppress emits HELLO and starts answering M-SEARCH.
        let fx = m.step(CompanionEvent::SetGdmSuppressed {
            now_ms: 200,
            suppressed: false,
        });
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::SendGdmMulticast { packet }] if packet.starts_with(b"HELLO * HTTP/1.1")
        ));
        assert_eq!(m.next_wake_ms(), Some(200 + GDM_ANNOUNCE_INTERVAL_MS));

        let fx = m.step(CompanionEvent::GdmDatagram {
            now_ms: 210,
            peer_ip: "192.168.1.9".to_owned(),
            peer_port: 32412,
            bytes: b"M-SEARCH * HTTP/1.1\r\n\r\n".to_vec(),
        });
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::SendGdmUnicast { peer_port: 32412, .. }]
        ));

        // Re-suppress emits BYE once and clears next_announce_ms.
        let fx = m.step(CompanionEvent::SetGdmSuppressed {
            now_ms: 300,
            suppressed: true,
        });
        assert!(matches!(
            fx.as_slice(),
            [CompanionEffect::SendGdmMulticast { packet }] if packet.starts_with(b"BYE * HTTP/1.1")
        ));
        assert_eq!(m.next_wake_ms(), None);

        // Shutdown while suppressed must NOT emit a duplicate BYE.
        let fx = m.step(CompanionEvent::Shutdown { now_ms: 400 });
        assert!(
            !fx.iter()
                .any(|e| matches!(e, CompanionEffect::SendGdmMulticast { .. })),
            "{fx:?}"
        );
    }

    #[test]
    fn proxy_subscription_pushes_timeline_on_subscribe_command_edge_wake_and_teardown() {
        let mut m = boot_active_machine();
        let lan = LanIp::from_ip(IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 50))).unwrap();

        // LAN HTTP subscribe without port still fails with 400 before controller recording.
        let fx_bad_lan = http_get(
            &mut m,
            150,
            10,
            Some(lan),
            "/player/timeline/subscribe?protocol=http&commandID=5",
            "X-Plex-Client-Identifier: lan-bad\r\n",
        );
        assert!(matches!(
            fx_bad_lan.as_slice(),
            [CompanionEffect::HttpReply {
                conn_id: 10,
                reply: HttpResponse { status: 400, .. },
            }]
        ));
        assert_eq!(m.controller_command_id("lan-bad"), None);

        // Proxy /player/timeline/subscribe sets proxy_sub, acks, and emits immediate PostProxyTimeline.
        let sid = ServerId::from_raw(3);
        let sub_xml = br#"<MediaContainer><Command path="/player/timeline/subscribe" commandID="50" queryProtocol="ServerProxy"/></MediaContainer>"#;
        let fx_sub = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 200,
            origin_sid: sid,
            origin_epoch: 2,
            origin_grant: 9,
            xml_bytes: sub_xml.to_vec(),
        });
        assert!(fx_sub.iter().any(|e| matches!(
            e,
            CompanionEffect::ProxyReply {
                origin_sid,
                origin_epoch: 2,
                origin_grant: 9,
                is_disconnect: false,
                reply: HttpResponse { status: 200, .. },
                ..
            } if *origin_sid == sid
        )));
        assert!(fx_sub.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                origin_sid,
                origin_epoch: 2,
                origin_grant: 9,
                is_disconnect: false,
                command_id: 50,
                xml,
            } if *origin_sid == sid && xml.contains("commandID=\"50\"")
        )));

        // Command from proxy (not in Playing/Paused transition) emits PostProxyTimeline and advances sub.command_id to envelope commandID=55.
        let play_xml = br#"<MediaContainer><Command path="/player/playback/play" commandID="55" clientIdentifier="ctrl-web"/></MediaContainer>"#;
        let fx_cmd = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 250,
            origin_sid: sid,
            origin_epoch: 2,
            origin_grant: 9,
            xml_bytes: play_xml.to_vec(),
        });
        assert!(fx_cmd.iter().any(|e| matches!(
            e,
            CompanionEffect::Playback(PlaybackCommand::Play)
        )));
        assert!(fx_cmd.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 55,
                is_disconnect: false,
                xml,
                ..
            } if xml.contains("commandID=\"55\"")
        )));

        // PlayerReadout edge emits PostProxyTimeline immediately with updated command_id=55 and schedules 1 Hz wake.
        let mut t = TimelineState::stopped();
        t.state = TimelinePlaybackState::Playing;
        t.rk = "42".to_owned();
        let fx_edge = m.step(CompanionEvent::PlayerReadout {
            now_ms: 300,
            timeline: t,
        });
        assert!(fx_edge.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 55,
                is_disconnect: false,
                xml,
                ..
            } if xml.contains("ratingKey=\"42\"") && xml.contains("commandID=\"55\"")
        )));
        assert_eq!(m.next_wake_ms(), Some(300 + SUBSCRIBER_PUSH_INTERVAL_MS));

        let fx_wake = m.step(CompanionEvent::Wake {
            now_ms: 300 + SUBSCRIBER_PUSH_INTERVAL_MS,
        });
        assert!(fx_wake.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 55,
                is_disconnect: false,
                ..
            }
        )));

        // Teardown emits PostProxyTimeline disconnected="1" with latest command_id=55.
        let fx_off = m.step(CompanionEvent::SetPolicy {
            now_ms: 2_000,
            remote_control_on: false,
            session_ready: true,
            foreground: true,
        });
        assert!(fx_off.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                origin_sid,
                origin_epoch: 2,
                origin_grant: 9,
                is_disconnect: true,
                command_id: 55,
                xml,
            } if *origin_sid == sid && xml.contains("disconnected=\"1\"")
        )));
    }

    #[test]
    fn proxy_subscription_advances_envelope_command_id_and_defers_stale_pre_execution_pushes() {
        let mut m = boot_active_machine();
        let sid = ServerId::from_raw(3);

        // 1. Initial subscribe uses PMS envelope commandID="1".
        let sub1 = br#"<MediaContainer><Command path="/player/timeline/subscribe" commandID="1" clientIdentifier="ServerProxy" queryProtocol="ServerProxy"/></MediaContainer>"#;
        let fx_sub1 = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 100,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: sub1.to_vec(),
        });
        assert!(fx_sub1.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline { command_id: 1, .. }
        )));

        // 2. PlayMedia (envelope commandID="2", queryCommandID="1") must advance sub.command_id to 2
        //    and MUST NOT emit a premature state="stopped" PostProxyTimeline before playback starts.
        let play_media = br#"<MediaContainer><Command commandID="2" path="/player/playback/playMedia" clientIdentifier="ctrl-a" queryCommandID="1" queryKey="/library/metadata/99" queryPlayqueueid="7" queryMachineIdentifier="m-1"/></MediaContainer>"#;
        let fx_pm = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 120,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: play_media.to_vec(),
        });
        assert!(fx_pm.iter().any(|e| matches!(e, CompanionEffect::PlayMedia(_))));
        assert!(
            !fx_pm
                .iter()
                .any(|e| matches!(e, CompanionEffect::PostProxyTimeline { .. })),
            "PlayMedia must not push stale state=stopped timeline: {fx_pm:?}"
        );

        // Buffering readout with continuing=true pushes immediately with command_id=2.
        let mut tl = TimelineState::stopped();
        tl.state = TimelinePlaybackState::Buffering;
        tl.continuing = true;
        tl.rk = "99".to_owned();
        tl.key = "/library/metadata/99".to_owned();
        tl.pq_id = "7".to_owned();
        let fx_buf = m.step(CompanionEvent::PlayerReadout {
            now_ms: 130,
            timeline: tl.clone(),
        });
        assert!(fx_buf.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 2,
                xml,
                ..
            } if xml.contains("state=\"buffering\"") && xml.contains("continuing=\"1\"")
        )));

        // Playing readout pushes with command_id=2.
        tl.state = TimelinePlaybackState::Playing;
        tl.continuing = false;
        let fx_play = m.step(CompanionEvent::PlayerReadout {
            now_ms: 150,
            timeline: tl.clone(),
        });
        assert!(fx_play.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 2,
                xml,
                ..
            } if xml.contains("state=\"playing\"") && xml.contains("commandID=\"2\"")
        )));

        // 3. Pause while Playing advances sub.command_id=3 (even when queryCommandID=2 is smaller)
        //    and defers synchronous stale state="playing" push until readout becomes Paused.
        let pause_xml = br#"<MediaContainer><Command commandID="3" path="/player/playback/pause" clientIdentifier="ctrl-a" queryCommandID="2"/></MediaContainer>"#;
        let fx_pause = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 200,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 2,
            xml_bytes: pause_xml.to_vec(),
        });
        assert!(fx_pause.iter().any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Pause))));
        assert!(
            !fx_pause
                .iter()
                .any(|e| matches!(e, CompanionEffect::PostProxyTimeline { .. })),
            "Pause while Playing must defer stale playing push: {fx_pause:?}"
        );
        tl.state = TimelinePlaybackState::Paused;
        let fx_paused = m.step(CompanionEvent::PlayerReadout {
            now_ms: 205,
            timeline: tl.clone(),
        });
        assert!(fx_paused.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                origin_grant: 2,
                command_id: 3,
                xml,
                ..
            } if xml.contains("state=\"paused\"") && xml.contains("commandID=\"3\"")
        )));

        // 4. Play while Paused advances sub.command_id=4 and defers stale paused push.
        let resume_xml = br#"<MediaContainer><Command commandID="4" path="/player/playback/play" clientIdentifier="ctrl-b" queryCommandID="1"/></MediaContainer>"#;
        let fx_resume = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 250,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 2,
            xml_bytes: resume_xml.to_vec(),
        });
        assert!(fx_resume.iter().any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Play))));
        assert!(
            !fx_resume
                .iter()
                .any(|e| matches!(e, CompanionEffect::PostProxyTimeline { .. })),
            "Play while Paused must defer stale paused push: {fx_resume:?}"
        );
        tl.state = TimelinePlaybackState::Playing;
        let fx_resumed = m.step(CompanionEvent::PlayerReadout {
            now_ms: 255,
            timeline: tl,
        });
        assert!(fx_resumed.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 4,
                xml,
                ..
            } if xml.contains("state=\"playing\"") && xml.contains("commandID=\"4\"")
        )));

        // 5. Stop while Playing advances sub.command_id=5 and defers stale playing push.
        let stop_xml = br#"<MediaContainer><Command commandID="5" path="/player/playback/stop" clientIdentifier="ctrl-a" queryCommandID="3"/></MediaContainer>"#;
        let fx_stop = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 300,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 2,
            xml_bytes: stop_xml.to_vec(),
        });
        assert!(fx_stop.iter().any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Stop))));
        assert!(
            !fx_stop
                .iter()
                .any(|e| matches!(e, CompanionEffect::PostProxyTimeline { .. })),
            "Stop while Playing must defer stale playing push: {fx_stop:?}"
        );
        let fx_stopped = m.step(CompanionEvent::PlayerReadout {
            now_ms: 305,
            timeline: TimelineState::stopped(),
        });
        assert!(fx_stopped.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 5,
                xml,
                ..
            } if xml.contains("state=\"stopped\"") && xml.contains("commandID=\"5\"")
        )));

        // 6. Fresh TimelineSubscribe on the same origin resets command_id (e.g. PMS restart).
        let sub_reset = br#"<MediaContainer><Command path="/player/timeline/subscribe" commandID="1" clientIdentifier="ServerProxy" queryProtocol="ServerProxy"/></MediaContainer>"#;
        let fx_reset = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 400,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 2,
            xml_bytes: sub_reset.to_vec(),
        });
        assert!(fx_reset.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 1,
                xml,
                ..
            } if xml.contains("commandID=\"1\"")
        )));
    }

    #[test]
    fn proxy_subscription_defers_skip_to_and_seek_to_only_while_active() {
        let mut m = boot_active_machine();
        let sid = ServerId::from_raw(3);

        let sub = br#"<MediaContainer><Command path="/player/timeline/subscribe" commandID="1" clientIdentifier="ServerProxy" queryProtocol="ServerProxy"/></MediaContainer>"#;
        let _ = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 100,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: sub.to_vec(),
        });

        // While Stopped, SkipTo/SeekTo must NOT defer (not actively playing anything).
        let skip_stopped = br#"<MediaContainer><Command commandID="2" path="/player/playback/skipTo" clientIdentifier="ctrl-a" queryCommandID="1" queryPlayQueueItemID="28841" queryKey="/library/metadata/2117"/></MediaContainer>"#;
        let fx_skip_stopped = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 120,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: skip_stopped.to_vec(),
        });
        assert!(fx_skip_stopped.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 2,
                xml,
                ..
            } if xml.contains("state=\"stopped\"") && xml.contains("commandID=\"2\"")
        )));

        // Transition into active playback on episode rk=2116 / item=28840.
        let mut tl = TimelineState::stopped();
        tl.state = TimelinePlaybackState::Playing;
        tl.rk = "2116".to_owned();
        tl.key = "/library/metadata/2116".to_owned();
        tl.pq_id = "4283".to_owned();
        tl.pq_item_id = "28840".to_owned();
        tl.pq_version = 1;
        tl.time_ms = 12_000;
        let _ = m.step(CompanionEvent::PlayerReadout {
            now_ms: 150,
            timeline: tl.clone(),
        });

        // SeekTo while Playing advances command_id=3 and defers stale pre-seek time=12000 push.
        let seek_xml = br#"<MediaContainer><Command commandID="3" path="/player/playback/seekTo" clientIdentifier="ctrl-a" queryCommandID="2" queryOffset="135000"/></MediaContainer>"#;
        let fx_seek = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 200,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: seek_xml.to_vec(),
        });
        assert!(fx_seek.iter().any(|e| matches!(
            e,
            CompanionEffect::Playback(PlaybackCommand::SeekTo { offset_ms: 135_000 })
        )));
        assert!(
            !fx_seek
                .iter()
                .any(|e| matches!(e, CompanionEffect::PostProxyTimeline { .. })),
            "SeekTo while Playing must defer stale pre-seek push: {fx_seek:?}"
        );
        tl.time_ms = 135_000;
        let fx_seeked = m.step(CompanionEvent::PlayerReadout {
            now_ms: 205,
            timeline: tl.clone(),
        });
        assert!(fx_seeked.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 3,
                xml,
                ..
            } if xml.contains("commandID=\"3\"") && xml.contains("time=\"135000\"")
        )));

        // SkipTo arriving right when sub.next_push_ms is due advances command_id=4, defers stale
        // push, AND bumps next_push_ms so a same-tick Wake does not flush stale pre-effect state.
        let due_ms = 205 + SUBSCRIBER_PUSH_INTERVAL_MS;
        let skip_playing = br#"<MediaContainer><Command commandID="4" path="/player/playback/skipTo" clientIdentifier="ctrl-a" queryCommandID="3" queryPlayQueueItemID="28841" queryKey="/library/metadata/2117"/></MediaContainer>"#;
        let fx_skip = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: due_ms,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: skip_playing.to_vec(),
        });
        assert!(fx_skip.iter().any(|e| matches!(
            e,
            CompanionEffect::Playback(PlaybackCommand::SkipTo {
                play_queue_item_id: Some(28841),
                ..
            })
        )));
        assert!(
            !fx_skip
                .iter()
                .any(|e| matches!(e, CompanionEffect::PostProxyTimeline { .. })),
            "SkipTo while Playing must defer stale old-episode push: {fx_skip:?}"
        );
        let fx_same_tick_wake = m.step(CompanionEvent::Wake { now_ms: due_ms });
        assert!(
            !fx_same_tick_wake
                .iter()
                .any(|e| matches!(e, CompanionEffect::PostProxyTimeline { .. })),
            "same-tick Wake after deferred proxy command must not flush stale pre-effect timeline: {fx_same_tick_wake:?}"
        );

        let mut next_tl = TimelineState::stopped();
        next_tl.state = TimelinePlaybackState::Buffering;
        next_tl.continuing = true;
        next_tl.rk = "2117".to_owned();
        next_tl.key = "/library/metadata/2117".to_owned();
        next_tl.pq_id = "4283".to_owned();
        next_tl.pq_item_id = "28841".to_owned();
        next_tl.pq_version = 1;
        let fx_switched = m.step(CompanionEvent::PlayerReadout {
            now_ms: due_ms + 10,
            timeline: next_tl,
        });
        assert!(fx_switched.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 4,
                xml,
                ..
            } if xml.contains("commandID=\"4\"")
                && xml.contains("ratingKey=\"2117\"")
                && xml.contains("playQueueID=\"4283\"")
                && xml.contains("playQueueItemID=\"28841\"")
                && xml.contains("continuing=\"1\"")
        )));

        // If a deferred command turns out to be a no-op, the next 1 Hz Wake still confirms command_id.
        let noop_due_ms = due_ms + 10 + SUBSCRIBER_PUSH_INTERVAL_MS;
        let skip_noop = br#"<MediaContainer><Command commandID="5" path="/player/playback/skipTo" clientIdentifier="ctrl-a" queryCommandID="4" queryPlayQueueItemID="99999" queryKey="/library/metadata/99999"/></MediaContainer>"#;
        let fx_noop = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: noop_due_ms,
            origin_sid: sid,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: skip_noop.to_vec(),
        });
        assert!(!fx_noop
            .iter()
            .any(|e| matches!(e, CompanionEffect::PostProxyTimeline { .. })));
        let fx_noop_same_wake = m.step(CompanionEvent::Wake {
            now_ms: noop_due_ms,
        });
        assert!(!fx_noop_same_wake
            .iter()
            .any(|e| matches!(e, CompanionEffect::PostProxyTimeline { .. })));
        let fx_noop_later_wake = m.step(CompanionEvent::Wake {
            now_ms: noop_due_ms + SUBSCRIBER_PUSH_INTERVAL_MS,
        });
        assert!(fx_noop_later_wake.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                command_id: 5,
                xml,
                ..
            } if xml.contains("commandID=\"5\"")
        )));
    }

    #[test]
    fn proxy_subscription_uses_incoming_command_id_across_server_switch() {
        let mut m = boot_active_machine();
        let sid_a = ServerId::from_raw(3);
        let sid_b = ServerId::from_raw(4);

        let sub_a = br#"<MediaContainer><Command path="/player/timeline/subscribe" commandID="50" clientIdentifier="ServerProxy" queryProtocol="ServerProxy"/></MediaContainer>"#;
        let fx_a = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 100,
            origin_sid: sid_a,
            origin_epoch: 1,
            origin_grant: 1,
            xml_bytes: sub_a.to_vec(),
        });
        assert!(fx_a.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                origin_sid,
                command_id: 50,
                ..
            } if *origin_sid == sid_a
        )));

        m.step(CompanionEvent::ProxyOriginClosed {
            origin_sid: sid_a,
            origin_epoch: 1,
        });

        let sub_b = br#"<MediaContainer><Command path="/player/timeline/subscribe" commandID="5" clientIdentifier="ServerProxy" queryProtocol="ServerProxy"/></MediaContainer>"#;
        let fx_b = m.step(CompanionEvent::ProxyEnvelope {
            now_ms: 200,
            origin_sid: sid_b,
            origin_epoch: 2,
            origin_grant: 1,
            xml_bytes: sub_b.to_vec(),
        });
        assert!(fx_b.iter().any(|e| matches!(
            e,
            CompanionEffect::PostProxyTimeline {
                origin_sid,
                origin_epoch: 2,
                command_id: 5,
                xml,
                ..
            } if *origin_sid == sid_b && xml.contains("commandID=\"5\"")
        )));
    }
}

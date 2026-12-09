use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, SocketAddrV6, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use super::super::companion::machine::MAX_COMPANION_SUBSCRIBERS;
use super::super::companion::wire::{parse_http_head, MAX_PROXY_COMMANDS};
use super::super::companion::{
    extract_pubsub_envelope, find_http_head_end, is_allowed_origin, parse_content_length,
    preferred_http_port, CompanionEffect, CompanionEvent, CompanionIdentity, CompanionMachine,
    HttpResponse, LanIp, TimelineState, MAX_GDM_PACKET_BYTES, MAX_HTTP_HEAD_BYTES,
};

pub(crate) const MAX_COMPANION_HTTP_CONNS: usize = 32;
pub(crate) const MAX_COMPANION_HTTP_ACCEPTS_PER_PASS: usize = 16;
pub(crate) const MAX_SUBSCRIBER_INFLIGHT: usize = 8;
pub(crate) const MAX_PROXY_REPLY_INFLIGHT: usize = 8;
pub(crate) const MAX_DISCONNECT_REPLY_INFLIGHT: usize = 8;
pub(crate) const MAX_PUBSUB_FRAME_BYTES: usize = 512 * 1024;
pub(crate) const MAX_COMPANION_REMOTE_ARRIVALS: usize = 64;
pub(crate) const MAX_COMPANION_REMOTE_DRAIN_PER_PUMP: usize = 16;
pub(crate) const MAX_PENDING_PROXY_REPLIES: usize = 64;
pub(crate) const MAX_GDM_PACKETS_PER_DRAIN: usize = 32;
pub(crate) const MAX_GDM_ARRIVALS: usize = 64;

const HTTP_POLL_MS: libc::c_int = 250;
const HTTP_TEARDOWN_POLL_MS: libc::c_int = 25;
const HTTP_IDLE_TIMEOUT_MS: u64 = 2_500;
const HTTP_TEARDOWN_FLUSH_POLLS: u32 = 10;
const GDM_POLL_MS: libc::c_int = 250;
const GDM_MULTICAST_RETRY_POLLS: u32 = 20;
const SUBSCRIBER_CONNECT_TIMEOUT_MS: u64 = 1_500;
const SUBSCRIBER_IO_TIMEOUT_MS: u64 = 1_500;
const SUBSCRIBER_DRAIN_BYTES: usize = 256;
const PROXY_BACKOFF_BASE_MS: u64 = 1_000;
const PROXY_BACKOFF_CEIL_MS: u64 = 30_000;
const PUBSUB_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const PUBSUB_IDLE_TIMEOUT: Duration = Duration::from_secs(65);
const PUBSUB_BACKOFF_BASE_MS: u64 = 1_000;
const PUBSUB_BACKOFF_CEIL_MS: u64 = 30_000;
const DEVICE_REG_RETRY_MS: u64 = 60_000;
const REG_IDLE: u32 = 0;
const REG_OK_ACTIVE: u32 = 1;
const REG_OK_CLEARED: u32 = 2;
const REG_FAILED: u32 = 3;
const REG_GEN_MASK: u32 = 0x3FFF_FFFF;

fn next_reg_gen(gen: u32) -> u32 {
    let next = gen.wrapping_add(1) & REG_GEN_MASK;
    if next == 0 {
        1
    } else {
        next
    }
}

fn pack_reg_outcome(gen: u32, code: u32) -> u32 {
    ((gen & REG_GEN_MASK) << 2) | (code & 0b11)
}

fn unpack_reg_outcome(raw: u32) -> (u32, u32) {
    (raw >> 2, raw & 0b11)
}

fn token_fingerprint(token: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in token.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[derive(Default)]
struct Monotonic {
    prev: Option<u32>,
    total_ms: u64,
}

impl Monotonic {
    fn at(&mut self, tick_ms: u32) -> u64 {
        let now = match self.prev {
            None => {
                self.prev = Some(tick_ms);
                0
            }
            Some(prev) => {
                self.prev = Some(tick_ms);
                self.total_ms.saturating_add(u64::from(tick_ms.wrapping_sub(prev)))
            }
        };
        self.total_ms = now;
        now
    }

    fn current(&self) -> u64 {
        self.total_ms
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CompanionNetConfig {
    pub(crate) multicast_addr: Ipv4Addr,
    pub(crate) multicast_iface: Ipv4Addr,
    pub(crate) gdm_discovery_port: u16,
    pub(crate) gdm_server_port: u16,
    pub(crate) gdm_bind_ip: Ipv4Addr,
    pub(crate) join_multicast: bool,
    pub(crate) gdm_announce_port: u16,
    pub(crate) gdm_announce_ip: Ipv4Addr,
    pub(crate) http_bind_ip: Ipv4Addr,
    pub(crate) preferred_http_port: u16,
    pub(crate) allow_ephemeral_http_fallback: bool,
    pub(crate) multicast_loop: bool,
    pub(crate) enable_remote_transports: bool,
    pub(crate) pubsub_override_url: Option<String>,
}

impl CompanionNetConfig {
    pub(crate) fn for_flavour(flavour: Option<&str>) -> Self {
        let mcast = Ipv4Addr::from(super::super::companion::wire::GDM_MULTICAST_ADDR);
        Self {
            multicast_addr: mcast,
            multicast_iface: Ipv4Addr::UNSPECIFIED,
            gdm_discovery_port: super::super::companion::wire::GDM_DISCOVERY_PORT,
            gdm_server_port: super::super::companion::wire::GDM_SERVER_PORT,
            gdm_bind_ip: Ipv4Addr::UNSPECIFIED,
            join_multicast: true,
            gdm_announce_port: super::super::companion::wire::GDM_SERVER_PORT,
            gdm_announce_ip: mcast,
            http_bind_ip: Ipv4Addr::UNSPECIFIED,
            preferred_http_port: preferred_http_port(flavour),
            allow_ephemeral_http_fallback: true,
            multicast_loop: true,
            enable_remote_transports: true,
            pubsub_override_url: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn loopback(
        gdm_discovery_port: u16,
        gdm_server_port: u16,
        gdm_announce_port: u16,
    ) -> Self {
        Self {
            multicast_addr: Ipv4Addr::from(super::super::companion::wire::GDM_MULTICAST_ADDR),
            multicast_iface: Ipv4Addr::LOCALHOST,
            gdm_discovery_port,
            gdm_server_port,
            gdm_bind_ip: Ipv4Addr::LOCALHOST,
            join_multicast: false,
            gdm_announce_port,
            gdm_announce_ip: Ipv4Addr::LOCALHOST,
            http_bind_ip: Ipv4Addr::LOCALHOST,
            preferred_http_port: 0,
            allow_ephemeral_http_fallback: true,
            multicast_loop: false,
            enable_remote_transports: false,
            pubsub_override_url: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn loopback_with_remote(
        gdm_discovery_port: u16,
        gdm_server_port: u16,
        gdm_announce_port: u16,
        pubsub_override_url: Option<String>,
    ) -> Self {
        Self {
            enable_remote_transports: true,
            pubsub_override_url,
            ..Self::loopback(gdm_discovery_port, gdm_server_port, gdm_announce_port)
        }
    }
}

pub(crate) struct CompanionPumpOut {
    pub(crate) effects: Vec<CompanionEffect>,
    pub(crate) pq_update: Option<(plx_plex::plex::ServerId, String, i64, Vec<plx_plex::plex::QueueRow>)>,
    pub(crate) active: bool,
}

struct PqRefreshResult {
    gen: u64,
    source_sid: plx_plex::plex::ServerId,
    pq_id: String,
    update: Option<(i64, Vec<plx_plex::plex::QueueRow>)>,
}

struct PendingPlayQueueRefresh {
    gen: u64,
    #[allow(dead_code)]
    source_sid: plx_plex::plex::ServerId,
    rx: Receiver<PqRefreshResult>,
}

struct PendingSubTimeline {
    client_id: String,
    url: String,
    xml: String,
    client_identifier: String,
}

struct PendingProxyReply {
    is_disconnect: bool,
    origin_sid: plx_plex::plex::ServerId,
    origin_grant_epoch: u32,
    proxy_cmd_id: String,
    reply: HttpResponse,
    cancel: Arc<AtomicBool>,
}

struct PendingProxyTimeline {
    origin_sid: plx_plex::plex::ServerId,
    origin_epoch: u64,
    origin_grant_epoch: u32,
    is_disconnect: bool,
    command_id: i64,
    xml: String,
    cancel: Arc<AtomicBool>,
}

fn is_owned_proxy_origin(sid: plx_plex::plex::ServerId) -> bool {
    plx_plex::plex::server_facts(sid).is_some_and(|f| f.owned)
        && !plx_plex::plex::is_ephemeral_server(sid)
}

pub(crate) struct CompanionOwner {
    machine: CompanionMachine,
    clock: Monotonic,
    resources: Resources,
    last_identity: Option<(String, String)>,
    last_policy: Option<(bool, bool, bool)>,
    last_foreground: bool,
    pq_refresh_gen: u64,
    pq_inflight: bool,
    pq_coalesced: Option<(plx_plex::plex::ServerId, String, i64)>,
    pending_pq_refresh: Option<PendingPlayQueueRefresh>,
    subscriber_inflight: Arc<AtomicUsize>,
    proxy_reply_inflight: Arc<AtomicUsize>,
    disconnect_reply_inflight: Arc<AtomicUsize>,
    disconnect_slot_signal: Arc<(Mutex<()>, Condvar)>,
    pending_sub_timelines: Vec<PendingSubTimeline>,
    pending_proxy_replies: VecDeque<PendingProxyReply>,
    proxy_timeline_inflight: Arc<AtomicBool>,
    pending_proxy_timeline: Option<PendingProxyTimeline>,
    last_logged_proxy_tl: Option<(bool, i64, &'static str)>,
    last_gdm_suppressed: bool,
    device_reg_inflight: Arc<AtomicBool>,
    device_reg_outcome: Arc<AtomicU32>,
    device_reg_gen: u32,
    device_reg_retry_at_ms: Option<u64>,
    plextv_proxy_registered: bool,
    pending_device_reg: Option<(u32, String, String, String, Option<String>)>,
    last_sent_device_reg: Option<(String, u64, String, Option<String>)>,
    last_dev_reg_creds: Option<(String, String)>,
    last_server_roster_gen: Option<u32>,
    last_server_facts_gen: Option<u32>,
    last_current_server: Option<plx_plex::plex::ServerId>,
    has_owned_proxy_server: bool,
    failed_proxy_target: Option<plx_plex::plex::ServerId>,
    proxy_spawn_retry_at_ms: Option<u64>,
    last_session_gen: Option<u32>,
    last_pubsub_url: Option<String>,
    failed_pubsub_target: Option<String>,
    pubsub_spawn_retry_at_ms: Option<u64>,
    #[cfg(test)]
    fail_reply_spawns: bool,
    #[cfg(test)]
    reply_worker_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    reply_worker_pre_send_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

enum Resources {
    Disabled,
    Live(LiveNet),
}

impl CompanionOwner {
    pub(crate) fn live(flavour: Option<&str>) -> Self {
        Self::with_resources(Resources::Live(LiveNet::new(CompanionNetConfig::for_flavour(flavour))))
    }

    pub(crate) fn disabled() -> Self {
        Self::with_resources(Resources::Disabled)
    }

    #[cfg(test)]
    pub(crate) fn with_config(cfg: CompanionNetConfig) -> Self {
        Self::with_resources(Resources::Live(LiveNet::new(cfg)))
    }

    fn with_resources(resources: Resources) -> Self {
        Self {
            machine: CompanionMachine::new(),
            clock: Monotonic::default(),
            resources,
            last_identity: None,
            last_policy: None,
            last_foreground: false,
            pq_refresh_gen: 0,
            pq_inflight: false,
            pq_coalesced: None,
            pending_pq_refresh: None,
            subscriber_inflight: Arc::new(AtomicUsize::new(0)),
            proxy_reply_inflight: Arc::new(AtomicUsize::new(0)),
            disconnect_reply_inflight: Arc::new(AtomicUsize::new(0)),
            disconnect_slot_signal: Arc::new((Mutex::new(()), Condvar::new())),
            pending_sub_timelines: Vec::new(),
            pending_proxy_replies: VecDeque::new(),
            proxy_timeline_inflight: Arc::new(AtomicBool::new(false)),
            pending_proxy_timeline: None,
            last_logged_proxy_tl: None,
            last_gdm_suppressed: false,
            device_reg_inflight: Arc::new(AtomicBool::new(false)),
            device_reg_outcome: Arc::new(AtomicU32::new(0)),
            device_reg_gen: 0,
            device_reg_retry_at_ms: None,
            plextv_proxy_registered: false,
            pending_device_reg: None,
            last_sent_device_reg: None,
            last_dev_reg_creds: None,
            last_server_roster_gen: None,
            last_server_facts_gen: None,
            last_current_server: None,
            has_owned_proxy_server: false,
            failed_proxy_target: None,
            proxy_spawn_retry_at_ms: None,
            last_session_gen: None,
            last_pubsub_url: None,
            failed_pubsub_target: None,
            pubsub_spawn_retry_at_ms: None,
            #[cfg(test)]
            fail_reply_spawns: false,
            #[cfg(test)]
            reply_worker_hook: None,
            #[cfg(test)]
            reply_worker_pre_send_hook: None,
        }
    }

    pub(crate) fn set_identity(&mut self, tick_ms: u32, identity: CompanionIdentity) {
        let key = (identity.client_id.clone(), identity.device_name.clone());
        if self.last_identity.as_ref() == Some(&key) {
            return;
        }
        self.last_identity = Some(key);
        let now_ms = self.clock.at(tick_ms);
        let mut fx = self.machine.step(CompanionEvent::SetIdentity { now_ms, identity });
        let _ = self.execute_io_effects(&mut fx);
    }

    pub(crate) fn pump(
        &mut self,
        tick_ms: u32,
        remote_control_on: bool,
        session_ready: bool,
        foreground: bool,
        timeline: Option<TimelineState>,
    ) -> CompanionPumpOut {
        let now_ms = self.clock.at(tick_ms);
        let mut app_effects = Vec::new();
        let mut fx = Vec::new();

        let policy = (remote_control_on, session_ready, foreground);
        let fg_edge = !self.last_foreground && foreground;
        self.last_foreground = foreground;
        if self.last_policy != Some(policy) {
            self.last_policy = Some(policy);
            self.machine.step_into(
                CompanionEvent::SetPolicy {
                    now_ms,
                    remote_control_on,
                    session_ready,
                    foreground,
                },
                &mut fx,
            );
            app_effects.extend(self.execute_io_effects(&mut fx));
        }

        if fg_edge {
            if let Resources::Live(live) = &mut self.resources {
                live.rejoin_multicast();
            }
        }

        if let Some(timeline) = timeline {
            self.machine
                .step_into(CompanionEvent::PlayerReadout { now_ms, timeline }, &mut fx);
        }

        // Reconcile proxy/pubsub workers before draining remote_rx so any server/session
        // rotation increments worker epochs before queued envelopes are admitted.
        self.sync_remote_workers();

        let http_gdm = match &mut self.resources {
            Resources::Disabled => Vec::new(),
            Resources::Live(live) => live.drain_http_and_gdm_arrivals(),
        };
        for kind in http_gdm {
            self.handle_arrival(now_ms, kind, &mut fx);
        }
        app_effects.extend(self.execute_io_effects(&mut fx));
        self.drain_pending_proxy_replies();
        self.drain_pending_proxy_timeline();

        let mut remote_drained = 0usize;
        while remote_drained < MAX_COMPANION_REMOTE_DRAIN_PER_PUMP {
            let proxy_admissible = self
                .pending_proxy_replies
                .len()
                .saturating_add(MAX_PROXY_COMMANDS)
                .saturating_add(self.machine.proxy_waiter_count())
                <= MAX_PENDING_PROXY_REPLIES;
            let pubsub_admissible = self
                .pending_proxy_replies
                .len()
                .saturating_add(self.machine.proxy_waiter_count())
                <= MAX_PENDING_PROXY_REPLIES;

            let next_remote = match &mut self.resources {
                Resources::Disabled => None,
                Resources::Live(live) => {
                    live.next_admissible_remote(pubsub_admissible, proxy_admissible)
                }
            };
            let Some(kind) = next_remote else {
                break;
            };
            remote_drained += 1;
            self.handle_arrival(now_ms, kind, &mut fx);
            app_effects.extend(self.execute_io_effects(&mut fx));
        }
        if remote_drained == MAX_COMPANION_REMOTE_DRAIN_PER_PUMP {
            plx_machine::present::wake_from_worker();
        }

        for _ in 0..8 {
            if self.machine.next_wake_ms().is_some_and(|at| at <= now_ms) {
                self.machine
                    .step_into(CompanionEvent::Wake { now_ms }, &mut fx);
            } else {
                break;
            }
        }

        app_effects.extend(self.execute_io_effects(&mut fx));
        self.drain_pending_sub_timelines();
        self.drain_pending_proxy_replies();
        self.drain_pending_proxy_timeline();
        self.drain_pending_device_reg();

        let pq_update = self.drain_pq_update();

        CompanionPumpOut {
            effects: app_effects,
            pq_update,
            active: self.machine.is_enabled(),
        }
    }

    fn handle_arrival(&mut self, now_ms: u64, kind: ArrivalKind, fx: &mut Vec<CompanionEffect>) {
        match kind {
            ArrivalKind::HttpBound { port } => {
                if let Resources::Live(live) = &mut self.resources {
                    live.bound_http_port = port;
                }
                self.machine
                    .step_into(CompanionEvent::HttpBound { now_ms, port }, fx);
                if port > 0 && self.machine.is_enabled() {
                    plx_base::eventlog::log(&format!("companion: listening port={port}"));
                }
            }
            ArrivalKind::GdmDatagram { peer_ip, peer_port, bytes } => {
                self.machine.step_into(
                    CompanionEvent::GdmDatagram { now_ms, peer_ip, peer_port, bytes },
                    fx,
                );
            }
            ArrivalKind::HttpRequest { conn_id, peer_ip, raw_head, body } => {
                let unsub_client_id = parse_http_head(&raw_head)
                    .ok()
                    .filter(|h| h.path == "/player/timeline/unsubscribe")
                    .and_then(|h| h.client_id);
                self.machine.step_into(
                    CompanionEvent::HttpRequest { now_ms, conn_id, peer_ip, raw_head, body },
                    fx,
                );
                if self.machine.subscriber_count() == 0 {
                    self.pending_sub_timelines.clear();
                } else if let Some(cid) = unsub_client_id {
                    self.pending_sub_timelines.retain(|entry| entry.client_id != cid);
                }
            }
            ArrivalKind::HttpWaiterClosed { conn_id } => {
                self.machine
                    .step_into(CompanionEvent::HttpWaiterClosed { conn_id }, fx);
            }
            ArrivalKind::ProxyEnvelope {
                source_sid,
                worker_epoch,
                poll_grant_epoch,
                xml_bytes,
            } => {
                let grant_ok = is_owned_proxy_origin(source_sid)
                    && plx_plex::plex::client_for(source_sid)
                        .is_some_and(|c| c.has_token() && c.grant_epoch() == poll_grant_epoch);
                if grant_ok {
                    plx_base::eventlog::log(&format!(
                        "companion: proxy envelope bytes={}",
                        xml_bytes.len()
                    ));
                    self.machine.step_into(
                        CompanionEvent::ProxyEnvelope {
                            now_ms,
                            origin_sid: source_sid,
                            origin_epoch: worker_epoch,
                            origin_grant: poll_grant_epoch,
                            xml_bytes,
                        },
                        fx,
                    );
                }
            }
            ArrivalKind::PubsubEnvelope {
                worker_epoch: _,
                xml_bytes,
            } => {
                self.machine.step_into(
                    CompanionEvent::PubsubEnvelope { now_ms, xml_bytes },
                    fx,
                );
            }
        }
    }

    pub(crate) fn sync_policy(
        &mut self,
        tick_ms: u32,
        remote_control_on: bool,
        session_ready: bool,
        foreground: bool,
    ) -> bool {
        let now_ms = self.clock.at(tick_ms);
        let policy = (remote_control_on, session_ready, foreground);
        let fg_edge = !self.last_foreground && foreground;
        self.last_foreground = foreground;
        if self.last_policy != Some(policy) {
            self.last_policy = Some(policy);
            let mut fx = self.machine.step(CompanionEvent::SetPolicy {
                now_ms,
                remote_control_on,
                session_ready,
                foreground,
            });
            let _ = self.execute_io_effects(&mut fx);
        }
        if fg_edge {
            if let Resources::Live(live) = &mut self.resources {
                live.rejoin_multicast();
            }
        }
        self.sync_remote_workers();
        self.drain_pending_proxy_replies();
        self.drain_pending_proxy_timeline();
        self.drain_pending_device_reg();
        !self.machine.is_enabled()
    }

    pub(crate) fn deliver_readout(&mut self, tick_ms: u32, timeline: TimelineState) {
        let now_ms = self.clock.at(tick_ms);
        let mut fx = self
            .machine
            .step(CompanionEvent::PlayerReadout { now_ms, timeline });
        let _ = self.execute_io_effects(&mut fx);
    }

    pub(crate) fn start_pq_refresh(
        &mut self,
        sid: plx_plex::plex::ServerId,
        pq_id: String,
        center_item_id: i64,
    ) {
        if !self.machine.is_enabled()
            || matches!(self.resources, Resources::Disabled)
            || !sid.is_set()
            || pq_id.is_empty()
        {
            return;
        }
        if self.pq_inflight {
            self.pq_coalesced = Some((sid, pq_id, center_item_id));
            return;
        }
        self.spawn_pq_worker(sid, pq_id, center_item_id);
    }

    fn spawn_pq_worker(
        &mut self,
        sid: plx_plex::plex::ServerId,
        pq_id: String,
        center_item_id: i64,
    ) {
        self.pq_refresh_gen = self.pq_refresh_gen.wrapping_add(1);
        let gen = self.pq_refresh_gen;
        let (tx, rx) = mpsc::channel();
        self.pq_inflight = true;
        self.pending_pq_refresh = Some(PendingPlayQueueRefresh {
            gen,
            source_sid: sid,
            rx,
        });
        let pq_id_for_worker = pq_id;
        let spawned = plx_base::task::spawn_off_frame("comp-pq", move |_off| {
            let update = plx_plex::plex::client_for(sid)
                .and_then(|c| c.play_queue_window_with_version(&pq_id_for_worker, center_item_id));
            let _ = tx.send(PqRefreshResult {
                gen,
                source_sid: sid,
                pq_id: pq_id_for_worker,
                update,
            });
            plx_machine::present::wake_from_worker();
        });
        if !spawned {
            self.pq_inflight = false;
            self.pending_pq_refresh = None;
        }
    }

    pub(crate) fn drain_pq_update(
        &mut self,
    ) -> Option<(plx_plex::plex::ServerId, String, i64, Vec<plx_plex::plex::QueueRow>)> {
        let finished = match &self.pending_pq_refresh {
            Some(pending) => match pending.rx.try_recv() {
                Ok(res) => Some(Some((pending.gen, res))),
                Err(TryRecvError::Disconnected) => Some(None),
                Err(TryRecvError::Empty) => None,
            },
            None => {
                if !self.pq_inflight && self.machine.is_enabled() {
                    if let Some((sid, pq_id, center)) = self.pq_coalesced.take() {
                        self.spawn_pq_worker(sid, pq_id, center);
                    }
                }
                return None;
            }
        };
        let maybe_res = finished?;
        self.pending_pq_refresh = None;
        self.pq_inflight = false;
        let out = maybe_res.and_then(|(expected_gen, res)| {
            if res.gen == expected_gen && self.machine.is_enabled() {
                res.update
                    .map(|(version, rows)| (res.source_sid, res.pq_id, version, rows))
            } else {
                None
            }
        });
        if self.machine.is_enabled() {
            if let Some((sid, pq_id, center)) = self.pq_coalesced.take() {
                self.spawn_pq_worker(sid, pq_id, center);
            }
        }
        out
    }

    pub(crate) fn shutdown(&mut self, tick_ms: u32) {
        let now_ms = self.clock.at(tick_ms);
        self.last_policy = Some((false, false, false));
        self.last_foreground = false;
        self.pq_inflight = false;
        self.pq_coalesced = None;
        self.pending_pq_refresh = None;
        self.pending_sub_timelines.clear();
        let mut fx = self.machine.step(CompanionEvent::Shutdown { now_ms });
        self.last_logged_proxy_tl = None;
        self.last_gdm_suppressed = false;
        let _ = self.execute_io_effects(&mut fx);
        self.sync_device_registration(now_ms, false, None, false);
        self.drain_pending_device_reg();

        let mut timeout_slices: u32 = 10;
        let mut wakeup_budget = self.pending_proxy_replies.len().saturating_add(16);
        while timeout_slices > 0 && wakeup_budget > 0 {
            self.drain_pending_proxy_replies();
            self.drain_pending_proxy_timeline();
            self.drain_pending_device_reg();
            let has_pending_disc = self.pending_proxy_replies.iter().any(|r| r.is_disconnect)
                || self.pending_proxy_timeline.as_ref().is_some_and(|t| t.is_disconnect)
                || self.pending_device_reg.is_some();
            let inflight = self
                .disconnect_reply_inflight
                .load(Ordering::Acquire)
                .saturating_add(usize::from(self.device_reg_inflight.load(Ordering::Acquire)));
            if !has_pending_disc && inflight == 0 {
                break;
            }
            let (lock, cvar) = &*self.disconnect_slot_signal;
            if let Ok(guard) = lock.lock() {
                let live_reply_inflight = self.disconnect_reply_inflight.load(Ordering::Acquire);
                let live_dev_inflight =
                    usize::from(self.device_reg_inflight.load(Ordering::Acquire));
                let live_inflight = live_reply_inflight.saturating_add(live_dev_inflight);
                let should_wait = if has_pending_disc {
                    live_inflight >= MAX_DISCONNECT_REPLY_INFLIGHT || live_inflight == inflight
                } else {
                    live_inflight > 0
                };
                if should_wait {
                    let (wait_guard, wait_res) = cvar
                        .wait_timeout(guard, Duration::from_millis(25))
                        .unwrap_or_else(|e| e.into_inner());
                    drop(wait_guard);
                    let spawn_refused_retry = has_pending_disc
                        && ((live_reply_inflight < MAX_DISCONNECT_REPLY_INFLIGHT
                            && (!self.pending_proxy_replies.is_empty()
                                || self.pending_proxy_timeline.is_some()))
                            || (live_dev_inflight == 0 && self.pending_device_reg.is_some()));
                    if wait_res.timed_out() || spawn_refused_retry {
                        timeout_slices = timeout_slices.saturating_sub(1);
                    } else {
                        wakeup_budget = wakeup_budget.saturating_sub(1);
                    }
                }
            }
        }
        self.last_dev_reg_creds = None;
        let (out_gen, code) = unpack_reg_outcome(self.device_reg_outcome.swap(0, Ordering::AcqRel));
        if out_gen == self.device_reg_gen && code == REG_OK_CLEARED {
            self.plextv_proxy_registered = false;
        }
    }

    #[cfg(test)]
    pub(crate) fn join_remote_for_test(&self, timeout: Duration) -> bool {
        let Resources::Live(live) = &self.resources else {
            return true;
        };
        live.join_remote_for_test(timeout)
    }

    #[cfg(test)]
    pub(crate) fn join_proxy_for_test(&self, timeout: Duration) -> bool {
        let Resources::Live(live) = &self.resources else {
            return true;
        };
        live.join_proxy_for_test(timeout)
    }

    #[cfg(test)]
    pub(crate) fn wait_pubsub_opened_for_test(&self, timeout: Duration) -> bool {
        let Resources::Live(live) = &self.resources else {
            return false;
        };
        live.wait_pubsub_opened_for_test(timeout)
    }

    #[cfg(test)]
    pub(crate) fn set_fail_remote_spawns_for_test(&mut self, fail: bool) {
        if let Resources::Live(live) = &mut self.resources {
            live.fail_remote_spawns = fail;
        }
    }

    #[cfg(test)]
    pub(crate) fn remote_spawn_attempts_for_test(&self) -> u32 {
        let Resources::Live(live) = &self.resources else {
            return 0;
        };
        live.remote_spawn_attempts
    }

    #[cfg(test)]
    pub(crate) fn has_remote_workers_for_test(&self) -> (bool, bool) {
        let Resources::Live(live) = &self.resources else {
            return (false, false);
        };
        (live.proxy.is_some(), live.pubsub.is_some())
    }

    #[cfg(test)]
    pub(crate) fn set_pubsub_override_for_test(&mut self, url: Option<String>) {
        if let Resources::Live(live) = &mut self.resources {
            live.cfg.pubsub_override_url = url;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_fail_reply_spawns_for_test(&mut self, fail: bool) {
        self.fail_reply_spawns = fail;
    }

    #[cfg(test)]
    pub(crate) fn set_reply_worker_hook_for_test(
        &mut self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        self.reply_worker_hook = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_reply_worker_pre_send_hook_for_test(
        &mut self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        self.reply_worker_pre_send_hook = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_proxy_poll_pre_hook_for_test(
        &mut self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        if let Resources::Live(live) = &mut self.resources {
            *live
                .proxy_poll_pre_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = hook;
        }
    }

    fn reset_remote_tracking(&mut self) {
        self.last_server_roster_gen = None;
        self.last_server_facts_gen = None;
        self.last_current_server = None;
        self.has_owned_proxy_server = false;
        self.failed_proxy_target = None;
        self.proxy_spawn_retry_at_ms = None;
        self.last_session_gen = None;
        self.last_pubsub_url = None;
        self.failed_pubsub_target = None;
        self.pubsub_spawn_retry_at_ms = None;
    }

    fn sync_remote_workers(&mut self) {
        let enabled = self.machine.is_enabled();
        let now_ms = self.clock.current();
        let (live_enable_remote, closed_proxy, desired_pubsub_some, live_proxy_healthy, active_proxy_sid) = {
            let Resources::Live(live) = &mut self.resources else {
                return;
            };
            if !enabled || !live.cfg.enable_remote_transports {
                let enable_remote = live.cfg.enable_remote_transports;
                let closed = live.cancel_remote_workers();
                (enable_remote, closed, false, false, None)
            } else {
                let mut closed = None;
                let proxy_exited = live
                    .proxy
                    .as_ref()
                    .is_some_and(|w| w.exited_flag.load(Ordering::Acquire));
                if proxy_exited {
                    if let Some(exited_sid) = live.active_proxy_sid {
                        self.failed_proxy_target = Some(exited_sid);
                        self.proxy_spawn_retry_at_ms =
                            Some(now_ms.saturating_add(PROXY_BACKOFF_BASE_MS));
                    }
                    closed = live.cancel_proxy_worker();
                }
                let pubsub_exited = live
                    .pubsub
                    .as_ref()
                    .is_some_and(|w| w.exited_flag.load(Ordering::Acquire));
                if pubsub_exited {
                    if let Some(exited_url) = live.active_pubsub_url.clone() {
                        self.failed_pubsub_target = Some(exited_url);
                        self.pubsub_spawn_retry_at_ms =
                            Some(now_ms.saturating_add(PUBSUB_BACKOFF_BASE_MS));
                    }
                    live.cancel_pubsub_worker();
                }

                let roster_gen = plx_plex::plex::server_roster_gen();
                let facts_gen = plx_plex::plex::server_facts_gen();
                let current_sid = plx_plex::plex::current_server();
                let roster_changed = self.last_server_roster_gen != Some(roster_gen)
                    || self.last_server_facts_gen != Some(facts_gen)
                    || self.last_current_server != Some(current_sid);
                let proxy_retry_due = self
                    .proxy_spawn_retry_at_ms
                    .is_some_and(|at| now_ms >= at);
                if roster_changed || proxy_retry_due {
                    let target_sid = plx_plex::plex::companion_proxy::select_proxy_server();
                    self.has_owned_proxy_server = target_sid.is_some();
                    self.last_server_roster_gen = Some(roster_gen);
                    self.last_server_facts_gen = Some(facts_gen);
                    self.last_current_server = Some(current_sid);
                    match target_sid {
                        None => {
                            if let Some(c) = live.cancel_proxy_worker() {
                                closed = Some(c);
                            }
                            self.failed_proxy_target = None;
                            self.proxy_spawn_retry_at_ms = None;
                        }
                        Some(sid) => {
                            let blocked_by_backoff =
                                self.failed_proxy_target == Some(sid) && !proxy_retry_due;
                            if !blocked_by_backoff {
                                if let Some(c) = live.sync_proxy_worker(Some(sid)) {
                                    closed = Some(c);
                                }
                                if live.proxy.is_none() {
                                    self.failed_proxy_target = Some(sid);
                                    self.proxy_spawn_retry_at_ms =
                                        Some(now_ms.saturating_add(PROXY_BACKOFF_BASE_MS));
                                } else {
                                    self.failed_proxy_target = None;
                                    self.proxy_spawn_retry_at_ms = None;
                                }
                            }
                        }
                    }
                }

                let desired_pubsub = if let Some(ref override_url) = live.cfg.pubsub_override_url {
                    Some(override_url.clone())
                } else if !self.has_owned_proxy_server {
                    self.last_session_gen = None;
                    self.last_pubsub_url = None;
                    None
                } else {
                    let ses_gen = plx_plex::plex::session::current_gen();
                    if self.last_session_gen != Some(ses_gen) {
                        let ses = plx_plex::plex::session::peek();
                        self.last_pubsub_url = plx_plex::plex::companion_pubsub_credentials(&ses)
                            .and_then(|(uid, cid, tok)| {
                                plx_plex::plex::companion_pubsub_url(uid, &cid, &tok)
                            });
                        self.last_session_gen = Some(ses_gen);
                    }
                    self.last_pubsub_url.clone()
                };
                let pubsub_retry_due = self
                    .pubsub_spawn_retry_at_ms
                    .is_some_and(|at| now_ms >= at);
                match desired_pubsub.as_ref() {
                    None => {
                        if live.active_pubsub_url.is_some() || live.pubsub.is_some() {
                            live.sync_pubsub_worker(None);
                        }
                        self.failed_pubsub_target = None;
                        self.pubsub_spawn_retry_at_ms = None;
                    }
                    Some(url) => {
                        let need_sync =
                            live.active_pubsub_url.as_ref() != Some(url) || live.pubsub.is_none();
                        let blocked_by_backoff =
                            self.failed_pubsub_target.as_ref() == Some(url) && !pubsub_retry_due;
                        if need_sync && !blocked_by_backoff {
                            live.sync_pubsub_worker(Some(url.clone()));
                            if live.pubsub.is_none() {
                                self.failed_pubsub_target = Some(url.clone());
                                self.pubsub_spawn_retry_at_ms =
                                    Some(now_ms.saturating_add(PUBSUB_BACKOFF_BASE_MS));
                            } else {
                                self.failed_pubsub_target = None;
                                self.pubsub_spawn_retry_at_ms = None;
                            }
                        }
                    }
                }

                let healthy = live.proxy.as_ref().is_some_and(|w| {
                    !w.exited_flag.load(Ordering::Acquire) && w.healthy.load(Ordering::Acquire)
                });
                (
                    live.cfg.enable_remote_transports,
                    closed,
                    live.pubsub.is_some(),
                    healthy,
                    live.active_proxy_sid,
                )
            }
        };

        if let Some((origin_sid, origin_epoch)) = closed_proxy {
            let _ = self.machine.step(CompanionEvent::ProxyOriginClosed {
                origin_sid,
                origin_epoch,
            });
        }

        let suppress_gdm = enabled
            && live_enable_remote
            && live_proxy_healthy
            && active_proxy_sid
                .and_then(plx_plex::plex::client_for)
                .is_some_and(|c| {
                    !matches!(
                        c.link(),
                        Some(
                            plx_plex::plex::probe::Location::Remote
                                | plx_plex::plex::probe::Location::Relay
                        )
                    )
                });
        if suppress_gdm != self.last_gdm_suppressed {
            self.last_gdm_suppressed = suppress_gdm;
            let mut fx = self.machine.step(CompanionEvent::SetGdmSuppressed {
                now_ms,
                suppressed: suppress_gdm,
            });
            let _ = self.execute_io_effects(&mut fx);
        }

        if !enabled || !live_enable_remote {
            self.reset_remote_tracking();
        }
        self.sync_device_registration(
            now_ms,
            enabled && live_enable_remote,
            active_proxy_sid,
            desired_pubsub_some,
        );
        self.drain_pending_device_reg();
    }

    fn sync_device_registration(
        &mut self,
        now_ms: u64,
        active_remote: bool,
        active_proxy_sid: Option<plx_plex::plex::ServerId>,
        has_pubsub: bool,
    ) {
        let (out_gen, out_code) =
            unpack_reg_outcome(self.device_reg_outcome.swap(0, Ordering::AcqRel));
        if out_code != REG_IDLE && out_gen == self.device_reg_gen {
            match out_code {
                REG_OK_CLEARED => {
                    self.plextv_proxy_registered = false;
                    self.last_dev_reg_creds = None;
                }
                REG_OK_ACTIVE => {
                    self.plextv_proxy_registered = true;
                }
                REG_FAILED => {
                    self.device_reg_retry_at_ms =
                        Some(now_ms.saturating_add(DEVICE_REG_RETRY_MS));
                }
                _ => {}
            }
        }
        if self
            .device_reg_retry_at_ms
            .is_some_and(|at| now_ms >= at)
        {
            self.device_reg_retry_at_ms = None;
            self.last_sent_device_reg = None;
        }
        let desired = if active_remote {
            active_proxy_sid
                .and_then(plx_plex::plex::client_for)
                .map(|c| c.machine_id().to_owned())
                .filter(|m| !m.is_empty())
                .map(|mid| {
                    let provides = if has_pubsub {
                        plx_plex::plex::identity::PROVIDES_PUBSUB
                    } else {
                        plx_plex::plex::identity::PROVIDES_PLAYER
                    };
                    (provides.to_owned(), Some(mid))
                })
        } else {
            None
        };
        let target = match desired {
            Some(reg) => Some(reg),
            None if self.plextv_proxy_registered => {
                Some((plx_plex::plex::identity::PROVIDES.to_owned(), None))
            }
            None => {
                self.last_dev_reg_creds = None;
                None
            }
        };
        let Some((provides, proxied_by)) = target else {
            return;
        };
        let (creds, signed_out) = if proxied_by.is_some() {
            let ses = plx_plex::plex::session::peek();
            let c = plx_plex::plex::companion_device_registration_credentials(&ses);
            if let Some(ref pair) = c {
                self.last_dev_reg_creds = Some(pair.clone());
            }
            (c, false)
        } else {
            let ses = plx_plex::plex::session::peek();
            let live = plx_plex::plex::companion_device_registration_credentials(&ses);
            if live.is_some() {
                (live, false)
            } else {
                (self.last_dev_reg_creds.take(), true)
            }
        };
        let Some((client_id, token)) = creds else {
            if signed_out {
                self.plextv_proxy_registered = false;
                self.last_sent_device_reg = None;
                self.device_reg_retry_at_ms = None;
            }
            return;
        };
        if let Some((_, pending_client, _, _, None)) = &self.pending_device_reg {
            if *pending_client != client_id {
                return;
            }
        }
        let target_key = (
            client_id.clone(),
            token_fingerprint(&token),
            provides.clone(),
            proxied_by.clone(),
        );
        if self.last_sent_device_reg.as_ref() == Some(&target_key) {
            return;
        }
        if proxied_by.is_some() {
            self.plextv_proxy_registered = true;
        }
        self.device_reg_retry_at_ms = None;
        self.device_reg_gen = next_reg_gen(self.device_reg_gen);
        self.device_reg_outcome.store(0, Ordering::Release);
        self.last_sent_device_reg = Some(target_key);
        self.pending_device_reg = Some((
            self.device_reg_gen,
            client_id,
            token,
            provides,
            proxied_by,
        ));
    }

    fn drain_pending_device_reg(&mut self) {
        let Some((reg_gen, client_id, token, provides, proxied_by)) =
            self.pending_device_reg.take()
        else {
            return;
        };
        if !try_spawn_device_reg(
            Arc::clone(&self.device_reg_inflight),
            Arc::clone(&self.device_reg_outcome),
            Arc::clone(&self.disconnect_slot_signal),
            reg_gen,
            client_id.clone(),
            token.clone(),
            provides.clone(),
            proxied_by.clone(),
        ) {
            self.pending_device_reg =
                Some((reg_gen, client_id, token, provides, proxied_by));
        }
    }

    fn enqueue_pending_proxy_timeline(&mut self, item: PendingProxyTimeline) {
        if self
            .pending_proxy_timeline
            .as_ref()
            .is_some_and(|cur| cur.is_disconnect && !item.is_disconnect)
        {
            return;
        }
        self.pending_proxy_timeline = Some(item);
    }

    fn drain_pending_proxy_timeline(&mut self) {
        if matches!(self.resources, Resources::Disabled) {
            return;
        }
        let Some(item) = self.pending_proxy_timeline.take() else {
            return;
        };
        if !is_owned_proxy_origin(item.origin_sid)
            || plx_plex::plex::client_for(item.origin_sid)
                .is_none_or(|c| !c.has_token() || c.grant_epoch() != item.origin_grant_epoch)
        {
            return;
        }
        if !item.is_disconnect
            && !matches!(&self.resources, Resources::Live(live) if live.proxy_epoch == item.origin_epoch)
        {
            return;
        }
        let res = if item.is_disconnect {
            try_spawn_proxy_timeline_disconnect(
                Arc::clone(&self.disconnect_reply_inflight),
                MAX_DISCONNECT_REPLY_INFLIGHT,
                Some(Arc::clone(&self.disconnect_slot_signal)),
                item,
            )
        } else {
            try_spawn_proxy_timeline(Arc::clone(&self.proxy_timeline_inflight), item)
        };
        if let Err(returned) = res {
            self.enqueue_pending_proxy_timeline(returned);
        }
    }

    #[cfg(test)]
    pub(crate) fn bound_http_port(&self) -> u16 {
        self.machine.http_port()
    }

    #[cfg(test)]
    pub(crate) fn is_enabled(&self) -> bool {
        self.machine.is_enabled()
    }

    #[cfg(test)]
    pub(crate) fn subscriber_count(&self) -> usize {
        self.machine.subscriber_count()
    }

    #[cfg(test)]
    pub(crate) fn active_waiter_count(&self) -> usize {
        self.machine.active_waiter_count()
    }

    #[cfg(test)]
    pub(crate) fn controller_command_id(&self, client_id: &str) -> Option<i64> {
        self.machine.controller_command_id(client_id)
    }

    fn enqueue_pending_sub_timeline(&mut self, item: PendingSubTimeline) {
        if let Some(existing) = self
            .pending_sub_timelines
            .iter_mut()
            .find(|entry| entry.client_id == item.client_id)
        {
            *existing = item;
            return;
        }
        if self.pending_sub_timelines.len() >= MAX_COMPANION_SUBSCRIBERS {
            self.pending_sub_timelines.remove(0);
        }
        self.pending_sub_timelines.push(item);
    }

    fn drain_pending_sub_timelines(&mut self) {
        let Resources::Live(live) = &self.resources else {
            return;
        };
        if !self.machine.is_enabled() {
            return;
        }
        let cancel = Arc::clone(&live.sub_cancel);
        while !self.pending_sub_timelines.is_empty() {
            let entry = &self.pending_sub_timelines[0];
            if try_spawn_subscriber_post(
                Arc::clone(&self.subscriber_inflight),
                Arc::clone(&cancel),
                &entry.url,
                &entry.xml,
                &entry.client_identifier,
            ) {
                self.pending_sub_timelines.remove(0);
            } else {
                break;
            }
        }
    }

    fn enqueue_pending_proxy_reply(&mut self, pending: PendingProxyReply) {
        if self.pending_proxy_replies.len() >= MAX_PENDING_PROXY_REPLIES {
            if pending.is_disconnect {
                if let Some(pos) = self
                    .pending_proxy_replies
                    .iter()
                    .position(|r| !r.is_disconnect)
                {
                    self.pending_proxy_replies.remove(pos);
                } else {
                    self.pending_proxy_replies.pop_front();
                }
            } else {
                plx_base::eventlog::log(
                    "companion: pending proxy reply queue full; dropping reply",
                );
                return;
            }
        }
        self.pending_proxy_replies.push_back(pending);
    }

    fn drain_pending_proxy_replies(&mut self) {
        if matches!(self.resources, Resources::Disabled) {
            return;
        }
        let mut ordinary_full = false;
        let mut disconnect_full = false;
        let mut idx = 0usize;
        while idx < self.pending_proxy_replies.len() {
            let is_disconnect = self.pending_proxy_replies[idx].is_disconnect;
            if (is_disconnect && disconnect_full) || (!is_disconnect && ordinary_full) {
                idx += 1;
                continue;
            }
            let Some(item) = self.pending_proxy_replies.remove(idx) else {
                break;
            };
            if !is_owned_proxy_origin(item.origin_sid)
                || plx_plex::plex::client_for(item.origin_sid).is_none_or(|c| {
                    !c.has_token() || c.grant_epoch() != item.origin_grant_epoch
                })
            {
                continue;
            }
            let (pool, cap, slot_signal) = if is_disconnect {
                (
                    &self.disconnect_reply_inflight,
                    MAX_DISCONNECT_REPLY_INFLIGHT,
                    Some(Arc::clone(&self.disconnect_slot_signal)),
                )
            } else {
                (&self.proxy_reply_inflight, MAX_PROXY_REPLY_INFLIGHT, None)
            };
            #[cfg(test)]
            let res = if self.fail_reply_spawns {
                try_spawn_proxy_reply_with(
                    Arc::clone(pool),
                    cap,
                    slot_signal,
                    self.reply_worker_hook.clone(),
                    self.reply_worker_pre_send_hook.clone(),
                    item,
                    |_| false,
                )
            } else {
                try_spawn_proxy_reply(
                    Arc::clone(pool),
                    cap,
                    slot_signal,
                    self.reply_worker_hook.clone(),
                    self.reply_worker_pre_send_hook.clone(),
                    item,
                )
            };
            #[cfg(not(test))]
            let res = try_spawn_proxy_reply(Arc::clone(pool), cap, slot_signal, item);
            if let Err(returned) = res {
                self.pending_proxy_replies.insert(idx, returned);
                if is_disconnect {
                    disconnect_full = true;
                } else {
                    ordinary_full = true;
                }
                if ordinary_full && disconnect_full {
                    break;
                }
                idx += 1;
            }
        }
    }

    fn execute_io_effects(&mut self, fx: &mut Vec<CompanionEffect>) -> Vec<CompanionEffect> {
        let mut app_effects = Vec::new();
        for effect in fx.drain(..) {
            match effect {
                CompanionEffect::StartListeners => {
                    if let Resources::Live(live) = &mut self.resources {
                        live.start_listeners();
                    }
                }
                CompanionEffect::StopListeners => {
                    self.pending_pq_refresh = None;
                    self.pq_inflight = false;
                    self.pq_coalesced = None;
                    self.pending_sub_timelines.clear();
                    self.pending_proxy_replies.retain(|r| r.is_disconnect);
                    self.pending_proxy_timeline = self
                        .pending_proxy_timeline
                        .take()
                        .filter(|t| t.is_disconnect);
                    self.last_logged_proxy_tl = None;
                    self.reset_remote_tracking();
                    if let Resources::Live(live) = &mut self.resources {
                        live.stop_listeners();
                    }
                }
                CompanionEffect::HttpReply { conn_id, reply } => {
                    if reply.status >= 400 {
                        plx_base::eventlog::log(&format!(
                            "companion: http reply status={}",
                            reply.status
                        ));
                    }
                    if let Resources::Live(live) = &mut self.resources {
                        live.send_http_reply(conn_id, &reply);
                    }
                }
                CompanionEffect::SendGdmMulticast { packet } => {
                    if let Resources::Live(live) = &mut self.resources {
                        live.send_gdm_multicast(packet);
                    }
                }
                CompanionEffect::SendGdmUnicast { peer_ip, peer_port, packet } => {
                    if let Resources::Live(live) = &mut self.resources {
                        live.send_gdm_unicast(peer_ip, peer_port, packet);
                    }
                }
                CompanionEffect::PostSubscriberTimeline {
                    client_id,
                    url,
                    xml,
                    client_identifier,
                } => {
                    if let Resources::Live(live) = &self.resources {
                        let cancel = Arc::clone(&live.sub_cancel);
                        if !try_spawn_subscriber_post(
                            Arc::clone(&self.subscriber_inflight),
                            cancel,
                            &url,
                            &xml,
                            &client_identifier,
                        ) {
                            self.enqueue_pending_sub_timeline(PendingSubTimeline {
                                client_id,
                                url,
                                xml,
                                client_identifier,
                            });
                        }
                    }
                }
                CompanionEffect::ProxyReply {
                    origin_sid,
                    origin_epoch: _,
                    origin_grant,
                    is_disconnect,
                    proxy_cmd_id,
                    client_id: _,
                    reply,
                } => {
                    if let Some(cmd_id) = proxy_cmd_id {
                        if reply.status >= 400 {
                            plx_base::eventlog::log(&format!(
                                "companion: proxy reply status={}",
                                reply.status
                            ));
                        }
                        let maybe_pending = if let Resources::Live(live) = &self.resources {
                            if is_owned_proxy_origin(origin_sid) {
                                plx_plex::plex::client_for(origin_sid)
                                    .filter(|c| c.has_token() && c.grant_epoch() == origin_grant)
                                    .map(|_client| {
                                        let cancel = if is_disconnect {
                                            Arc::clone(&live.disconnect_reply_cancel)
                                        } else {
                                            Arc::clone(&live.proxy_reply_cancel)
                                        };
                                        PendingProxyReply {
                                            is_disconnect,
                                            origin_sid,
                                            origin_grant_epoch: origin_grant,
                                            proxy_cmd_id: cmd_id,
                                            reply,
                                            cancel,
                                        }
                                    })
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(pending) = maybe_pending {
                            let has_same_kind_pending = self
                                .pending_proxy_replies
                                .iter()
                                .any(|r| r.is_disconnect == pending.is_disconnect);
                            if !has_same_kind_pending {
                                let (pool, cap, slot_signal) = if pending.is_disconnect {
                                    (
                                        &self.disconnect_reply_inflight,
                                        MAX_DISCONNECT_REPLY_INFLIGHT,
                                        Some(Arc::clone(&self.disconnect_slot_signal)),
                                    )
                                } else {
                                    (&self.proxy_reply_inflight, MAX_PROXY_REPLY_INFLIGHT, None)
                                };
                                #[cfg(test)]
                                let res = if self.fail_reply_spawns {
                                    try_spawn_proxy_reply_with(
                                        Arc::clone(pool),
                                        cap,
                                        slot_signal,
                                        self.reply_worker_hook.clone(),
                                        self.reply_worker_pre_send_hook.clone(),
                                        pending,
                                        |_| false,
                                    )
                                } else {
                                    try_spawn_proxy_reply(
                                        Arc::clone(pool),
                                        cap,
                                        slot_signal,
                                        self.reply_worker_hook.clone(),
                                        self.reply_worker_pre_send_hook.clone(),
                                        pending,
                                    )
                                };
                                #[cfg(not(test))]
                                let res = try_spawn_proxy_reply(
                                    Arc::clone(pool),
                                    cap,
                                    slot_signal,
                                    pending,
                                );
                                if let Err(returned) = res {
                                    self.enqueue_pending_proxy_reply(returned);
                                }
                            } else {
                                self.enqueue_pending_proxy_reply(pending);
                            }
                        }
                    }
                }
                CompanionEffect::PostProxyTimeline {
                    origin_sid,
                    origin_epoch,
                    origin_grant,
                    is_disconnect,
                    command_id,
                    xml,
                } => {
                    let maybe_pending = if let Resources::Live(live) = &self.resources {
                        if is_owned_proxy_origin(origin_sid)
                            && (is_disconnect || live.proxy_epoch == origin_epoch)
                        {
                            plx_plex::plex::client_for(origin_sid)
                                .filter(|c| c.has_token() && c.grant_epoch() == origin_grant)
                                .map(|_client| {
                                    let cancel = if is_disconnect {
                                        Arc::clone(&live.disconnect_reply_cancel)
                                    } else {
                                        Arc::clone(&live.proxy_reply_cancel)
                                    };
                                    PendingProxyTimeline {
                                        origin_sid,
                                        origin_epoch,
                                        origin_grant_epoch: origin_grant,
                                        is_disconnect,
                                        command_id,
                                        xml,
                                        cancel,
                                    }
                                })
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(pending) = maybe_pending {
                        let tl_state = if pending.is_disconnect {
                            "disconnected"
                        } else {
                            extract_video_state(&pending.xml)
                        };
                        let log_key = (pending.is_disconnect, pending.command_id, tl_state);
                        if self.last_logged_proxy_tl != Some(log_key) {
                            self.last_logged_proxy_tl = Some(log_key);
                            plx_base::eventlog::log(&format!(
                                "companion: proxy timeline cmd={} state={tl_state}",
                                pending.command_id
                            ));
                        }
                        if pending.is_disconnect {
                            if let Err(returned) = try_spawn_proxy_timeline_disconnect(
                                Arc::clone(&self.disconnect_reply_inflight),
                                MAX_DISCONNECT_REPLY_INFLIGHT,
                                Some(Arc::clone(&self.disconnect_slot_signal)),
                                pending,
                            ) {
                                self.enqueue_pending_proxy_timeline(returned);
                            }
                        } else {
                            self.enqueue_pending_proxy_timeline(pending);
                            self.drain_pending_proxy_timeline();
                        }
                    }
                }
                CompanionEffect::PlayMedia(_)
                | CompanionEffect::MirrorDetails(_)
                | CompanionEffect::Playback(_)
                | CompanionEffect::Navigation(_)
                | CompanionEffect::TextInput(_) => {
                    app_effects.push(effect);
                }
            }
        }
        app_effects
    }
}

struct Arrival {
    generation: u64,
    kind: ArrivalKind,
}

enum ArrivalKind {
    HttpBound { port: u16 },
    GdmDatagram { peer_ip: String, peer_port: u16, bytes: Vec<u8> },
    HttpRequest { conn_id: u64, peer_ip: Option<LanIp>, raw_head: Vec<u8>, body: Vec<u8> },
    HttpWaiterClosed { conn_id: u64 },
    ProxyEnvelope {
        source_sid: plx_plex::plex::ServerId,
        worker_epoch: u64,
        poll_grant_epoch: u32,
        xml_bytes: Vec<u8>,
    },
    PubsubEnvelope { worker_epoch: u64, xml_bytes: Vec<u8> },
}

enum GdmCmd {
    SendMulticast { packet: Vec<u8> },
    SendUnicast { peer_ip: String, peer_port: u16, packet: Vec<u8> },
    RejoinMulticast,
    Stop,
}

enum HttpCmd {
    Reply { conn_id: u64, bytes: Vec<u8> },
    Stop,
}

struct GdmWorker {
    cmd_tx: Sender<GdmCmd>,
    wake: Arc<WakePipe>,
    handle: JoinHandle<()>,
}

struct HttpWorker {
    cmd_tx: Sender<HttpCmd>,
    wake: Arc<WakePipe>,
    handle: JoinHandle<()>,
}

struct RemoteWorkerHandle {
    cancel: Arc<AtomicBool>,
    wake_gate: Arc<(Mutex<bool>, Condvar)>,
    outbox: Option<Arc<Mutex<Option<plx_net::ws::Outbox>>>>,
    exited_flag: Arc<AtomicBool>,
    healthy: Arc<AtomicBool>,
    #[cfg(test)]
    exited: Arc<(Mutex<bool>, Condvar)>,
    #[cfg(test)]
    opened: Option<Arc<(Mutex<bool>, Condvar)>>,
}

impl RemoteWorkerHandle {
    fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(ref slot) = self.outbox {
            if let Some(outbox) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                outbox.wake();
            }
        }
        let (lock, cvar) = &*self.wake_gate;
        if let Ok(mut notified) = lock.lock() {
            *notified = true;
            cvar.notify_all();
        }
    }
}

struct ExitSignal {
    flag: Arc<AtomicBool>,
    #[cfg(test)]
    cond: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for ExitSignal {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
        #[cfg(test)]
        {
            let (lock, cvar) = &*self.cond;
            if let Ok(mut exited) = lock.lock() {
                *exited = true;
                cvar.notify_all();
            }
        }
    }
}

#[derive(Default)]
struct ArrivalOrderState {
    next_seq: u64,
    live_proxy_epoch: u64,
    retained_proxy: Option<(u64, u64)>,
}

struct LiveNet {
    cfg: CompanionNetConfig,
    generation: u64,
    bound_http_port: u16,
    arrival_tx: Sender<Arrival>,
    arrival_rx: Receiver<Arrival>,
    gdm_tx: SyncSender<Arrival>,
    gdm_rx: Receiver<Arrival>,
    proxy_tx: SyncSender<(u64, Arrival)>,
    proxy_rx: Receiver<(u64, Arrival)>,
    pubsub_tx: SyncSender<(u64, Arrival)>,
    pubsub_rx: Receiver<(u64, Arrival)>,
    arrival_order: Arc<Mutex<ArrivalOrderState>>,
    peeked_proxy: Option<(u64, ArrivalKind)>,
    peeked_pubsub: Option<(u64, ArrivalKind)>,
    sub_cancel: Arc<AtomicBool>,
    proxy_reply_cancel: Arc<AtomicBool>,
    disconnect_reply_cancel: Arc<AtomicBool>,
    gdm: Option<GdmWorker>,
    http: Option<HttpWorker>,
    proxy: Option<RemoteWorkerHandle>,
    proxy_epoch: u64,
    active_proxy_sid: Option<plx_plex::plex::ServerId>,
    pubsub: Option<RemoteWorkerHandle>,
    pubsub_epoch: u64,
    active_pubsub_url: Option<String>,
    #[cfg(test)]
    retired_remote_exits: Vec<Arc<(Mutex<bool>, Condvar)>>,
    #[cfg(test)]
    fail_remote_spawns: bool,
    #[cfg(test)]
    remote_spawn_attempts: u32,
    #[cfg(test)]
    proxy_poll_pre_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
}

impl LiveNet {
    fn new(cfg: CompanionNetConfig) -> Self {
        let (arrival_tx, arrival_rx) = mpsc::channel();
        let (gdm_tx, gdm_rx) = mpsc::sync_channel(MAX_GDM_ARRIVALS);
        let (proxy_tx, proxy_rx) = mpsc::sync_channel(MAX_COMPANION_REMOTE_ARRIVALS);
        let (pubsub_tx, pubsub_rx) = mpsc::sync_channel(MAX_COMPANION_REMOTE_ARRIVALS);
        Self {
            cfg,
            generation: 0,
            bound_http_port: 0,
            arrival_tx,
            arrival_rx,
            gdm_tx,
            gdm_rx,
            proxy_tx,
            proxy_rx,
            pubsub_tx,
            pubsub_rx,
            arrival_order: Arc::new(Mutex::new(ArrivalOrderState::default())),
            peeked_proxy: None,
            peeked_pubsub: None,
            sub_cancel: Arc::new(AtomicBool::new(false)),
            proxy_reply_cancel: Arc::new(AtomicBool::new(false)),
            disconnect_reply_cancel: Arc::new(AtomicBool::new(false)),
            gdm: None,
            http: None,
            proxy: None,
            proxy_epoch: 0,
            active_proxy_sid: None,
            pubsub: None,
            pubsub_epoch: 0,
            active_pubsub_url: None,
            #[cfg(test)]
            retired_remote_exits: Vec::new(),
            #[cfg(test)]
            fail_remote_spawns: false,
            #[cfg(test)]
            remote_spawn_attempts: 0,
            #[cfg(test)]
            proxy_poll_pre_hook: Arc::new(Mutex::new(None)),
        }
    }

    fn start_listeners(&mut self) {
        if self.gdm.is_some() || self.http.is_some() {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;
        self.sub_cancel.store(true, Ordering::Release);
        self.sub_cancel = Arc::new(AtomicBool::new(false));

        if let Some(wake) = WakePipe::new() {
            let wake = Arc::new(wake);
            let wake_worker = Arc::clone(&wake);
            let (cmd_tx, cmd_rx) = mpsc::channel();
            let gdm_tx = self.gdm_tx.clone();
            let cfg = self.cfg.clone();
            if let Some(handle) = plx_base::task::spawn_small_keeping("comp-gdm", move || {
                run_gdm_worker(gen, cfg, cmd_rx, gdm_tx, wake_worker);
            }) {
                self.gdm = Some(GdmWorker { cmd_tx, wake, handle });
            }
        } else {
            plx_base::eventlog::log("companion: failed to create gdm wake pipe");
        }

        if let Some(wake) = WakePipe::new() {
            let wake = Arc::new(wake);
            let wake_worker = Arc::clone(&wake);
            let (cmd_tx, cmd_rx) = mpsc::channel();
            let arrival_tx = self.arrival_tx.clone();
            let cfg = self.cfg.clone();
            if let Some(handle) = plx_base::task::spawn_small_keeping("comp-http", move || {
                run_http_worker(gen, cfg, cmd_rx, arrival_tx, wake_worker);
            }) {
                self.http = Some(HttpWorker { cmd_tx, wake, handle });
            }
        } else {
            plx_base::eventlog::log("companion: failed to create http wake pipe");
        }
    }

    fn stop_listeners(&mut self) {
        self.sub_cancel.store(true, Ordering::Release);
        self.sub_cancel = Arc::new(AtomicBool::new(false));
        self.proxy_reply_cancel.store(true, Ordering::Release);
        self.proxy_reply_cancel = Arc::new(AtomicBool::new(false));
        self.cancel_remote_workers();
        if let Some(gdm) = self.gdm.take() {
            let _ = gdm.cmd_tx.send(GdmCmd::Stop);
            gdm.wake.wake();
            plx_base::task::join("comp-gdm", gdm.handle);
        }
        if let Some(http) = self.http.take() {
            let _ = http.cmd_tx.send(HttpCmd::Stop);
            http.wake.wake();
            plx_base::task::join("comp-http", http.handle);
        }
        self.peeked_proxy = None;
        self.peeked_pubsub = None;
        if let Ok(mut order) = self.arrival_order.lock() {
            order.live_proxy_epoch = self.proxy_epoch;
            order.retained_proxy = None;
        }
        while self.arrival_rx.try_recv().is_ok() {}
        while self.gdm_rx.try_recv().is_ok() {}
        while self.proxy_rx.try_recv().is_ok() {}
        while self.pubsub_rx.try_recv().is_ok() {}
        self.generation = self.generation.wrapping_add(1);
        self.bound_http_port = 0;
    }

    fn cancel_proxy_worker(&mut self) -> Option<(plx_plex::plex::ServerId, u64)> {
        let prev_sid = self.active_proxy_sid.take();
        let prev_epoch = self.proxy_epoch;
        self.proxy_epoch = self.proxy_epoch.wrapping_add(1);
        self.peeked_proxy = None;
        if let Ok(mut order) = self.arrival_order.lock() {
            order.live_proxy_epoch = self.proxy_epoch;
            order.retained_proxy = None;
        }
        if let Some(handle) = self.proxy.take() {
            handle.cancel();
            #[cfg(test)]
            self.push_retired_exit(handle.exited);
        }
        prev_sid.map(|sid| (sid, prev_epoch))
    }

    fn cancel_pubsub_worker(&mut self) {
        self.active_pubsub_url = None;
        self.pubsub_epoch = self.pubsub_epoch.wrapping_add(1);
        self.peeked_pubsub = None;
        if let Some(handle) = self.pubsub.take() {
            handle.cancel();
            #[cfg(test)]
            self.push_retired_exit(handle.exited);
        }
    }

    fn cancel_remote_workers(&mut self) -> Option<(plx_plex::plex::ServerId, u64)> {
        let closed = self.cancel_proxy_worker();
        self.cancel_pubsub_worker();
        closed
    }

    #[cfg(test)]
    fn push_retired_exit(&mut self, exited: Arc<(Mutex<bool>, Condvar)>) {
        self.retired_remote_exits
            .retain(|e| !e.0.lock().is_ok_and(|done| *done));
        self.retired_remote_exits.push(exited);
    }

    #[cfg(test)]
    fn join_remote_for_test(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let wait_one = |exited: &(Mutex<bool>, Condvar)| -> bool {
            let (lock, cvar) = exited;
            let Ok(guard) = lock.lock() else {
                return false;
            };
            if *guard {
                return true;
            }
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return *guard;
            };
            let (guard, _) = cvar
                .wait_timeout_while(guard, rem, |done| !*done)
                .unwrap_or_else(|e| e.into_inner());
            *guard
        };
        if let Some(ref w) = self.proxy {
            if !wait_one(&w.exited) {
                return false;
            }
        }
        if let Some(ref w) = self.pubsub {
            if !wait_one(&w.exited) {
                return false;
            }
        }
        for exited in &self.retired_remote_exits {
            if !wait_one(exited) {
                return false;
            }
        }
        true
    }

    #[cfg(test)]
    fn join_proxy_for_test(&self, timeout: Duration) -> bool {
        let Some(ref w) = self.proxy else {
            return true;
        };
        let (lock, cvar) = &*w.exited;
        let Ok(guard) = lock.lock() else {
            return false;
        };
        if *guard {
            return true;
        }
        let (guard, _) = cvar
            .wait_timeout_while(guard, timeout, |done| !*done)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }

    #[cfg(test)]
    fn wait_pubsub_opened_for_test(&self, timeout: Duration) -> bool {
        let Some(ref w) = self.pubsub else {
            return false;
        };
        let Some(ref opened) = w.opened else {
            return false;
        };
        let (lock, cvar) = &**opened;
        let Ok(guard) = lock.lock() else {
            return false;
        };
        if *guard {
            return true;
        }
        let (guard, _) = cvar
            .wait_timeout_while(guard, timeout, |done| !*done)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }

    fn sync_proxy_worker(
        &mut self,
        target_sid: Option<plx_plex::plex::ServerId>,
    ) -> Option<(plx_plex::plex::ServerId, u64)> {
        if target_sid == self.active_proxy_sid
            && self
                .proxy
                .as_ref()
                .is_some_and(|w| !w.exited_flag.load(Ordering::Acquire))
        {
            return None;
        }
        let closed = self.cancel_proxy_worker();
        let Some(sid) = target_sid else {
            return closed;
        };
        let Some(worker_grant_epoch) = plx_plex::plex::client_for(sid)
            .filter(|c| c.has_token())
            .map(|c| c.grant_epoch())
        else {
            return closed;
        };
        #[cfg(test)]
        {
            self.remote_spawn_attempts += 1;
            if self.fail_remote_spawns {
                return closed;
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let wake_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let exited_flag = Arc::new(AtomicBool::new(false));
        let healthy = Arc::new(AtomicBool::new(true));
        #[cfg(test)]
        let exited = Arc::new((Mutex::new(false), Condvar::new()));

        let cancel_w = Arc::clone(&cancel);
        let wake_w = Arc::clone(&wake_gate);
        let exited_flag_w = Arc::clone(&exited_flag);
        let healthy_w = Arc::clone(&healthy);
        #[cfg(test)]
        let exited_w = Arc::clone(&exited);
        let proxy_tx = self.proxy_tx.clone();
        let arrival_order = Arc::clone(&self.arrival_order);
        let generation = self.generation;
        let worker_epoch = self.proxy_epoch;
        #[cfg(test)]
        let proxy_poll_pre_hook = Arc::clone(&self.proxy_poll_pre_hook);

        let spawned = plx_base::task::spawn_small("comp-proxy", move || {
            let _exit = ExitSignal {
                flag: exited_flag_w,
                #[cfg(test)]
                cond: exited_w,
            };
            run_proxy_worker(
                generation,
                worker_epoch,
                worker_grant_epoch,
                sid,
                cancel_w,
                wake_w,
                healthy_w,
                proxy_tx,
                arrival_order,
                #[cfg(test)]
                proxy_poll_pre_hook,
            );
        });
        if spawned {
            self.active_proxy_sid = Some(sid);
            self.proxy = Some(RemoteWorkerHandle {
                cancel,
                wake_gate,
                outbox: None,
                exited_flag,
                healthy,
                #[cfg(test)]
                exited,
                #[cfg(test)]
                opened: None,
            });
        }
        closed
    }

    fn sync_pubsub_worker(&mut self, target_url: Option<String>) {
        if target_url == self.active_pubsub_url
            && self
                .pubsub
                .as_ref()
                .is_some_and(|w| !w.exited_flag.load(Ordering::Acquire))
        {
            return;
        }
        self.cancel_pubsub_worker();
        let Some(url) = target_url else {
            return;
        };
        #[cfg(test)]
        {
            self.remote_spawn_attempts += 1;
            if self.fail_remote_spawns {
                return;
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let wake_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let outbox_slot = Arc::new(Mutex::new(None));
        let exited_flag = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let exited = Arc::new((Mutex::new(false), Condvar::new()));
        #[cfg(test)]
        let opened = Arc::new((Mutex::new(false), Condvar::new()));

        let cancel_w = Arc::clone(&cancel);
        let wake_w = Arc::clone(&wake_gate);
        let outbox_w = Arc::clone(&outbox_slot);
        let exited_flag_w = Arc::clone(&exited_flag);
        #[cfg(test)]
        let exited_w = Arc::clone(&exited);
        #[cfg(test)]
        let opened_w = Arc::clone(&opened);
        let pubsub_tx = self.pubsub_tx.clone();
        let arrival_order = Arc::clone(&self.arrival_order);
        let generation = self.generation;
        let worker_epoch = self.pubsub_epoch;
        let url_for_store = url.clone();

        let spawned = plx_base::task::spawn_off_frame("comp-pubsub", move |off| {
            let _exit = ExitSignal {
                flag: exited_flag_w,
                #[cfg(test)]
                cond: exited_w,
            };
            run_pubsub_worker(
                off,
                generation,
                worker_epoch,
                url,
                cancel_w,
                wake_w,
                outbox_w,
                pubsub_tx,
                arrival_order,
                #[cfg(test)]
                opened_w,
            );
        });
        if spawned {
            self.active_pubsub_url = Some(url_for_store);
            self.pubsub = Some(RemoteWorkerHandle {
                cancel,
                wake_gate,
                outbox: Some(outbox_slot),
                exited_flag,
                healthy: Arc::new(AtomicBool::new(true)),
                #[cfg(test)]
                exited,
                #[cfg(test)]
                opened: Some(opened),
            });
        }
    }

    fn send_gdm_multicast(&self, packet: Vec<u8>) {
        if let Some(gdm) = &self.gdm {
            if gdm.cmd_tx.send(GdmCmd::SendMulticast { packet }).is_ok() {
                gdm.wake.wake();
            }
        }
    }

    fn send_gdm_unicast(&self, peer_ip: String, peer_port: u16, packet: Vec<u8>) {
        if let Some(gdm) = &self.gdm {
            if gdm
                .cmd_tx
                .send(GdmCmd::SendUnicast { peer_ip, peer_port, packet })
                .is_ok()
            {
                gdm.wake.wake();
            }
        }
    }

    fn rejoin_multicast(&self) {
        if let Some(gdm) = &self.gdm {
            if gdm.cmd_tx.send(GdmCmd::RejoinMulticast).is_ok() {
                gdm.wake.wake();
            }
        }
    }

    fn send_http_reply(&self, conn_id: u64, reply: &HttpResponse) {
        if let Some(http) = &self.http {
            let bytes = reply.to_bytes();
            if http.cmd_tx.send(HttpCmd::Reply { conn_id, bytes }).is_ok() {
                http.wake.wake();
            }
        }
    }

    fn drain_http_and_gdm_arrivals(&mut self) -> Vec<ArrivalKind> {
        let mut out = Vec::new();
        while let Ok(arrival) = self.arrival_rx.try_recv() {
            if arrival.generation == self.generation {
                out.push(arrival.kind);
            }
        }
        let mut gdm_drained = 0usize;
        while gdm_drained < MAX_GDM_PACKETS_PER_DRAIN {
            match self.gdm_rx.try_recv() {
                Ok(arrival) => {
                    if arrival.generation == self.generation {
                        out.push(arrival.kind);
                        gdm_drained += 1;
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        if gdm_drained == MAX_GDM_PACKETS_PER_DRAIN {
            plx_machine::present::wake_from_worker();
        }
        out
    }

    fn peek_pubsub_seq(&mut self) -> Option<u64> {
        if let Some((seq, _)) = self.peeked_pubsub {
            return Some(seq);
        }
        loop {
            match self.pubsub_rx.try_recv() {
                Ok((seq, arrival)) => {
                    if arrival.generation != self.generation {
                        continue;
                    }
                    let epoch_ok = match &arrival.kind {
                        ArrivalKind::PubsubEnvelope { worker_epoch, .. } => {
                            *worker_epoch == self.pubsub_epoch
                        }
                        _ => false,
                    };
                    if epoch_ok {
                        self.peeked_pubsub = Some((seq, arrival.kind));
                        return Some(seq);
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return None,
            }
        }
    }

    fn peek_proxy_seq(&mut self) -> Option<u64> {
        if let Some((seq, _)) = self.peeked_proxy {
            return Some(seq);
        }
        loop {
            match self.proxy_rx.try_recv() {
                Ok((seq, arrival)) => {
                    if arrival.generation != self.generation {
                        continue;
                    }
                    let epoch_ok = match &arrival.kind {
                        ArrivalKind::ProxyEnvelope { worker_epoch, .. } => {
                            *worker_epoch == self.proxy_epoch
                        }
                        _ => false,
                    };
                    if epoch_ok {
                        self.peeked_proxy = Some((seq, arrival.kind));
                        return Some(seq);
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return None,
            }
        }
    }

    /// Picks the next remote arrival while preserving local receipt `seq` order
    /// across `proxy_rx` and `pubsub_rx` (and any older `retained_proxy` waiting
    /// in the proxy worker) whenever `proxy_admissible` is `true`.
    ///
    /// Intentional backpressure policy: when `proxy_admissible` is `false`
    /// (queued pending PMS replies plus parked proxy waiters leave fewer than
    /// `MAX_PROXY_COMMANDS` slots under `MAX_PENDING_PROXY_REPLIES`), admissible
    /// Cloud PubSub commands bypass `proxy_rx` and `retained_proxy` so a stalled
    /// PMS reply worker cannot starve one-way PubSub playback/navigation.
    fn next_admissible_remote(
        &mut self,
        pubsub_admissible: bool,
        proxy_admissible: bool,
    ) -> Option<ArrivalKind> {
        let arrival_order = Arc::clone(&self.arrival_order);
        let order = arrival_order.lock().unwrap_or_else(|e| e.into_inner());
        let pubsub_seq = if pubsub_admissible {
            self.peek_pubsub_seq()
        } else {
            None
        };
        let proxy_seq = if proxy_admissible {
            self.peek_proxy_seq()
        } else {
            None
        };
        match (pubsub_seq, proxy_seq) {
            (Some(ps), Some(px)) => {
                if ps <= px {
                    self.take_peeked_pubsub()
                } else {
                    self.take_peeked_proxy()
                }
            }
            (Some(ps), None) => {
                if proxy_admissible
                    && order
                        .retained_proxy
                        .is_some_and(|(ep, ret_seq)| ep == self.proxy_epoch && ret_seq < ps)
                {
                    None
                } else {
                    self.take_peeked_pubsub()
                }
            }
            (None, Some(_)) => self.take_peeked_proxy(),
            (None, None) => None,
        }
    }

    fn take_peeked_pubsub(&mut self) -> Option<ArrivalKind> {
        self.peeked_pubsub.take().map(|(_, kind)| kind)
    }

    fn take_peeked_proxy(&mut self) -> Option<ArrivalKind> {
        self.peeked_proxy.take().map(|(_, kind)| kind)
    }

    #[cfg(test)]
    fn push_proxy_for_test(
        &self,
        source_sid: plx_plex::plex::ServerId,
        worker_epoch: u64,
        xml_bytes: Vec<u8>,
    ) {
        let poll_grant_epoch = plx_plex::plex::client_for(source_sid).map_or(0, |c| c.grant_epoch());
        reserve_seq_and_try_send(
            &self.arrival_order,
            &self.proxy_tx,
            None,
            self.generation,
            ArrivalKind::ProxyEnvelope {
                source_sid,
                worker_epoch,
                poll_grant_epoch,
                xml_bytes,
            },
        )
        .expect("enqueue test proxy arrival");
    }

    #[cfg(test)]
    fn reserve_retained_proxy_for_test(&self, worker_epoch: u64) -> u64 {
        let mut order = self.arrival_order.lock().unwrap_or_else(|e| e.into_inner());
        let seq = order.next_seq;
        order.next_seq = seq.wrapping_add(1);
        order.retained_proxy = Some((worker_epoch, seq));
        seq
    }

    #[cfg(test)]
    fn flush_retained_proxy_for_test(
        &self,
        seq: u64,
        source_sid: plx_plex::plex::ServerId,
        worker_epoch: u64,
        xml_bytes: Vec<u8>,
    ) {
        let poll_grant_epoch = plx_plex::plex::client_for(source_sid).map_or(0, |c| c.grant_epoch());
        try_send_with_reserved_seq(
            &self.arrival_order,
            &self.proxy_tx,
            seq,
            worker_epoch,
            self.generation,
            ArrivalKind::ProxyEnvelope {
                source_sid,
                worker_epoch,
                poll_grant_epoch,
                xml_bytes,
            },
        )
        .expect("flush test retained proxy arrival");
    }

    #[cfg(test)]
    fn push_pubsub_for_test(&self, worker_epoch: u64, xml_bytes: Vec<u8>) {
        reserve_seq_and_try_send(
            &self.arrival_order,
            &self.pubsub_tx,
            None,
            self.generation,
            ArrivalKind::PubsubEnvelope {
                worker_epoch,
                xml_bytes,
            },
        )
        .expect("enqueue test pubsub arrival");
    }
}

impl Drop for LiveNet {
    fn drop(&mut self) {
        self.stop_listeners();
    }
}

struct WakePipe {
    read_fd: libc::c_int,
    write_fd: libc::c_int,
}

impl WakePipe {
    fn new() -> Option<Self> {
        let mut fds = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        let pipe = Self {
            read_fd: fds[0],
            write_fd: fds[1],
        };
        if !set_fd_cloexec_nonblock(pipe.read_fd) || !set_fd_cloexec_nonblock(pipe.write_fd) {
            return None;
        }
        Some(pipe)
    }

    fn wake(&self) {
        let byte = [1u8; 1];
        let _ = unsafe { libc::write(self.write_fd, byte.as_ptr().cast::<libc::c_void>(), 1) };
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe {
                libc::read(
                    self.read_fd,
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if n <= 0 {
                if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break;
            }
        }
    }
}

impl Drop for WakePipe {
    fn drop(&mut self) {
        if self.read_fd >= 0 {
            unsafe { libc::close(self.read_fd) };
        }
        if self.write_fd >= 0 {
            unsafe { libc::close(self.write_fd) };
        }
    }
}

fn set_fd_cloexec_nonblock(fd: RawFd) -> bool {
    unsafe {
        let fd_flags = libc::fcntl(fd, libc::F_GETFD, 0);
        if fd_flags < 0 || libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) < 0 {
            return false;
        }
        let fl_flags = libc::fcntl(fd, libc::F_GETFL, 0);
        if fl_flags < 0 || libc::fcntl(fd, libc::F_SETFL, fl_flags | libc::O_NONBLOCK) < 0 {
            return false;
        }
        true
    }
}

struct RawFdGuard(Option<RawFd>);

impl RawFdGuard {
    fn into_raw(mut self) -> RawFd {
        self.0.take().unwrap_or(-1)
    }
}

impl Drop for RawFdGuard {
    fn drop(&mut self) {
        if let Some(fd) = self.0.take() {
            if fd >= 0 {
                unsafe { libc::close(fd) };
            }
        }
    }
}

fn poll_fds(fds: &mut [libc::pollfd], timeout_ms: libc::c_int) -> libc::c_int {
    loop {
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return rc;
    }
}

fn socket_error(fd: RawFd) -> libc::c_int {
    let mut err: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            (&mut err as *mut libc::c_int).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        libc::EINVAL
    } else {
        err
    }
}

fn bind_udp_reuse(ip: Ipv4Addr, port: u16) -> Option<UdpSocket> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        plx_base::eventlog::log(&format!(
            "companion: udp socket {ip}:{port} failed: {}",
            io::Error::last_os_error()
        ));
        return None;
    }
    let guard = RawFdGuard(Some(fd));
    let one: libc::c_int = 1;
    let _ = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&one as *const libc::c_int).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    #[cfg(target_os = "macos")]
    let _ = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEPORT,
            (&one as *const libc::c_int).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if !set_fd_cloexec_nonblock(fd) {
        plx_base::eventlog::log(&format!(
            "companion: udp fcntl {ip}:{port} failed: {}",
            io::Error::last_os_error()
        ));
        return None;
    }
    let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = port.to_be();
    sa.sin_addr = libc::in_addr {
        s_addr: u32::from_ne_bytes(ip.octets()),
    };
    let rc = unsafe {
        libc::bind(
            fd,
            (&sa as *const libc::sockaddr_in).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        plx_base::eventlog::log(&format!(
            "companion: gdm bind {ip}:{port} failed: {}",
            io::Error::last_os_error()
        ));
        return None;
    }
    let raw = guard.into_raw();
    Some(unsafe { UdpSocket::from_raw_fd(raw) })
}

struct IfAddrsGuard(*mut libc::ifaddrs);

impl Drop for IfAddrsGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
}

fn join_multicast_one(sock: &UdpSocket, mcast: Ipv4Addr, iface: Ipv4Addr) -> bool {
    match sock.join_multicast_v4(&mcast, &iface) {
        Ok(()) => true,
        Err(e) if e.raw_os_error() == Some(libc::EADDRINUSE) => true,
        Err(_) => false,
    }
}

fn join_multicast_all(sock: &UdpSocket, mcast: Ipv4Addr, fallback_iface: Ipv4Addr) -> bool {
    let mut joined_any = false;
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ifap) } == 0 {
        let _guard = IfAddrsGuard(ifap);
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = unsafe { &*cur };
            let flags = ifa.ifa_flags as libc::c_int;
            let up_non_loopback =
                (flags & libc::IFF_UP) != 0 && (flags & libc::IFF_LOOPBACK) == 0;
            if up_non_loopback && !ifa.ifa_addr.is_null() {
                let family = unsafe { (*ifa.ifa_addr).sa_family };
                if family == libc::AF_INET as libc::sa_family_t {
                    let sin =
                        unsafe { std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in>()) };
                    let iface_ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
                    if !iface_ip.is_loopback()
                        && !iface_ip.is_unspecified()
                        && join_multicast_one(sock, mcast, iface_ip)
                    {
                        joined_any = true;
                    }
                }
            }
            cur = ifa.ifa_next;
        }
    }
    if !joined_any
        && (join_multicast_one(sock, mcast, fallback_iface)
            || (fallback_iface != Ipv4Addr::UNSPECIFIED
                && join_multicast_one(sock, mcast, Ipv4Addr::UNSPECIFIED)))
    {
        joined_any = true;
    }
    joined_any
}

fn try_join_gdm_multicast(
    disc_sock: Option<&UdpSocket>,
    srv_sock: Option<&UdpSocket>,
    cfg: &CompanionNetConfig,
) -> bool {
    if !cfg.join_multicast {
        return true;
    }
    let mut all_ok = true;
    if let Some(sock) = disc_sock {
        let _ = sock.set_multicast_loop_v4(cfg.multicast_loop);
        if !join_multicast_all(sock, cfg.multicast_addr, cfg.multicast_iface) {
            all_ok = false;
        }
    }
    if let Some(sock) = srv_sock {
        let _ = sock.set_multicast_loop_v4(cfg.multicast_loop);
        if !join_multicast_all(sock, cfg.multicast_addr, cfg.multicast_iface) {
            all_ok = false;
        }
    }
    all_ok
}

fn drain_udp_socket(
    generation: u64,
    sock: &UdpSocket,
    gdm_tx: &SyncSender<Arrival>,
) -> bool {
    let mut woke = false;
    let mut buf = [0u8; MAX_GDM_PACKET_BYTES + 1];
    for _ in 0..MAX_GDM_PACKETS_PER_DRAIN {
        match sock.recv_from(&mut buf) {
            Ok((n, addr)) => {
                if n == 0 || n > MAX_GDM_PACKET_BYTES {
                    continue;
                }
                let peer_ip = match addr.ip() {
                    IpAddr::V4(v4) => v4.to_string(),
                    IpAddr::V6(v6) => v6
                        .to_ipv4_mapped()
                        .map_or_else(|| v6.to_string(), |v4| v4.to_string()),
                };
                match gdm_tx.try_send(Arrival {
                    generation,
                    kind: ArrivalKind::GdmDatagram {
                        peer_ip,
                        peer_port: addr.port(),
                        bytes: buf[..n].to_vec(),
                    },
                }) {
                    Ok(()) => woke = true,
                    Err(mpsc::TrySendError::Full(_)) => {}
                    Err(mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    woke
}

fn run_gdm_worker(
    generation: u64,
    cfg: CompanionNetConfig,
    cmd_rx: Receiver<GdmCmd>,
    gdm_tx: SyncSender<Arrival>,
    wake: Arc<WakePipe>,
) {
    let disc_sock = bind_udp_reuse(cfg.gdm_bind_ip, cfg.gdm_discovery_port);
    let srv_sock = bind_udp_reuse(cfg.gdm_bind_ip, cfg.gdm_server_port);
    if disc_sock.is_none() && srv_sock.is_none() {
        loop {
            let mut fds = [libc::pollfd {
                fd: wake.read_fd,
                events: libc::POLLIN,
                revents: 0,
            }];
            let _ = poll_fds(&mut fds, GDM_POLL_MS);
            if fds[0].revents & libc::POLLIN != 0 {
                wake.drain();
            }
            let mut stop = false;
            loop {
                match cmd_rx.try_recv() {
                    Ok(GdmCmd::Stop) | Err(TryRecvError::Disconnected) => stop = true,
                    Ok(_) => {}
                    Err(TryRecvError::Empty) => break,
                }
                if stop {
                    break;
                }
            }
            if stop {
                return;
            }
        }
    }

    let mut multicast_joined =
        try_join_gdm_multicast(disc_sock.as_ref(), srv_sock.as_ref(), &cfg);
    let mut retry_polls: u32 = 0;

    loop {
        let mut should_stop = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(GdmCmd::SendMulticast { packet }) => {
                    if packet.starts_with(b"HELLO ") {
                        plx_base::eventlog::log("companion: gdm hello");
                    } else if packet.starts_with(b"BYE ") {
                        plx_base::eventlog::log("companion: gdm bye");
                    }
                    if let Some(sock) = srv_sock.as_ref().or(disc_sock.as_ref()) {
                        let target = SocketAddr::V4(SocketAddrV4::new(
                            cfg.gdm_announce_ip,
                            cfg.gdm_announce_port,
                        ));
                        let _ = sock.send_to(&packet, target);
                    }
                }
                Ok(GdmCmd::SendUnicast { peer_ip, peer_port, packet }) => {
                    let target_v4 = match peer_ip.parse::<IpAddr>() {
                        Ok(IpAddr::V4(v4)) => Some(v4),
                        Ok(IpAddr::V6(v6)) => v6.to_ipv4_mapped(),
                        Err(_) => None,
                    };
                    if let (Some(v4), Some(sock)) =
                        (target_v4, disc_sock.as_ref().or(srv_sock.as_ref()))
                    {
                        let target = SocketAddr::V4(SocketAddrV4::new(v4, peer_port));
                        let _ = sock.send_to(&packet, target);
                    }
                }
                Ok(GdmCmd::RejoinMulticast) => {
                    multicast_joined =
                        try_join_gdm_multicast(disc_sock.as_ref(), srv_sock.as_ref(), &cfg);
                    retry_polls = 0;
                }
                Ok(GdmCmd::Stop) => {
                    should_stop = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    should_stop = true;
                    break;
                }
            }
        }
        if should_stop {
            break;
        }

        let mut fds = Vec::with_capacity(3);
        let wake_idx = fds.len();
        fds.push(libc::pollfd {
            fd: wake.read_fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let disc_idx = disc_sock.as_ref().map(|sock| {
            let idx = fds.len();
            fds.push(libc::pollfd {
                fd: sock.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            idx
        });
        let srv_idx = srv_sock.as_ref().map(|sock| {
            let idx = fds.len();
            fds.push(libc::pollfd {
                fd: sock.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            idx
        });

        let rc = poll_fds(&mut fds, GDM_POLL_MS);
        if rc < 0 {
            continue;
        }
        if fds[wake_idx].revents & libc::POLLIN != 0 {
            wake.drain();
        }
        let mut woke_main = false;
        if let (Some(idx), Some(sock)) = (disc_idx, disc_sock.as_ref()) {
            if fds[idx].revents & libc::POLLIN != 0
                && drain_udp_socket(generation, sock, &gdm_tx)
            {
                woke_main = true;
            }
        }
        if let (Some(idx), Some(sock)) = (srv_idx, srv_sock.as_ref()) {
            if fds[idx].revents & libc::POLLIN != 0
                && drain_udp_socket(generation, sock, &gdm_tx)
            {
                woke_main = true;
            }
        }
        if woke_main {
            plx_machine::present::wake_from_worker();
        }

        if cfg.join_multicast && !multicast_joined {
            retry_polls = retry_polls.saturating_add(1);
            if retry_polls >= GDM_MULTICAST_RETRY_POLLS {
                retry_polls = 0;
                multicast_joined =
                    try_join_gdm_multicast(disc_sock.as_ref(), srv_sock.as_ref(), &cfg);
            }
        }
    }
}

fn bind_tcp_reuse(ip: Ipv4Addr, port: u16) -> io::Result<TcpListener> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let guard = RawFdGuard(Some(fd));
    let one: libc::c_int = 1;
    let _ = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&one as *const libc::c_int).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if !set_fd_cloexec_nonblock(fd) {
        return Err(io::Error::last_os_error());
    }
    let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = port.to_be();
    sa.sin_addr = libc::in_addr {
        s_addr: u32::from_ne_bytes(ip.octets()),
    };
    let rc = unsafe {
        libc::bind(
            fd,
            (&sa as *const libc::sockaddr_in).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::listen(fd, MAX_COMPANION_HTTP_CONNS as libc::c_int) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let raw = guard.into_raw();
    Ok(unsafe { TcpListener::from_raw_fd(raw) })
}

fn bind_http_listener(cfg: &CompanionNetConfig) -> Option<(TcpListener, u16)> {
    let listener = match bind_tcp_reuse(cfg.http_bind_ip, cfg.preferred_http_port) {
        Ok(l) => l,
        Err(first_err) => {
            if cfg.allow_ephemeral_http_fallback && cfg.preferred_http_port != 0 {
                match bind_tcp_reuse(cfg.http_bind_ip, 0) {
                    Ok(l) => l,
                    Err(second_err) => {
                        plx_base::eventlog::log(&format!(
                            "companion: http bind {}:{} failed ({first_err}); fallback :0 failed ({second_err})",
                            cfg.http_bind_ip, cfg.preferred_http_port
                        ));
                        return None;
                    }
                }
            } else {
                plx_base::eventlog::log(&format!(
                    "companion: http bind {}:{} failed ({first_err})",
                    cfg.http_bind_ip, cfg.preferred_http_port
                ));
                return None;
            }
        }
    };
    let port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(err) => {
            plx_base::eventlog::log(&format!("companion: http local_addr failed: {err}"));
            return None;
        }
    };
    Some((listener, port))
}

struct HttpConn {
    id: u64,
    stream: TcpStream,
    peer_ip: Option<LanIp>,
    last_progress_ms: u64,
    state: ConnState,
}

enum ConnState {
    ReadingHead {
        buf: Vec<u8>,
    },
    ReadingBody {
        raw_head: Vec<u8>,
        body: Vec<u8>,
        content_length: usize,
    },
    WaitingReply {
        peer_eof: bool,
    },
    WritingReply {
        buf: Vec<u8>,
        written: usize,
    },
}

fn extract_single_allowed_origin(raw_head: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(raw_head).ok()?;
    let mut found: Option<String> = None;
    for raw_line in text.split('\n').skip(1) {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            break;
        }
        let (name, val) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("Origin") {
            let val = val.trim();
            if found.is_some() || !is_allowed_origin(val) {
                return None;
            }
            found = Some(val.to_owned());
        }
    }
    found
}

fn build_early_413(cors_origin: Option<String>) -> Vec<u8> {
    let mut out = String::from(
        "HTTP/1.1 413 Payload Too Large\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Length: 0\r\n\
         Connection: close\r\n",
    );
    if let Some(origin) = cors_origin {
        out.push_str(&format!("Access-Control-Allow-Origin: {origin}\r\n"));
        out.push_str("Vary: Origin\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

fn try_write_reply(
    stream: &mut TcpStream,
    buf: &[u8],
    written: &mut usize,
    last_progress_ms: &mut u64,
    now_ms: u64,
) -> Option<bool> {
    while *written < buf.len() {
        match stream.write(&buf[*written..]) {
            Ok(0) => return None,
            Ok(n) => {
                *written += n;
                *last_progress_ms = now_ms;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Some(false),
            Err(_) => return None,
        }
    }
    let _ = stream.shutdown(Shutdown::Write);
    Some(true)
}

fn apply_http_cmd(cmd: HttpCmd, conns: &mut Vec<HttpConn>, stopping: &mut bool, now_ms: u64) {
    match cmd {
        HttpCmd::Reply { conn_id, bytes } => {
            if let Some(pos) = conns.iter().position(|c| c.id == conn_id) {
                if matches!(conns[pos].state, ConnState::WaitingReply { .. }) {
                    conns[pos].last_progress_ms = now_ms;
                    let mut written = 0usize;
                    let mut last_progress = now_ms;
                    let result = try_write_reply(
                        &mut conns[pos].stream,
                        &bytes,
                        &mut written,
                        &mut last_progress,
                        now_ms,
                    );
                    conns[pos].last_progress_ms = last_progress;
                    match result {
                        Some(true) | None => {
                            conns.swap_remove(pos);
                        }
                        Some(false) => {
                            conns[pos].state = ConnState::WritingReply {
                                buf: bytes,
                                written,
                            };
                        }
                    }
                }
            }
        }
        HttpCmd::Stop => {
            *stopping = true;
        }
    }
}

fn drain_http_cmds(
    cmd_rx: &Receiver<HttpCmd>,
    conns: &mut Vec<HttpConn>,
    stopping: &mut bool,
    now_ms: u64,
) {
    loop {
        match cmd_rx.try_recv() {
            Ok(cmd) => apply_http_cmd(cmd, conns, stopping, now_ms),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                *stopping = true;
                break;
            }
        }
    }
}

fn accept_http_conns(
    listener: &TcpListener,
    conns: &mut Vec<HttpConn>,
    next_conn_id: &mut u64,
    now_ms: u64,
) {
    for _ in 0..MAX_COMPANION_HTTP_ACCEPTS_PER_PASS {
        match listener.accept() {
            Ok((mut stream, addr)) => {
                if !set_fd_cloexec_nonblock(stream.as_raw_fd()) {
                    continue;
                }
                let Some(lan_ip) = LanIp::from_ip(addr.ip()) else {
                    let _ = stream.write(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                };
                if conns.len() >= MAX_COMPANION_HTTP_CONNS {
                    let _ = stream.write(
                        b"HTTP/1.1 503 Service Unavailable\r\n\
                          Content-Type: text/plain; charset=utf-8\r\n\
                          Content-Length: 0\r\n\
                          Connection: close\r\n\r\n",
                    );
                    continue;
                }
                *next_conn_id = next_conn_id.wrapping_add(1);
                conns.push(HttpConn {
                    id: *next_conn_id,
                    stream,
                    peer_ip: Some(lan_ip),
                    last_progress_ms: now_ms,
                    state: ConnState::ReadingHead { buf: Vec::new() },
                });
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn run_http_worker(
    generation: u64,
    cfg: CompanionNetConfig,
    cmd_rx: Receiver<HttpCmd>,
    arrival_tx: Sender<Arrival>,
    wake: Arc<WakePipe>,
) {
    let clock = plx_media::player::adapter::MonotonicMs::start();
    let Some((listener, bound_port)) = bind_http_listener(&cfg) else {
        let _ = arrival_tx.send(Arrival {
            generation,
            kind: ArrivalKind::HttpBound { port: 0 },
        });
        plx_machine::present::wake_from_worker();
        let mut conns = Vec::new();
        let mut stopping = false;
        loop {
            drain_http_cmds(&cmd_rx, &mut conns, &mut stopping, clock.now_ms());
            if stopping {
                return;
            }
            let mut fds = [libc::pollfd {
                fd: wake.read_fd,
                events: libc::POLLIN,
                revents: 0,
            }];
            let _ = poll_fds(&mut fds, HTTP_POLL_MS);
            if fds[0].revents & libc::POLLIN != 0 {
                wake.drain();
            }
        }
    };

    let _ = arrival_tx.send(Arrival {
        generation,
        kind: ArrivalKind::HttpBound { port: bound_port },
    });
    plx_machine::present::wake_from_worker();

    let mut listener_opt = Some(listener);
    let mut conns: Vec<HttpConn> = Vec::new();
    let mut next_conn_id: u64 = 0;
    let mut stopping = false;
    let mut teardown_polls: u32 = 0;

    loop {
        drain_http_cmds(&cmd_rx, &mut conns, &mut stopping, clock.now_ms());
        if stopping {
            listener_opt = None;
            conns.retain(|c| matches!(c.state, ConnState::WritingReply { .. }));
            if conns.is_empty() || teardown_polls >= HTTP_TEARDOWN_FLUSH_POLLS {
                break;
            }
        } else if let Some(ref listener) = listener_opt {
            accept_http_conns(listener, &mut conns, &mut next_conn_id, clock.now_ms());
        }

        let mut fds = Vec::with_capacity(2 + conns.len());
        let wake_idx = fds.len();
        fds.push(libc::pollfd {
            fd: wake.read_fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let listener_idx = listener_opt.as_ref().map(|l| {
            let idx = fds.len();
            fds.push(libc::pollfd {
                fd: l.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            idx
        });
        let conn_poll_count = conns.len();
        for conn in &conns {
            let events = match &conn.state {
                ConnState::ReadingHead { .. } | ConnState::ReadingBody { .. } => libc::POLLIN,
                ConnState::WaitingReply { peer_eof } => {
                    if *peer_eof {
                        0
                    } else {
                        libc::POLLIN
                    }
                }
                ConnState::WritingReply { .. } => libc::POLLOUT,
            };
            fds.push(libc::pollfd {
                fd: conn.stream.as_raw_fd(),
                events,
                revents: 0,
            });
        }

        let timeout_ms = if stopping {
            HTTP_TEARDOWN_POLL_MS
        } else {
            HTTP_POLL_MS
        };
        let poll_rc = poll_fds(&mut fds, timeout_ms);
        if poll_rc < 0 {
            continue;
        }
        if stopping {
            teardown_polls = teardown_polls.saturating_add(1);
        }
        if fds[wake_idx].revents & libc::POLLIN != 0 {
            wake.drain();
        }
        let now_ms = clock.now_ms();
        let conn_fd_offset = 1 + usize::from(listener_idx.is_some());
        let woke_main = step_polled_http_conns(
            generation,
            &mut conns,
            &fds,
            conn_fd_offset,
            conn_poll_count,
            now_ms,
            &arrival_tx,
        );

        if woke_main {
            plx_machine::present::wake_from_worker();
        }
        if !stopping {
            if let Some(ref listener) = listener_opt {
                if listener_idx.is_some_and(|i| fds[i].revents & libc::POLLIN != 0) {
                    accept_http_conns(listener, &mut conns, &mut next_conn_id, clock.now_ms());
                }
            }
        }
    }
}

fn step_polled_http_conns(
    generation: u64,
    conns: &mut Vec<HttpConn>,
    fds: &[libc::pollfd],
    conn_fd_offset: usize,
    conn_poll_count: usize,
    now_ms: u64,
    arrival_tx: &Sender<Arrival>,
) -> bool {
    let mut woke_main = false;
    let mut idx = 0usize;
    let mut poll_idx = 0usize;
    while poll_idx < conn_poll_count && idx < conns.len() {
        let revents = fds[conn_fd_offset + poll_idx].revents;
        poll_idx += 1;
        let raw_fd = conns[idx].stream.as_raw_fd();
        let mut remove = false;
        let mut transition: Option<ConnState> = None;

        let conn = &mut conns[idx];
        match &mut conn.state {
            ConnState::ReadingHead { buf } => {
                if (revents & libc::POLLERR) != 0
                    || ((revents & libc::POLLHUP) != 0 && socket_error(raw_fd) != 0)
                {
                    remove = true;
                } else if (revents & (libc::POLLIN | libc::POLLHUP)) != 0 {
                    let mut chunk = [0u8; 4096];
                    let mut saw_eof = false;
                    loop {
                        match conn.stream.read(&mut chunk) {
                            Ok(0) => {
                                saw_eof = true;
                                break;
                            }
                            Ok(n) => {
                                conn.last_progress_ms = now_ms;
                                buf.extend_from_slice(&chunk[..n]);
                                if find_http_head_end(buf).is_some()
                                    || buf.len() >= MAX_HTTP_HEAD_BYTES
                                {
                                    break;
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(_) => {
                                remove = true;
                                break;
                            }
                        }
                    }
                    if !remove {
                        if let Some(head_end) = find_http_head_end(buf) {
                            let raw_head = buf[..head_end].to_vec();
                            let leftover = &buf[head_end..];
                            match parse_content_length(&raw_head) {
                                Err(super::super::companion::wire::WireError::TooLarge) => {
                                    let origin = extract_single_allowed_origin(&raw_head);
                                    let resp = build_early_413(origin);
                                    conn.last_progress_ms = now_ms;
                                    let mut written = 0usize;
                                    match try_write_reply(
                                        &mut conn.stream,
                                        &resp,
                                        &mut written,
                                        &mut conn.last_progress_ms,
                                        now_ms,
                                    ) {
                                        Some(true) | None => remove = true,
                                        Some(false) => {
                                            transition = Some(ConnState::WritingReply {
                                                buf: resp,
                                                written,
                                            });
                                        }
                                    }
                                }
                                Err(_) => {
                                    if arrival_tx
                                        .send(Arrival {
                                            generation,
                                            kind: ArrivalKind::HttpRequest {
                                                conn_id: conn.id,
                                                peer_ip: conn.peer_ip,
                                                raw_head,
                                                body: Vec::new(),
                                            },
                                        })
                                        .is_ok()
                                    {
                                        woke_main = true;
                                    }
                                    transition = Some(ConnState::WaitingReply {
                                        peer_eof: saw_eof,
                                    });
                                }
                                Ok(content_length) => {
                                    let initial_len = leftover.len().min(content_length);
                                    let mut body = Vec::with_capacity(content_length);
                                    body.extend_from_slice(&leftover[..initial_len]);
                                    if body.len() == content_length {
                                        if arrival_tx
                                            .send(Arrival {
                                                generation,
                                                kind: ArrivalKind::HttpRequest {
                                                    conn_id: conn.id,
                                                    peer_ip: conn.peer_ip,
                                                    raw_head,
                                                    body,
                                                },
                                            })
                                            .is_ok()
                                        {
                                            woke_main = true;
                                        }
                                        transition = Some(ConnState::WaitingReply {
                                            peer_eof: saw_eof,
                                        });
                                    } else if saw_eof {
                                        remove = true;
                                    } else {
                                        transition = Some(ConnState::ReadingBody {
                                            raw_head,
                                            body,
                                            content_length,
                                        });
                                    }
                                }
                            }
                        } else if buf.len() >= MAX_HTTP_HEAD_BYTES {
                            let resp = build_early_413(None);
                            conn.last_progress_ms = now_ms;
                            let mut written = 0usize;
                            match try_write_reply(
                                &mut conn.stream,
                                &resp,
                                &mut written,
                                &mut conn.last_progress_ms,
                                now_ms,
                            ) {
                                Some(true) | None => remove = true,
                                Some(false) => {
                                    transition = Some(ConnState::WritingReply {
                                        buf: resp,
                                        written,
                                    });
                                }
                            }
                        } else if saw_eof {
                            remove = true;
                        }
                    }
                }
                if !remove
                    && transition.is_none()
                    && now_ms.saturating_sub(conn.last_progress_ms) >= HTTP_IDLE_TIMEOUT_MS
                {
                    remove = true;
                }
            }
            ConnState::ReadingBody {
                raw_head,
                body,
                content_length,
            } => {
                if (revents & libc::POLLERR) != 0
                    || ((revents & libc::POLLHUP) != 0 && socket_error(raw_fd) != 0)
                {
                    remove = true;
                } else if (revents & (libc::POLLIN | libc::POLLHUP)) != 0 {
                    let mut chunk = [0u8; 4096];
                    let mut saw_eof = false;
                    while body.len() < *content_length {
                        let rem = *content_length - body.len();
                        let want = chunk.len().min(rem);
                        match conn.stream.read(&mut chunk[..want]) {
                            Ok(0) => {
                                saw_eof = true;
                                break;
                            }
                            Ok(n) => {
                                conn.last_progress_ms = now_ms;
                                body.extend_from_slice(&chunk[..n]);
                            }
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(_) => {
                                remove = true;
                                break;
                            }
                        }
                    }
                    if !remove {
                        if body.len() == *content_length {
                            let head_owned = std::mem::take(raw_head);
                            let body_owned = std::mem::take(body);
                            if arrival_tx
                                .send(Arrival {
                                    generation,
                                    kind: ArrivalKind::HttpRequest {
                                        conn_id: conn.id,
                                        peer_ip: conn.peer_ip,
                                        raw_head: head_owned,
                                        body: body_owned,
                                    },
                                })
                                .is_ok()
                            {
                                woke_main = true;
                            }
                            transition = Some(ConnState::WaitingReply {
                                peer_eof: saw_eof,
                            });
                        } else if saw_eof {
                            remove = true;
                        }
                    }
                }
                if !remove
                    && transition.is_none()
                    && now_ms.saturating_sub(conn.last_progress_ms) >= HTTP_IDLE_TIMEOUT_MS
                {
                    remove = true;
                }
            }
            ConnState::WaitingReply { peer_eof } => {
                let so_err = socket_error(raw_fd);
                if so_err != 0
                    || (revents & libc::POLLERR) != 0
                    || ((revents & libc::POLLHUP) != 0 && so_err != 0)
                {
                    remove = true;
                } else if !*peer_eof && (revents & (libc::POLLIN | libc::POLLHUP)) != 0 {
                    let mut probe = [0u8; 1];
                    match conn.stream.read(&mut probe) {
                        Ok(0) => {
                            *peer_eof = true;
                        }
                        Ok(_) => {
                            remove = true;
                        }
                        Err(e)
                            if e.kind() == io::ErrorKind::WouldBlock
                                || e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => {
                            remove = true;
                        }
                    }
                }
                if remove
                    && arrival_tx
                        .send(Arrival {
                            generation,
                            kind: ArrivalKind::HttpWaiterClosed { conn_id: conn.id },
                        })
                        .is_ok()
                {
                    woke_main = true;
                }
            }
            ConnState::WritingReply { buf, written } => {
                if (revents & libc::POLLERR) != 0
                    || ((revents & libc::POLLHUP) != 0 && socket_error(raw_fd) != 0)
                {
                    remove = true;
                } else if (revents & libc::POLLOUT) != 0 {
                    match try_write_reply(
                        &mut conn.stream,
                        buf,
                        written,
                        &mut conn.last_progress_ms,
                        now_ms,
                    ) {
                        Some(true) | None => remove = true,
                        Some(false) => {}
                    }
                }
                if !remove && now_ms.saturating_sub(conn.last_progress_ms) >= HTTP_IDLE_TIMEOUT_MS {
                    remove = true;
                }
            }
        }

        if remove {
            conns.remove(idx);
            continue;
        }
        if let Some(next_state) = transition {
            conns[idx].state = next_state;
        }
        idx += 1;
    }
    woke_main
}

struct InflightGuard {
    counter: Arc<AtomicUsize>,
    signal: Option<Arc<(Mutex<()>, Condvar)>>,
}

impl InflightGuard {
    fn try_acquire(
        counter: &Arc<AtomicUsize>,
        limit: usize,
        signal: Option<Arc<(Mutex<()>, Condvar)>>,
    ) -> Option<Self> {
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            if cur >= limit {
                return None;
            }
            match counter.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self { counter: Arc::clone(counter), signal }),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Release);
        if let Some(ref sig) = self.signal {
            let (lock, cvar) = &**sig;
            let _guard = lock.lock();
            cvar.notify_all();
        }
    }
}

fn parse_subscriber_target(url: &str) -> Option<(SocketAddr, String)> {
    let authority = url.strip_prefix("http://")?.strip_suffix("/:/timeline")?;
    let (host_str, port_str) = if authority.starts_with('[') {
        let end = authority.find("]:")?;
        (&authority[..=end], &authority[end + 2..])
    } else {
        authority.rsplit_once(':')?
    };
    let port: u16 = port_str.parse().ok()?;
    if port < 1024 {
        return None;
    }
    let lan_ip = LanIp::parse(host_str)?;
    if lan_ip.is_ipv6_link_local() {
        return None;
    }
    let addr = match lan_ip {
        LanIp::V4(octets) => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(octets), port)),
        LanIp::V6(octets) => SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(octets), port, 0, 0)),
    };
    Some((addr, lan_ip.format_authority(port)))
}

fn sanitize_header_value(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\r' && c != '\n' && !c.is_ascii_control())
        .collect()
}

fn try_spawn_subscriber_post(
    inflight: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    url: &str,
    xml: &str,
    client_identifier: &str,
) -> bool {
    let Some((addr, authority)) = parse_subscriber_target(url) else {
        return true;
    };
    if cancel.load(Ordering::Acquire) {
        return true;
    }
    let Some(guard) = InflightGuard::try_acquire(&inflight, MAX_SUBSCRIBER_INFLIGHT, None) else {
        return false;
    };
    let safe_cid = sanitize_header_value(client_identifier);
    let xml = xml.to_owned();
    let spawned = plx_base::task::spawn_off_frame("comp-sub", move |_off| {
        {
            let _guard = guard;
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let Ok(mut stream) =
                TcpStream::connect_timeout(&addr, Duration::from_millis(SUBSCRIBER_CONNECT_TIMEOUT_MS))
            else {
                return;
            };
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let timeout = Some(Duration::from_millis(SUBSCRIBER_IO_TIMEOUT_MS));
            let _ = stream.set_read_timeout(timeout);
            let _ = stream.set_write_timeout(timeout);
            let ua = plx_net::net::user_agent_header_line();
            let head = format!(
                "POST /:/timeline HTTP/1.1\r\n\
                 Host: {authority}\r\n\
                 {ua}\
                 Content-Type: application/xml; charset=utf-8\r\n\
                 Content-Length: {}\r\n\
                 X-Plex-Client-Identifier: {safe_cid}\r\n\
                 Connection: close\r\n\
                 \r\n",
                xml.len()
            );
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            if stream.write_all(xml.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
            let mut drain = [0u8; 64];
            let mut total_read = 0usize;
            while total_read < SUBSCRIBER_DRAIN_BYTES {
                match stream.read(&mut drain) {
                    Ok(0) => break,
                    Ok(n) => total_read = total_read.saturating_add(n),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        plx_machine::present::wake_from_worker();
    });
    spawned
}

fn urandom_u32() -> Option<u32> {
    let mut f = std::fs::File::open("/dev/urandom").ok()?;
    let mut buf = [0u8; 4];
    f.read_exact(&mut buf).ok()?;
    Some(u32::from_le_bytes(buf))
}

fn jittered_backoff_duration(backoff_ms: u64, ceil_ms: u64) -> Duration {
    let base = backoff_ms.min(ceil_ms);
    let quarter = (base / 4).max(1);
    let jitter_span = quarter.saturating_mul(2).saturating_add(1);
    let offset = urandom_u32().map_or(quarter, |r| u64::from(r) % jitter_span);
    let jittered = base
        .saturating_sub(quarter)
        .saturating_add(offset)
        .clamp(200, ceil_ms);
    Duration::from_millis(jittered)
}

fn wait_cancellable_duration(
    cancel: &AtomicBool,
    wake_gate: &(Mutex<bool>, Condvar),
    dur: Duration,
) {
    let (lock, cvar) = wake_gate;
    let Ok(mut notified) = lock.lock() else {
        return;
    };
    if cancel.load(Ordering::Acquire) || *notified {
        *notified = false;
        return;
    }
    let (mut guard, _) = cvar
        .wait_timeout_while(notified, dur, |flag| {
            !*flag && !cancel.load(Ordering::Acquire)
        })
        .unwrap_or_else(|e| e.into_inner());
    *guard = false;
}

fn wait_cancellable_backoff(
    cancel: &AtomicBool,
    wake_gate: &(Mutex<bool>, Condvar),
    backoff_ms: &mut u64,
    ceil_ms: u64,
) {
    let dur = jittered_backoff_duration(*backoff_ms, ceil_ms);
    *backoff_ms = (*backoff_ms).saturating_mul(2).min(ceil_ms);
    wait_cancellable_duration(cancel, wake_gate, dur);
}

struct RetainedProxyGuard {
    worker_epoch: u64,
    arrival_order: Arc<Mutex<ArrivalOrderState>>,
}

impl Drop for RetainedProxyGuard {
    fn drop(&mut self) {
        if let Ok(mut order) = self.arrival_order.lock() {
            if order
                .retained_proxy
                .is_some_and(|(ep, _)| ep == self.worker_epoch)
            {
                order.retained_proxy = None;
            }
        }
    }
}

fn reserve_seq_and_try_send(
    arrival_order: &Mutex<ArrivalOrderState>,
    tx: &SyncSender<(u64, Arrival)>,
    retained_proxy_epoch: Option<u64>,
    generation: u64,
    kind: ArrivalKind,
) -> Result<(), mpsc::TrySendError<(u64, Arrival)>> {
    let mut order = arrival_order.lock().unwrap_or_else(|e| e.into_inner());
    let seq = order.next_seq;
    order.next_seq = seq.wrapping_add(1);
    let res = tx.try_send((seq, Arrival { generation, kind }));
    if matches!(res, Err(mpsc::TrySendError::Full(_))) {
        if let Some(ep) = retained_proxy_epoch {
            if ep == order.live_proxy_epoch {
                order.retained_proxy = Some((ep, seq));
            }
        }
    }
    res
}

fn try_send_with_reserved_seq(
    arrival_order: &Mutex<ArrivalOrderState>,
    tx: &SyncSender<(u64, Arrival)>,
    seq: u64,
    worker_epoch: u64,
    generation: u64,
    kind: ArrivalKind,
) -> Result<(), mpsc::TrySendError<(u64, Arrival)>> {
    let mut order = arrival_order.lock().unwrap_or_else(|e| e.into_inner());
    let res = tx.try_send((seq, Arrival { generation, kind }));
    if res.is_ok() && order.retained_proxy == Some((worker_epoch, seq)) {
        order.retained_proxy = None;
    }
    res
}

#[allow(clippy::too_many_arguments)]
fn run_proxy_worker(
    generation: u64,
    worker_epoch: u64,
    worker_grant_epoch: u32,
    sid: plx_plex::plex::ServerId,
    cancel: Arc<AtomicBool>,
    wake_gate: Arc<(Mutex<bool>, Condvar)>,
    healthy: Arc<AtomicBool>,
    proxy_tx: SyncSender<(u64, Arrival)>,
    arrival_order: Arc<Mutex<ArrivalOrderState>>,
    #[cfg(test)] proxy_poll_pre_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
) {
    plx_base::eventlog::log("companion: proxy poll start");
    let _retained_guard = RetainedProxyGuard {
        worker_epoch,
        arrival_order: Arc::clone(&arrival_order),
    };
    let mut poll_cmd_id: u64 = 0;
    let mut backoff_ms: u64 = PROXY_BACKOFF_BASE_MS;
    let mut overflow_logged = false;
    let mut pending_envelope: Option<(u64, Vec<u8>)> = None;

    while !cancel.load(Ordering::Acquire) {
        if let Some((seq, xml_bytes)) = pending_envelope.take() {
            match try_send_with_reserved_seq(
                &arrival_order,
                &proxy_tx,
                seq,
                worker_epoch,
                generation,
                ArrivalKind::ProxyEnvelope {
                    source_sid: sid,
                    worker_epoch,
                    poll_grant_epoch: worker_grant_epoch,
                    xml_bytes,
                },
            ) {
                Ok(()) => {
                    overflow_logged = false;
                    plx_machine::present::wake_from_worker();
                }
                Err(mpsc::TrySendError::Full((
                    seq,
                    Arrival {
                        kind: ArrivalKind::ProxyEnvelope { xml_bytes, .. },
                        ..
                    },
                ))) => {
                    pending_envelope = Some((seq, xml_bytes));
                    if !overflow_logged {
                        overflow_logged = true;
                        plx_base::eventlog::log(
                            "companion: proxy arrival queue full; retaining proxy envelope",
                        );
                    }
                    wait_cancellable_duration(&cancel, &wake_gate, Duration::from_millis(50));
                    continue;
                }
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => break,
            }
        }
        let Some(client) = plx_plex::plex::client_for(sid) else {
            break;
        };
        #[cfg(test)]
        {
            let hook = proxy_poll_pre_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        match plx_plex::plex::companion_proxy::poll_once(
            &client,
            poll_cmd_id,
            Some(worker_grant_epoch),
            &cancel,
        ) {
            plx_plex::plex::companion_proxy::ProxyPollOutcome::Ok { xml_bytes } => {
                if !healthy.swap(true, Ordering::AcqRel) {
                    plx_machine::present::wake_from_worker();
                }
                backoff_ms = PROXY_BACKOFF_BASE_MS;
                poll_cmd_id = poll_cmd_id.saturating_add(1);
                if !xml_bytes.is_empty() {
                    match reserve_seq_and_try_send(
                        &arrival_order,
                        &proxy_tx,
                        Some(worker_epoch),
                        generation,
                        ArrivalKind::ProxyEnvelope {
                            source_sid: sid,
                            worker_epoch,
                            poll_grant_epoch: worker_grant_epoch,
                            xml_bytes,
                        },
                    ) {
                        Ok(()) => {
                            overflow_logged = false;
                            plx_machine::present::wake_from_worker();
                        }
                        Err(mpsc::TrySendError::Full((
                            seq,
                            Arrival {
                                kind: ArrivalKind::ProxyEnvelope { xml_bytes, .. },
                                ..
                            },
                        ))) => {
                            pending_envelope = Some((seq, xml_bytes));
                            if !overflow_logged {
                                overflow_logged = true;
                                plx_base::eventlog::log(
                                    "companion: proxy arrival queue full; retaining proxy envelope",
                                );
                            }
                            wait_cancellable_duration(
                                &cancel,
                                &wake_gate,
                                Duration::from_millis(50),
                            );
                        }
                        Err(mpsc::TrySendError::Full(_)) => {}
                        Err(mpsc::TrySendError::Disconnected(_)) => break,
                    }
                }
            }
            plx_plex::plex::companion_proxy::ProxyPollOutcome::Cancelled => break,
            plx_plex::plex::companion_proxy::ProxyPollOutcome::StaleGrant => {
                // Re-pointing an owned server publishes a new `Client` with the
                // same `grant_epoch` and defangs/blanks the previous `Client` snapshot
                // (bumping only that old snapshot's `grant_epoch`). Compare against
                // this worker's recorded `worker_grant_epoch` and retry immediately
                // with the refreshed client instead of exiting and bumping `proxy_epoch`
                // (which would drop queued envelopes).
                if !cancel.load(Ordering::Acquire)
                    && is_owned_proxy_origin(sid)
                    && plx_plex::plex::client_for(sid)
                        .is_some_and(|c| c.has_token() && c.grant_epoch() == worker_grant_epoch)
                {
                    plx_base::eventlog::log(
                        "companion: proxy poll server re-pointed; retrying with refreshed client",
                    );
                    continue;
                }
                if healthy.swap(false, Ordering::AcqRel) {
                    plx_machine::present::wake_from_worker();
                }
                plx_base::eventlog::log("companion: proxy poll stale grant");
                break;
            }
            plx_plex::plex::companion_proxy::ProxyPollOutcome::Status(status) => {
                plx_base::eventlog::log(&format!("companion: proxy poll status={status}"));
                if healthy.swap(false, Ordering::AcqRel) {
                    plx_machine::present::wake_from_worker();
                }
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                wait_cancellable_backoff(
                    &cancel,
                    &wake_gate,
                    &mut backoff_ms,
                    PROXY_BACKOFF_CEIL_MS,
                );
            }
            plx_plex::plex::companion_proxy::ProxyPollOutcome::Transport => {
                plx_base::eventlog::log("companion: proxy poll transport error");
                if healthy.swap(false, Ordering::AcqRel) {
                    plx_machine::present::wake_from_worker();
                }
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                wait_cancellable_backoff(
                    &cancel,
                    &wake_gate,
                    &mut backoff_ms,
                    PROXY_BACKOFF_CEIL_MS,
                );
            }
        }
    }
}

struct InflightFlagGuard {
    flag: Arc<AtomicBool>,
    slot_signal: Option<Arc<(Mutex<()>, Condvar)>>,
}

impl InflightFlagGuard {
    fn try_acquire(
        flag: &Arc<AtomicBool>,
        slot_signal: Option<Arc<(Mutex<()>, Condvar)>>,
    ) -> Option<Self> {
        if flag
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            Some(Self {
                flag: Arc::clone(flag),
                slot_signal,
            })
        } else {
            None
        }
    }
}

impl Drop for InflightFlagGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
        if let Some(ref sig) = self.slot_signal {
            let (lock, cvar) = &**sig;
            let _g = lock.lock();
            cvar.notify_all();
        }
        plx_machine::present::wake_from_worker();
    }
}

fn extract_video_state(xml: &str) -> &'static str {
    let needle = "type=\"video\" state=\"";
    let Some(start) = xml.find(needle) else {
        return "other";
    };
    let rest = &xml[start + needle.len()..];
    if rest.starts_with("playing\"") {
        "playing"
    } else if rest.starts_with("paused\"") {
        "paused"
    } else if rest.starts_with("buffering\"") {
        "buffering"
    } else if rest.starts_with("stopped\"") {
        "stopped"
    } else {
        "other"
    }
}

fn log_proxy_send_failure(
    kind: &str,
    cmd: &str,
    outcome: plx_plex::plex::companion_proxy::ProxySendOutcome,
) {
    use plx_plex::plex::companion_proxy::ProxySendOutcome;
    match outcome {
        ProxySendOutcome::Status(status) => {
            plx_base::eventlog::log(&format!(
                "companion: {kind} failed status={status} cmd={cmd}"
            ));
        }
        ProxySendOutcome::Transport => {
            plx_base::eventlog::log(&format!(
                "companion: {kind} failed transport cmd={cmd}"
            ));
        }
        ProxySendOutcome::Sent
        | ProxySendOutcome::StaleGrant
        | ProxySendOutcome::Cancelled => {}
    }
}

fn send_with_repoint_retry(
    origin_sid: plx_plex::plex::ServerId,
    origin_grant_epoch: u32,
    cancel: &AtomicBool,
    label: &str,
    mut send: impl FnMut(&plx_plex::plex::Client) -> plx_plex::plex::companion_proxy::ProxySendOutcome,
) -> plx_plex::plex::companion_proxy::ProxySendOutcome {
    use plx_plex::plex::companion_proxy::ProxySendOutcome;
    if cancel.load(Ordering::Acquire) {
        return ProxySendOutcome::Cancelled;
    }
    if !is_owned_proxy_origin(origin_sid) {
        return ProxySendOutcome::StaleGrant;
    }
    let Some(mut client) = plx_plex::plex::client_for(origin_sid)
        .filter(|c| c.has_token() && c.grant_epoch() == origin_grant_epoch)
    else {
        return ProxySendOutcome::StaleGrant;
    };
    const REPOINT_RETRY_LIMIT: usize = 4;
    let mut retries = 0usize;
    loop {
        if cancel.load(Ordering::Acquire) {
            return ProxySendOutcome::Cancelled;
        }
        if !is_owned_proxy_origin(origin_sid) {
            return ProxySendOutcome::StaleGrant;
        }
        if client.has_token() && client.grant_epoch() == origin_grant_epoch {
            match send(client) {
                ProxySendOutcome::StaleGrant => {}
                other @ (ProxySendOutcome::Sent
                | ProxySendOutcome::Cancelled
                | ProxySendOutcome::Status(_)
                | ProxySendOutcome::Transport) => return other,
            }
        }
        if retries >= REPOINT_RETRY_LIMIT {
            return ProxySendOutcome::StaleGrant;
        }
        let Some(fresh) = plx_plex::plex::client_for(origin_sid).filter(|c| {
            c.instance_gen() != client.instance_gen()
                && c.has_token()
                && c.grant_epoch() == origin_grant_epoch
        }) else {
            return ProxySendOutcome::StaleGrant;
        };
        plx_base::eventlog::log(&format!(
            "companion: {label} server re-pointed; retrying with refreshed client"
        ));
        client = fresh;
        retries += 1;
    }
}

fn spawn_proxy_timeline_send(
    pending: PendingProxyTimeline,
    slot_guard: Option<InflightFlagGuard>,
    disconnect_guard: Option<InflightGuard>,
) {
    let _flag_guard = slot_guard;
    let _disc_guard = disconnect_guard;
    let outcome = send_with_repoint_retry(
        pending.origin_sid,
        pending.origin_grant_epoch,
        &pending.cancel,
        "proxy timeline",
        |client| {
            plx_plex::plex::companion_proxy::send_proxy_timeline(
                client,
                pending.command_id,
                &pending.xml,
                Some(pending.origin_grant_epoch),
                &pending.cancel,
            )
        },
    );
    log_proxy_send_failure("proxy timeline", &pending.command_id.to_string(), outcome);
}

fn try_spawn_proxy_timeline(
    inflight: Arc<AtomicBool>,
    pending: PendingProxyTimeline,
) -> Result<(), PendingProxyTimeline> {
    let Some(guard) = InflightFlagGuard::try_acquire(&inflight, None) else {
        return Err(pending);
    };
    let slot = Arc::new(Mutex::new(Some(pending)));
    let slot_for_worker = Arc::clone(&slot);
    let spawned = plx_base::task::spawn_off_frame("comp-proxy-tl", move |_off| {
        let pending = slot_for_worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(pending) = pending {
            spawn_proxy_timeline_send(pending, Some(guard), None);
        }
    });
    if spawned {
        Ok(())
    } else {
        match slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(returned) => Err(returned),
            None => Ok(()),
        }
    }
}

fn try_spawn_proxy_timeline_disconnect(
    inflight: Arc<AtomicUsize>,
    cap: usize,
    slot_signal: Option<Arc<(Mutex<()>, Condvar)>>,
    pending: PendingProxyTimeline,
) -> Result<(), PendingProxyTimeline> {
    let Some(guard) = InflightGuard::try_acquire(&inflight, cap, slot_signal) else {
        return Err(pending);
    };
    let slot = Arc::new(Mutex::new(Some(pending)));
    let slot_for_worker = Arc::clone(&slot);
    let spawned = plx_base::task::spawn_off_frame("comp-proxy-tl", move |_off| {
        let pending = slot_for_worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(pending) = pending {
            spawn_proxy_timeline_send(pending, None, Some(guard));
        }
        plx_machine::present::wake_from_worker();
    });
    if spawned {
        Ok(())
    } else {
        match slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(returned) => Err(returned),
            None => Ok(()),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn try_spawn_device_reg(
    inflight: Arc<AtomicBool>,
    outcome: Arc<AtomicU32>,
    slot_signal: Arc<(Mutex<()>, Condvar)>,
    reg_gen: u32,
    client_id: String,
    token: String,
    provides: String,
    proxied_by: Option<String>,
) -> bool {
    let Some(guard) = InflightFlagGuard::try_acquire(&inflight, Some(slot_signal)) else {
        return false;
    };
    let is_unregister = proxied_by.is_none();
    let spawned = plx_base::task::spawn_off_frame("comp-dev-reg", move |_off| {
        let _guard = guard;
        let acct = plx_plex::plex::account::AccountClient::new(&client_id, Some(&token));
        let ok = acct.update_companion_device(&provides, proxied_by.as_deref());
        if ok {
            let next = if is_unregister {
                plx_base::eventlog::log("companion: plex.tv device unregistered");
                REG_OK_CLEARED
            } else {
                plx_base::eventlog::log("companion: plex.tv device registered");
                REG_OK_ACTIVE
            };
            outcome.store(pack_reg_outcome(reg_gen, next), Ordering::Release);
        } else {
            outcome.store(pack_reg_outcome(reg_gen, REG_FAILED), Ordering::Release);
            plx_base::eventlog::log("companion: plex.tv device registration failed");
            plx_machine::present::wake_from_worker();
        }
    });
    spawned
}

fn try_spawn_proxy_reply(
    inflight: Arc<AtomicUsize>,
    cap: usize,
    slot_signal: Option<Arc<(Mutex<()>, Condvar)>>,
    #[cfg(test)] worker_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)] pre_send_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pending: PendingProxyReply,
) -> Result<(), PendingProxyReply> {
    try_spawn_proxy_reply_with(
        inflight,
        cap,
        slot_signal,
        #[cfg(test)]
        worker_hook,
        #[cfg(test)]
        pre_send_hook,
        pending,
        |f| plx_base::task::spawn_off_frame("comp-proxy-resp", move |_off| f()),
    )
}

fn try_spawn_proxy_reply_with(
    inflight: Arc<AtomicUsize>,
    cap: usize,
    slot_signal: Option<Arc<(Mutex<()>, Condvar)>>,
    #[cfg(test)] worker_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)] pre_send_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pending: PendingProxyReply,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> bool,
) -> Result<(), PendingProxyReply> {
    let Some(guard) = InflightGuard::try_acquire(&inflight, cap, slot_signal) else {
        return Err(pending);
    };
    let slot = Arc::new(Mutex::new(Some(pending)));
    let slot_for_worker = Arc::clone(&slot);
    let spawned = spawn(Box::new(move || {
        let pending = slot_for_worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(pending) = pending {
            let _guard = guard;
            #[cfg(test)]
            if let Some(ref hook) = worker_hook {
                hook();
            }
            #[cfg(test)]
            let mut first = true;
            let outcome = send_with_repoint_retry(
                pending.origin_sid,
                pending.origin_grant_epoch,
                &pending.cancel,
                "proxy reply",
                |client| {
                    #[cfg(test)]
                    if first {
                        first = false;
                        if let Some(ref hook) = pre_send_hook {
                            hook();
                        }
                    }
                    plx_plex::plex::companion_proxy::send_proxy_response(
                        client,
                        &pending.proxy_cmd_id,
                        pending.reply.status,
                        pending.reply.content_type,
                        &pending.reply.body,
                        Some(pending.origin_grant_epoch),
                        &pending.cancel,
                    )
                },
            );
            log_proxy_send_failure("proxy reply", &pending.proxy_cmd_id, outcome);
        }
        plx_machine::present::wake_from_worker();
    }));
    if spawned {
        Ok(())
    } else {
        match slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(returned) => Err(returned),
            None => Ok(()),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_pubsub_worker(
    off: &plx_base::task::OffFrame,
    generation: u64,
    worker_epoch: u64,
    url: String,
    cancel: Arc<AtomicBool>,
    wake_gate: Arc<(Mutex<bool>, Condvar)>,
    outbox_slot: Arc<Mutex<Option<plx_net::ws::Outbox>>>,
    pubsub_tx: SyncSender<(u64, Arrival)>,
    arrival_order: Arc<Mutex<ArrivalOrderState>>,
    #[cfg(test)] opened_signal: Arc<(Mutex<bool>, Condvar)>,
) {
    let mut backoff_ms: u64 = PUBSUB_BACKOFF_BASE_MS;
    let mut overflow_logged = false;

    while !cancel.load(Ordering::Acquire) {
        let Some((outbox, inbox)) = plx_net::ws::channel() else {
            plx_base::eventlog::log("companion: pubsub channel allocation failed");
            if cancel.load(Ordering::Acquire) {
                break;
            }
            wait_cancellable_backoff(
                &cancel,
                &wake_gate,
                &mut backoff_ms,
                PUBSUB_BACKOFF_CEIL_MS,
            );
            continue;
        };
        {
            let mut slot = outbox_slot.lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(outbox.clone());
        }
        if cancel.load(Ordering::Acquire) {
            outbox.wake();
            let mut slot = outbox_slot.lock().unwrap_or_else(|e| e.into_inner());
            *slot = None;
            break;
        }

        let mut opened = false;
        let end = plx_net::ws::run_with_keepalive(
            off,
            plx_net::ws::Dial {
                url: &url,
                trust: plx_net::net::Tls::Ca,
                limit: MAX_PUBSUB_FRAME_BYTES,
                idle: PUBSUB_IDLE_TIMEOUT,
            },
            Some(plx_net::ws::Keepalive {
                interval: PUBSUB_KEEPALIVE_INTERVAL,
                text: "hello",
                ping: true,
            }),
            &cancel,
            inbox,
            &mut |event| match event {
                plx_net::ws::Event::Opened => {
                    opened = true;
                    #[cfg(test)]
                    {
                        let (lock, cvar) = &*opened_signal;
                        if let Ok(mut guard) = lock.lock() {
                            *guard = true;
                            cvar.notify_all();
                        }
                    }
                    plx_base::eventlog::log("companion: pubsub connected");
                }
                plx_net::ws::Event::Text(text) => {
                    if let Some(xml_bytes) = extract_pubsub_envelope(&text) {
                        match reserve_seq_and_try_send(
                            &arrival_order,
                            &pubsub_tx,
                            None,
                            generation,
                            ArrivalKind::PubsubEnvelope {
                                worker_epoch,
                                xml_bytes,
                            },
                        ) {
                            Ok(()) => {
                                overflow_logged = false;
                                plx_machine::present::wake_from_worker();
                            }
                            Err(mpsc::TrySendError::Full(_)) => {
                                if !overflow_logged {
                                    overflow_logged = true;
                                    plx_base::eventlog::log(
                                        "companion: pubsub arrival queue full; dropping pubsub envelope",
                                    );
                                }
                            }
                            Err(mpsc::TrySendError::Disconnected(_)) => {}
                        }
                    }
                }
                plx_net::ws::Event::Binary(_)
                | plx_net::ws::Event::Closed { .. }
                | plx_net::ws::Event::Failed(_) => {}
            },
        );
        {
            let mut slot = outbox_slot.lock().unwrap_or_else(|e| e.into_inner());
            *slot = None;
        }
        if opened {
            backoff_ms = PUBSUB_BACKOFF_BASE_MS;
        }
        match end {
            plx_net::ws::End::Cancelled => break,
            plx_net::ws::End::Refused(plx_net::ws::Refusal::Url)
            | plx_net::ws::End::Refused(plx_net::ws::Refusal::Entropy) => {
                plx_base::eventlog::log("companion: pubsub terminal refusal");
                break;
            }
            other => {
                plx_base::eventlog::log(&format!("companion: pubsub disconnected: {other:?}"));
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                wait_cancellable_backoff(
                    &cancel,
                    &wake_gate,
                    &mut backoff_ms,
                    PUBSUB_BACKOFF_CEIL_MS,
                );
            }
        }
    }
}

#[cfg(test)]
mod poll_index_tests {
    use super::*;

    #[test]
    fn removing_errored_conn_preserves_revents_alignment_for_trailing_conns() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");

        let client0 = TcpStream::connect(addr).expect("connect 0");
        let (srv0, _) = listener.accept().expect("accept 0");
        srv0.set_nonblocking(true).expect("nonblocking 0");
        drop(client0);

        let mut client1 = TcpStream::connect(addr).expect("connect 1");
        let (srv1, _) = listener.accept().expect("accept 1");
        srv1.set_nonblocking(true).expect("nonblocking 1");
        client1
            .write_all(b"GET /resources HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .expect("write 1");
        let mut ready = [libc::pollfd {
            fd: srv1.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        let rc = poll_fds(&mut ready, 500);
        assert!(
            rc == 1 && (ready[0].revents & libc::POLLIN) != 0,
            "srv1 must become readable within 500ms (rc={rc}, revents={})",
            ready[0].revents
        );

        let mut conns = vec![
            HttpConn {
                id: 1,
                stream: srv0,
                peer_ip: None,
                last_progress_ms: 0,
                state: ConnState::ReadingHead { buf: Vec::new() },
            },
            HttpConn {
                id: 2,
                stream: srv1,
                peer_ip: None,
                last_progress_ms: 0,
                state: ConnState::ReadingHead { buf: Vec::new() },
            },
        ];
        let fds = vec![
            libc::pollfd { fd: -1, events: 0, revents: 0 }, // wake
            libc::pollfd { fd: -1, events: 0, revents: 0 }, // listener
            libc::pollfd { fd: conns[0].stream.as_raw_fd(), events: libc::POLLIN, revents: libc::POLLERR },
            libc::pollfd { fd: conns[1].stream.as_raw_fd(), events: libc::POLLIN, revents: libc::POLLIN },
        ];
        let (tx, rx) = mpsc::channel();
        let woke = step_polled_http_conns(1, &mut conns, &fds, 2, 2, 10, &tx);
        assert!(woke, "healthy trailing connection must emit HttpRequest");
        assert_eq!(conns.len(), 1, "only errored conn 1 should be removed; conn 2 stays WaitingReply");
        assert_eq!(conns[0].id, 2);
        let arrival = rx.try_recv().expect("arrival for conn 2");
        assert!(matches!(arrival.kind, ArrivalKind::HttpRequest { conn_id: 2, .. }));
    }

    #[test]
    fn http_idle_timeout_prunes_stalled_reading_but_keeps_waiting_reply() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");

        let _c0 = TcpStream::connect(addr).expect("connect 0");
        let (srv0, _) = listener.accept().expect("accept 0");
        srv0.set_nonblocking(true).expect("nonblocking 0");

        let _c1 = TcpStream::connect(addr).expect("connect 1");
        let (srv1, _) = listener.accept().expect("accept 1");
        srv1.set_nonblocking(true).expect("nonblocking 1");

        let mut conns = vec![
            HttpConn {
                id: 1,
                stream: srv0,
                peer_ip: None,
                last_progress_ms: 100,
                state: ConnState::ReadingHead { buf: Vec::new() },
            },
            HttpConn {
                id: 2,
                stream: srv1,
                peer_ip: None,
                last_progress_ms: 100,
                state: ConnState::WaitingReply { peer_eof: false },
            },
        ];
        let fds = vec![
            libc::pollfd { fd: -1, events: 0, revents: 0 },
            libc::pollfd { fd: -1, events: 0, revents: 0 },
            libc::pollfd { fd: conns[0].stream.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: conns[1].stream.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        let (tx, _rx) = mpsc::channel();
        let woke = step_polled_http_conns(
            1,
            &mut conns,
            &fds,
            2,
            2,
            100 + HTTP_IDLE_TIMEOUT_MS,
            &tx,
        );
        assert!(!woke);
        assert_eq!(conns.len(), 1);
        assert_eq!(conns[0].id, 2);
    }

    #[test]
    fn device_registration_retries_failed_unregister_and_clears_creds() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("dev-reg-retry");
        plx_plex::plex::reset_servers_for_test();

        let sid = plx_plex::plex::register_for_test(
            "m-reg-test",
            "127.0.0.1",
            32400,
            "srv-tok",
            "cid-1",
        );

        let save_admin_session = |token: &str| {
            let mut s = plx_plex::plex::session::Session::default();
            s.client_id = "cid-1".into();
            s.account_token = token.into();
            s.user.id = 10;
            s.user.uuid = "u-1".into();
            s.home_users = vec![plx_plex::plex::session::HomeUserRef {
                id: 10,
                uuid: "u-1".into(),
                admin: true,
                ..Default::default()
            }];
            plx_plex::plex::session::save(&s);
        };

        save_admin_session("tok-a");
        let mut owner = CompanionOwner::disabled();
        owner.sync_device_registration(1_000, true, Some(sid), true);
        let (_, cid, tok, prov, prox) = owner.pending_device_reg.take().expect("reg 1");
        assert_eq!(
            (cid, tok, prov, prox),
            (
                "cid-1".into(),
                "tok-a".into(),
                plx_plex::plex::identity::PROVIDES_PUBSUB.into(),
                Some("m-reg-test".into()),
            )
        );
        assert!(owner.plextv_proxy_registered);
        assert_eq!(
            owner.last_dev_reg_creds,
            Some(("cid-1".into(), "tok-a".into()))
        );

        // Switching token re-enqueues registration with updated credentials.
        save_admin_session("tok-b");
        owner.sync_device_registration(1_500, true, Some(sid), true);
        let (_, cid, tok, prov, prox) = owner.pending_device_reg.take().expect("reg 2");
        assert_eq!(
            (cid, tok, prov, prox),
            (
                "cid-1".into(),
                "tok-b".into(),
                plx_plex::plex::identity::PROVIDES_PUBSUB.into(),
                Some("m-reg-test".into()),
            )
        );

        // Leaving active remote queues unregister; a failed unregister retries after 60 s.
        owner.sync_device_registration(2_000, false, None, false);
        let (unreg_gen, cid, tok, prov, prox) = owner.pending_device_reg.take().expect("unreg 1");
        assert_eq!(
            (cid, tok, prov, prox),
            (
                "cid-1".into(),
                "tok-b".into(),
                plx_plex::plex::identity::PROVIDES.into(),
                None,
            )
        );
        owner
            .device_reg_outcome
            .store(pack_reg_outcome(unreg_gen, REG_FAILED), Ordering::Release);
        owner.sync_device_registration(2_100, false, None, false);
        assert!(owner.pending_device_reg.is_none());
        assert!(owner.plextv_proxy_registered);

        owner.sync_device_registration(2_100 + DEVICE_REG_RETRY_MS, false, None, false);
        let (retry_gen, cid, tok, prov, prox) = owner.pending_device_reg.take().expect("unreg retry");
        assert_eq!(
            (cid, tok, prov, prox),
            (
                "cid-1".into(),
                "tok-b".into(),
                plx_plex::plex::identity::PROVIDES.into(),
                None,
            )
        );

        // Stale generation completion cannot clear a newer registration attempt.
        owner.device_reg_outcome.store(
            pack_reg_outcome(unreg_gen, REG_OK_CLEARED),
            Ordering::Release,
        );
        owner.sync_device_registration(65_000, false, None, false);
        assert!(owner.plextv_proxy_registered);

        // Confirmed current-gen unregister clears registration flag and cached credentials.
        owner.device_reg_outcome.store(
            pack_reg_outcome(retry_gen, REG_OK_CLEARED),
            Ordering::Release,
        );
        owner.sync_device_registration(70_000, false, None, false);
        assert!(!owner.plextv_proxy_registered);
        assert!(owner.last_dev_reg_creds.is_none());
        assert!(owner.pending_device_reg.is_none());

        // Sign-out takes cached credentials once to unregister and scrubs them immediately.
        save_admin_session("tok-c");
        owner.sync_device_registration(75_000, true, Some(sid), true);
        let _ = owner.pending_device_reg.take();
        let _ = plx_plex::plex::session::clear();
        owner.sync_device_registration(80_000, false, None, false);
        let (_, cid, tok, prov, prox) = owner.pending_device_reg.take().expect("sign-out unreg");
        assert_eq!(
            (cid, tok, prov, prox),
            (
                "cid-1".into(),
                "tok-c".into(),
                plx_plex::plex::identity::PROVIDES.into(),
                None,
            )
        );
        assert!(owner.last_dev_reg_creds.is_none());

        plx_plex::plex::reset_servers_for_test();
    }
}

#[cfg(test)]
#[path = "../companion_loopback_tests.rs"]
mod companion_loopback_tests;

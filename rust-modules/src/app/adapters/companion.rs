use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, SocketAddrV6, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use super::super::companion::machine::MAX_COMPANION_SUBSCRIBERS;
use super::super::companion::wire::parse_http_head;
use super::super::companion::{
    find_http_head_end, is_allowed_origin, parse_content_length, preferred_http_port,
    CompanionEffect, CompanionEvent, CompanionIdentity, CompanionMachine, HttpResponse, LanIp,
    TimelineState, MAX_GDM_PACKET_BYTES, MAX_HTTP_HEAD_BYTES,
};

pub(crate) const MAX_COMPANION_HTTP_CONNS: usize = 32;
pub(crate) const MAX_COMPANION_HTTP_ACCEPTS_PER_PASS: usize = 16;
pub(crate) const MAX_SUBSCRIBER_INFLIGHT: usize = 8;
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

    #[allow(dead_code)]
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
    pending_sub_timelines: Vec<PendingSubTimeline>,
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
            pending_sub_timelines: Vec::new(),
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

        let arrivals = match &mut self.resources {
            Resources::Disabled => Vec::new(),
            Resources::Live(live) => live.drain_arrivals(),
        };
        for kind in arrivals {
            match kind {
                ArrivalKind::HttpBound { port } => {
                    if let Resources::Live(live) = &mut self.resources {
                        live.bound_http_port = port;
                    }
                    self.machine
                        .step_into(CompanionEvent::HttpBound { now_ms, port }, &mut fx);
                    if port > 0 && self.machine.is_enabled() {
                        plx_base::eventlog::log(&format!("companion: listening port={port}"));
                    }
                }
                ArrivalKind::GdmDatagram { peer_ip, peer_port, bytes } => {
                    self.machine.step_into(
                        CompanionEvent::GdmDatagram { now_ms, peer_ip, peer_port, bytes },
                        &mut fx,
                    );
                }
                ArrivalKind::HttpRequest { conn_id, peer_ip, raw_head, body } => {
                    let unsub_client_id = parse_http_head(&raw_head)
                        .ok()
                        .filter(|h| h.path == "/player/timeline/unsubscribe")
                        .and_then(|h| h.client_id);
                    self.machine.step_into(
                        CompanionEvent::HttpRequest { now_ms, conn_id, peer_ip, raw_head, body },
                        &mut fx,
                    );
                    if self.machine.subscriber_count() == 0 {
                        self.pending_sub_timelines.clear();
                    } else if let Some(cid) = unsub_client_id {
                        self.pending_sub_timelines.retain(|entry| entry.client_id != cid);
                    }
                }
                ArrivalKind::HttpWaiterClosed { conn_id } => {
                    self.machine
                        .step_into(CompanionEvent::HttpWaiterClosed { conn_id }, &mut fx);
                }
            }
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

        let pq_update = self.drain_pq_update();

        CompanionPumpOut {
            effects: app_effects,
            pq_update,
            active: self.machine.is_enabled(),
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
        let _ = self.execute_io_effects(&mut fx);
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
                    if let Resources::Live(live) = &mut self.resources {
                        live.stop_listeners();
                    }
                }
                CompanionEffect::HttpReply { conn_id, reply } => {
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
                CompanionEffect::ProxyReply { .. } => {}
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

struct LiveNet {
    cfg: CompanionNetConfig,
    generation: u64,
    bound_http_port: u16,
    arrival_tx: Sender<Arrival>,
    arrival_rx: Receiver<Arrival>,
    gdm_tx: SyncSender<Arrival>,
    gdm_rx: Receiver<Arrival>,
    sub_cancel: Arc<AtomicBool>,
    gdm: Option<GdmWorker>,
    http: Option<HttpWorker>,
}

impl LiveNet {
    fn new(cfg: CompanionNetConfig) -> Self {
        let (arrival_tx, arrival_rx) = mpsc::channel();
        let (gdm_tx, gdm_rx) = mpsc::sync_channel(MAX_GDM_ARRIVALS);
        Self {
            cfg,
            generation: 0,
            bound_http_port: 0,
            arrival_tx,
            arrival_rx,
            gdm_tx,
            gdm_rx,
            sub_cancel: Arc::new(AtomicBool::new(false)),
            gdm: None,
            http: None,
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
        while self.arrival_rx.try_recv().is_ok() {}
        while self.gdm_rx.try_recv().is_ok() {}
        self.generation = self.generation.wrapping_add(1);
        self.bound_http_port = 0;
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

    fn drain_arrivals(&self) -> Vec<ArrivalKind> {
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

struct InflightGuard(Arc<AtomicUsize>);

impl InflightGuard {
    fn try_acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            if cur >= MAX_SUBSCRIBER_INFLIGHT {
                return None;
            }
            match counter.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self(Arc::clone(counter))),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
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
    let Some(guard) = InflightGuard::try_acquire(&inflight) else {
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
}

#[cfg(test)]
#[path = "../companion_loopback_tests.rs"]
mod companion_loopback_tests;

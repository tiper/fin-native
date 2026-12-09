//! End-to-end loopback socket integration tests for Plex Companion (`CompanionOwner`).
//!
//! Binds real ephemeral `127.0.0.1:0` UDP and TCP sockets via `CompanionNetConfig::loopback`
//! (never fixed ports `32412`/`32414`/`32500`) and exercises GDM discovery, HTTP/CORS framing,
//! `wait=1` long-poll parking and wakeups, playback/streams/PlayQueue commands, subscriber pushes
//! without `X-Plex-Token`, and `RemoteControl::Off` live teardown.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use super::super::super::companion::{
    CompanionEffect, CompanionIdentity, PlaybackCommand, State, TimelineState,
};
use super::super::super::companion::wire::TimelinePlaybackState;
use super::super::super::deeplink::{
    self, DeepLink, GlobalRoster, Link, LinkEnv, LinkEvent, Root, TransientPreflight,
};
use super::super::super::adapters::deeplink_preflight::DeeplinkPreflightDriver;
use super::super::super::bridge::test_support::Pms;
use super::{CompanionNetConfig, CompanionOwner, CompanionPumpOut};

fn test_identity(client_id: &str, device_name: &str) -> CompanionIdentity {
    CompanionIdentity {
        client_id: client_id.to_owned(),
        device_name: device_name.to_owned(),
        product: "Plyn".to_owned(),
        version: "0.10.0".to_owned(),
        platform: "webOS".to_owned(),
        platform_version: "4.5.0".to_owned(),
        http_port: 0,
    }
}

fn playing_timeline(rk: &str, time_ms: i64) -> TimelineState {
    let mut t = TimelineState::stopped();
    t.state = TimelinePlaybackState::Playing;
    t.machine_id = "pms-1".to_owned();
    t.rk = rk.to_owned();
    t.key = format!("/library/metadata/{rk}");
    t.time_ms = time_ms;
    t.duration_ms = 120_000;
    t.first_frame_shown = true;
    t.pq_id = "11".to_owned();
    t.pq_item_id = "501".to_owned();
    t.pq_version = 1;
    t.audio_stream_id = 12;
    t.subtitle_stream_id = 0;
    t.has_prev = true;
    t.has_next = true;
    t
}

fn allocate_two_free_udp_ports() -> (u16, u16) {
    let s1 = UdpSocket::bind("127.0.0.1:0").expect("bind ephemeral udp 1");
    let s2 = UdpSocket::bind("127.0.0.1:0").expect("bind ephemeral udp 2");
    let p1 = s1.local_addr().expect("udp 1 local_addr").port();
    let p2 = s2.local_addr().expect("udp 2 local_addr").port();
    drop(s1);
    drop(s2);
    (p1, p2)
}

struct LoopbackRig {
    owner: CompanionOwner,
    announce_rx: UdpSocket,
    disc_port: u16,
    tick: u32,
}

impl LoopbackRig {
    fn start(client_id: &str, device_name: &str) -> (Self, String) {
        Self::start_with_cfg(client_id, device_name, None)
    }

    fn start_with_remote(
        client_id: &str,
        device_name: &str,
        pubsub_override_url: Option<String>,
    ) -> (Self, String) {
        Self::start_with_cfg(client_id, device_name, Some(pubsub_override_url))
    }

    fn start_with_cfg(
        client_id: &str,
        device_name: &str,
        remote: Option<Option<String>>,
    ) -> (Self, String) {
        let announce_rx = UdpSocket::bind("127.0.0.1:0").expect("bind announce rx");
        announce_rx
            .set_read_timeout(Some(Duration::from_millis(40)))
            .expect("set announce rx timeout");
        let announce_port = announce_rx.local_addr().expect("announce local_addr").port();
        let (disc_port, srv_port) = allocate_two_free_udp_ports();

        let cfg = match remote {
            None => CompanionNetConfig::loopback(disc_port, srv_port, announce_port),
            Some(pubsub_url) => {
                CompanionNetConfig::loopback_with_remote(disc_port, srv_port, announce_port, pubsub_url)
            }
        };
        let mut owner = CompanionOwner::with_config(cfg);
        assert_eq!(owner.machine.state(), State::Disabled);
        assert!(!owner.is_enabled());

        owner.set_identity(0, test_identity(client_id, device_name));
        let mut rig = Self {
            owner,
            announce_rx,
            disc_port,
            tick: 16,
        };
        rig.pump_until(16, 400, |o| o.bound_http_port() > 0);
        assert_eq!(rig.owner.machine.state(), State::Active);
        assert!(rig.owner.is_enabled());
        let hello = if rig.owner.last_gdm_suppressed {
            String::new()
        } else {
            rig.recv_announce_matching("HELLO * HTTP/1.1")
        };
        (rig, hello)
    }

    fn pump(
        &mut self,
        step_ms: u32,
        remote_control_on: bool,
        session_ready: bool,
        foreground: bool,
        timeline: Option<TimelineState>,
    ) -> CompanionPumpOut {
        self.tick = self.tick.wrapping_add(step_ms);
        self.owner
            .pump(self.tick, remote_control_on, session_ready, foreground, timeline)
    }

    fn pump_until(
        &mut self,
        step_ms: u32,
        iters: usize,
        mut pred: impl FnMut(&mut CompanionOwner) -> bool,
    ) {
        for _ in 0..iters {
            let _ = self.pump(step_ms, true, true, true, None);
            if pred(&mut self.owner) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("condition did not settle within bounded pumps");
    }

    fn http_port(&self) -> u16 {
        self.owner.bound_http_port()
    }

    fn recv_udp_matching(&mut self, sock: &UdpSocket, expected_prefix: &str) -> String {
        let mut buf = [0u8; 8192];
        for _ in 0..200 {
            let _ = self.pump(16, true, true, true, None);
            match sock.recv_from(&mut buf) {
                Ok((n, _)) => {
                    let pkt = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if pkt.starts_with(expected_prefix) {
                        return pkt;
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => panic!("unexpected udp recv error: {e}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for UDP packet starting with {expected_prefix:?}");
    }

    fn recv_announce_matching(&mut self, expected_prefix: &str) -> String {
        let sock = self.announce_rx.try_clone().expect("clone announce_rx");
        self.recv_udp_matching(&sock, expected_prefix)
    }

    fn recv_announce_no_pump(&self, expected_prefix: &str) -> String {
        let mut buf = [0u8; 8192];
        for _ in 0..200 {
            match self.announce_rx.recv_from(&mut buf) {
                Ok((n, _)) => {
                    let pkt = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if pkt.starts_with(expected_prefix) {
                        return pkt;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(e) => panic!("unexpected udp recv error: {e}"),
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for UDP packet starting with {expected_prefix:?}");
    }

    fn shutdown_and_drop(mut self) {
        self.tick = self.tick.wrapping_add(16);
        self.owner.shutdown(self.tick);
        assert_eq!(self.owner.machine.state(), State::Disabled);
        assert!(!self.owner.is_enabled());
        drop(self.owner);
    }
}

struct HttpResp {
    status: u16,
    head_raw: String,
    body: Vec<u8>,
}

impl HttpResp {
    fn header_value(&self, name: &str) -> Option<String> {
        for line in self.head_raw.split("\r\n").skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case(name) {
                    return Some(v.trim().to_owned());
                }
            }
        }
        None
    }

    fn body_str(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn parse_http_resp(raw: &[u8]) -> HttpResp {
    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .expect("complete HTTP response headers");
    let head_raw = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let status_line = head_raw.split("\r\n").next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .expect("HTTP status code");
    let body = raw[head_end..].to_vec();
    HttpResp {
        status,
        head_raw,
        body,
    }
}

fn connect_http(port: u16) -> TcpStream {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect http");
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .expect("set read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .expect("set write timeout");
    stream
}

fn connect_http_with_rcvbuf(port: u16, rcvbuf_bytes: libc::c_int) -> TcpStream {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    assert!(fd >= 0, "socket failed: {}", io::Error::last_os_error());
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&rcvbuf_bytes as *const libc::c_int).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    assert_eq!(
        rc,
        0,
        "setsockopt SO_RCVBUF failed: {}",
        io::Error::last_os_error()
    );
    let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = port.to_be();
    sa.sin_addr = libc::in_addr {
        s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
    };
    let rc = unsafe {
        libc::connect(
            fd,
            (&sa as *const libc::sockaddr_in).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        let err = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        panic!("connect failed: {err}");
    }
    let stream = unsafe { TcpStream::from_raw_fd(fd) };
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .expect("set read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .expect("set write timeout");
    stream
}

fn read_http_response_with_rig(stream: &mut TcpStream, rig: &mut LoopbackRig) -> (HttpResp, Vec<CompanionEffect>) {
    stream
        .set_nonblocking(true)
        .expect("set client nonblocking");
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut effects = Vec::new();
    let mut saw_eof = false;
    for _ in 0..400 {
        let out = rig.pump(16, true, true, true, None);
        effects.extend(out.effects);
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => {
                    saw_eof = true;
                    break;
                }
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("unexpected tcp read error: {e}"),
            }
        }
        if saw_eof {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_eof, "HTTP response did not reach EOF (got {} bytes)", raw.len());
    (parse_http_resp(&raw), effects)
}

fn send_http_request(
    rig: &mut LoopbackRig,
    raw_req: &[u8],
    half_close: bool,
) -> (HttpResp, Vec<CompanionEffect>) {
    let mut stream = connect_http(rig.http_port());
    stream.write_all(raw_req).expect("write http request");
    if half_close {
        stream.shutdown(Shutdown::Write).expect("shutdown write");
    }
    read_http_response_with_rig(&mut stream, rig)
}

fn read_until_eof_only(stream: &mut TcpStream) -> HttpResp {
    stream
        .set_nonblocking(false)
        .expect("set client blocking");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set client read timeout");
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::ConnectionReset && !raw.is_empty() => break,
            Err(e) => panic!("read response to eof: {e}"),
        }
    }
    parse_http_resp(&raw)
}

fn close_with_rst(stream: TcpStream) {
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    let rc = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&linger as *const libc::linger).cast::<libc::c_void>(),
            std::mem::size_of::<libc::linger>() as libc::socklen_t,
        )
    };
    assert_eq!(
        rc,
        0,
        "setsockopt SO_LINGER failed: {}",
        io::Error::last_os_error()
    );
    drop(stream);
}

struct CapturedSubscriberServer {
    port: u16,
    rx: Receiver<String>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl CapturedSubscriberServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind subscriber listener");
        listener
            .set_nonblocking(true)
            .expect("subscriber listener nonblocking");
        let port = listener.local_addr().expect("sub local_addr").port();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut conn, _)) => {
                        let _ = conn.set_nonblocking(false);
                        let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 2048];
                        let mut content_len: usize = 0;
                        let mut head_end: Option<usize> = None;
                        loop {
                            match conn.read(&mut tmp) {
                                Ok(0) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&tmp[..n]);
                                    if head_end.is_none() {
                                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                            let end = pos + 4;
                                            head_end = Some(end);
                                            let head_str = String::from_utf8_lossy(&buf[..end]);
                                            for line in head_str.split("\r\n") {
                                                if let Some((k, v)) = line.split_once(':') {
                                                    if k.trim().eq_ignore_ascii_case("Content-Length") {
                                                        content_len = v.trim().parse().unwrap_or(0);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(end) = head_end {
                                        if buf.len() >= end + content_len {
                                            break;
                                        }
                                    }
                                }
                                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                                Err(_) => break,
                            }
                        }
                        let _ = conn.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        let _ = conn.flush();
                        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            rx,
            stop,
            handle: Some(handle),
        }
    }

    fn recv_post(&self) -> String {
        self.rx
            .recv_timeout(Duration::from_secs(3))
            .expect("subscriber POST /:/timeline")
    }

    fn assert_no_post(&self, wait: Duration) {
        if let Ok(req) = self.rx.recv_timeout(wait) {
            panic!("unexpected subscriber POST after unsubscribe: {req}");
        }
    }
}

impl Drop for CapturedSubscriberServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

// =============================================================================
// Suite 1: GDM Discovery (HELLO at boot, M-SEARCH -> 200 OK, periodic HELLO, BYE)
// =============================================================================
#[test]
fn suite1_gdm_discovery_hello_msearch_periodic_and_bye() {
    let (mut rig, hello) = LoopbackRig::start("tv-gdm-1", "Living Room TV");
    let http_port = rig.http_port();
    assert!(http_port > 0);
    assert!(hello.starts_with("HELLO * HTTP/1.1\r\n"));
    assert!(hello.contains("Resource-Identifier: tv-gdm-1\r\n"));
    assert!(hello.contains(&format!("Port: {http_port}\r\n")));
    assert!(hello.contains("Product: Plyn\r\n"));
    assert!(hello.contains("Protocol: plex\r\n"));
    assert!(hello.contains("Protocol-Version: 3\r\n"));
    assert!(hello.contains(
        "Protocol-Capabilities: timeline,playback,navigation,mirror,playqueues\r\n"
    ));

    // Send M-SEARCH from an isolated ephemeral UDP client socket -> unicast 200 OK reply.
    let client_udp = UdpSocket::bind("127.0.0.1:0").expect("bind msearch client");
    client_udp
        .set_read_timeout(Some(Duration::from_millis(40)))
        .expect("set msearch timeout");
    client_udp
        .send_to(
            b"M-SEARCH * HTTP/1.1\r\nHost: 239.0.0.250:32412\r\n\r\n",
            SocketAddr::from(([127, 0, 0, 1], rig.disc_port)),
        )
        .expect("send m-search");
    let reply = rig.recv_udp_matching(&client_udp, "HTTP/1.1 200 OK");
    assert!(reply.contains("Resource-Identifier: tv-gdm-1\r\n"));
    assert!(reply.contains(&format!("Port: {http_port}\r\n")));
    assert!(reply.contains("Product: Plyn\r\n"));
    assert!(reply.contains("Protocol: plex\r\n"));
    assert!(reply.contains("Protocol-Version: 3\r\n"));
    assert!(reply.contains(
        "Protocol-Capabilities: timeline,playback,navigation,mirror,playqueues\r\n"
    ));

    // Advance clock by GDM_ANNOUNCE_INTERVAL_MS (60_000 ms) -> periodic HELLO re-broadcast.
    let _ = rig.pump(60_000, true, true, true, None);
    let periodic_hello = rig.recv_announce_matching("HELLO * HTTP/1.1");
    assert!(periodic_hello.contains("Resource-Identifier: tv-gdm-1\r\n"));
    assert!(periodic_hello.contains(&format!("Port: {http_port}\r\n")));

    // Flip RemoteControl::Off -> BYE emitted on announce port before listener closes.
    let out = rig.pump(16, false, true, true, None);
    assert!(!out.active);
    assert_eq!(rig.owner.machine.state(), State::Disabled);
    assert!(!rig.owner.is_enabled());
    let bye = rig.recv_announce_no_pump("BYE * HTTP/1.1");
    assert!(bye.contains("Resource-Identifier: tv-gdm-1\r\n"));

    rig.shutdown_and_drop();
}

// =============================================================================
// Suite 2: Local HTTP OPTIONS/CORS, commandID, Framing/Rejects & WritingReply
// =============================================================================
#[test]
fn suite2_http_options_cors_dedup_framing_and_partial_writes() {
    let (mut rig, _) = LoopbackRig::start("tv-http-2", "Studio TV");

    // 1. OPTIONS preflight -> 204 + CORS/Private Network headers.
    let (opt_resp, opt_fx) = send_http_request(
        &mut rig,
        b"OPTIONS /player/timeline/poll HTTP/1.1\r\n\
          Host: 127.0.0.1\r\n\
          Origin: https://app.plex.tv\r\n\
          Access-Control-Request-Method: GET\r\n\r\n",
        false,
    );
    assert!(opt_fx.is_empty());
    assert_eq!(opt_resp.status, 204);
    assert_eq!(
        opt_resp.header_value("Access-Control-Allow-Origin").as_deref(),
        Some("https://app.plex.tv")
    );
    assert_eq!(
        opt_resp
            .header_value("Access-Control-Allow-Private-Network")
            .as_deref(),
        Some("true")
    );
    assert_eq!(
        opt_resp.header_value("Access-Control-Allow-Methods").as_deref(),
        Some("GET, POST, OPTIONS")
    );
    assert_eq!(opt_resp.header_value("Vary").as_deref(), Some("Origin"));
    assert_eq!(
        opt_resp
            .header_value("Access-Control-Expose-Headers")
            .as_deref(),
        Some("X-Plex-Client-Identifier")
    );
    assert_eq!(
        opt_resp.header_value("Access-Control-Max-Age").as_deref(),
        Some("86400")
    );
    assert_eq!(
        opt_resp.header_value("X-Plex-Client-Identifier").as_deref(),
        Some("tv-http-2")
    );

    // 2. commandID monotonicity & parked waiter deduplication (duplicate/stale commandID).
    let (first_resp, first_fx) = send_http_request(
        &mut rig,
        b"GET /player/playback/play?commandID=10 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-dup\r\n\r\n",
        false,
    );
    assert_eq!(first_resp.status, 200);
    assert!(first_resp.body_str().contains("commandID=\"10\""));
    assert!(first_fx
        .iter()
        .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Play))));
    assert_eq!(rig.owner.controller_command_id("ctrl-dup"), Some(10));

    // Park a wait=1 poll at commandID=10; duplicate (10) and stale (5) must NOT bump or wake it.
    let mut parked_poll = connect_http(rig.http_port());
    parked_poll
        .write_all(
            b"GET /player/timeline/poll?wait=1&commandID=10 HTTP/1.1\r\n\
              X-Plex-Client-Identifier: ctrl-dup\r\n\r\n",
        )
        .expect("write parked poll");
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    // Stateless repeat/stale commandIDs still execute playback while leaving timeline watermark/waiter untouched.
    let _ = parked_poll.set_nonblocking(true);
    let mut probe = [0u8; 1];

    let (dup_resp, dup_fx) = send_http_request(
        &mut rig,
        b"GET /player/playback/pause?commandID=10 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-dup\r\n\r\n",
        false,
    );
    assert_eq!(dup_resp.status, 200);
    assert!(dup_resp.body_str().contains("commandID=\"10\""));
    assert!(dup_fx
        .iter()
        .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Pause))));
    assert!(!dup_fx.iter().any(|e| matches!(e, CompanionEffect::HttpReply { .. })));
    assert!(matches!(
        parked_poll.read(&mut probe),
        Err(ref e) if e.kind() == ErrorKind::WouldBlock
    ));
    assert_eq!(rig.owner.controller_command_id("ctrl-dup"), Some(10));
    assert_eq!(rig.owner.active_waiter_count(), 1);

    let (stale_resp, stale_fx) = send_http_request(
        &mut rig,
        b"GET /player/playback/pause?commandID=5 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-dup\r\n\r\n",
        false,
    );
    assert_eq!(stale_resp.status, 200);
    assert!(stale_resp.body_str().contains("commandID=\"10\""));
    assert!(stale_fx
        .iter()
        .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Pause))));
    assert!(!stale_fx.iter().any(|e| matches!(e, CompanionEffect::HttpReply { .. })));
    assert!(matches!(
        parked_poll.read(&mut probe),
        Err(ref e) if e.kind() == ErrorKind::WouldBlock
    ));
    assert_eq!(rig.owner.controller_command_id("ctrl-dup"), Some(10));
    assert_eq!(rig.owner.active_waiter_count(), 1);

    // Strictly higher commandID=11 wakes the parked waiter with commandID="11".
    let (bump_resp, _) = send_http_request(
        &mut rig,
        b"GET /player/playback/play?commandID=11 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-dup\r\n\r\n",
        false,
    );
    assert_eq!(bump_resp.status, 200);
    assert_eq!(rig.owner.controller_command_id("ctrl-dup"), Some(11));
    assert_eq!(rig.owner.active_waiter_count(), 0);
    let (woken_poll, _) = read_http_response_with_rig(&mut parked_poll, &mut rig);
    assert_eq!(woken_poll.status, 200);
    assert!(woken_poll.body_str().contains("commandID=\"11\""));

    // 3. Coalesced head + body in one write + shutdown(Shutdown::Write) (peer_eof) -> 200 OK.
    let (post_resp, post_fx) = send_http_request(
        &mut rig,
        b"POST /player/playback/pause?commandID=12 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-dup\r\n\
          Content-Length: 5\r\n\r\nhello",
        true,
    );
    assert_eq!(post_resp.status, 200);
    assert!(post_resp.body_str().contains("commandID=\"12\""));
    assert!(post_fx
        .iter()
        .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Pause))));

    // Also GET /resources with immediate Shutdown::Write (peer_eof) -> full 200 OK XML.
    let (res_resp, _) = send_http_request(
        &mut rig,
        b"GET /resources HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        true,
    );
    assert_eq!(res_resp.status, 200);
    assert!(res_resp.body_str().contains("<Player title=\"Studio TV\""));

    // 4. Oversized head (> 16 KiB without \r\n\r\n) -> 413 Payload Too Large + closed cleanly.
    let pad = "a".repeat(17 * 1024);
    let big_head = format!("GET /resources HTTP/1.1\r\nX-Pad: {pad}\r\n");
    let mut s_head = connect_http(rig.http_port());
    let _ = s_head.write_all(big_head.as_bytes());
    let big_head_resp = read_until_eof_only(&mut s_head);
    assert_eq!(big_head_resp.status, 413);

    // Oversized Content-Length (> 64 KiB) -> 413 Payload Too Large (with allowed Origin echoed).
    let (big_len_resp, _) = send_http_request(
        &mut rig,
        b"POST /player/playback/play?commandID=1 HTTP/1.1\r\n\
          Origin: https://app.plex.tv\r\n\
          Content-Length: 70000\r\n\r\n",
        false,
    );
    assert_eq!(big_len_resp.status, 413);
    assert_eq!(
        big_len_resp
            .header_value("Access-Control-Allow-Origin")
            .as_deref(),
        Some("https://app.plex.tv")
    );

    // 5. Transfer-Encoding: chunked -> routed through machine -> 400 + X-Plex-Client-Identifier.
    let (chunk_resp, _) = send_http_request(
        &mut rig,
        b"POST /player/playback/play?commandID=1 HTTP/1.1\r\n\
          Transfer-Encoding: chunked\r\n\
          X-Plex-Client-Identifier: ctrl-chunk\r\n\r\n0\r\n\r\n",
        false,
    );
    assert_eq!(chunk_resp.status, 400);
    assert_eq!(
        chunk_resp
            .header_value("X-Plex-Client-Identifier")
            .as_deref(),
        Some("tv-http-2")
    );

    // 6. Multi-segment WritingReply across POLLOUT (tiny SO_RCVBUF + backpressure before draining).
    let large_name = "L".repeat(1024 * 1024);
    rig.tick = rig.tick.wrapping_add(16);
    rig.owner
        .set_identity(rig.tick, test_identity("tv-http-2", &large_name));
    let mut large_stream = connect_http_with_rcvbuf(rig.http_port(), 4096);
    large_stream
        .write_all(b"GET /resources HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .expect("write large /resources request");
    large_stream
        .shutdown(Shutdown::Write)
        .expect("half-close large request");
    for _ in 0..10 {
        let _ = rig.pump(16, true, true, true, None);
        std::thread::sleep(Duration::from_millis(5));
    }
    let (large_resp, _) = read_http_response_with_rig(&mut large_stream, &mut rig);
    assert_eq!(large_resp.status, 200);
    let expected_len: usize = large_resp
        .header_value("Content-Length")
        .expect("Content-Length header")
        .parse()
        .expect("numeric Content-Length");
    assert_eq!(large_resp.body.len(), expected_len);
    let body_text = large_resp.body_str();
    assert!(body_text.contains(&large_name));
    assert!(body_text.ends_with("</MediaContainer>\n"));

    rig.shutdown_and_drop();
}

// =============================================================================
// Suite 3: wait=1 Long-Poll Park, Immediate Edge Wakeup, RST/Extra Bytes & Timeout
// =============================================================================
#[test]
fn suite3_long_poll_park_edge_wakeup_waiter_close_and_timeout() {
    let (mut rig, _) = LoopbackRig::start("tv-poll-3", "Cinema TV");

    let initial_tl = playing_timeline("42", 10_000);
    let _ = rig.pump(16, true, true, true, Some(initial_tl.clone()));

    // 1. Park wait=1 with shutdown(Shutdown::Write) half-close -> remains parked.
    let mut parked = connect_http(rig.http_port());
    parked
        .write_all(
            b"GET /player/timeline/poll?wait=1&commandID=1 HTTP/1.1\r\n\
              X-Plex-Client-Identifier: ctrl-wait\r\n\r\n",
        )
        .expect("write wait=1");
    parked.shutdown(Shutdown::Write).expect("half-close wait=1");
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    parked
        .set_read_timeout(Some(Duration::from_millis(40)))
        .expect("short read timeout");
    let mut probe = [0u8; 1];
    let err = parked
        .read(&mut probe)
        .expect_err("parked socket must stay open");
    assert!(
        matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
        "unexpected early error on parked wait=1: {err}"
    );

    // 2a. Immediate XML wakeup on PlayerReadout (Playing -> Paused).
    let mut paused_tl = initial_tl.clone();
    paused_tl.state = TimelinePlaybackState::Paused;
    let _ = rig.pump(16, true, true, true, Some(paused_tl.clone()));
    assert_eq!(rig.owner.active_waiter_count(), 0);
    let (paused_resp, _) = read_http_response_with_rig(&mut parked, &mut rig);
    assert_eq!(paused_resp.status, 200);
    let paused_xml = paused_resp.body_str();
    assert!(paused_xml.contains("<MediaContainer commandID=\"1\""));
    assert!(paused_xml.contains("<Timeline type=\"video\" state=\"paused\" time=\"10000\""));

    // 2b. Immediate XML wakeup on seek offset jump (+5_000 ms while Playing).
    let _ = rig.pump(16, true, true, true, Some(initial_tl.clone()));
    let mut seek_parked = connect_http(rig.http_port());
    seek_parked
        .write_all(
            b"GET /player/timeline/poll?wait=1&commandID=2 HTTP/1.1\r\n\
              X-Plex-Client-Identifier: ctrl-wait\r\n\r\n",
        )
        .expect("write second wait=1");
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    let mut jumped_tl = initial_tl.clone();
    jumped_tl.time_ms = 15_000;
    let _ = rig.pump(16, true, true, true, Some(jumped_tl));
    assert_eq!(rig.owner.active_waiter_count(), 0);
    let (seek_resp, _) = read_http_response_with_rig(&mut seek_parked, &mut rig);
    assert_eq!(seek_resp.status, 200);
    let seek_xml = seek_resp.body_str();
    assert!(seek_xml.contains("commandID=\"2\""));
    assert!(seek_xml.contains("state=\"playing\" time=\"15000\""));

    // 3a. Peer RST (SO_LINGER(0)) triggers HttpWaiterClosed and decrements active_waiter_count().
    let mut rst_sock = connect_http(rig.http_port());
    rst_sock
        .write_all(
            b"GET /player/timeline/poll?wait=1&commandID=3 HTTP/1.1\r\n\
              X-Plex-Client-Identifier: ctrl-rst\r\n\r\n",
        )
        .expect("write rst wait=1");
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);
    close_with_rst(rst_sock);
    rig.pump_until(16, 300, |o| o.active_waiter_count() == 0);

    // 3b. Unexpected extra pipelined bytes while parked triggers HttpWaiterClosed.
    let mut extra_sock = connect_http(rig.http_port());
    extra_sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set extra read timeout");
    extra_sock
        .write_all(
            b"GET /player/timeline/poll?wait=1&commandID=4 HTTP/1.1\r\n\
              X-Plex-Client-Identifier: ctrl-extra\r\n\r\n",
        )
        .expect("write extra wait=1");
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);
    extra_sock.write_all(b"EXTRA").expect("write unexpected bytes");
    rig.pump_until(16, 300, |o| o.active_waiter_count() == 0);
    let mut leftover = [0u8; 64];
    match extra_sock.read(&mut leftover) {
        Ok(0) => {}
        Ok(n) => panic!("unexpected response bytes on closed extra waiter: {n}"),
        Err(e) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe) => {}
        Err(e) => panic!("unexpected read error on closed extra waiter: {e}"),
    }

    // 4. pump(t + 25_000) timeout flush delivers 200 OK XML cleanly.
    let mut timeout_sock = connect_http(rig.http_port());
    timeout_sock
        .write_all(
            b"GET /player/timeline/poll?wait=1&commandID=9 HTTP/1.1\r\n\
              X-Plex-Client-Identifier: ctrl-timeout\r\n\r\n",
        )
        .expect("write timeout wait=1");
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);
    let _ = rig.pump(25_000, true, true, true, None);
    assert_eq!(rig.owner.active_waiter_count(), 0);
    let (timeout_resp, _) = read_http_response_with_rig(&mut timeout_sock, &mut rig);
    assert_eq!(timeout_resp.status, 200);
    assert!(timeout_resp.body_str().contains("commandID=\"9\""));

    rig.shutdown_and_drop();
}

// =============================================================================
// Suite 4: Playback, Streams, Volume No-op & PlayQueue Refresh against Loopback PMS
// =============================================================================
#[test]
fn suite4_playback_playmedia_streams_volume_noop_and_refresh_playqueue() {
    let _serial = plx_base::testlock::serial();
    assert!(plx_net::net::global_init() && plx_net::net::available());

    let pms = Pms::serve_query(|path, query| {
        if path.starts_with("/video/:/transcode/universal/decision") {
            (
                "200 OK",
                r#"{"MediaContainer":{"Metadata":[{"Media":[{"Part":[{"id":7,"key":"/library/parts/7/file.mkv","decision":"directplay","Stream":[{"id":1,"streamType":1,"codec":"h264"},{"id":12,"streamType":2,"codec":"aac","channels":2,"selected":true},{"id":21,"streamType":3,"codec":"srt"}]}]}]}]}}"#
                    .to_owned(),
            )
        } else if path.starts_with("/playQueues/11") {
            if query.contains("center=") {
                (
                    "200 OK",
                    r#"{"MediaContainer":{"playQueueID":11,"playQueueVersion":3,"playQueueSelectedItemID":501,"playQueueTotalCount":2,"Metadata":[{"playQueueItemID":501,"ratingKey":"42","type":"episode"},{"playQueueItemID":502,"ratingKey":"43","type":"episode"}]}}"#
                        .to_owned(),
                )
            } else {
                (
                    "200 OK",
                    r#"{"MediaContainer":{"playQueueID":11,"playQueueVersion":1,"playQueueSelectedItemID":501,"playQueueTotalCount":1,"Metadata":[{"playQueueItemID":501,"ratingKey":"42","type":"episode"}]}}"#
                        .to_owned(),
                )
            }
        } else if path.starts_with("/library/metadata/") {
            (
                "200 OK",
                r#"{"MediaContainer":{"size":1,"Metadata":[{"ratingKey":"42","type":"episode","title":"Ep 1","duration":60000,"Media":[{"videoCodec":"h264","audioCodec":"aac","width":1280,"height":720,"Part":[{"id":7,"key":"/library/parts/7/file.mkv","Stream":[{"id":1,"streamType":1,"codec":"h264"},{"id":12,"streamType":2,"codec":"aac","channels":2,"selected":true},{"id":21,"streamType":3,"codec":"srt"}]}]}]}]}}"#
                    .to_owned(),
            )
        } else {
            ("404 Not Found", String::new())
        }
    });
    plx_plex::plex::reset_servers_for_test();
    let sid = plx_plex::plex::register_for_test(
        "m-perm",
        "127.0.0.1",
        pms.port,
        "t-pq",
        "c-pq",
    );
    plx_plex::plex::client_for(sid)
        .expect("registered pms client")
        .set_link(plx_plex::plex::probe::Location::Local);

    let (mut rig, _) = LoopbackRig::start("tv-play-4", "Den TV");

    // 1a. playMedia with transient-... HTTPS + offset + containerKey=/playQueues/11.
    let (pm_resp, pm_fx) = send_http_request(
        &mut rig,
        b"GET /player/playback/playMedia?machineIdentifier=m1&key=%2Flibrary%2Fmetadata%2F42\
          &offset=15000&containerKey=%2FplayQueues%2F11&protocol=https\
          &address=peer.plex.direct&port=32400&token=transient-abc&commandID=1 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-play\r\n\r\n",
        false,
    );
    assert_eq!(pm_resp.status, 200);
    let pm_cmd = pm_fx
        .into_iter()
        .find_map(|e| match e {
            CompanionEffect::PlayMedia(cmd) => Some(cmd),
            _ => None,
        })
        .expect("PlayMediaCommand emitted");
    assert_eq!(pm_cmd.machine_id.as_deref(), Some("m1"));
    assert_eq!(pm_cmd.rk, "42");
    assert_eq!(pm_cmd.offset_ns, Some(15_000_000_000));
    assert_eq!(pm_cmd.play_queue_id, Some(11));
    let transient = pm_cmd.transient.expect("TransientServerSpec");
    assert_eq!(transient.machine_id, "m1");
    assert!(transient.origin.is_tls());
    assert_eq!(transient.token, "transient-abc");

    let link = Link::for_companion_play(
        pm_cmd.machine_id,
        pm_cmd.rk,
        pm_cmd.offset_ns,
        pm_cmd.play_queue_id,
        Some(TransientPreflight {
            machine_id: transient.machine_id,
            origin: transient.origin,
            token: transient.token,
            pin: transient.pin,
        }),
        true,
    )
    .expect("Link::for_companion_play accepts verified transient spec");
    assert!(link.from_companion);
    assert_eq!(link.offset_ns, Some(15_000_000_000));
    assert_eq!(link.play_queue_id, Some(11));
    assert!(link.preflight.is_some());

    // 1b. Permanent server playMedia -> Link::for_companion_play + DeepLink resolves permanent ServerId.
    let (perm_resp, perm_fx) = send_http_request(
        &mut rig,
        b"GET /player/playback/playMedia?machineIdentifier=m-perm&key=%2Flibrary%2Fmetadata%2F42\
          &offset=5000&commandID=2 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-play\r\n\r\n",
        false,
    );
    assert_eq!(perm_resp.status, 200);
    let perm_cmd = perm_fx
        .into_iter()
        .find_map(|e| match e {
            CompanionEffect::PlayMedia(cmd) => Some(cmd),
            _ => None,
        })
        .expect("permanent PlayMediaCommand");
    let perm_link = Link::for_companion_play(
        perm_cmd.machine_id,
        perm_cmd.rk,
        perm_cmd.offset_ns,
        perm_cmd.play_queue_id,
        None,
        true,
    )
    .expect("permanent Link::for_companion_play");
    let mut dl = DeepLink::default();
    let dl_env = LinkEnv {
        now: 100,
        foreground: true,
        root: Root::Home,
        surface_up: false,
        consent_up: false,
        dismissible_surfaces: Vec::new(),
        nav_pending: false,
        home_settled: true,
        session_stands: false,
        remote_control_on: true,
        roster: &GlobalRoster,
    };
    let dl_out = dl.step(LinkEvent::Arrived(deeplink::Parsed::Link(perm_link)), &dl_env);
    let arm = dl_out.arm.expect("DeepLink arms permanent server play");
    assert_eq!(arm.target, deeplink::ArmTarget::Server(sid));
    assert_eq!(arm.rk, "42");
    assert_eq!(arm.offset_ns, Some(5_000_000_000));

    // 2. setStreams?audioStreamID=12&subtitleStreamID=0 -> PlaybackCommand::SetStreams + TrackCommit.
    let (streams_resp, streams_fx) = send_http_request(
        &mut rig,
        b"GET /player/playback/setStreams?audioStreamID=12&subtitleStreamID=0&commandID=3 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-play\r\n\r\n",
        false,
    );
    assert_eq!(streams_resp.status, 200);
    let (audio_id, sub_id) = streams_fx
        .into_iter()
        .find_map(|e| match e {
            CompanionEffect::Playback(PlaybackCommand::SetStreams {
                audio_stream_id,
                subtitle_stream_id,
            }) => Some((audio_stream_id, subtitle_stream_id)),
            _ => None,
        })
        .expect("SetStreams command");
    assert_eq!(audio_id, Some(12));
    assert_eq!(sub_id, Some(0));

    let playing_item = plx_data::metadata::PlayingItem {
        audio: vec![plx_data::metadata::Stream {
            id: 12,
            ..Default::default()
        }],
        subs: vec![plx_data::metadata::Stream {
            id: 21,
            ..Default::default()
        }],
        ..plx_data::metadata::PlayingItem::with_subs(Vec::new())
    };
    assert!(matches!(
        plx_appkit::track_menu::TrackCommit::audio_for_stream_id(&playing_item, 12),
        Some(plx_appkit::track_menu::TrackCommit::Audio { carried, .. }) if carried.sid == 12
    ));
    assert!(matches!(
        plx_appkit::track_menu::TrackCommit::subtitle_for_stream_id(&playing_item, 0),
        Some(plx_appkit::track_menu::TrackCommit::Subtitle {
            render_ordinal: -1,
            stream_id: 0,
            ..
        })
    ));

    // 3. setParameters?volume=50 -> 200 OK no-op (zero effects, no `volume` in controllable).
    let (vol_resp, vol_fx) = send_http_request(
        &mut rig,
        b"GET /player/playback/setParameters?volume=50&commandID=4 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-play\r\n\r\n",
        false,
    );
    assert_eq!(vol_resp.status, 200);
    assert!(vol_fx.is_empty());

    let _ = rig.pump(16, true, true, true, Some(playing_timeline("42", 20_000)));
    let (poll_resp, _) = send_http_request(
        &mut rig,
        b"GET /player/timeline/poll?wait=0&commandID=5 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-play\r\n\r\n",
        false,
    );
    assert_eq!(poll_resp.status, 200);
    let poll_xml = poll_resp.body_str();
    assert!(poll_xml.contains("controllable=\""));
    assert!(!poll_xml.contains("volume"));

    // 4. refreshPlayQueue?playQueueID=11 -> real loopback HTTP PMS -> CompanionPumpOut.pq_update.
    let (pq_resp, pq_fx) = send_http_request(
        &mut rig,
        b"GET /player/playback/refreshPlayQueue?playQueueID=11&commandID=6 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-play\r\n\r\n",
        false,
    );
    assert_eq!(pq_resp.status, 200);
    assert!(pq_fx.iter().any(|e| matches!(
        e,
        CompanionEffect::Playback(PlaybackCommand::RefreshPlayQueue { play_queue_id: 11 })
    )));

    let mut ps = plx_media::route::PlaybackSession::IDLE;
    plx_media::route::reset_player_control_for_test(&ps);
    ps.install_backends(plx_playback_contract::BackendSet::FEED);
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    assert!(plx_media::route::request_play_adopted_queue(
        &mut ps,
        &mut meta,
        super::super::super::playback::start_caps(),
        sid,
        "42",
        "/library/parts/7/file.mkv",
        "h264",
        "aac",
        "Ep 1",
        "",
        "",
        11,
    ));
    let mut resolved = false;
    for _ in 0..400 {
        if plx_media::route::pump_play(&mut ps, &mut meta).is_some() {
            resolved = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(resolved, "initial adopted play queue resolve did not land");
    assert_eq!(plx_media::route::pq_id(&ps), "11");
    assert_eq!(plx_media::route::pq_item_id(&ps), "501");
    assert_eq!(plx_media::route::pq_version(&ps), 1);

    let center = plx_media::route::pq_item_id(&ps)
        .parse::<i64>()
        .expect("numeric pq_item_id");
    rig.owner.start_pq_refresh(sid, "11".to_owned(), center);
    let mut pq_update = None;
    for _ in 0..400 {
        let out = rig.pump(16, true, true, true, None);
        if let Some(update) = out.pq_update {
            pq_update = Some(update);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let (source_sid, pq_id, version, rows) = pq_update.expect("pq_update from loopback PMS");
    assert_eq!(source_sid, sid);
    assert_eq!(pq_id, "11");
    assert_eq!(version, 3);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].item_id, 501);
    assert_eq!(rows[1].item_id, 502);

    assert!(plx_media::route::apply_refreshed_queue(
        &mut ps,
        source_sid,
        &pq_id,
        version,
        rows,
    ));
    assert_eq!(plx_media::route::pq_version(&ps), 3);
    assert_eq!(plx_media::route::with_queue(&ps, |q| q.len()), 2);
    assert_eq!(
        plx_media::route::up_next(&ps).map(|u| u.rk.as_str()),
        Some("43")
    );
    plx_media::route::reset_player_control_for_test(&ps);

    rig.shutdown_and_drop();
    plx_plex::plex::reset_servers_for_test();
}

// =============================================================================
// Suite 5: subscribe / unsubscribe & Subscriber POST /:/timeline Without X-Plex-Token
// =============================================================================
#[test]
fn suite5_subscribe_unsubscribe_and_post_without_plex_token() {
    let sub_server = CapturedSubscriberServer::start();
    let (mut rig, _) = LoopbackRig::start("tv-sub-5", "Bedroom TV");

    let req = format!(
        "GET /player/timeline/subscribe?protocol=http&port={}&commandID=1 HTTP/1.1\r\n\
         X-Plex-Client-Identifier: ctrl-sub\r\n\r\n",
        sub_server.port
    );
    let (sub_resp, _) = send_http_request(&mut rig, req.as_bytes(), false);
    assert_eq!(sub_resp.status, 200);
    assert!(sub_resp.body_str().contains("commandID=\"1\""));
    assert_eq!(rig.owner.subscriber_count(), 1);

    // Immediate POST /:/timeline on subscribe; assert X-Plex-Client-Identifier present & X-Plex-Token absent.
    let first_post = sub_server.recv_post();
    assert!(first_post.starts_with("POST /:/timeline HTTP/1.1\r\n"));
    let head_end = first_post
        .find("\r\n\r\n")
        .expect("subscriber POST header end");
    let head = &first_post[..head_end];
    let body = &first_post[head_end + 4..];
    assert!(head.contains("X-Plex-Client-Identifier: tv-sub-5\r\n"));
    assert!(!head.to_ascii_lowercase().contains("x-plex-token:"));
    assert!(body.contains("<MediaContainer commandID=\"1\""));
    assert!(body.contains("<Timeline type=\"video\""));

    // Playing state pushes on state edge and at 1 Hz interval (1_000 ms).
    let mut tl = playing_timeline("77", 4_000);
    let _ = rig.pump(16, true, true, true, Some(tl.clone()));
    let edge_post = sub_server.recv_post();
    assert!(edge_post.contains("state=\"playing\""));
    assert!(!edge_post.to_ascii_lowercase().contains("x-plex-token:"));

    tl.time_ms = 5_000;
    let _ = rig.pump(1_000, true, true, true, Some(tl.clone()));
    let periodic_post = sub_server.recv_post();
    assert!(periodic_post.contains("state=\"playing\""));
    assert!(!periodic_post.to_ascii_lowercase().contains("x-plex-token:"));

    // Unsubscribe stops all subsequent pushes.
    let (unsub_resp, _) = send_http_request(
        &mut rig,
        b"GET /player/timeline/unsubscribe?commandID=2 HTTP/1.1\r\n\
          X-Plex-Client-Identifier: ctrl-sub\r\n\r\n",
        false,
    );
    assert_eq!(unsub_resp.status, 200);
    assert_eq!(rig.owner.subscriber_count(), 0);

    let mut paused_tl = tl;
    paused_tl.state = TimelinePlaybackState::Paused;
    let _ = rig.pump(2_000, true, true, true, Some(paused_tl));
    sub_server.assert_no_post(Duration::from_millis(120));

    rig.shutdown_and_drop();
}

// =============================================================================
// Suite 6: RemoteControl::Off Live Teardown, Pending Link Cancel & Re-enable
// =============================================================================
#[test]
fn suite6_remote_control_off_live_teardown_and_reenable() {
    let sub_server = CapturedSubscriberServer::start();
    let (mut rig, _) = LoopbackRig::start("tv-off-6", "Lounge TV");
    let old_port = rig.http_port();

    // 1. Add 1 active subscriber.
    let sub_req = format!(
        "GET /player/timeline/subscribe?protocol=http&port={}&commandID=1 HTTP/1.1\r\n\
         X-Plex-Client-Identifier: ctrl-off\r\n\r\n",
        sub_server.port
    );
    let (sub_resp, _) = send_http_request(&mut rig, sub_req.as_bytes(), false);
    assert_eq!(sub_resp.status, 200);
    assert_eq!(rig.owner.subscriber_count(), 1);
    let _ = sub_server.recv_post();

    // 2. Park 1 wait=1 HTTP socket.
    let mut parked = connect_http(old_port);
    parked
        .write_all(
            b"GET /player/timeline/poll?wait=1&commandID=7 HTTP/1.1\r\n\
              X-Plex-Client-Identifier: ctrl-off\r\n\r\n",
        )
        .expect("write wait=1 before teardown");
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    // 3. Queue a pending Companion DeepLink & DeeplinkPreflightDriver entry (+ non-companion guard).
    let comp_link = Link::for_companion_play(
        Some("unknown-server".to_owned()),
        "99".to_owned(),
        None,
        None,
        None,
        true,
    )
    .expect("companion link");
    let mut dl = DeepLink::waiting_for_test(comp_link.clone(), Some(50_000), false);
    assert!(!dl.is_idle());

    let mut preflight_driver = DeeplinkPreflightDriver::new();
    preflight_driver.enqueue_external_link(comp_link);
    preflight_driver.enqueue_external_link(Link::simple(
        Some("launcher-server".to_owned()),
        "88".to_owned(),
        super::super::super::deeplink::Action::Open,
    ));

    // 4. Flip RemoteControl::Off live teardown (simulating run.rs cancel_pending_companion_launches).
    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    dl.cancel_companion();
    preflight_driver.clear_companion_links();

    // (a) UDP receives BYE * HTTP/1.1.
    let bye = rig.recv_announce_no_pump("BYE * HTTP/1.1");
    assert!(bye.contains("Resource-Identifier: tv-off-6\r\n"));

    // (b) Parked wait=1 HTTP client receives 200 OK with disconnected="1".
    let disc_resp = read_until_eof_only(&mut parked);
    assert_eq!(disc_resp.status, 200);
    let disc_xml = disc_resp.body_str();
    assert!(disc_xml.contains("commandID=\"7\""));
    assert!(disc_xml.contains("disconnected=\"1\""));

    // (c) State::Disabled, port=0, counts cleared, old HTTP port refuses connections.
    assert_eq!(rig.owner.machine.state(), State::Disabled);
    assert!(!rig.owner.is_enabled());
    assert_eq!(rig.owner.bound_http_port(), 0);
    assert_eq!(rig.owner.subscriber_count(), 0);
    assert_eq!(rig.owner.active_waiter_count(), 0);
    let refused = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], old_port)),
        Duration::from_millis(250),
    );
    assert!(
        refused.is_err(),
        "old HTTP port {old_port} must refuse connections while disabled"
    );

    // (d) Pending Companion DeepLink & preflight link cancelled; non-companion link preserved.
    assert!(dl.is_idle());
    let remaining_links = preflight_driver.drain_external_links();
    assert_eq!(remaining_links.len(), 1);
    assert!(!remaining_links[0].from_companion);
    assert_eq!(remaining_links[0].rk, "88");

    // (e) Re-enable RemoteControl::On -> binds new HTTP port & broadcasts fresh HELLO.
    rig.pump_until(16, 400, |o| o.bound_http_port() > 0);
    assert_eq!(rig.owner.machine.state(), State::Active);
    assert!(rig.owner.is_enabled());
    let new_port = rig.http_port();
    assert!(new_port > 0);
    let fresh_hello = rig.recv_announce_matching("HELLO * HTTP/1.1");
    assert!(fresh_hello.contains(&format!("Port: {new_port}\r\n")));
    let (res_resp, _) = send_http_request(
        &mut rig,
        b"GET /resources HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        true,
    );
    assert_eq!(res_resp.status, 200);

    // (f) Backgrounding (foreground=false) and sign-out (session_ready=false) also emit BYE + disable.
    rig.tick = rig.tick.wrapping_add(16);
    assert!(rig.owner.sync_policy(rig.tick, true, true, false));
    assert_eq!(rig.owner.machine.state(), State::Disabled);
    let bg_bye = rig.recv_announce_no_pump("BYE * HTTP/1.1");
    assert!(bg_bye.contains("Resource-Identifier: tv-off-6\r\n"));

    rig.pump_until(16, 400, |o| o.bound_http_port() > 0);
    let _ = rig.recv_announce_matching("HELLO * HTTP/1.1");
    rig.tick = rig.tick.wrapping_add(16);
    assert!(rig.owner.sync_policy(rig.tick, true, false, true));
    assert_eq!(rig.owner.machine.state(), State::Disabled);
    let signout_bye = rig.recv_announce_no_pump("BYE * HTTP/1.1");
    assert!(signout_bye.contains("Resource-Identifier: tv-off-6\r\n"));

    rig.shutdown_and_drop();
}

// =============================================================================
// Suite 7: Owned-PMS /player/proxy/poll, /player/proxy/response & Eligibility
// =============================================================================
#[derive(Clone, Debug)]
struct RecordedHttpRequest {
    method: String,
    path: String,
    head: String,
    body: String,
}

enum MockProxyAction {
    Reply {
        status: u16,
        reason: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    },
    HoldUntilRelease {
        release: Receiver<()>,
    },
}

struct MockProxyServer {
    port: u16,
    poll_tx: std::sync::mpsc::Sender<MockProxyAction>,
    polls: Receiver<RecordedHttpRequest>,
    responses: Receiver<RecordedHttpRequest>,
    timelines: Receiver<RecordedHttpRequest>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockProxyServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock proxy server");
        listener
            .set_nonblocking(true)
            .expect("set mock proxy nonblocking");
        let port = listener.local_addr().expect("mock proxy local_addr").port();
        let (poll_action_tx, poll_action_rx) = mpsc::channel::<MockProxyAction>();
        let (polls_tx, polls_rx) = mpsc::channel::<RecordedHttpRequest>();
        let (responses_tx, responses_rx) = mpsc::channel::<RecordedHttpRequest>();
        let (timelines_tx, timelines_rx) = mpsc::channel::<RecordedHttpRequest>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_w = Arc::clone(&stop);
        let poll_action_rx = Arc::new(std::sync::Mutex::new(poll_action_rx));

        let handle = std::thread::spawn(move || {
            let mut conns: Vec<JoinHandle<()>> = Vec::new();
            while !stop_w.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let poll_rx = Arc::clone(&poll_action_rx);
                        let polls_tx = polls_tx.clone();
                        let responses_tx = responses_tx.clone();
                        let timelines_tx = timelines_tx.clone();
                        let stop_c = Arc::clone(&stop_w);
                        conns.push(std::thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                            let req = read_mock_http_request(&mut stream);
                            if req.path.starts_with("/player/proxy/poll") {
                                let _ = polls_tx.send(req);
                                let action = loop {
                                    if stop_c.load(Ordering::Acquire) {
                                        break None;
                                    }
                                    let rx = poll_rx.lock().unwrap();
                                    match rx.recv_timeout(Duration::from_millis(20)) {
                                        Ok(act) => break Some(act),
                                        Err(mpsc::RecvTimeoutError::Timeout) => {
                                            drop(rx);
                                            std::thread::sleep(Duration::from_millis(5));
                                            continue;
                                        }
                                        Err(mpsc::RecvTimeoutError::Disconnected) => break None,
                                    }
                                };
                                match action {
                                    Some(MockProxyAction::Reply {
                                        status,
                                        reason,
                                        content_type,
                                        body,
                                    }) => {
                                        let head = if status == 204 {
                                            "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_owned()
                                        } else {
                                            format!(
                                                "HTTP/1.1 {status} {reason}\r\n\
                                                 Content-Type: {content_type}\r\n\
                                                 Content-Length: {}\r\n\
                                                 Connection: close\r\n\r\n",
                                                body.len()
                                            )
                                        };
                                        let _ = stream.write_all(head.as_bytes());
                                        if status != 204 && !body.is_empty() {
                                            let _ = stream.write_all(&body);
                                        }
                                        let _ = stream.flush();
                                    }
                                    Some(MockProxyAction::HoldUntilRelease { release }) => {
                                        let _ = release.recv_timeout(Duration::from_secs(5));
                                        let _ = stream.write_all(
                                            b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n",
                                        );
                                        let _ = stream.flush();
                                    }
                                    None => {}
                                }
                            } else if req.path.starts_with("/player/proxy/response") {
                                let _ = responses_tx.send(req);
                                let _ = stream.write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                let _ = stream.flush();
                            } else if req.path.starts_with("/player/proxy/timeline") {
                                let _ = timelines_tx.send(req);
                                let _ = stream.write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                let _ = stream.flush();
                            } else {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                let _ = stream.flush();
                            }
                        }));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for h in conns {
                let _ = h.join();
            }
        });

        Self {
            port,
            poll_tx: poll_action_tx,
            polls: polls_rx,
            responses: responses_rx,
            timelines: timelines_rx,
            stop,
            handle: Some(handle),
        }
    }

    fn queue_poll_xml(&self, xml: &str) {
        let _ = self.poll_tx.send(MockProxyAction::Reply {
            status: 200,
            reason: "OK",
            content_type: "text/xml; charset=utf-8",
            body: xml.as_bytes().to_vec(),
        });
    }

    fn queue_poll_204(&self) {
        let _ = self.poll_tx.send(MockProxyAction::Reply {
            status: 204,
            reason: "No Content",
            content_type: "text/plain",
            body: Vec::new(),
        });
    }

    fn queue_poll_status(&self, status: u16) {
        let _ = self.poll_tx.send(MockProxyAction::Reply {
            status,
            reason: "Error",
            content_type: "text/plain",
            body: Vec::new(),
        });
    }

    fn queue_poll_hold(&self) -> std::sync::mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel();
        let _ = self.poll_tx.send(MockProxyAction::HoldUntilRelease { release: rx });
        tx
    }

    fn recv_poll(&self) -> RecordedHttpRequest {
        self.polls
            .recv_timeout(Duration::from_secs(3))
            .expect("mock proxy /player/proxy/poll request")
    }

    fn assert_no_poll(&self, wait: Duration) {
        assert!(
            matches!(self.polls.recv_timeout(wait), Err(mpsc::RecvTimeoutError::Timeout)),
            "expected no /player/proxy/poll request"
        );
    }

    fn recv_response(&self) -> RecordedHttpRequest {
        self.responses
            .recv_timeout(Duration::from_secs(3))
            .expect("mock proxy /player/proxy/response request")
    }

    fn recv_timeline(&self) -> RecordedHttpRequest {
        self.timelines
            .recv_timeout(Duration::from_secs(3))
            .expect("mock proxy /player/proxy/timeline request")
    }

    fn assert_no_response(&self, wait: Duration) {
        assert!(
            matches!(
                self.responses.recv_timeout(wait),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "expected no /player/proxy/response request"
        );
    }
}

fn decode_proxy_form_field(req: &RecordedHttpRequest, field: &str) -> String {
    assert!(
        req.head
            .to_ascii_lowercase()
            .contains("content-type: application/x-www-form-urlencoded"),
        "expected form-urlencoded content-type in head: {}",
        req.head
    );
    let pairs = super::super::super::companion::wire::parse_query(&req.body)
        .expect("valid form-urlencoded proxy body");
    pairs
        .into_iter()
        .find(|(k, _)| k == field)
        .map(|(_, v)| v)
        .unwrap_or_else(|| panic!("missing form field {field:?} in body: {}", req.body))
}

impl Drop for MockProxyServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn read_mock_http_request(stream: &mut TcpStream) -> RecordedHttpRequest {
    let mut raw = Vec::new();
    let mut buf = [0u8; 2048];
    let head_end = loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        match stream.read(&mut buf) {
            Ok(0) => break raw.len(),
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break raw.len(),
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut content_length = 0usize;
    for line in head.split("\r\n").skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("Content-Length") {
                content_length = v.trim().parse::<usize>().unwrap_or(0);
            }
        }
    }
    let mut body = raw[head_end..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    body.truncate(content_length);
    let first_line = head.split("\r\n").next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("").to_owned();
    RecordedHttpRequest {
        method,
        path,
        head,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

fn read_ws_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(stream.read(&mut b).expect("read ws handshake"), 1);
        head.push(b[0]);
    }
    String::from_utf8(head).expect("utf8 ws handshake")
}

fn next_ws_frame(stream: &mut TcpStream, parser: &mut plx_net::ws::FrameParser) -> Option<plx_net::ws::Frame> {
    loop {
        if let Some(frame) = parser.next_frame() {
            return Some(frame.expect("valid ws frame"));
        }
        let mut buf = [0u8; 4096];
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => parser.push(&buf[..n]),
        }
    }
}

fn spawn_ws_mock(
    script: impl FnOnce(TcpStream, plx_net::ws::FrameParser) + Send + 'static,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ws mock");
    let port = listener.local_addr().expect("ws mock local_addr").port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept ws client");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let head = read_ws_head(&mut stream);
        let key = head
            .lines()
            .find_map(|l| {
                l.split_once(':')
                    .filter(|(n, _)| n.eq_ignore_ascii_case("sec-websocket-key"))
            })
            .map(|(_, v)| v.trim().to_owned())
            .expect("sec-websocket-key");
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {}\r\n\r\n",
            plx_net::ws::accept_key(&key)
        );
        stream.write_all(resp.as_bytes()).expect("write 101");
        stream.flush().expect("flush 101");
        script(
            stream,
            plx_net::ws::FrameParser::new(plx_net::ws::Sender::Client, 1 << 20),
        );
    });
    (format!("ws://127.0.0.1:{port}/sub/websockets/1/tv-ws"), handle)
}

#[test]
fn suite7_pms_proxy_poll_response_and_shared_ephemeral_skip() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let ineligible_srv = MockProxyServer::start();
    let shared_sid = plx_plex::plex::register_for_test(
        "m-shared-7",
        "127.0.0.1",
        i32::from(ineligible_srv.port),
        "tok-shared",
        "cid-7",
    );
    plx_plex::plex::describe_server(
        shared_sid,
        "Friend",
        "friend",
        plx_plex::plex::GrantEvidence::outside(),
    );
    plx_plex::plex::set_current(shared_sid);

    let eph_sid = plx_plex::plex::register_ephemeral_companion_with_client_id(
        "m-eph-7",
        &plx_plex::plex::Origin::http("127.0.0.1", ineligible_srv.port as i32),
        "tok-eph",
        None,
        "cid-7",
    );
    plx_plex::plex::describe_server(
        eph_sid,
        "Guest",
        "guest",
        plx_plex::plex::GrantEvidence::ours(),
    );

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-proxy-7", "Living Room TV", None);
    for _ in 0..8 {
        let _ = rig.pump(16, true, true, true, None);
        std::thread::sleep(Duration::from_millis(5));
    }
    ineligible_srv.assert_no_poll(Duration::from_millis(80));

    // Register owned, non-ephemeral server and verify /player/proxy/poll + /player/proxy/response.
    let owned_srv = MockProxyServer::start();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-owned-7",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-owned",
        "cid-7",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home",
        "home",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .expect("owned client")
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    // 1. Poll 0 delivers parked wait=1 timeline request (PMS format: commandID="41", no id attr).
    owned_srv.queue_poll_xml(
        r#"<MediaContainer><Command commandID="41" path="/player/timeline/poll" query="wait=1&amp;commandID=10" clientIdentifier="ctrl-proxy"/></MediaContainer>"#,
    );
    let _ = rig.pump(16, true, true, true, None);
    let p0 = owned_srv.recv_poll();
    assert!(p0.path.starts_with("/player/proxy/poll?"), "{}", p0.path);
    assert!(p0.path.contains("wait=1"), "{}", p0.path);
    assert!(p0.path.contains("commandID=0"), "{}", p0.path);
    assert!(p0.path.contains("deviceClass=tv"), "{}", p0.path);
    assert!(p0.path.contains("protocolVersion=3"), "{}", p0.path);
    assert!(p0.path.contains("protocolCapabilities="), "{}", p0.path);
    assert!(p0.head.contains("X-Plex-Client-Identifier: cid-7"), "{}", p0.head);
    assert!(p0.head.contains("X-Plex-Product:"), "{}", p0.head);
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    // 2. Poll 1 returns 204 No Content cleanly, advancing to commandID=2 without error backoff.
    owned_srv.queue_poll_204();
    let p1 = owned_srv.recv_poll();
    assert!(p1.path.contains("commandID=1"), "{}", p1.path);

    // 3. Poll 2 delivers playMedia (commandID=11 > 10) -> CompanionEffect::PlayMedia,
    //    POST /player/proxy/response?commandID=42, AND wakes parked waiter 41 with commandID=11.
    owned_srv.queue_poll_xml(
        r#"<MediaContainer><Command commandID="42" path="/player/playback/playMedia" query="key=%2Flibrary%2Fmetadata%2F99&amp;machineIdentifier=m-owned-7&amp;commandID=11" clientIdentifier="ctrl-proxy"/></MediaContainer>"#,
    );
    let p2 = owned_srv.recv_poll();
    assert!(p2.path.contains("commandID=2"), "{}", p2.path);

    let mut saw_play_media = None;
    for _ in 0..200 {
        let out = rig.pump(16, true, true, true, None);
        for fx in out.effects {
            if let CompanionEffect::PlayMedia(cmd) = fx {
                saw_play_media = Some(cmd);
            }
        }
        if saw_play_media.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let pm = saw_play_media.expect("PlayMedia from PMS proxy poll");
    assert_eq!(pm.rk, "99");

    let ra = owned_srv.recv_response();
    let rb = owned_srv.recv_response();
    let (resp_41, r42) = if ra.path.contains("commandID=41") {
        (ra, rb)
    } else {
        (rb, ra)
    };
    assert_eq!(r42.method, "POST");
    assert!(r42.path.starts_with("/player/proxy/response?"), "{}", r42.path);
    assert!(r42.path.contains("commandID=42"), "{}", r42.path);
    assert!(
        !r42.path.contains("X-Plex-Target-Client-Identifier"),
        "{}",
        r42.path
    );
    let r42_xml = decode_proxy_form_field(&r42, "response");
    assert!(r42_xml.contains("<MediaContainer commandID=\"11\"/>"), "{r42_xml}");
    assert!(!r42.body.starts_with("HTTP/1.1"), "{}", r42.body);
    assert!(resp_41.path.contains("commandID=41"), "{}", resp_41.path);
    let resp_41_xml = decode_proxy_form_field(&resp_41, "response");
    assert!(resp_41_xml.contains("<MediaContainer commandID=\"11\""), "{resp_41_xml}");

    // 4. Poll 3 parks wait=1 timeline (commandID=43), playback edge wakes it with <Timeline type="video"/>,
    //    and Poll 4 delivers pause (commandID=44) -> PlaybackCommand::Pause + POST /player/proxy/response?commandID=44.
    owned_srv.queue_poll_xml(
        r#"<MediaContainer><Command commandID="43" path="/player/timeline/poll" query="wait=1&amp;commandID=12" clientIdentifier="ctrl-proxy"/></MediaContainer>"#,
    );
    let _ = owned_srv.recv_poll();
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);
    let _ = rig.pump(16, true, true, true, Some(playing_timeline("99", 5_000)));
    let resp_43 = owned_srv.recv_response();
    assert!(resp_43.path.contains("commandID=43"), "{}", resp_43.path);
    let resp_43_xml = decode_proxy_form_field(&resp_43, "response");
    assert!(resp_43_xml.contains("<MediaContainer commandID=\"12\""), "{resp_43_xml}");
    assert!(resp_43_xml.contains("<Timeline type=\"video\""), "{resp_43_xml}");

    owned_srv.queue_poll_xml(
        r#"<MediaContainer><Command commandID="44" path="/player/playback/pause" query="commandID=13" clientIdentifier="ctrl-proxy"/></MediaContainer>"#,
    );
    let _ = owned_srv.recv_poll();

    let mut saw_pause = false;
    for _ in 0..200 {
        let out = rig.pump(16, true, true, true, None);
        if out
            .effects
            .iter()
            .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Pause)))
        {
            saw_pause = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_pause, "expected Pause from PMS proxy poll");
    let resp_44 = owned_srv.recv_response();
    assert!(resp_44.path.contains("commandID=44"), "{}", resp_44.path);
    let resp_44_xml = decode_proxy_form_field(&resp_44, "response");
    assert!(resp_44_xml.contains("<MediaContainer commandID=\"13\"/>"), "{resp_44_xml}");

    let hold_rel = owned_srv.queue_poll_hold();
    let _ = owned_srv.recv_poll();
    rig.tick = rig.tick.wrapping_add(16);
    rig.owner.shutdown(rig.tick);
    let _ = hold_rel.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite8_pms_proxy_origin_pinned_across_server_switch() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let srv_a = MockProxyServer::start();
    let srv_b = MockProxyServer::start();
    let sid_a = plx_plex::plex::register_for_test("m-a-8", "127.0.0.1", i32::from(srv_a.port), "tok-a", "cid-8");
    plx_plex::plex::describe_server(sid_a, "Server A", "a", plx_plex::plex::GrantEvidence::ours());
    plx_plex::plex::client_for(sid_a)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);

    let sid_b = plx_plex::plex::register_for_test("m-b-8", "127.0.0.1", i32::from(srv_b.port), "tok-b", "cid-8");
    plx_plex::plex::describe_server(sid_b, "Server B", "b", plx_plex::plex::GrantEvidence::ours());
    plx_plex::plex::client_for(sid_b)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(sid_a);

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-pin-8", "Studio TV", None);

    // Server A delivers parked wait=1 timeline poll (commandID=71).
    srv_a.queue_poll_xml(
        r#"<MediaContainer><Command commandID="71" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-pin"/></MediaContainer>"#,
    );
    let _ = rig.pump(16, true, true, true, None);
    let _ = srv_a.recv_poll();
    let hold_a = srv_a.queue_poll_hold();
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    // Switch active server to B: comp-proxy rotates to srv_b.
    plx_plex::plex::set_current(sid_b);
    let hold_b = srv_b.queue_poll_hold();
    let _ = rig.pump(16, true, true, true, None);
    let _ = srv_b.recv_poll();

    // 1. Wake the parked sid_a waiter via playback edge (!is_disconnect) after switching to sid_b:
    //    must route back to originating sid_a rather than dropping on worker epoch rotation.
    let _ = rig.pump(16, true, true, true, Some(playing_timeline("55", 1_000)));
    let reply_a_71 = srv_a.recv_response();
    assert!(reply_a_71.path.contains("commandID=71"), "{}", reply_a_71.path);
    let reply_a_71_xml = decode_proxy_form_field(&reply_a_71, "response");
    assert!(
        reply_a_71_xml.contains("<Timeline type=\"video\""),
        "{reply_a_71_xml}"
    );
    assert!(
        !reply_a_71_xml.contains("disconnected=\"1\""),
        "{reply_a_71_xml}"
    );
    srv_b.assert_no_response(Duration::from_millis(80));

    // 2. Release srv_b's hold so it delivers wait=1 waiter commandID=72, then switch back to sid_a
    //    and park commandID=73, then trigger RemoteControl::Off (is_disconnect=true): each disconnect
    //    reply routes strictly to its originating ServerId despite the server switch.
    srv_b.queue_poll_xml(
        r#"<MediaContainer><Command commandID="72" path="/player/timeline/poll" query="wait=1&amp;commandID=2" clientIdentifier="ctrl-pin-b"/></MediaContainer>"#,
    );
    let _ = hold_b.send(());
    let _ = srv_b.recv_poll();
    let hold_b2 = srv_b.queue_poll_hold();
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    let _ = hold_a.send(());
    plx_plex::plex::set_current(sid_a);
    srv_a.queue_poll_xml(
        r#"<MediaContainer><Command commandID="73" path="/player/timeline/poll" query="wait=1&amp;commandID=3" clientIdentifier="ctrl-pin-a"/></MediaContainer>"#,
    );
    let _ = rig.pump(16, true, true, true, None);
    let _ = srv_a.recv_poll();
    let hold_a2 = srv_a.queue_poll_hold();
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 2);

    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    let reply_b = srv_b.recv_response();
    assert!(reply_b.path.contains("commandID=72"), "{}", reply_b.path);
    let reply_b_xml = decode_proxy_form_field(&reply_b, "response");
    assert!(reply_b_xml.contains("disconnected=\"1\""), "{reply_b_xml}");
    let reply_a = srv_a.recv_response();
    assert!(reply_a.path.contains("commandID=73"), "{}", reply_a.path);
    let reply_a_xml = decode_proxy_form_field(&reply_a, "response");
    assert!(reply_a_xml.contains("disconnected=\"1\""), "{reply_a_xml}");

    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    let _ = hold_a2.send(());
    let _ = hold_b2.send(());
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite9_cloud_pubsub_ws_filtering_and_command_dispatch() {
    let _serial = plx_base::testlock::serial();
    if !plx_net::net::global_init() || !plx_net::net::curl_ready() {
        return;
    }
    plx_plex::plex::reset_servers_for_test();

    // Owned PMS mock verifies PubSub pushes NEVER emit /player/proxy/response.
    let owned_srv = MockProxyServer::start();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-owned-9",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-9",
        "cid-9",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 9",
        "home-9",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);
    let hold_poll = owned_srv.queue_poll_hold();

    let (send_now_tx, send_now_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let (ws_url, ws_handle) = spawn_ws_mock(move |mut stream, mut parser| {
        let _ = send_now_rx.recv_timeout(Duration::from_secs(3));
        let send_text = |s: &mut TcpStream, txt: &str| {
            let mut raw = Vec::new();
            plx_net::ws::encode(plx_net::ws::Opcode::Text, true, txt.as_bytes(), None, &mut raw);
            s.write_all(&raw).expect("ws send text");
            s.flush().expect("ws flush text");
        };
        send_text(&mut stream, "hello");
        let large_pad = "x".repeat(70 * 1024);
        let non_comp = format!(r#"{{"NotificationContainer":{{"type":"playing","data":"{large_pad}"}}}}"#);
        send_text(&mut stream, &non_comp);
        send_text(
            &mut stream,
            r#"{"NotificationContainer":{"type":"companion","Command":{"path":"/player/playback/play","commandID":5,"clientIdentifier":"ctrl-ws"}}}"#,
        );
        send_text(
            &mut stream,
            r#"{"NotificationContainer":{"type":"companion","CompanionNotification":[{"type":"navigation","command":"moveDown","commandID":6,"clientIdentifier":"ctrl-ws"}]}}"#,
        );
        let _ = done_rx.recv_timeout(Duration::from_secs(5));
        while let Some(frame) = next_ws_frame(&mut stream, &mut parser) {
            if frame.opcode == plx_net::ws::Opcode::Close {
                break;
            }
        }
    });

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-ws-9", "PubSub TV", Some(ws_url));
    let _ = send_now_tx.send(());
    let mut saw_play = false;
    let mut saw_down = false;
    for _ in 0..300 {
        let out = rig.pump(16, true, true, true, None);
        for fx in out.effects {
            match fx {
                CompanionEffect::Playback(PlaybackCommand::Play) => saw_play = true,
                CompanionEffect::Navigation(super::super::super::companion::NavAction::MoveDown) => {
                    saw_down = true
                }
                _ => {}
            }
        }
        if saw_play && saw_down {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_play, "expected Play from NotificationContainer Command");
    assert!(saw_down, "expected MoveDown from direct CompanionNotification");
    owned_srv.assert_no_response(Duration::from_millis(80));

    let _ = done_tx.send(());
    let _ = hold_poll.send(());
    rig.tick = rig.tick.wrapping_add(16);
    rig.owner.shutdown(rig.tick);
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    ws_handle.join().expect("ws server join");
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite10_remote_control_off_sends_proxy_disconnected_and_wakes_pubsub_immediately() {
    let _serial = plx_base::testlock::serial();
    if !plx_net::net::global_init() || !plx_net::net::curl_ready() {
        return;
    }
    plx_plex::plex::reset_servers_for_test();

    let owned_srv = MockProxyServer::start();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-off-10",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-10",
        "cid-10",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 10",
        "home-10",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let (ws_connected_tx, ws_connected_rx) = mpsc::channel();
    let (ws_close_tx, ws_close_rx) = mpsc::channel();
    let (ws_url, ws_handle) = spawn_ws_mock(move |mut stream, mut parser| {
        let _ = ws_connected_tx.send(());
        while let Some(frame) = next_ws_frame(&mut stream, &mut parser) {
            if frame.opcode == plx_net::ws::Opcode::Close {
                let code = if frame.payload.len() >= 2 {
                    u16::from_be_bytes([frame.payload[0], frame.payload[1]])
                } else {
                    0
                };
                let _ = ws_close_tx.send((code, std::time::Instant::now()));
                break;
            }
        }
    });

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-off-10", "Teardown TV", Some(ws_url));
    owned_srv.queue_poll_xml(
        r#"<MediaContainer><Command commandID="91" path="/player/timeline/poll" query="wait=1&amp;commandID=3" clientIdentifier="ctrl-off-10"/></MediaContainer>"#,
    );
    let _ = rig.pump(16, true, true, true, None);
    let _ = owned_srv.recv_poll();
    // Park the next proxy poll so we prove RemoteControl::Off does not block the main thread.
    let hold_poll = owned_srv.queue_poll_hold();
    let _ = owned_srv.recv_poll();

    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);
    ws_connected_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("ws connected");
    assert!(
        rig.owner.wait_pubsub_opened_for_test(Duration::from_secs(3)),
        "PubSub client finishes WebSocket handshake once connected"
    );
    // Give Session::drive a moment to park in wait(...) with 30s keepalive / 65s idle.
    std::thread::sleep(Duration::from_millis(30));

    let t0 = std::time::Instant::now();
    let off_out = rig.pump(16, false, true, true, None);
    let pump_elapsed = t0.elapsed();
    assert!(!off_out.active);
    assert!(
        pump_elapsed < Duration::from_millis(250),
        "RemoteControl::Off must not block on stalled WAN poll ({pump_elapsed:?})"
    );

    let (close_code, close_at) = ws_close_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("ws Going Away close");
    assert_eq!(close_code, 1001);
    let wake_latency = close_at.saturating_duration_since(t0);
    assert!(
        wake_latency < Duration::from_millis(50),
        "expected immediate outbox.wake() (<50ms), took {wake_latency:?}"
    );

    let disc = owned_srv.recv_response();
    assert!(disc.path.contains("commandID=91"), "{}", disc.path);
    let disc_xml = decode_proxy_form_field(&disc, "response");
    assert!(disc_xml.contains("disconnected=\"1\""), "{disc_xml}");

    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    let _ = hold_poll.send(());
    ws_handle.join().expect("ws join");
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite11_worker_epoch_discards_stale_proxy_and_pubsub_arrivals() {
    let _serial = plx_base::testlock::serial();
    if !plx_net::net::global_init() || !plx_net::net::curl_ready() {
        return;
    }
    plx_plex::plex::reset_servers_for_test();

    let srv_a = MockProxyServer::start();
    let srv_b = MockProxyServer::start();
    let sid_a = plx_plex::plex::register_for_test(
        "m-a-11",
        "127.0.0.1",
        i32::from(srv_a.port),
        "tok-a-11",
        "cid-11",
    );
    plx_plex::plex::describe_server(sid_a, "A11", "a11", plx_plex::plex::GrantEvidence::ours());
    plx_plex::plex::client_for(sid_a)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);

    let sid_b = plx_plex::plex::register_for_test(
        "m-b-11",
        "127.0.0.1",
        i32::from(srv_b.port),
        "tok-b-11",
        "cid-11",
    );
    plx_plex::plex::describe_server(sid_b, "B11", "b11", plx_plex::plex::GrantEvidence::ours());
    plx_plex::plex::client_for(sid_b)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(sid_a);

    let hold_a = srv_a.queue_poll_hold();
    let hold_b = srv_b.queue_poll_hold();

    let (ws_connected_tx, ws_connected_rx) = mpsc::channel();
    let (ws_url, ws_handle) = spawn_ws_mock(move |mut stream, mut parser| {
        let _ = ws_connected_tx.send(());
        while let Some(frame) = next_ws_frame(&mut stream, &mut parser) {
            if frame.opcode == plx_net::ws::Opcode::Close {
                break;
            }
        }
    });

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-epoch-11", "Epoch TV", Some(ws_url));
    let _ = srv_a.recv_poll();
    ws_connected_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("ws connected");

    let (stale_proxy_epoch, stale_pubsub_epoch) = match &rig.owner.resources {
        super::Resources::Live(live) => (live.proxy_epoch, live.pubsub_epoch),
        super::Resources::Disabled => panic!("expected live resources"),
    };

    // Rotate proxy target (sid_a -> sid_b) and PubSub URL BEFORE pumping, and inject
    // stale-epoch arrivals into proxy_rx / pubsub_rx so sync_remote_workers() must run
    // before draining on the same pump.
    plx_plex::plex::set_current(sid_b);
    if let super::Resources::Live(live) = &mut rig.owner.resources {
        live.cfg.pubsub_override_url = None;
        live.push_proxy_for_test(
            sid_a,
            stale_proxy_epoch,
            br#"<MediaContainer><Command commandID="111" path="/player/playback/play" query="commandID=1" clientIdentifier="ctrl-11"/></MediaContainer>"#.to_vec(),
        );
        live.push_pubsub_for_test(
            stale_pubsub_epoch,
            br#"<MediaContainer><Command commandID="112" path="/player/playback/pause" query="commandID=2" clientIdentifier="ctrl-11"/></MediaContainer>"#.to_vec(),
        );
    }

    let out1 = rig.pump(16, true, true, true, None);
    assert!(
        !out1.effects.iter().any(|e| matches!(
            e,
            CompanionEffect::Playback(PlaybackCommand::Play | PlaybackCommand::Pause)
        )),
        "stale-epoch arrivals must be discarded on the rotation pump: {:?}",
        out1.effects
    );
    let _ = srv_b.recv_poll();

    let current_proxy_epoch = match &rig.owner.resources {
        super::Resources::Live(live) => {
            assert!(live.proxy_epoch > stale_proxy_epoch);
            assert!(live.pubsub_epoch > stale_pubsub_epoch);
            live.push_proxy_for_test(
                sid_b,
                live.proxy_epoch,
                br#"<MediaContainer><Command commandID="113" path="/player/playback/stop" query="commandID=3" clientIdentifier="ctrl-11"/></MediaContainer>"#.to_vec(),
            );
            live.proxy_epoch
        }
        super::Resources::Disabled => panic!("expected live resources"),
    };
    let _ = current_proxy_epoch;

    let out2 = rig.pump(16, true, true, true, None);
    assert!(
        out2.effects
            .iter()
            .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Stop))),
        "current-epoch arrival must dispatch: {:?}",
        out2.effects
    );
    srv_a.assert_no_response(Duration::from_millis(80));
    let r113 = srv_b.recv_response();
    assert!(r113.path.contains("commandID=113"), "{}", r113.path);

    let _ = hold_a.send(());
    let _ = hold_b.send(());
    rig.tick = rig.tick.wrapping_add(16);
    rig.owner.shutdown(rig.tick);
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    ws_handle.join().expect("ws join");
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[cfg(feature = "devtriggers")]
#[test]
fn suite12_production_pubsub_stops_when_last_owned_pms_becomes_ineligible() {
    let _serial = plx_base::testlock::serial();
    if !plx_net::net::global_init() || !plx_net::net::curl_ready() {
        return;
    }
    let _session = plx_plex::plex::session::TempSession::new("pubsub-owned-gate");
    assert!(plx_plex::plex::session::update(|s| {
        let mut next = s.clone();
        next.client_id = "tv-gate-12".to_owned();
        next.account_token = "real-acct-tok-12".to_owned();
        next.user.id = 7;
        next.user.uuid = "u-admin-12".to_owned();
        next.user.plex_tv_token = None;
        next.home_users = vec![plx_plex::plex::session::HomeUserRef {
            id: 7,
            uuid: "u-admin-12".to_owned(),
            title: "Owner".to_owned(),
            thumb: String::new(),
            protected: false,
            admin: true,
            extensions: Default::default(),
        }];
        Some(next)
    }));
    plx_plex::plex::reset_servers_for_test();

    let (ws_connected_tx, ws_connected_rx) = mpsc::channel();
    let (ws_close_tx, ws_close_rx) = mpsc::channel();
    let (ws_url, ws_handle) = spawn_ws_mock(move |mut stream, mut parser| {
        let _ = ws_connected_tx.send(());
        while let Some(frame) = next_ws_frame(&mut stream, &mut parser) {
            if frame.opcode == plx_net::ws::Opcode::Close {
                let code = if frame.payload.len() >= 2 {
                    u16::from_be_bytes([frame.payload[0], frame.payload[1]])
                } else {
                    0
                };
                let _ = ws_close_tx.send(code);
                break;
            }
        }
    });
    let ws_base = ws_url
        .split("/sub/websockets/")
        .next()
        .expect("ws base")
        .to_owned();

    plx_base::devtrig::with_private_triggers(|| {
        let _pubsub = plx_base::devtrig::write_test_file("pubsub", &ws_base);

        // 1. Only a shared server exists -> production PubSub must NOT start.
        let shared_srv = MockProxyServer::start();
        let shared_sid = plx_plex::plex::register_for_test(
            "m-shared-12",
            "127.0.0.1",
            i32::from(shared_srv.port),
            "tok-shared-12",
            "tv-gate-12",
        );
        plx_plex::plex::describe_server(
            shared_sid,
            "Friend 12",
            "friend-12",
            plx_plex::plex::GrantEvidence::outside(),
        );
        plx_plex::plex::set_current(shared_sid);

        let (mut rig, _) = LoopbackRig::start_with_remote("tv-gate-12", "Gate TV", None);
        for _ in 0..8 {
            let _ = rig.pump(16, true, true, true, None);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            matches!(
                ws_connected_rx.recv_timeout(Duration::from_millis(80)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "PubSub must stay stopped without an eligible owned PMS"
        );
        shared_srv.assert_no_poll(Duration::from_millis(40));

        // 2. Register an owned non-ephemeral server -> PubSub connects.
        let owned_srv = MockProxyServer::start();
        let hold_owned = owned_srv.queue_poll_hold();
        let owned_sid = plx_plex::plex::register_for_test(
            "m-owned-12",
            "127.0.0.1",
            i32::from(owned_srv.port),
            "tok-owned-12",
            "tv-gate-12",
        );
        plx_plex::plex::describe_server(
            owned_sid,
            "Home 12",
            "home-12",
            plx_plex::plex::GrantEvidence::ours(),
        );
        plx_plex::plex::client_for(owned_sid)
            .unwrap()
            .set_link(plx_plex::plex::probe::Location::Local);
        plx_plex::plex::set_current(owned_sid);

        let _ = rig.pump(16, true, true, true, None);
        let _ = owned_srv.recv_poll();
        ws_connected_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("PubSub connects once owned PMS is eligible");
        assert!(
            rig.owner.wait_pubsub_opened_for_test(Duration::from_secs(3)),
            "PubSub client finishes WebSocket handshake once connected"
        );

        // 3. Last owned PMS loses ownership -> PubSub stops cleanly with 1001.
        plx_plex::plex::describe_server(
            owned_sid,
            "Demoted 12",
            "demoted-12",
            plx_plex::plex::GrantEvidence::outside(),
        );
        let _ = rig.pump(16, true, true, true, None);
        let close_code = ws_close_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("PubSub closes when last owned PMS becomes ineligible");
        assert_eq!(close_code, 1001);
        assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));

        let _ = hold_owned.send(());
        rig.tick = rig.tick.wrapping_add(16);
        rig.owner.shutdown(rig.tick);
        assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
        ws_handle.join().expect("ws join");
        drop(rig.owner);
    });
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite13_proxy_reply_queue_retains_disconnect_when_inflight_saturated() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let owned_srv = MockProxyServer::start();
    let hold_poll = owned_srv.queue_poll_hold();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-q-13",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-q-13",
        "cid-13",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 13",
        "home-13",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-q-13", "Queue TV", None);
    let _ = owned_srv.recv_poll();

    let origin_epoch = match &rig.owner.resources {
        super::Resources::Live(live) => {
            // Park 1 wait=1 proxy waiter (commandID="999") that will emit is_disconnect=true on teardown.
            live.push_proxy_for_test(
                owned_sid,
                live.proxy_epoch,
                br#"<MediaContainer><Command commandID="999" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-13"/></MediaContainer>"#.to_vec(),
            );
            live.proxy_epoch
        }
        super::Resources::Disabled => panic!("expected live resources"),
    };
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    // Saturate all 8 proxy_reply_inflight slots AND all 8 disconnect_reply_inflight slots.
    let inflight_guards: Vec<_> = (0..super::MAX_PROXY_REPLY_INFLIGHT)
        .map(|_| {
            super::InflightGuard::try_acquire(
                &rig.owner.proxy_reply_inflight,
                super::MAX_PROXY_REPLY_INFLIGHT,
                None,
            )
            .expect("acquire inflight slot")
        })
        .collect();
    let disconnect_guards: Vec<_> = (0..super::MAX_DISCONNECT_REPLY_INFLIGHT)
        .map(|_| {
            super::InflightGuard::try_acquire(
                &rig.owner.disconnect_reply_inflight,
                super::MAX_DISCONNECT_REPLY_INFLIGHT,
                None,
            )
            .expect("acquire disconnect inflight slot")
        })
        .collect();

    // Fill pending_proxy_replies to MAX_PENDING_PROXY_REPLIES (64) with ordinary !is_disconnect replies.
    let owned_grant = plx_plex::plex::client_for(owned_sid).unwrap().grant_epoch();
    let mut overflow_fx: Vec<CompanionEffect> = (0..super::MAX_PENDING_PROXY_REPLIES)
        .map(|i| CompanionEffect::ProxyReply {
            origin_sid: owned_sid,
            origin_epoch,
            origin_grant: owned_grant,
            is_disconnect: false,
            proxy_cmd_id: Some(format!("ord-{i}")),
            client_id: Some("ctrl-13".to_owned()),
            reply: super::HttpResponse {
                status: 200,
                reason: "OK",
                content_type: "application/xml; charset=utf-8",
                client_identifier: "tv-q-13".to_owned(),
                cors_origin: None,
                cors_preflight: false,
                body: b"<MediaContainer commandID=\"1\"/>".to_vec(),
            },
        })
        .collect();
    let _ = rig.owner.execute_io_effects(&mut overflow_fx);
    assert_eq!(
        rig.owner.pending_proxy_replies.len(),
        super::MAX_PENDING_PROXY_REPLIES
    );

    // Trigger RemoteControl::Off -> StopListeners drops ordinary replies, retains disconnected="1" (999)
    // because disconnect_reply_inflight is saturated.
    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    assert_eq!(rig.owner.pending_proxy_replies.len(), 1);
    assert!(
        rig.owner.pending_proxy_replies[0].is_disconnect
            && rig.owner.pending_proxy_replies[0].proxy_cmd_id == "999"
    );
    owned_srv.assert_no_response(Duration::from_millis(60));

    // Free ONLY disconnect_reply_inflight while proxy_reply_inflight stays saturated, then drive
    // a normal pump() with Remote Control Off -> disconnected="1" for 999 drains onto the
    // dedicated disconnect pool and reaches PMS.
    drop(disconnect_guards);
    let _ = rig.pump(16, false, true, true, None);
    assert!(rig.owner.pending_proxy_replies.is_empty());
    let disc = owned_srv.recv_response();
    assert!(disc.path.contains("commandID=999"), "{}", disc.path);
    let disc_xml = decode_proxy_form_field(&disc, "response");
    assert!(disc_xml.contains("disconnected=\"1\""), "{disc_xml}");
    drop(inflight_guards);

    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    let _ = hold_poll.send(());
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite14_remote_spawn_failure_respects_backoff_before_retrying() {
    let _serial = plx_base::testlock::serial();
    if !plx_net::net::global_init() || !plx_net::net::curl_ready() {
        return;
    }
    plx_plex::plex::reset_servers_for_test();

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-backoff-14", "Backoff TV", None);
    assert_eq!(rig.owner.remote_spawn_attempts_for_test(), 0);
    assert_eq!(rig.owner.has_remote_workers_for_test(), (false, false));

    let owned_srv = MockProxyServer::start();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-owned-14",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-14",
        "cid-14",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 14",
        "home-14",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);
    let hold_poll = owned_srv.queue_poll_hold();

    let closed_ws_port = TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral ws port")
        .local_addr()
        .expect("ws local_addr")
        .port();
    let ws_url = format!("ws://127.0.0.1:{closed_ws_port}/pubsub");

    // Inject spawn failure before enabling proxy + pubsub targets.
    rig.owner.set_fail_remote_spawns_for_test(true);
    rig.owner.set_pubsub_override_for_test(Some(ws_url));

    // Initial pump attempts proxy + pubsub once each (2 attempts), both fail -> backoff armed (1000 ms).
    let _ = rig.pump(16, true, true, true, None);
    assert_eq!(rig.owner.remote_spawn_attempts_for_test(), 2);
    assert_eq!(rig.owner.has_remote_workers_for_test(), (false, false));

    // Intermediate frames before 1000 ms (including a server_facts_gen bump for the same server)
    // must NOT retry spawn every frame, even after fail_remote_spawns is cleared.
    rig.owner.set_fail_remote_spawns_for_test(false);
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 14 Renamed",
        "home-14",
        plx_plex::plex::GrantEvidence::ours(),
    );
    for _ in 0..10 {
        let _ = rig.pump(80, true, true, true, None);
    }
    assert_eq!(rig.owner.remote_spawn_attempts_for_test(), 2);
    assert_eq!(rig.owner.has_remote_workers_for_test(), (false, false));

    // Advance past 1000 ms backoff window -> both proxy and pubsub retry once and spawn.
    let _ = rig.pump(250, true, true, true, None);
    assert_eq!(rig.owner.remote_spawn_attempts_for_test(), 4);
    assert_eq!(rig.owner.has_remote_workers_for_test(), (true, true));

    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    let _ = hold_poll.send(());
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite15_exited_remote_worker_clears_handle_and_respawns_after_backoff() {
    let _serial = plx_base::testlock::serial();
    if !plx_net::net::global_init() || !plx_net::net::curl_ready() {
        return;
    }
    plx_plex::plex::reset_servers_for_test();

    let owned_srv = MockProxyServer::start();
    let hold_poll1 = owned_srv.queue_poll_hold();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-owned-15",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-15",
        "cid-15",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 15",
        "home-15",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let closed_ws_port = TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral ws port")
        .local_addr()
        .expect("ws local_addr")
        .port();
    let ws_url = format!("ws://127.0.0.1:{closed_ws_port}/pubsub");

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-exit-15", "Exit TV", Some(ws_url));
    let _ = owned_srv.recv_poll();
    assert_eq!(rig.owner.has_remote_workers_for_test(), (true, true));
    let attempts_before = rig.owner.remote_spawn_attempts_for_test();

    // Stop the underlying worker threads cleanly without going through cancel_proxy_worker /
    // cancel_pubsub_worker so both LiveNet handles remain populated with exited_flag == true.
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.proxy.as_ref().expect("live proxy").cancel();
        live.pubsub.as_ref().expect("live pubsub").cancel();
    }
    let _ = hold_poll1.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    assert_eq!(rig.owner.has_remote_workers_for_test(), (true, true));

    let hold_poll2 = owned_srv.queue_poll_hold();
    // Next pump detects exited_flag == true, clears dead handles, and arms 1s backoff.
    let _ = rig.pump(16, true, true, true, None);
    assert_eq!(rig.owner.has_remote_workers_for_test(), (false, false));
    assert_eq!(rig.owner.remote_spawn_attempts_for_test(), attempts_before);

    // Before 1000 ms expires, dead targets do not respawn on every frame.
    for _ in 0..10 {
        let _ = rig.pump(80, true, true, true, None);
    }
    assert_eq!(rig.owner.has_remote_workers_for_test(), (false, false));
    assert_eq!(rig.owner.remote_spawn_attempts_for_test(), attempts_before);

    // After 1000 ms backoff elapses, both workers respawn and proxy polls again.
    let _ = rig.pump(250, true, true, true, None);
    assert_eq!(rig.owner.has_remote_workers_for_test(), (true, true));
    assert_eq!(
        rig.owner.remote_spawn_attempts_for_test(),
        attempts_before + 2
    );
    let _ = owned_srv.recv_poll();

    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    let _ = hold_poll2.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite16_try_spawn_proxy_reply_refusal_preserves_pending_and_releases_slot() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let sid = plx_plex::plex::register_for_test("m-refuse-16", "127.0.0.1", 32400, "tok-16", "cid-16");
    let client = plx_plex::plex::client_for(sid).expect("client");
    let inflight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let pending = super::PendingProxyReply {
        is_disconnect: true,
        origin_sid: sid,
        origin_grant_epoch: client.grant_epoch(),
        proxy_cmd_id: "cmd-refuse-16".to_owned(),
        reply: super::HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-refuse-16".to_owned(),
            cors_origin: None,
            cors_preflight: false,
            body: b"<MediaContainer commandID=\"1\"/>".to_vec(),
        },
        cancel: Arc::new(AtomicBool::new(false)),
    };

    let res = super::try_spawn_proxy_reply_with(
        Arc::clone(&inflight),
        super::MAX_DISCONNECT_REPLY_INFLIGHT,
        None,
        None,
        None,
        pending,
        |_| false,
    );
    let returned = match res {
        Ok(()) => panic!("expected spawn refusal to return PendingProxyReply"),
        Err(returned) => returned,
    };
    assert_eq!(returned.proxy_cmd_id, "cmd-refuse-16");
    assert!(returned.is_disconnect);
    assert_eq!(inflight.load(Ordering::Acquire), 0);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite17_remote_backpressure_reserves_batch_capacity_without_dropping_envelope() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let owned_srv = MockProxyServer::start();
    let hold_poll = owned_srv.queue_poll_hold();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-bp-17",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-17",
        "cid-17",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 17",
        "home-17",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-bp-17", "Backpressure TV", None);
    let _ = owned_srv.recv_poll();

    let (origin_epoch, pubsub_epoch) = match &rig.owner.resources {
        super::Resources::Live(live) => (live.proxy_epoch, live.pubsub_epoch),
        super::Resources::Disabled => panic!("expected live resources"),
    };

    // Park 16 LAN HTTP wait=1 long-poll waiters (proxy_waiter_count == 0, active_waiter_count == 16)
    // to prove LAN waiters do NOT shrink PMS proxy or PubSub admission headroom.
    let lan_waiters: Vec<_> = (0..16)
        .map(|i| {
            let mut s = connect_http(rig.http_port());
            let req = format!(
                "GET /player/timeline/poll?wait=1&commandID=1 HTTP/1.1\r\n\
                 X-Plex-Client-Identifier: lan-bp-{i}\r\n\r\n"
            );
            s.write_all(req.as_bytes()).expect("write lan waiter");
            s
        })
        .collect();
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 16);
    assert_eq!(rig.owner.machine.proxy_waiter_count(), 0);

    // Saturate proxy_reply_inflight and queue exactly 48 pending replies so
    // 48 + MAX_PROXY_COMMANDS (16) + proxy_waiter_count (0) == MAX_PENDING_PROXY_REPLIES (64).
    let inflight_guards: Vec<_> = (0..super::MAX_PROXY_REPLY_INFLIGHT)
        .map(|_| {
            super::InflightGuard::try_acquire(
                &rig.owner.proxy_reply_inflight,
                super::MAX_PROXY_REPLY_INFLIGHT,
                None,
            )
            .expect("acquire inflight slot")
        })
        .collect();
    let tight_threshold = super::MAX_PENDING_PROXY_REPLIES - super::MAX_PROXY_COMMANDS;
    let tight_grant = plx_plex::plex::client_for(owned_sid).unwrap().grant_epoch();
    let mut fill_fx: Vec<CompanionEffect> = (0..tight_threshold)
        .map(|i| CompanionEffect::ProxyReply {
            origin_sid: owned_sid,
            origin_epoch,
            origin_grant: tight_grant,
            is_disconnect: false,
            proxy_cmd_id: Some(format!("bp-{i}")),
            client_id: Some("ctrl-17".to_owned()),
            reply: super::HttpResponse {
                status: 200,
                reason: "OK",
                content_type: "application/xml; charset=utf-8",
                client_identifier: "tv-bp-17".to_owned(),
                cors_origin: None,
                cors_preflight: false,
                body: b"<MediaContainer commandID=\"1\"/>".to_vec(),
            },
        })
        .collect();
    let _ = rig.owner.execute_io_effects(&mut fill_fx);
    assert_eq!(rig.owner.pending_proxy_replies.len(), tight_threshold);

    // Queue a full 16-command proxy batch followed by a second reply-producing proxy envelope.
    let mut batch_xml = String::from("<MediaContainer>");
    for i in 0..super::MAX_PROXY_COMMANDS {
        batch_xml.push_str(&format!(
            r#"<Command commandID="{}" path="/player/timeline/poll" query="wait=0&amp;commandID=1" clientIdentifier="ctrl-17"/>"#,
            1700 + i
        ));
    }
    batch_xml.push_str("</MediaContainer>");
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_proxy_for_test(owned_sid, origin_epoch, batch_xml.into_bytes());
        live.push_proxy_for_test(
            owned_sid,
            origin_epoch,
            br#"<MediaContainer><Command commandID="1799" path="/player/playback/play" query="commandID=2" clientIdentifier="ctrl-17"/></MediaContainer>"#.to_vec(),
        );
    }

    // Pump ONCE: first 16-command batch is admitted and fills pending_proxy_replies to 64;
    // second proxy envelope stays queued in proxy_rx (no Play effect, no reply yet).
    let paused = rig.pump(16, true, true, true, None);
    assert_eq!(
        rig.owner.pending_proxy_replies.len(),
        super::MAX_PENDING_PROXY_REPLIES
    );
    assert!(
        !paused
            .effects
            .iter()
            .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Play))),
        "second backpressured proxy envelope must stay queued in proxy_rx: {:?}",
        paused.effects
    );
    owned_srv.assert_no_response(Duration::from_millis(40));

    // PubSub arrives via independent pubsub_rx and is NOT blocked by full PMS reply queue
    // or parked LAN HTTP waiters (proxy_waiter_count == 0).
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_pubsub_for_test(
            pubsub_epoch,
            br#"<MediaContainer><Command commandID="1800" path="/player/playback/pause" query="commandID=3" clientIdentifier="ctrl-ws-17"/></MediaContainer>"#.to_vec(),
        );
    }
    let pubsub_out = rig.pump(16, true, true, true, None);
    assert!(
        pubsub_out
            .effects
            .iter()
            .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Pause))),
        "expected PubSub command to admit without waiting for PMS reply headroom: {:?}",
        pubsub_out.effects
    );
    owned_srv.assert_no_response(Duration::from_millis(40));

    // Clear queued replies & guards -> next pump admits commandID=1799 and its reply reaches PMS.
    rig.owner.pending_proxy_replies.clear();
    drop(inflight_guards);
    let resumed = rig.pump(16, true, true, true, None);
    assert!(
        resumed
            .effects
            .iter()
            .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Play))),
        "expected queued proxy envelope to drain once capacity returned: {:?}",
        resumed.effects
    );
    let r1799 = owned_srv.recv_response();
    assert!(r1799.path.contains("commandID=1799"), "{}", r1799.path);

    drop(lan_waiters);
    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    let _ = hold_poll.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite18_remote_drain_preserves_arrival_order_across_proxy_and_pubsub() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let owned_srv = MockProxyServer::start();
    let hold_poll = owned_srv.queue_poll_hold();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-ord-18",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-18",
        "cid-18",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 18",
        "home-18",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-ord-18", "Order TV", None);
    let _ = owned_srv.recv_poll();

    let (origin_epoch, pubsub_epoch) = match &rig.owner.resources {
        super::Resources::Live(live) => (live.proxy_epoch, live.pubsub_epoch),
        super::Resources::Disabled => panic!("expected live resources"),
    };

    // 1. Proxy arrives first (Play), then PubSub arrives second (Pause) -> dispatch [Play, Pause].
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_proxy_for_test(
            owned_sid,
            origin_epoch,
            br#"<MediaContainer><Command commandID="181" path="/player/playback/play" query="commandID=1" clientIdentifier="ctrl-18"/></MediaContainer>"#.to_vec(),
        );
        live.push_pubsub_for_test(
            pubsub_epoch,
            br#"<MediaContainer><Command commandID="182" path="/player/playback/pause" query="commandID=2" clientIdentifier="ctrl-ws-18"/></MediaContainer>"#.to_vec(),
        );
    }
    let out1 = rig.pump(16, true, true, true, None);
    let cmds1: Vec<_> = out1
        .effects
        .iter()
        .filter_map(|e| match e {
            CompanionEffect::Playback(cmd) => Some(cmd.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(cmds1, vec![PlaybackCommand::Play, PlaybackCommand::Pause]);
    let r181 = owned_srv.recv_response();
    assert!(r181.path.contains("commandID=181"), "{}", r181.path);

    // 2. PubSub arrives first (Play), then Proxy arrives second (Pause) -> dispatch [Play, Pause].
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_pubsub_for_test(
            pubsub_epoch,
            br#"<MediaContainer><Command commandID="183" path="/player/playback/play" query="commandID=3" clientIdentifier="ctrl-ws-18"/></MediaContainer>"#.to_vec(),
        );
        live.push_proxy_for_test(
            owned_sid,
            origin_epoch,
            br#"<MediaContainer><Command commandID="184" path="/player/playback/pause" query="commandID=4" clientIdentifier="ctrl-18"/></MediaContainer>"#.to_vec(),
        );
    }
    let out2 = rig.pump(16, true, true, true, None);
    let cmds2: Vec<_> = out2
        .effects
        .iter()
        .filter_map(|e| match e {
            CompanionEffect::Playback(cmd) => Some(cmd.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(cmds2, vec![PlaybackCommand::Play, PlaybackCommand::Pause]);
    let r184 = owned_srv.recv_response();
    assert!(r184.path.contains("commandID=184"), "{}", r184.path);

    // 3. Blocked proxy headroom: earlier proxy Stop stays held while later PubSub Play bypasses.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while rig.owner.proxy_reply_inflight.load(Ordering::Acquire) != 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for previous proxy reply worker to drop inflight guard"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let inflight_guards: Vec<_> = (0..super::MAX_PROXY_REPLY_INFLIGHT)
        .map(|_| {
            super::InflightGuard::try_acquire(
                &rig.owner.proxy_reply_inflight,
                super::MAX_PROXY_REPLY_INFLIGHT,
                None,
            )
            .expect("acquire inflight slot")
        })
        .collect();
    let over_threshold = super::MAX_PENDING_PROXY_REPLIES - super::MAX_PROXY_COMMANDS + 1;
    let ord_grant = plx_plex::plex::client_for(owned_sid).unwrap().grant_epoch();
    let mut fill_fx: Vec<CompanionEffect> = (0..over_threshold)
        .map(|i| CompanionEffect::ProxyReply {
            origin_sid: owned_sid,
            origin_epoch,
            origin_grant: ord_grant,
            is_disconnect: false,
            proxy_cmd_id: Some(format!("ord18-{i}")),
            client_id: Some("ctrl-18".to_owned()),
            reply: super::HttpResponse {
                status: 200,
                reason: "OK",
                content_type: "application/xml; charset=utf-8",
                client_identifier: "tv-ord-18".to_owned(),
                cors_origin: None,
                cors_preflight: false,
                body: b"<MediaContainer commandID=\"1\"/>".to_vec(),
            },
        })
        .collect();
    let _ = rig.owner.execute_io_effects(&mut fill_fx);
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_proxy_for_test(
            owned_sid,
            origin_epoch,
            br#"<MediaContainer><Command commandID="185" path="/player/playback/stop" query="commandID=5" clientIdentifier="ctrl-18"/></MediaContainer>"#.to_vec(),
        );
        live.push_pubsub_for_test(
            pubsub_epoch,
            br#"<MediaContainer><Command commandID="186" path="/player/playback/play" query="commandID=6" clientIdentifier="ctrl-ws-18"/></MediaContainer>"#.to_vec(),
        );
    }
    let out3 = rig.pump(16, true, true, true, None);
    let cmds3: Vec<_> = out3
        .effects
        .iter()
        .filter_map(|e| match e {
            CompanionEffect::Playback(cmd) => Some(cmd.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(cmds3, vec![PlaybackCommand::Play]);

    rig.owner.pending_proxy_replies.clear();
    drop(inflight_guards);
    let out4 = rig.pump(16, true, true, true, None);
    let cmds4: Vec<_> = out4
        .effects
        .iter()
        .filter_map(|e| match e {
            CompanionEffect::Playback(cmd) => Some(cmd.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(cmds4, vec![PlaybackCommand::Stop]);
    let r185 = owned_srv.recv_response();
    assert!(r185.path.contains("commandID=185"), "{}", r185.path);

    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    let _ = hold_poll.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite19_ownership_recheck_drops_downgraded_shared_replies_and_keeps_other_owned() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let srv_a = MockProxyServer::start();
    let srv_b = MockProxyServer::start();
    let srv_c = MockProxyServer::start();
    let hold_a = srv_a.queue_poll_hold();
    let hold_b = srv_b.queue_poll_hold();
    let hold_c = srv_c.queue_poll_hold();

    let sid_a = plx_plex::plex::register_for_test("m-own-a-19", "127.0.0.1", i32::from(srv_a.port), "tok-a-19", "cid-19");
    plx_plex::plex::describe_server(sid_a, "Owned A", "own-a-19", plx_plex::plex::GrantEvidence::ours());
    plx_plex::plex::client_for(sid_a)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);

    let sid_b = plx_plex::plex::register_for_test("m-own-b-19", "127.0.0.1", i32::from(srv_b.port), "tok-b-19", "cid-19");
    plx_plex::plex::describe_server(sid_b, "Owned B", "own-b-19", plx_plex::plex::GrantEvidence::ours());
    plx_plex::plex::client_for(sid_b)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);

    let sid_c = plx_plex::plex::register_for_test("m-own-c-19", "127.0.0.1", i32::from(srv_c.port), "tok-c-19", "cid-19");
    plx_plex::plex::describe_server(sid_c, "Owned C", "own-c-19", plx_plex::plex::GrantEvidence::ours());
    plx_plex::plex::client_for(sid_c)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(sid_a);

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-own-19", "Owner TV", None);
    let _ = srv_a.recv_poll();

    // Park wait=1 polls from sid_a (191) and sid_b (192), then switch current to sid_c.
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_proxy_for_test(
            sid_a,
            live.proxy_epoch,
            br#"<MediaContainer><Command commandID="191" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-a-19"/></MediaContainer>"#.to_vec(),
        );
    }
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    plx_plex::plex::set_current(sid_b);
    let _ = rig.pump(16, true, true, true, None);
    let _ = srv_b.recv_poll();
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_proxy_for_test(
            sid_b,
            live.proxy_epoch,
            br#"<MediaContainer><Command commandID="192" path="/player/timeline/poll" query="wait=1&amp;commandID=2" clientIdentifier="ctrl-b-19"/></MediaContainer>"#.to_vec(),
        );
    }
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 2);

    plx_plex::plex::set_current(sid_c);
    let _ = rig.pump(16, true, true, true, None);
    let _ = srv_c.recv_poll();

    // Downgrade sid_a to shared while sid_b remains owned (non-current), then wake both waiters.
    plx_plex::plex::describe_server(
        sid_a,
        "Shared A",
        "own-a-19",
        plx_plex::plex::GrantEvidence::outside(),
    );
    let _ = rig.pump(16, true, true, true, Some(playing_timeline("55", 1_000)));
    srv_a.assert_no_response(Duration::from_millis(80));
    let r192 = srv_b.recv_response();
    assert!(r192.path.contains("commandID=192"), "{}", r192.path);

    // Wait for sid_b worker to release inflight slot, then saturate proxy_reply_inflight, queue
    // a reply for sid_b, downgrade sid_b to shared while queued, and verify drain drops it.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while rig.owner.proxy_reply_inflight.load(Ordering::Acquire) != 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let inflight_guards: Vec<_> = (0..super::MAX_PROXY_REPLY_INFLIGHT)
        .map(|_| {
            super::InflightGuard::try_acquire(
                &rig.owner.proxy_reply_inflight,
                super::MAX_PROXY_REPLY_INFLIGHT,
                None,
            )
            .expect("acquire inflight slot")
        })
        .collect();
    let origin_epoch = match &rig.owner.resources {
        super::Resources::Live(live) => live.proxy_epoch,
        super::Resources::Disabled => panic!("expected live resources"),
    };
    let mut queued_fx = vec![CompanionEffect::ProxyReply {
        origin_sid: sid_b,
        origin_epoch,
        origin_grant: plx_plex::plex::client_for(sid_b).unwrap().grant_epoch(),
        is_disconnect: false,
        proxy_cmd_id: Some("193".to_owned()),
        client_id: Some("ctrl-b-19".to_owned()),
        reply: super::HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-own-19".to_owned(),
            cors_origin: None,
            cors_preflight: false,
            body: b"<MediaContainer commandID=\"2\"/>".to_vec(),
        },
    }];
    let _ = rig.owner.execute_io_effects(&mut queued_fx);
    assert_eq!(rig.owner.pending_proxy_replies.len(), 1);

    plx_plex::plex::describe_server(
        sid_b,
        "Shared B",
        "own-b-19",
        plx_plex::plex::GrantEvidence::outside(),
    );
    drop(inflight_guards);
    let _ = rig.pump(16, true, true, true, None);
    assert!(rig.owner.pending_proxy_replies.is_empty());
    srv_b.assert_no_response(Duration::from_millis(80));

    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    let _ = hold_a.send(());
    let _ = hold_b.send(());
    let _ = hold_c.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite20_shutdown_drains_more_than_eight_disconnect_replies() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let owned_srv = MockProxyServer::start();
    let hold_poll = owned_srv.queue_poll_hold();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-sd-20",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-20",
        "cid-20",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 20",
        "home-20",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-sd-20", "Shutdown TV", None);
    let _ = owned_srv.recv_poll();

    let origin_epoch = match &rig.owner.resources {
        super::Resources::Live(live) => live.proxy_epoch,
        super::Resources::Disabled => panic!("expected live resources"),
    };
    let count = super::MAX_DISCONNECT_REPLY_INFLIGHT + 2; // 10 (> 8)
    for i in 0..count {
        if let super::Resources::Live(live) = &rig.owner.resources {
            live.push_proxy_for_test(
                owned_sid,
                origin_epoch,
                format!(
                    r#"<MediaContainer><Command commandID="{}" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-sd-{i}"/></MediaContainer>"#,
                    2000 + i
                )
                .into_bytes(),
            );
        }
    }
    rig.pump_until(16, 200, |o| o.active_waiter_count() == count);

    rig.tick = rig.tick.wrapping_add(16);
    rig.owner.shutdown(rig.tick);
    assert!(rig.owner.pending_proxy_replies.is_empty());

    let mut seen_ids = Vec::new();
    for _ in 0..count {
        let resp = owned_srv.recv_response();
        let resp_xml = decode_proxy_form_field(&resp, "response");
        assert!(resp_xml.contains("disconnected=\"1\""), "{resp_xml}");
        seen_ids.push(resp.path);
    }
    for i in 0..count {
        let needle = format!("commandID={}", 2000 + i);
        assert!(
            seen_ids.iter().any(|p| p.contains(&needle)),
            "missing {needle} in {seen_ids:?}"
        );
    }

    let _ = hold_poll.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite21_proxy_reply_resolves_live_client_and_drops_on_grant_epoch_change() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let srv_old = MockProxyServer::start();
    let srv_new = MockProxyServer::start();
    let hold_old = srv_old.queue_poll_hold();
    let hold_new = srv_new.queue_poll_hold();

    let sid = plx_plex::plex::register_for_test(
        "m-grant-21",
        "127.0.0.1",
        i32::from(srv_old.port),
        "tok-old-21",
        "cid-21",
    );
    plx_plex::plex::describe_server(
        sid,
        "Grant 21",
        "grant-21",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(sid);
    let g0 = plx_plex::plex::client_for(sid).unwrap().grant_epoch();

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-grant-21", "Grant TV", None);
    let _ = srv_old.recv_poll();

    let origin_epoch = match &rig.owner.resources {
        super::Resources::Live(live) => live.proxy_epoch,
        super::Resources::Disabled => panic!("expected live resources"),
    };

    // 1. Queue reply while pointing to srv_old, then live-repoint same server to srv_new
    //    (grant_epoch stays equal to g0, Client instance changes): drain sends to srv_new.
    let inflight_guards: Vec<_> = (0..super::MAX_PROXY_REPLY_INFLIGHT)
        .map(|_| {
            super::InflightGuard::try_acquire(
                &rig.owner.proxy_reply_inflight,
                super::MAX_PROXY_REPLY_INFLIGHT,
                None,
            )
            .expect("acquire inflight slot")
        })
        .collect();
    let mut fx1 = vec![CompanionEffect::ProxyReply {
        origin_sid: sid,
        origin_epoch,
        origin_grant: g0,
        is_disconnect: false,
        proxy_cmd_id: Some("210".to_owned()),
        client_id: Some("ctrl-21".to_owned()),
        reply: super::HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-grant-21".to_owned(),
            cors_origin: None,
            cors_preflight: false,
            body: b"<MediaContainer commandID=\"1\"/>".to_vec(),
        },
    }];
    let _ = rig.owner.execute_io_effects(&mut fx1);
    assert_eq!(rig.owner.pending_proxy_replies.len(), 1);

    let sid_repoint = plx_plex::plex::register_for_test(
        "m-grant-21",
        "127.0.0.1",
        i32::from(srv_new.port),
        "tok-new-21",
        "cid-21",
    );
    assert_eq!(sid_repoint, sid);
    assert_eq!(plx_plex::plex::client_for(sid).unwrap().grant_epoch(), g0);

    drop(inflight_guards);
    let _ = rig.pump(16, true, true, true, None);
    assert!(rig.owner.pending_proxy_replies.is_empty());
    srv_old.assert_no_response(Duration::from_millis(60));
    let r210 = srv_new.recv_response();
    assert!(r210.path.contains("commandID=210"), "{}", r210.path);

    // 2. Queue reply at g0, then revoke_for_profile_switch + re-grant (grant_epoch != g0):
    //    drain drops the stale-grant reply rather than sending under the new grant.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while rig.owner.proxy_reply_inflight.load(Ordering::Acquire) != 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let inflight_guards2: Vec<_> = (0..super::MAX_PROXY_REPLY_INFLIGHT)
        .map(|_| {
            super::InflightGuard::try_acquire(
                &rig.owner.proxy_reply_inflight,
                super::MAX_PROXY_REPLY_INFLIGHT,
                None,
            )
            .expect("acquire inflight slot")
        })
        .collect();
    let mut fx2 = vec![CompanionEffect::ProxyReply {
        origin_sid: sid,
        origin_epoch,
        origin_grant: g0,
        is_disconnect: false,
        proxy_cmd_id: Some("211".to_owned()),
        client_id: Some("ctrl-21".to_owned()),
        reply: super::HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-grant-21".to_owned(),
            cors_origin: None,
            cors_preflight: false,
            body: b"<MediaContainer commandID=\"2\"/>".to_vec(),
        },
    }];
    let _ = rig.owner.execute_io_effects(&mut fx2);
    assert_eq!(rig.owner.pending_proxy_replies.len(), 1);

    plx_plex::plex::revoke_for_profile_switch();
    let sid_new_grant = plx_plex::plex::register_for_test(
        "m-grant-21",
        "127.0.0.1",
        i32::from(srv_new.port),
        "tok-prof2-21",
        "cid-21",
    );
    assert_eq!(sid_new_grant, sid);
    plx_plex::plex::describe_server(
        sid,
        "Grant 21 Profile 2",
        "grant-21",
        plx_plex::plex::GrantEvidence::ours(),
    );
    assert_ne!(plx_plex::plex::client_for(sid).unwrap().grant_epoch(), g0);

    drop(inflight_guards2);
    let _ = rig.pump(16, true, true, true, None);
    assert!(rig.owner.pending_proxy_replies.is_empty());
    srv_new.assert_no_response(Duration::from_millis(80));

    // 3. Accepted reply worker pauses right before client lookup / send_proxy_response while
    //    revoke_for_profile_switch + re-grant moves grant_epoch: resumed worker must NOT POST,
    //    whereas a same-grant live-repointed control DOES POST.
    let g1 = plx_plex::plex::client_for(sid).unwrap().grant_epoch();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    rig.owner.set_reply_worker_hook_for_test(Some(Arc::new(move || {
        let _ = entered_tx.send(());
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3));
    })));

    let mut fx3 = vec![CompanionEffect::ProxyReply {
        origin_sid: sid,
        origin_epoch,
        origin_grant: g1,
        is_disconnect: false,
        proxy_cmd_id: Some("212".to_owned()),
        client_id: Some("ctrl-21".to_owned()),
        reply: super::HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-grant-21".to_owned(),
            cors_origin: None,
            cors_preflight: false,
            body: b"<MediaContainer commandID=\"3\"/>".to_vec(),
        },
    }];
    let _ = rig.owner.execute_io_effects(&mut fx3);
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker entered pause hook for 212");

    plx_plex::plex::revoke_for_profile_switch();
    let _ = plx_plex::plex::register_for_test(
        "m-grant-21",
        "127.0.0.1",
        i32::from(srv_new.port),
        "tok-prof3-21",
        "cid-21",
    );
    plx_plex::plex::describe_server(
        sid,
        "Grant 21 Profile 3",
        "grant-21",
        plx_plex::plex::GrantEvidence::ours(),
    );
    let g2 = plx_plex::plex::client_for(sid).unwrap().grant_epoch();
    assert_ne!(g2, g1);

    let _ = release_tx.send(());
    let deadline3 = std::time::Instant::now() + Duration::from_secs(2);
    while rig.owner.proxy_reply_inflight.load(Ordering::Acquire) != 0 {
        assert!(std::time::Instant::now() < deadline3);
        std::thread::sleep(Duration::from_millis(5));
    }
    srv_new.assert_no_response(Duration::from_millis(80));

    // Control at g2: worker pauses, same-grant live repoint preserves g2, resumed worker sends POST.
    let (ctrl_entered_tx, ctrl_entered_rx) = mpsc::channel();
    let (ctrl_release_tx, ctrl_release_rx) = mpsc::channel();
    let ctrl_release_rx = Arc::new(std::sync::Mutex::new(ctrl_release_rx));
    rig.owner.set_reply_worker_hook_for_test(Some(Arc::new(move || {
        let _ = ctrl_entered_tx.send(());
        let _ = ctrl_release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3));
    })));
    let mut fx4 = vec![CompanionEffect::ProxyReply {
        origin_sid: sid,
        origin_epoch,
        origin_grant: g2,
        is_disconnect: false,
        proxy_cmd_id: Some("213".to_owned()),
        client_id: Some("ctrl-21".to_owned()),
        reply: super::HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-grant-21".to_owned(),
            cors_origin: None,
            cors_preflight: false,
            body: b"<MediaContainer commandID=\"4\"/>".to_vec(),
        },
    }];
    let _ = rig.owner.execute_io_effects(&mut fx4);
    ctrl_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker entered pause hook for 213");

    let _ = plx_plex::plex::register_for_test(
        "m-grant-21",
        "127.0.0.1",
        i32::from(srv_new.port),
        "tok-prof3-repoint-21",
        "cid-21",
    );
    assert_eq!(plx_plex::plex::client_for(sid).unwrap().grant_epoch(), g2);

    let _ = ctrl_release_tx.send(());
    let r213 = srv_new.recv_response();
    assert!(r213.path.contains("commandID=213"), "{}", r213.path);
    rig.owner.set_reply_worker_hook_for_test(None);

    // 4. Adapter pass-through race: worker pauses *after* grant_epoch check and *before*
    //    send_proxy_response snapshots the token; revoke+regrant in between -> 0 POSTs,
    //    whereas same-grant control delivers POST.
    let deadline4 = std::time::Instant::now() + Duration::from_secs(2);
    while rig.owner.proxy_reply_inflight.load(Ordering::Acquire) != 0 {
        assert!(std::time::Instant::now() < deadline4);
        std::thread::sleep(Duration::from_millis(5));
    }
    let (pre_entered_tx, pre_entered_rx) = mpsc::channel();
    let (pre_release_tx, pre_release_rx) = mpsc::channel();
    let pre_release_rx = Arc::new(std::sync::Mutex::new(pre_release_rx));
    rig.owner.set_reply_worker_pre_send_hook_for_test(Some(Arc::new(move || {
        let _ = pre_entered_tx.send(());
        let _ = pre_release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3));
    })));
    let mut fx5 = vec![CompanionEffect::ProxyReply {
        origin_sid: sid,
        origin_epoch,
        origin_grant: g2,
        is_disconnect: false,
        proxy_cmd_id: Some("214".to_owned()),
        client_id: Some("ctrl-21".to_owned()),
        reply: super::HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-grant-21".to_owned(),
            cors_origin: None,
            cors_preflight: false,
            body: b"<MediaContainer commandID=\"5\"/>".to_vec(),
        },
    }];
    let _ = rig.owner.execute_io_effects(&mut fx5);
    pre_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker entered pre_send hook for 214");

    plx_plex::plex::revoke_for_profile_switch();
    let _ = plx_plex::plex::register_for_test(
        "m-grant-21",
        "127.0.0.1",
        i32::from(srv_new.port),
        "tok-prof4-21",
        "cid-21",
    );
    plx_plex::plex::describe_server(
        sid,
        "Grant 21 Profile 4",
        "grant-21",
        plx_plex::plex::GrantEvidence::ours(),
    );
    let g3 = plx_plex::plex::client_for(sid).unwrap().grant_epoch();
    assert_ne!(g3, g2);

    let _ = pre_release_tx.send(());
    let deadline4b = std::time::Instant::now() + Duration::from_secs(2);
    while rig.owner.proxy_reply_inflight.load(Ordering::Acquire) != 0 {
        assert!(std::time::Instant::now() < deadline4b);
        std::thread::sleep(Duration::from_millis(5));
    }
    srv_new.assert_no_response(Duration::from_millis(80));

    // Control with unchanged grant g3 across pre_send hook -> POST delivers.
    let (pre_ctrl_entered_tx, pre_ctrl_entered_rx) = mpsc::channel();
    let (pre_ctrl_release_tx, pre_ctrl_release_rx) = mpsc::channel();
    let pre_ctrl_release_rx = Arc::new(std::sync::Mutex::new(pre_ctrl_release_rx));
    rig.owner.set_reply_worker_pre_send_hook_for_test(Some(Arc::new(move || {
        let _ = pre_ctrl_entered_tx.send(());
        let _ = pre_ctrl_release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3));
    })));
    let mut fx6 = vec![CompanionEffect::ProxyReply {
        origin_sid: sid,
        origin_epoch,
        origin_grant: g3,
        is_disconnect: false,
        proxy_cmd_id: Some("215".to_owned()),
        client_id: Some("ctrl-21".to_owned()),
        reply: super::HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-grant-21".to_owned(),
            cors_origin: None,
            cors_preflight: false,
            body: b"<MediaContainer commandID=\"6\"/>".to_vec(),
        },
    }];
    let _ = rig.owner.execute_io_effects(&mut fx6);
    pre_ctrl_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker entered pre_send hook for 215");
    let _ = pre_ctrl_release_tx.send(());
    let r215 = srv_new.recv_response();
    assert!(r215.path.contains("commandID=215"), "{}", r215.path);
    rig.owner.set_reply_worker_pre_send_hook_for_test(None);

    // 5. Parked wait=1 waiter retains origin_grant (g3) across revoke+regrant (g4) on same server:
    //    timeline completion emits ProxyReply(origin_grant=g3), dropped before hitting PMS.
    //    Wait for g0's proxy worker (woken by CancelIdle on revoke) to exit and settle
    //    live.proxy_epoch before injecting the g3 test envelope.
    assert!(rig.owner.join_proxy_for_test(Duration::from_secs(2)));
    let _ = rig.pump(16, true, true, true, None);
    let live_epoch = match &rig.owner.resources {
        super::Resources::Live(live) => {
            live.push_proxy_for_test(
                sid,
                live.proxy_epoch,
                br#"<MediaContainer><Command commandID="216" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-park-21"/></MediaContainer>"#.to_vec(),
            );
            live.proxy_epoch
        }
        super::Resources::Disabled => panic!("expected live resources"),
    };
    let _ = live_epoch;
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    plx_plex::plex::revoke_for_profile_switch();
    let _ = plx_plex::plex::register_for_test(
        "m-grant-21",
        "127.0.0.1",
        i32::from(srv_new.port),
        "tok-prof5-21",
        "cid-21",
    );
    plx_plex::plex::describe_server(
        sid,
        "Grant 21 Profile 5",
        "grant-21",
        plx_plex::plex::GrantEvidence::ours(),
    );
    let g4 = plx_plex::plex::client_for(sid).unwrap().grant_epoch();
    assert_ne!(g4, g3);

    let _ = rig.pump(16, true, true, true, Some(playing_timeline("55", 1_000)));
    assert_eq!(rig.owner.active_waiter_count(), 0);
    srv_new.assert_no_response(Duration::from_millis(80));

    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    let _ = hold_old.send(());
    let _ = hold_new.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite22_shutdown_bounds_refused_disconnect_spawn_retries() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let owned_srv = MockProxyServer::start();
    let hold_poll = owned_srv.queue_poll_hold();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-sd-refuse-22",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-22",
        "cid-22",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 22",
        "home-22",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-sd-22", "Shutdown Refuse TV", None);
    let _ = owned_srv.recv_poll();

    let origin_epoch = match &rig.owner.resources {
        super::Resources::Live(live) => live.proxy_epoch,
        super::Resources::Disabled => panic!("expected live resources"),
    };
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_proxy_for_test(
            owned_sid,
            origin_epoch,
            br#"<MediaContainer><Command commandID="220" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-sd-22"/></MediaContainer>"#.to_vec(),
        );
    }
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    rig.owner.set_fail_reply_spawns_for_test(true);
    let start = std::time::Instant::now();
    rig.tick = rig.tick.wrapping_add(16);
    rig.owner.shutdown(rig.tick);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown under persistent spawn refusal should terminate within bounded budget, took {elapsed:?}"
    );
    assert_eq!(rig.owner.pending_proxy_replies.len(), 1);
    assert!(rig.owner.pending_proxy_replies[0].is_disconnect);
    assert_eq!(rig.owner.pending_proxy_replies[0].proxy_cmd_id, "220");

    rig.owner.pending_proxy_replies.clear();
    let _ = hold_poll.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite23_poll_grant_epoch_drops_revoked_envelope_and_retained_proxy_orders_ahead_of_pubsub() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let owned_srv = MockProxyServer::start();
    let hold_poll = owned_srv.queue_poll_hold();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-ret-23",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-23",
        "cid-23",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 23",
        "home-23",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-ret-23", "Retained TV", None);
    let _ = owned_srv.recv_poll();

    let (origin_epoch, pubsub_epoch) = match &rig.owner.resources {
        super::Resources::Live(live) => (live.proxy_epoch, live.pubsub_epoch),
        super::Resources::Disabled => panic!("expected live resources"),
    };

    // 1. Stale poll_grant_epoch: enqueue ProxyEnvelope at old grant, revoke+regrant before pump ->
    //    handle_arrival drops the stale-grant envelope without dispatching Play or posting a reply.
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_proxy_for_test(
            owned_sid,
            origin_epoch,
            br#"<MediaContainer><Command commandID="230" path="/player/playback/play" query="commandID=1" clientIdentifier="ctrl-23"/></MediaContainer>"#.to_vec(),
        );
    }
    plx_plex::plex::revoke_for_profile_switch();
    let _ = plx_plex::plex::register_for_test(
        "m-ret-23",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-23-new",
        "cid-23",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 23",
        "home-23",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);

    let drop_out = rig.pump(16, true, true, true, None);
    assert!(
        !drop_out
            .effects
            .iter()
            .any(|e| matches!(e, CompanionEffect::Playback(PlaybackCommand::Play))),
        "stale poll_grant_epoch envelope must be dropped: {:?}",
        drop_out.effects
    );
    owned_srv.assert_no_response(Duration::from_millis(60));

    // 2. Retained proxy seq ahead of newer PubSub seq: while proxy_admissible is true and the
    //    retained proxy envelope has not yet entered proxy_rx, PubSub defers; once flushed,
    //    both dispatch in [Play, Pause] receipt order.
    assert!(rig.owner.join_proxy_for_test(Duration::from_secs(2)));
    let _ = rig.pump(16, true, true, true, None);
    let origin_epoch2 = match &rig.owner.resources {
        super::Resources::Live(live) => live.proxy_epoch,
        super::Resources::Disabled => panic!("expected live resources"),
    };
    let ret_seq = if let super::Resources::Live(live) = &rig.owner.resources {
        let s = live.reserve_retained_proxy_for_test(origin_epoch2);
        live.push_pubsub_for_test(
            pubsub_epoch,
            br#"<MediaContainer><Command commandID="232" path="/player/playback/pause" query="commandID=3" clientIdentifier="ctrl-ws-23"/></MediaContainer>"#.to_vec(),
        );
        s
    } else {
        panic!("expected live resources");
    };

    let deferred = rig.pump(16, true, true, true, None);
    assert!(
        !deferred
            .effects
            .iter()
            .any(|e| matches!(e, CompanionEffect::Playback(_))),
        "newer PubSub arrival must defer behind earlier retained proxy seq when proxy_admissible: {:?}",
        deferred.effects
    );

    if let super::Resources::Live(live) = &rig.owner.resources {
        live.flush_retained_proxy_for_test(
            ret_seq,
            owned_sid,
            origin_epoch2,
            br#"<MediaContainer><Command commandID="231" path="/player/playback/play" query="commandID=2" clientIdentifier="ctrl-23"/></MediaContainer>"#.to_vec(),
        );
    }
    let ordered = rig.pump(16, true, true, true, None);
    let cmds: Vec<_> = ordered
        .effects
        .iter()
        .filter_map(|e| match e {
            CompanionEffect::Playback(cmd) => Some(cmd.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(cmds, vec![PlaybackCommand::Play, PlaybackCommand::Pause]);
    let r231 = owned_srv.recv_response();
    assert!(r231.path.contains("commandID=231"), "{}", r231.path);

    // 3. When !proxy_admissible (PMS reply queue tight), retained_proxy must NOT block PubSub bypass.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while rig.owner.proxy_reply_inflight.load(Ordering::Acquire) != 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let inflight_guards: Vec<_> = (0..super::MAX_PROXY_REPLY_INFLIGHT)
        .map(|_| {
            super::InflightGuard::try_acquire(
                &rig.owner.proxy_reply_inflight,
                super::MAX_PROXY_REPLY_INFLIGHT,
                None,
            )
            .expect("acquire inflight slot")
        })
        .collect();
    let over_threshold = super::MAX_PENDING_PROXY_REPLIES - super::MAX_PROXY_COMMANDS + 1;
    let mut fill_fx: Vec<CompanionEffect> = (0..over_threshold)
        .map(|i| CompanionEffect::ProxyReply {
            origin_sid: owned_sid,
            origin_epoch: origin_epoch2,
            origin_grant: plx_plex::plex::client_for(owned_sid).unwrap().grant_epoch(),
            is_disconnect: false,
            proxy_cmd_id: Some(format!("ret23-{i}")),
            client_id: Some("ctrl-23".to_owned()),
            reply: super::HttpResponse {
                status: 200,
                reason: "OK",
                content_type: "application/xml; charset=utf-8",
                client_identifier: "tv-ret-23".to_owned(),
                cors_origin: None,
                cors_preflight: false,
                body: b"<MediaContainer commandID=\"1\"/>".to_vec(),
            },
        })
        .collect();
    let _ = rig.owner.execute_io_effects(&mut fill_fx);

    if let super::Resources::Live(live) = &rig.owner.resources {
        let _ = live.reserve_retained_proxy_for_test(origin_epoch2);
        live.push_pubsub_for_test(
            pubsub_epoch,
            br#"<MediaContainer><Command commandID="233" path="/player/playback/stop" query="commandID=4" clientIdentifier="ctrl-ws-23"/></MediaContainer>"#.to_vec(),
        );
    }
    let bypass = rig.pump(16, true, true, true, None);
    let bypass_cmds: Vec<_> = bypass
        .effects
        .iter()
        .filter_map(|e| match e {
            CompanionEffect::Playback(cmd) => Some(cmd.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(bypass_cmds, vec![PlaybackCommand::Stop]);

    rig.owner.pending_proxy_replies.clear();
    drop(inflight_guards);
    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    let _ = hold_poll.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite24_cancelled_proxy_epoch_cannot_overwrite_retained_proxy() {
    let (proxy_tx, _proxy_rx) = std::sync::mpsc::sync_channel(1);
    let order = Arc::new(std::sync::Mutex::new(super::ArrivalOrderState {
        next_seq: 1,
        live_proxy_epoch: 2,
        retained_proxy: Some((2, 99)),
    }));
    // Fill proxy_tx (capacity 1) with an item from live epoch 2.
    assert!(super::reserve_seq_and_try_send(
        &order,
        &proxy_tx,
        Some(2),
        1,
        super::ArrivalKind::PubsubEnvelope {
            worker_epoch: 0,
            xml_bytes: Vec::new(),
        },
    )
    .is_ok());

    // Simulate a cancelled worker from stale epoch 1 hitting Full after live_proxy_epoch became 2:
    // it must NOT overwrite live epoch 2's retained_proxy mark!
    let err = super::reserve_seq_and_try_send(
        &order,
        &proxy_tx,
        Some(1),
        1,
        super::ArrivalKind::PubsubEnvelope {
            worker_epoch: 0,
            xml_bytes: Vec::new(),
        },
    );
    assert!(matches!(err, Err(std::sync::mpsc::TrySendError::Full(_))));
    assert_eq!(order.lock().unwrap().retained_proxy, Some((2, 99)));
}

#[test]
fn suite25_same_grant_server_repoint_preserves_proxy_worker_and_queued_envelopes() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let srv_old = MockProxyServer::start();
    let srv_new = MockProxyServer::start();
    let sid = plx_plex::plex::register_for_test(
        "m-repoint-25",
        "127.0.0.1",
        i32::from(srv_old.port),
        "tok-repoint-25",
        "cid-25",
    );
    plx_plex::plex::describe_server(
        sid,
        "Repoint 25",
        "repoint-25",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(sid)
        .expect("owned client")
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(sid);
    let g0 = plx_plex::plex::client_for(sid).unwrap().grant_epoch();

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-repoint-25", "TV", None);
    let hold_old = srv_old.queue_poll_hold();
    let _ = rig.pump(16, true, true, true, None);
    let p0 = srv_old.recv_poll();
    assert!(p0.path.contains("commandID=0"), "{}", p0.path);

    let initial_epoch = match &rig.owner.resources {
        super::Resources::Live(live) => live.proxy_epoch,
        super::Resources::Disabled => panic!("expected live resources"),
    };

    // Pause right after run_proxy_worker snapshots client_old (grant g0) and before poll_once.
    let (pre_entered_tx, pre_entered_rx) = mpsc::channel();
    let (pre_release_tx, pre_release_rx) = mpsc::channel();
    let pre_release_rx = Arc::new(std::sync::Mutex::new(pre_release_rx));
    let armed = Arc::new(AtomicBool::new(true));
    rig.owner.set_proxy_poll_pre_hook_for_test(Some(Arc::new(move || {
        if armed.swap(false, Ordering::AcqRel) {
            let _ = pre_entered_tx.send(());
            let _ = pre_release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3));
        }
    })));

    let _ = hold_old.send(());
    pre_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("proxy worker paused before poll 1");

    // Same-grant re-point: blanks client_old (bumping only old_client's grant_epoch) and
    // publishes client_new for srv_new with grant == g0.
    let old_client = plx_plex::plex::client_for(sid).unwrap();
    let sid2 = plx_plex::plex::register_for_test(
        "m-repoint-25",
        "127.0.0.1",
        i32::from(srv_new.port),
        "tok-repoint-25-new",
        "cid-25",
    );
    assert_eq!(sid2, sid);
    assert_ne!(old_client.grant_epoch(), g0);
    assert_eq!(plx_plex::plex::client_for(sid).unwrap().grant_epoch(), g0);

    // Queue an envelope at initial_epoch while paused across the re-point, plus a new command on srv_new.
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_proxy_for_test(
            sid,
            initial_epoch,
            br#"<MediaContainer><Command commandID="250" path="/player/playback/play" query="commandID=1" clientIdentifier="ctrl-25"/></MediaContainer>"#.to_vec(),
        );
    }
    srv_new.queue_poll_xml(
        r#"<MediaContainer><Command commandID="251" path="/player/playback/pause" query="commandID=2" clientIdentifier="ctrl-25"/></MediaContainer>"#,
    );
    let hold_new = srv_new.queue_poll_hold();

    // Release worker: poll_once(&client_old) hits StaleGrant without dialing srv_old, then retries
    // directly onto srv_new preserving poll commandID=1 and proxy_epoch == initial_epoch.
    let _ = pre_release_tx.send(());
    srv_old.assert_no_poll(Duration::from_millis(60));
    let p1 = srv_new.recv_poll();
    assert!(p1.path.contains("commandID=1"), "{}", p1.path);
    let p2 = srv_new.recv_poll();
    assert!(p2.path.contains("commandID=2"), "{}", p2.path);

    let mut observed = Vec::new();
    for _ in 0..200 {
        let out = rig.pump(16, true, true, true, None);
        for fx in out.effects {
            if let CompanionEffect::Playback(cmd) = fx {
                observed.push(cmd);
            }
        }
        if observed.len() >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(observed, vec![PlaybackCommand::Play, PlaybackCommand::Pause]);

    match &rig.owner.resources {
        super::Resources::Live(live) => {
            assert_eq!(live.proxy_epoch, initial_epoch);
        }
        super::Resources::Disabled => panic!("expected live resources"),
    }

    let ra = srv_new.recv_response();
    let rb = srv_new.recv_response();
    let mut cmd_ids = vec![ra.path, rb.path];
    cmd_ids.sort();
    assert!(cmd_ids[0].contains("commandID=250"), "{}", cmd_ids[0]);
    assert!(cmd_ids[1].contains("commandID=251"), "{}", cmd_ids[1]);

    // Contrast: real grant revocation still exits the proxy worker on StaleGrant.
    let (rev_entered_tx, rev_entered_rx) = mpsc::channel();
    let (rev_release_tx, rev_release_rx) = mpsc::channel();
    let rev_release_rx = Arc::new(std::sync::Mutex::new(rev_release_rx));
    let rev_armed = Arc::new(AtomicBool::new(true));
    rig.owner.set_proxy_poll_pre_hook_for_test(Some(Arc::new(move || {
        if rev_armed.swap(false, Ordering::AcqRel) {
            let _ = rev_entered_tx.send(());
            let _ = rev_release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3));
        }
    })));
    let _ = hold_new.send(());
    rev_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("proxy worker paused before poll 3");
    plx_plex::plex::revoke_for_profile_switch();
    let _ = rev_release_tx.send(());
    // Prove the proxy worker exited on its own via StaleGrant BEFORE rig.pump() cancels it.
    assert!(
        rig.owner.join_proxy_for_test(Duration::from_secs(2)),
        "revoked proxy worker did not exit on its own via StaleGrant"
    );

    let _ = rig.pump(16, true, true, true, None);
    match &rig.owner.resources {
        super::Resources::Live(live) => {
            assert!(live.proxy.is_none());
            assert!(live.proxy_epoch > initial_epoch);
        }
        super::Resources::Disabled => panic!("expected live resources"),
    }

    rig.owner.set_proxy_poll_pre_hook_for_test(None);
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    rig.shutdown_and_drop();
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite26_reply_worker_recovers_on_same_grant_server_repoint_in_pre_send_hook() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let srv_old = MockProxyServer::start();
    let srv_new = MockProxyServer::start();
    let hold_poll = srv_old.queue_poll_hold();

    let sid = plx_plex::plex::register_for_test(
        "m-repoint-26",
        "127.0.0.1",
        i32::from(srv_old.port),
        "tok-repoint-26",
        "cid-26",
    );
    plx_plex::plex::describe_server(
        sid,
        "Repoint 26",
        "repoint-26",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(sid)
        .expect("owned client")
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(sid);
    let g0 = plx_plex::plex::client_for(sid).unwrap().grant_epoch();

    let (mut rig, _) = LoopbackRig::start_with_remote("tv-repoint-26", "TV", None);
    let _ = rig.pump(16, true, true, true, None);
    let _ = srv_old.recv_poll();

    let origin_epoch = match &rig.owner.resources {
        super::Resources::Live(live) => live.proxy_epoch,
        super::Resources::Disabled => panic!("expected live resources"),
    };

    // 1. Ordinary reply pauses in pre_send_hook holding old_client while a same-grant
    //    re-point moves sid to srv_new and defangs old_client: worker recovers and
    //    delivers the POST to srv_new (0 POSTs to srv_old).
    let (pre_entered_tx, pre_entered_rx) = mpsc::channel();
    let (pre_release_tx, pre_release_rx) = mpsc::channel();
    let pre_release_rx = Arc::new(std::sync::Mutex::new(pre_release_rx));
    rig.owner.set_reply_worker_pre_send_hook_for_test(Some(Arc::new(move || {
        let _ = pre_entered_tx.send(());
        let _ = pre_release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3));
    })));

    let old_client = plx_plex::plex::client_for(sid).unwrap();
    let mut fx1 = vec![CompanionEffect::ProxyReply {
        origin_sid: sid,
        origin_epoch,
        origin_grant: g0,
        is_disconnect: false,
        proxy_cmd_id: Some("260".to_owned()),
        client_id: Some("ctrl-26".to_owned()),
        reply: super::HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-repoint-26".to_owned(),
            cors_origin: None,
            cors_preflight: false,
            body: b"<MediaContainer commandID=\"1\"/>".to_vec(),
        },
    }];
    let _ = rig.owner.execute_io_effects(&mut fx1);
    pre_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("reply worker entered pre_send_hook for 260");

    let sid2 = plx_plex::plex::register_for_test(
        "m-repoint-26",
        "127.0.0.1",
        i32::from(srv_new.port),
        "tok-repoint-26-new",
        "cid-26",
    );
    assert_eq!(sid2, sid);
    let new_client = plx_plex::plex::client_for(sid).unwrap();
    assert_ne!(old_client.grant_epoch(), g0);
    assert_ne!(new_client.instance_gen(), old_client.instance_gen());
    assert_eq!(new_client.grant_epoch(), g0);

    let _ = pre_release_tx.send(());
    let r260 = srv_new.recv_response();
    assert!(r260.path.contains("commandID=260"), "{}", r260.path);
    srv_old.assert_no_response(Duration::from_millis(60));
    rig.owner.set_reply_worker_pre_send_hook_for_test(None);

    // 2. Parked wait=1 timeline waiter survives same-grant re-point back to srv_old and
    //    delivers its wakeup POST to the new endpoint.
    if let super::Resources::Live(live) = &rig.owner.resources {
        live.push_proxy_for_test(
            sid,
            live.proxy_epoch,
            br#"<MediaContainer><Command commandID="261" path="/player/timeline/poll" query="wait=1&amp;commandID=1" clientIdentifier="ctrl-park-26"/></MediaContainer>"#.to_vec(),
        );
    }
    rig.pump_until(16, 200, |o| o.active_waiter_count() == 1);

    let _ = plx_plex::plex::register_for_test(
        "m-repoint-26",
        "127.0.0.1",
        i32::from(srv_old.port),
        "tok-repoint-26-back",
        "cid-26",
    );
    assert_eq!(plx_plex::plex::client_for(sid).unwrap().grant_epoch(), g0);

    let _ = rig.pump(16, true, true, true, Some(playing_timeline("99", 5_000)));
    let r261 = srv_old.recv_response();
    assert!(r261.path.contains("commandID=261"), "{}", r261.path);
    srv_new.assert_no_response(Duration::from_millis(60));

    let off_out = rig.pump(16, false, true, true, None);
    assert!(!off_out.active);
    let _ = hold_poll.send(());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite27_pms_query_attrs_and_proxy_timeline_push() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    let owned_srv = MockProxyServer::start();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-owned-27",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-27",
        "cid-27",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 27",
        "home-27",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let (mut rig, hello) = LoopbackRig::start_with_remote("tv-27", "Living Room TV", None);
    assert!(
        hello.is_empty(),
        "GDM HELLO must be suppressed when owned local PMS is already present: {hello:?}"
    );
    assert!(rig.owner.last_gdm_suppressed);

    // 1. PMS sends port-less /player/timeline/subscribe (queryProtocol="ServerProxy")
    owned_srv.queue_poll_xml(
        r#"<MediaContainer><Command commandID="50" path="/player/timeline/subscribe" clientIdentifier="ServerProxy" deviceName="Home 27" queryProtocol="ServerProxy"/></MediaContainer>"#,
    );
    let _ = owned_srv.recv_poll();
    let mut r50 = None;
    for _ in 0..200 {
        let _ = rig.pump(16, true, true, true, None);
        if let Ok(req) = owned_srv.responses.try_recv() {
            r50 = Some(req);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let r50 = r50.expect("expected /player/proxy/response for subscribe");
    assert!(r50.path.contains("commandID=50"), "{}", r50.path);
    assert!(decode_proxy_form_field(&r50, "response").contains("commandID=\"50\""));

    let tl0 = owned_srv.recv_timeline();
    assert!(tl0.path.starts_with("/player/proxy/timeline?commandID=50"), "{}", tl0.path);
    let tl0_xml = decode_proxy_form_field(&tl0, "timeline");
    assert!(tl0_xml.contains("commandID=\"50\""), "{tl0_xml}");

    // 2. PMS delivers playMedia using real query* attributes + deviceName + queryCommandID=80 (> sub 50).
    owned_srv.queue_poll_xml(
        r#"<MediaContainer><Command commandID="51" path="/player/playback/playMedia" clientIdentifier="ctrl-web" deviceName="Plex Web" queryKey="/library/metadata/99" queryOffset="12000" queryContainerKey="/playQueues/7?own=1" queryPlayqueueid="7" queryMachineIdentifier="m-owned-27" queryType="video" queryCommandID="80"/></MediaContainer>"#,
    );
    let _ = owned_srv.recv_poll();

    let mut saw_pm = None;
    for _ in 0..200 {
        let out = rig.pump(16, true, true, true, None);
        for fx in out.effects {
            if let CompanionEffect::PlayMedia(pm) = fx {
                saw_pm = Some(pm);
            }
        }
        if saw_pm.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let pm = saw_pm.expect("expected PlayMedia from query* PMS attributes");
    assert_eq!(pm.rk, "99");
    assert_eq!(pm.offset_ns, Some(12_000 * 1_000_000));
    assert_eq!(pm.play_queue_id, Some(7));
    assert_eq!(pm.machine_id.as_deref(), Some("m-owned-27"));

    let r51 = owned_srv.recv_response();
    assert!(r51.path.contains("commandID=51"), "{}", r51.path);
    assert!(decode_proxy_form_field(&r51, "response").contains("commandID=\"80\""));

    // PlayMedia must NOT synchronously push a stale state="stopped" timeline.
    std::thread::sleep(Duration::from_millis(30));
    let _ = rig.pump(16, true, true, true, None);
    assert!(
        owned_srv.timelines.try_recv().is_err(),
        "PlayMedia must not emit premature state=stopped /player/proxy/timeline"
    );

    // 3. Playback readout edge pushes /player/proxy/timeline?commandID=51 with full active attributes and no Expect: 100-continue.
    let mut play_tl = playing_timeline("99", 5_000);
    play_tl.pq_id = "7".to_owned();
    let _ = rig.pump(16, true, true, true, Some(play_tl.clone()));
    let mut tl_play = None;
    for _ in 0..200 {
        if let Ok(req) = owned_srv.timelines.try_recv() {
            tl_play = Some(req);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        let _ = rig.pump(16, true, true, true, None);
    }
    let tl_play = tl_play.expect("expected playing /player/proxy/timeline");
    assert!(tl_play.path.starts_with("/player/proxy/timeline?commandID=51"), "{}", tl_play.path);
    assert!(
        !tl_play.head.to_ascii_lowercase().contains("expect: 100-continue"),
        "proxy timeline POST must suppress Expect: 100-continue: {}",
        tl_play.head
    );
    let tl_play_xml = decode_proxy_form_field(&tl_play, "timeline");
    assert!(tl_play_xml.contains("commandID=\"51\""), "{tl_play_xml}");
    assert!(tl_play_xml.contains("ratingKey=\"99\""), "{tl_play_xml}");
    assert!(tl_play_xml.contains("state=\"playing\""), "{tl_play_xml}");
    assert!(tl_play_xml.contains("containerKey=\"/playQueues/7\""), "{tl_play_xml}");
    assert!(
        tl_play_xml.contains("providerIdentifier=\"com.plexapp.plugins.library\""),
        "{tl_play_xml}"
    );
    assert!(tl_play_xml.contains("itemType=\"video\""), "{tl_play_xml}");
    assert!(tl_play_xml.contains("mediaIndex=\"0\""), "{tl_play_xml}");
    assert!(tl_play_xml.contains("partIndex=\"0\""), "{tl_play_xml}");

    // 4. Pause while Playing advances commandID=52 without emitting a stale playing push,
    //    then Paused readout pushes /player/proxy/timeline?commandID=52.
    owned_srv.queue_poll_xml(
        r#"<MediaContainer><Command commandID="52" path="/player/playback/pause" clientIdentifier="ctrl-web" queryCommandID="81"/></MediaContainer>"#,
    );
    let _ = owned_srv.recv_poll();

    let mut saw_pause = false;
    for _ in 0..200 {
        let out = rig.pump(16, true, true, true, None);
        if out
            .effects
            .iter()
            .any(|fx| matches!(fx, CompanionEffect::Playback(PlaybackCommand::Pause)))
        {
            saw_pause = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_pause, "expected PlaybackCommand::Pause from proxy");
    let r52 = owned_srv.recv_response();
    assert!(r52.path.contains("commandID=52"), "{}", r52.path);
    assert!(decode_proxy_form_field(&r52, "response").contains("commandID=\"81\""));

    std::thread::sleep(Duration::from_millis(30));
    let _ = rig.pump(16, true, true, true, None);
    assert!(
        owned_srv.timelines.try_recv().is_err(),
        "Pause while Playing must not emit premature state=playing /player/proxy/timeline"
    );

    play_tl.state = TimelinePlaybackState::Paused;
    let _ = rig.pump(16, true, true, true, Some(play_tl));
    let mut tl_paused = None;
    for _ in 0..200 {
        if let Ok(req) = owned_srv.timelines.try_recv() {
            tl_paused = Some(req);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        let _ = rig.pump(16, true, true, true, None);
    }
    let tl_paused = tl_paused.expect("expected paused /player/proxy/timeline");
    assert!(
        tl_paused.path.starts_with("/player/proxy/timeline?commandID=52"),
        "{}",
        tl_paused.path
    );
    let tl_paused_xml = decode_proxy_form_field(&tl_paused, "timeline");
    assert!(tl_paused_xml.contains("commandID=\"52\""), "{tl_paused_xml}");
    assert!(tl_paused_xml.contains("state=\"paused\""), "{tl_paused_xml}");

    // 5. SkipTo while Paused advances commandID=53 without emitting a stale rk=99 push,
    //    reply omits X-Plex-Target-Client-Identifier, and PlayerReadout pushes rk=100 with PlayQueue attrs.
    owned_srv.queue_poll_xml(
        r#"<MediaContainer><Command commandID="53" path="/player/playback/skipTo" clientIdentifier="ctrl-web" queryCommandID="82" queryPlayQueueItemID="28841" queryKey="/library/metadata/100"/></MediaContainer>"#,
    );
    let _ = owned_srv.recv_poll();
    let hold = owned_srv.queue_poll_hold();

    let mut saw_skip_to = false;
    for _ in 0..200 {
        let out = rig.pump(16, true, true, true, None);
        if out.effects.iter().any(|fx| {
            matches!(
                fx,
                CompanionEffect::Playback(PlaybackCommand::SkipTo {
                    play_queue_item_id: Some(28841),
                    ..
                })
            )
        }) {
            saw_skip_to = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_skip_to, "expected PlaybackCommand::SkipTo from proxy");
    let r53 = owned_srv.recv_response();
    assert!(r53.path.contains("commandID=53"), "{}", r53.path);
    assert!(
        !r53.path.contains("X-Plex-Target-Client-Identifier"),
        "{}",
        r53.path
    );
    assert!(decode_proxy_form_field(&r53, "response").contains("commandID=\"82\""));

    std::thread::sleep(Duration::from_millis(30));
    let _ = rig.pump(16, true, true, true, None);
    assert!(
        owned_srv.timelines.try_recv().is_err(),
        "SkipTo while active must not emit premature rk=99 /player/proxy/timeline"
    );

    let mut next_tl = TimelineState::stopped();
    next_tl.state = TimelinePlaybackState::Buffering;
    next_tl.continuing = true;
    next_tl.rk = "100".to_owned();
    next_tl.key = "/library/metadata/100".to_owned();
    next_tl.pq_id = "7".to_owned();
    next_tl.pq_item_id = "28841".to_owned();
    next_tl.pq_version = 1;
    let _ = rig.pump(16, true, true, true, Some(next_tl));
    let mut tl_skip = None;
    for _ in 0..200 {
        if let Ok(req) = owned_srv.timelines.try_recv() {
            tl_skip = Some(req);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        let _ = rig.pump(16, true, true, true, None);
    }
    let tl_skip = tl_skip.expect("expected buffering /player/proxy/timeline after SkipTo");
    assert!(
        tl_skip.path.starts_with("/player/proxy/timeline?commandID=53"),
        "{}",
        tl_skip.path
    );
    let tl_skip_xml = decode_proxy_form_field(&tl_skip, "timeline");
    assert!(tl_skip_xml.contains("commandID=\"53\""), "{tl_skip_xml}");
    assert!(tl_skip_xml.contains("ratingKey=\"100\""), "{tl_skip_xml}");
    assert!(
        tl_skip_xml.contains("containerKey=\"/playQueues/7\""),
        "{tl_skip_xml}"
    );
    assert!(tl_skip_xml.contains("playQueueID=\"7\""), "{tl_skip_xml}");
    assert!(
        tl_skip_xml.contains("playQueueItemID=\"28841\""),
        "{tl_skip_xml}"
    );
    assert!(
        tl_skip_xml.contains("playQueueVersion=\"1\""),
        "{tl_skip_xml}"
    );
    assert!(tl_skip_xml.contains("continuing=\"1\""), "{tl_skip_xml}");

    // 6. Shutdown pushes disconnected="1" on /player/proxy/timeline?commandID=53 and waits for it cleanly.
    let _ = hold.send(());
    rig.tick = rig.tick.wrapping_add(16);
    rig.owner.shutdown(rig.tick);
    let tl_disc = owned_srv.recv_timeline();
    assert!(tl_disc.path.starts_with("/player/proxy/timeline?commandID=53"), "{}", tl_disc.path);
    let tl_disc_xml = decode_proxy_form_field(&tl_disc, "timeline");
    assert!(tl_disc_xml.contains("disconnected=\"1\""), "{tl_disc_xml}");

    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn suite28_gdm_suppression_follows_owned_proxy_health() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();

    // 1. Boot with NO owned server -> GDM HELLO emitted & M-SEARCH answered (Protocol-Version: 3).
    let (mut rig, hello0) = LoopbackRig::start_with_remote("tv-gdm-28", "GDM Toggle TV", None);
    assert!(hello0.starts_with("HELLO * HTTP/1.1\r\n"), "{hello0:?}");
    assert!(hello0.contains("Protocol-Version: 3\r\n"), "{hello0}");

    let client_udp = UdpSocket::bind("127.0.0.1:0").expect("bind msearch client");
    client_udp
        .set_read_timeout(Some(Duration::from_millis(40)))
        .expect("set timeout");
    client_udp
        .send_to(
            b"M-SEARCH * HTTP/1.1\r\nHost: 239.0.0.250:32412\r\n\r\n",
            SocketAddr::from(([127, 0, 0, 1], rig.disc_port)),
        )
        .expect("send m-search");
    let reply0 = rig.recv_udp_matching(&client_udp, "HTTP/1.1 200 OK");
    assert!(reply0.contains("Protocol-Version: 3\r\n"), "{reply0}");

    // 2. Register owned local PMS -> proxy starts -> GDM BYE sent & M-SEARCH suppressed.
    let owned_srv = MockProxyServer::start();
    let hold1 = owned_srv.queue_poll_hold();
    let owned_sid = plx_plex::plex::register_for_test(
        "m-owned-28",
        "127.0.0.1",
        i32::from(owned_srv.port),
        "tok-28",
        "cid-28",
    );
    plx_plex::plex::describe_server(
        owned_sid,
        "Home 28",
        "home-28",
        plx_plex::plex::GrantEvidence::ours(),
    );
    plx_plex::plex::client_for(owned_sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);
    plx_plex::plex::set_current(owned_sid);

    let bye1 = rig.recv_announce_matching("BYE * HTTP/1.1");
    let _ = owned_srv.recv_poll();
    assert!(bye1.contains("Resource-Identifier: tv-gdm-28\r\n"), "{bye1}");
    assert!(rig.owner.last_gdm_suppressed);

    client_udp
        .send_to(
            b"M-SEARCH * HTTP/1.1\r\nHost: 239.0.0.250:32412\r\n\r\n",
            SocketAddr::from(([127, 0, 0, 1], rig.disc_port)),
        )
        .expect("send suppressed m-search");
    for _ in 0..8 {
        let _ = rig.pump(16, true, true, true, None);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut buf = [0u8; 4096];
    assert!(
        client_udp.recv_from(&mut buf).is_err(),
        "suppressed GDM must ignore M-SEARCH"
    );

    // 3. Proxy poll error (500) -> GDM HELLO resumes and M-SEARCH works again.
    owned_srv.queue_poll_status(500);
    let _ = hold1.send(());
    let _ = owned_srv.recv_poll();
    let hello_resumed = rig.recv_announce_matching("HELLO * HTTP/1.1");
    assert!(hello_resumed.contains("Resource-Identifier: tv-gdm-28\r\n"));
    assert!(!rig.owner.last_gdm_suppressed);

    client_udp
        .send_to(
            b"M-SEARCH * HTTP/1.1\r\nHost: 239.0.0.250:32412\r\n\r\n",
            SocketAddr::from(([127, 0, 0, 1], rig.disc_port)),
        )
        .expect("send resumed m-search");
    let reply1 = rig.recv_udp_matching(&client_udp, "HTTP/1.1 200 OK");
    assert!(reply1.contains("Resource-Identifier: tv-gdm-28\r\n"));

    // 4. Proxy poll recovers (204) -> GDM BYE sent again.
    owned_srv.queue_poll_204();
    let hold2 = owned_srv.queue_poll_hold();
    let _ = owned_srv.recv_poll();
    let bye2 = rig.recv_announce_matching("BYE * HTTP/1.1");
    assert!(bye2.contains("Resource-Identifier: tv-gdm-28\r\n"));
    assert!(rig.owner.last_gdm_suppressed);

    let _ = hold2.send(());
    rig.tick = rig.tick.wrapping_add(16);
    rig.owner.shutdown(rig.tick);
    assert_eq!(rig.owner.machine.state(), State::Disabled);
    assert!(!rig.owner.is_enabled());
    assert!(rig.owner.join_remote_for_test(Duration::from_secs(2)));
    drop(rig.owner);
    plx_plex::plex::reset_servers_for_test();
}

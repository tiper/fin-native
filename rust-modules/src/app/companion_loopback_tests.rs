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
        let announce_rx = UdpSocket::bind("127.0.0.1:0").expect("bind announce rx");
        announce_rx
            .set_read_timeout(Some(Duration::from_millis(40)))
            .expect("set announce rx timeout");
        let announce_port = announce_rx.local_addr().expect("announce local_addr").port();
        let (disc_port, srv_port) = allocate_two_free_udp_ports();

        let cfg = CompanionNetConfig::loopback(disc_port, srv_port, announce_port);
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
        let hello = rig.recv_announce_matching("HELLO * HTTP/1.1");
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

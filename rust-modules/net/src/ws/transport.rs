use super::connection::close_code_allowed;
use super::frame::CONTROL_PAYLOAD;
use super::{Connection, Event, Fault};
use crate::net::connect_only::{self, Io, OpenError, Socket};
use crate::net::Tls;
use std::cell::Cell;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::raw::c_long;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT_S: c_long = 10;
const UPGRADE_WAIT: Duration = Duration::from_secs(10);
const CLOSE_WAIT: Duration = Duration::from_secs(5);
const LINGER: Duration = Duration::from_secs(2);
const GOING_AWAY_WAIT: Duration = Duration::from_millis(300);
const POLL_CAP: Duration = Duration::from_millis(250);
const READ_CHUNK: usize = if cfg!(test) { 512 } else { 16 * 1024 };
const PASS_BUDGET: usize = 1 << 20;
const GOING_AWAY: u16 = 1001;

pub struct Dial<'a> {
    pub url: &'a str,
    pub trust: Tls<'a>,
    pub limit: usize,
    pub idle: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Refused(Refusal),
    Closed { code: Option<u16>, reason: String },
    Failed(Fault),
    Lost,
    TimedOut,
    Idle,
    NoEntropy,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Url,
    Entropy,
    Open(OpenError),
}

enum Outgoing {
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String),
}

#[derive(Clone, Copy, Debug)]
pub struct Keepalive<'a> {
    pub interval: Duration,
    pub text: &'a str,
    /// When true, also sends an RFC 6455 Ping frame alongside `text` so peers that do
    /// not echo application-level `"hello"` frames still reply `Pong`, resetting
    /// `Session::drive`'s inbound `heard` liveness timestamp while keeping dead-socket
    /// detection (`End::Idle`) intact.
    pub ping: bool,
}

#[derive(Clone)]
pub struct Outbox {
    queue: mpsc::Sender<Outgoing>,
    wake: Arc<UnixStream>,
    live: Arc<AtomicBool>,
}

pub struct Inbox {
    queue: mpsc::Receiver<Outgoing>,
    wake: UnixStream,
    live: Arc<AtomicBool>,
    _writer: Arc<UnixStream>,
}

pub fn channel() -> Option<(Outbox, Inbox)> {
    let (reader, writer) = UnixStream::pair().ok()?;
    reader.set_nonblocking(true).ok()?;
    writer.set_nonblocking(true).ok()?;
    let (sender, receiver) = mpsc::channel();
    let writer = Arc::new(writer);
    let live = Arc::new(AtomicBool::new(true));
    Some((
        Outbox { queue: sender, wake: Arc::clone(&writer), live: Arc::clone(&live) },
        Inbox { queue: receiver, wake: reader, live, _writer: writer },
    ))
}

impl Outbox {
    pub fn text(&self, text: String) -> bool {
        self.push(Outgoing::Text(text))
    }

    pub fn binary(&self, data: Vec<u8>) -> bool {
        self.push(Outgoing::Binary(data))
    }

    pub fn close(&self, code: u16, reason: String) -> bool {
        if !close_code_allowed(code) || 2 + reason.len() > CONTROL_PAYLOAD || !self.push(Outgoing::Close(code, reason)) {
            return false;
        }
        self.live.store(false, Ordering::Release);
        true
    }

    fn push(&self, message: Outgoing) -> bool {
        if !self.live.load(Ordering::Acquire) || self.queue.send(message).is_err() {
            return false;
        }
        let _ = (&*self.wake).write(&[1]);
        true
    }

    /// Wake a blocked `Session::drive` wait immediately (e.g. right after setting `cancel = true`)
    /// without queuing any WebSocket frame or closing `live`.
    pub fn wake(&self) {
        let _ = (&*self.wake).write(&[1]);
    }
}

impl Inbox {
    fn drain_wake(&self) {
        let mut sink = [0u8; 64];
        while matches!((&self.wake).read(&mut sink), Ok(n) if n > 0) {}
    }

    fn shut(&self) {
        self.live.store(false, Ordering::Release);
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        self.shut();
    }
}

pub fn run(
    off: &plx_base::task::OffFrame,
    dial: Dial<'_>,
    cancel: &AtomicBool,
    inbox: Inbox,
    on: &mut dyn FnMut(Event),
) -> End {
    run_with_keepalive(off, dial, None, cancel, inbox, on)
}

pub fn run_with_keepalive(
    off: &plx_base::task::OffFrame,
    dial: Dial<'_>,
    keepalive: Option<Keepalive<'_>>,
    cancel: &AtomicBool,
    inbox: Inbox,
    on: &mut dyn FnMut(Event),
) -> End {
    let Some((secure, authority, path)) = split(dial.url) else {
        return End::Refused(Refusal::Url);
    };
    let Some(mut pool) = Pool::open() else {
        return End::Refused(Refusal::Entropy);
    };
    let Some(nonce) = pool.take::<16>() else {
        return End::Refused(Refusal::Entropy);
    };
    let short = Rc::new(Cell::new(false));
    let masks = {
        let short = Rc::clone(&short);
        move || {
            pool.take::<4>().unwrap_or_else(|| {
                short.set(true);
                [0; 4]
            })
        }
    };
    let Some(codec) = Connection::open(authority, &path, nonce, dial.limit, masks) else {
        return End::Refused(Refusal::Url);
    };
    if cancel.load(Ordering::Acquire) {
        return End::Cancelled;
    }
    let socket = match connect_only::open(off, authority, secure.then_some(dial.trust), CONNECT_TIMEOUT_S, cancel) {
        Ok(socket) => socket,
        Err(OpenError::Cancelled) => return End::Cancelled,
        Err(error) => return End::Refused(Refusal::Open(error)),
    };
    Session { socket, codec, wire: Wire::default(), short, idle: dial.idle, keepalive }.drive(cancel, &inbox, on)
}

struct Session<'a, M> {
    socket: Socket,
    codec: Connection<M>,
    wire: Wire,
    short: Rc<Cell<bool>>,
    idle: Duration,
    keepalive: Option<Keepalive<'a>>,
}

impl<M: FnMut() -> [u8; 4]> Session<'_, M> {
    fn drive(mut self, cancel: &AtomicBool, inbox: &Inbox, on: &mut dyn FnMut(Event)) -> End {
        let started = Instant::now();
        let mut heard = started;
        let mut opened = false;
        let mut closing: Option<Instant> = None;
        let mut next_keepalive: Option<Instant> = None;
        let mut buffer = vec![0u8; READ_CHUNK];
        loop {
            if cancel.load(Ordering::Acquire) {
                inbox.shut();
                return self.going_away();
            }
            if opened && closing.is_none() {
                while let Ok(message) = inbox.queue.try_recv() {
                    match message {
                        Outgoing::Text(text) => {
                            self.codec.send_text(&text);
                        }
                        Outgoing::Binary(data) => {
                            self.codec.send_binary(&data);
                        }
                        Outgoing::Close(code, reason) => {
                            if self.codec.close(code, &reason) {
                                closing = Some(Instant::now() + CLOSE_WAIT);
                                break;
                            }
                        }
                    }
                }
                if closing.is_none() {
                    if let (Some(ka), Some(due)) = (self.keepalive, next_keepalive) {
                        let now = Instant::now();
                        if now >= due {
                            self.codec.send_text(ka.text);
                            if ka.ping {
                                self.codec.ping(b"");
                            }
                            next_keepalive = now.checked_add(ka.interval);
                        }
                    }
                }
            }
            if let Some(end) = self.send_out() {
                return end;
            }
            let mut fresh = false;
            let mut ended = None;
            let mut eof = false;
            let mut taken = 0usize;
            while ended.is_none() && taken < PASS_BUDGET {
                match self.socket.recv(&mut buffer) {
                    Io::Moved(n) => {
                        taken += n;
                        heard = Instant::now();
                        self.codec.receive(&buffer[..n], &mut |event| match event {
                            Event::Opened => {
                                fresh = true;
                                on(Event::Opened);
                            }
                            Event::Closed { code, reason } => ended = Some(End::Closed { code, reason }),
                            Event::Failed(fault) => ended = Some(End::Failed(fault)),
                            message => on(message),
                        });
                    }
                    Io::Again => break,
                    Io::Closed | Io::Failed(_) => {
                        eof = true;
                        break;
                    }
                }
            }
            if let Some(end) = ended {
                inbox.shut();
                return if matches!(end, End::Failed(Fault::Handshake(_))) { end } else { self.finish(end, cancel) };
            }
            if eof {
                return End::Lost;
            }
            if fresh && !opened {
                next_keepalive = self.keepalive.and_then(|ka| Instant::now().checked_add(ka.interval));
            }
            opened |= fresh;
            if opened && closing.is_none() {
                if let (Some(ka), Some(due)) = (self.keepalive, next_keepalive) {
                    let now = Instant::now();
                    if now >= due {
                        self.codec.send_text(ka.text);
                        if ka.ping {
                            self.codec.ping(b"");
                        }
                        next_keepalive = now.checked_add(ka.interval);
                    }
                }
            }
            if let Some(end) = self.send_out() {
                return end;
            }
            let deadline = match (opened, closing) {
                (false, _) => Some(started + UPGRADE_WAIT),
                (true, Some(at)) => Some(at),
                (true, None) => heard.checked_add(self.idle),
            };
            let now = Instant::now();
            if deadline.is_some_and(|at| now >= at) {
                return if opened && closing.is_none() { End::Idle } else { End::TimedOut };
            }
            if fresh || taken >= PASS_BUDGET {
                continue;
            }
            let wake_at = match (deadline, if closing.is_none() { next_keepalive } else { None }) {
                (Some(d), Some(k)) => Some(d.min(k)),
                (Some(d), None) => Some(d),
                (None, Some(k)) => Some(k),
                (None, None) => None,
            };
            let timeout = wake_at.map_or(POLL_CAP, |at| at.saturating_duration_since(now).min(POLL_CAP));
            wait(self.socket.fd(), Some(&inbox.wake), !self.wire.is_empty(), timeout);
            inbox.drain_wake();
        }
    }

    fn send_out(&mut self) -> Option<End> {
        if self.short.get() {
            return Some(End::NoEntropy);
        }
        self.wire.push(self.codec.take_outgoing());
        (!self.wire.flush(&mut self.socket)).then_some(End::Lost)
    }

    fn finish(mut self, end: End, cancel: &AtomicBool) -> End {
        if let Some(stop) = self.send_out() {
            return if stop == End::NoEntropy { stop } else { end };
        }
        let until = Instant::now() + LINGER;
        let mut buffer = [0u8; 512];
        loop {
            let now = Instant::now();
            if now >= until || cancel.load(Ordering::Acquire) || !self.wire.flush(&mut self.socket) {
                return end;
            }
            match self.socket.recv(&mut buffer) {
                Io::Moved(_) => continue,
                Io::Closed | Io::Failed(_) => return end,
                Io::Again => {}
            }
            wait(self.socket.fd(), None, !self.wire.is_empty(), (until - now).min(POLL_CAP));
        }
    }

    fn going_away(mut self) -> End {
        if !self.codec.close(GOING_AWAY, "") {
            return End::Cancelled;
        }
        if let Some(end) = self.send_out() {
            return if end == End::NoEntropy { end } else { End::Cancelled };
        }
        let until = Instant::now() + GOING_AWAY_WAIT;
        loop {
            let now = Instant::now();
            if self.wire.is_empty() || now >= until || !self.wire.flush(&mut self.socket) {
                return End::Cancelled;
            }
            wait(self.socket.fd(), None, true, until - now);
        }
    }
}

#[derive(Default)]
struct Wire {
    inflight: Vec<u8>,
    at: usize,
    queued: Vec<u8>,
}

impl Wire {
    fn push(&mut self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        if self.inflight.is_empty() {
            self.inflight = bytes;
            self.at = 0;
        } else {
            self.queued.extend_from_slice(&bytes);
        }
    }

    fn is_empty(&self) -> bool {
        self.inflight.is_empty()
    }

    fn flush(&mut self, socket: &mut Socket) -> bool {
        while !self.inflight.is_empty() {
            match socket.send(&self.inflight[self.at..]) {
                Io::Moved(n) => {
                    self.at += n;
                    if self.at == self.inflight.len() {
                        self.inflight = std::mem::take(&mut self.queued);
                        self.at = 0;
                    }
                }
                Io::Again => return true,
                Io::Closed | Io::Failed(_) => return false,
            }
        }
        true
    }
}

struct Pool {
    file: File,
    bytes: [u8; 256],
    at: usize,
}

impl Pool {
    fn open() -> Option<Pool> {
        let mut pool = Pool { file: File::open("/dev/urandom").ok()?, bytes: [0; 256], at: 0 };
        pool.file.read_exact(&mut pool.bytes).ok()?;
        Some(pool)
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        if N > self.bytes.len() {
            return None;
        }
        if N > self.bytes.len() - self.at {
            self.file.read_exact(&mut self.bytes).ok()?;
            self.at = 0;
        }
        let out = self.bytes.get(self.at..self.at + N)?.try_into().ok()?;
        self.at += N;
        Some(out)
    }
}

fn split(url: &str) -> Option<(bool, &str, String)> {
    let scheme = |prefix: &str| url.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix));
    let (secure, rest) = if scheme("wss://") {
        (true, &url[6..])
    } else if scheme("ws://") {
        (false, &url[5..])
    } else {
        return None;
    };
    let (authority, target) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let path = if target.starts_with('/') { target.to_owned() } else { format!("/{target}") };
    Some((secure, authority, path))
}

fn wait(socket: std::os::raw::c_int, wake: Option<&UnixStream>, writable: bool, timeout: Duration) {
    let socket_events = if writable { libc::POLLIN | libc::POLLOUT } else { libc::POLLIN };
    let mut fds = [
        libc::pollfd { fd: socket, events: socket_events, revents: 0 },
        libc::pollfd { fd: wake.map_or(-1, AsRawFd::as_raw_fd), events: libc::POLLIN, revents: 0 },
    ];
    let ms = timeout.as_millis().clamp(1, 60_000) as libc::c_int;
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;

#[cfg(test)]
mod keepalive_tests {
    use super::*;
    use crate::net::curl_ready;
    use crate::ws::{accept_key, encode, Frame, FrameParser, Opcode, Sender};
    use plx_base::task::OffFrame;
    use plx_base::testnet::{self, CLIENT_WAIT};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    fn read_head(io: &mut impl Read) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            assert_eq!(io.read(&mut byte).unwrap(), 1);
            head.push(byte[0]);
        }
        String::from_utf8(head).unwrap()
    }

    fn next_frame(io: &mut TcpStream, parser: &mut FrameParser) -> Option<Frame> {
        loop {
            if let Some(frame) = parser.next_frame() {
                return Some(frame.expect("valid frame"));
            }
            let mut buf = [0u8; 4096];
            match io.read(&mut buf) {
                Ok(0) | Err(_) => return None,
                Ok(n) => parser.push(&buf[..n]),
            }
        }
    }

    fn upgrade_server(
        script: impl FnOnce(TcpStream, FrameParser) + Send + 'static,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = testnet::accept_client(&listener, CLIENT_WAIT);
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let head = read_head(&mut stream);
            let key = head
                .lines()
                .find_map(|l| l.split_once(':').filter(|(n, _)| n.eq_ignore_ascii_case("sec-websocket-key")))
                .map(|(_, v)| v.trim().to_owned())
                .unwrap();
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                accept_key(&key)
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
            script(stream, FrameParser::new(Sender::Client, 1 << 20));
        });
        (format!("ws://127.0.0.1:{port}/sub/websockets/1/cid"), handle)
    }

    #[test]
    fn keepalive_hello_with_ping_stays_alive_past_idle_when_server_only_pongs() {
        let _serial = plx_base::testlock::serial();
        if !curl_ready() {
            return;
        }
        let (url, server) = upgrade_server(|mut stream, mut parser| {
            let mut hellos = 0usize;
            while let Some(frame) = next_frame(&mut stream, &mut parser) {
                match frame.opcode {
                    Opcode::Text => {
                        assert_eq!(frame.payload, b"hello");
                        hellos += 1;
                    }
                    Opcode::Ping => {
                        let mut pong = Vec::new();
                        encode(Opcode::Pong, true, &frame.payload, None, &mut pong);
                        stream.write_all(&pong).unwrap();
                        stream.flush().unwrap();
                        if hellos >= 4 {
                            let mut close = Vec::new();
                            encode(Opcode::Close, true, &1000u16.to_be_bytes(), None, &mut close);
                            stream.write_all(&close).unwrap();
                            stream.flush().unwrap();
                            break;
                        }
                    }
                    Opcode::Close => break,
                    _ => {}
                }
            }
            assert!(hellos >= 4, "expected >=4 hello keepalives, got {hellos}");
        });
        let (_outbox, inbox) = channel().unwrap();
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let end = run_with_keepalive(
            &OffFrame::for_test(),
            Dial {
                url: &url,
                trust: Tls::Ca,
                limit: 1 << 20,
                idle: Duration::from_millis(180),
            },
            Some(Keepalive {
                interval: Duration::from_millis(65),
                text: "hello",
                ping: true,
            }),
            &cancel,
            inbox,
            &mut |ev| {
                assert!(matches!(ev, Event::Opened), "unexpected event {ev:?}");
            },
        );
        server.join().unwrap();
        assert_eq!(end, End::Closed { code: Some(1000), reason: String::new() });
        assert!(
            started.elapsed() >= Duration::from_millis(220),
            "must survive past 180ms idle ({:?})",
            started.elapsed()
        );
    }

    #[test]
    fn keepalive_dead_socket_without_pong_hits_end_idle() {
        let _serial = plx_base::testlock::serial();
        if !curl_ready() {
            return;
        }
        let (done_tx, done_rx) = mpsc::channel();
        let (url, server) = upgrade_server(move |mut stream, _parser| {
            // Drain client frames silently without replying Pong or closing.
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            let mut buf = [0u8; 256];
            while done_rx.try_recv().is_err() {
                let _ = stream.read(&mut buf);
            }
        });
        let (_outbox, inbox) = channel().unwrap();
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let end = run_with_keepalive(
            &OffFrame::for_test(),
            Dial {
                url: &url,
                trust: Tls::Ca,
                limit: 1 << 20,
                idle: Duration::from_millis(220),
            },
            Some(Keepalive {
                interval: Duration::from_millis(70),
                text: "hello",
                ping: true,
            }),
            &cancel,
            inbox,
            &mut |_| {},
        );
        let elapsed = started.elapsed();
        let _ = done_tx.send(());
        server.join().unwrap();
        assert_eq!(end, End::Idle);
        assert!(elapsed < Duration::from_secs(2), "dead socket must trip End::Idle promptly: {elapsed:?}");
    }

    #[test]
    fn outbox_wake_breaks_poll_immediately_on_cancel() {
        let _serial = plx_base::testlock::serial();
        if !curl_ready() {
            return;
        }
        let (opened_tx, opened_rx) = mpsc::channel();
        let (url, server) = upgrade_server(|mut stream, mut parser| {
            let close = next_frame(&mut stream, &mut parser).expect("close frame");
            assert_eq!(close.opcode, Opcode::Close);
            assert_eq!(u16::from_be_bytes([close.payload[0], close.payload[1]]), 1001);
        });
        let (outbox, inbox) = channel().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let cancel_at = Arc::new(std::sync::Mutex::new(None));
        let cancel_at_w = Arc::clone(&cancel_at);

        let end = thread::scope(|s| {
            let h = s.spawn(move || {
                opened_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("Event::Opened did not arrive before timeout");
                // Let the drive loop enter wait(...) with long POLL_CAP/idle.
                thread::sleep(Duration::from_millis(30));
                *cancel_at_w.lock().unwrap() = Some(Instant::now());
                cancel_worker.store(true, Ordering::Release);
                outbox.wake();
            });
            let end = run_with_keepalive(
                &OffFrame::for_test(),
                Dial {
                    url: &url,
                    trust: Tls::Ca,
                    limit: 1 << 20,
                    idle: Duration::from_secs(30),
                },
                Some(Keepalive {
                    interval: Duration::from_secs(30),
                    text: "hello",
                    ping: true,
                }),
                &cancel,
                inbox,
                &mut |ev| {
                    if ev == Event::Opened {
                        let _ = opened_tx.send(());
                    }
                },
            );
            h.join().unwrap();
            end
        });
        let wakeup_latency = cancel_at.lock().unwrap().unwrap().elapsed();
        server.join().unwrap();
        assert_eq!(end, End::Cancelled);
        assert!(
            wakeup_latency < Duration::from_millis(50),
            "outbox.wake() must wake Session::drive immediately (<50ms), took {wakeup_latency:?}"
        );
    }
}

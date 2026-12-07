//! The bytes `perform_http_request` writes, pinned exactly as the plaintext path sends them today.
//!
//! The head is `{method} {path} HTTP/1.1\r\nHost: {host}\r\n{User-Agent}{Accept}{extra}\r\n`, and
//! `extra` is the caller's block, spliced in verbatim once `net::headers` has passed it. These tests feed the shapes the real
//! producers build (`plex::http::plaintext`'s `Connection: close` block, `stream::redirect`'s
//! credential and `Range` lines) and compare WHOLE heads, so any change to the bytes of a request a
//! producer already makes shows up as a failure rather than as a behaviour somebody notices later.
//!
//! The two cases at the bottom are the validation of `net::headers`: `Accept` is detected by NAME, and a
//! block that is not well formed, or names a header the transport writes itself, is refused before a
//! socket exists. They replaced three cases that recorded the old behaviour (an `X-Accept:` line
//! suppressing the default `Accept`, a second `Host:` and a second `User-Agent:` on the wire).

use super::*;
use super::test_support::*;
use crate::net::user_agent_tests::{install_wire_user_agent, WIRE_USER_AGENT};

/// Open a `GET /x` against a one-shot loopback server with `extra` as the caller's header block,
/// and return the request head the server read.
fn head_with(extra: Option<&str>, method: &str) -> String {
    let (port, served) =
        one_shot_echo("127.0.0.1:0", b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec()).expect("bind");
    let host = std::ffi::CString::new("127.0.0.1").unwrap();
    let path = std::ffi::CString::new("/x").unwrap();
    let extra = extra.map(|e| std::ffi::CString::new(e).unwrap());
    let mut hs = http_stream_boxed();
    let rv = http_open(
        &mut *hs,
        host.as_ptr(),
        port as c_int,
        path.as_ptr(),
        extra.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
        method,
    );
    assert_eq!(rv, 0, "the 200 opens");
    http_close(&mut *hs);
    String::from_utf8_lossy(&served.join().unwrap()).into_owned()
}

fn host_of(port_head: &str) -> &str {
    port_head
        .split("\r\n")
        .find_map(|l| l.strip_prefix("Host: "))
        .expect("a Host line")
}

#[test]
fn a_request_with_no_extra_block_is_exactly_the_request_line_host_user_agent_and_accept() {
    install_wire_user_agent();
    let head = head_with(None, "GET");
    let host = host_of(&head).to_owned();
    assert_eq!(
        head,
        format!("GET /x HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {WIRE_USER_AGENT}\r\nAccept: */*\r\n\r\n")
    );
}

/// The control plane's block (`plex::http::plaintext`): `Connection: close`, then the caller's lines.
#[test]
fn the_control_plane_block_is_spliced_in_after_the_user_agent_and_accept() {
    install_wire_user_agent();
    let head = head_with(Some("Connection: close\r\nX-Plex-Token: t\r\nX-Plex-Language: en\r\n"), "GET");
    let host = host_of(&head).to_owned();
    assert_eq!(
        head,
        format!(
            "GET /x HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {WIRE_USER_AGENT}\r\nAccept: */*\r\n\
             Connection: close\r\nX-Plex-Token: t\r\nX-Plex-Language: en\r\n\r\n"
        )
    );
}

/// The media plane's block (`stream::redirect::open_following`): credential lines, then `Range`.
#[test]
fn the_media_plane_block_carries_the_credential_lines_then_the_range() {
    install_wire_user_agent();
    let head = head_with(Some("X-Plex-Token: t\r\nRange: bytes=1048576-\r\n"), "GET");
    let host = host_of(&head).to_owned();
    assert_eq!(
        head,
        format!(
            "GET /x HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {WIRE_USER_AGENT}\r\nAccept: */*\r\n\
             X-Plex-Token: t\r\nRange: bytes=1048576-\r\n\r\n"
        )
    );
}

#[test]
fn a_non_get_verb_is_written_as_given() {
    install_wire_user_agent();
    let head = head_with(Some("Connection: close\r\n"), "PUT");
    assert!(head.starts_with("PUT /x HTTP/1.1\r\nHost: "), "{head:?}");
}

/// A caller's own `Accept` replaces the default one.
#[test]
fn a_caller_accept_header_replaces_the_default_accept() {
    install_wire_user_agent();
    let head = head_with(Some("Accept: application/json\r\n"), "GET");
    let host = host_of(&head).to_owned();
    assert_eq!(
        head,
        format!("GET /x HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {WIRE_USER_AGENT}\r\nAccept: application/json\r\n\r\n")
    );
}

/// The default `Accept` is suppressed by a header NAMED `Accept`, not by a substring of the block: a
/// header that merely ends in `accept:` (`X-Accept:`) leaves it in place.
#[test]
fn an_x_accept_header_does_not_suppress_the_default_accept() {
    install_wire_user_agent();
    let head = head_with(Some("X-Accept: nothing\r\n"), "GET");
    assert!(head.contains("\r\nAccept: */*\r\n"), "{head:?}");
    assert!(head.contains("X-Accept: nothing\r\n"), "{head:?}");
}

/// Open `GET /x` against a loopback listener with `extra` as the caller's block, and report whether
/// the open was refused AND nothing was ever dialled: the listener never sees a connection.
fn refused_without_dialling(extra: &str) -> bool {
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    srv.set_nonblocking(true).expect("nonblocking");
    let port = srv.local_addr().unwrap().port();
    let host = std::ffi::CString::new("127.0.0.1").unwrap();
    let path = std::ffi::CString::new("/x").unwrap();
    let extra = std::ffi::CString::new(extra).unwrap();
    let mut hs = http_stream_boxed();
    let rv = http_open(&mut *hs, host.as_ptr(), port as c_int, path.as_ptr(), extra.as_ptr(), "GET");
    http_close(&mut *hs);
    // Give a connect that did happen a moment to land in the backlog.
    std::thread::sleep(std::time::Duration::from_millis(50));
    let dialled = matches!(srv.accept(), Ok(_));
    rv == -1 && !dialled
}

/// A caller's block cannot add a second `Host:` or `User-Agent:` to the head, nor end it early, nor
/// start another header from inside a value: the whole open is refused before a socket exists.
#[test]
fn a_block_naming_a_header_the_transport_writes_or_breaking_the_head_is_refused_before_dialling() {
    install_wire_user_agent();
    for extra in [
        "Host: evil.example\r\n",
        "User-Agent: other\r\n",
        "user-agent: other\r\n",
        "Content-Length: 5\r\n",
        "Transfer-Encoding: chunked\r\n",
        "X-Plex-Token: t\r\n\r\nGET /smuggled HTTP/1.1\r\n",
        "X-A: 1\nUser-Agent: other\r\n",
        "X-A: 1",
        "not a header\r\n",
    ] {
        assert!(refused_without_dialling(extra), "{extra:?}");
    }
}

#[test]
fn http_open_with_body_writes_content_length_and_payload_bytes() {
    use std::io::{Read, Write};
    install_wire_user_agent();
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    let body = b"<MediaContainer size=\"1\"/>";
    let expected_len = body.len();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = srv.accept().expect("accept");
        sock.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut req = Vec::new();
        let mut b = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            assert_eq!(sock.read(&mut b).unwrap(), 1);
            req.push(b[0]);
        }
        let head = String::from_utf8_lossy(&req).into_owned();
        assert!(head.contains(&format!("Content-Length: {expected_len}\r\n")), "{head:?}");
        let mut rx_body = vec![0u8; expected_len];
        sock.read_exact(&mut rx_body).expect("read exact body");
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .unwrap();
        (head, rx_body)
    });

    let host = std::ffi::CString::new("127.0.0.1").unwrap();
    let path = std::ffi::CString::new("/player/proxy/response?commandID=42").unwrap();
    let extra = std::ffi::CString::new("Connection: close\r\nContent-Type: text/xml; charset=utf-8\r\n").unwrap();
    let mut hs = http_stream_boxed();
    let rv = http_open_with_body(
        &mut *hs,
        host.as_ptr(),
        port as c_int,
        path.as_ptr(),
        extra.as_ptr(),
        "POST",
        body,
    );
    assert_eq!(rv, 0);
    assert_eq!(hs_status(&*hs), 200);
    let mut rx = [0u8; 8];
    let n = http_read(&mut *hs, rx.as_mut_ptr(), rx.len() as c_int);
    assert_eq!(n, 2);
    assert_eq!(&rx[..2], b"ok");
    http_close(&mut *hs);

    let (head, rx_body) = server.join().unwrap();
    assert!(head.starts_with("POST /player/proxy/response?commandID=42 HTTP/1.1\r\n"), "{head:?}");
    assert!(head.contains("Content-Type: text/xml; charset=utf-8\r\n"), "{head:?}");
    assert_eq!(rx_body, body);
}

#[test]
fn http_stream_plain_completes_keepalive_204_immediately_without_idle_wait() {
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = srv.accept().expect("accept");
        sock.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut req = Vec::new();
        let mut b = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            assert_eq!(sock.read(&mut b).unwrap(), 1);
            req.push(b[0]);
        }
        // 204 No Content without Content-Length and WITHOUT closing the TCP socket (keep-alive).
        sock.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
        sock.flush().unwrap();
        let _ = done_rx.recv_timeout(std::time::Duration::from_secs(5));
    });

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let started = std::time::Instant::now();
    let mut bytes = Vec::new();
    let end = http_stream_plain(
        "127.0.0.1",
        port as c_int,
        "/player/proxy/poll",
        &[],
        std::time::Duration::from_secs(10),
        &cancel,
        &mut |chunk| {
            bytes.extend_from_slice(chunk);
            true
        },
    );
    let elapsed = started.elapsed();
    let _ = done_tx.send(());
    server.join().unwrap();
    assert_eq!(end, crate::net::StreamEnd::Closed);
    assert!(bytes.is_empty());
    assert!(elapsed < std::time::Duration::from_secs(2), "204 must complete immediately, took {elapsed:?}");
}

#[test]
fn http_stream_plain_completes_connection_close_unframed_eof_and_rejects_keepalive_eof() {
    use std::io::{Read, Write};
    // 1. Connection: close without Content-Length finishes cleanly at EOF -> StreamEnd::Closed.
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = srv.accept().expect("accept");
        let mut req = [0u8; 1024];
        let _ = sock.read(&mut req);
        sock.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n<MediaContainer/>")
            .unwrap();
        sock.shutdown(std::net::Shutdown::Write).unwrap();
    });
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut got = Vec::new();
    let end = http_stream_plain(
        "127.0.0.1",
        port as c_int,
        "/player/proxy/poll",
        &[],
        std::time::Duration::from_secs(5),
        &cancel,
        &mut |chunk| {
            got.extend_from_slice(chunk);
            true
        },
    );
    server.join().unwrap();
    assert_eq!(end, crate::net::StreamEnd::Closed);
    assert_eq!(got, b"<MediaContainer/>");

    // 2. HTTP/1.1 keep-alive without Content-Length or chunked fails closed on EOF -> Transport.
    let srv2 = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port2 = srv2.local_addr().unwrap().port();
    let server2 = std::thread::spawn(move || {
        let (mut sock, _) = srv2.accept().expect("accept");
        let mut req = [0u8; 1024];
        let _ = sock.read(&mut req);
        sock.write_all(b"HTTP/1.1 200 OK\r\n\r\n<Partial/>").unwrap();
        sock.shutdown(std::net::Shutdown::Write).unwrap();
    });
    let mut got2 = Vec::new();
    let end2 = http_stream_plain(
        "127.0.0.1",
        port2 as c_int,
        "/player/proxy/poll",
        &[],
        std::time::Duration::from_secs(5),
        &cancel,
        &mut |chunk| {
            got2.extend_from_slice(chunk);
            true
        },
    );
    server2.join().unwrap();
    assert!(matches!(end2, crate::net::StreamEnd::Transport(_)), "{end2:?}");
}

#[test]
fn http_open_with_body_cancellable_aborts_before_dial_and_during_stalled_headers() {
    use std::io::Read;
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    srv.set_nonblocking(true).unwrap();
    let port = srv.local_addr().unwrap().port();
    let host = std::ffi::CString::new("127.0.0.1").unwrap();
    let path = std::ffi::CString::new("/player/proxy/response?commandID=55").unwrap();
    let extra = std::ffi::CString::new("Connection: close\r\n").unwrap();

    // 1. Pre-cancelled never dials.
    let cancel_pre = std::sync::atomic::AtomicBool::new(true);
    let mut hs = http_stream_boxed();
    let rv = http_open_with_body_cancellable(
        &mut *hs,
        host.as_ptr(),
        port as c_int,
        path.as_ptr(),
        extra.as_ptr(),
        "POST",
        &cancel_pre,
        b"<Response/>",
    );
    http_close(&mut *hs);
    assert_eq!(rv, -1);
    assert!(matches!(srv.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));

    // 2. Mid-header stall aborts promptly once cancel flips.
    srv.set_nonblocking(false).unwrap();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = plx_base::testnet::accept_client(&srv, plx_base::testnet::CLIENT_WAIT);
        let mut req = [0u8; 1024];
        let n = sock.read(&mut req).unwrap_or(0);
        assert!(n > 0, "server must observe request before stalling");
        let _ = seen_tx.send(());
        let _ = done_rx.recv_timeout(plx_base::testnet::CLIENT_WAIT);
    });
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_w = std::sync::Arc::clone(&cancel);
    let killer = std::thread::spawn(move || {
        seen_rx
            .recv_timeout(plx_base::testnet::CLIENT_WAIT)
            .expect("server did not observe client request in time");
        cancel_w.store(true, Ordering::Release);
    });
    let mut hs2 = http_stream_boxed();
    let started = std::time::Instant::now();
    let rv2 = http_open_with_body_cancellable(
        &mut *hs2,
        host.as_ptr(),
        port as c_int,
        path.as_ptr(),
        extra.as_ptr(),
        "POST",
        &cancel,
        b"<Response/>",
    );
    let elapsed = started.elapsed();
    http_close(&mut *hs2);
    killer.join().unwrap();
    let _ = done_tx.send(());
    server.join().unwrap();
    assert_eq!(rv2, -1);
    assert!(elapsed < std::time::Duration::from_secs(2), "cancel took {elapsed:?}");
}

#[test]
fn http_open_with_body_checkpoint_aborts_stalled_headers_when_checkpoint_stops_without_cancel() {
    use plx_base::checkpoint::{Checkpoint, Flow};
    use std::io::Read;

    struct ValidCheckpoint {
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        valid: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl Checkpoint for ValidCheckpoint {
        fn check(&mut self) -> Flow {
            if self.cancel.load(Ordering::Acquire) || !self.valid.load(Ordering::Acquire) {
                Flow::Stop
            } else {
                Flow::Continue {
                    next_check: Some(
                        std::time::Instant::now() + std::time::Duration::from_millis(50),
                    ),
                }
            }
        }
    }

    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    let host = std::ffi::CString::new("127.0.0.1").unwrap();
    let path = std::ffi::CString::new("/player/proxy/response?commandID=56").unwrap();
    let extra = std::ffi::CString::new("Connection: close\r\n").unwrap();

    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = plx_base::testnet::accept_client(&srv, plx_base::testnet::CLIENT_WAIT);
        let mut req = [0u8; 1024];
        let n = sock.read(&mut req).unwrap_or(0);
        assert!(n > 0, "server must observe request before stalling");
        let _ = seen_tx.send(());
        let _ = done_rx.recv_timeout(plx_base::testnet::CLIENT_WAIT);
    });

    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let valid = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let valid_w = std::sync::Arc::clone(&valid);
    let killer = std::thread::spawn(move || {
        seen_rx
            .recv_timeout(plx_base::testnet::CLIENT_WAIT)
            .expect("server did not observe client request in time");
        valid_w.store(false, Ordering::Release);
    });

    let mut gate = ValidCheckpoint {
        cancel: std::sync::Arc::clone(&cancel),
        valid,
    };
    let mut hs = http_stream_boxed();
    let started = std::time::Instant::now();
    let rv = http_open_with_body_checkpoint(
        &mut *hs,
        host.as_ptr(),
        port as c_int,
        path.as_ptr(),
        extra.as_ptr(),
        "POST",
        &mut gate,
        b"<Response/>",
    );
    let elapsed = started.elapsed();
    http_close(&mut *hs);
    killer.join().unwrap();
    let _ = done_tx.send(());
    server.join().unwrap();
    assert!(!cancel.load(Ordering::Acquire));
    assert_eq!(rv, -1);
    assert!(elapsed < std::time::Duration::from_secs(2), "checkpoint abort took {elapsed:?}");
}

#[test]
fn http_stream_plain_guarded_returns_refused_before_dial_and_on_mid_stream_invalidation() {
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    srv.set_nonblocking(true).unwrap();
    let port = srv.local_addr().unwrap().port();

    // 1. Pre-invalidated never dials.
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let pre_valid = std::sync::atomic::AtomicBool::new(false);
    let end_pre = http_stream_plain_guarded(
        "127.0.0.1",
        port as c_int,
        "/player/proxy/poll",
        &[],
        std::time::Duration::from_secs(15),
        &cancel,
        &|| pre_valid.load(Ordering::Acquire),
        &mut |_| true,
    );
    assert_eq!(end_pre, crate::net::StreamEnd::Refused);
    assert!(
        matches!(srv.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "pre-invalidated http_stream_plain_guarded must not dial"
    );

    // 2. Stalled response-head wait aborts within STREAM_CHECK_SLICE with StreamEnd::Refused.
    srv.set_nonblocking(false).unwrap();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let srv2 = srv.try_clone().unwrap();
    let server_head = std::thread::spawn(move || {
        let (mut sock, _) = plx_base::testnet::accept_client(&srv2, plx_base::testnet::CLIENT_WAIT);
        let mut req = [0u8; 1024];
        let n = sock.read(&mut req).unwrap_or(0);
        assert!(n > 0, "server must observe poll GET before stalling");
        let _ = seen_tx.send(());
        let _ = done_rx.recv_timeout(plx_base::testnet::CLIENT_WAIT);
    });

    let valid_head = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let valid_head_w = std::sync::Arc::clone(&valid_head);
    let killer_head = std::thread::spawn(move || {
        seen_rx
            .recv_timeout(plx_base::testnet::CLIENT_WAIT)
            .expect("server did not observe poll GET in time");
        valid_head_w.store(false, Ordering::Release);
    });

    let started_head = std::time::Instant::now();
    let end_head = http_stream_plain_guarded(
        "127.0.0.1",
        port as c_int,
        "/player/proxy/poll",
        &[],
        std::time::Duration::from_secs(15),
        &cancel,
        &|| valid_head.load(Ordering::Acquire),
        &mut |_| true,
    );
    let elapsed_head = started_head.elapsed();
    killer_head.join().unwrap();
    let _ = done_tx.send(());
    server_head.join().unwrap();
    assert!(!cancel.load(Ordering::Acquire));
    assert_eq!(end_head, crate::net::StreamEnd::Refused);
    assert!(
        elapsed_head < std::time::Duration::from_secs(2),
        "stalled plaintext header poll abort took {elapsed_head:?}"
    );

    // 3. Stalled body read after 200 OK aborts within STREAM_CHECK_SLICE with StreamEnd::Refused.
    let (body_seen_tx, body_seen_rx) = std::sync::mpsc::channel();
    let (body_done_tx, body_done_rx) = std::sync::mpsc::channel();
    let server_body = std::thread::spawn(move || {
        let (mut sock, _) = plx_base::testnet::accept_client(&srv, plx_base::testnet::CLIENT_WAIT);
        let mut req = [0u8; 1024];
        let n = sock.read(&mut req).unwrap_or(0);
        assert!(n > 0);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhi")
            .unwrap();
        let _ = sock.flush();
        let _ = body_seen_tx.send(());
        let _ = body_done_rx.recv_timeout(plx_base::testnet::CLIENT_WAIT);
    });

    let valid_body = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let valid_body_w = std::sync::Arc::clone(&valid_body);
    let killer_body = std::thread::spawn(move || {
        body_seen_rx
            .recv_timeout(plx_base::testnet::CLIENT_WAIT)
            .expect("server did not write initial body bytes in time");
        valid_body_w.store(false, Ordering::Release);
    });

    let started_body = std::time::Instant::now();
    let mut got = Vec::new();
    let end_body = http_stream_plain_guarded(
        "127.0.0.1",
        port as c_int,
        "/player/proxy/poll",
        &[],
        std::time::Duration::from_secs(15),
        &cancel,
        &|| valid_body.load(Ordering::Acquire),
        &mut |chunk| {
            got.extend_from_slice(chunk);
            true
        },
    );
    let elapsed_body = started_body.elapsed();
    killer_body.join().unwrap();
    let _ = body_done_tx.send(());
    server_body.join().unwrap();
    assert_eq!(got, b"hi");
    assert_eq!(end_body, crate::net::StreamEnd::Refused);
    assert!(
        elapsed_body < std::time::Duration::from_secs(2),
        "stalled plaintext body poll abort took {elapsed_body:?}"
    );
}

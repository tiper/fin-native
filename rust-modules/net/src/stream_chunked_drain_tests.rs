//! Chunked trailer parsing and drain_available's partial-chunk/partial-trailer behavior.

use super::*;
#[allow(unused_imports)]
use super::test_support::*;
use plx_base::testnet::{accept_client, CLIENT_WAIT};

#[test]
fn drain_available_returns_immediately_when_the_body_is_already_done() {
    with_keepalive_listener(
        |port, _, _| {
            let host = std::ffi::CString::new("127.0.0.1").unwrap();
            let path = std::ffi::CString::new("/seg").unwrap();
            let mut hs = http_stream_boxed();
            assert_eq!(
                http_open(
                    &mut *hs,
                    host.as_ptr(),
                    port as c_int,
                    path.as_ptr(),
                    std::ptr::null(),
                    "GET",
                ),
                0
            );
            drain_body(&mut *hs);
            let started = std::time::Instant::now();
            let mut dst = [0u8; 32];
            let n = http_drain_available(&mut *hs, &mut dst);
            assert!(n <= 0);
            assert!(
                started.elapsed() < std::time::Duration::from_millis(200),
                "drain must not wait out SO_RCVTIMEO on an already-finished body"
            );
            http_close(&mut *hs);
        },
        b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nABCDEFGH",
    );
}

#[test]
fn named_chunked_trailers_reuse_one_accept() {
    with_keepalive_listener(
        |port, accepts, requests| {
            let host = std::ffi::CString::new("127.0.0.1").unwrap();
            let path = std::ffi::CString::new("/seg").unwrap();
            let mut hs = http_stream_boxed();
            assert_eq!(
                http_open(
                    &mut *hs,
                    host.as_ptr(),
                    port as c_int,
                    path.as_ptr(),
                    std::ptr::null(),
                    "GET",
                ),
                0
            );
            drain_body(&mut *hs);
            assert_eq!(
                http_open(
                    &mut *hs,
                    host.as_ptr(),
                    port as c_int,
                    path.as_ptr(),
                    std::ptr::null(),
                    "GET",
                ),
                0
            );
            drain_body(&mut *hs);
            assert_eq!(accepts.load(std::sync::atomic::Ordering::Acquire), 1);
            assert_eq!(requests.load(std::sync::atomic::Ordering::Acquire), 2);
            http_close(&mut *hs);
        },
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nABCDEFGH\r\n0\r\nExpires: never\r\n\r\n",
    );
}

#[test]
fn incomplete_chunked_trailers_do_not_reuse_the_fd() {
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    let accepts = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|sc| {
        sc.spawn(|| {
            for _ in 0..2 {
                let (mut s, _) = accept_client(&srv, CLIENT_WAIT);
                let _ = s.set_read_timeout(Some(CLIENT_WAIT));
                accepts.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nABCDEFGH\r\n0\r\nFoo: ",
                );
                let _ = s.shutdown(std::net::Shutdown::Write);
            }
        });
        let host = std::ffi::CString::new("127.0.0.1").unwrap();
        let path = std::ffi::CString::new("/seg").unwrap();
        let mut hs = http_stream_boxed();
        assert_eq!(
            http_open(
                &mut *hs,
                host.as_ptr(),
                port as c_int,
                path.as_ptr(),
                std::ptr::null(),
                "GET",
            ),
            0
        );
        drain_body(&mut *hs);
        let second = http_open(
            &mut *hs,
            host.as_ptr(),
            port as c_int,
            path.as_ptr(),
            std::ptr::null(),
            "GET",
        );
        assert_eq!(
            second, 0,
            "a poisoned keep-alive must redial, not parse trailers"
        );
        drain_body(&mut *hs);
        assert_eq!(
            accepts.load(std::sync::atomic::Ordering::Acquire),
            2,
            "incomplete trailers must not reuse the fd"
        );
        http_close(&mut *hs);
    });
}

#[test]
fn chunked_drain_completes_trailers_split_across_two_writes() {
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    let accepts = std::sync::atomic::AtomicUsize::new(0);
    let first_drain = std::sync::Barrier::new(2);
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let (mut s, _) = accept_client(&srv, CLIENT_WAIT);
            let _ = s.set_read_timeout(Some(CLIENT_WAIT));
            accepts.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nABCDEFGH\r\n0\r\nFoo: ",
            );
            first_drain.wait();
            let _ = s.write_all(b"bar\r\n\r\n");
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nABCDEFGH\r\n0\r\n\r\n",
            );
        });
        let host = std::ffi::CString::new("127.0.0.1").unwrap();
        let path = std::ffi::CString::new("/seg").unwrap();
        let mut hs = http_stream_boxed();
        assert_eq!(
            http_open(
                &mut *hs,
                host.as_ptr(),
                port as c_int,
                path.as_ptr(),
                std::ptr::null(),
                "GET",
            ),
            0
        );
        let mut body = [0u8; 8];
        assert_eq!(http_read(&mut *hs, body.as_mut_ptr(), 8), 8);
        let started = std::time::Instant::now();
        let mut dst = [0u8; 32];
        let n = http_drain_available(&mut *hs, &mut dst);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "drain must not wait out SO_RCVTIMEO on a partial trailer"
        );
        assert!(n <= 0);
        assert!(
            !http_body_done(&mut *hs),
            "a split trailer must not mark the body done before the rest arrives"
        );
        first_drain.wait();
        let started = std::time::Instant::now();
        while !http_body_done(&mut *hs) {
            assert!(
                started.elapsed() < std::time::Duration::from_millis(200),
                "the second trailer fragment must complete without a blocking recv"
            );
            let n = http_drain_available(&mut *hs, &mut dst);
            assert!(n >= 0, "split trailers are not a transport error");
            if n == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        assert_eq!(
            http_open(
                &mut *hs,
                host.as_ptr(),
                port as c_int,
                path.as_ptr(),
                std::ptr::null(),
                "GET",
            ),
            0
        );
        drain_body(&mut *hs);
        assert_eq!(
            accepts.load(std::sync::atomic::Ordering::Acquire),
            1,
            "trailers split across two writes must still reuse the fd"
        );
        http_close(&mut *hs);
    });
}

#[test]
fn chunked_drain_completes_trailers_split_after_field_before_blank_line() {
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    let accepts = std::sync::atomic::AtomicUsize::new(0);
    let first_drain = std::sync::Barrier::new(2);
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let (mut s, _) = accept_client(&srv, CLIENT_WAIT);
            let _ = s.set_read_timeout(Some(CLIENT_WAIT));
            accepts.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nABCDEFGH\r\n0\r\nFoo: bar",
            );
            first_drain.wait();
            let _ = s.write_all(b"\r\n\r\n");
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nABCDEFGH\r\n0\r\n\r\n",
            );
        });
        let host = std::ffi::CString::new("127.0.0.1").unwrap();
        let path = std::ffi::CString::new("/seg").unwrap();
        let mut hs = http_stream_boxed();
        assert_eq!(
            http_open(
                &mut *hs,
                host.as_ptr(),
                port as c_int,
                path.as_ptr(),
                std::ptr::null(),
                "GET",
            ),
            0
        );
        let mut body = [0u8; 8];
        assert_eq!(http_read(&mut *hs, body.as_mut_ptr(), 8), 8);
        let started = std::time::Instant::now();
        let mut dst = [0u8; 32];
        let n = http_drain_available(&mut *hs, &mut dst);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "drain must not wait out SO_RCVTIMEO on a partial trailer"
        );
        assert!(n <= 0);
        assert!(
            !http_body_done(&mut *hs),
            "splitting after Foo: bar and before the blank line must not finish the body"
        );
        first_drain.wait();
        let started = std::time::Instant::now();
        while !http_body_done(&mut *hs) {
            assert!(
                started.elapsed() < std::time::Duration::from_millis(200),
                "the blank-line fragment must complete without a blocking recv"
            );
            let n = http_drain_available(&mut *hs, &mut dst);
            assert!(n >= 0, "split trailers are not a transport error");
            if n == 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        assert_eq!(
            http_open(
                &mut *hs,
                host.as_ptr(),
                port as c_int,
                path.as_ptr(),
                std::ptr::null(),
                "GET",
            ),
            0
        );
        drain_body(&mut *hs);
        assert_eq!(
            accepts.load(std::sync::atomic::Ordering::Acquire),
            1,
            "a trailer split after the field must still reuse the fd"
        );
        http_close(&mut *hs);
    });
}

#[test]
fn chunked_drain_returns_immediately_when_the_peer_stalls_after_a_partial_chunk() {
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let (mut s, _) = accept_client(&srv, CLIENT_WAIT);
            let _ = s.set_read_timeout(Some(CLIENT_WAIT));
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ =
                s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nABCD");
            ready.wait();
            std::thread::sleep(std::time::Duration::from_millis(400));
        });
        let host = std::ffi::CString::new("127.0.0.1").unwrap();
        let path = std::ffi::CString::new("/seg").unwrap();
        let mut hs = http_stream_boxed();
        assert_eq!(
            http_open(
                &mut *hs,
                host.as_ptr(),
                port as c_int,
                path.as_ptr(),
                std::ptr::null(),
                "GET",
            ),
            0
        );
        ready.wait();
        let started = std::time::Instant::now();
        let mut dst = [0u8; 32];
        let n = http_drain_available(&mut *hs, &mut dst);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "drain must not wait out SO_RCVTIMEO on a stalled chunked body"
        );
        assert!(n >= 0);
        http_close(&mut *hs);
    });
}

#[test]
fn chunked_drain_does_not_block_waiting_for_the_next_size_line() {
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let (mut s, _) = accept_client(&srv, CLIENT_WAIT);
            let _ = s.set_read_timeout(Some(CLIENT_WAIT));
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nABCDEFGH\r\n",
            );
            std::thread::sleep(std::time::Duration::from_millis(400));
        });
        let host = std::ffi::CString::new("127.0.0.1").unwrap();
        let path = std::ffi::CString::new("/seg").unwrap();
        let mut hs = http_stream_boxed();
        assert_eq!(
            http_open(
                &mut *hs,
                host.as_ptr(),
                port as c_int,
                path.as_ptr(),
                std::ptr::null(),
                "GET",
            ),
            0
        );
        let mut body = [0u8; 8];
        let got = http_read(&mut *hs, body.as_mut_ptr(), 8);
        assert_eq!(got, 8);
        let started = std::time::Instant::now();
        let mut dst = [0u8; 32];
        let n = http_drain_available(&mut *hs, &mut dst);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "drain must not block for the next chunk-size line"
        );
        assert!(n <= 0);
        http_close(&mut *hs);
    });
}

#[test]
fn mid_body_eof_is_a_transport_error() {
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let (mut s, _) = accept_client(&srv, CLIENT_WAIT);
            let _ = s.set_read_timeout(Some(CLIENT_WAIT));
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\nABCDEFGH");
            let _ = s.shutdown(std::net::Shutdown::Write);
        });
        let host = std::ffi::CString::new("127.0.0.1").unwrap();
        let path = std::ffi::CString::new("/seg").unwrap();
        let mut hs = http_stream_boxed();
        assert_eq!(
            http_open(
                &mut *hs,
                host.as_ptr(),
                port as c_int,
                path.as_ptr(),
                std::ptr::null(),
                "GET",
            ),
            0
        );
        let mut buf = [0u8; 16];
        let n = http_read(&mut *hs, buf.as_mut_ptr(), 8);
        assert_eq!(n, 8);
        let n = http_read(&mut *hs, buf.as_mut_ptr(), 8);
        assert!(n < 0, "peer FIN before Content-Length is not clean EOF");
        http_close(&mut *hs);
    });
}

#[test]
fn drain_mid_body_eof_is_a_transport_error() {
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let (mut s, _) = accept_client(&srv, CLIENT_WAIT);
            let _ = s.set_read_timeout(Some(CLIENT_WAIT));
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\nABCDEFGH");
            let _ = s.shutdown(std::net::Shutdown::Write);
        });
        let host = std::ffi::CString::new("127.0.0.1").unwrap();
        let path = std::ffi::CString::new("/seg").unwrap();
        let mut hs = http_stream_boxed();
        assert_eq!(
            http_open(
                &mut *hs,
                host.as_ptr(),
                port as c_int,
                path.as_ptr(),
                std::ptr::null(),
                "GET",
            ),
            0
        );
        let mut dst = [0u8; 32];
        let mut got = 0i32;
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_millis(200) {
            let n = http_drain_available(&mut *hs, &mut dst);
            if n < 0 {
                assert!(got > 0, "FIN must not hide the bytes already in buf");
                http_close(&mut *hs);
                return;
            }
            got += n;
        }
        panic!("park-time mid-body FIN must surface as a drain error, not idle-done");
    });
}

/// A keep-alive chunked response whose last chunk the drain has already consumed is finished: a
/// blocking read after it is the clean end of the body, answered at once. It used to parse chunk
/// framing off the finished response, wait out the socket's idle bound on the connection the server
/// keeps open, and fail as a transport error (`EAGAIN`) at the very end of a live stream.
#[test]
fn a_read_after_the_drain_consumed_the_last_chunk_is_a_clean_end() {
    with_keepalive_listener(
        |port, _, _| {
            let host = std::ffi::CString::new("127.0.0.1").unwrap();
            let path = std::ffi::CString::new("/live").unwrap();
            let mut hs = http_stream_boxed();
            assert_eq!(
                http_open(&mut *hs, host.as_ptr(), port as c_int, path.as_ptr(), std::ptr::null(), "GET"),
                0
            );
            drain_body(&mut *hs);
            assert!(http_body_done(&*hs), "the drain consumed the terminating chunk");
            let started = std::time::Instant::now();
            let mut dst = [0u8; 32];
            let wake = Some(started + std::time::Duration::from_millis(300));
            let n = http_read_until(&mut *hs, dst.as_mut_ptr(), dst.len() as c_int, wake, &mut NoCheckpoint);
            assert_eq!(n, 0, "a finished body reads as end of stream");
            assert!(started.elapsed() < std::time::Duration::from_millis(200), "and does not wait on the open socket");
            http_close(&mut *hs);
        },
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nABCDEFGH\r\n0\r\n\r\n",
    );
}

#[test]
fn hs_next_chunk_rejects_oversized_hex_chunk_size_without_overflow() {
    let parse_buffered = |line: &[u8]| -> Result<Option<i64>, c_int> {
        let mut hs = http_stream_boxed();
        hs.buf[..line.len()].copy_from_slice(line);
        hs.bpos = 0;
        hs.blen = line.len() as c_int;
        unsafe { hs_next_chunk(&mut *hs, Some(Instant::now()), &mut Pacer::new(&mut NoCheckpoint)) }
    };

    // 13 hex digits is the maximum valid chunk-size line (fits in i64 without overflow).
    assert_eq!(parse_buffered(b"fffffffffffff\r\n"), Ok(Some(0x000f_ffff_ffff_ffff)));
    // 14 hex digits exceeds the digit cap.
    assert_eq!(parse_buffered(b"10000000000000\r\n"), Err(-1));
    // 17 hex digits would overflow i64 (panic in debug, wrap in release) if unbounded.
    assert_eq!(parse_buffered(b"fffffffffffffffff\r\n"), Err(-1));
}

#[test]
fn oversized_chunk_size_line_fails_read_and_drain_and_closes_stream() {
    let malformed = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffffffffffffffff\r\nABCDEFGH\r\n0\r\n\r\n";

    // Blocking read path: rejection discards unread framing and stays failed across repeat reads/drains.
    with_keepalive_listener(
        |port, _, _| {
            let host = std::ffi::CString::new("127.0.0.1").unwrap();
            let path = std::ffi::CString::new("/bad-read").unwrap();
            let mut hs = http_stream_boxed();
            assert_eq!(
                http_open(&mut *hs, host.as_ptr(), port as c_int, path.as_ptr(), std::ptr::null(), "GET"),
                0
            );
            let mut dst = [0u8; 32];
            let n = http_read(&mut *hs, dst.as_mut_ptr(), dst.len() as c_int);
            assert_eq!(n, -1, "oversized chunk-size line must fail http_read");
            assert_eq!(hs.keep_alive, 0, "malformed chunk framing must disable keep-alive");
            assert!(hs.fd() < 0, "malformed chunk framing must close the stream");
            assert_eq!(hs.bpos, hs.blen, "unread buffered framing must be discarded");
            assert_eq!(
                http_read(&mut *hs, dst.as_mut_ptr(), dst.len() as c_int),
                -1,
                "repeat http_read after framing rejection must keep failing"
            );
            assert_eq!(
                http_drain_available(&mut *hs, &mut dst),
                -1,
                "subsequent http_drain_available after framing rejection must keep failing"
            );
            http_close(&mut *hs);
        },
        malformed,
    );

    // Non-blocking drain path: rejection discards unread framing and stays failed across repeat drains/reads.
    with_keepalive_listener(
        |port, _, _| {
            let host = std::ffi::CString::new("127.0.0.1").unwrap();
            let path = std::ffi::CString::new("/bad-drain").unwrap();
            let mut hs = http_stream_boxed();
            assert_eq!(
                http_open(&mut *hs, host.as_ptr(), port as c_int, path.as_ptr(), std::ptr::null(), "GET"),
                0
            );
            let mut dst = [0u8; 32];
            let n = http_drain_available(&mut *hs, &mut dst);
            assert_eq!(n, -1, "oversized chunk-size line must fail http_drain_available");
            assert_eq!(hs.keep_alive, 0, "malformed chunk framing must disable keep-alive");
            assert!(hs.fd() < 0, "malformed chunk framing must close the stream");
            assert_eq!(hs.bpos, hs.blen, "unread buffered framing must be discarded");
            assert_eq!(
                http_drain_available(&mut *hs, &mut dst),
                -1,
                "repeat http_drain_available after framing rejection must not parse leftover hex"
            );
            assert_eq!(
                http_read(&mut *hs, dst.as_mut_ptr(), dst.len() as c_int),
                -1,
                "subsequent http_read after framing rejection must keep failing"
            );
            http_close(&mut *hs);
        },
        malformed,
    );

    // Reopening the same HttpStream after framing rejection clears the latch.
    use std::io::{Read, Write};
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let (mut s1, _) = accept_client(&srv, CLIENT_WAIT);
            let _ = s1.set_read_timeout(Some(CLIENT_WAIT));
            let mut buf = [0u8; 1024];
            let _ = s1.read(&mut buf);
            let _ = s1.write_all(malformed);
            let _ = s1.shutdown(std::net::Shutdown::Write);

            let (mut s2, _) = accept_client(&srv, CLIENT_WAIT);
            let _ = s2.set_read_timeout(Some(CLIENT_WAIT));
            let _ = s2.read(&mut buf);
            let _ = s2.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nGOOD\r\n0\r\n\r\n",
            );
        });
        let host = std::ffi::CString::new("127.0.0.1").unwrap();
        let path = std::ffi::CString::new("/reopen").unwrap();
        let mut hs = http_stream_boxed();
        assert_eq!(
            http_open(&mut *hs, host.as_ptr(), port as c_int, path.as_ptr(), std::ptr::null(), "GET"),
            0
        );
        let mut dst = [0u8; 32];
        assert_eq!(http_drain_available(&mut *hs, &mut dst), -1);
        assert_eq!(http_drain_available(&mut *hs, &mut dst), -1);
        assert_eq!(
            http_open(&mut *hs, host.as_ptr(), port as c_int, path.as_ptr(), std::ptr::null(), "GET"),
            0,
            "a subsequent http_open on the same HttpStream must clear framing_failed"
        );
        let got = http_read(&mut *hs, dst.as_mut_ptr(), dst.len() as c_int);
        assert_eq!(got, 4);
        assert_eq!(&dst[..4], b"GOOD");
        http_close(&mut *hs);
    });
}


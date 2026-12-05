use super::*;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out =
        format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

fn served_within(answer: Vec<u8>, hold: Duration, t: Timeouts) -> Result<String, StrictGetFailure> {
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = srv.local_addr().unwrap().port();
    let th = plx_base::testnet::serve_once(srv, plx_base::testnet::CLIENT_WAIT, move |mut sock| {
        let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
        let mut seen = Vec::new();
        let mut buf = [0u8; 4096];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            match sock.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        std::thread::sleep(hold);
        let _ = sock.write_all(&answer);
    });
    let got = strict_get_within(&format!("http://127.0.0.1:{port}/relays.json"), t);
    th.join().unwrap();
    got
}

fn served(answer: Vec<u8>) -> Result<String, StrictGetFailure> {
    served_within(answer, Duration::ZERO, STRICT)
}

#[test]
fn the_deadlines_and_the_body_bound_are_the_sdks() {
    assert_eq!((STRICT.connect_s, STRICT.total_s, STRICT.total_ms), (5, 5, 0));
    assert_eq!(STRICT_BODY_BYTES, 65_536);
}

#[test]
fn a_200_with_text_is_its_body() {
    let _serial = plx_base::testlock::serial();
    if !curl_ready() { return; }
    assert_eq!(served(reply("200 OK", "", br#"{"relays":[]}"#)), Ok(r#"{"relays":[]}"#.to_owned()));
}

#[test]
fn a_redirect_fails_and_is_not_followed() {
    let _serial = plx_base::testlock::serial();
    if !curl_ready() { return; }
    let got = served(reply("301 Moved Permanently", "Location: http://127.0.0.1:9/elsewhere\r\n", b""));
    assert_eq!(got, Err(StrictGetFailure::Status(301)));
}

#[test]
fn any_status_but_200_fails() {
    let _serial = plx_base::testlock::serial();
    if !curl_ready() { return; }
    assert_eq!(served(reply("404 Not Found", "", b"{}")), Err(StrictGetFailure::Status(404)));
    assert_eq!(served(reply("204 No Content", "", b"")), Err(StrictGetFailure::Status(204)));
}

#[test]
fn a_body_of_the_bound_passes_and_one_byte_more_fails() {
    let _serial = plx_base::testlock::serial();
    if !curl_ready() { return; }
    let full = vec![b'a'; STRICT_BODY_BYTES];
    assert_eq!(served(reply("200 OK", "", &full)).map(|body| body.len()), Ok(STRICT_BODY_BYTES));
    let over = vec![b'a'; STRICT_BODY_BYTES + 1];
    match served(reply("200 OK", "", &over)) {
        Err(StrictGetFailure::Request(failure)) => assert!(failure.too_large(), "{failure:?}"),
        other => panic!("a body past the bound must fail as too large: {other:?}"),
    }
}

#[test]
fn a_body_that_is_not_utf8_fails() {
    let _serial = plx_base::testlock::serial();
    if !curl_ready() { return; }
    assert_eq!(served(reply("200 OK", "", b"\xff\xfe")), Err(StrictGetFailure::NotText));
}

#[test]
fn a_server_that_stays_silent_fails_at_the_deadline() {
    let _serial = plx_base::testlock::serial();
    if !curl_ready() { return; }
    let short = Timeouts { connect_s: 1, total_s: 1, total_ms: 0, low_speed_bps: 0, low_speed_s: 0 };
    let began = Instant::now();
    let got = served_within(reply("200 OK", "", b"{}"), Duration::from_secs(3), short);
    match got {
        Err(StrictGetFailure::Request(failure)) => assert_eq!(failure.cause, RequestError::TimedOut, "{failure:?}"),
        other => panic!("a silent server must time out: {other:?}"),
    }
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
}

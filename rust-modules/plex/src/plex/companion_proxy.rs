//! Outbound Plex Media Server Companion long-poll (`/player/proxy/poll`) and reply
//! (`/player/proxy/response`) client for owned, non-ephemeral servers.
//!
//! Against Plex Media Server `1.43.5`:
//! * `GET /player/proxy/poll` sends `client.pms_headers` (the seven `identity_fields` plus
//!   `X-Plex-Language`, omitting `X-Plex-Provides`)
//!   plus `wait=1`, `commandID`, `deviceClass=tv`, `protocolVersion=3`, and
//!   `protocolCapabilities=timeline,playback,navigation,mirror,playqueues`.
//! * `POST /player/proxy/response` correlates by `?commandID=<id>` (and optional
//!   `X-Plex-Target-Client-Identifier`) and carries the raw XML response body (`&[]` on `204`).

use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Long-poll idle timeout (above PMS's ~30 s hold so quiet polls return cleanly rather than
/// tripping spurious transport backoff).
pub const PROXY_POLL_IDLE: Duration = Duration::from_secs(75);

/// Maximum XML bytes accepted from one `/player/proxy/poll` response (aligned with
/// `wire::MAX_HTTP_BODY_BYTES`).
pub const MAX_PROXY_POLL_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyPollOutcome {
    Ok { xml_bytes: Vec<u8> },
    Status(u16),
    Cancelled,
    StaleGrant,
    Transport,
}

/// Select the owned, non-ephemeral, authenticated PMS slot for `/player/proxy/poll`,
/// preferring `servers::current()` when eligible, else the first matching slot in `servers::ids()`.
pub fn select_proxy_server() -> Option<super::ServerId> {
    let eligible = |sid: super::ServerId| -> bool {
        super::servers::facts(sid).is_some_and(|f| f.owned)
            && !super::servers::is_ephemeral(sid)
            && super::servers::client_for(sid).is_some_and(|c| c.has_token())
    };
    let current = super::servers::current();
    if current != super::ServerId::UNSET && eligible(current) {
        return Some(current);
    }
    super::servers::ids().find(|&sid| eligible(sid))
}

/// Perform one blocking `GET /player/proxy/poll?wait=1...` turn against `client`.
///
/// When `expected_grant` is `Some(grant)`, snapshots the token atomically only while `client`'s
/// `grant_epoch` equals `grant`; a mismatch returns [`ProxyPollOutcome::StaleGrant`] without
/// issuing any HTTP request.
pub fn poll_once(
    client: &super::Client,
    command_id: u64,
    expected_grant: Option<u32>,
    cancel: &AtomicBool,
) -> ProxyPollOutcome {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return ProxyPollOutcome::Cancelled;
    }
    if client.data_io_disabled() {
        return ProxyPollOutcome::Transport;
    }
    let q = super::client::QueryBuilder::new("/player/proxy/poll")
        .int("wait", 1)
        .int("commandID", i64::try_from(command_id).unwrap_or(i64::MAX))
        .str("deviceClass", "tv")
        .int("protocolVersion", 3)
        .str(
            "protocolCapabilities",
            "timeline,playback,navigation,mirror,playqueues",
        );
    let built = q.build();
    let path = match expected_grant {
        Some(grant) => match client.with_token_for_grant(&built, grant) {
            Some(p) => p,
            None => return ProxyPollOutcome::StaleGrant,
        },
        None => match client.with_nonempty_token(&built) {
            Some(p) => p,
            None => return ProxyPollOutcome::Transport,
        },
    };
    let hdrs = client.pms_headers(&["Accept: application/xml", "Connection: close"]);
    let hdr_refs: Vec<&str> = hdrs.iter().map(String::as_str).collect();
    let mut buf = Vec::new();
    let mut overflowed = false;
    let still_valid = || {
        !client.data_io_disabled()
            && expected_grant.map_or_else(
                || client.has_token(),
                |grant| client.has_token() && client.grant_epoch() == grant,
            )
    };
    let end = crate::http::stream_if(
        client.origin(),
        &path,
        &hdr_refs,
        client.resolve_pin(),
        PROXY_POLL_IDLE,
        cancel,
        &still_valid,
        &mut |chunk| {
            if buf.len().saturating_add(chunk.len()) > MAX_PROXY_POLL_BYTES {
                overflowed = true;
                return false;
            }
            buf.extend_from_slice(chunk);
            true
        },
    );
    if overflowed {
        return ProxyPollOutcome::Transport;
    }
    match end {
        crate::http::StreamEnd::Closed => ProxyPollOutcome::Ok { xml_bytes: buf },
        crate::http::StreamEnd::Status(204) => ProxyPollOutcome::Ok {
            xml_bytes: Vec::new(),
        },
        crate::http::StreamEnd::Status(s) => ProxyPollOutcome::Status(s),
        crate::http::StreamEnd::Cancelled => ProxyPollOutcome::Cancelled,
        crate::http::StreamEnd::Refused if expected_grant.is_some() && !still_valid() => {
            ProxyPollOutcome::StaleGrant
        }
        crate::http::StreamEnd::Consumer
        | crate::http::StreamEnd::Idle
        | crate::http::StreamEnd::Refused
        | crate::http::StreamEnd::Unsupported
        | crate::http::StreamEnd::Transport(_) => ProxyPollOutcome::Transport,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxySendOutcome {
    Sent,
    StaleGrant,
    Cancelled,
    Failed,
}

/// Post a Companion command reply back to PMS via `POST /player/proxy/response?commandID=<id>`.
pub fn send_proxy_response(
    client: &super::Client,
    proxy_cmd_id: &str,
    target_client_id: Option<&str>,
    reply_status: u16,
    content_type: &str,
    body: &[u8],
    expected_grant: Option<u32>,
    cancel: &AtomicBool,
) -> ProxySendOutcome {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return ProxySendOutcome::Cancelled;
    }
    if proxy_cmd_id.is_empty() {
        return ProxySendOutcome::Failed;
    }
    let path = super::client::QueryBuilder::new("/player/proxy/response")
        .str("commandID", proxy_cmd_id)
        .opt_str(
            "X-Plex-Target-Client-Identifier",
            target_client_id.unwrap_or(""),
        )
        .build();
    let ct = content_type.trim();
    let is_xml = reply_status != 204
        && (ct.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("text/xml"))
            || ct
                .get(..15)
                .is_some_and(|p| p.eq_ignore_ascii_case("application/xml")));
    let hdrs: &[&str] = if is_xml {
        &["Content-Type: text/xml; charset=utf-8"]
    } else {
        &[]
    };
    let payload = if reply_status == 204 { &[][..] } else { body };
    match client.post_body_cancellable_for_grant(&path, hdrs, payload, expected_grant, cancel) {
        super::client::PostGrantOutcome::Status(status) if (200..300).contains(&status) => {
            ProxySendOutcome::Sent
        }
        super::client::PostGrantOutcome::Status(_) | super::client::PostGrantOutcome::Transport => {
            ProxySendOutcome::Failed
        }
        super::client::PostGrantOutcome::PreSendRefused => ProxySendOutcome::StaleGrant,
        super::client::PostGrantOutcome::Cancelled => ProxySendOutcome::Cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::super::origin::Origin;
    use super::super::servers::{
        describe, register_ephemeral_companion_with_client_id, register_pinned_with_client_id,
        reset_for_test, set_current, ConnectionFacts, GrantEvidence, ServerId,
    };
    use super::super::Client;
    use super::*;

    #[test]
    fn select_proxy_server_skips_shared_ephemeral_and_tokenless_slots() {
        let _serial = plx_base::testlock::serial();
        let _session = crate::plex::session::TempSession::new("proxy-select");
        reset_for_test();

        assert_eq!(select_proxy_server(), None);

        let shared = register_pinned_with_client_id(
            "shared-m",
            &Origin::parse("https://127-0-0-1.h4sh.plex.direct:32401").unwrap(),
            "tok-shared",
            None,
            "cid-test",
            ConnectionFacts::default(),
        );
        describe(
            shared,
            "Friend",
            "friend",
            GrantEvidence::outside(),
        );
        set_current(shared);
        assert_eq!(select_proxy_server(), None, "shared server must never run proxy poll");

        let eph = register_ephemeral_companion_with_client_id(
            "eph-m",
            &Origin::parse("https://guest.example.invalid:32402").unwrap(),
            "tok-eph",
            None,
            "cid-test",
        );
        describe(
            eph,
            "Guest",
            "guest",
            GrantEvidence::ours(),
        );
        set_current(eph);
        assert_eq!(
            select_proxy_server(),
            None,
            "ephemeral companion slot must never run proxy poll even when marked owned"
        );

        let owned_a = register_pinned_with_client_id(
            "owned-a",
            &Origin::parse("https://127-0-0-1.h4sh.plex.direct:32403").unwrap(),
            "tok-a",
            None,
            "cid-test",
            ConnectionFacts::default(),
        );
        describe(
            owned_a,
            "Home A",
            "home-a",
            GrantEvidence::ours(),
        );
        assert_eq!(
            select_proxy_server(),
            Some(owned_a),
            "falls back to first owned non-ephemeral slot when current is ineligible"
        );

        let owned_b = register_pinned_with_client_id(
            "owned-b",
            &Origin::parse("https://127-0-0-1.h4sh.plex.direct:32404").unwrap(),
            "tok-b",
            None,
            "cid-test",
            ConnectionFacts::default(),
        );
        describe(
            owned_b,
            "Home B",
            "home-b",
            GrantEvidence::ours(),
        );
        set_current(owned_b);
        assert_eq!(select_proxy_server(), Some(owned_b), "prefers current owned slot");

        crate::plex::client_for(owned_b).unwrap().set_token("");
        assert_eq!(
            select_proxy_server(),
            Some(owned_a),
            "tokenless current slot falls back to authenticated owned slot"
        );

        reset_for_test();
    }

    #[test]
    fn poll_once_sends_pms_query_and_identity_headers_and_handles_200_204_and_overflow() {
        let _serial = plx_base::testlock::serial();
        if !plx_net::net::global_init() {
            return;
        }
        let cert = std::sync::Arc::new(plx_net::net::mint_ca_issued_cert(
            &["127-0-0-1.test.plex.direct"],
            plx_net::net::ymd_from_now(-1),
            plx_net::net::ymd_from_now(30),
        ));
        let _roots =
            plx_net::net::keypin::test_roots::Guard::install(&cert.pem, "companion-proxy-poll");
        let _ca = plx_net::net::TestCaGuard::install(&cert.pem, "companion-proxy-poll-ca");
        let cancel = AtomicBool::new(false);

        let make_client = |port: u16| {
            let pin = super::super::origin::ResolvePin::for_test(
                "127-0-0-1.test.plex.direct",
                port as i32,
                "127.0.0.1".parse().unwrap(),
            );
            Client::new(
                ServerId::from_raw(1),
                "m-poll",
                Origin::parse(&format!("https://127-0-0-1.test.plex.direct:{port}")).unwrap(),
                "tok-poll",
                "cid-poll",
            )
            .with_resolve_pin(Some(pin))
        };

        // 1. 200 XML response
        let xml = b"<MediaContainer><Command commandID=\"42\" path=\"/player/playback/play\"/></MediaContainer>";
        let obs1 = plx_net::net::spawn_observed(std::sync::Arc::clone(&cert), xml.to_vec());
        let _scoped1 =
            plx_net::net::keypin::Scoped::watch(&format!("127-0-0-1.test.plex.direct:{}", obs1.port));
        let client1 = make_client(obs1.port);
        let out = poll_once(&client1, 7, Some(client1.grant_epoch()), &cancel);
        assert_eq!(out, ProxyPollOutcome::Ok { xml_bytes: xml.to_vec() });
        let reqs1 = obs1.requests.lock().unwrap();
        let head = String::from_utf8_lossy(&reqs1[0]);
        assert!(head.starts_with("GET /player/proxy/poll?"), "{head}");
        assert!(head.contains("wait=1"), "{head}");
        assert!(head.contains("commandID=7"), "{head}");
        assert!(head.contains("deviceClass=tv"), "{head}");
        assert!(head.contains("protocolVersion=3"), "{head}");
        assert!(
            head.contains("protocolCapabilities=timeline%2Cplayback%2Cnavigation%2Cmirror%2Cplayqueues"),
            "{head}"
        );
        assert!(head.contains("X-Plex-Token=tok-poll"), "{head}");
        assert!(head.to_ascii_lowercase().contains("accept: application/xml"), "{head}");
        assert!(head.contains("X-Plex-Client-Identifier: cid-poll"), "{head}");
        assert!(head.contains("X-Plex-Product:"), "{head}");
        assert!(head.contains("X-Plex-Device-Name:"), "{head}");

        // 2. 204 No Content
        let obs2 = plx_net::net::spawn_scripted(
            std::sync::Arc::clone(&cert),
            [("/player/proxy/poll", plx_net::net::Reply::status(204))],
        );
        let _scoped2 =
            plx_net::net::keypin::Scoped::watch(&format!("127-0-0-1.test.plex.direct:{}", obs2.port));
        let client2 = make_client(obs2.port);
        let out2 = poll_once(&client2, 8, None, &cancel);
        assert_eq!(out2, ProxyPollOutcome::Ok { xml_bytes: Vec::new() });

        // 3. Overflow past MAX_PROXY_POLL_BYTES -> Transport
        let obs3 = plx_net::net::spawn_observed(cert, vec![b'a'; MAX_PROXY_POLL_BYTES + 32]);
        let _scoped3 =
            plx_net::net::keypin::Scoped::watch(&format!("127-0-0-1.test.plex.direct:{}", obs3.port));
        let client3 = make_client(obs3.port);
        let out3 = poll_once(&client3, 9, Some(client3.grant_epoch()), &cancel);
        assert_eq!(out3, ProxyPollOutcome::Transport);
    }

    #[test]
    fn poll_once_rejects_stale_grant_without_dialling_and_succeeds_on_matching_grant() {
        let _serial = plx_base::testlock::serial();
        if !plx_net::net::global_init() {
            return;
        }
        let cert = std::sync::Arc::new(plx_net::net::mint_ca_issued_cert(
            &["127-0-0-1.test.plex.direct"],
            plx_net::net::ymd_from_now(-1),
            plx_net::net::ymd_from_now(30),
        ));
        let _roots = plx_net::net::keypin::test_roots::Guard::install(
            &cert.pem,
            "companion-proxy-poll-grant",
        );
        let _ca = plx_net::net::TestCaGuard::install(&cert.pem, "companion-proxy-poll-grant-ca");
        let obs = plx_net::net::spawn_scripted(
            cert,
            [("/player/proxy/poll", plx_net::net::Reply::status(204))],
        );
        let key = format!("127-0-0-1.test.plex.direct:{}", obs.port);
        let _scoped = plx_net::net::keypin::Scoped::watch(&key);
        let pin = super::super::origin::ResolvePin::for_test(
            "127-0-0-1.test.plex.direct",
            obs.port as i32,
            "127.0.0.1".parse().unwrap(),
        );
        let client = Client::new(
            ServerId::from_raw(4),
            "m-poll-grant",
            Origin::parse(&format!("https://127-0-0-1.test.plex.direct:{}", obs.port)).unwrap(),
            "tok-v1",
            "cid-grant",
        )
        .with_resolve_pin(Some(pin));
        let stale_grant = client.grant_epoch();
        client.set_token("");
        client.set_token("tok-v2");
        let fresh_grant = client.grant_epoch();
        assert_ne!(fresh_grant, stale_grant);

        let cancel = AtomicBool::new(false);
        assert_eq!(
            poll_once(&client, 1, Some(stale_grant), &cancel),
            ProxyPollOutcome::StaleGrant
        );
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            obs.accepted(),
            0,
            "stale grant must issue 0 HTTP poll requests"
        );

        assert_eq!(
            poll_once(&client, 1, Some(fresh_grant), &cancel),
            ProxyPollOutcome::Ok {
                xml_bytes: Vec::new()
            }
        );
        let reqs = obs.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1, "fresh grant must issue exactly 1 HTTP poll request");
        let head = String::from_utf8_lossy(&reqs[0]);
        assert!(head.contains("X-Plex-Token=tok-v2"), "{head}");
        assert!(head.contains("commandID=1"), "{head}");
    }

    #[test]
    fn poll_once_and_send_proxy_response_work_over_https_and_raw_body() {
        let _serial = plx_base::testlock::serial();
        if !plx_net::net::global_init() {
            return;
        }
        let cert = std::sync::Arc::new(plx_net::net::mint_ca_issued_cert(
            &["127-0-0-1.test.plex.direct"],
            plx_net::net::ymd_from_now(-1),
            plx_net::net::ymd_from_now(30),
        ));
        let _roots = plx_net::net::keypin::test_roots::Guard::install(&cert.pem, "companion-proxy-tls");
        let _ca = plx_net::net::TestCaGuard::install(&cert.pem, "companion-proxy-tls-ca");
        let poll_xml = b"<MediaContainer><Command commandID=\"42\"/></MediaContainer>".to_vec();
        let obs = plx_net::net::spawn_scripted(
            cert,
            [
                ("/player/proxy/poll", plx_net::net::Reply::ok(poll_xml.clone())),
                ("/player/proxy/response", plx_net::net::Reply::status(200)),
            ],
        );
        let key = format!("127-0-0-1.test.plex.direct:{}", obs.port);
        let _scoped = plx_net::net::keypin::Scoped::watch(&key);
        let pin = super::super::origin::ResolvePin::for_test(
            "127-0-0-1.test.plex.direct",
            obs.port as i32,
            "127.0.0.1".parse().unwrap(),
        );
        let client = Client::new(
            ServerId::from_raw(2),
            "m-tls",
            Origin::parse(&format!("https://127-0-0-1.test.plex.direct:{}", obs.port)).unwrap(),
            "tok-tls",
            "cid-tls",
        )
        .with_resolve_pin(Some(pin));
        let cancel = AtomicBool::new(false);
        let grant = client.grant_epoch();
        assert_eq!(
            poll_once(&client, 1, Some(grant), &cancel),
            ProxyPollOutcome::Ok {
                xml_bytes: poll_xml
            }
        );

        let reply_xml = b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Response code=\"200\" status=\"OK\"/>";
        assert_eq!(
            send_proxy_response(
                &client,
                "42",
                Some("ctrl-9"),
                200,
                "text/xml; charset=utf-8",
                reply_xml,
                Some(grant),
                &cancel,
            ),
            ProxySendOutcome::Sent
        );
        assert_eq!(
            send_proxy_response(
                &client,
                "43",
                None,
                204,
                "text/xml; charset=utf-8",
                b"ignored",
                Some(grant),
                &cancel,
            ),
            ProxySendOutcome::Sent
        );

        let reqs = obs.requests.lock().unwrap();
        let resp_xml_req = String::from_utf8_lossy(&reqs[1]);
        assert!(
            resp_xml_req.starts_with(
                "POST /player/proxy/response?commandID=42&X-Plex-Target-Client-Identifier=ctrl-9&X-Plex-Token=tok-tls HTTP/1.1\r\n"
            ),
            "{resp_xml_req}"
        );
        assert!(
            resp_xml_req.ends_with(std::str::from_utf8(reply_xml).unwrap()),
            "must send raw XML body without HTTP status/header lines: {resp_xml_req}"
        );
        let resp_204_req = String::from_utf8_lossy(&reqs[2]);
        assert!(
            resp_204_req.starts_with("POST /player/proxy/response?commandID=43&X-Plex-Token=tok-tls HTTP/1.1\r\n"),
            "{resp_204_req}"
        );
        assert!(!resp_204_req.contains("ignored"), "204 reply must send empty body: {resp_204_req}");
    }

    #[test]
    fn send_proxy_response_cancelled_skips_dialling() {
        let _serial = plx_base::testlock::serial();
        if !plx_net::net::global_init() {
            return;
        }
        let cert = std::sync::Arc::new(plx_net::net::mint_ca_issued_cert(
            &["127-0-0-1.test.plex.direct"],
            plx_net::net::ymd_from_now(-1),
            plx_net::net::ymd_from_now(30),
        ));
        let _roots =
            plx_net::net::keypin::test_roots::Guard::install(&cert.pem, "companion-proxy-cancel");
        let _ca = plx_net::net::TestCaGuard::install(&cert.pem, "companion-proxy-cancel-ca");
        let obs = plx_net::net::spawn_scripted(
            cert,
            [("/player/proxy/response", plx_net::net::Reply::status(200))],
        );
        let key = format!("127-0-0-1.test.plex.direct:{}", obs.port);
        let _scoped = plx_net::net::keypin::Scoped::watch(&key);
        let pin = super::super::origin::ResolvePin::for_test(
            "127-0-0-1.test.plex.direct",
            obs.port as i32,
            "127.0.0.1".parse().unwrap(),
        );
        let client = Client::new(
            ServerId::from_raw(3),
            "m-cancel",
            Origin::parse(&format!("https://127-0-0-1.test.plex.direct:{}", obs.port)).unwrap(),
            "tok-cancel",
            "cid-cancel",
        )
        .with_resolve_pin(Some(pin));

        let cancel = AtomicBool::new(false);
        let grant = client.grant_epoch();
        assert_eq!(
            send_proxy_response(
                &client,
                "44",
                None,
                200,
                "text/xml; charset=utf-8",
                b"<Response code=\"200\"/>",
                Some(grant),
                &cancel,
            ),
            ProxySendOutcome::Sent,
            "control HTTPS request must be admitted and accepted when not cancelled"
        );
        assert_eq!(obs.accepted(), 1);
        assert!(
            String::from_utf8_lossy(&obs.requests.lock().unwrap()[0]).contains("commandID=44"),
            "server must observe control commandID=44"
        );

        cancel.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            send_proxy_response(
                &client,
                "45",
                None,
                200,
                "text/xml; charset=utf-8",
                b"<Response code=\"200\"/>",
                Some(grant),
                &cancel,
            ),
            ProxySendOutcome::Cancelled
        );
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            obs.accepted(),
            1,
            "cancelled send_proxy_response must not dial a second connection"
        );
        assert_eq!(obs.requests.lock().unwrap().len(), 1);

        // Stale expected_grant across a revocation + re-tokenization must fail closed without dialing.
        cancel.store(false, std::sync::atomic::Ordering::Release);
        client.set_token("");
        client.set_token("tok-new-session");
        assert_ne!(client.grant_epoch(), grant);
        assert_eq!(
            send_proxy_response(
                &client,
                "46",
                None,
                200,
                "text/xml; charset=utf-8",
                b"<Response code=\"200\"/>",
                Some(grant),
                &cancel,
            ),
            ProxySendOutcome::StaleGrant,
            "stale expected_grant must return StaleGrant without dialing even after re-tokenization"
        );
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(obs.accepted(), 1);
        assert_eq!(obs.requests.lock().unwrap().len(), 1);

        // Superseded client cleared during a live-to-live same-grant re-point returns StaleGrant
        // without dialing so the worker can re-resolve the replacement client.
        let replacement = Client::new(
            ServerId::from_raw(3),
            "m-cancel",
            Origin::parse(&format!("https://127-0-0-1.test.plex.direct:{}", obs.port)).unwrap(),
            "tok-repoint",
            "cid-cancel",
        )
        .with_resolve_pin(Some(super::super::origin::ResolvePin::for_test(
            "127-0-0-1.test.plex.direct",
            obs.port as i32,
            "127.0.0.1".parse().unwrap(),
        )))
        .with_grant_epoch(client.grant_epoch());
        let same_grant = replacement.grant_epoch();
        client.set_token("");
        assert_eq!(
            send_proxy_response(
                &client,
                "47",
                None,
                200,
                "text/xml; charset=utf-8",
                b"<Response code=\"200\"/>",
                Some(same_grant),
                &cancel,
            ),
            ProxySendOutcome::StaleGrant
        );
        assert_eq!(
            send_proxy_response(
                &replacement,
                "47",
                None,
                200,
                "text/xml; charset=utf-8",
                b"<Response code=\"200\"/>",
                Some(same_grant),
                &cancel,
            ),
            ProxySendOutcome::Sent
        );
        assert_eq!(obs.accepted(), 2);
    }
}

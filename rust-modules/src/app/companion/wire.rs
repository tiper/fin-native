//! Pure wire codec for the Plex Companion receiver (GDM, HTTP/CORS, XML, proxy envelopes).
#![deny(clippy::wildcard_enum_match_arm)]

use std::net::{IpAddr, Ipv6Addr};

use plx_media::route::{ExternalPlaybackState, ExternalPlayerReadout};
use plx_plex::plex::origin::{plex_direct_literal, Origin, ResolvePin};

pub(crate) const GDM_MULTICAST_ADDR: [u8; 4] = [239, 0, 0, 250];
pub(crate) const GDM_DISCOVERY_PORT: u16 = 32412;
pub(crate) const GDM_SERVER_PORT: u16 = 32414;

pub(crate) const COMPANION_BASE_PORT: u16 = 32500;
pub(crate) const PROTOCOL_NAME: &str = "plex";
pub(crate) const PROTOCOL_VERSION: &str = "3";
pub(crate) const PROTOCOL_CAPABILITIES: &str = "timeline,playback,navigation,mirror,playqueues";
pub(crate) const DEVICE_CLASS: &str = "tv";

pub(crate) const MAX_GDM_PACKET_BYTES: usize = 4096;
pub(crate) const MAX_HTTP_HEAD_BYTES: usize = 16 * 1024;
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 64 * 1024;
pub(crate) const MAX_QUERY_PARAMS: usize = 64;
pub(crate) const MAX_PROXY_COMMANDS: usize = 16;
pub(crate) const MAX_HEADER_VALUE_BYTES: usize = 512;

/// Preferred local HTTP listen port stepped by install flavour (PR 4 adapter falls back to `:0`).
pub(crate) fn preferred_http_port(flavour: Option<&str>) -> u16 {
    match flavour {
        None => COMPANION_BASE_PORT,              // 32500 (stable)
        Some("debug") => COMPANION_BASE_PORT + 1, // 32501
        Some(_) => COMPANION_BASE_PORT + 2,       // 32502 (nightly / other)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct CompanionIdentity {
    pub(crate) client_id: String,
    pub(crate) device_name: String,
    pub(crate) product: String,
    pub(crate) version: String,
    pub(crate) platform: String,
    pub(crate) platform_version: String,
    pub(crate) http_port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LanIp {
    V4([u8; 4]),
    V6([u8; 16]),
}

impl LanIp {
    pub(crate) fn from_ip(ip: IpAddr) -> Option<Self> {
        match ip {
            IpAddr::V4(v4) => {
                if v4.is_private() || v4.is_loopback() || v4.is_link_local() {
                    Some(Self::V4(v4.octets()))
                } else {
                    None
                }
            }
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    return Self::from_ip(IpAddr::V4(v4));
                }
                let seg0 = v6.segments()[0];
                let is_ula = (seg0 & 0xfe00) == 0xfc00;
                let is_link_local = (seg0 & 0xffc0) == 0xfe80;
                if v6.is_loopback() || is_ula || is_link_local {
                    Some(Self::V6(v6.octets()))
                } else {
                    None
                }
            }
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        let trimmed = s.trim();
        let unbracketed = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(trimmed);
        let ip: IpAddr = unbracketed.parse().ok()?;
        Self::from_ip(ip)
    }

    pub(crate) fn format_authority(self, port: u16) -> String {
        match self {
            Self::V4(octets) => format!("{}:{port}", std::net::Ipv4Addr::from(octets)),
            Self::V6(octets) => format!("[{}]:{port}", Ipv6Addr::from(octets)),
        }
    }

    pub(crate) fn timeline_url(self, port: u16) -> String {
        format!("http://{}/:/timeline", self.format_authority(port))
    }

    pub(crate) fn is_ipv6_link_local(self) -> bool {
        match self {
            Self::V4(_) => false,
            Self::V6(b) => (u16::from_be_bytes([b[0], b[1]]) & 0xffc0) == 0xfe80,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GdmPacket {
    Search,
    Hello { resource_id: String, port: Option<u16> },
    Bye { resource_id: String },
    Other,
}

pub(crate) fn parse_gdm_packet(bytes: &[u8]) -> Option<GdmPacket> {
    if bytes.is_empty() || bytes.len() > MAX_GDM_PACKET_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    let first = lines.next()?.trim_end_matches('\r').trim();
    if first.is_empty() {
        return None;
    }
    if first == "M-SEARCH * HTTP/1.1" || first == "M-SEARCH * HTTP/1.0" {
        return Some(GdmPacket::Search);
    }
    if first == "HELLO * HTTP/1.1" || first == "HELLO * HTTP/1.0" {
        let mut resource_id: Option<String> = None;
        let mut port: Option<u16> = None;
        for line in lines {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                break;
            }
            if let Some((name, val)) = line.split_once(':') {
                let name = name.trim();
                let val = val.trim();
                if name.eq_ignore_ascii_case("Resource-Identifier") && !val.is_empty() {
                    resource_id = Some(val.to_owned());
                } else if name.eq_ignore_ascii_case("Port") {
                    if let Ok(p) = val.parse::<u16>() {
                        if p > 0 {
                            port = Some(p);
                        }
                    }
                }
            }
        }
        return resource_id.map(|resource_id| GdmPacket::Hello { resource_id, port });
    }
    if first == "BYE * HTTP/1.1" || first == "BYE * HTTP/1.0" {
        let mut resource_id: Option<String> = None;
        for line in lines {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                break;
            }
            if let Some((name, val)) = line.split_once(':') {
                if name.trim().eq_ignore_ascii_case("Resource-Identifier") {
                    let val = val.trim();
                    if !val.is_empty() {
                        resource_id = Some(val.to_owned());
                    }
                }
            }
        }
        return resource_id.map(|resource_id| GdmPacket::Bye { resource_id });
    }
    if first.contains("HTTP/1.") {
        Some(GdmPacket::Other)
    } else {
        None
    }
}

fn sanitize_gdm_value(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '\r' && c != '\n' && (!c.is_ascii_control()))
        .collect()
}

fn format_gdm_with_start(start_line: &str, id: &CompanionIdentity) -> Vec<u8> {
    let device_name = sanitize_gdm_value(&id.device_name);
    let product = sanitize_gdm_value(&id.product);
    let client_id = sanitize_gdm_value(&id.client_id);
    let version = sanitize_gdm_value(&id.version);
    format!(
        "{start_line}\r\n\
         Content-Type: plex/media-player\r\n\
         Name: {device_name}\r\n\
         Port: {}\r\n\
         Product: {product}\r\n\
         Protocol: {PROTOCOL_NAME}\r\n\
         Protocol-Capabilities: {PROTOCOL_CAPABILITIES}\r\n\
         Protocol-Version: {PROTOCOL_VERSION}\r\n\
         Resource-Identifier: {client_id}\r\n\
         Version: {version}\r\n\
         Device-Class: {DEVICE_CLASS}\r\n\r\n",
        id.http_port
    )
    .into_bytes()
}

pub(crate) fn format_gdm_hello(id: &CompanionIdentity) -> Vec<u8> {
    format_gdm_with_start("HELLO * HTTP/1.1", id)
}

pub(crate) fn format_gdm_bye(id: &CompanionIdentity) -> Vec<u8> {
    format_gdm_with_start("BYE * HTTP/1.1", id)
}

pub(crate) fn format_gdm_response(id: &CompanionIdentity) -> Vec<u8> {
    format_gdm_with_start("HTTP/1.1 200 OK", id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WireError {
    TooLarge,
    InvalidUtf8,
    Malformed,
    BadContentLength,
    TransferEncodingUnsupported,
    InvalidQuery,
    InvalidParam,
    InvalidHeader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Post,
    Options,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HttpReject {
    pub(crate) status: u16,
    pub(crate) reason: &'static str,
    pub(crate) cors_origin: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedHttpHead {
    pub(crate) method: Method,
    pub(crate) path: String,
    pub(crate) query: Vec<(String, String)>,
    pub(crate) cors_origin: Option<String>,
    pub(crate) client_id: Option<String>,
    pub(crate) target_client_id: Option<String>,
    pub(crate) content_length: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) reason: &'static str,
    pub(crate) content_type: &'static str,
    pub(crate) client_identifier: String,
    pub(crate) cors_origin: Option<String>,
    pub(crate) cors_preflight: bool,
    pub(crate) body: Vec<u8>,
}

impl HttpResponse {
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        out.push_str(&format!("HTTP/1.1 {} {}\r\n", self.status, self.reason));
        if self.status != 204 {
            out.push_str(&format!("Content-Type: {}\r\n", self.content_type));
            out.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        let cid = sanitize_gdm_value(&self.client_identifier);
        if !cid.is_empty() {
            out.push_str(&format!("X-Plex-Client-Identifier: {cid}\r\n"));
        }
        out.push_str("Cache-Control: no-cache\r\n");
        out.push_str("Connection: close\r\n");
        if let Some(ref origin) = self.cors_origin {
            let safe_origin = sanitize_gdm_value(origin);
            out.push_str(&format!("Access-Control-Allow-Origin: {safe_origin}\r\n"));
            out.push_str("Vary: Origin\r\n");
            out.push_str("Access-Control-Expose-Headers: X-Plex-Client-Identifier\r\n");
            if self.cors_preflight {
                out.push_str("Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n");
                out.push_str(
                    "Access-Control-Allow-Headers: X-Plex-Client-Identifier, \
                     X-Plex-Target-Client-Identifier, X-Plex-Device-Name, X-Plex-Platform, \
                     X-Plex-Platform-Version, X-Plex-Product, X-Plex-Version, X-Plex-Token, \
                     Content-Type\r\n",
                );
                out.push_str("Access-Control-Allow-Private-Network: true\r\n");
                out.push_str("Access-Control-Max-Age: 86400\r\n");
            }
        }
        out.push_str("\r\n");
        let mut bytes = out.into_bytes();
        if self.status != 204 {
            bytes.extend_from_slice(&self.body);
        }
        bytes
    }
}

pub(crate) fn find_http_head_end(buf: &[u8]) -> Option<usize> {
    let scan_len = if buf.len() > MAX_HTTP_HEAD_BYTES {
        MAX_HTTP_HEAD_BYTES
    } else {
        buf.len()
    };
    let slice = buf.get(..scan_len)?;
    slice
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

pub(crate) fn sanitize_header_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_HEADER_VALUE_BYTES {
        return None;
    }
    if !trimmed.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return None;
    }
    Some(trimmed.to_owned())
}

pub(crate) fn is_allowed_origin(origin: &str) -> bool {
    let origin = origin.trim();
    if origin.is_empty() || origin == "null" {
        return false;
    }
    if origin
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || matches!(b, b'@' | b'?' | b'#'))
    {
        return false;
    }
    let Some(authority) = origin.strip_prefix("https://") else {
        return false;
    };
    if authority.contains('/') {
        return false;
    }
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    if host != "plex.tv" && !host.ends_with(".plex.tv") {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

pub(crate) fn parse_content_length(head: &[u8]) -> Result<usize, WireError> {
    if head.len() > MAX_HTTP_HEAD_BYTES {
        return Err(WireError::TooLarge);
    }
    let text = std::str::from_utf8(head).map_err(|_| WireError::InvalidUtf8)?;
    let mut lines = text.split('\n');
    let _req_line = lines.next().ok_or(WireError::Malformed)?;
    let mut seen: Option<usize> = None;
    for raw_line in lines {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.contains('\r') {
            return Err(WireError::Malformed);
        }
        if line.is_empty() {
            break;
        }
        let (name, val) = line.split_once(':').ok_or(WireError::Malformed)?;
        if !is_valid_header_name(name) {
            return Err(WireError::Malformed);
        }
        let val = val.trim();
        if name.eq_ignore_ascii_case("Transfer-Encoding") {
            return Err(WireError::TransferEncodingUnsupported);
        }
        if name.eq_ignore_ascii_case("Content-Length") {
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err(WireError::BadContentLength);
            }
            let len = val.parse::<usize>().map_err(|_| WireError::BadContentLength)?;
            if len > MAX_HTTP_BODY_BYTES {
                return Err(WireError::TooLarge);
            }
            if let Some(prev) = seen {
                if prev != len {
                    return Err(WireError::BadContentLength);
                }
            } else {
                seen = Some(len);
            }
        }
    }
    Ok(seen.unwrap_or(0))
}

fn is_valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

pub(crate) fn parse_http_head(raw_head: &[u8]) -> Result<ParsedHttpHead, HttpReject> {
    let bad_req = |cors_origin: Option<String>| HttpReject {
        status: 400,
        reason: "Bad Request",
        cors_origin,
    };
    if raw_head.is_empty() || raw_head.len() > MAX_HTTP_HEAD_BYTES {
        return Err(bad_req(None));
    }
    let text = std::str::from_utf8(raw_head).map_err(|_| bad_req(None))?;
    let mut lines = text.split('\n');
    let req_raw = lines.next().ok_or_else(|| bad_req(None))?;
    let req_line = req_raw.strip_suffix('\r').unwrap_or(req_raw);
    if req_line.is_empty() || req_line.contains('\r') {
        return Err(bad_req(None));
    }
    let mut req_parts = req_line.split(' ');
    let method_str = req_parts.next().ok_or_else(|| bad_req(None))?;
    let target = req_parts.next().ok_or_else(|| bad_req(None))?;
    let version = req_parts.next().ok_or_else(|| bad_req(None))?;
    if req_parts.next().is_some() {
        return Err(bad_req(None));
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(bad_req(None));
    }
    if !target.starts_with('/') || target.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        return Err(bad_req(None));
    }

    let mut origins: Vec<&str> = Vec::new();
    let mut raw_client_ids: Vec<&str> = Vec::new();
    let mut raw_target_ids: Vec<&str> = Vec::new();
    let mut has_transfer_encoding = false;
    let mut content_length_seen: Option<usize> = None;
    let mut content_length_err = false;

    for raw_line in lines {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.contains('\r') {
            return Err(bad_req(None));
        }
        if line.is_empty() {
            break;
        }
        let (name, val) = line.split_once(':').ok_or_else(|| bad_req(None))?;
        if !is_valid_header_name(name) {
            return Err(bad_req(None));
        }
        let val = val.trim();
        if val.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
            return Err(bad_req(None));
        }
        if name.eq_ignore_ascii_case("Origin") {
            origins.push(val);
        } else if name.eq_ignore_ascii_case("Transfer-Encoding") {
            has_transfer_encoding = true;
        } else if name.eq_ignore_ascii_case("Content-Length") {
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                content_length_err = true;
            } else if let Ok(len) = val.parse::<usize>() {
                if len > MAX_HTTP_BODY_BYTES {
                    content_length_err = true;
                } else if let Some(prev) = content_length_seen {
                    if prev != len {
                        content_length_err = true;
                    }
                } else {
                    content_length_seen = Some(len);
                }
            } else {
                content_length_err = true;
            }
        } else if name.eq_ignore_ascii_case("X-Plex-Client-Identifier") {
            raw_client_ids.push(val);
        } else if name.eq_ignore_ascii_case("X-Plex-Target-Client-Identifier") {
            raw_target_ids.push(val);
        }
    }

    let origin_rejected = origins.len() > 1
        || origins
            .first()
            .is_some_and(|origin| !is_allowed_origin(origin));
    let cors_origin = if origin_rejected {
        None
    } else {
        origins.first().map(|origin| (*origin).to_owned())
    };

    if has_transfer_encoding || content_length_err {
        return Err(bad_req(cors_origin));
    }

    let (raw_path, raw_query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };
    let query = match raw_query {
        Some(q) => parse_query(q).map_err(|_| bad_req(cors_origin.clone()))?,
        None => Vec::new(),
    };

    if origin_rejected {
        return Err(HttpReject {
            status: 403,
            reason: "Forbidden",
            cors_origin: None,
        });
    }

    let method = match method_str {
        "GET" => Method::Get,
        "POST" => Method::Post,
        "OPTIONS" => Method::Options,
        _ => {
            return Err(HttpReject {
                status: 405,
                reason: "Method Not Allowed",
                cors_origin,
            });
        }
    };

    let client_id = merge_header_and_query_id(
        &raw_client_ids,
        &query,
        "X-Plex-Client-Identifier",
    )
    .map_err(|()| bad_req(cors_origin.clone()))?;

    let target_client_id = merge_header_and_query_id(
        &raw_target_ids,
        &query,
        "X-Plex-Target-Client-Identifier",
    )
    .map_err(|()| bad_req(cors_origin.clone()))?;

    Ok(ParsedHttpHead {
        method,
        path: raw_path.to_owned(),
        query,
        cors_origin,
        client_id,
        target_client_id,
        content_length: content_length_seen.unwrap_or(0),
    })
}

fn merge_header_and_query_id(
    header_vals: &[&str],
    query: &[(String, String)],
    key_name: &str,
) -> Result<Option<String>, ()> {
    let mut header_id: Option<String> = None;
    for raw in header_vals {
        let sanitized = sanitize_header_id(raw).ok_or(())?;
        if let Some(ref prev) = header_id {
            if prev != &sanitized {
                return Err(());
            }
        } else {
            header_id = Some(sanitized);
        }
    }
    let mut query_id: Option<String> = None;
    for (k, v) in query {
        if k.eq_ignore_ascii_case(key_name) {
            let sanitized = sanitize_header_id(v).ok_or(())?;
            if let Some(ref prev) = query_id {
                if prev != &sanitized {
                    return Err(());
                }
            } else {
                query_id = Some(sanitized);
            }
        }
    }
    match (header_id, query_id) {
        (Some(h), Some(q)) => {
            if h != q {
                Err(())
            } else {
                Ok(Some(h))
            }
        }
        (Some(h), None) => Ok(Some(h)),
        (None, Some(q)) => Ok(Some(q)),
        (None, None) => Ok(None),
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(raw: &str) -> Result<String, WireError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'+' {
            out.push(b' ');
            i += 1;
        } else if b == b'%' {
            let hi = bytes.get(i + 1).copied().and_then(hex_val).ok_or(WireError::InvalidQuery)?;
            let lo = bytes.get(i + 2).copied().and_then(hex_val).ok_or(WireError::InvalidQuery)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| WireError::InvalidUtf8)
}

pub(crate) fn parse_query(raw_query: &str) -> Result<Vec<(String, String)>, WireError> {
    let mut out = Vec::new();
    for pair in raw_query.split('&') {
        if pair.is_empty() {
            continue;
        }
        if out.len() >= MAX_QUERY_PARAMS {
            return Err(WireError::TooLarge);
        }
        let (raw_k, raw_v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let key = percent_decode(raw_k)?;
        let val = percent_decode(raw_v)?;
        out.push((key, val));
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompanionEndpoint {
    Resources,
    TimelinePoll {
        wait: bool,
        include_metadata: bool,
        filter_type: Option<String>,
    },
    TimelineSubscribe {
        port: Option<u16>,
    },
    TimelineUnsubscribe,
    Playback(PlaybackWireCmd),
    Navigation(NavAction),
    Text(TextCommand),
    MirrorDetails(MirrorCommand),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlaybackWireCmd {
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
    SetParametersIgnored,
    SetStreams {
        audio_stream_id: Option<i64>,
        subtitle_stream_id: Option<i64>,
    },
    RefreshPlayQueue {
        play_queue_id: i64,
    },
    PlayMedia(PlayMediaCommand),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TransientServerSpec {
    pub(crate) machine_id: String,
    pub(crate) origin: Origin,
    pub(crate) token: String,
    pub(crate) pin: Option<ResolvePin>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlayMediaCommand {
    pub(crate) machine_id: Option<String>,
    pub(crate) rk: String,
    pub(crate) offset_ns: Option<i64>,
    pub(crate) play_queue_id: Option<i64>,
    pub(crate) transient: Option<TransientServerSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MirrorCommand {
    pub(crate) machine_id: Option<String>,
    pub(crate) rk: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavAction {
    MoveUp,
    MoveDown,
    MoveLeft,
    MoveRight,
    Select,
    Back,
    Home,
    ContextMenu,
    ToggleOsd,
    Music,
    PageUp,
    PageDown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TextCommand {
    SetText { text: String },
    SendString { text: String },
}

fn param_last<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn is_truthy(val: &str) -> bool {
    val == "1" || val.eq_ignore_ascii_case("true")
}

fn is_valid_rk(s: &str) -> bool {
    !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())
}

fn extract_rk_from_key(key: &str) -> Option<String> {
    let path_only = key.split('?').next().unwrap_or(key).trim_end_matches('/');
    let seg = path_only.rsplit('/').next()?;
    if is_valid_rk(seg) {
        Some(seg.to_owned())
    } else {
        None
    }
}

fn extract_rk(params: &[(String, String)]) -> Result<String, WireError> {
    if let Some(raw) = param_last(params, "ratingKey") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return if is_valid_rk(trimmed) {
                Ok(trimmed.to_owned())
            } else {
                Err(WireError::InvalidParam)
            };
        }
    }
    if let Some(key) = param_last(params, "key") {
        if let Some(rk) = extract_rk_from_key(key) {
            return Ok(rk);
        }
    }
    Err(WireError::InvalidParam)
}

fn extract_machine_id(params: &[(String, String)]) -> Result<Option<String>, WireError> {
    let Some(raw) = param_last(params, "machineIdentifier") else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_HEADER_VALUE_BYTES
        || !trimmed.bytes().all(|b| (0x20..=0x7e).contains(&b))
    {
        return Err(WireError::InvalidParam);
    }
    Ok(Some(trimmed.to_owned()))
}

fn parse_play_queue_id_from_container_key(container_key: &str) -> Option<i64> {
    let path_only = container_key
        .split('?')
        .next()
        .unwrap_or(container_key)
        .trim_end_matches('/');
    let rest = path_only.strip_prefix("/playQueues/")?;
    let id_str = rest.split('/').next()?;
    let id = id_str.parse::<i64>().ok()?;
    (id > 0).then_some(id)
}

pub(crate) fn parse_command_id(params: &[(String, String)]) -> Option<i64> {
    param_last(params, "commandID")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&id| id >= 0)
}

pub(crate) fn is_known_route(path: &str) -> bool {
    matches!(
        path,
        "/resources"
            | "/player/timeline/poll"
            | "/player/timeline/subscribe"
            | "/player/timeline/unsubscribe"
            | "/player/playback/play"
            | "/player/playback/pause"
            | "/player/playback/stop"
            | "/player/playback/seekTo"
            | "/player/playback/skipNext"
            | "/player/playback/skipPrevious"
            | "/player/playback/stepForward"
            | "/player/playback/stepBack"
            | "/player/playback/skipTo"
            | "/player/playback/setParameters"
            | "/player/playback/setStreams"
            | "/player/playback/refreshPlayQueue"
            | "/player/playback/playMedia"
            | "/player/navigation/moveUp"
            | "/player/navigation/moveDown"
            | "/player/navigation/moveLeft"
            | "/player/navigation/moveRight"
            | "/player/navigation/select"
            | "/player/navigation/back"
            | "/player/navigation/home"
            | "/player/navigation/contextMenu"
            | "/player/navigation/toggleOSD"
            | "/player/navigation/music"
            | "/player/navigation/pageUp"
            | "/player/navigation/pageDown"
            | "/player/application/setText"
            | "/player/application/sendString"
            | "/player/mirror/details"
    )
}

pub(crate) fn decode_endpoint(
    method: Method,
    path: &str,
    params: &[(String, String)],
) -> Result<Option<CompanionEndpoint>, WireError> {
    if !is_known_route(path) {
        return Ok(None);
    }
    match path {
        "/resources" => {
            if method != Method::Get {
                return Err(WireError::InvalidParam);
            }
            Ok(Some(CompanionEndpoint::Resources))
        }
        "/player/timeline/poll" => {
            let wait = param_last(params, "wait").is_some_and(is_truthy);
            let include_metadata = param_last(params, "includeMetadata").is_some_and(is_truthy);
            let filter_type = param_last(params, "type")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Ok(Some(CompanionEndpoint::TimelinePoll {
                wait,
                include_metadata,
                filter_type,
            }))
        }
        "/player/timeline/subscribe" => {
            if let Some(proto) = param_last(params, "protocol") {
                let p = proto.trim();
                if !p.eq_ignore_ascii_case("http") && !p.eq_ignore_ascii_case("ServerProxy") {
                    return Err(WireError::InvalidParam);
                }
            }
            let port = match param_last(params, "port") {
                Some(raw) if !raw.trim().is_empty() => {
                    let parsed = raw
                        .trim()
                        .parse::<u16>()
                        .map_err(|_| WireError::InvalidParam)?;
                    if parsed < 1024 {
                        return Err(WireError::InvalidParam);
                    }
                    Some(parsed)
                }
                Some(_) | None => None,
            };
            Ok(Some(CompanionEndpoint::TimelineSubscribe { port }))
        }
        "/player/timeline/unsubscribe" => Ok(Some(CompanionEndpoint::TimelineUnsubscribe)),
        "/player/playback/play" => Ok(Some(CompanionEndpoint::Playback(PlaybackWireCmd::Play))),
        "/player/playback/pause" => Ok(Some(CompanionEndpoint::Playback(PlaybackWireCmd::Pause))),
        "/player/playback/stop" => Ok(Some(CompanionEndpoint::Playback(PlaybackWireCmd::Stop))),
        "/player/playback/seekTo" => {
            let offset_str = param_last(params, "offset").ok_or(WireError::InvalidParam)?;
            let offset_ms = offset_str
                .trim()
                .parse::<i64>()
                .map_err(|_| WireError::InvalidParam)?;
            if offset_ms < 0 {
                return Err(WireError::InvalidParam);
            }
            Ok(Some(CompanionEndpoint::Playback(PlaybackWireCmd::SeekTo {
                offset_ms,
            })))
        }
        "/player/playback/skipNext" => {
            Ok(Some(CompanionEndpoint::Playback(PlaybackWireCmd::SkipNext)))
        }
        "/player/playback/skipPrevious" => Ok(Some(CompanionEndpoint::Playback(
            PlaybackWireCmd::SkipPrevious,
        ))),
        "/player/playback/stepForward" => Ok(Some(CompanionEndpoint::Playback(
            PlaybackWireCmd::StepForward,
        ))),
        "/player/playback/stepBack" => {
            Ok(Some(CompanionEndpoint::Playback(PlaybackWireCmd::StepBack)))
        }
        "/player/playback/skipTo" => {
            let pq_item_id = match param_last(params, "playQueueItemID") {
                Some(raw) if !raw.trim().is_empty() => {
                    let id = raw
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| WireError::InvalidParam)?;
                    if id <= 0 {
                        return Err(WireError::InvalidParam);
                    }
                    Some(id)
                }
                Some(_) | None => None,
            };
            let rating_key = match param_last(params, "ratingKey") {
                Some(raw) if !raw.trim().is_empty() => {
                    let trimmed = raw.trim();
                    if !is_valid_rk(trimmed) {
                        return Err(WireError::InvalidParam);
                    }
                    Some(trimmed.to_owned())
                }
                Some(_) | None => match param_last(params, "key") {
                    Some(raw) if !raw.trim().is_empty() => {
                        Some(extract_rk_from_key(raw).ok_or(WireError::InvalidParam)?)
                    }
                    Some(_) | None => None,
                },
            };
            if pq_item_id.is_none() && rating_key.is_none() {
                return Err(WireError::InvalidParam);
            }
            Ok(Some(CompanionEndpoint::Playback(PlaybackWireCmd::SkipTo {
                play_queue_item_id: pq_item_id,
                rating_key,
            })))
        }
        "/player/playback/setParameters" => Ok(Some(CompanionEndpoint::Playback(
            PlaybackWireCmd::SetParametersIgnored,
        ))),
        "/player/playback/setStreams" => {
            let audio_stream_id = match param_last(params, "audioStreamID") {
                Some(raw) if !raw.trim().is_empty() => {
                    let id = raw
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| WireError::InvalidParam)?;
                    if id <= 0 {
                        return Err(WireError::InvalidParam);
                    }
                    Some(id)
                }
                Some(_) | None => None,
            };
            let subtitle_stream_id = match param_last(params, "subtitleStreamID") {
                Some(raw) if !raw.trim().is_empty() => {
                    let id = raw
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| WireError::InvalidParam)?;
                    if id < 0 {
                        return Err(WireError::InvalidParam);
                    }
                    Some(id)
                }
                Some(_) | None => None,
            };
            if audio_stream_id.is_none() && subtitle_stream_id.is_none() {
                return Err(WireError::InvalidParam);
            }
            Ok(Some(CompanionEndpoint::Playback(
                PlaybackWireCmd::SetStreams {
                    audio_stream_id,
                    subtitle_stream_id,
                },
            )))
        }
        "/player/playback/refreshPlayQueue" => {
            let raw = param_last(params, "playQueueID").ok_or(WireError::InvalidParam)?;
            let play_queue_id = raw
                .trim()
                .parse::<i64>()
                .map_err(|_| WireError::InvalidParam)?;
            if play_queue_id <= 0 {
                return Err(WireError::InvalidParam);
            }
            Ok(Some(CompanionEndpoint::Playback(
                PlaybackWireCmd::RefreshPlayQueue { play_queue_id },
            )))
        }
        "/player/playback/playMedia" => {
            if let Some(media_type) = param_last(params, "type") {
                let t = media_type.trim();
                if t.eq_ignore_ascii_case("music") || t.eq_ignore_ascii_case("photo") {
                    return Err(WireError::InvalidParam);
                }
            }
            let rk = extract_rk(params)?;
            let offset_ns = match param_last(params, "offset") {
                Some(raw) if !raw.trim().is_empty() => {
                    let ms = raw
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| WireError::InvalidParam)?;
                    if ms < 0 {
                        return Err(WireError::InvalidParam);
                    }
                    Some(ms.checked_mul(1_000_000).ok_or(WireError::InvalidParam)?)
                }
                Some(_) | None => None,
            };
            let play_queue_id = match param_last(params, "playQueueID") {
                Some(raw) if !raw.trim().is_empty() => {
                    let id = raw
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| WireError::InvalidParam)?;
                    if id <= 0 {
                        return Err(WireError::InvalidParam);
                    }
                    Some(id)
                }
                Some(_) | None => param_last(params, "containerKey")
                    .and_then(parse_play_queue_id_from_container_key),
            };
            let machine_id = extract_machine_id(params)?;
            let transient = decode_transient_server(params, machine_id.as_deref())?;
            Ok(Some(CompanionEndpoint::Playback(
                PlaybackWireCmd::PlayMedia(PlayMediaCommand {
                    machine_id,
                    rk,
                    offset_ns,
                    play_queue_id,
                    transient,
                }),
            )))
        }
        "/player/navigation/moveUp" => Ok(Some(CompanionEndpoint::Navigation(NavAction::MoveUp))),
        "/player/navigation/moveDown" => {
            Ok(Some(CompanionEndpoint::Navigation(NavAction::MoveDown)))
        }
        "/player/navigation/moveLeft" => {
            Ok(Some(CompanionEndpoint::Navigation(NavAction::MoveLeft)))
        }
        "/player/navigation/moveRight" => {
            Ok(Some(CompanionEndpoint::Navigation(NavAction::MoveRight)))
        }
        "/player/navigation/select" => Ok(Some(CompanionEndpoint::Navigation(NavAction::Select))),
        "/player/navigation/back" => Ok(Some(CompanionEndpoint::Navigation(NavAction::Back))),
        "/player/navigation/home" => Ok(Some(CompanionEndpoint::Navigation(NavAction::Home))),
        "/player/navigation/contextMenu" => {
            Ok(Some(CompanionEndpoint::Navigation(NavAction::ContextMenu)))
        }
        "/player/navigation/toggleOSD" => {
            Ok(Some(CompanionEndpoint::Navigation(NavAction::ToggleOsd)))
        }
        "/player/navigation/music" => Ok(Some(CompanionEndpoint::Navigation(NavAction::Music))),
        "/player/navigation/pageUp" => Ok(Some(CompanionEndpoint::Navigation(NavAction::PageUp))),
        "/player/navigation/pageDown" => {
            Ok(Some(CompanionEndpoint::Navigation(NavAction::PageDown)))
        }
        "/player/application/setText" => {
            let text = param_last(params, "text").unwrap_or("").to_owned();
            Ok(Some(CompanionEndpoint::Text(TextCommand::SetText {
                text,
            })))
        }
        "/player/application/sendString" => {
            let text = param_last(params, "text").unwrap_or("").to_owned();
            Ok(Some(CompanionEndpoint::Text(TextCommand::SendString {
                text,
            })))
        }
        "/player/mirror/details" => {
            let rk = extract_rk(params)?;
            let machine_id = extract_machine_id(params)?;
            Ok(Some(CompanionEndpoint::MirrorDetails(MirrorCommand {
                machine_id,
                rk,
            })))
        }
        _ => Ok(None),
    }
}

fn decode_transient_server(
    params: &[(String, String)],
    machine_id: Option<&str>,
) -> Result<Option<TransientServerSpec>, WireError> {
    let Some(token_raw) = param_last(params, "token") else {
        return Ok(None);
    };
    if !token_raw.starts_with("transient-") {
        return Ok(None);
    }
    if token_raw.len() <= "transient-".len()
        || token_raw.len() > MAX_HEADER_VALUE_BYTES
        || !token_raw.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return Err(WireError::InvalidParam);
    }
    let protocol = param_last(params, "protocol").ok_or(WireError::InvalidParam)?;
    if !protocol.trim().eq_ignore_ascii_case("https") {
        return Err(WireError::InvalidParam);
    }
    let mid = machine_id.ok_or(WireError::InvalidParam)?;
    if mid.is_empty() {
        return Err(WireError::InvalidParam);
    }
    let address = param_last(params, "address")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(WireError::InvalidParam)?;
    let port = match param_last(params, "port") {
        Some(raw) if !raw.trim().is_empty() => {
            let p = raw
                .trim()
                .parse::<u16>()
                .map_err(|_| WireError::InvalidParam)?;
            if p == 0 {
                return Err(WireError::InvalidParam);
            }
            p
        }
        Some(_) => return Err(WireError::InvalidParam),
        None => 32400,
    };

    if address.contains('/')
        || address.contains('?')
        || address.contains('#')
        || address.contains('@')
        || address.contains("://")
        || address
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(WireError::InvalidParam);
    }
    let unbracketed = address
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(address);
    if unbracketed.is_empty() || unbracketed.contains('[') || unbracketed.contains(']') {
        return Err(WireError::InvalidParam);
    }
    let url = if unbracketed.contains(':') {
        if unbracketed.parse::<Ipv6Addr>().is_err() {
            return Err(WireError::InvalidParam);
        }
        format!("https://[{unbracketed}]:{port}")
    } else {
        format!("https://{unbracketed}:{port}")
    };
    let origin = Origin::parse(&url).ok_or(WireError::InvalidParam)?;
    if !origin.is_tls() {
        return Err(WireError::InvalidParam);
    }
    let pin = plex_direct_literal(origin.host())
        .and_then(|ip| ResolvePin::for_origin(&origin, &ip.to_string()));
    Ok(Some(TransientServerSpec {
        machine_id: mid.to_owned(),
        origin,
        token: token_raw.to_owned(),
        pin,
    }))
}

pub(crate) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let code = ch as u32;
        if code < 0x20 && ch != '\t' && ch != '\n' && ch != '\r' {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn format_resources_xml(id: &CompanionIdentity) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <MediaContainer size=\"1\">\n  \
         <Player title=\"{}\" protocol=\"{PROTOCOL_NAME}\" protocolVersion=\"{PROTOCOL_VERSION}\" \
         protocolCapabilities=\"{PROTOCOL_CAPABILITIES}\" machineIdentifier=\"{}\" \
         product=\"{}\" platform=\"{}\" platformVersion=\"{}\" version=\"{}\" \
         deviceClass=\"{DEVICE_CLASS}\" />\n\
         </MediaContainer>\n",
        xml_escape(&id.device_name),
        xml_escape(&id.client_id),
        xml_escape(&id.product),
        xml_escape(&id.platform),
        xml_escape(&id.platform_version),
        xml_escape(&id.version),
    )
}

pub(crate) fn format_ack_xml(command_id: i64) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<MediaContainer commandID=\"{command_id}\"/>\n"
    )
}

pub(crate) fn format_disconnected_xml(command_id: i64) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<MediaContainer commandID=\"{command_id}\" disconnected=\"1\"/>\n"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimelinePlaybackState {
    Stopped,
    Buffering,
    Playing,
    Paused,
}

impl TimelinePlaybackState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Buffering => "buffering",
            Self::Playing => "playing",
            Self::Paused => "paused",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TimelineState {
    pub(crate) state: TimelinePlaybackState,
    pub(crate) continuing: bool,
    pub(crate) machine_id: String,
    pub(crate) rk: String,
    pub(crate) key: String,
    pub(crate) time_ms: i64,
    pub(crate) duration_ms: i64,
    pub(crate) first_frame_shown: bool,
    pub(crate) pq_id: String,
    pub(crate) pq_item_id: String,
    pub(crate) pq_version: i64,
    pub(crate) audio_stream_id: i64,
    pub(crate) subtitle_stream_id: i64,
    pub(crate) has_prev: bool,
    pub(crate) has_next: bool,
    pub(crate) live: bool,
    pub(crate) rate_permille: i32,
}

impl TimelineState {
    pub(crate) fn stopped() -> Self {
        Self {
            state: TimelinePlaybackState::Stopped,
            continuing: false,
            machine_id: String::new(),
            rk: String::new(),
            key: String::new(),
            time_ms: 0,
            duration_ms: 0,
            first_frame_shown: false,
            pq_id: String::new(),
            pq_item_id: String::new(),
            pq_version: 0,
            audio_stream_id: 0,
            subtitle_stream_id: 0,
            has_prev: false,
            has_next: false,
            live: false,
            rate_permille: 1000,
        }
    }
}

impl From<&ExternalPlayerReadout> for TimelineState {
    fn from(r: &ExternalPlayerReadout) -> Self {
        let state = match r.state {
            ExternalPlaybackState::Stopped => TimelinePlaybackState::Stopped,
            ExternalPlaybackState::Buffering => TimelinePlaybackState::Buffering,
            ExternalPlaybackState::Playing => TimelinePlaybackState::Playing,
            ExternalPlaybackState::Paused => TimelinePlaybackState::Paused,
        };
        Self {
            state,
            continuing: r.continuing,
            machine_id: r.machine_id.clone(),
            rk: r.rk.clone(),
            key: r.key.clone(),
            time_ms: r.time_ms,
            duration_ms: r.duration_ms,
            first_frame_shown: r.first_frame_shown,
            pq_id: r.pq_id.clone(),
            pq_item_id: r.pq_item_id.clone(),
            pq_version: r.pq_version,
            audio_stream_id: r.audio_stream_id,
            subtitle_stream_id: r.subtitle_stream_id,
            has_prev: r.has_prev,
            has_next: r.has_next,
            live: r.live,
            rate_permille: r.rate_permille,
        }
    }
}

pub(crate) fn format_controllable(t: &TimelineState) -> String {
    if t.state == TimelinePlaybackState::Stopped {
        return String::new();
    }
    let mut caps = vec!["playPause", "stop"];
    if !t.live {
        caps.push("seekTo");
        caps.push("stepBack");
        caps.push("stepForward");
    }
    if t.has_prev {
        caps.push("skipPrevious");
    }
    if t.has_next {
        caps.push("skipNext");
    }
    if !t.pq_id.is_empty() {
        caps.push("skipTo");
    }
    caps.push("audioStream");
    caps.push("subtitleStream");
    caps.join(",")
}

fn format_video_timeline_element(t: &TimelineState) -> String {
    let time_ms = t.time_ms.max(0);
    let mut out = format!(
        "  <Timeline type=\"video\" state=\"{}\" time=\"{time_ms}\"",
        t.state.as_str()
    );
    if t.continuing {
        out.push_str(" continuing=\"1\"");
    }
    if t.state != TimelinePlaybackState::Stopped {
        let duration_ms = t.duration_ms.max(0);
        out.push_str(&format!(" duration=\"{duration_ms}\""));
        if duration_ms > 0 {
            out.push_str(&format!(" seekRange=\"0-{duration_ms}\""));
        }
        out.push_str(" providerIdentifier=\"com.plexapp.plugins.library\" itemType=\"video\"");
        if !t.rk.is_empty() {
            out.push_str(&format!(" ratingKey=\"{}\"", xml_escape(&t.rk)));
        }
        if !t.key.is_empty() {
            out.push_str(&format!(" key=\"{}\"", xml_escape(&t.key)));
        }
        let container_key = if !t.pq_id.is_empty() {
            Some(format!("/playQueues/{}", t.pq_id))
        } else if !t.key.is_empty() {
            Some(t.key.clone())
        } else {
            None
        };
        if let Some(container_key) = container_key {
            out.push_str(&format!(" containerKey=\"{}\"", xml_escape(&container_key)));
        }
        if !t.machine_id.is_empty() {
            out.push_str(&format!(
                " machineIdentifier=\"{}\"",
                xml_escape(&t.machine_id)
            ));
        }
        if !t.pq_id.is_empty() {
            out.push_str(&format!(" playQueueID=\"{}\"", xml_escape(&t.pq_id)));
        }
        if !t.pq_item_id.is_empty() {
            out.push_str(&format!(
                " playQueueItemID=\"{}\"",
                xml_escape(&t.pq_item_id)
            ));
        }
        if t.pq_version > 0 {
            out.push_str(&format!(" playQueueVersion=\"{}\"", t.pq_version));
        }
        out.push_str(" mediaIndex=\"0\" partIndex=\"0\"");
        if t.audio_stream_id > 0 {
            out.push_str(&format!(" audioStreamID=\"{}\"", t.audio_stream_id));
        }
        out.push_str(&format!(" subtitleStreamID=\"{}\"", t.subtitle_stream_id));
        out.push_str(" shuffle=\"0\" repeat=\"0\"");
        out.push_str(&format!(" controllable=\"{}\"", format_controllable(t)));
    }
    out.push_str("/>\n");
    out
}

pub(crate) fn format_timeline_xml(
    command_id: i64,
    t: &TimelineState,
    filter_type: Option<&str>,
    _include_metadata: bool,
) -> String {
    let location = if t.state != TimelinePlaybackState::Stopped {
        "fullScreenVideo"
    } else {
        "navigation"
    };
    let filter = filter_type.map(str::trim).filter(|s| !s.is_empty());
    let mut children = String::new();
    match filter {
        None => {
            children.push_str(&format_video_timeline_element(t));
            children.push_str("  <Timeline type=\"music\" state=\"stopped\" time=\"0\"/>\n");
            children.push_str("  <Timeline type=\"photo\" state=\"stopped\" time=\"0\"/>\n");
        }
        Some("video") => {
            children.push_str(&format_video_timeline_element(t));
        }
        Some("music") => {
            children.push_str("  <Timeline type=\"music\" state=\"stopped\" time=\"0\"/>\n");
        }
        Some("photo") => {
            children.push_str("  <Timeline type=\"photo\" state=\"stopped\" time=\"0\"/>\n");
        }
        Some(_) => {}
    }
    if children.is_empty() {
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
             <MediaContainer commandID=\"{command_id}\" location=\"{location}\"/>\n"
        )
    } else {
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
             <MediaContainer commandID=\"{command_id}\" location=\"{location}\">\n\
             {children}\
             </MediaContainer>\n"
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProxyCommandWire {
    pub(crate) proxy_id: Option<String>,
    pub(crate) command_id: i64,
    pub(crate) client_id: Option<String>,
    pub(crate) target_client_id: Option<String>,
    pub(crate) path: String,
    pub(crate) params: Vec<(String, String)>,
}

fn decode_xml_entities(s: &str) -> Result<String, WireError> {
    if !s.contains('&') {
        return Ok(s.to_owned());
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        let semi = after_amp.find(';').ok_or(WireError::Malformed)?;
        let ent = &after_amp[..semi];
        if ent == "amp" {
            out.push('&');
        } else if ent == "lt" {
            out.push('<');
        } else if ent == "gt" {
            out.push('>');
        } else if ent == "quot" {
            out.push('"');
        } else if ent == "apos" {
            out.push('\'');
        } else if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
            let code = u32::from_str_radix(hex, 16).map_err(|_| WireError::Malformed)?;
            let ch = char::from_u32(code).ok_or(WireError::Malformed)?;
            out.push(ch);
        } else if let Some(dec) = ent.strip_prefix('#') {
            let code = dec.parse::<u32>().map_err(|_| WireError::Malformed)?;
            let ch = char::from_u32(code).ok_or(WireError::Malformed)?;
            out.push(ch);
        } else {
            return Err(WireError::Malformed);
        }
        rest = &after_amp[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn is_valid_xml_attr_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
}

fn parse_xml_attributes(mut input: &str) -> Result<Vec<(String, String)>, WireError> {
    let mut attrs = Vec::new();
    loop {
        input = input.trim_start();
        if input.is_empty() {
            break;
        }
        let eq = input.find('=').ok_or(WireError::Malformed)?;
        let name = input[..eq].trim();
        if !is_valid_xml_attr_name(name) {
            return Err(WireError::Malformed);
        }
        let after_eq = input[eq + 1..].trim_start();
        let quote = after_eq
            .as_bytes()
            .first()
            .copied()
            .filter(|&q| q == b'"' || q == b'\'')
            .ok_or(WireError::Malformed)?;
        let val_start = &after_eq[1..];
        let close = val_start
            .find(quote as char)
            .ok_or(WireError::Malformed)?;
        let raw_val = &val_start[..close];
        let decoded = decode_xml_entities(raw_val)?;
        attrs.push((name.to_owned(), decoded));
        input = &val_start[close + 1..];
    }
    Ok(attrs)
}

fn next_xml_tag(mut rest: &str) -> Result<Option<(&str, &str)>, WireError> {
    loop {
        let Some(lt) = rest.find('<') else {
            return Ok(None);
        };
        let after_lt = &rest[lt + 1..];
        if let Some(comment_body) = after_lt.strip_prefix("!--") {
            let end = comment_body
                .find("-->")
                .ok_or(WireError::Malformed)?;
            rest = &comment_body[end + 3..];
            continue;
        }
        if let Some(cdata_body) = after_lt.strip_prefix("![CDATA[") {
            let end = cdata_body
                .find("]]>")
                .ok_or(WireError::Malformed)?;
            rest = &cdata_body[end + 3..];
            continue;
        }
        if let Some(pi_body) = after_lt.strip_prefix('?') {
            let end = pi_body
                .find("?>")
                .ok_or(WireError::Malformed)?;
            rest = &pi_body[end + 2..];
            continue;
        }
        // Scan until closing `>`, respecting quoted attributes.
        let bytes = after_lt.as_bytes();
        let mut quote: Option<u8> = None;
        let mut gt: Option<usize> = None;
        for (i, &b) in bytes.iter().enumerate() {
            match quote {
                Some(q) => {
                    if b == q {
                        quote = None;
                    }
                }
                None => {
                    if b == b'"' || b == b'\'' {
                        quote = Some(b);
                    } else if b == b'>' {
                        gt = Some(i);
                        break;
                    }
                }
            }
        }
        let end = gt.ok_or(WireError::Malformed)?;
        return Ok(Some((&after_lt[..end], &after_lt[end + 1..])));
    }
}

fn normalize_proxy_attr_param(key: &str) -> String {
    let Some(rest) = key.strip_prefix("query") else {
        return key.to_owned();
    };
    if rest.is_empty() {
        return key.to_owned();
    }
    match rest.to_ascii_lowercase().as_str() {
        "playqueueid" => "playQueueID".to_owned(),
        "playqueueitemid" => "playQueueItemID".to_owned(),
        "ratingkey" => "ratingKey".to_owned(),
        "containerkey" => "containerKey".to_owned(),
        "machineidentifier" => "machineIdentifier".to_owned(),
        "audiostreamid" => "audioStreamID".to_owned(),
        "subtitlestreamid" => "subtitleStreamID".to_owned(),
        "includemetadata" => "includeMetadata".to_owned(),
        "mediaindex" => "mediaIndex".to_owned(),
        "provideridentifier" => "providerIdentifier".to_owned(),
        "commandid" => "commandID".to_owned(),
        _ => {
            let mut chars = rest.chars();
            match chars.next() {
                Some(first) if first.is_ascii() => {
                    let mut out = String::with_capacity(rest.len());
                    out.push(first.to_ascii_lowercase());
                    out.push_str(chars.as_str());
                    out
                }
                _ => rest.to_owned(),
            }
        }
    }
}

pub(crate) fn parse_proxy_envelope(xml: &[u8]) -> Result<Vec<ProxyCommandWire>, WireError> {
    if xml.len() > MAX_HTTP_BODY_BYTES {
        return Err(WireError::TooLarge);
    }
    let text = std::str::from_utf8(xml).map_err(|_| WireError::InvalidUtf8)?;
    let mut rest = text;
    let mut container_cmd_id: i64 = 0;
    let mut commands = Vec::new();

    while let Some((tag_inner, next_rest)) = next_xml_tag(rest)? {
        rest = next_rest;
        let trimmed = tag_inner.trim();
        if trimmed.is_empty() || trimmed.starts_with('/') {
            continue;
        }
        let without_self_close = trimmed.strip_suffix('/').unwrap_or(trimmed).trim_end();
        let (tag_name, attr_str) = match without_self_close.find(char::is_whitespace) {
            Some(idx) => (&without_self_close[..idx], &without_self_close[idx..]),
            None => (without_self_close, ""),
        };
        if tag_name == "MediaContainer" {
            let attrs = parse_xml_attributes(attr_str)?;
            for (k, v) in attrs {
                if k == "commandID" {
                    let parsed = v.trim().parse::<i64>().map_err(|_| WireError::InvalidParam)?;
                    if parsed < 0 {
                        return Err(WireError::InvalidParam);
                    }
                    container_cmd_id = parsed;
                }
            }
        } else if tag_name == "Command" {
            if commands.len() >= MAX_PROXY_COMMANDS {
                return Err(WireError::TooLarge);
            }
            let attrs = parse_xml_attributes(attr_str)?;
            let mut proxy_id: Option<String> = None;
            let mut cmd_id: Option<i64> = None;
            let mut client_id: Option<String> = None;
            let mut target_client_id: Option<String> = None;
            let mut context_or_path: Option<String> = None;
            let mut type_attr: Option<String> = None;
            let mut command_attr: Option<String> = None;
            let mut extra_query: Option<String> = None;

            for (k, v) in &attrs {
                match k.as_str() {
                    "id" => {
                        if !v.is_empty() {
                            proxy_id = Some(v.clone());
                        }
                    }
                    "commandID" => {
                        let parsed = v
                            .trim()
                            .parse::<i64>()
                            .map_err(|_| WireError::InvalidParam)?;
                        if parsed < 0 {
                            return Err(WireError::InvalidParam);
                        }
                        cmd_id = Some(parsed);
                    }
                    "X-Plex-Client-Identifier" | "clientIdentifier" | "sourceClientIdentifier" => {
                        if !v.trim().is_empty() {
                            let sanitized =
                                sanitize_header_id(v).ok_or(WireError::InvalidHeader)?;
                            client_id = Some(sanitized);
                        } else {
                            return Err(WireError::InvalidHeader);
                        }
                    }
                    "X-Plex-Target-Client-Identifier" | "targetClientIdentifier" => {
                        if !v.trim().is_empty() {
                            let sanitized =
                                sanitize_header_id(v).ok_or(WireError::InvalidHeader)?;
                            target_client_id = Some(sanitized);
                        } else {
                            return Err(WireError::InvalidHeader);
                        }
                    }
                    "context" | "path" => {
                        if context_or_path.is_none() && !v.is_empty() {
                            context_or_path = Some(v.clone());
                        }
                    }
                    "type" => type_attr = Some(v.clone()),
                    "command" => command_attr = Some(v.clone()),
                    "query" => extra_query = Some(v.clone()),
                    _ => {}
                }
            }

            let mut synthesized_from_type = false;
            let raw_target = if let Some(p) = context_or_path {
                p
            } else if let Some(cmd) = command_attr {
                if cmd.starts_with('/') {
                    cmd
                } else if let Some(ref ty) = type_attr {
                    if ty.is_empty() || cmd.is_empty() {
                        return Err(WireError::Malformed);
                    }
                    synthesized_from_type = true;
                    format!("/player/{ty}/{cmd}")
                } else {
                    return Err(WireError::Malformed);
                }
            } else {
                return Err(WireError::Malformed);
            };

            let (path_only, embedded_query) = match raw_target.split_once('?') {
                Some((p, q)) => (p, Some(q)),
                None => (raw_target.as_str(), None),
            };
            if !path_only.starts_with('/') {
                return Err(WireError::Malformed);
            }

            let mut params = Vec::new();
            if let Some(q) = embedded_query {
                for pair in parse_query(q)? {
                    if params.len() >= MAX_QUERY_PARAMS {
                        return Err(WireError::TooLarge);
                    }
                    params.push(pair);
                }
            }
            if let Some(q) = extra_query {
                let q = q.strip_prefix('?').unwrap_or(&q);
                for pair in parse_query(q)? {
                    if params.len() >= MAX_QUERY_PARAMS {
                        return Err(WireError::TooLarge);
                    }
                    params.push(pair);
                }
            }
            for (k, v) in attrs {
                let is_envelope_meta = matches!(
                    k.as_str(),
                    "id" | "commandID"
                        | "context"
                        | "path"
                        | "command"
                        | "query"
                        | "deviceName"
                        | "X-Plex-Client-Identifier"
                        | "clientIdentifier"
                        | "sourceClientIdentifier"
                        | "X-Plex-Target-Client-Identifier"
                        | "targetClientIdentifier"
                ) || (synthesized_from_type && k == "type");
                if !is_envelope_meta {
                    if params.len() >= MAX_QUERY_PARAMS {
                        return Err(WireError::TooLarge);
                    }
                    params.push((normalize_proxy_attr_param(&k), v));
                }
            }

            commands.push(ProxyCommandWire {
                proxy_id,
                command_id: cmd_id.unwrap_or(container_cmd_id),
                client_id,
                target_client_id,
                path: path_only.to_owned(),
                params,
            });
        }
    }

    Ok(commands)
}

fn push_json_command_maps<'a>(
    val: &'a serde_json::Value,
    out: &mut Vec<&'a serde_json::Map<String, serde_json::Value>>,
) {
    match val {
        serde_json::Value::Object(map) => {
            if out.len() < MAX_PROXY_COMMANDS {
                out.push(map);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if out.len() >= MAX_PROXY_COMMANDS {
                    break;
                }
                if let serde_json::Value::Object(map) = item {
                    out.push(map);
                }
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

fn collect_companion_notification_maps<'a>(
    val: &'a serde_json::Value,
    out: &mut Vec<&'a serde_json::Map<String, serde_json::Value>>,
) {
    match val {
        serde_json::Value::Object(map) => {
            if let Some(nested) = map.get("Command") {
                push_json_command_maps(nested, out);
            } else if out.len() < MAX_PROXY_COMMANDS {
                out.push(map);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if out.len() >= MAX_PROXY_COMMANDS {
                    break;
                }
                if let serde_json::Value::Object(map) = item {
                    if let Some(nested) = map.get("Command") {
                        push_json_command_maps(nested, out);
                    } else {
                        out.push(map);
                    }
                }
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

fn parse_non_neg_json_i64(val: Option<&serde_json::Value>) -> i64 {
    match val {
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .filter(|&v| v >= 0)
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
            .unwrap_or(0),
        Some(serde_json::Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&v| v >= 0)
            .unwrap_or(0),
        _ => 0,
    }
}

pub(crate) fn extract_pubsub_envelope(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.is_empty() || trimmed == "hello" {
        return None;
    }
    if trimmed.starts_with('<') {
        return (trimmed.len() <= MAX_HTTP_BODY_BYTES).then(|| trimmed.as_bytes().to_vec());
    }
    if !trimmed.starts_with('{') {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let root = val
        .get("NotificationContainer")
        .and_then(|v| v.as_object())
        .or_else(|| val.as_object())?;
    if root.get("type").and_then(|v| v.as_str()) != Some("companion") {
        return None;
    }
    for key in ["xml", "payload", "command", "data"] {
        if let Some(s) = root.get(key).and_then(|v| v.as_str()) {
            let xml = s.trim_matches(|c: char| c.is_ascii_whitespace());
            if xml.starts_with('<') {
                return (xml.len() <= MAX_HTTP_BODY_BYTES).then(|| xml.as_bytes().to_vec());
            }
        }
    }

    let mut cmd_maps = Vec::new();
    if let Some(cmd_val) = root.get("Command") {
        push_json_command_maps(cmd_val, &mut cmd_maps);
    }
    if let Some(notif_val) = root.get("CompanionNotification") {
        collect_companion_notification_maps(notif_val, &mut cmd_maps);
    }
    if cmd_maps.is_empty() {
        return None;
    }

    let container_cmd_id = parse_non_neg_json_i64(root.get("commandID"));
    let mut xml = format!("<MediaContainer commandID=\"{container_cmd_id}\">");
    for map in cmd_maps {
        xml.push_str("<Command");
        for (k, v) in map {
            if !is_valid_xml_attr_name(k) {
                continue;
            }
            match v {
                serde_json::Value::String(s) => {
                    xml.push(' ');
                    xml.push_str(k);
                    xml.push_str("=\"");
                    xml.push_str(&xml_escape(s));
                    xml.push('"');
                }
                serde_json::Value::Number(n) => {
                    xml.push(' ');
                    xml.push_str(k);
                    xml.push_str("=\"");
                    xml.push_str(&n.to_string());
                    xml.push('"');
                }
                serde_json::Value::Bool(b) => {
                    xml.push(' ');
                    xml.push_str(k);
                    xml.push_str("=\"");
                    xml.push(if *b { '1' } else { '0' });
                    xml.push('"');
                }
                serde_json::Value::Null
                | serde_json::Value::Array(_)
                | serde_json::Value::Object(_) => {}
            }
        }
        xml.push_str("/>");
    }
    xml.push_str("</MediaContainer>");
    (xml.len() <= MAX_HTTP_BODY_BYTES).then(|| xml.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_identity() -> CompanionIdentity {
        CompanionIdentity {
            client_id: "tv-client-123".to_owned(),
            device_name: "Living Room\r\nTV".to_owned(),
            product: "PlxNative".to_owned(),
            version: "0.10.0".to_owned(),
            platform: "webOS".to_owned(),
            platform_version: "4.5.0".to_owned(),
            http_port: 32501,
        }
    }

    #[test]
    fn gdm_codec_parses_msearch_and_formats_without_crlf_injection() {
        assert_eq!(
            parse_gdm_packet(b"M-SEARCH * HTTP/1.1\r\n\r\n"),
            Some(GdmPacket::Search)
        );
        assert_eq!(
            parse_gdm_packet(b"M-SEARCH * HTTP/1.0\n"),
            Some(GdmPacket::Search)
        );
        assert_eq!(
            parse_gdm_packet(b"HTTP/1.1 200 OK\r\nResource-Identifier: abc\r\n\r\n"),
            Some(GdmPacket::Other)
        );
        assert_eq!(
            parse_gdm_packet(b"HELLO * HTTP/1.1\r\nResource-Identifier: peer-1\r\nPort: 32500\r\n\r\n"),
            Some(GdmPacket::Hello {
                resource_id: "peer-1".to_owned(),
                port: Some(32500),
            })
        );
        assert_eq!(
            parse_gdm_packet(b"BYE * HTTP/1.1\r\nResource-Identifier: peer-1\r\n\r\n"),
            Some(GdmPacket::Bye {
                resource_id: "peer-1".to_owned(),
            })
        );
        assert_eq!(parse_gdm_packet(b""), None);
        assert_eq!(parse_gdm_packet(&vec![b'A'; MAX_GDM_PACKET_BYTES + 1]), None);

        let id = test_identity();
        for pkt in [
            format_gdm_hello(&id),
            format_gdm_bye(&id),
            format_gdm_response(&id),
        ] {
            let s = String::from_utf8(pkt).unwrap();
            assert!(s.contains("Resource-Identifier: tv-client-123\r\n"));
            assert!(s.contains("Name: Living RoomTV\r\n"));
            assert!(!s.contains("Living Room\r\nTV"));
            assert!(s.contains("Port: 32501\r\n"));
            assert!(s.contains("Version: 0.10.0\r\n"));
            assert!(s.contains("Product: PlxNative\r\n"));
            assert!(s.contains("Protocol: plex\r\n"));
            assert!(s.contains("Protocol-Version: 3\r\n"));
            assert!(s.contains(
                "Protocol-Capabilities: timeline,playback,navigation,mirror,playqueues\r\n"
            ));
            assert!(s.contains("Device-Class: tv\r\n"));
            assert!(s.ends_with("\r\n\r\n"));
        }
    }

    #[test]
    fn http_cors_origin_security_and_response_headers() {
        assert!(is_allowed_origin("https://app.plex.tv"));
        assert!(is_allowed_origin("https://plex.tv"));
        assert!(is_allowed_origin("https://app.plex.tv:443"));
        assert!(!is_allowed_origin("https://evil.com"));
        assert!(!is_allowed_origin("http://app.plex.tv"));
        assert!(!is_allowed_origin("http://localhost:3000"));
        assert!(!is_allowed_origin("null"));
        assert!(!is_allowed_origin("https://plex.tv.evil.com"));
        assert!(!is_allowed_origin("https://notplex.tv"));
        assert!(!is_allowed_origin("https://app.plex.tv:8443"));
        assert!(!is_allowed_origin("https://user@app.plex.tv"));
        assert!(!is_allowed_origin("https://app.plex.tv/path"));

        // Absent Origin accepted
        let req = parse_http_head(
            b"GET /player/timeline/poll?commandID=1 HTTP/1.1\r\nX-Plex-Client-Identifier: c1\r\n\r\n",
        )
        .unwrap();
        assert_eq!(req.cors_origin, None);
        assert_eq!(req.client_id.as_deref(), Some("c1"));

        // Allowed Origin accepted & echoed
        let req = parse_http_head(
            b"GET /resources HTTP/1.1\r\nOrigin: https://app.plex.tv\r\n\r\n",
        )
        .unwrap();
        assert_eq!(req.cors_origin.as_deref(), Some("https://app.plex.tv"));
        let resp = HttpResponse {
            status: 200,
            reason: "OK",
            content_type: "application/xml; charset=utf-8",
            client_identifier: "tv-client-123".to_owned(),
            cors_origin: req.cors_origin.clone(),
            cors_preflight: false,
            body: b"<ok/>".to_vec(),
        };
        let wire = String::from_utf8(resp.to_bytes()).unwrap();
        assert!(wire.contains("Access-Control-Allow-Origin: https://app.plex.tv\r\n"));
        assert!(wire.contains("Vary: Origin\r\n"));
        assert!(wire.contains("Access-Control-Expose-Headers: X-Plex-Client-Identifier\r\n"));
        assert!(wire.contains("X-Plex-Client-Identifier: tv-client-123\r\n"));

        // OPTIONS preflight without X-Plex-Client-Identifier -> 204 without Content-Length
        let preflight = parse_http_head(
            b"OPTIONS /player/timeline/poll HTTP/1.1\r\nOrigin: https://app.plex.tv\r\n\r\n",
        )
        .unwrap();
        assert_eq!(preflight.method, Method::Options);
        assert_eq!(preflight.client_id, None);
        let pre_resp = HttpResponse {
            status: 204,
            reason: "No Content",
            content_type: "text/plain; charset=utf-8",
            client_identifier: "tv-client-123".to_owned(),
            cors_origin: preflight.cors_origin,
            cors_preflight: true,
            body: Vec::new(),
        };
        let pre_wire = String::from_utf8(pre_resp.to_bytes()).unwrap();
        assert!(pre_wire.starts_with("HTTP/1.1 204 No Content\r\n"));
        assert!(!pre_wire.contains("Content-Length:"));
        assert!(!pre_wire.contains("Content-Type:"));
        assert!(pre_wire.contains("Access-Control-Allow-Headers:"));
        assert!(pre_wire.contains("Access-Control-Allow-Private-Network: true\r\n"));
        assert!(pre_wire.contains("X-Plex-Client-Identifier: tv-client-123\r\n"));

        // Unsupported method -> 405 echoing allowed cors_origin
        let err = parse_http_head(
            b"PUT /resources HTTP/1.1\r\nOrigin: https://app.plex.tv\r\n\r\n",
        )
        .unwrap_err();
        assert_eq!(err.status, 405);
        assert_eq!(err.cors_origin.as_deref(), Some("https://app.plex.tv"));

        // Transfer-Encoding -> 400 echoing allowed cors_origin
        let err = parse_http_head(
            b"POST /resources HTTP/1.1\r\nOrigin: https://app.plex.tv\r\nTransfer-Encoding: chunked\r\n\r\n",
        )
        .unwrap_err();
        assert_eq!(err.status, 400);
        assert_eq!(err.cors_origin.as_deref(), Some("https://app.plex.tv"));

        // Duplicate Origin headers -> 403 fail closed with cors_origin: None
        let err = parse_http_head(
            b"GET /resources HTTP/1.1\r\nOrigin: https://app.plex.tv\r\nOrigin: https://app.plex.tv\r\n\r\n",
        )
        .unwrap_err();
        assert_eq!(err.status, 403);
        assert_eq!(err.cors_origin, None);

        // Foreign Origin -> 403 with cors_origin: None
        for bad in [
            "https://evil.com",
            "http://app.plex.tv",
            "http://localhost:3000",
            "null",
            "https://plex.tv.evil.com",
        ] {
            let raw = format!("GET /resources HTTP/1.1\r\nOrigin: {bad}\r\n\r\n");
            let err = parse_http_head(raw.as_bytes()).unwrap_err();
            assert_eq!(err.status, 403, "origin {bad}");
            assert_eq!(err.cors_origin, None, "origin {bad}");
        }

        // Conflicting X-Plex-Client-Identifier headers or header vs query -> 400
        let err = parse_http_head(
            b"GET /player/playback/play HTTP/1.1\r\nX-Plex-Client-Identifier: a\r\nX-Plex-Client-Identifier: b\r\n\r\n",
        )
        .unwrap_err();
        assert_eq!(err.status, 400);
        let err = parse_http_head(
            b"GET /player/playback/play?X-Plex-Client-Identifier=b HTTP/1.1\r\nX-Plex-Client-Identifier: a\r\n\r\n",
        )
        .unwrap_err();
        assert_eq!(err.status, 400);

        // Conflicting X-Plex-Target-Client-Identifier -> 400
        let err = parse_http_head(
            b"GET /player/playback/play?X-Plex-Target-Client-Identifier=b HTTP/1.1\r\nX-Plex-Client-Identifier: c\r\nX-Plex-Target-Client-Identifier: a\r\n\r\n",
        )
        .unwrap_err();
        assert_eq!(err.status, 400);

        // Client identifier via query param accepted
        let ok = parse_http_head(
            b"GET /player/playback/play?X-Plex-Client-Identifier=q1 HTTP/1.1\r\n\r\n",
        )
        .unwrap();
        assert_eq!(ok.client_id.as_deref(), Some("q1"));
    }

    #[test]
    fn play_media_and_mirror_security_validation() {
        let q = parse_query(
            "key=/library/metadata/12345&offset=0&containerKey=/playQueues/77?own=1&machineIdentifier=srv-1",
        )
        .unwrap();
        let ep = decode_endpoint(Method::Get, "/player/playback/playMedia", &q)
            .unwrap()
            .unwrap();
        assert_eq!(
            ep,
            CompanionEndpoint::Playback(PlaybackWireCmd::PlayMedia(PlayMediaCommand {
                machine_id: Some("srv-1".to_owned()),
                rk: "12345".to_owned(),
                offset_ns: Some(0),
                play_queue_id: Some(77),
                transient: None,
            }))
        );

        let q = parse_query("ratingKey=99&offset=1250&playQueueID=42").unwrap();
        let ep = decode_endpoint(Method::Get, "/player/playback/playMedia", &q)
            .unwrap()
            .unwrap();
        assert_eq!(
            ep,
            CompanionEndpoint::Playback(PlaybackWireCmd::PlayMedia(PlayMediaCommand {
                machine_id: None,
                rk: "99".to_owned(),
                offset_ns: Some(1_250_000_000),
                play_queue_id: Some(42),
                transient: None,
            }))
        );

        // Non-transient token never stores transient server spec
        let q = parse_query(
            "ratingKey=99&machineIdentifier=srv-1&protocol=http&address=1.2.3.4&token=secret",
        )
        .unwrap();
        let CompanionEndpoint::Playback(PlaybackWireCmd::PlayMedia(pm)) =
            decode_endpoint(Method::Get, "/player/playback/playMedia", &q)
                .unwrap()
                .unwrap()
        else {
            panic!("expected PlayMedia");
        };
        assert_eq!(pm.transient, None);

        // Transient security rejections
        for bad in [
            "ratingKey=99&machineIdentifier=srv-1&protocol=http&address=192.168.1.10&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10&token=transient-",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10&token=transient-ab%20c",
            "ratingKey=99&machineIdentifier=srv%0a1&protocol=https&address=192.168.1.10&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10/bad&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10?x=1&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=user@192.168.1.10&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=https://192.168.1.10&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=[::1&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10:32400&token=transient-abc",
        ] {
            let q = parse_query(bad).unwrap();
            assert!(
                decode_endpoint(Method::Get, "/player/playback/playMedia", &q).is_err(),
                "should reject {bad}"
            );
        }

        // Valid transient with plex.direct pin and IPv6 literals
        let q = parse_query(
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192-168-1-10.hash.plex.direct&port=32400&token=transient-abc",
        )
        .unwrap();
        let CompanionEndpoint::Playback(PlaybackWireCmd::PlayMedia(pm)) =
            decode_endpoint(Method::Get, "/player/playback/playMedia", &q)
                .unwrap()
                .unwrap()
        else {
            panic!("expected PlayMedia");
        };
        let t = pm.transient.unwrap();
        assert_eq!(t.origin.base(), "https://192-168-1-10.hash.plex.direct:32400");
        assert!(t.pin.is_some());

        for addr in ["[::1]", "2001:db8::1"] {
            let raw = format!(
                "ratingKey=99&machineIdentifier=srv-1&protocol=https&address={addr}&token=transient-abc"
            );
            let q = parse_query(&raw).unwrap();
            let CompanionEndpoint::Playback(PlaybackWireCmd::PlayMedia(pm)) =
                decode_endpoint(Method::Get, "/player/playback/playMedia", &q)
                    .unwrap()
                    .unwrap()
            else {
                panic!("expected PlayMedia");
            };
            assert!(pm.transient.unwrap().origin.is_tls());
        }

        // mirror/details never builds TransientServerSpec
        let q = parse_query(
            "key=/library/metadata/44&machineIdentifier=srv-1&protocol=https&address=1.2.3.4&token=transient-abc",
        )
        .unwrap();
        let ep = decode_endpoint(Method::Get, "/player/mirror/details", &q)
            .unwrap()
            .unwrap();
        assert_eq!(
            ep,
            CompanionEndpoint::MirrorDetails(MirrorCommand {
                machine_id: Some("srv-1".to_owned()),
                rk: "44".to_owned(),
            })
        );
    }

    #[test]
    fn subscribe_streams_seek_nav_text_and_set_parameters() {
        assert!(decode_endpoint(
            Method::Get,
            "/player/timeline/subscribe",
            &parse_query("protocol=https&port=32400").unwrap(),
        )
        .is_err());
        assert!(decode_endpoint(
            Method::Get,
            "/player/timeline/subscribe",
            &parse_query("protocol=http&port=80").unwrap(),
        )
        .is_err());
        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/timeline/subscribe",
                &parse_query("protocol=http").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::TimelineSubscribe { port: None }
        );
        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/timeline/subscribe",
                &parse_query("protocol=ServerProxy").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::TimelineSubscribe { port: None }
        );
        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/timeline/subscribe",
                &parse_query("protocol=HTTP&port=32400&address=8.8.8.8").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::TimelineSubscribe { port: Some(32400) }
        );

        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/playback/setParameters",
                &parse_query("volume=50&shuffle=1").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::Playback(PlaybackWireCmd::SetParametersIgnored)
        );

        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/playback/setStreams",
                &parse_query("audioStreamID=3&subtitleStreamID=0").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::Playback(PlaybackWireCmd::SetStreams {
                audio_stream_id: Some(3),
                subtitle_stream_id: Some(0),
            })
        );
        assert!(decode_endpoint(
            Method::Get,
            "/player/playback/setStreams",
            &parse_query("subtitleStreamID=-1").unwrap(),
        )
        .is_err());

        for (path, action) in [
            ("/player/navigation/moveUp", NavAction::MoveUp),
            ("/player/navigation/moveDown", NavAction::MoveDown),
            ("/player/navigation/moveLeft", NavAction::MoveLeft),
            ("/player/navigation/moveRight", NavAction::MoveRight),
            ("/player/navigation/select", NavAction::Select),
            ("/player/navigation/back", NavAction::Back),
            ("/player/navigation/home", NavAction::Home),
            ("/player/navigation/contextMenu", NavAction::ContextMenu),
            ("/player/navigation/toggleOSD", NavAction::ToggleOsd),
            ("/player/navigation/music", NavAction::Music),
            ("/player/navigation/pageUp", NavAction::PageUp),
            ("/player/navigation/pageDown", NavAction::PageDown),
        ] {
            assert_eq!(
                decode_endpoint(Method::Get, path, &[]).unwrap().unwrap(),
                CompanionEndpoint::Navigation(action)
            );
        }

        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/application/setText",
                &parse_query("text=hello+world").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::Text(TextCommand::SetText {
                text: "hello world".to_owned(),
            })
        );
        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/application/sendString",
                &parse_query("text=abc").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::Text(TextCommand::SendString {
                text: "abc".to_owned(),
            })
        );
        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/playback/seekTo",
                &parse_query("offset=42000").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::Playback(PlaybackWireCmd::SeekTo { offset_ms: 42000 })
        );
        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/playback/skipTo",
                &parse_query("playQueueItemID=15").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::Playback(PlaybackWireCmd::SkipTo {
                play_queue_item_id: Some(15),
                rating_key: None,
            })
        );
        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/playback/refreshPlayQueue",
                &parse_query("playQueueID=9").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::Playback(PlaybackWireCmd::RefreshPlayQueue { play_queue_id: 9 })
        );
    }

    #[test]
    fn xml_serializers_and_proxy_envelope_parser() {
        let mut t = TimelineState::stopped();
        t.continuing = true;
        let xml_stopped = format_timeline_xml(7, &t, None, false);
        assert!(xml_stopped.contains("location=\"navigation\""));
        assert!(xml_stopped.contains("state=\"stopped\""));
        assert!(xml_stopped.contains("continuing=\"1\""));
        assert!(!xml_stopped.contains("volume"));
        assert!(!xml_stopped.contains("containerKey="));
        assert!(!xml_stopped.contains("providerIdentifier="));
        assert!(!xml_stopped.contains("itemType="));
        assert!(!xml_stopped.contains("mediaIndex="));
        assert!(!xml_stopped.contains("partIndex="));

        t.state = TimelinePlaybackState::Playing;
        t.machine_id = "srv-1".to_owned();
        t.rk = "101".to_owned();
        t.key = "/library/metadata/101".to_owned();
        t.time_ms = 5000;
        t.duration_ms = 120000;
        t.pq_id = "88".to_owned();
        t.pq_item_id = "99".to_owned();
        t.pq_version = 3;
        t.audio_stream_id = 4;
        t.subtitle_stream_id = 5;
        t.has_prev = true;
        t.has_next = true;

        let xml_video = format_timeline_xml(8, &t, Some("video"), false);
        assert!(xml_video.contains("location=\"fullScreenVideo\""));
        assert!(xml_video.contains("providerIdentifier=\"com.plexapp.plugins.library\""));
        assert!(xml_video.contains("itemType=\"video\""));
        assert!(xml_video.contains("containerKey=\"/playQueues/88\""));
        assert!(xml_video.contains("mediaIndex=\"0\""));
        assert!(xml_video.contains("partIndex=\"0\""));
        assert!(xml_video.contains("playQueueID=\"88\""));
        assert!(xml_video.contains("playQueueItemID=\"99\""));
        assert!(xml_video.contains("playQueueVersion=\"3\""));
        assert!(xml_video.contains("audioStreamID=\"4\""));
        assert!(xml_video.contains("subtitleStreamID=\"5\""));
        assert!(xml_video.contains("controllable=\"playPause,stop,seekTo,stepBack,stepForward,skipPrevious,skipNext,skipTo,audioStream,subtitleStream\""));
        assert!(!xml_video.contains("volume"));
        assert!(!xml_video.contains("type=\"music\""));

        let mut t_no_pq = t.clone();
        t_no_pq.pq_id.clear();
        let xml_no_pq = format_timeline_xml(8, &t_no_pq, Some("video"), false);
        assert!(xml_no_pq.contains("containerKey=\"/library/metadata/101\""), "{xml_no_pq}");

        let xml_music = format_timeline_xml(8, &t, Some("music"), false);
        assert!(xml_music.contains("type=\"music\""));
        assert!(!xml_music.contains("type=\"video\""));

        let xml_photo = format_timeline_xml(8, &t, Some("photo"), false);
        assert!(xml_photo.contains("type=\"photo\""));
        assert!(!xml_photo.contains("type=\"video\""));

        let xml_unknown = format_timeline_xml(8, &t, Some("bogus"), false);
        assert!(!xml_unknown.contains("<Timeline"));

        assert!(format_disconnected_xml(11).contains("commandID=\"11\" disconnected=\"1\""));

        let proxy_xml = br#"<?xml version="1.0" encoding="utf-8"?>
<MediaContainer commandID="9">
  <Command id="p1" context="/player/playback/seekTo?offset=12000" clientIdentifier="ctrl-1"/>
  <Command id="p2" type="timeline" command="poll" wait="1" X-Plex-Client-Identifier="ctrl-2"/>
  <Command id="p3" context="/player/application/setText" text="hi &amp; bye" clientIdentifier="ctrl-3"/>
</MediaContainer>"#;
        let cmds = parse_proxy_envelope(proxy_xml).unwrap();
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0].proxy_id.as_deref(), Some("p1"));
        assert_eq!(cmds[0].command_id, 9);
        assert_eq!(cmds[0].client_id.as_deref(), Some("ctrl-1"));
        assert_eq!(cmds[0].path, "/player/playback/seekTo");
        assert_eq!(
            cmds[0].params,
            vec![("offset".to_owned(), "12000".to_owned())]
        );

        assert_eq!(cmds[1].path, "/player/timeline/poll");
        assert!(!cmds[1].params.iter().any(|(k, _)| k == "type"));
        assert!(cmds[1]
            .params
            .iter()
            .any(|(k, v)| k == "wait" && v == "1"));

        assert_eq!(cmds[2].path, "/player/application/setText");
        assert_eq!(
            cmds[2].params,
            vec![("text".to_owned(), "hi & bye".to_owned())]
        );
    }

    #[test]
    fn preferred_port_and_lan_ip_validation() {
        assert_eq!(preferred_http_port(None), 32500);
        assert_eq!(preferred_http_port(Some("debug")), 32501);
        assert_eq!(preferred_http_port(Some("nightly")), 32502);

        for ok in [
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.50",
            "127.0.0.1",
            "169.254.1.2",
            "::1",
            "fe80::1",
            "fc00::1",
            "::ffff:192.168.1.1",
        ] {
            assert!(LanIp::parse(ok).is_some(), "expected LAN IP: {ok}");
        }
        for bad in ["8.8.8.8", "0.0.0.0", "224.0.0.1", "2001:4860::1", "::"] {
            assert!(LanIp::parse(bad).is_none(), "expected reject IP: {bad}");
        }
    }

    #[test]
    fn http_smuggling_origin_and_query_boundary_cases() {
        for bad_origin in [
            "https://plex.tv:8443",
            "https://user@plex.tv",
            "https://app.plex.tv.",
            "https://app.plex.tv.:443",
            "https://.plex.tv",
            "https://a..plex.tv",
            "https://-bad.plex.tv",
            "https://bad-.plex.tv",
            "https://app.plex.tv/sub",
            "https://app.plex.tv?x=1",
            "https://app.plex.tv#frag",
        ] {
            assert!(
                !is_allowed_origin(bad_origin),
                "origin should be rejected: {bad_origin}"
            );
            let raw = format!("GET /resources HTTP/1.1\r\nOrigin: {bad_origin}\r\n\r\n");
            let err = parse_http_head(raw.as_bytes()).unwrap_err();
            assert_eq!(err.status, 403, "origin {bad_origin}");
            assert_eq!(err.cors_origin, None, "origin {bad_origin}");
        }

        // Leading/trailing OWS trimmed on valid Origin
        let ok = parse_http_head(
            b"GET /resources HTTP/1.1\r\norigin:   https://app.plex.tv   \r\n\r\n",
        )
        .unwrap();
        assert_eq!(ok.cors_origin.as_deref(), Some("https://app.plex.tv"));

        // Duplicate Origin with mixed case -> 403 fail closed
        let dup = parse_http_head(
            b"GET /resources HTTP/1.1\r\norigin: https://app.plex.tv\r\nORIGIN: https://evil.com\r\n\r\n",
        )
        .unwrap_err();
        assert_eq!(dup.status, 403);
        assert_eq!(dup.cors_origin, None);

        // Duplicate Content-Length: identical allowed, differing rejected
        assert_eq!(
            parse_content_length(
                b"POST /resources HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\n",
            ),
            Ok(5)
        );
        assert_eq!(
            parse_content_length(
                b"POST /resources HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n",
            ),
            Err(WireError::BadContentLength)
        );
        let cl_conflict = parse_http_head(
            b"POST /resources HTTP/1.1\r\nOrigin: https://app.plex.tv\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n",
        )
        .unwrap_err();
        assert_eq!(cl_conflict.status, 400);
        assert_eq!(
            cl_conflict.cors_origin.as_deref(),
            Some("https://app.plex.tv")
        );

        assert_eq!(
            parse_content_length(b"POST / HTTP/1.1\r\nContent-Length: -1\r\n\r\n"),
            Err(WireError::BadContentLength)
        );
        assert_eq!(
            parse_content_length(b"POST / HTTP/1.1\r\nContent-Length: +5\r\n\r\n"),
            Err(WireError::BadContentLength)
        );
        assert_eq!(
            parse_content_length(
                format!(
                    "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    MAX_HTTP_BODY_BYTES + 1
                )
                .as_bytes(),
            ),
            Err(WireError::TooLarge)
        );
        assert_eq!(
            parse_content_length(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"),
            Err(WireError::TransferEncodingUnsupported)
        );

        // Oversized head and head-end scanner bounds
        let mut exact_head = vec![b'A'; MAX_HTTP_HEAD_BYTES - 4];
        exact_head.extend_from_slice(b"\r\n\r\n");
        assert_eq!(find_http_head_end(&exact_head), Some(MAX_HTTP_HEAD_BYTES));

        let mut over_head = vec![b'A'; MAX_HTTP_HEAD_BYTES - 3];
        over_head.extend_from_slice(b"\r\n\r\n");
        assert_eq!(find_http_head_end(&over_head), None);
        assert_eq!(
            parse_http_head(&vec![b'A'; MAX_HTTP_HEAD_BYTES + 1])
                .unwrap_err()
                .status,
            400
        );

        // Smuggling / malformed request-line and header-name shapes
        for bad_req in [
            b"GET  /resources HTTP/1.1\r\n\r\n".as_slice(),
            b"GET /resources HTTP/1.1 \r\n\r\n".as_slice(),
            b"GET http://127.0.0.1/resources HTTP/1.1\r\n\r\n".as_slice(),
            b"GET /resources HTTP/1.1\r\nOrigin : https://app.plex.tv\r\n\r\n".as_slice(),
            b"GET /resources HTTP/1.1\r\nX-Fold:\r\n continued\r\n\r\n".as_slice(),
        ] {
            assert_eq!(parse_http_head(bad_req).unwrap_err().status, 400);
        }

        // Percent-decoding & query bounds
        assert_eq!(parse_query("q=%ZZ"), Err(WireError::InvalidQuery));
        assert_eq!(parse_query("q=%A"), Err(WireError::InvalidQuery));
        assert_eq!(parse_query("q=%C0%AF"), Err(WireError::InvalidUtf8));
        assert_eq!(
            parse_query("a=1+2&b=1%2B2").unwrap(),
            vec![
                ("a".to_owned(), "1 2".to_owned()),
                ("b".to_owned(), "1+2".to_owned())
            ]
        );
        let too_many_params = (0..=MAX_QUERY_PARAMS)
            .map(|i| format!("k{i}=1"))
            .collect::<Vec<_>>()
            .join("&");
        assert_eq!(parse_query(&too_many_params), Err(WireError::TooLarge));
    }

    #[test]
    fn play_media_transient_and_param_boundaries() {
        for bad_query in [
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=127.0.0.1:8080&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=[::1]:80&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10&port=0&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10&port=65536&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10&port=&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10%23frag&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10%09evil&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10%00&token=transient-abc",
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=192.168.1.10&token=transient-ab%0ac",
            "ratingKey=99&machineIdentifier=srv%7f1&protocol=https&address=192.168.1.10&token=transient-abc",
            "ratingKey=99&offset=-1",
            "ratingKey=99&offset=9223372036854775807",
            "ratingKey=99&offset=9223372036855",
            "ratingKey=99&playQueueID=0",
            "ratingKey=99&playQueueID=-5",
            "ratingKey=99&type=Music",
            "ratingKey=99&type=Photo",
            "ratingKey=123456789012345678901",
            "ratingKey=12abc",
        ] {
            let q = parse_query(bad_query).unwrap();
            assert!(
                decode_endpoint(Method::Get, "/player/playback/playMedia", &q).is_err(),
                "should reject playMedia query: {bad_query}"
            );
        }

        // Public IPv6 literal with HTTPS is permitted for transient-... per SPEC_PR3 §3.5
        let q = parse_query(
            "ratingKey=99&machineIdentifier=srv-1&protocol=https&address=2001:4860:4860::8888&token=transient-abc",
        )
        .unwrap();
        let CompanionEndpoint::Playback(PlaybackWireCmd::PlayMedia(pm)) =
            decode_endpoint(Method::Get, "/player/playback/playMedia", &q)
                .unwrap()
                .unwrap()
        else {
            panic!("expected PlayMedia");
        };
        let t = pm.transient.unwrap();
        assert_eq!(t.origin.base(), "https://[2001:4860:4860::8888]:32400");
        assert!(t.pin.is_none());

        // containerKey=/playQueues/123?own=1 and max non-overflowing offset
        let q = parse_query(
            "ratingKey=12345678901234567890&offset=9223372036854&containerKey=/playQueues/123?own=1",
        )
        .unwrap();
        let CompanionEndpoint::Playback(PlaybackWireCmd::PlayMedia(pm)) =
            decode_endpoint(Method::Get, "/player/playback/playMedia", &q)
                .unwrap()
                .unwrap()
        else {
            panic!("expected PlayMedia");
        };
        assert_eq!(pm.offset_ns, Some(9_223_372_036_854_000_000));
        assert_eq!(pm.play_queue_id, Some(123));

        // playQueueID=0 via containerKey yields None rather than 0
        let q = parse_query("ratingKey=99&containerKey=/playQueues/0").unwrap();
        let CompanionEndpoint::Playback(PlaybackWireCmd::PlayMedia(pm)) =
            decode_endpoint(Method::Get, "/player/playback/playMedia", &q)
                .unwrap()
                .unwrap()
        else {
            panic!("expected PlayMedia");
        };
        assert_eq!(pm.play_queue_id, None);

        // subscribe port boundaries
        assert!(decode_endpoint(
            Method::Get,
            "/player/timeline/subscribe",
            &parse_query("protocol=http&port=1023").unwrap(),
        )
        .is_err());
        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/timeline/subscribe",
                &parse_query("protocol=http&port=1024").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::TimelineSubscribe { port: Some(1024) }
        );
        assert_eq!(
            decode_endpoint(
                Method::Get,
                "/player/timeline/subscribe",
                &parse_query("protocol=http&port=65535").unwrap(),
            )
            .unwrap()
            .unwrap(),
            CompanionEndpoint::TimelineSubscribe { port: Some(65535) }
        );
        assert!(decode_endpoint(
            Method::Get,
            "/player/timeline/subscribe",
            &parse_query("protocol=http&port=65536").unwrap(),
        )
        .is_err());
    }

    #[test]
    fn lan_ip_and_xml_proxy_edge_cases() {
        for ok in [
            "::ffff:192.168.1.5",
            "169.254.1.1",
            "fe80::1",
            "fd12::1",
            "[::1]",
        ] {
            assert!(LanIp::parse(ok).is_some(), "expected LAN IP: {ok}");
        }
        assert_eq!(
            LanIp::parse("::ffff:192.168.1.5")
                .unwrap()
                .format_authority(32400),
            "192.168.1.5:32400"
        );
        for bad in [
            "100.64.0.1",
            "::ffff:8.8.8.8",
            "::ffff:0.0.0.0",
            "0.0.0.0",
            "255.255.255.255",
            "ff02::1",
            "fec0::1",
            "2001:4860:4860::8888",
        ] {
            assert!(LanIp::parse(bad).is_none(), "expected reject IP: {bad}");
        }

        // XML escaping on ratingKey, machineIdentifier, playQueueID, and negative timestamp clamp
        let mut t = TimelineState::stopped();
        t.state = TimelinePlaybackState::Playing;
        t.rk = "1\"<>&'\x01".to_owned();
        t.machine_id = "m\"<>&'".to_owned();
        t.pq_id = "pq\"<>&'".to_owned();
        t.time_ms = -500;
        t.duration_ms = -10;
        let xml = format_timeline_xml(1, &t, Some("video"), false);
        assert!(xml.contains("time=\"0\""));
        assert!(xml.contains("duration=\"0\""));
        assert!(xml.contains("ratingKey=\"1&quot;&lt;&gt;&amp;&apos;\""));
        assert!(xml.contains("machineIdentifier=\"m&quot;&lt;&gt;&amp;&apos;\""));
        assert!(xml.contains("playQueueID=\"pq&quot;&lt;&gt;&amp;&apos;\""));

        // Proxy XML comments, entities, commandID precedence, invalid clientIdentifier, and max commands
        let proxy_xml = br#"<?xml version="1.0" encoding="utf-8"?>
<MediaContainer commandID="5">
  <!-- comment containing <Command id="evil" clientIdentifier="bad" context="/player/playback/stop"/> -->
  <Command id="p1" commandID="12" clientIdentifier="ctrl-1" context="/player/application/setText" text="&amp;quot;&#65;&#x42;"/>
  <Command id="p2" clientIdentifier="ctrl-2" context="/player/playback/pause"/>
</MediaContainer>"#;
        let cmds = parse_proxy_envelope(proxy_xml).unwrap();
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].command_id, 12);
        assert_eq!(
            cmds[0].params,
            vec![("text".to_owned(), "&quot;AB".to_owned())]
        );
        assert_eq!(cmds[1].command_id, 5);

        assert_eq!(
            parse_proxy_envelope(
                br#"<MediaContainer><Command id="p1" clientIdentifier="bad&#10;id" context="/player/playback/play"/></MediaContainer>"#,
            ),
            Err(WireError::InvalidHeader)
        );
        assert_eq!(
            parse_proxy_envelope(
                br#"<MediaContainer><Command id="p1" clientIdentifier="" context="/player/playback/play"/></MediaContainer>"#,
            ),
            Err(WireError::InvalidHeader)
        );

        let mut many = String::from("<MediaContainer commandID=\"1\">");
        for i in 0..=MAX_PROXY_COMMANDS {
            many.push_str(&format!(
                "<Command id=\"p{i}\" clientIdentifier=\"c1\" context=\"/player/playback/play\"/>"
            ));
        }
        many.push_str("</MediaContainer>");
        assert_eq!(
            parse_proxy_envelope(many.as_bytes()),
            Err(WireError::TooLarge)
        );
        assert_eq!(
            parse_proxy_envelope(b"<!-->"),
            Err(WireError::Malformed)
        );
        assert_eq!(
            parse_content_length(b"GET / HTTP/1.1\r\nContent-Length : 5\r\n\r\n"),
            Err(WireError::Malformed)
        );

        let cdata_xml = br#"<MediaContainer commandID="3">
  <![CDATA[<Command type="playback" command="play"/>]]>
  <Command id="real-1" clientIdentifier="ctrl-1" type="playback" command="pause"/>
</MediaContainer>"#;
        let cdata_cmds = parse_proxy_envelope(cdata_xml).unwrap();
        assert_eq!(cdata_cmds.len(), 1);
        assert_eq!(cdata_cmds[0].proxy_id.as_deref(), Some("real-1"));
        assert_eq!(cdata_cmds[0].path, "/player/playback/pause");

        assert_eq!(
            parse_proxy_envelope(br#"<MediaContainer><![CDATA[<Command"#),
            Err(WireError::Malformed)
        );
    }

    #[test]
    fn parse_proxy_envelope_handles_pms_command_id_without_id_attr() {
        let pms_xml = br#"<MediaContainer><Command commandID="42" path="/player/timeline/poll" query="wait=1&amp;commandID=7" clientIdentifier="ctrl-1"/></MediaContainer>"#;
        let cmds = parse_proxy_envelope(pms_xml).unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].proxy_id, None);
        assert_eq!(cmds[0].command_id, 42);
        assert_eq!(cmds[0].client_id.as_deref(), Some("ctrl-1"));
        assert_eq!(cmds[0].path, "/player/timeline/poll");
        assert_eq!(
            cmds[0].params,
            vec![
                ("wait".to_owned(), "1".to_owned()),
                ("commandID".to_owned(), "7".to_owned()),
            ]
        );
    }

    #[test]
    fn parse_proxy_envelope_normalizes_pms_query_attrs_and_proxy_subscribe() {
        let res_xml = format_resources_xml(&CompanionIdentity {
            client_id: "tv-1".to_owned(),
            device_name: "TV".to_owned(),
            product: "Plyn".to_owned(),
            version: "0.11.0".to_owned(),
            platform: "webOS".to_owned(),
            platform_version: "4.10.2".to_owned(),
            http_port: 32501,
        });
        assert!(res_xml.contains("protocolVersion=\"3\""), "{res_xml}");

        let pms_play_xml = br#"<MediaContainer><Command path="/player/playback/playMedia" commandID="42" clientIdentifier="ctrl" deviceName="Plex Web" queryKey="/library/metadata/99" queryOffset="15000" queryContainerKey="/playQueues/7?own=1" queryPlayqueueid="7" queryMachineIdentifier="m-1" queryProtocol="https" queryAddress="127-0-0-1.abc.plex.direct" queryPort="32400" queryToken="transient-tok" queryType="video" queryCommandID="9"/></MediaContainer>"#;
        let cmds = parse_proxy_envelope(pms_play_xml).unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].command_id, 42);
        assert_eq!(cmds[0].client_id.as_deref(), Some("ctrl"));
        assert!(!cmds[0].params.iter().any(|(k, _)| k == "deviceName"));
        let decoded = decode_endpoint(Method::Get, &cmds[0].path, &cmds[0].params)
            .unwrap()
            .unwrap();
        let CompanionEndpoint::Playback(PlaybackWireCmd::PlayMedia(pm)) = decoded else {
            panic!("unexpected endpoint: {decoded:?}");
        };
        assert_eq!(pm.rk, "99");
        assert_eq!(pm.offset_ns, Some(15_000 * 1_000_000));
        assert_eq!(pm.play_queue_id, Some(7));
        assert_eq!(pm.machine_id.as_deref(), Some("m-1"));
        let tr = pm.transient.expect("transient server spec");
        assert_eq!(tr.machine_id, "m-1");
        assert_eq!(tr.token, "transient-tok");
        assert_eq!(tr.origin.authority(), "127-0-0-1.abc.plex.direct:32400");
        assert_eq!(parse_command_id(&cmds[0].params), Some(9));

        let pms_sub_xml = br#"<MediaContainer><Command path="/player/timeline/subscribe" commandID="5" clientIdentifier="ServerProxy" deviceName="Home" queryProtocol="ServerProxy"/></MediaContainer>"#;
        let sub_cmds = parse_proxy_envelope(pms_sub_xml).unwrap();
        assert_eq!(sub_cmds.len(), 1);
        assert_eq!(sub_cmds[0].command_id, 5);
        assert_eq!(
            decode_endpoint(Method::Get, &sub_cmds[0].path, &sub_cmds[0].params)
                .unwrap()
                .unwrap(),
            CompanionEndpoint::TimelineSubscribe { port: None }
        );
    }

    #[test]
    fn extract_pubsub_envelope_handles_keepalive_xml_and_json_shapes() {
        // Keepalive / empty / garbage ignored
        assert_eq!(extract_pubsub_envelope(""), None);
        assert_eq!(extract_pubsub_envelope(" \r\n\t "), None);
        assert_eq!(extract_pubsub_envelope("hello"), None);
        assert_eq!(extract_pubsub_envelope("  hello \n"), None);
        assert_eq!(extract_pubsub_envelope("not-xml-or-json"), None);

        // Raw XML accepted up to MAX_HTTP_BODY_BYTES and rejected above
        let raw_xml = r#"  <MediaContainer commandID="3"><Command clientIdentifier="c1" path="/player/playback/play"/></MediaContainer>  "#;
        let bytes = extract_pubsub_envelope(raw_xml).unwrap();
        let cmds = parse_proxy_envelope(&bytes).unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].command_id, 3);
        assert_eq!(cmds[0].path, "/player/playback/play");

        let oversized_xml = format!(
            "<MediaContainer><Command clientIdentifier=\"c1\" path=\"/player/application/setText\" text=\"{}\"/></MediaContainer>",
            "a".repeat(MAX_HTTP_BODY_BYTES)
        );
        assert_eq!(extract_pubsub_envelope(&oversized_xml), None);

        // Non-companion > 64 KiB JSON frames ignored without error
        let huge_playing = format!(
            "{{\"NotificationContainer\":{{\"type\":\"playing\",\"PlaySessionStateNotification\":[{{\"title\":\"{}\"}}]}}}}",
            "x".repeat(MAX_HTTP_BODY_BYTES + 1024)
        );
        assert!(huge_playing.len() > MAX_HTTP_BODY_BYTES);
        assert_eq!(extract_pubsub_envelope(&huge_playing), None);
        assert_eq!(
            extract_pubsub_envelope(r#"{"NotificationContainer":{"type":"timeline","TimelineEntry":[]}}"#),
            None
        );

        // NotificationContainer with XML string fields ("xml", "payload", "command", "data")
        for field in ["xml", "payload", "command", "data"] {
            let json = format!(
                "{{\"NotificationContainer\":{{\"type\":\"companion\",\"{field}\":\" <MediaContainer commandID=\\\"8\\\"><Command clientIdentifier=\\\"c1\\\" type=\\\"playback\\\" command=\\\"pause\\\"/></MediaContainer> \"}}}}"
            );
            let extracted = extract_pubsub_envelope(&json).unwrap();
            let parsed = parse_proxy_envelope(&extracted).unwrap();
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].command_id, 8);
            assert_eq!(parsed[0].path, "/player/playback/pause");
        }

        // Direct attribute-carrying CompanionNotification + primitives only + XML escaping
        let direct = r#"{
            "NotificationContainer": {
                "type": "companion",
                "commandID": 11,
                "CompanionNotification": {
                    "clientIdentifier": "ctrl-direct",
                    "path": "/player/application/setText",
                    "text": "A & \"B\" <C>",
                    "paused": false,
                    "wait": true,
                    "offset": 1500,
                    "ignoredNull": null,
                    "ignoredObj": {"a": 1},
                    "ignoredArr": [1, 2],
                    "bad key!": "dropped"
                }
            }
        }"#;
        let direct_bytes = extract_pubsub_envelope(direct).unwrap();
        let direct_cmds = parse_proxy_envelope(&direct_bytes).unwrap();
        assert_eq!(direct_cmds.len(), 1);
        assert_eq!(direct_cmds[0].command_id, 11);
        assert_eq!(direct_cmds[0].client_id.as_deref(), Some("ctrl-direct"));
        assert_eq!(direct_cmds[0].path, "/player/application/setText");
        assert!(direct_cmds[0].params.contains(&("text".to_owned(), "A & \"B\" <C>".to_owned())));
        assert!(direct_cmds[0].params.contains(&("paused".to_owned(), "0".to_owned())));
        assert!(direct_cmds[0].params.contains(&("wait".to_owned(), "1".to_owned())));
        assert!(direct_cmds[0].params.contains(&("offset".to_owned(), "1500".to_owned())));
        assert!(!direct_cmds[0].params.iter().any(|(k, _)| k.starts_with("ignored") || k.contains('!')));

        // Root-level type == "companion" with nested CompanionNotification -> Command arrays, capped at MAX_PROXY_COMMANDS
        let mut arr = Vec::new();
        for i in 0..=MAX_PROXY_COMMANDS + 3 {
            arr.push(format!(
                "{{\"Command\":{{\"clientIdentifier\":\"c{i}\",\"commandID\":{i},\"type\":\"playback\",\"command\":\"play\"}}}}"
            ));
        }
        let capped_json = format!(
            "{{\"type\":\"companion\",\"CompanionNotification\":[{}]}}",
            arr.join(",")
        );
        let capped_bytes = extract_pubsub_envelope(&capped_json).unwrap();
        let capped_cmds = parse_proxy_envelope(&capped_bytes).unwrap();
        assert_eq!(capped_cmds.len(), MAX_PROXY_COMMANDS);
        assert_eq!(capped_cmds[0].command_id, 0);
        assert_eq!(capped_cmds[MAX_PROXY_COMMANDS - 1].command_id, (MAX_PROXY_COMMANDS - 1) as i64);
    }
}

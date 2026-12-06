//! Plex Companion receiver pure wire codec and Sans-IO state machine (PR 3).

#[allow(dead_code)]
pub(crate) mod machine;
#[allow(dead_code)]
pub(crate) mod wire;

#[allow(dead_code, unused_imports)]
pub(crate) use machine::{
    CompanionEffect, CompanionEvent, CompanionMachine, PlaybackCommand, State,
    GDM_ANNOUNCE_INTERVAL_MS, MAX_COMPANION_CONTROLLERS, MAX_COMPANION_SUBSCRIBERS,
    MAX_PENDING_POLL_WAITERS, POLL_HOLD_MS, SEEK_EDGE_THRESHOLD_MS, SUBSCRIBER_PUSH_INTERVAL_MS,
    SUBSCRIBER_TTL_MS,
};
#[allow(dead_code, unused_imports)]
pub(crate) use wire::{
    decode_endpoint, find_http_head_end, format_ack_xml, format_disconnected_xml,
    format_gdm_bye, format_gdm_hello, format_gdm_response, format_resources_xml,
    format_timeline_xml, is_allowed_origin, is_known_route, parse_command_id,
    parse_content_length, parse_gdm_packet, parse_http_head, parse_proxy_envelope, parse_query,
    preferred_http_port, sanitize_header_id, xml_escape, CompanionEndpoint, CompanionIdentity,
    GdmPacket, HttpReject, HttpResponse, LanIp, Method, MirrorCommand, NavAction, ParsedHttpHead,
    PlayMediaCommand, PlaybackWireCmd, ProxyCommandWire, TextCommand, TimelinePlaybackState,
    TimelineState, TransientServerSpec, WireError, COMPANION_BASE_PORT, DEVICE_CLASS,
    GDM_DISCOVERY_PORT, GDM_MULTICAST_ADDR, GDM_SERVER_PORT, MAX_GDM_PACKET_BYTES,
    MAX_HEADER_VALUE_BYTES, MAX_HTTP_BODY_BYTES, MAX_HTTP_HEAD_BYTES, MAX_PROXY_COMMANDS,
    MAX_QUERY_PARAMS, PROTOCOL_CAPABILITIES, PROTOCOL_NAME, PROTOCOL_VERSION,
};

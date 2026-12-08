//! Plex Companion receiver pure wire codec and Sans-IO state machine (PR 3).

pub(crate) mod machine;
pub(crate) mod wire;

pub(crate) use machine::{CompanionEffect, CompanionEvent, CompanionMachine, PlaybackCommand};
#[cfg(test)]
pub(crate) use machine::State;

pub(crate) use wire::{
    extract_pubsub_envelope, find_http_head_end, is_allowed_origin, parse_content_length,
    preferred_http_port, CompanionIdentity, HttpResponse, LanIp, MirrorCommand, NavAction,
    PlayMediaCommand, TextCommand, TimelineState, TransientServerSpec, MAX_GDM_PACKET_BYTES,
    MAX_HTTP_HEAD_BYTES,
};

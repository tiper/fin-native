//! FinNative's part of the native buffer feed: the film-time anchor of a Jellyfin conversion's
//! first keyframe, and the per-Load setup `prepare_native_open` asks for (the runtime hint, and
//! whether the Load converts its audio to AC3). One call at each site in `native_executor.rs`.
use super::SEEK_STALE_BEHIND_NS;
use crate::open::PhysicalOpen;
use crate::shared::PhysicalShared;
use crate::SessionOpen;
use std::sync::atomic::Ordering;

/// How far above the offset it was asked at a conversion's first keyframe may land and still be read
/// as carrying film time ([`anchored_disp_base`]). Below, the bound is the seek guard's own
/// [`SEEK_STALE_BEHIND_NS`], which already tolerates sparse keyframes (an x264 default GOP at
/// 23.976 fps is 10.4 s).
const FILM_TIME_KEYFRAME_AHEAD_NS: i64 = 1_000_000_000;

/// The display base for a conversion restarted at `offset_ns` whose first keyframe carries `pts`,
/// once that keyframe is rebased to fed-pts 0 (`playpos = fed + pts + base`).
///
/// A server that keeps the file's timestamps (Jellyfin's `CopyTimestamps`) starts a copied video
/// on the keyframe at or before the offset, in film time. The player used to label that keyframe
/// with the offset, so the playhead led the picture by the snap (0.6 s to 5 s measured) and a
/// subtitle in file time showed early. A keyframe in film time is its own position (base 0). A
/// keyframe at 0 (a server that restarted its timestamps) keeps the offset reading, `offset +
/// fed`. Below [`SEEK_STALE_BEHIND_NS`] the two readings differ by less than that window,
/// and film time is what the anchored request asked for. Armed per Load by `FeedCommand::Rebase`'s
/// `anchor` (`Shared::anchor_rebase`).
fn anchored_disp_base(pts: i64, offset_ns: i64) -> i64 {
    if keyframe_in_film_time(pts, offset_ns) { 0 } else { offset_ns.saturating_sub(pts) }
}

/// Does a conversion's first keyframe `pts` carry film time, for a restart asked at `offset_ns`?
fn keyframe_in_film_time(pts: i64, offset_ns: i64) -> bool {
    pts >= offset_ns.saturating_sub(SEEK_STALE_BEHIND_NS)
        && pts <= offset_ns.saturating_add(FILM_TIME_KEYFRAME_AHEAD_NS)
}

/// What the player is told of the landed conversion keyframe (`FeedRaw::conversion_keyframe_ns`):
/// its film time, or `-1` when it carries none.
fn published_conversion_keyframe(pts: i64, offset_ns: i64) -> i64 {
    if keyframe_in_film_time(pts, offset_ns) { pts.max(0) } else { -1 }
}

/// Re-anchor the landed conversion keyframe `pts` ([`anchored_disp_base`]) and log it, once, when the
/// Load armed it (`Shared::anchor_rebase`). `feed_stream` calls it as it rebases that keyframe to fed-pts 0.
pub(super) fn anchor_landed_keyframe(shared: &PhysicalShared, pts: i64) {
    if !shared.anchor_rebase.swap(false, Ordering::Relaxed) {
        return;
    }
    let offset = shared.disp_base.load(Ordering::Relaxed);
    let base = anchored_disp_base(pts, offset);
    shared.disp_base.store(base, Ordering::Relaxed);
    shared.conversion_keyframe_ns.store(published_conversion_keyframe(pts, offset), Ordering::Relaxed);
    plx_base::eventlog::log(&format!(
        "rebase: conversion keyframe pts={}ms at offset {}ms -> disp_base={}ms",
        pts / 1_000_000, offset / 1_000_000, base / 1_000_000
    ));
}

/// Publish this Load's runtime hint and decide whether it converts its audio to AC3 (declared on
/// `session_open`, [`crate::ff::audio::converts_load`]); the answer is also the demuxer's
/// (`set_convert_audio`), off when the Load carries no audio. Runs before the demuxer is spawned.
pub(super) fn prepare_load(
    shared: &PhysicalShared,
    open: Option<&PhysicalOpen>,
    session_open: &mut SessionOpen,
    session_rate: i32,
) -> bool {
    crate::set_convert_audio(false); // Off unless `converts_load` below answers for a converted AC3.
    // The item's runtime, for a server stream whose container carries none (`Shared::adopt_duration_hint`).
    shared.duration_hint_ns.store(open.map_or(0, |o| o.duration_hint_ns), Ordering::Relaxed);
    let converted = !session_open.hints.no_audio
        && open.is_some_and(|o| crate::ff::audio::converts_load(session_rate, o));
    if converted {
        crate::ff::audio::declare_converted(session_open);
    }
    converted
}

#[cfg(test)]
mod tests {
    use super::{anchored_disp_base, published_conversion_keyframe};
    const S: i64 = 1_000_000_000;

    #[test]
    fn a_keyframe_in_film_time_is_its_own_position_and_one_at_zero_keeps_the_offset() {
        // (keyframe pts, offset, base): position = fed + pts + base.
        for (pts, offset, base, why) in [
            (47_900_000_000, 50 * S, 0, "a resume at 50 s lands on the keyframe at 47.9 s, which it reads"),
            (290 * S, 300 * S, 0, "one GOP below the offset is still film time"),
            (301 * S, 300 * S, 0, "a second above it too"),
            (289_570_000_000, 300 * S, 0, "a long 10.43 s GOP below it too"),
            (270 * S, 300 * S, 0, "up to the seek guard's 30 s"),
            (269 * S, 300 * S, 31 * S, "further below is not film time"),
            (302 * S, 300 * S, -2 * S, "nor further above"),
            (0, 600 * S, 600 * S, "a server that restarted at 0 reads offset + fed"),
            (40_000_000, 600 * S, 600 * S - 40_000_000, "from a keyframe near 0 too"),
            (0, 0, 0, "the start"),
            (0, 4 * S, 0, "near the start the anchored request's film time wins"),
        ] {
            assert_eq!(anchored_disp_base(pts, offset), base, "{why}");
        }
    }

    #[test]
    fn only_a_keyframe_in_film_time_is_published_to_the_player() {
        assert_eq!(published_conversion_keyframe(47_900_000_000, 50 * S), 47_900_000_000);
        assert_eq!(published_conversion_keyframe(0, 4 * S), 0, "the start is film time");
        assert_eq!(published_conversion_keyframe(0, 600 * S), -1, "a stream restarted at 0 names no film time");
        assert_eq!(published_conversion_keyframe(269 * S, 300 * S), -1, "nor one too far below the offset");
    }
}

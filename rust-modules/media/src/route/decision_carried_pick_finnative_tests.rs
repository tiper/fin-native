//! **A subtitle a Jellyfin conversion carries.** Such a server puts the picked track into the remux
//! itself, so where the side reader may not read the film a second time the stream is the only place
//! it is drawn from. What the demuxer publishes goes by the track's own number in the film
//! (`plx_play_feed::ff::CarriedAsk`), so the renderer is always asked for the selection's number and
//! the route records which track the live stream was asked for.
use super::*;
use plx_plex::plex::CarriesSubtitles;

/// A film no side reader is admitted to: more than an unmeasured link may read twice.
const HEAVY_KBPS: i64 = 90_000;

/// A lane whose remux carries [`DRAWN`] on a server that puts the picked track into the stream.
fn carrying_lane() -> (CarriesSubtitles, Lane) {
    let carries = CarriesSubtitles::new();
    let mut lane = drawing_lane();
    lane.ps.cur_transport_kbps = HEAVY_KBPS;
    lane.ps.asked_carried_ordinal = Some(DRAWN.0);
    publish_applied_route_projection(&lane.ps);
    assert!(!side_reader_admitted(&lane.ps), "fixture: only the stream can draw it");
    (carries, lane)
}

fn pick(lane: &mut Lane, (ordinal, id): (i32, i64)) {
    commit_subtitle_and_sidecar(&mut lane.ps, ordinal, id, None, String::new(), None);
}

/// The selection, the renderer's track and the live stream's.
fn drawn(lane: &Lane) -> ((i32, i64), i32, Option<i32>) {
    ((lane.ps.cur_sub_ordinal, lane.ps.cur_sub_sid), crate::player::desired_sub_idx(), asked_carried_ordinal(&lane.ps))
}

fn finish(lane: Lane) {
    crate::player::request_subtitle(-1);
    lane.finish();
}

#[test]
fn an_accepted_pick_is_drawn_from_its_own_stream() {
    let (_carries, mut lane) = carrying_lane();
    pick(&mut lane, OTHER);
    assert_eq!(drawn(&lane), (OTHER, OTHER.0, Some(DRAWN.0)), "until it lands the stream is the earlier track's");
    assert!(lane.fly());
    assert_eq!(param(&lane.ps.url, "subtitleStreamID"), Some("78"));
    assert_eq!(drawn(&lane), (OTHER, OTHER.0, Some(OTHER.0)));
    finish(lane);
}

/// The earlier track is still in the stream, under the number the renderer is asked for again.
#[test]
fn a_refused_pick_draws_the_earlier_track_again() {
    let (_carries, mut lane) = carrying_lane();
    lane.rig.refuse_decisions(1);
    pick(&mut lane, OTHER);
    assert!(!lane.fly(), "the server refused the rebuild");
    assert_eq!(drawn(&lane), (DRAWN, DRAWN.0, Some(DRAWN.0)));
    finish(lane);
}

/// OK again on a pick still in flight is the same pick, not a track the app already draws: refused,
/// it goes with the first one.
#[test]
fn ok_twice_on_a_pick_draws_what_the_server_answered() {
    for (refused, shown) in [(true, DRAWN), (false, OTHER)] {
        let (_carries, mut lane) = carrying_lane();
        if refused {
            lane.rig.refuse_decisions(1);
        }
        lane.rig.hold_answers();
        pick(&mut lane, OTHER);
        lane.launch();
        pick(&mut lane, OTHER);
        lane.rig.release_answers();
        lane.land();
        assert!(claim_route_action().is_none(), "one stream for the one pick, refused: {refused}");
        assert_eq!(drawn(&lane), (shown, shown.0, Some(shown.0)), "refused: {refused}");
        finish(lane);
    }
}

/// Back to the track the stream still carries while another one's is being built, and OK on it again: that
/// is one pick too, so the stream that lands in between never counts as drawing it.
#[test]
fn ok_twice_on_the_way_back_is_one_pick() {
    let (_carries, mut lane) = carrying_lane();
    lane.rig.hold_answers();
    pick(&mut lane, OTHER);
    lane.launch();
    pick(&mut lane, DRAWN);
    pick(&mut lane, DRAWN);
    lane.rig.release_answers();
    assert!(lane.land());
    assert_eq!(drawn(&lane), (DRAWN, DRAWN.0, Some(OTHER.0)));
    {
        let _frame = plx_base::task::FrameScope::enter();
        settle_pending_native_start(&mut lane.ps, RouteStartResult::Started);
    }
    lane.rig.refuse_decisions(1);
    assert!(!lane.fly(), "the way back is refused");
    assert_eq!(drawn(&lane), (OTHER, OTHER.0, Some(OTHER.0)), "the applied track is the stream's");
    finish(lane);
}

/// The first pick's stream lands under the second one: its text is the first one's, and says so.
#[test]
fn an_earlier_picks_stream_is_not_drawn_as_the_newer_pick() {
    const NEWER: (i32, i64) = (6, 79);
    let (_carries, mut lane) = carrying_lane();
    lane.rig.hold_answers();
    pick(&mut lane, OTHER);
    lane.launch();
    pick(&mut lane, NEWER);
    lane.rig.release_answers();
    let _ = lane.await_landing();
    assert_eq!(drawn(&lane), (NEWER, NEWER.0, Some(OTHER.0)));
    finish(lane);
}

/// Where the side reader may read the film it draws every pick, one made after the stream opened with the
/// subtitle off included, so the demuxer leaves the carried track alone.
#[test]
fn the_open_draws_the_carried_track_only_where_no_reader_may() {
    let (carries, mut lane) = carrying_lane();
    assert_eq!(wanted_carried_ordinal(&lane.ps), Some(DRAWN.0));
    pick(&mut lane, OTHER);
    assert_eq!(wanted_carried_ordinal(&lane.ps), Some(DRAWN.0), "what the stream carries, whatever is picked since");
    lane.ps.cur_transport_kbps = 7_400;
    assert_eq!(wanted_carried_ordinal(&lane.ps), Some(-1));
    drop(carries);
    assert_eq!(wanted_carried_ordinal(&lane.ps), None, "Plex goes by the reader's own track");
    finish(lane);
}

/// Jellyfin is sent no selection PUT, so a seek asks for the carried track whatever became of one.
#[test]
fn a_seek_asks_for_the_carried_track() {
    let (_carries, mut lane) = carrying_lane();
    lane.ps.server_selection = None;
    assert!(transcode_seek(&mut lane.ps, 120).is_some(), "the seek is accepted");
    assert_eq!(param(&lane.ps.url, "subtitleStreamID"), Some("77"));
    assert_eq!(drawn(&lane), (DRAWN, DRAWN.0, Some(DRAWN.0)));
    finish(lane);
}

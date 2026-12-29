//! FinNative: a Jellyfin user's transcoding policy is read by the resolve it governs.
use super::*;

/// What the server says while a play resolves words that play, not the one after it.
#[test]
fn a_play_is_worded_by_what_its_own_resolve_learned() {
    use plx_plex::plex::serverinfo::{store_facts_for_test, Subscription};
    let _g = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    let sid = plx_plex::plex::register_for_test("learned-late", "127.0.0.1", 1, "tok", "cid");
    let mut ps = PlaybackSession::IDLE;
    for off in [true, false] {
        let plan = Plan { sid, part_id: 1, video_remux_only: Some(!off), ..Default::default() };
        store_facts_for_test(sid, Subscription::Yes, "1.43.6", false, off);
        super::super::test_support::apply_plan(&mut ps, plan, "rk-1");
        assert_eq!(cur_video_remux_only(&ps), off);
    }
    reset_player_control_for_test(&ps);
    plx_plex::plex::reset_servers_for_test();
}

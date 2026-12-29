//! FinNative: a Jellyfin user's transcoding policy is read by the resolve it governs.
use super::*;

/// What the server says while a play resolves words that play, not the one after it.
#[test]
fn a_play_is_worded_by_what_its_own_resolve_learned() {
    use plx_plex::plex::serverinfo::{store_facts_for_test, Subscription};
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let (port, requests, server) = plan_pms(2, MDE_DIRECTPLAY);
    let sid = plx_plex::plex::register_for_test("learned-late", "127.0.0.1", port, "tok", "cid");
    let learn = |off| store_facts_for_test(sid, Subscription::Yes, "1.43.6", false, off);
    learn(false);
    let mut env = ResolveEnv::snapshot(&ps, plx_data::stores::metadata::MetadataStore::default().view(), sid, "rk-4k");
    env.cached_item = Some(fourk_item(sid, vec![]));
    learn(true);
    let plan = build_stream(&plx_base::task::OffFrame::for_test(), "rk-4k", "/library/parts/36013/1/file.mkv", "hevc", "ac3", &env);
    requests.recv_timeout(std::time::Duration::from_secs(15)).expect("the resolve's requests");
    server.join().unwrap();
    assert_eq!((env.video_remux_only, plan.video_remux_only), (Some(false), Some(true)));
    plx_plex::plex::reset_servers_for_test();
}

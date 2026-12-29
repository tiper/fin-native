//! **A plan on a server whose conversion carries the drawn subtitle** (Jellyfin): the track stays
//! in the remux where upstream's side reader would be refused, so nothing has to be burned.
use super::*;

/// Auto's preflight over a remote link samples the remux that will play, not a burn.
#[test]
#[cfg(feature = "devtriggers")]
fn a_remote_preflight_samples_the_remux_that_carries_the_track() {
    let _carries = plx_plex::plex::AltAnswer::carries_subtitles();
    let mut ps = PlaybackSession::IDLE;
    let _g = fresh_registry(&mut ps);
    let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 2 << 20, MKV, "truehd",
        |sid| fourk_item(sid, vec![track(1, "truehd", 8, true)]),
        |env, client| {
            client.set_link(plx_plex::plex::probe::Location::Remote);
            env.quality = Quality::Auto;
            env.sub_sid = 77;
            env.sub_drawn = Some(0);
        });
    let decisions = transcode_decisions(&r.requests);
    let preflight = decisions.first().expect("the preflight asks for its remux");
    assert_eq!(query_param(preflight, "subtitles"), Some("none"), "{preflight}");
    plx_plex::plex::reset_servers_for_test();
}

#[test]
#[cfg(feature = "devtriggers")]
fn a_start_and_a_reresolve_keep_the_remux_that_carries_the_drawn_track() {
    use plx_plex::plex::probe::Location;
    for (what, kbps, link, dovi) in [
        ("a film too heavy to read twice", 90_000, Location::Local, None),
        ("a remote link", 7_400, Location::Remote, None),
        ("declared Dolby Vision", 7_400, Location::Local, Some(p8())),
    ] {
        for cold in [true, false] {
            let what = format!("{what}, cold start: {cold}");
            let _carries = plx_plex::plex::AltAnswer::carries_subtitles();
            let mut ps = PlaybackSession::IDLE;
            let _g = fresh_registry(&mut ps);
            let r = resolve(&mut ps, MDE_DIRECTPLAY, EnhMode::Honor("ac3"), 0, MKV, "truehd",
                |sid| {
                    let mut item = fourk_item(sid, vec![track(1, "truehd", 8, true)]);
                    item.bitrate = kbps;
                    item.subs = vec![plx_data::metadata::Stream { id: 77, codec: "pgs".into(), selected: cold, ..Default::default() }];
                    if let Some(dovi) = dovi.clone() {
                        item.dovi = dovi;
                    }
                    item
                },
                |env, client| {
                    client.set_link(link);
                    env.dv_capability = plx_os::devcaps::dv::DvCapability::Supported;
                    if !cold {
                        env.sub_sid = 77;
                        env.sub_drawn = Some(0);
                    }
                });
            assert!(r.plan.contract.remux, "{what}: {}", r.plan.url);
            assert_eq!(r.plan.sub_sid, 77, "{what}");
            assert_eq!(query_param(&r.plan.url, "subtitles"), Some("embedded"), "{what}: {}", r.plan.url);
            assert_eq!(query_param(&r.plan.url, "subtitleStreamID"), Some("77"), "{what}: {}", r.plan.url);
            assert_eq!(r.plan.asked_carried_ordinal, Some(0), "{what}");
            plx_plex::plex::reset_servers_for_test();
        }
    }
}

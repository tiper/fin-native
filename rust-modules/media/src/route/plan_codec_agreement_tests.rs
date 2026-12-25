//! Agreement between the codec profile sent to PMS (`plex::direct_play_video_codecs`) and the
//! local direct-play gate (`video_direct_plays`, which stands in for `/decision` when it is
//! unreachable and decides whether "Original" is offered). The Starfish Load-refusal third leg
//! (`load_video_refused`) lives with `plx_feed_starfish` in `platform_webos::starfish_player_tests`.
use super::*;

const CODECS: [&str; 4] = ["h264", "hevc", "vp9", "av1"];

fn caps(hevc: bool, vp9: bool, av1: bool) -> plx_os::devcaps::Caps {
    plx_os::devcaps::Caps { hevc, vp9, av1, ..plx_os::devcaps::Caps::assumed() }
}

#[test]
fn the_profile_and_the_local_gate_name_the_same_codecs_for_every_capability_set() {
    let dp = plx_data::metadata::DvPresentation::NotDv;
    for bits in 0..8u8 {
        let c = caps(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
        let listed = plx_plex::plex::direct_play_video_codecs(&c);
        for codec in CODECS {
            assert_eq!(
                listed.contains(&codec),
                video_direct_plays(codec, 1280, 720, dp, &c),
                "{codec} under hevc={} vp9={} av1={}: profile list {listed:?} vs the local gate",
                c.hevc, c.vp9, c.av1,
            );
        }
    }
}

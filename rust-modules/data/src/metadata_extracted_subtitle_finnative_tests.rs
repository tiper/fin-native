//! A subtitle the server extracts from the container is drawn from its file, and the tracks beside it
//! keep the numbers the demuxer gives them.

use super::*;

fn subtitle(index: i64, codec: &str, key: &str, extracted: bool) -> plx_plex::plex::Stream {
    plx_plex::plex::Stream { stream_type: 3, index, codec: codec.into(), key: key.into(), extracted, ..Default::default() }
}

#[test]
fn an_extracted_track_keeps_its_place_among_the_containers_tracks() {
    let subs = convert_streams(&[
        subtitle(0, "srt", "/Subtitles/0", false),
        subtitle(3, "srt", "/Subtitles/3", true),
        subtitle(4, "pgs", "", false),
        subtitle(5, "srt", "/Subtitles/5", true),
        subtitle(6, "ass", "", false),
    ])
    .subs;
    let ordinals: Vec<i32> = (0..subs.len()).map(|i| sub_render_ordinal(&subs, i)).collect();
    assert_eq!(ordinals, [-1, -1, 1, -1, 3], "a file beside the film has no number, an extracted track leaves its own free");
    assert!(subs[1].sidecar_renderable(), "drawn from the extracted file");
}

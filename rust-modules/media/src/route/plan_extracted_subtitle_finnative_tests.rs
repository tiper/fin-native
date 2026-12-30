//! A subtitle the server also serves as a file stays in the film, for a player that picks tracks itself.
use super::*;

#[test]
fn an_extracted_track_still_has_to_be_turned_off() {
    let extracted = plx_data::metadata::Stream { external: true, extracted: true, ..Default::default() };
    let playing = plx_data::metadata::PlayingItem::with_subs(vec![extracted]);
    assert_eq!(original_subtitle_choice(0, Some(&playing)), plx_playback_contract::TrackChoice::Off);
}

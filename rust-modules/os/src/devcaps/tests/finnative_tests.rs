//! FinNative's "Convert audio: on the TV" tests, inside the parent's `tests` so they share its
//! real capability table (`native_set`).

use super::*;

fn facet(codec: &str, channels: u32) -> Facet {
    Facet::Audio { codec: codec.into(), channels }
}

/// The Load's AC3 declaration: only a convertible codec, only while the viewer chose it, and
/// not for a track the app's PCM path or the TV's own decoder carries.
#[test]
fn a_track_is_converted_only_when_nothing_else_carries_it() {
    let base = native_set();
    let stereo_flac = Some((2, 48_000));
    // TrueHD: the TV has no decoder, the app has no PCM shape for it.
    assert!(track_converted(&base, true, "truehd", 8, None, false));
    assert!(!track_converted(&base, false, "truehd", 8, None, false), "the setting is off");
    assert!(!track_converted(&base, true, "ac3", 6, None, false), "not a codec the app converts");
    // FLAC the PCM path carries stays PCM; one it cannot (6 channels) converts.
    assert!(!track_converted(&base, true, "flac", 2, stereo_flac, false));
    assert!(track_converted(&base, true, "flac", 6, Some((6, 48_000)), false));
    assert!(!track_converted(&base, true, "flac", 2, Some((2, 96_000)), false), "the app resamples hi-res stereo (#1095)");
    // Opus: stereo is the TV's own, 5.1 is converted, and a refused stereo one converts too.
    assert!(!track_converted(&base, true, "opus", 2, None, false));
    assert!(track_converted(&base, true, "opus", 6, None, false));
    let refused = base.without(&facet("opus", 2));
    assert!(track_converted(&base, true, "opus", 2, None, converted_with(&refused, true, "opus", 2, 48_000, false)));
}

/// The open recovery's on-the-TV rung (`route::dispatch_refusal_on_tv`) asks `converted_with`
/// over the attempt's narrowed value: a native codec the set refused becomes one the app converts,
/// so the route reloads instead of asking the server. Only for a codec the app converts, and only
/// while the viewer picked "on the TV".
#[test]
fn a_refused_native_codec_the_app_converts_is_converted_on_the_narrowed_value() {
    let base = native_set();
    assert!(!converted_with(&base, true, "opus", 2, 48_000, false), "the set plays stereo Opus itself");

    let refused = base.without(&facet("opus", 2));
    assert!(converted_with(&refused, true, "opus", 2, 48_000, false));
    assert!(converted_with(&refused, true, "OPUS", 2, 48_000, false), "any spelling");
    assert!(!converted_with(&refused, false, "opus", 2, 48_000, false), "the server converts when the setting is off");

    // DTS is one: the set refused it (type=18 num=601), so the app converts it.
    let no_dts = base.without(&facet("dts", 6));
    assert!(converted_with(&no_dts, true, "dts", 6, 48_000, false));
    // While the receiver takes 48 kHz DTS as it is, the app leaves it alone; 44.1 kHz it converts.
    let receiver = no_dts.clone().with_receiver_admission(ReceiverAdmission { dts_core: true, hbr: false, hbr_dts: false });
    assert!(!converted_with(&receiver, true, "dts", 6, 48_000, false), "the receiver decodes it");
    assert!(converted_with(&receiver, true, "dts", 6, 44_100, false), "the receiver takes 48 kHz only");
    // A codec the app does not convert stays with the server after its refusal.
    let no_aac = base.without(&facet("aac", 2));
    assert!(!converted_with(&no_aac, true, "aac", 2, 48_000, false));
}

#[test]
fn the_codecs_converted_on_the_tv_are_the_ones_it_cannot_decode() {
    for codec in ["truehd", "TrueHD", "flac", "alac", "opus", "vorbis", "pcm", "pcm_s24le", "pcm_bluray"] {
        assert!(tv_convertible(codec), "{codec}");
    }
    for codec in ["aac", "ac3", "eac3", "mp3", "", "pcmx"] {
        assert!(!tv_convertible(codec), "{codec}");
    }
    // Opus and DTS are both: the TV decodes them (Opus in stereo, DTS up to its table's channel
    // count) and the app converts the tracks the set does not take (`converted_with` asks the
    // set about the track first).
    for codec in ["dts", "DTS", "dca"] {
        assert!(tv_convertible(codec), "{codec}");
    }
    for codec in DP_AUDIO_CODECS.split(',').filter(|&c| c != "opus" && c != "dts") {
        assert!(!tv_convertible(codec), "{codec} is the TV's own");
    }
}

/// A DTS track the set does not take (its table has no DTS row, or a recovery narrowed the
/// attempt after the pipeline refused the Load) is the app's to convert to AC3 under "Convert
/// audio: on the TV", at 5.1; one the set takes stays the set's, and with the setting off nothing
/// changes.
#[test]
fn a_dts_track_the_set_does_not_take_is_converted_on_the_tv() {
    let without_row = Caps { audio: "aac,ac3,eac3".into(), ..Caps::assumed() };
    assert!(converted_with(&without_row, true, "dts", 6, 48_000, false));
    assert!(converted_with(&without_row, true, "dca", 6, 48_000, false), "PMS spells DTS `dca`");
    assert!(!converted_with(&without_row, false, "dts", 6, 48_000, false), "the server converts when the setting is off");
    let with_row = Caps {
        audio: "aac,ac3,eac3,dts".into(),
        audio_channels: [("dts".into(), 6)].into(),
        ..Caps::assumed()
    };
    assert!(!converted_with(&with_row, true, "dts", 6, 48_000, false), "a set that takes DTS 5.1 keeps it");
    assert!(track_converted(&without_row, true, "dts", 6, None, false));
    assert!(!track_converted(&with_row, true, "dts", 6, None, false));
    assert!(track_converted(&with_row, true, "dts", 6, None, true), "after a refusal narrowed it out of the attempt");
}

//! FinNative's "Convert audio: on the TV" (Settings > Playback): which tracks the app decodes and
//! re-encodes to AC3 itself, beside upstream's capability table in the parent module.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::{audio_codec_id, audio_track_fits, is_pcm_codec, Caps};

/// **"Convert audio: on the TV"** (Settings > Playback): the audio codecs the app decodes itself
/// and re-encodes to AC3 (`plx_play_feed`'s `ff_audio.rs`) when the viewer picked that, spelled as PMS's
/// profile and `Stream.codec` spell them. Opus and DTS are in [`DP_AUDIO_CODECS`](super::DP_AUDIO_CODECS) too: the set takes
/// them itself and the app converts only a track the set does not take ([`converted_with`]). The
/// others are exactly what the pipeline cannot take, so by default the server converts the file.
pub const TV_CONVERTED_AUDIO_CODECS: &str = "truehd,flac,alac,opus,vorbis,pcm,dts";

/// The FFmpeg the app ships can convert: `publish_audio_converter` found the `ac3` encoder and the decoders.
/// False until it has looked, which is every host test.
static TV_AUDIO_CONVERTER: AtomicBool = AtomicBool::new(false);
/// The seated profile picked "on the TV" (written by the media layer's live cell for
/// `AudioConversion`, which is where the choice lives; this copy is for the readers below it).
static TV_AUDIO_CONVERSION: AtomicBool = AtomicBool::new(false);

/// `publish_audio_converter`'s answer: can the bundled FFmpeg convert?
pub fn set_tv_audio_converter(available: bool) {
    TV_AUDIO_CONVERTER.store(available, Relaxed);
}

/// The seated profile's choice, published with its live cell.
pub fn set_tv_audio_conversion(on: bool) {
    TV_AUDIO_CONVERSION.store(on, Relaxed);
}

/// The viewer asked for conversion on the TV AND the app can do it. Either alone changes nothing:
/// a profile offering TrueHD to a build that cannot decode it would refuse the file instead of
/// letting the server convert it.
pub fn tv_audio_conversion() -> bool {
    TV_AUDIO_CONVERSION.load(Relaxed) && TV_AUDIO_CONVERTER.load(Relaxed)
}

/// One of [`TV_CONVERTED_AUDIO_CODECS`], in any case. PCM is matched in FFmpeg's `pcm_<format>`
/// spellings too (`pcm_s24le`, `pcm_bluray`), which is how a Jellyfin server names it.
pub fn tv_convertible(codec: &str) -> bool {
    let codec = audio_codec_id(codec);
    TV_CONVERTED_AUDIO_CODECS.split(',').any(|c| c == codec) || codec.starts_with("pcm_")
}

/// This track direct-plays because the app converts it, over an explicit capability value and
/// conversion choice: `conversion`, [`tv_convertible`], and the set does not take THIS track
/// itself (`caps` lists the codec at its channel count, and within the PCM path's limits where the
/// app decodes it). A set that plays stereo Opus natively converts a 5.1 one and not a stereo one.
/// A track the receiver takes as it is ([`Caps::receiver_takes`], admitted for this attempt only)
/// is the receiver's to decode, never converted.
pub fn converted_with(
    caps: &Caps, conversion: bool, codec: &str, channels: i64, sample_rate: i64, dts_extension: bool,
) -> bool {
    conversion
        && tv_convertible(codec)
        && !(caps.audio_supports(codec, channels) && audio_track_fits(codec, channels, sample_rate))
        && !caps.receiver_takes(codec, channels, sample_rate, dts_extension)
}

/// Does the Load declare AC3 for this track because the demuxer converts it ("Convert audio: on the
/// TV", `plx_play_feed`'s `ff_audio.rs`)? One answer for the engine, from: `conversion` (the viewer's
/// choice, [`tv_audio_conversion`]), the codec being one the app converts ([`tv_convertible`]), and
/// the track being carried by neither other path: not the app's PCM path (`pcm` is the shape that
/// path would declare, `(channels, sample_rate)`, and [`audio_track_fits`] holds it to the Load's
/// limits) and not the TV's own decoder (`caps` lists the codec at `channels`; PCM codecs are the
/// app's, never the TV's). `attempt_converts` is the same question over the attempt's narrowed
/// capabilities: a recovery that took a refused native codec out of it has the app convert that
/// codec, which `caps` (the boot value) still lists as the set's. The caller states whether the
/// session runs at 1x: at a speed the speed decoder feeds every codec as PCM and nothing converts.
pub fn track_converted(
    caps: &Caps,
    conversion: bool,
    codec: &str,
    channels: i64,
    pcm: Option<(i64, i64)>,
    attempt_converts: bool,
) -> bool {
    let pcm_carries = pcm.is_some_and(|(channels, rate)| audio_track_fits(codec, channels, rate));
    let decoded_natively = !is_pcm_codec(codec) && caps.audio_supports(codec, channels);
    conversion && tv_convertible(codec) && !pcm_carries && (!decoded_natively || attempt_converts)
}

//! Probe-facing codec MIME mapping over the shared `espp` `libesplusplayer.so` ABI module.

pub use crate::espp::{
    error_name, hdr10_colour, submit_name, AudioStreamInfo, EsPacket, VideoStreamInfo,
    BUFFER_UNDERRUN, STREAM_AUDIO, STREAM_VIDEO, SUBMIT_FULL, SUBMIT_INVALID_PACKET,
    SUBMIT_NOT_PREPARED, SUBMIT_SUCCESS,
};
#[cfg(test)]
pub use crate::espp::{compiled_sizes, layout_matches};
use std::ffi::c_int;

/// `esplusplayer_video_mime_type` and `esplusplayer_audio_mime_type`, for the codecs the probe carries. The binding's
/// enums stop at the PCM formats; there is no DTS or TrueHD member in either (the library's GStreamer layer knows
/// `audio/x-dts` and `audio/x-true-hd` caps, which the public enum does not reach).
pub fn mime(codec: super::clip::Codec) -> c_int {
    use super::clip::Codec;
    match codec {
        Codec::H264 => crate::espp::VIDEO_MIME_H264,
        Codec::Hevc => crate::espp::VIDEO_MIME_HEVC,
        Codec::Vp9 => crate::espp::VIDEO_MIME_VP9,
        Codec::Av1 => crate::espp::VIDEO_MIME_AV1,
        Codec::Aac => crate::espp::AUDIO_MIME_AAC,
        Codec::Ac3 => crate::espp::AUDIO_MIME_AC3,
        Codec::Eac3 => crate::espp::AUDIO_MIME_EAC3,
        Codec::PcmS16le => crate::espp::AUDIO_MIME_PCM_S16LE,
    }
}

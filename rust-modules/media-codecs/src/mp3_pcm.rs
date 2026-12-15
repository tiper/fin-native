//! Pure MPEG audio frame scanner and bundled-FFmpeg MP3-to-48kHz stereo S16LE decoder.
//!
//! `ci/build-ffmpeg.sh` enables the `mp3` decoder in `libavcodec-plx` while keeping `libavformat`
//! limited to `mov`/`matroska`/`mpegts`/raw video containers. Plex theme songs are short MP3s
//! fetched into memory as complete files (`THEME_MAX_BYTES`), so [`scan_mp3_frames`] strips ID3
//! metadata and splits the elementary stream cleanly on MPEG frame boundaries before
//! [`decode_mp3_to_stereo_48k`] decodes each packet via `avcodec` + [`PcmConverter::lossy`].

use std::ffi::CStr;
use std::os::raw::c_int;
use std::ptr::{null, null_mut};

use crate::ffi::{
    abi_ok, av_frame_alloc, av_frame_free, av_frame_unref, av_packet_alloc, av_packet_free,
    avcodec_alloc_context3, avcodec_find_decoder_by_name, avcodec_free_context, avcodec_open2,
    avcodec_receive_frame, avcodec_send_packet, frame_channel_mask, AVCodec, AVCodecContext,
    AVPacket, AVERROR_EAGAIN, AVERROR_EOF, OFF_AFRAME_EXTENDED_DATA, OFF_AFRAME_NB_CHANNELS,
    OFF_AFRAME_NB_SAMPLES, OFF_AFRAME_SAMPLE_RATE, OFF_FRAME_FORMAT,
};
use crate::pcm::PcmConverter;
use crate::speed_audio::SampleFormat;

/// FFmpeg's required trailing zero padding on packet buffers (`AV_INPUT_BUFFER_PADDING_SIZE`).
const PACKET_PADDING: usize = 64;

/// Maximum decoded 48 kHz stereo S16LE PCM buffer for a single theme (~5.5 minutes at 192 KB/s).
pub const THEME_PCM_MAX_BYTES: usize = 64 * 1024 * 1024;

const MP3_DECODER_NAME: &CStr = c"mp3";

#[derive(Clone, Copy, PartialEq, Eq)]
enum MpegVersion {
    Mpeg1,
    Mpeg2,
    Mpeg25,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MpegLayer {
    Layer1,
    Layer2,
    Layer3,
}

#[derive(Clone, Copy)]
struct FrameHeader {
    len: usize,
    ver: MpegVersion,
    layer: MpegLayer,
    crc_present: bool,
    mono: bool,
}

fn parse_frame_header(bytes: &[u8]) -> Option<FrameHeader> {
    if bytes.len() < 4 {
        return None;
    }
    if bytes[0] != 0xFF || (bytes[1] & 0xE0) != 0xE0 {
        return None;
    }
    let ver = match (bytes[1] >> 3) & 0x03 {
        0 => MpegVersion::Mpeg25,
        2 => MpegVersion::Mpeg2,
        3 => MpegVersion::Mpeg1,
        _ => return None,
    };
    let layer = match (bytes[1] >> 1) & 0x03 {
        1 => MpegLayer::Layer3,
        2 => MpegLayer::Layer2,
        3 => MpegLayer::Layer1,
        _ => return None,
    };
    let crc_present = (bytes[1] & 0x01) == 0;
    let br_idx = ((bytes[2] >> 4) & 0x0F) as usize;
    let sr_idx = ((bytes[2] >> 2) & 0x03) as usize;
    let pad = ((bytes[2] >> 1) & 0x01) as usize;
    let mono = ((bytes[3] >> 6) & 0x03) == 0x03;

    if br_idx == 0 || br_idx >= 15 || sr_idx >= 3 {
        return None;
    }

    let sr: usize = match ver {
        MpegVersion::Mpeg1 => [44_100, 48_000, 32_000][sr_idx],
        MpegVersion::Mpeg2 => [22_050, 24_000, 16_000][sr_idx],
        MpegVersion::Mpeg25 => [11_025, 12_000, 8_000][sr_idx],
    };

    const V1_L1: [usize; 15] = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448];
    const V1_L2: [usize; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
    const V1_L3: [usize; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const V2_L1: [usize; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256];
    const V2_L23: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

    let kbps = match (ver, layer) {
        (MpegVersion::Mpeg1, MpegLayer::Layer1) => V1_L1[br_idx],
        (MpegVersion::Mpeg1, MpegLayer::Layer2) => V1_L2[br_idx],
        (MpegVersion::Mpeg1, MpegLayer::Layer3) => V1_L3[br_idx],
        (MpegVersion::Mpeg2 | MpegVersion::Mpeg25, MpegLayer::Layer1) => V2_L1[br_idx],
        (MpegVersion::Mpeg2 | MpegVersion::Mpeg25, MpegLayer::Layer2 | MpegLayer::Layer3) => {
            V2_L23[br_idx]
        }
    };
    let bitrate = kbps * 1000;

    let len = match (ver, layer) {
        (_, MpegLayer::Layer1) => ((12 * bitrate) / sr + pad) * 4,
        (_, MpegLayer::Layer2) | (MpegVersion::Mpeg1, MpegLayer::Layer3) => {
            (144 * bitrate) / sr + pad
        }
        (MpegVersion::Mpeg2 | MpegVersion::Mpeg25, MpegLayer::Layer3) => (72 * bitrate) / sr + pad,
    };
    if len < 4 {
        return None;
    }
    Some(FrameHeader { len, ver, layer, crc_present, mono })
}

fn id3v2_tag_len(data: &[u8]) -> Option<usize> {
    if data.len() < 10 || !data.starts_with(b"ID3") {
        return None;
    }
    if data[3] == 0xFF || data[4] == 0xFF {
        return None;
    }
    if data[6] >= 0x80 || data[7] >= 0x80 || data[8] >= 0x80 || data[9] >= 0x80 {
        return None;
    }
    let body = ((data[6] as usize) << 21)
        | ((data[7] as usize) << 14)
        | ((data[8] as usize) << 7)
        | (data[9] as usize);
    let footer = if (data[5] & 0x10) != 0 { 10 } else { 0 };
    Some(10usize.saturating_add(body).saturating_add(footer))
}

fn is_vbr_info_frame(frame: &[u8], hdr: FrameHeader) -> bool {
    if frame.get(36..40) == Some(b"VBRI") {
        return true;
    }
    if hdr.layer != MpegLayer::Layer3 {
        return false;
    }
    let side_info = match (hdr.ver, hdr.mono) {
        (MpegVersion::Mpeg1, true) => 17,
        (MpegVersion::Mpeg1, false) => 32,
        (MpegVersion::Mpeg2 | MpegVersion::Mpeg25, true) => 9,
        (MpegVersion::Mpeg2 | MpegVersion::Mpeg25, false) => 17,
    };
    let crc = if hdr.crc_present { 2 } else { 0 };
    for off in [4 + side_info, 4 + crc + side_info] {
        if matches!(frame.get(off..off + 4), Some(b"Xing" | b"Info")) {
            return true;
        }
    }
    false
}

/// Split an MP3 byte buffer into `(offset, length)` slices for decodable MPEG audio frames.
///
/// Strips any leading ID3v2 tag(s) (with or without footer), trailing 128-byte ID3v1 tag, and an
/// initial `Xing`/`Info`/`VBRI` header frame so only real audio frames remain.
pub fn scan_mp3_frames(data: &[u8]) -> Vec<(usize, usize)> {
    let mut start = 0usize;
    while let Some(tag_len) = id3v2_tag_len(&data[start..]) {
        start = start.saturating_add(tag_len).min(data.len());
    }
    let mut end = data.len();
    if end >= start + 128 && &data[end - 128..end - 125] == b"TAG" {
        end -= 128;
    }

    let mut frames = Vec::new();
    let mut pos = start;
    let mut checked_first = false;
    while pos + 4 <= end {
        let Some(hdr) = parse_frame_header(&data[pos..end]) else {
            pos += 1;
            continue;
        };
        if pos + hdr.len > end {
            break;
        }
        if !checked_first {
            checked_first = true;
            if is_vbr_info_frame(&data[pos..pos + hdr.len], hdr) {
                pos += hdr.len;
                continue;
            }
        }
        frames.push((pos, hdr.len));
        pos += hdr.len;
    }
    frames
}

struct Mp3DecoderGuard {
    ctx: *mut AVCodecContext,
    frame: *mut std::os::raw::c_void,
    pkt: *mut AVPacket,
}

impl Mp3DecoderGuard {
    unsafe fn open() -> Result<Self, &'static str> {
        let codec: *const AVCodec = avcodec_find_decoder_by_name(MP3_DECODER_NAME.as_ptr());
        if codec.is_null() {
            return Err("mp3 decoder missing from libavcodec-plx");
        }
        let ctx = avcodec_alloc_context3(codec);
        let frame = av_frame_alloc();
        let pkt = av_packet_alloc();
        let mut guard = Mp3DecoderGuard { ctx, frame, pkt };
        if ctx.is_null() || frame.is_null() || pkt.is_null() {
            return Err("mp3 decoder allocation failed");
        }
        if avcodec_open2(ctx, codec, null_mut()) < 0 {
            return Err("avcodec_open2(mp3) failed");
        }
        guard.reset_pkt();
        Ok(guard)
    }

    unsafe fn reset_pkt(&mut self) {
        if !self.pkt.is_null() {
            (*self.pkt).buf = null_mut();
            (*self.pkt).data = null_mut();
            (*self.pkt).size = 0;
        }
    }

    unsafe fn drain_into(&mut self, conv: &mut PcmConverter, out: &mut Vec<u8>) -> Result<(), &'static str> {
        let f = self.frame as *const u8;
        loop {
            let rc = avcodec_receive_frame(self.ctx, self.frame);
            if rc == AVERROR_EAGAIN || rc == AVERROR_EOF {
                return Ok(());
            }
            if rc < 0 {
                return Err("avcodec_receive_frame failed");
            }
            let rd = |off: usize| std::ptr::read_unaligned(f.add(off) as *const c_int);
            let nb = rd(OFF_AFRAME_NB_SAMPLES).max(0) as usize;
            let rate = rd(OFF_AFRAME_SAMPLE_RATE).max(0) as u32;
            let channels = rd(OFF_AFRAME_NB_CHANNELS).max(0) as usize;
            let fmt = rd(OFF_FRAME_FORMAT);
            let ext = std::ptr::read_unaligned(f.add(OFF_AFRAME_EXTENDED_DATA) as *const *const *const u8);
            if let Some((sf, planar)) = SampleFormat::from_av(fmt) {
                if nb > 0 && channels > 0 && !ext.is_null() {
                    let width = sf.bytes();
                    let planes: Vec<&[u8]> = if planar {
                        (0..channels).map(|c| std::slice::from_raw_parts(*ext.add(c), nb * width)).collect()
                    } else {
                        vec![std::slice::from_raw_parts(*ext, nb * width * channels)]
                    };
                    let mask = frame_channel_mask(f);
                    conv.convert(None, rate, sf, planar, channels, mask, nb, &planes, out);
                }
            }
            av_frame_unref(self.frame);
            if out.len() >= THEME_PCM_MAX_BYTES {
                return Ok(());
            }
        }
    }
}

impl Drop for Mp3DecoderGuard {
    fn drop(&mut self) {
        unsafe {
            self.reset_pkt();
            if !self.pkt.is_null() {
                av_packet_free(&mut self.pkt);
            }
            if !self.frame.is_null() {
                av_frame_free(&mut self.frame);
            }
            if !self.ctx.is_null() {
                avcodec_free_context(&mut self.ctx);
            }
        }
    }
}

/// Decode complete in-memory MP3 bytes to interleaved stereo 48 kHz 16-bit little-endian PCM.
pub fn decode_mp3_to_stereo_48k(mp3: &[u8]) -> Result<Vec<u8>, &'static str> {
    if mp3.is_empty() {
        return Err("empty mp3 payload");
    }
    if !abi_ok() {
        return Err("ffmpeg abi unavailable");
    }
    let frames = scan_mp3_frames(mp3);
    if frames.is_empty() {
        return Err("no mpeg audio frames");
    }

    let mut dec = unsafe { Mp3DecoderGuard::open()? };
    let mut conv = PcmConverter::lossy();
    let mut pcm = Vec::with_capacity((mp3.len().saturating_mul(8)).min(THEME_PCM_MAX_BYTES));
    let mut scratch = Vec::new();

    for (off, len) in frames {
        if pcm.len() >= THEME_PCM_MAX_BYTES {
            break;
        }
        scratch.clear();
        scratch.extend_from_slice(&mp3[off..off + len]);
        scratch.resize(len + PACKET_PADDING, 0);

        unsafe {
            dec.reset_pkt();
            (*dec.pkt).data = scratch.as_mut_ptr();
            (*dec.pkt).size = len as c_int;
            let rc = avcodec_send_packet(dec.ctx, dec.pkt);
            dec.reset_pkt();
            if rc < 0 {
                // Skip an isolated damaged frame instead of aborting the whole theme.
                continue;
            }
            let _ = dec.drain_into(&mut conv, &mut pcm);
        }
    }

    if pcm.len() < THEME_PCM_MAX_BYTES {
        unsafe {
            dec.reset_pkt();
            let _ = avcodec_send_packet(dec.ctx, null());
            let _ = dec.drain_into(&mut conv, &mut pcm);
        }
    }

    if pcm.len() > THEME_PCM_MAX_BYTES {
        pcm.truncate(THEME_PCM_MAX_BYTES & !3);
    }
    if pcm.len() < 4 {
        return Err("mp3 produced no pcm frames");
    }
    Ok(pcm)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synchsafe(v: usize) -> [u8; 4] {
        [
            ((v >> 21) & 0x7F) as u8,
            ((v >> 14) & 0x7F) as u8,
            ((v >> 7) & 0x7F) as u8,
            (v & 0x7F) as u8,
        ]
    }

    /// Minimal MPEG-1 Layer III 128 kbps 44.1 kHz stereo no-CRC frame (417 bytes unpadded).
    fn mpeg1_128_44k1_frame(fill: u8) -> Vec<u8> {
        let mut f = vec![fill; 417];
        f[0] = 0xFF;
        f[1] = 0xFB; // MPEG-1, Layer III, no CRC
        f[2] = 0x90; // 128 kbps (idx 9), 44.1 kHz (idx 0), no pad
        f[3] = 0x00; // Stereo
        f
    }

    #[test]
    fn scan_strips_id3v2_with_and_without_footer_plus_id3v1_and_info_frame() {
        let mut xing = mpeg1_128_44k1_frame(0);
        xing[36..40].copy_from_slice(b"Xing");
        let audio1 = mpeg1_128_44k1_frame(0x11);
        let audio2 = mpeg1_128_44k1_frame(0x22);

        // ID3v2.3 without footer (body = 5 bytes -> 15 byte header total)
        let mut payload = Vec::new();
        payload.extend_from_slice(b"ID3\x03\x00\x00");
        payload.extend_from_slice(&synchsafe(5));
        payload.extend_from_slice(&[0u8; 5]);
        // ID3v2.4 with footer flag (0x10) (body = 3 bytes -> 10 + 3 + 10 = 23 bytes)
        payload.extend_from_slice(b"ID3\x04\x00\x10");
        payload.extend_from_slice(&synchsafe(3));
        payload.extend_from_slice(&[0u8; 13]);

        payload.extend_from_slice(&xing);
        let a1_off = payload.len();
        payload.extend_from_slice(&audio1);
        // 3 garbage non-sync bytes between frames must resync cleanly.
        payload.extend_from_slice(&[0x00, 0xFF, 0x01]);
        let a2_off = payload.len();
        payload.extend_from_slice(&audio2);

        let mut id3v1 = vec![0u8; 128];
        id3v1[..3].copy_from_slice(b"TAG");
        id3v1[4..8].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]); // tempting sync inside ID3v1
        payload.extend_from_slice(&id3v1);

        assert_eq!(scan_mp3_frames(&payload), vec![(a1_off, 417), (a2_off, 417)]);
    }

    #[test]
    fn scan_recognizes_vbri_and_mpeg2_frame_sizes() {
        let mut vbri = mpeg1_128_44k1_frame(0);
        vbri[36..40].copy_from_slice(b"VBRI");
        // MPEG-2 Layer III, 64 kbps (idx 8), 24 kHz (idx 1), pad=1 -> (72 * 64_000 / 24_000) + 1 = 193 bytes
        let mut m2 = vec![0x33u8; 193];
        m2[0] = 0xFF;
        m2[1] = 0xF3; // MPEG-2, Layer III, no CRC
        m2[2] = 0x86; // br=8, sr=1, pad=1
        m2[3] = 0xC0; // Mono
        let mut data = Vec::new();
        data.extend_from_slice(&vbri);
        let off = data.len();
        data.extend_from_slice(&m2);
        assert_eq!(scan_mp3_frames(&data), vec![(off, 193)]);
    }

    #[test]
    fn decode_rejects_empty_and_garbage_without_touching_ffmpeg() {
        assert_eq!(decode_mp3_to_stereo_48k(&[]), Err("empty mp3 payload"));
        let _prev = crate::ffi::swap_abi_for_test(true);
        let res = decode_mp3_to_stereo_48k(b"not an mp3 stream at all");
        crate::ffi::swap_abi_for_test(_prev);
        assert_eq!(res, Err("no mpeg audio frames"));
    }

    #[test]
    fn decode_produces_pcm_when_host_ffmpeg_is_staged() {
        let explicit = std::env::var_os("PLX_FFMPEG_DIR").map(std::path::PathBuf::from);
        let dir = explicit.clone().unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pkg")
        });
        let present = if cfg!(target_os = "macos") {
            dir.join("libavcodec-plx.63.dylib").exists()
        } else {
            // Only trust `.so.63` from an explicit `PLX_FFMPEG_DIR`: `pkg/libavcodec-plx.so.63`
            // is the 32-bit ARM cross-build, not a host library.
            explicit.is_some() && dir.join("libavcodec-plx.so.63").exists()
        };
        if !present {
            return;
        }
        let _lock = plx_base::testlock::serial();
        let _ff = crate::host_test_support::bind_host_ffmpeg();
        // Two frames of valid MPEG-1 Layer III 128kbps 44.1kHz with zeroed main_data decode to silence PCM.
        let mut data = Vec::new();
        for _ in 0..4 {
            data.extend_from_slice(&mpeg1_128_44k1_frame(0));
        }
        let pcm = decode_mp3_to_stereo_48k(&data).expect("host libavcodec decodes valid mp3 frames");
        assert!(pcm.len() >= 4 && pcm.len() % 4 == 0);
    }
}

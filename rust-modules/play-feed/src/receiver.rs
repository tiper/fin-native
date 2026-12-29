// Wire formats:
// - DTS core IEC 61937 burst packer ported from Mokto/tvlauncher@876fd1ba4131
//   src/ff/lossless.rs (GPL-3.0).
// - Silent E-AC-3 32 ms carrier frame (`receiver/silent-eac3.bin`) from
//   sostk/native-jelly@6460301 (GPL-3.0).
// - DTS-HD Type IV (`spdif_header_dts4`, `spdif_dts4_subtype`, `dtshd_fallback_time`) and
//   TrueHD MAT (`spdif_header_truehd`) ported from FFmpeg 9.1
//   (`vendor/downloads/ffmpeg-9.1.tar.xz`, `libavformat/spdifenc.c`, LGPL-2.1-or-later).

//! Pure IEC 61937 burst and HBR carrier packers for receiver passthrough.
//!
//! Policy and mode selection live in `plx_media::route::receiver`; this module only
//! wraps demuxed DTS / DTS-HD / TrueHD packets into IEC 61937 bursts and 98 304-byte
//! HBR carrier chunks.

/// Size of one HBR carrier chunk substituted into `KADP_AUDIO_FeedRenderer` (three 32 768 B
/// 48 kHz/512-sample DTS-HD bursts, or 32 ms of 192 kHz 8-channel 16-bit IEC 61937 HBR).
pub(crate) const CARRIER_BYTES: usize = 98_304;

/// Duration of one 98 304-byte carrier chunk / silent E-AC-3 frame in nanoseconds (32 ms).
pub(crate) const FRAME_NS: i64 = 32_000_000;

/// 32 ms silent E-AC-3 frame fed into Starfish's ES pipeline as the timing carrier for HBR.
pub(crate) const SILENT_EAC3: &[u8] = include_bytes!("receiver/silent-eac3.bin");

/// DTS-HD extension substream (EXSS) syncword (`DCA_SYNCWORD_SUBSTREAM`).
pub(crate) const EXSS_SYNC: [u8; 4] = [0x64, 0x58, 0x20, 0x25];

const DTS_CORE_SYNC: [u8; 4] = [0x7f, 0xfe, 0x80, 0x01];
const DTSHD_RATE: usize = 768_000;
const DTSHD_FALLBACK_SECS: usize = 60;
const DTSHD_START_CODE: [u8; 10] = [0x01, 0, 0, 0, 0, 0, 0, 0, 0xfe, 0xfe];

/// FFmpeg 9.1 `ff_dca_sample_rates` (`libavcodec/dca_sample_rate_tab.h`).
const DCA_SAMPLE_RATES: [usize; 16] = [
    0, 8_000, 16_000, 32_000, 0, 0, 11_025, 22_050, 44_100, 0, 0, 12_000, 24_000, 48_000, 96_000,
    192_000,
];

/// Whether `raw` contains a DTS-HD extension substream syncword (`0x64 0x58 0x20 0x25`) after the
/// `core_len`-byte DTS core frame.
pub(crate) fn dts_has_exss(raw: &[u8], core_len: usize) -> bool {
    raw.get(core_len..)
        .is_some_and(|tail| tail.windows(EXSS_SYNC.len()).any(|w| w == EXSS_SYNC))
}

/// Wrap one big-endian 16-bit 48 kHz DTS core frame (`7F FE 80 01`, SFREQ=13) into an
/// IEC 61937 type-I (0x0b), type-II (0x0c), or type-III (0x0d) burst laid out as S16LE
/// stereo PCM frames. Returns `None` for any frame that is not a supported 48 kHz core
/// or cannot fit in its repetition period.
pub(crate) fn dts_iec61937(core: &[u8]) -> Option<Vec<u8>> {
    if core.len() < 9 || core[..4] != DTS_CORE_SYNC || (core[8] >> 2) & 0x0f != 13 {
        return None;
    }
    let blocks = ((usize::from(core[4]) << 8 | usize::from(core[5])) >> 2 & 0x7f) + 1;
    let kind: u16 = match blocks {
        16 => 0x0b,
        32 => 0x0c,
        64 => 0x0d,
        _ => return None,
    };
    let period = blocks << 7;
    let len = core.len();
    if len + (len & 1) > period - 8 {
        return None;
    }
    let mut out = vec![0u8; period];
    out[..2].copy_from_slice(&0xf872u16.to_le_bytes());
    out[2..4].copy_from_slice(&0x4e1fu16.to_le_bytes());
    out[4..6].copy_from_slice(&kind.to_le_bytes());
    out[6..8].copy_from_slice(&(((len + 1) & !1) as u16 * 8).to_le_bytes());
    for (i, pair) in core.chunks(2).enumerate() {
        out[8 + 2 * i] = pair.get(1).copied().unwrap_or(0);
        out[9 + 2 * i] = pair[0];
    }
    Some(out)
}

/// Accumulates big-endian IEC 61937 HBR bursts into fixed 98 304-byte (`CARRIER_BYTES`) chunks.
#[derive(Default)]
struct CarrierChunks {
    chunk: Vec<u8>,
    ready: Vec<Vec<u8>>,
    done: usize,
}

impl CarrierChunks {
    fn bytes(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let n = (CARRIER_BYTES - self.chunk.len()).min(bytes.len());
            self.chunk.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if self.chunk.len() == CARRIER_BYTES {
                self.ready.push(std::mem::take(&mut self.chunk));
                self.done += 1;
            }
        }
    }

    /// Zero-pad any buffered partial 98 304-byte carrier chunk at EOF so trailing HBR audio is
    /// never dropped.
    fn finish(&mut self) -> Option<Vec<u8>> {
        if self.chunk.is_empty() {
            return None;
        }
        self.chunk.resize(CARRIER_BYTES, 0);
        self.done += 1;
        Some(std::mem::take(&mut self.chunk))
    }
}

/// FFmpeg 9.1 `spdif_dts4_subtype` (`libavformat/spdifenc.c`).
const fn spdif_dts4_subtype(period: usize) -> Option<u8> {
    match period {
        512 => Some(0x0),
        1024 => Some(0x1),
        2048 => Some(0x2),
        4096 => Some(0x3),
        8192 => Some(0x4),
        16384 => Some(0x5),
        _ => None,
    }
}

/// DTS-HD / DTS:X into big-endian IEC 61937 Type IV (`0x11`) HBR bursts streamed into 98 304-byte
/// carrier chunks, ported from FFmpeg 9.1 `spdif_header_dts4`:
/// - `blocks == 16` @ 48 kHz -> period 8192, subtype `0x4`, `pkt_offset` 32 768 B (3 bursts = 1 chunk).
/// - `blocks == 32` @ 48 kHz -> period 16384, subtype `0x5`, `pkt_offset` 65 536 B (3 bursts = 2 chunks).
/// - `blocks == 32` @ 96 kHz -> period 8192, subtype `0x4`, `pkt_offset` 32 768 B (3 bursts = 1 chunk).
/// - Frames exceeding `pkt_offset - 20` trigger FFmpeg's `dtshd_fallback_time` (60 s) core-only
///   hold-off, counted and logged.
#[derive(Default)]
pub(crate) struct DtsHd {
    stream: CarrierChunks,
    anchor: Option<i64>,
    dtshd_skip: usize,
    overflow_events: u64,
    fallback_frames: u64,
}

impl DtsHd {
    pub(crate) fn push(
        &mut self,
        raw: &[u8],
        core: &[u8],
        pts: i64,
    ) -> Result<Vec<(i64, Vec<u8>)>, &'static str> {
        if core.len() < 9 || core[..4] != DTS_CORE_SYNC {
            return Err("invalid DTS core header for HBR");
        }
        let blocks = ((usize::from(core[4]) << 8 | usize::from(core[5])) >> 2 & 0x7f) + 1;
        let sample_rate = DCA_SAMPLE_RATES[usize::from((core[8] >> 2) & 0x0f)];
        if sample_rate == 0 {
            return Err("unsupported DTS core sample rate for HBR");
        }
        let samples = blocks << 5;
        let period_num = DTSHD_RATE
            .checked_mul(samples)
            .ok_or("DTS-HD period arithmetic overflow")?;
        if period_num % sample_rate != 0 {
            return Err("non-integer DTS-HD IEC 60958 repetition period");
        }
        let period = period_num / sample_rate;
        let subtype = spdif_dts4_subtype(period)
            .ok_or("unsupported DTS-HD IEC 61937 repetition period")?;
        let pkt_offset = period * 4;
        let max_payload = pkt_offset.saturating_sub(20);

        let candidate = if raw.starts_with(&DTS_CORE_SYNC) { raw } else { core };
        // Match FFmpeg 9.1 `spdif_header_dts4` (`spdifenc.c:232-248`): check overflow BEFORE the
        // hold-off decrement so another overflowing VBR frame during the 60 s window resets the
        // timer instead of resuming early.
        let frame = if candidate.len() > max_payload {
            let holdoff_frames = (sample_rate * DTSHD_FALLBACK_SECS) / samples;
            self.dtshd_skip = holdoff_frames.saturating_sub(1);
            self.overflow_events += 1;
            self.fallback_frames += 1;
            plx_base::eventlog::log(&format!(
                "receiver passthrough: DTS-HD frame ({} B > {} B max, subtype=0x{:x}) overflow; falling back to core for {}s (event #{})",
                candidate.len(), max_payload, subtype, DTSHD_FALLBACK_SECS, self.overflow_events
            ));
            core
        } else if self.dtshd_skip > 0 {
            self.dtshd_skip -= 1;
            self.fallback_frames += 1;
            core
        } else {
            candidate
        };
        if frame.len() > max_payload || frame.len() > usize::from(u16::MAX) {
            return Err("DTS frame exceeds HBR burst payload limit");
        }

        let anchor = match self.anchor {
            None => {
                self.anchor = Some(pts);
                pts
            }
            Some(existing) if self.stream.chunk.is_empty() => {
                let expected = existing.saturating_add(self.stream.done as i64 * FRAME_NS);
                if expected.abs_diff(pts) > 100_000_000 {
                    let reanchored = pts.saturating_sub(self.stream.done as i64 * FRAME_NS);
                    self.anchor = Some(reanchored);
                    reanchored
                } else {
                    existing
                }
            }
            Some(existing) => existing,
        };

        let mut burst = vec![0u8; pkt_offset];
        burst[0..4].copy_from_slice(&[0xf8, 0x72, 0x4e, 0x1f]);
        burst[4] = subtype;
        burst[5] = 0x11;
        let out_bytes = 12 + frame.len();
        let length_code = (out_bytes + 8).div_ceil(16) * 16 - 8;
        burst[6..8].copy_from_slice(&(length_code as u16).to_be_bytes());
        burst[8..18].copy_from_slice(&DTSHD_START_CODE);
        burst[18..20].copy_from_slice(&(frame.len() as u16).to_be_bytes());
        burst[20..20 + frame.len()].copy_from_slice(frame);

        let before = self.stream.done;
        self.stream.bytes(&burst);
        Ok(std::mem::take(&mut self.stream.ready)
            .into_iter()
            .enumerate()
            .map(|(i, chunk)| (anchor.saturating_add((before + i) as i64 * FRAME_NS), chunk))
            .collect())
    }

    /// Flush any buffered partial 98 304-byte carrier chunk at clean EOF (zero-padded).
    pub(crate) fn finish(&mut self) -> Vec<(i64, Vec<u8>)> {
        let Some(anchor) = self.anchor else {
            return Vec::new();
        };
        let before = self.stream.done;
        self.stream
            .finish()
            .into_iter()
            .map(|chunk| (anchor.saturating_add(before as i64 * FRAME_NS), chunk))
            .collect()
    }

    pub(crate) fn overflow_events(&self) -> u64 {
        self.overflow_events
    }

    pub(crate) fn fallback_frames(&self) -> u64 {
        self.fallback_frames
    }
}

const MAT_FRAME: usize = 61_424;
const MAT_PKT: usize = 61_440;
/// Maximum consecutive TrueHD access units skipped while waiting for the first major sync frame
/// (`0xf8 0x72 0x6f 0xba|0xbb`) after open or seek (~1.25 s at 1200 AUs/s, >11x BD-ROM's 128-AU
/// major sync interval). Beyond this, the track is treated as corrupt so the demuxer fails with
/// `ReceiverPackRefused` instead of staying silent indefinitely.
pub(crate) const MAT_MAX_PRE_SYNC_AUS: usize = 1500;
const MAT_START: [u8; 20] = [
    0x07, 0x9E, 0x00, 0x03, 0x84, 0x01, 0x01, 0x01, 0x80, 0x00, 0x56, 0xA5, 0x3B, 0xF4, 0x81, 0x83,
    0x49, 0x80, 0x77, 0xE0,
];
const MAT_MIDDLE: [u8; 12] = [
    0xC3, 0xC1, 0x42, 0x49, 0x3B, 0xFA, 0x82, 0x83, 0x49, 0x80, 0x77, 0xE0,
];
const MAT_END: [u8; 16] = [
    0xC3, 0xC2, 0xC0, 0xC4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x97, 0x11,
];
const MAT_CODES: [(usize, &[u8]); 3] = [
    (0, &MAT_START),
    (30_708, &MAT_MIDDLE),
    (MAT_FRAME - MAT_END.len(), &MAT_END),
];

/// TrueHD / Atmos access units into MAT frames and big-endian IEC 61937 Type 22 (`0x16`) HBR
/// bursts, ported from FFmpeg 9.1 `spdif_header_truehd`: each unit is padded to its nominal
/// 2560-byte slot from `input_timing`, with MAT start/middle/end codes at fixed offsets, and
/// streamed into 98 304-byte [`CarrierChunks`].
#[derive(Default)]
pub(crate) struct Mat {
    buf: Vec<u8>,
    filled: usize,
    prev_time: u16,
    prev_size: usize,
    spf: usize,
    skipped_pre_sync: usize,
    stream: CarrierChunks,
    anchor: Option<i64>,
}

impl Mat {
    pub(crate) fn au(&mut self, pkt: &[u8], pts: i64) -> Result<Vec<(i64, Vec<u8>)>, &'static str> {
        if pkt.len() < 10 {
            return Err("TrueHD access unit shorter than 10 bytes");
        }
        if pkt[4..7] == [0xf8, 0x72, 0x6f] {
            let ratebits = match pkt[7] {
                0xba => pkt[8] >> 4,
                0xbb => pkt[9] >> 4,
                _ => return Err("unsupported TrueHD/MLP major sync byte"),
            };
            self.spf = 40 << (ratebits & 3);
        }
        if self.spf == 0 {
            self.skipped_pre_sync = self.skipped_pre_sync.saturating_add(1);
            if self.skipped_pre_sync > MAT_MAX_PRE_SYNC_AUS {
                return Err("TrueHD stream has no major sync frame");
            }
            return Ok(Vec::new());
        }
        if self.buf.is_empty() {
            self.buf = vec![0; MAT_FRAME];
        }
        let anchor = *self.anchor.get_or_insert(pts);
        let input_timing = u16::from_be_bytes([pkt[2], pkt[3]]);
        let mut padding = 0usize;
        if self.prev_size > 0 {
            let delta_bytes =
                usize::from(input_timing.wrapping_sub(self.prev_time)) * 2560 / self.spf;
            padding = match delta_bytes.checked_sub(self.prev_size) {
                Some(p) if p < MAT_FRAME / 2 => p,
                _ => 0,
            };
        }
        let mut total = pkt.len();
        let mut next = MAT_CODES
            .iter()
            .position(|c| self.filled <= c.0)
            .ok_or("MAT frame cursor past end code")?;
        let mut data = pkt;
        let before = self.stream.done;
        while padding > 0 || !data.is_empty() || MAT_CODES[next].0 == self.filled {
            if MAT_CODES[next].0 == self.filled {
                let code = MAT_CODES[next].1;
                self.buf[self.filled..self.filled + code.len()].copy_from_slice(code);
                self.filled += code.len();
                let mut code_left = code.len();
                next += 1;
                if next == MAT_CODES.len() {
                    next = 0;
                    self.stream
                        .bytes(&[0xf8, 0x72, 0x4e, 0x1f, 0x00, 0x16, 0xef, 0xf0]);
                    let frame = std::mem::take(&mut self.buf);
                    self.stream.bytes(&frame);
                    self.buf = frame;
                    self.stream.bytes(&[0; MAT_PKT - 8 - MAT_FRAME]);
                    self.filled = 0;
                    code_left += MAT_PKT - MAT_FRAME;
                }
                if padding > 0 {
                    let c = padding.min(code_left);
                    padding -= c;
                    code_left -= c;
                }
                total += code_left;
            }
            if padding > 0 {
                let n = (MAT_CODES[next].0 - self.filled).min(padding);
                self.buf[self.filled..self.filled + n].fill(0);
                self.filled += n;
                padding -= n;
                if padding > 0 {
                    continue;
                }
            }
            if !data.is_empty() {
                let n = (MAT_CODES[next].0 - self.filled).min(data.len());
                self.buf[self.filled..self.filled + n].copy_from_slice(&data[..n]);
                self.filled += n;
                data = &data[n..];
            }
        }
        self.prev_size = total;
        self.prev_time = input_timing;
        Ok(std::mem::take(&mut self.stream.ready)
            .into_iter()
            .enumerate()
            .map(|(i, chunk)| (anchor.saturating_add((before + i) as i64 * FRAME_NS), chunk))
            .collect())
    }

    /// Finalize any buffered partial MAT frame (writing remaining `MAT_MIDDLE`/`MAT_END` codes and
    /// zero-padding unused slots) and zero-pad the final partial 98 304-byte carrier chunk at EOF.
    pub(crate) fn finish(&mut self) -> Vec<(i64, Vec<u8>)> {
        let Some(anchor) = self.anchor else {
            return Vec::new();
        };
        let before = self.stream.done;
        if self.filled > 0 && !self.buf.is_empty() {
            for &(offset, code) in &MAT_CODES {
                if self.filled <= offset {
                    self.buf[self.filled..offset].fill(0);
                    self.buf[offset..offset + code.len()].copy_from_slice(code);
                    self.filled = offset + code.len();
                }
            }
            self.stream
                .bytes(&[0xf8, 0x72, 0x4e, 0x1f, 0x00, 0x16, 0xef, 0xf0]);
            let frame = std::mem::take(&mut self.buf);
            self.stream.bytes(&frame);
            self.buf = frame;
            self.stream.bytes(&[0; MAT_PKT - 8 - MAT_FRAME]);
            self.filled = 0;
        }
        self.prev_size = 0;
        let mut out: Vec<Vec<u8>> = std::mem::take(&mut self.stream.ready);
        if let Some(tail) = self.stream.finish() {
            out.push(tail);
        }
        out.into_iter()
            .enumerate()
            .map(|(i, chunk)| (anchor.saturating_add((before + i) as i64 * FRAME_NS), chunk))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_dts_core(blocks: usize, sfreq_idx: u8, len: usize) -> Vec<u8> {
        let mut frame = vec![0u8; len];
        frame[0..4].copy_from_slice(&DTS_CORE_SYNC);
        let nblks = ((blocks - 1) as u16) << 2;
        frame[4..6].copy_from_slice(&(nblks | 0x8000).to_be_bytes());
        frame[8] = (sfreq_idx & 0x0f) << 2;
        frame
    }

    #[test]
    fn packs_dts_core_fixture_into_2048_byte_iec61937_burst() {
        let fixture = include_bytes!("../../../tests/fixtures/dts-core-frame.dts");
        let burst = dts_iec61937(fixture).expect("fixture must be a valid 48 kHz 512-sample DTS core");
        assert_eq!(burst.len(), 2048, "type-I DTS burst is 512 stereo S16 frames = 2048 bytes");
        assert_eq!(&burst[0..2], &[0x72, 0xf8]);
        assert_eq!(&burst[2..4], &[0x1f, 0x4e]);
        assert_eq!(&burst[4..6], &[0x0b, 0x00]);
        let expected_bits = (((fixture.len() + 1) & !1) as u16) * 8;
        assert_eq!(u16::from_le_bytes([burst[6], burst[7]]), expected_bits);
        assert_eq!(&burst[8..12], &[0xfe, 0x7f, 0x01, 0x80]);
        let end = 8 + ((fixture.len() + 1) & !1);
        assert!(burst[end..].iter().all(|&b| b == 0));
    }

    #[test]
    fn supports_32_and_64_block_cores_and_rejects_bad_frames() {
        let frame = synthetic_dts_core(32, 13, 64);
        let b32 = dts_iec61937(&frame).expect("32-block core");
        assert_eq!(b32.len(), 4096);
        assert_eq!(u16::from_le_bytes([b32[4], b32[5]]), 0x0c);

        let frame64 = synthetic_dts_core(64, 13, 64);
        let b64 = dts_iec61937(&frame64).expect("64-block core");
        assert_eq!(b64.len(), 8192);
        assert_eq!(u16::from_le_bytes([b64[4], b64[5]]), 0x0d);

        let wrong_rate = synthetic_dts_core(32, 11, 64);
        assert!(dts_iec61937(&wrong_rate).is_none());

        let bad_blocks = synthetic_dts_core(8, 13, 64);
        assert!(dts_iec61937(&bad_blocks).is_none());

        let oversize = synthetic_dts_core(16, 13, 2042);
        assert!(dts_iec61937(&oversize).is_none());

        assert!(dts_iec61937(&[0u8; 4]).is_none());
        assert!(dts_iec61937(&[0u8; 32]).is_none());
    }

    #[test]
    fn dts_exss_detection_requires_syncword_after_core() {
        let core = include_bytes!("../../../tests/fixtures/dts-core-frame.dts");
        assert!(!dts_has_exss(core, core.len()));
        let mut with_exss = core.to_vec();
        with_exss.extend_from_slice(&EXSS_SYNC);
        with_exss.extend_from_slice(&[0u8; 16]);
        assert!(dts_has_exss(&with_exss, core.len()));
        assert!(!dts_has_exss(&with_exss, with_exss.len()));
    }

    #[test]
    fn mat_stream_matches_ffmpeg() {
        // FFmpeg 9.1: anullsrc=r=48000:cl=stereo, 0.11 s, truehd encoder.
        // Reference: -c copy -f spdif -spdif_flags be, first three DD+ carrier chunks.
        let mut input =
            include_bytes!("../../../tests/fixtures/receiver-truehd-silence.thd").as_slice();
        let mut packer = Mat::default();
        let mut pts = 0;
        let mut times = Vec::new();
        let mut hash = 0xcbf29ce484222325_u64;
        while !input.is_empty() {
            let size = usize::from(u16::from_be_bytes([input[0], input[1]]) & 0xfff) * 2;
            let (packet, rest) = input.split_at(size);
            input = rest;
            for (timestamp, chunk) in packer.au(packet, pts).unwrap() {
                times.push(timestamp);
                assert_eq!(chunk.len(), CARRIER_BYTES);
                for byte in chunk {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
                }
            }
            pts += 833_333;
        }
        assert_eq!(times, [0, 32_000_000, 64_000_000]);
        assert_eq!(hash, 0x1504f63f52c61c3e);
    }

    #[test]
    fn dtshd_packs_48k_16_block_subtype_4_into_carrier_chunk() {
        let frame = include_bytes!("../../../tests/fixtures/dts-core-frame.dts");
        let mut packer = DtsHd::default();
        assert!(packer.push(frame, frame, 0).unwrap().is_empty());
        assert!(packer.push(frame, frame, 11_000_000).unwrap().is_empty());
        let out = packer.push(frame, frame, 21_000_000).unwrap();
        assert_eq!(out.len(), 1);
        let (pts, chunk) = &out[0];
        assert_eq!(*pts, 0);
        assert_eq!(chunk.len(), CARRIER_BYTES);
        for burst in chunk.chunks_exact(32_768) {
            assert_eq!(&burst[..6], &[0xf8, 0x72, 0x4e, 0x1f, 0x04, 0x11]);
            let want_pd = ((frame.len() + 20).div_ceil(16) * 16 - 8) as u16;
            assert_eq!(u16::from_be_bytes([burst[6], burst[7]]), want_pd);
            assert_eq!(&burst[8..18], &DTSHD_START_CODE);
            assert_eq!(u16::from_be_bytes([burst[18], burst[19]]), frame.len() as u16);
            assert_eq!(&burst[20..20 + frame.len()], frame);
        }
    }

    #[test]
    fn dtshd_packs_48k_32_block_subtype_5_and_96k_32_block_subtype_4() {
        // 48 kHz, 32 blocks (1024 samples): period = 16384 -> subtype 0x5 -> 65 536 B burst.
        // 3 bursts = 196 608 B = 2 carrier chunks (98 304 B each) at 0 and 32 ms.
        let mut hd32 = synthetic_dts_core(32, 13, 128);
        hd32.extend_from_slice(&EXSS_SYNC);
        hd32.extend_from_slice(&[0xab; 36_000]); // > 32 KiB, fits in 65 536 - 20!
        let core32 = &hd32[..128];
        let mut packer = DtsHd::default();
        assert!(packer.push(&hd32, core32, 0).unwrap().is_empty());
        let c1 = packer.push(&hd32, core32, 21_333_333).unwrap();
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].0, 0);
        assert_eq!(c1[0].1.len(), CARRIER_BYTES);
        assert_eq!(&c1[0].1[..6], &[0xf8, 0x72, 0x4e, 0x1f, 0x05, 0x11]);
        assert_eq!(&c1[0].1[20..20 + hd32.len()], hd32.as_slice());
        assert_eq!(&c1[0].1[65_536..65_536 + 6], &[0xf8, 0x72, 0x4e, 0x1f, 0x05, 0x11]);
        let c2 = packer.push(&hd32, core32, 42_666_666).unwrap();
        assert_eq!(c2.len(), 1);
        assert_eq!(c2[0].0, FRAME_NS);
        assert_eq!(c2[0].1.len(), CARRIER_BYTES);
        assert_eq!(packer.overflow_events(), 0);

        // 96 kHz, 32 blocks (1024 samples): period = 768000*1024/96000 = 8192 -> subtype 0x4 -> 32 768 B.
        let core96 = synthetic_dts_core(32, 14, 128);
        let mut p96 = DtsHd::default();
        assert!(p96.push(&core96, &core96, 0).unwrap().is_empty());
        assert!(p96.push(&core96, &core96, 10_666_666).unwrap().is_empty());
        let out96 = p96.push(&core96, &core96, 21_333_333).unwrap();
        assert_eq!(out96.len(), 1);
        assert_eq!(&out96[0].1[..6], &[0xf8, 0x72, 0x4e, 0x1f, 0x04, 0x11]);
    }

    #[test]
    fn dtshd_overflow_triggers_60s_core_fallback_holdoff() {
        let core = include_bytes!("../../../tests/fixtures/dts-core-frame.dts");
        let mut huge = core.to_vec();
        huge.extend_from_slice(&EXSS_SYNC);
        huge.resize(32_768, 0x55); // exceeds 32 768 - 20 = 32 748 B max payload

        let mut packer = DtsHd::default();
        // Frame 1 overflows -> falls back to core and arms 60s holdoff (5625 frames @ 48k/512).
        let _ = packer.push(&huge, core, 0).unwrap();
        assert_eq!(packer.overflow_events(), 1);
        assert_eq!(packer.fallback_frames(), 1);
        assert_eq!(packer.dtshd_skip, 5624);

        // Next frame stays on core even if a normal HD packet arrives during holdoff.
        let mut normal_hd = core.to_vec();
        normal_hd.extend_from_slice(&EXSS_SYNC);
        normal_hd.extend_from_slice(&[0x11; 64]);
        let _ = packer.push(&normal_hd, core, 10_666_666).unwrap();
        let out = packer.push(&normal_hd, core, 21_333_333).unwrap();
        assert_eq!(packer.overflow_events(), 1);
        assert_eq!(packer.fallback_frames(), 3);
        // Every burst in the first chunk carried `core.len()`, not `normal_hd.len()`.
        for burst in out[0].1.chunks_exact(32_768) {
            assert_eq!(u16::from_be_bytes([burst[18], burst[19]]) as usize, core.len());
        }

        // Another overflowing frame mid-holdoff resets the 60 s timer (FFmpeg spdifenc.c:232-248).
        // Push 2 more frames to flush this 3-burst carrier chunk cleanly before testing resume.
        packer.dtshd_skip = 10;
        let _ = packer.push(&huge, core, 32_000_000).unwrap();
        assert_eq!(packer.overflow_events(), 2);
        assert_eq!(packer.dtshd_skip, 5624, "repeated overflow resets hold-off timer");
        assert_eq!(packer.fallback_frames(), 4);
        let _ = packer.push(&normal_hd, core, 42_666_666).unwrap();
        let holdoff_chunk = packer.push(&normal_hd, core, 53_333_333).unwrap();
        assert_eq!(holdoff_chunk.len(), 1);
        assert_eq!(packer.fallback_frames(), 6);

        // Once holdoff reaches 0, full HD resumes on a fresh carrier chunk.
        packer.dtshd_skip = 0;
        let _ = packer.push(&normal_hd, core, 64_000_000).unwrap();
        let _ = packer.push(&normal_hd, core, 74_666_666).unwrap();
        let resumed = packer.push(&normal_hd, core, 85_333_333).unwrap();
        assert_eq!(packer.fallback_frames(), 6);
        assert_eq!(resumed.len(), 1);
        for burst in resumed[0].1.chunks_exact(32_768) {
            assert_eq!(u16::from_be_bytes([burst[18], burst[19]]) as usize, normal_hd.len());
        }
    }

    #[test]
    fn dtshd_and_mat_finish_flush_trailing_audio_at_eof() {
        // DTS-HD: pushing 1 burst (32 768 B < 98 304 B) buffers it; finish() zero-pads and flushes.
        let core = include_bytes!("../../../tests/fixtures/dts-core-frame.dts");
        let mut hd = core.to_vec();
        hd.extend_from_slice(&EXSS_SYNC);
        hd.extend_from_slice(&[0x33; 64]);
        let mut dts_packer = DtsHd::default();
        assert!(dts_packer.push(&hd, core, 100_000_000).unwrap().is_empty());
        let dts_tail = dts_packer.finish();
        assert_eq!(dts_tail.len(), 1);
        assert_eq!(dts_tail[0].0, 100_000_000);
        assert_eq!(dts_tail[0].1.len(), CARRIER_BYTES);
        assert_eq!(&dts_tail[0].1[..6], &[0xf8, 0x72, 0x4e, 0x1f, 0x04, 0x11]);
        assert!(dts_tail[0].1[32_768..].iter().all(|&b| b == 0));
        assert!(dts_packer.finish().is_empty(), "second finish() is idempotent");

        // TrueHD MAT: pushing 1 AU buffers a partial MAT frame; finish() writes MAT_MIDDLE + MAT_END
        // and flushes a full 98 304-byte zero-padded carrier chunk with IEC 61937 Type 22 header.
        let raw = include_bytes!("../../../tests/fixtures/receiver-truehd-silence.thd");
        let au_len = (usize::from(u16::from_be_bytes([raw[0], raw[1]]) & 0x0fff)) * 2;
        let mut mat = Mat::default();
        assert!(mat.au(&raw[..au_len], 200_000_000).unwrap().is_empty());
        let mat_tail = mat.finish();
        assert_eq!(mat_tail.len(), 1);
        assert_eq!(mat_tail[0].0, 200_000_000);
        assert_eq!(mat_tail[0].1.len(), CARRIER_BYTES);
        assert_eq!(&mat_tail[0].1[..8], &[0xf8, 0x72, 0x4e, 0x1f, 0x00, 0x16, 0xef, 0xf0]);
        assert_eq!(&mat_tail[0].1[8..8 + MAT_START.len()], &MAT_START);
        assert_eq!(&mat_tail[0].1[8 + 30_708..8 + 30_708 + MAT_MIDDLE.len()], &MAT_MIDDLE);
        assert_eq!(
            &mat_tail[0].1[8 + MAT_FRAME - MAT_END.len()..8 + MAT_FRAME],
            &MAT_END
        );
        assert!(mat_tail[0].1[MAT_PKT..].iter().all(|&b| b == 0));
        assert!(mat.finish().is_empty(), "second MAT finish() is idempotent");
    }

    #[test]
    fn mat_skips_pre_major_sync_aus_and_anchors_on_first_major_sync() {
        let non_sync = [0x00, 0x05, 0x00, 0x28, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
        let mut only_pre_sync = Mat::default();
        for i in 0..8_i64 {
            assert!(only_pre_sync.au(&non_sync, 10_000_000_000 + i * 833_333).unwrap().is_empty());
        }
        assert!(
            only_pre_sync.finish().is_empty(),
            "finish() must emit nothing when no major sync was ever seen"
        );

        // Pre-major-sync AUs at T_0 must be skipped without anchoring; the first major sync at T_1
        // anchors all emitted chunks and produces byte-identical FFmpeg output.
        let mut packer = Mat::default();
        let t0 = 30_000_000_000_i64;
        for i in 0..12_i64 {
            assert!(packer.au(&non_sync, t0 + i * 833_333).unwrap().is_empty());
        }
        let t1 = 30_050_000_000_i64;
        let mut input =
            include_bytes!("../../../tests/fixtures/receiver-truehd-silence.thd").as_slice();
        let mut pts = t1;
        let mut times = Vec::new();
        let mut hash = 0xcbf29ce484222325_u64;
        while !input.is_empty() {
            let size = usize::from(u16::from_be_bytes([input[0], input[1]]) & 0xfff) * 2;
            let (packet, rest) = input.split_at(size);
            input = rest;
            for (timestamp, chunk) in packer.au(packet, pts).unwrap() {
                times.push(timestamp);
                assert_eq!(chunk.len(), CARRIER_BYTES);
                for byte in chunk {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
                }
            }
            pts += 833_333;
        }
        assert_eq!(times, [t1, t1 + FRAME_NS, t1 + 2 * FRAME_NS]);
        assert_eq!(hash, 0x1504f63f52c61c3e);

        // MLP major sync (0xbb) reads ratebits from byte 9.
        let mlp_sync = [0x00, 0x05, 0x00, 0x00, 0xf8, 0x72, 0x6f, 0xbb, 0x00, 0x10];
        let mut mlp = Mat::default();
        assert!(mlp.au(&mlp_sync, 500_000_000).unwrap().is_empty());
        let mlp_tail = mlp.finish();
        assert_eq!(mlp_tail.len(), 1);
        assert_eq!(mlp_tail[0].0, 500_000_000);
    }

    #[test]
    fn mat_rejects_short_packets_bad_major_sync_and_unbounded_pre_sync() {
        let mut packer = Mat::default();
        for len in 0..10 {
            let short = vec![0u8; len];
            assert!(
                packer.au(&short, 0).is_err(),
                "packet of length {len} (< 10) must be rejected"
            );
        }

        let bad_sync = [0x00, 0x05, 0x00, 0x00, 0xf8, 0x72, 0x6f, 0xbc, 0x00, 0x00];
        assert!(packer.au(&bad_sync, 0).is_err(), "unsupported major sync byte must fail");

        let non_sync = [0x00, 0x05, 0x00, 0x28, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
        let mut corrupt = Mat::default();
        for i in 0..MAT_MAX_PRE_SYNC_AUS {
            assert!(
                corrupt.au(&non_sync, i as i64 * 833_333).unwrap().is_empty(),
                "pre-sync AU #{i} within budget must be skipped cleanly"
            );
        }
        assert!(
            corrupt.au(&non_sync, MAT_MAX_PRE_SYNC_AUS as i64 * 833_333).is_err(),
            "exceeding MAT_MAX_PRE_SYNC_AUS without a major sync must fail"
        );
        assert!(corrupt.finish().is_empty());

        // A major sync arriving right after MAT_MAX_PRE_SYNC_AUS skipped AUs still succeeds.
        let raw = include_bytes!("../../../tests/fixtures/receiver-truehd-silence.thd");
        let au_len = (usize::from(u16::from_be_bytes([raw[0], raw[1]]) & 0x0fff)) * 2;
        let mut at_limit = Mat::default();
        for i in 0..MAT_MAX_PRE_SYNC_AUS {
            assert!(at_limit.au(&non_sync, i as i64 * 833_333).unwrap().is_empty());
        }
        assert!(at_limit.au(&raw[..au_len], 9_000_000_000).unwrap().is_empty());
        let tail = at_limit.finish();
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].0, 9_000_000_000);
    }
}

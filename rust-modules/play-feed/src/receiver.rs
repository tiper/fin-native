// IEC 61937 DTS core wire format ported from Mokto/tvlauncher@876fd1ba4131
// src/ff/lossless.rs (GPL-3.0).

//! Pure IEC 61937 DTS 5.1 core burst packer for receiver passthrough.
//!
//! Policy and mode selection live in `plx_media::route::receiver`; this module only
//! wraps an extracted 48 kHz DTS core frame into its S16LE stereo IEC 61937 burst.

/// Wrap one big-endian 16-bit 48 kHz DTS core frame (`7F FE 80 01`, SFREQ=13) into an
/// IEC 61937 type-I (0x0b), type-II (0x0c), or type-III (0x0d) burst laid out as S16LE
/// stereo PCM frames. Returns `None` for any frame that is not a supported 48 kHz core
/// or cannot fit in its repetition period.
pub(crate) fn dts_iec61937(core: &[u8]) -> Option<Vec<u8>> {
    if core.len() < 9 || core[..4] != [0x7f, 0xfe, 0x80, 0x01] || (core[8] >> 2) & 0x0f != 13 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_dts_core_fixture_into_2048_byte_iec61937_burst() {
        let fixture = include_bytes!("../../../tests/fixtures/dts-core-frame.dts");
        let burst = dts_iec61937(fixture).expect("fixture must be a valid 48 kHz 512-sample DTS core");
        assert_eq!(burst.len(), 2048, "type-I DTS burst is 512 stereo S16 frames = 2048 bytes");
        // Preamble Pa = 0xF872, Pb = 0x4E1F (little-endian 16-bit words), Pc = 0x000B (DTS-I).
        assert_eq!(&burst[0..2], &[0x72, 0xf8]);
        assert_eq!(&burst[2..4], &[0x1f, 0x4e]);
        assert_eq!(&burst[4..6], &[0x0b, 0x00]);
        let expected_bits = (((fixture.len() + 1) & !1) as u16) * 8;
        assert_eq!(u16::from_le_bytes([burst[6], burst[7]]), expected_bits);
        // First 4 bytes of core (7F FE 80 01) are 16-bit byte-swapped into FE 7F 01 80.
        assert_eq!(&burst[8..12], &[0xfe, 0x7f, 0x01, 0x80]);
        // Trailing padding bytes after the payload are zero.
        let end = 8 + ((fixture.len() + 1) & !1);
        assert!(burst[end..].iter().all(|&b| b == 0));
    }

    #[test]
    fn supports_32_and_64_block_cores_and_rejects_bad_frames() {
        let mut frame = vec![0u8; 64];
        frame[0..4].copy_from_slice(&[0x7f, 0xfe, 0x80, 0x01]);
        // NBLKS = 31 -> blocks = 32 (DTS-II, 0x0c, 4096 B).
        let w = ((31u16) << 2) | 0x8000;
        frame[4..6].copy_from_slice(&w.to_be_bytes());
        // SFREQ = 13 (48 kHz) in bits 5..2 of byte 8.
        frame[8] = 13 << 2;
        let b32 = dts_iec61937(&frame).expect("32-block core");
        assert_eq!(b32.len(), 4096);
        assert_eq!(u16::from_le_bytes([b32[4], b32[5]]), 0x0c);

        // NBLKS = 63 -> blocks = 64 (DTS-III, 0x0d, 8192 B).
        let w64 = ((63u16) << 2) | 0x8000;
        frame[4..6].copy_from_slice(&w64.to_be_bytes());
        let b64 = dts_iec61937(&frame).expect("64-block core");
        assert_eq!(b64.len(), 8192);
        assert_eq!(u16::from_le_bytes([b64[4], b64[5]]), 0x0d);

        // Wrong sample rate (SFREQ = 11 -> 44.1 kHz) must be refused.
        let mut wrong_rate = frame.clone();
        wrong_rate[8] = 11 << 2;
        assert!(dts_iec61937(&wrong_rate).is_none());

        // Unsupported block count (NBLKS = 7 -> 8 blocks) must be refused.
        let mut bad_blocks = frame.clone();
        bad_blocks[4..6].copy_from_slice(&(7u16 << 2).to_be_bytes());
        assert!(dts_iec61937(&bad_blocks).is_none());

        // Oversized payload (> period - 8) must be refused.
        let mut oversize = vec![0u8; 2042];
        oversize[0..4].copy_from_slice(&[0x7f, 0xfe, 0x80, 0x01]);
        oversize[4..6].copy_from_slice(&(15u16 << 2).to_be_bytes());
        oversize[8] = 13 << 2;
        assert!(dts_iec61937(&oversize).is_none());

        // Short or non-sync buffer must be refused.
        assert!(dts_iec61937(&[0u8; 4]).is_none());
        assert!(dts_iec61937(&[0u8; 32]).is_none());
    }
}

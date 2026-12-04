//! Laced Opus in Matroska keeps a 20 ms clock on every access unit.
//!
//! A Blu-ray remux stores eight 20 ms Opus frames in one Matroska block. Only the first frame of
//! the block carries a timestamp, and the track has no DefaultDuration and the block no
//! BlockDuration, so libavformat's matroska demuxer emits the other seven with `AV_NOPTS_VALUE`
//! and duration 0. The demuxer asks for `AVSTREAM_PARSE_HEADERS` on Opus. The opus parser reports
//! each frame's duration (960 samples), and avformat's default fill-in — the app never sets
//! `AVFMT_FLAG_NOFILLIN` — walks the clock forward by that duration. Without the parser, fill-in
//! has no step, `pts_ns()` is `unwrap_or(0)`, and `feed_audio_lane` drops the frame once the fed
//! clock is more than `STALE_BACKJUMP_NS` (2 s) ahead. That is the ~1 s of audio and the
//! `LGAO_EVENT_DROPDATA` every 140–160 ms. An unlaced file already has a timestamp on every block,
//! which is why that control plays.
//!
//! The fixture is generated here: silence is a TOC byte (CELT, 20 ms, stereo) plus one payload
//! byte. The parser reads the TOC and does not decode. Xiph lacing, 8 frames per block, 16 blocks
//! (128 frames, 2.56 s). No `DefaultDuration`, no `BlockDuration`.

use super::image_subtitle_tests::bind_host_ffmpeg;
use super::*;
use std::path::Path;

const FRAME_NS: i64 = 20_000_000;
const LACE: usize = 8;
const BLOCKS: usize = 16;
/// config 19 (CELT, 960 samples / 20 ms), stereo, one frame in the packet.
const FRAME: [u8; 2] = [0x9C, 0x00];

fn vint(n: usize) -> Vec<u8> {
    if n < 0x7F {
        vec![0x80 | n as u8]
    } else if n < 0x3FFF {
        vec![0x40 | ((n >> 8) as u8), (n & 0xFF) as u8]
    } else if n < 0x1F_FFFF {
        vec![
            0x20 | ((n >> 16) as u8),
            ((n >> 8) & 0xFF) as u8,
            (n & 0xFF) as u8,
        ]
    } else {
        panic!("element larger than the fixture writer allows: {n}");
    }
}

fn elem(id: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 4 + data.len());
    out.extend_from_slice(id);
    out.extend(vint(data.len()));
    out.extend_from_slice(data);
    out
}

fn uint_elem(id: &[u8], n: u64) -> Vec<u8> {
    let width = if n <= 0xFF {
        1
    } else if n <= 0xFFFF {
        2
    } else if n <= 0xFF_FFFF {
        3
    } else {
        4
    };
    elem(id, &n.to_be_bytes()[8 - width..])
}

fn float_elem(id: &[u8], value: f64) -> Vec<u8> {
    elem(id, &value.to_be_bytes())
}

fn str_elem(id: &[u8], text: &str) -> Vec<u8> {
    elem(id, text.as_bytes())
}

fn opus_head() -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, 2]);
    head.extend_from_slice(&0u16.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0u16.to_le_bytes());
    head.push(0);
    head
}

fn simple_block(ts_ms: i16, frames: usize, laced: bool) -> Vec<u8> {
    let mut body = vec![0x81];
    body.extend_from_slice(&ts_ms.to_be_bytes());
    if laced {
        body.push(0x80 | 0x02);
        body.push((frames - 1) as u8);
        for _ in 0..frames - 1 {
            body.push(FRAME.len() as u8);
        }
        for _ in 0..frames {
            body.extend_from_slice(&FRAME);
        }
    } else {
        body.push(0x80);
        body.extend_from_slice(&FRAME);
    }
    elem(&[0xA3], &body)
}

/// Matroska with one Opus track. `laced` packs [`LACE`] frames into each block and stamps only
/// the block; otherwise each frame is its own block at its own timestamp.
fn mkv(laced: bool) -> Vec<u8> {
    let step = 20 * if laced { LACE as i16 } else { 1 };
    let blocks = if laced { BLOCKS } else { BLOCKS * LACE };
    let duration_ms = f64::from(step) * blocks as f64;
    let ebml = elem(
        &hex("1A45DFA3"),
        &[
            uint_elem(&hex("4286"), 1),
            uint_elem(&hex("42F7"), 1),
            uint_elem(&hex("42F2"), 4),
            uint_elem(&hex("42F3"), 8),
            str_elem(&hex("4282"), "matroska"),
            uint_elem(&hex("4287"), 4),
            uint_elem(&hex("4285"), 2),
        ]
        .concat(),
    );
    let info = elem(
        &hex("1549A966"),
        &[
            uint_elem(&hex("2AD7B1"), 1_000_000),
            str_elem(&hex("4D80"), "plx-lace"),
            str_elem(&hex("5741"), "plx-lace"),
            float_elem(&hex("4489"), duration_ms),
        ]
        .concat(),
    );
    let track = elem(
        &hex("AE"),
        &[
            uint_elem(&hex("D7"), 1),
            uint_elem(&hex("73C5"), 1),
            uint_elem(&hex("83"), 2),
            uint_elem(&hex("9C"), 1),
            str_elem(&hex("86"), "A_OPUS"),
            elem(&hex("63A2"), &opus_head()),
            elem(
                &hex("E1"),
                &[float_elem(&hex("B5"), 48_000.0), uint_elem(&hex("9F"), 2)].concat(),
            ),
        ]
        .concat(),
    );
    let mut blocks_out = Vec::new();
    for i in 0..blocks {
        let ts = i as i16 * step;
        let n = if laced { LACE } else { 1 };
        blocks_out.extend(simple_block(ts, n, laced));
    }
    let cluster = elem(
        &hex("1F43B675"),
        &[uint_elem(&hex("E7"), 0), blocks_out].concat(),
    );
    let segment = elem(
        &hex("18538067"),
        &[info, elem(&hex("1654AE6B"), &track), cluster].concat(),
    );
    [ebml, segment].concat()
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

struct AudioAu {
    pts_ns: i64,
    missing: bool,
    duration_ms: i64,
}

unsafe fn read_audio(path: &Path) -> Vec<AudioAu> {
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    let mut fmt = avformat_alloc_context();
    let opened = avformat_open_input(
        &mut fmt,
        c_path.as_ptr(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    );
    assert!(
        opened >= 0,
        "avformat_open_input({}) = {opened}",
        path.display()
    );
    assert!(
        avformat_find_stream_info(fmt, std::ptr::null_mut()) >= 0,
        "find_stream_info"
    );
    let streams = (*fmt).streams;
    let ai = (0..(*fmt).nb_streams as usize)
        .find(|&i| (*stream_codecpar(*streams.add(i))).codec_type == 1)
        .expect("an audio stream");
    let st = *streams.add(ai);
    let mut pkt = av_packet_alloc();
    let mut out = Vec::new();
    while av_read_frame(fmt, pkt) >= 0 {
        if (*pkt).stream_index as usize == ai {
            let missing = (*pkt).pts == AV_NOPTS_VALUE && (*pkt).dts == AV_NOPTS_VALUE;
            out.push(AudioAu {
                pts_ns: pts_ns(pkt, st),
                missing,
                duration_ms: (*pkt).duration,
            });
        }
        av_packet_unref(pkt);
    }
    av_packet_free(&mut pkt);
    avformat_close_input(&mut fmt);
    out
}

fn assert_20ms_clock(what: &str, aus: &[AudioAu]) {
    let n = BLOCKS * LACE;
    assert_eq!(aus.len(), n, "{what}: packet count");
    for (i, au) in aus.iter().enumerate() {
        let expect = i as i64 * FRAME_NS;
        assert!(
            !au.missing,
            "{what}: frame {i} has no pts (pts_ns reported {})",
            au.pts_ns
        );
        assert_eq!(au.pts_ns, expect, "{what}: frame {i}");
        assert!(au.pts_ns != 0 || i == 0, "{what}: frame {i} collapsed to 0");
        if i > 0 {
            let step = au.pts_ns - aus[i - 1].pts_ns;
            assert_eq!(step, FRAME_NS, "{what}: step into frame {i}");
        }
    }
}

#[test]
#[ignore = "needs the host build of the bundled FFmpeg — run by `make check-ffmpeg`"]
fn laced_opus_frames_keep_a_20ms_clock_and_unlaced_already_did() {
    let _g = plx_base::testlock::serial();
    let _ffmpeg = bind_host_ffmpeg();
    let dir = std::env::temp_dir().join(format!("plx-laced-opus-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let laced = dir.join("laced.mkv");
    let unlaced = dir.join("unlaced.mkv");
    let laced_bytes = mkv(true);
    let unlaced_bytes = mkv(false);
    assert!(
        !laced_bytes.windows(3).any(|w| w == [0x23, 0xE3, 0x83]),
        "the laced fixture must not carry DefaultDuration"
    );
    std::fs::write(&laced, &laced_bytes).unwrap();
    std::fs::write(&unlaced, &unlaced_bytes).unwrap();
    let laced_aus = unsafe { read_audio(&laced) };
    let unlaced_aus = unsafe { read_audio(&unlaced) };
    assert_20ms_clock("laced", &laced_aus);
    assert_20ms_clock("unlaced", &unlaced_aus);
    assert!(
        laced_aus.iter().all(|au| au.duration_ms == 20),
        "the opus parser reports 20 ms on every laced frame: {:?}",
        laced_aus
            .iter()
            .map(|au| au.duration_ms)
            .take(12)
            .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

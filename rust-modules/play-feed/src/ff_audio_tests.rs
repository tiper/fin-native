//! The audio converter of "Convert audio: on the TV" (`ff_audio.rs`).
//!
//! Two halves. The pure one runs in `make check`: which AC3 a source becomes, the sample queue the
//! encoder is fed from, the frame clock, and which codecs are never converted. The other needs the
//! FFmpeg the app ships, because what it grades is a property of `ci/build-ffmpeg.sh`'s component
//! list (the decoders, libswresample, the `ac3` encoder) and of the bytes those produce: it writes
//! real files with the `ffmpeg` command line tool (TrueHD 5.1, FLAC 7.1 and 96 kHz, Opus 5.1, PCM
//! 7.1 in Matroska), runs every packet of each through an [`AudioConverter`] over the host build of the
//! bundled libraries, and reads the AC3 that comes out frame by frame: sync word, sample rate,
//! bit rate and channel mode from each frame's own header, and a clock that advances exactly one
//! frame per frame. Like the other FFmpeg tests it is `#[ignore]`d in the plain suite and skips,
//! loudly, without the command line tools; `make check-ffmpeg` runs it.

use super::{ac3_pts_ns, app_decodes_with, clock_drift_ns, converted_declaration_mismatch, fed_natively, Ac3Target, AudioConverter, SampleQueue};
use super::*;

/// "Convert audio: On the TV": a Load that declared the AC3 the app encodes
/// (`DG_LOAD_A_CONVERTED_AC3`) is honoured over DTS, TrueHD or any other track the converter
/// decodes, but not over E-AC3 or AAC, which it passes through. Refusing it as a stale declaration sent a converted DTS film into a
/// reload loop that ended on the error screen.
#[test]
fn a_converted_ac3_declaration_matches_what_the_converter_takes() {
    let converted = plx_playback_contract::feed::DG_LOAD_A_CONVERTED_AC3;
    // DTS (4) and the codecs outside the Load's code space (0: TrueHD, FLAC, Opus, ...) are the
    // converter's; an AC3 track (1) is already what the Load declared.
    for actual in [0, 1, 4] {
        assert!(!super::super::audio_declaration_mismatch(converted, actual, false), "source code {actual}");
    }
    // Stale metadata (TrueHD or DTS) over a file that really carries E-AC3 or AAC: the converter
    // passes those through untouched, so feeding them under an AC3 declaration stalls the audio.
    // They stay mismatches, and the one-shot retry reloads with the codec the file carries.
    for actual in [2, 3] {
        assert!(super::super::audio_declaration_mismatch(converted, actual, false), "source code {actual}");
    }
}

/// Only the converted declaration has an answer of its own; every other one is `ff`'s rule.
#[test]
fn only_the_converted_declaration_is_answered_here() {
    let converted = plx_playback_contract::feed::DG_LOAD_A_CONVERTED_AC3;
    assert_eq!(converted_declaration_mismatch(converted, 4), Some(false));
    assert_eq!(converted_declaration_mismatch(converted, 2), Some(true));
    for declared in [0, 1, 2, 3, 4, 5] {
        assert_eq!(converted_declaration_mismatch(declared, 4), None, "declared {declared}");
    }
}

#[test]
fn surround_becomes_5_1_at_640_and_the_rest_stereo_at_256() {
    for (channels, want_channels, want_rate) in [(0, 2, 256_000), (1, 2, 256_000), (2, 2, 256_000), (3, 6, 640_000), (6, 6, 640_000), (8, 6, 640_000)] {
        let t = Ac3Target::for_source(channels, 48_000);
        assert_eq!((t.channels, t.bit_rate), (want_channels, want_rate), "{channels} channels");
    }
    assert_eq!(Ac3Target::for_source(8, 48_000).layout_name(), "5.1");
    assert_eq!(Ac3Target::for_source(2, 48_000).layout_name(), "stereo");
}

#[test]
fn ac3_rates_pass_through_and_the_others_resample() {
    for (source, want) in [(48_000, 48_000), (44_100, 44_100), (32_000, 32_000), (88_200, 44_100), (176_400, 44_100),
        (96_000, 48_000), (192_000, 48_000), (24_000, 48_000), (22_050, 48_000), (0, 48_000)] {
        assert_eq!(Ac3Target::for_source(2, source).sample_rate, want, "{source} Hz");
    }
}

#[test]
fn the_queue_hands_out_whole_frames_in_order() {
    let mut q = SampleQueue::new(2);
    let left: Vec<f32> = (0..1000).map(|i| i as f32).collect();
    let right: Vec<f32> = (0..1000).map(|i| -(i as f32)).collect();
    q.push(&[&left, &right], 1000);
    let (mut a, mut b) = (vec![0.0; 1536], vec![0.0; 1536]);
    assert!(!q.pop_into(1536, &mut [&mut a, &mut b]), "1000 samples are not a frame");
    q.push(&[&left, &right], 1000);
    assert!(q.pop_into(1536, &mut [&mut a, &mut b]));
    assert_eq!((a[0], a[999], a[1000], a[1535]), (0.0, 999.0, 0.0, 535.0));
    assert_eq!((b[999], b[1535]), (-999.0, -535.0));
    assert_eq!(q.len(), 2000 - 1536, "the rest stays queued");
    q.clear();
    assert_eq!(q.len(), 0);
}

#[test]
fn the_frame_clock_is_the_anchor_plus_the_samples_encoded() {
    assert_eq!(ac3_pts_ns(5_000_000_000, 0, 48_000), 5_000_000_000);
    assert_eq!(ac3_pts_ns(5_000_000_000, 1536, 48_000), 5_032_000_000);
    assert_eq!(ac3_pts_ns(0, 1536, 44_100), 34_829_931);
    assert_eq!(ac3_pts_ns(7, 1536, 0), 7, "a rate of 0 cannot place anything");
}

/// How far a frame sits from the clock: after 1536 samples at 48 kHz the next one is due at
/// 32 ms; a frame there is on it, one 500 ms later is that far late, one earlier is negative.
#[test]
fn a_frame_off_the_clock_is_measured_from_the_samples_placed() {
    assert_eq!(clock_drift_ns(1_000_000_000, 1536, 48_000, 1_032_000_000), 0);
    assert_eq!(clock_drift_ns(1_000_000_000, 1536, 48_000, 1_532_000_000), 500_000_000);
    assert_eq!(clock_drift_ns(1_000_000_000, 1536, 48_000, 1_022_000_000), -10_000_000);
}

/// A multichannel FLAC under "Convert audio: on the TV" is declared AC3, so the PCM decoder must not
/// claim it (it refused: "the Load declared no PCM for a flac track"); at 1x with the setting off, or
/// for a track the converter does not take, the app decoders stay as they were.
#[test]
fn a_converted_track_is_not_also_claimed_by_the_app_pcm_decoders() {
    for name in ["flac", "alac", "pcm_s16le", "pcm_s24be"] {
        assert!(app_decodes_with(false, name), "{name} is the app's PCM decoder when not converting");
        assert!(!app_decodes_with(true, name), "{name} is the converter's while converting");
    }
    // TrueHD is an app decode too (a lossy row, behind its gate), and the converter's while converting.
    assert!(app_decodes_with(false, "truehd"));
    assert!(!app_decodes_with(true, "truehd"));
}

#[test]
fn the_codecs_the_pipeline_takes_whole_are_never_converted() {
    for codec in ["aac", "ac3", "eac3"] {
        assert!(fed_natively(codec), "{codec}");
    }
    // DTS is the pipeline's own on a set that takes the track, but a Load that declared AC3 for it
    // (a refused open, or a set with no DTS row) is converted: the bytes must match the declaration.
    for codec in ["dts", "truehd", "mlp", "flac", "alac", "opus", "vorbis", "pcm_s16le", "pcm_s24le", "pcm_bluray"] {
        assert!(!fed_natively(codec), "{codec}");
    }
}

// ---- the bundled FFmpeg --------------------------------------------------------------------------

/// One AC3 frame's header, read with ATSC A/52 §5.3's field widths.
#[derive(Debug, PartialEq, Eq)]
struct Ac3Header {
    sample_rate: u32,
    bit_rate_kbps: u32,
    /// Full-bandwidth channels plus the LFE: 2 for stereo, 6 for 5.1.
    channels: u32,
    frame_bytes: usize,
}

fn parse_ac3(frame: &[u8]) -> Ac3Header {
    assert!(frame.len() >= 8, "an AC3 frame is longer than its header");
    assert_eq!(&frame[..2], &[0x0B, 0x77], "AC3 sync word");
    let fscod = frame[4] >> 6;
    let frmsizecod = (frame[4] & 0x3F) as usize;
    let sample_rate = [48_000, 44_100, 32_000][fscod as usize];
    const KBPS: [u32; 19] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640];
    let bit_rate_kbps = KBPS[frmsizecod / 2];
    // Words per frame (A/52 table 5.18), as bytes.
    let frame_bytes = match fscod {
        0 => bit_rate_kbps as usize * 4,
        1 => (bit_rate_kbps as usize * 320 / 147 + (frmsizecod & 1)) * 2,
        _ => bit_rate_kbps as usize * 6,
    };
    // bsid(5) bsmod(3) then acmod(3); the cmixlev/surmixlev/dsurmod fields that may sit before
    // lfeon depend on acmod.
    let bits = u32::from_be_bytes([frame[5], frame[6], frame[7], 0]);
    let acmod = (bits >> 21) & 0x7;
    let mut pos = 11u32;
    if acmod & 1 != 0 && acmod != 1 {
        pos += 2;
    }
    if acmod & 4 != 0 {
        pos += 2;
    }
    if acmod == 2 {
        pos += 2;
    }
    let lfeon = (bits >> (31 - pos)) & 1;
    let full = [2, 1, 2, 3, 3, 4, 4, 5][acmod as usize];
    Ac3Header { sample_rate, bit_rate_kbps, channels: full + lfeon, frame_bytes }
}

#[test]
fn the_ac3_header_reader_reads_a_known_frame() {
    // 48 kHz, 640 kb/s (fscod 0, frmsizecod 36), bsid 8, bsmod 0, then acmod 7 (3/2) with its
    // two 2-bit mix levels, and lfeon 1 in the last bit of the seventh byte.
    let f = [0x0B, 0x77, 0, 0, 0x24, 0x40, 0b1110_0001, 0x00];
    let h = parse_ac3(&f);
    assert_eq!((h.sample_rate, h.bit_rate_kbps, h.channels, h.frame_bytes), (48_000, 640, 6, 2560));
}

/// Whether a command line tool runs at all. A missing tool is a skip, never a failure.
fn tool_present(name: &str) -> bool {
    std::process::Command::new(name)
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Write `seconds` of a sine as `codec` at `rate` with `channels` into a Matroska file.
fn write_fixture(dir: &std::path::Path, codec: &str, rate: u32, channels: u32, seconds: u32) -> std::path::PathBuf {
    let out = dir.join(format!("{codec}-{channels}ch-{rate}.mkv"));
    let status = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y"])
        .args(["-f", "lavfi", "-i", &format!("sine=frequency=440:sample_rate={rate}:duration={seconds}")])
        .args(["-ac", &channels.to_string(), "-c:a", codec, "-strict", "-2"])
        .arg(&out)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg could not write the {codec} fixture");
    out
}

/// Run every packet of the file's first audio stream through a converter: the frames, and the
/// converter's own label.
unsafe fn convert_file(path: &std::path::Path) -> (Vec<(i64, Vec<u8>)>, String) {
    let c = CString::new(path.to_str().unwrap()).unwrap();
    let mut fmt = std::ptr::null_mut();
    assert!(avformat_open_input(&mut fmt, c.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut()) >= 0);
    assert!(avformat_find_stream_info(fmt, std::ptr::null_mut()) >= 0);
    let ai = av_find_best_stream(fmt, AVMEDIA_TYPE_AUDIO, -1, -1, std::ptr::null_mut(), 0);
    assert!(ai >= 0, "the fixture has an audio stream");
    let st = *(*fmt).streams.add(ai as usize);
    let mut conv = AudioConverter::open(stream_codecpar(st), stream_time_base(st)).expect("a converter for the fixture");
    let pkt = av_packet_alloc();
    let mut out = Vec::new();
    while av_read_frame(fmt, pkt) >= 0 {
        if (*pkt).stream_index == ai {
            out.extend(conv.decode(pkt));
        }
        av_packet_unref(pkt);
    }
    av_packet_free(&mut { pkt });
    avformat_close_input(&mut fmt);
    let label = conv.label().to_string();
    (out, label)
}

fn assert_ac3_stream(frames: &[(i64, Vec<u8>)], want: Ac3Header, seconds: u32, what: &str) {
    let per_frame_ns = 1536 * 1_000_000_000 / i64::from(want.sample_rate);
    let expected = i64::from(seconds) * 1_000_000_000 / per_frame_ns;
    let n = frames.len() as i64;
    assert!(n >= expected - 2 && n <= expected + 1, "{what}: {n} frames for {seconds} s, want about {expected}");
    for (i, (pts, bytes)) in frames.iter().enumerate() {
        let h = parse_ac3(bytes);
        assert_eq!(h, Ac3Header { frame_bytes: bytes.len(), ..want }, "{what}: frame {i}'s header");
        if i > 0 {
            let step = pts - frames[i - 1].0;
            assert!((step - per_frame_ns).abs() <= 1, "{what}: frame {i} is {step} ns after the one before");
        }
    }
    // Within one Opus pre-skip of 0 (FLAC, TrueHD and PCM start exactly there).
    assert!(frames[0].0.abs() < 10_000_000, "{what}: the first frame is at {} ns, not the start", frames[0].0);
}

#[test]
#[ignore = "requires the bundled host FFmpeg and the ffmpeg command line; run make check-ffmpeg"]
fn every_converted_codec_comes_out_as_the_ac3_its_source_calls_for() {
    if !tool_present("ffmpeg") {
        eprintln!("SKIP: no ffmpeg command line tool to write the fixtures with");
        return;
    }
    let _g = plx_base::testlock::serial();
    let _ffmpeg = plx_media_codecs::host_test_support::bind_host_ffmpeg();
    let dir = std::env::temp_dir().join(format!("plx-audio-convert-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ac3 = |sample_rate, bit_rate_kbps, channels| Ac3Header { sample_rate, bit_rate_kbps, channels, frame_bytes: 0 };
    for (codec, rate, channels, want) in [
        // The CLI's TrueHD encoder stops at 5.1; 7.1 is graded through FLAC and PCM below.
        ("truehd", 48_000, 6, ac3(48_000, 640, 6)),
        ("truehd", 96_000, 2, ac3(48_000, 256, 2)),
        ("flac", 48_000, 8, ac3(48_000, 640, 6)),
        ("flac", 96_000, 2, ac3(48_000, 256, 2)),
        ("flac", 44_100, 6, ac3(44_100, 640, 6)),
        ("alac", 44_100, 2, ac3(44_100, 256, 2)),
        ("libopus", 48_000, 6, ac3(48_000, 640, 6)),
        ("vorbis", 48_000, 2, ac3(48_000, 256, 2)),
        ("pcm_s24le", 48_000, 8, ac3(48_000, 640, 6)),
        ("pcm_s16le", 88_200, 1, ac3(44_100, 256, 2)),
    ] {
        let path = write_fixture(&dir, codec, rate, channels, 3);
        let (frames, label) = unsafe { convert_file(&path) };
        let what = format!("{codec} {channels}ch {rate} Hz ({label})");
        assert_ac3_stream(&frames, want, 3, &what);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "requires the bundled host FFmpeg and the ffmpeg command line; run make check-ffmpeg"]
fn a_reset_reanchors_the_clock_on_the_next_frame() {
    if !tool_present("ffmpeg") {
        eprintln!("SKIP: no ffmpeg command line tool to write the fixture with");
        return;
    }
    let _g = plx_base::testlock::serial();
    let _ffmpeg = plx_media_codecs::host_test_support::bind_host_ffmpeg();
    let dir = std::env::temp_dir().join(format!("plx-audio-reset-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_fixture(&dir, "flac", 48_000, 2, 6);
    unsafe {
        let c = CString::new(path.to_str().unwrap()).unwrap();
        let mut fmt = std::ptr::null_mut();
        assert!(avformat_open_input(&mut fmt, c.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut()) >= 0);
        assert!(avformat_find_stream_info(fmt, std::ptr::null_mut()) >= 0);
        let st = *(*fmt).streams;
        let mut conv = AudioConverter::open(stream_codecpar(st), stream_time_base(st)).unwrap();
        let pkt = av_packet_alloc();
        let mut out = Vec::new();
        // One second in, then a jump to four seconds: the packets between are read and never
        // given to the converter, which is what a seek looks like from its side (the fixture has
        // no index for `av_seek_frame` to land with).
        while out.len() < 30 && av_read_frame(fmt, pkt) >= 0 {
            out.extend(conv.decode(pkt));
            av_packet_unref(pkt);
        }
        conv.reset();
        let tb = stream_time_base(st);
        let mut after = Vec::new();
        while after.is_empty() && av_read_frame(fmt, pkt) >= 0 {
            if av_rescale_q((*pkt).pts, tb, NS_TB) >= 4_000_000_000 {
                after.extend(conv.decode(pkt));
            }
            av_packet_unref(pkt);
        }
        av_packet_free(&mut { pkt });
        avformat_close_input(&mut fmt);
        let first = after.first().expect("frames after the seek").0;
        assert!((3_900_000_000..=4_100_000_000).contains(&first), "the first frame after the seek is at {first} ns");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A gap in the source (packets the decoder never sees: a hole in the file's timestamps, a packet
/// it refused) re-anchors the clock on the frame after it, so the AC3 lands where the source does
/// instead of running early by the gap for the rest of the play.
#[test]
#[ignore = "requires the bundled host FFmpeg and the ffmpeg command line; run make check-ffmpeg"]
fn a_gap_in_the_source_reanchors_the_clock() {
    if !tool_present("ffmpeg") {
        eprintln!("SKIP: no ffmpeg command line tool to write the fixture with");
        return;
    }
    let _g = plx_base::testlock::serial();
    let _ffmpeg = plx_media_codecs::host_test_support::bind_host_ffmpeg();
    let dir = std::env::temp_dir().join(format!("plx-audio-gap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_fixture(&dir, "flac", 48_000, 2, 6);
    let (gap_from, gap_to) = (2_000_000_000, 2_500_000_000);
    let (frames, resumed) = unsafe {
        let c = CString::new(path.to_str().unwrap()).unwrap();
        let mut fmt = std::ptr::null_mut();
        assert!(avformat_open_input(&mut fmt, c.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut()) >= 0);
        assert!(avformat_find_stream_info(fmt, std::ptr::null_mut()) >= 0);
        let st = *(*fmt).streams;
        let tb = stream_time_base(st);
        let mut conv = AudioConverter::open(stream_codecpar(st), tb).unwrap();
        let pkt = av_packet_alloc();
        let (mut out, mut resumed) = (Vec::new(), None);
        while av_read_frame(fmt, pkt) >= 0 {
            let at = av_rescale_q((*pkt).pts, tb, NS_TB);
            if !(gap_from..gap_to).contains(&at) {
                resumed = resumed.or((at >= gap_to).then_some(at));
                out.extend(conv.decode(pkt));
            }
            av_packet_unref(pkt);
        }
        av_packet_free(&mut { pkt });
        avformat_close_input(&mut fmt);
        (out, resumed.expect("packets after the gap"))
    };
    let per_frame_ns = 1536 * 1_000_000_000 / 48_000;
    let jump = frames.windows(2).position(|w| w[1].0 - w[0].0 != per_frame_ns).expect("a jump at the gap");
    let (before, after) = (frames[jump].0, frames[jump + 1].0);
    assert!(before < gap_from && after == resumed, "the frames around the gap are at {before} and {after} ns, the source resumes at {resumed}");
    assert!(frames[jump + 1..].windows(2).all(|w| w[1].0 - w[0].0 == per_frame_ns), "one clock after the gap");
    let last = frames.last().unwrap().0;
    assert!(last > 6_000_000_000 - 2 * per_frame_ns, "the last frame is at {last} ns, where the source ends");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An open of a 7.1 TrueHD track under `plan`, with nothing for the app's PCM path.
fn truehd_open(plan: plx_playback_contract::feed::ReceiverAudioPlan) -> crate::open::PhysicalOpen {
    crate::open::PhysicalOpen {
        asked_carried_ordinal: None,
        wanted_carried_ordinal: None,
        origin: plx_net::net::origin::Origin::new(plx_net::net::origin::Scheme::Http, "127.0.0.1", 8096),
        path: "/Videos/1/stream.mkv".into(),
        sink_open: crate::SessionOpen {
            start: plx_playback_contract::packet_sink::Timestamp(0),
            rate_permille: crate::shared::RATE_NORMAL,
            video: None,
            audio: Some(crate::RouteAudio {
                kind: if plan.is_passthrough() {
                    crate::RouteAudioKind::Iec61937(plan)
                } else {
                    crate::RouteAudioKind::Codec("truehd".into())
                },
                codec: "truehd".into(),
                channels: 8,
                atmos: true,
                pcm_is_lossy: false,
            }),
            hints: crate::OpenHints {
                app_id: plx_base::paths::app_id().to_string(),
                with_fps: true,
                suppress_dv_node: false,
                start_paused: false,
                seek_preroll: false,
                no_audio: false,
                is_sample: false,
                force_direct_play: false,
                envelope_override: None,
                original_dv: Default::default(),
            },
        },
        audio_converts_on_tv: false,
        duration_hint_ns: 0,
        original_dv: crate::open::OriginalDvFacts { present: false, profile: 0, bl_compat: 0, el_present: false },
        session: None,
        hls_abr: None,
        auto_original: None,
    }
}

/// Receiver passthrough keeps the track whole: with Convert audio on the TV, the Load converts
/// TrueHD on a Standard plan at 1x, and never under a high-bitrate eARC plan or off 1x.
#[test]
fn receiver_passthrough_is_never_converted() {
    use plx_playback_contract::feed::ReceiverAudioPlan;
    /// Puts the conversion globals back however the test ends.
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            plx_os::devcaps::set_tv_audio_conversion(false);
            plx_os::devcaps::set_tv_audio_converter(false);
            super::set_convert_audio(false);
        }
    }
    let _serial = plx_base::testlock::serial();
    let _reset = Reset;
    plx_os::devcaps::set_tv_audio_converter(true);
    plx_os::devcaps::set_tv_audio_conversion(true);
    let normal = crate::shared::RATE_NORMAL;
    let converts = |rate, plan| super::converts_load(rate, &truehd_open(plan));
    assert!(converts(normal, ReceiverAudioPlan::Standard));
    assert!(!converts(normal * 2, ReceiverAudioPlan::Standard), "off 1x the speed decoder feeds PCM");
    assert!(!converts(normal, ReceiverAudioPlan::HbrTrueHd { output: "external_arc".into() }));
}

/// The sink is opened for the AC3 the app makes, whatever the track was.
#[test]
fn a_converted_open_declares_plain_ac3() {
    let mut open = truehd_open(plx_playback_contract::feed::ReceiverAudioPlan::Standard).sink_open;
    super::declare_converted(&mut open);
    let audio = open.audio.expect("the track");
    assert_eq!(audio.codec, "ac3");
    assert!(matches!(&audio.kind, crate::RouteAudioKind::Codec(c) if c == "ac3"));
    assert!(!audio.atmos, "the encoder carries no Atmos");
}

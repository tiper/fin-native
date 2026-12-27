//! The actual master -> media cursor, with playlist responses in memory: no native codec or wire.
use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;

const MASTER: &str = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000\nmedia.m3u8\n";
const LIVE_ENTRY: &str = "/start.m3u8?path=%2Flivetv%2Fsessions%2F9b9fe727-0000-46db-b94c-ef512e3e61d2&X-Plex-Token=fixture";
const LIBRARY_ENTRY: &str = "/start.m3u8?path=%2Flibrary%2Fmetadata%2F5&X-Plex-Token=fixture";

struct Playlists {
    replies: VecDeque<(&'static str, String)>,
    body: VecDeque<u8>,
    size: i64,
}

impl RangeReader for Playlists {
    fn reopen_until(&mut self, url: &str, _: Option<std::time::Instant>,
        _: &mut dyn plx_base::checkpoint::Checkpoint) -> Result<(), range_io::OpenErr> {
        let (path, text) = self.replies.pop_front().expect("unexpected playlist request");
        assert!(url.split('?').next().unwrap().ends_with(&format!("/{path}")), "{url}");
        self.size = text.len() as i64;
        self.body = text.into_bytes().into();
        Ok(())
    }
    fn read_until(&mut self, dst: &mut [u8], _: Option<std::time::Instant>,
        _: &mut dyn plx_base::checkpoint::Checkpoint) -> c_int {
        let n = dst.len().min(self.body.len());
        for byte in &mut dst[..n] { *byte = self.body.pop_front().unwrap(); }
        n as c_int
    }
    fn size(&self) -> i64 { self.size }
    fn status(&self) -> c_int { 200 }
    fn body_complete(&self) -> bool { self.body.is_empty() }
    fn body_failure(&self) -> Option<range_io::BodyFailure> { None }
    fn note_reopen_unsent(&mut self, _: i64) {}
    fn body_receipt(&mut self) -> plx_net::stream::BodyReceipt {
        plx_net::stream::BodyReceipt { ahead: self.body.len() as i64, finished: true, stepped: false }
    }
    fn drain_available(&mut self, _: &mut [u8]) -> c_int { unreachable!() }
    fn seek(&mut self, _: i64) -> bool { unreachable!() }
    fn abort(&self) { unreachable!() }
}

struct NoDial;
impl RangeFactory for NoDial {
    fn reserve_open(&self) -> Result<range_io::OpenReservation, range_io::OpenErr> { unreachable!() }
    fn open_reserved(&self, _: &str, _: i64, _: range_io::OpenReservation)
        -> Result<Box<dyn RangeReader>, range_io::OpenErr> { unreachable!() }
    fn open_reserved_on_origin(&self, _: &str, _: &Origin, _: range_io::OpenReservation,
        _: Option<std::time::Instant>, _: &mut dyn plx_base::checkpoint::Checkpoint)
        -> Result<Box<dyn RangeReader>, range_io::OpenErr> { unreachable!() }
}

#[derive(Default)]
struct Observer { durations: Mutex<Vec<i64>> }
impl DemuxObserver for Observer {
    fn attempt(&self) -> plx_playback_contract::AttemptId { plx_playback_contract::AttemptId::new(0, 0) }
    fn playpos_ns(&self) -> Option<i64> { Some(0) }
    fn caption_retention(&self) -> Option<plx_playback_contract::subtitle::CaptionRetention> { None }
    fn hold_epoch(&self) -> Option<u64> { Some(0) }
    fn rebuffering(&self) -> Option<bool> { Some(false) }
    fn audio_expected(&self) -> Option<bool> { Some(true) }
    fn duration_ns(&self) -> Option<i64> { Some(0) }
    fn declared_video_code(&self) -> Option<u8> { Some(0) }
    fn declared_audio_code(&self) -> Option<u8> { Some(0) }
    fn paused(&self) -> Option<bool> { Some(false) }
    fn pause_clock(&self) -> Option<plx_playback_contract::demux::PauseClock> { None }
    fn hls_buffer_ms(&self) -> Option<Option<i64>> { Some(None) }
    fn hls_buffer_clocks(&self) -> Option<HlsBufferClocks> { None }
    fn remaining_playback_ms(&self) -> Option<i64> { Some(0) }
    fn user_sequence(&self) -> Option<u64> { Some(0) }
    fn with_active(&self, f: &mut dyn FnMut()) -> bool { f(); true }
    fn publish(&self, effect: DemuxCallbackEffect) -> bool {
        if let DemuxCallbackEffect::DurationNs(ns) = effect { self.durations.lock().unwrap().push(ns); }
        true
    }
}

fn media(count: u64, kind: &str, end_list: bool) -> String {
    let mut text = format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:0\n{kind}");
    for n in 0..count { text.push_str(&format!("#EXTINF:1,\n{n}.ts\n")); }
    if end_list { text.push_str("#EXT-X-ENDLIST\n"); }
    text
}

fn net(replies: Vec<(&'static str, String)>, observer: Arc<Observer>) -> HlsNet {
    HlsNet {
        hs: std::ptr::null_mut(),
        curl: Some(Box::new(Playlists { replies: replies.into(), body: VecDeque::new(), size: 0 })),
        range: Arc::new(NoDial),
        credential_gate: |_, _, _| true,
        observer,
        carry: None,
    }
}

fn open(aq: &mut AuQueue, net: &mut HlsNet, path: &str) -> HlsCursor {
    hls_cursor_open(&Origin::parse("https://192.0.2.10:32400").unwrap(),
        path, aq, net, true, None).unwrap()
}

#[test]
fn a_master_live_playlist_starts_and_reopens_at_the_edge_without_publishing_duration() {
    let observer = Arc::new(Observer::default());
    let mut net = net(vec![
        ("start.m3u8", MASTER.into()), ("media.m3u8", media(12, "", false)),
        ("media.m3u8", media(13, "", false)),
        ("start.m3u8", MASTER.into()), ("media.m3u8", media(20, "", false)),
    ], observer.clone());
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    assert_eq!(cursor.declared_bps, 1_000_000);
    for sequence in 9..13 {
        assert_eq!(hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().unwrap().sequence,
            sequence, "initial open must start three seconds behind the edge, then follow growth");
    }
    assert!(cursor.live);
    assert!(net.carry.is_none(), "transcodes do not inherit a tuner's segment state");
    let mut reopened = open(&mut aq, &mut net, LIVE_ENTRY);
    assert_eq!(hls_cursor_next(&mut reopened, &mut *aq, &mut net, None).unwrap().unwrap().sequence, 17);
    assert!(observer.durations.lock().unwrap().is_empty(), "playlist growth is no content duration");
    crate::aq::aq_destroy(&mut *aq);
}

#[test]
fn library_playlists_keep_their_start_offset_and_duration_even_while_growing() {
    for (kind, end_list) in [("", true), ("#EXT-X-PLAYLIST-TYPE:EVENT\n", true),
        ("#EXT-X-PLAYLIST-TYPE:VOD\n", true), ("#EXT-X-PLAYLIST-TYPE:VOD\n", false),
        ("", false)] {
        let observer = Arc::new(Observer::default());
        let text = media(12, &format!("{kind}#EXT-X-START:TIME-OFFSET=2\n"), end_list);
        let mut net = net(vec![("start.m3u8", MASTER.into()), ("media.m3u8", text)], observer.clone());
        let mut aq = crate::aq::aq_new(1024);
        let mut cursor = open(&mut aq, &mut net, LIBRARY_ENTRY);
        assert_eq!(hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().unwrap().sequence, 2);
        assert!(!cursor.live);
        assert_eq!(*observer.durations.lock().unwrap(), [12_000_000_000]);
        crate::aq::aq_destroy(&mut *aq);
    }
}

#[test]
fn an_open_event_playlist_uses_the_live_edge() {
    let observer = Arc::new(Observer::default());
    let mut net = net(vec![("start.m3u8", MASTER.into()),
        ("media.m3u8", media(12, "#EXT-X-PLAYLIST-TYPE:EVENT\n", false))], observer.clone());
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    assert_eq!(hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().unwrap().sequence, 9);
    assert!(cursor.live);
    assert!(observer.durations.lock().unwrap().is_empty());
    crate::aq::aq_destroy(&mut *aq);
}

#[test]
fn a_live_source_is_named_by_the_transcoder_path_not_by_growth() {
    for live in [LIVE_ENTRY,
        "/start.m3u8?path=/livetv/sessions/9b9fe727-0000-46db-b94c-ef512e3e61d2&X-Plex-Token=fixture"] {
        assert!(is_live_session_source(live), "{live}");
    }
    for library in ["/start.m3u8?path=%2Flibrary%2Fmetadata%2F5&X-Plex-Token=t",
        "/start.m3u8?X-Plex-Token=t", "/start.m3u8", "/start.m3u8?subpath=%2Flivetv%2Fsessions%2Fx"] {
        assert!(!is_live_session_source(library), "{library}");
    }
}

fn decoded_segment() -> HlsSegmentOutput {
    HlsSegmentOutput {
        aus: Vec::new(),
        transfer: SegmentTransfer { bytes: 0, active_us: 1, total_us: 1, audio_expected: false },
        video_width: 1920, video_height: 1080, audio_rate_hz: 0, video_tail_ns: 0, audio_tail_ns: None,
        video_pts_dropped: 0,
    }
}

#[test]
fn a_live_cursor_skips_unprimed_segments_then_starts_and_keeps_later_failures_strict() {
    let mut net = net(vec![("start.m3u8", MASTER.into()),
        ("media.m3u8", media(12, "", false)), ("media.m3u8", media(13, "", false))],
        Arc::new(Observer::default()));
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    let mut read = Vec::new();
    let result = hls_read_active_with(&mut cursor, &mut net, &mut Default::default(),
        &mut None, &mut *aq, None, |segment, _, _, _, _| {
            read.push(segment.sequence);
            match segment.sequence {
                s if s <= 9 => Err(HlsExit::Failed("HLS segment has invalid video dimensions")),
                10 => Err(HlsExit::Failed("HLS segment does not begin with an IDR")),
                _ => Ok(decoded_segment()),
            }
        });
    let started = result.expect("skip to the first decodable segment").unwrap();
    assert_eq!(read, [9, 8, 7, 6, 5, 4, 10, 11]);
    assert_eq!(started.0.sequence, 11);
    let later = hls_read_active_with(&mut cursor, &mut net, &mut Default::default(),
        &mut None, &mut *aq, None, |_, _, _, _, _| {
            Err(HlsExit::Failed("HLS segment does not begin with an IDR"))
        });
    assert!(matches!(later, Err(HlsExit::Failed("HLS segment does not begin with an IDR"))));
    crate::aq::aq_destroy(&mut *aq);
}

#[test]
fn a_fresh_tuner_cut_primes_on_its_first_valid_idr_and_discards_earlier_audio() {
    let mut start = LiveCutStart::for_tuner_segment(true, false).unwrap();
    assert!(LiveCutStart::for_tuner_segment(true, true).is_none(), "carried cuts already have a decoder anchor");
    assert!(LiveCutStart::for_tuner_segment(false, false).is_none(), "independent/VOD segments stay strict");
    assert!(!start.audio(Some(90)), "audio before video priming is discarded");

    let mut params = H264ParamSets::default();
    let mut out = Vec::new();
    let mut clock = crate::hls::SegmentTimeline::default()
        .begin(std::time::Duration::from_secs(1)).unwrap();
    clock.share_origin();
    let non_idr = [0, 0, 1, 0x41, 4];
    let key = ts_h264_access_unit(&non_idr, &mut params, &mut out).unwrap();
    assert!(!key);
    let first_video = clock.normalize_video(10_000_000_000);
    assert!(!start.video(key, 100), "leading non-IDR access units are not fed");
    assert!(!start.primed());
    let first_audio = clock.normalize_audio(9_980_000_000);
    assert_eq!(first_audio.0, 0, "a discarded audio packet timed before the cut's origin sits on the cut");

    let idr = [0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3];
    let key = ts_h264_access_unit(&idr, &mut params, &mut out).unwrap();
    assert!(key, "the existing parser requires a real IDR and valid SPS/PPS");
    let idr_at = clock.normalize_video(10_500_000_000);
    assert!(start.video(key, 200));
    assert_eq!(first_video.0, 0);
    assert_eq!(idr_at.0, 500, "the discarded prefix is not rebased into free playable buffer");
    assert_eq!(clock.end().0 - idr_at.0, 500, "only the portion after the IDR contributes reserve");
    assert!(start.primed());
    assert!(!start.audio(Some(199)), "late packet order cannot leak pre-IDR audio");
    assert!(start.audio(Some(200)));
    assert!(start.audio(Some(220)));
    assert!(start.video(false, 240), "later pictures belong to the now-primed stream");
}

#[test]
fn a_fresh_tuner_cut_without_an_idr_remains_unprimed_and_uses_the_existing_error() {
    let mut start = LiveCutStart::for_tuner_segment(true, false).unwrap();
    let mut params = H264ParamSets::default();
    let mut out = Vec::new();
    for pts in [100, 140, 180] {
        let key = ts_h264_access_unit(&[0, 0, 1, 0x41, 4], &mut params, &mut out).unwrap();
        assert!(!key);
        assert!(!start.video(key, pts));
    }
    assert!(!start.primed(), "a segment without a valid IDR cannot start playback");
}

#[test]
fn a_library_cursor_still_refuses_an_unprimed_first_segment() {
    for error in ["HLS segment has invalid video dimensions", "HLS segment does not begin with an IDR"] {
        let mut net = net(vec![("start.m3u8", MASTER.into()), ("media.m3u8", media(12, "", true))],
            Arc::new(Observer::default()));
        let mut aq = crate::aq::aq_new(1024);
        let mut cursor = open(&mut aq, &mut net, LIBRARY_ENTRY);
        let mut reads = 0;
        let result = hls_read_active_with(&mut cursor, &mut net, &mut Default::default(),
            &mut None, &mut *aq, None, |_, _, _, _, _| { reads += 1; Err(HlsExit::Failed(error)) });
        assert!(matches!(result, Err(HlsExit::Failed(e)) if e == error));
        assert_eq!(reads, 1);
        crate::aq::aq_destroy(&mut *aq);
    }
}

#[test]
fn live_start_skipping_is_bounded_and_does_not_hide_other_failures() {
    for (error, expected_reads) in [("HLS segment does not begin with an IDR", 11),
        ("HLS segment has invalid video dimensions", 11), ("HLS segment audio is not AAC", 1)] {
        let mut net = net(vec![("start.m3u8", MASTER.into()),
            ("media.m3u8", media(12, "", false)), ("media.m3u8", media(20, "", false))],
            Arc::new(Observer::default()));
        let mut aq = crate::aq::aq_new(1024);
        let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
        let mut reads = 0;
        let result = hls_read_active_with(&mut cursor, &mut net, &mut Default::default(),
            &mut None, &mut *aq, None, |_, _, _, _, _| { reads += 1; Err(HlsExit::Failed(error)) });
        assert!(matches!(result, Err(HlsExit::Failed(e)) if e == error));
        assert_eq!(reads, expected_reads, "{error}");
        crate::aq::aq_destroy(&mut *aq);
    }
}

#[test]
fn carried_live_state_keeps_segment_failures_strict() {
    let mut net = net(vec![("start.m3u8", media(12, "", false)),
        ("start.m3u8", media(12, "", false))], Arc::new(Observer::default()));
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    let segment = hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().unwrap();
    net.carry = Some(SegmentCarry { scope: carry_scope(&segment).to_owned(),
        raster: (1920, 1080), ..Default::default() });
    assert!(!cursor.skip_live_start(&segment, &net, &HlsExit::Failed(HLS_MISSING_IDR)));
    assert_eq!(cursor.live_start_skips, LiveStartSkipBudget::for_live(true));
    crate::aq::aq_destroy(&mut *aq);
}

/// **A live playlist that stops advancing fails the read instead of freezing the picture.** The
/// maintainer's webOS 4.5 run (PR #993): a Threadfin channel's playlist kept answering with the
/// same segments and no end marker from 4:19 on; the reader re-read it 53 times and would have
/// kept going, the picture frozen and nothing said. Past the stall limit the read fails with
/// [`HLS_LIVE_STALLED`], which is named to the player as a stall and reads out: the recording has no
/// input, so it is not converted ([`a_stalled_live_read_is_named_before_its_failure_flag`]).
#[test]
fn a_live_playlist_that_stops_advancing_fails_the_read_instead_of_polling_forever() {
    let mut net = net(vec![("start.m3u8", MASTER.into()), ("media.m3u8", media(12, "", false))],
        Arc::new(Observer::default()));
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    for sequence in 9..12 {
        assert_eq!(hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().unwrap().sequence, sequence);
    }
    // The playlist answers unchanged from here on; the clock says it has for longer than the limit.
    let unchanged = (0..4).map(|_| ("media.m3u8", media(12, "", false)));
    net.curl = Some(Box::new(Playlists { replies: unchanged.collect(), body: VecDeque::new(), size: 0 }));
    cursor.live_unchanged_since = Some(std::time::Instant::now()
        - live_stall_limit(cursor.target_duration_secs) - std::time::Duration::from_secs(1));
    let read = hls_cursor_next(&mut cursor, &mut *aq, &mut net, None);
    assert!(matches!(read, Err(HlsExit::Failed(HLS_LIVE_STALLED))), "{read:?}");
    let timeline = crate::hls::SegmentTimeline::default();
    let n_clock = timeline.begin(std::time::Duration::from_secs(2)).unwrap();
    let lookahead = unsafe { hls_prefetch_same_encoder(
        &mut cursor, &mut *aq, &mut net, "aac", timeline, n_clock, None,
    ) };
    assert!(matches!(lookahead, Err(HlsExit::Failed(HLS_LIVE_STALLED))),
        "fixed HLS lookahead must pass the terminal stall to recovery");
    crate::aq::aq_destroy(&mut *aq);
}

/// **A 30 s gap in the recording's input is waited out on the same session.** The maintainer's webOS
/// 4.5 runs (PR #993 review): on two Pluto channels Plex waited 29.8 s and 30.3 s for DVR input and
/// then produced segments again on the same encoder, 14-15 s after the 15 s floor had failed the
/// read. The cursor keeps polling the one playlist it opened (the fake refuses any other request, so
/// a reopen or a second session would panic here), and delivers the segment the gap ended with.
#[test]
fn a_live_playlist_unchanged_for_thirty_seconds_resumes_on_the_same_session() {
    let observer = Arc::new(Observer::default());
    let mut net = net(vec![("start.m3u8", MASTER.into()), ("media.m3u8", media(12, "", false))], observer.clone());
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    for sequence in 9..12 {
        assert_eq!(hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().unwrap().sequence, sequence);
    }
    // Unchanged for 30 s already, unchanged once more, then the recording's input is back.
    net.curl = Some(Box::new(Playlists { replies: vec![("media.m3u8", media(12, "", false)),
        ("media.m3u8", media(13, "", false))].into(), body: VecDeque::new(), size: 0 }));
    cursor.live_unchanged_since = Some(std::time::Instant::now() - std::time::Duration::from_secs(30));
    let read = hls_cursor_next(&mut cursor, &mut *aq, &mut net, None);
    assert_eq!(read.expect("a 30 s gap is not a failure").expect("nor an end").sequence, 12);
    assert_eq!(cursor.live_unchanged_since, None, "growth clears the stall clock");
    assert!(!cursor.ended);
    crate::aq::aq_destroy(&mut *aq);
}

/// **A stall is named before the flag that ends the session**, so the pump reads both from one
/// sample and does not take it for a decode failure (which converts the channel). Every other
/// failure keeps the two flags it had: the transport's once anything was delivered, the open's before.
#[test]
fn a_stalled_live_read_is_named_before_its_failure_flag() {
    let effects = |why, pushed| hls_failure_effects(why, pushed).collect::<Vec<_>>();
    assert!(matches!(effects(HLS_LIVE_STALLED, true)[..], [DemuxEffect::LiveStalled, DemuxEffect::IoFailed]));
    assert!(matches!(effects(HLS_LIVE_STALLED, false)[..],
        [DemuxEffect::LiveStalled, DemuxEffect::FailFault(DemuxFault::HlsFailed)]));
    assert!(matches!(effects(HLS_MISSING_IDR, true)[..], [DemuxEffect::IoFailed]));
    assert!(matches!(effects(H264_IDR_WITHOUT_SPS, false)[..], [DemuxEffect::FailFault(DemuxFault::HlsFailed)]));
}

#[test]
fn the_live_stall_clock_starts_on_the_first_empty_read_and_growth_clears_it() {
    let limit = live_stall_limit(1);
    // Was 15 s and 30 s: the floor is now the provisional 45 s (PR #993 review), and a longer
    // target duration keeps its three-target-durations allowance.
    assert_eq!(limit, std::time::Duration::from_secs(45), "a short target duration keeps the 45 s floor");
    assert_eq!(live_stall_limit(10), std::time::Duration::from_secs(45));
    assert_eq!(live_stall_limit(20), std::time::Duration::from_secs(60), "three target durations past the floor");
    let t0 = std::time::Instant::now();
    let mut since = None;
    assert!(!live_playlist_stalled(&mut since, 0, t0, limit), "the first empty read only starts the clock");
    assert_eq!(since, Some(t0));
    assert!(!live_playlist_stalled(&mut since, 0, t0 + limit, limit), "exactly the limit is still waiting");
    assert!(live_playlist_stalled(&mut since, 0, t0 + limit + std::time::Duration::from_millis(1), limit));
    assert!(!live_playlist_stalled(&mut since, 2, t0 + limit * 2, limit), "a new segment is progress");
    assert_eq!(since, None);
}

/// A cut whose first IDR arrives without its parameter sets (the PPS, or the SPS, was in the
/// part of the recording before the cut) is the same undecodable start as one with no IDR at all:
/// skipped inside the same bounded budget, not the end of the startup read (PR #993 review).
#[test]
fn a_live_start_skips_a_cut_whose_idr_has_no_parameter_sets() {
    let mut params = H264ParamSets::default();
    let mut out = Vec::new();
    let no_sps = ts_h264_access_unit(&[0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3], &mut params, &mut out).unwrap_err();
    let mut params = H264ParamSets::default();
    let no_pps = ts_h264_access_unit(&[0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 3], &mut params, &mut out).unwrap_err();
    assert_ne!(no_sps, no_pps);

    let mut net = net(vec![("start.m3u8", MASTER.into()),
        ("media.m3u8", media(12, "", false)), ("media.m3u8", media(13, "", false))],
        Arc::new(Observer::default()));
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    let mut read = Vec::new();
    let result = hls_read_active_with(&mut cursor, &mut net, &mut Default::default(),
        &mut None, &mut *aq, None, |segment, _, _, _, _| {
            read.push(segment.sequence);
            match segment.sequence {
                s if s <= 9 => Err(HlsExit::Failed(no_pps)),
                10 => Err(HlsExit::Failed(no_sps)),
                _ => Ok(decoded_segment()),
            }
        });
    assert_eq!(result.expect("skip to the first decodable segment").unwrap().0.sequence, 11);
    assert_eq!(read, [9, 8, 7, 6, 5, 4, 10, 11]);
    crate::aq::aq_destroy(&mut *aq);

    // Bounded by the same budget as the other undecodable starts, and a library cursor stays strict.
    for (entry, expected_reads) in [(LIVE_ENTRY, 11), (LIBRARY_ENTRY, 1)] {
        let mut net = self::net(vec![("start.m3u8", MASTER.into()),
            ("media.m3u8", media(12, "", entry == LIBRARY_ENTRY)), ("media.m3u8", media(20, "", false))],
            Arc::new(Observer::default()));
        let mut aq = crate::aq::aq_new(1024);
        let mut cursor = open(&mut aq, &mut net, entry);
        let mut reads = 0;
        let result = hls_read_active_with(&mut cursor, &mut net, &mut Default::default(),
            &mut None, &mut *aq, None, |_, _, _, _, _| { reads += 1; Err(HlsExit::Failed(no_pps)) });
        assert!(matches!(result, Err(HlsExit::Failed(e)) if e == no_pps));
        assert_eq!(reads, expected_reads, "{entry}");
        crate::aq::aq_destroy(&mut *aq);
    }
}

/// A recording that ended with less than the start cushion in its playlist can never grow into
/// it: its ENDLIST bypasses the hold, what it lists is delivered, then the read ends (PR #993
/// review). It used to hold for the cushion on every read and poll for ever.
#[test]
fn an_ended_live_playlist_shorter_than_the_cushion_drains_and_ends() {
    let mut net = net(vec![("start.m3u8", media(2, "", true)), ("start.m3u8", media(2, "", true))],
        Arc::new(Observer::default()));
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    for sequence in 0..2 {
        assert_eq!(hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().unwrap().sequence, sequence);
    }
    assert!(hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().is_none(), "end of stream");
    crate::aq::aq_destroy(&mut *aq);
}

/// The stall rule covers the hold as well: a playlist frozen below the cushion with no end marker
/// fails the read like one frozen after the start, instead of holding for a cushion that never comes.
#[test]
fn a_live_playlist_frozen_below_its_cushion_fails_the_read() {
    let frozen = || ("start.m3u8", media(2, "", false));
    let mut net = net(vec![frozen(), frozen(), frozen(), frozen()], Arc::new(Observer::default()));
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    assert!(cursor.pending.is_empty());
    // The playlist held these two segments at the last read, longer ago than the limit.
    cursor.live_held_next = 2;
    cursor.live_unchanged_since = Some(std::time::Instant::now()
        - live_stall_limit(cursor.target_duration_secs) - std::time::Duration::from_secs(1));
    let read = hls_cursor_next(&mut cursor, &mut *aq, &mut net, None);
    assert!(matches!(read, Err(HlsExit::Failed(HLS_LIVE_STALLED))), "{read:?}");
    crate::aq::aq_destroy(&mut *aq);
}

/// **A conversion's playlist frozen below the cushion fails the read too.** Only a tuner's own
/// playlist was judged during the hold, so a transcoder playlist that stopped below the cushion with
/// no end marker was polled every 500 ms for ever (PR #993 review). It gets a longer limit, because
/// its clock runs from before the encoder's first segment: past the tuner's limit it still waits.
#[test]
fn a_conversion_playlist_frozen_below_its_cushion_fails_the_read_after_a_longer_wait() {
    let tuner = live_hold_stall_limit(true, 1);
    let conversion = live_hold_stall_limit(false, 1);
    assert_eq!(tuner, live_stall_limit(1));
    assert_eq!(conversion, std::time::Duration::from_secs(60));
    // The hold is never shorter than it was under the 15 s floor, and always leaves the encoder's
    // start 15 s past the in-play allowance.
    for (target, was) in [(1, 60), (2, 60), (6, 72), (10, 120), (20, 240)] {
        let hold = live_hold_stall_limit(false, target);
        assert_eq!(hold, std::time::Duration::from_secs(was), "target {target}");
        assert!(hold >= live_stall_limit(target) + std::time::Duration::from_secs(15), "target {target}");
        assert!(live_hold_stall_limit(true, target) >= std::time::Duration::from_secs(45), "target {target}");
    }
    let second = std::time::Duration::from_secs(1);
    let frozen = || ("media.m3u8", media(2, "", false));

    let mut net = net(vec![("start.m3u8", MASTER.into()), frozen()], Arc::new(Observer::default()));
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    assert!(cursor.live && net.carry.is_none(), "a conversion: live, and no tuner carry");
    cursor.live_held_next = 2;
    cursor.live_unchanged_since = Some(std::time::Instant::now() - conversion - second);
    let read = hls_cursor_next(&mut cursor, &mut *aq, &mut net, None);
    assert!(matches!(read, Err(HlsExit::Failed(HLS_LIVE_STALLED))), "{read:?}");
    crate::aq::aq_destroy(&mut *aq);

    // Past the tuner's limit a slow encoder is still waited for, and growth starts the read.
    let mut net = self::net(vec![("start.m3u8", MASTER.into()), frozen(), ("media.m3u8", media(4, "", false))],
        Arc::new(Observer::default()));
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    cursor.live_held_next = 2;
    cursor.live_unchanged_since = Some(std::time::Instant::now() - tuner - second);
    assert_eq!(hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().unwrap().sequence, 1);
    assert_eq!(cursor.live_unchanged_since, None, "growth cleared the clock");
    crate::aq::aq_destroy(&mut *aq);
}

/// A tune's playlist read before the recording cut its first segment has the media tags and no
/// EXTINF. It is the session's media playlist, not a master with no variant: the cursor opens on
/// it and starts once the cushion exists (PR #993 review).
#[test]
fn a_live_entry_with_no_segment_yet_opens_as_media_and_starts_when_it_grows() {
    let mut net = net(vec![("start.m3u8", media(0, "", false)), ("start.m3u8", media(0, "", false)),
        ("start.m3u8", media(4, "", false))], Arc::new(Observer::default()));
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    assert!(cursor.live && net.carry.is_some(), "a tuner's own playlist");
    assert_eq!(hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().unwrap().sequence, 1,
        "three seconds behind the edge of the first read that holds the cushion");
    crate::aq::aq_destroy(&mut *aq);
}

/// A Live TV session's playlist only grows, and the cursor's tracker remembers a bounded tail of
/// it on both ways a session is opened: a conversion's master, and the session's own media
/// playlist as the entry. A library cursor's tracker still remembers every segment it handed on.
#[test]
fn a_live_cursor_remembers_a_bounded_tail_of_a_playlist_that_only_grows() {
    const REFRESHES: u64 = 100;
    for (entry, master, live) in [(LIVE_ENTRY, true, true), (LIVE_ENTRY, false, true), (LIBRARY_ENTRY, true, false)] {
        // A master entry names its variant; a media entry is re-read under its own name.
        let (first, again) = if master { ("start.m3u8", "media.m3u8") } else { ("start.m3u8", "start.m3u8") };
        let mut replies = vec![(first, if master { MASTER.to_string() } else { media(12, "", false) })];
        replies.extend((12..12 + REFRESHES).map(|count| (again, media(count, "", false))));
        let mut net = net(replies, Arc::new(Observer::default()));
        let mut aq = crate::aq::aq_new(1024);
        let mut cursor = open(&mut aq, &mut net, entry);
        assert_eq!(cursor.live, live, "{entry} master={master}");
        // The first read hands on its pending segments (three from the live edge, all twelve from a
        // library start) before the next refresh; every later refresh adds one.
        let reads = REFRESHES - 1 + if live { 3 } else { 12 };
        for _ in 0..reads {
            hls_cursor_next(&mut cursor, &mut *aq, &mut net, None).unwrap().expect("a segment");
        }
        let remembered = cursor.tracker.remembered();
        if live {
            assert!((1..=64).contains(&remembered), "master={master}: {remembered} remembered");
        } else {
            assert_eq!(remembered as u64, 12 + REFRESHES - 1, "a library cursor keeps every segment");
        }
        crate::aq::aq_destroy(&mut *aq);
    }
}

/// Regression test for long-GOP Live TV channels (e.g. 5-8 s between SPS/IDR on 1 s tuner cuts):
/// skipping only 3 segments forced valid H.264/AAC channels onto PMS transcoding.
#[test]
fn a_live_cursor_skips_a_six_second_gop_before_failing_over() {
    let mut net = net(
        vec![
            ("start.m3u8", media(4, "", false)),
            ("start.m3u8", media(4, "", false)),
            ("start.m3u8", media(12, "", false)),
        ],
        Arc::new(Observer::default()),
    );
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    let mut read = Vec::new();
    let result = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut Default::default(),
        &mut None,
        &mut *aq,
        None,
        |segment, _, _, _, _| {
            read.push(segment.sequence);
            if segment.sequence < 7 {
                Err(HlsExit::Failed("HLS segment has invalid video dimensions"))
            } else {
                Ok(decoded_segment())
            }
        },
    );
    let started = result.expect("six cuts without SPS must still prime on cut 7").unwrap();
    assert_eq!(read, [1, 0, 2, 3, 4, 5, 6, 7]);
    assert_eq!(started.0.sequence, 7);
    crate::aq::aq_destroy(&mut *aq);
}

#[test]
fn live_start_skip_budget_scales_with_segment_duration_and_caps_subsecond_cuts() {
    let mut two_sec = LiveStartSkipBudget::for_live(true);
    for expected_first in [true, false, false, false, false] {
        assert_eq!(two_sec.try_skip(std::time::Duration::from_secs(2)), Some(expected_first));
    }
    assert_eq!(
        two_sec.try_skip(std::time::Duration::from_secs(2)),
        None,
        "10 s of 2 s cuts (5 skips) exhausts the duration budget"
    );

    let mut tiny = LiveStartSkipBudget::for_live(true);
    for _ in 0..LIVE_START_SKIP_MAX_SEGMENTS {
        assert!(tiny.try_skip(std::time::Duration::from_millis(100)).is_some());
    }
    assert_eq!(
        tiny.try_skip(std::time::Duration::from_millis(100)),
        None,
        "sub-second cuts still stop at the segment count backstop"
    );
}

#[test]
fn a_populated_live_playlist_anchors_backward_on_pre_cushion_and_requeues_deferred_cuts() {
    let mut net = net(
        vec![
            ("start.m3u8", MASTER.into()),
            ("media.m3u8", media(10, "", false)),
        ],
        Arc::new(Observer::default()),
    );
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    let mut read = Vec::new();
    let started = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut Default::default(),
        &mut None,
        &mut *aq,
        None,
        |segment, _, _, _, _| {
            read.push(segment.sequence);
            if matches!(segment.sequence, 6 | 7) {
                Err(HlsExit::Failed(HLS_MISSING_IDR))
            } else {
                Ok(decoded_segment())
            }
        },
    )
    .expect("backward anchor should succeed on segment 5")
    .unwrap();
    assert_eq!(read, [7, 6, 5], "must walk backward through pre-cushion [6, 5]");
    assert_eq!(started.0.sequence, 5);
    assert!(cursor.live_pre_cushion.is_empty());

    let mut delivered = vec![started.0.sequence];
    while let Some(next) = cursor.pending.pop_front() {
        delivered.push(next.sequence);
    }
    assert_eq!(
        delivered,
        [5, 6, 7, 8, 9],
        "deferred cuts must replay contiguously in ascending order"
    );
    crate::aq::aq_destroy(&mut *aq);
}

#[test]
fn live_publication_drawdown_ignores_download_speed_and_invalidates_late_anchors() {
    let mut net = net(
        vec![
            ("start.m3u8", MASTER.into()),
            ("media.m3u8", media(12, "", false)),
        ],
        Arc::new(Observer::default()),
    );
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    let t0 = std::time::Instant::now();
    let sec = std::time::Duration::from_secs(1);

    // Cold open refresh brings initial cuts without any empty poll -> permanent 1 s target floor
    // + 500 ms poll margin = 1.5 s, and no growth anchor is set yet.
    assert!(observe_live_playlist_refresh(&mut cursor, &[1_000_000; 3], t0, false));
    assert_eq!(cursor.live_edge_growth_at, None);
    assert_eq!(cursor.live_drawdown_with_poll_margin_us(), 1_500_000);

    // Empty poll stretch followed by first 4 s burst raises W_pub immediately before segment feeds.
    assert!(!observe_live_playlist_refresh(&mut cursor, &[], t0 + sec, false));
    assert!(cursor.live_saw_empty_poll);
    assert!(observe_live_playlist_refresh(
        &mut cursor,
        &[1_000_000; 4],
        t0 + sec * 5,
        false
    ));
    assert_eq!(cursor.arrival_drawdown.peak_us(), 4_000_000);
    assert_eq!(cursor.live_drawdown_with_poll_margin_us(), 4_500_000);
    assert_eq!(cursor.live_edge_growth_at, Some(t0 + sec * 5));

    // Next batch is preceded by an empty poll at t0 + 8.2 s (simulating 3.2 s download time on
    // 1.25x Wi-Fi) and published at t0 + 9.0 s: dt_pub measures from prior growth (4.0 s), NOT 0.8 s.
    assert!(!observe_live_playlist_refresh(
        &mut cursor,
        &[],
        t0 + std::time::Duration::from_millis(8_200),
        false
    ));
    assert!(observe_live_playlist_refresh(&mut cursor, &[1_000_000; 4], t0 + sec * 9, false));
    assert_eq!(cursor.arrival_drawdown.peak_us(), 4_000_000);

    // Download-bound growth WITHOUT a preceding empty poll (e.g. arrived late at t0 + 14.0 s) must
    // invalidate live_edge_growth_at rather than anchoring a late timestamp.
    assert!(observe_live_playlist_refresh(
        &mut cursor,
        &[1_000_000; 4],
        t0 + sec * 14,
        false
    ));
    assert_eq!(cursor.live_edge_growth_at, None);

    // Subsequent empty poll starting at t0 + 14.5 s and landing at t0 + 17.5 s measures empty_wait
    // (3.0 s) with reset_before=true rather than computing 17.5 - 14.0 = 3.5 s from a late anchor.
    assert!(!observe_live_playlist_refresh(
        &mut cursor,
        &[],
        t0 + std::time::Duration::from_millis(14_500),
        false
    ));
    assert!(observe_live_playlist_refresh(
        &mut cursor,
        &[1_000_000; 3],
        t0 + std::time::Duration::from_millis(17_500),
        false
    ));
    assert_eq!(cursor.live_edge_growth_at, Some(t0 + std::time::Duration::from_millis(17_500)));

    // Viewer pause or full-queue park invalidates the on-edge anchor without erasing peak_us().
    assert!(!observe_live_playlist_refresh(&mut cursor, &[], t0 + sec * 18, true));
    assert_eq!(cursor.live_edge_growth_at, None);
    assert!(!cursor.live_saw_empty_poll);
    cursor.live_edge_growth_at = Some(t0 + sec * 19);
    cursor.live_saw_empty_poll = true;
    cursor.invalidate_live_publication_anchor();
    assert_eq!(cursor.live_edge_growth_at, None);
    assert!(!cursor.live_saw_empty_poll);
    assert_eq!(cursor.arrival_drawdown.peak_us(), 4_000_000);

    crate::aq::aq_destroy(&mut *aq);
}

#[test]
fn hls_feed_segment_publishes_first_audio_pts_once_after_audioless_cuts() {
    use plx_playback_contract::demux::{DemuxAdaptive, DemuxMedia, DemuxSubtitle};
    use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
    use plx_playback_contract::tracks::TrackNames;

    struct NoSubs;
    impl DemuxSubtitle for NoSubs {
        fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
        fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
        fn max_header_bytes(&self) -> usize { 0 }
        fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
        fn record_tracks(&self) {}
        fn selected_track(&self) -> i32 { -1 }
        fn bitmap_budget(&self) -> usize { 0 }
        fn emit(&mut self, _: u64, _: RawCue) {}
        fn seek(&mut self, _: u64) {}
    }
    struct RecordingMedia {
        inner: Box<dyn DemuxSession>,
        first_audio_pts: Vec<i64>,
    }
    impl DemuxMedia for RecordingMedia {
        fn publish(&mut self, effect: DemuxEffect) {
            if let DemuxEffect::FirstAudioPts(pts) = effect {
                self.first_audio_pts.push(pts);
            }
            self.inner.media().publish(effect);
        }
        fn record(&self, _line: &str) {}
    }
    struct RecordingSession {
        media: RecordingMedia,
    }
    impl DemuxSession for RecordingSession {
        fn observer(&self) -> Arc<dyn DemuxObserver> { self.media.inner.observer() }
        fn clock(&self) -> &dyn DemuxClock { self.media.inner.clock() }
        fn clock_mut(&mut self) -> &mut dyn DemuxClock { self.media.inner.clock_mut() }
        fn adaptive_ref(&self) -> &dyn DemuxAdaptive { self.media.inner.adaptive_ref() }
        fn adaptive(&mut self) -> &mut dyn DemuxAdaptive { self.media.inner.adaptive() }
        fn media(&mut self) -> &mut dyn DemuxMedia { &mut self.media }
        fn subtitle(&mut self) -> &mut dyn DemuxSubtitle { self.media.inner.subtitle() }
    }
    struct ResetSession;
    impl Drop for ResetSession {
        fn drop(&mut self) {
            crate::shared::FEED_SHARED.reset_session();
        }
    }
    fn no_latch(_: DemuxFault) -> u8 { 0 }
    fn keep_names(names: TrackNames) -> TrackNames {
        names
    }

    let _serial = plx_base::testlock::serial();
    let _reset = ResetSession;
    crate::shared::FEED_SHARED.reset_session();
    let epoch = crate::shared::FEED_SHARED.begin_native_session().expect("native epoch");
    let inner = crate::demux_clock::FeedDemuxSession::capture(
        plx_playback_contract::AttemptId::new(9, 1),
        epoch,
        crate::demux_clock::DemuxMediaHooks {
            exit_latch: no_latch,
            replace_track_names: keep_names,
        },
        |_| NoSubs,
    );
    let mut session = RecordingSession {
        media: RecordingMedia {
            inner,
            first_audio_pts: Vec::new(),
        },
    };
    let mut aq = crate::aq::aq_new(1024 * 1024);
    let mut aqa = crate::aq::aq_new(1024 * 1024);
    let mut first_audio_published = false;

    let mut seg0 = decoded_segment();
    seg0.aus = vec![HlsAu { data: vec![0; 16], pts_ns: 0, dur_ns: -1, key: 1, es: 1 }];
    hls_feed_segment(&seg0, &mut *aq, &mut *aqa, &mut session, &mut first_audio_published).unwrap();
    assert!(!first_audio_published);
    assert!(session.media.first_audio_pts.is_empty());

    let mut seg5 = decoded_segment();
    seg5.aus = vec![
        HlsAu { data: vec![0; 16], pts_ns: 4_928_000_000, dur_ns: -1, key: 1, es: 2 },
        HlsAu { data: vec![0; 16], pts_ns: 4_949_000_000, dur_ns: -1, key: 1, es: 2 },
    ];
    hls_feed_segment(&seg5, &mut *aq, &mut *aqa, &mut session, &mut first_audio_published).unwrap();
    assert!(first_audio_published);
    assert_eq!(session.media.first_audio_pts, [4_928_000_000]);
    assert_eq!(
        crate::shared::FEED_SHARED.first_audio_pts.load(Ordering::Acquire),
        4_928_000_000
    );

    let mut seg6 = decoded_segment();
    seg6.aus = vec![HlsAu { data: vec![0; 16], pts_ns: 6_000_000_000, dur_ns: -1, key: 1, es: 2 }];
    hls_feed_segment(&seg6, &mut *aq, &mut *aqa, &mut session, &mut first_audio_published).unwrap();
    assert_eq!(session.media.first_audio_pts, [4_928_000_000], "FirstAudioPts publishes only once");

    crate::aq::aq_destroy(&mut *aq);
    crate::aq::aq_destroy(&mut *aqa);
}

#[test]
fn continuing_live_stream_skips_bad_splice_cut_and_recovers_on_next_segment() {
    let mut net = net(
        vec![
            ("start.m3u8", media(12, "", false)),
            ("start.m3u8", media(12, "", false)),
            ("start.m3u8", media(15, "", false)),
        ],
        Arc::new(Observer::default()),
    );
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);

    // Establish an already-running continuing live stream with valid carried raster on segment scope.
    let mut timeline = crate::hls::SegmentTimeline::default();
    let first = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut timeline,
        &mut None,
        &mut *aq,
        None,
        |segment, _, _, net, _| {
            net.carry = Some(SegmentCarry {
                scope: carry_scope(segment).to_owned(),
                params: Default::default(),
                raster: (1280, 720),
                anchors: (None, None),
            });
            Ok(decoded_segment())
        },
    )
    .expect("initial segment succeeds")
    .unwrap();
    timeline.commit(first.2);
    let initial_seq = first.0.sequence;

    // Isolated splice error mid-stream (e.g. commercial boundary) must skip cleanly, advance the
    // committed timeline past the skipped cut, and recover on the following cut.
    let err_seg_1 = initial_seq + 1;
    let err_seg_2 = err_seg_1 + 2;
    let mut read = Vec::new();
    let seg_a = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut timeline,
        &mut None,
        &mut *aq,
        None,
        |segment, _, _, _, _| {
            read.push(segment.sequence);
            if segment.sequence == err_seg_1 {
                Err(HlsExit::Failed("HLS segment produced no video access units"))
            } else {
                Ok(decoded_segment())
            }
        },
    )
    .expect("continuing live stream must skip isolated bad splice cut")
    .unwrap();
    assert_eq!(seg_a.0.sequence, err_seg_1 + 1);
    assert_eq!(read, [err_seg_1, err_seg_1 + 1]);
    timeline.commit(seg_a.2);
    assert_eq!(seg_a.2.end().0, 3_000, "timeline must advance past the skipped splice cut");
    assert_eq!(timeline.end_ns(), 3_000_000_000);

    // A second isolated splice failure later in the stream also recovers (budget reset on Ok).
    let seg_b = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut timeline,
        &mut None,
        &mut *aq,
        None,
        |segment, _, _, _, _| {
            if segment.sequence == err_seg_2 {
                Err(HlsExit::Failed("HLS video packet has no timestamp"))
            } else {
                Ok(decoded_segment())
            }
        },
    )
    .expect("reset splice budget must allow recovering after later commercial breaks")
    .unwrap();
    assert_eq!(seg_b.0.sequence, err_seg_2 + 1);
    timeline.commit(seg_b.2);
    assert_eq!(seg_b.2.end().0, 5_000, "second skipped splice cut must also advance timeline");
    assert_eq!(timeline.end_ns(), 5_000_000_000);
    crate::aq::aq_destroy(&mut *aq);
}

#[test]
fn continuing_live_stream_fails_closed_after_consecutive_splice_budget_exhausted() {
    let mut net = net(
        vec![
            ("start.m3u8", media(12, "", false)),
            ("start.m3u8", media(12, "", false)),
            ("start.m3u8", media(30, "", false)),
        ],
        Arc::new(Observer::default()),
    );
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);

    // Establish continuing carry state from the first good segment.
    let mut timeline = crate::hls::SegmentTimeline::default();
    let _ = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut timeline,
        &mut None,
        &mut *aq,
        None,
        |segment, _, _, net, _| {
            net.carry = Some(SegmentCarry {
                scope: carry_scope(segment).to_owned(),
                params: Default::default(),
                raster: (1280, 720),
                anchors: (None, None),
            });
            Ok(decoded_segment())
        },
    )
    .unwrap();

    // More than 10 consecutive 1 s corrupt cuts must fail closed once the budget runs out.
    let mut attempts = 0u64;
    let res = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut timeline,
        &mut None,
        &mut *aq,
        None,
        |_, _, _, _, _| {
            attempts += 1;
            Err(HlsExit::Failed("HLS segment produced no video access units"))
        },
    );
    assert!(matches!(res, Err(HlsExit::Failed("HLS segment produced no video access units"))));
    assert_eq!(attempts, 11, "10 skips allowed before the 11th fails closed");
    crate::aq::aq_destroy(&mut *aq);
}

#[test]
fn continuing_live_stream_bounds_consecutive_dropped_video_pts_segments() {
    let mut net = net(
        vec![
            ("start.m3u8", media(12, "", false)),
            ("start.m3u8", media(12, "", false)),
            ("start.m3u8", media(30, "", false)),
        ],
        Arc::new(Observer::default()),
    );
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIVE_ENTRY);
    let mut timeline = crate::hls::SegmentTimeline::default();

    let first = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut timeline,
        &mut None,
        &mut *aq,
        None,
        |segment, _, _, net, _| {
            net.carry = Some(SegmentCarry {
                scope: carry_scope(segment).to_owned(),
                params: Default::default(),
                raster: (1280, 720),
                anchors: (None, None),
            });
            Ok(decoded_segment())
        },
    )
    .expect("initial segment succeeds")
    .unwrap();
    timeline.commit(first.2);

    // An isolated cut with a couple of missing-PTS packets succeeds and charges the splice budget.
    let isolated = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut timeline,
        &mut None,
        &mut *aq,
        None,
        |_, _, _, _, _| Ok(HlsSegmentOutput { video_pts_dropped: 2, ..decoded_segment() }),
    )
    .expect("isolated partial PTS drops must succeed")
    .unwrap();
    timeline.commit(isolated.2);
    assert_eq!(cursor.live_splice_skips.skipped_segments, 1);

    // A clean segment resets the splice budget cleanly.
    let clean = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut timeline,
        &mut None,
        &mut *aq,
        None,
        |_, _, _, _, _| Ok(decoded_segment()),
    )
    .expect("clean segment succeeds")
    .unwrap();
    timeline.commit(clean.2);
    assert_eq!(cursor.live_splice_skips.skipped_segments, 0);

    // Sustained partial PTS loss across consecutive segments exhausts live_splice_skips and fails closed.
    for expected in 1..=10 {
        let partial = hls_read_active_with(
            &mut cursor,
            &mut net,
            &mut timeline,
            &mut None,
            &mut *aq,
            None,
            |_, _, _, _, _| Ok(HlsSegmentOutput { video_pts_dropped: 1, ..decoded_segment() }),
        )
        .expect("within bounded splice budget")
        .unwrap();
        timeline.commit(partial.2);
        assert_eq!(cursor.live_splice_skips.skipped_segments, expected);
    }
    let res = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut timeline,
        &mut None,
        &mut *aq,
        None,
        |_, _, _, _, _| Ok(HlsSegmentOutput { video_pts_dropped: 1, ..decoded_segment() }),
    );
    assert!(matches!(res, Err(HlsExit::Failed("HLS video packet has no timestamp"))));
    crate::aq::aq_destroy(&mut *aq);
}

#[test]
fn vod_stream_does_not_skip_bad_splice_cut() {
    let mut net = net(
        vec![
            ("start.m3u8", MASTER.into()),
            ("media.m3u8", media(6, "", true)),
        ],
        Arc::new(Observer::default()),
    );
    let mut aq = crate::aq::aq_new(1024);
    let mut cursor = open(&mut aq, &mut net, LIBRARY_ENTRY);
    let mut attempts = 0usize;
    let res = hls_read_active_with(
        &mut cursor,
        &mut net,
        &mut Default::default(),
        &mut None,
        &mut *aq,
        None,
        |_, _, _, _, _| {
            attempts += 1;
            Err(HlsExit::Failed("HLS segment produced no video access units"))
        },
    );
    assert!(matches!(res, Err(HlsExit::Failed("HLS segment produced no video access units"))));
    assert_eq!(attempts, 1, "VOD must fail on the very first broken cut");
    crate::aq::aq_destroy(&mut *aq);
}

#[cfg(test)]
mod hls_feed_segment_failure_tests {
    use super::*;
    use plx_playback_contract::demux::{DemuxAdaptive, DemuxClock, DemuxMedia, DemuxSession, DemuxSubtitle};
    use plx_playback_contract::subtitle::{DecodeKind, Manifest, RawCue, TrackInfo};
    use plx_playback_contract::tracks::TrackNames;

    struct NoSubs;
    impl DemuxSubtitle for NoSubs {
        fn plan(&mut self, _: &[TrackInfo]) -> Vec<DecodeKind> { Vec::new() }
        fn plan_carried(&mut self, _: &TrackInfo, _: i32, _: i64) -> Vec<DecodeKind> { Vec::new() }
        fn max_header_bytes(&self) -> usize { 0 }
        fn begin_sources(&mut self, _: &str, _: Manifest) -> Option<u64> { None }
        fn record_tracks(&self) {}
        fn selected_track(&self) -> i32 { -1 }
        fn bitmap_budget(&self) -> usize { 0 }
        fn emit(&mut self, _: u64, _: RawCue) {}
        fn seek(&mut self, _: u64) {}
    }

    struct RecordingMedia {
        inner: Box<dyn DemuxSession>,
        io_failed: bool,
        audio_rates: Vec<i32>,
    }

    impl DemuxMedia for RecordingMedia {
        fn publish(&mut self, effect: DemuxEffect) {
            if matches!(effect, DemuxEffect::IoFailed) {
                self.io_failed = true;
            }
            if let DemuxEffect::NativeAudioRate { hz } = effect {
                self.audio_rates.push(hz);
            }
            self.inner.media().publish(effect);
        }
        fn record(&self, _line: &str) {}
    }

    struct RecordingSession {
        media: RecordingMedia,
    }

    impl DemuxSession for RecordingSession {
        fn observer(&self) -> Arc<dyn DemuxObserver> { self.media.inner.observer() }
        fn clock(&self) -> &dyn DemuxClock { self.media.inner.clock() }
        fn clock_mut(&mut self) -> &mut dyn DemuxClock { self.media.inner.clock_mut() }
        fn adaptive_ref(&self) -> &dyn DemuxAdaptive { self.media.inner.adaptive_ref() }
        fn adaptive(&mut self) -> &mut dyn DemuxAdaptive { self.media.inner.adaptive() }
        fn media(&mut self) -> &mut dyn DemuxMedia { &mut self.media }
        fn subtitle(&mut self) -> &mut dyn DemuxSubtitle { self.media.inner.subtitle() }
    }

    struct ResetSession;
    impl Drop for ResetSession {
        fn drop(&mut self) {
            crate::shared::FEED_SHARED.reset_session();
        }
    }

    fn test_session(attempt: u64) -> RecordingSession {
        fn no_latch(_: DemuxFault) -> u8 { 0 }
        fn keep_names(names: TrackNames) -> TrackNames { names }
        crate::shared::FEED_SHARED.reset_session();
        let epoch = crate::shared::FEED_SHARED.begin_native_session().expect("native epoch");
        let inner = crate::demux_clock::FeedDemuxSession::capture(
            plx_playback_contract::AttemptId::new(12, attempt),
            epoch,
            crate::demux_clock::DemuxMediaHooks {
                exit_latch: no_latch,
                replace_track_names: keep_names,
            },
            |_| NoSubs,
        );
        RecordingSession {
            media: RecordingMedia { inner, io_failed: false, audio_rates: Vec::new() },
        }
    }

    #[test]
    fn hls_feed_segment_non_abort_push_failure_publishes_io_failed_and_fails() {
        let _serial = plx_base::testlock::serial();
        let _reset = ResetSession;
        let mut session = test_session(1);
        let mut aqa = crate::aq::aq_new(1024);
        let mut first_audio_published = false;
        let mut seg = decoded_segment();
        seg.aus = vec![HlsAu { data: vec![0; 16], pts_ns: 0, dur_ns: -1, key: 1, es: 1 }];

        // A null queue causes `aq_push` to return -1 while `aq_is_aborted` is false,
        // modeling an allocation/non-abort failure deterministically.
        let err = hls_feed_segment(
            &seg,
            std::ptr::null_mut(),
            &mut *aqa,
            &mut session,
            &mut first_audio_published,
        )
        .expect_err("non-abort aq_push failure must return Err");
        assert!(
            matches!(err, HlsExit::Failed(_)),
            "non-abort aq_push failure must return HlsExit::Failed, got {err:?}"
        );
        assert!(session.media.io_failed, "non-abort aq_push failure must publish IoFailed");
        assert!(crate::shared::FEED_SHARED.demux_io_failed.load(Ordering::Acquire));

        crate::aq::aq_destroy(&mut *aqa);
    }

    #[test]
    fn hls_feed_segment_aborted_queue_returns_aborted_without_io_failed() {
        let _serial = plx_base::testlock::serial();
        let _reset = ResetSession;
        let mut session = test_session(2);
        let mut aq = crate::aq::aq_new(1024);
        let mut aqa = crate::aq::aq_new(1024);
        crate::aq::aq_abort(&mut *aq);
        let mut first_audio_published = false;
        let mut seg = decoded_segment();
        seg.aus = vec![HlsAu { data: vec![0; 16], pts_ns: 0, dur_ns: -1, key: 1, es: 1 }];

        let err = hls_feed_segment(
            &seg,
            &mut *aq,
            &mut *aqa,
            &mut session,
            &mut first_audio_published,
        )
        .expect_err("aborted queue must return Err");
        assert!(matches!(err, HlsExit::Aborted), "aborted queue must return HlsExit::Aborted, got {err:?}");
        assert!(!session.media.io_failed, "intentional abort must not publish IoFailed");
        assert!(!crate::shared::FEED_SHARED.demux_io_failed.load(Ordering::Acquire));

        crate::aq::aq_destroy(&mut *aq);
        crate::aq::aq_destroy(&mut *aqa);
    }

    #[test]
    fn hls_feed_segment_publishes_native_audio_rate_once_for_first_queued_audio_au() {
        let _serial = plx_base::testlock::serial();
        let _reset = ResetSession;
        let mut session = test_session(3);
        let mut aq = crate::aq::aq_new(1024);
        let mut aqa = crate::aq::aq_new(1024);
        let mut first_audio_published = false;
        let mut seg = decoded_segment();
        seg.audio_rate_hz = 96_000;
        seg.aus = vec![
            HlsAu { data: vec![0; 16], pts_ns: 0, dur_ns: -1, key: 1, es: 1 },
            HlsAu { data: vec![0; 8], pts_ns: 0, dur_ns: -1, key: 1, es: 2 },
            HlsAu { data: vec![0; 8], pts_ns: 21_333_333, dur_ns: -1, key: 1, es: 2 },
        ];

        hls_feed_segment(
            &seg,
            &mut *aq,
            &mut *aqa,
            &mut session,
            &mut first_audio_published,
        )
        .expect("segment feeds cleanly");
        assert_eq!(session.media.audio_rates, [96_000]);
        assert_eq!(crate::shared::FEED_SHARED.dg_native_audio_rate.load(Ordering::Acquire), 96_000);

        crate::aq::aq_destroy(&mut *aq);
        crate::aq::aq_destroy(&mut *aqa);
    }

    #[test]
    fn hls_feed_segment_with_no_audio_au_publishes_no_native_audio_rate() {
        let _serial = plx_base::testlock::serial();
        let _reset = ResetSession;
        let mut session = test_session(4);
        let mut aq = crate::aq::aq_new(1024);
        let mut aqa = crate::aq::aq_new(1024);
        let mut first_audio_published = false;
        let mut seg = decoded_segment();
        seg.audio_rate_hz = 96_000;
        seg.aus = vec![HlsAu { data: vec![0; 16], pts_ns: 0, dur_ns: -1, key: 1, es: 1 }];

        hls_feed_segment(
            &seg,
            &mut *aq,
            &mut *aqa,
            &mut session,
            &mut first_audio_published,
        )
        .expect("video-only segment feeds cleanly");
        assert!(session.media.audio_rates.is_empty());
        assert_eq!(crate::shared::FEED_SHARED.dg_native_audio_rate.load(Ordering::Acquire), 0);

        crate::aq::aq_destroy(&mut *aq);
        crate::aq::aq_destroy(&mut *aqa);
    }

    #[test]
    fn hls_feed_segment_failed_audio_push_publishes_no_native_audio_rate() {
        let _serial = plx_base::testlock::serial();
        let _reset = ResetSession;
        let mut session = test_session(5);
        let mut aq = crate::aq::aq_new(1024);
        let mut first_audio_published = false;
        let mut seg = decoded_segment();
        seg.audio_rate_hz = 96_000;
        seg.aus = vec![HlsAu { data: vec![0; 8], pts_ns: 0, dur_ns: -1, key: 1, es: 2 }];

        let err = hls_feed_segment(
            &seg,
            &mut *aq,
            std::ptr::null_mut(),
            &mut session,
            &mut first_audio_published,
        )
        .expect_err("null audio queue must fail push");
        assert!(matches!(err, HlsExit::Failed(_)));
        assert!(session.media.audio_rates.is_empty());
        assert_eq!(crate::shared::FEED_SHARED.dg_native_audio_rate.load(Ordering::Acquire), 0);

        crate::aq::aq_destroy(&mut *aq);
    }
}

//! MDE decision tests: part id extraction and the 2000-status refusal reason.

use super::*;
#[allow(unused_imports)]
use super::test_support::*;

#[test]
fn part_id_is_read_from_the_parts_segment() {
    assert_eq!(
        part_id_of("/library/parts/98765/1712345678/file.mkv"),
        98765
    );
    assert_eq!(part_id_of("/library/parts/1/0/file.mp4"), 1);
    // a query string rides along on the real keys
    assert_eq!(part_id_of("/library/parts/42/17/file.mkv?download=0"), 42);
}


#[test]
fn part_id_is_zero_when_there_is_no_parts_segment() {
    assert_eq!(part_id_of(""), 0);
    assert_eq!(part_id_of("/library/metadata/1234"), 0);
    assert_eq!(
        part_id_of("/library/parts"),
        0,
        "trailing `parts` with no id"
    );
    assert_eq!(part_id_of("/library/parts/notanumber/file.mkv"), 0);
}


/// The direct-play gate: MKV and MP4/M4V parts are fed to the demuxer untouched — everything
/// else takes the remux branch. mp4 moved sides on 2026-08-11 (issue #22): the mkv-only gate
/// dated from an unseekable AVIO, and on a server that cannot transcode it turned every mp4
/// into a failure.
#[test]
fn mkv_and_mp4_parts_are_direct_playable() {
    assert!(part_is_streamable("/library/parts/1/2/movie.mkv"));
    assert!(
        part_is_streamable("/library/parts/1/2/movie.mkv?x=1"),
        "the query must not defeat it"
    );
    assert!(part_is_streamable("/library/parts/1/2/movie.mp4"));
    assert!(part_is_streamable("/library/parts/1/2/movie.m4v"));
    assert!(
        !part_is_streamable("/library/parts/1/2/movie.mov"),
        "mov still remuxes"
    );
    assert!(!part_is_streamable(""));
    assert!(
        !part_is_streamable("/library/parts/1/2/mkv.avi"),
        "the extension, not a substring"
    );
    assert!(
        !part_is_streamable("/library/parts/1/2/mp4.avi"),
        "the extension, not a substring"
    );
}


/// The pre-flight refusal, graded off a real `/decision` body. Four properties, and each one is
/// a way the old "parse it and only log it" behaviour went wrong:
///   * a `2000` verdict IS a refusal, and it hands back the TRANSCODE sentence — the one that
///     names the cause — rather than the general text that merely restates the code;
///   * a healthy decision (`1001`, "conversion OK") is not one, or every transcode in the
///     library would stop;
///   * a body with no verdict at all is not one either — absent is not a refusal, and it is
///     what an older server and every failed/unparseable fetch look like;
///   * a refusal with no sentence still refuses. The CODE is the decision; the text is only
///     the human line, and a server that stays quiet must not thereby become playable.
#[test]
fn a_2000_decision_is_a_refusal_and_quotes_the_reason_the_server_named() {
    fn mc(json: &[u8]) -> plx_plex::plex::MediaContainer {
        serde_json::from_slice::<plx_plex::plex::Envelope>(json)
            .expect("parse")
            .media_container
    }
    // the live PMS 1.43.3 answer for a VP9 source
    let refused = mc(br#"{"MediaContainer":{"generalDecisionCode":2000,
        "generalDecisionText":"Neither direct play nor conversion is available.",
        "transcodeDecisionCode":4007,
        "transcodeDecisionText":"Cannot convert this item. Implementation for video encoder 'vp9' not found."}}"#);
    assert_eq!(
        refusal(&refused).as_deref(),
        Some("Cannot convert this item. Implementation for video encoder 'vp9' not found."),
        "the transcode sentence names the cause; the general one only restates the code"
    );

    // only the general sentence came back — quote that instead of nothing
    let general_only = mc(br#"{"MediaContainer":{"generalDecisionCode":"2000",
        "generalDecisionText":"Neither direct play nor conversion is available."}}"#);
    assert_eq!(
        refusal(&general_only).as_deref(),
        Some("Neither direct play nor conversion is available.")
    );

    // refused, and said nothing about why: still a stop, with no line to quote
    let silent = mc(br#"{"MediaContainer":{"generalDecisionCode":2000}}"#);
    assert_eq!(
        refusal(&silent).as_deref(),
        Some(""),
        "the CODE is the decision, not the text"
    );

    // "Direct play not available; Conversion OK." — the ordinary transcode, which must proceed
    let ok = mc(
        br#"{"MediaContainer":{"generalDecisionCode":1001,"transcodeDecisionCode":1001,
        "transcodeDecisionText":"Direct play not available; Conversion OK."}}"#,
    );
    assert!(refusal(&ok).is_none());

    // no verdict block at all (an older server, or a body we could not parse into one)
    assert!(
        refusal(&mc(br#"{"MediaContainer":{"size":1}}"#)).is_none(),
        "absent is not a refusal"
    );
}

/// What a refusal keeps of the body is the two NUMBERS, exactly as sent: an absent one stays
/// absent (never a defaulted 0), and string-encoded and numeric bodies read the same. The
/// sentence is not among them — it is the one part that must never leave the television.
#[test]
fn a_refusal_keeps_the_two_decision_numbers_and_an_absent_one_stays_absent() {
    fn mc(json: &[u8]) -> plx_plex::plex::MediaContainer {
        serde_json::from_slice::<plx_plex::plex::Envelope>(json)
            .expect("parse")
            .media_container
    }
    let vp9 = mc(br#"{"MediaContainer":{"generalDecisionCode":2000,"transcodeDecisionCode":4007,
        "transcodeDecisionText":"Cannot convert this item. Implementation for video encoder 'vp9' not found."}}"#);
    assert_eq!(
        DecisionCodes::of(&vp9),
        DecisionCodes { general: Some(2000), transcode: Some(4007) }
    );
    let dovi = mc(br#"{"MediaContainer":{"generalDecisionCode":"2000","transcodeDecisionCode":"2003"}}"#);
    assert_eq!(
        DecisionCodes::of(&dovi),
        DecisionCodes { general: Some(2000), transcode: Some(2003) }
    );
    let general_only = mc(br#"{"MediaContainer":{"generalDecisionCode":2000}}"#);
    assert_eq!(
        DecisionCodes::of(&general_only),
        DecisionCodes { general: Some(2000), transcode: None }
    );
}

#[test]
fn direct_play_decision_code_and_text_deserialize_from_int_string_or_absent() {
    fn mc(json: &[u8]) -> plx_plex::plex::MediaContainer {
        serde_json::from_slice::<plx_plex::plex::Envelope>(json)
            .expect("parse")
            .media_container
    }
    let int_body = mc(br#"{"MediaContainer":{"directPlayDecisionCode":3001,"directPlayDecisionText":"Not enough bandwidth for direct play of this item."}}"#);
    assert_eq!(int_body.direct_play_decision_code, Some(3001));
    assert_eq!(int_body.direct_play_decision_text, "Not enough bandwidth for direct play of this item.");

    let str_body = mc(br#"{"MediaContainer":{"directPlayDecisionCode":"3000","directPlayDecisionText":"App cannot direct play this item."}}"#);
    assert_eq!(str_body.direct_play_decision_code, Some(3000));
    assert_eq!(str_body.direct_play_decision_text, "App cannot direct play this item.");

    let absent = mc(br#"{"MediaContainer":{"generalDecisionCode":1000}}"#);
    assert_eq!(absent.direct_play_decision_code, None);
    assert_eq!(absent.direct_play_decision_text, "");
}

#[test]
fn refusal_rejects_2007_and_other_non_1xxx_without_decided_part() {
    fn mc(json: &[u8]) -> plx_plex::plex::MediaContainer {
        serde_json::from_slice::<plx_plex::plex::Envelope>(json)
            .expect("parse")
            .media_container
    }

    // 2007 is always a refusal, with or without a Part element.
    let limit = mc(br#"{"MediaContainer":{"generalDecisionCode":2007,
        "generalDecisionText":"Maximum number of simultaneous streams for this user"}}"#);
    assert_eq!(
        refusal(&limit).as_deref(),
        Some("Maximum number of simultaneous streams for this user")
    );
    let limit_with_part = mc(br#"{"MediaContainer":{"generalDecisionCode":2007,
        "Metadata":[{"Media":[{"Part":[{"decision":"transcode"}]}]}]}}"#);
    assert!(refusal(&limit_with_part).is_some());

    // Any other non-1xxx code without a decided Part is a refusal.
    for code in [2001, 3000, 4001] {
        let body = format!(r#"{{"MediaContainer":{{"generalDecisionCode":{code},"generalDecisionText":"refused {code}"}}}}"#);
        assert_eq!(
            refusal(&mc(body.as_bytes())).as_deref(),
            Some(format!("refused {code}").as_str()),
            "code {code} without a decided Part must refuse"
        );
    }

    // A non-1xxx code other than 2000/2007 WITH a decided Part is NOT a refusal.
    let with_part = mc(br#"{"MediaContainer":{"generalDecisionCode":2001,
        "Metadata":[{"Media":[{"Part":[{"decision":"directplay"}]}]}]}}"#);
    assert!(refusal(&with_part).is_none());
}

#[test]
fn enhancement_fallback_keeps_route_on_2007_and_retries_on_2000_or_audio_copy() {
    fn mc(json: &[u8]) -> plx_plex::plex::MediaContainer {
        serde_json::from_slice::<plx_plex::plex::Envelope>(json)
            .expect("parse")
            .media_container
    }
    let audio = plx_plex::plex::AudioEnhancements {
        boost_dialog: true,
        normalize_loudness: false,
    };

    let limit = mc(br#"{"MediaContainer":{"generalDecisionCode":2007,
        "generalDecisionText":"Maximum number of simultaneous streams for this user"}}"#);
    assert_eq!(
        enhancement_fallback(Some(&limit), audio),
        Fallback::Keep,
        "2007 stream limit must not fall back as EnhancementRefused or bypass via direct play"
    );

    let unplayable = mc(br#"{"MediaContainer":{"generalDecisionCode":2000}}"#);
    assert_eq!(enhancement_fallback(Some(&unplayable), audio), Fallback::Retry);

    let audio_copy = mc(br#"{"MediaContainer":{"generalDecisionCode":1001,
        "Metadata":[{"Media":[{"Part":[{"decision":"transcode","Stream":[{"streamType":2,"decision":"copy"}]}]}]}]}}"#);
    assert_eq!(enhancement_fallback(Some(&audio_copy), audio), Fallback::Retry);
}

#[test]
fn decision_codes_cause_classifies_stream_limit_and_video_transcoding_refusals() {
    // 2007 takes precedence over 4010 and over video_remux_only (account cap != server cap).
    assert_eq!(
        DecisionCodes { general: Some(DECISION_STREAM_LIMIT), transcode: None }.cause(None),
        RefusalCause::StreamLimit
    );
    assert_eq!(
        DecisionCodes { general: Some(DECISION_STREAM_LIMIT), transcode: None }.cause(Some(false)),
        RefusalCause::StreamLimit
    );
    assert_eq!(
        DecisionCodes { general: Some(DECISION_STREAM_LIMIT), transcode: Some(DECISION_VIDEO_TRANSCODE_LIMIT) }
            .cause(Some(true)),
        RefusalCause::StreamLimit
    );
    // 4010 splits by cached server video_remux_only tristate; unknown stays Unexplained so a cold
    // boot race before GET / finishes never mislabels a disabled server as a simultaneous limit.
    assert_eq!(
        DecisionCodes { general: Some(DECISION_UNPLAYABLE), transcode: Some(DECISION_VIDEO_TRANSCODE_LIMIT) }
            .cause(Some(true)),
        RefusalCause::VideoTranscodingOff
    );
    assert_eq!(
        DecisionCodes { general: Some(DECISION_UNPLAYABLE), transcode: Some(DECISION_VIDEO_TRANSCODE_LIMIT) }
            .cause(Some(false)),
        RefusalCause::VideoTranscodingLimit
    );
    assert_eq!(
        DecisionCodes { general: Some(DECISION_UNPLAYABLE), transcode: Some(DECISION_VIDEO_TRANSCODE_LIMIT) }
            .cause(None),
        RefusalCause::Unexplained
    );
    // Other codes / absent codes stay Unexplained.
    assert_eq!(
        DecisionCodes { general: Some(DECISION_UNPLAYABLE), transcode: Some(4007) }.cause(Some(true)),
        RefusalCause::Unexplained
    );
    assert_eq!(
        DecisionCodes { general: Some(DECISION_UNPLAYABLE), transcode: None }.cause(Some(true)),
        RefusalCause::Unexplained
    );
    assert_eq!(DecisionCodes::default().cause(Some(true)), RefusalCause::Unexplained);
    assert_eq!(DecisionCodes::default().cause(Some(false)), RefusalCause::Unexplained);
    assert_eq!(DecisionCodes::default().cause(None), RefusalCause::Unexplained);
}


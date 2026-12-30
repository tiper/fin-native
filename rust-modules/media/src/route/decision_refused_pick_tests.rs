//! **A pick the server refuses is not kept** (#1522). A track pick that needs a server conversion is
//! PUT to the Part's selection before `/decision` answers, and its memo used to be written at commit.
//! When the server refused the conversion only the local projection was restored: the refused pick
//! stayed the server's selection and the show's memory, and the next start of the title planned from
//! it and failed the same way. These tests drive a pick through a claim's flight against the loopback
//! server of [`FlightRig`] and read what the server was told and what the profile remembered.

use super::flight_rig::FlightRig;
use super::test_support::*;
use super::*;
use plx_plex::plex::session::prefs::{AudioMemo, SubtitleMemo, SubtitleTrackMemo, TrackMemoryEntry};
use plx_plex::plex::session::{self as session, Session};
use std::time::Duration;

/// The machine the rig registers, the show the playing episode belongs to, and the Part.
const MACHINE: &str = "flight-rig";
const SHOW: &str = "4242";
const PART: i64 = 960_001;
/// The audio and subtitle the server selected before any pick, and the subtitle the viewer burns.
const HELD_AUDIO: i64 = 36_014;
const HELD_SUB: i64 = 55;
const BURN_SUB: i64 = 88;
const OFFSET_SECS: i64 = 60;

fn english_track() -> SubtitleMemo {
    SubtitleMemo::Track(SubtitleTrackMemo { lang: "eng".into(), kind: "image".into(), ..Default::default() })
}

fn japanese_eac3() -> AudioMemo {
    AudioMemo { lang: "jpn".into(), codec: "eac3".into(), channels: 6, ..Default::default() }
}

fn eac3(sid: i64, ordinal: i32) -> CarriedAudio {
    CarriedAudio { sid, ordinal, codec: "eac3".into(), channels: 6, can_normalize_loudness: false, immersive: false, sample_rate: 0, bit_depth: 0, dts_extension: false }
}

/// One playing episode of [`SHOW`] on the rig's loopback server, under a seated profile.
struct Lane {
    ps: PlaybackSession,
    /// Declared before the rig: a failing test drops the fields in order, and the fixture's drop
    /// needs the crate-wide lock the rig still holds.
    session: session::TempSession,
    rig: FlightRig,
}

impl Lane {
    fn start(shape: fn(&mut PlaybackSession, Duration) -> FlightRig) -> Lane {
        let mut ps = PlaybackSession::IDLE;
        let rig = shape(&mut ps, Duration::from_millis(10));
        let session = session::TempSession::new("refused-pick");
        session::save(&Session { client_id: "cid-1".into(), account_token: "acct".into(), ..Default::default() });
        session.seated("", "acct");
        seed_memory_for_test::<TrackMemoryEntry>(&session::peek());
        ps.cur_kind = "episode".into();
        ps.cur_show_rk = SHOW.into();
        ps.server_selection = Some(ServerSelection { part_id: PART, audio: Some(HELD_AUDIO), subtitle: Some(HELD_SUB) });
        ps.cur_sub_sid = HELD_SUB;
        ps.cur_audio = Some(eac3(HELD_AUDIO, 1));
        // What is shown is what the reducer last applied: a refused claim restores it.
        commit_in_place_route_projection(&ps, false);
        Lane { ps, rig, session }
    }

    fn remembered(&self) -> Option<TrackMemoryEntry> {
        recall::<TrackMemoryEntry>("", &(MACHINE.to_string(), SHOW.to_string()))
    }

    fn selection(&self) -> Option<(Option<i64>, Option<i64>)> {
        self.ps.server_selection.map(|s| (s.audio, s.subtitle))
    }

    /// The selection PUTs the server has seen, in order.
    fn puts(&self) -> Vec<String> {
        self.rig.requests().into_iter().filter(|r| r.starts_with("PUT ")).collect()
    }

    fn wait_for_puts(&self, n: usize) {
        self.rig.wait_for("the selection PUTs", |r| r.requests().iter().filter(|l| l.starts_with("PUT ")).count() >= n);
    }

    /// A burn pick: an embedded picture subtitle the app cannot draw, so the server rebuilds the stream.
    fn burn_pick(&mut self) {
        commit_subtitle_pick(&mut self.ps, 2, BURN_SUB, false, Some(english_track()));
    }

    /// Drain the claim's landing the way the pump does, waiting (bounded) for the worker.
    fn await_landing(&mut self) -> (ClaimedRouteAction, ClaimTail) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            {
                let _frame = plx_base::task::FrameScope::enter();
                if let Some((action, tail, ..)) = take_ready_retranscode_claim(&mut self.ps) {
                    return (action, tail);
                }
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for the claim's landing");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The pump's settlement of a landed claim's tail: `true` when the server's answer was taken.
    fn settle(&mut self, action: &ClaimedRouteAction, tail: ClaimTail) -> bool {
        match tail {
            ClaimTail::Retranscode | ClaimTail::NativeAudio | ClaimTail::Adaptive => {
                finish_route_action(&mut self.ps, action, RouteApplyResult::Prepared)
            }
            // The trial's own `PendingOriginal` owns commit and rollback from here.
            ClaimTail::Original(_) => true,
            ClaimTail::Rejected(_, refusal) => {
                finish_rejected_route_action(&mut self.ps, action, refusal);
                false
            }
        }
    }

    /// Claim the queued pick, fly it, land it and settle its tail: `true` when it was accepted.
    fn fly(&mut self) -> bool {
        self.launch();
        self.land()
    }

    /// Claim the queued pick and put it in flight.
    fn launch(&mut self) {
        let action = claim_route_action().expect("the pick queued a claim");
        assert!(
            matches!(execute_retranscode_claim(&mut self.ps, &action, OFFSET_SECS, -1, 0), RetranscodeClaimDispatch::Pending),
            "the claim flew on a worker"
        );
    }

    fn land(&mut self) -> bool {
        let (action, tail) = self.await_landing();
        self.settle(&action, tail)
    }

    /// Put a seek's rebuild in flight.
    fn seek(&mut self) {
        let _frame = plx_base::task::FrameScope::enter();
        assert!(matches!(dispatch_transcode_seek(&mut self.ps, 90_000_000_000), SeekDispatch::Flying { .. }));
    }

    fn await_seek(&mut self) -> SeekVerdict {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(ReadyFlight::Seek { verdict, .. }) = take_ready_flight(&mut self.ps, false) {
                return verdict;
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for the seek's landing");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Leave the process as the next test expects it: the rig closed under its lock, the memory
    /// unseeded and the reducer idle.
    fn finish(self) {
        let Lane { rig, session, .. } = self;
        let _serial = rig.close();
        drop(take_pending_original());
        drop(take_claim_landing());
        reset_player_control_for_test(idle_session_for_test());
        unseed_memory_for_test::<TrackMemoryEntry>();
        drop(session);
    }
}

fn is_rejected(tail: &ClaimTail) -> bool {
    matches!(tail, ClaimTail::Rejected(..))
}

/// A selection PUT line's `key` parameter.
fn param<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    query_param(line, key)
}

/// **The server half.** A burn pick whose rebuild the server refuses leaves the server's selection
/// where it was: the pick's PUT, then one write of the earlier subtitle, and no audio (unchanged).
#[test]
fn a_refused_rebuild_pick_puts_the_previous_selection_back() {
    let mut lane = Lane::start(FlightRig::start);
    lane.rig.refuse_decisions(1);
    lane.burn_pick();
    assert!(!lane.fly(), "the server refused the rebuild");
    lane.wait_for_puts(2);
    plx_base::task::drain_workers_for_test();

    let puts = lane.puts();
    assert_eq!(puts.len(), 2, "the pick's PUT, then its undoing: {puts:?}");
    assert_eq!(param(&puts[0], "subtitleStreamID"), Some("88"), "{}", puts[0]);
    assert_eq!(param(&puts[1], "subtitleStreamID"), Some("55"), "the earlier subtitle goes back: {}", puts[1]);
    assert_eq!(param(&puts[1], "audioStreamID"), None, "the audio never changed: {}", puts[1]);
    assert_eq!(lane.selection(), Some((Some(HELD_AUDIO), Some(HELD_SUB))), "the value the server holds again");
    lane.finish();
}

/// A restore names only what it knows: with the earlier selection unknown it sends nothing, rather
/// than a guess (a guessed pair would be a new bad write).
#[test]
fn a_refused_pick_with_no_known_earlier_selection_sends_nothing() {
    let mut lane = Lane::start(FlightRig::start);
    lane.ps.server_selection = None;
    lane.rig.refuse_decisions(1);
    lane.burn_pick();
    assert!(!lane.fly());
    plx_base::task::drain_workers_for_test();
    assert_eq!(lane.puts().len(), 1, "only the pick's own PUT: {:?}", lane.puts());
    lane.finish();
}

/// An earlier audio that is unknown is not restored, and the known subtitle half still is: pinned
/// because the wire drops `audioStreamID` for 0.
#[test]
fn a_restore_with_the_audio_unknown_puts_back_only_the_subtitle() {
    let mut lane = Lane::start(FlightRig::start);
    lane.ps.server_selection = Some(ServerSelection { part_id: PART, audio: None, subtitle: Some(HELD_SUB) });
    lane.rig.refuse_decisions(1);
    lane.burn_pick();
    assert!(!lane.fly());
    lane.wait_for_puts(2);
    let puts = lane.puts();
    assert_eq!(param(&puts[1], "subtitleStreamID"), Some("55"), "{}", puts[1]);
    assert_eq!(param(&puts[1], "audioStreamID"), None, "{}", puts[1]);
    lane.finish();
}

/// **The memory half.** The pick that rode the refused rebuild is not the show's memory.
#[test]
fn a_refused_rebuild_pick_is_not_remembered_for_the_show() {
    let mut lane = Lane::start(FlightRig::start);
    lane.rig.refuse_decisions(1);
    lane.burn_pick();
    assert_eq!(lane.remembered(), None, "nothing is remembered before the server has agreed");
    assert!(!lane.fly());
    assert_eq!(lane.remembered(), None, "the refused pick was never the show's choice");
    lane.finish();
}

/// **The screen half.** In Forced only the audio follow drops the English forced file: for a Japanese
/// forced track only the server can show on this remux, for a Japanese file, or for nothing. Refused,
/// the English audio plays on and its file is drawn again.
#[test]
fn a_refused_rebuild_draws_the_forced_sidecar_again() {
    let forced = |id: i64, lang: &str| plx_data::metadata::Stream {
        id, lang_code: lang.into(), codec: "srt".into(), forced: true, ..Default::default()
    };
    let file = |id: i64, lang: &str| plx_data::metadata::Stream {
        external: true, key: format!("/library/streams/{id}"), ..forced(id, lang)
    };
    let audio = [(HELD_AUDIO, "eng"), (36_016, "jpn")].map(|(id, lang)| plx_data::metadata::Stream {
        id, lang_code: lang.into(), codec: "eac3".into(), ..Default::default()
    });
    for (japanese, followed) in [
        (Some(forced(BURN_SUB, "jpn")), (BURN_SUB, false)),
        (Some(file(BURN_SUB, "jpn")), (BURN_SUB, true)),
        (None, (0, false)),
    ] {
        let subs = std::iter::once(file(HELD_SUB, "eng")).chain(japanese).collect();
        let item = plx_data::metadata::PlayingItem {
            audio: audio.to_vec(), ..plx_data::metadata::PlayingItem::with_subs(subs)
        };
        let mut lane = Lane::start(FlightRig::start);
        let on_screen = |lane: &Lane| (lane.ps.cur_sub_sid, crate::player::sidecar::selected());
        lane.ps.track_ctx = Some(TrackContext::of_landing(&item, "eng", None));
        commit_forced_only_and_sidecar(&mut lane.ps, -1, HELD_SUB, "eng", false);
        assert!(claim_route_action().is_none(), "setup: applied in place");
        assert_eq!(on_screen(&lane), (HELD_SUB, true), "setup: the app draws the file");

        lane.rig.refuse_decisions(1);
        assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 2), None));
        assert_eq!(on_screen(&lane), followed, "setup: the subtitle follows the audio");
        // OK on the checked Forced only row commits what is shown once more, and changes nothing.
        let ordinal = lane.ps.cur_sub_ordinal;
        commit_forced_only_and_sidecar(&mut lane.ps, ordinal, followed.0, "eng", false);
        assert!(!lane.fly(), "the server refused the rebuild");
        assert_eq!((cur_audio_sid(&lane.ps), on_screen(&lane)), (HELD_AUDIO, (HELD_SUB, true)), "after {followed:?}");
        crate::player::sidecar::reset();
        lane.finish();
    }
}

/// **The mode half.** What a refusal puts back is the subtitle AND how it was chosen: Forced only left
/// for a burn is Forced only again, and one entered on a burn is not. Forced only's own in-place commits
/// record the mode with the track, whether they apply at once or while the refused claim flies.
#[test]
fn a_refused_rebuild_puts_the_subtitle_mode_back() {
    let forced_only = |lane: &mut Lane, ordinal, id, drawable| {
        commit_forced_only_pick(&mut lane.ps, ordinal, id, drawable, "eng", true);
    };
    let shown = |lane: &Lane| (lane.ps.cur_sub_sid, cur_sub_mode(&lane.ps));

    let mut lane = Lane::start(FlightRig::start);
    forced_only(&mut lane, -1, HELD_SUB, true);
    assert!(claim_route_action().is_none(), "setup: applied in place");
    lane.rig.refuse_decisions(1);
    lane.burn_pick();
    assert_eq!(shown(&lane), (BURN_SUB, SubMode::Track), "setup: the pick leaves Forced only");
    assert!(!lane.fly(), "the server refused the rebuild");
    assert_eq!(shown(&lane), (HELD_SUB, SubMode::ForcedOnly), "leaving Forced only");
    lane.finish();

    let mut lane = Lane::start(FlightRig::start);
    lane.rig.refuse_decisions(1);
    forced_only(&mut lane, 2, BURN_SUB, false);
    assert_eq!(shown(&lane), (BURN_SUB, SubMode::ForcedOnly), "setup: the pick enters Forced only");
    assert!(!lane.fly(), "the server refused the rebuild");
    assert_eq!(shown(&lane), (HELD_SUB, SubMode::Track), "entering Forced only");
    lane.finish();

    let mut lane = Lane::start(FlightRig::start);
    lane.rig.refuse_decisions(1);
    lane.rig.hold_answers();
    lane.burn_pick();
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &action, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    forced_only(&mut lane, -1, HELD_SUB, true);
    lane.rig.release_answers();
    let (action, tail) = lane.await_landing();
    assert!(!lane.settle(&action, tail), "the server refused the rebuild");
    assert_eq!(shown(&lane), (HELD_SUB, SubMode::ForcedOnly), "Forced only picked while the claim flew");
    lane.finish();
}

/// **A quality change is not an audio pick.** One queued before a direct play's first frame leaves the
/// audio alone, so the forced track the container's names reveal on that frame is what plays: refused,
/// the change takes back its own ceiling and not the track, which nothing would look for again.
#[test]
fn a_refused_quality_change_keeps_the_forced_track_the_names_revealed() {
    const FORCED: i64 = 55_003;
    let unnamed = |id: i64| plx_data::metadata::Stream {
        id, lang_code: "eng".into(), codec: "srt".into(), ..Default::default()
    };
    let item = plx_data::metadata::PlayingItem {
        audio: vec![eac3_track()],
        ..plx_data::metadata::PlayingItem::with_subs(vec![unnamed(55_001), unnamed(FORCED)])
    };
    let memo = SubtitleMemo::ForcedOnly { lang: "eng".into() };
    let mut lane = Lane::start(FlightRig::start_direct);
    let mut ctx = TrackContext::of_landing(&item, "eng", Some(&memo));
    ctx.owe_rematch(Some(&memo), 0);
    lane.ps.track_ctx = Some(ctx);
    lane.ps.sub_mode = SubMode::ForcedOnly;
    lane.ps.cur_sub_sid = 0;
    lane.ps.cur_src = (28_000, 1_920, 1_080);
    commit_in_place_route_projection(&lane.ps, false);

    lane.rig.refuse_decisions(1);
    apply_quality_choice(&mut lane.ps, Quality::P720);
    assert!(pending_user_route_intent(UserRouteIntent::Retranscode), "setup: the change waits for a rebuild");
    publish_container_names(&mut lane.ps, &["", "Forced"]);
    on_decoded_frame(&mut lane.ps);
    assert_eq!((lane.ps.cur_sub_sid, lane.ps.cur_sub_ordinal), (FORCED, 1), "setup: the names reveal the track");

    assert!(!lane.fly(), "the server refused the rebuild");
    assert_eq!((lane.ps.cur_sub_sid, lane.ps.cur_sub_ordinal), (FORCED, 1), "the track is still shown");
    assert_eq!(lane.ps.cur_contract.ceiling, None, "and the refused quality is not the route's");
    lane.finish();
}

/// The same pick, accepted: remembered when its claim is prepared, and the server's selection is the
/// pick's.
#[test]
fn an_accepted_rebuild_pick_is_remembered_when_its_claim_is_prepared() {
    let mut lane = Lane::start(FlightRig::start);
    lane.burn_pick();
    assert_eq!(lane.remembered(), None, "still only a pick");
    assert!(lane.fly(), "the server accepted the rebuild");
    assert_eq!(lane.remembered(), Some(TrackMemoryEntry::new(MACHINE, SHOW, None, Some(english_track()))));
    assert_eq!(lane.selection(), Some((Some(HELD_AUDIO), Some(BURN_SUB))), "the PUT the server answered");
    lane.finish();
}

/// A native pick asks the server for no conversion, so nothing can refuse it: remembered at commit.
#[test]
fn a_native_pick_is_remembered_at_commit() {
    let mut lane = Lane::start(FlightRig::start_direct);
    assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 1), Some(japanese_eac3())));
    assert_eq!(
        lane.remembered(),
        Some(TrackMemoryEntry::new(MACHINE, SHOW, Some(japanese_eac3()), None)),
        "written at commit, as before",
    );
    lane.finish();
}

/// A pick made while its claim's answer is outstanding is superseded (the Engine is torn down for an
/// app switch): nothing is written back and nothing is remembered, the pick being owed again to the
/// next claim.
#[test]
fn a_superseded_pick_restores_nothing() {
    let mut lane = Lane::start(FlightRig::start);
    lane.rig.refuse_decisions(1);
    lane.rig.hold_answers();
    lane.burn_pick();
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &action, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    lane.wait_for_puts(1);
    begin_engine_teardown(true);
    lane.rig.release_answers();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while take_ready_flight_count(&mut lane.ps) == 0 && std::time::Instant::now() < deadline {
        discard_stale_flight_landing();
        std::thread::sleep(Duration::from_millis(2));
    }
    plx_base::task::drain_workers_for_test();

    assert_eq!(lane.puts().len(), 1, "nothing was written back for a claim nobody owns: {:?}", lane.puts());
    assert_eq!(lane.remembered(), None);
    assert!(pending_user_route_intent(UserRouteIntent::Retranscode), "the pick is owed again");
    lane.finish();
}

/// How many landings `take_ready_flight` yields on this frame (0 for none or a discarded stale one).
fn take_ready_flight_count(ps: &mut PlaybackSession) -> usize {
    let _frame = plx_base::task::FrameScope::enter();
    usize::from(take_ready_flight(ps, false).is_some())
}

/// A pick made while an earlier claim flies keeps its memo until its own claim lands: only the claim
/// that landed wrote.
#[test]
fn a_pick_queued_behind_a_flight_keeps_its_memo_until_its_own_claim_lands() {
    let mut lane = Lane::start(FlightRig::start);
    lane.burn_pick();
    let first = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &first, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    // The viewer then picks audio while the first claim's answer is outstanding.
    let spanish = AudioMemo { lang: "spa".into(), ..japanese_eac3() };
    assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 2), Some(spanish.clone())));
    let (action, tail) = lane.await_landing();
    assert!(lane.settle(&action, tail), "the burn was accepted");
    // The prepared route starts, which is what lets the next pick's claim begin.
    {
        let _frame = plx_base::task::FrameScope::enter();
        settle_pending_native_start(&mut lane.ps, RouteStartResult::Started);
    }
    assert_eq!(
        lane.remembered(),
        Some(TrackMemoryEntry::new(MACHINE, SHOW, None, Some(english_track()))),
        "only the claim that landed wrote: the audio pick is still waiting for its own",
    );
    assert!(lane.fly(), "the audio rebuild is accepted");
    assert_eq!(
        lane.remembered(),
        Some(TrackMemoryEntry::new(MACHINE, SHOW, Some(spanish), Some(english_track()))),
    );
    lane.finish();
}

/// **The race.** A pick made in place while the refused claim flew is the newer word: the restore does
/// not undo it.
#[test]
fn a_native_pick_after_a_refused_claim_wins() {
    let mut lane = Lane::start(FlightRig::start);
    lane.rig.refuse_decisions(1);
    lane.rig.hold_answers();
    lane.burn_pick();
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &action, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    lane.wait_for_puts(1);
    // While the answer is outstanding the viewer turns subtitles Off: applied in place on the remux,
    // PUT through the serial queue.
    commit_subtitle_pick(&mut lane.ps, -1, 0, false, Some(SubtitleMemo::Off));
    lane.rig.release_answers();
    let (action, tail) = lane.await_landing();
    assert!(is_rejected(&tail), "{tail:?}");
    lane.settle(&action, tail);
    lane.wait_for_puts(2);
    plx_base::task::drain_workers_for_test();

    let puts = lane.puts();
    assert_eq!(puts.len(), 2, "no restore after the newer pick: {puts:?}");
    assert_eq!(param(&puts[1], "subtitleStreamID"), Some("0"), "Off is the last word: {puts:?}");
    assert_eq!((lane.ps.cur_sub_sid, crate::player::sidecar::selected()), (0, false), "the refusal leaves Off on screen");
    lane.finish();
}

/// **The race, per field.** An in-place subtitle pick queued while a refused AUDIO rebuild flies carries
/// the pending audio in its own PUT, so the selection the main thread holds has moved on both fields. The
/// audio is still the refused pick's and is put back; the subtitle is the newer word and is kept.
#[test]
fn a_refused_audio_rebuild_is_undone_under_an_in_place_subtitle_pick() {
    let mut lane = Lane::start(FlightRig::start);
    lane.ps.auto_original = Some(test_original_candidate(Some(2)));
    commit_in_place_route_projection(&lane.ps, false);
    lane.rig.refuse_decisions(1);
    lane.rig.hold_answers();
    let spanish = AudioMemo { lang: "spa".into(), ..japanese_eac3() };
    assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 2), Some(spanish)));
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &action, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    lane.wait_for_puts(1);
    commit_subtitle_pick(&mut lane.ps, -1, 0, false, Some(SubtitleMemo::Off));
    lane.rig.release_answers();
    let (action, tail) = lane.await_landing();
    assert!(is_rejected(&tail), "{tail:?}");
    lane.settle(&action, tail);
    lane.wait_for_puts(3);
    plx_base::task::drain_workers_for_test();

    let puts = lane.puts();
    assert_eq!(puts.len(), 3, "the pick's PUT, the in-place PUT, the restore: {puts:?}");
    assert_eq!(param(&puts[0], "audioStreamID"), Some("36016"), "{}", puts[0]);
    assert_eq!(param(&puts[1], "subtitleStreamID"), Some("0"), "{}", puts[1]);
    assert_eq!(param(&puts[2], "audioStreamID"), Some("36014"), "the refused audio goes back: {}", puts[2]);
    assert_eq!(param(&puts[2], "subtitleStreamID"), None, "the newer subtitle is left alone: {}", puts[2]);
    assert_eq!(lane.selection(), Some((Some(HELD_AUDIO), Some(0))), "the audio is the earlier one, the subtitle the viewer's Off");
    assert_eq!(
        lane.remembered(),
        Some(TrackMemoryEntry::new(MACHINE, SHOW, None, Some(SubtitleMemo::Off))),
        "the refused audio pick is not remembered, the applied Off is"
    );
    assert_eq!(cur_audio_sid(&lane.ps), HELD_AUDIO);
    assert_eq!((lane.ps.cur_sub_sid, crate::player::sidecar::selected()), (0, false), "the refusal leaves Off on screen");
    assert_eq!(lane.ps.auto_original.as_ref().and_then(|c| c.subtitle_ordinal), None, "and on the Original it can return to");
    lane.finish();
}

/// **Newest pick wins in the memory too.** A subtitle applied in place while an older burn's claim flies
/// is the viewer's latest choice: the burn's claim, accepted afterwards, must not overwrite it.
#[test]
fn an_accepted_rebuild_does_not_overwrite_a_newer_in_place_pick() {
    let mut lane = Lane::start(FlightRig::start);
    lane.rig.hold_answers();
    lane.burn_pick();
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &action, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    lane.wait_for_puts(1);
    commit_subtitle_pick(&mut lane.ps, -1, 0, false, Some(SubtitleMemo::Off));
    assert_eq!(lane.remembered(), Some(TrackMemoryEntry::new(MACHINE, SHOW, None, Some(SubtitleMemo::Off))), "Off applied at once");
    lane.rig.release_answers();
    let (action, tail) = lane.await_landing();
    assert!(!is_rejected(&tail), "{tail:?}");
    assert!(lane.settle(&action, tail), "the older burn was accepted");
    assert_eq!(
        lane.remembered(),
        Some(TrackMemoryEntry::new(MACHINE, SHOW, None, Some(SubtitleMemo::Off))),
        "the viewer's newer Off stays the show's memory"
    );
    lane.finish();
}

/// The same for audio, at the reducer: a rebuild pick still waiting for its claim is superseded by a
/// native pick of the same half made before the claim, which writes at once.
#[test]
fn an_accepted_rebuild_does_not_overwrite_a_newer_native_audio_pick() {
    let mut lane = Lane::start(FlightRig::start_direct);
    let spanish = AudioMemo { lang: "spa".into(), codec: "dts".into(), ..japanese_eac3() };
    let dts = CarriedAudio { codec: "dts".into(), channels: 6, ..eac3(36_016, 2) };
    assert!(commit_audio_pick(&mut lane.ps, dts, Some(spanish)));
    assert_eq!(lane.remembered(), None, "the conversion's pick waits for its claim");
    assert!(commit_audio_pick(&mut lane.ps, eac3(36_017, 3), Some(japanese_eac3())));
    assert_eq!(lane.remembered(), Some(TrackMemoryEntry::new(MACHINE, SHOW, Some(japanese_eac3()), None)), "the native pick writes at once");
    let action = claim_route_action().expect("claim");
    assert!(finish_route_action(&mut lane.ps, &action, RouteApplyResult::Prepared));
    assert_eq!(
        lane.remembered(),
        Some(TrackMemoryEntry::new(MACHINE, SHOW, Some(japanese_eac3()), None)),
        "the older conversion's memo was superseded"
    );
    lane.finish();
}

/// **One ordered channel.** A claim worker's PUT is queued behind what the serial selection worker holds
/// (a refused claim's restore, an in-place pick) and the worker waits for it: sent directly it could
/// overtake the restore queued before it, and the server would end on the pick the restore was undoing.
#[test]
fn a_claim_workers_put_waits_behind_a_queued_restore() {
    let lane = Lane::start(FlightRig::start);
    let sid = cur_sid(&lane.ps);
    lane.rig.hold_answers();
    // The serial worker is busy with an earlier PUT (held at the server), the restore waits behind it.
    assert!(queue_selection(sid, PART, 36_015, plx_plex::plex::SubtitleSelection::Stream(HELD_SUB), false));
    lane.wait_for_puts(1);
    assert!(queue_selection(sid, PART, HELD_AUDIO, plx_plex::plex::SubtitleSelection::Unchanged, false), "the restore");
    let claim = std::thread::spawn(move || {
        put_selection(&plx_base::task::OffFrame::for_test(), sid, PART, 36_017, plx_plex::plex::SubtitleSelection::Stream(HELD_SUB))
    });
    let deadline = std::time::Instant::now() + Duration::from_millis(300);
    while selection_queue().pending.len() < 2 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    lane.rig.release_answers();
    assert!(claim.join().expect("the claim worker").is_some(), "the PUT was answered");
    lane.wait_for_puts(3);
    let audio: Vec<_> = lane.puts().iter().map(|p| param(p, "audioStreamID").unwrap_or("-").to_owned()).collect();
    assert_eq!(audio, ["36015", "36014", "36017"], "the restore is sent before the claim's PUT: {:?}", lane.puts());
    lane.finish();
}

/// A refused rebuild with a second rebuild pick queued behind it: the restore is sent first and the
/// server ends on the second pick, which is what `server_selection` says it holds.
#[test]
fn a_second_rebuild_pick_queued_behind_a_refused_one_ends_the_server_on_it() {
    let mut lane = Lane::start(FlightRig::start);
    lane.rig.refuse_decisions(1);
    assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 2), Some(japanese_eac3())));
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &action, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    let (action, tail) = lane.await_landing();
    assert!(is_rejected(&tail), "{tail:?}");
    lane.settle(&action, tail);
    // The refusal queued its restore; the viewer's next pick is claimed at once, while it may still be
    // on its way to the server.
    let spanish = AudioMemo { lang: "spa".into(), ..japanese_eac3() };
    assert!(commit_audio_pick(&mut lane.ps, eac3(36_017, 3), Some(spanish.clone())));
    assert!(lane.fly(), "the second pick's rebuild is accepted");
    plx_base::task::drain_workers_for_test();

    let audio: Vec<_> = lane.puts().iter().map(|p| param(p, "audioStreamID").unwrap_or("-").to_owned()).collect();
    assert_eq!(audio, ["36016", "36014", "36017"], "pick, its restore, then the second pick: {:?}", lane.puts());
    assert_eq!(lane.selection(), Some((Some(36_017), Some(HELD_SUB))), "what the server holds");
    assert_eq!(
        lane.remembered(),
        Some(TrackMemoryEntry::new(MACHINE, SHOW, Some(spanish), None)),
        "only the pick the server accepted is remembered"
    );
    lane.finish();
}

/// **An in-place subtitle PUT names the subtitle only.** Burn C flies, audio N waits for its claim, an
/// in-place Off is PUT: were that PUT to repeat the pending audio, the server would hold N with no claim
/// to undo it, and N's claim would capture it as the earlier selection and restore nothing when refused.
#[test]
fn an_in_place_subtitle_put_does_not_write_a_pending_audio_pick() {
    let mut lane = Lane::start(FlightRig::start);
    lane.rig.hold_answers();
    lane.burn_pick();
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &action, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    lane.wait_for_puts(1);
    assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 2), Some(japanese_eac3())));
    commit_subtitle_pick(&mut lane.ps, -1, 0, false, Some(SubtitleMemo::Off));
    lane.rig.release_answers();
    let (action, tail) = lane.await_landing();
    lane.settle(&action, tail);
    if pending_route_start().is_some() {
        let _frame = plx_base::task::FrameScope::enter();
        settle_pending_native_start(&mut lane.ps, RouteStartResult::Started);
    }
    lane.wait_for_puts(2);
    assert_eq!(param(&lane.puts()[1], "audioStreamID"), None, "the in-place PUT names no audio: {:?}", lane.puts());
    assert_eq!(param(&lane.puts()[1], "subtitleStreamID"), Some("0"));
    assert_eq!(lane.selection().map(|s| s.0), Some(Some(HELD_AUDIO)), "the server still holds the earlier audio");

    // The audio pick's own claim is refused and puts the earlier audio back.
    lane.rig.refuse_decisions(1);
    assert!(!lane.fly(), "refused");
    plx_base::task::drain_workers_for_test();
    let puts = lane.puts();
    let last = puts.last().expect("a PUT");
    assert_eq!(param(last, "audioStreamID"), Some("36014"), "the refused audio goes back: {puts:?}");
    assert_eq!(param(last, "subtitleStreamID"), None, "{puts:?}");
    assert_eq!(lane.selection(), Some((Some(HELD_AUDIO), Some(0))));
    lane.finish();
}

/// A send that panics must not strand the serial queue: its waiter is released (a PUT that did not
/// happen), a waiter behind it is not left waiting for a thread that is gone, and the next
/// `put_selection` is served by a fresh worker.
#[test]
fn a_panicking_send_releases_its_waiters_and_the_next_put_gets_a_fresh_worker() {
    fn panics_on_audio_one(_: &plx_base::task::OffFrame, req: &QueuedSelection) -> bool {
        assert_ne!(req.aud, 1, "the send panicked");
        true
    }
    let lane = Lane::start(FlightRig::start);
    let sid = cur_sid(&lane.ps);
    let (first, first_answer) = std::sync::mpsc::sync_channel(1);
    let (second, second_answer) = std::sync::mpsc::sync_channel(1);
    assert!(enqueue_selection_via(panics_on_audio_one, sid, PART, 1, plx_plex::plex::SubtitleSelection::Stream(HELD_SUB), false, Some(first)));
    assert!(enqueue_selection_via(panics_on_audio_one, sid, PART, 2, plx_plex::plex::SubtitleSelection::Stream(HELD_SUB), false, Some(second)));
    let wait = Duration::from_secs(5);
    // The panicked request's sender dropped with the unwind: no answer, which a waiter reads as "not sent".
    assert!(matches!(first_answer.recv_timeout(wait), Err(std::sync::mpsc::RecvTimeoutError::Disconnected)));
    // The one behind it was either released or served by a fresh worker; never left waiting.
    assert!(!matches!(second_answer.recv_timeout(wait), Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
    let deadline = std::time::Instant::now() + wait;
    while !selection_queue_idle() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(selection_queue_idle(), "the queue is not stuck behind a dead worker");
    let put = put_selection(&plx_base::task::OffFrame::for_test(), sid, PART, HELD_AUDIO, plx_plex::plex::SubtitleSelection::Stream(HELD_SUB));
    assert!(put.is_some(), "the next PUT gets a fresh worker and is answered");
    lane.finish();
}

/// **An Original recovery that is refused** writes back the candidate's PUT: with nothing owed the
/// refusal is a plain rejection and one restore (the candidate's audio, which the viewer never chose).
#[test]
fn a_refused_original_recovery_puts_the_previous_selection_back() {
    let mut lane = Lane::start(FlightRig::start);
    FlightRig::offer_original(&mut lane.ps, false);
    lane.rig.refuse_decisions(1);
    FlightRig::queue_manual_original(&lane.ps, false);
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_recover_original_claim(&mut lane.ps, &action, OFFSET_SECS, RecoveryCause::ManualOriginal, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    let (action, tail) = lane.await_landing();
    assert!(is_rejected(&tail), "{tail:?}");
    lane.settle(&action, tail);
    plx_base::task::drain_workers_for_test();
    let puts = lane.puts();
    assert!(!puts.is_empty(), "the recovery wrote the candidate's selection: {puts:?}");
    assert_eq!(puts.len(), 2, "the candidate's PUT, then its undoing: {puts:?}");
    assert_eq!(param(&puts[0], "audioStreamID"), Some("42"), "{}", puts[0]);
    assert_eq!(param(&puts[1], "audioStreamID"), Some("36014"), "the earlier audio goes back: {}", puts[1]);
    assert_eq!(param(&puts[1], "subtitleStreamID"), None, "the subtitle was not changed: {}", puts[1]);
    assert_eq!(lane.selection(), Some((Some(HELD_AUDIO), Some(HELD_SUB))), "the value the server holds again");
    lane.finish();
}

/// **A displaced pick under a refused Original**: the Original is refused, and so is the rebuild the
/// pick is owed. Nothing the claim wrote stays, and the pick is not remembered.
#[test]
fn a_refused_original_with_a_displaced_pick_restores_and_remembers_nothing() {
    let mut lane = Lane::start(FlightRig::start);
    FlightRig::offer_original(&mut lane.ps, false);
    lane.burn_pick();
    lane.rig.refuse_decisions(2);
    FlightRig::queue_manual_original(&lane.ps, true);
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_recover_original_claim(&mut lane.ps, &action, OFFSET_SECS, RecoveryCause::ManualOriginal, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    let (action, tail) = lane.await_landing();
    assert!(is_rejected(&tail), "{tail:?}");
    lane.settle(&action, tail);
    plx_base::task::drain_workers_for_test();
    assert_eq!(lane.remembered(), None, "the refused pick was never the show's choice");
    assert_eq!(lane.selection(), Some((Some(HELD_AUDIO), Some(HELD_SUB))), "the selection the server held before");
    lane.finish();
}

/// **An Original recovery that is ACCEPTED lands through `original_tail`**, which never reaches
/// `finish_route_action(.., Prepared)`: the pick a displaced rebuild carried is remembered there.
#[test]
fn an_accepted_displaced_pick_landing_as_an_original_trial_is_remembered() {
    let mut lane = Lane::start(FlightRig::start);
    FlightRig::offer_original(&mut lane.ps, false);
    lane.burn_pick();
    FlightRig::queue_manual_original(&lane.ps, true);
    assert_eq!(lane.remembered(), None);
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_recover_original_claim(&mut lane.ps, &action, OFFSET_SECS, RecoveryCause::ManualOriginal, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    let (_, tail) = lane.await_landing();
    assert!(matches!(tail, ClaimTail::Original(_)), "{tail:?}");
    assert_eq!(
        lane.remembered(),
        Some(TrackMemoryEntry::new(MACHINE, SHOW, None, Some(english_track()))),
        "accepted by the server, so remembered",
    );
    lane.finish();
}

/// The embedded track the live remux draws ([`FlightRig::draw_embedded_subtitle`]) and another one.
const DRAWN: (i32, i64) = (2, 77);
const OTHER: (i32, i64) = (5, 78);

/// A lane whose remux draws the embedded track [`DRAWN`].
fn drawing_lane() -> Lane {
    let mut lane = Lane::start(FlightRig::start);
    FlightRig::draw_embedded_subtitle(&mut lane.ps);
    plx_base::task::drain_workers_for_test();
    lane
}

/// **The renderer half.** The retained remux carries only the earlier track, so a refused switch to
/// another embedded track gives the renderer that track back with the menu.
#[test]
fn a_refused_track_switch_keeps_the_earlier_track_drawn() {
    let mut lane = drawing_lane();
    lane.rig.refuse_decisions(1);
    commit_subtitle_and_sidecar(&mut lane.ps, OTHER.0, OTHER.1, None, String::new(), None);
    assert!(!lane.fly(), "the server refused the rebuild");
    assert_eq!((lane.ps.cur_sub_ordinal, lane.ps.cur_sub_sid), DRAWN, "the menu's selection");
    assert_eq!(crate::player::desired_sub_idx(), DRAWN.0, "and the renderer's");
    crate::player::request_subtitle(-1);
    lane.finish();
}

/// The same refusal over a sidecar: the pick dropped the file, so the refusal draws it again.
#[test]
fn a_refused_embedded_pick_gives_the_sidecar_back() {
    let mut lane = drawing_lane();
    let key = "/library/streams/55".to_string();
    let item = plx_data::metadata::PlayingItem::with_subs(vec![plx_data::metadata::Stream {
        id: HELD_SUB, codec: "srt".into(), external: true, key: key.clone(), ..Default::default()
    }]);
    lane.ps.track_ctx = Some(TrackContext::of_landing(&item, "", None));
    commit_subtitle_and_sidecar(&mut lane.ps, -1, HELD_SUB, Some(key), "srt".into(), None);
    assert!(crate::player::sidecar::selected(), "fixture: the sidecar is drawn");
    lane.rig.refuse_decisions(1);
    commit_subtitle_and_sidecar(&mut lane.ps, OTHER.0, OTHER.1, None, String::new(), None);
    assert!(!crate::player::sidecar::selected());
    assert!(!lane.fly());
    assert_eq!((lane.ps.cur_sub_sid, lane.ps.cur_sub_sidecar), (HELD_SUB, true));
    assert!(crate::player::sidecar::selected(), "the file is drawn again");
    assert_eq!(crate::player::desired_sub_idx(), -1, "and no embedded track beside it");
    plx_base::task::drain_workers_for_test();
    crate::player::sidecar::reset();
    lane.finish();
}

/// **A pick applied in place is the route's, whatever the stream was doing.** Made while a rebuild flies
/// or its stream starts, it is newer than what that rebuild was claimed with, so the next refusal puts it
/// back, not the Forced only it replaced.
#[test]
fn a_refusal_keeps_the_subtitle_picked_in_place_before_it() {
    let shown = |lane: &Lane| (lane.ps.cur_sub_sid, cur_sub_mode(&lane.ps));
    let start = || {
        let mut lane = Lane::start(FlightRig::start);
        commit_forced_only_pick(&mut lane.ps, -1, HELD_SUB, true, "eng", true);
        lane.ps.auto_original = Some(test_original_candidate(Some(2)));
        publish_applied_route_projection(&lane.ps);
        lane
    };
    let leave_in_place = |lane: &mut Lane, (id, drawable)| {
        commit_subtitle_pick(&mut lane.ps, -1, id, drawable, None);
        assert!(!pending_user_route_intent(UserRouteIntent::Retranscode), "setup: applied in place");
    };
    let refuse_a_burn = |lane: &mut Lane| {
        lane.rig.refuse_decisions(1);
        lane.burn_pick();
        assert!(!lane.fly(), "the server refused the burn");
    };

    for (pick, kept) in [((HELD_SUB, true), SubMode::Track), ((0, false), SubMode::Off)] {
        let mut lane = start();
        lane.rig.hold_answers();
        assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 2), None));
        lane.launch();
        leave_in_place(&mut lane, pick);
        lane.rig.release_answers();
        assert!(lane.land(), "the audio rebuild was accepted");
        settle_pending_native_start(&mut lane.ps, RouteStartResult::Started);
        refuse_a_burn(&mut lane);
        assert_eq!(shown(&lane), (pick.0, kept), "picked while an accepted claim flew");
        assert_eq!(cur_audio_sid(&lane.ps), 36_016, "over the audio that claim brought");
        assert_eq!(lane.ps.auto_original.as_ref().and_then(|c| c.subtitle_ordinal), None, "and on the Original");
        lane.finish();
    }

    let mut lane = start();
    lane.rig.refuse_decisions(1);
    lane.rig.hold_answers();
    lane.seek();
    leave_in_place(&mut lane, (HELD_SUB, true));
    lane.rig.release_answers();
    assert_eq!(lane.await_seek(), SeekVerdict::Refused);
    refuse_a_burn(&mut lane);
    assert_eq!(shown(&lane), (HELD_SUB, SubMode::Track), "picked while a refused seek flew");
    lane.finish();

    let mut lane = start();
    lane.seek();
    assert!(matches!(lane.await_seek(), SeekVerdict::Install(_)));
    leave_in_place(&mut lane, (HELD_SUB, true));
    settle_pending_native_start(&mut lane.ps, RouteStartResult::Started);
    refuse_a_burn(&mut lane);
    assert_eq!(shown(&lane), (HELD_SUB, SubMode::Track), "picked while the stream started");
    lane.finish();
}

/// Try again after a refusal asks for the source pair it asked for before the pick, in the mode that goes
/// with it. The source audio is not always the one the route plays.
#[test]
fn a_retry_after_a_refused_pick_carries_the_pair_put_back() {
    const SOURCE_AUDIO: i64 = 36_099;
    let mut lane = Lane::start(FlightRig::start);
    lane.ps.source_selection = Some(SourceSelection {
        server: ServerId::UNSET, part_id: 7, audio_sid: SOURCE_AUDIO, subtitle_sid: HELD_SUB,
        audio_contract: Default::default(),
    });
    commit_forced_only_pick(&mut lane.ps, -1, HELD_SUB, true, "eng", true);
    let audio = |lane: &mut Lane| assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 2), None));
    for pick in [audio, Lane::burn_pick] {
        lane.rig.refuse_decisions(1);
        pick(&mut lane);
        assert!(!lane.fly(), "the server refused the pick");
        let retry = current_retry_context(&lane.ps, 0);
        assert_eq!(retry.selection.map(|s| (s.audio_sid, s.sub_sid)), Some((SOURCE_AUDIO, HELD_SUB)));
        assert_eq!(retry.sub_mode, SubMode::ForcedOnly);
    }
    lane.rig.refuse_decisions(1);
    lane.rig.hold_answers();
    audio(&mut lane);
    lane.launch();
    commit_subtitle_pick(&mut lane.ps, -1, 0, false, None);
    lane.rig.release_answers();
    assert!(!lane.land(), "the server refused the audio");
    let retry = current_retry_context(&lane.ps, 0).selection.map(|s| (s.audio_sid, s.sub_sid));
    assert_eq!(retry, Some((SOURCE_AUDIO, 0)), "Off, picked in place meanwhile, brings no refused audio");
    lane.finish();
}

/// **The forced track of an audio still to be taken is not the accepted one's.** Japanese flies, the viewer
/// goes back to English before it lands, and the server takes the first and refuses the second.
#[test]
fn a_refused_way_back_keeps_the_forced_track_of_the_accepted_audio() {
    let track = |id: i64, lang: &str| plx_data::metadata::Stream { id, lang_code: lang.into(), ..Default::default() };
    let file = |id: i64, lang: &str| plx_data::metadata::Stream {
        codec: "srt".into(), forced: true, external: true, key: format!("/library/streams/{id}"), ..track(id, lang)
    };
    let item = plx_data::metadata::PlayingItem {
        audio: vec![track(HELD_AUDIO, "eng"), track(36_016, "jpn")],
        ..plx_data::metadata::PlayingItem::with_subs(vec![file(HELD_SUB, "eng"), file(56, "jpn")])
    };
    let mut lane = Lane::start(FlightRig::start);
    lane.ps.track_ctx = Some(TrackContext::of_landing(&item, "eng", None));
    lane.ps.source_selection = Some(SourceSelection {
        server: ServerId::UNSET, part_id: 7, audio_sid: HELD_AUDIO, subtitle_sid: HELD_SUB,
        audio_contract: Default::default(),
    });
    commit_forced_only_and_sidecar(&mut lane.ps, -1, HELD_SUB, "eng", false);
    lane.rig.hold_answers();
    assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 2), None));
    assert_eq!(lane.ps.cur_sub_sid, 56, "setup: Forced only follows the audio");
    lane.launch();
    assert!(commit_audio_pick(&mut lane.ps, eac3(HELD_AUDIO, 0), None));
    assert_eq!(lane.ps.cur_sub_sid, HELD_SUB, "setup: and back");
    // OK on the checked Forced only row, which changes nothing.
    commit_forced_only_and_sidecar(&mut lane.ps, -1, HELD_SUB, "eng", false);
    lane.rig.release_answers();
    assert!(lane.land(), "the first was accepted");
    settle_pending_native_start(&mut lane.ps, RouteStartResult::Started);
    lane.rig.refuse_decisions(1);
    assert!(!lane.fly(), "the second was refused");
    assert_eq!((cur_audio_sid(&lane.ps), lane.ps.cur_sub_sid), (36_016, 56));
    let retry = current_retry_context(&lane.ps, 0).selection.map(|s| (s.audio_sid, s.sub_sid));
    assert_eq!(retry, Some((36_016, 56)), "a retry pairs the forced track with its own audio");
    crate::player::sidecar::reset();
    lane.finish();
}

/// Off, picked in place while the refused switch flew, is the newer word for the renderer too.
#[test]
fn a_refused_track_switch_does_not_draw_over_a_newer_off() {
    let mut lane = drawing_lane();
    lane.rig.refuse_decisions(1);
    lane.rig.hold_answers();
    commit_subtitle_and_sidecar(&mut lane.ps, OTHER.0, OTHER.1, None, String::new(), None);
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &action, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    commit_subtitle_and_sidecar(&mut lane.ps, -1, 0, None, String::new(), None);
    lane.rig.release_answers();
    let (action, tail) = lane.await_landing();
    assert!(is_rejected(&tail), "{tail:?}");
    lane.settle(&action, tail);
    assert_eq!(crate::player::desired_sub_idx(), -1);
    lane.finish();
}

/// **PMS carries the selection it HOLDS, whatever id the query names** (docs/pms-api.md M11). A remux
/// asks for the track only when the server is known to hold it; otherwise the stream comes without
/// one and the side reader reads the right track from the Part. The seek after it asks by the same rule.
#[test]
fn a_track_the_server_did_not_take_is_not_asked_for_inside_the_remux() {
    for fail in [true, false] {
        let mut lane = drawing_lane();
        lane.rig.fail_selection_puts(fail);
        commit_subtitle_and_sidecar(&mut lane.ps, OTHER.0, OTHER.1, None, String::new(), None);
        assert!(lane.fly(), "the rebuild itself is accepted");
        let want = if fail {
            (Some("none".to_owned()), None)
        } else {
            (Some("embedded".to_owned()), Some("78".to_owned()))
        };
        let asked = |line: &str| (param(line, "subtitles").map(str::to_owned), param(line, "subtitleStreamID").map(str::to_owned));
        assert_eq!(asked(lane.rig.decision_requests().last().expect("the pick's decision")), want, "PUT failed: {fail}");
        assert_eq!(asked(&lane.ps.url), want, "the stream's own query");
        {
            let _frame = plx_base::task::FrameScope::enter();
            settle_pending_native_start(&mut lane.ps, RouteStartResult::Started);
        }
        assert!(transcode_seek(&mut lane.ps, 120).is_some(), "the seek is accepted");
        assert_eq!(asked(lane.rig.decision_requests().last().expect("the seek's decision")), want, "seek, PUT failed: {fail}");
        assert_eq!(lane.ps.asked_carried_ordinal, (!fail).then_some(OTHER.0), "what the open is told, PUT failed: {fail}");
        crate::player::request_subtitle(-1);
        lane.finish();
    }
}

/// **Two quick picks.** The stream built for the first one lands while the second is the selection: the
/// open names the first track as the one asked for and the second as the one to read, so the demuxer
/// never takes the first track's text for the second's.
#[test]
fn a_stream_built_for_an_earlier_pick_is_not_opened_as_the_newer_one() {
    const NEWER: (i32, i64) = (6, 79);
    let mut lane = drawing_lane();
    lane.rig.hold_answers();
    commit_subtitle_and_sidecar(&mut lane.ps, OTHER.0, OTHER.1, None, String::new(), None);
    let action = claim_route_action().expect("claim");
    assert!(matches!(
        execute_retranscode_claim(&mut lane.ps, &action, OFFSET_SECS, -1, 0),
        RetranscodeClaimDispatch::Pending
    ));
    commit_subtitle_and_sidecar(&mut lane.ps, NEWER.0, NEWER.1, None, String::new(), None);
    lane.rig.release_answers();
    let (_, tail) = lane.await_landing();
    assert!(!is_rejected(&tail), "{tail:?}");
    assert_eq!(param(&lane.ps.url, "subtitleStreamID"), Some("78"), "fixture: the first pick's stream");
    assert_eq!((lane.ps.cur_sub_ordinal, lane.ps.cur_sub_sid), NEWER, "fixture: under the second pick");
    assert_eq!(asked_carried_ordinal(&lane.ps), Some(OTHER.0));
    assert_eq!(side_reader_target(&lane.ps).map(|t| t.ordinal), Some(NEWER.0));
    crate::player::request_subtitle(-1);
    lane.finish();
}

/// A pick made in place is recorded as the server's when its PUT is QUEUED. A seek asks for the carried
/// track only once that PUT was answered with success.
#[test]
fn a_seek_after_a_failed_queued_put_asks_for_no_carried_track() {
    for fail in [true, false] {
        let mut lane = Lane::start(FlightRig::start);
        lane.rig.fail_selection_puts(fail);
        FlightRig::draw_embedded_subtitle(&mut lane.ps);
        plx_base::task::drain_workers_for_test();
        assert_eq!(lane.ps.server_selection.and_then(|s| s.subtitle), Some(DRAWN.1), "fixture: recorded either way");
        assert!(transcode_seek(&mut lane.ps, 120).is_some(), "the seek is accepted");
        let (wire_sub, wire_id) = if fail { ("none", None) } else { ("embedded", Some("77")) };
        assert_eq!(param(&lane.ps.url, "subtitles"), Some(wire_sub), "PUT failed: {fail}");
        assert_eq!(param(&lane.ps.url, "subtitleStreamID"), wire_id, "PUT failed: {fail}");
        assert_eq!(asked_carried_ordinal(&lane.ps), (!fail).then_some(DRAWN.0), "PUT failed: {fail}");
        crate::player::request_subtitle(-1);
        lane.finish();
    }
}

/// The note that a remembered subtitle cannot be shown keeps Forced only from following the audio into a
/// burn: a refused pick puts it back with the mode.
#[test]
fn a_refused_pick_puts_the_memory_note_back() {
    let mut lane = Lane::start(FlightRig::start);
    commit_forced_only_pick(&mut lane.ps, -1, 0, false, "eng", true);
    lane.ps.cur_memory_note = true;
    publish_applied_route_projection(&lane.ps);
    lane.rig.refuse_decisions(1);
    lane.burn_pick();
    assert!(!cur_memory_note(&lane.ps), "setup: the pick ended the note");
    assert!(!lane.fly(), "the server refused the burn");
    assert_eq!((cur_sub_mode(&lane.ps), cur_memory_note(&lane.ps)), (SubMode::ForcedOnly, true));
    lane.finish();
}

#[path = "decision_carried_pick_finnative_tests.rs"]
mod carried_pick_finnative_tests;

/// Regression test (Discussion #1833): a refused live burn-in retranscode must log the numeric PMS
/// decision codes and safe classification without leaking server prose / paths / tokens, propagate
/// `RetranscodeRefusal::Server(codes)` through `ClaimTail::Rejected`, and publish a `RouteNotice`
/// for the player HUD.
#[test]
fn retranscode_refusal_logs_numeric_decision_codes_without_leaking_prose() {
    plx_base::eventlog::with_private_log(|| {
        let mut lane = Lane::start(FlightRig::start);
        lane.rig.answer_decisions_with(
            br#"{"MediaContainer":{"generalDecisionCode":2000,"transcodeDecisionCode":4007,"transcodeDecisionText":"Cannot convert /private/user/secret.mkv on host-secret","Metadata":[]}}"#,
        );
        // Run `request_retranscode` directly on the test thread so `with_private_log` captures the
        // worker's log line in isolation from any parallel test binary.
        let action_for_log = {
            lane.burn_pick();
            claim_route_action().expect("queued burn claim")
        };
        let inputs = prepare_retranscode_inputs(&lane.ps, &action_for_log.ticket, OFFSET_SECS)
            .expect("retranscode inputs");
        let contract = plain_rebuild_precheck(&mut lane.ps, &action_for_log.ticket).expect("contract");
        let err = request_retranscode(
            &plx_base::task::OffFrame::for_test(),
            &inputs,
            &PutTrail::default(),
            contract,
        )
        .err()
        .expect("server must refuse decision");
        assert_eq!(
            err,
            RetranscodeRefusal::Server(DecisionCodes { general: Some(2000), transcode: Some(4007) })
        );
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(
            log.contains("retranscode decision refused")
                && log.contains("general=Some(2000)")
                && log.contains("transcode=Some(4007)")
                && log.contains("2000/4007"),
            "expected numeric PMS decision codes and safe class in log, got:\n{log}"
        );
        assert!(
            !log.contains("/private/user/secret.mkv") && !log.contains("host-secret"),
            "must never leak raw server prose/paths into event log:\n{log}"
        );
        // Settle the direct claim so the flight test below starts clean from Stable.
        assert!(finish_rejected_route_action(&mut lane.ps, &action_for_log, err));
        assert_eq!(
            route_notice(&lane.ps).map(|n| n.kind),
            Some(RouteNoticeKind::SubtitleRefused(RefusalCause::Unexplained))
        );

        // Now verify the full async worker flight propagates `RetranscodeRefusal::Server(codes)`
        // through `ClaimTail::Rejected` and publishes the HUD notice.
        lane.burn_pick();
        lane.launch();
        let (action, tail) = lane.await_landing();
        assert_eq!(
            tail,
            ClaimTail::Rejected(
                RETRANSCODE_REJECTED,
                RetranscodeRefusal::Server(DecisionCodes { general: Some(2000), transcode: Some(4007) }),
            )
        );
        assert!(!lane.settle(&action, tail));
        assert_eq!(cur_sub_sid(&lane.ps), HELD_SUB, "previous subtitle is restored");
        assert_eq!(
            route_notice(&lane.ps).map(|n| n.kind),
            Some(RouteNoticeKind::SubtitleRefused(RefusalCause::Unexplained))
        );
        lane.finish();
    });
}

/// Refusing a live subtitle pick with `generalDecisionCode == 2007` propagates
/// `RetranscodeRefusal::StreamLimit` and publishes a stream-limit route notice.
#[test]
fn retranscode_stream_limit_refusal_propagates_and_publishes_stream_limit_notice() {
    let mut lane = Lane::start(FlightRig::start);
    lane.rig.answer_decisions_with(
        br#"{"MediaContainer":{"generalDecisionCode":2007,"generalDecisionText":"Playback stopped due to stream limit","Metadata":[]}}"#,
    );
    lane.burn_pick();
    lane.launch();
    let (action, tail) = lane.await_landing();
    assert_eq!(tail, ClaimTail::Rejected(RETRANSCODE_REJECTED, RetranscodeRefusal::StreamLimit));
    assert!(!lane.settle(&action, tail));
    assert_eq!(
        route_notice(&lane.ps).map(|n| n.kind),
        Some(RouteNoticeKind::SubtitleRefused(RefusalCause::StreamLimit))
    );
    lane.finish();
}

/// A pre-selected Detail subtitle withheld on a copy remux survives a later refused live pick
/// (restored by `AppliedSubtitle`) while still publishing the live refusal notice and keeping
/// `cur_memory_note` untouched.
#[test]
fn preselected_subtitle_note_survives_refused_live_pick() {
    let mut lane = Lane::start(FlightRig::start);
    lane.ps.cur_sub_sid = 0;
    lane.ps.cur_preselected_sub_note = true;
    lane.ps.cur_memory_note = false;
    publish_applied_route_projection(&lane.ps);
    lane.rig.refuse_decisions(1);
    lane.burn_pick();
    assert_eq!(cur_subtitle_withheld(&lane.ps), None, "setup: staging a different pick clears the note");
    assert!(!lane.fly(), "server refused the burn");
    assert_eq!(cur_sub_sid(&lane.ps), 0, "Off is restored");
    assert!(!cur_memory_note(&lane.ps), "PR #1870 track-memory note stays false");
    assert_eq!(
        cur_subtitle_withheld(&lane.ps),
        Some(SubtitleWithheld::Preselected),
        "pre-selected note is put back with the restored route"
    );
    assert_eq!(
        route_notice(&lane.ps).map(|n| n.kind),
        Some(RouteNoticeKind::SubtitleRefused(RefusalCause::Unexplained))
    );
    lane.finish();
}

/// Silent background automatic route probes must never publish a user-facing HUD refusal notice.
#[test]
fn automatic_refusal_publishes_no_user_route_notice() {
    let mut lane = Lane::start(FlightRig::start_hls);
    lane.rig.refuse_decisions(1);
    let res = publish_automatic_route_intent(AutomaticRouteIntent::HlsToOriginal {
        ticket: worker_ticket(),
        evidence_kbps: 80_000,
        position_ns: 60_000_000_000,
    });
    assert_eq!(res, AutomaticIntentResult::Accepted);
    let action = claim_route_action().expect("automatic claim");
    assert!(finish_rejected_route_action(&mut lane.ps, &action, RetranscodeRefusal::Other));
    assert_eq!(route_notice(&lane.ps), None, "automatic background refusal must stay silent in HUD");
    lane.finish();
}

/// Stopping playback clears any active one-shot `route_notice` so the next playback's loading screen
/// never flashes the previous item's notice, while keeping `next_notice_serial` strictly monotonic.
#[test]
fn stopped_playback_clears_route_notice_and_keeps_serial_monotonic() {
    let mut ps = PlaybackSession::IDLE;
    ps.push_route_notice(RouteNoticeKind::SubtitleRefused(RefusalCause::Unexplained));
    let first = route_notice(&ps).expect("first notice");
    retire_stopped_playback(&mut ps, StopKind::Visit);
    assert_eq!(route_notice(&ps), None, "stop must clear the outgoing playback's notice");
    ps.push_route_notice(RouteNoticeKind::PreselectedSubtitleWithheld);
    let second = route_notice(&ps).expect("second notice");
    assert!(second.serial > first.serial, "serial must advance past the prior playback: {first:?} -> {second:?}");
}

/// With `ForcedOnly` active, picking a different audio track can derive a new forced subtitle via
/// `follow_audio_with_forced_only`. When PMS refuses that audio rebuild, the HUD notice must blame
/// audio (`AudioRefused`), not subtitles (`SubtitleRefused`).
#[test]
fn refused_audio_rebuild_with_forced_only_derived_subtitle_blames_audio() {
    let mut lane = Lane::start(FlightRig::start);
    lane.ps.sub_mode = SubMode::ForcedOnly;
    lane.ps.cur_sub_sid = HELD_SUB;
    lane.ps.cur_sub_derived = false;
    lane.ps.track_ctx = Some(TrackContext {
        audio: vec![(HELD_AUDIO, "eng".into()), (36_016, "jpn".into())],
        audio_lang: "eng".into(),
        subs: vec![
            plx_data::metadata::Stream {
                id: HELD_SUB,
                lang_code: "eng".into(),
                forced: true,
                codec: "srt".into(),
                ..Default::default()
            },
            plx_data::metadata::Stream {
                id: 96_050,
                lang_code: "jpn".into(),
                forced: true,
                codec: "srt".into(),
                ..Default::default()
            },
        ],
        forced_lang: "eng".into(),
        rematch: None,
    });
    publish_applied_route_projection(&lane.ps);

    lane.rig.refuse_decisions(1);
    assert!(commit_audio_pick(&mut lane.ps, eac3(36_016, 2), Some(japanese_eac3())));
    assert_eq!(cur_sub_sid(&lane.ps), 96_050, "setup: audio pick derived the Japanese forced subtitle");
    assert!(!lane.fly(), "server refused the audio rebuild");
    assert_eq!(
        route_notice(&lane.ps).map(|n| n.kind),
        Some(RouteNoticeKind::AudioRefused(RefusalCause::Unexplained)),
        "expected AudioRefused when ForcedOnly derived the subtitle change, got {:?}",
        route_notice(&lane.ps)
    );
    lane.finish();
}

/// Enhanced `request_retranscode` calls log explicit PMS numeric refusal codes (`2000`) before
/// returning `RetranscodeRefusal::Enhancement`, while ignored `audio=copy` responses stay separate.
#[test]
fn enhanced_retranscode_refusal_logs_numeric_codes_without_logging_ignored_copy() {
    let mut lane = Lane::start(FlightRig::start);
    let action = {
        lane.burn_pick();
        claim_route_action().expect("queued claim")
    };
    let inputs = prepare_retranscode_inputs(&lane.ps, &action.ticket, OFFSET_SECS).expect("inputs");
    let mut contract = plain_rebuild_precheck(&mut lane.ps, &action.ticket).expect("contract");
    contract.audio = plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: false };

    // Case 1: explicit PMS 2000 refusal logs numeric codes before enhancement fallback.
    plx_base::eventlog::with_private_log(|| {
        lane.rig.answer_decisions_with(
            br#"{"MediaContainer":{"generalDecisionCode":2000,"mdeDecisionCode":2000,"transcodeDecisionCode":4020,"transcodeDecisionText":"Server declined /secret/enh","Metadata":[]}}"#,
        );
        let err = request_retranscode(
            &plx_base::task::OffFrame::for_test(),
            &inputs,
            &PutTrail::default(),
            contract,
        )
        .err()
        .expect("enhanced 2000 must refuse");
        assert_eq!(
            err,
            RetranscodeRefusal::Enhancement(Some(DecisionCodes {
                general: Some(2000),
                transcode: Some(4020),
            }))
        );
        assert_eq!(err.cause(Some(true)), RefusalCause::Enhancement);
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(
            log.contains("retranscode decision refused")
                && log.contains("general=Some(2000)")
                && log.contains("transcode=Some(4020)"),
            "expected numeric codes logged for enhanced 2000 refusal, got:\n{log}"
        );
        assert!(!log.contains("/secret/enh"), "must never leak server prose:\n{log}");
    });

    // Case 2: ignored audio=copy (1001) falls back as Enhancement WITHOUT logging a decision refusal.
    plx_base::eventlog::with_private_log(|| {
        lane.rig.answer_decisions_with(
            br#"{"MediaContainer":{"generalDecisionCode":1001,"Metadata":[{"Media":[{"Part":[{"decision":"transcode","Stream":[{"streamType":2,"decision":"copy"}]}]}]}]}}"#,
        );
        let err = request_retranscode(
            &plx_base::task::OffFrame::for_test(),
            &inputs,
            &PutTrail::default(),
            contract,
        )
        .err()
        .expect("ignored audio=copy must refuse enhancement");
        assert_eq!(err, RetranscodeRefusal::Enhancement(None));
        assert_eq!(err.cause(Some(true)), RefusalCause::Enhancement);
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(
            !log.contains("retranscode decision refused"),
            "ignored audio=copy must stay separate from explicit decision refusals:\n{log}"
        );
    });
    // Case 3: enhanced 2000/4010 keeps RetranscodeRefusal::Enhancement(Some(codes)) for retry
    // routing, while surfacing VideoTranscodingOff / VideoTranscodingLimit to the viewer.
    plx_base::eventlog::with_private_log(|| {
        lane.rig.answer_decisions_with(
            br#"{"MediaContainer":{"generalDecisionCode":2000,"mdeDecisionCode":2000,"transcodeDecisionCode":4010,"transcodeDecisionText":"Cannot convert this item. The server has reached its configured limit for maximum simultaneous video transcodes.","Metadata":[]}}"#,
        );
        let err = request_retranscode(
            &plx_base::task::OffFrame::for_test(),
            &inputs,
            &PutTrail::default(),
            contract,
        )
        .err()
        .expect("enhanced 2000/4010 must refuse");
        let codes = DecisionCodes { general: Some(2000), transcode: Some(4010) };
        assert_eq!(err, RetranscodeRefusal::Enhancement(Some(codes)));
        assert_eq!(err.cause(Some(true)), RefusalCause::VideoTranscodingOff);
        assert_eq!(err.cause(Some(false)), RefusalCause::VideoTranscodingLimit);
        assert_eq!(err.cause(None), RefusalCause::Enhancement);
        set_cur_video_remux_only_for_test(&mut lane.ps, true);
        assert!(finish_rejected_route_action(&mut lane.ps, &action, err));
        assert_eq!(
            route_notice(&lane.ps).map(|n| n.kind),
            Some(RouteNoticeKind::SubtitleRefused(RefusalCause::VideoTranscodingOff))
        );
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(
            log.contains("route: refusal cause=video_transcoding_off videoRemuxOnly=true"),
            "expected video_transcoding_off refusal log, got:\n{log}"
        );
    });
    lane.finish();
}

/// Live 4010 refusal splits into `VideoTranscodingOff` vs `VideoTranscodingLimit` using the
/// session's snapshotted `cur_video_remux_only`, keeps `RetranscodeRefusal::Server(codes)`
/// unchanged for flight routing, and logs one-shot `route: refusal cause=... videoRemuxOnly=...`.
#[test]
fn live_4010_refusal_classifies_by_video_remux_only_and_logs_once() {
    let body = br#"{"MediaContainer":{"generalDecisionCode":2000,"transcodeDecisionCode":4010,"transcodeDecisionText":"Cannot convert this item. The server has reached its configured limit for maximum simultaneous video transcodes.","Metadata":[]}}"#;
    let expected_codes = DecisionCodes { general: Some(2000), transcode: Some(4010) };

    for (remux_only, expected_cause, expected_log_cause, expected_log_flag) in [
        (Some(true), RefusalCause::VideoTranscodingOff, "video_transcoding_off", "true"),
        (Some(false), RefusalCause::VideoTranscodingLimit, "video_transcoding_limit", "false"),
        (None, RefusalCause::Unexplained, "unexplained", "unknown"),
    ] {
        plx_base::eventlog::with_private_log(|| {
            let mut lane = Lane::start(FlightRig::start);
            set_cur_video_remux_only_state_for_test(&mut lane.ps, remux_only);
            lane.rig.answer_decisions_with(body);
            lane.burn_pick();
            lane.launch();
            let (action, tail) = lane.await_landing();
            // Zero routing change: flight still receives RetranscodeRefusal::Server(codes).
            assert_eq!(tail, ClaimTail::Rejected(RETRANSCODE_REJECTED, RetranscodeRefusal::Server(expected_codes)));
            assert!(!lane.settle(&action, tail));
            assert_eq!(
                route_notice(&lane.ps).map(|n| n.kind),
                Some(RouteNoticeKind::SubtitleRefused(expected_cause)),
                "remux_only={remux_only:?}"
            );
            let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
            let needle = format!("route: refusal cause={expected_log_cause} videoRemuxOnly={expected_log_flag}");
            assert!(log.contains(&needle), "expected {needle:?} in log:\n{log}");
            lane.finish();
        });
    }
}

/// `video_remux_only` snapshots once from `serverinfo::video_remux_only_of(sid)` into
/// `ResolveEnv` -> `Plan` -> `PlaybackSession.cur_video_remux_only` via `apply_plan`, survives
/// `clear_track_selection` and `publication`, and logs one-shot `route: refusal` on `Server`
/// verdict install.
#[test]
fn video_remux_only_snapshots_from_serverinfo_into_plan_and_session() {
    plx_base::eventlog::with_private_log(|| {
        let _g = plx_base::testlock::serial();
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("remux-snap", "127.0.0.1", 1, "tok", "cid");
        plx_plex::plex::serverinfo::store_facts_for_test(
            sid,
            plx_plex::plex::serverinfo::Subscription::Yes,
            "1.43.6",
            false,
            true,
        );

        let mut ps = PlaybackSession::IDLE;
        let meta = plx_data::stores::metadata::MetadataStore::default();
        let env = ResolveEnv::snapshot(&ps, meta.view(), sid, "rk-1");
        assert_eq!(
            env.video_remux_only,
            Some(true),
            "ResolveEnv::snapshot must capture video_remux_only_known_of(sid)"
        );

        let mut plan = Plan {
            sid,
            video_remux_only: env.video_remux_only,
            verdict: Some(PlayVerdict::Server(
                "limit".into(),
                DecisionCodes { general: Some(2000), transcode: Some(4010) },
            )),
            ..Default::default()
        };
        plan.part_id = 1;
        super::test_support::apply_plan(&mut ps, plan, "rk-1");
        assert!(cur_video_remux_only(&ps), "apply_plan must install cur_video_remux_only");
        assert!(cur_video_remux_only(&ps.publication()), "publication must preserve cur_video_remux_only");

        clear_track_selection(&mut ps);
        assert!(cur_video_remux_only(&ps), "clear_track_selection must never clear cur_video_remux_only");

        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(
            log.contains("route: refusal cause=video_transcoding_off videoRemuxOnly=true"),
            "apply_plan must log one-shot refusal cause on Server verdict install:\n{log}"
        );

        reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    });
}

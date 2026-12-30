//! **The track memory's effects, as a child of [`super`]** (the session-bound half of the memory
//! whose pure half is [`super::super::track_memory`] and [`super::super::plan`]): what the playing
//! session recalls and remembers, and tells the server about a remembered choice.
//!
//! * **Scope and recall**: [`memory_scope`] (whose memory) and the two reads a resolve takes
//!   ([`recalled_track_memory`], [`remembered_subtitle_offset`]) with the offset's one write
//!   ([`persist_subtitle_offset`]).
//! * **The write-back** (W6, WB): the remembered choice a landing applied that the server does not
//!   have yet, parked on the session and sent once on the first decoded frame
//!   ([`ParkedWriteBack`], [`send_parked_write_back`], [`on_decoded_frame`]).
//! * **The picks** the track menu reports, which are remembered when the route took them
//!   ([`commit_audio_pick`], [`commit_subtitle_pick`], [`commit_forced_only_pick`]), and the commits
//!   the playback derives from the Forced only mode, which remember nothing
//!   ([`follow_audio_with_forced_only`], [`rematch_subtitle_with_names`]).
//!
//! The `PlaybackSession` fields these read and write stay in `decision.rs`, where the struct is
//! declared; this file sees them as a child module of it.

use super::*;
use plx_plex::plex::session::prefs::{AudioMemo, SubtitleMemo, TrackMemoryEntry};
use plx_plex::plex::session::{SubtitleOffsetEntry, VersionChoiceEntry};
use super::super::track_memory::{forced_only_shown, memory_show, rematch_with_names, subtitle_pick_changed};

/// **Whose memory this is**: the active profile's key and the machine id of `sid`'s server, the two
/// halves of every key of the memory door. `None` until the server is registered and has said its
/// machine id (a blank one names no server, so nothing could be found or kept under it).
fn memory_scope(sid: ServerId) -> Option<(String, String)> {
    let machine_id = plx_plex::plex::client_for(sid)?.machine_id().to_string();
    if machine_id.is_empty() {
        return None;
    }
    Some((plx_plex::plex::session::current_profile_key(), machine_id))
}

/// **Everything the active profile remembered about its shows on `sid`'s server** (the track
/// memory), through the memory door's mirror. MAIN THREAD, like the rest of the snapshot: the
/// resolve worker must not read the mirror. A play raised off a shelf does not know its show until
/// the item is fetched, so the whole list rides along and `build_stream` picks the entry by
/// `playing.show_rk`. Empty until the server is registered and has said its machine id.
pub(super) fn recalled_track_memory(sid: ServerId) -> Vec<TrackMemoryEntry> {
    let Some((profile, machine_id)) = memory_scope(sid) else {
        return Vec::new();
    };
    recall_all::<TrackMemoryEntry>(&profile)
        .into_iter()
        .filter(|e| e.machine_id == machine_id)
        .collect()
}

/// This profile's remembered subtitle sync-timing correction for `rk` on `sid`'s server, if this
/// television has ever tuned one — the read half of [`persist_subtitle_offset`], through the memory
/// door's mirror ([`recall`]), so a correction made a moment ago is found whether or not its file
/// write has landed yet. `None` when the server is not (yet) registered, which a resolve about to
/// fail for the same reason would find out anyway.
pub(super) fn remembered_subtitle_offset(sid: ServerId, rk: &str) -> Option<i64> {
    let (profile, machine_id) = memory_scope(sid)?;
    recall::<SubtitleOffsetEntry>(&profile, &(machine_id, rk.to_string())).map(|e| e.offset_ms)
}

/// **The version this profile selected, or last played, for `rk` on `sid`'s server** (the
/// `version_choices` tenant of the memory door): what Resume and Play start when they name no
/// version, and what the Detail page's facts line describes. Per ITEM: an episode's choice is that
/// episode's alone, so it is never carried to the next one. `None` when nothing is remembered, the
/// server is not registered yet, or no profile is seated.
pub fn chosen_version(sid: ServerId, rk: &str) -> Option<plx_plex::plex::MediaId> {
    let (profile, machine_id) = memory_scope(sid)?;
    recall::<VersionChoiceEntry>(&profile, &(machine_id, rk.to_string())).map(|e| plx_plex::plex::MediaId(e.media_id))
}

/// Remember that `rk` on `sid`'s server plays `media` from now on (Select Version, or a playback
/// that ran this specific version). Nothing is written when it is already the remembered one.
/// Refused without a seated profile and a registered server, like every write of the door.
pub fn choose_version(sid: ServerId, rk: &str, media: plx_plex::plex::MediaId) -> bool {
    let Some((user, machine_id)) = memory_scope(sid) else {
        return false;
    };
    if chosen_version(sid, rk) == Some(media) {
        return true;
    }
    let rk = rk.to_string();
    let key = (machine_id.clone(), rk.clone());
    remember::<VersionChoiceEntry>(&user, key, move |current| {
        Some(VersionChoiceEntry {
            machine_id: machine_id.clone(),
            rating_key: rk.clone(),
            media_id: media.0,
            extensions: current.map(|e| e.extensions.clone()).unwrap_or_default(),
        })
    })
}

/// **Which version a play asks for**: the caller's own (`Some`: the viewer picked it, so it is
/// remembered), else the remembered one. A remembered id whose media is gone from the item
/// resolves to `None` where the item's versions are `known` (the page that is playing it),
/// so a stale choice plays exactly what no choice would, the automatic default included.
/// Where they are not known the id stands, and the resolve falls back to the default file itself
/// (`route: version N is gone from the item`).
pub(super) fn settle_version(
    sid: ServerId,
    rk: &str,
    asked: Option<plx_plex::plex::MediaId>,
    known: Option<&[plx_data::pms::MediaVersion]>,
) -> Option<plx_plex::plex::MediaId> {
    if let Some(media) = asked {
        choose_version(sid, rk, media);
        return Some(media);
    }
    let stored = chosen_version(sid, rk)?;
    match known {
        Some(versions) if !versions.iter().any(|v| v.id == stored) => None,
        _ => Some(stored),
    }
}

/// Remember the viewer's subtitle sync-timing correction for the CURRENTLY PLAYING item, so the
/// next resume of this exact file starts from where they left it (`remembered_subtitle_offset`'s
/// own doc). It goes through the memory door ([`remember`]): the mirror takes it now, on this
/// thread, and the file write is queued on the storage worker like every other preference edit
/// through the write door (`route::choose`) — the live atomic
/// ([`crate::player::set_subtitle_offset`]) is already applied by the time this queues, so a slow
/// or lost write costs only a restart's worth of memory, never this resume.
pub fn persist_subtitle_offset(ps: &PlaybackSession, offset_ms: i64) {
    let Some((user, machine_id)) = memory_scope(cur_sid(ps)) else {
        return;
    };
    let rk = cur_rk(ps);
    let key = (machine_id.clone(), rk.clone());
    // Only the offset is the viewer's pick: whatever else the entry carries (a key a newer build
    // wrote) is the list's, so it is taken from the entry that is there when this runs.
    remember::<SubtitleOffsetEntry>(&user, key, move |current| {
        (offset_ms != 0).then(|| SubtitleOffsetEntry {
            machine_id: machine_id.clone(),
            rating_key: rk.clone(),
            offset_ms,
            extensions: current.map(|e| e.extensions.clone()).unwrap_or_default(),
        })
    });
}

/// **A remembered choice a landing applied and the server has not been told** (W6), parked on
/// the session until the landing's first decoded frame. Everything the send needs rides here
/// because the playing item moves into the metadata store at the landing: the identity of the
/// route it belongs to, the halves (already filtered by W7 against the Part's own streams) and the
/// selection the viewer was looking at when it landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct ParkedWriteBack {
    sid: ServerId,
    part_id: i64,
    /// The landing's stream URL: the parked write belongs to THAT direct play. A recovery flight, a
    /// quality change or a rebuild that replaced the route in place does not run [`apply_plan`], so
    /// it cannot clear this; the URL (and `is_transcoding`) is how the send knows it is stale.
    url: String,
    audio: Option<i64>,
    subtitle: Option<SubWrite>,
    /// The subtitle the Part already has selected for the viewer (resolve time), if any. An
    /// audio-only write names it unchanged: re-selecting it moves nothing and keeps a downloaded
    /// stream alive (W5), and with none selected the field is omitted so no explicit Off is created.
    keep_subtitle: Option<i64>,
    /// The Part carries an external stream (W5), so a subtitle half is withheld whatever the
    /// subtitle on screen becomes; `subtitle: None` alone cannot say that (a declined memory and a
    /// half PMS already agrees with are `None` too).
    external_on_part: bool,
    /// `(audio, subtitle)` stream ids the viewer had on screen at the landing. Any difference at
    /// the first frame means a pick (or a recovery) took over, and that pick's own PUT carries the
    /// live selection, so there is nothing left to write.
    ///
    /// Read from the SESSION once the landing is complete ([`settle_landing_selection`]), never from
    /// the plan: the landing restores the server's selected sidecar over the plan's `sub_sid`, and
    /// on a direct play that is not a remux (Direct Play = Forced, a Dolby Vision base layer that
    /// cannot stand alone) the plan never names it.
    landed: (i64, i64),
}

/// What [`apply_plan`] parks for `plan` (W6, W7): `plan.write_back` less the halves PMS already
/// agrees with, `None` for a plan that is not a playable landing or has nothing left to write.
///
/// W7 compares each half with the Part's streams in `plan.playing`. An `Id` half is skipped only
/// when that stream is already `selected` AND the playing item was fetched fresh this resolve
/// (`plan.playing_fresh`): a cached detail page may predate an earlier write, and re-sending the
/// selection PMS holds is harmless. An `Off` half is skipped whenever the copy shows nothing selected,
/// fresh or not, so a stale cache can never create an explicit Off.
pub(super) fn parked_write_back(plan: &Plan) -> Option<ParkedWriteBack> {
    let wb = plan.write_back.filter(|_| !plan.url.is_empty() && plan.part_id > 0)?;
    let playing = plan.playing.as_ref()?;
    let fresh = plan.playing_fresh;
    let selected_sub = playing.subs.iter().find(|s| s.selected).map(|s| s.id);
    let audio = wb.audio.filter(|id| !(fresh && playing.audio.iter().any(|a| a.id == *id && a.selected)));
    let subtitle = wb.subtitle.filter(|half| match *half {
        SubWrite::Id(id) => !(fresh && playing.subs.iter().any(|s| s.id == id && s.selected)),
        SubWrite::Off => selected_sub.is_some(),
    });
    if audio.is_none() && subtitle.is_none() {
        return None;
    }
    Some(ParkedWriteBack {
        sid: plan.sid,
        part_id: plan.part_id,
        url: plan.url.clone(),
        audio,
        subtitle,
        keep_subtitle: selected_sub,
        external_on_part: external_on_part(&playing.subs),
        landed: (0, 0),
    })
}

/// Record what the finished landing has on screen as the selection the first frame's two readers
/// hold it to: the parked write ([`ParkedWriteBack::landed`]) and the owed container-name re-match
/// ([`Rematch::landed_sub`]). [`apply_plan`] calls it after the restore of the server's sidecar, the
/// last step that can change `cur_audio` or `cur_sub_sid` before the first frame.
///
/// Both read the SESSION, never the plan: on a direct play that is not a remux the plan names no
/// sidecar (`plan.sub_sid` is 0) while the restore has put one on screen, so a comparison made
/// against the plan would call the landing's own subtitle "changed".
pub(super) fn settle_landing_selection(ps: &mut PlaybackSession) {
    let live = (cur_audio_sid(ps), cur_sub_sid(ps));
    if let Some(parked) = ps.write_back.as_mut() {
        parked.landed = live;
    }
    if let Some(owed) = ps.track_ctx.as_mut().and_then(|c| c.rematch.as_mut()) {
        owed.landed_sub = live.1;
    }
}

/// Why the parked write no longer describes `ps`, if it does not: the ONE predicate both readers of
/// a parked write ask ([`send_parked_write_back`] and [`repoint_parked_subtitle`]), so they never
/// disagree about whether the write will be sent. In this order:
///   - `"the route changed"`: the route it was parked for is gone, a different URL or any transcode
///     (a recovery flight or a rebuild replaced it, and that route's own start PUT is the write, W3);
///   - `"the remembered pick is not shown"`: `cur_memory_note`;
///   - `"the selection on screen changed"`: the selection on screen is no longer the landed one, the
///     viewer picked something, and that pick's PUT already carries the live ids.
fn parked_write_stale(ps: &PlaybackSession, parked: &ParkedWriteBack) -> Option<&'static str> {
    if is_transcoding(ps) || ps.url != parked.url || cur_sid(ps) != parked.sid || cur_part_id(ps) != parked.part_id {
        return Some("the route changed");
    }
    if ps.cur_memory_note {
        return Some("the remembered pick is not shown");
    }
    ((cur_audio_sid(ps), cur_sub_sid(ps)) != parked.landed).then_some("the selection on screen changed")
}

/// Take the parked write if it still describes `ps`; otherwise it is spent: dropped, with the reason
/// logged, and `None`. `Option::take` is the once-per-play guard (W8).
fn take_live_parked_write(ps: &mut PlaybackSession) -> Option<ParkedWriteBack> {
    let parked = ps.write_back.take()?;
    match parked_write_stale(ps, &parked) {
        None => Some(parked),
        Some(why) => {
            crate::player::log(&format!("track-memory: write-back dropped ({why})"));
            None
        }
    }
}

/// **Send the parked write-back, once, on the landing's first decoded frame** (W6). Called by
/// the pump's decoded-frame branch ([`on_decoded_frame`]); MAIN THREAD, and it only QUEUES (the
/// serial selection worker does the PUT), so a slow server never stalls the frame.
///
/// The value is dropped, not sent, when [`parked_write_stale`] says it no longer describes the
/// session: the route changed, a remembered pick is not shown, or the viewer picked something.
///
/// The subtitle field is the half's own id (`0` for Off), else the Part's own selected subtitle,
/// else omitted. It is never `cur_sub_sid`, which on a fall-through can be a pick PMS never had (W2).
pub fn send_parked_write_back(ps: &mut PlaybackSession) {
    let Some(parked) = take_live_parked_write(ps) else {
        return;
    };
    let subtitle = match parked.subtitle {
        Some(SubWrite::Id(id)) => plx_plex::plex::SubtitleSelection::Stream(id),
        Some(SubWrite::Off) => plx_plex::plex::SubtitleSelection::Off,
        None => plx_plex::plex::SubtitleSelection::from_wire_id(parked.keep_subtitle),
    };
    crate::player::log(&format!(
        "track-memory: write-back part={} audio={} sub={}",
        parked.part_id,
        parked.audio.map_or_else(|| "-".to_string(), |a| a.to_string()),
        subtitle.wire_id().map_or_else(|| "-".to_string(), |s| s.to_string()),
    ));
    if queue_selection(parked.sid, parked.part_id, parked.audio.unwrap_or(0), subtitle, true) {
        note_queued_selection(ps, ServerSelection::put(parked.part_id, parked.audio.unwrap_or(0), subtitle.wire_id()));
    }
}

/// **Carry the parked write to a subtitle the first frame's re-match put on screen** (W6,
/// FO). The container-name re-match runs on the decoded-frame branch BEFORE
/// [`send_parked_write_back`] and commits a derived subtitle; without this the commit would queue a
/// PUT of its own, change `cur_sub_sid` under the parked write (whose `landed` check would then drop
/// it, the remembered audio half with it) and reach PMS through the manual-pick path, which applies
/// neither W5 nor W7.
///
/// **Returns whether the parked write will carry `sub_sid` to the server**, which is what makes the
/// caller queue NO PUT of its own: the audio half is untouched, the subtitle half is `sub_sid` (`0`
/// is Off) under W5 and W7, and the live selection is the landed one again. It is `false`, and the
/// caller commits as an ordinary derived selection that PUTs for itself, when nothing is parked
/// (nothing was applied at the landing) or when the parked write is already stale
/// ([`parked_write_stale`], read BEFORE `landed` is touched): the send would drop it, and a re-match
/// that had trusted it would leave the server holding the landing's subtitle while the screen shows
/// the re-matched one. A stale write is spent here (dropped, and logged as the send would).
///   - W5: a Part with an external stream keeps its subtitle half withheld (the audio-only write
///     then names the Part's own selection); the memory still shows on screen.
///   - W7: an Off over a Part with nothing selected would create an explicit Off, so that half is
///     dropped, and a write left with no half at all is cleared (nothing is left to send, and the
///     server already agrees with the screen). A re-matched id PMS already holds is sent anyway:
///     re-selecting it is harmless.
pub fn repoint_parked_subtitle(ps: &mut PlaybackSession, sub_sid: i64) -> bool {
    let Some(mut parked) = take_live_parked_write(ps) else {
        return false;
    };
    parked.landed.1 = sub_sid;
    if !parked.external_on_part {
        parked.subtitle = match sub_sid {
            id if id > 0 => Some(SubWrite::Id(id)),
            _ => parked.keep_subtitle.map(|_| SubWrite::Off),
        };
    }
    if parked.audio.is_some() || parked.subtitle.is_some() {
        ps.write_back = Some(parked);
    }
    true
}

/// Test-only: park a write-back on `ps` as a landing would, naming the session's own route and
/// selection, so a test of the PUMP can grade that the decoded-frame branch (and no earlier frame)
/// takes it.
#[cfg(any(test, feature = "test-support"))]
pub fn park_write_back_for_test(ps: &mut PlaybackSession) {
    ps.write_back = Some(ParkedWriteBack {
        sid: cur_sid(ps),
        part_id: cur_part_id(ps),
        url: ps.url.clone(),
        audio: Some(cur_audio_sid(ps)),
        subtitle: None,
        keep_subtitle: None,
        external_on_part: false,
        landed: (cur_audio_sid(ps), cur_sub_sid(ps)),
    });
}

/// Test-only: a write-back is still parked on `ps`.
#[cfg(any(test, feature = "test-support"))]
pub fn write_back_parked(ps: &PlaybackSession) -> bool {
    ps.write_back.is_some()
}

/// One half of a show's track memory, as the track menu's pick describes it.
#[derive(Clone)]
enum TrackPick {
    Audio(AudioMemo),
    Subtitle(SubtitleMemo),
}

/// **Remember a track pick for the playing show: the track memory's one write.** Gated by the
/// same predicate the read side applies ([`memory_show`]: an `episode` with a known show),
/// so what is written is exactly what a later resolve can read; a movie, a trailer or an item the
/// server did not place in a show writes nothing. The seat and the tenure are `remember`'s to
/// refuse: nothing is written for a run that seated nobody (a dev token), and a refused write
/// leaves the mirror as it was.
///
/// The closure keeps the OTHER half of the entry as it is when it runs (against the mirror now,
/// and against the file's entry when the queued write runs): an audio pick must not erase the
/// subtitle the viewer chose a minute ago, nor the other way round.
fn remember_track_pick(ps: &PlaybackSession, pick: TrackPick) -> bool {
    remember_show_pick(cur_sid(ps), cur_kind(ps), cur_show_rk(ps), pick)
}

/// [`remember_track_pick`]'s write, session-free: the item is named by its server, Plex type and
/// show, which is all the memory's key reads. The before-playback picker has no session yet.
fn remember_show_pick(sid: ServerId, kind: &str, show_rk: &str, pick: TrackPick) -> bool {
    let Some(show) = memory_show(kind, show_rk) else {
        return false;
    };
    let Some((user, machine_id)) = memory_scope(sid) else {
        return false;
    };
    let show = show.to_string();
    remember::<TrackMemoryEntry>(&user, (machine_id.clone(), show.clone()), move |current| {
        let mut entry = current.cloned().unwrap_or_else(|| TrackMemoryEntry::new(&machine_id, &show, None, None));
        match &pick {
            TrackPick::Audio(memo) => entry.audio = Some(memo.clone()),
            TrackPick::Subtitle(memo) => entry.subtitle = Some(memo.clone()),
        }
        Some(entry)
    })
}

/// A URI source-track edit is remembered only after the common viewer request door accepts its
/// same-source resolve. The old physical route stays confirmed until the replacement lands; this
/// uses the existing show-memory writer without running Feed track or sidecar controls.
pub fn remember_accepted_source_audio(ps: &PlaybackSession, memo: AudioMemo) {
    let _ = remember_track_pick(ps, TrackPick::Audio(memo));
}

pub fn remember_accepted_source_subtitle(ps: &PlaybackSession, memo: SubtitleMemo) {
    let _ = remember_track_pick(ps, TrackPick::Subtitle(memo));
}

/// **The track menu's audio pick: commit it, and remember it if the route took it.** `memo` is the
/// descriptor of the picked row ([`memo_of_audio`](super::super::memo_of_audio)); `None` is a commit that is
/// not a viewer's choice and remembers nothing. The write is made only when
/// [`commit_audio_selection`] accepted the pick, so the Forced refusal (a track the route will not
/// play) is never remembered. Returns whether the route accepted it.
///
/// Automatic picks do NOT come through here: the start-of-play auto-pick, a retry, a rescue and
/// Switch to Auto call [`commit_audio_selection`] or build a plan directly, and write no memory.
/// A pick that rides a server rebuild is remembered when its claim is ACCEPTED ([`PickMemos`],
/// [`settle_claim_memos`]), a pick the route applies in place or natively at once, and a pick
/// deferred behind a pending Original handoff when [`apply_deferred_original_effects`] replays it.
pub fn commit_audio_pick(ps: &mut PlaybackSession, audio: CarriedAudio, memo: Option<AudioMemo>) -> bool {
    match commit_audio_selection_routed(ps, audio) {
        PickRoute::Refused => return false,
        // The server was not asked for a conversion: nothing can refuse the pick.
        PickRoute::Applied => {
            if let Some(memo) = memo {
                supersede_pick_memos(true, false);
                remember_track_pick(ps, TrackPick::Audio(memo));
            }
        }
        // A rebuild's memory rides its claim and is written when the server accepts it.
        PickRoute::Rebuild => queue_pick_memos(PickMemos::audio(memo)),
        PickRoute::Deferred => hold_deferred_audio_memo(memo),
    }
    true
}

/// Write what the claim that just landed accepted carried ([`PickMemos`]): the one write of a pick that
/// rode a server rebuild.
pub(super) fn write_pick_memos(ps: &PlaybackSession, memos: PickMemos) {
    if let Some(memo) = memos.audio {
        remember_track_pick(ps, TrackPick::Audio(memo));
    }
    if let Some(memo) = memos.subtitle {
        remember_track_pick(ps, TrackPick::Subtitle(memo));
    }
}

/// A URI native selection is applied only after the common owner accepts its exact command's
/// confirmed track report. It changes the selected source stream and the existing Plex/memory
/// projections without scheduling a Feed demux reload or a server conversion.
pub fn confirm_uri_audio_pick(ps: &mut PlaybackSession, audio: CarriedAudio, memo: Option<AudioMemo>) {
    let sid = audio.sid;
    ps.cur_audio = Some(audio);
    if let Some(source) = ps.source_selection.as_mut() {
        source.audio_sid = sid;
    }
    ps.selection_known = true;
    ps.cur_memory_note = false;
    ps.cur_preselected_sub_note = false;
    ps.cur_sub_derived = false;
    commit_in_place_route_projection(ps, false);
    queue_session_selection(ps);
    if let Some(memo) = memo { remember_track_pick(ps, TrackPick::Audio(memo)); }
}

/// A URI driver confirmed a subtitle pick (`stream_id` 0 = Off): either its pipeline draws the
/// selected embedded subtitle (webOS), or it hands the track's cues to the app (`app_draws`, Tizen),
/// which draws them at `ordinal`. No side reader, burn refresh, or Feed subtitle mailbox may run for
/// this confirmed native selection.
pub fn confirm_uri_subtitle_pick(ps: &mut PlaybackSession, ordinal: i32, stream_id: i64,
    memo: Option<SubtitleMemo>, app_draws: bool) {
    let changed = subtitle_pick_changed(ps.cur_sub_sid, stream_id,
        ps.sub_mode == SubMode::ForcedOnly);
    if stream_id != ps.cur_sub_sid {
        crate::player::set_subtitle_offset(0);
    }
    ps.sub_mode = SubMode::of_stream(stream_id);
    ps.cur_sub_sid = stream_id;
    ps.cur_sub_put = plx_plex::plex::SubtitleSelection::explicit(stream_id);
    if let Some(source) = ps.source_selection.as_mut() {
        source.subtitle_sid = stream_id;
    }
    ps.cur_sub_ordinal = ordinal;
    ps.cur_sub_sidecar = false;
    // A driver whose pipeline draws the subtitle leaves the app nothing to draw; one that hands its cues over
    // (`UriDriver::delivers_captions`) has the app draw the embedded track at `ordinal`.
    ps.cur_sub_client_drawable = app_draws && stream_id > 0 && ordinal >= 0;
    ps.cur_memory_note = false;
    ps.cur_preselected_sub_note = false;
    ps.cur_sub_derived = false;
    commit_in_place_route_projection(ps, false);
    queue_session_subtitle(ps);
    if let Some(memo) = memo.filter(|_| changed) {
        remember_track_pick(ps, TrackPick::Subtitle(memo));
    }
}

/// A caption-delivering URI driver confirmed turning its embedded subtitle track off so the app
/// can draw an external PMS sidecar (`stream_id > 0`) via `player::sidecar`. Updates the route
/// projection, selection PUT, and show track memory without scheduling a Feed demux reload or a
/// server conversion.
pub fn confirm_uri_sidecar_pick(ps: &mut PlaybackSession, stream_id: i64, memo: Option<SubtitleMemo>) {
    let changed = subtitle_pick_changed(ps.cur_sub_sid, stream_id,
        ps.sub_mode == SubMode::ForcedOnly);
    if stream_id != ps.cur_sub_sid {
        crate::player::set_subtitle_offset(0);
    }
    ps.sub_mode = SubMode::Track;
    ps.cur_sub_sid = stream_id;
    ps.cur_sub_put = plx_plex::plex::SubtitleSelection::Stream(stream_id);
    if let Some(source) = ps.source_selection.as_mut() {
        source.subtitle_sid = stream_id;
    }
    ps.cur_sub_ordinal = -1;
    ps.cur_sub_sidecar = true;
    ps.cur_sub_client_drawable = true;
    ps.cur_memory_note = false;
    ps.cur_preselected_sub_note = false;
    ps.cur_sub_derived = false;
    commit_in_place_route_projection(ps, false);
    queue_session_subtitle(ps);
    if let Some(memo) = memo.filter(|_| changed) {
        remember_track_pick(ps, TrackPick::Subtitle(memo));
    }
}

/// **The track menu's subtitle pick: commit it, and remember it.** `memo` is
/// [`SubtitleMemo::Off`] for Off, or [`memo_of_subtitle`](super::super::memo_of_subtitle) of the picked
/// track (an embedded track, a sidecar, a fresh download); `None` remembers nothing. A subtitle
/// commit has no refusal, so every one that carries a memo and CHANGES the subtitle is written.
/// The commit is always made (an OK on the checked row republishes), but a pick of the stream the
/// route already shows is the menu being closed, not chosen: the route put that stream there
/// (the ladder, a rescue, an earlier pick), and an automatic pick is never written. Off is stored
/// as Off: it beats the account's rule and the server's embedded selection next episode (only a
/// server-selected sidecar the app can draw ranks above memory, `plan::pick_subtitle`).
///
/// **Leaving Forced only is a change** whatever stream it lands on: the very forced track it drew,
/// or Off while no forced track matched, has the stream id the session already shows, but the
/// state is different, so the pick is remembered. (Entering Forced only is
/// [`commit_forced_only_pick`], which carries its own `changed`.)
pub fn commit_subtitle_pick(
    ps: &mut PlaybackSession,
    sub_idx: i32,
    stream_id: i64,
    client_renderable: bool,
    memo: Option<SubtitleMemo>,
) {
    // Read before the commit, which writes the stream it was handed and the mode. Leaving Forced
    // only is a change even onto the stream it drew (the forced track's own row) or onto nothing
    // (Off while no forced track matched): same stream id, different state.
    let changed = subtitle_pick_changed(ps.cur_sub_sid, stream_id, ps.sub_mode == SubMode::ForcedOnly);
    let rebuilds = commit_subtitle_selection_routed(ps, sub_idx, stream_id, client_renderable);
    if let Some(memo) = memo.filter(|_| changed) {
        remember_subtitle_pick(ps, memo, rebuilds);
    }
}

/// A subtitle pick's memo: written now when the pick applied in place, carried by the rebuild's claim
/// when it burns ([`PickMemos`]).
fn remember_subtitle_pick(ps: &PlaybackSession, memo: SubtitleMemo, rebuilds: bool) {
    if rebuilds {
        queue_pick_memos(PickMemos::subtitle(Some(memo)));
    } else {
        supersede_pick_memos(false, true);
        remember_track_pick(ps, TrackPick::Subtitle(memo));
    }
}

/// **The track menu's Forced only pick: commit what it matched, hold the mode, remember it.**
/// `sub_idx`/`stream_id` are the forced track the menu matched for the audio that plays
/// ([`forced_only_pick`](super::super::forced_only_pick)), or `-1`/`0` when nothing matched: Forced only
/// then shows nothing, and is still the mode. `lang` is the language the show remembers (the drawn
/// track's, else the audio's) and the one the mode falls back to for untagged audio. `changed` is
/// the menu's: false for an OK on the row that was already checked, which recommits what is on
/// screen (the menu passes the stream it shows) and leaves the mode's language and the memory alone.
pub fn commit_forced_only_pick(
    ps: &mut PlaybackSession,
    sub_idx: i32,
    stream_id: i64,
    client_renderable: bool,
    lang: &str,
    changed: bool,
) {
    // An OK on the checked row changes nothing, so it writes no selection over an external file (W5).
    let put = changed || !session_part_has_external(ps);
    // The same OK, on the subtitle of an audio pick still to be taken, records nothing either.
    let applied = changed || (!audio_pick_outstanding(ps) && !queued_behind_a_claim());
    let rebuilds = commit_subtitle_selection_inner(
        ps,
        sub_idx,
        stream_id,
        client_renderable,
        SubMode::ForcedOnly,
        put,
        applied,
        !changed,
    );
    if changed {
        if let Some(ctx) = ps.track_ctx.as_mut() {
            ctx.forced_lang = lang.to_string();
        }
        remember_subtitle_pick(ps, SubtitleMemo::ForcedOnly { lang: lang.to_string() }, rebuilds);
    }
}

/// **The track menu's subtitle pick, together with the sidecar it may name**: the route commit and
/// remembered write of [`commit_subtitle_pick`], then the sidecar draw that goes with it. The app's
/// `commit_track` hands the menu's `TrackCommit::Subtitle` here field by field (the route cannot name
/// the track menu above it). `sidecar_key` is `Some` for an EXTERNAL text subtitle the client can
/// draw on direct play, `sidecar_codec` is its codec (it preserves ASS/SSA on download), and `None`
/// (Off, or an embedded track) deselects any sidecar.
pub fn commit_subtitle_and_sidecar(
    ps: &mut PlaybackSession,
    render_ordinal: i32,
    stream_id: i64,
    sidecar_key: Option<String>,
    sidecar_codec: String,
    memo: Option<SubtitleMemo>,
) {
    // What the client can draw itself — an embedded ordinal or an external sidecar — is
    // what an Original route (issue #266's candidate) can carry without a burn.
    let client_renderable = render_ordinal >= 0 || sidecar_key.is_some();
    commit_subtitle_pick(ps, render_ordinal, stream_id, client_renderable, memo);
    // An EXTERNAL pick has no demuxer ordinal (`render_ordinal` is -1, so the embedded
    // renderer is off) — on direct play `player::sidecar` fetches and draws it instead.
    // On a video re-encode the commit above already asked for a burn and the sidecar draw
    // is silenced for as long as that is true, so selecting here is harmless and means
    // the line survives the playback going BACK to direct play.
    match sidecar_key {
        Some(key) => crate::player::sidecar::select(cur_sid(ps), stream_id, key, sidecar_codec),
        None => crate::player::sidecar::deselect(),
    }
}

/// The sidecar `id` among the session's parked subtitles (`track_ctx`), when the app can draw it.
fn parked_sidecar(ps: &PlaybackSession, id: i64) -> Option<&plx_data::metadata::Stream> {
    ps.track_ctx.as_ref()?.subs.iter().find(|s| s.id == id && s.sidecar_renderable())
}

/// W5's test for the playing Part: does it carry an external stream, which a selection write could
/// make PMS discard?
pub(super) fn session_part_has_external(ps: &PlaybackSession) -> bool {
    ps.track_ctx.as_ref().is_some_and(|ctx| external_on_part(&ctx.subs))
}

/// Draw the subtitle `id` when it is a parked sidecar, else drop the file drawn before.
fn draw_parked_sidecar(ps: &PlaybackSession, id: i64) {
    match parked_sidecar(ps, id) {
        Some(s) => crate::player::sidecar::select(cur_sid(ps), id, s.key.clone(), s.codec.clone()),
        None => crate::player::sidecar::deselect(),
    }
}

/// A refused rebuild put the session's earlier subtitle back ([`finish_route_action`]): the app draws
/// that one again, whichever way it was drawn, since the refused pick had already changed it.
pub(super) fn draw_restored_subtitle(ps: &mut PlaybackSession) {
    crate::player::request_subtitle(ps.cur_sub_ordinal);
    draw_parked_sidecar(ps, cur_sub_sid(ps));
    sync_side_reader(ps);
}

/// **The track menu's Forced only pick, together with the sidecar it draws or drops**:
/// [`commit_forced_only_pick`] and then [`draw_parked_sidecar`]. The track is an embedded one or a
/// sidecar the app fetches; a sidecar from an earlier pick is dropped as for Off.
pub fn commit_forced_only_and_sidecar(
    ps: &mut PlaybackSession,
    render_ordinal: i32,
    stream_id: i64,
    lang: &str,
    changed: bool,
) {
    let client_renderable = render_ordinal >= 0 || parked_sidecar(ps, stream_id).is_some();
    commit_forced_only_pick(ps, render_ordinal, stream_id, client_renderable, lang, changed);
    draw_parked_sidecar(ps, stream_id);
}

/// A subtitle commit the PLAYBACK derives from the mode, not one the viewer made: the audio follow
/// and the container-name re-match. It goes through the one commit every pick does (the burn
/// refresh, the selection PUT, the side reader), draws or drops the sidecar that goes with it and
/// writes no memory; `forced_only` keeps the mode, which an ordinary commit settles from the stream
/// alone. `put` is the commit's own direct-play selection PUT: neither sends it over a Part with an
/// external stream (W5), nor the re-match while a live write-back that carries its result is parked.
/// `applied` is [`commit_subtitle_selection_inner`]'s.
fn commit_derived_subtitle(ps: &mut PlaybackSession, picked: (i64, i32), forced_only: bool, put: bool, applied: bool) {
    let (id, ordinal) = picked;
    let client_renderable = ordinal >= 0 || parked_sidecar(ps, id).is_some();
    let mode = if forced_only { SubMode::ForcedOnly } else { SubMode::of_stream(id) };
    commit_subtitle_selection_inner(ps, ordinal, id, client_renderable, mode, put, applied, true);
    draw_parked_sidecar(ps, id);
}

/// **Keep the parked subtitles in step with the playing item**: one downloaded during playback joins
/// the item after the landing parked its streams. Called before a track pick is committed.
pub fn refresh_track_subs(ps: &mut PlaybackSession, meta: plx_data::metadata::MetadataView<'_>) {
    if let (Some(ctx), Some(item)) = (ps.track_ctx.as_mut(), meta.playing()) {
        ctx.subs = item.subs.clone();
    }
}

/// **The audio follow**: while Forced only is the mode, a new audio re-points it at the forced
/// track in that audio's language (English audio the English forced track, Japanese the Japanese
/// one), or at nothing when there is none. Nothing happens off Forced only; while the landing's
/// note says a copy remux shows no remembered subtitle, since a derived pick would turn that into a
/// re-encode; or while the audio is only deferred behind an Original handoff (the deferred commit
/// follows when it lands).
pub(super) fn follow_audio_with_forced_only(ps: &mut PlaybackSession, audio_sid: i64) {
    if ps.sub_mode != SubMode::ForcedOnly || ps.cur_memory_note || original_recovery_pending() {
        return;
    }
    let Some(ctx) = ps.track_ctx.as_ref() else { return };
    let shown = forced_only_shown(&ctx.subs, ps.container_names(), ctx.audio_lang_of(audio_sid), &ctx.forced_lang);
    if shown.id != ps.cur_sub_sid {
        // Updating the Part's subtitle selection can discard a download on PMS.
        let put = !external_on_part(&ctx.subs);
        let applied = !audio_pick_outstanding(ps) && !queued_behind_a_claim();
        commit_derived_subtitle(ps, (shown.id, shown.ordinal), true, put, applied);
    }
}

/// **The first decoded frame's re-match** (FO; the pump calls it once per frame, and it does
/// its work once per landing). On a direct play the demuxer's track names are known only once the
/// file is open, so a remembered subtitle the resolve could not find by name (an MP4 part's PMS
/// streams carry no `title`) is matched once more with them. When that differs from what the landing
/// put on screen, it is committed as a derived selection with NO memory write. Skipped when the
/// viewer picked a subtitle meanwhile ([`commit_subtitle_selection`] ends the owed re-match).
///
/// Runs BEFORE the write-back's send (WB): the server is told what is on screen.
///
/// **It returns what it committed**: `Some(id)` is the stream now on screen (`0` = nothing: Forced
/// only came to nothing), `None` that it committed nothing (not owed, nothing found, or the viewer
/// picked first).
///
/// **The server is told once.** While a live write-back is parked the re-match first hands its
/// result to it ([`repoint_parked_subtitle`]), which keeps the remembered audio half and applies W5
/// (no subtitle half while the Part carries an unselected external stream) and W7 (no explicit Off
/// over a Part with nothing selected) to the re-matched subtitle; the commit then queues no
/// selection PUT of its own, and [`send_parked_write_back`] sends the one write right after, naming
/// what is on screen. With nothing parked (a retry, a landing that applied no remembered half, a
/// write PMS already agrees with), or a parked write that went stale first (the route changed, the
/// viewer picked), the commit is an ordinary one and PUTs as any subtitle change does, so the server
/// always hears the subtitle on screen. **W5 holds for that PUT too**: over a Part that carries an
/// external stream (a download, maybe another Home user's) the commit PUTs nothing, because moving
/// the selection off a download makes PMS discard it; the re-matched subtitle still shows.
pub fn rematch_subtitle_with_names(ps: &mut PlaybackSession) -> Option<i64> {
    // Every frame after the first asks: the common answer is no, and costs no lock.
    if !ps.track_ctx.as_ref().is_some_and(|c| c.rematch.is_some()) {
        return None;
    }
    let owed = ps.track_ctx.as_mut().and_then(|c| c.rematch.take())?;
    // Only while the landing's subtitle is still what is shown, and never over a sidecar: the
    // container's names describe its embedded tracks, and a sidecar on screen (the profile's
    // remembered one, restored at the landing) was matched against the whole list already. A
    // names-only match over embedded tracks would replace it with the same language's embedded track.
    if ps.cur_sub_sid != owed.landed_sub || ps.cur_sub_sidecar {
        return None;
    }
    let ctx = ps.track_ctx.as_ref()?;
    let rematched =
        rematch_with_names(&ctx.subs, ps.container_names(), &owed.memo, ctx.audio_lang_of(cur_audio_sid(ps)), owed.landed_sub);
    if let Some(found) = rematched {
        crate::player::log(&format!(
            "track-memory: re-matched with the container's names (track {})",
            found.id
        ));
        let forced_only = matches!(owed.memo, SubtitleMemo::ForcedOnly { .. });
        // Before the commit, which changes `cur_sub_sid` under the parked write's landed pair.
        let carried_by_write_back = repoint_parked_subtitle(ps, found.id);
        // W5, the Part's own streams: the landing's subtitle half is withheld over any external.
        let external = ps.track_ctx.as_ref().is_some_and(|c| external_on_part(&c.subs));
        let applied = !audio_pick_outstanding(ps);
        commit_derived_subtitle(ps, (found.id, found.ordinal), forced_only, !carried_by_write_back && !external, applied);
    }
    rematched.map(|found| found.id)
}

/// **Everything the session does on a decoded frame, in the order that is its contract** (the pump's
/// `frames > 0` branch calls it once per frame; every step is once per landing and costs nothing
/// after). Both the pump and the write-back tests call this one function, so the order is graded
/// where it runs:
///   1. [`rematch_subtitle_with_names`]: the demuxer's track names exist only once the file is open,
///      and the re-match must settle what is on screen BEFORE anything tells the server. While a
///      write-back is parked it re-points that write's subtitle half and queues no PUT of its own.
///   2. [`confirm_resume_presented`]: the replacement route shows a frame.
///   3. [`send_parked_write_back`]: the one write names the remembered audio and the subtitle the
///      re-match settled on. Swapped with step 1 the send would go first, naming the landing's
///      subtitle, and the re-match would then PUT again through the manual path (two writes, no W5,
///      no W7).
pub fn on_decoded_frame(ps: &mut PlaybackSession) {
    rematch_subtitle_with_names(ps);
    confirm_resume_presented(ps);
    send_parked_write_back(ps);
}

/// Is a version picked on the failure screen still waiting to be proven by a picture ([`remember_version_that_played`])?
/// The per-frame caller asks this before the (dearer) question whether a picture is playing.
pub fn version_on_trial_pending(ps: &PlaybackSession) -> bool {
    ps.version_on_trial.is_some()
}

/// **A version picked on the failure screen is remembered once the attempt that asked for it is playing**
/// (`Recovery::PickVersion`), not when it is asked for ([`PlaybackSession::version_on_trial`]): a version that fails must
/// not become what Play starts next time. The caller is the app's per-frame step, on the state both backends derive
/// (`player::is_playing`: the Feed's presented frame, the URI service's Playing), so a URI set remembers it too; the
/// Feed-only [`on_decoded_frame`] would never have seen one. Taken whatever the outcome, so it writes once; only while
/// the request in force still asks for exactly that version of that item.
pub fn remember_version_that_played(ps: &mut PlaybackSession) {
    let Some((sid, rk, media)) = ps.version_on_trial.take() else { return };
    let current = ps.request.as_ref().is_some_and(|r| r.sid == sid && r.rk == rk && r.version == Some(media));
    if current {
        choose_version(sid, &rk, media);
    }
}

/// What the before-playback picker ([`commit_preplay_pick`]) is told about the item whose tracks it
/// chose, none of it read from a session (there is none yet).
pub struct PreplayItem<'a> {
    pub sid: ServerId,
    /// The Plex type (`movie`, `episode`) and, for an episode, its show: the track memory's key.
    pub kind: &'a str,
    pub show_rk: &'a str,
    /// The part the selection PUT addresses.
    pub part_id: i64,
}

impl<'a> PreplayItem<'a> {
    /// The picker's item as the loaded page names it ([`plx_data::metadata::PreplayTracks`]); the part
    /// id is the number in the part key (`/library/parts/{id}/..`), `0` when it names none.
    pub fn of(tracks: &'a plx_data::metadata::PreplayTracks) -> Self {
        Self { sid: tracks.sid, kind: &tracks.kind, show_rk: &tracks.show_rk, part_id: part_id_of(&tracks.part) }
    }
}

/// **A viewer's track pick made BEFORE playback starts: the in-player menu's user-pick door, with
/// no session.** It writes what the in-player pick writes, and for the same reasons:
/// * the selection PUT (`PUT /library/parts/{id}?audioStreamID=..`, adding `subtitleStreamID=0`
///   for `SubtitleSelection::Off`, `subtitleStreamID=<id>` for `Stream(id)`, and omitting
///   `subtitleStreamID` for `Unchanged` so an audio-only pick never synthesizes Off, #1908),
///   queued off the frame thread;
/// * the show's track memory for an episode (descriptors the plan's subtitle ladder ranks above
///   the server's selection, so the memory must carry the pick or the first start would plan the
///   old track). A movie has no show and writes no memory.
///
/// `audio_sid` / `subtitle_sel` are the stream selections the start should land on;
/// a memo is `Some` only for the half the viewer changed. Returns whether the PUT was queued.
pub fn commit_preplay_pick(
    item: &PreplayItem<'_>,
    audio_sid: i64,
    subtitle_sel: plx_plex::plex::SubtitleSelection,
    audio: Option<AudioMemo>,
    subtitle: Option<SubtitleMemo>,
) -> bool {
    if item.part_id <= 0 {
        return false;
    }
    queue_put_selection(item.sid, item.part_id, audio_sid, subtitle_sel);
    if let Some(memo) = audio {
        remember_show_pick(item.sid, item.kind, item.show_rk, TrackPick::Audio(memo));
    }
    if let Some(memo) = subtitle {
        remember_show_pick(item.sid, item.kind, item.show_rk, TrackPick::Subtitle(memo));
    }
    true
}

/// **A pick made on the playback failure screen, held for Try again** ([`PlaybackSession::held_pick`]).
/// The failed attempt's own selection is what a retry would otherwise carry; this replaces it with the
/// viewer's. The session's copy of the ONE pick value ([`plx_data::metadata::PreplayPick`], written by
/// the picker's `Selection`): derived here and nowhere else, written only by the loop's
/// `CommitPreplayPick` on the failure screen. Held until the LANDING that consumes it clears it
/// (`apply_plan`), the full stop ([`super::retire_stopped_playback`]) or a fresh, non-retry request
/// ([`super::begin_track_selection`]): a retry's request cancelled before it lands (BACK, Home or a
/// background suspend during the resolve) leaves it held, so it lives one player visit; and only the item
/// it was made on reads it back ([`super::held_pick`]). A
/// [`plx_data::metadata::SubPick::Server`] subtitle half keeps the subtitle the attempt stood on, so an
/// audio-only pick does not turn subtitles off.
pub fn hold_pick_for_retry(ps: &mut PlaybackSession, pick: &plx_data::metadata::PreplayPick) {
    use plx_data::metadata::SubPick;
    // A pick on no file (`part_id` unknown) names nothing a retry could play: hold nothing, so the
    // retry keeps carrying the attempt's own pair.
    // Nor with no request in force: there is no item the pick could belong to.
    let Some(item) = super::attempt_item(ps) else { return };
    if pick.part_id <= 0 {
        return;
    }
    let (sub_sid, sub_put) = match pick.sub {
        SubPick::Off => (0, plx_plex::plex::SubtitleSelection::Off),
        SubPick::Track(id) => (id, plx_plex::plex::SubtitleSelection::Stream(id)),
        // The attempt's subtitle belongs to the attempt's FILE: a pick on another file of the item
        // inherits none of it (no subtitle override, untouched subtitle).
        SubPick::Server => super::standing_selection(ps)
            .filter(|held| held.part_id == pick.part_id)
            .map_or((0, plx_plex::plex::SubtitleSelection::Unchanged), |held| (held.sub_sid, held.sub_put)),
    };
    let selection = super::HeldSelection { part_id: pick.part_id, audio_sid: pick.audio_sid, sub_sid, sub_put };
    ps.held_pick = Some(super::HeldPick { item, selection });
}

/// **The ONE door of the failure read-out's recoveries** (`player::Recovery`): the viewer chose to do something about
/// the failure that stands, and this decides whether it may be done and what it changes about the retry.
///
/// * No failure stands, or its row does not offer the recovery's control (`player::failure_actions`, the table the row
///   is drawn from, with `live` its three live inputs): refused, logged, nothing touched. A recovery is never defaulted
///   into a retry the row never offered.
/// * A track pick is held on the session BEFORE the retry starts ([`hold_pick_for_retry`]): the retry consumes it, a
///   retry that is refused or cancelled leaves it held for *Try again*, and the panel keeps reading it.
/// * Otherwise the overrides the retry applies ([`retry_current_play`]): the Direct Play mode and the attempt's origin.
///
/// The app performs everything else a recovery means: the preference it writes, the stop of the failed attempt and the
/// resolve (`app::playback::perform_recovery`).
pub fn begin_recovery(
    ps: &mut PlaybackSession,
    live: crate::player::LiveOffers,
    failed_media: Option<plx_plex::plex::MediaId>,
    recovery: &crate::player::Recovery,
) -> Result<crate::player::RetryOverrides, crate::player::Refused> {
    use crate::player::Refused;
    let refused = match ps.failure.as_ref() {
        None => Refused::NoFailure,
        Some(failure) if !crate::player::recovery_offered(failure, live, recovery) => Refused::NotOffered(recovery.action()),
        Some(failure)
            if matches!(recovery, crate::player::Recovery::PickVersion(media)
                if Some(*media) == failed_media && crate::player::version_repeat_refused(failure)) =>
        {
            Refused::SameVersion
        }
        Some(_) => {
            if let crate::player::Recovery::PickTracks(pick) = recovery {
                hold_pick_for_retry(ps, pick);
            }
            return Ok(recovery.overrides());
        }
    };
    crate::player::log(&format!("recovery refused: {recovery:?}: {refused:?}"));
    Err(refused)
}

/// **The version the failed attempt asked for** (the request's: the viewer's pick, else the profile's remembered choice,
/// `None` for the server's default), which *Select Version* over the failure screen checks as the one that just failed
/// ([`taken_version`](super::taken_version) turns it into the row that plays unasked). It places the check mark; the file
/// that is "the same" for the door is [`attempt_media`].
pub fn attempt_version(ps: &PlaybackSession) -> Option<plx_plex::plex::MediaId> {
    ps.request.as_ref().and_then(|r| r.version)
}

/// **The file the failed attempt actually landed on**, of the item's `versions` (the metadata store's
/// `failed_versions`): the plan's `mediaIndex` (a position in `Media[]`, installed by `apply_plan` for a refused plan too)
/// read against the list. It is what *Select Version* means by "the same file": the request's own version
/// ([`attempt_version`]) is `None` when none was named and may be a file that is gone, where the default played. `None`
/// when no plan landed for the request's item, or the list does not hold that position.
pub fn attempt_media(ps: &PlaybackSession, versions: &[plx_data::pms::MediaVersion]) -> Option<plx_plex::plex::MediaId> {
    let request = ps.request.as_ref()?;
    (ps.cur_sid == request.sid && ps.cur_rk == request.rk).then_some(())?;
    versions.get(ps.cur_media_index).map(|v| v.id)
}

/// **What the failure screen's picker starts from**: the held pick, else the attempt's standing
/// selection ([`standing_selection`]), as the same [`plx_data::metadata::PreplayPick`] a pre-play pick
/// is, so the panel reads one shape from either source. Only an explicit Off (`SubtitleSelection::Off`)
/// maps to [`SubPick::Off`]; an untouched zero stays [`SubPick::Server`] so an audio-only recovery
/// pick omits `subtitleStreamID` instead of synthesizing `subtitleStreamID=0` (#1908).
pub fn failed_pick(ps: &PlaybackSession) -> Option<plx_data::metadata::PreplayPick> {
    use plx_data::metadata::{PreplayPick, SubPick};
    use plx_plex::plex::SubtitleSelection;
    let held = super::held_pick(ps).or_else(|| super::standing_selection(ps))?;
    let sub = match held.sub_put {
        SubtitleSelection::Off => SubPick::Off,
        SubtitleSelection::Stream(id) if id > 0 => SubPick::Track(id),
        _ if held.sub_sid > 0 => SubPick::Track(held.sub_sid),
        _ => SubPick::Server,
    };
    Some(PreplayPick { part_id: held.part_id, audio_sid: held.audio_sid, sub })
}

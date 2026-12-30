//! **The server's selection: what PMS holds as one Part's selected audio and subtitle streams.**
//!
//! A track pick during playback that needs a server conversion is written to the Part's selection
//! BEFORE `/decision` answers (the transcoder encodes what is SELECTED, so the write cannot wait,
//! `plex::library::select_streams`). A server that then refuses the conversion leaves the refused
//! pick as its selection, and the next start of that title plans from it. Undoing the write needs to
//! know what the server held before it. No other value says: `source_selection` is the pre-sibling
//! SOURCE intent and is overwritten at the pick's commit, `cur_*` and the applied projection are what
//! the app shows (a fall-through auto-pick is shown and never PUT, `send_parked_write_back`, W2).
//!
//! **One value, one writer.** [`PlaybackSession::server_selection`](super::PlaybackSession) is
//! written by exactly these steps, all of them naming a PUT the server answered (or, for the serial
//! queue, accepted into its FIFO):
//!   * the landing's own start, from the fetched item's `selected` streams as the resolve read them
//!     BEFORE any local pick rewrote the flags (`Plan::selection_fetched`, [`ServerSelection::fetched`];
//!     an item taken from the detail page's cache carries the flags of the fetch that produced it)
//!     then the plan's PUTs ([`ServerSelection::after`]);
//!   * a claim flight's landing ([`FlightSelection::settle`]), for the PUTs its worker sent;
//!   * a start's own PUT ([`StartPut`], `PlaybackSession::provisional_selection`): written by the landing, settled
//!     by [`settle_start_selection`] (undone if the attempt fails before a picture, written again if a retry that
//!     converts nothing plays the pick), cleared by the stop of a visit;
//!   * a queued selection ([`ServerSelection::after`] at the queue site; the serial worker has no way
//!     back to its owner, so a PUT it fails stays recorded: the value then claims a pair the server
//!     does not hold, and a restore to it is one more write of the pair on screen; a rebuild that would
//!     ask for a carried subtitle on its word asks the queue first, `decision::subtitle_put_unproven`).
//!
//! A restore ([`ServerSelection::restore_of`]) names only the fields the refused PUT changed and only
//! those this value knows: where the server's earlier value is unknown, nothing is sent for it. A
//! `None` audio is unknown (the wire drops `audioStreamID` for it); a `None` subtitle is unknown and
//! `Some(0)` is a known Off.

use super::decision::{cur_audio_sid, cur_part_id, cur_sid, cur_sub_sid, queue_selection, PlaybackSession};
use plx_plex::plex::ServerId;

/// One Part's selected streams on the server. `audio`/`subtitle` are stream ids; `None` is unknown
/// (never sent), `Some(0)` for the subtitle is Off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerSelection {
    pub(super) part_id: i64,
    pub(super) audio: Option<i64>,
    pub(super) subtitle: Option<i64>,
}

impl ServerSelection {
    /// What a selection PUT of `audio` (0 = not sent) and `subtitle` to `part_id` names.
    pub(super) fn put(part_id: i64, audio: i64, subtitle: Option<i64>) -> Self {
        Self { part_id, audio: (audio > 0).then_some(audio), subtitle }
    }

    /// The server's selection of `part_id` as the item was fetched: its `selected` streams. A part
    /// with subtitle streams and none selected is Off (`Some(0)`), one without any has nothing to
    /// know. `None` for a part the plan names no id for.
    pub(super) fn fetched(part_id: i64, item: &plx_data::metadata::PlayingItem) -> Option<Self> {
        if part_id <= 0 {
            return None;
        }
        Some(Self {
            part_id,
            audio: item.audio.iter().find(|s| s.selected && s.id > 0).map(|s| s.id),
            subtitle: if item.subs.is_empty() {
                None
            } else {
                Some(item.subs.iter().find(|s| s.selected && s.id > 0).map_or(0, |s| s.id))
            },
        })
    }

    /// The selection after `put` was written over `before`: the put's fields over the earlier ones
    /// when it is the same Part, and only the put's own when it is another (the rest is unknown).
    pub(super) fn after(before: Option<Self>, put: Self) -> Self {
        match before.filter(|b| b.part_id == put.part_id) {
            Some(b) => Self { part_id: put.part_id, audio: put.audio.or(b.audio), subtitle: put.subtitle.or(b.subtitle) },
            None => put,
        }
    }

    /// Does the server hold `subtitle` as `part_id`'s selection? A remux carries the selection PMS HOLDS,
    /// whatever id its query names (docs/pms-api.md M11), so a track is asked for inside one only then.
    pub(super) fn holds_subtitle(&self, part_id: i64, subtitle: i64) -> bool {
        self.part_id == part_id && self.subtitle == Some(subtitle)
    }

    /// The write that puts the server back to `self` for the fields `sent` changed, or `None` when
    /// there is nothing to say: another Part, a field the PUT did not change, or one `self` does not
    /// know. The result has the shape of a PUT (`audio` 0 and `subtitle` `None` are omitted).
    pub(super) fn restore_of(self, sent: &Self) -> Option<(i64, Option<i64>)> {
        if self.part_id != sent.part_id {
            return None;
        }
        let audio = sent.audio.filter(|a| Some(*a) != self.audio).and(self.audio);
        let subtitle = sent.subtitle.filter(|s| Some(*s) != self.subtitle).and(self.subtitle);
        (audio.is_some() || subtitle.is_some()).then_some((audio.unwrap_or(0), subtitle))
    }
}

/// The PUTs one claim flight's worker (or a start's resolve, [`settle_start_selection`]) sent, merged, and
/// what the server held before them: the worker's whole report about the selection, posted with its landing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FlightSelection {
    pub(super) sid: ServerId,
    /// [`PlaybackSession::server_selection`] as the claim captured it, on the main thread.
    pub(super) before: Option<ServerSelection>,
    /// The merged PUTs the server answered, `None` when the flight sent none.
    pub(super) sent: Option<ServerSelection>,
}

/// Whether a field was written by someone else since the claim captured it: the value is known, differs
/// from what the claim captured (`before`), and is not the claim's own (`sent`): a value equal to the
/// claim's own is not a newer word, it is the same pick.
fn written_since(before: Option<i64>, sent: Option<i64>, current: Option<i64>) -> bool {
    current.is_some() && current != before && current != sent
}

impl FlightSelection {
    /// Take a claim's landing into the one value, field by field. An ACCEPTED claim moves the server's
    /// selection to what its PUTs wrote; a REFUSED one writes the earlier selection back (through the
    /// serial queue, so a PUT queued since is ordered with it).
    ///
    /// A field the main thread has written since the claim captured the selection (an in-place pick
    /// queued its own PUT while the flight flew) is the newer word and is left as it is: the claim's
    /// value for it is neither restored nor recorded. The other field is settled as usual, so a refused
    /// audio rebuild is still undone under an in-place subtitle pick, whose PUT names the subtitle only.
    ///
    /// Answers whether a restore was queued.
    pub(super) fn settle(&self, ps: &mut PlaybackSession, accepted: bool) -> bool {
        let Some(sent) = self.sent else { return false };
        if ps.server_selection.is_some_and(|c| c.part_id != sent.part_id) {
            return false;
        }
        let current = ps.server_selection;
        let (cur_audio, cur_sub) = current.map_or((None, None), |c| (c.audio, c.subtitle));
        let (before_audio, before_sub) = self.before.map_or((None, None), |b| (b.audio, b.subtitle));
        let audio_newer = written_since(before_audio, sent.audio, cur_audio);
        let sub_newer = written_since(before_sub, sent.subtitle, cur_sub);
        if accepted {
            ps.server_selection = Some(ServerSelection {
                part_id: sent.part_id,
                audio: if audio_newer { cur_audio } else { sent.audio.or(cur_audio) },
                subtitle: if sub_newer { cur_sub } else { sent.subtitle.or(cur_sub) },
            });
            return false;
        }
        let owed = ServerSelection {
            part_id: sent.part_id,
            audio: sent.audio.filter(|_| !audio_newer),
            subtitle: sent.subtitle.filter(|_| !sub_newer),
        };
        if let Some((audio, subtitle)) = self.before.and_then(|before| before.restore_of(&owed)) {
            crate::player::log("select streams: restoring the selection a refused or failed pick had written");
            if queue_selection(self.sid, sent.part_id, audio, plx_plex::plex::SubtitleSelection::from_wire_id(subtitle), false) {
                ps.server_selection = Some(ServerSelection::after(current, ServerSelection::put(sent.part_id, audio, subtitle)));
                return true;
            }
        }
        false
    }
}

/// **A start's own selection PUT, and what became of it.** The one value of [`PlaybackSession::provisional_selection`],
/// in two phases of one lifecycle (`docs/sans-io-guide.md`, checklist item 9):
///   * `Pending`: the landing's PUT (what its resolve wrote to the Part before its own `/decision`, over what the
///     server held before it), waiting for its attempt's first picture or its failure;
///   * `TakenBack`: the attempt failed first and the PUT was written back. The same pair stays, naming the pick
///     that was taken back, because the retry may play it WITHOUT converting (a direct play PUTs nothing), and
///     then nothing else would say it to the server again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartPut {
    Pending(FlightSelection),
    TakenBack(FlightSelection),
}

impl StartPut {
    /// The value a landing installs: its own PUT (`sent` over what the server held, `fetched`) is `Pending`; a
    /// landing that PUT nothing keeps a `TakenBack` pick standing from the attempt it retries, and a `Pending`
    /// one that never settled is dropped.
    pub(super) fn landed(
        standing: Option<Self>, sid: ServerId, fetched: Option<ServerSelection>, sent: Option<ServerSelection>,
    ) -> Option<Self> {
        match sent {
            Some(sent) => Some(Self::Pending(FlightSelection { sid, before: fetched, sent: Some(sent) })),
            None => standing.filter(|s| matches!(s, Self::TakenBack(_))),
        }
    }
}

impl FlightSelection {
    /// A pick this value took back is what the playing route shows, and the server does not hold it: write it again.
    /// One PUT through the serial queue of the fields that differ, by the rules [`settle`](Self::settle) has:
    /// a field is written only when the playback is of the same Part on the same server, the pick is what plays
    /// (`cur_audio_sid`, `cur_sub_sid`) and the server's value is neither the pick nor a newer word (written since),
    /// and a field the value does not know is never guessed.
    fn replay(&self, ps: &mut PlaybackSession) {
        let (Some(sent), Some(before), Some(current)) = (self.sent, self.before, ps.server_selection) else { return };
        if current.part_id != sent.part_id || cur_sid(ps) != self.sid || cur_part_id(ps) != sent.part_id {
            return;
        }
        let wanted = |pick: Option<i64>, earlier: Option<i64>, held: Option<i64>, playing: i64| {
            pick.filter(|p| *p == playing && held != Some(*p) && !written_since(earlier, pick, held))
        };
        let audio = wanted(sent.audio, before.audio, current.audio, cur_audio_sid(ps));
        let subtitle = wanted(sent.subtitle, before.subtitle, current.subtitle, cur_sub_sid(ps));
        if audio.is_none() && subtitle.is_none() {
            return;
        }
        crate::player::log("select streams: the retry plays the pick a failed start had taken back; writing it again");
        let audio = audio.unwrap_or(0);
        if queue_selection(self.sid, sent.part_id, audio, plx_plex::plex::SubtitleSelection::from_wire_id(subtitle), false) {
            ps.server_selection = Some(ServerSelection::after(Some(current), ServerSelection::put(sent.part_id, audio, subtitle)));
        }
    }
}

/// **A start's own selection PUT is undone when its attempt fails before showing a picture.** The resolve
/// that starts a playback PUTs the Part's selection before its own `/decision` (the transcoder encodes what
/// is SELECTED), so a refused plan, or a pipeline that never opens, would leave the viewer's pick (a
/// failure-screen pick the retry carries, a remembered choice) as the Part's selection for the next start of
/// the title to plan from. The landing hands the PUT over as [`PlaybackSession::provisional_selection`]; this
/// is its settlement, asked once a frame by the app after the failure is captured
/// (`app::player_presentation::capture_failure`):
///   * a picture is playing (`player::state` is Playing, the state both backends derive, the one
///     `remember_version_that_played` reads): a `Pending` PUT is proven and dropped, so a failure minutes
///     later undoes nothing; a `TakenBack` pick that this landing plays (it converted nothing, so it PUT
///     nothing) is written again ([`FlightSelection::replay`]), and a landing that did PUT it already sent
///     it, so a play whose pick the server holds sends nothing extra;
///   * the attempt is in Error with a `Pending` PUT: it is settled as a REFUSED claim is
///     ([`FlightSelection::settle`]), through the serial queue, field by field, never guessing a field the
///     server's earlier selection did not name, and becomes `TakenBack` when something was written back.
///     Every failure before the first picture reverts, a transient one included: the retry carries the
///     viewer's pick, and either PUTs it again before its own `/decision` or plays it unconverted, which
///     the picture's replay covers, so a missed revert (the cold-start dead end) and a stranded pick are both
///     closed;
///   * anything else (resolving, connecting, buffering): the attempt is still in flight.
///
/// Only the server's selection moves. The show's track memory is not touched here: it is written at the
/// pick's commit or acceptance, and a pick the server accepted stays remembered. A stop that ends the visit
/// clears the value ([`super::retire_stopped_playback`]); a replacement keeps it for the retry it serves.
pub fn settle_start_selection(ps: &mut PlaybackSession) {
    use crate::player::PlaybackState;
    let Some(start) = ps.provisional_selection else { return };
    match (crate::player::state(ps), start) {
        (PlaybackState::Playing, StartPut::Pending(_)) => ps.provisional_selection = None,
        (PlaybackState::Playing, StartPut::TakenBack(pick)) => {
            ps.provisional_selection = None;
            pick.replay(ps);
        }
        (PlaybackState::Error, StartPut::Pending(pending)) => {
            ps.provisional_selection = pending.settle(ps, false).then_some(StartPut::TakenBack(pending));
        }
        _ => {}
    }
}

/// Is a start's selection PUT still waiting for its attempt's first picture or its failure
/// ([`settle_start_selection`])?
pub fn start_selection_pending(ps: &PlaybackSession) -> bool {
    matches!(ps.provisional_selection, Some(StartPut::Pending(_)))
}

/// Test-only: leave `ps` as a landing whose plan PUT `sent` (audio, subtitle) over a Part that held `before` does,
/// on no server.
#[cfg(any(test, feature = "test-support"))]
pub fn arm_start_selection_for_test(ps: &mut PlaybackSession, part_id: i64, before: (i64, i64), sent: (i64, i64)) {
    ps.provisional_selection = Some(StartPut::Pending(FlightSelection {
        sid: ServerId::UNSET,
        before: Some(ServerSelection { part_id, audio: Some(before.0), subtitle: Some(before.1) }),
        sent: Some(ServerSelection::put(part_id, sent.0, Some(sent.1))),
    }));
}

/// The PUTs a flight's worker has sent so far, merged ([`ServerSelection::after`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PutTrail(Option<ServerSelection>);

impl PutTrail {
    /// Record `put` (what [`put_selection`] returns: `Some` for a PUT the server answered).
    pub(super) fn note(&mut self, put: Option<ServerSelection>) {
        if let Some(put) = put {
            self.0 = Some(ServerSelection::after(self.0, put));
        }
    }

    pub(super) fn sent(self) -> Option<ServerSelection> {
        self.0
    }

    /// Did the server take a PUT that leaves `subtitle` selected ([`ServerSelection::holds_subtitle`])?
    pub(super) fn holds_subtitle(&self, part_id: i64, subtitle: i64) -> bool {
        self.0.is_some_and(|s| s.holds_subtitle(part_id, subtitle)) || plx_plex::plex::conversion_carries_subtitles()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(audio: Option<i64>, subtitle: Option<i64>) -> ServerSelection {
        ServerSelection { part_id: 7, audio, subtitle }
    }

    #[test]
    fn a_restore_names_only_the_fields_the_put_changed_and_this_value_knows() {
        let before = sel(Some(10), Some(55));
        // A subtitle burn pick: the PUT repeats the audio and changes the subtitle.
        let burn = sel(Some(10), Some(88));
        assert_eq!(before.restore_of(&burn), Some((0, Some(55))), "only the subtitle changed, so only it goes back");
        // Off is a known value.
        assert_eq!(sel(Some(10), Some(0)).restore_of(&burn), Some((0, Some(0))));
        // An unknown subtitle is never guessed.
        assert_eq!(sel(Some(10), None).restore_of(&burn), None);
        // Audio unknown: the subtitle alone goes back, and an audio pick has nothing to say.
        assert_eq!(sel(None, Some(55)).restore_of(&sel(Some(11), Some(88))), Some((0, Some(55))));
        assert_eq!(sel(None, Some(55)).restore_of(&sel(Some(11), Some(55))), None);
        // An audio pick: the audio goes back, the unchanged subtitle is left alone.
        assert_eq!(before.restore_of(&sel(Some(11), Some(55))), Some((10, None)));
        // Another Part is not this value's to undo.
        assert_eq!(before.restore_of(&ServerSelection { part_id: 8, ..burn }), None);
    }

    #[test]
    fn the_fetched_selection_is_the_streams_the_server_marks_selected() {
        let stream = |id, selected| plx_data::metadata::Stream { id, selected, ..Default::default() };
        let item = plx_data::metadata::PlayingItem {
            audio: vec![stream(10, false), stream(11, true)],
            ..plx_data::metadata::PlayingItem::with_subs(vec![stream(55, false), stream(56, false)])
        };
        assert_eq!(ServerSelection::fetched(7, &item), Some(sel(Some(11), Some(0))), "no subtitle selected is a known Off");
        let none = plx_data::metadata::PlayingItem::with_subs(Vec::new());
        assert_eq!(ServerSelection::fetched(7, &none), Some(sel(None, None)), "a Part with no streams knows nothing");
        assert_eq!(ServerSelection::fetched(0, &item), None);
    }

    #[test]
    fn a_field_is_a_newer_word_only_when_it_is_neither_the_captured_nor_the_claims_value() {
        // before 10, the claim sent 11: 10 (untouched), 11 (an in-place PUT repeating the pending pick)
        // are not newer; 12 is; an unknown is not.
        assert!(!written_since(Some(10), Some(11), Some(10)));
        assert!(!written_since(Some(10), Some(11), Some(11)));
        assert!(written_since(Some(10), Some(11), Some(12)));
        assert!(!written_since(Some(10), Some(11), None));
        // a field the claim did not send (None) is any known change
        assert!(written_since(Some(55), None, Some(0)));
    }

    #[test]
    fn a_put_over_the_same_part_keeps_what_it_did_not_name() {
        let before = Some(sel(Some(10), Some(55)));
        assert_eq!(ServerSelection::after(before, ServerSelection::put(7, 0, Some(88))), sel(Some(10), Some(88)));
        assert_eq!(ServerSelection::after(before, ServerSelection::put(8, 12, Some(0))), ServerSelection { part_id: 8, audio: Some(12), subtitle: Some(0) });
    }
}

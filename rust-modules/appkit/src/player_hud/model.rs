//! **`HudModel`: the per-frame, read-only snapshot of every value the HUD's presentation reads.**
//!
//! Before the split the draw path read process globals in the middle of drawing: `FEED_TX.paused`, the
//! scrub target, `playpos_ns()`, `seek_display_ns()`, `duration_ns()`, `loading(ps)` and the
//! subtitle picks and bitmap cue. The player screen is a machine and reads no global
//! (`docs/sans-io.md`), so those reads become fields of this value. `src/app/run.rs` publishes it
//! before input/Tick and refreshes it before drawing, alongside `busy` and `transport`. The renderer
//! reads it through its `Frame`, and the scrub preview takes it directly; a draw reads no player global.
//!
//! Pure data: every field is `Copy`, there is no borrowed string and no allocation, so building one is
//! a dozen atomic loads and the snapshot costs nothing to hand down the draw. It carries no
//! `PartialEq` because of [`HudModel::bitmap_by_key`], a function pointer.
//!
//! The model also carries the marker entitlement and transport facts the automatic-skip timer
//! consumes at Tick time. The app publishes those before dispatch so the timer sees the current
//! profile and playback. Other live HUD state resolution stays in `state.rs` and `motion.rs`.

use plx_plex::plex::session::{SubtitlePosition, SubtitleSize, SubtitleTone};

/// The image-subtitle cue lookup [`HudModel::bitmap_by_key`] injects: the canvas size and the
/// rects of the selected track's display set with this `start_ns` key.
pub type BitmapLookup = fn(i64) -> Option<(i32, i32, Vec<plx_media::player::SubRect>)>;

/// The HUD's presentation and automatic-skip inputs, sampled once for the frame from the owned
/// attempt readout and viewer controls. The doc comment of each field names its source in
/// `src/app/run.rs`.
#[derive(Clone, Copy, Debug)]
pub struct HudModel {
    /// `plx_play_feed::shared::FEED_TX.paused.load(Relaxed)`: the viewer is logically paused. Drives the
    /// title's reveal and the playbar's state mark.
    pub paused: bool,
    pub marker_prefs: crate::skip_policy::MarkerPrefsView,
    pub playback_id: u32,
    pub advancing: bool,
    pub seeking: bool,
    pub covered: bool,
    pub skip_progress: Option<f32>,
    /// The playing metadata is a genuine episode, independent of queue neighbours.
    pub is_episode: bool,
    /// The projected local wall-clock finish time (`plx_ui::fmt::clock_hm` of the projected Unix
    /// second in the zone in force AT that second, `wall`'s own offset where the zone cannot say),
    /// supplied by the app for this frame and worded at draw.
    pub end_time: Option<[i32; 2]>,
    /// This frame's wall-clock time as the loop published it (`Bridge::wall`; `None` under a
    /// replay and where the platform cannot say): what the live airing's clock times and "22m
    /// left" are worded from at draw (`plx_ui::fmt::airing_line`), and what the screen's clock
    /// fingerprint follows so the line is redrawn when its words change.
    pub wall: Option<plx_ui::fmt::Wall>,
    /// `plx_media::player::TX.scrub_ns.load(Relaxed)`: the live scrub preview's target, -1 when no
    /// scrub is in progress.
    pub scrub_ns: i64,
    /// `plx_media::player::playpos_ns(ps)`: the published playhead, with unknown mapped at the widget boundary.
    pub playpos_ns: i64,
    /// The player has not reported a position yet, so `playpos_ns` is 0 by default, not by fact.
    pub position_unreported: bool,
    /// `plx_media::player::intended_pos_known_ns(ps)`: where the viewer is, ahead of the published
    /// playhead while a landed resume or seek awaits the backend's first report past it. `None` (the
    /// default) falls back to `playpos_ns`.
    pub intended_ns: Option<i64>,
    /// `plx_media::player::seek_display_ns(ps)`: the target a loading seek freezes the playhead at,
    /// -1 when none.
    pub seek_display_ns: i64,
    /// `plx_media::player::duration_ns(ps)`, with unknown mapped at the widget boundary.
    pub duration_ns: i64,
    /// `PlayingItem::duration_ms` in ns: the server's runtime for the played item, 0 when unknown. Only the bar's
    /// length reads it ([`bar_duration_ns`](HudModel::bar_duration_ns)); everything that acts on a duration (a seek,
    /// the scrub) waits for the backend's own, `duration_ns`.
    pub runtime_ns: i64,
    /// `plx_media::player::loading(ps)`: a seek is resolving (the playbar shows `seek_display_ns`).
    pub loading: bool,
    /// `plx_media::route::subtitle_size()`: the viewer's caption size pick.
    pub sub_size: SubtitleSize,
    /// `plx_media::route::subtitle_position()`: the viewer's caption position pick.
    pub sub_position: SubtitlePosition,
    /// `plx_media::player::subtitle_tone()`: the caption ink's tone.
    pub sub_tone: SubtitleTone,
    /// `plx_media::player::desired_sub_idx()`: the selected subtitle track, -1 when off.
    pub sub_sel: i32,
    /// `plx_media::player::active_bitmap_key(plx_media::player::playpos_ns(ps))`: the `start_ns` key
    /// of the selected track's image cue active now, `None` between cues.
    pub bitmap_key: Option<i64>,
    /// `Controls::now(ps, room)`: which of the Previous/Next pair the room lets the playing episode offer (a
    /// predecessor and a successor in the queue). The enabled predicates of `Previous` and `Next` read it
    /// ([`super::command::HudCommand::enabled`]).
    pub controls: super::state::Controls,
    /// `plx_appkit::chapters_panel::has_chapters(meta)`: the playing item has chapters.
    pub chapters: bool,
    /// `plx_appkit::info_panel::detail_rk(meta).is_some()`: the playing item has a ratingKey to
    /// open the page of (`go_to_detail`).
    pub detail: bool,
    /// The viewer's Skip interval in whole seconds (`plx_media::route::skip_interval().ns() / 1e9`): the
    /// rung a `seek by: setting` control's `by_interval` face is picked at.
    pub skip_secs: u32,
    /// Stats for nerds is up (`app::diagnostics::enabled()`): the `on` of a `toggle_stats` face.
    pub stats: bool,
    /// `plx_media::player::bitmap_by_key`: the lookup `draw_subtitle_bitmap` calls when the key
    /// changes. Injected so this module never names the player.
    pub bitmap_by_key: BitmapLookup,
}

/// The lookup an idle model carries: no cue.
fn no_bitmap(_key: i64) -> Option<(i32, i32, Vec<plx_media::player::SubRect>)> {
    None
}

impl HudModel {
    /// The bar's length: the backend's duration, else the server's runtime for the played item. The Feed reports a
    /// duration only once its demuxer has opened the stream, after the Load, and a bar with no length draws a resume
    /// at 0 meanwhile. The draw ([`Playbar::live`](super::classic::Playbar)) and the clock prewarm
    /// ([`ClockWarm::queue`](super::motion::ClockWarm::queue)) read it, so the bar and its clocks agree.
    pub fn bar_duration_ns(&self) -> i64 {
        if self.duration_ns > 0 { self.duration_ns } else { self.runtime_ns }
    }

    /// The position the playbar SHOWS: a loading seek's target (which outranks a scrub moved during
    /// the load), else the live scrub preview, else where the viewer is ([`intended_ns`](Self::intended_ns)).
    /// One method because the draw ([`Playbar::live`](super::classic::Playbar)), the clock
    /// prewarm ([`ClockWarm::queue`](super::motion::ClockWarm::queue)) and the chapter seat
    /// ([`chapter_at_shown`](super::strip::chapter_at_shown)) must resolve the same value.
    pub fn shown_pos_ns(&self) -> i64 {
        if self.loading && self.seek_display_ns >= 0 {
            self.seek_display_ns
        } else if self.scrub_ns >= 0 {
            self.scrub_ns
        } else {
            self.intended_ns.unwrap_or(self.playpos_ns)
        }
    }

    /// The playhead the player has reported, `None` until it has: `playpos_ns` alone cannot say.
    pub fn reported_pos_ns(&self) -> Option<i64> {
        (!self.position_unreported).then_some(self.playpos_ns)
    }
}

impl Default for HudModel {
    /// What an idle process reads from those globals: their initialisers. Not paused, no scrub and no
    /// seek target (-1), the playhead and duration at 0, nothing loading, the default caption picks
    /// (Medium, Low, white), no subtitle track (-1) and no cue.
    fn default() -> Self {
        Self {
            paused: false,
            marker_prefs: Default::default(), playback_id: 0, advancing: false, seeking: false, covered: false, skip_progress: None,
            is_episode: false,
            end_time: None,
            wall: None,
            scrub_ns: -1,
            playpos_ns: 0,
            position_unreported: false,
            intended_ns: None,
            seek_display_ns: -1,
            duration_ns: 0,
            runtime_ns: 0,
            loading: false,
            sub_size: SubtitleSize::default(),
            sub_position: SubtitlePosition::default(),
            sub_tone: SubtitleTone::default(),
            sub_sel: -1,
            controls: super::state::Controls::NONE,
            chapters: false,
            detail: false,
            skip_secs: 10,
            stats: false,
            bitmap_key: None,
            bitmap_by_key: no_bitmap,
        }
    }
}


/// The playback facts that must all be known before the HUD can show a projected finish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EndTimeEligibility {
    /// The seated profile has enabled the end-time display.
    pub enabled: bool,
    /// The playing metadata is a genuine movie or episode.
    pub is_movie_or_episode: bool,
    /// The player is showing a preview/trailer transport.
    pub is_preview: bool,
    /// The playback state reports active playback (`Playing`, including a paused Feed with a frame).
    pub advancing: bool,
    /// The playback state reports a settled pause (`Paused`, e.g. URI pause or Feed before first frame).
    pub paused: bool,
    /// A seek is pending or resolving.
    pub seeking: bool,
    /// The player is loading or rebuilding the current item.
    pub loading: bool,
    /// The viewer is dragging the scrubber.
    pub scrubbing: bool,
}

/// Whether the projected finish is meaningful for the current playback frame.
/// Both active playback and settled pauses project a finish time (while paused, the projection
/// advances with the wall clock and updates once per minute); scrubbing, seeking and loading
/// suppress the estimate while the position or transport is in flight.
pub fn end_time_is_eligible(state: EndTimeEligibility) -> bool {
    state.enabled
        && state.is_movie_or_episode
        && !state.is_preview
        && (state.advancing || state.paused)
        && !state.seeking
        && !state.loading
        && !state.scrubbing
}

/// Project an item's end timestamp from the current wall clock, content position and the
/// playback pipeline's APPLIED rate (per mille). Invalid or unrepresentable inputs stay unknown.
///
/// Keep the wall clock and remaining media time at subsecond precision until they have been added.
/// The result is a clock face; [`projected_end_clock`] puts it in the zone at the END second.
pub fn projected_end_unix_seconds(
    now_utc_ms: i64,
    position_ns: i64,
    duration_ns: i64,
    rate_permille: Option<i32>,
) -> Option<i64> {
    let rate_permille = rate_permille?;
    if now_utc_ms <= 0 || position_ns < 0 || duration_ns <= position_ns || rate_permille <= 0 {
        return None;
    }
    let remaining_ns = i128::from(duration_ns) - i128::from(position_ns);
    let wall_ns = remaining_ns * 1_000 / i128::from(rate_permille);
    let end_ns = i128::from(now_utc_ms) * 1_000_000 + wall_ns;
    let end_ms = i64::try_from(end_ns / 1_000_000).ok()?;
    Some(end_ms / 1_000)
}

/// **The finish time the HUD words**: [`projected_end_unix_seconds`] from the frame's published
/// `wall` time (to the millisecond, so a steady playback projects the same second all the way
/// through a wall second; no second clock is read) as the viewer's `[hour, minute]` in the
/// zone AT THE FINISH (`utc_offset_at`, the app's clock door: seconds east of UTC at the Unix second
/// it is given, `None` where the zone cannot say), so a title that spans a clock change ends at the
/// local time after it. Where the zone cannot be read at the end, `wall`'s own offset stands (a
/// finish time a clock change off is better than none). The conversion is
/// `plx_ui::fmt::clock_hm`, the one every clock face shares.
pub fn projected_end_clock(
    wall: plx_ui::fmt::Wall,
    position_ns: i64,
    duration_ns: i64,
    rate_permille: Option<i32>,
    utc_offset_at: impl FnOnce(i64) -> Option<i32>,
) -> Option<[i32; 2]> {
    let end = projected_end_unix_seconds(wall.unix_ms, position_ns, duration_ns, rate_permille)?;
    plx_ui::fmt::clock_hm(end, i64::from(utc_offset_at(end).unwrap_or(wall.utc_offset_s)))
}

#[cfg(test)]
mod end_time_tests {
    use super::{end_time_is_eligible, projected_end_clock, projected_end_unix_seconds};

    #[test]
    fn the_finish_clock_is_the_projected_second_in_the_published_zone() {
        // 2026-11-25 21:00:00 UTC, thirty-five minutes of film at 1x, 2x and in three zones.
        let wall = |utc_offset_s| plx_ui::fmt::Wall::from_secs(1_795_640_400, utc_offset_s);
        let film = 35 * 60 * 1_000_000_000i64;
        // A zone with no clock change: the offset is the published one at every instant.
        let steady = |offset: i32| move |_end: i64| Some(offset);
        assert_eq!(projected_end_clock(wall(0), 0, film, Some(1000), steady(0)), Some([21, 35]));
        assert_eq!(projected_end_clock(wall(3_600), 0, film, Some(1000), steady(3_600)), Some([22, 35]));
        assert_eq!(projected_end_clock(wall(-6 * 3_600), 0, film, Some(1000), steady(-6 * 3_600)), Some([15, 35]));
        assert_eq!(projected_end_clock(wall(19_800), 0, film, Some(2000), steady(19_800)), Some([2, 47]), "past midnight, a half-hour zone, doubled speed");
        assert_eq!(projected_end_clock(wall(0), 0, film, None, steady(0)), None, "an unknown rate is not assumed");
        assert_eq!(projected_end_clock(wall(0), film, film, Some(1000), steady(0)), None, "nothing left to project");
    }

    /// **A steady playback's finish time does not move.** Position and wall clock advance together, so
    /// the projected end is one instant; it must not flip with the wall clock's whole second (the
    /// published second is behind the real time by up to 999 ms while the position keeps moving), or
    /// the label would change minutes once a second near a minute boundary and redraw each time.
    #[test]
    fn a_steady_playback_projects_one_finish_across_a_wall_second() {
        const BASE_MS: i64 = 1_795_640_400_000; // 21:00:00.000 UTC
        // Starts 600 ms into a second; the film is 35 min less 600 ms, so it ends exactly 21:35:00.000.
        let film_ns = 35 * 60 * 1_000_000_000i64 - 600_000_000;
        let wall_at = |ms: i64| plx_ui::fmt::Wall { unix_ms: ms, utc_offset_s: 0 };
        for elapsed_ms in (0..2_500).step_by(50) {
            let wall = wall_at(BASE_MS + 600 + elapsed_ms);
            let position_ns = elapsed_ms * 1_000_000;
            assert_eq!(projected_end_clock(wall, position_ns, film_ns, Some(1000), |_| Some(0)), Some([21, 35]), "{elapsed_ms} ms in");
        }
    }

    /// **The finish time is read in the zone at the finish, not at now.** A film that spans a clock
    /// change shows the local time after it: here Central Europe on the night of 2026-10-25, when 03:00
    /// CEST (+2) becomes 02:00 CET (+1) at 01:00 UTC. The zone is a lookup the caller supplies (the app's
    /// clock door), so the case needs no process-wide TZ.
    #[test]
    fn a_title_spanning_a_clock_change_ends_at_the_local_time_after_it() {
        const FALL_BACK: i64 = 1_792_890_000; // 2026-10-25 01:00:00 UTC
        let berlin = |at: i64| Some(if at < FALL_BACK { 7_200 } else { 3_600 });
        let wall = |unix_s| plx_ui::fmt::Wall::from_secs(unix_s, berlin(unix_s).unwrap());
        let hours = |h: i64| h * 3_600 * 1_000_000_000;
        // 00:30 UTC (02:30 CEST) now, a 2 h film: it ends 02:30 UTC = 03:30 CET, not 04:30 by now's +2.
        assert_eq!(projected_end_clock(wall(FALL_BACK - 1_800), 0, hours(2), Some(1000), berlin), Some([3, 30]));
        // Wholly before the change the zone is CEST at both ends: 20:30 UTC + 1 h = 21:30 UTC = 23:30 CEST.
        assert_eq!(projected_end_clock(wall(FALL_BACK - 4 * 3_600 - 1_800), 0, hours(1), Some(1000), berlin), Some([23, 30]));
        // The lookup is asked for the projected end second, not for now.
        let asked = std::cell::Cell::new(None);
        let _ = projected_end_clock(wall(FALL_BACK - 1_800), 0, hours(2), Some(1000), |at| { asked.set(Some(at)); berlin(at) });
        assert_eq!(asked.get(), Some(FALL_BACK - 1_800 + 7_200));
        // A zone that cannot be read at the end falls back to the published offset: the finish is still shown.
        assert_eq!(projected_end_clock(wall(FALL_BACK - 1_800), 0, hours(2), Some(1000), |_| None), Some([4, 30]));
    }

    #[test]
    fn end_time_visibility_requires_a_reliable_movie_or_episode_playback() {
        use super::EndTimeEligibility as E;
        let playing = E { enabled: true, is_movie_or_episode: true, advancing: true, ..E::default() };
        let paused = E { enabled: true, is_movie_or_episode: true, paused: true, ..E::default() };
        assert!(end_time_is_eligible(playing));
        assert!(end_time_is_eligible(paused), "settled pause");
        assert!(!end_time_is_eligible(E { enabled: false, ..playing }), "preference off");
        assert!(!end_time_is_eligible(E { is_movie_or_episode: false, ..playing }), "other content");
        assert!(!end_time_is_eligible(E { is_preview: true, ..playing }), "preview/trailer");
        assert!(!end_time_is_eligible(E { advancing: false, ..playing }), "neither advancing nor paused");
        assert!(!end_time_is_eligible(E { seeking: true, ..playing }), "seek");
        assert!(!end_time_is_eligible(E { loading: true, ..playing }), "loading");
        assert!(!end_time_is_eligible(E { scrubbing: true, ..playing }), "scrub");
        assert!(!end_time_is_eligible(E { seeking: true, ..paused }), "paused seek");
        assert!(!end_time_is_eligible(E { loading: true, ..paused }), "paused loading");
        assert!(!end_time_is_eligible(E { scrubbing: true, ..paused }), "paused scrub");
        assert!(!end_time_is_eligible(E { enabled: false, ..paused }), "paused preference off");
        assert!(!end_time_is_eligible(E { is_preview: true, ..paused }), "paused preview/trailer");
    }

    /// **While paused, the finish time advances once per minute as wall time passes.**
    /// Because the playhead is frozen, `wall + remaining / rate` crosses one minute boundary every
    /// 60 wall seconds regardless of playback speed, so the HUD label stays quiet between minutes
    /// and ticks forward once per minute.
    #[test]
    fn a_paused_playback_advances_the_finish_time_once_per_minute() {
        const BASE_S: i64 = 1_795_640_400; // 21:00:00 UTC
        let pos_ns = 10 * 60 * 1_000_000_000i64;
        let dur_ns = 45 * 60 * 1_000_000_000i64; // 35m remaining
        let wall_at = |s: i64| plx_ui::fmt::Wall::from_secs(s, 0);
        // At 1x: 35m remaining -> 21:35 for seconds 0..60, 21:36 for 60..120, 21:37 for 120..180.
        let mut transitions = Vec::new();
        let mut prev = None;
        for elapsed_s in 0..180 {
            let cur = projected_end_clock(wall_at(BASE_S + elapsed_s), pos_ns, dur_ns, Some(1000), |_| Some(0));
            if prev.is_some() && cur != prev {
                transitions.push((elapsed_s, cur));
            }
            prev = cur;
        }
        assert_eq!(transitions, vec![(60, Some([21, 36])), (120, Some([21, 37]))]);

        // At 1.5x: 35m / 1.5 = 23m20s remaining -> 21:23 for 0..40, 21:24 for 40..100, 21:25 for 100..160.
        let mut fast_transitions = Vec::new();
        let mut prev = None;
        for elapsed_s in 0..160 {
            let cur = projected_end_clock(wall_at(BASE_S + elapsed_s), pos_ns, dur_ns, Some(1500), |_| Some(0));
            if prev.is_some() && cur != prev {
                fast_transitions.push((elapsed_s, cur));
            }
            prev = cur;
        }
        assert_eq!(fast_transitions, vec![(40, Some([21, 24])), (100, Some([21, 25]))]);
    }

    #[test]
    fn projected_finish_uses_remaining_content_time_and_applied_speed() {
        let now = 1_794_219_544_000;
        let thirty_five_minutes = 35 * 60 * 1_000_000_000i64;
        assert_eq!(projected_end_unix_seconds(now, 0, thirty_five_minutes, Some(1000)), Some(now / 1_000 + 2100));
        assert_eq!(projected_end_unix_seconds(now, 0, thirty_five_minutes, Some(2000)), Some(now / 1_000 + 1050));
        assert_eq!(projected_end_unix_seconds(now, 0, thirty_five_minutes, Some(500)), Some(now / 1_000 + 4200));
        assert_eq!(projected_end_unix_seconds(now, 0, thirty_five_minutes, Some(1250)), Some(now / 1_000 + 1680));
        assert_eq!(
            projected_end_unix_seconds(
                now,
                10 * 60 * 1_000_000_000,
                45 * 60 * 1_000_000_000,
                Some(1500),
            ),
            Some(now / 1_000 + 1400)
        );
        assert_eq!(
            projected_end_unix_seconds(86_390_000, 0, 20_000_000_000, Some(1000)),
            Some(86_410),
            "the projection crosses midnight as a Unix timestamp, not local clock arithmetic"
        );
    }

    #[test]
    fn projected_finish_rejects_unknown_invalid_and_overflowing_inputs() {
        let now = 1_794_219_544_000;
        assert_eq!(projected_end_unix_seconds(now, -1, 100, Some(1000)), None);
        assert_eq!(projected_end_unix_seconds(now, 0, 0, Some(1000)), None);
        assert_eq!(projected_end_unix_seconds(now, 10, 10, Some(1000)), None);
        assert_eq!(projected_end_unix_seconds(now, 0, 100, Some(0)), None);
        assert_eq!(
            projected_end_unix_seconds(now, 0, 100, None),
            None,
            "unknown applied rate is not assumed to be 1x"
        );
        assert_eq!(projected_end_unix_seconds(0, 0, 100, Some(1000)), None);
        assert_eq!(projected_end_unix_seconds(i64::MAX, 0, i64::MAX, Some(1)), None);
    }

    #[test]
    fn finish_time_is_stable_near_a_minute_boundary() {
        let duration = 78_300_000_000;
        for elapsed_ms in [0, 500, 1000, 1500] {
            assert_eq!(projected_end_unix_seconds(1_000_200 + elapsed_ms, elapsed_ms * 1_000_000, duration, Some(1000)), Some(1078));
        }
        assert_eq!(projected_end_unix_seconds(1_079_999, 0, 1_000_000, Some(1000)), Some(1080));
    }
}

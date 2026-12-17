//! **The Watch Party room button**, beside the profile chip while the party is in a room. The app
//! supplies what it shows ([`RoomRead`], through `ChromeSnapshot::set_room`); its unfurl is
//! [`StripRender`](super::StripRender)'s `room_expand`, stepped beside the chip's off the same
//! [`TopFocus`](super::TopFocus). At rest it is the group glyph with the head count on a plate at its
//! top-right corner, from two people up; focused, "N in room" unfurls in the plate's place. While the
//! room reconnects the plate is amber and fades down to [`WAIT_PULSE_MIN_A`] and back every
//! [`WAIT_PULSE_S`], on the strip's `room_wait` clock, which runs only while the plate shows
//! ([`plate_shows`]).
//!
//! The button rides the chip's unfurl ([`RoomRide`]). With the pointer it stands still instead: taken
//! from the unfurled chip, it stays where the pointer found it while the chip folds, so a click lands
//! on it, and its label opens there only if it still clears the tabs ([`label_w_standing`]). Once focus
//! leaves, it glides back onto the chip.

use std::ffi::CStr;
use std::os::raw::c_int;

use super::{band_cap_w, band_capsule, band_corner_badge, band_label_alpha, chip_cap, BAND_AIR, BAND_BADGE_OUT, BAND_CAP_CLOSED, CHIP_D, CHIP_NAME_GAP, CHIP_NAME_MAX, TAB_TRACK_PAD};
use crate::{theme, Painter, Rect};

#[derive(Clone, Copy)]
pub struct RoomRead<'a> {
    pub count: usize,
    pub count_text: &'a CStr,
    pub count_w: f32,
    pub label: &'a CStr,
    pub label_w: f32,
    pub waiting: bool,
}

pub const LABEL_SIZE: c_int = theme::size::BODY;
pub const COUNT_SIZE: c_int = theme::size::MICRO;
pub const COUNT_PLATE_H: f32 = 28.0;
const COUNT_PLATE_PAD: f32 = 7.0;
const COUNT_PLATE_OUT: f32 = BAND_BADGE_OUT;
const GLYPH_INSET: f32 = 14.0;
pub const WAIT_PULSE_S: f32 = 1.6;
pub const WAIT_PULSE_MIN_A: f32 = 0.6;

pub fn wait_pulse_alpha(age: f32) -> f32 {
    let (_, cos) = plx_machine::motion::sin_cos(std::f32::consts::TAU * age / WAIT_PULSE_S);
    let swing = 0.5 + 0.5 * cos;
    WAIT_PULSE_MIN_A + (1.0 - WAIT_PULSE_MIN_A) * swing
}

fn plate_colors(waiting: bool) -> ([f32; 4], [f32; 4]) {
    if waiting { (theme::PRESENCE_WAIT, theme::INK_ON_RESUME) } else { (theme::ACCENT, theme::ACCENT_INK) }
}

pub const ROOM_CAP_REST: Rect = room_cap(chip_cap(0.0, 0.0), 0.0, 0.0);
pub const ROOM_CAP_MAX: Rect = room_cap(chip_cap(0.0, 0.0), 1.0, CHIP_NAME_MAX);

pub const fn room_cap(chip: Rect, e: f32, label_w: f32) -> Rect {
    Rect::new(chip.x + chip.w + BAND_AIR, chip.y, band_cap_w(e, label_w), BAND_CAP_CLOSED)
}

pub const fn room_frame(chip: Rect) -> Rect {
    let cap = room_cap(chip, 0.0, 0.0);
    Rect::new(cap.x + TAB_TRACK_PAD, cap.y + TAB_TRACK_PAD, CHIP_D, CHIP_D)
}

pub fn count_plate_w(count_w: f32) -> f32 {
    (count_w + 2.0 * COUNT_PLATE_PAD).max(COUNT_PLATE_H)
}

pub const fn count_plate(cap: Rect, w: f32) -> Rect {
    band_corner_badge(cap, w, COUNT_PLATE_H)
}

pub fn shows_count(count: usize) -> bool {
    count > 1
}

pub fn label_w_within(label_w: f32, budget: f32) -> f32 {
    if label_w <= budget { label_w } else { 0.0 }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoomRide {
    pub pos: f32,
    pub reach: Option<f32>,
}

impl RoomRide {
    pub const fn on_chip(pos: f32) -> Self {
        Self { pos, reach: None }
    }
}

pub fn label_w_standing(label_w: f32, budget: f32, ride: RoomRide, name_w: f32) -> f32 {
    match ride.reach {
        None => label_w,
        Some(reach) => label_w_within(label_w, budget - (chip_cap(reach.clamp(0.0, 1.0), name_w).w - BAND_CAP_CLOSED)),
    }
}

fn label_alpha(room: &RoomRead<'_>, room_expand: f32) -> f32 {
    if room.label_w > 0.0 { band_label_alpha(room_expand.clamp(0.0, 1.0)) } else { 0.0 }
}

pub fn plate_alpha(room: &RoomRead<'_>, room_expand: f32) -> f32 {
    if shows_count(room.count) { 1.0 - label_alpha(room, room_expand) } else { 0.0 }
}

pub fn plate_shows(room: &RoomRead<'_>, room_expand: f32) -> bool {
    plate_alpha(room, room_expand) > 0.004
}

pub fn draw(p: Painter, room: RoomRead<'_>, chip: Rect, room_expand: f32, wait_age: f32, bar_material: Option<plx_gfx::gfx::GlassFace>) {
    let e = room_expand.clamp(0.0, 1.0);
    let cap = room_cap(chip, e, room.label_w);
    band_capsule(p, cap, bar_material, None);
    let glyph = room_frame(chip).inset(GLYPH_INSET);
    crate::icons::draw(p, crate::icons::Icon::Group, glyph, theme::TEXT_PRIMARY);
    let label_a = label_alpha(&room, e);
    if label_a > 0.004 {
        let ty = plx_gfx::text::text_vcenter_y(LABEL_SIZE, 1, cap.cy());
        p.alpha(label_a).text(
            room.label.as_ptr(),
            cap.x + TAB_TRACK_PAD + CHIP_D + CHIP_NAME_GAP,
            ty,
            LABEL_SIZE,
            theme::TEXT_PRIMARY,
            0,
            1,
        );
    }
    if plate_shows(&room, e) {
        let plate_a = plate_alpha(&room, e) * if room.waiting { wait_pulse_alpha(wait_age) } else { 1.0 };
        let plate = count_plate(cap, count_plate_w(room.count_w));
        let plated = p.alpha(plate_a);
        let (fill, ink) = plate_colors(room.waiting);
        plated.rrect(plate, plate.h * 0.5, plate.h * 0.5, fill);
        let ty = plx_gfx::text::text_vcenter_y(COUNT_SIZE, 1, plate.cy());
        plated.text(room.count_text.as_ptr(), plate.cx(), ty, COUNT_SIZE, ink, 1, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_census::{capture_rrects, capture_runs};

    const ROOM: RoomRead<'static> = RoomRead { count: 3, count_text: c"3", count_w: 11.0, label: c"3 in room", label_w: 120.0, waiting: false };

    fn texts(room: RoomRead<'_>, e: f32) -> Vec<String> {
        capture_runs(|| draw(Painter::recording(), room, chip_cap(0.0, 0.0), e, 0.0, None)).into_iter().map(|run| run.text).collect()
    }

    #[test]
    fn the_button_stands_a_rung_after_the_chip_and_unfurls_rightward() {
        let chip = chip_cap(0.0, 0.0);
        assert_eq!(ROOM_CAP_REST, Rect::new(chip.x + chip.w + BAND_AIR, chip.y, chip.w, chip.h));
        let open = room_cap(chip, 1.0, 120.0);
        assert_eq!((open.x, open.y, open.h), (ROOM_CAP_REST.x, ROOM_CAP_REST.y, ROOM_CAP_REST.h));
        assert_eq!(open.w, chip_cap(1.0, 120.0).w, "the chip's own unfurl");
        assert_eq!(room_cap(chip, 1.0, 0.0), ROOM_CAP_REST, "no label, nothing to unfurl for");
        let named = chip_cap(1.0, 200.0);
        assert_eq!(room_cap(named, 0.0, 0.0).x, named.x + named.w + BAND_AIR, "it rides right of the unfurled chip");
        let frame = room_frame(chip);
        let avatar = crate::widgets::CHIP_FRAME;
        assert_eq!((frame.y, frame.w, frame.h), (avatar.y, avatar.w, avatar.h), "its stop is a disc like the chip's");
        assert_eq!((frame.cx(), frame.cy()), (ROOM_CAP_REST.cx(), ROOM_CAP_REST.cy()));
        assert_eq!(room_frame(named).x, room_cap(named, 0.0, 0.0).x + TAB_TRACK_PAD);
    }

    #[test]
    fn the_count_plate_sits_on_the_capsules_top_edge_and_reaches_past_its_corner() {
        let one = count_plate(ROOM_CAP_REST, count_plate_w(9.0));
        assert_eq!((one.w, one.h), (COUNT_PLATE_H, COUNT_PLATE_H), "one digit is a disc");
        assert_eq!(one.y, ROOM_CAP_REST.y);
        assert_eq!(one.y, crate::consts::MARGIN_Y, "the top edge is the safe frame's");
        assert_eq!(one.x + one.w, ROOM_CAP_REST.x + ROOM_CAP_REST.w + COUNT_PLATE_OUT);
        let two = count_plate(ROOM_CAP_REST, count_plate_w(22.0));
        assert_eq!(two.w, 22.0 + 2.0 * COUNT_PLATE_PAD);
        assert_eq!(two.x + two.w, one.x + one.w, "a wider count grows to the left");
        let open = room_cap(chip_cap(0.0, 0.0), 1.0, 150.0);
        assert_eq!(count_plate(open, COUNT_PLATE_H), one, "the plate keeps to the glyph's corner while the button unfurls");
    }

    #[test]
    fn the_glyph_is_the_group_mark_where_the_chip_draws_its_avatar() {
        let glyphs = crate::draw_census::capture_icons(|| draw(Painter::recording(), ROOM, chip_cap(0.0, 0.0), 0.0, 0.0, None));
        let disc = Rect::new(ROOM_CAP_REST.x + TAB_TRACK_PAD, ROOM_CAP_REST.y + TAB_TRACK_PAD, CHIP_D, CHIP_D);
        assert_eq!(glyphs, [(crate::icons::Icon::Group, disc.inset(GLYPH_INSET))]);
    }

    #[test]
    fn the_plate_shows_from_two_people_and_a_label_shows_whole_or_not_at_all() {
        assert!(!shows_count(0) && !shows_count(1) && shows_count(2));
        assert_eq!(label_w_within(120.0, 120.0), 120.0);
        assert_eq!(label_w_within(120.5, 120.0), 0.0);
    }

    #[test]
    fn at_rest_the_button_shows_the_count_and_focused_the_label_in_its_place() {
        assert_eq!(texts(ROOM, 0.0), ["3"]);
        assert_eq!(texts(ROOM, 1.0), ["3 in room"]);
        assert_eq!(texts(RoomRead { count: 1, ..ROOM }, 0.0), Vec::<String>::new(), "alone: no count");
        assert_eq!(texts(RoomRead { label_w: 0.0, ..ROOM }, 1.0), ["3"], "no room for the label: the count stays");
        let rest = capture_rrects(|| draw(Painter::recording(), ROOM, chip_cap(0.0, 0.0), 0.0, 0.0, None));
        let plate = count_plate(ROOM_CAP_REST, count_plate_w(ROOM.count_w));
        let fill = rest.iter().find(|fill| fill.rect == plate).expect("the plate");
        assert_eq!(fill.col, theme::ACCENT);
        let run = capture_runs(|| draw(Painter::recording(), ROOM, chip_cap(0.0, 0.0), 1.0, 0.0, None)).remove(0);
        assert_eq!((run.size, run.bold, run.at.x), (LABEL_SIZE, true, ROOM_CAP_REST.x + TAB_TRACK_PAD + CHIP_D + CHIP_NAME_GAP));
    }

    #[test]
    fn while_the_room_reconnects_the_plate_is_amber_and_fades_to_its_floor_and_back() {
        let waiting = RoomRead { waiting: true, ..ROOM };
        let plate = count_plate(ROOM_CAP_REST, count_plate_w(ROOM.count_w));
        let plate_at = |room: RoomRead<'static>, age: f32| {
            let fills = capture_rrects(|| draw(Painter::recording(), room, chip_cap(0.0, 0.0), 0.0, age, None));
            fills.into_iter().find(|fill| fill.rect == plate).expect("the plate").col
        };
        let count_at = |room: RoomRead<'static>, age: f32| {
            capture_runs(|| draw(Painter::recording(), room, chip_cap(0.0, 0.0), 0.0, age, None)).remove(0).ink
        };
        let faded = |col: [f32; 4], a: f32| [col[0], col[1], col[2], col[3] * a];
        let close = |got: [f32; 4], want: [f32; 4]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-5);
        assert!(close(plate_at(waiting, 0.0), theme::PRESENCE_WAIT), "{:?}", plate_at(waiting, 0.0));
        assert!(close(count_at(waiting, 0.0), theme::INK_ON_RESUME), "{:?}", count_at(waiting, 0.0));
        let half = WAIT_PULSE_S * 0.5;
        assert!(close(plate_at(waiting, half), faded(theme::PRESENCE_WAIT, WAIT_PULSE_MIN_A)), "{:?}", plate_at(waiting, half));
        assert!(close(count_at(waiting, half), faded(theme::INK_ON_RESUME, WAIT_PULSE_MIN_A)), "the count fades with its plate");
        assert!(close(plate_at(waiting, WAIT_PULSE_S), theme::PRESENCE_WAIT), "one beat is one period");
        assert_eq!(plate_at(ROOM, half), theme::ACCENT, "a connected room ignores the clock");
        assert_eq!(count_at(ROOM, half), theme::ACCENT_INK);
        let alphas: Vec<f32> = (0..=160).map(|i| wait_pulse_alpha(WAIT_PULSE_S * i as f32 / 160.0)).collect();
        assert!(alphas.iter().all(|a| (WAIT_PULSE_MIN_A - 1e-6..=1.0 + 1e-6).contains(a)), "{alphas:?}");
        assert!(alphas.windows(2).take(80).all(|w| w[1] <= w[0]), "down for the first half of the beat");
        assert!(alphas.windows(2).skip(80).all(|w| w[1] >= w[0]), "up for the second");
    }

    #[test]
    fn the_reconnect_fade_asks_for_every_frame_while_the_room_waits_and_none_once_it_is_back() {
        use crate::widgets::{StripRender, TabFace, TabLabels, TopFocus};
        use plx_machine::motion::report;
        let _serial = plx_base::testlock::serial();
        let dt = 1.0 / 60.0;
        let faces = [TabFace::Label("Home".into())];
        let labels = TabLabels { generation: 1, faces: &faces };
        let frame = |strip: &mut StripRender| {
            report::frame_begin(dt);
            strip.update(labels, 0, TopFocus::Away, dt);
            (report::page_moving(), report::page_layout_moving())
        };
        let mut strip = StripRender::new();
        for _ in 0..600 {
            frame(&mut strip);
        }
        assert_eq!(frame(&mut strip), (false, false), "premise: a settled bar asks for nothing");
        strip.room_waiting(true);
        let mut lowest = 1.0f32;
        for i in 0..300 {
            assert_eq!(frame(&mut strip), (true, false), "frame {i}: the fade asks for the next frame and moves no layout");
            let age = strip.room_wait_age();
            assert!((0.0..WAIT_PULSE_S).contains(&age), "frame {i}: age {age}");
            lowest = lowest.min(wait_pulse_alpha(age));
        }
        assert!(lowest < WAIT_PULSE_MIN_A + 0.01, "five seconds reach the bottom of the fade: {lowest}");
        let age = strip.room_wait_age();
        strip.room_waiting(true);
        assert_eq!(strip.room_wait_age(), age, "still waiting does not restart the beat");
        strip.room_waiting(false);
        assert_eq!(strip.room_wait_age(), 0.0);
        assert_eq!(frame(&mut strip), (false, false), "the room is back: no frame asked for");
    }

    #[cfg(feature = "devtriggers")]
    #[test]
    fn under_the_screenshot_pipelines_held_clocks_the_fade_stands_still_and_asks_for_nothing() {
        use crate::widgets::{StripRender, TabFace, TabLabels, TopFocus};
        use plx_machine::motion::report;
        let _serial = plx_base::testlock::serial();
        let dt = 1.0 / 60.0;
        let faces = [TabFace::Label("Home".into())];
        let labels = TabLabels { generation: 1, faces: &faces };
        let mut strip = StripRender::new();
        for _ in 0..600 {
            report::frame_begin(dt);
            strip.update(labels, 0, TopFocus::Away, dt);
        }
        strip.room_waiting(true);
        plx_machine::motion::hold_phase_clocks(Some(800));
        let mut asked = Vec::new();
        for _ in 0..30 {
            report::frame_begin(dt);
            strip.update(labels, 0, TopFocus::Away, dt);
            asked.push((report::page_moving(), strip.room_wait_age()));
        }
        plx_machine::motion::hold_phase_clocks(None);
        assert!(asked.iter().all(|&(moving, age)| !moving && (age - 0.8).abs() < 1e-6), "{asked:?}");
    }

    #[test]
    fn the_unfurl_asks_for_a_frame_while_it_moves_and_none_once_it_lands() {
        use crate::widgets::{StripRender, TabFace, TabLabels, TopFocus};
        use plx_machine::motion::report;
        let _serial = plx_base::testlock::serial();
        let dt = 1.0 / 60.0;
        let faces = [TabFace::Label("Home".into()), TabFace::Label("Movies".into())];
        let labels = TabLabels { generation: 1, faces: &faces };
        let run = |strip: &mut StripRender, focus: TopFocus, target: f32| {
            let (mut moving, mut quiet_at) = (0, None);
            for frame in 0..600 {
                report::frame_begin(dt);
                strip.update(labels, 0, focus, dt);
                if report::page_moving() {
                    assert_eq!(frame, moving, "frame {frame}: a frame asked for after the bar had gone quiet");
                    moving += 1;
                } else if quiet_at.is_none() {
                    quiet_at = Some(strip.room_expand_pos());
                }
            }
            let quiet_at = quiet_at.expect("the bar goes quiet");
            assert!((quiet_at - target).abs() < 0.01, "it went quiet at {quiet_at}, short of {target}");
            moving
        };
        let mut strip = StripRender::new();
        for _ in 0..600 {
            report::frame_begin(dt);
            strip.update(labels, 0, TopFocus::Away, dt);
        }
        assert_eq!(run(&mut strip, TopFocus::Away, 0.0), 0, "premise: a settled bar asks for nothing");
        let opening = run(&mut strip, TopFocus::Room, 1.0);
        assert!(opening > 5, "the unfurl asked for {opening} frames");
        assert_eq!(run(&mut strip, TopFocus::Room, 1.0), 0, "an unfurled button held in focus asks for nothing");
        let folding = run(&mut strip, TopFocus::Away, 0.0);
        assert!(folding > 5, "the fold asked for {folding} frames");
    }

    #[test]
    fn the_plate_shows_from_two_people_until_the_label_has_taken_its_place() {
        assert!(plate_shows(&ROOM, 0.0) && plate_alpha(&ROOM, 0.0) == 1.0);
        assert!(!plate_shows(&ROOM, 1.0), "the label has taken its place");
        assert!(!plate_shows(&RoomRead { count: 1, ..ROOM }, 0.0), "alone: no plate");
        assert!(plate_shows(&RoomRead { label_w: 0.0, ..ROOM }, 1.0), "no room for the label: the plate stays");
        let plate = count_plate(ROOM_CAP_REST, count_plate_w(ROOM.count_w));
        for i in 0..=40 {
            let e = i as f32 / 40.0;
            let drawn = capture_rrects(|| draw(Painter::recording(), ROOM, chip_cap(0.0, 0.0), e, 0.0, None))
                .iter().any(|fill| fill.rect == plate);
            assert_eq!(drawn, plate_shows(&ROOM, e), "unfurl {e}: the plate is drawn exactly while it shows");
        }
    }

    #[test]
    fn the_label_opens_beside_a_standing_button_only_where_it_clears_the_tabs() {
        let budget = 320.0;
        let tabs = ROOM_CAP_REST.x + ROOM_CAP_REST.w + budget + CHIP_NAME_GAP + crate::widgets::CHIP_NAME_TAIL;
        assert_eq!(label_w_standing(120.0, budget, RoomRide::on_chip(1.0), 300.0), 120.0, "riding the chip: the label the bar priced");
        for name_w in [0.0, 40.0, 150.0, 300.0] {
            for i in 0..=10 {
                let reach = i as f32 / 10.0;
                let label_w = label_w_standing(120.0, budget, RoomRide { pos: reach, reach: Some(reach) }, name_w);
                assert!(label_w == 120.0 || label_w == 0.0, "whole or not at all: {label_w}");
                let cap = room_cap(chip_cap(reach, name_w), 1.0, label_w);
                assert!(cap.x + cap.w <= tabs + 1e-3, "name {name_w} at {reach}: the button ends at {} past the tabs at {tabs}", cap.x + cap.w);
            }
        }
        assert_eq!(label_w_standing(120.0, budget, RoomRide { pos: 1.0, reach: Some(1.0) }, 40.0), 120.0, "a short name leaves it room");
        assert_eq!(label_w_standing(120.0, budget, RoomRide { pos: 1.0, reach: Some(1.0) }, 300.0), 0.0, "a long one does not");
    }

    #[test]
    fn under_the_pointer_a_button_taken_from_the_unfurled_chip_stands_where_it_was_until_focus_leaves() {
        use crate::widgets::{StripRender, TabFace, TabLabels, TopFocus};
        use plx_machine::motion::report;
        let _serial = plx_base::testlock::serial();
        let dt = 1.0 / 60.0;
        let faces = [TabFace::Label("Home".into())];
        let labels = TabLabels { generation: 1, faces: &faces };
        let step = |strip: &mut StripRender, focus: TopFocus| {
            report::frame_begin(dt);
            strip.update(labels, 0, focus, dt);
            report::page_moving()
        };
        let mut strip = StripRender::new();
        strip.pointer_mode(true);
        for _ in 0..120 { step(&mut strip, TopFocus::Chip); }
        let unfurled = strip.room_ride();
        assert!(unfurled.pos > 0.99 && unfurled.reach.is_none(), "premise: the button rides the unfurled chip: {unfurled:?}");
        for i in 0..120 {
            step(&mut strip, TopFocus::Room);
            assert_eq!(strip.room_ride().pos, unfurled.pos, "frame {i}: the button stays under the pointer");
        }
        assert!(strip.chip_expand_pos() < 0.01 && strip.room_expand_pos() > 0.99,
            "the chip folds and the button unfurls where it stands ({}, {})", strip.chip_expand_pos(), strip.room_expand_pos());
        assert!(!step(&mut strip, TopFocus::Room), "a standing button that has unfurled asks for nothing");
        assert!(step(&mut strip, TopFocus::Pill(0)), "focus gone, the button glides back");
        assert!(strip.room_ride().pos > 0.5 * unfurled.pos, "a glide, not a jump: {:?}", strip.room_ride());
        let (mut last, mut frames) = (strip.room_ride().pos, 0);
        while strip.room_ride().reach.is_some() {
            step(&mut strip, TopFocus::Pill(0));
            let ride = strip.room_ride();
            assert!(ride.pos <= last && ride.pos >= strip.chip_expand_pos(), "frame {frames}: {ride:?} after {last}, chip at {}", strip.chip_expand_pos());
            last = ride.pos;
            frames += 1;
            assert!(frames < 600, "the glide back ends");
        }
        assert!(frames > 5, "it glides back over {frames} frames");
        assert_eq!(strip.room_ride(), RoomRide::on_chip(strip.chip_expand_pos()), "back on the chip");
        assert!(!step(&mut strip, TopFocus::Pill(0)), "home, it asks for nothing");
    }

    #[test]
    fn a_button_that_stood_keeps_its_reach_until_its_label_has_folded() {
        use crate::widgets::{StripRender, TabFace, TabLabels, TopFocus};
        use plx_machine::motion::report;
        let _serial = plx_base::testlock::serial();
        let dt = 1.0 / 60.0;
        let faces = [TabFace::Label("Home".into())];
        let labels = TabLabels { generation: 1, faces: &faces };
        let step = |strip: &mut StripRender, focus: TopFocus| {
            report::frame_begin(dt);
            strip.update(labels, 0, focus, dt);
        };
        let mut strip = StripRender::new();
        strip.pointer_mode(true);
        for _ in 0..120 { step(&mut strip, TopFocus::Chip); }
        for _ in 0..120 { step(&mut strip, TopFocus::Room); }
        for _ in 0..5 { step(&mut strip, TopFocus::Pill(0)); }
        strip.pointer_mode(false);
        for i in 0..240 {
            step(&mut strip, TopFocus::Room);
            assert!(strip.room_ride().reach.is_some(), "frame {i}: back by the D-pad mid-glide, the label keeps the reach it was priced at");
        }
        assert!((strip.room_ride().pos - strip.chip_expand_pos()).abs() < 1e-3, "the button has rejoined the chip");
        let mut frames = 0;
        while strip.room_ride().reach.is_some() {
            step(&mut strip, TopFocus::Pill(0));
            frames += 1;
            assert!(frames < 600, "the reach ends");
        }
        assert!(strip.room_expand_pos() < 0.01, "the reach ends once the label has folded, at {}", strip.room_expand_pos());
    }

    #[test]
    fn a_standing_button_handed_back_to_the_unfurling_chip_never_slides_under_it() {
        use crate::widgets::{StripRender, TabFace, TabLabels, TopFocus};
        use plx_machine::motion::report;
        let _serial = plx_base::testlock::serial();
        let dt = 1.0 / 60.0;
        let faces = [TabFace::Label("Home".into())];
        let labels = TabLabels { generation: 1, faces: &faces };
        let step = |strip: &mut StripRender, focus: TopFocus| {
            report::frame_begin(dt);
            strip.update(labels, 0, focus, dt);
        };
        let mut strip = StripRender::new();
        strip.pointer_mode(true);
        for _ in 0..120 { step(&mut strip, TopFocus::Chip); }
        for _ in 0..120 { step(&mut strip, TopFocus::Room); }
        assert!(strip.room_ride().reach.is_some(), "premise: the button stands");
        for i in 0..240 {
            step(&mut strip, TopFocus::Chip);
            let (ride, chip) = (strip.room_ride().pos, strip.chip_expand_pos());
            assert!(ride >= chip, "frame {i}: the button at {ride} stays clear of the chip unfurled to {chip}");
        }
    }

    #[test]
    fn by_the_d_pad_or_at_rest_the_button_rides_the_chip() {
        use crate::widgets::{StripRender, TabFace, TabLabels, TopFocus};
        use plx_machine::motion::report;
        let _serial = plx_base::testlock::serial();
        let dt = 1.0 / 60.0;
        let faces = [TabFace::Label("Home".into())];
        let labels = TabLabels { generation: 1, faces: &faces };
        let step = |strip: &mut StripRender, focus: TopFocus| {
            report::frame_begin(dt);
            strip.update(labels, 0, focus, dt);
        };
        let mut keys = StripRender::new();
        for _ in 0..120 { step(&mut keys, TopFocus::Chip); }
        for i in 0..120 {
            step(&mut keys, TopFocus::Room);
            assert_eq!(keys.room_ride(), RoomRide::on_chip(keys.chip_expand_pos()), "frame {i}: by the D-pad it rides the folding chip");
        }
        let mut rest = StripRender::new();
        rest.pointer_mode(true);
        for _ in 0..120 { step(&mut rest, TopFocus::Away); }
        for i in 0..120 {
            step(&mut rest, TopFocus::Room);
            assert_eq!(rest.room_ride(), RoomRide::on_chip(0.0), "frame {i}: a button at rest has nowhere to stand");
        }
    }
}

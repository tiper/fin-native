//! Detail's continuous shade and text contrast over bright, white, and dark artwork.

use super::*;
#[allow(unused_imports)]
use super::test_support::*;

#[test]
fn the_trailer_shade_clears_the_space_left_by_the_title() {
    use crate::landing_hero::{detail_shade, PREVIEW_FIELD};

    let still = detail_shade(1.0, 1.0, 1.0, 0.0);
    assert!(still.alpha(400.0, 480.0) > 0.3, "rest vignette supports the title band");
    let mut previous = detail_shade(1.0, PREVIEW_FIELD, 1.0, 0.0).alpha(400.0, 480.0);
    for progress in [0.25, 0.5, 0.75, 1.0] {
        let alpha = detail_shade(1.0, PREVIEW_FIELD, 1.0, progress).alpha(400.0, 480.0);
        assert!(alpha <= previous, "the vacated title area should lighten as the logo moves ({previous} -> {alpha})");
        previous = alpha;
    }
    let preview = detail_shade(1.0, PREVIEW_FIELD, 1.0, 1.0);
    for y in [260.0, 360.0, 480.0, 520.0] {
        assert_eq!(preview.alpha(400.0, y), 0.0, "the gap under the compact logo at y={y}");
    }
    let logo_shade = preview.alpha(300.0, 85.0);
    for x in [0.0, 576.0, 960.0, 1920.0] {
        assert_eq!(preview.alpha(x, 85.0), logo_shade, "the top fade has no patch behind the logo");
    }
    assert!((0.4..0.55).contains(&logo_shade), "the shade supports the compact logo without a dark patch");
    assert!(preview.alpha(300.0, 175.0) < logo_shade);
    assert!(preview.alpha(1200.0, 700.0) > 0.6, "the lower text keeps its shade");
}

/// Weakest contrast over a text box, sampled through the same shade the page uses.
fn detail_worst(
    shade: &WashScrim,
    ink: [f32; 4],
    art: f32,
    (x0, x1): (f32, f32),
    (y0, y1): (f32, f32),
) -> (f32, f32, f32, f32) {
    let mut worst = (f32::INFINITY, x0, y0, 0.0);
    for ix in 0..=16 {
        for iy in 0..=4 {
            let (x, y) = (x0 + (x1 - x0) * ix as f32 / 16.0, y0 + (y1 - y0) * iy as f32 / 4.0);
            let total = shade.alpha(x, y);
            let c = contrast_over_art(ink, art, total);
            if c < worst.0 {
                worst = (c, x, y, total);
            }
        }
    }
    worst
}

/// Grade Detail's rest vignette at the hero copy anchors, verify the upper-right artwork stays
/// luminous (clear zone), and grade the video-bound preview rows.
#[test]
fn the_hero_text_reads_over_bright_artwork() {
    use crate::consts::{MARGIN_X, SCR_W};
    let hc = crate::detail_layout::hero_chain(
        72.0, true, &crate::fixture::FixtureMeasure,
    );
    let det_col_r = MARGIN_X + crate::detail_layout::HERO_TEXT_W;
    let shade = crate::landing_hero::detail_shade(1.0, 1.0, 1.0, 0.0);
    assert_eq!(shade.ink, theme::scrim_black(1.0), "Detail's hero vignette uses pure black ink");

    // Airy upper-right clear zone: the radial vignette opens around (0.667 * SCR_W, 0).
    assert_eq!(
        shade.alpha(SCR_W * 0.667, 200.0),
        0.0,
        "Detail's upper-right hero artwork must stay clear of the radial vignette"
    );

    // Rest vignette anchors (left column start + lower-right people column over bottom fade).
    let rest_points: [(&str, f32, f32, [f32; 4], f32, f32); 5] = [
        ("detail title", MARGIN_X, detail_title_cap_top(), theme::hero::INK_PRIMARY, 3.0, 2.5),
        ("detail meta", MARGIN_X, hc.meta_y, theme::hero::INK_SECONDARY, 3.0, 2.5),
        ("detail synopsis", MARGIN_X, hc.syn_y, theme::hero::INK_READING_SECONDARY, 3.0, 2.5),
        ("detail facts", MARGIN_X, hc.facts_y, crate::detail_layout::FACTS_INK, 3.0, 2.5),
        ("detail people (bottom)", SCR_W - MARGIN_X, hc.btn_y + StatusOverlay::CTRL_H, crate::detail_layout::PEOPLE_INK, 3.0, 2.5),
    ];
    for (label, x, y, ink, min_bright, min_white) in rest_points {
        let total = shade.alpha(x, y);
        for (art, floor) in [(0.85f32, min_bright), (1.0, min_white)] {
            let c = contrast_over_art(ink, art, total);
            assert!(
                c >= floor,
                "{label} at ({x:.0},{y:.0}) over art {art}: {c:.2}:1, under its {floor}:1 floor (total alpha {total:.3})"
            );
        }
    }

    // Video-bound rows. The compact logo and the synopsis still need contrast, including when
    // no ratings row pushes the synopsis down.
    let ceiling = crate::landing_hero::PREVIEW_FIELD;
    let preview = crate::landing_hero::detail_shade(1.0, ceiling, 1.0, 1.0);
    let synopsis = crate::detail_layout::hero_chain(34.0, false, &crate::fixture::FixtureMeasure).syn_y;
    let corner_run = (crate::detail_layout::PREVIEW_LOGO_X, crate::detail_layout::PREVIEW_LOGO_X + crate::detail_layout::PREVIEW_LOGO_MAX_W);
    let corner_span = (crate::detail_layout::PREVIEW_LOGO_Y, crate::detail_layout::PREVIEW_LOGO_Y + crate::hero_logo::band_h(crate::hero_logo::LogoRung::Compact));
    for (art, floor) in [(0.85f32, 3.0f32), (1.0, 2.5)] {
        let (c, x, y, total) = detail_worst(&preview, theme::hero::INK_PRIMARY, art, corner_run, corner_span);
        eprintln!("detail logo in the trailer corner art {art:.2}: {c:5.2}:1 (floor {floor}) at ({x:.0},{y:.0}) total alpha {total:.3}");
        assert!(c >= floor, "the risen logo over art {art}: {c:.2}:1, under its {floor}:1 floor");
        let (c, ..) = detail_worst(&preview, theme::hero::INK_READING_SECONDARY, art, (MARGIN_X, det_col_r), (synopsis, synopsis + 34.0));
        assert!(c >= floor, "the preview synopsis over art {art}: {c:.2}:1, under its {floor}:1 floor");
    }
}

/// Translucent inks (`theme::hero::INK_*`) must be composited over the scrimmed backdrop rather
/// than graded as opaque `[1, 1, 1]`.
#[test]
fn contrast_over_art_composites_translucent_ink_over_scrimmed_art() {
    assert!(
        (contrast_over_art(theme::white(0.0), 0.85, 0.7) - 1.0).abs() < 1e-5,
        "zero-alpha ink is invisible (1:1), never opaque white"
    );
    assert!(
        contrast_over_art(theme::white(0.15), 1.0, 0.6) < 2.0,
        "15% white over a 60%-scrimmed white backdrop must fail contrast"
    );
    let full = contrast_over_art(theme::hero::INK_PRIMARY, 0.85, 0.7);
    let mid = contrast_over_art(theme::hero::INK_READING_SECONDARY, 0.85, 0.7);
    assert!(
        mid > 1.0 && mid < full,
        "translucent hero ink ({mid:.2}:1) sits strictly between invisible and opaque white ({full:.2}:1)"
    );
}

/// Over dark artwork (`art = 0.0`), every Detail hero ink role keeps strong legibility.
#[test]
fn detail_hero_inks_read_over_dark_artwork() {
    use crate::consts::{MARGIN_X, SCR_W};
    let m = &crate::fixture::FixtureMeasure;
    let three_line_h = crate::HERO_SYN_MAXLINES as f32 * crate::HERO_SYN_LEAD;
    let rated = crate::detail_layout::hero_chain(three_line_h, true, m);
    let det_col_r = MARGIN_X + crate::detail_layout::HERO_TEXT_W;
    let people_l = SCR_W - MARGIN_X - crate::detail_layout::PEOPLE_W;
    let people_top = crate::detail_layout::people_top(
        rated.btn_y,
        crate::detail_layout::PEOPLE_MAX_LINES,
        theme::size::CAPTION as f32,
    );
    let shade = crate::landing_hero::detail_shade(1.0, 1.0, 1.0, 0.0);
    let dark_rows: [(&str, (f32, f32), (f32, f32), [f32; 4], f32); 7] = [
        ("detail title", (MARGIN_X, det_col_r), (detail_title_cap_top(), crate::detail_layout::TITLE_BOTTOM), theme::hero::INK_PRIMARY, 4.5),
        ("detail meta", (MARGIN_X, 700.0), (rated.meta_y, rated.meta_y + BADGE_H), theme::hero::INK_SECONDARY, 4.5),
        ("detail rating caption", (MARGIN_X, 700.0), (rated.ratings_y, rated.ratings_y + RATING_MARK_D), theme::hero::INK_TERTIARY, 3.0),
        ("detail synopsis", (MARGIN_X, det_col_r), (rated.syn_y, rated.syn_y + three_line_h), theme::hero::INK_READING_SECONDARY, 4.5),
        ("detail facts", (MARGIN_X, 1270.0), (rated.facts_y, rated.facts_y + theme::hero::FACTS_H), crate::detail_layout::FACTS_INK, 4.5),
        ("detail people", (people_l, SCR_W - MARGIN_X), (people_top, people_top + crate::detail_layout::PEOPLE_LEAD), crate::detail_layout::PEOPLE_INK, 4.5),
        ("detail people label", (people_l, SCR_W - MARGIN_X), (people_top, people_top + crate::detail_layout::PEOPLE_LEAD), theme::hero::INK_TERTIARY, 3.0),
    ];
    for (label, xs, ys, ink, floor) in dark_rows {
        let (c, x, y, total) = detail_worst(&shade, ink, 0.0, xs, ys);
        assert!(
            c >= floor,
            "{label} over dark art at ({x:.0},{y:.0}): {c:.2}:1 < {floor}:1 (shade {total:.3})"
        );
    }
}

/// Where, walking down column `x` from the top, the shade first reaches `level`.
fn contour_y(shade: &WashScrim, x: f32, level: f32) -> f32 {
    (0..=1080).map(|y| y as f32).find(|&y| shade.alpha(x, y) >= level).unwrap_or(1080.0)
}

/// **The hero's vignette falls off in a curve, not a horizontal box edge** (discussion #1460):
/// walking right across the upper-left (`x = 100` to `x = 500`), where the shade reaches 0.35
/// drops steadily downward instead of forming a flat horizontal bar.
#[test]
fn the_side_shade_falls_off_in_a_curve_not_a_box_corner() {
    use crate::landing_hero::detail_shade;
    let shade = detail_shade(1.0, 1.0, 1.0, 0.0);
    let half = 0.35;
    let (top_left, top_inner) = (contour_y(&shade, 100.0, half), contour_y(&shade, 500.0, half));
    eprintln!("detail vignette: top edge y={top_left} (x=100) y={top_inner} (x=500)");
    assert!(
        top_inner - top_left >= 100.0,
        "detail: the shade's top edge is too flat (y={top_left} on x=100, y={top_inner} on x=500)"
    );
}

/// **The hero vignette has no sharp edge anywhere: it changes slowly in every direction.**
/// Graded on the gradient's magnitude over the whole frame against the vignette's 0.80 peak.
#[test]
fn the_side_shade_has_no_edge_anywhere() {
    let shade = crate::landing_hero::detail_shade(1.0, 1.0, 1.0, 0.0);
    let limit = 1.6 * 0.80 / 400.0;
    let mut worst = (0.0f32, 0.0, 0.0);
    for y in (1..1080).step_by(4) {
        for x in (1..1920).step_by(4) {
            let (x, y) = (x as f32, y as f32);
            let gx = (shade.alpha(x + 1.0, y) - shade.alpha(x - 1.0, y)) * 0.5;
            let gy = (shade.alpha(x, y + 1.0) - shade.alpha(x, y - 1.0)) * 0.5;
            let g = (gx * gx + gy * gy).sqrt();
            if g > worst.0 {
                worst = (g, x, y);
            }
        }
    }
    let (g, x, y) = worst;
    eprintln!("detail vignette: steepest {g:.5}/px at ({x},{y}), limit {limit:.5}");
    assert!(g <= limit, "detail: the vignette changes {g:.5}/px at ({x},{y}), over {limit:.5}: a visible edge");
}

//! The **morph** open style: a glass opener (a pill or circular button) grows into its menu panel
//! and collapses back into it instead of fading and sliding on [`crate::popover::K_APPEAR`].
//! Selected per popover ([`crate::popover::Popover::morphing`]; opened with
//! [`crate::popover::Popover::open_from`]). The item hold menu does not morph: it keeps the opener
//! lift and the shared appear.
//!
//! ## Choreography (refactored morph)
//!
//! 1. **Container geometry (anchored to the opener, no prolonged empty capsule)**:
//!    - **Open (~320 ms)**: width leads height (`K_WIDTH > K_HEIGHT` and a brief [`HEIGHT_LAG`]), so
//!      the opener widens into a card first and then unfolds downward rather than shooting into a
//!      narrow vertical capsule.
//!    - **Close (~240 ms, 0% overshoot)**: critically damped with NO outward bulge kick; height
//!      collapses faster than width (`K_CLOSE_H > K_CLOSE_W`), folding upward into a horizontal bar
//!      aligned with the opener and then narrowing smoothly straight back into the opener button.
//!    - **Corner radius**: starts at the opener's pill radius and eases smoothly to the panel's
//!      final `panel_radius` already by 50–60% of opening ([`SHAPE_END_AT`]), never ballooning into
//!      a giant capsule on large menus.
//!    - **Liquid character**: the glass stays frosted from its first visible frame to hand-back
//!      (`clear == 0.0`) and joins smoothly to the opener via a subtle smooth-minimum [`Merge`]
//!      during early detachment on open and final seal-in on close.
//!
//! 2. **Adaptive elasticity**:
//!    - Opening uses underdamped springs whose damping ratio [`adaptive_zeta`] scales smoothly from
//!      [`ZETA_SMALL`] (~3.5% overshoot on small menus) to [`ZETA_LARGE`] (~0.7% overshoot on large
//!      menus) as the size delta between opener and panel grows, keeping small menus lively without
//!      large menus bouncing excessively.
//!
//! 3. **Content**:
//!    - Uniform subtle scale from [`CONTENT_SCALE_FROM`] (0.94) to 1.0 — decoupled from container
//!      aspect ratio on both open and close (no stretching/squishing with `rect.h / panel.h`).
//!    - On open, content fades in from 14% to 72% of opening progress ([`ROWS_FROM_AT`],
//!      [`ROWS_OPAQUE_AT`]), overlapping the opener label dissolve ([`OPENER_OUT_AT`]).
//!    - On close, content lingers through the first half of the collapse ([`K_OUT`]) before fading
//!      cleanly away ahead of the opener label's return.
//!
//! 4. **Continuous white focus state**:
//!    - When the opener has a flat white focused fill (`Popover::opener_fill`) and the menu table
//!      has a focused selection pill, `Popover::morph_focus_and_rows` draws ONE continuous white
//!      focus pill at full opacity inside the glass clip, morphing its rect and radius from the
//!      opener button straight into the focused row's highlight pill on open and straight back into
//!      the opener button on close ([`Frame::focus_pill`]).
//!    - The host's lifted opener (`Z::OPENER`, drawn at [`Frame::opener_alpha`]) dissolves its
//!      label out over that solid white pill at the start of open and back in over it at the end of
//!      close, so white focus continuity never dips or disappears between button and menu item.
//!
//! **No measured opener, no morph.** [`Frame`] with `from == None` is the fade+scale FALLBACK:
//! the panel scales about its centre from [`FALLBACK_SCALE_FROM`] to 1 and its glass fades in on
//! the same fill curve.

use crate::{Rect, Spring, Zoom};

/// Default panel corner radius fallback for callers with no radius of their own.
pub const PANEL_RADIUS: f32 = 22.0;
/// Fraction of opening geometry progress by which the corner radius reaches the panel's final
/// radius (50–60% of opening), preventing a prolonged capsule shape on large menus.
pub const SHAPE_END_AT: f32 = 0.55;
/// Width spring stiffness on open: leads height so the container widens before unfolding downward.
pub const K_WIDTH: f32 = 660.0;
/// Height spring stiffness on open: follows width and settles cleanly around ~320 ms.
pub const K_HEIGHT: f32 = 460.0;
/// Short head start for width on open (~1 frame at 60 fps) so width unmistakably leads height.
pub const HEIGHT_LAG: f32 = 0.016;
/// Damping ratio for small size deltas (small menus): ~3.6% overshoot (within 3–4%).
pub const ZETA_SMALL: f32 = 0.725;
/// Damping ratio for large size deltas (large menus): ~0.7% overshoot (controlled, no big bounce).
pub const ZETA_LARGE: f32 = 0.845;
/// Size delta (px) at or below which [`adaptive_zeta`] uses [`ZETA_SMALL`].
pub const SPAN_SMALL: f32 = 180.0;
/// Size delta (px) at or above which [`adaptive_zeta`] reaches [`ZETA_LARGE`].
pub const SPAN_LARGE: f32 = 650.0;
/// Default size span (px) when a caller steps [`Morph`] without naming an opener/panel pair.
const DEFAULT_SPAN: f32 = 220.0;

/// Height spring stiffness on close (critically damped, 0% overshoot): collapses faster than width
/// (~160 ms) so tall menus fold upward before narrowing horizontally into the opener.
pub const K_CLOSE_H: f32 = 680.0;
/// Width spring stiffness on close (critically damped, 0% overshoot): finishes pulling horizontally
/// into the opener at ~240 ms.
pub const K_CLOSE_W: f32 = 290.0;
/// Negative close target so critically damped close springs cross 0 decisively at ~240 ms instead
/// of crawling through a long asymptotic tail (the rect clamps at 0).
pub const CLOSE_W_TARGET: f32 = -0.10;
pub const CLOSE_H_TARGET: f32 = -0.10;
/// Close arrival threshold for both axes (progress units): at 0.002 the rect is sub-pixel from the
/// opener and hands back cleanly.
const CLOSE_DONE_AT: f32 = 0.002;

/// Content fade-out spring stiffness on close: critically damped toward [`OUT_TARGET`] so content
/// lingers smoothly through ~135 ms of the 240 ms close, then clears cleanly before the opener
/// label returns.
pub const K_OUT: f32 = 520.0;
/// Target for the close content fade spring (`out` is clamped to `0..=1`).
pub const OUT_TARGET: f32 = 1.15;

/// Uniform content scale start value (`0.94 -> 1.0`): subtle depth without distorting text.
pub const CONTENT_SCALE_FROM: f32 = 0.94;
/// Leading-axis progress at which the frosted glass body and shadow reach full opacity on open.
pub const FILL_AT: f32 = 0.18;
/// Opening progress at which menu rows begin fading in.
pub const ROWS_FROM_AT: f32 = 0.14;
/// Opening progress at which menu rows finish fading in.
pub const ROWS_OPAQUE_AT: f32 = 0.72;
/// Width progress over which the lifted opener's label dissolves into the solid white focus pill
/// on open — wide enough to overlap cleanly with the arriving menu row text (no empty white pill).
pub const OPENER_OUT_AT: f32 = 0.52;
/// Remaining close progress over which the lifted opener's label fades back in on top of the
/// returning solid white focus pill — early enough that the returning button never sits empty.
pub const OPENER_BACK_AT: f32 = 0.34;
/// Fraction of close content fade (`out`) by which non-selected intermediate rows and headers
/// finish dimming, so the returning white pill never visually highlights items it passes over.
pub const CLOSE_OTHER_OUT_AT: f32 = 0.48;
/// Progress threshold for the liquid smooth-minimum join around the opener on open detachment and
/// close seal-in.
pub const MERGE_END_AT: f32 = 0.35;
/// Smooth-minimum reach in px for the liquid glass join: subtle (4 px -> 1 px inflation) so the
/// glass seals into the button without inflating a dark rim past the white pill on frame 1.
pub const MERGE_K: f32 = 4.0;
/// Fallback scale when the opener has no measured rect to morph from.
pub const FALLBACK_SCALE_FROM: f32 = 0.94;

/// Everything a draw needs from the morph at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// The surface's current rect.
    pub rect: Rect,
    /// Its current corner radius.
    pub radius: f32,
    /// Combined geometry progress `0..=1` (0 = opener, 1 = settled panel).
    pub progress: f32,
    /// Width progress (`>= 0`, may exceed 1 during elastic open overshoot), used for horizontal
    /// interpolation of the continuous focus pill.
    pub pw: f32,
    /// Height progress (`>= 0`, may exceed 1 during elastic open overshoot), used for vertical
    /// interpolation of the continuous focus pill.
    pub ph: f32,
    /// Vertical progress for the continuous focus pill: leads `ph` on open so the white pill
    /// arrives at the selected row ahead of its text fade-in (clamped inside `self.rect`), and
    /// follows `ph` on close so it glides straight back into the opener as the panel folds up.
    pub focus_y_t: f32,
    /// Corner-radius interpolation factor `0..=1` for the continuous focus pill (`opener_r -> pill_r`).
    pub focus_rad_t: f32,
    /// Fill/alpha interpolation factor `0..=1` for the continuous focus pill (`opener_fill -> focus_fill`).
    pub focus_color_t: f32,
    /// The glass's alpha (and shadow factor with an opener).
    pub ground_alpha: f32,
    /// Alpha of the panel's rows: 0 until [`ROWS_FROM_AT`], 1 by [`ROWS_OPAQUE_AT`], never above
    /// [`ground_alpha`](Self::ground_alpha).
    pub content_alpha: f32,
    /// Extra opacity multiplier (`0..=1`) for non-selected rows and section headers: `1.0` on open,
    /// dimming earlier than the selected row on close ([`CLOSE_OTHER_OUT_AT`]) so intermediate
    /// items never read as highlighted when the white focus pill returns to the opener.
    pub other_rows_alpha: f32,
    /// True while closing (`step(false, dt)`), so the table keeps dark ink strictly on the
    /// originally selected row rather than flipping intermediate rows as the white pill glides back.
    pub closing: bool,
    /// Uniform scale of the rows about [`rows_anchor`]: [`CONTENT_SCALE_FROM`] (0.94) -> 1.0,
    /// decoupled from container aspect ratio on both open and close.
    pub rows_scale: f32,
    /// Opacity of the host's lifted opener (`Z::OPENER`): 1 at rest, dissolving smoothly over the
    /// solid white focus pill on open and fading back in over it at the end of close.
    pub opener_alpha: f32,
    /// Optional smooth-minimum join shape for the glass shader (`None` when settled or fallback).
    pub merge: Option<Merge>,
    /// Modal dim share `0..=1`.
    pub dim: f32,
}

impl Frame {
    /// What the glass wears at this instant: the join, as the gfx layer draws it. Clarity is always
    /// 0 so the morph stays frosted from its first visible frame to hand-back.
    pub fn glass_morph(&self, opener_fill: Option<[f32; 4]>) -> plx_gfx::gfx::GlassMorph {
        plx_gfx::gfx::GlassMorph {
            merge: self.merge.map(|m| plx_gfx::gfx::GlassMerge {
                rect: m.rect,
                radius: m.radius,
                k: m.k,
                tint: opener_fill.map_or([0.0; 4], |c| [c[0], c[1], c[2], m.tint * c[3]]),
            }),
            clear: 0.0,
        }
    }

    /// The continuous white focus pill's `(rect, radius)` bridging `opener` to `target_rect`
    /// (with settled corner radius `target_rad`). Horizontal edges follow `self.pw` and vertical
    /// edges follow `self.focus_y_t` (clamped cleanly inside `self.rect` on every frame).
    pub fn focus_pill(&self, opener: Rect, target_rect: Rect, target_rad: f32) -> (Rect, f32) {
        let w = lerp_f(opener.w, target_rect.w, self.pw).max(1.0);
        let h = lerp_f(opener.h, target_rect.h, self.focus_y_t).max(1.0);
        let x = lerp_f(opener.x, target_rect.x, self.pw);
        let raw_y = lerp_f(opener.y, target_rect.y, self.focus_y_t);
        // Keep the pill strictly within the container's vertical bounds even when focus_y_t leads ph.
        let min_y = self.rect.y;
        let max_y = (self.rect.y + self.rect.h - h).max(min_y);
        let y = raw_y.clamp(min_y, max_y);
        let rect = Rect::new(x, y, w, h);
        let opener_r = opener.w.min(opener.h) * 0.5;
        let cap = rect.w.min(rect.h) * 0.5;
        let radius = lerp_f(opener_r, target_rad, self.focus_rad_t).min(cap);
        (rect, radius)
    }
}

/// The second shape of a merging glass: where it is, how round, and how far its neck reaches.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Merge {
    /// The shape's rect.
    pub rect: Rect,
    /// Its corner radius.
    pub radius: f32,
    /// The smooth-minimum reach in px ([`MERGE_K`]).
    pub k: f32,
    /// How much of the opener's focused fill the join wears (`0` = glass, `1` = opener fill).
    pub tint: f32,
}

/// `x` mapped from `[a, b]` to `[0, 1]`, clamped.
fn ramp(x: f32, a: f32, b: f32) -> f32 {
    ((x - a) / (b - a)).clamp(0.0, 1.0)
}

/// The smoothstep of `x` over `[a, b]`.
fn smooth(x: f32, a: f32, b: f32) -> f32 {
    let u = ramp(x, a, b);
    u * u * (3.0 - 2.0 * u)
}

/// Adaptive spring damping ratio for an opening travel of `delta_px` pixels: smaller menus stay
/// lively ([`ZETA_SMALL`], ~3.6% overshoot) while larger menus damp higher ([`ZETA_LARGE`], ~0.7%
/// overshoot) so relative overshoot never feels excessive on tall or wide panels.
pub fn adaptive_zeta(delta_px: f32) -> f32 {
    lerp_f(ZETA_SMALL, ZETA_LARGE, smooth(delta_px, SPAN_SMALL, SPAN_LARGE))
}

/// The fill crossover at progress `t`: a smoothstep over `[0, FILL_AT]`.
pub fn fill_at(t: f32) -> f32 {
    smooth(t, 0.0, FILL_AT)
}

/// The opener label's alpha on open at leading progress `t`: `1 - smoothstep(0, OPENER_OUT_AT, t)`.
pub fn opener_alpha_at(t: f32) -> f32 {
    1.0 - smooth(t, 0.0, OPENER_OUT_AT)
}

/// The modal dim's share at progress `t`: a smoothstep over `[0, 1]`.
pub fn dim_at(t: f32) -> f32 {
    smooth(t, 0.0, 1.0)
}

/// The merge shape's scale at progress `t`: `1 - smoothstep(0, MERGE_END_AT, t)`.
pub fn merge_scale_at(t: f32) -> f32 {
    1.0 - smooth(t, 0.0, MERGE_END_AT)
}

/// `a` to `b` by `t`.
fn lerp_f(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// The panel's rect when width progress is `pw` and height progress is `ph` (0 = opener, 1 = panel).
/// `from == None` is the fade+scale fallback about the panel's centre.
pub fn rect_at_xy(from: Option<Rect>, panel: Rect, pw: f32, ph: f32) -> Rect {
    match from {
        Some(f) => Rect::new(
            lerp_f(f.x, panel.x, pw),
            lerp_f(f.y, panel.y, ph),
            lerp_f(f.w, panel.w, pw).max(0.0),
            lerp_f(f.h, panel.h, ph).max(0.0),
        ),
        None => {
            let s = lerp_f(FALLBACK_SCALE_FROM, 1.0, pw.clamp(0.0, 1.0));
            Rect::new(
                panel.cx() - panel.w * s * 0.5,
                panel.cy() - panel.h * s * 0.5,
                panel.w * s,
                panel.h * s,
            )
        }
    }
}

/// The panel's rect at one morph progress `t` for both axes; see [`rect_at_xy`].
pub fn rect_at(from: Option<Rect>, panel: Rect, t: f32) -> Rect {
    rect_at_xy(from, panel, t, t)
}

/// Corner radius interpolated from `start_radius` to `end_radius` by `settle`, clamped to half the
/// rect's smaller side (`cap`).
pub fn radius_at(start_radius: f32, end_radius: f32, settle: f32, cap: f32) -> f32 {
    if settle >= 1.0 {
        return end_radius.min(cap);
    }
    lerp_f(start_radius, end_radius, settle.clamp(0.0, 1.0)).min(cap)
}

/// `fs_glass.frag`'s `sdBox`: the signed distance from `p` to the rect `r` with corner `radius`
/// (held to the rect's half extent).
pub fn sd_box(p: (f32, f32), r: Rect, radius: f32) -> f32 {
    let radius = radius.min(r.w * 0.5).min(r.h * 0.5);
    let q = ((p.0 - r.cx()).abs() - r.w * 0.5 + radius, (p.1 - r.cy()).abs() - r.h * 0.5 + radius);
    let (ox, oy) = (q.0.max(0.0), q.1.max(0.0));
    (ox * ox + oy * oy).sqrt() + q.0.max(q.1).min(0.0) - radius
}

/// The point the rows scale about while the morph runs: the point of the final `panel` nearest
/// the opener's centre (anchored to the opener button), or the panel's centre for the fallback.
pub fn rows_anchor(from: Option<Rect>, panel: Rect) -> (f32, f32) {
    match from {
        Some(f) => (f.cx().clamp(panel.x, panel.x + panel.w), f.cy().clamp(panel.y, panel.y + panel.h)),
        None => (panel.cx(), panel.cy()),
    }
}

/// The scale the rows are drawn under at one instant: `scale` about [`rows_anchor`].
pub fn rows_zoom(from: Option<Rect>, panel: Rect, scale: f32) -> Zoom {
    let (ox, oy) = rows_anchor(from, panel);
    Zoom { s: scale, ox, oy }
}

/// The morph's motion state. `const`-constructible so a `static Popover` can hold one.
#[derive(Clone, Copy)]
pub struct Morph {
    w: Spring,
    h: Spring,
    /// Close content fade-out progress: `0` = content visible, `1` = content faded out.
    out: Spring,
    /// Remaining vertical lag on open ([`HEIGHT_LAG`]), in seconds.
    lag: f32,
    /// True once a close has begun (`step(false, dt)`); cleared by `step(true, dt)` or `reset`.
    closing: bool,
    /// Peak row opacity captured at the instant close begins (`open_rows` at close start), so
    /// cancelling an in-flight open fades monotonically down instead of flashing brighter.
    close_rows_cap: f32,
    /// Extra vertical lead (`open_focus_y - ph_raw`) captured at the instant close begins, decayed
    /// smoothly with `1 - out` so cancelling an in-flight open never snaps the focus pill backward.
    close_focus_y_lead: f32,
    /// Effective travel span `(span_w, span_h)` in px for adaptive opening damping.
    span: (f32, f32),
}

impl Morph {
    pub const fn new() -> Self {
        Morph {
            w: Spring::at(0.0),
            h: Spring::at(0.0),
            out: Spring::at(0.0),
            lag: HEIGHT_LAG,
            closing: false,
            close_rows_cap: 1.0,
            close_focus_y_lead: 0.0,
            span: (DEFAULT_SPAN, DEFAULT_SPAN),
        }
    }

    /// Back to the pill, with no motion in between.
    pub fn reset(&mut self) {
        *self = Morph::new();
    }

    /// Record the opener and target panel rects so opening damping adapts to the menu's size delta.
    /// Larger menus damp higher (smaller relative overshoot); smaller menus stay lively (3–4%).
    pub fn set_span(&mut self, from: Rect, panel: Rect) {
        let dw = (panel.w - from.w).abs();
        let dh = (panel.h - from.h).abs();
        self.span = (dw.max(dh * 0.65), dh.max(dw * 0.65));
    }

    /// Advance one frame toward the open (`true`) or closed (`false`) end.
    pub fn step(&mut self, open: bool, dt: f32) {
        let still = dt;
        if open {
            self.closing = false;
            self.close_rows_cap = 1.0;
            self.close_focus_y_lead = 0.0;
            self.out.step(0.0, K_OUT, dt);
            self.out.land_if_still(0.0, still);
            let zw = adaptive_zeta(self.span.0);
            let zh = adaptive_zeta(self.span.1);
            self.w.step_zeta(1.0, K_WIDTH, zw, dt);
            let mut dt_h = dt;
            if self.lag > 0.0 {
                let waited = self.lag.min(dt);
                self.lag -= waited;
                dt_h = dt - waited;
            }
            if dt_h > 0.0 {
                self.h.step_zeta(1.0, K_HEIGHT, zh, dt_h);
            }
            self.w.land_if_still(1.0, still);
            self.h.land_if_still(1.0, still);
            return;
        }
        self.lag = 0.0;
        if !self.closing {
            self.closing = true;
            // Capture the current open row opacity and vertical focus-pill lead so cancelling
            // mid-open continues smoothly from the drawn frame without flashing or snapping.
            let pw = self.w.pos.clamp(0.0, 1.0);
            let ph_raw = self.h.pos.max(0.0);
            let geom_p = (0.4 * pw + 0.6 * ph_raw.min(1.0)).clamp(0.0, 1.0);
            self.close_rows_cap = smooth(geom_p, ROWS_FROM_AT, ROWS_OPAQUE_AT);
            let open_fy = ph_raw.max(smooth(pw, 0.0, 0.72));
            self.close_focus_y_lead = (open_fy - ph_raw).max(0.0);
            // Closing has 0% overshoot: never carry outward velocity from an interrupted open.
            self.w.vel = self.w.vel.min(0.0);
            self.h.vel = self.h.vel.min(0.0);
        }
        self.out.step(OUT_TARGET, K_OUT, dt);
        self.out.land_if_still(OUT_TARGET, still);
        self.w.step(CLOSE_W_TARGET, K_CLOSE_W, dt);
        self.w.land_if_still(CLOSE_W_TARGET, still);
        self.h.step(CLOSE_H_TARGET, K_CLOSE_H, dt);
        self.h.land_if_still(CLOSE_H_TARGET, still);
    }

    /// Has the close finished? Both axes have returned to the opener (`<= CLOSE_DONE_AT`).
    pub fn closed(&self) -> bool {
        self.closing && self.w.pos <= CLOSE_DONE_AT && self.h.pos <= CLOSE_DONE_AT
    }

    /// [`closed`](Self::closed) for either an opener morph or the no-opener fallback.
    pub fn closed_for(&self, _has_opener: bool) -> bool {
        self.closed()
    }

    /// Has the open arrived at exact rest? Every spring landed so idle wakes cannot stir it.
    pub fn settled(&self) -> bool {
        !self.closing
            && [&self.w, &self.h].iter().all(|s| s.pos == 1.0 && s.vel == 0.0)
            && self.out.pos == 0.0
            && self.out.vel == 0.0
    }

    /// The draw state now, for the opener rect `from` (`None` = fade+scale fallback) and the final
    /// `panel` rect with settled corner radius `panel_radius`.
    pub fn frame(&self, from: Option<Rect>, panel: Rect, panel_radius: f32) -> Frame {
        if self.closed() {
            return Morph::new().frame(from, panel, panel_radius);
        }
        let (pw_raw, ph_raw) = (self.w.pos.max(0.0), self.h.pos.max(0.0));
        let (pw, ph) = (pw_raw.min(1.0), ph_raw.min(1.0));
        let out = self.out.pos.clamp(0.0, 1.0);
        let lead = pw.max(ph);
        // Combined geometry progress weighted toward height (the trailing open axis) so 20%-75%
        // maps cleanly onto the unfolding menu and corner radius settles by 50-60%.
        let geom_p = (0.4 * pw + 0.6 * ph).clamp(0.0, 1.0);
        let open_rows = smooth(geom_p, ROWS_FROM_AT, ROWS_OPAQUE_AT);
        let rows = if self.closing {
            self.close_rows_cap * (1.0 - out) * smooth(geom_p, 0.08, 0.24)
        } else {
            open_rows
        };
        let other_rows_alpha = if self.closing {
            1.0 - smooth(out, 0.0, CLOSE_OTHER_OUT_AT)
        } else {
            1.0
        };
        let dim = dim_at(lerp_f(geom_p, lead, out));
        let open_scale = lerp_f(CONTENT_SCALE_FROM, 1.0, smooth(geom_p, 0.0, 0.85));
        let close_scale = lerp_f(1.0, CONTENT_SCALE_FROM, out);
        let rows_scale = lerp_f(open_scale, close_scale, out);
        let focus_rad_t = smooth(geom_p, 0.0, 0.65);
        let focus_color_t = smooth(geom_p, 0.0, 0.50);
        // On open, let the focus pill glide vertically slightly ahead of the slower full-panel
        // height spring so top-row text (below a section header like SORT) fades in squarely onto
        // the white pill rather than slightly below it; clamped to the container in `focus_pill`.
        let focus_y_t = if self.closing {
            ph_raw + self.close_focus_y_lead * (1.0 - out)
        } else {
            ph_raw.max(smooth(pw, 0.0, 0.72))
        };

        let Some(f) = from else {
            let ga = if self.closing { smooth(lead, 0.0, 0.12) } else { fill_at(lead) };
            return Frame {
                rect: rect_at_xy(None, panel, pw, ph),
                radius: panel_radius,
                progress: geom_p,
                pw,
                ph,
                focus_y_t,
                focus_rad_t,
                focus_color_t,
                ground_alpha: ga,
                content_alpha: rows.min(ga),
                other_rows_alpha,
                closing: self.closing,
                rows_scale,
                opener_alpha: 1.0,
                merge: None,
                dim,
            };
        };

        let pill_radius = f.w.min(f.h) * 0.5;
        let rect = rect_at_xy(Some(f), panel, pw_raw, ph_raw);
        let cap = rect.w.min(rect.h) * 0.5;
        let r_settle = smooth(geom_p, 0.0, SHAPE_END_AT);
        let radius = radius_at(pill_radius, panel_radius, r_settle, cap);

        // On open: smooth cross-in over the first FILL_AT of leading growth.
        // On close: stays frosted through the collapse, dissolving cleanly in the final sliver.
        let ground_alpha = if self.closing {
            smooth(lead, 0.0, 0.08)
        } else {
            fill_at(lead)
        };

        // Liquid smooth-minimum join around the opener during early open detachment and final close
        // seal-in (gives the liquid pinch without detaching away from the button).
        let open_merge_s = merge_scale_at(geom_p);
        let close_merge_u = merge_scale_at(lead);
        let merge = if self.closing {
            (close_merge_u > 0.0).then(|| {
                let s = lerp_f(0.5, 1.0, close_merge_u);
                let (w, h) = (f.w * s, f.h * s);
                let tint = smooth(close_merge_u, 0.0, 0.85);
                Merge {
                    rect: Rect::new(f.cx() - w * 0.5, f.cy() - h * 0.5, w, h),
                    radius: pill_radius * s,
                    k: MERGE_K,
                    tint,
                }
            })
        } else {
            (open_merge_s > 0.0).then(|| {
                let (w, h) = (f.w * open_merge_s, f.h * open_merge_s);
                Merge {
                    rect: Rect::new(f.cx() - w * 0.5, f.cy() - h * 0.5, w, h),
                    radius: pill_radius * open_merge_s,
                    k: MERGE_K,
                    tint: 0.0,
                }
            })
        };

        // Opener label fade: on open dissolves smoothly over the solid white focus pill during the
        // first ~55 ms; on close stays 0 while menu rows fade out and fades back in over the final
        // ~75 ms on top of the returning solid white focus pill.
        let opener_alpha = if self.closing {
            1.0 - smooth(lead, 0.0, OPENER_BACK_AT)
        } else {
            opener_alpha_at(pw)
        };

        Frame {
            rect,
            radius,
            progress: geom_p,
            pw: pw_raw,
            ph: ph_raw,
            focus_y_t,
            focus_rad_t,
            focus_color_t,
            ground_alpha,
            content_alpha: rows.min(ground_alpha),
            other_rows_alpha,
            closing: self.closing,
            rows_scale,
            opener_alpha,
            merge,
            dim,
        }
    }
}

impl Default for Morph {
    fn default() -> Self {
        Morph::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;
    const PILL: Rect = Rect::new(1500.0, 40.0, 196.0, 60.0);
    const SMALL_PANEL: Rect = Rect::new(1356.0, 40.0, 340.0, 220.0);
    const LARGE_PANEL: Rect = Rect::new(1276.0, 40.0, 420.0, 720.0);
    const RAD: f32 = 28.0;

    fn open_frames_for(pill: Rect, panel: Rect) -> Vec<(Morph, Frame)> {
        let mut m = Morph::new();
        m.set_span(pill, panel);
        let mut out = vec![(m, m.frame(Some(pill), panel, RAD))];
        for _ in 0..120 {
            m.step(true, DT);
            out.push((m, m.frame(Some(pill), panel, RAD)));
        }
        out
    }

    fn close_frames_for(pill: Rect, panel: Rect) -> Vec<Frame> {
        let mut m = Morph::new();
        m.set_span(pill, panel);
        for _ in 0..120 {
            m.step(true, DT);
        }
        let mut out = Vec::new();
        for _ in 0..60 {
            m.step(false, DT);
            out.push(m.frame(Some(pill), panel, RAD));
            if m.closed() {
                break;
            }
        }
        assert!(m.closed(), "close must land for {pill:?} -> {panel:?}");
        out
    }

    #[test]
    fn starts_as_the_pill_and_settles_on_the_panel() {
        let f = open_frames_for(PILL, SMALL_PANEL);
        assert_eq!(f[0].1.rect, PILL);
        assert_eq!(f[0].1.radius, PILL.h * 0.5);
        assert_eq!((f[0].1.ground_alpha, f[0].1.content_alpha), (0.0, 0.0));
        let (m, last) = f.last().copied().unwrap();
        assert!(m.settled());
        assert_eq!(last.rect, SMALL_PANEL);
        assert_eq!(last.radius, RAD);
        assert_eq!((last.ground_alpha, last.content_alpha, last.rows_scale), (1.0, 1.0, 1.0));
    }

    #[test]
    fn width_leads_height_on_open_and_height_collapses_faster_on_close() {
        let open = open_frames_for(PILL, LARGE_PANEL);
        for n in 1..=6 {
            let fr = open[n].1;
            let pw = (fr.rect.w - PILL.w) / (LARGE_PANEL.w - PILL.w);
            let ph = (fr.rect.h - PILL.h) / (LARGE_PANEL.h - PILL.h);
            assert!(pw > ph, "open frame {n}: width ({pw}) must lead height ({ph})");
        }
        let close = close_frames_for(PILL, LARGE_PANEL);
        for n in 0..8 {
            let fr = close[n];
            let pw = (fr.rect.w - PILL.w) / (LARGE_PANEL.w - PILL.w);
            let ph = (fr.rect.h - PILL.h) / (LARGE_PANEL.h - PILL.h);
            assert!(ph < pw, "close frame {n}: height ({ph}) must shrink faster than width ({pw})");
        }
    }

    #[test]
    fn corner_radius_reaches_panel_radius_by_60_percent_and_never_balloons() {
        let open = open_frames_for(PILL, LARGE_PANEL);
        let pill_r = PILL.h * 0.5;
        for (n, (_, fr)) in open.iter().enumerate() {
            assert!(fr.radius <= pill_r.max(RAD) + 0.01, "frame {n}: radius {} ballooned into giant capsule", fr.radius);
            if fr.progress >= 0.60 {
                assert!((fr.radius - RAD).abs() <= 0.1, "frame {n} (p={}): radius {} should be at {RAD}", fr.progress, fr.radius);
            }
        }
    }

    #[test]
    fn content_fades_in_from_20_to_75_percent_with_subtle_scale_and_lingers_on_close() {
        let open = open_frames_for(PILL, LARGE_PANEL);
        for (_, fr) in &open {
            assert!(fr.content_alpha <= fr.ground_alpha + 1e-6);
            assert!(
                fr.rows_scale >= CONTENT_SCALE_FROM - 1e-4 && fr.rows_scale <= 1.0 + 1e-4,
                "rows_scale must stay in [0.94, 1.0]: {}",
                fr.rows_scale
            );
            if fr.progress <= ROWS_FROM_AT {
                assert_eq!(fr.content_alpha, 0.0, "no rows before 20% opening: {fr:?}");
            }
            if fr.progress >= ROWS_OPAQUE_AT {
                assert!(fr.content_alpha >= 0.999, "opaque by 75% opening: {fr:?}");
            }
        }
        let close = close_frames_for(PILL, LARGE_PANEL);
        // Selected row lingers past 50 ms while non-selected intermediate rows dim earlier so the
        // returning white pill never falsely highlights items it passes over.
        assert!(close[2].content_alpha > 0.45, "content should linger at 50 ms: {:?}", close[2]);
        assert!(close[2].other_rows_alpha < 0.20, "intermediate rows dim early by 50 ms: {:?}", close[2]);
        assert!(close[3].other_rows_alpha < 0.01, "intermediate rows cleared by 67 ms: {:?}", close[3]);
        assert!(close[4].content_alpha > 0.10, "selected row still gently fading at 83 ms: {:?}", close[4]);
        assert!(close.iter().all(|f| f.rows_scale >= CONTENT_SCALE_FROM - 1e-4), "no text squishing on close");
        // Opening text cross-fade: no empty-pill frame where both opener label and menu rows are 0.
        assert!(
            open.iter().all(|(_, f)| f.opener_alpha + f.content_alpha >= 0.15),
            "opener label and menu rows overlap on open without an empty white pill gap"
        );
        // Closing button label returns early enough that the collapsed pill does not sit empty.
        assert!(close[8].opener_alpha > 0.25, "opener label already returning by 150 ms: {:?}", close[8]);
    }

    #[test]
    fn opening_overshoot_is_adaptive_and_closing_has_zero_overshoot() {
        let peak_of = |pill: Rect, panel: Rect| {
            let open = open_frames_for(pill, panel);
            let pw = open.iter().map(|(_, f)| (f.rect.w - pill.w) / (panel.w - pill.w)).fold(0.0_f32, f32::max);
            let ph = open.iter().map(|(_, f)| (f.rect.h - pill.h) / (panel.h - pill.h)).fold(0.0_f32, f32::max);
            (pw - 1.0, ph - 1.0)
        };
        let (sw, sh) = peak_of(PILL, SMALL_PANEL);
        let (lw, lh) = peak_of(PILL, LARGE_PANEL);
        assert!((0.025..=0.045).contains(&sw) && (0.025..=0.045).contains(&sh), "small menu overshoot ~3-4%: w={sw}, h={sh}");
        assert!(lh < sh && lw < sw, "large menu has smaller relative overshoot than small: large=({lw},{lh}) vs small=({sw},{sh})");
        assert!(lh > 0.004 && lh < 0.02, "large menu retains subtle elasticity without excess bounce: h={lh}");

        // Closing has 0% overshoot on both small and large menus.
        for panel in [SMALL_PANEL, LARGE_PANEL] {
            let close = close_frames_for(PILL, panel);
            for (n, f) in close.iter().enumerate() {
                assert!(f.rect.w <= panel.w + 1e-3 && f.rect.h <= panel.h + 1e-3, "close frame {n} overshot panel: {f:?}");
                assert!(f.rect.w >= PILL.w - 1e-3 && f.rect.h >= PILL.h - 1e-3, "close frame {n} undershot pill: {f:?}");
            }
            let close_ms = close.len() as f32 * DT * 1000.0;
            assert!((210.0..=270.0).contains(&close_ms), "close duration ~240 ms, got {close_ms} ms");
        }
    }

    #[test]
    fn continuous_focus_pill_stays_inside_container_and_connects_opener_to_row() {
        let target = Rect::new(LARGE_PANEL.x + 12.0, LARGE_PANEL.y + 520.0, LARGE_PANEL.w - 24.0, 56.0);
        let target_rad = 14.0;
        let open = open_frames_for(PILL, LARGE_PANEL);
        assert_eq!(open[0].1.focus_pill(PILL, target, target_rad), (PILL, PILL.h * 0.5));
        for (n, (_, f)) in open.iter().enumerate() {
            let (fp, _) = f.focus_pill(PILL, target, target_rad);
            assert!(
                fp.x >= f.rect.x - 0.5
                    && fp.y >= f.rect.y - 0.5
                    && fp.x + fp.w <= f.rect.x + f.rect.w + 0.5
                    && fp.y + fp.h <= f.rect.y + f.rect.h + 0.5,
                "open frame {n}: focus pill {fp:?} escaped container {:?}",
                f.rect
            );
        }
        assert_eq!(open.last().unwrap().1.focus_pill(PILL, target, target_rad), (target, target_rad));

        let close = close_frames_for(PILL, LARGE_PANEL);
        for (n, f) in close.iter().enumerate() {
            let (fp, _) = f.focus_pill(PILL, target, target_rad);
            assert!(
                fp.x >= f.rect.x - 0.5
                    && fp.y >= f.rect.y - 0.5
                    && fp.x + fp.w <= f.rect.x + f.rect.w + 0.5
                    && fp.y + fp.h <= f.rect.y + f.rect.h + 0.5,
                "close frame {n}: focus pill {fp:?} escaped container {:?}",
                f.rect
            );
        }
        assert_eq!(close.last().unwrap().focus_pill(PILL, target, target_rad), (PILL, PILL.h * 0.5));
    }

    #[test]
    fn no_open_or_close_frame_draws_a_clear_body() {
        let fill = Some([0.9, 0.9, 0.9, 1.0]);
        for panel in [SMALL_PANEL, LARGE_PANEL] {
            for (_, f) in open_frames_for(PILL, panel) {
                assert_eq!(f.glass_morph(None).clear, 0.0);
                assert_eq!(f.glass_morph(fill).clear, 0.0);
            }
            for f in close_frames_for(PILL, panel) {
                assert_eq!(f.glass_morph(None).clear, 0.0);
                assert_eq!(f.glass_morph(fill).clear, 0.0);
            }
        }
    }

    fn judged_step(m: &mut Morph, open: bool, dt: f32) -> plx_machine::motion::report::FrameReport {
        plx_machine::motion::report::frame_begin(dt);
        m.step(open, dt);
        plx_machine::motion::report::read()
    }

    fn assert_quiet_stays_quiet_across_an_idle_wake(open: bool, idle_dt: f32) {
        let mut m = Morph::new();
        m.set_span(PILL, SMALL_PANEL);
        if !open {
            for _ in 0..120 {
                m.step(true, DT);
            }
        }
        let quiet_at = (1..=400).find(|_| {
            let r = judged_step(&mut m, open, DT);
            !r.moving && !r.jumped
        });
        assert!(quiet_at.is_some());
        let before = m.frame(Some(PILL), SMALL_PANEL, RAD);
        let r = judged_step(&mut m, open, idle_dt);
        assert!(!r.moving && !r.jumped, "idle wake at {idle_dt}s stirred quiet morph: {r:?}");
        assert_eq!(m.frame(Some(PILL), SMALL_PANEL, RAD), before);
    }

    #[test]
    fn quiet_morph_does_not_wake_on_late_idle_steps() {
        for idle_dt in [0.02, 0.033, plx_machine::motion::FRAME_DT_CLAMP] {
            assert_quiet_stays_quiet_across_an_idle_wake(true, idle_dt);
            assert_quiet_stays_quiet_across_an_idle_wake(false, idle_dt);
        }
    }

    #[test]
    fn a_reopen_during_a_close_brings_content_back_and_settles() {
        let mut m = Morph::new();
        m.set_span(PILL, SMALL_PANEL);
        for _ in 0..120 {
            m.step(true, DT);
        }
        for _ in 0..6 {
            m.step(false, DT);
        }
        assert!(!m.settled());
        for _ in 0..120 {
            m.step(true, DT);
        }
        let f = m.frame(Some(PILL), SMALL_PANEL, RAD);
        assert!(m.settled());
        assert_eq!((f.ground_alpha, f.content_alpha, f.rows_scale), (1.0, 1.0, 1.0));
        assert_eq!(f.glass_morph(None), plx_gfx::gfx::GlassMorph::NONE);
    }

    #[test]
    fn the_dim_follows_the_morph_for_a_morphing_menu() {
        let _g = plx_base::testlock::serial();
        let mut pop = crate::popover::Popover::new().morphing();
        pop.open_from(Some(PILL));
        pop.set_morph_panel(SMALL_PANEL);
        let dim = |p: &crate::popover::Popover| p.dim(0.30).ramp.expect("morph dim has ramp");
        assert_eq!(dim(&pop), 0.0);
        for _ in 0..40 {
            pop.update(DT);
        }
        assert_eq!(dim(&pop), 1.0);
        pop.dismiss();
        for _ in 0..20 {
            pop.update(DT);
        }
        assert_eq!(dim(&pop), 0.0);
        let plain = crate::popover::Popover::new();
        assert_eq!(plain.dim(0.30).ramp, None);
    }

    #[test]
    fn interrupting_open_with_close_never_flashes_rows_brighter() {
        let mut m = Morph::new();
        m.set_span(PILL, LARGE_PANEL);
        // Partially open so rows are partway through their 0.14..0.72 fade-in.
        let mut peak_open = 0.0f32;
        for _ in 0..8 {
            m.step(true, DT);
            peak_open = m.frame(Some(PILL), LARGE_PANEL, RAD).content_alpha;
            if peak_open > 0.15 && peak_open < 0.70 {
                break;
            }
        }
        assert!(peak_open > 0.10 && peak_open < 0.75, "premise: mid-open rows alpha={peak_open}");
        // Cancel immediately with close: row opacity must never jump above `peak_open`.
        let mut prev = peak_open;
        for step in 1..=30 {
            m.step(false, DT);
            let f = m.frame(Some(PILL), LARGE_PANEL, RAD);
            assert!(
                f.content_alpha <= prev + 1e-4,
                "close step {step}: content_alpha flashed upward from {prev} to {}",
                f.content_alpha,
            );
            prev = f.content_alpha;
        }
        assert_eq!(prev, 0.0, "cancelled open still fades rows cleanly to zero");
    }

    #[test]
    fn interrupting_open_with_close_never_snaps_focus_pill_vertically() {
        let mut m = Morph::new();
        m.set_span(PILL, LARGE_PANEL);
        // Step partway into open where width leads height (`smooth(pw, 0, 0.72) > ph`).
        for _ in 0..5 {
            m.step(true, DT);
        }
        let before = m.frame(Some(PILL), LARGE_PANEL, RAD);
        assert!(
            before.focus_y_t > before.ph + 0.05,
            "premise: mid-open focus_y_t ({}) leads ph ({})",
            before.focus_y_t,
            before.ph,
        );
        let row = Rect::new(LARGE_PANEL.x + 12.0, LARGE_PANEL.y + 72.0, LARGE_PANEL.w - 24.0, 56.0);
        let before_pill = before.focus_pill(PILL, row, 12.0).0;

        // First closing frame must continue smoothly from `before.focus_y_t` instead of snapping
        // straight down to `ph_raw`.
        m.step(false, DT);
        let first_close = m.frame(Some(PILL), LARGE_PANEL, RAD);
        let close_pill = first_close.focus_pill(PILL, row, 12.0).0;
        assert!(
            (first_close.focus_y_t - before.focus_y_t).abs() < 0.12,
            "focus_y_t must not snap on open->close transition: before={}, first_close={}, ph={}",
            before.focus_y_t,
            first_close.focus_y_t,
            first_close.ph,
        );
        assert!(
            (close_pill.y - before_pill.y).abs() < 12.0,
            "focus pill y must continue smoothly on cancel: before={}, after={}",
            before_pill.y,
            close_pill.y,
        );
        for _ in 0..40 {
            m.step(false, DT);
        }
        assert!(m.closed(), "cancelled morph still closes cleanly");
    }
}

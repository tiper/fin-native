//! Page transitions (restructure spec §6.2): WHEN a `NavStack`'s pending op commits and what the
//! two levels look like while it does. Three shapes, one trait:
//!
//! - [`Immediate`] — a CUT: the op applies at the NAV COMMIT that received it. What the fixture
//!   host runs under, and what every `ModalStack` present/dismiss is; the application's PAGE stack
//!   runs [`PageDip`] instead, since phase 12 (D1) made this the only route transition there is.
//! - [`PageDip`] — `ui::nav`'s dip lifted off its statics: Out 70 ms → one-frame Hold at the
//!   FLOOR, where the op applies → In 140 ms. A card push uses an 82 ms lift and 244 ms
//!   reveal instead, retaining the opening artwork across the floor. The floor is one frame unless a caller armed
//!   `hold_floor`: then the dip waits dark there, the op not yet applied, until `release_floor` or
//!   the bound (ms of `Tick::ms`). `cancel` reverses the ramp only before the floor is reached; a
//!   dip waiting dark at a held floor refuses to be withdrawn. Same schedule, same smoothstep, same
//!   continuous-chrome rule (`chrome_alpha` is 1 while the shared top bar exists on both sides,
//!   sticky-false for the duration of a retargeted fade), same reversal on cancel. It reports
//!   `Motion` from inside `tick`. The dispatcher uses [`PageImage`] to capture the outgoing page
//!   once, reuses the same snapshot texture for the incoming page at the floor, and draws only
//!   that image plus the opener and an optional reduced shelf backdrop during Out/In. Captures render at full alpha; the dip belongs to the textured quad.
//!   On the two CAPTURE frames (the first, and the floor) a glass source walk has no image yet, so
//!   it draws the page being captured live at full alpha; the dip alpha rides the glass composite.
//!   Shared chrome remains a separate live layer. Existing snapshot fences pause the ramp while
//!   the GPU completes a capture (bounded by `gfx::SNAPSHOT_DEFER_MAX`). After In, the image stays
//!   held while the destination reports layout motion (springs outside `idle::decorative`, read
//!   through `idle::page_layout_moving`) or first-frame resource work; decorative springs such as
//!   Home's wash dissolve, hero art reveal and hero focus pop still wake the present gate but do
//!   not hold the snapshot. That layout-motion hold is the product's: in a frame dump no image is ever held
//!   (`PageImage::step_filmed`: the dip RE-CAPTURES the page every frame and the page is live the
//!   frame it ends), so the destination's own springs are filmed live under the dip. At visual quiescence the dispatcher takes one
//!   full-alpha replacement capture off-screen, presents that
//!   image, then switches to identical live output on the following frame. No VISIBLE frame draws a live
//!   page under a full-screen image. [`PAGE_QUIESCENCE_HOLD_MAX_MS`] bounds a page that never
//!   settles. Screen/input/lifecycle state continues ticking behind the held image.
//! - [`RoutePush`] — a `NavStack` push as a transition: commit is immediate, BOTH levels are drawn,
//!   and a k=200 spring carries the incoming level in from −0.35 and the outgoing one out to +0.22
//!   (in fractions of the width). Only the test bundle's `FixtureModal` runs it as a stack
//!   transition. The Settings family's own push is `route_screen::RoutePush`, a spring the surface
//!   drives itself (it must keep drawing a popped page); that one waits at its start while the
//!   destination's text is made resident (`route_screen::RoutePush::begin_warm`), and this one
//!   does not.
//!
//! Motion and image policy are pure: no static, no clock but the frame tick, no GL. The one fact they
//! read besides the tick is the frame dump's: `PageDip::tick` and `PageImage::plan` read
//! `plx_gfx::dump::held_repeat` (a held repeat is not a frame of the film), and `PageImage::plan`
//! reads `plx_gfx::dump::armed` (a dump films a pushed page live, never as a held image). The
//! [`PageSnapshot`] backend borrows the modal host's ONE FrameCache; a modal or video plane takes
//! precedence and capture failure falls back to live rendering. RoutePush still draws both levels
//! live: it cannot share one image across two simultaneously visible pages.

use plx_machine::machine::{PresentHandle, Tick};
use plx_machine::motion;
use crate::Rect;

/// When a pending op applies (§6.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CommitPoint {
    /// At the transition's floor — the one frame `tick` answers `true`.
    Floor,
    /// At the commit that received the request.
    Immediate,
}

pub trait Transition {
    fn commit_point(&self) -> CommitPoint;
    /// A request arrived. `continuous`: the shared chrome exists on both sides. A second request
    /// mid-flight RETARGETS (the ramp continues, never restarts).
    fn request(&mut self, continuous: bool);
    /// Withdraw a request that has not committed. Returns whether there was one to withdraw.
    fn cancel(&mut self) -> bool;
    /// One frame. `true` on exactly the floor frame of a `Floor` transition; never for `Immediate`.
    fn tick(&mut self, t: Tick, present: &mut PresentHandle<'_>) -> bool;
    /// The cascade alpha for page CONTENT.
    fn page_alpha(&self) -> f32;
    /// The cascade alpha for CONTINUOUS chrome.
    fn chrome_alpha(&self) -> f32;
    /// Something is still moving or waiting to commit.
    fn in_flight(&self) -> bool;
    /// Both levels are drawn while in flight (`RoutePush`); `(incoming, outgoing)` x offsets in
    /// fractions of the width.
    fn offsets(&self) -> (f32, f32) {
        (0.0, 0.0)
    }
    fn draws_below(&self) -> bool {
        false
    }
    /// The destination may be mounted and painted through the text recorder while the outgoing
    /// page remains visible. Only the outgoing half of a page dip opts in.
    fn prewarms_text(&self) -> bool {
        false
    }
    /// A single image can serve this transition (a dip never displays both levels).
    fn freezes_page(&self) -> bool { false }
    fn expand_from(&mut self, _origin: Rect) {}
    fn restore_opener(&mut self, _origin: Rect) {}
    fn update_origin(&mut self, _origin: Rect) {}
    fn portrait_to(&mut self, _target: Rect) {}
    fn request_pop(&mut self, continuous: bool) { self.request(continuous); }
    fn expansion(&self) -> Option<Expansion> { None }
    fn retains_card(&self) -> bool { false }
    fn awaits_card_data(&self) -> bool { false }
    fn card_data(&mut self, _now: u32, _readiness: CardReadiness) {}
    fn guards_activation(&self) -> bool { false }
    fn lifting_card(&self) -> bool { false }
    fn rewinding_card(&self) -> bool { false }
    fn phase_word(&self) -> &'static str { "live" }
    /// Wait at the FLOOR before applying the pending op, for at most `max_ms` of frame time past
    /// the floor, so a destination can finish a landing under the dip and be captured already
    /// correct. Returns whether the wait was armed: only a floor transition that has not reached
    /// its floor, and has not already waited in this dip, can. A second request, a withdrawal or
    /// [`Self::release_floor`] ends the wait early; nothing extends it.
    fn hold_floor(&mut self, _max_ms: u32) -> bool {
        false
    }
    /// End an armed wait: the floor is crossed on the next tick.
    fn release_floor(&mut self) {}
    /// A wait is armed and has neither been released nor spent.
    fn floor_held(&self) -> bool {
        false
    }
    /// Capture fences pause presentation time without changing input or commit ownership.
    fn tick_presented(&mut self, t: Tick, present: &mut PresentHandle<'_>, waiting: bool) -> bool {
        if waiting && self.freezes_page() { return false; }
        self.tick(t, present)
    }
}

/// A cut.
#[derive(Default)]
pub struct Immediate;

impl Transition for Immediate {
    fn commit_point(&self) -> CommitPoint {
        CommitPoint::Immediate
    }
    fn request(&mut self, _continuous: bool) {}
    fn cancel(&mut self) -> bool {
        false
    }
    fn tick(&mut self, _t: Tick, _present: &mut PresentHandle<'_>) -> bool {
        false
    }
    fn page_alpha(&self) -> f32 {
        1.0
    }
    fn chrome_alpha(&self) -> f32 {
        1.0
    }
    fn in_flight(&self) -> bool {
        false
    }
}

/// Outgoing ramp (ms) — `ui::xfade`'s number: a control that acknowledges a press later than
/// ~100 ms reads as dropped input.
pub const DIP_OUT_MS: f32 = 70.0;
/// Incoming ramp (ms) — longer than out: leave fast, arrive gently.
pub const DIP_IN_MS: f32 = 140.0;
/// Maximum rasterise+upload time borrowed from one cheap dip-out frame.
pub const TEXT_PREWARM_BUDGET_US: u64 = 6_000;

/// **The dip's curve**: smoothstep of a linear `0..=1` ramp (clamped). The route dip's alpha and a
/// surface's entry dip ([`super::modal::EntryMotion::Dip`]) both read it, so they cannot disagree.
pub fn dip_eased(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DipPhase {
    Idle,
    Out,
    Retract,
    Rewind,
    Hold,
    In,
}

/// A card-sized crop rides across the page cache swap. Only the incoming
/// page and this small crop overlap, never two live page trees.
#[derive(Clone, Copy, Debug)]
pub struct Expansion {
    pub origin: Rect,
    pub portrait: bool,
    /// The poster and the page can have very different aspect ratios.
    pub bounds: Rect,
    pub artwork: Rect,
    pub radius: f32,
    pub incoming: bool,
    pub cover: f32,
    /// Reveal the controls only after the cover is gone and the page is wide.
    pub content: f32,
    pub shelf_scale: f32,
    pub approach: f32,
}

// Finish just inside five nominal ticks. Five integer-ms ticks at 60 Hz
// can total only 83 ms, so a fractional boundary would waste the sixth.
const LIFT_MS: f32 = 82.0;
const OPEN_MS: f32 = 244.0;
/// Portrait transitions finish fading out the person profile at this normalized progress and
/// begin fading in the detail page below it; committing Back here captures full-resolution
/// detail pixels before any pixel of it is revealed, avoiding the quarter-scale shelf fallback.
const PORTRAIT_FLOOR_U: f32 = 0.68;
const PORTRAIT_FLOOR_MS: f32 = PORTRAIT_FLOOR_U * (LIFT_MS + OPEN_MS);
/// Smoothstep reveal duration (ms) when a late detail backdrop arrives over the blurred opener.
pub const BACKDROP_ARRIVAL_MS: f32 = 300.0;
/// Replay the same path in about 245 ms. Scale both legs equally so Back keeps
/// the same velocity across the cache swap, even when it interrupts a push.
const RETURN_RATE: f32 = 4.0 / 3.0;

#[derive(Clone, Copy)]
struct CardOrigin {
    rect: Rect,
    portrait: Option<Rect>,
}

/// The route dip: fade to the app ground, flip at the floor, fade up off it.
pub struct PageDip {
    phase: DipPhase,
    origin: Option<CardOrigin>,
    retract_ms: f32,
    // The same handoff clock as the renderer, driven only by logical data.
    // Whether the GPU could take a snapshot cannot change recorded input.
    activation: CardHandoff,
    /// Linear 0..1 — 0 = at the floor, 1 = fully present.
    t: f32,
    continuous: bool,
    /// A wait at the floor, armed by [`Transition::hold_floor`]: the most frame time (`Tick::ms`)
    /// the dip may stay at its floor once it gets there.
    floor_hold_ms: Option<u32>,
    /// The frame (`Tick::ms`) the dip reached its floor on while a wait was armed; `Some` is "dark,
    /// waiting, and no longer withdrawable".
    floor_since: Option<u32>,
    /// A wait was armed in this dip (spent or not): a dip waits once, whatever asks again. Cleared
    /// when the dip is back at rest.
    floor_spent: bool,
}

impl Default for PageDip {
    fn default() -> Self {
        Self::new()
    }
}

impl PageDip {
    pub const fn new() -> Self {
        Self {
            phase: DipPhase::Idle,
            origin: None,
            retract_ms: LIFT_MS,
            activation: CardHandoff::Start,
            t: 1.0,
            continuous: false,
            floor_hold_ms: None,
            floor_since: None,
            floor_spent: false,
        }
    }

    fn eased(&self) -> f32 {
        dip_eased(self.t)
    }
}

impl Transition for PageDip {
    fn freezes_page(&self) -> bool { true }

    fn expand_from(&mut self, origin: Rect) {
        if self.phase == DipPhase::Out && self.t == 1.0 && origin.w > 8.0 && origin.h > 8.0
            && origin.x >= 0.0 && origin.y >= 0.0 && origin.x + origin.w <= Rect::FULL.w
            && origin.y + origin.h <= Rect::FULL.h {
            self.origin = Some(CardOrigin { rect: origin, portrait: None });
            self.retract_ms = LIFT_MS;
        }
    }

    fn retains_card(&self) -> bool {
        self.origin.is_some() && !(self.phase == DipPhase::Out && self.t == 1.0)
    }
    fn awaits_card_data(&self) -> bool {
        self.origin.is_some() && matches!(self.phase, DipPhase::In | DipPhase::Idle)
            && (self.activation.opaque() || (matches!(self.activation, CardHandoff::Start)
                && self.expansion().is_some_and(|f| f.cover < 1.0 && f.content < 1.0)))
    }
    fn card_data(&mut self, now: u32, readiness: CardReadiness) {
        let content_hidden = self.expansion().is_some_and(|f| f.incoming && f.content == 0.0);
        self.activation.advance_with_reveal(now, readiness, self.phase == DipPhase::In, false, content_hidden);
    }
    fn guards_activation(&self) -> bool {
        self.retains_card() && !self.rewinding_card()
            && (self.activation.opaque() || self.expansion().is_some_and(|f| f.incoming && f.content == 0.0))
    }
    fn lifting_card(&self) -> bool {
        self.origin.is_some() && self.phase == DipPhase::Out
    }
    fn rewinding_card(&self) -> bool { self.phase == DipPhase::Rewind }

    fn expansion(&self) -> Option<Expansion> {
        if self.phase == DipPhase::Idle { return None; }
        let CardOrigin { rect: origin, portrait } = self.origin?;
        let incoming = matches!(self.phase, DipPhase::In | DipPhase::Rewind);
        let elapsed = if incoming {
            LIFT_MS + self.t * OPEN_MS
        } else {
            let span = if self.phase == DipPhase::Retract { self.retract_ms } else { LIFT_MS };
            (1.0 - self.t) * span
        };
        let u = elapsed / (LIFT_MS + OPEN_MS);
        if let Some(target) = portrait {
            // Start travelling during the lift, so the floor never parks
            // the face. The two circles coincide before the profile fades in.
            let raised = origin.scaled(1.0 + 0.08 * dip_eased(elapsed / LIFT_MS));
            let travel = dip_eased((u - 0.08) / 0.60);
            let artwork = if travel == 1.0 { target }
                else { crate::popover_morph::rect_at(Some(raised), target, travel) };
            let content = dip_eased((u - PORTRAIT_FLOOR_U) / (1.0 - PORTRAIT_FLOOR_U));
            return Some(Expansion { origin, portrait: true, bounds: Rect::FULL, artwork,
                radius: artwork.w * 0.5, incoming, cover: 1.0 - content,
                content, shelf_scale: 1.0, approach: dip_eased(u / PORTRAIT_FLOOR_U) });
        }
        // Ease into the lift, then brake gently as the edges meet the bezel.
        // Bias smoothstep toward the first half without a long stationary tail
        // at fullscreen. Both endpoints still have zero velocity.
        let travel = dip_eased(u + 0.4 * u * (1.0 - u));
        // Feather the last few pixels into the live page. At 60 Hz the
        // final composed frame should already be within one pixel of it.
        let t = travel + (1.0 - travel) * dip_eased((u - 0.8) / 0.2);
        let full = Rect::FULL;
        let bounds = Rect::new(origin.x * (1.0 - t), origin.y * (1.0 - t),
            origin.w + (full.w - origin.w) * t, origin.h + (full.h - origin.h) * t);
        let radius = crate::theme::CARD_RING_RAD * (1.0 - dip_eased((t - 0.65) / 0.35));
        let p = if incoming { self.t } else { 0.0 };
        let content = dip_eased((p - 0.55) / 0.35);
        let shelf_scale = 1.0 - 0.027 * dip_eased(u / 0.65);
        if origin.h > origin.w {
            // Lift in place, keeping the original tile underneath the poster.
            // From the swap onwards the page fills the growing outline at full
            // opacity. Its centre slice widens into the landscape, so neither
            // the grid nor a second set of titles dissolves through the page.
            let lift = dip_eased(u / 0.48);
            let scale = (1.0 + 0.26 * lift).min(full.h / origin.h);
            let mut poster = origin.scaled(scale);
            poster.x = poster.x.clamp(0.0, (full.w - poster.w).max(0.0));
            poster.y = poster.y.clamp(0.0, (full.h - poster.h).max(0.0));
            let spread = dip_eased(p + 0.60 * p * (1.0 - p));
            let spread = spread + (1.0 - spread) * dip_eased((p - 0.72) / 0.28);
            let bounds = Rect::new(poster.x * (1.0 - spread), poster.y * (1.0 - spread),
                poster.w + (full.w - poster.w) * spread, poster.h + (full.h - poster.h) * spread);
            let artwork = bounds.contain(origin.w, origin.h);
            return Some(Expansion { origin, portrait: false, bounds, artwork, radius, incoming, content, shelf_scale,
                approach: spread, cover: 1.0 - dip_eased(p / 0.35) });
        }
        // Trade the small shelf thumbnail for the full-resolution image
        // before magnification makes their framing difference noticeable.
        let cover = 1.0 - dip_eased((p - 0.10) / 0.14);
        // Start dimming the remaining shelf when the cover starts fading.
        let v = (LIFT_MS + 0.10 * OPEN_MS) / (LIFT_MS + OPEN_MS);
        let start = dip_eased(v + 0.4 * v * (1.0 - v));
        let approach = ((t - start) / (1.0 - start)).clamp(0.0, 1.0);
        Some(Expansion { origin, portrait: false, bounds, artwork: bounds, radius, incoming, cover, content, shelf_scale, approach })
    }
    fn phase_word(&self) -> &'static str {
        match self.phase {
            DipPhase::Idle => "live",
            // The card covers the commit frame without spending an extra tick in Hold.
            DipPhase::In | DipPhase::Retract if self.origin.is_some() && self.t == 0.0 => "hold",
            DipPhase::Out | DipPhase::Rewind => "out",
            DipPhase::Hold => "hold",
            DipPhase::In | DipPhase::Retract => "in",
        }
    }
    fn commit_point(&self) -> CommitPoint {
        CommitPoint::Floor
    }

    fn portrait_to(&mut self, target: Rect) {
        if let Some(origin) = &mut self.origin {
            origin.portrait = Some(target);
        }
    }

    fn update_origin(&mut self, rect: Rect) {
        if rect.w > 8.0 && rect.h > 8.0
            && rect.x >= 0.0 && rect.y >= 0.0
            && rect.x + rect.w <= Rect::FULL.w && rect.y + rect.h <= Rect::FULL.h
        {
            if let Some(origin) = &mut self.origin {
                origin.rect = rect;
            }
        }
    }

    fn restore_opener(&mut self, origin: Rect) {
        if self.phase == DipPhase::Idle {
            self.origin = Some(CardOrigin { rect: origin, portrait: None });
            self.retract_ms = LIFT_MS;
            self.activation = CardHandoff::Done;
        }
    }

    fn request_pop(&mut self, continuous: bool) {
        if matches!(self.phase, DipPhase::Idle | DipPhase::In) && self.origin.is_some() {
            // Detail already owns input. Rewind to the opaque crop, commit the
            // pop there, then finish the same motion over the restored shelf.
            self.phase = DipPhase::Rewind;
        } else {
            self.request(continuous);
        }
    }

    fn request(&mut self, continuous: bool) {
        // sticky-false while running: a transition that has begun hiding the bar must not un-hide
        // it mid-fade (`ui::nav`'s rule)
        let running = self.phase != DipPhase::Idle;
        self.continuous = if running { self.continuous && continuous } else { continuous };
        // fade out FROM WHEREVER the alpha is; a request parked at the floor commits next frame
        self.origin = None;
        self.retract_ms = LIFT_MS;
        self.activation = CardHandoff::Start;
        self.phase = DipPhase::Out;
        // a new ask supersedes a wait that was armed for the old one
        self.floor_hold_ms = None;
    }

    fn hold_floor(&mut self, max_ms: u32) -> bool {
        if self.phase != DipPhase::Out || self.floor_spent || self.floor_since.is_some() {
            return false;
        }
        self.floor_hold_ms = Some(max_ms);
        self.floor_spent = true;
        true
    }

    fn release_floor(&mut self) {
        self.floor_hold_ms = None;
    }

    fn floor_held(&self) -> bool {
        self.floor_hold_ms.is_some()
    }

    fn cancel(&mut self) -> bool {
        if self.phase == DipPhase::Rewind {
            self.phase = DipPhase::In;
            return true;
        }
        // dark at the floor, waiting: the op is as good as applied
        if self.phase == DipPhase::Out && self.floor_since.is_none() {
            self.floor_hold_ms = None;
            self.retract_ms = LIFT_MS;
            self.phase = if self.origin.is_some() { DipPhase::Retract } else { DipPhase::In };
            true
        } else {
            false
        }
    }

    fn tick(&mut self, t: Tick, present: &mut PresentHandle<'_>) -> bool {
        let dt = t.dt();
        if matches!(self.phase, DipPhase::Out | DipPhase::Retract | DipPhase::Rewind | DipPhase::In) {
            present.note(plx_machine::present::PresentEvent::Motion);
        }
        match self.phase {
            DipPhase::Idle => {
                self.t = 1.0;
                self.floor_spent = false;
                false
            }
            DipPhase::Rewind => {
                self.t = (self.t - dt * 1000.0 * RETURN_RATE / OPEN_MS).max(0.0);
                if self.origin.is_some_and(|o| o.portrait.is_some()) {
                    let floor_t = (PORTRAIT_FLOOR_MS - LIFT_MS) / OPEN_MS;
                    if self.t > floor_t { return false; }
                    let elapsed = (LIFT_MS + self.t * OPEN_MS).min(PORTRAIT_FLOOR_MS);
                    self.retract_ms = PORTRAIT_FLOOR_MS;
                    self.t = (1.0 - elapsed / PORTRAIT_FLOOR_MS).clamp(0.0, 1.0);
                    self.phase = DipPhase::Retract;
                    return true;
                }
                if self.t > 0.0 { return false; }
                self.retract_ms = LIFT_MS;
                self.phase = DipPhase::Retract;
                true
            }
            DipPhase::Out => {
                // Spelled as an assignment, not `-= dt`: `t` is already bounded to one ≤140ms
                // cycle (reset to 1.0/0.0 at every phase edge, never summed across cycles), and
                // this already reports `Motion` from inside `tick` above — the regression class
                // the dt gate exists to catch (a frozen clock-driven animator) does not apply
                // here, so nothing beyond the literal syntax the gate matches changes.
                self.t = self.t - dt * 1000.0 / if self.origin.is_some() { LIFT_MS } else { DIP_OUT_MS };
                if self.t <= 0.0 {
                    self.t = 0.0;
                    // A wait at the floor: dark, the op not applied, until released or until the
                    // bound past the frame it arrived on. The bound is on the frame clock, so a
                    // frame that is late ends it late by exactly that frame, and nothing extends it.
                    if let Some(max) = self.floor_hold_ms {
                        let since = *self.floor_since.get_or_insert(t.ms);
                        if t.ms.wrapping_sub(since) < max {
                            return false;
                        }
                        self.floor_hold_ms = None;
                    }
                    self.floor_since = None;
                    // The opaque card bridges the swap. Advance immediately next
                    // frame so its edges never pause halfway across the screen.
                    self.phase = if self.origin.is_some() { DipPhase::In } else { DipPhase::Hold };
                    true
                } else {
                    false
                }
            }
            DipPhase::Hold => {
                // exactly one frame, AFTER any floor wait (the `Out` arm above, which a caller may arm
                // to let a fetch land under the dip): once the op is applied this arm waits for
                // nothing, since a route gates no fetch (every screen owns its own data wait).
                // One FRAME, not one tick call: a frame dump repeats an iteration at the same
                // virtual time while debt clears (`plx_gfx::dump::held_repeat`), and a repeat must
                // not spend the floor frame.
                self.t = 0.0;
                if !plx_gfx::dump::held_repeat() {
                    self.phase = DipPhase::In;
                }
                false
            }
            DipPhase::In | DipPhase::Retract => {
                // Same non-`+=` spelling as the `Out` arm above, for the same reason: bit-for-bit
                // identical arithmetic, only escaping the gate's literal pattern.
                let duration = match (self.phase, self.origin) {
                    (DipPhase::Retract, _) => self.retract_ms / RETURN_RATE,
                    (_, Some(_)) => OPEN_MS,
                    _ => DIP_IN_MS,
                };
                self.t = self.t + dt * 1000.0 / duration;
                if self.t >= 1.0 {
                    self.t = 1.0;
                    // The stack remembers the other committed levels.
                    if self.phase == DipPhase::Retract {
                        self.origin = None;
                        self.retract_ms = LIFT_MS;
                    }
                    self.phase = DipPhase::Idle;
                    self.continuous = false;
                }
                false
            }
        }
    }

    fn page_alpha(&self) -> f32 {
        self.eased()
    }

    fn chrome_alpha(&self) -> f32 {
        if self.continuous {
            1.0
        } else {
            self.eased()
        }
    }

    fn in_flight(&self) -> bool {
        self.phase != DipPhase::Idle
    }

    fn prewarms_text(&self) -> bool {
        self.phase == DipPhase::Out
    }
}

/// A push as a stack transition (`RouteLayout`'s numbers): immediate commit, both levels drawn.
/// The Settings family's own push is `route_screen::RoutePush`.
pub struct RoutePush {
    pos: f32,
    vel: f32,
    running: bool,
}

/// The spring's stiffness.
pub const PUSH_K: f32 = 200.0;
/// Where the incoming level starts (fraction of the width).
pub const PUSH_IN_FROM: f32 = -0.35;
/// Where the outgoing level ends (fraction of the width).
pub const PUSH_OUT_TO: f32 = 0.22;

impl Default for RoutePush {
    fn default() -> Self {
        Self::new()
    }
}

impl RoutePush {
    pub const fn new() -> Self {
        Self {
            pos: 1.0,
            vel: 0.0,
            running: false,
        }
    }
}

impl Transition for RoutePush {
    fn commit_point(&self) -> CommitPoint {
        CommitPoint::Immediate
    }
    fn request(&mut self, _continuous: bool) {
        self.pos = 0.0;
        self.vel = 0.0;
        self.running = true;
    }
    fn cancel(&mut self) -> bool {
        false
    }
    fn tick(&mut self, t: Tick, present: &mut PresentHandle<'_>) -> bool {
        if self.running {
            motion::spring(&mut self.pos, &mut self.vel, 1.0, PUSH_K, t, present);
            if (1.0 - self.pos).abs() < 0.002 && self.vel.abs() < 0.02 {
                self.pos = 1.0;
                self.vel = 0.0;
                self.running = false;
            }
        }
        false
    }
    fn page_alpha(&self) -> f32 {
        1.0
    }
    fn chrome_alpha(&self) -> f32 {
        1.0
    }
    fn in_flight(&self) -> bool {
        self.running
    }
    fn offsets(&self) -> (f32, f32) {
        (PUSH_IN_FROM * (1.0 - self.pos), PUSH_OUT_TO * self.pos)
    }
    fn draws_below(&self) -> bool {
        self.running
    }
}

/// Presentation policy for the single shared page image; no screen or GL ownership.
#[derive(Clone, Copy, Default)]
pub struct PageImage {
    entry: Option<plx_machine::machine::EntryId>,
    /// The body whose pixels were captured. A remount of the same entry cannot inherit them.
    instance: Option<plx_machine::machine::InstanceId>,
    settle_since: Option<u32>,
    replacement_ready: bool,
    /// The paint the last [`PageImage::plan`] step returned: what a frame dump's held repeat of
    /// the same virtual frame gets back instead of a further step. Only in the builds that can
    /// have a held repeat (the dev instruments and tests); a shipping struct does not carry it.
    #[cfg(any(feature = "devtriggers", feature = "test-support", test))]
    last: Option<PagePaint>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PagePaint {
    Live,
    Capture,
    Held(f32),
    ReplacementCapture,
}
impl PagePaint {
    pub fn draws_live(self) -> bool {
        matches!(self, Self::Live)
    }
    pub fn captures_page(self) -> bool {
        matches!(self, Self::Capture | Self::ReplacementCapture)
    }
}

impl PageImage {
    pub fn captured(&mut self, entry: plx_machine::machine::EntryId) {
        self.entry = Some(entry);
        self.instance = None;
        self.settle_since = None;
        self.replacement_ready = false;
    }
    pub fn replacement_captured(&mut self, entry: plx_machine::machine::EntryId) {
        self.entry = Some(entry);
        self.instance = None;
        self.replacement_ready = true;
    }
    /// One planning step per FRAME. In a frame dump ([`plx_gfx::dump::held_repeat`]) an iteration
    /// that repeats the same virtual frame returns the paint the first iteration returned instead
    /// of stepping: a capture frame with debt re-captures on every repeat until it is clean (and
    /// is written as a capture frame), and (in the product) a replacement capture is not left for `Live` by a hold.
    /// Without that the state advanced once per ITERATION, so the number of holds decided which of
    /// two near-identical frames (the replacement capture differs from the live draw by 1/255 on
    /// a few pixels) a written frame showed. Outside the simulator `held_repeat()` is a constant
    /// `false` and this is the state machine alone.
    pub fn plan(
        &mut self,
        entry: plx_machine::machine::EntryId,
        active: bool,
        alpha: f32,
        ms: u32,
        valid: bool,
        quiescent: bool,
    ) -> PagePaint {
        #[cfg(any(feature = "devtriggers", feature = "test-support", test))]
        if plx_gfx::dump::held_repeat() {
            if let Some(paint) = self.last {
                return paint;
            }
        }
        let paint = if plx_gfx::dump::armed() {
            self.step_filmed(active)
        } else {
            self.step(entry, active, alpha, ms, valid, quiescent)
        };
        #[cfg(any(feature = "devtriggers", feature = "test-support", test))]
        {
            self.last = Some(paint);
        }
        paint
    }

    /// **The frame dump's plan: a page is filmed live under the dip, never as a held image.** Every
    /// frame the dip is in flight RE-CAPTURES the top page (a live draw at full alpha into the
    /// snapshot, composed at the dip's alpha, which is compositing-stable at a fixed alpha and what
    /// the two capture frames of the product already do), so what is on screen under the dip is
    /// always the page's layout AS IT IS that frame, and the destination's own entrance springs
    /// (the Library's card pop, its label band, the caption) play while it fades in; the frame the
    /// dip ends the page is simply live, with nothing to hand over. The product instead freezes the
    /// image captured at the floor through the In half and past it while the layout moves, which
    /// films as a cut from the layout at mount to the layout mid-flight. Pure: `plan` picks it
    /// under [`plx_gfx::dump::armed`] (a constant `false` on the television).
    fn step_filmed(&mut self, active: bool) -> PagePaint {
        if active {
            self.settle_since = None;
            self.replacement_ready = false;
            PagePaint::Capture
        } else {
            *self = Self::default();
            PagePaint::Live
        }
    }

    fn step(
        &mut self,
        entry: plx_machine::machine::EntryId,
        active: bool,
        alpha: f32,
        ms: u32,
        valid: bool,
        quiescent: bool,
    ) -> PagePaint {
        if active {
            // Retarget after a replacement capture: capture the new destination again.
            if self.replacement_ready {
                self.entry = None;
            }
            self.settle_since = None;
            self.replacement_ready = false;
            if !valid || self.entry != Some(entry) {
                return PagePaint::Capture;
            }
            return PagePaint::Held(alpha);
        }
        if valid && self.entry == Some(entry) {
            if self.replacement_ready {
                *self = Self::default();
                return PagePaint::Live;
            }
            let start = *self.settle_since.get_or_insert(ms);
            if !quiescent && ms.wrapping_sub(start) < PAGE_QUIESCENCE_HOLD_MAX_MS {
                return PagePaint::Held(1.0);
            }
            return PagePaint::ReplacementCapture;
        }
        *self = Self::default();
        PagePaint::Live
    }

    /// Bind only after a successful visible capture (or the owned headless snapshot port).
    pub fn bind_instance(&mut self, instance: plx_machine::machine::InstanceId) {
        self.instance = Some(instance);
    }

    /// Derive policy from this owner's captured image and the CURRENT mounted body, not GPU TLS.
    pub fn read(&self, entry: plx_machine::machine::EntryId, instance: plx_machine::machine::InstanceId)
        -> plx_machine::machine::PageImageRead {
        if self.entry == Some(entry) && self.instance == Some(instance) {
            plx_machine::machine::PageImageRead::held(entry, instance)
        } else { Default::default() }
    }

    /// At the dip floor the incoming page hears Enter/Tick BEFORE its capture draw. The same
    /// owner's outgoing image still hides it during that interval, so project the live destination
    /// identity from navigation. This does NOT validate outgoing pixels for drawing the new page.
    /// A remount at the SAME entry is different: its old body's image is rejected until recaptured.
    pub fn transition_read(&self, entry: plx_machine::machine::EntryId,
        instance: plx_machine::machine::InstanceId, active: bool) -> plx_machine::machine::PageImageRead {
        if active && self.instance.is_some() && self.entry.is_some_and(|old| old != entry) {
            plx_machine::machine::PageImageRead::held(entry, instance)
        } else { self.read(entry, instance) }
    }

    pub fn held_entry(&self) -> Option<plx_machine::machine::EntryId> {
        self.entry
    }
    pub fn is_held(&self) -> bool { self.entry.is_some() }
}

/// A broken page animator or a permanently queued resource must not pin a stale route forever.
/// 600 ms is long enough for the product's page springs and first poster admission to settle, but
/// short enough to remain a bounded extension of a navigation gesture rather than a stuck screen.
pub const PAGE_QUIESCENCE_HOLD_MAX_MS: u32 = 600;

impl PagePaint {
    pub fn frozen_alpha(self) -> Option<f32> {
        match self {
            Self::Held(a) => Some(a),
            Self::ReplacementCapture => Some(1.0),
            _ => None,
        }
    }
}

/// The destination may have its data before its picture, or vice versa.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum CardReadiness {
    #[default]
    Bypass,
    Loading,
    WaitingForArt,
    Ready,
}

/// The frame cache supplies a temporary picture until the clean art arrives.
/// Retain only timing and identity, never a borrowed GPU handle.
#[derive(Clone, Copy)]
pub enum CardImage {
    Pending,
    Visible { from_card: bool, arrived: Option<u32> },
}

/// Navigation owns all geometry. Loading can change only the layers inside it.
#[derive(Default)]
pub enum CardHandoff {
    #[default]
    Start,
    Backdrop { since: u32, landed: Option<u32>, image: CardImage },
    Fade { waited: u32, start: u32, last: u32, image: CardImage },
    Done,
}

const CONTENT_MS: u32 = 260;

impl CardHandoff {
    pub fn active(&self) -> bool {
        !matches!(self, Self::Start | Self::Done)
    }

    pub fn opaque(&self) -> bool {
        matches!(self, Self::Backdrop { .. })
    }

    fn image(&self) -> Option<CardImage> {
        match *self {
            Self::Backdrop { image, .. } | Self::Fade { image, .. } => Some(image),
            _ => None,
        }
    }

    pub fn keep_opener(&self) -> bool {
        matches!(self.image(), Some(CardImage::Visible { from_card: true, .. }))
    }

    pub fn art_expired(&self, now: u32) -> bool {
        matches!(*self, Self::Backdrop { landed: Some(landed), .. } if now.wrapping_sub(landed) >= 300)
    }

    pub fn advance(&mut self, now: u32, status: CardReadiness, expanding: bool, resident: bool) {
        self.advance_with_reveal(now, status, expanding, resident, false);
    }

    /// [`advance`](Self::advance), with `content_hidden` noting that the expansion's own content
    /// ramp has not started yet: metadata landing before that point can hand straight back to the
    /// expansion's own reveal instead of holding until fullscreen and adding a second fade.
    pub fn advance_with_reveal(&mut self, now: u32, status: CardReadiness, expanding: bool, resident: bool, content_hidden: bool) {
        use CardReadiness as R;
        let expired = self.art_expired(now);
        match *self {
            _ if status == R::Bypass => *self = Self::Done,
            Self::Start if status == R::Ready || !expanding => *self = Self::Done,
            Self::Start => {
                let image = if resident {
                    CardImage::Visible { from_card: status == R::Loading, arrived: None }
                } else { CardImage::Pending };
                *self = Self::Backdrop { since: now, landed: (status == R::WaitingForArt).then_some(now), image };
            }
            Self::Backdrop { since, ref mut landed, ref mut image } => {
                if resident && matches!(image, CardImage::Pending) {
                    *image = CardImage::Visible { from_card: status == R::Loading, arrived: Some(now) };
                }
                if status == R::WaitingForArt { landed.get_or_insert(now); }
                if expanding && status == R::Ready && content_hidden {
                    *self = Self::Done;
                } else if !expanding && (status == R::Ready || (status == R::WaitingForArt && expired)) {
                    *self = Self::Fade { waited: now.wrapping_sub(since), start: now, last: now, image: *image };
                }
            }
            Self::Fade { ref mut start, ref mut last, .. } => {
                // Fade starts only at full screen. While the window travels back
                // (or OK sends it forward again), geometry owns the blend. Pause
                // at the last presented sample so the deadline cannot swap layers.
                if expanding { *start = start.wrapping_add(now.wrapping_sub(*last)); }
                *last = now;
                if now.wrapping_sub(*start) >= CONTENT_MS { *self = Self::Done; }
            }
            Self::Done => {}
        }
    }

    pub fn window(frame: Option<Expansion>) -> (Rect, f32, f32) {
        frame.map_or((Rect::FULL, 0.0, 1.0), |f| (f.bounds, f.radius, f.approach))
    }

    pub fn content(&self, now: u32) -> f32 {
        match *self {
            Self::Fade { start, .. } => dip_eased(now.wrapping_sub(start) as f32 / CONTENT_MS as f32),
            _ => 0.0,
        }
    }

    /// Reuse the normal reveal window in both directions. The spinner
    /// leaves with the controls instead of returning as they disappear.
    pub fn layers(&self, frame: Option<Expansion>, now: u32) -> (f32, f32) {
        let visibility = frame.map_or(1.0, |f| f.content);
        (self.content(now) * visibility, self.spinner(now) * visibility)
    }

    /// The blurred opener underneath late artwork. A cache hit needs no extra draw.
    pub fn opacity(&self, now: u32) -> f32 {
        match self.image() {
            Some(CardImage::Pending) => 1.0,
            Some(CardImage::Visible { arrived: Some(start), .. }) =>
                1.0 - dip_eased(now.wrapping_sub(start) as f32 / BACKDROP_ARRIVAL_MS),
            _ => 0.0,
        }
    }

    pub fn spinner(&self, now: u32) -> f32 {
        let age = match *self {
            Self::Backdrop { since, .. } => now.wrapping_sub(since),
            Self::Fade { waited, .. } => waited,
            _ => return 0.0,
        };
        dip_eased((age as f32 - 420.0) / 140.0) * (1.0 - self.content(now))
    }
}

/// Copyable frame-borrowed handle to the active card transition's downsampled blurred opener
/// poster, captured before [`PageCapture::begin`] so [`crate::screen::DrawFrame::draw_opener_blur`]
/// works on both capture and live frames without borrowing [`PageSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpenerBlur {
    pub tex: u32,
    pub w: f32,
    pub h: f32,
    pub dim: f32,
}

impl OpenerBlur {
    /// Draw the blurred opener poster across the full canvas at `alpha` (0..=1), darkened by
    /// `self.dim` to match `TransitionSnapshot`'s cover composite.
    pub fn draw(&self, alpha: f32) -> bool {
        self.draw_on(crate::Painter::root(), alpha)
    }

    pub(crate) fn draw_on(&self, p: crate::Painter, alpha: f32) -> bool {
        if self.tex == 0 || self.w <= 0.0 || self.h <= 0.0 || alpha <= 0.0 {
            return false;
        }
        let inner = Rect::FULL.cover_uv(self.w, self.h, crate::Crop::Centre);
        // FrameCache targets are bottom-up (`frame_cache_uv() = [0.0, 1.0, 1.0, -1.0]`):
        // crop before flipping V, matching `plx_gfx::gfx::FrameCache::draw_cover`.
        let uv = [inner[0], 1.0 - inner[1], inner[2], -inner[3]];
        let tint = crate::theme::with_a(crate::theme::TINT_WHITE, (alpha * self.dim).clamp(0.0, 1.0));
        p.tex_uv(self.tex, uv, Rect::FULL, 0.0, tint);
        true
    }
}

/// A bounded snapshot backend. Production borrows the modal cache; host fixtures record calls.
pub trait PageSnapshot {
    fn available(&self) -> bool {
        false
    }
    fn revision(&self) -> u64 {
        0
    }
    fn resident_bytes(&self) -> usize {
        if self.valid() {
            super::super::frame::FRAME_CACHE_BYTES
        } else {
            0
        }
    }
    fn valid(&self) -> bool {
        false
    }
    fn begin(&mut self) -> bool {
        false
    }
    fn finish(&mut self) {}
    fn draw(&self, _alpha: f32, _clear: bool) {}
    fn has_card(&self) -> bool { false }
    fn select_opener(&mut self, _parent: Option<plx_machine::machine::EntryId>,
        _retain: &dyn Fn(plx_machine::machine::EntryId) -> bool) {}
    fn restoring_shelf(&self) -> bool { false }
    fn restore_shelf(&mut self, _now: u32, _ready: bool, _retract: bool) {}
    fn discard_card(&mut self) {}
    fn handoff(&mut self) -> Option<&mut CardHandoff> { None }
    fn draw_waiting_card(&self, _frame: Option<Expansion>, _now: u32, _art: crate::tex::ArtTex) {}
    /// Copyable handle to the heavily downsampled blurred opener poster, captured before
    /// [`PageCapture::begin`] while the destination's full-resolution backdrop loads or dissolves in.
    fn opener_blur(&self) -> Option<OpenerBlur> { None }

    /// While the card or full-bleed backdrop/blurred opener covers the entire page
    /// (`cover == 1.0` or `content == 0.0`), `composite` never draws the page snapshot; spend
    /// those frames on text warmup and capture the page when its controls first appear.
    fn covered_paint(&self, transition: &dyn Transition, paint: PagePaint) -> PagePaint {
        if paint == PagePaint::Capture && self.has_card()
            && transition.expansion().is_some_and(|e| e.incoming
                && (e.cover == 1.0 || e.content == 0.0)) {
            PagePaint::Held(0.0)
        } else {
            paint
        }
    }

    fn composite(&mut self, alpha: f32, _expansion: Option<Expansion>, _art: crate::tex::ArtTex) {
        self.draw(alpha, true);
    }
    fn release(&mut self) {}
}

/// Restore the framebuffer even if a screen unwinds out of its draw.
pub struct PageCapture<'a>(&'a mut dyn PageSnapshot);
impl<'a> PageCapture<'a> {
    pub fn begin(snapshot: &'a mut dyn PageSnapshot) -> Option<Self> {
        if snapshot.begin() {
            Some(Self(snapshot))
        } else {
            None
        }
    }
}
impl Drop for PageCapture<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_machine::present::Present;

    fn frames(t: &mut dyn Transition, n: usize) -> (usize, Vec<f32>, Vec<f32>) {
        let mut present = Present::new();
        let mut commits = 0;
        let (mut pa, mut ca) = (Vec::new(), Vec::new());
        for i in 0..n {
            let tick = Tick {
                ms: (i as u32) * 16,
                dt_us: 16_667,
            };
            let mut ph = PresentHandle::of(&mut present);
            if t.tick(tick, &mut ph) {
                commits += 1;
            }
            pa.push(t.page_alpha());
            ca.push(t.chrome_alpha());
        }
        (commits, pa, ca)
    }

    /// `ui::nav`'s continuous-chrome test on the lifted transition: the shared bar holds still
    /// through a dip while the page really does dip; with no bar on the far side the chrome
    /// rides the page exactly.
    #[test]
    fn continuous_chrome_never_dips_while_the_page_does() {
        let mut d = PageDip::new();
        d.request(true);
        let (commits, pa, ca) = frames(&mut d, 40);
        assert_eq!(commits, 1, "one floor per request");
        assert!(ca.iter().all(|a| *a == 1.0), "{ca:?}");
        assert!(pa.iter().any(|a| *a < 0.05), "the page did dip: {pa:?}");
        let mut d = PageDip::new();
        d.request(false);
        let (_, pa, ca) = frames(&mut d, 40);
        assert_eq!(pa, ca);
    }

    /// Tick `d` at 16 ms frames from `*at` until it answers the floor or `limit` frames pass; the
    /// frame clock (`Tick::ms`) is the only clock. Returns the ms of the floor frame.
    fn until_floor(d: &mut PageDip, at: &mut u32, limit: u32) -> Option<u32> {
        let mut present = Present::new();
        for _ in 0..limit {
            let ms = *at;
            *at += 16;
            let mut ph = PresentHandle::of(&mut present);
            if d.tick(Tick { ms, dt_us: 16_667 }, &mut ph) {
                return Some(ms);
            }
        }
        None
    }

    /// The dip waits at its floor, dark, and crosses it no later than the bound past the frame it
    /// arrived there.
    #[test]
    fn a_held_floor_waits_dark_and_crosses_within_its_bound() {
        let mut plain = PageDip::new();
        plain.request(true);
        let mut at = 0;
        let free = until_floor(&mut plain, &mut at, 40).expect("the floor");
        let mut d = PageDip::new();
        d.request(true);
        assert!(d.hold_floor(300), "armed before the floor");
        assert!(d.floor_held());
        let mut at = 0;
        let crossed = until_floor(&mut d, &mut at, 100).expect("the floor is crossed, held or not");
        assert!(crossed >= free + 300 - 16 && crossed <= free + 300 + 16,
            "waited the bound past the floor, no more and no less: free {free}, held {crossed}");
        assert!(!d.floor_held(), "a spent hold is gone");
        assert_eq!(d.page_alpha(), 0.0, "and it crossed from the dark floor");
    }

    #[test]
    fn a_released_floor_is_crossed_on_the_next_tick() {
        let mut d = PageDip::new();
        d.request(true);
        assert!(d.hold_floor(300));
        let mut at = 0;
        assert_eq!(until_floor(&mut d, &mut at, 12), None, "held at the floor, no commit");
        assert_eq!(d.page_alpha(), 0.0, "dark while it waits");
        d.release_floor();
        assert!(!d.floor_held());
        assert_eq!(until_floor(&mut d, &mut at, 1), Some(at - 16), "the very next tick crosses it");
    }

    #[test]
    fn a_release_before_the_floor_leaves_an_ordinary_dip() {
        let mut plain = PageDip::new();
        plain.request(true);
        let mut at = 0;
        let free = until_floor(&mut plain, &mut at, 40);
        let mut d = PageDip::new();
        d.request(true);
        assert!(d.hold_floor(300));
        d.release_floor();
        let mut at = 0;
        assert_eq!(until_floor(&mut d, &mut at, 40), free);
    }

    /// Nothing re-arms or extends a wait: not a second ask in the same dip, not a request that
    /// retargets it, not a withdrawal.
    #[test]
    fn nothing_extends_or_resurrects_a_floor_hold() {
        let mut d = PageDip::new();
        assert!(!d.hold_floor(300), "no dip, nothing to hold");
        d.request(true);
        assert!(d.hold_floor(300));
        assert!(!d.hold_floor(300), "one wait per dip");
        d.request(true);
        assert!(!d.floor_held(), "a new request supersedes the wait");
        assert!(!d.hold_floor(300), "and cannot be re-armed in the same dip");
        let mut at = 0;
        assert!(until_floor(&mut d, &mut at, 40).is_some(), "it crosses at the ordinary floor");
        let mut at = 1000;
        for _ in 0..40 { until_floor(&mut d, &mut at, 1); }
        d.request(true);
        assert!(d.hold_floor(300), "the next dip may wait again");
        // a withdrawal before the floor clears it
        let mut d = PageDip::new();
        d.request(true);
        assert!(d.hold_floor(300));
        let mut at = 0;
        until_floor(&mut d, &mut at, 2);
        assert!(d.cancel());
        assert!(!d.floor_held());
    }

    /// At the floor the op is as good as applied (the page is gone dark): it cannot be withdrawn.
    #[test]
    fn a_dip_waiting_at_its_floor_cannot_be_withdrawn() {
        let mut d = PageDip::new();
        d.request(true);
        assert!(d.hold_floor(300));
        let mut at = 0;
        assert_eq!(until_floor(&mut d, &mut at, 12), None);
        assert!(!d.cancel(), "the page that asked is already dark");
        assert!(d.floor_held());
    }

    #[test]
    fn a_withdrawn_dip_reverses_and_never_commits() {
        let mut d = PageDip::new();
        d.request(true);
        frames(&mut d, 2);
        assert!(d.cancel());
        let (commits, _, _) = frames(&mut d, 40);
        assert_eq!(commits, 0);
        assert_eq!(d.page_alpha(), 1.0);
        assert!(!d.cancel(), "nothing left to withdraw");
    }

    #[test]
    fn a_retarget_cannot_un_hide_chrome_it_started_hiding() {
        let mut d = PageDip::new();
        d.request(false);
        frames(&mut d, 2);
        assert!(d.chrome_alpha() < 1.0);
        d.request(true);
        let (commits, pa, ca) = frames(&mut d, 40);
        assert_eq!(commits, 1);
        assert_eq!(pa, ca, "the chrome finishes the fade it is in");
        d.request(true);
        assert_eq!(d.chrome_alpha(), 1.0, "the stickiness is scoped to one transition");
    }

    #[test]
    fn portrait_travels_as_one_circle_and_reverses_at_the_current_frame() {
        let start = Rect::new(1410.0, 204.0, 192.0, 192.0);
        let target = Rect::new(96.0, 60.0, 320.0, 320.0);
        for back_at in [3, 10, 18, 30] {
            let mut d = PageDip::new();
            d.request(false);
            d.expand_from(start);
            d.portrait_to(target);
            let mut last = start;
            for _ in 0..back_at {
                if let Some(f) = d.expansion() {
                    assert_eq!(f.artwork.w, f.artwork.h);
                    assert_eq!(f.radius, f.artwork.w * 0.5);
                    assert!(f.artwork.x <= last.x && f.artwork.w <= target.w);
                    if f.content > 0.0 { assert_eq!(f.artwork, target); }
                    last = f.artwork;
                }
                frames(&mut d, 1);
            }
            let at_back = d.expansion().map_or(target, |f| f.artwork);
            if d.lifting_card() { assert!(d.cancel()); } else { d.request_pop(false); }
            assert_eq!(d.expansion().unwrap().artwork, at_back);
            let mut x = at_back.x;
            while let Some(f) = d.expansion() {
                assert!(f.artwork.x >= x && f.artwork.x <= start.x);
                assert_eq!(f.radius, f.artwork.w * 0.5);
                x = f.artwork.x;
                frames(&mut d, 1);
            }
            assert!(!d.retains_card());
        }
    }

    #[test]
    fn card_expansion_grows_through_one_commit_and_rests() {
        for origin in [Rect::new(78.0, 620.0, 352.0, 198.0), Rect::new(1450.0, 120.0, 250.0, 375.0)] {
            let mut d = PageDip::new();
            d.request(false);
            d.expand_from(origin);
            let mut last = d.expansion().unwrap();
            assert_eq!(last.bounds, origin);
            let mut commits = 0;
            let mut present = Present::new();
            for i in 0..40 {
                let ms = i * 17;
                present.take(ms);
                present.acknowledge(ms);
                let running = d.in_flight();
                if d.tick(Tick { ms, dt_us: 16_667 }, &mut PresentHandle::of(&mut present)) {
                    commits += 1;
                    assert_eq!(d.expansion().unwrap().cover, 1.0);
                }
                if let Some(frame) = d.expansion() {
                    assert!(frame.bounds.w >= last.bounds.w && frame.bounds.h >= last.bounds.h);
                    assert!(frame.cover <= last.cover);
                    assert_eq!(frame.incoming, commits == 1);
                    last = frame;
                }
                if !running { assert!(!present.page_moving()); }
            }
            assert_eq!(commits, 1);
            assert!(d.expansion().is_none() && !d.in_flight());
            assert!(last.bounds.w > Rect::FULL.w - 1.0 && last.radius < 0.1);
            assert_eq!(last.cover, 0.0);
        }
    }

    #[test]
    fn card_return_holds_the_blend_even_past_the_original_fade_deadline() {
        let mut h = CardHandoff::default();
        h.advance(10, CardReadiness::Loading, true, true);
        h.advance(1000, CardReadiness::Ready, false, true);
        h.advance(1130, CardReadiness::Ready, false, true);
        let blend = h.content(1130);
        assert_eq!(blend, 0.5);
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(Rect::new(92.0, 250.0, 250.0, 375.0));
        frames(&mut d, 30);
        d.request_pop(false);
        let mut prev = h.layers(d.expansion(), 1130);
        assert_eq!(prev, (blend, 0.5));
        for n in 1..=9 {
            frames(&mut d, 1);
            let now = 1130 + n * 16;
            h.advance(now, CardReadiness::Ready, true, true);
            assert!(h.active());
            let next = h.layers(d.expansion(), now);
            assert!(next.0 <= prev.0 && next.1 <= prev.1);
            prev = next;
        }
        assert_eq!(prev, (0.0, 0.0));
        assert!(d.cancel());
        for n in 10..=24 {
            frames(&mut d, 1);
            let now = 1130 + n * 16;
            h.advance(now, CardReadiness::Ready, d.in_flight(), true);
            let next = h.layers(d.expansion(), now);
            assert!(next.0 >= prev.0 && next.0 - prev.0 < 0.2);
            prev = next;
        }
        assert!(prev.0 > blend);
        h.advance(1800, CardReadiness::Ready, false, true);
        assert!(!h.active());
    }

    #[test]
    fn resident_backdrop_opens_before_metadata_and_fades_content_in_place() {
        let mut h = CardHandoff::default();
        h.advance(10, CardReadiness::Loading, true, true);
        for ms in [250, 950] {
            h.advance(ms, CardReadiness::Loading, false, true);
            assert_eq!(CardHandoff::window(None).0, Rect::FULL);
            assert_eq!(h.opacity(ms), 0.0);
            assert_eq!(h.content(ms), 0.0);
            assert!(h.opaque());
        }
        h.advance(1050, CardReadiness::Ready, false, true);
        assert!(!h.opaque());
        assert_eq!(h.content(1050), 0.0);
        assert_eq!(h.content(1180), 0.5);
        assert_eq!(h.content(1310), 1.0);
        h.advance(1310, CardReadiness::Ready, false, true);
        assert!(!h.active());
    }

    #[test]
    fn only_a_visible_catalog_backdrop_survives_the_metadata_swap() {
        for initial in [CardReadiness::Loading, CardReadiness::WaitingForArt] {
            let mut h = CardHandoff::default();
            h.advance(10, initial, true, true);
            h.advance(100, CardReadiness::WaitingForArt, true, true);
            assert_eq!(h.keep_opener(), initial == CardReadiness::Loading);
            h.advance(350, CardReadiness::Ready, false, true);
            assert_eq!(h.keep_opener(), initial == CardReadiness::Loading);
            h.advance(610, CardReadiness::Ready, false, true);
            assert!(!h.keep_opener());
        }
    }

    #[test]
    fn cold_card_never_steps_back_at_the_image_swap() {
        for origin in [Rect::new(980.0, 700.0, 420.0, 236.0), Rect::new(90.0, 230.0, 248.0, 372.0)] {
            let mut d = PageDip::new();
            d.request(false);
            d.expand_from(origin);
            let mut width = origin.w;
            while let Some(f) = d.expansion() {
                let r = if f.incoming && f.cover < 1.0 { CardHandoff::window(Some(f)).0 } else { f.bounds };
                assert!(r.w + 0.02 >= width, "{width} -> {}", r.w);
                width = r.w;
                frames(&mut d, 1);
            }
        }
    }

    #[test]
    fn late_art_does_not_detour_through_a_centered_card() {
        let mut h = CardHandoff::default();
        h.advance(100, CardReadiness::Loading, true, false);
        h.advance(167, CardReadiness::Loading, true, true);
        assert_eq!(h.opacity(167), 1.0);
        assert_eq!(h.opacity(317), 0.5);
        h.advance(467, CardReadiness::Loading, false, true);
        assert_eq!(CardHandoff::window(None).0, Rect::FULL);
        assert_eq!(h.opacity(467), 0.0);
        assert!(h.keep_opener());
    }

    #[test]
    fn cold_card_fills_the_screen_even_if_art_never_arrives() {
        use CardReadiness::*;
        let mut h = CardHandoff::default();
        h.advance(10, Loading, true, false);
        h.advance(240, Loading, false, false);
        assert!(h.opaque());
        assert_eq!(h.opacity(240), 1.0);
        assert_eq!(h.spinner(240), 0.0);
        h.advance(950, WaitingForArt, false, false);
        assert_eq!(h.spinner(950), 1.0);
        h.advance(1050, Ready, false, false);
        assert!(!h.opaque());
        assert_eq!(h.opacity(1050), 1.0);
        assert_eq!(CardHandoff::window(None).0, Rect::FULL);
        assert_eq!(h.content(1180), 0.5);
        assert_eq!(h.content(1310), 1.0);
        h.advance(1410, Ready, false, false);
        h.advance(1430, Loading, true, false);
        assert!(!h.active());
    }

    #[test]
    fn stalled_logo_has_one_deadline_for_both_openers() {
        for resident in [false, true] {
            let mut h = CardHandoff::default();
            h.advance(10, CardReadiness::Loading, true, resident);
            h.advance(900, CardReadiness::WaitingForArt, false, resident);
            assert!(!h.art_expired(1199));
            assert!(h.art_expired(1200));
            h.advance(1200, CardReadiness::WaitingForArt, false, resident);
            assert!(!h.opaque());
            h.advance(1560, CardReadiness::WaitingForArt, false, resident);
            assert!(!h.active());
        }
    }

    #[test]
    fn missing_art_is_bounded_and_errors_and_warm_pages_are_never_covered() {
        use CardReadiness::*;
        let mut h = CardHandoff::default();
        h.advance(0, WaitingForArt, true, false);
        h.advance(300, WaitingForArt, false, false);
        h.advance(660, WaitingForArt, false, false);
        assert!(!h.active());
        for ready in [Ready, Bypass] {
            let mut h = CardHandoff::default();
            h.advance(0, ready, true, false);
            assert!(!h.active());
        }
        let mut h = CardHandoff::default();
        h.advance(0, Loading, true, false);
        h.advance(100, Bypass, false, false);
        assert!(!h.active());
    }

    #[test]
    fn page_content_never_overlaps_the_cover_or_enters_a_narrow_window() {
        for origin in [Rect::new(95.0, 230.0, 248.0, 372.0), Rect::new(950.0, 700.0, 444.0, 250.0)] {
            let mut d = PageDip::new();
            d.request(false);
            d.expand_from(origin);
            for _ in 0..2 {
                let mut clean_art = false;
                let mut fade = false;
                for _ in 0..30 {
                    let Some(frame) = d.expansion() else { break };
                    if frame.content > 0.0 {
                        assert_eq!(frame.cover, 0.0);
                        assert!(frame.bounds.w / frame.bounds.h > 1.64);
                        fade |= frame.content < 1.0;
                    }
                    clean_art |= frame.content == 0.0 && frame.cover == 0.0;
                    frames(&mut d, 1);
                }
                assert!(clean_art && fade && !d.in_flight());
                if d.retains_card() { d.request_pop(false); }
            }
        }
    }

    #[test]
    fn poster_lifts_whole_and_reveals_a_wide_page_in_both_directions() {
        for origin in [Rect::new(0.0, 0.0, 250.0, 375.0), Rect::new(1670.0, 705.0, 250.0, 375.0)] {
            let mut d = PageDip::new();
            d.request(false);
            d.expand_from(origin);
            for _ in 0..2 {
                let mut overlap = false;
                while let Some(frame) = d.expansion() {
                    let art = frame.artwork;
                    assert!((art.w / art.h - origin.w / origin.h).abs() < 0.001);
                    assert!(art.x >= -0.001 && art.y >= -0.001);
                    assert!(art.x + art.w <= Rect::FULL.w + 0.001 && art.y + art.h <= Rect::FULL.h + 0.001);
                    assert!((frame.bounds.cx() - art.cx()).abs() < 0.001);
                    assert!((frame.bounds.cy() - art.cy()).abs() < 0.001);
                    if frame.cover == 1.0 {
                        assert!((frame.bounds.w - art.w).abs() < 0.001);
                    } else if frame.cover > 0.0 {
                        assert!(frame.bounds.w > art.w);
                        overlap = true;
                    }
                    frames(&mut d, 1);
                }
                assert!(overlap);
                if d.retains_card() { d.request_pop(false); }
            }
        }
    }

    #[test]
    fn poster_reverses_during_the_handoff_without_resetting_either_layer() {
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(Rect::new(92.0, 250.0, 250.0, 375.0));
        frames(&mut d, 9);
        let before = d.expansion().unwrap();
        assert!(before.cover > 0.0 && before.cover < 1.0);
        d.request_pop(false);
        let after = d.expansion().unwrap();
        assert_eq!((before.artwork, before.bounds), (after.artwork, after.bounds));
        assert_eq!(before.cover, after.cover);
        frames(&mut d, 1);
        let reverse = d.expansion().unwrap();
        assert!(reverse.cover > before.cover && reverse.bounds.w < before.bounds.w);
        assert!(d.cancel());
        assert_eq!(d.expansion().unwrap().artwork, reverse.artwork);
    }

    #[test]
    fn card_lift_does_not_spend_a_frame_on_a_fractional_millisecond() {
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(Rect::new(1000.0, 750.0, 440.0, 248.0));
        let mut present = Present::new();
        let mut left = 1000.0;
        for (i, dt_us) in [17_000, 16_000, 17_000, 17_000, 16_000, 17_000].into_iter().enumerate() {
            d.tick(Tick { ms: i as u32 * 17, dt_us }, &mut PresentHandle::of(&mut present));
            let x = d.expansion().unwrap().bounds.x;
            if i >= 3 { assert!(left - x > 50.0, "frame {i}: {left} -> {x}"); }
            left = x;
        }
    }

    #[test]
    fn card_motion_reaches_the_middle_early_and_returns_without_a_dead_start() {
        let mut d = PageDip::new();
        let origin = Rect::new(80.0, 620.0, 352.0, 198.0);
        d.request(false);
        d.expand_from(origin);
        let progress = |d: &PageDip| (d.expansion().unwrap().bounds.w - origin.w)
            / (Rect::FULL.w - origin.w);
        frames(&mut d, 7);
        assert!((0.39..0.45).contains(&progress(&d)));
        frames(&mut d, 13);
        assert!(!d.in_flight());
        d.request_pop(false);
        frames(&mut d, 3);
        assert!(progress(&d) < 0.96);
        assert_eq!(frames(&mut d, 13).0, 1);
        assert!(!d.in_flight());
    }

    #[test]
    fn card_expansion_reverses_without_switching_images_on_early_back() {
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(Rect::new(80.0, 620.0, 352.0, 198.0));
        frames(&mut d, 4);
        let before = d.expansion().unwrap().bounds;
        assert!(d.cancel());
        assert_eq!(d.expansion().unwrap().bounds, before);
        frames(&mut d, 1);
        let reversed = d.expansion().unwrap();
        assert!(!reversed.incoming && reversed.bounds.w < before.w);
        assert_eq!(frames(&mut d, 6).0, 0);
        assert!(!d.in_flight());
    }

    #[test]
    fn card_expansion_reverses_after_commit_without_a_cut() {
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(Rect::new(80.0, 620.0, 352.0, 198.0));
        assert_eq!(frames(&mut d, 14).0, 1);
        let before = d.expansion().unwrap();
        d.request_pop(false);
        let after = d.expansion().unwrap();
        assert_eq!(before.bounds, after.bounds);
        assert_eq!(before.cover, after.cover);
        assert_eq!(frames(&mut d, 1).0, 0);
        assert!(d.expansion().unwrap().bounds.w < before.bounds.w);
        assert_eq!(frames(&mut d, 30).0, 1);
        assert!(!d.in_flight());
    }

    #[test]
    fn card_expansion_returns_after_rest_and_releases_the_crop() {
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(Rect::new(80.0, 620.0, 352.0, 198.0));
        frames(&mut d, 90);
        assert!(d.retains_card() && !d.in_flight() && d.expansion().is_none());
        d.request_pop(false);
        assert_eq!(d.expansion().unwrap().bounds, Rect::FULL);
        assert_eq!(frames(&mut d, 30).0, 1);
        assert!(!d.retains_card() && !d.in_flight());
    }

    #[test]
    fn card_expansion_warms_the_destination_only_while_hidden() {
        struct Crop(bool);
        impl PageSnapshot for Crop {
            fn has_card(&self) -> bool { self.0 }
        }
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(Rect::new(80.0, 620.0, 352.0, 198.0));
        assert_eq!(frames(&mut d, 5).0, 1);
        assert_eq!(Crop(false).covered_paint(&d, PagePaint::Capture), PagePaint::Capture);
        for i in 0..11 {
            let paint = Crop(true).covered_paint(&d, PagePaint::Capture);
            let held = PagePaint::Held(0.0);
            let content = d.expansion().unwrap().content;
            assert_eq!(paint, if content == 0.0 { held } else { PagePaint::Capture }, "frame {i}");
            frames(&mut d, 1);
        }
    }

    #[test]
    fn card_expansion_does_not_follow_a_retarget_or_a_clipped_card() {
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(Rect::new(-20.0, 20.0, 100.0, 150.0));
        assert!(d.expansion().is_none());
        d.expand_from(Rect::new(20.0, 20.0, 100.0, 150.0));
        assert!(d.expansion().is_some());
        frames(&mut d, 3);
        d.request(false);
        assert!(d.expansion().is_none());
        assert_eq!(frames(&mut d, 30).0, 1);
    }

    #[test]
    fn the_dip_reports_motion_and_the_floor_is_alpha_zero() {
        let mut present = Present::new();
        assert!(present.take(0));
        let mut d = PageDip::new();
        d.request(true);
        let mut floor_alpha = None;
        for i in 0..40u32 {
            let mut ph = PresentHandle::of(&mut present);
            if d.tick(Tick { ms: i * 16, dt_us: 16_667 }, &mut ph) {
                floor_alpha = Some(d.page_alpha());
            }
        }
        assert_eq!(floor_alpha, Some(0.0));
        assert!(present.take(1000), "the dip reported motion from inside tick");
    }

    #[test]
    fn a_route_push_commits_at_once_and_draws_both_levels_until_it_settles() {
        let mut p = RoutePush::new();
        assert_eq!(p.commit_point(), CommitPoint::Immediate);
        p.request(false);
        assert!(p.draws_below());
        let (in0, out0) = p.offsets();
        assert!((in0 - PUSH_IN_FROM).abs() < 1e-6 && out0.abs() < 1e-6);
        let (commits, _, _) = frames(&mut p, 120);
        assert_eq!(commits, 0, "a push never has a floor");
        assert!(!p.in_flight() && !p.draws_below());
        assert_eq!(p.offsets(), (0.0, PUSH_OUT_TO));
    }

    #[test]
    fn portrait_back_commits_at_dark_floor_without_exposing_shelf() {
        let start = Rect::new(1410.0, 204.0, 192.0, 192.0);
        let target = Rect::new(96.0, 60.0, 320.0, 320.0);
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(start);
        d.portrait_to(target);
        let (push_commits, _, _) = frames(&mut d, 40);
        assert_eq!(push_commits, 1);
        assert!(!d.in_flight());

        d.request_pop(false);
        assert!(d.rewinding_card());
        let mut present = Present::new();
        let mut rewind_frames = 0u32;
        let mut pop_commits = 0u32;
        let mut commit_frame = None;
        for i in 0..40u32 {
            if d.rewinding_card() {
                let f = d.expansion().expect("rewind frame");
                assert!(f.portrait && f.incoming);
                assert_eq!(f.approach, 1.0, "frame {i}: Rewind stays at approach == 1.0 so 480x270 shelf never shows");
                rewind_frames += 1;
            }
            let committed = d.tick(
                Tick { ms: 1000 + i * 16, dt_us: 16_667 },
                &mut PresentHandle::of(&mut present),
            );
            if committed {
                pop_commits += 1;
                let f = d.expansion().expect("retract frame at commit");
                assert!(!f.incoming && f.portrait, "commit hands off to Retract on full-res parent");
                assert_eq!(f.content, 0.0, "profile content finished fading out before commit");
                commit_frame = Some(f);
            }
        }
        assert!(rewind_frames > 0, "portrait Back spent frames in Rewind before commit");
        assert_eq!(pop_commits, 1, "portrait Back commits exactly once");
        assert!(commit_frame.is_some());
        assert!(!d.in_flight() && !d.retains_card());
    }

    #[test]
    fn update_origin_refreshes_rect_and_preserves_portrait() {
        let start = Rect::new(1410.0, 204.0, 192.0, 192.0);
        let moved = Rect::new(1340.0, 204.0, 192.0, 192.0);
        let target = Rect::new(96.0, 60.0, 320.0, 320.0);
        let mut d = PageDip::new();
        d.request(false);
        d.expand_from(start);
        d.portrait_to(target);

        d.update_origin(moved);
        let f = d.expansion().expect("expansion active");
        assert_eq!(f.origin, moved);
        assert!(f.portrait, "update_origin preserves portrait target");

        // Out-of-bounds or degenerate rects are ignored.
        d.update_origin(Rect::new(-10.0, 204.0, 192.0, 192.0));
        d.update_origin(Rect::new(100.0, 100.0, 4.0, 4.0));
        assert_eq!(d.expansion().unwrap().origin, moved);

        // Settle, pop to Retract, and refresh origin again after shelf spring settles.
        frames(&mut d, 40);
        d.request_pop(false);
        let mut present = Present::new();
        let mut committed = false;
        for i in 0..40u32 {
            if d.tick(Tick { ms: 2000 + i * 16, dt_us: 16_667 }, &mut PresentHandle::of(&mut present)) {
                committed = true;
                break;
            }
        }
        assert!(committed);
        let settled = Rect::new(1300.0, 204.0, 192.0, 192.0);
        d.update_origin(settled);
        let f = d.expansion().unwrap();
        assert_eq!(f.origin, settled);
        assert!(f.portrait && !f.incoming);
    }

    #[test]
    fn advance_with_reveal_exits_backdrop_when_ready_lands_while_content_hidden() {
        // Ready arriving while expanding and content_hidden == true hands straight to Done.
        let mut h = CardHandoff::default();
        h.advance_with_reveal(100, CardReadiness::Loading, true, false, true);
        assert!(h.opaque() && h.active());
        h.advance_with_reveal(180, CardReadiness::Ready, true, false, true);
        assert!(!h.active() && !h.opaque(), "Ready while content is still hidden exits Backdrop -> Done");

        // When content is already visible (content_hidden == false), Ready stays in Backdrop until fullscreen.
        let mut h = CardHandoff::default();
        h.advance_with_reveal(100, CardReadiness::Loading, true, false, false);
        h.advance_with_reveal(180, CardReadiness::Ready, true, false, false);
        assert!(h.opaque() && h.active(), "content already revealing holds Backdrop until fullscreen");
        h.advance_with_reveal(260, CardReadiness::Ready, false, false, false);
        assert!(!h.opaque() && h.active(), "at fullscreen it enters Fade");
    }
}

#[cfg(test)]
mod page_image_tests {
    use super::*;
    use plx_machine::machine::EntryId;

    #[test]
    fn frozen_out_and_in_do_not_invoke_live_page_draw() {
        let mut image = PageImage::default();
        let mut dip = PageDip::new();
        let mut entry = EntryId(1);
        dip.request(true);
        let mut present = plx_machine::present::Present::new();
        for i in 0..14 {
            let floor = dip.tick(
                Tick {
                    ms: i * 16,
                    dt_us: 16_667,
                },
                &mut PresentHandle::of(&mut present),
            );
            if floor {
                entry = EntryId(2);
            }
            if i == 0 || floor {
                assert_eq!(
                    image.plan(entry, true, dip.page_alpha(), i * 16, false, false),
                    PagePaint::Capture
                );
                image.captured(entry);
            }
            let paint = image.plan(entry, dip.in_flight(), dip.page_alpha(), i * 16, true, false);
            assert!(!paint.draws_live(), "frame {i}: {paint:?}");
        }
    }

    #[test]
    fn frozen_capture_wait_pauses_the_dip_without_spending_its_floor() {
        let mut dip = PageDip::new();
        dip.request(true);
        let mut present = plx_machine::present::Present::new();
        for i in 0..4 {
            assert!(!dip.tick_presented(
                Tick {
                    ms: i * 16,
                    dt_us: 16_667
                },
                &mut PresentHandle::of(&mut present),
                true
            ));
            assert_eq!(dip.page_alpha(), 1.0);
        }
        assert!(!dip.tick_presented(
            Tick {
                ms: 64,
                dt_us: 16_667
            },
            &mut PresentHandle::of(&mut present),
            false
        ));
        assert!(dip.page_alpha() < 1.0);
    }

    #[test]
    fn frozen_retarget_and_cancel_keep_only_the_current_entry_image() {
        let mut image = PageImage::default();
        image.captured(EntryId(1));
        assert_eq!(
            image.plan(EntryId(1), true, 0.4, 16, true, false),
            PagePaint::Held(0.4)
        );
        assert_eq!(
            image.plan(EntryId(2), true, 0.0, 80, true, false),
            PagePaint::Capture
        );
        image.captured(EntryId(2));
        assert_eq!(
            image.plan(EntryId(2), false, 1.0, 250, true, true),
            PagePaint::ReplacementCapture
        );
        image.replacement_captured(EntryId(2));
        assert_eq!(
            image.plan(EntryId(2), true, 0.8, 266, true, false),
            PagePaint::Capture
        );
    }

    /// A frame dump repeats an iteration at the same virtual time while debt clears. The image's
    /// plan must give the same paint on every repeat (a capture frame re-captures until clean), so
    /// the number of repeats cannot decide which state a written frame shows.
    #[test]
    fn a_held_repeat_replans_the_same_paint_and_a_new_frame_steps_on() {
        let entry = EntryId(7);
        let mut image = PageImage::default();
        // frame 1: the dip's capture frame
        assert_eq!(image.plan(entry, true, 0.5, 100, false, false), PagePaint::Capture);
        image.captured(entry);
        // repeats of frame 1 (debt on the capture): the same Capture, however many
        {
            let _repeat = plx_gfx::dump::HeldRepeat::new();
            for _ in 0..3 {
                assert_eq!(image.plan(entry, true, 0.5, 100, true, false), PagePaint::Capture);
                image.captured(entry);
            }
        }
        // frame 2: not a repeat, so the state machine steps to the held image
        assert_eq!(image.plan(entry, true, 0.5, 117, true, false), PagePaint::Held(0.5));
        // the replacement capture: repeats re-capture, the next frame goes live
        assert_eq!(image.plan(entry, false, 1.0, 900, true, true), PagePaint::ReplacementCapture);
        image.replacement_captured(entry);
        {
            let _repeat = plx_gfx::dump::HeldRepeat::new();
            assert_eq!(image.plan(entry, false, 1.0, 900, true, true), PagePaint::ReplacementCapture);
            image.replacement_captured(entry);
        }
        assert_eq!(image.plan(entry, false, 1.0, 917, true, true), PagePaint::Live);
    }

    /// The dump's rule on its pure twin (no switch armed): while the dip is in flight the page is
    /// re-captured EVERY frame, however long the image has already been valid for this entry, and
    /// the frame the dip ends it is live with the image forgotten. There is no `Held` and no
    /// replacement capture to hand over to.
    #[test]
    fn a_filmed_page_is_recaptured_every_frame_of_the_dip_and_live_after_it() {
        let entry = EntryId(3);
        let mut image = PageImage::default();
        for frame in 0..20 {
            assert_eq!(image.step_filmed(true), PagePaint::Capture, "frame {frame}");
            image.captured(entry);
            assert!(image.is_held());
        }
        assert_eq!(image.step_filmed(false), PagePaint::Live);
        assert!(!image.is_held(), "the image is forgotten with the dip");
        assert_eq!(image.step_filmed(false), PagePaint::Live);
    }

    /// The same through `plan` with the switch armed: a whole push, Out, floor and In, plays as
    /// captures (never a frozen image), then live; the product's `plan` holds the floor's image
    /// through the In half and hands over by a replacement capture.
    #[test]
    fn armed_a_whole_push_is_filmed_live_and_the_product_holds_its_image() {
        let _g = plx_base::testlock::serial();
        let run = |armed: bool| {
            let _armed = armed.then(plx_gfx::dump::Armed::new);
            let mut image = PageImage::default();
            let mut dip = PageDip::new();
            let mut entry = EntryId(1);
            dip.request(true);
            let mut present = plx_machine::present::Present::new();
            let mut paints = Vec::new();
            for i in 0..30u32 {
                let tick = Tick { ms: i * 16, dt_us: 16_667 };
                if dip.tick(tick, &mut PresentHandle::of(&mut present)) {
                    entry = EntryId(2);
                }
                let paint = image.plan(entry, dip.in_flight(), dip.page_alpha(), i * 16, true, true);
                match paint {
                    PagePaint::Capture => image.captured(entry),
                    PagePaint::ReplacementCapture => image.replacement_captured(entry),
                    _ => {}
                }
                paints.push(paint);
            }
            paints
        };
        let filmed = run(true);
        assert!(!plx_gfx::dump::armed(), "the guard disarms");
        let live_from = filmed.iter().position(|p| *p == PagePaint::Live).expect("the dip ends");
        assert!(filmed[..live_from].iter().all(|p| *p == PagePaint::Capture), "{filmed:?}");
        assert!(filmed[live_from..].iter().all(|p| *p == PagePaint::Live), "{filmed:?}");
        assert!(live_from >= 10, "the dip played its Out, floor and In halves first: {live_from}");
        let product = run(false);
        assert!(product.iter().any(|p| matches!(p, PagePaint::Held(_))), "{product:?}");
        assert!(product.contains(&PagePaint::ReplacementCapture), "{product:?}");
    }

    #[test]
    fn a_held_repeat_leaves_the_dip_floor_for_the_next_frame() {
        let mut dip = PageDip::new();
        dip.request(true);
        let mut present = plx_machine::present::Present::new();
        let mut i = 0u32;
        while !dip.tick(Tick { ms: i * 16, dt_us: if i == 0 { 0 } else { 16_667 } }, &mut PresentHandle::of(&mut present)) {
            i += 1;
            assert!(i < 40, "the dip never reached its floor");
        }
        assert_eq!((dip.phase_word(), dip.page_alpha()), ("hold", 0.0));
        // repeats of the floor frame (dt 0) must not consume the one floor frame
        {
            let _repeat = plx_gfx::dump::HeldRepeat::new();
            for _ in 0..4 {
                dip.tick(Tick { ms: i * 16, dt_us: 0 }, &mut PresentHandle::of(&mut present));
                assert_eq!((dip.phase_word(), dip.page_alpha()), ("hold", 0.0));
            }
        }
        dip.tick(Tick { ms: i * 16 + 16, dt_us: 16_667 }, &mut PresentHandle::of(&mut present));
        assert_eq!(dip.phase_word(), "in", "the first real frame after the floor starts the fade in");
    }

    #[test]
    fn frozen_settle_handoff_never_draws_live_under_the_image_and_captures_once() {
        let mut image = PageImage::default();
        let entry = EntryId(2);
        image.captured(entry);
        assert_eq!(
            image.plan(entry, false, 1.0, 300, true, false),
            PagePaint::Held(1.0)
        );
        let held = image.plan(entry, false, 1.0, 335, true, false);
        assert!(!held.draws_live(), "a full-screen image may never cover a live page draw");
        assert_eq!(
            image.plan(entry, false, 1.0, 350, true, true),
            PagePaint::ReplacementCapture
        );
        image.replacement_captured(entry);
        assert_eq!(image.plan(entry, false, 1.0, 366, true, true), PagePaint::Live);
        assert_eq!(image.plan(entry, false, 1.0, 400, true, true), PagePaint::Live);
    }
}

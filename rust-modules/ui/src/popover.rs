//! `Popover` — the ONE open/appear choreography the modal panels share (the track menu among them; the
//! player's Info card and Chapters strip are HUD sections of the page, not modal panels, and ride its appear
//! spring, `PopoverMotion` in `containers/modal.rs`, too): an OPEN flag + a critically-damped 0→1 appear spring driving a
//! fade + slide-into-place, with an optional full-screen scrim. Each panel used to hand-wire its
//! own `static OPEN + APPEAR` pair, so any motion change was a four-file edit.
//!
//! ## The host page is part of the choreography, and since 2026-09-02 it is part of THIS module
//!
//! **One exception: a menu that lets its page reflow** (`Screen::lets_host_reflow`, the Watchlist's
//! Sort & Filter menu). The page is then drawn live under the glass while its cards move
//! ([`host::set_reflow`]: none of the snapshot's doors run, nothing is captured per frame and
//! `page_epoch` stands still), the host is retaken once when they stop, and the old look
//! (copied on the last live frame) fades out over the new ground in [`host::CROSSFADE_S`]. The
//! rest of this document is the non-reflowing case.
//!
//! A modal stands on a page that is not moving, and on a tile-based GPU redrawing that page is the
//! whole cost of having the modal up. Measured on the television at commit `c75d50ae`: the detail
//! page under an open track panel presented every frame at `draw≈75 ms` — `loop=30` while paging —
//! against 60 fps and `worstframe≈29 ms` for the same page with no panel. The class bisect
//! (`/tmp/plxnative-drawmask`) priced it as fill and nothing else: `all` 17 ms (the compositor
//! floor), `glass` 50, `rect` 51, `grad` 50, `card` 73, `text` 75 — i.e. the page's own full-screen
//! ground, the modal scrim and the panel's glass each cost a vsync slot and they overlap.
//!
//! The profile menu had solved this for itself in 2026-08 with a private `gfx::FrameCache`, and no
//! other popover could reach it. [`host`] is that mechanism generalised, and the generalisation is
//! what makes it apply to panels the profile menu's shape could not: a popover drawn from INSIDE
//! its page (`about_panel` and `person_bio` did, at the tail of `detail::draw` / `person::draw`,
//! until phase 10 made both surfaces; `decision_alert` still does) cannot be served by "skip the
//! page and draw the panel after it". So the freeze is a REFUSAL at the renderer's one shared gate rather than a skipped call
//! tree: the page's draw still runs and still records its layout and hit rects, the fill is what
//! goes away, and each popover lifts the freeze around its own drawing with [`host::live`].
//!
//! What the mechanism guarantees, in the order the code establishes it:
//!
//! - **The snapshot is the UNDIMMED host page.** [`host::live`] captures on its first call of a
//!   frame, which is by construction the moment before the first popover draws anything — its
//!   scrim included. The scrim and the opener lift stay LIVE above the quad, which they must:
//!   the scrim ramps with the appear spring, and a lift baked into the snapshot would then be
//!   dimmed by the live scrim drawn over it, which is the exact bug the lift exists to fix.
//! - **A MENU's ground is glass on the frozen host (DS6), a sheet's ground never is glass, and
//!   neither reads the framebuffer.** [`crate::widgets::panel_ground`] draws `popover_glass` for a
//!   [`Ground::Menu`](crate::widgets::Ground): its body is a FROST of this snapshot ([`host::frost`]:
//!   one blur per snapshot, the frame's dim baked in) and its rim refracts the page this snapshot
//!   holds, so the snapshot must be the undimmed page (above); the frame's dim is applied to the rim's
//!   snapshot at composite. A glass with no frost yet wears the latched underlay field (the one the
//!   modal dim draws, `ui::underlay`) as its body instead. With no latched field it falls back to the
//!   sheet's ground — that same field sampled at the panel's own rect under the frost, which
//!   constrains nothing.
//! - **HOST DAMAGE refreshes the snapshot; the popover's OWN activity does not.** That distinction
//!   is typed by the owning `Present`: Page damage refreshes; Surface damage does not.
//!   [`own_motion`] / [`host::live`] / [`host::page_pass`] attribute only frame animation;
//!   [`host_refresh`] combines the captured page damage and page motion.
//! - **The opener's card is not in the snapshot at all.** A hold the app takes leaves the card
//!   springing from its press dip up to its pop beneath the item menu. The card sections leave the
//!   lifted element out of the page pass (`DrawFrame::lifted`) and the opener lift draws the
//!   one copy live above the snapshot at the press's own scale, so that spring is not page damage
//!   (`Press::tick` raises none while the lift owns the card) and the snapshot is taken ONCE: no
//!   frame on which the page, the snapshot and the lift disagree, and no capture per frame of the
//!   spring. The dispatcher re-takes it when the lifted element itself changes.
use crate::{theme, Painter, Rect, Spring};
// Lift policy is owned and canonically recorded by InputMachine; draws return local receipts.

/// Stiffness of the appear spring — the panels' shared open-motion constant, and the stiffness every
/// other fade-into-place in the UI matches (the tab capsules' alpha, [`crate::widgets::TabStrip`]).
/// `pub` for exactly that reason: a fade that is not a panel still belongs to the same family,
/// and re-typing 300 somewhere else is how two "shared" motions drift apart.
pub const K_APPEAR: f32 = 300.0;

// Modal authority lives in ModalStack. Popover owns only its local paint choreography;
// the GL host cache takes an explicit, immutable ModalPresentation for each frame.

/// Attribute the spring motion of a popover's own `update` to the POPOVER rather than to the page
/// it stands on — one line at the top of that `update`, held for the body.
///
/// This is [`plx_machine::motion::report::MotionScope`]: only frame-captured
/// animation is scoped here. Discrete page/surface damage is typed on the owned Present.
///
/// **The scope merges back** on drop, so a popover's motion still keeps the present gate awake —
/// this changes who the motion is ATTRIBUTED to, never whether it counts as motion.
#[must_use = "the scope is only open for this guard's lifetime"]
pub struct OwnMotion(
    #[allow(dead_code)] plx_machine::motion::report::MotionScope,

);

/// See [`OwnMotion`].
pub fn own_motion() -> OwnMotion {
    OwnMotion(
        plx_machine::motion::report::MotionScope::open(),

    )
}

/// **Does the host snapshot survive this frame?** Two questions about the PAGE, and only the page.
///
/// `page_dirty` — did it CHANGE: the owning `Present::page_damaged()` readout.
/// A typed Page landing beside Surface input is still seen, until an actual-swap
/// acknowledgement retires it. It refreshes whether panels are open or fading.
///
/// `page_moving` — is it MOVING: `app.rs`'s `underlay_moving` (Home, the Library and Search step
/// their springs inside a `scoped_motion`) OR'd with the gate's unscoped-motion bit. **That is a
/// reason to redraw only while every holder is FADING** (`fading_only`: dismissed, input back on
/// the page, the page free to scroll under the fade). With a panel OPEN the page cannot be driven,
/// and what still moves on it is decoration — a focused card's title marquee, the hero's slow
/// drift — which the frozen picture is MEANT to pause (the module doc's "a decoration on a page
/// the user cannot reach"). Read as a refresh reason, that decoration re-rendered Home under the
/// account menu on every frame: 25M GPU cycles and 26 fps on the set, 2026-09-04, against the
/// 11M and 50+ the freeze exists for. The one thing this leaves out is a page still SETTLING on
/// the frame a panel opens (the item menu over a grid whose focus spring has not landed): the
/// snapshot holds that frame and the page finishes its last few pixels when the panel lets go.
/// Accepted — it is the account menu's behaviour since the cache existed.
///
/// The release spring of a cancelled long hold is NOT such a reason: its card is the opener lift's
/// (drawn live above the snapshot at the press's own scale; the page pass leaves it out), so
/// `Press::tick` raises no page damage for it while a card section has taken it out of the page.
///
/// The panel's own motion and damage never reach either term: they are attributed at the source
/// (scoped frame motion and typed owned Page/Surface damage). Earlier shapes subtracted a merged per-frame
/// "own" bit from `dirty || moving`, and each had a case where the page's change was consumed
/// unseen (Codex review, three rounds, 2026-09-04).
pub fn host_refresh(fading_only: bool, page_dirty: bool, page_moving: bool) -> bool {
    page_dirty || (fading_only && page_moving)
}

/// The element a popover was opened FROM — where it is on screen.
///
/// A modal scrim is ONE full-screen quad, so it dims the whole page INCLUDING the card or chip the
/// menu is about; the dispatcher lifts that element back above the dim (`Dispatcher::lifted_opener`,
/// `Z::OPENER`), so the one thing the panel is talking about stays at full strength. What the panel
/// itself needs of it is the rect it is anchored beside, which only the screen that drew the element
/// knows (a shelf's scroll spring and the cell's own focus pop are invisible from here).
#[derive(Clone, Copy)]
pub struct Opener {
    /// The element's drawn rect in screen coords — what the panel is anchored beside. `None` when
    /// the host has no element to point at (the hero view has no card; a headless trigger opens the
    /// menu with nothing focused), which is a placement fallback and never an error.
    pub rect: Option<Rect>,
}

/// The two ways a popover panel can arrive; the ONE selector is [`Popover::morphing`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenStyle {
    /// The shared fade+slide on [`K_APPEAR`] — what every popover did before the morph existed.
    #[default]
    Appear,
    /// The glass opener's morph (`popover_morph`): the panel grows out of the opener's rect.
    Morph,
}

/// Air between a control and the anchored panel it opens: one `space` rung.
pub const PANEL_GAP: f32 = crate::theme::space::MD;
/// An anchored panel's keep-out from the screen edges, so one opened low on the page is still
/// whole. Per AXIS: `space::XL` 64 clears `MARGIN_Y` vertically and misses `MARGIN_X`
/// horizontally by 32px.
pub const PANEL_EDGE: f32 = crate::theme::space::XL;
pub const PANEL_EDGE_X: f32 = crate::consts::MARGIN_X;

/// A side of an anchor a panel can open on. `Below`/`Above` are the anchor's vertical neighbours;
/// `Start`/`End` its left and right in a left-to-right frame (the screen is never mirrored).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Below,
    Above,
    Start,
    End,
}

impl Side {
    /// The unit step from a panel on this side TO its anchor: where the panel's rise starts from
    /// (a panel above its opener rises up from below it, so its entry is displaced toward +y).
    pub const fn toward_opener(self) -> (f32, f32) {
        match self {
            Side::Above => (0.0, 1.0),
            Side::Below => (0.0, -1.0),
            Side::Start => (1.0, 0.0),
            Side::End => (-1.0, 0.0),
        }
    }
}

/// The order [`anchor_panel`] tries sides in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideOrder {
    /// The caller's own list, tried in order.
    Fixed(&'static [Side]),
    /// Toward the middle of `keep`: the vertical side facing it (`Above` for an anchor in the lower
    /// half), the other vertical side, then the horizontal side facing it (`Start` for an anchor in
    /// the right half), then the other.
    Facing,
}

/// Where a panel placed `Above`/`Below` starts across.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cross {
    /// The anchor's left edge, pulled inside `keep` (`under_or_above`'s rule).
    Leading,
    /// [`hang_x`]'s rule: the anchor's outer edge by screen half, pulled inside `keep`.
    Hang,
}

/// What a panel taller than every side's room does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    /// The LAST listed side, its top held at `keep`'s: the panel keeps its height and may cover a
    /// tall list's opener (`under_or_above`'s `.max(PANEL_EDGE)`).
    ClampTop,
    /// The vertical side with the most room, the height cut to that room: never over the opener.
    ClampToRoom,
}

/// How one caller wants its panel placed by [`anchor_panel`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub order: SideOrder,
    pub cross: Cross,
    pub overflow: Overflow,
    /// The frame the panel must stay inside.
    pub keep: Rect,
    /// The air between the anchor and the panel (a rung of the player's own, [`PLAYER_MENU_GAP`](crate::theme::layout::PLAYER_MENU_GAP),
    /// or [`PANEL_GAP`]): the caller's rule, so every placement of one menu agrees on it.
    pub gap: f32,
}

impl Placement {
    /// [`under_or_above`]'s: below, else above, from the control's left edge, inside the
    /// `PANEL_EDGE` frame.
    pub const UNDER_OR_ABOVE: Placement = Placement {
        order: SideOrder::Fixed(&[Side::Below, Side::Above]),
        cross: Cross::Leading,
        overflow: Overflow::ClampTop,
        keep: Rect::new(
            PANEL_EDGE_X,
            PANEL_EDGE,
            crate::consts::SCR_W - 2.0 * PANEL_EDGE_X,
            crate::consts::SCR_H - 2.0 * PANEL_EDGE,
        ),
        gap: PANEL_GAP,
    };

    /// [`under_or_above_fit`]'s: [`Self::UNDER_OR_ABOVE`]'s sides in its order, and a panel taller than the room either
    /// side takes the roomier one and is cut to it (the list scrolls inside), so it stays hung off its opener.
    pub const UNDER_OR_ABOVE_FIT: Placement = Placement { overflow: Overflow::ClampToRoom, ..Placement::UNDER_OR_ABOVE };

    /// The in-player menus' (Tracks, More): toward the centre, hung from the opener's outer edge,
    /// never over the opener, inside the safe frame.
    pub const PLAYER_MENU: Placement = Placement {
        order: SideOrder::Facing,
        cross: Cross::Hang,
        overflow: Overflow::ClampToRoom,
        keep: crate::consts::SAFE,
        gap: crate::theme::layout::PLAYER_MENU_GAP,
    };

    /// A panel with no opener, in the safe frame's top-right corner ([`corner_panel`]): below the
    /// corner point, hung from its right edge, the height cut to the room under it.
    pub const CORNER: Placement = Placement {
        order: SideOrder::Fixed(&[Side::Below]),
        cross: Cross::Hang,
        overflow: Overflow::ClampToRoom,
        keep: crate::consts::SAFE,
        gap: 0.0,
    };
}

/// **A panel that no control opened, in the safe frame's top-right corner** (Live TV's number entry,
/// SPEC-5: right 96, top 54): [`anchor_panel`] over a zero-size anchor at the corner, so the panel's
/// right edge is the frame's and its top is the frame's. `size` is the panel's own `(w, h)`; the side
/// is `Below`, so [`Popover::rise_offset`] settles it down into place.
pub fn corner_panel(w: f32, h: f32) -> Anchored {
    let keep = Placement::CORNER.keep;
    anchor_panel(Rect::new(keep.x + keep.w, keep.y, 0.0, 0.0), (w, h), h, Placement::CORNER)
}

/// [`anchor_panel`]'s answer: the panel's rect and the side of the anchor it took (which is where
/// its rise comes from, [`Popover::rise_offset`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchored {
    pub rect: Rect,
    pub side: Side,
}

/// **The one placer of a panel beside the control that opened it.** `size` is the panel's own
/// `(w, h)`; `need_h` is the height it must be able to show, which alone decides the SIDE (a menu
/// whose pages differ in height passes the tallest, so the side does not change between pages); the
/// height drawn is `size.1` cut to the chosen side's room only where `how.overflow` says so. `how.gap`
/// is the air between anchor and panel.
///
/// A side HOLDS the panel when, for `Above`/`Below`, the height between the anchor's edge plus
/// `gap` and `keep`'s edge reaches `need_h`; for `Start`/`End`, when the width likewise reaches
/// `size.0` (the panel is then centred on the anchor vertically, held inside `keep`). The first
/// side in `how.order` that holds it wins; if none does, `how.overflow` decides.
///
/// Pure: the same anchor and size always give the same rect, so a caller that keeps the anchor it
/// was opened with keeps its panel still.
pub fn anchor_panel(anchor: Rect, size: (f32, f32), need_h: f32, how: Placement) -> Anchored {
    let (w, h) = size;
    let gap = how.gap;
    let keep = how.keep;
    let (keep_r, keep_b) = (keep.x + keep.w, keep.y + keep.h);
    let (anchor_r, anchor_b) = (anchor.x + anchor.w, anchor.y + anchor.h);
    let room = |side: Side| match side {
        Side::Above => anchor.y - gap - keep.y,
        Side::Below => keep_b - (anchor_b + gap),
        Side::Start => anchor.x - gap - keep.x,
        Side::End => keep_r - (anchor_r + gap),
    };
    // written as the sum the original `under_or_above` compared, so a rect on the boundary falls
    // the same way
    let holds = |side: Side| match side {
        Side::Above => keep.y + need_h <= anchor.y - gap,
        Side::Below => anchor_b + gap + need_h <= keep_b,
        Side::Start => w <= room(Side::Start),
        Side::End => w <= room(Side::End),
    };
    let facing = [
        if anchor.cy() > keep.cy() { Side::Above } else { Side::Below },
        if anchor.cy() > keep.cy() { Side::Below } else { Side::Above },
        if anchor.cx() > keep.cx() { Side::Start } else { Side::End },
        if anchor.cx() > keep.cx() { Side::End } else { Side::Start },
    ];
    let order: &[Side] = match how.order {
        SideOrder::Fixed(list) => list,
        SideOrder::Facing => &facing,
    };
    let side = order.iter().copied().find(|&s| holds(s)).unwrap_or_else(|| match how.overflow {
        Overflow::ClampTop => order.last().copied().unwrap_or(Side::Below),
        Overflow::ClampToRoom => {
            let vertical = |s: Side| matches!(s, Side::Above | Side::Below);
            let any_vertical = order.iter().any(|&s| vertical(s));
            order
                .iter()
                .copied()
                .filter(|&s| !any_vertical || vertical(s))
                .reduce(|best, s| if room(s) > room(best) { s } else { best })
                .unwrap_or(Side::Below)
        }
    });
    let rect = match side {
        Side::Above | Side::Below => {
            let h = match how.overflow {
                Overflow::ClampTop => h,
                Overflow::ClampToRoom => h.min(room(side).max(0.0)),
            };
            let y = match (side, how.overflow) {
                (Side::Below, _) => anchor_b + gap,
                (_, Overflow::ClampTop) => (anchor.y - gap - h).max(keep.y),
                _ => anchor.y - gap - h,
            };
            let x = match how.cross {
                Cross::Leading => anchor.x.clamp(keep.x, (keep_r - w).max(keep.x)),
                Cross::Hang => hang_x(anchor, w, keep),
            };
            Rect::new(x, y, w, h)
        }
        Side::Start | Side::End => {
            let h = h.min(keep.h);
            let x = if side == Side::Start { anchor.x - gap - w } else { anchor_r + gap };
            let y = (anchor.cy() - h * 0.5).clamp(keep.y, (keep_b - h).max(keep.y));
            Rect::new(x.clamp(keep.x, (keep_r - w).max(keep.x)), y, w, h)
        }
    };
    Anchored { rect, side }
}

/// **A menu panel anchored to the control that opened it**: under the control when there is room, above it when there is
/// not. A list too tall for either side can end up over its opener here ([`Overflow::ClampTop`]); the Detail hosts use
/// [`under_or_above_fit`], which never does, and this has no production caller. Horizontally it hangs off the
/// control's left edge (the list and the label it came from share a margin), pulled inside the
/// screen's keep-out. Pure (anchor + measured size in, rect out). A call of [`anchor_panel`] with
/// [`Placement::UNDER_OR_ABOVE`], after the width and height clamps that are this caller's own.
pub fn under_or_above(a: Rect, content_w: f32, content_h: f32) -> Rect {
    use crate::consts::SCR_H;
    let width = content_w.clamp(crate::table::MENU_MIN_W, crate::table::MENU_MAX_W);
    let h = content_h.clamp(120.0, SCR_H - 2.0 * PANEL_EDGE);
    anchor_panel(a, (width, h), h, Placement::UNDER_OR_ABOVE).rect
}

/// [`under_or_above`] for a panel that may be taller than the room either side of its opener (a pushed page
/// with a long list, from a control low on the screen): the same sides in the same order, but when neither
/// holds the whole panel it takes the roomier side and is CUT to that room (the list scrolls inside), so it
/// stays hung off its opener instead of being clamped to the top of the screen and covering it.
pub fn under_or_above_fit(a: Rect, content_w: f32, content_h: f32) -> Rect {
    use crate::consts::SCR_H;
    let width = content_w.clamp(crate::table::MENU_MIN_W, crate::table::MENU_MAX_W);
    let h = content_h.clamp(120.0, SCR_H - 2.0 * PANEL_EDGE);
    anchor_panel(a, (width, h), h, Placement::UNDER_OR_ABOVE_FIT).rect
}

/// **Where a header menu's panel of width `w` starts across, hung from its opener `pill`** (the
/// focused pill, outset included): the panel's NEAR edge is the opener's OUTER edge, the edge it
/// morphs from, so the lit opener and the panel read as one object. The near edge is the one on
/// the side of the screen the opener sits on: a control in the right half (the Library's and the
/// Watchlist's Sort & Filter) hangs from its right edge, one in the left half (the "+N" libraries
/// list) from its left. The result is held inside `keep` (the safe frame) and never moves the
/// panel off the opener's edge otherwise: not by a screen's own text edge, not by a per-page offset.
pub fn hang_x(pill: Rect, w: f32, keep: Rect) -> f32 {
    let x = if pill.cx() > keep.cx() { pill.x + pill.w - w } else { pill.x };
    x.clamp(keep.x, (keep.x + keep.w - w).max(keep.x))
}

/// **Where a MORPHING header menu's panel goes: OVER its opener, as on iOS** (owner decision,
/// 2026-11-17). The panel's TOP edge is the opener's top edge and it hangs across by [`hang_x`]'s
/// rule (the near edge is the opener's outer edge), so the settled panel covers the opener: the
/// opener is consumed by the morph ([`crate::popover_morph`]) and the glass that replaces it is the
/// panel itself, not a slab hung 16 px below an empty slot. `size` is the panel's own `(w, h)`; it
/// is never narrower or shorter than the opener (a panel that did not cover it would leave the
/// consumed opener's corner showing), and it stays inside `keep`: a panel taller than the room
/// below the opener's top slides UP until its bottom edge is `keep`'s, rather than cutting rows
/// off. An opener that itself sits above `keep` (a tucked bar) is not chased: the panel keeps the
/// opener's top. ONE rule for every morphing menu (the Library's Sort & Filter and "+N" list, the
/// Watchlist's Sort & Filter, the profile menu); the item hold menu does not morph and does not
/// use it.
pub fn cover_opener(pill: Rect, size: (f32, f32), keep: Rect) -> Rect {
    let w = size.0.max(pill.w);
    let h = size.1.max(pill.h);
    let y = pill.y.min(keep.y + keep.h - h).max(keep.y.min(pill.y));
    Rect::new(hang_x(pill, w, keep), y, w, h)
}

/// **[`cover_opener`] that keeps clear of text above the opener** (owner report: the hero's panels
/// slid UP over the description): the panel's top stays at or below `clear_y` (the foot of what must
/// stay readable) whenever the whole panel fits between `clear_y` and the bottom of `keep`. When it
/// cannot, the answer is plain [`cover_opener`]'s (the panel still covers its opener and stays
/// inside `keep`); the caller does not choose between covering the text and cutting rows, the numbers
/// decide, and a panel that does not fit says so by overlapping.
pub fn cover_opener_clear(pill: Rect, size: (f32, f32), keep: Rect, clear_y: f32) -> Rect {
    let top = keep.y.max(clear_y);
    let below = Rect::new(keep.x, top, keep.w, (keep.y + keep.h - top).max(0.0));
    let r = cover_opener(pill, size, below);
    if r.y >= top - crate::consts::EDGE_TOL && r.y + r.h <= keep.y + keep.h + crate::consts::EDGE_TOL {
        r
    } else {
        cover_opener(pill, size, keep)
    }
}

impl Opener {
    /// No element at all: the panel falls back to its own placement and the scrim covers everything,
    /// which is exactly what every popover did before this existed.
    pub const NONE: Opener = Opener { rect: None };
}

/// Does this popover freeze the page it stands on into the shared [`host`] snapshot?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostPolicy {
    /// The page keeps drawing underneath. The right answer whenever the popover does not cover
    /// enough of it to matter, or whenever the host is not a page at all — the player route, where
    /// what is behind the panel is punch-through alpha to a hardware plane that GL cannot read.
    /// (The Settings family was listed here too, as "replaces its host with an opaque ground and so
    /// has nothing to cache" — since 2026-09-03 it caches its host like every other page popover,
    /// and once its ground is ready it skips the page pass altogether; see `settings.rs`.)
    Live,
    /// The page is drawn once into the shared snapshot and served from it, refreshed on host
    /// damage. See the module doc.
    Cached,
}

/// [`Popover::ground`]'s answer: where the ground goes, its alpha on the content painter, and its
/// shadow's factor on top of that.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MorphGround {
    pub(crate) rect: Rect,
    pub(crate) radius: f32,
    pub(crate) alpha: f32,
    pub(crate) shadow: f32,
    /// The glass's join while the morph runs (`GlassMorph::NONE` at rest); its clarity is 0 always.
    pub(crate) morph: plx_gfx::gfx::GlassMorph,
}

pub struct Popover {
    open: bool,
    /// [`dismiss`](Self::dismiss) ran and the appear spring is still on its way back to 0: the
    /// panel is no longer OPEN (input has returned to the page) but it is still VISIBLE.
    closing: bool,
    appear: Spring,
    /// See [`HostPolicy`]. Opt-in through [`Popover::caching_host`], so the set of popovers that
    /// freeze their page is a list a reviewer can read off the constructors.
    host: HostPolicy,

    /// How the panel arrives: the shared fade+slide, or the glass opener's morph.
    style: OpenStyle,
    /// The morph's springs; stepped only under [`OpenStyle::Morph`].
    morph: crate::popover_morph::Morph,
    /// The opener's rect the morph grows from ([`open_from`](Self::open_from)); `None` = the
    /// fade+scale fallback.
    from: Option<Rect>,
    /// The colour the opener's own focused face is drawn with, when it has a flat one
    /// ([`opener_fill`](Self::opener_fill)); a close's re-forming blob whitens toward it.
    opener_fill: Option<[f32; 4]>,
}
impl Popover {
    pub const fn new() -> Self {
        Popover {
            style: OpenStyle::Appear,
            morph: crate::popover_morph::Morph::new(),
            from: None,
            opener_fill: None,
            open: false,
            closing: false,
            appear: Spring::at(0.0),
            host: HostPolicy::Live,

        }
    }

    /// Freeze this popover's host page into the shared snapshot while it is open — see [`host`].
    ///
    /// Opt-IN rather than the default, and the default is the one that draws more, because the two
    /// failures are not comparable. A popover that could have frozen its page and does not costs
    /// frames; one that freezes a page it should not have shows a stale picture, and the classes
    /// where that is true are structural rather than a matter of taste (the player's overlays stand
    /// on a hardware video plane GL cannot read back at all). A `const fn` builder so the popovers
    /// stay `static`s with no initialiser to run.
    pub const fn caching_host(mut self) -> Self {
        self.host = HostPolicy::Cached;
        self
    }
    /// Arrive by the glass opener's MORPH ([`crate::popover_morph`]) instead of the shared
    /// fade+slide. Opt-in like [`caching_host`](Self::caching_host); the scrim still ramps on the
    /// appear spring, and every popover that does not call this is unchanged.
    pub const fn morphing(mut self) -> Self {
        self.style = OpenStyle::Morph;
        self
    }
    /// **The flat colour this MORPHING popover's opener wears when it is focused**, so the close's
    /// re-forming blob can whiten toward it ([`Frame::glass_morph`](crate::popover_morph::Frame::glass_morph),
    /// [`Merge::tint`](crate::popover_morph::Merge::tint)) and the hand-back to the opener's real
    /// face has no pop. The caller names it because it is the one that knows its opener: a header
    /// pill passes [`page_header::OPENER_FILL`](crate::page_header::OPENER_FILL), the very constant
    /// the lift paints the pill with. An opener with no flat fill of its own (the profile chip is a
    /// glass capsule) passes nothing, and the blob stays glass.
    pub const fn opener_fill(mut self, fill: [f32; 4]) -> Self {
        self.opener_fill = Some(fill);
        self
    }
    /// This popover's open style.
    pub const fn open_style(&self) -> OpenStyle {
        self.style
    }
    /// The morph's draw state for the opener rect `from` and the settled `panel` rect; `None` for
    /// a popover that is not [`morphing`](Self::morphing).
    ///
    /// `rad` is the panel's own corner radius: the morph ends on it.
    pub fn morph_frame(
        &self,
        from: Option<Rect>,
        panel: Rect,
        rad: f32,
    ) -> Option<crate::popover_morph::Frame> {
        (self.style == OpenStyle::Morph).then(|| self.morph.frame(from, panel, rad))
    }
    /// **How much of the opener is left while this popover's morph runs** (1 = whole, 0 = consumed
    /// by the glass), for the host's opener lift to paint it at: [`Frame::opener_alpha`](crate::popover_morph::Frame::opener_alpha).
    /// 1 for a popover that is not [`morphing`](Self::morphing) and for the fallback (no opener
    /// rect), which has nothing to consume.
    pub fn opener_alpha(&self) -> f32 {
        if self.style != OpenStyle::Morph || self.from.is_none() {
            return 1.0;
        }
        self.morph.frame(self.from, Rect::FULL, 0.0).opener_alpha
    }
    /// **Has this morphing popover handed its opener back?** Its close is over: it stands no longer
    /// ([`dismiss`](Self::dismiss) ran) and the droplet has drained into the opener, so the frame IS
    /// the closed one ([`Morph::closed_for`](crate::popover_morph::Morph::closed_for): no glass, no
    /// dim, the opener whole), which is also the moment [`update`](Self::update) lets the popover go.
    /// What a surface owning it answers `Screen::handed_back` with: the container retires the surface
    /// and the opener lift with it on this frame, instead of on the frame its own appear spring comes
    /// to rest (a Sheet's, about twice as long as the droplet's close) with the opener held on the
    /// lift's frozen ground the whole time. `false` for a popover that does not morph, and while it
    /// is open or its close is still draining.
    pub fn handed_back(&self) -> bool {
        self.style == OpenStyle::Morph
            && !self.open
            && (!self.closing || self.morph.closed_for(self.from.is_some()))
    }
    /// **The modal dim a surface owning this popover asks its container for** (`Screen::scrim`), at
    /// the role's peak `weight` (a `theme::underlay::DIM_*` row): the container's appear spring ramps
    /// it for every popover but a [`morphing`](Self::morphing) one, whose dim FOLLOWS the morph
    /// ([`Scrim::following`](crate::screen::Scrim::following), [`popover_morph::dim_at`](crate::popover_morph::dim_at)):
    /// in as the glass grows (by ~150 ms) and out as the slab drains (gone with the slab on the
    /// hand-back frame,
    /// `the_dim_follows_the_morph_for_a_morphing_menu_and_is_the_containers_for_any_other`), not in
    /// ~2 frames on the container's k 300 spring that is 73% at 150 ms and 14% at 200 ms on the way out.
    pub fn dim(&self, weight: f32) -> crate::screen::Scrim {
        let scrim = crate::screen::Scrim::dim(weight);
        if self.style == OpenStyle::Morph {
            scrim.following(self.morph.frame(None, Rect::FULL, 0.0).dim)
        } else {
            scrim
        }
    }
    /// [`Self::dim`] over the hardware video plane: neutral flat ink (`Scrim::over_video`) that
    /// follows the morph when [`morphing`](Self::morphing), never sampling the page.
    pub fn dim_over_video(&self, weight: f32) -> crate::screen::Scrim {
        let scrim = crate::screen::Scrim::over_video(weight);
        if self.style == OpenStyle::Morph {
            scrim.following(self.morph.frame(None, Rect::FULL, 0.0).dim)
        } else {
            scrim
        }
    }
    /// The opener's rect the morph grows from and lands back on: the one handed to
    /// [`open_from`](Self::open_from) / [`track_opener`](Self::track_opener), `None` before either.
    pub fn opener(&self) -> Option<Rect> {
        self.from
    }
    /// **Where the morph is on its one 0..1 progress** (0 = the opener's rect, 1 = the panel), `None`
    /// for a popover that is not [`morphing`](Self::morphing). The reading the overlay's scrim is
    /// compared with: the scrim and the morph begin and reverse on the same frame
    /// (`ModalStack`'s held tick, `ScreenEvent::Closing`).
    pub fn morph_progress(&self) -> Option<f32> {
        (self.style == OpenStyle::Morph).then(|| self.morph.frame(None, Rect::FULL, 0.0).progress)
    }
    /// [`open`](Self::open) for a [`morphing`](Self::morphing) popover whose opener has a measured
    /// rect: the panel grows out of `from` (the pill). Pass [`Opener::rect`]; `None` is the
    /// fade+scale fallback, which is what a plain `open` gives.
    pub fn open_from(&mut self, from: Option<Rect>) {
        self.open();
        self.from = from;
    }
    /// **Re-read the opener's rect while the popover is up**: a morphing popover whose opener MOVES
    /// (the profile chip rides the bar's tuck) starts and ends its morph on the opener's live drawn
    /// rect, not on the rect measured when it opened. The same rect the lit copy of the opener is
    /// drawn at, handed in before every draw.
    pub fn track_opener(&mut self, drawn: Rect) {
        self.from = Some(drawn);
    }
    /// Inform the morph of the panel's target rect so its adaptive damping scales down relative
    /// overshoot on larger menus while keeping smaller menus lively.
    pub fn set_morph_panel(&mut self, panel: Rect) {
        if self.style == OpenStyle::Morph {
            if let Some(from) = self.from {
                self.morph.set_span(from, panel);
            }
        }
    }
    /// (re)open: restart the fade+slide from 0.
    pub fn open(&mut self) {
        self.from = None;
        self.appear = Spring::at(0.0);
        self.morph.reset();
        self.closing = false;
        self.open = true;
        // Discard cached pixels only. Embedded alerts can change a composite without adding
        // a container entry; no phase, input ownership or host policy is published here.
        host::invalidate();
    }
    /// Close is an INSTANT hide — for a panel whose subject just went away (the item it was about
    /// was replaced under it) or a boot-time reset. An interactive BACK/OK wants [`dismiss`]: the
    /// appear choreography run in reverse, which every modal in the app shares for the same reason
    /// it shares the entry (`RISE`'s doc) — one panel leaving differently from its neighbour reads
    /// as a different kind of object. Settings' exit was the report (2026-09-02); it is the
    /// mechanism, not that one screen, that got the fade.
    pub fn close(&mut self) {
        self.release();

        self.closing = false;
        self.appear = Spring::at(0.0);
        self.morph.reset();
    }
    /// End this local choreography's open state; host policy belongs to ModalStack.
    ///
    /// **It drops only a GROUND-stage snapshot, never the page's.** A ground snapshot
    /// ([`host::ground_invalidate`]) is page + scrim + opener + this panel's own ground at FULL
    /// strength, so a fade drawn over it would keep showing the settled panel and it must be
    /// retaken from the live ground; only a `caching_host` popover reaches that stage
    /// (`decision_alert`). A PAGE snapshot is exactly what a fade-out wants to keep (the page under
    /// it has not changed, and the scrim and the lift are drawn live above it), and the glass
    /// menus' popovers hold none of their own. An unconditional `host::invalidate()` here made the
    /// close's first frame the one that redraws the page into the snapshot, re-sources the tab
    /// bar's blur and re-latches the dim field: 131% of a 60 Hz frame's GPU budget on the TV.
    /// Real page damage and page motion during the fade still re-take through
    /// [`host::begin_frame`]; the host cache's owner key treats the container's own dismissal the
    /// same way (`host::bind_owner`: a layer of ANY style that only starts closing drops only a ground
    /// stage and keeps the page snapshot), so the close's first frame is not the frame that re-takes
    /// the page either.
    fn release(&mut self) {
        self.open = false;
        host::ground_invalidate();
    }

    /// Step the appear spring inside an `idle::MotionScope`, so the panel's own motion is never
    /// read as the PAGE's — the distinction [`host_refresh`] rests on for a fading panel. Reports
    /// whether the spring moved.
    fn step_appear(&mut self, target: f32, dt: f32) -> bool {
        let scope = plx_machine::motion::report::MotionScope::open();
        self.appear.step(target, K_APPEAR, dt);
        if self.style == OpenStyle::Morph {
            self.morph.step(target > 0.5, dt);
        }
        scope.close()
    }
    /// Close with the appear choreography played backwards: the panel stops being OPEN this frame
    /// (keys go to the page again, its glass lifetime ends) and stays VISIBLE while `appear`
    /// springs back to 0 under [`update`](Self::update). A CACHING panel keeps its host frozen for
    /// the length of that fade and lets go at the end ([`Live`]'s doc,
    /// `a_cached_popover_holds_its_frozen_host_through_the_fade_and_releases_at_the_end`) — the
    /// page under a fading panel has not changed. Draw sites gate on
    /// [`visible`](Self::visible) so the fade is actually drawn; input sites keep gating on
    /// [`is_open`](Self::is_open). A no-op on a panel that is not open.
    pub fn dismiss(&mut self) {
        if !self.open {
            return;
        }
        self.release();
        self.closing = true;

        // The dismiss effect selects the first frame; update reports the exit spring.
    }
    pub fn is_open(&self) -> bool {
        self.open
    }
    /// Open, or still fading out after [`dismiss`](Self::dismiss). The gate for DRAWING a panel;
    /// never for taking its input.
    pub fn visible(&self) -> bool {
        self.open || self.closing
    }
    /// step the appear spring; no-op when closed.
    pub fn update(&mut self, dt: f32) {
        if self.open {
            self.step_appear(1.0, dt);
        } else if self.closing {
            self.step_appear(0.0, dt);
            // the same visual-arrival tolerance as `appear_settled`, at the other end
            if self.appear.pos <= 0.001 && (self.style != OpenStyle::Morph || self.morph.closed_for(self.from.is_some())) {
                self.closing = false;
                self.appear = Spring::at(0.0);
                self.morph.reset();

            }
        }
    }
    /// the appear fraction 0..1, for anything else keyed to the open motion.
    pub fn appear(&self) -> f32 {
        self.appear.pos.clamp(0.0, 1.0)
    }

    /// **Has the appear choreography finished ramping?** True once the fade+slide has visibly
    /// arrived — `pos` need not have decayed to the exact analytic rest [`Spring::step`] reports
    /// through `note_spring` (a fraction of a percent short of 1 is not a frame anybody can see),
    /// so this is a coarser, visual-arrival test rather than that motion-detector's own tolerance.
    ///
    /// Its callers: [`ground_done`](Self::ground_done), which captures the host's GROUND stage only
    /// once the ramp is over, and `DecisionAlert::settled`, which gates pointer hits on it.
    pub fn appear_settled(&self) -> bool {
        (self.style != OpenStyle::Morph || self.morph.settled()) && self.appear.pos >= 0.999
    }

    /// The panel painter without a full-screen scrim. Pair with [`scrim`](Self::scrim), for a
    /// caller that draws the dim as part of its host page — see that method for why one does.
    pub fn content_painter(&self, rise: f32, nav: crate::screen::NavPresentation) -> Painter {
        self.content_painter_on(Painter::root().alpha(nav.page_alpha), rise)
    }
    /// [`content_painter`](Self::content_painter) on `base` rather than a fresh root: a surface's
    /// own frame painter, so a held surface's walk (the text recorder) reaches it like any other.
    /// The caller supplies the route alpha on `base`; this method adds only the popover's appear.
    pub fn content_painter_on(&self, base: Painter, rise: f32) -> Painter {
        self.content_painter_from(base, rise, Side::Above)
    }
    /// [`content_painter_on`](Self::content_painter_on) with the rise coming from `side`'s opener
    /// ([`rise_offset`](Self::rise_offset)); the plain call is `Side::Above`, the vertical rise
    /// every panel had before a rise had a direction.
    pub fn content_painter_from(&self, base: Painter, rise: f32, side: Side) -> Painter {
        if self.style == OpenStyle::Morph {
            // The morph owns the panel's arrival, part by part: the ground (`panel`) and the rows
            // (`morph_rows`) each take their own alpha from the one morph clock (the header menus'
            // openers are the host's lift, which the morph CONSUMES: painted at `opener_alpha`). Nothing slides; `rise` is the appear style's. The CONTAINER's
            // appear is not on this painter either: the surface begins and ends as the opener,
            // which is not faded in or out.
            return base;
        }
        let a = self.appear();
        let p = base.alpha(a);
        if rise == 0.0 {
            return p;
        }
        let (dx, dy) = Self::rise_offset(side, rise, a);
        p.translate(dx, dy)
    }
    /// **Where a panel's entry slide has it at appear fraction `appear`**, for a panel on `side` of
    /// its opener: displaced `rise` px toward the opener and arriving at rest, so the panel grows
    /// away from the control it came from. `Side::Above` is the vertical rise every caller drew
    /// before a rise had a direction (a negative `rise` there is the drop-down it always was).
    pub fn rise_offset(side: Side, rise: f32, appear: f32) -> (f32, f32) {
        let (ux, uy) = side.toward_opener();
        let d = rise * (1.0 - appear);
        (ux * d, uy * d)
    }
    /// **The app's entry-slide distance** — how far a panel rises into place on open, in px, for
    /// [`painter`](Self::painter) and [`content_painter`](Self::content_painter).
    ///
    /// It is published here because this type owns the appear choreography and the value is a
    /// property of THAT, not of any one panel: every modal in the app is meant to arrive the same
    /// way, and a panel sliding a different distance from its neighbour reads as a different kind
    /// of object. `rise` stays a parameter rather than becoming this constant outright, because a
    /// panel anchored to the BOTTOM of the frame passes it negative to drop down instead.
    ///
    /// 20 is what *Also available* has always drawn. It is written down because the four alert panels
    /// arrived with 24 / 20 / 20 / 18 — each documented in its own file as "the shared entry
    /// distance", "matching every other popover in the app", "the shape every panel in the app
    /// appears with". Four files claiming to match each other, and no two of them agreeing, is the
    /// exact failure a token exists to prevent; it is the same disease as the four names the 32px
    /// corner shipped under.
    pub const RISE: f32 = 20.0;

    /// Draw the optional modal scrim (peak alpha `scrim_a`; 0 = none) and return the content
    /// painter: faded by the appear state and sliding from `rise` px below (+, rises up into
    /// place) or above (−, drops down) to its rest position. The scrim draws on its OWN root
    /// painter so the full-screen dim doesn't compound with the content fade.
    ///
    /// Both roots ride the supplied navigation page alpha, because a popover is drawn
    /// ON a page and a route change replaces the page: when the screen underneath dips to the app
    /// ground, a panel left sitting at full strength over it is the one thing on the panel that
    /// says the transition is not happening. It is one multiply into a cascade every primitive
    /// already goes through, and it is 1.0 whenever no route change is in flight — which is every
    /// frame of the in-player panels, since playback has no page transition.
    pub fn painter(&self, scrim_a: f32, rise: f32, nav: crate::screen::NavPresentation) -> Painter {
        self.scrim(scrim_a, nav);
        self.content_painter(rise, nav)
    }

    /// Draw the modal scrim ALONE, for a caller that needs it earlier in the frame than the panel.
    ///
    /// **A dynamic backdrop needs this.** The scrim sits between the page and the panel, so it is
    /// part of what the panel's glass looks through — and the capture path gets that for free, since
    /// it grabs framebuffer 0 after the scrim is already on it. The DIRECT path does not: it
    /// re-renders the page closure into a small target before any popover draws, so a panel served
    /// by it sampled an undimmed page and came out brighter than the dimmed surroundings it sat in.
    /// Drawing the scrim as part of the page closure puts it back on both paths, in one place, at
    /// the same point in draw order it always occupied.
    ///
    /// Pair with [`content_painter`](Self::content_painter), which is the same panel painter with
    /// the scrim left out — calling [`painter`](Self::painter) as well would dim twice.
    pub fn scrim(&self, scrim_a: f32, nav: crate::screen::NavPresentation) {
        if scrim_a > 0.0 {
            let dim = theme::scrim_black(scrim_a * self.appear() * nav.page_alpha);
            Painter::root().rect(Rect::FULL, 0.0, dim, dim, 0.0);
        }
    }

    /// Draw the panel's GROUND at `r` with corner `rad` through [`widgets::panel_ground`](crate::widgets::panel_ground)
    /// — the latched underlay field under the frost where `field` has one, the flat panel
    /// material where it does not — then report the ground done to [`host`].
    ///
    /// Call it as the FIRST thing drawn through the content painter: everything after it is the
    /// popover's moving foreground, which is what [`ground_done`](Self::ground_done) marks.
    ///
    /// **Not for the player's panels.** Behind those is punch-through alpha to the hardware video
    /// plane, which GL cannot read; they keep `p.rect(…, PANEL_TOP, PANEL_BOT, …)` on purpose.
    ///
    /// `ground` is the caller's explicit choice of material ([`widgets::Ground`](crate::widgets::Ground)):
    /// glass for a MENU, the pre-DS6 field ground for a sheet or an alert.
    pub fn panel(
        &self,
        p: Painter,
        r: Rect,
        rad: f32,
        field: Option<&crate::underlay::UnderlayField>,
        ground: crate::widgets::Ground,
    ) {
        if let Some(g) = self.ground(r, rad) {
            crate::widgets::panel_ground_shadowed(p.alpha(g.alpha), g.rect, r, g.radius, field, ground, g.shadow, g.morph);
        }
        self.ground_done();
    }

    /// Draw a MORPHING flat panel over the hardware video plane (`Host::Video`): same morphing
    /// rect, corner radius, and `ground_alpha` ramp as [`Self::panel`], painted as the flat
    /// `PANEL_TOP`/`PANEL_BOT` card (no glass blur or framebuffer readback over video).
    pub fn flat_panel(&self, p: Painter, r: Rect, rad: f32) {
        if let Some(g) = self.ground(r, rad) {
            p.alpha(g.alpha).rect(g.rect, g.radius, theme::PANEL_TOP, theme::PANEL_BOT, 0.0);
        }
    }

    /// Draw a MORPHING popover's rows through `draw`, in the shared choreography the board states:
    ///
    /// - the rows are **cut by the surface's round lens** ([`Frame::rect`](crate::popover_morph::Frame::rect)
    ///   and [`Frame::radius`](crate::popover_morph::Frame::radius), the glass's own shape, through the
    ///   shared [`ClipScope::open_rounded_in`](crate::screen::ClipScope::open_rounded_in)), so a label
    ///   the arc crosses is cut by the arc, as on iOS 26, and not by a straight edge. The scope nests
    ///   with a table's own rect clip: the table narrows the scissor and keeps the arc. Settled, no
    ///   scope is open and the rows are not cut at all (they are laid out inside the panel's corners);
    /// - they are **scaled uniformly about the panel anchor** ([`popover_morph::rows_anchor`](crate::popover_morph::rows_anchor))
    ///   from [`popover_morph::CONTENT_SCALE_FROM`](crate::popover_morph::CONTENT_SCALE_FROM) (0.94) to 1.0,
    ///   decoupled from the container's aspect ratio on both open and close;
    /// - they are drawn at [`Frame::content_alpha`](crate::popover_morph::Frame::content_alpha), which
    ///   is 0 until the glass has begun to widen (the third glass frame) and never above the glass's
    ///   own alpha, so a row is never the surface's only content. A frame on which they are invisible
    ///   does not draw them, except through the text recorder (a held surface's walk), which is
    ///   what makes their text resident before the first frame that shows them.
    ///
    /// `p` should come from [`content_painter`](Self::content_painter); `panel` and `rad` are the
    /// same arguments as [`panel`](Self::panel). Anything but an unsettled morph (the fade+slide,
    /// or a morph at rest) draws through `p` as it always did.
    pub fn morph_rows(&self, p: Painter, panel: Rect, rad: f32, draw: impl FnOnce(Painter)) {
        self.morph_focus_and_rows(p, panel, rad, None, |p, _| draw(p));
    }

    /// [`Self::morph_rows`] with continuous white focus-pill bridging: when the opener has a flat
    /// focused fill (`opener_fill`) and the table exposes a focused selection pill (`target_pill`),
    /// the white pill is drawn at full opacity inside the glass clip, morphing continuously from
    /// the opener button's rect and radius into the selected row's highlight pill and back, while
    /// passing its unzoomed vertical band to `draw` so row ink stays dark over the gliding pill.
    pub fn morph_focus_and_rows(
        &self,
        p: Painter,
        panel: Rect,
        rad: f32,
        target_pill: Option<crate::table::FocusPill>,
        draw: impl FnOnce(Painter, Option<crate::table::MorphPill>),
    ) {
        if self.style != OpenStyle::Morph || self.morph.settled() {
            return draw(p, None);
        }
        let f = self.morph.frame(self.from, panel, rad);
        let has_bridge = !p.records() && f.ground_alpha > 0.0 && self.from.is_some() && self.opener_fill.is_some() && target_pill.is_some();
        if !has_bridge && f.content_alpha <= 0.0 && !p.records() {
            return;
        }
        // opened on the UN-zoomed painter, in the glass's own screen px; the zoomed painter below maps
        // its own vertices into the same px, so the lens stays where the glass is
        let _clip = crate::screen::ClipScope::open_rounded_in(p, f.rect, f.radius);
        let zoom = crate::popover_morph::rows_zoom(self.from, panel, f.rows_scale);
        let pill_override = if let (Some(opener), Some(opener_fill), Some(target)) = (
            self.from.filter(|_| has_bridge),
            self.opener_fill,
            target_pill,
        ) {
            let zoomed_target = Rect::new(
                zoom.ox + (target.rect.x - zoom.ox) * zoom.s,
                zoom.oy + (target.rect.y - zoom.oy) * zoom.s,
                target.rect.w * zoom.s,
                target.rect.h * zoom.s,
            );
            let (focus_rect, focus_rad) = f.focus_pill(opener, zoomed_target, target.radius * zoom.s);
            let focus_color = theme::cross(opener_fill, target.fill, f.focus_color_t);
            let focus_alpha = 1.0 + (target.alpha - 1.0) * f.focus_color_t;
            p.alpha(focus_alpha).rrect(focus_rect, focus_rad, focus_rad, focus_color);
            let inv_s = if zoom.s.abs() > 1e-4 { 1.0 / zoom.s } else { 1.0 };
            let unzoomed_top = zoom.oy + (focus_rect.y - zoom.oy) * inv_s;
            let unzoomed_bot = zoom.oy + (focus_rect.y + focus_rect.h - zoom.oy) * inv_s;
            Some(crate::table::MorphPill {
                y_band: (unzoomed_top, unzoomed_bot),
                non_selected_alpha: f.other_rows_alpha,
                selected_only_ink: f.closing,
            })
        } else {
            None
        };
        if f.content_alpha > 0.0 || p.records() {
            draw(p.alpha(f.content_alpha).clipped(f.rect).zoomed(zoom), pill_override);
        }
    }

    /// What [`panel`](Self::panel) draws as the ground this frame, or `None` for nothing yet.
    /// Appear style, and a settled morph: the caller's `r`/`rad`, at full strength. A morph with
    /// an opener: the morphing rect and radius, the glass AND its shadow on the fill's
    /// share (one ramp on an open, the opener the host lifts fading as the glass detaches; a close's
    /// slab is whole glass until it has drained into the re-formed opener), joined to the opener's
    /// shape while the morph says so ([`MorphGround::morph`]); frosted on every frame, never clear. The
    /// fallback: the glass fades in on the fill's share, its shadow whole.
    pub(crate) fn ground(&self, r: Rect, rad: f32) -> Option<MorphGround> {
        if self.style != OpenStyle::Morph || self.morph.settled() {
            return Some(MorphGround { rect: r, radius: rad, alpha: 1.0, shadow: 1.0, morph: plx_gfx::gfx::GlassMorph::NONE });
        }
        let f = self.morph.frame(self.from, r, rad);
        if f.ground_alpha <= 0.0 {
            return None;
        }
        // ONE ramp for the glass and its shadow, the fill's share of the morph's progress: an
        // opening rect that has left the opener is never at full strength, so the first glass frame
        // is a soft edge over the opener (which fades over `OPENER_OUT_AT` = 52%, the glass over
        // `FILL_AT` = 18%) rather than an opaque slab. On close the frosted slab stays whole glass
        // while collapsing straight back into the opener (`popover_morph`).
        let (alpha, shadow) = if self.from.is_some() { (f.ground_alpha, f.ground_alpha) } else { (f.ground_alpha, 1.0) };
        Some(MorphGround { rect: f.rect, radius: f.radius, alpha, shadow, morph: f.glass_morph(self.opener_fill) })
    }

    /// The boundary between this popover's GROUND and its FOREGROUND, reported to [`host`].
    ///
    /// It hangs off [`panel`](Self::panel) rather than being a call every screen has to remember,
    /// because that method IS the boundary: everything after it is the moving part.
    ///
    /// Inert for a `Live` host: a popover that does not freeze its page has no ground stage, and
    /// the player's overlays must never reach one — behind them is punch-through alpha to a
    /// hardware plane, which GL cannot read back at all.
    fn ground_done(&self) {
        if self.host == HostPolicy::Cached {
            host::ground_drawn(self.appear_settled());
        }
    }

}

// Dropping local choreography owes no process-wide modal bookkeeping or render IO.

/// **The shared host snapshot** — one page-sized texture, one lifetime, every popover that asked
/// for it. See this module's own doc for the measurement and the design; this is the protocol.
///
/// Four calls, in this order, once per drawn frame:
///
/// 1. [`begin_frame`] — before anything on the route draws. Takes the page's damage count and
///    decides whether the snapshot still describes what is under the popover.
/// 2. [`page_pass`] — first thing inside the page-drawing closure, on BOTH passes (the visible one
///    and the direct blur source one). An RAII guard: it draws or arms as the snapshot allows, and
///    on drop takes the capture nobody else took.
/// 3. [`live`] — an RAII guard at the top of each popover's `draw` and `draw_scrim`.
/// 4. [`ground_drawn`] — `Popover::panel`, the moment the popover's own GROUND is down.
///
/// A popover drawn from inside its page (`decision_alert`; `about_panel` and `person_bio` were the
/// other two until phase 10) and one drawn after it (the container's surfaces) both work, and
/// neither the page nor `app.rs` has to know which is which.
///
/// ## The snapshot has TWO stages, and the second one is where the frames are
///
/// Freezing the page alone took the detail page under an open track panel from `draw≈75 ms` to
/// `draw≈58 ms` — real, and nowhere near a vsync slot. The class bisect on THAT build said why:
/// `drawmask=glass` 33 ms, `drawmask=rect` 33 ms. Two things left, ~25 ms each, and neither of them
/// is the page. They are the popover's own **full-screen modal scrim** (2 MP of SDF fill) and its
/// own **glass composite + frost** — redrawn on every presented frame, although once the appear
/// spring has settled NEITHER CHANGES. Only the popover's foreground does: the rows, the paged
/// body, the scroll rail.
///
/// So the snapshot grows to the whole composite below that foreground, and [`Held`] is which of the
/// two it holds:
///
/// - **[`Held::Page`]** — the undimmed host page, taken at the first [`live`] of a frame. Serves
///   the entry ramp (where the scrim really is changing, frame by frame) and the blur source pass.
/// - **[`Held::Ground`]** — page + scrim + the lifted [`Opener`](super::Opener) + the popover's own
///   ground, taken by [`ground_drawn`] on the first SETTLED frame. Serves every frame after that,
///   as one textured quad, with the freeze held right through the scrim and the panel ground and
///   lifted only for the foreground.
///
/// **One texture, re-taken, rather than two.** A second full-screen RGBA cache is 8.3 MB against a
/// `requiredMemory` budget two installs share, and it would buy nothing: the only thing that can
/// invalidate the ground is damage that invalidates the page too, at which point the page is
/// redrawn for real anyway.
///
/// The live-backdrop layer walk knows which z range the held image replaces. Sources below
/// that replacement are occluded; a source above it sees the frozen image without invalidating it.
pub mod host {
    use plx_machine::machine::EntryId;

    enum ShelfRestore {
        Waiting(u32),
        Fading(u32),
    }

    /// Target brightness of the heavily blurred opener poster behind a Detail page while its
    /// full-resolution backdrop is still loading. Shared by the transition compositor and live
    /// `DetailScreen::draw_backdrop` so handoff is pixel-identical.
    pub const OPENER_BLUR_DIM: f32 = 0.48;

    /// Build a heavily blurred low-resolution copy of `card` using a multi-step 2x GPU downsample
    /// pyramid (no full-screen Gaussian blur). Targets ~20 px wide while preserving the card's
    /// aspect ratio so `draw_cover` matches the sharp card's framing at every intermediate aspect
    /// ratio and keeps retained memory around ~2–3 KiB.
    fn build_card_blur(card: &plx_gfx::gfx::FrameCache, origin: crate::Rect) -> Option<plx_gfx::gfx::FrameCache> {
        let target_w = 20i32;
        let aspect = (origin.h / origin.w.max(1.0)).clamp(0.4, 2.5);
        let target_h = ((target_w as f32) * aspect).round().clamp(12.0, 48.0) as i32;
        let mut cur_w = (origin.w.round() as i32).max(target_w);
        let mut cur_h = (origin.h.round() as i32).max(target_h);
        let mut prev: Option<plx_gfx::gfx::FrameCache> = None;
        loop {
            let next_w = if cur_w > target_w * 2 { (cur_w / 2).max(target_w) } else { target_w };
            let next_h = if cur_h > target_h * 2 { (cur_h / 2).max(target_h) } else { target_h };
            let mut step = plx_gfx::gfx::FrameCache::new();
            let Some(target) = step.render_region([0, 0, next_w, next_h]) else {
                step.release();
                if let Some(mut p) = prev { p.release(); }
                return None;
            };
            let rect = crate::Rect::new(0.0, 0.0, next_w as f32, next_h as f32);
            match prev.as_ref() {
                Some(src) => { src.draw_cover(rect, 0.0, 1.0); }
                None => { card.draw_cover(rect, 0.0, 1.0); }
            }
            step.finish_region(target);
            if let Some(mut old) = prev { old.release(); }
            prev = Some(step);
            cur_w = next_w;
            cur_h = next_h;
            if cur_w == target_w && cur_h == target_h {
                return prev;
            }
        }
    }

    fn draw_detail_shade_in(p: crate::Painter, bounds: crate::Rect, strength: f32) {
        if strength <= 0.01 { return; }
        let shade = crate::landing_hero::detail_shade(strength, 1.0, 1.0, 0.0);
        let full = (bounds.x - crate::Rect::FULL.x).abs() < 0.5
            && (bounds.y - crate::Rect::FULL.y).abs() < 0.5
            && (bounds.w - crate::Rect::FULL.w).abs() < 0.5
            && (bounds.h - crate::Rect::FULL.h).abs() < 0.5;
        if !full { p.clip(bounds); }
        crate::widgets::scrim_layer(p, shade);
        if !full { p.clip_clear(); }
    }

    struct SavedOpener {
        parent: EntryId,
        card: (plx_gfx::gfx::FrameCache, crate::Rect),
        card_blur: Option<plx_gfx::gfx::FrameCache>,
        shelf: Option<plx_gfx::gfx::FrameCache>,
        portrait: bool,
        pinned: Vec<plx_machine::machine::PosterKey>,
    }

    /// Borrow the shared page texture. Retain the opener, its downsampled blur and a quarter-scale
    /// shelf across the page swap and return.
    #[derive(Default)]
    pub struct TransitionSnapshot {
        parent: Option<EntryId>,
        saved: Vec<SavedOpener>,
        restoring: Option<ShelfRestore>,
        card: Option<(plx_gfx::gfx::FrameCache, crate::Rect)>,
        card_blur: Option<plx_gfx::gfx::FrameCache>,
        portrait: bool,
        pinned: Vec<plx_machine::machine::PosterKey>,
        handoff: crate::containers::transition::CardHandoff,
        shelf: Option<plx_gfx::gfx::FrameCache>,
        target: Option<plx_base::surface::PageTarget>,
        /// Whether the currently held incoming `PageImage` was captured with live backdrop art.
        /// Latched on the first reveal frame (`content > 0`); when `false`, mid-reveal backdrop
        /// arrival stays deferred until live `DetailScreen` takes over so the held blurred snapshot
        /// never covers a newly-revealed sharp backdrop.
        captured_art: std::cell::Cell<Option<bool>>,
    }
    static TRANSITION_OWNS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    impl TransitionSnapshot {
        fn sync_pinned(&self) {
            let mut all = Vec::with_capacity(self.pinned.len() + self.saved.len());
            for &k in &self.pinned {
                if !all.contains(&k) { all.push(k); }
            }
            for s in &self.saved {
                for &k in &s.pinned {
                    if !all.contains(&k) { all.push(k); }
                }
            }
            crate::tex::set_pinned(&all);
        }

        fn blur_or_card(&self) -> Option<&plx_gfx::gfx::FrameCache> {
            self.card_blur.as_ref().or_else(|| self.card.as_ref().map(|(c, _)| c))
        }

        pub(crate) fn snapshot_uses_art(&self, content: f32, art: crate::tex::ArtTex) -> bool {
            if content <= 0.0 || content >= 1.0 {
                return art.id != 0;
            }
            let has_art = match self.captured_art.get() {
                Some(v) => v,
                None => {
                    let v = art.id != 0;
                    self.captured_art.set(Some(v));
                    v
                }
            };
            art.id != 0 && has_art
        }
    }

    impl crate::containers::transition::PageSnapshot for TransitionSnapshot {
        fn available(&self) -> bool {
            held() == Held::Nothing
                && cache(|c| c.render_available())
        }
        fn valid(&self) -> bool {
            TRANSITION_OWNS.load(Relaxed) && cache(|c| c.tex().is_some())
        }
        fn revision(&self) -> u64 { page_epoch() as u64 }
        fn resident_bytes(&self) -> usize {
            cache(|c| c.resident_bytes()) + self.card.as_ref().map_or(0, |(c, _)| c.resident_bytes())
                + self.card_blur.as_ref().map_or(0, |c| c.resident_bytes())
                + self.shelf.as_ref().map_or(0, |c| c.resident_bytes())
                + self.saved.iter().map(|s| s.card.0.resident_bytes()
                    + s.card_blur.as_ref().map_or(0, |c| c.resident_bytes())
                    + s.shelf.as_ref().map_or(0, |c| c.resident_bytes())).sum::<usize>()
        }
        fn begin(&mut self) -> bool {
            if !self.available() || crate::frame::backdrop::source_walk() { return false; }
            self.captured_art.set(None);
            // FBO refusal falls back to a live draw, not a synchronous framebuffer copy.
            self.target = cache(|c| c.render_into());
            TRANSITION_OWNS.store(self.target.is_some(), Relaxed);
            self.target.is_some()
        }
        fn finish(&mut self) {
            if let Some(target) = self.target.take() {
                cache(|c| c.finish_render(target));
                PAGE_EPOCH.fetch_add(1, Relaxed);
            }
        }
        fn draw(&self, alpha: f32, clear: bool) {
            if !self.valid() { return; }
            if clear {
                let c = crate::theme::CLEAR_RGB;
                plx_gfx::gfx::frame_clear(c.0, c.1, c.2);
            }
            cache(|c| c.draw_alpha(alpha));
        }
        fn has_card(&self) -> bool { self.card.is_some() }
        fn opener_blur(&self) -> Option<crate::containers::transition::OpenerBlur> {
            if self.portrait {
                return None;
            }
            let fc = self.blur_or_card()?;
            let tex = fc.tex()?;
            let region = fc.region();
            let (w, h) = (region[2] as f32, region[3] as f32);
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            Some(crate::containers::transition::OpenerBlur {
                tex,
                w,
                h,
                dim: OPENER_BLUR_DIM,
            })
        }
        fn select_opener(&mut self, parent: Option<EntryId>, retain: &dyn Fn(EntryId) -> bool) {
            let mut changed = false;
            self.saved.retain_mut(|s| {
                if retain(s.parent) { return true; }
                s.card.0.release();
                if let Some(blur) = &mut s.card_blur { blur.release(); }
                if let Some(shelf) = &mut s.shelf { shelf.release(); }
                changed = true;
                false
            });
            if self.parent == parent {
                if changed { self.sync_pinned(); }
                return;
            }
            if let Some(id) = self.parent.filter(|id| retain(*id)) {
                if let Some(card) = self.card.take() {
                    self.saved.push(SavedOpener {
                        parent: id,
                        card,
                        card_blur: self.card_blur.take(),
                        shelf: self.shelf.take(),
                        portrait: self.portrait,
                        pinned: std::mem::take(&mut self.pinned),
                    });
                }
            }
            self.discard_card();
            self.parent = parent;
            if let Some(i) = self.saved.iter().position(|s| Some(s.parent) == parent) {
                let saved = self.saved.swap_remove(i);
                self.card = Some(saved.card);
                self.card_blur = saved.card_blur;
                self.shelf = saved.shelf;
                self.portrait = saved.portrait;
                self.pinned = saved.pinned;
                self.handoff = crate::containers::transition::CardHandoff::Done;
            }
            self.sync_pinned();
        }
        fn restoring_shelf(&self) -> bool { self.restoring.is_some() }
        fn restore_shelf(&mut self, now: u32, ready: bool, retract: bool) {
            use crate::containers::transition::{dip_eased, DIP_IN_MS};
            let Some(shelf) = &self.shelf else { return };
            if retract {
                if !ready { self.restoring.get_or_insert(ShelfRestore::Waiting(now)); }
                return;
            }
            // Let the parent run normally underneath the saved row. Bound
            // the cover even when the server never answers.
            if let Some(ShelfRestore::Waiting(start)) = self.restoring {
                if ready || now.wrapping_sub(start) >= 750 {
                    self.restoring = Some(ShelfRestore::Fading(now));
                }
            }
            let opacity = match self.restoring {
                Some(ShelfRestore::Waiting(_)) => 1.0,
                Some(ShelfRestore::Fading(start)) => 1.0 - dip_eased(now.wrapping_sub(start) as f32 / DIP_IN_MS),
                None => return,
            };
            if opacity == 0.0 {
                self.discard_card();
                return;
            }
            shelf.draw_alpha(opacity);
            if let Some((card, rect)) = &self.card {
                let radius = if self.portrait { rect.w * 0.5 } else { crate::theme::CARD_RING_RAD };
                card.draw_cover(*rect, radius, opacity);
            }
            plx_machine::motion::report::note_motion();
        }
        fn discard_card(&mut self) {
            self.restoring = None;
            self.handoff = Default::default();
            self.portrait = false;
            self.captured_art.set(None);
            if let Some((mut card, _)) = self.card.take() { card.release(); }
            if let Some(mut blur) = self.card_blur.take() { blur.release(); }
            if let Some(mut shelf) = self.shelf.take() { shelf.release(); }
            if !self.pinned.is_empty() {
                self.pinned.clear();
                self.sync_pinned();
            }
        }
        fn handoff(&mut self) -> Option<&mut crate::containers::transition::CardHandoff> {
            Some(&mut self.handoff)
        }
        fn draw_waiting_card(&self, frame: Option<crate::containers::transition::Expansion>, now: u32, art: crate::tex::ArtTex) {
            use crate::{Env, Painter, Rect, View};
            use crate::widgets::Spinner;
            let Some((card, origin)) = &self.card else { return };
            let (bounds, radius, open) = crate::containers::transition::CardHandoff::window(frame);
            let cover = frame.map_or(0.0, |f| f.cover);
            let fallback = self.handoff.opacity(now);
            let (content, spinner) = self.handoff.layers(frame, now);
            let use_art = self.snapshot_uses_art(content, art);
            let c = crate::theme::CLEAR_RGB;
            plx_gfx::gfx::frame_clear(c.0, c.1, c.2);
            if let Some(shelf) = &self.shelf {
                let scale = frame.map_or(0.973, |f| f.shelf_scale);
                shelf.draw_cover(Rect::FULL.scaled(scale), 0.0, 0.46 * (1.0 - open));
            }
            let was = plx_gfx::gfx::set_page_frozen(false);
            let p = Painter::root();
            // Expand into a heavily blurred, intentionally darkened poster until the clean
            // backdrop arrives, with the final hero gradient layered immediately on top.
            if !use_art || fallback > 0.0 {
                let blur_alpha = 0.85 - (0.85 - OPENER_BLUR_DIM) * open;
                if let Some(blur) = self.blur_or_card() {
                    blur.draw_cover(bounds, radius, blur_alpha);
                }
            }
            if use_art && fallback < 1.0 && cover < 1.0 {
                let uv = bounds.cover_uv(art.w, art.h, crate::Crop::Centre);
                p.alpha(1.0 - fallback).tex_uv(art.id, uv, bounds, radius, crate::theme::TINT_WHITE);
            }
            if cover > 0.0 {
                card.draw_cover(bounds.contain(origin.w, origin.h), radius, cover);
            }
            draw_detail_shade_in(p, bounds, open);
            if content > 0.0 {
                cache(|c| c.draw_cover(bounds, radius, content));
            }
            plx_machine::motion::report::note_motion();
            if self.handoff.opaque() && frame.is_none() {
                crate::placeholder::note(p, crate::placeholder::Reason::DetailSpinner, "");
            }
            if spinner > 0.0 {
                Spinner::new(Rect::FULL.w * 0.5, Rect::FULL.h * 0.93, Spinner::R_PAGE)
                    .phase(now).draw(&Env::inert(), p.alpha(spinner));
            }
            plx_gfx::gfx::set_page_frozen(was);
        }
        fn composite(&mut self, alpha: f32, expansion: Option<crate::containers::transition::Expansion>, art: crate::tex::ArtTex) {
            let Some(frame) = expansion else {
                return self.draw(alpha, true);
            };
            if !frame.incoming {
                self.captured_art.set(None);
            }
            if !frame.incoming && self.card.is_none() {
                // Inset past the focus rim. Render just this footprint from the existing
                // page texture, without a framebuffer readback or a second screen walk.
                let r = frame.origin.inset(3.0);
                let mut card = plx_gfx::gfx::FrameCache::new();
                if let Some(target) = card.render_region([r.x as i32, r.y as i32, r.w as i32, r.h as i32]) {
                    cache(|c| c.draw_alpha(1.0));
                    card.finish_region(target);
                    self.card_blur = (!frame.portrait).then(|| build_card_blur(&card, frame.origin)).flatten();
                    self.portrait = frame.portrait;
                    self.pinned = crate::tex::focused_keys();
                    self.card = Some((card, frame.origin));
                    self.sync_pinned();
                    // Only the dimmed grid needs to survive the page texture swap.
                    // Downsample on the GPU, with no second layout or readback.
                    let small = [0, 0, 480, 270];
                    let mut shelf = plx_gfx::gfx::FrameCache::new();
                    if let Some(target) = shelf.render_region(small) {
                        let rect = crate::Rect::new(0.0, 0.0, small[2] as f32, small[3] as f32);
                        cache(|c| c.draw_cover(rect, 0.0, 1.0));
                        shelf.finish_region(target);
                        self.shelf = Some(shelf);
                    } else {
                        shelf.release();
                    }
                } else {
                    card.release();
                }
            }
            let Some((card, _)) = &self.card else { return self.draw(alpha, true) };
            let shelf_alpha = if self.shelf.is_some() { 0.46 } else { 0.0 };
            let shelf_bounds = crate::Rect::FULL.scaled(frame.shelf_scale);
            let c = crate::theme::CLEAR_RGB;
            plx_gfx::gfx::frame_clear(c.0, c.1, c.2);
            if frame.portrait {
                let dim = 1.0 - frame.approach;
                let opacity = dim * dim;
                if frame.incoming {
                    if let Some(shelf) = self.shelf.as_ref().filter(|_| opacity > 0.0) {
                        shelf.draw_alpha(opacity);
                    }
                    if frame.content > 0.0 { cache(|c| c.draw_alpha(frame.content)); }
                } else if opacity > 0.0 {
                    cache(|c| c.draw_alpha(opacity));
                }
                // Both the full page and its reduced shelf contain the old
                // headshot. Erase it under the lifted circle, including its
                // focus rim and shadow edge.
                if opacity > 0.0 && frame.approach > 0.0 {
                    let was = plx_gfx::gfx::set_page_frozen(false);
                    let slot = frame.origin.inset(-6.0);
                    let ground = crate::theme::SURFACE_APP;
                    crate::Painter::root().rect(slot, slot.w * 0.5, ground, ground, 0.0);
                    plx_gfx::gfx::set_page_frozen(was);
                }
                // Only yield the crop when the live-size photo is underneath.
                let blend = crate::containers::transition::dip_eased((frame.content - 0.70) / 0.30);
                card.draw_cover(frame.artwork, frame.radius, 1.0 - blend);
                return;
            }
            if frame.incoming {
                if let Some(shelf) = &self.shelf {
                    if alpha < 0.75 {
                        shelf.draw_cover(shelf_bounds, 0.0, shelf_alpha * (1.0 - alpha / 0.75));
                    }
                }
                if frame.cover < 1.0 {
                    // Match the page's full-bleed artwork (or heavily blurred opener while cold)
                    // with the final darkening gradient underneath the fading controls.
                    let content = if frame.content < 1.0 {
                        if self.snapshot_uses_art(frame.content, art) {
                            let uv = frame.bounds.cover_uv(art.w, art.h, crate::Crop::Centre);
                            let was = plx_gfx::gfx::set_page_frozen(false);
                            let p = crate::Painter::root();
                            p.tex_uv(art.id, uv, frame.bounds, frame.radius, crate::theme::TINT_WHITE);
                            draw_detail_shade_in(p, frame.bounds, frame.approach);
                            plx_gfx::gfx::set_page_frozen(was);
                        } else {
                            let blur_alpha = 0.85 - (0.85 - OPENER_BLUR_DIM) * frame.approach;
                            if let Some(blur) = self.blur_or_card() {
                                blur.draw_cover(frame.bounds, frame.radius, blur_alpha);
                            }
                            let was = plx_gfx::gfx::set_page_frozen(false);
                            draw_detail_shade_in(crate::Painter::root(), frame.bounds, frame.approach);
                            plx_gfx::gfx::set_page_frozen(was);
                        }
                        frame.content
                    } else { 1.0 };
                    if content > 0.0 {
                        cache(|c| c.draw_cover(frame.bounds, frame.radius, content));
                    }
                }
            } else {
                let opacity = shelf_alpha + (1.0 - shelf_alpha) * alpha;
                // At the swap the parent has only just re-entered. Its first
                // capture can still lack the hero texture. Continue the same
                // dim shelf used on the preceding frame until it brightens.
                if let Some(shelf) = self.shelf.as_ref().filter(|_| alpha == 0.0 || self.restoring.is_some()) {
                    shelf.draw_cover(shelf_bounds, 0.0, opacity);
                } else {
                    cache(|c| c.draw_cover(shelf_bounds, 0.0, opacity));
                }
            }
            if frame.cover > 0.0 {
                card.draw_cover(frame.artwork, frame.radius, frame.cover);
            }
        }
        fn release(&mut self) {
            self.target = None;
            self.captured_art.set(None);
            if TRANSITION_OWNS.swap(false, Relaxed) { invalidate(); }
        }
    }


    use std::sync::atomic::Ordering::Relaxed;

    #[cfg(not(any(test, feature = "test-support")))]
    use plx_gfx::gfx::FrameCache;
    #[cfg(any(test, feature = "test-support"))]
    use mock::FrameCache;

    /// What the one snapshot currently holds — see the module doc's two stages.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Held {
        /// Nothing usable: the next page draw is a real one.
        Nothing,
        /// The undimmed host page.
        Page,
        /// The host page, the scrim, the lifted opener and the popover's own ground.
        Ground(crate::frame::backdrop::Z),
    }

    thread_local! {
        /// The one snapshot. Render-thread only, like the `gfx` resource it holds.
        ///
        /// **One, shared, rather than one per popover**, and the memory is the smaller half of the
        /// argument: a full-screen RGBA texture is 8.3 MB on this panel and six of them would be a
        /// meaningful bite out of the app's `requiredMemory` budget. The larger half is that only one
        /// modal is ever up over one page, so a second cache could only ever hold a stale copy of a
        /// page some OTHER popover had already frozen — a second answer to a question with one answer.
        /// The snapshot represents one explicit prefix of the layer stack; nested live surfaces sit
        /// above that prefix rather than each owning a competing frozen picture of the page.
        ///
        /// All three cells are `thread_local!`: the texture names belong to the render thread's GL
        /// context. `FrameCache` has no destructor; [`TARGET`]'s `PageTarget` does (it rebinds the
        /// frame's framebuffer) but is `None` at every frame boundary, so it only drops mid-frame, on
        /// the GL thread.
        static CACHE: std::cell::RefCell<FrameCache> = const { std::cell::RefCell::new(FrameCache::new()) };
        // Texture cache key only: never read to answer logical modal questions.
        static CACHE_OWNER: std::cell::RefCell<Option<crate::containers::modal::ModalCacheKey>> = const { std::cell::RefCell::new(None) };

        /// Which stage [`CACHE`] holds.
        static HELD: std::cell::Cell<Held> = const { std::cell::Cell::new(Held::Nothing) };

        /// The page being drawn straight INTO [`CACHE`] this frame (`gfx::FrameCache::render_into`),
        /// opened by [`page_pass`] when it owes a capture and closed by [`capture_now`] at the
        /// instant the capture would otherwise have been copied. `None` on every other frame.
        static TARGET: std::cell::RefCell<Option<plx_base::surface::PageTarget>> =
            const { std::cell::RefCell::new(None) };
    }

    fn bind_owner(modal: &crate::containers::modal::ModalPresentation) {
        let key = modal.cache_key();
        let (changed, began_closing) = CACHE_OWNER.with_borrow(|old| match old {
            None => (true, false),
            Some(old) => (!old.same_snapshot(&key), old.began_closing(&key)),
        });
        if changed {
            // **A layer that only STARTED closing drops a GROUND-stage snapshot and keeps the
            // page's, whatever style it is.** A ground composite is the panel at full strength, which
            // the fade must not be drawn over; the page under a fading surface is the page it was
            // (the scrim and the lift are drawn live above its snapshot), and what changed under a
            // frozen host (it got no Tick) is the PAGE's to report: typed page damage and motion
            // re-take through [`begin_frame`] below, on this frame as on any other (Settings changing
            // Under posters under a covered Library is the Library's damage, raised at the head of its
            // `step`). A full `invalidate()` here made the close's first frame the one that redraws the
            // page into the snapshot, re-sources the tab bar's blur and re-latches the dim field: 131%
            // of a 60 Hz frame's GPU budget on the TV on a glass menu's BACK, and 14.9M GPU cycles
            // against an 11.2M budget on the account menu's (a Sheet).
            // A layer that came or went, another stack, or a snapshot a navigation transition owns is
            // not a dismissal: all of those drop everything.
            if began_closing && !TRANSITION_OWNS.load(Relaxed) {
                ground_invalidate();
            } else {
                invalidate();
                cache(|c| c.release_frost());
            }
            reset_reflow();
            TRANSITION_OWNS.store(false, Relaxed);
            CACHE_OWNER.set(Some(key));
        }
    }

    /// Run `f` on the one snapshot. The borrow lasts exactly the call, and `FrameCache`'s methods
    /// (GL calls, or the host stand-in's thread-local counters) never come back into this module.
    fn cache<R>(f: impl FnOnce(&mut FrameCache) -> R) -> R {
        CACHE.with_borrow_mut(f)
    }

    /// Is the ground already on this frame's framebuffer, either drawn live and captured or
    /// served from the cache? A popover reaches [`live`] twice (its scrim and its panel), and a
    /// dispatcher may enter more scopes afterwards. None may replay ground over the foreground.
    static GROUND_DRAWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Is a capture owed before the next popover draws? Set by [`page_pass`] when it finds no
    /// snapshot, cleared by whoever takes it.
    static CAPTURE_OWED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// The page is MOVING under a panel that is fading out, so [`host_refresh`](super::host_refresh)
    /// will drop whatever is captured this frame before anything draws from it. Set by
    /// [`begin_frame`], read by [`capture_now`]: a 1080p `glCopyTexSubImage2D` per frame that
    /// nothing ever reads was the larger half of the Settings exit fade (device-measured 2026-09-05:
    /// ~50 ms a frame with it, ~32 ms without, Home re-rendered live under the fade either way).
    static CAPTURE_POINTLESS: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Take the page snapshot off the framebuffer and HOLD it (`Held::Page`). The one place that
    /// pairs the copy with the stage, because the two were apart: [`PagePass`]'s drop captured
    /// without ever setting the stage, so a popover that draws its scrim without [`live`]
    /// (Settings, whose opaque ground needs no lift) re-rendered its host AND re-copied it on
    /// every ramp frame — 67 ms a frame on the entry fade, 33 ms once the copy is held.
    fn capture_now() -> bool {
        // The page went straight into the snapshot (`page_pass` redirected it): close that pass and
        // put the page on the frame from the texture. No copy, and no pointless-capture question —
        // the redirect is only ever opened when the capture is wanted.
        if let Some(target) = TARGET.take() {
            cache(|c| c.rendered(target));
            HELD.set(Held::Page);
            PAGE_EPOCH.fetch_add(1, Relaxed);
            return true;
        }
        if CAPTURE_POINTLESS.load(Relaxed) {
            return false;
        }
        if cache(|c| c.capture()) {
            HELD.set(Held::Page);
            PAGE_EPOCH.fetch_add(1, Relaxed);
            true
        } else {
            false
        }
    }

    /// Bumped by every successful [`capture_now`] — i.e. every time the one snapshot starts to
    /// describe a NEW undimmed host page. Only the `Held::Page` stage counts: the ground capture in
    /// [`ground_drawn`] contains the scrim, and nothing may ever key an undimmed reading off it.
    static PAGE_EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    /// **Which host page the snapshot holds**, as a number that changes exactly when it is re-taken.
    ///
    /// `containers::modal::ModalUnderlay` keys its field's latch on it: the dim a surface asks its
    /// host for inherits the host's own light, and that light has to be re-read when — and only
    /// when — the page under the surface has been re-captured. It reads it at the head of
    /// `ModalStack::draw_scrims`, which runs inside the frame's first [`live`], so a capture owed
    /// this frame has already been taken and counted by then.
    pub fn page_epoch() -> u32 {
        PAGE_EPOCH.load(Relaxed)
    }

    /// **The page snapshot's texture, while the snapshot IS the undimmed page** (`Held::Page`) —
    /// `None` in every other stage, the ground stage above all, whose quad has the scrim baked in.
    ///
    /// `containers::modal::ModalUnderlay` reduces its field from it: the field is asked for at the
    /// instant this snapshot is taken ([`page_epoch`]'s doc), so a second full-screen copy of the
    /// framebuffer for the field's own chain would be a copy of the same pixels.
    pub fn page_tex() -> Option<std::ffi::c_uint> {
        if held() != Held::Page {
            return None;
        }
        cache(|c| c.tex())
    }

    /// **A glass menu's FROST**: a retained blur of this page snapshot over the region of `panel` (the
    /// settled rect, authored px), as `(texture, region rect, epoch it was built from)`, and whether a
    /// (re)build is OWED. The texture lives in [`CACHE`] (`FrameCache::frost_read`), is built ONCE
    /// per snapshot at the head of a LATER frame than the ask ([`begin_frame`] -> `FrameCache::frost_build_owed`;
    /// the glass asks on the first frame it is drawn for, before its field has latched, so a morphing
    /// menu's frost is built at the head of the second frame and stands when the glass first draws)
    /// and is given back with the host. A stale one is served until its replacement lands (the
    /// Watchlist reflow's retake), so the face never changes density between two looks.
    pub fn frost(panel: [f32; 4]) -> (Option<(std::ffi::c_uint, [f32; 4], u32)>, bool) {
        let page = held() == Held::Page;
        let epoch = page_epoch();
        cache(|c| {
            if page {
                c.frost_want(panel);
            }
            (c.frost_read(), page && c.frost_possible() && !c.frost_fresh(epoch))
        })
    }

    /// Is the frost's baked body the one for `dim`, the dim a menu's glass is drawing under? See
    /// `FrameCache::frost_body_for`.
    pub fn frost_body_current(dim: Option<crate::frame::backdrop::Dim>) -> bool {
        cache(|c| c.frost_body_for(dim))
    }

    /// Does a frost stand whose body was baked for ANOTHER dim than `dim`, the one this frame's glass
    /// will draw under? The one place [`frost_body_current`]'s verdict is turned into "a frame is owed":
    /// `GlDims::dim_settled` asks it once the field has latched, and answers it with a wake. `false`
    /// when no frost can be drawn at all (a failed build or bake latches the frost off, and a body
    /// nothing will ever rebake is not a reason to present for ever).
    pub fn frost_body_stale(dim: Option<crate::frame::backdrop::Dim>) -> bool {
        cache(|c| c.frost_possible() && c.frost_read().is_some() && !c.frost_body_for(dim))
    }

    /// A host test stands a frost whose body was baked for `body`'s dim (`None` takes it down again).
    #[cfg(test)]
    pub fn mock_frost_body(body: Option<Option<crate::frame::backdrop::Dim>>) {
        mock::FROST_BODY.with(|b| b.set(body));
    }

    /// Hold off the GROUND stage for this frame. Set by `containers::modal::ModalUnderlay` while its
    /// field is still being read off the GPU: the ground quad bakes the dim in, so a ground taken
    /// now would keep the dim of the field BEFORE the read lands for as long as the panel stays
    /// up. Re-armed every frame by the underlay and cleared by [`begin_frame`], so it cannot outlive
    /// the stack that set it.
    static GROUND_DEFERRED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// See [`GROUND_DEFERRED`].
    pub fn defer_ground(defer: bool) {
        if plx_gfx::gfx::blur_source_pass() { return; }
        GROUND_DEFERRED.store(defer, Relaxed);
    }

    /// **Reflow mode: the page moves under a glass menu that lets it** (the Watchlist's Sort & Filter
    /// menu, [`Screen::lets_host_reflow`](crate::screen::Screen::lets_host_reflow)). The held
    /// snapshot would show the page as it was, so while the cards reflow the page is drawn LIVE
    /// under the menu and none of the snapshot's doors run: no refresh on page damage
    /// ([`begin_frame`]), no frozen quad or capture redirect ([`page_pass`]), no ground quad
    /// ([`live`]), no ground capture ([`ground_drawn`]). The stale `HELD`/`CACHE` are left alone,
    /// so [`page_epoch`], [`page_tex`] and the dim field's latch keep their open-time values and
    /// nothing is captured per frame. When the reflow ends, ONE [`invalidate`] makes the next frame
    /// take the page (epoch + 1, the field is read again) and then the ground, once.
    static REFLOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// The reflow ended: `1` the next drawn frame is its EXIT frame (still drawn live, with the
    /// old look; it takes the copy the crossfade fades away from), `2` that frame is being drawn,
    /// `0` neither. [`begin_frame`] moves it on and, after the exit frame, makes the ONE invalidate.
    static REFLOW_EXIT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

    /// Seconds the old look takes to give way to the new ground.
    pub const CROSSFADE_S: f32 = 0.15;

    /// The retained copy of the old look is there to fade (its slot in [`CACHE`] holds it), and how
    /// far the fade has got: `f32` bits of `b`, 0 (all old) to 1 (all new, the copy is released).
    static FADE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static FADE_B: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    /// The page is being drawn live under the surface this frame (a reflow, or its exit frame).
    fn reflow_draws() -> bool {
        REFLOW.load(Relaxed) || REFLOW_EXIT.load(Relaxed) != 0
    }

    /// The host is following a reflowing page ([`set_reflow`]).
    pub fn reflowing() -> bool {
        reflow_draws()
    }

    /// How far the crossfade from the old look to the new ground has got, 0 to 1; `None` when no
    /// old look is kept.
    pub fn crossfade() -> Option<f32> {
        FADE_ON.load(Relaxed).then(|| f32::from_bits(FADE_B.load(Relaxed)))
    }

    /// The app's statement, once per frame after the screens have ticked, of whether the page is
    /// reflowing under a surface that lets it (`Dispatcher::host_reflow`), and the frame's `dt`
    /// in seconds. The reflow's end is the host's one recapture; the crossfade of the old look
    /// into the new ground runs on `dt`, never a wall clock.
    pub fn set_reflow(on: bool, dt: f32) {
        if FADE_ON.load(Relaxed) && matches!(held(), Held::Ground(_)) {
            // the new ground exists: the old look gives way to it
            let b = (f32::from_bits(FADE_B.load(Relaxed)) + dt / CROSSFADE_S).min(1.0);
            FADE_B.store(b.to_bits(), Relaxed);
            if b >= 1.0 {
                end_fade();
            }
        }
        if on {
            if !REFLOW.swap(true, Relaxed) {
                // reflowing again before the last fade ended: that fade is moot
                REFLOW_EXIT.store(0, Relaxed);
                end_fade();
            }
        } else if REFLOW.swap(false, Relaxed) {
            REFLOW_EXIT.store(1, Relaxed);
        }
    }

    /// Forget reflow mode and any old look kept (the last surface went, or the app is torn down).
    pub fn reset_reflow() {
        REFLOW.store(false, Relaxed);
        REFLOW_EXIT.store(0, Relaxed);
        end_fade();
    }

    fn end_fade() {
        FADE_ON.store(false, Relaxed);
        FADE_B.store(0, Relaxed);
        cache(|c| c.release_prev());
    }

    /// Draw the old look over what is on the frame, at `1 - b`: the crossfade's one extra quad.
    /// Held to the visible pass; asks for the next frame while it runs.
    fn overlay_prev() {
        if !FADE_ON.load(Relaxed)
            || plx_gfx::gfx::blur_source_pass()
            || crate::frame::backdrop::discovering()
        {
            return;
        }
        let b = f32::from_bits(FADE_B.load(Relaxed));
        if cache(|c| c.draw_prev(1.0 - b)) {
            let _motion = plx_machine::motion::report::MotionScope::open();
            plx_machine::motion::report::note_motion();
        }
    }



    /// How many times [`invalidate`] ran on this thread (host-test stand-in cache only).
    #[cfg(test)]
    pub fn invalidations() -> u32 {
        mock::INVALIDATIONS.with(|c| c.get())
    }

    /// Throw the snapshot away; the next page pass will draw the real page and take a new one.
    pub fn invalidate() {
        cache(|c| c.invalidate());
        HELD.set(Held::Nothing);
    }

    /// Drop only the GROUND stage, keeping a page snapshot if there is one.
    ///
    /// Called when the popover's own ground is about to look different but the page under it has
    /// not moved: a blur source pass is running (the frost is being remade from a fresh sample), or
    /// `gfx::blur_invalidate` has decided the blur chain must be retaken. Without it the ground quad
    /// would keep showing the frost the panel had when it settled, which is invisible on a still
    /// page and wrong the moment anything re-blurs.
    pub fn ground_invalidate() {
        if matches!(HELD.get(), Held::Ground(_)) {
            cache(|c| c.invalidate());
            HELD.set(Held::Nothing);
        }
    }

    /// [`plx_gfx::gfx::blur_invalidate`] **plus** the popover's GROUND stage — what every caller outside
    /// `gfx` means by "retake the blur".
    ///
    /// A popover's ground snapshot contains that popover's frost, composited from the very snapshot
    /// `gfx::blur_invalidate` drops. Keeping it would serve the old frost as a picture, on a still
    /// page, with nothing to show that it had stopped following the blur. (The PAGE stage is
    /// untouched — it is below all of this and cannot have changed.) `gfx` cannot reach the host's
    /// cache — it sits below `ui` — so it drops its own snapshot and this drops the ground, in that
    /// order, which is the order `gfx::blur_invalidate` itself used to run them in.
    pub fn blur_invalidate() {
        plx_gfx::gfx::blur_invalidate();
        ground_invalidate();
    }

    fn held() -> Held {
        HELD.get()
    }

    /// Z of the last layer included in the held full-canvas image. A source below this
    /// replacement is occluded; a source above it must retain this exact frozen composite.
    pub fn held_ceiling() -> Option<crate::frame::backdrop::Z> {
        use crate::frame::backdrop::Z;
        match held() {
            Held::Nothing => None,
            Held::Page => Some(Z(Z::DIM.0 - 1)),
            Held::Ground(z) => Some(z),
        }
    }

    fn draw_held() -> bool {
        // The cached quad is a layer too. It cannot bypass the source walk's explicit ceiling.
        let _layer=held_ceiling().map(|z|crate::frame::backdrop::layer(z,false));
        cache(|c| c.draw())
    }

    fn freezes_current_layer() -> bool {
        held_ceiling().is_some_and(|end|
            crate::frame::backdrop::current_layer().is_none_or(|current|current<end))
    }

    fn hold_ground() {
        let ceiling=crate::frame::backdrop::current_layer()
            .unwrap_or(crate::frame::backdrop::Z::surface(0));
        HELD.set(Held::Ground(ceiling));
        // The copy did not remove the ground from the visible framebuffer. Repainting it at
        // the next surface would erase foreground that has since been drawn above it.
        GROUND_DRAWN.store(true,Relaxed);
    }

    /// The head of EVERY frame, whatever the route: forget the modal dims the last frame drew.
    /// [`begin_frame`] cannot carry this alone, because the player and a preview-bound page never
    /// call it (a hardware plane has no host to snapshot), so a stale count would survive into the
    /// first popover frame after them. `app/run.rs` calls this at the top of each iteration.
    pub fn clear_dims() {
        crate::popover_glass::clear_dims();
    }

    /// Open the frame from the owning Present's typed page damage and captured page motion.
    ///
    /// The host-damage test is route-agnostic: Surface effects never enter the page readout.
    /// Once every holder is fading, page motion is also a refresh reason. The caller supplies
    /// both facts; this cache neither consumes a global generation nor assigns provenance.
    ///
    /// **Ramping open is deliberately NOT a reason to re-capture**: the SCRIM over the page is still
    /// darkening, but the scrim is drawn live above this snapshot rather than into it. The page
    /// itself is not moving.
    pub fn begin_frame(modal: &crate::containers::modal::ModalPresentation, dt: f32, page_moving: bool, typed_page_damage: bool) {
        bind_owner(modal);
        set_reflow(modal.reflow, dt);
        // The page redirect ([`TARGET`]) is opened and closed inside one frame (`page_pass` opens
        // it, `PagePass::drop` closes it through `capture_now`), so none can be open as a frame
        // opens. The destructor of a `PageTarget` rebinds the framebuffer, which is only safe on
        // the frame's own GL thread in mid-frame; a leaked one would drop wherever the thread-local
        // is torn down.
        debug_assert!(TARGET.with_borrow(Option::is_none), "a page redirect survived the frame boundary");
        // A new frame has drawn no modal dim yet (`popover_glass` applies the frame's dims to its
        // frozen pictures). `app/run.rs` already cleared it at the head of the iteration through
        // [`clear_dims`], which the player and preview routes need because they never get here;
        // this clears it again for any other caller that opens a popover frame.
        crate::popover_glass::clear_dims();
        // §9: there is no host to snapshot on a video-plane frame — what is behind these panels is
        // a hardware plane GL cannot read back, so a capture is a photograph of the punch-through
        // hole. The player path already did not call this (`app/run.rs`'s player branch says so);
        // this is the same rule stated where it can be BROKEN rather than where it happens to be
        // obeyed, and keyed on the plane being bound rather than on the route.
        if plx_gfx::gfx::video_plane_refuses("popover::host::begin_frame") {
            return;
        }
        // This frame's page verdict — the scoped one app.rs threads in (Home, the Library, Search,
        // the press dip) OR'd with the unscoped one (Detail updates outside `scoped_motion` and
        // reports through `idle::page_moving`) — is the host cache's business and nothing else's;
        // `moving` below is where it is taken. It used to be PUBLISHED here as well, for
        // `gfx::page_wash_dither` to read, until 2026-09-19 proved a page-wide verdict is the wrong
        // question for a wash: the wash's own dissolve is in it. (That function is gone too: every
        // wash with a gradient dithers on every frame now — `gfx::draw_ambient`.)
        // Taken every drawn frame, holder or not, so the count never carries over into the first
        // frame of the next panel to open.
        // Only the owning Present can classify page damage. No ambient generations.
        let page_dirty = typed_page_damage;
        CAPTURE_OWED.store(false, Relaxed);
        GROUND_DRAWN.store(false, Relaxed);
        GROUND_DEFERRED.store(false, Relaxed);
        if !modal.read.host_cached {
            reset_reflow();
            cache(|c| c.release_frost());
            if !TRANSITION_OWNS.load(Relaxed) { invalidate(); }
            return;
        }
        match REFLOW_EXIT.load(Relaxed) {
            1 => REFLOW_EXIT.store(2, Relaxed),
            2 => {
                // the exit frame is drawn: take the page and the ground again, ONCE, and fade the
                // old look (copied on the exit frame) into them
                REFLOW_EXIT.store(0, Relaxed);
                if cache(|c| c.has_prev()) {
                    FADE_B.store(0, Relaxed);
                    FADE_ON.store(true, Relaxed);
                }
                invalidate();
            }
            _ => {}
        }
        // Modal snapshots contain chrome and possibly a dim. A page-only transition image
        // must never be mistaken for that prefix when a surface interrupts navigation.
        if TRANSITION_OWNS.swap(false, Relaxed) { invalidate(); }
        let moving = plx_machine::motion::report::page_moving() || page_moving;
        CAPTURE_POINTLESS.store(modal.read.closing_only && moving, Relaxed);
        // a reflowing page is drawn live: its damage is not a reason to retake the snapshot. The frost
        // it still holds is served stale, and a closing menu's dim still ramps over it.
        if reflow_draws() {
            bake_frost(modal);
            return;
        }
        if super::host_refresh(modal.read.closing_only, page_dirty, moving) {
            invalidate();
        }
        // The frost a standing glass menu is owed, once per snapshot: at the head of this frame, a
        // later one than the capture, with the page held and not moving under the menu.
        if held() == Held::Page && !reflow_draws() {
            let epoch = page_epoch();
            cache(|c| c.frost_build_owed(epoch));
        }
        bake_frost(modal);
    }

    /// **The frost's body, baked at the head of the frame** (`FrameCache::frost_bake_owed`): the retained
    /// blur dimmed by this frame's lowest modal dim and held under the body's ceiling, once per change
    /// (every frame of the dim's own ramp, never at rest). The dim arrives as the pure value the
    /// presentation carries ([`ModalPresentation::dim`](crate::containers::modal::ModalPresentation)):
    /// `ModalStack::first_dim` computes it from the same scrim decision and the same field `draw_scrims`
    /// paints through, so no global carries it and no draw is waited for. It is a PREDICTION of that
    /// paint (the field can latch after this point, in `draw_scrims_on`'s sync): a glass that finds the
    /// body baked for another dim draws it for one frame and the next head corrects it
    /// ([`frost_body_current`]). The precondition is "a frost stands", not "the page is held".
    fn bake_frost(modal: &crate::containers::modal::ModalPresentation) {
        let (knee, ceiling) = crate::popover_glass::frost_cap();
        cache(|c| c.frost_bake_owed(modal.dim, knee, ceiling));
    }

    /// One draw of the host page, visible or blur-source. Hold the guard for the length of the
    /// page closure; dropping it lifts the freeze and takes the capture nobody else took.
    pub struct PagePass {
        was_frozen: bool,
        /// Pause host decorations in the snapshot; their animation is not page layout motion.
        #[allow(dead_code)]
        motion: Option<plx_machine::motion::report::MotionScope>,
    }

    /// Begin a host-page draw. Draws the cached quad and arms the freeze when there is a snapshot;
    /// otherwise leaves the page to draw itself and books the capture that must follow it.
    pub fn page_pass(modal: &crate::containers::modal::ModalPresentation) -> PagePass {
        bind_owner(modal);
        if !modal.read.host_cached {
            return PagePass {
                was_frozen: plx_gfx::gfx::page_frozen(),
                motion: None,
            };
        }
        if reflow_draws() {
            return PagePass { was_frozen: plx_gfx::gfx::page_frozen(), motion: None };
        }
        let served = match held() {
            // The ground quad is one draw for the whole frame and belongs to the first `live`,
            // which is also where the freeze has to still be armed. Nothing is drawn here.
            Held::Ground(_) => true,
            // `FrameCache::draw` lifts the freeze around its own quad, so this is correct whether
            // or not an outer pass has one armed.
            Held::Page => draw_held(),
            Held::Nothing => false,
        };
        if !served {
            CAPTURE_OWED.store(true, Relaxed);
            // Draw this page into the snapshot rather than onto the frame and copy it out after:
            // see `FrameCache::render_into` for what the copy cost. Not in a blur source pass (the
            // capture is refused there anyway) and not when the capture would be thrown away.
            if !plx_gfx::gfx::blur_source_pass() && !CAPTURE_POINTLESS.load(Relaxed) {
                if TARGET.with_borrow(Option::is_none) {
                    TARGET.set(cache(|c| c.render_into()));
                }
            }
        }
        PagePass {
            was_frozen: plx_gfx::gfx::set_page_frozen(served),
            motion: Some(plx_machine::motion::report::MotionScope::open()),
        }
    }

    impl Drop for PagePass {
        /// **A `Drop` guard and not straight-line code**, for `gfx::DirectPass`'s reason: `home_draw`
        /// opens with `ui::guard`, which CATCHES a panic and returns normally. A page that panicked
        /// with the freeze armed would otherwise leave every later frame refusing every quad — a
        /// frozen picture with no crash, no log line and no way back.
        fn drop(&mut self) {
            plx_gfx::gfx::set_page_frozen(self.was_frozen);
            if plx_gfx::gfx::blur_source_pass() { return; }
            // Nobody lifted: this page's popovers draw AFTER the closure (the two menus,
            // `account_menu`). The framebuffer holds the completed undimmed page, which is exactly
            // what the snapshot is.
            let redirected = TARGET.with_borrow(Option::is_some);
            if CAPTURE_OWED.swap(false, Relaxed) || redirected {
                capture_now();
            }
        }
    }

    /// Everything drawn while this guard is alive is LIVE over the frozen host — one line at the
    /// top of every popover's `draw` and `draw_scrim`, held for the body.
    ///
    /// **Constructing it is also what defines the snapshot.** On the first one of a frame in which
    /// a capture is owed, it takes that capture before lifting anything, and that instant is exactly
    /// "the host page is complete and no popover has put a pixel on the framebuffer yet" — so what
    /// lands in the texture is the undimmed page and nothing else. The scrim the guard's owner is
    /// about to draw, and the [`Opener`](super::Opener) lift that rides with it, therefore stay LIVE
    /// above the quad on every later frame. They must: the scrim ramps with the appear spring, and a
    /// lift baked into the snapshot would be dimmed by the live scrim drawn over it — which is the
    /// very bug the lift exists to fix.
    ///
    /// A guard rather than a `FnOnce` for two reasons: a panel's draw body is a hundred lines with
    /// several early returns, and `ui::guard` catches panics, so an unwind that skipped the restore
    /// would leave every later frame refusing every quad.
    ///
    /// Cheap and correct when nothing is frozen, so a panel constructs it unconditionally.
    #[must_use = "the freeze is lifted only for this guard's lifetime"]
    pub struct Live {
        was_frozen: bool,
        /// Panel draw animations are not page motion. Damage is independently owned.
        #[allow(dead_code)]
        motion: plx_machine::motion::report::MotionScope,
    }

    /// See [`Live`].
    pub fn live() -> Live {
        if crate::frame::backdrop::discovering() {
            return Live {
                was_frozen: plx_gfx::gfx::page_frozen(),
                motion: plx_machine::motion::report::MotionScope::open(),
            };
        }
        if plx_gfx::gfx::blur_source_pass() {
            let ground = matches!(held(), Held::Ground(_)) && !reflow_draws();
            if ground && held_ceiling().is_some_and(crate::frame::backdrop::claim_snapshot) { draw_held(); }
            return Live {
                was_frozen: plx_gfx::gfx::set_page_frozen(ground && freezes_current_layer()),
                motion: plx_machine::motion::report::MotionScope::open(),
            };
        }
        if reflow_draws() {
            // the page is live under the surface; nothing of the snapshot is drawn or taken
            return Live {
                was_frozen: plx_gfx::gfx::set_page_frozen(false),
                motion: plx_machine::motion::report::MotionScope::open(),
            };
        }
        if matches!(held(), Held::Ground(_)) {
            // STAGE TWO: the scrim, the lifted opener and the panel's own ground are all in this
            // one quad. Stay FROZEN through them — `Popover::panel` lifts for the foreground.
            if !GROUND_DRAWN.swap(true, Relaxed) {
                draw_held();
                // the old look fades out over the new ground
                overlay_prev();
            }
            return Live {
                was_frozen: plx_gfx::gfx::set_page_frozen(freezes_current_layer()),
                motion: plx_machine::motion::report::MotionScope::open(),
            };
        }
        if CAPTURE_OWED.swap(false, Relaxed) {
            // Refused during a blur source pass (the framebuffer is a small FBO, not the page).
            // `page_pass` books it again on the visible pass, so nothing is lost.
            if !capture_now() {
                CAPTURE_OWED.store(true, Relaxed);
            }
        }
        Live {
            was_frozen: plx_gfx::gfx::set_page_frozen(false),
            motion: plx_machine::motion::report::MotionScope::open(),
        }
    }

    /// **The popover's own GROUND is now on the framebuffer** — called by `Popover::panel`, the one
    /// line a `Popover` draws between its ground and its foreground.
    ///
    /// Two jobs, exactly one of which runs:
    ///
    /// - serving the ground stage, the freeze is still armed (the scrim and the ground it covered
    ///   drew nothing) — LIFT it, because everything after this point is the popover's live
    ///   foreground;
    /// - not serving it yet, and this popover has SETTLED — take the ground snapshot. The
    ///   framebuffer at this instant is exactly page + scrim + lifted opener + this ground, which
    ///   is the composite every later frame can be served from.
    ///
    /// `settled` is the caller's `appear_settled`: capturing during the entry ramp would freeze a
    /// half-faded panel over a half-dimmed page for the rest of the session.
    pub fn ground_drawn(settled: bool) {
        crate::frame::backdrop::boundary();
        if crate::frame::backdrop::discovering() { return; }
        if plx_gfx::gfx::page_frozen() {
            plx_gfx::gfx::set_page_frozen(false);
            return;
        }
        if reflow_draws() {
            // The exit frame: the page has stopped, the glass still wears the look it had while
            // it moved. Keep this frame as the look the new ground fades in from.
            if REFLOW_EXIT.load(Relaxed) == 2 && !plx_gfx::gfx::blur_source_pass() {
                cache(|c| c.capture_prev());
            }
            return;
        }
        if settled
            && held() == Held::Page
            && !plx_gfx::gfx::blur_source_pass()
            && !GROUND_DEFERRED.load(Relaxed)
        {
            if cache(|c| c.capture()) {
                hold_ground();
            }
        }
        // Until the new ground exists (and on the frame it is taken) the old look covers the new
        // look; after, the ground quad is served in `live` and carries it.
        overlay_prev();
    }

    impl Drop for Live {
        fn drop(&mut self) {
            plx_gfx::gfx::set_page_frozen(self.was_frozen);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    mod mock {
        include!("popover_host_mock.rs");
    }

    #[cfg(test)]
    mod tests {
        include!("popover_host_tests.rs");
    }

    #[cfg(test)]
    mod backdrop_tests {
        use super::*;
        #[test]
        fn layers_above_a_frozen_prefix_remain_live_in_both_draw_walks() {
            let _guard=plx_base::testlock::serial();
            let old=held(); let drawn=GROUND_DRAWN.swap(true,Relaxed);
            HELD.set(Held::Ground(crate::frame::backdrop::Z::surface(0)));
            let mut frozen=Vec::new();
            for ceiling in [crate::frame::backdrop::Z::ALL,crate::frame::backdrop::Z::OPENER] {
                let sources=std::rc::Rc::new(std::cell::RefCell::new(crate::frame::backdrop::Sources::default()));
                let _walk=crate::frame::backdrop::enter(sources,ceiling);
                let _layer=crate::frame::backdrop::layer(crate::frame::backdrop::Z::surface(1),false);
                let _live=live(); frozen.push(plx_gfx::gfx::page_frozen());
            }
            HELD.set(old); GROUND_DRAWN.store(drawn,Relaxed);
            assert_eq!(frozen,vec![false,false]);
        }
        #[test]
        fn promoting_a_ground_does_not_repaint_over_later_foreground() {
            let _guard=plx_base::testlock::serial();
            let old=held(); let drawn=GROUND_DRAWN.swap(false,Relaxed);
            hold_ground();
            let already_present=GROUND_DRAWN.load(Relaxed);
            HELD.set(old); GROUND_DRAWN.store(drawn,Relaxed);
            assert!(already_present,"the captured ground is already on this visible frame");
        }

        #[test]
        fn a_frozen_ground_records_the_last_layer_it_contains() {
            let _guard=plx_base::testlock::serial();
            let old=held();
            let drawn=GROUND_DRAWN.load(Relaxed);
            let sources=std::rc::Rc::new(std::cell::RefCell::new(crate::frame::backdrop::Sources::default()));
            let _walk=crate::frame::backdrop::discover(sources);
            let _layer=crate::frame::backdrop::layer(crate::frame::backdrop::Z::surface(0),false);
            let glass=crate::frame::backdrop::surface(crate::Rect::new(0.0,0.0,10.0,10.0)).unwrap();
            crate::frame::backdrop::boundary();
            hold_ground(); // successful capture seam; no GL in this test
            let ceiling=held_ceiling().unwrap();
            let foreground=crate::frame::backdrop::surface(crate::Rect::new(0.0,0.0,10.0,10.0)).unwrap();
            let _new_layout=crate::frame::backdrop::layer(crate::frame::backdrop::Z::surface(0),false);
            crate::frame::backdrop::surface(crate::Rect::new(0.0,0.0,10.0,10.0));
            let added=crate::frame::backdrop::surface(crate::Rect::new(0.0,0.0,10.0,10.0)).unwrap();
            HELD.set(old);
            GROUND_DRAWN.store(drawn,Relaxed);
            assert!(ceiling>glass.z,"the held image contains this glass, so it replaces a higher layer");
            assert!(foreground.z>ceiling,"new foreground glass belongs above the held prefix");
            assert!(ceiling>added.z,"adding glass inside the ground does not move it above the snapshot");
        }

        #[test]
        fn a_source_walk_preserves_the_frozen_ground_and_its_visible_draw_ledger() {
            let _guard=plx_base::testlock::serial();
            let old=held();
            let drawn=GROUND_DRAWN.swap(false,Relaxed);
            HELD.set(Held::Ground(crate::frame::backdrop::Z::surface(0)));
            {
                let sources=std::rc::Rc::new(std::cell::RefCell::new(crate::frame::backdrop::Sources::default()));
                let _walk=crate::frame::backdrop::enter(sources,crate::frame::backdrop::Z::OPENER);
                let _live=live();
            }
            let unchanged=matches!(held(), Held::Ground(_)) && !GROUND_DRAWN.load(Relaxed);
            HELD.set(old);
            GROUND_DRAWN.store(drawn,Relaxed);
            assert!(unchanged,"a source is not the visible ground draw and cannot discard it");
        }
    }
}

#[cfg(test)]
mod anchor_tests {
    include!("popover_anchor_tests.rs");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_alpha_uses_only_the_supplied_navigation_and_cascade() {
        let mut pop = Popover::new();
        pop.appear.jump(0.8);
        let first = crate::screen::NavPresentation::from_transition(0.25, 1.0, None, false);
        let second = crate::screen::NavPresentation::from_transition(0.75, 1.0, None, false);
        assert!((pop.content_painter(0.0, first).opacity() - 0.2).abs() < 1e-6);
        assert!((pop.content_painter(0.0, second).opacity() - 0.6).abs() < 1e-6);
        assert!((pop.content_painter(0.0, first).opacity() - 0.2).abs() < 1e-6);
        assert!((pop.content_painter_on(Painter::root().alpha(0.4), 0.0).opacity() - 0.32).abs() < 1e-6);
        let morph = Popover::new().morphing();
        assert_eq!(morph.content_painter(0.0, first).opacity(), 0.25);
    }

    /// **A fresh open is not settled, and stepping the appear spring to rest is.** The host
    /// snapshot's GROUND stage keys on it (`ground_done`): a popover whose spring never reaches this
    /// true would never let the ground be captured, and would redraw its scrim and frost forever.
    #[test]
    fn appear_settled_is_false_on_open_and_true_once_the_spring_arrives() {
        // Motion reporting uses the shared render-thread fixture; modality is owner-local.
        let _g = plx_base::testlock::serial();
        let mut pop = Popover::new();
        pop.open();
        assert!(!pop.appear_settled(), "a fresh open has not ramped in yet");
        for _ in 0..240 {
            pop.update(1.0 / 60.0);
        }
        assert!(
            pop.appear_settled(),
            "four seconds at K_APPEAR must have settled the spring"
        );
        pop.close();
    }

    /// **The exit is the entry played backwards, and it is drawn.** `dismiss` ends the panel's
    /// OPEN state on the press frame — keys return to the page; a caching panel's host stays frozen
    /// through the fade, see the test two below — but the panel stays
    /// VISIBLE while the appear spring runs back to 0, reporting every frame of it as its own
    /// damage so the present gate keeps presenting. `close` stays the instant hide. Settings' exit
    /// was the report (2026-09-02); every popover took the mechanism.
    #[test]
    fn dismiss_fades_out_over_frames_while_close_hides_at_once() {
        let _g = plx_base::testlock::serial();
        let mut pop = Popover::new();
        pop.open();
        for _ in 0..240 {
            pop.update(1.0 / 60.0);
        }
        assert!(pop.appear_settled());
        pop.dismiss();
        assert!(!pop.is_open(), "input modality ends on the press frame");
        assert!(pop.visible(), "…but the panel is still drawn");
        assert!(pop.appear() > 0.99, "and starts its fade from where it stood");
        let mut frames = 0;
        let mut last = pop.appear();
        while pop.visible() {
            pop.update(1.0 / 60.0);
            frames += 1;
            assert!(pop.appear() <= last + 1e-4, "the fade is monotone");
            last = pop.appear();
            assert!(frames < 240, "a dismiss must settle within four seconds");
        }
        assert!(frames >= 3, "a dismiss is a fade, not a cut: {frames} frame(s)");
        assert_eq!(pop.appear(), 0.0);
        assert!(!pop.visible() && !pop.is_open());
        assert!(!pop.is_open(), "input modality ended on the press frame");

        // the instant hide, for a panel whose subject just vanished
        pop.open();
        pop.close();
        assert!(!pop.visible() && !pop.is_open());
        assert_eq!(pop.appear(), 0.0);
        // and a dismiss on a closed panel is a no-op rather than a second decrement
        pop.dismiss();
        assert!(!pop.visible() && !pop.is_open());
    }

    /// Paint choreography never selects another runtime's host policy. Only the surface's
    /// container supplies the snapshot request, including through repeated local open/close calls.
    #[test]
    fn only_the_container_selects_a_frozen_host_not_popover_paint_choreography() {
        let _g = plx_base::testlock::serial();
        let (mut stack, mut ids) = (crate::containers::modal::ModalStack::<crate::fixture::FixtureHost>::new(), crate::containers::Minter::default());
        let users = |stack: &crate::containers::modal::ModalStack<crate::fixture::FixtureHost>| u32::from(stack.presentation().read.host_cached);

        let mut live = Popover::new();
        let mut cached = Popover::new().caching_host();
        assert_eq!(live.host, HostPolicy::Live, "the default draws its page");
        assert_eq!(cached.host, HostPolicy::Cached);

        live.open();
        live.open();
        assert_eq!(users(&stack), 0, "a Popover cannot publish host policy outside its container");

        cached.open();
        cached.open(); // a re-open restarts the motion, it does not open a second panel
        let (id, _) = stack.present(&mut ids, crate::fixture::FixtureArg::Modal, crate::containers::modal::Style::Compact);
        assert_eq!(users(&stack), 1, "only the owned surface selects host caching");

        cached.close();
        cached.close(); // the defensive close every dismissal arm makes
        assert_eq!(users(&stack), 1, "local paint choreography cannot change container policy");
        stack.retire_where(|s| s.entry.id == id);

        live.close();
        assert_eq!(users(&stack), 0);
    }

    /// Local choreography stays independent through reopen, redundant close and overlap.
    #[test]
    fn local_open_state_survives_re_opens_redundant_closes_and_overlap() {
        let _g = plx_base::testlock::serial();
        let count = |a: &Popover, b: &Popover| u32::from(a.is_open()) + u32::from(b.is_open());

        let mut a = Popover::new();
        let mut b = Popover::new();
        assert_eq!(count(&a, &b), 0, "two fresh panels are closed");

        a.open();
        assert!(a.is_open());
        a.open(); // re-open: restarts the motion, does not open a second panel
        assert_eq!(count(&a, &b), 1, "a re-open changes no other instance");

        b.open();
        assert_eq!(count(&a, &b), 2, "independent panels are independently open");

        b.close();
        b.close(); // the defensive close every dismissal arm makes
        assert_eq!(
            count(&a, &b),
            1,
            "closing an already-closed panel must not decrement"
        );
        assert!(a.is_open(), "the other panel is still up");

        a.close();
        assert_eq!(count(&a, &b), 0);
        assert!(
            !a.is_open() && !b.is_open(),
            "back to rest — the tab bar resumes retaking its backdrop"
        );
    }

    /// Local paint state survives a dismissal until the fade lands; instant close ends it now.
    /// Host freezing is graded separately on the captured container presentation/cache protocol.
    #[test]
    fn local_choreography_draws_through_the_fade_and_releases_at_the_end() {
        let _g = plx_base::testlock::serial();
        let users = |pop: &Popover| u32::from(pop.visible());
        let closing = |pop: &Popover| u32::from(pop.closing);
        let mut pop = Popover::new().caching_host();
        pop.open();
        for _ in 0..240 {
            pop.update(1.0 / 60.0);
        }
        assert_eq!(users(&pop), 1);
        pop.dismiss();
        assert!(!pop.is_open() && pop.visible());
        assert_eq!(users(&pop), 1, "paint choreography keeps drawing its fading panel");
        let mut frames = 0;
        while pop.visible() {
            assert_eq!(users(&pop), 1, "visible for the whole fade (frame {frames})");
            pop.update(1.0 / 60.0);
            frames += 1;
            assert!(frames < 240, "a dismiss must settle within four seconds");
        }
        assert_eq!(users(&pop), 0, "the fade landed: the panel is gone");

        // a re-open DURING its own fade must not count twice — settle first, because a dismiss
        // straight after an open has a zero-length fade (the spring is still at 0)
        let settle = |pop: &mut Popover| {
            for _ in 0..240 {
                pop.update(1.0 / 60.0);
            }
        };

        pop.open();
        settle(&mut pop);
        assert_eq!((users(&pop), closing(&pop)), (1, 0));
        pop.dismiss();
        pop.update(1.0 / 60.0);
        assert_eq!((users(&pop), closing(&pop)), (1, 1), "one fading instance");
        pop.open();
        assert_eq!(
            (users(&pop), closing(&pop)),
            (1, 0),
            "re-opened mid-fade: still one user, and no longer a fading one"
        );
        // …and the instant hide releases at once, from the open state and from mid-fade
        pop.close();
        assert_eq!((users(&pop), closing(&pop)), (0, 0));
        pop.open();
        settle(&mut pop);
        pop.dismiss();
        pop.update(1.0 / 60.0);
        assert_eq!((users(&pop), closing(&pop)), (1, 1));
        pop.close();
        assert_eq!(
            (users(&pop), closing(&pop)),
            (0, 0),
            "close during a fade releases the held user and its closing count"
        );
        pop.close();
        pop.dismiss();
        assert_eq!((users(&pop), closing(&pop)), (0, 0), "redundant close/dismiss changes nothing");
        // the fade running out releases both counts too
        pop.open();
        settle(&mut pop);
        pop.dismiss();
        while pop.visible() {
            pop.update(1.0 / 60.0);
        }
        assert_eq!((users(&pop), closing(&pop)), (0, 0));

        // a Live panel never registers, through the same sequence
        let mut live = Popover::new();
        live.open();
        settle(&mut live);
        live.dismiss();
        live.update(1.0 / 60.0);
        live.close();
        assert_eq!((users(&live), closing(&live)), (0, 0));
    }

    /// [`host_refresh`]'s truth table: page DAMAGE redraws the host in either state; page MOTION
    /// only once every holder is fading (under an open panel it is decoration, meant to pause —
    /// read as a reason it cost the account menu 26 fps). The panel's own motion and damage never
    /// reach it: `idle::page_damage_is_what_no_popover_claimed` grades that attribution.
    #[test]
    fn the_host_redraws_on_page_damage_and_on_page_motion_only_under_a_fade() {
        assert!(!host_refresh(false, false, false));
        assert!(host_refresh(false, true, false), "a page event redraws the host");
        assert!(
            !host_refresh(false, false, true),
            "page motion under an OPEN panel is a decoration the freeze pauses"
        );
        assert!(host_refresh(true, false, true), "page motion under a fade is the user scrolling");
        assert!(host_refresh(true, true, false));
        assert!(!host_refresh(true, false, false));
    }

    // (`a_self_gated_popover_is_not_route_gated_on_update` stood here. Reported off a television
    // on 2026-09-03 as "popover menus do not hide and may stack up": `Popover::dismiss` ends the
    // OPEN state on the press frame and `Popover::update` is the only place `closing` is ever
    // cleared, so a panel drawn on `visible()` but UPDATED behind `matches!(route, …)` never
    // finished its fade once the dismissal flipped the route back to its host — it stayed visible
    // at full opacity for the rest of the session and every later panel piled on top of it. The
    // test read `app/run.rs` and refused any `ui::<m>::update(` whose preceding guard named a
    // route.
    //
    // Its subject list was five, then two, then one, and each shrink recorded a module leaving the
    // frame loop rather than the property weakening: 5b took `settings`, `legal` and `consent`,
    // phase 10's item 2 took `account_menu` and item 3 took `item_menu`, the last of them. There
    // is no `ui::<m>::update(` call in `app/run.rs` for the scan to find, and its own doc said
    // what to do about that — "do not restore the retired names: with the legacy modules gone
    // there is nothing behind them, and the scan would fail forever."
    //
    // The DEFECT cannot be spelled in the container world at all, which is why nothing replaces
    // it: `ModalStack` advances every live entry's motion each frame with no route term anywhere
    // in reach, and a surface's dismissal is a phase on the entry rather than a flag a second
    // gate has to agree with.
    #[test]
    fn cold_snapshot_defers_mid_reveal_backdrop_until_live_screen() {
        use crate::containers::transition::PageSnapshot;
        use crate::tex::ArtTex;

        let none = ArtTex::default();
        let sharp = ArtTex { id: 7, w: 1920.0, h: 1080.0, backdrop: 0, ink: None, top_left_luma: None };
        let mut snap = host::TransitionSnapshot::default();

        // Pre-capture (`content == 0.0`) tracks live art without latching.
        assert!(!snap.snapshot_uses_art(0.0, none));
        assert!(snap.snapshot_uses_art(0.0, sharp));

        // First reveal frame with no art latches `false`: even if art arrives on a later frame
        // while the cold blurred snapshot is fading in, the underlay stays blurred until live draw.
        assert!(!snap.snapshot_uses_art(0.2, none));
        assert!(!snap.snapshot_uses_art(0.5, sharp), "cold snapshot must not draw sharp art underneath");

        // Releasing or discarding resets the latch so the next warm capture uses live art.
        snap.release();
        // First Rewind frame (`content == 1.0`) skips `transition_art` (passing `ArtTex::default()`):
        // it must not poison `captured_art` before `content` drops below 1.0 on the next frame.
        assert!(!snap.snapshot_uses_art(1.0, none));
        assert!(snap.snapshot_uses_art(0.8, sharp), "Rewind must still use resident backdrop once content < 1.0");
        snap.discard_card();
        assert!(!snap.snapshot_uses_art(0.2, none));
    }
}

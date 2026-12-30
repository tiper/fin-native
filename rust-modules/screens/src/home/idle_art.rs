//! Non-interactive idle presentation cycling across the profile's libraries (with an immediate
//! Home fallback seed before the first library page arrives).
use super::{
    hero_line, hero_logo_source, hero_title, HeroLine, HubsView, Measure, Painter, PmsMovie, Rect,
};
use plx_ui::art_fit::RegionLuma;
use plx_ui::consts::{SCR_H, SCR_W};
use plx_ui::hero_logo::{HeroLogo, LogoRung};
use plx_ui::xfade::smooth;
use plx_ui::{tex, theme, widgets, Zoom};
use std::collections::{HashSet, VecDeque};

const PERIOD: u32 = 9_000;
const CROSS: u32 = 1_500;
const DVD_W: f32 = 280.0;
const DVD_SPEED_PX_S: f64 = 155.0;
const DVD_GAIN: f32 = 0.86;
/// Queue low-water mark below which the app runner fetches the next shuffled library page.
const LIBRARY_REFILL_LOW: usize = 8;
/// Exact `1664:768` aspect ratio of the PŁYŃ wordmark assets (`169 x 78` px on 1080p).
const BRAND_RECT: Rect = Rect::new(106.0, 74.0, 169.0, 78.0);
/// Thresholds for switching from the white wordmark to `graphite-peach` based on Rec.709 linear
/// luminance of the top-left brand zone.
const LIGHT_BG_MEAN_MIN: f32 = 0.42;
const LIGHT_BG_P25_MIN: f32 = 0.25;
/// At or below this 90th-percentile luminance (uniform dark background, >5.5:1 contrast against
/// pure white), draw the clean flat `white-peach` wordmark without a drop shadow.
const DARK_UNIFORM_P90_CEIL: f32 = 0.14;
/// Above this 90th-percentile luminance on a dark/mixed slide, add a gentle adaptive top-left scrim
/// so white letters stay crisp over bright highlights cutting into the corner.
const SPLIT_SCRIM_P90_START: f32 = 0.35;
const SPLIT_SCRIM_P90_SPAN: f32 = 0.50;
const SPLIT_SCRIM_CEIL: f32 = 0.36;
const UNKNOWN_LUMA_SCRIM: f32 = 0.25;

// High-saturation DVD palette; consecutive entries jump across the hue wheel on every wall hit.
const DVD_PALETTE: [[f32; 3]; 8] = [
    [0.18, 0.44, 1.00], // electric blue
    [0.96, 0.20, 0.72], // magenta
    [0.10, 0.88, 0.96], // cyan
    [1.00, 0.68, 0.10], // amber
    [0.24, 0.92, 0.36], // lime
    [1.00, 0.28, 0.26], // coral
    [0.64, 0.32, 1.00], // violet
    [0.96, 0.90, 0.16], // yellow
];

/// Flat PŁYŃ wordmark variant chosen per slide from top-left artwork luminance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrandVariant {
    /// Clean flat `white-peach` without shadow, for uniform dark backgrounds.
    WhiteClean,
    /// `white-peach-shadow` with soft drop shadow, for mid-tone, busy, or mixed backgrounds.
    WhiteShadow,
    /// Clean flat `graphite-peach` without shadow, for bright light backgrounds.
    GraphiteClean,
}

/// Paired GL texture IDs for the adaptive PŁYŃ brand wordmark (`white-peach` on uniform dark
/// scenes, `white-peach-shadow` on mid-tone/mixed scenes, `graphite-peach` on bright scenes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BrandAssets {
    pub white_clean: u32,
    pub white_shadow: u32,
    pub graphite_clean: u32,
}

impl BrandAssets {
    fn pick(self, variant: BrandVariant) -> u32 {
        let order = match variant {
            BrandVariant::WhiteClean => [self.white_clean, self.white_shadow, self.graphite_clean],
            BrandVariant::WhiteShadow => [self.white_shadow, self.white_clean, self.graphite_clean],
            BrandVariant::GraphiteClean => [self.graphite_clean, self.white_shadow, self.white_clean],
        };
        order.into_iter().find(|&tex| tex != 0).unwrap_or(0)
    }
}

/// Per-slide brand wordmark choice and adaptive top-left scrim alpha, latched once from the
/// artwork's decoded top-left luminance distribution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BrandTreatment {
    pub variant: BrandVariant,
    pub top_scrim: f32,
}

/// Choose the cleanest brand wordmark treatment for an artwork's top-left luminance distribution:
/// - Predominantly light corner (`mean >= 0.42 && p25 >= 0.25`): `graphite-peach`, zero scrim.
/// - Uniform dark corner (`p90 <= 0.14`): clean `white-peach` without shadow, zero scrim.
/// - Mid-tone/busy/mixed corner: `white-peach-shadow`, with a gentle adaptive scrim (up to `0.36`)
///   only when a bright highlight (`p90 > 0.35`) cuts behind the mark.
pub fn brand_treatment(luma: Option<RegionLuma>) -> BrandTreatment {
    let Some(l) = luma else {
        return BrandTreatment {
            variant: BrandVariant::WhiteShadow,
            top_scrim: UNKNOWN_LUMA_SCRIM,
        };
    };
    let mean = l.mean_f32();
    let p25 = l.p25_f32();
    let p90 = l.p90_f32();
    if mean >= LIGHT_BG_MEAN_MIN && p25 >= LIGHT_BG_P25_MIN {
        BrandTreatment {
            variant: BrandVariant::GraphiteClean,
            top_scrim: 0.0,
        }
    } else if p90 <= DARK_UNIFORM_P90_CEIL {
        BrandTreatment {
            variant: BrandVariant::WhiteClean,
            top_scrim: 0.0,
        }
    } else {
        let split = ((p90 - SPLIT_SCRIM_P90_START) / SPLIT_SCRIM_P90_SPAN).clamp(0.0, 1.0);
        BrandTreatment {
            variant: BrandVariant::WhiteShadow,
            top_scrim: split * SPLIT_SCRIM_CEIL,
        }
    }
}

fn axis_bounce(start: f64, dir_pos: bool, dist: f64, span: f64) -> (f64, u64) {
    if span <= 0.0 {
        return (0.0, 0);
    }
    let travel = if dir_pos {
        start + dist
    } else {
        (span - start) + dist
    };
    let hits = (travel / span).floor() as u64;
    let rem = travel - (hits as f64) * span;
    let moving_pos = if dir_pos {
        hits % 2 == 0
    } else {
        hits % 2 == 1
    };
    let pos = if moving_pos { rem } else { span - rem };
    (pos.clamp(0.0, span), hits)
}

fn dvd_frame(tex_w: i32, tex_h: i32, ms: u32, seed: u32) -> (Rect, [f32; 4]) {
    let w = DVD_W;
    let h = if tex_w > 0 && tex_h > 0 {
        w * (tex_h as f32 / tex_w as f32)
    } else {
        w * (228.0 / 512.0)
    };
    let span_x = (SCR_W - w).max(0.0) as f64;
    let span_y = (SCR_H - h).max(0.0) as f64;
    let hash = plx_ui::cards::elem_key(&seed);
    let frac = |shift: u32| ((hash >> shift) & 255) as f64 / 255.0;
    let start_x = span_x * (0.15 + 0.70 * frac(0));
    let start_y = span_y * (0.15 + 0.70 * frac(8));
    let dir_x = (hash & (1 << 16)) == 0;
    let dir_y = (hash & (1 << 17)) == 0;
    let dist = DVD_SPEED_PX_S * (ms as f64 / 1000.0);
    let (x, hits_x) = axis_bounce(start_x, dir_x, dist, span_x);
    let (y, hits_y) = axis_bounce(start_y, dir_y, dist, span_y);
    let base_color = ((hash >> 24) as usize) % DVD_PALETTE.len();
    let idx = (base_color + (hits_x + hits_y) as usize) % DVD_PALETTE.len();
    let [r, g, b] = DVD_PALETTE[idx];
    let alpha = smooth(ms as f32 / 800.0);
    (
        Rect::new(x as f32, y as f32, w, h),
        [r * DVD_GAIN, g * DVD_GAIN, b * DVD_GAIN, alpha],
    )
}

pub fn draw_dvd(tex: u32, tex_w: i32, tex_h: i32, ms: u32, seed: u32) {
    if tex == 0 {
        return;
    }
    let (bounds, tint) = dvd_frame(tex_w, tex_h, ms, seed);
    if tint[3] <= 0.0 {
        return;
    }
    Painter::root().tex(tex, bounds, 0.0, tint);
}

// Pick one continuous camera path per slide. Keep both endpoints within the
// overscan available at their own zoom, including the much tighter wide end.
fn camera(seed: u64, progress: f32) -> Rect {
    let fraction = |shift: u32| ((seed >> shift) & 255) as f32 / 255.0;
    let t = if seed & 1 == 0 {
        progress
    } else {
        1.0 - progress
    };
    let direction = if seed & 2 == 0 { 1.0 } else { -1.0 };
    let start = 1.05 + fraction(8) * 0.035;
    let end = 1.112 + fraction(16) * 0.018;
    let zoom = start + (end - start) * t;
    let dx = direction * (t - 0.5) * (122.0 + 24.0 * fraction(24));
    let dy = (t - 0.5) * (30.0 * fraction(32) - 15.0);
    let extra_w = SCR_W * (zoom - 1.0);
    let extra_h = SCR_H * (zoom - 1.0);
    Rect::new(
        (dx - extra_w * 0.5).clamp(-extra_w, 0.0),
        (dy - extra_h * 0.26).clamp(-extra_h, 0.0),
        SCR_W * zoom,
        SCR_H * zoom,
    )
}

fn art(p: Painter, item: &PmsMovie, slot: u32, age: u32) -> Option<Option<RegionLuma>> {
    let resolved = tex::resolve_art_on(item.sid.raw(), &item.art, 1280, 720, false, None);
    if resolved.id == 0 {
        return None;
    }
    let seed = plx_ui::cards::elem_key(&(item.sid.raw(), &item.rk, slot));
    let bounds = camera(seed, age as f32 / (PERIOD + CROSS) as f32);
    p.tex(
        resolved.id,
        bounds.cover(resolved.w, resolved.h),
        0.0,
        theme::TINT_WHITE,
    );
    Some(resolved.top_left_luma)
}

fn caption(p: Painter, item: &PmsMovie, age: u32, measure: &dyn Measure) {
    let enter = smooth((age as f32 - 760.0) / 1350.0);
    let leave = smooth((9650.0 - age as f32) / 800.0);
    if enter * leave == 0.0 {
        return;
    }
    let band = Rect::new(
        116.0,
        740.0,
        theme::logo::HERO_W_MAX,
        theme::logo::HERO_BAND_H,
    );
    let title = p
        .alpha(enter * leave)
        .translate(0.0, 20.0 * (1.0 - enter))
        .zoomed(Zoom::about(band, (0.0, 1.0), 1.275 * (0.97 + 0.03 * enter)));
    HeroLogo::new(
        item.sid.raw(),
        hero_logo_source(item),
        hero_title(item),
        LogoRung::Hero,
    )
    .draw(title, band, measure);
    if let Some(HeroLine::Metadata {
        genres,
        date,
        length,
        identity,
        ..
    }) = hero_line(item)
    {
        let first = if genres.is_empty() { identity } else { genres };
        let row = Rect::new(band.x, 892.0, 1120.0, 52.0);
        let facts = p.alpha(leave * smooth((age as f32 - 1080.0) / 940.0));
        widgets::hero_metadata_sized(
            facts,
            row,
            theme::size::HEADLINE,
            &[&first, &date, &length],
            None,
            None,
            "",
            measure,
        );
    }
}

fn slide_dedup_key(item: &PmsMovie) -> (u16, &str) {
    let key = if item.kind == 3 && !item.show_rk.is_empty() {
        item.show_rk.as_str()
    } else {
        item.rk.as_str()
    };
    (item.sid.raw(), key)
}

fn shuffle_deterministic<T>(items: &mut [T], seed: u64) {
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    if state == 0 {
        state = 0xD1B5_4A32_D192_ED03;
    }
    for i in (1..items.len()).rev() {
        // SplitMix64 step — deterministic, fast, zero external crates.
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let j = (z as usize) % (i + 1);
        items.swap(i, j);
    }
}

fn collect_hubs_fallback(view: HubsView<'_>, seed: u64) -> Vec<PmsMovie> {
    let mut seen: HashSet<(u16, String)> = HashSet::new();
    let mut items: Vec<PmsMovie> = Vec::new();
    let mut push_unique = |m: &PmsMovie| {
        if m.art.is_empty()
            || !matches!(
                m.kind,
                plx_data::pms::KIND_MOVIE | plx_data::pms::KIND_SHOW | plx_data::pms::KIND_EPISODE
            )
        {
            return;
        }
        let (sid, key) = slide_dedup_key(m);
        if key.is_empty() || !seen.insert((sid, key.to_owned())) {
            return;
        }
        items.push(m.clone());
    };
    for i in 0..view.hero_count() {
        if let Some(h) = view.hero(i) {
            push_unique(h.item);
        }
    }
    for h_idx in 0..view.hub_count() {
        if let Some(hub) = view.hub(h_idx) {
            for item in hub.items {
                push_unique(item);
            }
        }
    }
    shuffle_deterministic(&mut items, seed);
    items
}

struct ActiveSlide {
    item: PmsMovie,
    since: u32,
    slot: u32,
    parked: bool,
    brand: BrandTreatment,
    luma_latched: bool,
}

/// Owned queue of idle slides. Starts immediately from a shuffled union of Home heroes and shelves,
/// then switches to full-library pages pushed by the application runner so the entire library
/// rotates without short repeats. Texture IDs never survive the draw that resolved them.
#[derive(Default)]
pub struct IdleSlides {
    key: Option<super::HubsViewKey>,
    shuffle_seed: u64,
    lap: u64,
    using_library: bool,
    fallback_ring: Vec<PmsMovie>,
    queue: VecDeque<PmsMovie>,
    /// Single-item lap-boundary batches matching the tail item are held here until a different
    /// title separates the two laps, so a 25-item library never repeats its 1-item tail back-to-back.
    deferred_seam: Vec<PmsMovie>,
    current: Option<ActiveSlide>,
    previous: Option<ActiveSlide>,
    warmed: bool,
}

impl IdleSlides {
    pub fn with_seed(seed: u64) -> Self {
        Self {
            shuffle_seed: seed,
            ..Self::default()
        }
    }

    /// Drain any unshown library slides before `IdleSlides` is dropped (wake / Dark / lifecycle),
    /// so `LibraryDeck` can redeliver them on the next idle entry instead of losing an entire batch.
    pub fn take_unshown_library_items(&mut self) -> Vec<PmsMovie> {
        if !self.using_library {
            return Vec::new();
        }
        let mut out: Vec<PmsMovie> = self.queue.drain(..).collect();
        out.extend(self.deferred_seam.drain(..));
        self.warmed = false;
        out
    }

    /// Clear queued and active slides when the profile, server roster, or eligible section list
    /// changes so items from a removed server or previous profile cannot block or bleed through.
    pub fn reset_on_scope_change(&mut self) {
        self.key = None;
        self.using_library = false;
        self.fallback_ring.clear();
        self.queue.clear();
        self.deferred_seam.clear();
        self.current = None;
        self.previous = None;
        self.warmed = false;
    }

    /// True while the queue has not yet switched to library pages or is running low on queued
    /// library slides, telling the app runner to fetch the next shuffled library page.
    pub fn needs_library_batch(&self) -> bool {
        !self.using_library || self.queue.len() < LIBRARY_REFILL_LOW
    }

    /// Append a batch of shuffled full-library items fetched by the application runner. On the
    /// first non-empty batch, replaces any unshown Home-seed fallback items while leaving the
    /// currently visible and outgoing slides untouched. Returns `true` when at least one new
    /// slide was appended to `queue`.
    pub fn push_library_items(&mut self, items: Vec<PmsMovie>) -> bool {
        let mut filtered: Vec<PmsMovie> = items
            .into_iter()
            .filter(|m| {
                !m.art.is_empty()
                    && matches!(
                        m.kind,
                        plx_data::pms::KIND_MOVIE
                            | plx_data::pms::KIND_SHOW
                            | plx_data::pms::KIND_EPISODE
                    )
            })
            .collect();
        if filtered.is_empty() {
            return false;
        }
        if !self.using_library {
            self.queue.clear();
            self.deferred_seam.clear();
            self.warmed = false;
            self.using_library = true;
        } else if self.queue.is_empty() {
            self.warmed = false;
        }
        // Avoid showing the same title back-to-back at a batch or lap boundary, including when a
        // trailing partial page contains only a single item.
        let seam_key = self
            .queue
            .back()
            .or_else(|| self.current.as_ref().map(|cur| &cur.item))
            .map(|prev| {
                let (sid, k) = slide_dedup_key(prev);
                (sid, k.to_owned())
            });
        if let Some((prev_sid, prev_key)) = seam_key {
            let matches_seam = |m: &PmsMovie| {
                let (sid, k) = slide_dedup_key(m);
                sid == prev_sid && k == prev_key.as_str()
            };
            if filtered.len() == 1 && matches_seam(&filtered[0]) {
                let held = filtered.pop().unwrap();
                // Keep at most one held copy per title so a 1-item library stays bounded.
                let already_held = self
                    .deferred_seam
                    .iter()
                    .any(|m| slide_dedup_key(m) == slide_dedup_key(&held));
                if !already_held {
                    self.deferred_seam.push(held);
                }
                return false;
            }
            if matches_seam(&filtered[0]) {
                if let Some(pos) = filtered.iter().position(|m| !matches_seam(m)) {
                    filtered.rotate_left(pos);
                }
            }
        }
        self.queue.extend(filtered);
        // Once a different title is queued, release any single-item seam batch behind it so the
        // new title cleanly separates the two laps.
        if !self.deferred_seam.is_empty() {
            let tail_key = self.queue.back().map(|m| {
                let (sid, k) = slide_dedup_key(m);
                (sid, k.to_owned())
            });
            let mut still_deferred = Vec::new();
            for item in self.deferred_seam.drain(..) {
                let same_as_tail = tail_key.as_ref().is_some_and(|(tsid, tk)| {
                    let (sid, k) = slide_dedup_key(&item);
                    sid == *tsid && k == tk.as_str()
                });
                if same_as_tail {
                    still_deferred.push(item);
                } else {
                    self.queue.push_back(item);
                }
            }
            self.deferred_seam = still_deferred;
        }
        true
    }

    /// A landing or keepalive can retry a miss. A stalled slide needs no motion
    /// frames once its camera has reached the end of the path, and any unwarmed
    /// queued slide gets one prepare/probe frame before sleeping until arrival.
    pub fn moving(&self, view: HubsView<'_>, fading: bool) -> bool {
        (!self.using_library && self.key != Some(view.view_key()))
            || self.current.as_ref().is_some_and(|s| fading || !s.parked)
            || (!self.queue.is_empty() && !self.warmed)
    }

    fn refill_fallback(&mut self) {
        if self.fallback_ring.is_empty() {
            return;
        }
        self.lap = self.lap.wrapping_add(1);
        let mut batch = self.fallback_ring.clone();
        shuffle_deterministic(&mut batch, self.shuffle_seed ^ self.lap.wrapping_mul(0x517C_C1B7_2722_0A95));
        if batch.len() > 1 {
            if let Some(cur) = &self.current {
                let cur_key = slide_dedup_key(&cur.item);
                if slide_dedup_key(&batch[0]) == cur_key {
                    batch.rotate_left(1);
                }
            }
        }
        self.queue.extend(batch);
    }

    fn drain_failed_front(&mut self) {
        // Skip items whose artwork is missing or failed to load (bounded to current queue length).
        let mut skipped = 0;
        let limit = self.queue.len();
        while skipped < limit {
            let Some(front) = self.queue.front() else {
                break;
            };
            if front.art.is_empty()
                || tex::failed_on(front.sid.raw(), &front.art, 1280, 720, false)
            {
                self.queue.pop_front();
                self.warmed = false;
                skipped += 1;
            } else {
                break;
            }
        }
    }

    pub fn prepare(&mut self, view: HubsView<'_>, measure: &dyn Measure) {
        let mut refilled = false;
        if !self.using_library {
            let key = view.view_key();
            if self.key != Some(key) {
                self.key = Some(key);
                self.fallback_ring = collect_hubs_fallback(view, self.shuffle_seed);
                if self.current.is_none() || self.queue.is_empty() {
                    self.queue.clear();
                    self.warmed = false;
                    self.queue.extend(self.fallback_ring.iter().cloned());
                    refilled = true;
                }
            }
            if !refilled && self.queue.is_empty() && !self.fallback_ring.is_empty() {
                self.refill_fallback();
                refilled = true;
            }
        }
        self.drain_failed_front();
        if !self.using_library
            && !refilled
            && self.queue.is_empty()
            && !self.fallback_ring.is_empty()
        {
            self.refill_fallback();
            self.drain_failed_front();
        }
        let Some(item) = self.queue.front() else {
            return;
        };
        if !self.warmed {
            tex::logo_warm(item.sid.raw(), hero_logo_source(item));
            plx_ui::rec::speculative(|| {
                plx_ui::record_walk(|| {
                    caption(Painter::recording(), item, PERIOD / 2, measure);
                })
            });
            self.warmed = true;
        }
    }

    fn advance(&mut self, ms: u32, ready_luma: Option<Option<RegionLuma>>) {
        if let Some(current) = &mut self.current {
            let age = ms.saturating_sub(current.since);
            if age >= CROSS {
                self.previous = None;
            }
            if age < PERIOD {
                return;
            }
            // Always request the first frame across the deadline, even when
            // two consecutive samples straddle it. Then wait for a landing.
            current.parked = ready_luma.is_none();
        }
        let Some(luma) = ready_luma else {
            return;
        };
        let Some(item) = self.queue.pop_front() else {
            return;
        };
        let slot = self.current.as_ref().map_or(0, |s| s.slot + 1);
        self.previous = self.current.replace(ActiveSlide {
            item,
            since: ms,
            slot,
            parked: false,
            brand: brand_treatment(luma),
            luma_latched: luma.is_some(),
        });
        self.warmed = false;
    }

    pub fn draw(
        &mut self,
        view: HubsView<'_>,
        measure: &dyn Measure,
        ms: u32,
        brand: BrandAssets,
        opacity: f32,
    ) {
        if !self.using_library && self.key != Some(view.view_key()) && self.current.is_none() {
            self.prepare(view, measure);
        }
        // A draw probe also reclaims an evicted slot. A speculative warm alone
        // leaves that slot dormant until the picture is actually requested.
        let ready_luma = if self.warmed {
            self.queue.front().and_then(|item| {
                let resolved =
                    tex::resolve_art_on(item.sid.raw(), &item.art, 1280, 720, false, None);
                (resolved.id != 0).then_some(resolved.top_left_luma)
            })
        } else {
            None
        };
        self.advance(ms, ready_luma);
        let Some(slide) = &mut self.current else {
            return;
        };
        let age = ms.saturating_sub(slide.since).min(PERIOD);
        let p = Painter::root();
        let mix = smooth(age as f32 / CROSS as f32);
        let outgoing_brand = self.previous.as_ref().map(|s| s.brand);
        let outgoing = self
            .previous
            .as_ref()
            .is_some_and(|s| art(p, &s.item, s.slot, PERIOD + age).is_some());
        let incoming_res = art(
            p.alpha(if outgoing { mix } else { 1.0 }),
            &slide.item,
            slide.slot,
            age,
        );
        let incoming = incoming_res.is_some();
        if let Some(Some(luma)) = incoming_res {
            if !slide.luma_latched {
                slide.brand = brand_treatment(Some(luma));
                slide.luma_latched = true;
            }
        }
        if !outgoing && !incoming {
            return;
        }
        let curr_brand = slide.brand;
        let black = theme::scrim_black;
        let top_scrim = match outgoing_brand.filter(|_| outgoing && age < CROSS) {
            Some(prev) => prev.top_scrim + (curr_brand.top_scrim - prev.top_scrim) * mix,
            None => curr_brand.top_scrim,
        };
        if top_scrim > 0.005 {
            p.grad4(
                Rect::new(0.0, 0.0, 1050.0, 400.0),
                [black(top_scrim), black(0.0), black(0.0), black(0.0)],
            );
        }
        p.grad4(
            Rect::new(0.0, 310.0, 1500.0, SCR_H - 310.0),
            [black(0.0), black(0.0), black(0.0), black(0.96)],
        );
        draw_adaptive_brand(p, brand, outgoing_brand.filter(|_| outgoing && age < CROSS), curr_brand, mix);
        if outgoing && age < CROSS / 2 {
            if let Some(prev) = &self.previous {
                caption(p, &prev.item, PERIOD + age, measure);
            }
        } else if incoming {
            caption(p, &slide.item, age, measure);
        }
        if opacity < 1.0 {
            p.rrect(Rect::FULL, 0.0, 0.0, black(1.0 - opacity));
        }
    }
}

fn draw_adaptive_brand(
    p: Painter,
    brand: BrandAssets,
    outgoing: Option<BrandTreatment>,
    current: BrandTreatment,
    mix: f32,
) {
    if let Some(prev) = outgoing {
        if prev.variant != current.variant {
            let prev_tex = brand.pick(prev.variant);
            let curr_tex = brand.pick(current.variant);
            if prev_tex != 0 && mix < 1.0 {
                p.alpha(1.0 - mix)
                    .tex(prev_tex, BRAND_RECT, 0.0, theme::TINT_WHITE);
            }
            if curr_tex != 0 && mix > 0.0 {
                p.alpha(mix)
                    .tex(curr_tex, BRAND_RECT, 0.0, theme::TINT_WHITE);
            }
            return;
        }
    }
    let tex = brand.pick(current.variant);
    if tex != 0 {
        p.tex(tex, BRAND_RECT, 0.0, theme::TINT_WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_movie(rk: &str, art: &str) -> PmsMovie {
        PmsMovie {
            rk: rk.into(),
            title: format!("Title {rk}"),
            art: art.into(),
            ..Default::default()
        }
    }

    #[test]
    fn idle_art_late_slide_holds_then_gets_a_full_dissolve() {
        let mut slides = IdleSlides::default();
        slides.push_library_items(vec![
            sample_movie("1", "/art/1"),
            sample_movie("2", "/art/2"),
        ]);
        slides.advance(0, Some(None));
        slides.advance(PERIOD - 1, Some(None));
        assert!(!slides.current.as_ref().unwrap().parked);
        slides.advance(PERIOD + CROSS + 500, None);
        assert!(slides.current.as_ref().unwrap().parked);
        assert_eq!(slides.current.as_ref().unwrap().item.rk, "1");
        let ready = PERIOD + CROSS + 900;
        slides.advance(ready, Some(None));
        assert_eq!(slides.current.as_ref().unwrap().since, ready);
        assert_eq!(slides.current.as_ref().unwrap().item.rk, "2");
        slides.advance(ready + CROSS - 1, None);
        assert_eq!(slides.previous.as_ref().unwrap().item.rk, "1");
        slides.advance(ready + CROSS, None);
        assert!(slides.previous.is_none());
    }

    #[test]
    fn idle_art_empty_catalog_sleeps_and_a_new_publication_wakes_it() {
        let snapshot = plx_data::pms::HubsSnapshot::empty_for_test();
        let view = snapshot.view();
        let mut slides = IdleSlides::default();
        slides.prepare(view, &plx_ui::fixture::FixtureMeasure);
        assert!(!slides.moving(view, false));
        assert!(slides.moving(view.with_shelf("test", "Test", &[], 1), false));
    }

    #[test]
    fn idle_art_sleeps_while_waiting_for_first_slide_artwork() {
        let snapshot = plx_data::pms::HubsSnapshot::empty_for_test();
        let view = snapshot.view();
        let mut slides = IdleSlides::default();
        slides.push_library_items(vec![sample_movie("lib1", "/art/lib1")]);
        // Wakes once to warm and probe the newly queued front item.
        assert!(slides.moving(view, false));
        slides.prepare(view, &plx_ui::fixture::FixtureMeasure);
        // Once warmed with artwork not yet resident (`current` still None), sleeps until arrival/failure.
        assert!(!slides.moving(view, false));
    }

    #[test]
    fn idle_art_fallback_excludes_seasons_and_collections() {
        let mut movie = sample_movie("m1", "/art/m1");
        movie.kind = plx_data::pms::KIND_MOVIE;
        let mut season = sample_movie("s1", "/art/s1");
        season.kind = plx_data::pms::KIND_SEASON;
        let mut collection = sample_movie("c1", "/art/c1");
        collection.kind = plx_data::pms::KIND_COLLECTION;
        let snapshot = plx_data::pms::HubsSnapshot::empty_for_test();
        let items = [movie.into(), season.into(), collection.into()];
        let view = snapshot.view().with_shelf("recent", "Recent", &items, 1);
        let fallback = collect_hubs_fallback(view, 7);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].rk, "m1");
    }

    #[test]
    fn idle_art_switches_from_home_fallback_to_full_library_without_dropping_current() {
        let mut slides = IdleSlides::with_seed(42);
        slides.queue.push_back(sample_movie("h1", "/art/h1"));
        slides.queue.push_back(sample_movie("h2", "/art/h2"));
        slides.advance(0, Some(None));
        assert_eq!(slides.current.as_ref().unwrap().item.rk, "h1");
        assert!(slides.needs_library_batch());

        slides.push_library_items(
            (1..=12)
                .map(|i| sample_movie(&format!("lib{i}"), &format!("/art/lib{i}")))
                .collect(),
        );
        assert!(!slides.needs_library_batch());
        assert_eq!(slides.current.as_ref().unwrap().item.rk, "h1");
        assert_eq!(slides.queue.front().unwrap().rk, "lib1");
        assert_eq!(slides.queue.len(), 12);

        // Waking drains all unshown library slides for LibraryDeck to redeliver next time.
        let returned = slides.take_unshown_library_items();
        assert_eq!(returned.len(), 12);
        assert!(slides.queue.is_empty());

        // Scope change clears active and queued items so removed servers cannot block playback.
        slides.push_library_items(vec![sample_movie("stale_srv", "/art/stale")]);
        slides.reset_on_scope_change();
        assert!(slides.current.is_none());
        assert!(slides.queue.is_empty());
        assert!(!slides.using_library);
    }

    #[test]
    fn idle_art_holds_matching_single_item_page_until_separator_arrives() {
        let mut slides = IdleSlides::with_seed(9);
        slides.push_library_items(vec![sample_movie("only25", "/art/25")]);
        assert_eq!(slides.queue.len(), 1);
        // Next lap starts with the same 1-item page: held in deferred_seam instead of repeating.
        slides.push_library_items(vec![sample_movie("only25", "/art/25")]);
        assert_eq!(slides.queue.len(), 1);
        assert_eq!(slides.deferred_seam.len(), 1);
        // Once a different page arrives, the separator sits between the two occurrences.
        slides.push_library_items(vec![
            sample_movie("a", "/art/a"),
            sample_movie("b", "/art/b"),
        ]);
        let order: Vec<&str> = slides.queue.iter().map(|m| m.rk.as_str()).collect();
        assert_eq!(order, vec!["only25", "a", "b", "only25"]);
        assert!(slides.deferred_seam.is_empty());
    }

    #[test]
    fn brand_treatment_adapts_to_dark_light_mid_and_split_scenes() {
        let dark = brand_treatment(Some(RegionLuma { mean: 5, p25: 2, p90: 12 }));
        assert_eq!(dark.variant, BrandVariant::WhiteClean, "uniform dark scene uses shadowless white: {dark:?}");
        assert_eq!(dark.top_scrim, 0.0);

        let mid = brand_treatment(Some(RegionLuma { mean: 54, p25: 50, p90: 60 }));
        assert_eq!(mid.variant, BrandVariant::WhiteShadow, "mid-gray scene keeps soft shadow: {mid:?}");
        assert_eq!(mid.top_scrim, 0.0);

        let light = brand_treatment(Some(RegionLuma { mean: 215, p25: 200, p90: 230 }));
        assert_eq!(light.variant, BrandVariant::GraphiteClean, "bright snow/sky uses shadowless graphite: {light:?}");
        assert_eq!(light.top_scrim, 0.0);

        let split = brand_treatment(Some(RegionLuma { mean: 96, p25: 4, p90: 215 }));
        assert_eq!(split.variant, BrandVariant::WhiteShadow);
        assert!(
            split.top_scrim > 0.20 && split.top_scrim <= SPLIT_SCRIM_CEIL,
            "high-contrast split keeps shadowed white + gentle scrim: {split:?}"
        );
    }

    #[test]
    fn idle_art_caption_uses_headline_rung_for_genres() {
        let item = PmsMovie {
            rk: "10".into(),
            title: "Interstellar".into(),
            art: "/art/10".into(),
            year: 2014,
            dur_ns: 169 * 60 * 1_000_000_000,
            genre: Some("Sci-Fi".into()),
            secondary_genre: Some("Drama".into()),
            ..Default::default()
        };
        let runs = plx_ui::draw_census::capture_runs(|| {
            caption(Painter::recording(), &item, PERIOD / 2, &plx_ui::fixture::FixtureMeasure);
        });
        assert!(
            runs.iter().any(|r| r.text.contains("Sci-Fi") && r.size == theme::size::HEADLINE),
            "expected genre line at HEADLINE ({}), got {runs:?}",
            theme::size::HEADLINE
        );
    }

    #[test]
    fn idle_art_camera_covers_screen_even_at_wide_end() {
        for seed in [0, 1, 2, 3, u64::MAX, u64::MAX ^ 2, 0xff00_0000] {
            for step in 0..=100 {
                let r = camera(seed, step as f32 / 100.0);
                assert!(r.x <= 0.0 && r.y <= 0.0 && r.x + r.w >= SCR_W && r.y + r.h >= SCR_H);
            }
        }
    }

    #[test]
    fn dvd_bounce_stays_in_bounds_and_cycles_color_on_every_edge() {
        for seed in [0_u32, 1, 42, 123_456, u32::MAX] {
            let mut prev_pos: Option<(f32, f32)> = None;
            let mut colors_seen = std::collections::BTreeSet::new();
            for step in 0..=600 {
                let ms = step * 100;
                let (r, tint) = dvd_frame(512, 228, ms, seed);
                assert!(
                    r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= SCR_W + 0.01 && r.y + r.h <= SCR_H + 0.01,
                    "seed={seed} ms={ms}: out of bounds {r:?}"
                );
                if let Some((px, py)) = prev_pos {
                    let dx = (r.x - px).abs();
                    let dy = (r.y - py).abs();
                    assert!(
                        dx <= 20.0 && dy <= 20.0,
                        "seed={seed} ms={ms}: discontinuous jump ({dx}, {dy})"
                    );
                }
                prev_pos = Some((r.x, r.y));
                let key = (
                    (tint[0] * 1000.0) as i32,
                    (tint[1] * 1000.0) as i32,
                    (tint[2] * 1000.0) as i32,
                );
                colors_seen.insert(key);
            }
            assert!(
                colors_seen.len() >= 5,
                "seed={seed}: expected multiple DVD colors across bounces, saw {}",
                colors_seen.len()
            );
        }
    }
}

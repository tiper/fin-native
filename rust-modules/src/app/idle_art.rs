//! Foreground inactivity on browse pages and parked playback (paused, terminal error, or
//! decoder-revoked). Nothing here opens a route, changes playback state, or touches the
//! platform's screen saver. The first gesture wakes the existing navigation stack.
use super::idle_art_deck::{
    build_page_spans, feistel_permute, page_coord_at, shuffle_with_seed, splitmix64, DeckEffect,
    DeckEvent, DeckScope, LibraryDeck, PageCoord, SectionSpan, SectionTarget, LIBRARY_PAGE_SIZE,
    PAGES_PER_FETCH,
};
use super::{App, AppArg, HostEvent, PointerEdge};
use plx_data::browse::SecKind;
use plx_data::pms::{parse_item, PmsMovie};
use plx_data::stores::browse::DirectoryView;
use plx_plex::plex::{SectionQuery, SectionTotal, ServerId};
use plx_screens::home::{BrandAssets, IdleSlides};
use plx_ui::consts::{Action, RawKey};
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

const START: u32 = 120_000;
const BLACK: u32 = 600_000;

enum DeckReply {
    Probed {
        generation: u64,
        spans: Vec<SectionSpan>,
        total_pages: u64,
        lap_seed: u64,
        cursor: u64,
        missed: Vec<SectionTarget>,
        items: Vec<PmsMovie>,
    },
    Page {
        generation: u64,
        consumed: u64,
        recovered_counts: Vec<(ServerId, i64, i64)>,
        still_missed: Vec<SectionTarget>,
        items: Vec<PmsMovie>,
    },
}

type JobSlot = Arc<Mutex<Option<DeckReply>>>;

/// Entropy helper called exclusively on background worker threads, never on the main frame loop.
fn worker_urandom_u64() -> Option<u64> {
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom")
        .ok()?
        .read_exact(&mut bytes)
        .ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn eligible_sections(dir: DirectoryView<'_>) -> Vec<SectionTarget> {
    let collect = |predicate: fn(SecKind, bool) -> bool| -> Vec<SectionTarget> {
        let mut out: Vec<SectionTarget> = dir
            .sections()
            .iter()
            .filter_map(|s| {
                let sid = s.sid?;
                predicate(s.kind, s.row.pinned).then_some((sid, s.key))
            })
            .collect();
        out.sort_unstable_by_key(|(sid, key)| (sid.raw(), *key));
        out.dedup();
        out
    };
    let pinned_cinema = collect(|k, pinned| pinned && matches!(k, SecKind::Movie | SecKind::Show));
    if !pinned_cinema.is_empty() {
        return pinned_cinema;
    }
    let all_cinema = collect(|k, _| matches!(k, SecKind::Movie | SecKind::Show));
    if !all_cinema.is_empty() {
        return all_cinema;
    }
    collect(|k, _| matches!(k, SecKind::Video))
}

fn fetch_page_items(page: PageCoord) -> Option<Vec<PmsMovie>> {
    let client = plx_plex::plex::client_for(page.sid)?;
    if !client.has_token() || client.data_io_disabled() || !client.credential_transport_open() {
        return None;
    }
    let query = SectionQuery {
        section_key: page.section_key,
        sort: "titleSort",
        filters: &[],
        start: page.start,
        size: LIBRARY_PAGE_SIZE,
        include_meta: false,
    };
    let mc = client.section_items_query(&query)?;
    Some(
        mc.metadata
            .iter()
            .map(|it| parse_item(it, page.sid))
            .filter(|m| {
                !m.art.is_empty()
                    && matches!(
                        m.kind,
                        plx_data::pms::KIND_MOVIE
                            | plx_data::pms::KIND_SHOW
                            | plx_data::pms::KIND_EPISODE
                    )
            })
            .collect(),
    )
}

fn probe_section_count(sid: ServerId, section_key: i64) -> Option<i64> {
    let client = plx_plex::plex::client_for(sid)?;
    if !client.has_token() || client.data_io_disabled() || !client.credential_transport_open() {
        return None;
    }
    match client.section_total(section_key, &[]) {
        Some(SectionTotal::Count(n)) => Some(n),
        Some(SectionTotal::Ignored) => {
            let mc = client.section_items_query(&SectionQuery {
                section_key,
                sort: "titleSort",
                filters: &[],
                start: 0,
                size: 1,
                include_meta: false,
            })?;
            Some(mc.total_size.max(mc.metadata.len() as i64))
        }
        None => None,
    }
}

/// Executes `LibraryDeck` effects on background workers. Each spawned job gets its own isolated
/// `JobSlot` so a slow worker from a retired scope generation can never overwrite the active slot.
#[derive(Default)]
struct LibraryDeckDriver {
    machine: LibraryDeck,
    seed_counter: u64,
    active_slot: Option<JobSlot>,
}

impl LibraryDeckDriver {
    fn next_seed(&mut self, now: u32) -> u64 {
        self.seed_counter = self.seed_counter.wrapping_add(1);
        splitmix64(
            self.seed_counter
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ (now as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9),
        )
    }

    /// Synchronize the active profile/roster/section scope. Returns `true` when the scope changed
    /// so the caller can clear any active/queued slides referencing removed servers or profiles.
    fn sync_scope(&mut self, scope: DeckScope) -> bool {
        let mut effects = Vec::new();
        self.machine
            .step(DeckEvent::SyncScope { scope }, &mut effects);
        let mut reset = false;
        for effect in effects {
            if matches!(effect, DeckEffect::ScopeReset) {
                self.active_slot = None;
                reset = true;
            }
        }
        reset
    }

    fn return_unshown(&mut self, items: Vec<PmsMovie>) {
        if items.is_empty() {
            return;
        }
        let mut effects = Vec::new();
        self.machine
            .step(DeckEvent::ReturnUnshown { items }, &mut effects);
    }

    fn poll(&mut self, now: u32) -> Vec<PmsMovie> {
        let reply = self
            .active_slot
            .as_ref()
            .and_then(|slot| slot.try_lock().ok().and_then(|mut g| g.take()));
        let Some(reply) = reply else {
            return Vec::new();
        };
        self.active_slot = None;
        let event = match reply {
            DeckReply::Probed {
                generation,
                spans,
                total_pages,
                lap_seed,
                cursor,
                missed,
                items,
            } => DeckEvent::ProbeCompleted {
                generation,
                now,
                spans,
                total_pages,
                lap_seed,
                cursor,
                missed,
                items,
            },
            DeckReply::Page {
                generation,
                consumed,
                recovered_counts,
                still_missed,
                items,
            } => DeckEvent::PageCompleted {
                generation,
                now,
                consumed,
                recovered_counts,
                still_missed,
                items,
            },
        };
        let mut effects = Vec::new();
        self.machine.step(event, &mut effects);
        let mut delivered = Vec::new();
        for effect in effects {
            if let DeckEffect::DeliverItems(items) = effect {
                delivered.extend(items);
            }
        }
        delivered
    }

    /// Ask `LibraryDeck` for the next batch: returns any preserved unshown items immediately, or
    /// spawns a background probe/page worker when more items are needed.
    fn maybe_fetch(&mut self, now: u32) -> Vec<PmsMovie> {
        let seed = self.next_seed(now);
        let mut effects = Vec::new();
        self.machine
            .step(DeckEvent::RequestFetch { now, seed }, &mut effects);
        let mut delivered = Vec::new();
        for effect in effects {
            match effect {
                DeckEffect::ScopeReset => {
                    self.active_slot = None;
                }
                DeckEffect::DeliverItems(items) => {
                    delivered.extend(items);
                }
                DeckEffect::SpawnProbe {
                    generation,
                    seed,
                    targets,
                } => {
                    let slot: JobSlot = Arc::new(Mutex::new(None));
                    let worker_slot = Arc::clone(&slot);
                    if plx_base::task::spawn_small("idle-art-probe", move || {
                        let (spans, total_pages, lap_seed, cursor, missed, items) =
                            catch_unwind(AssertUnwindSafe(move || {
                                let lap_seed = seed ^ worker_urandom_u64().unwrap_or(0);
                                let mut counts = Vec::with_capacity(targets.len());
                                let mut missed = Vec::new();
                                for (sid, key) in targets {
                                    if let Some(total) = probe_section_count(sid, key) {
                                        counts.push((sid, key, total));
                                    } else {
                                        missed.push((sid, key));
                                    }
                                }
                                let (spans, total_pages) = build_page_spans(&counts);
                                let mut cursor: u64 = 0;
                                let mut items = Vec::new();
                                for _ in 0..PAGES_PER_FETCH {
                                    if cursor >= total_pages {
                                        break;
                                    }
                                    let idx = feistel_permute(cursor, total_pages, lap_seed);
                                    cursor = cursor.saturating_add(1);
                                    let Some(page) = page_coord_at(&spans, idx) else {
                                        continue;
                                    };
                                    if let Some(mut fetched) = fetch_page_items(page) {
                                        if !fetched.is_empty() {
                                            shuffle_with_seed(
                                                &mut fetched,
                                                lap_seed ^ page.start as u64,
                                            );
                                            items = fetched;
                                            break;
                                        }
                                    }
                                }
                                (spans, total_pages, lap_seed, cursor, missed, items)
                            }))
                            .unwrap_or_default();
                        let mut g = worker_slot
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        *g = Some(DeckReply::Probed {
                            generation,
                            spans,
                            total_pages,
                            lap_seed,
                            cursor,
                            missed,
                            items,
                        });
                        drop(g);
                        plx_machine::present::wake_from_worker();
                    }) {
                        self.active_slot = Some(slot);
                    } else {
                        let mut retry_fx = Vec::new();
                        self.machine
                            .step(DeckEvent::SpawnFailed { generation, now }, &mut retry_fx);
                    }
                }
                DeckEffect::SpawnPage {
                    generation,
                    seed,
                    candidates,
                    retry_missed,
                } => {
                    let slot: JobSlot = Arc::new(Mutex::new(None));
                    let worker_slot = Arc::clone(&slot);
                    if plx_base::task::spawn_small("idle-art-page", move || {
                        let (consumed, recovered_counts, still_missed, items) =
                            catch_unwind(AssertUnwindSafe(move || {
                                let seed = seed ^ worker_urandom_u64().unwrap_or(0);
                                let mut items = Vec::new();
                                let mut consumed: u64 = 0;
                                for &page in &candidates {
                                    consumed = consumed.saturating_add(1);
                                    if let Some(mut fetched) = fetch_page_items(page) {
                                        if !fetched.is_empty() {
                                            shuffle_with_seed(
                                                &mut fetched,
                                                seed ^ page.start as u64,
                                            );
                                            items = fetched;
                                            break;
                                        }
                                    }
                                }
                                let mut recovered_counts = Vec::new();
                                let mut still_missed = Vec::new();
                                for (sid, key) in retry_missed {
                                    if let Some(total) = probe_section_count(sid, key) {
                                        recovered_counts.push((sid, key, total));
                                    } else {
                                        still_missed.push((sid, key));
                                    }
                                }
                                (consumed, recovered_counts, still_missed, items)
                            }))
                            .unwrap_or_default();
                        let mut g = worker_slot
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        *g = Some(DeckReply::Page {
                            generation,
                            consumed,
                            recovered_counts,
                            still_missed,
                            items,
                        });
                        drop(g);
                        plx_machine::present::wake_from_worker();
                    }) {
                        self.active_slot = Some(slot);
                    } else {
                        let mut retry_fx = Vec::new();
                        self.machine
                            .step(DeckEvent::SpawnFailed { generation, now }, &mut retry_fx);
                    }
                }
            }
        }
        delivered
    }
}

#[derive(Default)]
pub(super) struct Assets {
    brand: Option<BrandAssets>,
    dvd: Option<(u32, i32, i32)>,
    library: LibraryDeckDriver,
}

#[derive(Default)]
pub(super) enum Idle {
    #[default]
    Off,
    Waiting(u32),
    Showing(u32, IdleSlides),
    Dark(u32),
    // The remote can deliver repeats and an Up after the wake Down. Neither belongs
    // to the page. A new Down always wins, even after a lost release.
    Waking(u32, RawKey),
    Clicking(u32),
}

impl Idle {
    fn replace_state(&mut self, next: Self, returned: &mut Vec<PmsMovie>) {
        if let Self::Showing(_, mut slides) = std::mem::replace(self, next) {
            returned.extend(slides.take_unshown_library_items());
        }
    }

    fn handle_input(&mut self, event: &HostEvent, now: u32, returned: &mut Vec<PmsMovie>) -> bool {
        let visible = self.covers_page();
        match event {
            HostEvent::Lifecycle(_) | HostEvent::Quit => {
                self.replace_state(Self::Off, returned);
                false
            }
            // The input ladder still needs the notification to stop edge scrolling.
            HostEvent::Key(key) if key.action() == Some(Action::PointerHidden) => false,
            HostEvent::Key(key) => {
                if let Self::Waking(at, held) = self {
                    if *held != key.pair() {
                        *at = now;
                        return false;
                    }
                }
                if let Self::Clicking(at) = self {
                    *at = now;
                    return false;
                }
                let held =
                    matches!(self, Self::Waking(_, k) if *k == key.pair() && key.state() != 1);
                let next = if (visible || held) && key.state() != 0 {
                    Self::Waking(now, key.pair())
                } else {
                    Self::Waiting(now)
                };
                self.replace_state(next, returned);
                visible || held
            }
            HostEvent::Pointer {
                edge: PointerEdge::Down,
                ..
            } if visible => {
                self.replace_state(Self::Clicking(now), returned);
                true
            }
            HostEvent::Pointer {
                edge: PointerEdge::Move,
                ..
            } if matches!(self, Self::Clicking(_)) => true,
            HostEvent::Pointer {
                edge: PointerEdge::Up,
                ..
            } if matches!(self, Self::Clicking(_)) => {
                self.replace_state(Self::Waiting(now), returned);
                true
            }
            _ => {
                match self {
                    Self::Waking(at, _) | Self::Clicking(at) => *at = now,
                    _ => self.replace_state(Self::Waiting(now), returned),
                }
                visible
            }
        }
    }

    pub(super) fn covers_page(&self) -> bool {
        matches!(self, Self::Showing(..) | Self::Dark(_))
    }

    fn tick(&mut self, now: u32, allowed: bool, seed: u64, returned: &mut Vec<PmsMovie>) -> bool {
        if !allowed {
            // A second input device can open a menu or depress a pointer
            // while the first device still owns a swallowed wake gesture.
            if let Self::Waking(at, _) | Self::Clicking(at) = self {
                *at = now;
                return false;
            }
            let redraw = self.covers_page();
            self.replace_state(Self::Off, returned);
            return redraw;
        }
        match *self {
            Self::Off => self.replace_state(Self::Waiting(now), returned),
            Self::Dark(_) => return false,
            Self::Waiting(start)
            | Self::Waking(start, _)
            | Self::Clicking(start)
            | Self::Showing(start, _) => {
                let age = now.wrapping_sub(start);
                if age >= START && (!self.covers_page() || age >= BLACK) {
                    let next = if age >= BLACK {
                        Self::Dark(now)
                    } else {
                        Self::Showing(start, IdleSlides::with_seed(seed))
                    };
                    self.replace_state(next, returned);
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn slide_time_ms(&self, now: u32) -> Option<u32> {
        match *self {
            Self::Showing(start, _) => Some(now.wrapping_sub(start).saturating_sub(START)),
            Self::Dark(since) => Some(now.wrapping_sub(since)),
            _ => None,
        }
    }
}

pub(super) fn input(app: &mut App, event: &HostEvent, now: u32) -> bool {
    let mut returned = Vec::new();
    let consumed = app.idle_art.handle_input(event, now, &mut returned);
    if !returned.is_empty() {
        app.idle_assets.library.return_unshown(returned);
    }
    consumed
}

/// Show the page again without spending an input on it, and start a new wait.
pub(super) fn uncover(app: &mut App, now: u32) {
    if app.idle_art.covers_page() {
        let mut returned = Vec::new();
        app.idle_art.replace_state(Idle::Waiting(now), &mut returned);
        app.idle_assets.library.return_unshown(returned);
    }
}

fn player_idle_allowed(app: &App) -> bool {
    let ps = &app.player.session;
    match plx_media::player::state(ps) {
        plx_media::player::PlaybackState::Error => true,
        plx_media::player::PlaybackState::Paused | plx_media::player::PlaybackState::Playing => {
            plx_media::player::transport::viewer_paused_for(ps, &app.adapters.player)
                && !plx_media::player::seek_preroll_active(ps)
        }
        plx_media::player::PlaybackState::Idle => {
            app.decoder_parked && app.player.lifecycle.awaiting_load()
        }
        plx_media::player::PlaybackState::Resolving
        | plx_media::player::PlaybackState::Connecting
        | plx_media::player::PlaybackState::Buffering
        | plx_media::player::PlaybackState::Seeking => false,
    }
}

pub(super) fn publish(app: &mut App, now: u32) {
    let route_allowed = match app.pages.top_arg() {
        Some(
            AppArg::Home
            | AppArg::Library
            | AppArg::LibraryRecommended { .. }
            | AppArg::LibraryCollections { .. }
            | AppArg::Watchlist
            | AppArg::Content(_),
        ) => {
            !app.pages.surface_up()
                && !app.player.video_plane_bound
                && plx_media::player::state(&app.player.session)
                    == plx_media::player::PlaybackState::Idle
        }
        // Paused/error/decoder-parked playback stays covered even with a player menu open so a
        // forgotten pause or Tracks/More popover never burns in on OLED panels.
        Some(AppArg::Player) => player_idle_allowed(app),
        _ => false,
    };
    let live_io = matches!(app.rec, super::recorder::Recplay::Off);
    let allowed = app.window_activity.allow_present(true)
        && live_io
        && route_allowed
        && !app.pages.system_keyboard_up()
        && !app.pages.has_pending_navigation()
        && !app.pages.nav.tabs.stack.transition.in_flight()
        && !app.ptr.button_down;
    let seed = app.idle_assets.library.next_seed(now);
    let mut returned = Vec::new();
    let changed = app.idle_art.tick(now, allowed, seed, &mut returned);
    if !returned.is_empty() {
        app.idle_assets.library.return_unshown(returned);
    }
    let mut library_landed = false;
    let moving = match &mut app.idle_art {
        Idle::Showing(start, slides) => {
            let age = now.wrapping_sub(*start);
            let bridge = app.runtime.bridge(&mut app.bridge);
            let views = bridge.views();
            if live_io {
                let scope = DeckScope {
                    profile_scope: views.auth.0.scope.0,
                    roster_gen: plx_plex::plex::server_roster_gen(),
                    targets: eligible_sections(views.directory),
                };
                if app.idle_assets.library.sync_scope(scope) {
                    slides.reset_on_scope_change();
                    library_landed = true;
                }
                let landed = app.idle_assets.library.poll(now);
                if !landed.is_empty() && slides.push_library_items(landed) {
                    library_landed = true;
                }
                if slides.needs_library_batch() {
                    let buffered = app.idle_assets.library.maybe_fetch(now);
                    if !buffered.is_empty() && slides.push_library_items(buffered) {
                        library_landed = true;
                    }
                }
            }
            slides.moving(views.hubs, age >= BLACK - 2000)
        }
        Idle::Dark(_) => true,
        _ => false,
    };
    if changed || library_landed || moving {
        app.pages
            .present
            .note(plx_machine::present::PresentEvent::Wake);
    }
}

// Decode once in the admitted resource window. The textures live with the GL context.
pub(super) fn prepare(app: &mut App) {
    match &mut app.idle_art {
        Idle::Showing(_, slides) => {
            let bridge = app.runtime.bridge(&mut app.bridge);
            slides.prepare(bridge.views().hubs, bridge.measure());
            if app.idle_assets.brand.is_none() {
                let upload = |bytes: &[u8]| {
                    plx_gfx::img::img_decode_owned(bytes).map_or(0, |(w, h, pixels)| {
                        plx_gfx::img::img_upload_rgba(pixels.as_ptr(), w as i32, h as i32)
                    })
                };
                app.idle_assets.brand = Some(BrandAssets {
                    white_clean: upload(include_bytes!("../../../assets/plyn-wordmark-dark.png")),
                    white_shadow: upload(include_bytes!(
                        "../../../assets/plyn-wordmark-dark-shadow.png"
                    )),
                    graphite_clean: upload(include_bytes!(
                        "../../../assets/plyn-wordmark-light.png"
                    )),
                });
            }
        }
        Idle::Dark(_) => {
            if app.idle_assets.dvd.is_none() {
                let bytes = include_bytes!("../../../assets/plyn-dvd.png");
                app.idle_assets.dvd = Some(plx_gfx::img::img_decode_owned(bytes).map_or(
                    (0, 0, 0),
                    |(w, h, pixels)| {
                        let tex =
                            plx_gfx::img::img_upload_rgba(pixels.as_ptr(), w as i32, h as i32);
                        (tex, w as i32, h as i32)
                    },
                ));
            }
        }
        _ => {}
    }
}

pub(super) fn draw(idle: &mut Idle, ms: u32, assets: &Assets, bridge: &super::bridge::Bridge<'_>) {
    plx_gfx::gfx::frame_clear(0.0, 0.0, 0.0);
    match idle {
        Idle::Showing(_, slides) => {
            let opacity = plx_ui::xfade::smooth(ms as f32 / 800.0)
                * plx_ui::xfade::smooth((BLACK - START - ms) as f32 / 2000.0);
            slides.draw(
                bridge.views().hubs,
                bridge.measure(),
                ms,
                assets.brand.unwrap_or_default(),
                opacity,
            );
        }
        Idle::Dark(since) => {
            let (tex, w, h) = assets.dvd.unwrap_or((0, 0, 0));
            plx_screens::home::draw_dvd(tex, w, h, ms, *since);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie(sid: ServerId, rk: &str) -> PmsMovie {
        PmsMovie {
            sid,
            rk: rk.into(),
            title: format!("Item {rk}"),
            art: format!("/art/{rk}"),
            ..Default::default()
        }
    }

    #[test]
    fn library_deck_driver_isolates_retired_generation_slots() {
        let s1 = ServerId::from_raw(1);
        let mut driver = LibraryDeckDriver::default();
        assert!(driver.sync_scope(DeckScope {
            profile_scope: 1,
            roster_gen: 1,
            targets: vec![(s1, 1)],
        }));
        assert!(!driver.sync_scope(DeckScope {
            profile_scope: 1,
            roster_gen: 1,
            targets: vec![(s1, 1)],
        }));
        // Simulate gen 1 probe in flight with its own job slot.
        let mut fx = Vec::new();
        driver
            .machine
            .step(DeckEvent::RequestFetch { now: 100, seed: 1 }, &mut fx);
        let gen1 = match fx.pop() {
            Some(DeckEffect::SpawnProbe { generation, .. }) => generation,
            _ => panic!("expected SpawnProbe"),
        };
        let slot1: JobSlot = Arc::new(Mutex::new(None));
        driver.active_slot = Some(Arc::clone(&slot1));

        // Scope switches to profile 2 while gen 1 is still in flight; gen 1's slot is detached.
        assert!(driver.sync_scope(DeckScope {
            profile_scope: 2,
            roster_gen: 1,
            targets: vec![(s1, 1)],
        }));
        assert!(driver.active_slot.is_none());

        // Start gen 2 probe on a fresh slot.
        driver
            .machine
            .step(DeckEvent::RequestFetch { now: 200, seed: 2 }, &mut fx);
        let gen2 = match fx.pop() {
            Some(DeckEffect::SpawnProbe { generation, .. }) => generation,
            _ => panic!("expected gen2 SpawnProbe"),
        };
        let slot2: JobSlot = Arc::new(Mutex::new(None));
        driver.active_slot = Some(Arc::clone(&slot2));

        // Gen 2 finishes first, THEN retired gen 1 finishes and writes to its detached slot1.
        let (spans, total_pages) = build_page_spans(&[(s1, 1, 24)]);
        *slot2.lock().unwrap() = Some(DeckReply::Probed {
            generation: gen2,
            spans: spans.clone(),
            total_pages,
            lap_seed: 2,
            cursor: 1,
            missed: vec![],
            items: vec![movie(s1, "gen2_item")],
        });
        *slot1.lock().unwrap() = Some(DeckReply::Probed {
            generation: gen1,
            spans,
            total_pages,
            lap_seed: 1,
            cursor: 1,
            missed: vec![],
            items: vec![movie(s1, "stale_gen1_item")],
        });

        let delivered = driver.poll(300);
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].rk, "gen2_item");
        assert!(driver.active_slot.is_none());
    }

    #[test]
    fn idle_art_eats_the_entire_wake_gesture_only() {
        use plx_machine::machine::Edge;
        use plx_ui::consts::Action;
        let s1 = ServerId::from_raw(1);
        let mut slides = IdleSlides::with_seed(1);
        slides.push_library_items(vec![movie(s1, "1"), movie(s1, "2")]);
        let mut idle = Idle::Showing(0, slides);
        let mut returned = Vec::new();
        let ok = |edge| {
            HostEvent::Key(super::super::KeyPress::new(Some(Action::Ok), edge, None).unwrap())
        };
        let hidden = HostEvent::Key(
            super::super::KeyPress::new(Some(Action::PointerHidden), Edge::Down, None).unwrap(),
        );
        assert!(!idle.handle_input(&hidden, START, &mut returned));
        assert!(matches!(idle, Idle::Showing(..)));
        assert!(returned.is_empty());
        assert!(idle.handle_input(&ok(Edge::Down), START, &mut returned));
        // Waking out of Showing returns all unshown library slides to the caller.
        assert_eq!(returned.len(), 2);
        assert!(!idle.handle_input(
            &HostEvent::Pointer {
                x: 1.0,
                y: 1.0,
                edge: PointerEdge::Move,
            },
            START + 20,
            &mut returned,
        ));
        assert!(!idle.tick(START + 30, false, 1, &mut returned));
        assert!(!idle.handle_input(&hidden, START + 40, &mut returned));
        assert!(idle.handle_input(&ok(Edge::Repeat), START + 50, &mut returned));
        assert!(idle.handle_input(&ok(Edge::Up), START + 60, &mut returned));
        assert!(!idle.handle_input(&ok(Edge::Down), START + 200, &mut returned));
        let click = |edge| HostEvent::Pointer {
            x: 100.0,
            y: 120.0,
            edge,
        };
        idle = Idle::Dark(BLACK);
        assert!(idle.handle_input(&click(PointerEdge::Down), BLACK, &mut returned));
        assert!(idle.handle_input(&click(PointerEdge::Move), BLACK + 10, &mut returned));
        assert!(idle.handle_input(&click(PointerEdge::Up), BLACK + 20, &mut returned));
        assert!(!idle.handle_input(&click(PointerEdge::Down), BLACK + 30, &mut returned));
    }

    #[test]
    fn idle_art_rearms_after_background_and_tracks_dark_elapsed_time() {
        let mut idle = Idle::Off;
        let mut returned = Vec::new();
        let t = u32::MAX - 500;
        assert!(!idle.tick(t, true, 1, &mut returned));
        assert!(!idle.tick(t.wrapping_add(START - 1), true, 1, &mut returned));
        assert!(idle.tick(t.wrapping_add(START), true, 1, &mut returned));
        assert!(idle.tick(t.wrapping_add(START + 1), false, 1, &mut returned));
        assert!(!idle.tick(START, true, 1, &mut returned));
        assert!(idle.tick(START + BLACK, true, 1, &mut returned));
        assert_eq!(idle.slide_time_ms(START + BLACK), Some(0));
        assert_eq!(idle.slide_time_ms(START + BLACK + 250), Some(250));
        assert!(!idle.tick(START + BLACK + 1, true, 1, &mut returned));
        assert!(idle.handle_input(&HostEvent::Wheel { dy: 1 }, START + BLACK + 2, &mut returned));
        assert!(!idle.handle_input(&HostEvent::Wheel { dy: 1 }, START + BLACK + 3, &mut returned));
    }
}

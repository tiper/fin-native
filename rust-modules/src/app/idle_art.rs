//! Foreground inactivity on browse pages and parked playback (paused, terminal error, or
//! decoder-revoked). Nothing here opens a route, changes playback state, or touches the
//! platform's screen saver. The first gesture wakes the existing navigation stack.
use super::{App, AppArg, HostEvent, PointerEdge};
use plx_screens::home::IdleSlides;
use plx_ui::consts::{Action, RawKey};

const START: u32 = 120_000;
const BLACK: u32 = 600_000;

#[derive(Default)]
pub(super) struct Assets {
    brand: Option<u32>,
    dvd: Option<(u32, i32, i32)>,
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
    pub(super) fn input(&mut self, event: &HostEvent, now: u32) -> bool {
        let visible = self.covers_page();
        match event {
            HostEvent::Lifecycle(_) | HostEvent::Quit => {
                *self = Self::Off;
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
                *self = if (visible || held) && key.state() != 0 {
                    Self::Waking(now, key.pair())
                } else {
                    Self::Waiting(now)
                };
                visible || held
            }
            HostEvent::Pointer {
                edge: PointerEdge::Down,
                ..
            } if visible => {
                *self = Self::Clicking(now);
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
                *self = Self::Waiting(now);
                true
            }
            _ => {
                match self {
                    Self::Waking(at, _) | Self::Clicking(at) => *at = now,
                    _ => *self = Self::Waiting(now),
                }
                visible
            }
        }
    }

    pub(super) fn covers_page(&self) -> bool {
        matches!(self, Self::Showing(..) | Self::Dark(_))
    }

    fn tick(&mut self, now: u32, allowed: bool) -> bool {
        if !allowed {
            // A second input device can open a menu or depress a pointer
            // while the first device still owns a swallowed wake gesture.
            if let Self::Waking(at, _) | Self::Clicking(at) = self {
                *at = now;
                return false;
            }
            let redraw = self.covers_page();
            *self = Self::Off;
            return redraw;
        }
        match *self {
            Self::Off => *self = Self::Waiting(now),
            Self::Dark(_) => return false,
            Self::Waiting(start)
            | Self::Waking(start, _)
            | Self::Clicking(start)
            | Self::Showing(start, _) => {
                let age = now.wrapping_sub(start);
                if age >= START && (!self.covers_page() || age >= BLACK) {
                    *self = if age >= BLACK {
                        Self::Dark(now)
                    } else {
                        Self::Showing(start, IdleSlides::default())
                    };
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
    let allowed = app.window_activity.allow_present(true)
        && matches!(app.rec, super::recorder::Recplay::Off)
        && route_allowed
        && !app.pages.system_keyboard_up()
        && !app.pages.has_pending_navigation()
        && !app.pages.nav.tabs.stack.transition.in_flight()
        && !app.ptr.button_down;
    let changed = app.idle_art.tick(now, allowed);
    let moving = match &app.idle_art {
        Idle::Showing(start, slides) => {
            let age = now.wrapping_sub(*start);
            let bridge = app.runtime.bridge(&mut app.bridge);
            slides.moving(bridge.views().hubs, age >= BLACK - 2000)
        }
        Idle::Dark(_) => true,
        _ => false,
    };
    if changed || moving {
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
                let bytes = include_bytes!("../../../assets/plyn-wordmark.png");
                app.idle_assets.brand = Some(
                    plx_gfx::img::img_decode_owned(bytes).map_or(0, |(w, h, pixels)| {
                        plx_gfx::img::img_upload_rgba(pixels.as_ptr(), w as i32, h as i32)
                    }),
                );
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
                assets.brand.unwrap_or(0),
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
    #[test]
    fn idle_art_eats_the_entire_wake_gesture_only() {
        use plx_machine::machine::Edge;
        use plx_ui::consts::Action;
        let mut idle = Idle::Showing(0, Default::default());
        let ok = |edge| {
            HostEvent::Key(super::super::KeyPress::new(Some(Action::Ok), edge, None).unwrap())
        };
        let hidden = HostEvent::Key(
            super::super::KeyPress::new(Some(Action::PointerHidden), Edge::Down, None).unwrap(),
        );
        assert!(!idle.input(&hidden, START));
        assert!(matches!(idle, Idle::Showing(..)));
        assert!(idle.input(&ok(Edge::Down), START));
        assert!(!idle.input(
            &HostEvent::Pointer {
                x: 1.0,
                y: 1.0,
                edge: PointerEdge::Move,
            },
            START + 20
        ));
        assert!(!idle.tick(START + 30, false));
        assert!(!idle.input(&hidden, START + 40));
        assert!(idle.input(&ok(Edge::Repeat), START + 50));
        assert!(idle.input(&ok(Edge::Up), START + 60));
        assert!(!idle.input(&ok(Edge::Down), START + 200));
        let click = |edge| HostEvent::Pointer {
            x: 100.0,
            y: 120.0,
            edge,
        };
        idle = Idle::Dark(BLACK);
        assert!(idle.input(&click(PointerEdge::Down), BLACK));
        assert!(idle.input(&click(PointerEdge::Move), BLACK + 10));
        assert!(idle.input(&click(PointerEdge::Up), BLACK + 20));
        assert!(!idle.input(&click(PointerEdge::Down), BLACK + 30));
    }

    #[test]
    fn idle_art_rearms_after_background_and_tracks_dark_elapsed_time() {
        let mut idle = Idle::Off;
        let t = u32::MAX - 500;
        assert!(!idle.tick(t, true));
        assert!(!idle.tick(t.wrapping_add(START - 1), true));
        assert!(idle.tick(t.wrapping_add(START), true));
        assert!(idle.tick(t.wrapping_add(START + 1), false));
        assert!(!idle.tick(START, true));
        assert!(idle.tick(START + BLACK, true));
        assert_eq!(idle.slide_time_ms(START + BLACK), Some(0));
        assert_eq!(idle.slide_time_ms(START + BLACK + 250), Some(250));
        assert!(!idle.tick(START + BLACK + 1, true));
        assert!(idle.input(&HostEvent::Wheel { dy: 1 }, START + BLACK + 2));
        assert!(!idle.input(&HostEvent::Wheel { dy: 1 }, START + BLACK + 3));
    }
}

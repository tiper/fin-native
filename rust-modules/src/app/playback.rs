//! Playback orchestration from the app core's side: the scrub/seek/position accessors, the
//! start/exit/finish of a playback, and the performers behind the requests the player page raises
//! ([`player_requests`]). Moved out of `app.rs` verbatim in phase 1a (a pure move; `pub(crate)`
//! widening only).
//!
//! **The HUD's timer, its cursor, the scrub gesture and the repeat gates are no longer here.**
//! Restructure phase 9 moved them into the player's own `Screen` instance
//! (`plx_screens::player`), with the types and the pure predicates in
//! `plx_screens::player::input`; this module re-exports the few names the loop still spells
//! unqualified. What that changed for a reader of the code below: `hud_until()`/`set_hud`/
//! `extend_hud`/`scrub()`/`set_scrub` are gone as free functions, because the values they read and
//! wrote are fields of a screen now (§2.3), and every arm that touches them takes that screen.
//!
//! **And the player's KEY HANDLERS are no longer here either** (phase 12, PX-PLAYER).
//! `key_player_failed`, `key_player_updown`, `key_scrub` and `seed_scrub` are deleted, not moved:
//! `PlayerScreen::step` had been answering the same keys through the dispatcher since the page
//! began reporting `FocusSource::Engine`, and these four went on writing that page's `hud`/`scrub`
//! from the loop beside it. What is left of the player here is the half a screen may not do —
//! [`commit_seek`], [`exit_player`], [`activate_stand_in`], the transport toggle — each reached
//! through a `PlayerReq`.

use super::*;
pub(super) mod queue_transport;
// The list is what the LOOP still spells, and phase 12 (PX-PLAYER) is why it is short: the scrub
// gesture's constants and its two pure policies (`scrub_press`, `failed_key_action`) are read by
// `screens::player` alone now, so re-exporting them here would be this module claiming a
// vocabulary it no longer uses.
pub(crate) use plx_screens::player::input::{
    HudNav, HudState, HUD_HEADLESS_MS, HUD_LINGER_MS,
};
// The modal repeat cadence is `screens::registry`'s (phase 10 merge): the item context menu is a
// surface of its own family and needs the same gate, so it is shared vocabulary rather than the
// player's. `App::modal_repeat` still reaches it through this re-export.
pub(crate) use plx_screens::registry::RepeatGate;


/// The foreground restore of a paused film still owes its re-pause: the session's readout holds it
/// (`ReadoutEvent::ResumePending`, closed with the preroll).
#[inline]
#[cfg(feature = "play-feed")]
pub(crate) fn resume_pend(ps: &plx_media::route::PlaybackSession) -> bool {
    ps.readout().resume_pend()
}
#[inline]
pub(crate) fn dur(ps: &plx_media::route::PlaybackSession) -> Option<i64> {
    plx_media::player::duration_ns(ps)
}
#[inline]
pub(crate) fn playpos(ps: &plx_media::route::PlaybackSession) -> Option<i64> {
    plx_media::player::playpos_ns(ps)
}
/// The playhead the user INTENDED, which is not always the one being published. While a seek is
/// still resolving (request → reopen → prime → Play) `playpos()` keeps reporting the PRE-seek spot,
/// so anything that snapshots "where are we?" inside that window snapshots the position the user
/// just left. The rule — an in-flight seek target wins, else the published position — was open-coded
/// at each reader that remembered it (the scrub seed below; the HUD's frozen playhead in
/// `appkit/player_hud/state.rs`) and simply MISSING at the one that did not: the OS-background save took a bare
/// `playpos()`, so backgrounding right after a seek stored the pre-seek spot and the foreground
/// restore replayed from there — and teardown clears the pending target, so nothing self-corrected.
/// Use this at every reader that means "where the user is"; keep the raw `playpos()` only where the
/// PUBLISHED position is the point (the re-pause gate, which is already behind `seek_pending() < 0`,
/// and the heartbeat's `pos=`, which the harness grades real playback progress from).
#[inline]
pub(crate) fn intended_pos(ps: &plx_media::route::PlaybackSession) -> i64 {
    plx_media::player::intended_pos_ns(ps)
}
#[inline]
#[cfg(feature = "play-feed")]
pub(crate) fn frames(ps: &plx_media::route::PlaybackSession) -> Option<i32> {
    plx_media::player::frames(ps)
}
#[inline]
#[cfg(feature = "play-feed")]
pub(crate) fn seek_pending(ps: &plx_media::route::PlaybackSession) -> Option<i64> {
    plx_media::player::seek_pending(ps)
}
#[inline]
pub(crate) fn request_seek(ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter, x: i64) {
    let _ = pa.request_seek(ps, x);
}
/// Commit a scrub to `target` and clear the preview. This is a bare seek: if the film is PAUSED
/// the media layer keeps it logically paused — the pump opens the bounded seek-preroll feed
/// override when it arms the seek, lets the landed frame decode with the transport still saying
/// Paused, and re-pauses on the landing (its `settle_paused_seek`), so no
/// caller has to know about the gate.
pub(crate) fn commit_seek(ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter, target: i64) {
    plx_telemetry::diag::event(plx_telemetry::diag::schema::DiagEvent::FeatureUsed {
        feature: plx_telemetry::diag::schema::Feature::Seek,
    });
    request_seek(ps, pa, target);
}
#[inline]
#[cfg(feature = "play-feed")]
pub(crate) fn is_started(ps: &plx_media::route::PlaybackSession) -> Option<bool> {
    plx_media::player::is_started(ps)
}

// ---- the route vocabulary, and the pure questions asked ABOUT a route -------------------------
//
// These are pure functions of a `Route` that read and write no app state, which is what lets
// `route_tests` at the bottom of this file grade them — and grading them is the point, because they
// decide things that have shipped wrong (the teardown rule below, twice), and a `Route` that only
// exists inside the run loop's body is a decision no host test can reach. The loop still owns every
// VALUE — `route` is a local, the trail is a local.

enum MoreTarget<'a> {
    Pages(&'a mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>),
    #[cfg(any(test, feature = "devtriggers", all(feature = "test-support", feature = "sim", feature = "play-feed")))]
    Present(&'a mut plx_machine::present::Present),
}

/// Perform what the `…` popover reported. Shared by the OK key and the pointer click, so
/// the two paths can never come to disagree about what a row does.
#[cfg(all(feature = "test-support", feature = "sim", feature = "play-feed"))]
pub(crate) fn apply_more_action(ps: &mut plx_media::route::PlaybackSession, pa: &mut plx_media::player::adapter::PlayerAdapter, bridge: &mut super::bridge::Bridge, a: plx_appkit::more_menu::Action, present: &mut plx_machine::present::Present) {
    apply_more_action_with_pages(ps, pa, bridge, MoreTarget::Present(present), a);
}

fn apply_more_action_with_pages(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    bridge: &mut super::bridge::Bridge,
    target: MoreTarget<'_>,
    a: plx_appkit::more_menu::Action,
) {
    match a {
        plx_appkit::more_menu::Action::ToggleStats => crate::app::diagnostics::toggle(),
        // A rung of the playback-quality ladder — a routing POLICY, not a number handed to a
        // running stream. Not deferred either: `route::set_quality` re-asks the routing question
        // for the playback on screen and reloads only when the answer changed.
        plx_appkit::more_menu::Action::SetQuality(q) => {
            apply_quality_with_pages(ps, pa, bridge, target, q);
        }
        plx_appkit::more_menu::Action::SetSpeed(r) if bridge.watch_party_takes_presses() => {
            if super::watch_party_player::applies_rate(ps, r) {
                bridge.watch_party_route(super::clock::now(), super::watch_party::Press::Rate { permille: r });
            }
        }
        // A URI speed pick re-resolves the same source for a Feed-capable executor. The common
        // route request owns its new bounded episode; missing clock or pause evidence refuses
        // the edit before replacing anything. Feed keeps its in-place rate-reload path.
        plx_appkit::more_menu::Action::SetSpeed(r) => {
            if ps.attempt_view().backend() == Some(plx_media::player::attempt_view::Backend::Uri) {
                if plx_media::player::speed_offer(ps).contains(&r) {
                    let position = plx_media::player::intended_pos_known_ns(ps);
                    let paused = pa.backend_viewer_paused();
                    let _ = plx_media::route::request_viewer_reconfigure(ps, bridge.metadata_mut(),
                        plx_media::route::ViewerReconfigure::Speed(r), position, paused);
                }
            } else {
                pa.set_play_rate(ps, r);
            }
        }
        // Lab builds only. Nothing about playback changes: the snapshot is taken and the toast
        // reports, over whatever the player is doing.
        plx_appkit::more_menu::Action::SendDiagnostics => crate::lab::request_upload("menu", ps, pa),
        // A folded row is a HUD command, and the overlay asks for it as `PlayerReq::Command` (the one performer,
        // `perform_hud_command`), never as `PlayerReq::More`.
        plx_appkit::more_menu::Action::Hud(_) | plx_appkit::more_menu::Action::None | plx_appkit::more_menu::Action::OpenWatchParty => {}
    }
}

#[cfg(any(test, feature = "devtriggers"))]
pub(super) fn apply_quality(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    bridge: &mut super::bridge::Bridge,
    quality: plx_media::route::Quality,
    present: &mut plx_machine::present::Present,
) -> bool {
    apply_quality_with_pages(ps, pa, bridge, MoreTarget::Present(present), quality)
}

fn apply_quality_with_pages(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    bridge: &mut super::bridge::Bridge,
    mut target: MoreTarget<'_>,
    quality: plx_media::route::Quality,
) -> bool {
    if plx_media::player::server_stop_applies(ps) {
        return false;
    }
    // A terminal Engine never reaches pump's pending-retranscode arm, and a `/decision`
    // refusal has no Engine at all.  Persist the pick first, then make a fresh playback
    // request at the same user-visible position.  Selecting the already-active rung is
    // therefore the promised plain Retry.
    //
    // The discriminator is the STATE, not "a failure is recorded": the dev trigger records one over a playing session,
    // whose rung is the live ladder's.
    let failed = matches!(plx_media::player::state(ps), plx_media::player::PlaybackState::Error);
    if failed {
        // A rung on a failure is a recovery, through the one door: the viewer's choice is taken (`true`) whether or
        // not the retry could start, and refused (`false`) only where the failure does not offer a rung.
        let recovered = match &mut target {
            MoreTarget::Pages(pages) => perform_recovery_with_pages(
                ps, pa, bridge.metadata_mut(), Some(pages),
                plx_media::player::Recovery::PickQuality(quality), || {},
            ),
            #[cfg(any(test, feature = "devtriggers", all(feature = "test-support", feature = "sim", feature = "play-feed")))]
            MoreTarget::Present(_) => perform_recovery_with_pages(
                ps, pa, bridge.metadata_mut(), None,
                plx_media::player::Recovery::PickQuality(quality), || {},
            ),
        };
        match recovered {
            Recovered::Started => {
                let present = match target {
                    MoreTarget::Pages(pages) => &mut pages.present,
                    #[cfg(any(test, feature = "devtriggers", all(feature = "test-support", feature = "sim", feature = "play-feed")))]
                    MoreTarget::Present(present) => present,
                };
                present.note_in_scope(
                    plx_machine::present::Scope::Page,
                    plx_machine::present::PresentEvent::Damage(plx_machine::present::Provenance::Input),
                );
            }
            Recovered::Kept => {}
            Recovered::Refused => return false,
        }
    } else {
        return plx_media::route::set_quality(ps, quality);
    }
    true
}

/// How a recovery ended ([`perform_recovery`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Recovered {
    /// The failed attempt was replaced: a new resolve of the request is in flight.
    Started,
    /// The recovery was taken and what it writes was written, but the retry could not start (nothing to resolve
    /// again, or the failed attempt could not be stopped). A track pick stays held for *Try again*.
    Kept,
    /// Nothing was done: a server's stop ended the playback, or the failure does not offer the recovery.
    Refused,
}

/// **Perform one of the failure read-out's recoveries** (`player::Recovery`): the ONE performer of *Try again*,
/// *Play automatically*, a rung picked on the failure and a track pick made on the failure screen. The same steps in
/// the same order whichever it is:
///
/// 1. a server's stop ended the playback: nothing is written or retried ([`Recovered::Refused`]);
/// 2. [`plx_media::route::begin_recovery`] (the door) refuses what the failure's row does not offer, holds a track
///    pick on the session and answers the retry's overrides;
/// 3. the recovery's preference write, ahead of the retry because the resolve reads it: Auto for *Play automatically*
///    (the one write door, `route::choose`, `How::Optimistic`: the live cell published ONCE and the seated profile's
///    record saved behind it, which a failed save only logs) or the rung for a quality pick;
/// 4. the retry itself ([`retry_failed_playback`]).
pub(crate) fn perform_recovery(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore,
    recovery: plx_media::player::Recovery,
) -> Recovered {
    perform_recovery_with(ps, pa, meta, recovery, || {})
}

/// [`perform_recovery`] with `accepted`: the caller's own writes for a recovery, run only once the door has accepted
/// it and ahead of the retry (after step 3). A server stop or a refusal runs none of it, so a refused recovery writes
/// nothing. The failure screen's track pick queues its selection PUT here.
pub(crate) fn perform_recovery_with(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore,
    recovery: plx_media::player::Recovery,
    accepted: impl FnOnce(),
) -> Recovered {
    perform_recovery_with_pages(ps, pa, meta, None, recovery, accepted)
}

pub(crate) fn perform_recovery_with_pages(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore,
    pages: Option<&mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>>,
    recovery: plx_media::player::Recovery,
    accepted: impl FnOnce(),
) -> Recovered {
    use plx_media::player::Recovery;
    if plx_media::player::server_stop_applies(ps) {
        return Recovered::Refused;
    }
    if let Some(pages) = pages {
        if !super::run::admit_door_play_with_replace(pages, false, crate::app::clock::now(), false, || {
            Some(super::PendingExtensionPlay::Recovery(recovery.clone()))
        }) {
            return Recovered::Refused;
        }
    }
    let live = plx_media::player::live_offers(ps, meta.view());
    // The file the failed attempt landed on, from the versions the panel listed: a pick of it repeats a refusal.
    let failed_media = plx_media::route::attempt_media(
        ps, meta.view().failed_versions(plx_media::route::cur_sid(ps), &plx_media::route::cur_rk(ps)).unwrap_or(&[]));
    let Ok(overrides) = plx_media::route::begin_recovery(ps, live, failed_media, &recovery) else {
        return Recovered::Refused;
    };
    if let Some(mode) = overrides.direct_play {
        // PERSISTENT, deliberately, not a one-shot: Force (or Disabled) is what made the play fail, and it would make
        // the next unsupported file fail the same way. A pick of the SEATED profile: it resets that profile's mode and
        // no other's, and with nobody seated the door refuses the save and the pick stands live only.
        plx_media::route::choose::<plx_plex::plex::session::DirectPlayModePref>(mode, plx_media::route::How::Optimistic(None));
    }
    if let Recovery::PickQuality(quality) = recovery {
        plx_media::route::set_quality_for_retry(quality);
    }
    accepted();
    if retry_failed_playback(ps, pa, meta, overrides) { Recovered::Started } else { Recovered::Kept }
}

/// Replace a terminal attempt with a new resolve of the same Plex item.
///
/// This is a REAL stop followed by a new request, not an Engine reload: it covers the pre-flight
/// refusal which never created an Engine, retires a failed server transcode when there was one,
/// and gives telemetry two honest attempts.  The descriptor lives in `route`; the app owns only
/// the current playhead and the Engine lifecycle.
///
/// `overrides` is what the viewer's recovery changes about the retry ([`plx_media::route::begin_recovery`] answers it):
/// the Direct Play mode it resolves under (`None` keeps the failed attempt's own: a retry is the SAME request) and
/// why the viewer asked (`AttemptOrigin`: a Retry press, a quality pick, a track pick), which rides to the error
/// report of the attempt this starts, the next open of the same session. Private: a retry is only ever a
/// recovery, performed by [`perform_recovery`].
fn retry_failed_playback(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore,
    overrides: plx_media::player::RetryOverrides,
) -> bool {
    // URL/dev-trigger playback has no Plex descriptor.  Check BEFORE teardown: extinguishing its
    // Error Engine and only then discovering it cannot be rebuilt would replace an actionable
    // read-out with an idle black frame.
    if plx_media::player::server_stop_applies(ps) {
        return false;
    }
    if !plx_media::route::can_retry_current_play(ps) {
        log("playback retry: current source has no reusable Plex request");
        return false;
    }
    // A terminal error can race a seek whose requested target has not landed.  Resume what the
    // viewer asked for, not the last frame the dying Engine happened to publish.  If an earlier
    // retry was refused before presenting anything, retain its target too: the stopped Engine now
    // reports zero and must not send a second quality attempt back to the beginning.
    let resume_ns = intended_pos(ps)
        .max(plx_media::route::unpresented_resume_ns(ps))
        .max(0);
    if !plx_media::player::stop_for_replacement(ps, pa) {
        return false;
    }
    if plx_media::route::retry_current_play(ps, meta, resume_ns, overrides) {
        true
    } else {
        log("playback retry: current source cannot be resolved again");
        false
    }
}

/// **Where a session that is STARTING returns to** — the whole of what `app::nav::Origin` was,
/// once the origin became an `EntryId` rather than a described page.
///
/// It carried an `Origin::From(Node)` — a whole history entry, re-derived from the live stores at
/// every launch site by `origin_here` — because a `Route` names a KIND of page and BACK has to
/// land on the RIGHT one. The container already holds the right one: it is the entry on top when
/// Play was pressed, which is why this is a two-value CHOICE now rather than a payload.
///
/// [`Self::Unchanged`] is the auto-advance rule and the reason this is not a bool at a call site:
/// `play_up_next` starts a new item while the player is already up (so "the page on screen" is the
/// player, and the user chose nothing), and a PLAY key that resumes a session the app-switch
/// lifecycle suspended is resuming the same session from a page it was never launched from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Origin {
    /// A fresh launch: Stop/BACK/EOS lands on the page that is on top right now.
    Here,
    /// Keep whatever the live session already returns to.
    Unchanged,
}

/// **Put the player on the page stack, and record where BACK, Stop and EOS land** (§5.1).
///
/// The origin is the entry that is on top RIGHT NOW — the page the user pressed Play on — seeded
/// for the mount the push performs and read back off the mounted screen at the exit. It replaces
/// `App.play_from: Node` plus `enter_node` plus `Trail::ensure`, which between them said "re-derive
/// a page from a remembered description, then make the history agree".
///
/// **An auto-advance is not a navigation, and this is where that is decided.** `NavOp::Push`
/// always MINTS an entry — it has no reuse rule (`NavStack::apply`) — so re-entering with the
/// player already on top would stack a SECOND player over the first, mount a fresh screen that
/// consumed no seed, and land the exit on Home from the second episode of every chain. The page
/// the user is standing on has not changed; only the media has. `Origin::Unchanged` says the same
/// thing about the SEED, and the two agree at every call site; both are stated because they are
/// answers to different questions (which page is on top, and whose choice this was).
///
/// Its own function so that the page-level half of the ritual is reachable without an engine —
/// `player_return_tests` drives exactly this, over a real container.
pub(crate) fn enter_player(
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
    from: Origin,
    ret: Option<plx_ui::screen::ReturnState<u32, plx_screens::registry::PageMemory>>,
) {
    // …or already on its way: a Play inside the push's own dip-out finds the page it pressed on
    // still the committed top, and re-seeding from it would leave a seed no mount ever spends
    // (the pending push is inert against its twin, `NavStack::is_inert`) for the next player
    // mount to pick up as its origin.
    let already_up = pages
        .nav
        .top_page()
        .map(|e| matches!(e.arg, AppArg::Player))
        .unwrap_or(false)
        || super::bridge::player_arriving(pages);
    if already_up {
        return;
    }
    if matches!(from, Origin::Here) {
        if let Some(entry) = pages.nav.top_page() {
            bridge.seed_player_origin(plx_screens::player::Origin {
                entry: entry.id,
                instance: entry.inst.as_ref().map(|i| i.id),
            });
        }
    }
    match ret {
        Some(ret) => super::bridge::nav_push_with_return(pages, AppArg::Player, ret),
        None => super::bridge::nav_push(pages, AppArg::Player),
    }
}

/// The ONE start-playback ritual (detail OK, home episode OK, and the plxnative-autoplay/
/// -detailplay/-play dev triggers all share it): arm the resume point BEFORE the first
/// Load (direct-play av_seek / transcode &offset restart), start the engine, record the
/// Stop/BACK/EOS return target, reset the HUD focus cursor, and show the HUD. A missed step
/// here used to silently fork behavior between the interactive and headless paths.
pub(crate) fn start_playback(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    resume_ns: i64,
    from: Origin,
    hud_ms: u32,
    ret: Option<plx_ui::screen::ReturnState<u32, plx_screens::registry::PageMemory>>,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) -> bool {
    start_playback_with(ps, pa, resume_ns, from, hud_ms, ret, pages, bridge, &mut LivePlaybackResources)
}

/// Resource effects below launch policy. Implementations receive no navigation, origin, or
/// return state: acceptance cannot invent where a session returns to.
pub(super) trait PlaybackResources {
    fn request_movie(&mut self, ps: &mut plx_media::route::PlaybackSession,
        meta: &mut plx_data::stores::metadata::MetadataStore, item: &plx_data::pms::PmsMovie,
        version: Option<plx_plex::plex::MediaId>) -> bool;
    fn request_episode(&mut self, ps: &mut plx_media::route::PlaybackSession,
        meta: &mut plx_data::stores::metadata::MetadataStore, rk: &str,
        version: Option<plx_plex::plex::MediaId>) -> bool;
    fn describe_movie(&mut self, meta: &mut plx_data::stores::metadata::MetadataStore,
        sid: plx_plex::plex::ServerId, rk: &str);
    fn prepare_start(&mut self, ps: &mut plx_media::route::PlaybackSession,
        pa: &mut plx_media::player::adapter::PlayerAdapter, resume_ns: i64) -> bool;
}

/// The HUD's context line for a catalog movie, `"2019 · PG-13 · 2h 15m"` — what
/// `route::request_play_movie` takes as its `ctx`. Formatted here rather than in `route` because
/// the runtime is `ui::fmt`'s and `route` may not name `ui`.
pub(crate) fn movie_ctx(m: &plx_data::pms::PmsMovie) -> String {
    let rating = if m.rating.is_empty() { "NR" } else { &m.rating };
    format!(
        "{} \u{b7} {} \u{b7} {}",
        m.year,
        rating,
        plx_ui::fmt::duration(m.dur_ns / 1_000_000)
    )
}

/// Start the fetch of the Up Next tile's still, which `route::pump_play` asks for the moment the
/// next episode's plan lands (installed once by [`boot`](super::boot::boot) through
/// `route::install_up_next_still_warm`). `warm_tex_on`, not `resolve_tex_wh_on`: this wants the
/// fetch and nothing else, and a slot warmed tens of minutes early must NOT be carrying the
/// evict-protection a draw takes (see `ui::tex::warm_on`). At the tile's OWN 480×270 —
/// `(server, path, w, h, png)` IS the store key, so a warm at any other size buys nothing.
pub(crate) fn warm_up_next_still(sid: plx_plex::plex::ServerId, thumb: &str) {
    plx_ui::widgets::warm_tex_on(sid.raw(), thumb, 480, 270, 0);
}

/// **The play start's capability value** (S0's edge, S2b): devcaps' write-once boot snapshot less
/// this launch's in-memory learned refusals in force (`devcaps::start_caps`). Route plans from the
/// value it is handed and reads no process-wide answer itself. A refusal learned during a play
/// reaches the NEXT play's value immediately (the request in flight narrowed its own attempt), and
/// clears on restart (#1715).
pub(crate) fn start_caps() -> std::sync::Arc<plx_os::devcaps::Caps> {
    let learned = plx_plex::plex::session::applied_audio_refusals();
    let start = plx_os::devcaps::start_caps(&learned);
    if !std::sync::Arc::ptr_eq(&start, &plx_os::devcaps::caps()) {
        plx_base::eventlog::log(&format!(
            "devcaps: play start less learned refusals ({} this launch) -> audio={} channels={:?}",
            learned.len(),
            start.audio,
            start.audio_channels
        ));
    }
    start
}

pub(super) struct LivePlaybackResources;

impl PlaybackResources for LivePlaybackResources {
    fn request_movie(&mut self, ps: &mut plx_media::route::PlaybackSession,
        meta: &mut plx_data::stores::metadata::MetadataStore, item: &plx_data::pms::PmsMovie,
        version: Option<plx_plex::plex::MediaId>) -> bool {
        // The play start is where the attempt's capability value is derived, once: route plans from
        // the value it is handed and reads no process-wide answer itself.
        plx_media::route::request_play_movie(ps, meta, start_caps(), item, &movie_ctx(item), version)
    }
    fn request_episode(&mut self, ps: &mut plx_media::route::PlaybackSession,
        meta: &mut plx_data::stores::metadata::MetadataStore, rk: &str,
        version: Option<plx_plex::plex::MediaId>) -> bool {
        request_loaded_episode(ps, meta, rk, version)
    }
    fn describe_movie(&mut self, meta: &mut plx_data::stores::metadata::MetadataStore,
        sid: plx_plex::plex::ServerId, rk: &str) {
        meta.run(plx_data::stores::metadata::MetadataCmd::SetNowPlaying(None));
        meta.run(plx_data::stores::metadata::MetadataCmd::RequestDetail { sid, rk: rk.to_string() });
    }
    fn prepare_start(&mut self, ps: &mut plx_media::route::PlaybackSession,
        pa: &mut plx_media::player::adapter::PlayerAdapter, resume_ns: i64) -> bool {
        // A resolve in flight means the route statics are NOT installed yet. Applying the
        // resume now would read a stale/empty TSESSION, so `begin_resume` would take its
        // DIRECT-PLAY branch and arm the open (`ArmOpen`) of a transcode — the demuxer's open
        // target, which the feed reads as a seek waiting to be re-anchored, so that stray armed
        // seek blocks feeding forever: no frames, no
        // ACB bind, timeline frozen at the resume point. (Exactly what broke
        // transcode_av1_no_dp_audio. Direct-play never noticed because arming the open is what the
        // correct branch does anyway. That item is a transcode only where the codec table lists
        // no AV1 decoder, which the dev set does not; on a set that does, it direct-streams video.)
        // Defer it to `pump_play`, after apply_plan.
        let pending = plx_media::route::play_pending();
        // A transcode's rebuild at the saved position is a flight (`begin_resume`): the Load is
        // started by the run loop's drain when it lands, so a pending resume enters the player and
        // starts nothing here.
        let resume = if pending || resume_ns <= 0 {
            plx_media::player::ResumeStart::Settled(plx_media::player::ResumeOutcome::Prepared)
        } else {
            plx_media::player::begin_resume(ps, pa, resume_ns)
        };
        let resume_prepared = matches!(
            resume,
            plx_media::player::ResumeStart::Settled(plx_media::player::ResumeOutcome::Prepared)
        );
        if !resume_prepared && !matches!(resume, plx_media::player::ResumeStart::Pending) {
            if let Some(transaction) = plx_media::route::pending_route_start() {
                let _ = plx_media::route::reject_route_start_preparation(transaction);
            }
        }
        // Flip to the player NOW so the HUD draws its Resolving state this frame; `pump_play`
        // below starts the engine when the plan lands. With nothing pending this is the old
        // synchronous behaviour, byte for byte.
        if pending {
            plx_media::route::arm_play_resume(ps, resume_ns);
            true
        } else if matches!(resume, plx_media::player::ResumeStart::Pending) {
            true
        } else if resume_prepared {
            plx_media::player::start_playback(ps, pa)
        } else {
            false
        }
    }
}

/// Shared start policy after resource preparation: gate the page push, forward the caller's
/// origin and return state, and reset/seed the HUD. Used by both ordinary and menu starts.
pub(super) fn start_playback_with<R: PlaybackResources>(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    resume_ns: i64,
    from: Origin,
    hud_ms: u32,
    ret: Option<plx_ui::screen::ReturnState<u32, plx_screens::registry::PageMemory>>,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
    resources: &mut R,
) -> bool {
    publish_live_banner(ps, bridge.livetv_view().channels);
    let entering = resources.prepare_start(ps, pa, resume_ns);
    if entering {
        enter_player(pages, bridge, from, ret);
    } else if !pa.playback_needs_teardown(ps) && !pa.parked_uri_owes_stop(ps) {
        retire_session_ephemerals(ps, None);
    } else if let Some(req_sid) = plx_media::route::request_sid(ps) {
        let cur_sid = plx_media::route::cur_sid(ps);
        retire_overwritten_request_ephemeral(Some(req_sid), plx_plex::plex::ServerId::UNSET, cur_sid);
    }
    // A NEW session starts on the scrubber. The cursor is per-session state that nothing
    // else clears: the auto-hide re-park later in the loop only runs while the route is
    // already Player, and the exit paths leave the player entirely — so leaving a movie
    // with the Subtitles button focused used to carry `focus == 1` into the next one,
    // where the first OK opened the track menu instead of pausing. Unconditional, like the
    // `commit_paused`/`set_hud` below it: the HUD that is about to be drawn belongs to THIS
    // attempt either way.
    // A NEW session starts on the scrubber with its transport pinned for `hud_ms`, and both
    // halves of that are now the INSTANCE's: a fresh mount is built at `HudState::IDLE` (which is
    // `HudNav::HOME`, an empty countdown and no dismissal), so the per-session reset that used to
    // be four hand-written assignments here is what mounting one costs.
    //
    // **Both paths, because there are two.** An ordinary start flips the route and the page mounts
    // next frame, so the pin is SEEDED for that mount; an auto-advance chain (episode → episode →
    // …) re-enters here with the player already on screen and never passes through `exit_player`,
    // so the live instance is reset in place. Stamped from NOW rather than from the keypress —
    // callers used to pass `last_input + HUD_LINGER_MS`, a timestamp taken BEFORE the blocking
    // resolve above, so a load longer than the 4.5 s linger expired the HUD before it was ever
    // drawn and the user got a blank screen instead of a transport.
    bridge.seed_player_hud(hud_ms);
    // An open section goes with the old film; the engine is on one of its stops, so it is told where the reset put
    // the cursor (`reseat_player_focus`, the write-then-reseat rule every app-side `hud.nav` write follows).
    super::bridge::send_player_message(pages,
        plx_screens::registry::AppMsg::PlayerStart { now: clock::now(), hud_ms });
    #[cfg(feature = "play-feed")]
    plx_media::player::commit_paused(ps, pa, false);
    entering
}

fn live_channel<'a>(ps: &plx_media::route::PlaybackSession, channels: &'a [plx_data::livetv::Channel])
    -> Option<(usize, &'a plx_data::livetv::Channel)>
{
    let (sid, live) = plx_media::route::live_request(ps)?;
    channels.iter().enumerate().find(|(_, ch)| ch.sid == sid && ch.dvr == live.dvr && ch.channel == live.channel)
}

/// Refresh the existing HUD caption from the current guide, including a programme rollover. The
/// airing's time line is not kept here: the HUD words it at draw from the channel's raw begin and
/// end and the frame's wall time (`plx_ui::fmt::airing_line`).
pub(super) fn publish_live_banner(ps: &mut plx_media::route::PlaybackSession, channels: &[plx_data::livetv::Channel]) {
    let Some((_, ch)) = live_channel(ps, channels) else {
        plx_media::route::set_live_info(ps, None);
        plx_media::route::set_live_context(ps, "");
        return;
    };
    if plx_media::route::live_info(ps).is_some_and(|info| &info.channel == ch) { return; }
    plx_media::route::set_live_info(ps, Some(plx_media::route::LiveInfo { channel: ch.clone() }));
    let now = ch.airings.now_title();
    let context = match (ch.vcn.is_empty(), now.is_empty()) {
        (false, false) => plx_os::i18n::msg::widgets_live_channel_context(&ch.vcn, now),
        (false, true) => ch.vcn.clone(),
        (true, _) => now.to_owned(),
    };
    plx_media::route::set_live_context(ps, &context);
}

/// **Tune a live channel the player screen asked for** (its zap's debounce has closed on it): the same retire-and-start
/// as a channel change has always been, now over a channel named by identity. The screen chose it from the lineup it
/// read; a channel the lineup has since dropped still tunes, because the server decides what is on.
fn tune_live_channel(
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    play: plx_screens::registry::PlayIntent,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) {
    // Read before the intent is consumed: the device log is the only place a refusal is visible.
    let refused = match &play {
        plx_screens::registry::PlayIntent::Live { dvr, channel, .. } => format!("livetv: channel change refused — the route took no live request for {channel} {dvr}"),
        _ => return,
    };
    let had_nav = pages.has_pending_navigation();
    if !super::run::admit_door_play(pages, false, crate::app::clock::now(), || {
        Some(super::PendingExtensionPlay::LiveTune(play.clone()))
    }) {
        if super::bridge::player(pages).is_some() {
            stop_player_resources(player, pa, repause_at, pages);
            *repause_at = -1;
            finalize_gate_blocked_player(pages, had_nav);
        }
        return;
    }
    stop_player_resources(player, pa, repause_at, pages);
    *repause_at = -1;
    if super::content::request_play_intent(&mut player.session, bridge.metadata_mut(), &play) {
        start_playback(&mut player.session, pa, 0, Origin::Here, HUD_LINGER_MS, None, pages, bridge);
    } else {
        // The retune took no request (a resolve still in flight, or a route that refused it): the
        // old channel has already been stopped, so this is a failed change, not an ignored one. The page is told, so
        // its zap ends on the refusal and not on a guess from timing.
        log(&refused);
        super::bridge::send_player_message(pages, plx_screens::registry::AppMsg::LiveTuneRefused);
    }
}

/// Retire a transient Companion guest slot if it is still live.
pub(crate) fn retire_ephemeral_if_live(sid: plx_plex::plex::ServerId) {
    if plx_plex::plex::is_ephemeral_server(sid) {
        plx_plex::plex::retire_ephemeral_server(sid);
    }
}

/// Snapshot the session's current and in-flight server IDs before a replacement request overwrites `ps.request`.
pub(crate) fn snapshot_session_sids(
    ps: &plx_media::route::PlaybackSession,
) -> [plx_plex::plex::ServerId; 2] {
    [
        plx_media::route::cur_sid(ps),
        plx_media::route::request_sid(ps).unwrap_or(plx_plex::plex::ServerId::UNSET),
    ]
}

/// Retire any ephemeral guest slots in `prior` that differ from `keep`.
pub(crate) fn retire_outgoing_ephemerals(
    prior: [plx_plex::plex::ServerId; 2],
    keep: Option<plx_plex::plex::ServerId>,
) {
    for sid in prior {
        if Some(sid) != keep {
            retire_ephemeral_if_live(sid);
        }
    }
}

/// Retire an overwritten in-flight `request_sid` when replaced by `keep_new`, excluding
/// `keep_cur` (`cur_sid`) so [`plx_media::player::stop_playback`] /
/// [`plx_media::player::stop_for_replacement`] can still read [`plx_media::route::cur_client`]
/// during teardown.
pub(crate) fn retire_overwritten_request_ephemeral(
    prior_req: Option<plx_plex::plex::ServerId>,
    keep_new: plx_plex::plex::ServerId,
    keep_cur: plx_plex::plex::ServerId,
) {
    if let Some(sid) = prior_req {
        if sid != keep_new && sid != keep_cur {
            retire_ephemeral_if_live(sid);
        }
    }
}

/// Retire any live ephemeral guest slot currently bound to `ps` (playing or resolving) unless it matches `keep`.
pub(crate) fn retire_session_ephemerals(
    ps: &plx_media::route::PlaybackSession,
    keep: Option<plx_plex::plex::ServerId>,
) {
    retire_outgoing_ephemerals(snapshot_session_sids(ps), keep);
}

/// Legacy card launches resolve media data without creating an invisible Detail screen.
#[allow(dead_code)]
pub(crate) fn request_loaded_hero(
    ps: &mut plx_media::route::PlaybackSession,
    meta: &mut plx_data::stores::metadata::MetadataStore,
) -> Option<i64> {
    request_loaded_hero_with(ps, meta, None, None, None)
}

/// Resolve the currently loaded `Detail` item for playback, with optional adopted `play_queue_id`
/// and explicit `offset_ns` override (`Some(0)` forces 0; `None` uses PMS `viewOffset`).
pub(crate) fn request_loaded_hero_with(
    ps: &mut plx_media::route::PlaybackSession,
    meta: &mut plx_data::stores::metadata::MetadataStore,
    play_queue_id: Option<i64>,
    offset_ns: Option<i64>,
    version: Option<plx_plex::plex::MediaId>,
) -> Option<i64> {
    let d = meta.view().current()?.clone();
    let prior_cur = plx_media::route::cur_sid(ps);
    let prior_req = plx_media::route::request_sid(ps);
    let new_sid = plx_media::route::item_sid(d.sid);
    let (started, default_resume) = if d.kind == "show" || !d.seasons.is_empty() {
        let ep = d.play_episode()?;
        let started = request_episode_with(ps, meta, &d, ep, version, play_queue_id);
        (started, plx_data::metadata::resume_ns(ep.resume_ms, ep.dur_ms))
    } else {
        let started = if let Some(pq_id) = play_queue_id.filter(|&id| id > 0) {
            plx_media::route::request_play_adopted_queue(
                ps,
                meta,
                start_caps(),
                new_sid,
                &d.rk,
                &d.part,
                &d.vcodec,
                &d.acodec,
                &d.title,
                "",
                d.episodes_show_rk(),
                pq_id,
            )
        } else {
            plx_media::route::request_play(
                ps,
                meta,
                start_caps(),
                new_sid,
                &d.rk,
                &d.part,
                &d.vcodec,
                &d.acodec,
                &d.title,
                "",
                version,
                d.episodes_show_rk(),
            )
        };
        (started, plx_data::metadata::resume_ns(d.resume_ms, d.dur_ms))
    };
    if !started {
        return None;
    }
    retire_overwritten_request_ephemeral(prior_req, new_sid, prior_cur);
    Some(offset_ns.map_or(default_resume, |ns| ns.max(0)))
}

pub(crate) fn request_loaded_episode(ps: &mut plx_media::route::PlaybackSession, meta: &mut plx_data::stores::metadata::MetadataStore, rk: &str,
    version: Option<plx_plex::plex::MediaId>) -> bool {
    let Some(d) = meta.view().current().cloned() else { return false };
    let Some(ep) = d.episodes.position(rk).and_then(|i| d.episodes.get(i)).cloned() else { return false };
    let prior_cur = plx_media::route::cur_sid(ps);
    let prior_req = plx_media::route::request_sid(ps);
    let ok = request_episode(ps, meta, &d, &ep, version);
    if ok {
        retire_overwritten_request_ephemeral(prior_req, plx_media::route::item_sid(d.sid), prior_cur);
    }
    ok
}

fn request_episode(ps: &mut plx_media::route::PlaybackSession, meta: &mut plx_data::stores::metadata::MetadataStore, d: &plx_data::metadata::Detail, ep: &plx_data::metadata::Episode,
    version: Option<plx_plex::plex::MediaId>) -> bool {
    request_episode_with(ps, meta, d, ep, version, None)
}

fn request_episode_with(ps: &mut plx_media::route::PlaybackSession, meta: &mut plx_data::stores::metadata::MetadataStore, d: &plx_data::metadata::Detail, ep: &plx_data::metadata::Episode,
    version: Option<plx_plex::plex::MediaId>, play_queue_id: Option<i64>) -> bool {
    meta.run(plx_data::stores::metadata::MetadataCmd::SetNowPlaying(Some(plx_data::metadata::NowPlaying {
        is_episode: true, is_real_episode: true, is_movie: false, title: d.title.clone(), ep_title: ep.title.clone(),
        season: ep.season, index: ep.index, summary: ep.summary.clone(),
        year: ep.aired.get(..4).and_then(|s| s.parse().ok()).unwrap_or(0),
        dur_ms: ep.dur_ms, rating: ep.rating.clone(), thumb: ep.thumb.clone(), detail_rk: d.rk.clone(),
    })));
    let title = if ep.title.is_empty() { &d.title } else { &ep.title };
    let context = plx_ui::fmt::episode_context(&d.title, ep.season, ep.index);
    let sid = plx_media::route::item_sid(d.sid);
    if let Some(pq_id) = play_queue_id.filter(|&id| id > 0).filter(|_| version.is_none()) {
        plx_media::route::request_play_adopted_queue(
            ps,
            meta,
            start_caps(),
            sid,
            &ep.rk,
            &ep.part,
            &ep.vcodec,
            &ep.acodec,
            title,
            &context,
            d.episodes_show_rk(),
            pq_id,
        )
    } else {
        plx_media::route::request_play(
            ps,
            meta,
            start_caps(),
            sid,
            &ep.rk,
            &ep.part,
            &ep.vcodec,
            &ep.acodec,
            title,
            &context,
            version,
            d.episodes_show_rk(),
        )
    }
}

/// Leaving playback (Stop / BACK / EOS / Info's jump-to-detail): retire every in-player panel.
///
/// **Three of the four things this used to do are gone, and their absence is the phase.** The four
/// panels were module `static mut`s that the route flip merely stopped DRAWING, so each had to be
/// told by hand to forget it was open (the EOS path once forgot the menu); they are entries on the
/// player page's own `ModalStack` now, and unmounting the page unmounts them with it. The Up Next
/// countdown was a pair of statics for the same reason and is a field of the instance. What is
/// left is the one panel that is NOT the player's — the diagnostics read-out (phase 10) — and the
/// stack dismissal, which is here rather than left to the page's unmount because a FAILED playback
/// keeps its `…` popover up over the read-out and BACK must take that panel down first.
pub(crate) fn close_player_overlays(pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>) {
    super::bridge::dismiss_player_overlays(pages);
    crate::app::diagnostics::close(); // a diagnostics panel must not survive into the next session
}

fn reconfigure_uri_audio(ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore, sid: i64,
    memo: Option<plx_plex::plex::session::prefs::AudioMemo>) -> bool {
    let position = plx_media::player::intended_pos_known_ns(ps);
    let paused = pa.backend_viewer_paused();
    let accepted = plx_media::route::request_viewer_reconfigure(ps, meta,
        plx_media::route::ViewerReconfigure::SourceAudio(sid), position, paused);
    if accepted {
        pa.cancel_uri_interactive_picks();
        if let Some(memo) = memo { plx_media::route::remember_accepted_source_audio(ps, memo); }
    }
    accepted
}

fn reconfigure_uri_subtitle(ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore, sid: i64,
    mode: plx_media::route::SubMode, forced_lang: Option<String>,
    memo: Option<plx_plex::plex::session::prefs::SubtitleMemo>) -> bool {
    let position = plx_media::player::intended_pos_known_ns(ps);
    let paused = pa.backend_viewer_paused();
    let accepted = plx_media::route::request_viewer_reconfigure(ps, meta,
        plx_media::route::ViewerReconfigure::SourceSubtitle { sid, mode, forced_lang },
        position, paused);
    if accepted {
        pa.cancel_uri_interactive_picks();
        if let Some(memo) = memo { plx_media::route::remember_accepted_source_subtitle(ps, memo); }
    }
    accepted
}

/// A delivered URI native SelectTrack refusal keeps its exact command and original menu choice
/// in the adapter. The app has the metadata store and can submit that choice through the same
/// viewer re-resolve door used by a source track absent from the native map.
pub(crate) fn drain_uri_track_fallbacks(ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore) {
    use plx_media::player::adapter::UriTrackFallback;
    let (mut audio, mut subtitle) = (None, None);
    while let Some(fallback) = pa.take_uri_track_fallback() {
        match fallback {
            UriTrackFallback::Audio { audio: selected, memo } =>
                audio = Some((selected.sid, memo)),
            UriTrackFallback::Subtitle { stream_id, memo } =>
                subtitle = Some((stream_id, memo)),
        }
    }
    match (audio, subtitle) {
        (Some((audio_sid, audio_memo)), Some((subtitle_sid, subtitle_memo))) => {
            let position = plx_media::player::intended_pos_known_ns(ps);
            let paused = pa.backend_viewer_paused();
            if plx_media::route::request_viewer_reconfigure(ps, meta,
                plx_media::route::ViewerReconfigure::SourceTracks {
                    audio_sid, subtitle_sid }, position, paused) {
                pa.cancel_uri_interactive_picks();
                if let Some(memo) = audio_memo {
                    plx_media::route::remember_accepted_source_audio(ps, memo);
                }
                if let Some(memo) = subtitle_memo {
                    plx_media::route::remember_accepted_source_subtitle(ps, memo);
                }
            }
        }
        (Some((sid, memo)), None) => { let _ = reconfigure_uri_audio(ps, pa, meta, sid, memo); }
        (None, Some((sid, memo))) => {
            let mode = if sid == 0 {
                plx_media::route::SubMode::Off
            } else {
                plx_media::route::SubMode::Track
            };
            let _ = reconfigure_uri_subtitle(ps, pa, meta, sid, mode, None, memo);
        }
        (None, None) => {}
    }
}

/// Whether a URI subtitle pick must re-resolve instead of committing through the live driver.
/// Off names no native track and is carried when the driver supports `subtitle_off`. An external
/// sidecar (`(key, codec)`) also names no native track and is carried when the app can draw it and the
/// driver supports `subtitle_off` (turning embedded cues Off while `player::sidecar` draws the file).
fn uri_subtitle_needs_sync(
    ps: &plx_media::route::PlaybackSession,
    pa: &plx_media::player::adapter::PlayerAdapter,
    render_ordinal: i32,
    stream_id: i64,
    sidecar_file: Option<(&str, &str)>,
) -> bool {
    let off = stream_id == 0 && sidecar_file.is_none() && pa.uri_supports_subtitle_off();
    let sidecar = stream_id > 0
        && sidecar_file.is_some_and(|(key, codec)| !key.is_empty() && pa.uri_carries_sidecar(codec));
    !(off || sidecar)
        && (render_ordinal < 0
            || sidecar_file.is_some()
            || pa.uri_maps_track(ps, plx_playback_contract::TrackKind::Subtitle, stream_id)
                == Some(false))
}

/// **Perform the track menu's pick.**
///
/// `route::commit_audio_pick`/`commit_subtitle_pick`/`commit_forced_only_pick` take the playback
/// session's `&mut`, which no screen has (§2.2) — the panel returns a
/// [`TrackCommit`](plx_appkit::track_menu::TrackCommit) and this is where it lands, from the
/// overlay's `PlayerReq` and from the headless `plxnative-menupick` trigger alike. The two subtitle
/// arms go through `route::commit_subtitle_and_sidecar` / `commit_forced_only_and_sidecar`, which
/// make the same pick commit and also perform its sidecar half (select or deselect), so the sidecar
/// policy is the route's and not this file's.
///
/// **This is where a track pick is also REMEMBERED** (the `memo` the panel built from the picked
/// row): the `*_pick` commits write the show's track memory for a pick the route applied
/// natively or in place at once, and for one that rides a server rebuild when its claim is accepted
/// (never when the server refuses it, #1522), and only while an episode is playing and the seat is
/// the viewer's. A subtitle OK that
/// changes nothing (the menu closed on the row already shown) commits without a memo and writes
/// nothing; the same holds for an OK on the Forced only row that already holds the mode
/// (`TrackCommit::SubtitleForcedOnly`'s `changed`), which recommits what is on screen. No other door writes it:
/// an automatic pick (the ladder at start, a retry or a rescue) and the commits derived
/// from the Forced only mode (a new audio re-pointing it, the first frame's container-name
/// re-match) go through the bare `*_selection` commits and remember nothing, and an audio pick
/// deferred behind an Original handoff was remembered when the viewer made it, so its later replay
/// writes nothing.
pub(crate) fn commit_track(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore,
    commit: plx_appkit::track_menu::TrackCommit,
) -> bool {
    use plx_appkit::track_menu::TrackCommit;
    plx_media::route::refresh_track_subs(ps, meta.view());
    match commit {
        TrackCommit::Audio { carried, memo } => {
            if ps.attempt_view().backend() == Some(plx_media::player::attempt_view::Backend::Uri) {
                if pa.uri_maps_track(ps, plx_playback_contract::TrackKind::Audio,
                    carried.sid) == Some(false)
                    || !pa.commit_audio_track(ps, carried.clone(), memo.clone()) {
                    return reconfigure_uri_audio(ps, pa, meta, carried.sid, memo);
                }
                return true;
            }
            if plx_media::route::feed_audio_pick_reenters_uri(ps, &carried)
                && reconfigure_uri_audio(ps, pa, meta, carried.sid, memo.clone())
            {
                return true;
            }
            return pa.commit_audio_track(ps, carried, memo);
        }
        TrackCommit::AudioEnhancement(a) => {
            if ps.attempt_view().backend() == Some(plx_media::player::attempt_view::Backend::Uri) {
                if plx_media::route::audio_enhancements_offered_live(ps) {
                    let position = plx_media::player::intended_pos_known_ns(ps);
                    let paused = pa.backend_viewer_paused();
                    let _ = plx_media::route::request_viewer_reconfigure(ps, meta,
                        plx_media::route::ViewerReconfigure::Audio(a), position, paused);
                }
            } else {
                pa.commit_audio_enhancement(ps, a);
            }
        }
        // The route commits the pick and performs the sidecar half of it too
        // (`route::commit_subtitle_and_sidecar`): the sidecar policy lives beside the track memory's.
        TrackCommit::Subtitle { render_ordinal, stream_id, sidecar_key, sidecar_codec, memo } => {
            let sidecar_file = sidecar_key.as_deref().map(|key| (key, sidecar_codec.as_str()));
            if ps.attempt_view().backend() == Some(plx_media::player::attempt_view::Backend::Uri) {
                if uri_subtitle_needs_sync(ps, pa, render_ordinal, stream_id, sidecar_file)
                    || !pa.commit_subtitle_track(ps, render_ordinal, stream_id,
                        sidecar_key.clone(), sidecar_codec.clone(), memo.clone()) {
                    let mode = if stream_id == 0 { plx_media::route::SubMode::Off }
                        else { plx_media::route::SubMode::Track };
                    return reconfigure_uri_subtitle(ps, pa, meta, stream_id, mode, None, memo);
                }
                return true;
            }
            if plx_media::route::feed_subtitle_pick_reenters_uri(ps, stream_id, sidecar_file) {
                let mode = if stream_id == 0 { plx_media::route::SubMode::Off }
                    else { plx_media::route::SubMode::Track };
                if reconfigure_uri_subtitle(ps, pa, meta, stream_id, mode, None, memo.clone()) {
                    return true;
                }
            }
            return pa.commit_subtitle_track(ps, render_ordinal, stream_id, sidecar_key, sidecar_codec, memo);
        }
        // Forced only (FO): the panel matched the forced track for the playing audio (or nothing),
        // the route holds the mode and remembers `ForcedOnly { lang }` when it changed, and draws
        // the sidecar matched or drops any other (`route::commit_forced_only_and_sidecar`).
        TrackCommit::SubtitleForcedOnly { render_ordinal, stream_id, lang, changed } => {
            let sidecar_file = (stream_id > 0)
                .then(|| {
                    meta.view().playing().and_then(|item| {
                        item.subs
                            .iter()
                            .find(|s| s.id == stream_id && s.external && !s.key.is_empty())
                            .map(|s| (s.key.clone(), s.codec.clone()))
                    })
                })
                .flatten();
            let sidecar_ref = sidecar_file.as_ref().map(|(k, c)| (k.as_str(), c.as_str()));
            let on_uri = ps.attempt_view().backend() == Some(plx_media::player::attempt_view::Backend::Uri);
            if on_uri
                || plx_media::route::feed_subtitle_pick_reenters_uri(ps, stream_id, sidecar_ref)
            {
                let memo = changed.then(||
                    plx_plex::plex::session::prefs::SubtitleMemo::ForcedOnly {
                        lang: lang.clone() });
                let accepted = reconfigure_uri_subtitle(ps, pa, meta, stream_id,
                    plx_media::route::SubMode::ForcedOnly, Some(lang.clone()), memo);
                if on_uri || accepted {
                    return true;
                }
            }
            pa.commit_forced_only_track(ps, render_ordinal, stream_id, &lang, changed);
        }
        TrackCommit::SubtitleTone(tone) => plx_media::player::set_subtitle_tone(tone),
        // live first, persisted after, nothing republished on completion (`route::select_subtitle_size`)
        TrackCommit::SubtitleSize(size) => plx_media::route::select_subtitle_size(size, None),
        TrackCommit::SubtitlePosition(position) => plx_media::route::select_subtitle_position(position, None),
        TrackCommit::SubtitleFont(font) => plx_media::route::select_subtitle_font(font, None),
        TrackCommit::SubtitleEdge(edge) => plx_media::route::select_subtitle_edge(edge, None),
        TrackCommit::SubtitleBackground(background) => plx_media::route::select_subtitle_background(background, None),
        TrackCommit::SubtitleOffset(offset) => {
            plx_media::player::set_subtitle_offset(offset);
            plx_media::route::persist_subtitle_offset(ps, offset);
        }
    }
    true
}

pub(super) fn play_queue_row(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    row: plx_plex::plex::QueueRow,
    hud_ms: u32,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) -> bool {
    queue_transport::play(ps, pa, row, hud_ms, pages, bridge)
}

fn reconfigure_uri_tracks_pair(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore,
    audio_sid: i64,
    audio_memo: Option<plx_plex::plex::session::prefs::AudioMemo>,
    subtitle_sid: i64,
    subtitle_memo: Option<plx_plex::plex::session::prefs::SubtitleMemo>,
) -> bool {
    let position = plx_media::player::intended_pos_known_ns(ps);
    let paused = pa.backend_viewer_paused();
    let accepted = plx_media::route::request_viewer_reconfigure(
        ps,
        meta,
        plx_media::route::ViewerReconfigure::SourceTracks {
            audio_sid,
            subtitle_sid,
        },
        position,
        paused,
    );
    if accepted {
        pa.cancel_uri_interactive_picks();
        if let Some(memo) = audio_memo {
            plx_media::route::remember_accepted_source_audio(ps, memo);
        }
        if let Some(memo) = subtitle_memo {
            plx_media::route::remember_accepted_source_subtitle(ps, memo);
        }
    }
    accepted
}

pub(crate) fn commit_track_pair(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    meta: &mut plx_data::stores::metadata::MetadataStore,
    audio: Option<plx_appkit::track_menu::TrackCommit>,
    subtitle: Option<plx_appkit::track_menu::TrackCommit>,
) -> bool {
    use plx_appkit::track_menu::TrackCommit;
    if let (
        Some(TrackCommit::Audio { carried, memo: a_memo }),
        Some(TrackCommit::Subtitle {
            render_ordinal,
            stream_id,
            sidecar_key,
            sidecar_codec,
            memo: s_memo,
        }),
    ) = (audio.as_ref(), subtitle.as_ref())
    {
        let sidecar_file = sidecar_key.as_deref().map(|key| (key, sidecar_codec.as_str()));
        if ps.attempt_view().backend() == Some(plx_media::player::attempt_view::Backend::Uri) {
            let audio_needs_sync = pa.uri_maps_track(
                ps,
                plx_playback_contract::TrackKind::Audio,
                carried.sid,
            ) == Some(false)
                || plx_media::route::cur_sub_mode(ps) == plx_media::route::SubMode::ForcedOnly;
            let sub_needs_sync = uri_subtitle_needs_sync(
                ps,
                pa,
                *render_ordinal,
                *stream_id,
                sidecar_file,
            );
            if audio_needs_sync || sub_needs_sync {
                return reconfigure_uri_tracks_pair(
                    ps,
                    pa,
                    meta,
                    carried.sid,
                    a_memo.clone(),
                    *stream_id,
                    s_memo.clone(),
                );
            }
            if !pa.commit_audio_track(ps, carried.clone(), a_memo.clone()) {
                return reconfigure_uri_tracks_pair(
                    ps,
                    pa,
                    meta,
                    carried.sid,
                    a_memo.clone(),
                    *stream_id,
                    s_memo.clone(),
                );
            }
            if !pa.commit_subtitle_track(
                ps,
                *render_ordinal,
                *stream_id,
                sidecar_key.clone(),
                sidecar_codec.clone(),
                s_memo.clone(),
            ) {
                return reconfigure_uri_tracks_pair(
                    ps,
                    pa,
                    meta,
                    carried.sid,
                    a_memo.clone(),
                    *stream_id,
                    s_memo.clone(),
                );
            }
            drain_uri_track_fallbacks(ps, pa, meta);
            return true;
        }
        if plx_media::route::feed_pair_pick_reenters_uri(ps, carried, *stream_id, sidecar_file)
            && reconfigure_uri_tracks_pair(
                ps,
                pa,
                meta,
                carried.sid,
                a_memo.clone(),
                *stream_id,
                s_memo.clone(),
            )
        {
            return true;
        }
    }
    let mut any = false;
    let mut ok = true;
    if let Some(a) = audio {
        any = true;
        ok &= commit_track(ps, pa, meta, a);
    }
    if let Some(s) = subtitle {
        any = true;
        ok &= commit_track(ps, pa, meta, s);
    }
    drain_uri_track_fallbacks(ps, pa, meta);
    any && ok
}

#[derive(Default)]
pub(crate) struct PlayerRequestOutcome {
    pub slot_refresh: bool,
    pub exiting: bool,
    pub back_cursor: Option<(super::input::BackCursorTarget, plx_screens::registry::BackCursorChange)>,
}

pub(crate) fn back_cursor_target(pages: &plx_ui::dispatch::Dispatcher<super::bridge::AppHost>)
    -> Option<super::input::BackCursorTarget>
{
    if pages.nav.suspended || pages.surface_up() {
        return None;
    }
    super::bridge::player(pages)?;
    let instance = pages.nav.top_page()?.inst.as_ref()?.id;
    Some((plx_machine::machine::MachineId::Instance(instance), plx_media::route::playback_trace_generation()))
}

/// Execute one admitted FIFO head using the application's actual MainThread resources.
pub(crate) fn execute_player_command(request: plx_screens::registry::PlayerReq,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge, resources: &mut super::content::CommandResources<'_>, now: u32,
) -> plx_machine::machine::AppCommandOutcome {
    use plx_machine::machine::AppCommandOutcome;
    if matches!(request, plx_screens::registry::PlayerReq::RepairSandbox)
        && (matches!(resources.rec, super::recorder::Recplay::Replaying(_)) || bridge.is_controlled_replay()) {
        resources.rec.refuse("replay cannot authorize sandbox repair");
        return AppCommandOutcome::Refused;
    }
    let outcome = player_requests(resources.player, &mut resources.adapters.player,
        resources.repause_at, vec![request], now, resources.refresh_hubs, pages, bridge);
    if outcome.back_cursor.is_some() || resources.ptr.back_cursor_active() {
        let target = if outcome.exiting { None } else { back_cursor_target(pages) };
        resources.ptr.sync_back_cursor(bridge.shell(), target, outcome.back_cursor);
    }
    if outcome.slot_refresh {
        let slot = plx_appkit::player_hud::slot_with_preferences(&resources.player.session,
            bridge.metadata_view(), bridge.marker_preferences(), bridge.room_allows());
        super::bridge::send_player_message(pages,
            plx_screens::registry::AppMsg::PlayerSlot { slot, primary: true });
    }
    AppCommandOutcome::Completed
}

/// **Perform what a player overlay decided** (§14): the panel owns its own state and its own
/// input, but not the playback — seeking, pausing, applying a quality rung and leaving for a
/// detail page all need the player adapter, the route or the trail, none of which a screen may
/// name. Drained once per frame, after the dispatcher's, exactly as the Library's requests are.
#[allow(clippy::too_many_arguments)]
pub(crate) fn player_requests(
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    reqs: Vec<plx_screens::registry::PlayerReq>,
    now: u32,
    refresh_hubs: &mut bool,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,

) -> PlayerRequestOutcome {
    use plx_screens::registry::PlayerReq;
    let mut performed = PlayerRequestOutcome::default();
    let cursor_target = back_cursor_target(pages);
    // Accepted user intent always wins the frame, even if its terminal effect was queued later.
    let auto_retired = reqs.iter().any(|r| matches!(r, PlayerReq::Exit | PlayerReq::CancelAutoSkip(_)));
    let auto_blocked = reqs.iter().any(|r| matches!(r, PlayerReq::Exit | PlayerReq::SeekTo(_)
        | PlayerReq::Transport(_) | PlayerReq::Command(_) | PlayerReq::StandIn | PlayerReq::CancelAutoSkip(_)));
    for req in reqs {
        match req {
            PlayerReq::BackCursor { owner, playback, change } => {
                if Some((owner, playback)) == cursor_target {
                    performed.back_cursor = Some(((owner, playback), change));
                }
            }
            PlayerReq::CancelAutoSkip(id) => {
                if bridge.publish_marker_preferences(now) {
                    pages.present.note_in_scope(plx_machine::present::Scope::Page, plx_machine::present::PresentEvent::Damage(plx_machine::present::Provenance::Landing(plx_machine::machine::MachineId::Session)));
                }
                if bridge.marker_preferences().scope == id.scope && plx_media::route::playback_trace_generation() == id.playback
                    && super::bridge::player(pages).is_some_and(|screen| screen.auto_skip_entry() == id.entry) {
                    bridge.metadata_run(plx_data::stores::metadata::MetadataCmd::MarkSkipped(id.marker));
                    performed.slot_refresh = true;
                }
            }
            PlayerReq::AutoSkip { id, reply } => {
                use plx_appkit::skip_policy::OfferOutcome;
                let mut outcome = OfferOutcome::Retired;
                if bridge.publish_marker_preferences(now) {
                    pages.present.note_in_scope(plx_machine::present::Scope::Page, plx_machine::present::PresentEvent::Damage(plx_machine::present::Provenance::Landing(plx_machine::machine::MachineId::Session)));
                }
                let prefs = bridge.marker_preferences();
                let active = bridge.metadata_view().active_marker(plx_data::metadata::Playhead {
                    playing: true,
                    pos_ns: plx_media::player::observed_position_ns(&player.session),
                    dur_ns: plx_media::player::observed_duration_ns(&player.session).unwrap_or(0) });
                let ended = plx_media::player::ended(&player.session) == Some(true);
                let identity_current = prefs.scope == id.scope
                    && id.playback == plx_media::route::playback_trace_generation()
                    && prefs.mode(id.marker.kind) == plx_plex::plex::session::MarkerSkipMode::Automatic
                    && !player.session.finished && !ended && !plx_media::route::play_pending()
                    && active == Some(id.marker);
                if identity_current && !auto_retired { outcome = OfferOutcome::Deferred; }
                if !auto_blocked && !pages.surface_up() && prefs.scope == id.scope
                    && prefs.mode(id.marker.kind) == plx_plex::plex::session::MarkerSkipMode::Automatic
                    && id.playback == plx_media::route::playback_trace_generation() && !player.session.finished
                    && !ended && !plx_media::route::play_pending()
                    && !super::lifecycle::viewer_paused_for(&player.session, pa) && !plx_media::player::loading(&player.session)
                    && plx_media::player::seek_pending(&player.session).is_none() && active == Some(id.marker)
                    && plx_media::player::is_playing(&player.session)
                    && super::bridge::player(pages).is_some_and(|screen| screen.accepts_auto_skip(id)) {
                    perform_skip_prompt(player, pa, repause_at, plx_appkit::skip_pill::prompt_for(id.marker), refresh_hubs, pages, bridge);
                    performed.slot_refresh = true;
                    outcome = OfferOutcome::Applied;
                }
                pages.emit(plx_machine::machine::MachineId::Nav, plx_machine::machine::Fx::Deliver(reply,
                    plx_machine::machine::Delivery::Screen(plx_ui::screen::ScreenEvent::App(
                        plx_screens::registry::AppMsg::AutoSkipResolved { id, outcome }))));
            }
            PlayerReq::Recover(recovery) => {
                if perform_recovery_with_pages(&mut player.session, pa, bridge.metadata_mut(), Some(pages), recovery, || {}) == Recovered::Started {
                    pages.present.note_in_scope(plx_machine::present::Scope::Page, plx_machine::present::PresentEvent::Damage(plx_machine::present::Provenance::Input));
                }
            }
            PlayerReq::RepairSandbox => {
                if player.session.jail_load_blocked {
                    pa.repair_sandbox(&mut player.repair, plx_os::tv::native_video::blocked());
                    player.session.repair_status = player.repair.state();
                    pages.present.note_in_scope(plx_machine::present::Scope::Page, plx_machine::present::PresentEvent::Damage(plx_machine::present::Provenance::Input));
                }
            }
            PlayerReq::ExtendHud(ms) => {
                super::bridge::send_player_message(pages,
                    plx_screens::registry::AppMsg::PlayerExtendHud { now, duration_ms: ms });
            }
            PlayerReq::AskRoom(ask) => {
                super::bridge::send_player_message(pages, plx_screens::registry::AppMsg::PlayerAskRoom(ask));
            }
            // The fall-through a surface cannot perform (`screens::player::overlay`'s module doc):
            // the same toggle the bare transport reaches, with the panel left untouched.
            PlayerReq::Transport(play) => {
                if !route_transport(&player.session, pa, bridge, now, pages, play) {
                    apply_transport(&mut player.session, pa, play, now, pages);
                }
            }
            PlayerReq::Tune { sid, dvr, channel, title } => tune_live_channel(
                player, pa, repause_at, plx_screens::registry::PlayIntent::Live { sid, dvr, channel, title }, pages, bridge),
            PlayerReq::SeekTo(ns) => {
                if !bridge.watch_party_route(now, super::watch_party::Press::Seek { position_ns: ns }) {
                    apply_seek_to(&mut player.session, pa, ns);
                }
            }
            // …and its twin, which does NOT resume: the scrub bar is how a paused film is moved.
            // The pump keeps the pause across it (see `commit_seek`).
            PlayerReq::CommitSeek(ns) => {
                if !bridge.watch_party_route(now, super::watch_party::Press::Seek { position_ns: ns }) {
                    commit_seek(&mut player.session, pa, ns);
                }
            }
            PlayerReq::More(action) => {
                apply_more_action_with_pages(&mut player.session, pa, bridge, MoreTarget::Pages(pages), action);
            }
            PlayerReq::CommitTrack(commit) => {
                commit_track(&mut player.session, pa, bridge.metadata_mut(), commit);
            }
            // The failure-read-out's recovery escape (`ChooseQuality`) and the Tracks->Timing hand-off, which
            // present a panel immediately rather than through the row's deferred press. The
            // tabs row is not an asker: it asks `ToggleSection` (Info and Chapters are sections).
            PlayerReq::OpenFailedTracks { anchor } => super::bridge::open_failed_tracks(&player.session, anchor, pages),
            PlayerReq::OpenFailedVersions { anchor } => super::bridge::open_failed_versions(&player.session, bridge.metadata_view(), anchor, pages),
            // A digit over a live channel (Live TV PR5): number entry, a player panel that leaves the video live.
            PlayerReq::OpenChannelEntry { first, playing } => super::bridge::open_channel_entry(first, playing, pages),
            PlayerReq::OpenOverlay(kind) => {
                if plx_media::route::is_live(&player.session) { continue; }
                seed_menu_anchor(pages, bridge, kind);
                super::bridge::open_player_overlay(&mut player.session, bridge.metadata_view(), pages, kind);
            }
            // Keyboard and pointer presses both arrive here after the dispatcher's commit.
            PlayerReq::Command(command) => {
                perform_hud_command(command, player, pa, repause_at, now, refresh_hubs, pages, bridge)
            }
            PlayerReq::StandIn => {
                if let Some(ctrl) = super::bridge::player(pages).map(|screen| screen.slot) {
                    activate_stand_in(player, pa, repause_at, ctrl, now, refresh_hubs, pages, bridge);
                }
            }
            // BACK over an offer: retire the segment in the store that resolves offers. The
            // store's `skipped` set is read by `active_marker` and `synthesized_tail_marker`, so
            // the row becomes the discs on the next resolve.
            PlayerReq::DismissOffer(marker) => {
                bridge.metadata_run(plx_data::stores::metadata::MetadataCmd::MarkSkipped(marker));
                performed.slot_refresh = true;
            }
            // The STOP key, a BACK with nothing else open and the failure read-out's own BACK
            // escape all reach the same ritual.
            PlayerReq::Exit => {
                performed.exiting = true;
                exit_player(player, pa, repause_at, refresh_hubs, pages);
            }
        }
    }
    performed
}

// (`reveal_played_episode` stood here. It answered one question — "is the page this session was
// launched from the SHOW the played episode belongs to?" — and its only use was choosing between
// two ways of writing the same route: `*route = Route::Detail` or `enter_node(play_from)`. Both
// spellings are retired with D1;
// are `NavOp::PopTo(origin.entry)` now, so the question has no consumer: the REVEAL itself was
// always `content::restore_played_entry`'s, which addresses the uncovered entry and delivers
// `AppMsg::DetailRestore`.)

/// Shared return decision after playback ends; resource teardown belongs to `exit_player`.
pub(super) fn return_from_player(
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
) {
    let origin = super::bridge::player(pages).and_then(|p| p.origin);
    // A typed ContentArg can still be manufactured with empty strings by a malformed replay or
    // bootstrap argument. That is a LIVE-but-identityless origin, distinct from nav_pop_to's stale
    // EntryId floor, and returning to it would recreate the old empty-content strand.
    let identityless = origin.and_then(|o| pages.nav.entry(o.entry)).is_some_and(|entry| {
        match &entry.arg {
            AppArg::Content(plx_screens::registry::ContentArg::Detail { rk, .. }) => rk.is_empty(),
            AppArg::Content(plx_screens::registry::ContentArg::Person { key, guid, .. }) =>
                key.is_empty() && guid.is_empty(),
            AppArg::Content(plx_screens::registry::ContentArg::Filmography { key, .. }) =>
                key.is_empty(),
            AppArg::Content(plx_screens::registry::ContentArg::Collection(id)) => id.is_identityless(),
            _ => false,
        }
    });
    match origin {
        Some(origin) if !identityless => super::bridge::nav_pop_to(pages, origin.entry),
        // No usable origin (never recorded one, or it typed empty): fall back to the existing
        // Home root rather than minting a fresh one. `NavOp::Root` now truly replaces the whole
        // stack — retiring even a Home entry that is already sitting there — so a bare
        // `nav_root` here would lose Home's focus/scroll memory on every identityless exit;
        // `nav_select_tab` is the pill-press semantic that PopTo's the current root instead,
        // matching what `nav_pop_to`'s own stale-entry fallback does just above.
        _ => super::bridge::nav_select_tab(pages, AppArg::Home),
    }
}

/// The ONE leave-playback ritual (Stop key, BACK, EOS): close the overlays, stop the
/// engine, put the page the session was LAUNCHED FROM back on screen, and arm the deferred
/// hub refresh so Continue Watching reflects the session that just ended. A new exit path
/// that skips this quietly re-introduces the stale-CW bug.
///
/// It tells the foreground machine first (`ForegroundInput::Superseded(Successor::Exit)`): a
/// restore parked or refused behind the exit (`Prepared`, `Suspended`, ...) is retired there rather
/// than left standing until the next play, and a foreground Load still pending releases what
/// `before_load` armed. `PlayKeyOffPlayer` stays the off-player PLAY's own, narrower reset.
///
/// The return target is [`plx_screens::player::Origin`]'s `entry` — the container entry that was on top when Play was
/// pressed, seeded at the player's own mount by [`enter_player`] and read back off the mounted
/// screen here. Re-entry is `NavOp::PopTo(entry)` (`bridge::nav_pop_to`), the same container op a
/// BACK off a stacking page performs, so a player exit cannot reach a page in a way nothing else
/// does. There is no re-derivation and no second history to reconcile: `App.play_from: Node` plus
/// `enter_node` plus `Trail::ensure` are all deleted (D1).
pub(crate) fn exit_player(
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    refresh_hubs: &mut bool,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
) {
    // The channel the viewer is leaving, named before the stop retires the request: the page they return to seats it.
    let left = plx_media::route::live_request(&player.session).map(|(sid, tune)| (sid, tune.dvr.clone(), tune.channel.clone()));
    stop_player_resources(player, pa, repause_at, pages);
    if let Some((sid, dvr, channel)) = left {
        super::bridge::seat_live_channel(pages, sid, dvr, channel);
    }
    // Return to the original container entry, retaining its focus and page memory.
    return_from_player(pages);
    *refresh_hubs = true;
}

pub(super) fn stop_session_resources_keeping(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    keep: Option<plx_plex::plex::ServerId>,
) {
    let prior = snapshot_session_sids(ps);
    ps.finish_metric_request(plx_media::player::attempt_metrics::RequestOutcome::Cancelled);
    pa.sync_request_metrics(ps);
    plx_media::route::cancel_play(ps); // BACK during a load: supersede, drop the landing
    close_player_overlays(pages);
    plx_media::player::stop_playback(ps, pa);
    retire_outgoing_ephemerals(prior, keep);
    // `stop_bufferfeed` reports/clears a real engine through `report::ended`, but a refusal or a
    // BACK during resolve has no engine for teardown to take. The exit ritual still ends that
    // attempt, so retire its in-memory trace here as the common backstop.
    plx_media::player::report::clear_error_trace();
}

pub(super) fn finalize_gate_blocked_player(
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    had_pending_nav: bool,
) {
    if super::bridge::player(pages).is_none() {
        return;
    }
    if !had_pending_nav && pages.has_pending_navigation() {
        // `admit_door_play` parked `NavOp::Push(AppArg::Extension(kind))`; do not enqueue
        // `PopTo(origin)` behind it, which would overwrite the parked Paywall navigation.
        return;
    }
    return_from_player(pages);
}

/// A channel switch retires the same resources as Exit while retaining the mounted return path.
pub(super) fn stop_player_resources(
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
) {
    stop_player_resources_keeping(player, pa, repause_at, pages, None);
}

pub(super) fn stop_player_resources_keeping(
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    keep: Option<plx_plex::plex::ServerId>,
) {
    // The foreground machine hears the exit FIRST: a restore parked or refused behind this exit
    // is retired here (`Superseded(Exit)`), not left standing for the next play to release.
    let _ = drive_foreground(
        &mut player.lifecycle,
        &mut player.session,
        ForegroundInput::Superseded(Successor::Exit),
        &mut PlayerForegroundActuator { pa: &mut *pa, repause_at },
    );
    stop_session_resources_keeping(&mut player.session, pa, pages, keep);
}

/// **Home appears already correct** (layer-1 view state, owner decision 2): when the page being
/// left is the player and the return it asked for is to Home, the page dip waits dark at its floor
/// for the hubs that exit owes, for at most [`CW_RETURN_HOLD_MS`] of frame time. The refetch is
/// issued inside the hold, and the hold ends when its answer is in (`run`'s refetch block), a key is
/// pressed, or the bound is reached. Any other destination returns exactly as before.
///
/// Called once a frame after the container's frame, because `exit_player`'s `PopTo` only PARKS the
/// navigation: the pending op, and the dip that carries it, exist from the next frame. Asking again
/// is harmless (a dip waits once) and what makes it work from either side of that frame.
pub(crate) fn hold_return_to_home(
    refresh_hubs: bool,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
) -> bool {
    refresh_hubs
        && matches!(pages.top_arg(), Some(AppArg::Player))
        && matches!(pages.nav.tabs.stack.pending_dest(), Some(AppArg::Home))
        && pages.nav.tabs.stack.transition.hold_floor(CW_RETURN_HOLD_MS)
}

/// What the loop remembers about the return hold: the fence count the last refetch was issued
/// against (an exit that announced no stop is not held for), the source of the item that was
/// played (the one read waited for), when the hold was armed (for the log line), and the input a
/// key press that ended the hold kept out of the frame that released the dip.
pub(crate) struct ReturnHold {
    stops_seen: u64,
    played: Option<plx_plex::plex::ServerId>,
    armed_at: Option<u32>,
    deferred: Vec<plx_machine::machine::InputEvent<u32>>,
}

impl Default for ReturnHold {
    fn default() -> Self {
        Self {
            stops_seen: plx_media::route::timeline_stops_announced(),
            played: None,
            armed_at: None,
            deferred: Vec::new(),
        }
    }
}

impl ReturnHold {
    /// The refetch the hold waits for has been issued: stops announced so far are accounted for.
    pub(crate) fn refetch_issued(&mut self) {
        self.stops_seen = plx_media::route::timeline_stops_announced();
    }

    /// Log how the hold ended, once.
    fn ended(&mut self, cause: &str, now: u32) {
        if let Some(at) = self.armed_at.take() {
            log(&format!("home: return hold released by {cause} after {} ms", now.wrapping_sub(at)));
        }
    }
}

/// A decision to act on the screen behind the dip: a FRESH key press or a pointer click. A key's
/// release or repeat (BACK's own Up arrives while the dip is dark), pointer motion and the system
/// keyboard's state are not.
fn acts_on_the_new_screen(event: &plx_machine::machine::InputEvent<u32>) -> bool {
    use plx_machine::machine::{Edge, InputKind};
    matches!(event.kind, InputKind::Key { edge: Edge::Down, .. } | InputKind::Click { .. })
}

/// The input half of the return hold, once a frame before the container's frame: hand back the
/// input a releasing press kept out, arm the hold for an exit that reported a stop, and release it
/// on a fresh press. The press that releases it is held out of THIS frame whole: the dip crosses
/// its floor in this frame's tick, after input was delivered, so the page that would take the batch
/// is still the player. It is delivered on the next frame, when Home owns input.
pub(crate) fn return_hold_inputs(app: &mut super::App, now: u32) {
    if !app.return_hold.deferred.is_empty() && app.pages.nav.tabs.stack.pending_dest().is_none() {
        let held = std::mem::take(&mut app.return_hold.deferred);
        app.inputs.splice(0..0, held);
    }
    let stop_reported = plx_media::route::timeline_stops_announced() > app.return_hold.stops_seen;
    if hold_return_to_home(app.refresh_hubs && stop_reported, &mut app.pages) {
        app.return_hold.armed_at = Some(now);
        app.return_hold.played = Some(plx_media::route::cur_sid(&app.player.session));
    }
    if app.pages.nav.tabs.stack.transition.floor_held() && app.inputs.iter().any(acts_on_the_new_screen) {
        app.pages.nav.tabs.stack.transition.release_floor();
        app.return_hold.ended("key", now);
        let batch = std::mem::take(&mut app.inputs);
        app.return_hold.deferred.extend(batch);
    }
}

/// The settle half, after the refetch block: the hold ends when the played item's own source has
/// landed its read (or failed it), not when every source has (one slow friend's server must not
/// spend the bound). An unknown source falls back to the adapter-wide count. When the dip let go on
/// its own, that was the bound.
pub(crate) fn return_hold_settle(app: &mut super::App, now: u32) {
    if app.pages.nav.tabs.stack.transition.floor_held() {
        let bridge = app.runtime.bridge(&mut app.bridge);
        let read_in = match app.return_hold.played {
            Some(sid) if sid != plx_plex::plex::ServerId::UNSET => bridge.hub_source_settled(sid),
            _ => !bridge.hubs_owed(),
        };
        if !app.refresh_hubs && read_in {
            app.pages.nav.tabs.stack.transition.release_floor();
            app.return_hold.ended("settle", now);
        }
    } else if let Some(at) = app.return_hold.armed_at {
        let cause = if now.wrapping_sub(at) >= CW_RETURN_HOLD_MS { "bound" } else { "the dip ending" };
        app.return_hold.ended(cause, now);
    }
}

/// How long (ms of frame time, past the moment the page dip reaches its dark floor) the return
/// from playback to Home waits for the Continue Watching refetch before it reveals Home with the
/// content it has. A refetch that lands later animates in (`plx_ui::cards`). A hold that is too
/// long reads as a stall in the middle of a transition; one that is too short shows the old tile
/// and moves it a beat later. 300 ms is the plan's proposal, not yet judged on the television.
pub(crate) const CW_RETURN_HOLD_MS: u32 = 300;

/// The episode is OVER — drained to EOS, or the user skipped a `final` credits marker.
/// Starts the queued episode when the show has one, else leaves the player exactly as
/// `exit_player` would. There is no interstitial: "always the next episode" — except under the
/// Next episode preference `Off`, which leaves the player here like a film.
///
/// Returns whether playback was handed off to Up Next (`true`) or the player was left (`false`).
/// `exit_player`'s `PopTo` only PARKS the navigation (`Dispatcher::request`, applied at the next
/// commit), so `app.route()` still reads `Player` for the rest of this frame; a caller that needs
/// to tell a real exit from an Up Next handoff — `dev::scenarios::maybe_replay_after_eos` is the
/// one that does — must use this return value rather than the route.
pub(crate) fn finish_playback(
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    refresh_hubs: &mut bool,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) -> bool {
    player.session.finish_metric_request(
        plx_media::player::attempt_metrics::RequestOutcome::Ended);
    pa.sync_request_metrics(&mut player.session);
    if plx_media::route::next_episode_mode() != plx_media::route::NextEpisodeMode::Off {
        let had_nav = pages.has_pending_navigation();
        match play_up_next_inner(&mut player.session, pa, HUD_LINGER_MS, pages, bridge) {
            UpNextOutcome::Started => return true,
            UpNextOutcome::GateBlocked(keep_sid) => {
                stop_player_resources_keeping(player, pa, repause_at, pages, Some(keep_sid));
                *repause_at = -1;
                *refresh_hubs = true;
                finalize_gate_blocked_player(pages, had_nav);
                return false;
            }
            UpNextOutcome::NoNext => {}
        }
    }
    if plx_media::player::server_stop_applies(&player.session) {
        return false;
    }
    exit_player(player, pa, repause_at, refresh_hubs, pages);
    // The ring goes back to the scrubber for the NEXT session, and the next session is a fresh
    // instance — so there is nothing to park here any more (`start_playback`'s note).
    false
}

/// Activate whatever occupies the control row. ONE dispatch for both the OK key and the
/// pointer — they used to hold byte-identical copies of this `match`, and had already
/// drifted (the key path cleared the held key, the pointer path did not). Returns true when
/// the route flipped, which is the only thing the two callers still handle differently.
#[allow(clippy::too_many_arguments)]
pub(crate) fn activate_ctrl_row(
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    slot: plx_appkit::player_hud::ControlSlot,
    refresh_hubs: &mut bool,
    btn: c_int,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) -> bool {
    use plx_appkit::player_hud::ControlSlot;
    match slot {
        // The row's two items, off the cursor the caller already parked (a click sets it
        // from the hit-test, a key press moved it). *Next Episode* starts the successor;
        // *Watch Credits* does nothing beyond the cancel the frame block below performs
        // for it — the button exists so that "let it run" is a THING YOU CAN PRESS rather
        // than an absence, which on a countdown is the difference between choosing and
        // being caught out.
        ControlSlot::UpNext(_) | ControlSlot::AutomaticUpNext(_) => {
            if btn == plx_appkit::up_next::BTN_NEXT {
                play_up_next(&mut player.session, pa, HUD_LINGER_MS, pages, bridge)
            } else {
                super::bridge::send_player_message(pages,
                    plx_screens::registry::AppMsg::PlayerCancelNext { decline: true });
                false
            }
        }
        // The Automatic skip prompt is the same two buttons: Watch (item 0) retires the segment without
        // skipping it; the filled Skip (item 1) is what the clock would do, performed NOW.
        ControlSlot::Skip(pr) if pr.automatic && btn == plx_appkit::up_next::BTN_CREDITS => {
            bridge.metadata_run(plx_data::stores::metadata::MetadataCmd::MarkSkipped(pr.marker));
            false
        }
        ControlSlot::Skip(pr) => perform_skip_prompt(player, pa, repause_at, pr, refresh_hubs, pages, bridge),
        ControlSlot::Discs(_) => false,
    }
}

/// Start the queued episode. Returns false when there is nothing queued (a movie, or the
/// last episode), which is the caller's cue to leave the player.
///
/// It stops the outgoing session ITSELF rather than trusting each call site to: three
/// paths reach here (EOS, Skip Credits on a `final` marker, and OK on the HUD tile while
/// the credits are still rolling) and in all three an Engine is live — `start_bufferfeed`
/// no-ops while one is, so skipping the stop would silently fail to advance. The stop is
/// also what posts the `state=stopped` timeline, which the server commits the watched state from
/// only when the stop lands past its own threshold; below it the stop also scrobbles the item
/// (`PlaybackSession::finished`, armed here). It must happen BEFORE requesting the replacement
/// through `queue_transport`: teardown reads the outgoing item's session ids and clears the URL,
/// both of which the new plan is about to overwrite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpNextOutcome {
    Started,
    NoNext,
    GateBlocked(plx_plex::plex::ServerId),
}

fn play_up_next_inner(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    hud_ms: u32,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) -> UpNextOutcome {
    if plx_media::player::server_stop_applies(ps) || !bridge.room_allows().queue {
        return UpNextOutcome::NoNext;
    }
    // clone off the `&'static` store BEFORE anything can replace it (see `Countdown::take`)
    if super::bridge::player(pages).is_none() { return UpNextOutcome::NoNext; }
    let Some(u) = plx_media::route::up_next(ps).cloned() else { return UpNextOutcome::NoNext; };
    let row = plx_media::route::queue_neighbor(ps, plx_media::route::QueueStep::Next)
        .filter(|row| row.rk == u.rk)
        .unwrap_or_else(|| {
            let sid = plx_media::route::item_sid(plx_media::route::cur_sid(ps));
            plx_plex::plex::QueueRow {
                sid, rk: u.rk.clone(), kind: "episode".into(), title: u.ep_title.clone(), show_title: u.show_title.clone(),
                season: u.season, index: u.index, part: u.part.clone(), vcodec: u.vcodec.clone(), acodec: u.acodec.clone(),
                resume_ms: u.resume_ms, dur_ms: u.dur_ms, ..Default::default()
            }
        });
    if !super::run::admit_door_play(pages, false, crate::app::clock::now(), || {
        Some(super::PendingExtensionPlay::QueueRow {
            row: row.clone(),
            hud_ms,
            set_finished: true,
        })
    }) {
        return UpNextOutcome::GateBlocked(row.sid);
    }
    super::bridge::send_player_message(pages,
        plx_screens::registry::AppMsg::PlayerCancelNext { decline: false });
    // The ratingKey, not the episode title: `rk` is the handle every other line and every harness
    // assertion already uses, and the title is LG's "Content Viewing Information" — the one
    // category this app's Data Safety declaration answers "Not collected" to. `eventlog::scrub` is a
    // backstop for shapes like this; not writing it is the mechanism.
    log(&format!("up next: S{}E{} rk={}", u.season, u.index, u.rk));
    // Leaving for the next episode is finishing this one: a stop below the server's watched
    // threshold scrobbles it, one past the threshold is the server's to count. `queue_transport::play`'s
    // stop takes the flag (`route::scrobble_stop`).
    ps.finished = true;
    if queue_transport::play_admitted(ps, pa, row, hud_ms, pages, bridge) {
        UpNextOutcome::Started
    } else {
        UpNextOutcome::NoNext
    }
}

pub(crate) fn play_up_next(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    hud_ms: u32,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) -> bool {
    let had_nav = pages.has_pending_navigation();
    match play_up_next_inner(ps, pa, hud_ms, pages, bridge) {
        UpNextOutcome::Started => true,
        UpNextOutcome::NoNext => false,
        UpNextOutcome::GateBlocked(keep_sid) => {
            stop_session_resources_keeping(ps, pa, pages, Some(keep_sid));
            finalize_gate_blocked_player(pages, had_nav);
            false
        }
    }
}

/// Direct-play a LEAF catalog item (movie or episode) — the hero-pill / Continue-Watching
/// "play now" ritual: route cfg + streams metadata + the shared start ritual.
/// `from_start` ignores the item's resume point — the item menu's "Play from Start", which is
/// the ONLY difference between restarting a Continue Watching tile and resuming it. Taking it
/// as a flag (rather than a resume_ns the caller computes) keeps Plex's resume rule
/// (`metadata::resume_ns`, which also refuses to resume the last few percent) in one place.
pub(crate) unsafe fn play_item_now(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    mm: &plx_data::pms::PmsMovie,
    from_start: bool,
    from: Origin,
    hud_ms: u32,
    ret: Option<plx_ui::screen::ReturnState<u32, plx_screens::registry::PageMemory>>,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) {
    play_item_now_with(ps, pa, mm, from_start, None, from, hud_ms, ret, pages, bridge, &mut LivePlaybackResources);
}

/// Shared captured-row launch, including the empty/request guards, metadata scheduling,
/// restart-versus-resume choice, and origin forwarding to the start policy.
pub(super) fn play_item_now_with<R: PlaybackResources>(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    mm: &plx_data::pms::PmsMovie,
    from_start: bool,
    // the version the viewer picked (Play Version), `None` for the default
    version: Option<plx_plex::plex::MediaId>,
    from: Origin,
    hud_ms: u32,
    ret: Option<plx_ui::screen::ReturnState<u32, plx_screens::registry::PageMemory>>,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
    resources: &mut R,
) {
    if mm.rk.is_empty() {
        return;
    }
    if !super::run::admit_door_play(pages, false, crate::app::clock::now(), || {
        Some(super::PendingExtensionPlay::CapturedCard {
            item: mm.clone(),
            from_start,
            version,
            ret: ret.clone(),
            hud_ms,
        })
    }) {
        return;
    }
    let prior_cur = plx_media::route::cur_sid(ps);
    let prior_req = plx_media::route::request_sid(ps);
    if !resources.request_movie(ps, bridge.metadata_mut(), mm, version) {
        return;
    }
    retire_overwritten_request_ephemeral(prior_req, plx_media::route::item_sid(mm.sid), prior_cur);
    // resolve OFF the SDL loop — pump_play starts it
    // Fetch OFF the loop too — pump_detail lands it. Nothing here reads current(): every
    // start_playback argument comes from `mm` (the catalog row), and the in-player track
    // menu reads metadata::playing(), which the resolve worker installs. The one consumer
    // is sync_now_playing()'s descriptor for the HUD caption and Info card, so a landing a
    // beat later costs a few frames of missing caption, never a wrong play.
    // Retire the old descriptor first: it describes the PREVIOUSLY played item, and the
    // HUD caption + Info card read it every frame — leaving it up would label this
    // playback with the last one's title for the whole pre-roll. None is honest (the
    // route's own TITLE/CTXLINE, set synchronously by request_play_movie, still carry
    // this item), and the landing refills it via sync_now_playing.
    resources.describe_movie(bridge.metadata_mut(), mm.sid, &mm.rk);
    // `describe_movie` holds only the store, so its request's job is still on the outbox: start it
    // here, where the request was made, so the tape's admission record lands before the playback
    // starts and not at some later pump (`Bridge::metadata_run` does the same for a command that
    // goes through the Bridge).
    bridge.start_store_jobs();
    start_playback_with(
        ps,
        pa,
        if from_start {
            0
        } else {
            plx_data::metadata::resume_ns(mm.resume_ms, mm.dur_ns / 1_000_000)
        },
        from,
        hud_ms,
        ret,
        pages,
        bridge,
        resources,
    );
}

// (`key_player_failed` stood here — the arm `app/run.rs` reached for a key arriving while a
// terminal read-out owned the frame: OK opened the quality ladder, BACK closed the `…` popover if
// one was up and otherwise left the playback, everything else was swallowed. Restructure phase 12
// (PX-PLAYER) retired it with the rest of the loop's player input path: `PlayerScreen::handle_key`
// asks `player_hud::transport_hidden` first and dispatches the SAME pure policy
// (`screens::player::input::failed_key_action`) into `PlayerReq::OpenOverlay`/`PlayerReq::Exit`.
// The popover-first half of its BACK is the container's by construction — an open `…` is a surface
// and answers the key before the page beneath it ever sees one.)

/// (`overlay_swallows_key`, `key_track_menu`, `key_more_menu`, `key_info_panel`,
/// `commit_info_panel` and `key_chapters` stood here. Restructure phase 9 made the four panels
/// SURFACES on the player page's own `ModalStack`, so each owns its input outright:
/// `screens::player::overlay::PlayerOverlayScreen::key` is the one ladder they now share, and the
/// predicate's `key` term — a transport press must reach the toggle and leave the panel up — is
/// `OverlayKind::swallows_transport` plus the `PlayerReq::Transport` forward that replaces the
/// fall-through a surface cannot perform. The decisions those arms used to make with the player
/// adapter, the route and the trail in scope arrive back here as `PlayerReq`, drained by
/// [`player_requests`].)

/// Start the playing item over, playing: the Info card's *From beginning* and the
/// `from_beginning` command.
fn from_beginning(ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter) {
    request_seek(ps, pa, 0);
    resume_if_paused(ps, pa);
}

/// Leave playback for the page of `rk`, the Info card's *Go to Show/Movie* and the `go_to_detail`
/// command. An empty `rk` does nothing.
fn go_to_detail(
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    refresh_hubs: &mut bool,
    rk: &str,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) {
    // Leave playback through THE exit ritual, then override where it landed. This arm used
    // to hand-roll the exit — overlays + stop_bufferfeed — which is three quarters of
    // `exit_player` and silently dropped the other quarter: `route::cancel_play()` (a jump
    // taken while a play resolve was still in flight left it to land later on Detail,
    // starting audio the user cannot reach) and the armed hub refresh (Continue Watching
    // kept the resume point from BEFORE this session — exactly the stale-CW bug
    // `exit_player`'s doc warns a new exit path re-introduces). The override is the one
    // real difference: the Info card's "Go to Show/Movie" always lands on THIS rk's page,
    // whatever origin route the ritual would otherwise have chosen.
    if rk.is_empty() {
        return;
    }
    // The played leaf's server, read BEFORE the exit ritual — `detail_rk` is that
    // item's own show, so it is on the same machine, and the store this reads is torn
    // down below.
    let sid = bridge.metadata_view().playing()
        .map(|p| p.sid)
        .unwrap_or_else(plx_plex::plex::current_server);
    exit_player(player, pa, repause_at, refresh_hubs, pages);
    // A LANDING, not a navigation, so the page is SHOWN rather than pushed blindly:
    // the exit above has usually already put this very page on top (the show playback
    // started from), and `show_page` is a no-op there. It is also strictly better than
    // the flag it replaces — a Library -> detail -> play -> "Go to Show" returns to
    // the Library instead of to Home.
    super::bridge::show_page(pages, AppArg::Content(
        plx_screens::registry::ContentArg::Detail { sid, rk: rk.to_owned() },
    ));
}

// (`key_player_updown` stood here — UP/DOWN walking the HUD's ring, or spending the press on
// REVEALING a hidden transport. Ported to the page in phase 9 (now `Screen::links`, the groups' edge rules and `answer_edge`) and DELETED with
// its caller in phase 12 (PX-PLAYER): the loop kept calling this on the screen's own `hud`/`scrub`
// while the screen answered the same key through the dispatcher.)

/// **Hand the player menu about to open the rect it hangs from**, before `open_player_overlay` asks for it:
/// the compiled package's anchor for the opener that is asking (`PlayerScreen::menu_anchor`). The mount
/// consumes it (`AppMounter::player_menu_anchor`). A press that RE-ADDRESSES a menu already up mounts nothing,
/// and a page with no package or a panel that is not a menu has no anchor: both clear the seed, so a later
/// mount never inherits an earlier press's rect.
fn seed_menu_anchor(
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
    kind: plx_screens::player::overlay::OverlayKind,
) {
    let readdress = super::bridge::player_overlay_kind(pages).is_some_and(|up| up.slot() == kind.slot());
    let seeded = (!readdress)
        .then(|| {
            let chapters = plx_appkit::chapters_panel::has_chapters(bridge.metadata_view());
            super::bridge::player(pages)?.menu_opener(kind, chapters)
        })
        .flatten();
    bridge.seed_player_menu_anchor(seeded.map(|s| s.anchor));
    bridge.seed_player_menu_opener(seeded.and_then(|s| s.opener));
    // The More menu's folded rows (R2) ride the same press, and are cleared by every other open for the same reason.
    let folded = (!readdress && matches!(kind, plx_screens::player::overlay::OverlayKind::More { .. }))
        .then(|| super::bridge::player(pages).map(|screen| screen.more_folds(bridge.metadata_view())))
        .flatten()
        .unwrap_or_default();
    bridge.seed_player_more_folds(folded);
}

/// **THE performer of a [`HudCommand`](plx_appkit::player_hud::command::HudCommand)**: one `match` over the closed vocabulary, which every route to
/// a command ends in. A disc pressed with a key or pointer (`PlayerReq::Command`)
/// and a More-menu row folded from a package (the overlay closes More and asks
/// `PlayerReq::Command`) all end in this function, so a command can never mean one thing from a control and another from a menu.
///
/// It performs and does not decide: whether the command is enabled is the caller's, from
/// `HudCommand::enabled` over the frame's `HudModel` (the screen's stops are absent for a control
/// that is not). The commands that reach the media layer do so through the same functions their
/// keys and panels use: `toggle_play` is the Play/Pause key's own `toggle_play` and
/// [`apply_transport`], a `seek` is the burst of [`PlayerScreen::jump_by`](plx_screens::player::PlayerScreen::jump_by) then [`commit_seek`],
/// the Info card's two actions are [`from_beginning`] and [`go_to_detail`].
///
/// Except Previous and Next, which hand the queue to the transport and leave the HUD as it is, a
/// performed command keeps the transport up and extends its linger.
#[allow(clippy::too_many_arguments)]
pub(crate) fn perform_hud_command(
    command: plx_appkit::player_hud::command::HudCommand,
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    now: u32,
    refresh_hubs: &mut bool,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) {
    use plx_appkit::player_hud::command::HudCommand;
    use plx_media::route::QueueStep;
    use plx_screens::player::overlay::OverlayKind;
    if plx_media::route::is_live(&player.session) && !command.shown_live() { return; }
    match command {
        HudCommand::TogglePlay | HudCommand::Seek(_) => {
            super::bridge::send_player_message(pages,
                plx_screens::registry::AppMsg::PlayerHudCommand { command, now });
        }
        HudCommand::Previous | HudCommand::Next if !bridge.room_allows().queue => return,
        HudCommand::Previous => {
            queue_transport::step(&mut player.session, pa, QueueStep::Previous, pages, bridge);
            return;
        }
        HudCommand::Next => {
            queue_transport::step(&mut player.session, pa, QueueStep::Next, pages, bridge);
            return;
        }
        HudCommand::OpenTracks(tab) => {
            let kind = OverlayKind::Tracks { tab: tab.index() };
            seed_menu_anchor(pages, bridge, kind);
            super::bridge::open_player_overlay(&mut player.session, bridge.metadata_view(), pages, kind);
        }
        HudCommand::OpenMore(page) => {
            let kind = OverlayKind::More { page: page.page() };
            seed_menu_anchor(pages, bridge, kind);
            super::bridge::open_player_overlay(&mut player.session, bridge.metadata_view(), pages, kind);
        }
        // A section is the player page's own state: the performer addresses the page with the toggle, and the
        // page opens or closes it under the package's policy and seats its own focus.
        HudCommand::ToggleSection(section) => super::bridge::toggle_player_section(pages, section),
        HudCommand::FromBeginning => {
            if !bridge.watch_party_route(now, super::watch_party::Press::Seek { position_ns: 0 }) {
                from_beginning(&mut player.session, pa);
            }
        }
        HudCommand::GoToDetail => {
            if let Some(rk) = plx_appkit::info_panel::detail_rk(bridge.metadata_view()).map(str::to_owned) {
                go_to_detail(player, pa, repause_at, refresh_hubs, &rk, pages, bridge);
            }
        }
        HudCommand::ToggleStats => crate::app::diagnostics::toggle(),
    }
    super::bridge::send_player_message(pages,
        plx_screens::registry::AppMsg::PlayerExtendHud { now, duration_ms: HUD_LINGER_MS });
}

pub(crate) fn room_allows(seat: super::watch_party::Seat) -> plx_appkit::player_hud::RoomAllows {
    plx_appkit::player_hud::RoomAllows {
        queue: !matches!(seat, super::watch_party::Seat::Guest { .. }),
        skip: !matches!(seat, super::watch_party::Seat::Guest { can_control: false }),
    }
}

fn transport_press(play: Option<bool>, viewer_paused: bool) -> super::watch_party::Press {
    if super::lifecycle::transport_target(play, viewer_paused) {
        super::watch_party::Press::Pause
    } else {
        super::watch_party::Press::Play
    }
}

fn route_transport(
    ps: &plx_media::route::PlaybackSession,
    pa: &plx_media::player::adapter::PlayerAdapter,
    bridge: &mut super::bridge::Bridge,
    now: u32,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    play: Option<bool>,
) -> bool {
    let routed = bridge.watch_party_route(now, transport_press(play, super::lifecycle::viewer_paused_for(ps, pa)));
    if routed {
        super::bridge::send_player_message(pages,
            plx_screens::registry::AppMsg::PlayerExtendHud { now, duration_ms: HUD_LINGER_MS });
    }
    routed
}

pub(crate) fn room_takes_transport(app: &mut super::App, play: Option<bool>) -> bool {
    super::bridge::player(&app.pages).is_some()
        && route_transport(&app.player.session, &app.adapters.player, &mut app.runtime.bridge(&mut app.bridge),
            app.last_input, &mut app.pages, play)
}

/// Perform a [`PlayerReq::Transport`](plx_screens::registry::PlayerReq::Transport): the play/pause toggle (or a one-way PLAY or PAUSE), then keep the
/// transport up. The one path the keys, OK on the picture, a panel's fall-through and the
/// `toggle_play` command share.
pub(super) fn apply_transport(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    play: Option<bool>,
    now: u32,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
) -> bool {
    let target = super::lifecycle::transport_target(play, super::lifecycle::viewer_paused_for(ps, pa));
    let accepted = set_transport_paused(ps, pa, target);
    super::bridge::send_player_message(pages,
        plx_screens::registry::AppMsg::PlayerExtendHud { now, duration_ms: HUD_LINGER_MS });
    accepted
}

/// Perform a [`PlayerReq::SeekTo`](plx_screens::registry::PlayerReq::SeekTo): seek, and resume a paused film.
fn apply_seek_to(ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter, ns: i64) {
    request_seek(ps, pa, ns);
    resume_if_paused(ps, pa);
}



/// Activate the Skip pill or the Up Next item the cursor is on, then keep the transport up. Same
/// value the draw used: the slot is the page's own. (Its `true` answer used to clear the loop's
/// client-side hold-repeat sym as well, so an async route flip could not repeat a held key into
/// the next screen. That timer is gone with phase 10 — see `App::down_sym` — and
/// surfaces pace their own `Edge::Repeat`. A card page's held direction is the loop's
/// (`run::step_held_direction`), and it ends on a page that declares no `held_step_ms`.)
#[allow(clippy::too_many_arguments)]
fn activate_stand_in(
    player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    repause_at: &mut i64,
    ctrl: plx_appkit::player_hud::ControlSlot,
    now: u32,
    refresh_hubs: &mut bool,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) {
    let btn = super::bridge::player(pages).map_or(0, |screen| screen.hud.nav.btn);
    activate_ctrl_row(player, pa, repause_at, ctrl, refresh_hubs, btn, pages, bridge);
    super::bridge::send_player_message(pages,
        plx_screens::registry::AppMsg::PlayerExtendHud { now, duration_ms: HUD_LINGER_MS });
}

/// PAUSE — the dedicated transport key, which only ever pauses (PLAY is its other half).
pub(crate) fn key_pause(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    now: u32,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
) {
    if super::bridge::player(pages).is_some() && !super::lifecycle::viewer_paused_for(ps, pa) {
        if set_transport_paused(ps, pa, true) {
            plx_telemetry::diag::event(plx_telemetry::diag::schema::DiagEvent::FeatureUsed {
                feature: plx_telemetry::diag::schema::Feature::Pause,
            });
        }
    }
    super::bridge::send_player_message(pages,
        plx_screens::registry::AppMsg::PlayerExtendHud { now, duration_ms: HUD_LINGER_MS });
}

/// PLAY — off the player route it starts the buffer-feed and enters the player; on it, it un-pauses.
pub(crate) unsafe fn key_play(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    now: u32,
    foreground: &mut ForegroundLifecycle,
    repause_at: &mut i64,
    ptr: &mut Pointer,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut super::bridge::Bridge,
) {
    let was_off_player = super::bridge::player(pages).is_none();
    if (was_off_player || foreground.awaiting_load())
        && !super::run::admit_door_play(pages, false, now, || {
            Some(super::PendingExtensionPlay::ResumeKeyPlay)
        })
    {
        return;
    }
    // Off the player a started session's pending clock belongs to a player a real exit removed, so
    // the press must not be intercepted by its retry: the machine drops it itself.
    let input = if was_off_player {
        ForegroundInput::PlayKeyOffPlayer
    } else {
        ForegroundInput::PlayKey
    };
    let activation = drive_foreground(
        foreground,
        ps,
        input,
        &mut PlayerForegroundActuator { pa, repause_at },
    );
    if matches!(activation, ForegroundActivation::Launched) {
        // **A suspended session keeps its ORIGIN, and now it keeps its ENTRY too.** The lifecycle
        // arm used to force the route to Home, which retired the player entry and the page under
        // it; a park moves no page at all. If an extension gate replaced `AppArg::Player` while
        // the session was parked (`was_off_player`), re-enter through `enter_player` so `Origin`
        // and the HUD seed are restored instead of leaving `origin == None`.
        if was_off_player {
            enter_player(pages, bridge, Origin::Here, None);
            bridge.seed_player_hud(plx_screens::player::input::HUD_LINGER_MS);
        } else {
            super::bridge::show_page(pages, AppArg::Player);
        }
    } else if matches!(activation, ForegroundActivation::Ordinary) {
        if was_off_player {
            if plx_media::player::start_playback(ps, pa) {
                // The origin is the page the PLAY key was pressed on — through the same one door
                // `start_playback` uses, so the seed and the push cannot drift apart here.
                enter_player(pages, bridge, Origin::Here, None);
                // Keep the ordinary off-route start's existing stale-Pause defense. A foreground
                // transition applies its explicit clock intent through the lifecycle actuator.
                if super::lifecycle::viewer_paused_for(ps, pa) {
                    set_transport_paused(ps, pa, false);
                }
            }
        } else if super::lifecycle::viewer_paused_for(ps, pa) {
            set_transport_paused(ps, pa, false);
        }
    }
    if was_off_player && !ptr.dpad_mode {
        bridge.shell().hide_pointer();
        ptr.enter_dpad();
    }
    super::bridge::send_player_message(pages,
        plx_screens::registry::AppMsg::PlayerExtendHud { now, duration_ms: HUD_LINGER_MS });
}

// (`key_scrub` and `seed_scrub` stood here — the LEFT/RIGHT ladder for the player route and the
// in-flight-target seed a fresh gesture starts from. Both are `PlayerScreen`'s since phase 12
// (PX-PLAYER): `key_scrub_fresh` runs the same `ScrubPress` dispatch, and the seed is
// `player::intended_pos_ns` read at the same moment for the same reason — while a prior commit's
// seek is still landing, `playpos()` reports the PRE-seek spot, so a quick re-press seeded off it
// would jump back to where the last one started.
//
// The rules those two docs carried are not lost, and they are worth restating where the behaviour
// now lives: a press that finds the HUD HIDDEN is spent RAISING it and moves nothing (the
// transport sits on a 4.5 s timer over full-screen video, so "where am I" and "take me back ten
// seconds" are two intentions the remote cannot tell apart, and reading every LEFT as the second
// cost a viewer their place); and a HOLD is not a tap, so the reveal still arms the gesture and
// the ordinary continuous scrub grows out of it as the repeats arrive. `ScrubPress` and
// `screens::player::input`'s own `a_hidden_hud_spends_the_press_on_itself` are where both are
// pinned.)

/// Run a play-plan landing and then observe the derived player state in the same frame. This tiny
/// seam is explicit because a refused `/decision` publishes `Error` inside the landing, after the
/// loop's ordinary report tick; BACK on the next frame can otherwise erase the only observation.
pub(crate) fn land_play_then_observe<S: ?Sized>(
    state: &mut S,
    land: impl FnOnce(&mut S),
    observe: impl FnOnce(&mut S),
) {
    land(state);
    observe(state);
}

/// **The scrub commit is a bare seek: the media layer owns "a paused film stays paused".**
///
/// `PlayerReq::CommitSeek` promises that a paused film stays paused; the pump keeps it
/// (`pump::native_seek_pump_tests` grades the arm, the landing and the re-pause). What is graded
/// here is the app's half of that contract: the commit asks for the seek and nothing else, so no
/// preroll, `resume_pend` or re-pause target is left for a caller to forget.
#[cfg(all(test, feature = "play-feed"))]
mod paused_seek_tests {
    use super::*;

    /// Every state this touches is a crate global, so the body holds `testlock::serial()`.
    #[test]
    fn a_scrub_commit_is_a_bare_seek_whether_or_not_the_film_is_paused() {
        let _g = plx_base::testlock::serial();
        let was_paused = plx_play_feed::shared::FEED_TX.paused.load(Relaxed);
        let (was_seek, was_seeking) = (plx_play_feed::shared::FEED_TX.seek_to_ns.load(Relaxed), plx_play_feed::shared::FEED_SHARED.seeking.load(Relaxed));
        for paused in [true, false] {
            let mut ps = plx_media::route::PlaybackSession::IDLE;
            let mut pa = crate::app::adapters::backends::test_adapter();
            plx_media::player::commit_paused(&mut ps, &mut pa, paused);
            commit_seek(&mut ps, &mut pa, 42_000_000_000);
            assert_eq!(plx_play_feed::shared::FEED_TX.seek_to_ns.load(Relaxed), 42_000_000_000,
                "the command itself must carry the target");
            assert!(!resume_pend(&ps));
            assert!(
                !plx_media::player::seek_preroll_active(&ps),
                "the pump opens the preroll when it arms the seek; the commit does not",
            );
        }
        // The commit published the Pause to the Feed's global: put it back, and the seek the commit
        // left in flight, which reads as `Seeking` to every later test of this binary.
        let mut ps = plx_media::route::PlaybackSession::IDLE;
        let mut pa = crate::app::adapters::backends::test_adapter();
        plx_media::player::commit_paused(&mut ps, &mut pa, was_paused);
        plx_play_feed::shared::FEED_TX.seek_to_ns.store(was_seek, Relaxed);
        plx_play_feed::shared::FEED_SHARED.seeking.store(was_seeking, Relaxed);
    }
}

#[cfg(test)]
mod play_landing_order_tests {
    use super::land_play_then_observe;
    use std::cell::RefCell;

    #[test]
    fn the_landing_seam_runs_publication_before_observation() {
        let order = RefCell::new(Vec::new());
        // The seam lends a state to both halves (the loop lends it `App`); what is pinned here is
        // the ORDER, so the state is a unit.
        land_play_then_observe(
            &mut (),
            |_| order.borrow_mut().push("landing"),
            |_| order.borrow_mut().push("observation"),
        );
        assert_eq!(*order.borrow(), ["landing", "observation"]);
    }
}

// D8 (UI restructure phase 12): relocated verbatim from `app/mod.rs`'s `delete_local_data_tests`.
// `delete_outcome` (the function under test) stays in `app/input.rs`, beside
// `delete_all_local_data_and_sign_out` — its own caller — which is `input.rs`'s one Settings
// operation that outlives the screen that asked for it; this module is where D8 asks the TEST to
// land, matching that the operation ends a live session exactly as every other exit-of-playback
// path this file owns does.
#[cfg(test)]
mod delete_local_data_tests {
    //! **Where the app lands after Delete all local data.** The branch itself is inside the SDL
    //! key loop, so the decision is lifted into [`delete_outcome`] and graded here.
    use super::*;

    /// **Reported 2026-09-02: deleting everything left the user in Settings, and BACK out of it
    /// landed on an empty Home.** Both halves are this one branch. `delete_all_local_data` erases
    /// the session unconditionally and only then reports what it could not unlink, so gating the
    /// navigation on that report meant a single leftover file stranded a signed-out app on a
    /// browsing screen — with no route back to sign-in short of relaunching.
    ///
    /// A leftover is not exotic: the candidate lists span BOTH webOS install prefixes, and the two
    /// jail profiles disagree about which of those are writable, so `EACCES`/`EROFS` on a path
    /// this profile was never going to own is an ordinary outcome on a healthy television.
    #[test]
    fn a_file_that_could_not_be_removed_still_returns_the_user_to_sign_in() {
        assert!(
            delete_outcome(0).to_sign_in,
            "a clean delete goes to sign-in"
        );
        assert!(
            delete_outcome(3).to_sign_in,
            "and so does one that left files behind — the session is gone either way"
        );
    }

    /// The leftovers are still worth saying out loud; they are just not a reason to stay put.
    #[test]
    fn leftovers_are_reported_but_a_clean_sweep_says_nothing() {
        assert!(delete_outcome(1).report_leftovers);
        assert!(!delete_outcome(0).report_leftovers);
    }
}

/// **Where playback returns to.**
///
/// `app/mod.rs`'s `player_return_tests` stood here until D1, over an `Origin::From(Node)` — a whole
/// described history entry, re-derived from the live stores at every launch site by `origin_here`,
/// because a `Route` names a KIND of page and BACK has to land on the RIGHT one. The origin is an
/// [`Origin`] now: the `EntryId` (plus instance) of the page that was on top when Play was pressed,
/// seeded at the player's own mount and read back off the mounted screen. There is nothing to
/// re-derive and no second history to reconcile, so these tests grade the production page push and
/// shared return decision over retained entries. They do not execute native teardown. The menu activation chain through
/// production launch policy is exercised in `app/input.rs`'s subordinate tests.
///
/// The two halves the old module could not reach are here for the same reason: the entry that
/// comes back is the entry that left, so its MEMORY comes back with it (the `Spot`), and an origin
/// that is no longer on the stack is a real container state rather than an `unwrap_or`.
#[cfg(test)]
mod player_return_tests {
    use super::super::bridge::{self, AppHost};
    use super::{enter_player, return_from_player, Origin};
    use plx_plex::plex::ServerId;
    use plx_screens::registry::{AppArg, ContentArg, PageMemory};
    use plx_ui::dispatch::Dispatcher;
    use plx_ui::fixture::tick;
    use plx_ui::screen::ScreenArg;

    const A: ServerId = ServerId::from_raw(0);
    const B: ServerId = ServerId::from_raw(1);

    fn detail(sid: ServerId, rk: &str) -> AppArg {
        AppArg::Content(ContentArg::Detail { sid, rk: rk.into() })
    }
    fn person(key: &str) -> AppArg {
        AppArg::Content(ContentArg::Person {
            sid: A,
            key: key.into(),
            guid: String::new(),
            name: String::new(),
            thumb: String::new(),
        })
    }

    /// The container, driven by the app's own frame — no `App`, no SDL, no engine.
    struct Pages {
        d: Dispatcher<AppHost>,
        rig: crate::app::runtime_owners::Harness,
        t: u32,
    }

    impl Pages {
        fn new() -> Self {
            plx_plex::plex::reset_servers_for_test();
            Self {
                d: Dispatcher::<AppHost>::new(),
                rig: crate::app::runtime_owners::Harness::new(|| 0),
                t: 0,
            }
        }

        /// Enough frames for a `PageDip` to reach its floor, apply the op and ramp back up.
        fn settle(&mut self) {
            for _ in 0..24 {
                self.t += 16;
                bridge::frame(&mut self.d, &mut self.rig.bridge(), tick(self.t), vec![]);
            }
        }

        fn stand_on(&mut self, arg: AppArg) -> &mut Self {
            bridge::show_page(&mut self.d, arg);
            self.settle();
            self
        }

        fn top(&self) -> AppArg {
            self.d.top_arg().cloned().expect("a page is on top")
        }

        fn top_entry(&self) -> plx_machine::machine::EntryId {
            self.d.nav.top_page().expect("a page is on top").id
        }

        /// **Press Play** — production's own page-level ritual, called directly:
        /// `start_playback`'s `if entering { … }` block and the PLAY key's foreground start are
        /// both exactly this call. Nothing is re-typed here, which is what lets the auto-advance
        /// case below grade the real reuse rule rather than a copy of it.
        fn play(&mut self, from: Origin) {
            enter_player(&mut self.d, &mut self.rig.bridge(), from, None);
            self.settle();
        }

        /// One real key press, through the app's own frame.
        fn press(&mut self, key: plx_machine::machine::Key) {
            self.t += 16;
            let at = tick(self.t);
            bridge::frame(&mut self.d, &mut self.rig.bridge(), at, vec![plx_ui::fixture::key(key, at)]);
            self.settle();
        }

        /// The `Spot` an entry's return memory is holding.
        fn spot_of(&self, entry: plx_machine::machine::EntryId) -> plx_data::metadata::Spot {
            match &self.d.nav.entry(entry).expect("the entry is on the stack").ret.memory {
                PageMemory::Detail(memory) => memory.spot.clone(),
                other => panic!("a detail entry remembers a detail page, not {other:?}"),
            }
        }

        /// **Stop / BACK / EOS** at the shared production return boundary. `exit_player` calls
        /// this same decision after its native teardown; there is no test-side origin match.
        fn back_out(&mut self) {
            return_from_player(&mut self.d);
            self.settle();
        }
    }

    /// The rule, over every screen playback can be started from: **you come back to the page you
    /// were standing on.** Home was the one that was already right before the fix this module was
    /// written for; the other four were all landing on Home.
    ///
    /// It is one assertion per launch page and it no longer needs a `Node` alphabet to say so:
    /// the page that comes back is compared to the page that was left, as an argument.
    #[test]
    fn a_session_returns_to_the_screen_it_was_launched_from() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("player-return-launch");
        for launched_from in [
            AppArg::Home,
            AppArg::Library,
            AppArg::Search,
            person("9"),
            detail(A, "7"),
        ] {
            let mut p = Pages::new();
            p.stand_on(launched_from.clone());
            let before = p.top_entry();
            p.play(Origin::Here);
            assert!(
                matches!(p.top(), AppArg::Player),
                "the player is the page that was pushed",
            );
            p.back_out();
            assert!(
                p.top().same_instance(&launched_from),
                "a session launched from {:?} came back to {:?}",
                launched_from.id(),
                p.top().id(),
            );
            assert_eq!(
                p.top_entry(),
                before,
                "…and to the SAME entry, not a second copy of that kind of page",
            );
        }
        plx_plex::plex::reset_servers_for_test();
    }

    /// A detail return names the SAME ITEM that was mounted — the whole reason the origin was a
    /// `Node` and not a `Route`, and the whole reason it is an `EntryId` now. `Route::Detail`
    /// could not say which page, and by the time BACK is pressed the PLAYED leaf's own detail is
    /// what is loaded, so re-deriving the target at the exit read the wrong item by construction.
    ///
    /// The server is part of that identity for the same reason it was part of `Node`'s: with a
    /// share registered, item 7 exists on both machines and is two different films. Here that is
    /// no longer a claim about a comparison — both pages are really on the stack, and the exit
    /// picks one of them.
    #[test]
    fn a_detail_return_names_the_item_that_was_mounted() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("player-return-detail");
        let mut p = Pages::new();
        p.stand_on(AppArg::Home);
        p.stand_on(detail(B, "7"));
        let shares_copy = p.top_entry();
        p.stand_on(detail(A, "7"));
        let ours = p.top_entry();
        assert_ne!(ours, shares_copy, "two servers' item 7 are two entries");
        p.play(Origin::Here);
        p.back_out();
        assert_eq!(p.top_entry(), ours, "the exit named the entry that was mounted");
        assert!(p.top().same_instance(&detail(A, "7")));
        plx_plex::plex::reset_servers_for_test();
    }

    /// **The page comes back at the spot it was left at** — the half the old module could not
    /// reach at all, because `Node::Detail`'s `spot` was a payload the exit re-derived rather than
    /// a page it kept. The entry the player is pushed over is the entry the `PopTo` lands on, so
    /// the `ReturnState` it wrote on the way out (`Dispatcher::return_state` → the screen's own
    /// `memory_at`) is the one it is handed back.
    ///
    /// The cursor is moved off the hero's first control FIRST, so that both the captured `Spot`
    /// and the restored focus are things a default page would not have — an assertion that a page
    /// comes back at `col = 0` grades nothing.
    #[test]
    fn the_page_underneath_keeps_the_spot_it_was_left_at() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("player-return-spot");
        let mut p = Pages::new();
        p.stand_on(AppArg::Home);
        p.stand_on(detail(A, "7"));
        let page = p.top_entry();
        p.press(plx_machine::machine::Key::Right);
        let left_on = p.d.focus().expect("the detail page holds the cursor");
        p.play(Origin::Here);
        let spot = p.spot_of(page);
        assert_ne!(
            spot,
            plx_data::metadata::Spot::default(),
            "the cursor really was moved before the session started: {spot:?}",
        );
        p.back_out();
        assert_eq!(p.top_entry(), page);
        assert_eq!(
            p.spot_of(page),
            spot,
            "the spot rode the entry through the session",
        );
        assert_eq!(
            p.d.focus(),
            Some(left_on),
            "…and so did the cursor, which is what the spot is a description of",
        );
        plx_plex::plex::reset_servers_for_test();
    }

    /// **Up Next must not rewrite the return page.** An auto-advance starts a NEW item while the
    /// player is already up: the user chose nothing, and the page on screen is the player itself.
    ///
    /// `Origin::Unchanged` is what keeps the chain pointing at the page they actually came from,
    /// however many episodes it runs for — and since D1 the mechanism is the container's: a second
    /// `NavOp::Push` would MINT a second player entry (push has no reuse rule), mount a screen
    /// with no seed, and land the exit on Home from the second episode onward.
    #[test]
    fn auto_advance_keeps_the_page_the_user_came_from() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("player-return-upnext");
        let mut p = Pages::new();
        p.stand_on(AppArg::Home);
        p.stand_on(detail(A, "7"));
        let show = p.top_entry();
        p.play(Origin::Here);
        let player = p.top_entry();
        for _ in 0..4 {
            p.play(Origin::Unchanged); // episode → episode → …
            assert_eq!(
                p.top_entry(),
                player,
                "an auto-advance changes the media, not the page",
            );
        }
        p.back_out();
        assert_eq!(
            p.top_entry(),
            show,
            "four auto-advances later, still the show page",
        );
        plx_plex::plex::reset_servers_for_test();
    }

    /// **The push is the product's dip, and the player is asked for twice inside it** — once by
    /// the Play press, once by a second Play (or the plan's landing) before the floor. The page
    /// the user pressed on is still the committed top for that whole window, so the second ask
    /// must neither prepare a fresh player that has lost the origin nor re-seed one that no mount
    /// will ever spend: the session still returns to the detail page, and the NEXT player mount
    /// that nobody seeded (`show_page(Player)`'s foreground restore) inherits nothing.
    #[test]
    fn a_second_play_inside_the_push_keeps_the_origin_and_leaves_no_seed() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("player-return-dip");
        let mut p = Pages::new();
        p.d.nav.tabs.stack.transition = Box::new(plx_ui::containers::transition::PageDip::new());
        p.stand_on(AppArg::Home);
        p.stand_on(detail(A, "7"));
        let page = p.top_entry();
        enter_player(&mut p.d, &mut p.rig.bridge(), Origin::Here, None);
        p.t += 16;
        bridge::frame(&mut p.d, &mut p.rig.bridge(), tick(p.t), vec![]);
        assert!(
            p.d.nav.tabs.stack.pending_target_mut().is_some_and(|e| e.inst.is_some()),
            "premise: the dip-out has prepared the player",
        );
        p.play(Origin::Here);
        assert!(matches!(p.top(), AppArg::Player));
        assert_eq!(p.d.nav.tabs.stack.depth(), 3, "one player, not two");
        p.back_out();
        assert_eq!(p.top_entry(), page, "the session came back to the detail page");

        bridge::show_page(&mut p.d, AppArg::Player);
        p.settle();
        assert_eq!(
            bridge::player(&p.d).and_then(|player| player.origin).map(|o| o.entry),
            None,
            "an unseeded player mount inherits no origin from the earlier session",
        );
        plx_plex::plex::reset_servers_for_test();
    }

    /// **An origin that is no longer on the stack falls back to Home** — the anti-strand floor
    /// that `return_page`'s `unwrap_or(Node::Home)` was, restated over a real container by
    /// `bridge::nav_pop_to`. It is reachable rather than hypothetical: a profile switch
    /// (`Dispatcher::reset_for_profile`) retires every entry there is, so a session that outlives
    /// one holds an `EntryId` that names nothing.
    #[test]
    fn an_origin_that_is_gone_falls_back_to_home() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("player-return-strand");
        let mut p = Pages::new();
        p.stand_on(AppArg::Home);
        p.stand_on(detail(A, "7"));
        p.play(Origin::Here);
        let stale = bridge::player(&p.d)
            .and_then(|player| player.origin)
            .expect("the mount consumed the seed");
        assert!(
            p.d.nav.entry(stale.entry).is_some(),
            "…and it named a real entry while the page was there",
        );

        // The switch every profile pick performs: the tree keeps nothing of the outgoing profile.
        bridge::switch_profile(&mut p.d);
        p.settle();
        assert!(p.d.nav.entry(stale.entry).is_none(), "the origin entry is gone");

        // A session that survived it re-enters the player still holding that id.
        p.rig.bridge().seed_player_origin(stale);
        bridge::nav_push(&mut p.d, AppArg::Player);
        p.settle();
        assert_eq!(
            bridge::player(&p.d).and_then(|player| player.origin).map(|o| o.entry),
            Some(stale.entry),
            "the stale origin really is what the exit will be asked about",
        );

        p.back_out();
        assert!(
            matches!(p.top(), AppArg::Home),
            "a stranded return lands on Home rather than on nothing: {:?}",
            p.top().id(),
        );
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn a_guid_only_person_returns_to_its_retained_entry() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("player-return-guid-only");
        let mut p = Pages::new();
        let arg = AppArg::Content(ContentArg::Person { sid: A, key: String::new(),
            guid: "plex://person/synthetic-person".into(), name: String::new(), thumb: String::new() });
        p.stand_on(AppArg::Home).stand_on(arg.clone());
        let before = p.top_entry();
        p.play(Origin::Here);
        assert_eq!(bridge::player(&p.d).unwrap().origin.unwrap().entry, before);
        p.back_out();
        assert_eq!(p.top_entry(), before, "a GUID is sufficient identity for the retained Person");
        assert!(p.top().same_instance(&arg));
        plx_plex::plex::reset_servers_for_test();
    }

    /// A live content entry carrying no item/person identity is not the stale-entry case. The
    /// production return boundary rejects each ContentArg shape explicitly and chooses Home.
    #[test]
    fn an_identityless_content_origin_falls_back_to_home() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("player-return-identityless");
        for origin in [
            AppArg::Content(ContentArg::Detail { sid: A, rk: String::new() }),
            AppArg::Content(ContentArg::Person { sid: A, key: String::new(), guid: String::new(),
                name: String::new(), thumb: String::new() }),
            AppArg::Content(ContentArg::Filmography { sid: A, key: String::new() }),
            AppArg::Content(ContentArg::Collection(plx_plex::plex::collections::CollectionRef::by_tag(A, 0, 0, ""))),
        ] {
            let mut p = Pages::new();
            p.stand_on(AppArg::Home).stand_on(origin);
            let live_origin = p.top_entry();
            p.play(Origin::Here);
            assert!(p.d.nav.entry(live_origin).is_some(),
                "the rejected origin is a live entry, not the stale-entry case");
            p.back_out();
            assert!(matches!(p.top(), AppArg::Home));
        }
        plx_plex::plex::reset_servers_for_test();
    }
}

#[cfg(test)]
mod play_start_caps_tests {
    //! **The app's play-start edge** ([`start_caps`]): every play, retry, queue item and next
    //! episode hands route this value, so a wrapper that returned the boot snapshot would let a
    //! learned refusal reach the Forced gate unapplied (S3 of the playback-refusal series). The
    //! route tier injects its own `devcaps::start_caps` value; this is the test of the wrapper
    //! that produces it from the install's session.
    use super::*;

    /// **#1048:** a set that announces DTS 5.1 and whose install has watched the pipeline refuse it.
    /// The start value lacks the combination, and the boot snapshot (write-once) is untouched.
    #[test]
    fn the_play_start_value_lacks_an_applied_refusal() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("play-start-value");
        let _set = plx_os::devcaps::firmware_on_this_thread_for_test(
            "fw",
            "B",
            plx_os::devcaps::Caps {
                audio: "aac,ac3,eac3,dts".into(),
                audio_channels: [("dts".into(), 6)].into(),
                ..plx_os::devcaps::Caps::assumed()
            },
        );
        let boot = plx_os::devcaps::caps();
        assert!(
            std::sync::Arc::ptr_eq(&start_caps(), &boot),
            "sanity: no row stored, so the start value is the boot snapshot itself"
        );

        let dts6 = plx_os::devcaps::Facet::Audio { codec: "dca".into(), channels: 6 };
        assert!(plx_plex::plex::session::record_named_refusal(&dts6), "the refusal is recorded in memory");
        assert_eq!(plx_plex::plex::session::learned_audio_refusals().len(), 1, "the row is recorded");

        let start = start_caps();
        assert!(!std::sync::Arc::ptr_eq(&start, &plx_os::devcaps::caps()), "a row in force makes a new value");
        assert!(!start.audio_supports("dts", 6), "the start value lost DTS 5.1");
        assert!(!start.forced_feeds_audio_track("dca", 6), "and Force Direct Play will not feed it");
        assert!(plx_os::devcaps::caps().audio_supports("dts", 6), "the boot value is untouched");

        plx_plex::plex::session::clear_learned_audio_refusals();
        assert!(std::sync::Arc::ptr_eq(&start_caps(), &boot), "clearing restores the boot snapshot");
    }
}

/// Both a manual press and an automatic expiry use this exact native-action path.
#[allow(clippy::too_many_arguments)]
fn perform_skip_prompt(player: &mut plx_media::player::machine::Player,
    pa: &mut plx_media::player::adapter::PlayerAdapter, repause_at: &mut i64,
    pr: plx_appkit::skip_pill::Prompt, refresh_hubs: &mut bool,
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>, bridge: &mut super::bridge::Bridge) -> bool {
    use plx_appkit::skip_pill::SkipAction;
    if plx_media::player::server_stop_applies(&player.session) || !bridge.room_allows().skip {
        return false;
    }
    bridge.metadata_run(plx_data::stores::metadata::MetadataCmd::MarkSkipped(pr.marker));
            plx_telemetry::diag::event(plx_telemetry::diag::schema::DiagEvent::FeatureUsed {
                feature: match pr.kind {
                    plx_data::metadata::MarkerKind::Intro => plx_telemetry::diag::schema::Feature::SkipIntro,
                    plx_data::metadata::MarkerKind::Credits => {
                        plx_telemetry::diag::schema::Feature::SkipCredits
                    }
                },
            });
            match pr.action {
                SkipAction::Seek(ns) => {
                    // Retire the segment FIRST: the seek lands on the preceding keyframe, which
                    // is usually still inside it, so without this the button comes straight back
                    // (see `metadata::mark_skipped`).
                    if !bridge.watch_party_route(super::clock::now(), super::watch_party::Press::Seek { position_ns: ns }) {
                        request_seek(&mut player.session, pa, ns);
                        resume_if_paused(&mut player.session, pa);
                    }
                    false
                }
                // a `final` credits segment: skipping it IS finishing the item
                SkipAction::Finish => {
                    player.session.finished = true;
                    let _ = finish_playback(player, pa, repause_at, refresh_hubs, pages, bridge);
                    true
                }
            }

}

#[cfg(all(test, feature = "sim", feature = "play-feed"))]
#[path = "watch_party_routing_tests.rs"]
mod watch_party_routing_tests;

#[cfg(test)]
mod uri_subtitle_off_tests {
    //! **Off on a URI driver that hands its cues to the app** (the Tizen driver). The track menu commits Off as
    //! `render_ordinal: -1, stream_id: 0`; `commit_track` must hand it to the driver (`select_uri_subtitle`, where Off
    //! is the app no longer drawing the cues), not to the re-resolve door, which refuses it on a qualifier that
    //! cannot carry a source track change and leaves the subtitle drawing.
    use plx_appkit::track_menu::TrackCommit;
    use plx_playback_contract::uri::NativeTrackIndex;
    use plx_playback_contract::{Capabilities, Operation, TrackChoice, TrackKind, TrackSelection};

    const CAPTIONING: Capabilities = Capabilities { progressive_uri: true, hls_uri: false, packet_feed: false,
        pause: true, seek: true, audio_track: true, subtitle_track: true, audio_off: false, subtitle_off: true };

    #[test]
    fn off_on_a_captioning_uri_driver_is_asked_of_the_driver_not_re_resolved() {
        let _serial = plx_base::testlock::serial();
        let subtitle = TrackSelection { kind: TrackKind::Subtitle, id: 77 };
        let (mut ps, mut pa, handle, route) = plx_media::player::adapter::open_fake_uri_for_test(CAPTIONING,
            vec![NativeTrackIndex { selection: subtitle, index: 0 }]);
        handle.set_delivers_captions(true);
        let mut meta = plx_data::stores::metadata::MetadataStore::default();

        assert!(super::commit_track(&mut ps, &mut pa, &mut meta, TrackCommit::Subtitle { render_ordinal: -1,
            stream_id: 0, sidecar_key: None, sidecar_codec: String::new(),
            memo: Some(plx_plex::plex::session::prefs::SubtitleMemo::Off) }), "the Off pick is accepted");
        let offs: Vec<_> = handle.dispatched().into_iter().filter(|(attempt, _, operation)|
            *attempt == route.contract_id() && *operation == Operation::SelectTrack { kind: TrackKind::Subtitle,
                choice: TrackChoice::Off }).collect();
        assert_eq!(offs.len(), 1, "Off reached the driver once: {:?}", handle.dispatched());
        assert!(!plx_media::route::play_pending(), "nothing was re-resolved");
        assert_eq!(pa.backend_snapshot().phase, plx_playback_contract::Phase::Active, "the play goes on");
        plx_media::route::reset_player_control_for_test(&ps);
    }

    #[test]
    fn sidecar_on_a_captioning_uri_driver_switches_in_place_without_re_resolving() {
        use plx_playback_contract::{DriverEvent, EvidenceSource, Observation, Observed};
        let _serial = plx_base::testlock::serial();
        plx_media::player::reset_subtitle();
        let subtitle = TrackSelection { kind: TrackKind::Subtitle, id: 77 };
        let (mut ps, mut pa, handle, route) = plx_media::player::adapter::open_fake_uri_for_test(CAPTIONING,
            vec![NativeTrackIndex { selection: subtitle, index: 0 }]);
        handle.set_delivers_captions(true);
        let mut meta = plx_data::stores::metadata::MetadataStore::default();

        assert!(super::commit_track(&mut ps, &mut pa, &mut meta, TrackCommit::Subtitle {
            render_ordinal: -1,
            stream_id: 88,
            sidecar_key: Some("/library/streams/88".into()),
            sidecar_codec: "srt".into(),
            memo: None,
        }), "the sidecar pick is accepted in place");
        let offs: Vec<_> = handle.dispatched().into_iter().filter(|(attempt, _, operation)|
            *attempt == route.contract_id() && *operation == Operation::SelectTrack { kind: TrackKind::Subtitle,
                choice: TrackChoice::Off }).collect();
        assert_eq!(offs.len(), 1, "sidecar pick silenced embedded cues once: {:?}", handle.dispatched());
        assert!(!plx_media::route::play_pending(), "nothing was re-resolved");
        assert_eq!(pa.backend_snapshot().phase, plx_playback_contract::Phase::Active, "the play goes on");

        let command = offs[0].1;
        handle.queue([
            DriverEvent::Observation { attempt: route.contract_id(),
                observation: Observation::TrackOff(Observed { value: TrackKind::Subtitle,
                    from: EvidenceSource::BackendReport }) },
            DriverEvent::TrackSettled { attempt: route.contract_id(), command,
                kind: TrackKind::Subtitle, choice: TrackChoice::Off },
        ]);
        let at = pa.backend_tick();
        let _ = pa.backend_poll_session_at(&mut ps, at);
        assert_eq!(plx_media::route::cur_sub_sid(&ps), 88, "sidecar stream id settled on the session");
        assert!(plx_media::player::sidecar::selected(), "sidecar is selected after Off settles");
        assert!(!plx_media::route::play_pending(), "still nothing re-resolved");

        plx_media::player::reset_subtitle();
        plx_media::route::reset_player_control_for_test(&ps);
    }

    /// webOS: the driver hands over no captions, and the app draws an external text file all the same.
    #[test]
    fn a_text_sidecar_on_a_uri_driver_without_captions_is_picked_without_re_resolving() {
        let _serial = plx_base::testlock::serial();
        plx_media::player::reset_subtitle();
        let (mut ps, mut pa, handle, _) = plx_media::player::adapter::open_fake_uri_for_test(CAPTIONING, vec![]);
        assert!(!pa.uri_delivers_captions());
        let file = |codec| Some(("/library/streams/88", codec));
        assert!(!super::uri_subtitle_needs_sync(&ps, &pa, -1, 88, file("srt")));
        assert!(super::uri_subtitle_needs_sync(&ps, &pa, -1, 88, file("vobsub")), "a picture file re-resolves");
        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        assert!(super::commit_track(&mut ps, &mut pa, &mut meta, TrackCommit::Subtitle { render_ordinal: -1,
            stream_id: 88, sidecar_key: Some("/library/streams/88".into()), sidecar_codec: "srt".into(), memo: None }));
        assert!(handle.dispatched().iter().any(|(_, _, operation)| *operation == Operation::SelectTrack {
            kind: TrackKind::Subtitle, choice: TrackChoice::Off }));
        assert!(!plx_media::route::play_pending(), "nothing was re-resolved");
        plx_media::player::reset_subtitle();
        plx_media::route::reset_player_control_for_test(&ps);
    }

    #[test]
    fn off_on_a_subtitle_off_uri_driver_without_captions_is_asked_of_the_driver_not_re_resolved() {
        let _serial = plx_base::testlock::serial();
        let subtitle = TrackSelection { kind: TrackKind::Subtitle, id: 77 };
        let (mut ps, mut pa, handle, route) = plx_media::player::adapter::open_fake_uri_for_test(CAPTIONING,
            vec![NativeTrackIndex { selection: subtitle, index: 0 }]);
        assert!(!pa.uri_delivers_captions());
        assert!(pa.uri_supports_subtitle_off());
        let mut meta = plx_data::stores::metadata::MetadataStore::default();

        assert!(super::commit_track(&mut ps, &mut pa, &mut meta, TrackCommit::Subtitle { render_ordinal: -1,
            stream_id: 0, sidecar_key: None, sidecar_codec: String::new(),
            memo: Some(plx_plex::plex::session::prefs::SubtitleMemo::Off) }), "the Off pick is accepted");
        let offs: Vec<_> = handle.dispatched().into_iter().filter(|(attempt, _, operation)|
            *attempt == route.contract_id() && *operation == Operation::SelectTrack { kind: TrackKind::Subtitle,
                choice: TrackChoice::Off }).collect();
        assert_eq!(offs.len(), 1, "Off reached the driver once: {:?}", handle.dispatched());
        assert!(!plx_media::route::play_pending(), "nothing was re-resolved");
        assert_eq!(pa.backend_snapshot().phase, plx_playback_contract::Phase::Active, "the play goes on");
        plx_media::route::reset_player_control_for_test(&ps);
    }
}

#[cfg(test)]
mod request_loaded_hero_with_tests {
    use super::*;
    use crate::app::bridge::test_support::Pms;
    use plx_data::metadata::{Detail, Episode, Season};
    use plx_plex::plex::{Origin, ServerId};
    use std::sync::Mutex;

    static RECORDED_PATHS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn record_pq_pms(path: &str) -> (&'static str, String) {
        RECORDED_PATHS.lock().unwrap().push(path.to_owned());
        if path.starts_with("/playQueues/777") {
            ("200 OK", r#"{"MediaContainer":{"playQueueID":777,"playQueueSelectedItemID":1,"Metadata":[]}}"#.into())
        } else {
            ("404 Not Found", String::new())
        }
    }

    fn setup_detail(meta: &mut plx_data::stores::metadata::MetadataStore, detail: Detail) {
        plx_data::metadata::set_current_for_test(meta.state_mut(), Some(detail));
    }

    fn movie_detail(sid: ServerId, rk: &str, resume_ms: i64, dur_ms: i64) -> Detail {
        Detail {
            sid,
            rk: rk.into(),
            kind: "movie".into(),
            title: "Film".into(),
            part: "/library/parts/1/file.mkv".into(),
            vcodec: "h264".into(),
            acodec: "aac".into(),
            resume_ms,
            dur_ms,
            ..Default::default()
        }
    }

    fn show_detail(sid: ServerId, rk: &str, ep_resume_ms: i64, ep_dur_ms: i64) -> Detail {
        Detail {
            sid,
            rk: rk.into(),
            kind: "show".into(),
            is_show: true,
            title: "Series".into(),
            seasons: vec![Season {
                rk: "s1".into(),
                index: 1,
                title: "Season 1".into(),
                leaf_count: 1,
                viewed_leaf_count: 0,
            }],
            episodes: vec![Episode {
                rk: "ep1".into(),
                title: "Pilot".into(),
                season: 1,
                index: 1,
                part: "/library/parts/2/ep1.mkv".into(),
                vcodec: "h264".into(),
                acodec: "aac".into(),
                resume_ms: ep_resume_ms,
                dur_ms: ep_dur_ms,
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        }
    }

    fn cancel_and_join(ps: &mut plx_media::route::PlaybackSession) {
        plx_media::route::cancel_play(ps);
        assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
    }

    #[test]
    fn offset_overrides_and_none_fallback_work_for_movies_and_shows() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("hero-with-offset");
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("hero-offset", "127.0.0.1", 1, "t", "c-hero-offset");
        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        let mut ps = plx_media::route::PlaybackSession::default();

        // Movie with saved viewOffset = 60s (10% of 600s).
        setup_detail(&mut meta, movie_detail(sid, "10", 60_000, 600_000));
        assert_eq!(request_loaded_hero_with(&mut ps, &mut meta, None, Some(0), None), Some(0));
        cancel_and_join(&mut ps);

        assert_eq!(
            request_loaded_hero_with(&mut ps, &mut meta, None, Some(123_000_000_000), None),
            Some(123_000_000_000)
        );
        cancel_and_join(&mut ps);

        assert_eq!(
            request_loaded_hero_with(&mut ps, &mut meta, None, None, None),
            Some(60_000_000_000)
        );
        cancel_and_join(&mut ps);

        // Show with episode viewOffset = 90s.
        setup_detail(&mut meta, show_detail(sid, "20", 90_000, 1_800_000));
        assert_eq!(request_loaded_hero_with(&mut ps, &mut meta, None, Some(0), None), Some(0));
        cancel_and_join(&mut ps);

        assert_eq!(
            request_loaded_hero_with(&mut ps, &mut meta, None, None, None),
            Some(90_000_000_000)
        );
        cancel_and_join(&mut ps);

        // No current detail returns None.
        plx_data::metadata::set_current_for_test(meta.state_mut(), None);
        assert_eq!(request_loaded_hero_with(&mut ps, &mut meta, None, Some(0), None), None);
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn play_queue_id_adopts_server_playqueue() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("hero-with-pq");
        assert!(plx_net::net::global_init() && plx_net::net::available());
        RECORDED_PATHS.lock().unwrap().clear();
        let pms = Pms::serve(record_pq_pms);
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("hero-pq", "127.0.0.1", pms.port, "t", "c-hero-pq");
        plx_plex::plex::client_for(sid).unwrap().set_link(plx_plex::plex::probe::Location::Local);
        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        let mut ps = plx_media::route::PlaybackSession::default();
        setup_detail(&mut meta, movie_detail(sid, "10", 60_000, 600_000));

        assert_eq!(request_loaded_hero_with(&mut ps, &mut meta, Some(777), Some(0), None), Some(0));
        assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
        plx_media::route::cancel_play(&mut ps);
        let seen = RECORDED_PATHS.lock().unwrap().clone();
        assert!(
            seen.iter().any(|p| p.starts_with("/playQueues/777")),
            "expected GET /playQueues/777 from request_play_adopted_queue, got {seen:?}"
        );
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn ephemeral_slots_retire_on_replacement_stop_and_exit() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("hero-with-ephem");
        plx_plex::plex::reset_servers_for_test();
        let perm = plx_plex::plex::register_for_test("perm", "127.0.0.1", 1, "t", "c-perm");
        let tls = Origin::parse("https://127.0.0.1:32443").unwrap();
        let ephem1 = plx_plex::plex::register_ephemeral_companion_with_client_id(
            "m-ephem-1", &tls, "transient-1", None, "c-ephem",
        );
        let ephem2 = plx_plex::plex::register_ephemeral_companion_with_client_id(
            "m-ephem-2", &tls, "transient-2", None, "c-ephem",
        );
        assert!(plx_plex::plex::is_ephemeral_server(ephem1));
        assert!(plx_plex::plex::is_ephemeral_server(ephem2));
        assert!(!plx_plex::plex::is_ephemeral_server(perm));

        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        let mut ps = plx_media::route::PlaybackSession::default();
        setup_detail(&mut meta, movie_detail(ephem1, "10", 0, 600_000));
        assert_eq!(request_loaded_hero_with(&mut ps, &mut meta, None, Some(0), None), Some(0));
        assert_eq!(plx_media::route::request_sid(&ps), Some(ephem1));
        assert!(plx_plex::plex::is_ephemeral_server(ephem1));

        // Replacing ephem1 with ephem2 retires ephem1 while keeping ephem2 live.
        setup_detail(&mut meta, movie_detail(ephem2, "11", 0, 600_000));
        assert_eq!(request_loaded_hero_with(&mut ps, &mut meta, None, Some(0), None), Some(0));
        assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
        assert!(!plx_plex::plex::is_ephemeral_server(ephem1), "replaced ephemeral slot must retire");
        assert!(plx_plex::plex::is_ephemeral_server(ephem2), "incoming ephemeral slot stays live");

        // When prior_req == cur_sid and keep_new != cur_sid, retire_overwritten_request_ephemeral keeps cur_sid live.
        retire_overwritten_request_ephemeral(Some(ephem2), perm, ephem2);
        assert!(plx_plex::plex::is_ephemeral_server(ephem2), "keep_cur must keep active cur_sid live");

        // Exiting playback retires ephem2 (and never touches permanent servers).
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut pa = plx_media::player::adapter::PlayerAdapter::new(mt);
        crate::app::run::end_playback_for_exit(&mut ps, &mut pa);
        assert!(!plx_plex::plex::is_ephemeral_server(ephem2), "exit must retire active/resolving ephemeral slot");
        assert!(plx_plex::plex::client_for(perm).is_some(), "permanent slot untouched");
        plx_media::route::cancel_play(&mut ps);
        assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn ephemeral_stop_end_and_queue_replace_keep_client_live_during_teardown_then_retire_and_wipe_token() {
        use plx_net::net::{mint_cert, spawn_scripted, Reply, TestCaGuard};
        use plx_playback_contract::{
            Capabilities, ContentTime, DriverEvent, EvidenceSource, Observation, Observed, Playback,
        };
        use std::time::{Duration, Instant};

        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("hero-ephem-teardown-order");
        if !plx_net::net::global_init() || !plx_net::net::available() || !plx_net::net::threaded_tls_ready() {
            return;
        }
        let cert = std::sync::Arc::new(mint_cert(&["127.0.0.1"]));
        let _ca = TestCaGuard::install(&cert.pem, "hero-ephem-teardown-order");
        let decided = r#"{"MediaContainer":{"Metadata":[{"Media":[{"Part":[{"key":"/library/parts/1/file.mkv","decision":"transcode","Stream":[{"streamType":1,"codec":"h264"},{"streamType":2,"codec":"aac"}]}]}]}]}}"#;
        let obs = spawn_scripted(
            std::sync::Arc::clone(&cert),
            [
                ("/video/:/transcode/universal/decision", Reply::ok(decided.as_bytes().to_vec())),
                ("/:/timeline", Reply::ok(b"{}".to_vec())),
                ("/video/:/transcode/universal/stop", Reply::ok(b"{}".to_vec())),
            ],
        );
        let tls_origin = Origin::parse(&format!("https://127.0.0.1:{}", obs.port)).unwrap();

        const CAPS: Capabilities = Capabilities {
            progressive_uri: true,
            hls_uri: false,
            packet_feed: false,
            pause: true,
            seek: true,
            audio_track: true,
            subtitle_track: true,
            audio_off: false,
            subtitle_off: false,
        };

        let install_ephemeral_active_play = |tag: &str, tok: &str| {
            plx_plex::plex::reset_servers_for_test();
            let ephem = plx_plex::plex::register_ephemeral_companion_with_client_id(
                tag, &tls_origin, tok, None, "cid-order",
            );
            let client = plx_plex::plex::client_for(ephem).expect("ephemeral client resolves");
            client.set_link(plx_plex::plex::probe::Location::Local);

            let (mut ps, mut pa, handle, route) =
                plx_media::player::adapter::open_fake_uri_for_test(
                    CAPS,
                    Vec::<plx_playback_contract::uri::NativeTrackIndex>::new(),
                );
            let mut meta = plx_data::stores::metadata::MetadataStore::default();
            setup_detail(&mut meta, movie_detail(ephem, "101", 0, 600_000));
            assert_eq!(request_loaded_hero_with(&mut ps, &mut meta, None, Some(0), None), Some(0));

            let deadline = Instant::now() + Duration::from_secs(5);
            while plx_media::route::pump_play(&mut ps, &mut meta).is_none() {
                assert!(Instant::now() < deadline, "resolve timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(plx_media::route::cur_sid(&ps), ephem);
            assert!(plx_plex::plex::client_for(ephem).is_some());

            let attempt = route.contract_id();
            handle.queue([
                DriverEvent::Observation {
                    attempt,
                    observation: Observation::Playback(Observed {
                        value: Playback::Playing,
                        from: EvidenceSource::BackendReport,
                    }),
                },
                DriverEvent::Observation {
                    attempt,
                    observation: Observation::Position(Observed {
                        value: ContentTime::from_millis(12_000),
                        from: EvidenceSource::BackendReport,
                    }),
                },
            ]);
            let at = pa.backend_tick();
            let _ = pa.backend_poll_session_at(&mut ps, at);

            (ephem, client, ps, pa, handle)
        };

        // 1. stop_player_resources keeps cur_client live during stop_playback, then retires + wipes token.
        {
            let before_len = obs.requests.lock().unwrap().len();
            let (ephem, client, ps, mut pa, _handle) =
                install_ephemeral_active_play("m-order-stop", "transient-stop-tok");
            let mut player = plx_media::player::machine::Player::new();
            player.session = ps;
            let mut repause_at = -1;
            let mut pages = plx_ui::dispatch::Dispatcher::<crate::app::bridge::AppHost>::new();

            super::stop_player_resources(&mut player, &mut pa, &mut repause_at, &mut pages);
            assert!(!plx_plex::plex::is_ephemeral_server(ephem), "retired after stop_player_resources");
            assert!(plx_plex::plex::client_for(ephem).is_none());

            plx_media::route::drain_scrobble();
            assert_eq!(client.token_for_test(), "", "token wiped after off-frame stop settles");

            let reqs: Vec<String> = obs.requests.lock().unwrap()[before_len..]
                .iter()
                .map(|r| String::from_utf8_lossy(r).into_owned())
                .collect();
            assert!(
                reqs.iter().any(|r| r.starts_with("GET /video/:/transcode/universal/stop?") && r.contains("X-Plex-Token=transient-stop-tok")),
                "stop_player_resources must preserve cur_client for transcode stop: {reqs:?}"
            );
            plx_media::route::reset_player_control_for_test(&player.session);
        }

        // 2. end_playback_for_exit keeps cur_client live during stop_playback, then retires + wipes token.
        {
            let before_len = obs.requests.lock().unwrap().len();
            let (ephem, client, mut ps, mut pa, _handle) =
                install_ephemeral_active_play("m-order-exit", "transient-exit-tok");

            crate::app::run::end_playback_for_exit(&mut ps, &mut pa);
            assert!(!plx_plex::plex::is_ephemeral_server(ephem), "retired after end_playback_for_exit");
            assert!(plx_plex::plex::client_for(ephem).is_none());

            plx_media::route::drain_scrobble();
            assert_eq!(client.token_for_test(), "", "token wiped after exit stop settles");

            let reqs: Vec<String> = obs.requests.lock().unwrap()[before_len..]
                .iter()
                .map(|r| String::from_utf8_lossy(r).into_owned())
                .collect();
            assert!(
                reqs.iter().any(|r| r.starts_with("GET /video/:/transcode/universal/stop?") && r.contains("X-Plex-Token=transient-exit-tok")),
                "end_playback_for_exit must preserve cur_client for transcode stop: {reqs:?}"
            );
            plx_media::route::reset_player_control_for_test(&ps);
        }

        // 3. queue_transport::play keeps outgoing cur_client live during stop_for_replacement, then retires + wipes token.
        {
            let before_len = obs.requests.lock().unwrap().len();
            let (ephem, client, mut ps, mut pa, _handle) =
                install_ephemeral_active_play("m-order-qt", "transient-qt-tok");
            let perm = plx_plex::plex::register_for_test("perm-qt", "127.0.0.1", 1, "t-perm", "c-qt");
            let next_row = plx_plex::plex::QueueRow {
                item_id: 2,
                sid: perm,
                rk: "202".into(),
                kind: "movie".into(),
                title: "Next".into(),
                show_title: String::new(),
                show_rk: String::new(),
                watched: false,
                season: 0,
                index: 0,
                thumb: String::new(),
                poster: String::new(),
                dur_ms: 0,
                resume_ms: 0,
                part: String::new(),
                vcodec: String::new(),
                acodec: String::new(),
            };
            let mut pages = plx_ui::dispatch::Dispatcher::<crate::app::bridge::AppHost>::new();
            let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
            let mut bridge = owner.bridge();

            let _ok = super::queue_transport::play(&mut ps, &mut pa, next_row, super::HUD_LINGER_MS, &mut pages, &mut bridge);
            assert!(!plx_plex::plex::is_ephemeral_server(ephem), "retired after queue_transport replacement stop");
            assert!(plx_plex::plex::client_for(ephem).is_none());

            plx_media::route::drain_scrobble();
            assert_eq!(client.token_for_test(), "", "token wiped after replacement stop settles");

            let reqs: Vec<String> = obs.requests.lock().unwrap()[before_len..]
                .iter()
                .map(|r| String::from_utf8_lossy(r).into_owned())
                .collect();
            assert!(
                reqs.iter().any(|r| r.starts_with("GET /video/:/transcode/universal/stop?") && r.contains("X-Plex-Token=transient-qt-tok")),
                "queue_transport::play must preserve cur_client during stop_for_replacement: {reqs:?}"
            );
            plx_media::route::cancel_play(&mut ps);
            assert!(plx_media::route::wait_resolve_workers_for_test(Duration::from_secs(5)));
            plx_media::route::reset_player_control_for_test(&ps);
        }

        plx_plex::plex::reset_servers_for_test();
    }
}

#[cfg(test)]
mod commit_track_pair_tests {
    use super::*;
    use crate::app::bridge::test_support::Pms;
    use plx_appkit::track_menu::TrackCommit;
    use plx_playback_contract::uri::NativeTrackIndex;
    use plx_playback_contract::{
        Capabilities, ContentTime, DriverEvent, EvidenceSource, Observation, Observed, Operation,
        Playback, TrackChoice, TrackKind, TrackSelection,
    };
    use std::time::{Duration, Instant};

    const CAPS: Capabilities = Capabilities {
        progressive_uri: true,
        hls_uri: false,
        packet_feed: false,
        pause: true,
        seek: true,
        audio_track: true,
        subtitle_track: true,
        audio_off: false,
        subtitle_off: true,
    };

    fn pms_handler_with_subs(path: &str) -> (&'static str, String) {
        pms_handler_with(path, true)
    }

    fn pms_handler_without_subs(path: &str) -> (&'static str, String) {
        pms_handler_with(path, false)
    }

    fn pms_handler_with(path: &str, include_subs: bool) -> (&'static str, String) {
        let subs = if include_subs {
            r#",{"id":81,"streamType":3,"codec":"srt"},{"id":82,"streamType":3,"codec":"srt"}"#
        } else {
            ""
        };
        if path.starts_with("/video/:/transcode/universal/decision") {
            (
                "200 OK",
                format!(
                    r#"{{"MediaContainer":{{"Metadata":[{{"Media":[{{"Part":[{{"id":7,"key":"/library/parts/7/file.mkv","decision":"directplay","Stream":[{{"id":1,"streamType":1,"codec":"h264"}},{{"id":71,"streamType":2,"codec":"aac","channels":2,"selected":true}},{{"id":72,"streamType":2,"codec":"aac","channels":2}}{subs}]}}]}}]}}]}}}}"#
                ),
            )
        } else if path.starts_with("/library/metadata/") || path.starts_with("/playQueues") {
            (
                "200 OK",
                format!(
                    r#"{{"MediaContainer":{{"machineIdentifier":"pair-pms","size":1,"playQueueID":1,"playQueueSelectedItemID":11,"playQueueTotalCount":1,"Metadata":[{{"ratingKey":"42","playQueueItemID":11,"type":"movie","title":"Film","duration":60000,"Media":[{{"videoCodec":"h264","audioCodec":"aac","width":1280,"height":720,"Part":[{{"id":7,"key":"/library/parts/7/file.mkv","Stream":[{{"id":1,"streamType":1,"codec":"h264"}},{{"id":71,"streamType":2,"codec":"aac","channels":2,"selected":true}},{{"id":72,"streamType":2,"codec":"aac","channels":2}}{subs}]}}]}}]}}]}}}}"#
                ),
            )
        } else {
            ("200 OK", "{}".into())
        }
    }

    struct MappedQualifier {
        mapped: Vec<NativeTrackIndex>,
        recorded: std::sync::Arc<std::sync::Mutex<Vec<(i64, i64)>>>,
    }

    impl plx_media::route::uri_preflight::OriginalQualifier for MappedQualifier {
        fn qualify(
            &self,
            _: &plx_base::task::OffFrame,
            request: plx_media::route::uri_preflight::OriginalRequest,
        ) -> plx_media::route::uri_preflight::Verdict {
            use plx_media::route::uri_preflight::{KnownSource, Verdict};
            self.recorded
                .lock()
                .unwrap()
                .push((request.selection.audio_sid, request.selection.subtitle_sid));
            let audio = u64::try_from(request.selection.audio_sid)
                .ok()
                .filter(|id| *id > 0)
                .map(TrackChoice::Selected)
                .unwrap_or(TrackChoice::Unspecified);
            Verdict::Known(KnownSource {
                selection: request.selection,
                source: plx_playback_contract::uri::UriSource::new(
                    request.source_url,
                    self.mapped.clone(),
                ),
                requirements: plx_playback_contract::Requirements {
                    source: plx_playback_contract::SourceKind::ProgressiveUri,
                    video: plx_playback_contract::Fidelity::Exact,
                    audio: plx_playback_contract::Fidelity::Exact,
                    audio_track: audio,
                    subtitle_track: request.subtitle_choice,
                },
                expires_at: plx_media::player::adapter::uri_source_expiry_after(
                    Duration::from_secs(30),
                ),
                certified_dolby_vision: None,
                certified_subtitle_source: None,
            })
        }
    }

    fn setup_uri(
        mapped: Vec<NativeTrackIndex>,
    ) -> (
        Pms,
        plx_media::route::PlaybackSession,
        plx_media::player::adapter::PlayerAdapter,
        plx_playback_contract::test_support::FakeUriHandle,
        plx_media::route::RouteStartAttempt,
        plx_data::stores::metadata::MetadataStore,
        std::sync::Arc<std::sync::Mutex<Vec<(i64, i64)>>>,
    ) {
        setup_uri_with(mapped, CAPS, true)
    }

    fn setup_uri_with(
        mapped: Vec<NativeTrackIndex>,
        caps: Capabilities,
        pms_subs: bool,
    ) -> (
        Pms,
        plx_media::route::PlaybackSession,
        plx_media::player::adapter::PlayerAdapter,
        plx_playback_contract::test_support::FakeUriHandle,
        plx_media::route::RouteStartAttempt,
        plx_data::stores::metadata::MetadataStore,
        std::sync::Arc<std::sync::Mutex<Vec<(i64, i64)>>>,
    ) {
        use plx_media::route::uri_preflight::{ProductEvidence, ResolvePort};
        use plx_playback_contract::test_support::FakeUriDriver;
        use plx_playback_contract::uri::DisplayEvidence;

        let pms = Pms::serve(if pms_subs { pms_handler_with_subs } else { pms_handler_without_subs });
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("pair-pms", "127.0.0.1", pms.port, "t", "c-pair");
        plx_plex::plex::client_for(sid)
            .unwrap()
            .set_link(plx_plex::plex::probe::Location::Local);

        let mut ps = plx_media::route::PlaybackSession::IDLE;
        plx_media::route::reset_player_control_for_test(&ps);
        ps.install_backends(plx_playback_contract::BackendSet::BOTH);
        let evidence = ProductEvidence {
            display: DisplayEvidence::ready("test"),
            callable: caps,
            certified: caps,
        };
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        ps.install_uri_preflight_port(Some(ResolvePort::new(
            evidence,
            std::sync::Arc::new(MappedQualifier {
                mapped: mapped.clone(),
                recorded: std::sync::Arc::clone(&recorded),
            }),
        )));

        let mut pa =
            plx_media::player::adapter::PlayerAdapter::new(unsafe { plx_base::task::MainThread::assume() });
        let (driver, handle) = FakeUriDriver::new(caps);
        for track in &mapped {
            handle.map_track(track.selection);
        }
        assert!(pa.install_uri_driver(Box::new(driver)).is_ok());

        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        assert!(plx_media::route::request_play(
            &mut ps,
            &mut meta,
            start_caps(),
            sid,
            "42",
            "/library/parts/7/file.mkv",
            "h264",
            "aac",
            "Film",
            "",
            None,
            "",
        ));
        let deadline = Instant::now() + Duration::from_secs(5);
        let resolved = loop {
            if let Some(plan) = plx_media::route::pump_play(&mut ps, &mut meta) {
                break plan;
            }
            assert!(Instant::now() < deadline, "resolve timed out");
            std::thread::sleep(Duration::from_millis(5));
        };
        let offer = resolved.uri_offer.expect("certified original URI offer");
        assert!(pa.offer_qualified_uri(&mut ps, offer).is_ok());
        let route = match plx_media::player::start_playback_tracked(&mut ps, &mut pa) {
            plx_media::player::BufferfeedStartOutcome::Launched(route) => route,
            other => panic!("expected Launched URI route, got {other:?}"),
        };
        let attempt = route.contract_id();
        handle.queue([DriverEvent::Observation {
            attempt,
            observation: Observation::Playback(Observed {
                value: Playback::ReadyAwaitPlay,
                from: EvidenceSource::BackendReport,
            }),
        }]);
        let at = pa.backend_tick();
        let _ = pa.backend_poll_session_at(&mut ps, at);

        let audio_cmd = handle
            .dispatched()
            .into_iter()
            .rev()
            .find_map(|(a, cmd, op)| match (a == attempt, op) {
                (
                    true,
                    Operation::SelectTrack {
                        kind: TrackKind::Audio,
                        choice: TrackChoice::Selected(71),
                    },
                ) => Some(cmd),
                _ => None,
            })
            .expect("startup audio SelectTrack command");
        handle.queue([DriverEvent::TrackSettled {
            attempt,
            command: audio_cmd,
            kind: TrackKind::Audio,
            choice: TrackChoice::Selected(71),
        }]);
        let at = pa.backend_tick();
        let _ = pa.backend_poll_session_at(&mut ps, at);

        if pms_subs {
            let sub_cmd = handle
                .dispatched()
                .into_iter()
                .rev()
                .find_map(|(a, cmd, op)| match (a == attempt, op) {
                    (
                        true,
                        Operation::SelectTrack {
                            kind: TrackKind::Subtitle,
                            choice: TrackChoice::Off,
                        },
                    ) => Some(cmd),
                    _ => None,
                })
                .expect("startup subtitle Off SelectTrack command");
            handle.queue([DriverEvent::TrackSettled {
                attempt,
                command: sub_cmd,
                kind: TrackKind::Subtitle,
                choice: TrackChoice::Off,
            }]);
            let at = pa.backend_tick();
            let _ = pa.backend_poll_session_at(&mut ps, at);
        }

        handle.queue([
            DriverEvent::Observation {
                attempt,
                observation: Observation::Playback(Observed {
                    value: Playback::Playing,
                    from: EvidenceSource::BackendReport,
                }),
            },
            DriverEvent::Observation {
                attempt,
                observation: Observation::Position(Observed {
                    value: ContentTime::from_millis(12_000),
                    from: EvidenceSource::BackendReport,
                }),
            },
        ]);
        let at = pa.backend_tick();
        let _ = pa.backend_poll_session_at(&mut ps, at);

        let stream = |id: i64| plx_data::metadata::Stream { id, ..Default::default() };
        assert!(meta.run(plx_data::stores::metadata::MetadataCmd::InstallPlaying(Some(
            plx_data::metadata::PlayingItem {
                audio: vec![stream(71), stream(72)],
                subs: vec![stream(81), stream(82)],
                ..plx_data::metadata::PlayingItem::with_subs(Vec::new())
            },
        ))));
        (pms, ps, pa, handle, route, meta, recorded)
    }

    fn audio_commit(sid: i64) -> TrackCommit {
        TrackCommit::Audio {
            carried: plx_media::route::CarriedAudio::named(sid, 0),
            memo: None,
        }
    }

    fn sub_commit(render_ordinal: i32, stream_id: i64) -> TrackCommit {
        TrackCommit::Subtitle {
            render_ordinal,
            stream_id,
            sidecar_key: None,
            sidecar_codec: String::new(),
            memo: None,
        }
    }

    #[test]
    fn coalesces_into_source_tracks_when_either_needs_sync_reconfigure() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("commit-pair-sync");
        assert!(plx_net::net::global_init() && plx_net::net::available());

        // 1. Mapped audio (72) + subtitle Off (needs sync when driver lacks subtitle_off).
        let mapped_case1 = vec![
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 71 }, index: 0 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 72 }, index: 1 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Subtitle, id: 81 }, index: 0 },
        ];
        let no_subtitle_off = Capabilities { subtitle_off: false, ..CAPS };
        let (_pms, mut ps, mut pa, handle, _route, mut meta, _recorded) =
            setup_uri_with(mapped_case1, no_subtitle_off, false);
        let before = handle.dispatched().len();
        assert!(commit_track_pair(&mut ps, &mut pa, &mut meta, Some(audio_commit(72)), Some(sub_commit(-1, 0))));
        let after = &handle.dispatched()[before..];
        assert!(
            !after.iter().any(|(_, _, op)| matches!(op, Operation::SelectTrack { .. })),
            "must not dispatch sequential SelectTrack before SourceTracks: {after:?}",
        );
        assert!(plx_media::route::play_pending());
        assert_eq!(plx_media::route::cur_sub_mode(&ps), plx_media::route::SubMode::Off);
        assert_eq!(
            ps.attempt_origin(),
            plx_media::player::attempt_metrics::Origin::ViewerReconfigure
        );
        assert!(plx_media::route::wait_resolve_workers_for_test(Duration::from_secs(5)));
        plx_media::route::cancel_play(&mut ps);
        plx_media::route::reset_player_control_for_test(&ps);

        // 2. Unmapped audio (72) + mapped subtitle (82) -> also coalesces upfront.
        let mapped_case2 = vec![
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 71 }, index: 0 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Subtitle, id: 82 }, index: 0 },
        ];
        let (_pms, mut ps, mut pa, handle, _route, mut meta, _recorded) = setup_uri(mapped_case2);
        let before = handle.dispatched().len();
        assert!(commit_track_pair(&mut ps, &mut pa, &mut meta, Some(audio_commit(72)), Some(sub_commit(1, 82))));
        let after = &handle.dispatched()[before..];
        assert!(
            !after.iter().any(|(_, _, op)| matches!(op, Operation::SelectTrack { .. })),
            "must not dispatch SelectTrack when audio requires sync reconfigure: {after:?}",
        );
        assert!(plx_media::route::play_pending());
        assert_eq!(plx_media::route::cur_sub_mode(&ps), plx_media::route::SubMode::Track);
        assert_eq!(
            ps.attempt_origin(),
            plx_media::player::attempt_metrics::Origin::ViewerReconfigure
        );
        assert!(plx_media::route::wait_resolve_workers_for_test(Duration::from_secs(5)));
        plx_media::route::cancel_play(&mut ps);
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn dispatches_mapped_audio_and_subtitle_off_in_place_when_subtitle_off_supported() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("commit-pair-sub-off-inplace");
        assert!(plx_net::net::global_init() && plx_net::net::available());

        let mapped = vec![
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 71 }, index: 0 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 72 }, index: 1 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Subtitle, id: 81 }, index: 0 },
        ];
        let (_pms, mut ps, mut pa, handle, route, mut meta, _recorded) = setup_uri(mapped);
        assert!(!pa.uri_delivers_captions());
        assert!(pa.uri_supports_subtitle_off());
        let before = handle.dispatched().len();
        assert!(commit_track_pair(&mut ps, &mut pa, &mut meta, Some(audio_commit(72)), Some(sub_commit(-1, 0))));
        let selects: Vec<_> = handle.dispatched()[before..]
            .iter()
            .filter_map(|(attempt, _, op)| match (*attempt == route.contract_id(), *op) {
                (true, Operation::SelectTrack { kind, choice }) => Some((kind, choice)),
                _ => None,
            })
            .collect();
        assert_eq!(
            selects,
            vec![
                (TrackKind::Audio, TrackChoice::Selected(72)),
                (TrackKind::Subtitle, TrackChoice::Off),
            ]
        );
        assert!(!plx_media::route::play_pending());
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }

    /// A forced subtitle downloaded during playback is not among the streams the landing parked. An
    /// audio switch under Forced only still finds it, so it stays on screen (and, being external,
    /// keeps the server's selection from moving off it).
    #[test]
    fn forced_only_keeps_a_downloaded_sidecar_through_an_audio_switch() {
        use plx_data::metadata::{PlayingItem, Stream};
        use plx_media::route::{cur_sub_mode, cur_sub_sid, CarriedAudio, SubMode};
        let _serial = plx_base::testlock::serial();
        let (mut ps, _) = plx_media::route::enhancement_test_session(
            plx_media::route::EnhTestFixture { remux: None, ..Default::default() });
        plx_media::route::set_forced_only_lang_for_test(&mut ps, "eng");
        let mut pa = plx_media::player::adapter::PlayerAdapter::new(unsafe { plx_base::task::MainThread::assume() });
        let download = Stream { id: 9, external: true, forced: true, key: "/library/streams/9".into(),
            codec: "srt".into(), lang_code: "eng".into(), ..Default::default() };
        let second_audio = Stream { id: 72, index: 2, codec: "ac3".into(), channels: 2,
            lang_code: "eng".into(), ..Default::default() };
        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        assert!(meta.run(plx_data::stores::metadata::MetadataCmd::InstallPlaying(Some(PlayingItem {
            audio: vec![second_audio.clone()], ..PlayingItem::with_subs(vec![download.clone()]) }))));

        for commit in [
            TrackCommit::SubtitleForcedOnly { render_ordinal: -1, stream_id: 9,
                lang: "eng".into(), changed: true },
            TrackCommit::Audio { carried: CarriedAudio::from_stream(&second_audio, 1), memo: None },
        ] {
            commit_track(&mut ps, &mut pa, &mut meta, commit);
            assert_eq!((cur_sub_sid(&ps), cur_sub_mode(&ps)), (9, SubMode::ForcedOnly));
        }
        plx_media::player::sidecar::reset();
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn drain_uri_track_fallbacks_with_sid_zero_invokes_sub_mode_off_reconfigure() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("uri-fallback-sub-off");
        assert!(plx_net::net::global_init() && plx_net::net::available());

        let mapped = vec![
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 71 }, index: 0 },
        ];
        let (_pms, mut ps, mut pa, handle, route, mut meta, _recorded) = setup_uri(mapped);
        let attempt = route.contract_id();
        let before = handle.dispatched().len();
        assert!(commit_track(&mut ps, &mut pa, &mut meta, sub_commit(-1, 0)));
        let cmd = handle.dispatched()[before..]
            .iter()
            .find_map(|(a, cmd, op)| match (*a == attempt, *op) {
                (true, Operation::SelectTrack { kind: TrackKind::Subtitle, choice: TrackChoice::Off }) => Some(*cmd),
                _ => None,
            })
            .expect("dispatched Off SelectTrack command");
        handle.queue([plx_playback_contract::DriverEvent::ControlRefused {
            attempt,
            command: cmd,
            operation: Operation::SelectTrack { kind: TrackKind::Subtitle, choice: TrackChoice::Off },
            failure: plx_playback_contract::Failure::Refused,
        }]);
        let at = pa.backend_tick();
        let _ = pa.backend_poll_session_at(&mut ps, at);
        drain_uri_track_fallbacks(&mut ps, &mut pa, &mut meta);

        assert!(plx_media::route::play_pending(), "refused Off fallback must trigger viewer reconfigure");
        assert_eq!(plx_media::route::cur_sub_mode(&ps), plx_media::route::SubMode::Off);
        assert!(plx_media::route::wait_resolve_workers_for_test(Duration::from_secs(5)));
        plx_media::route::cancel_play(&mut ps);
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn dispatches_individually_when_both_tracks_are_natively_mapped() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("commit-pair-native");
        assert!(plx_net::net::global_init() && plx_net::net::available());
        let mapped = vec![
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 71 }, index: 0 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 72 }, index: 1 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Subtitle, id: 82 }, index: 0 },
        ];
        let (_pms, mut ps, mut pa, handle, route, mut meta, _recorded) = setup_uri(mapped);
        let before = handle.dispatched().len();
        assert!(commit_track_pair(&mut ps, &mut pa, &mut meta, Some(audio_commit(72)), Some(sub_commit(0, 82))));
        let selects: Vec<_> = handle.dispatched()[before..]
            .iter()
            .filter_map(|(attempt, _, op)| match (*attempt == route.contract_id(), *op) {
                (true, Operation::SelectTrack { kind, choice }) => Some((kind, choice)),
                _ => None,
            })
            .collect();
        assert_eq!(
            selects,
            vec![
                (TrackKind::Audio, TrackChoice::Selected(72)),
                (TrackKind::Subtitle, TrackChoice::Selected(82)),
            ]
        );
        assert!(!plx_media::route::play_pending());
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn native_refusal_of_one_half_preserves_both_requested_ids_in_source_tracks_fallback() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("commit-pair-refusal");
        assert!(plx_net::net::global_init() && plx_net::net::available());

        // Case 1: audio commits natively, subtitle is rejected synchronously (Busy behind 81) -> SourceTracks carries (72, 82).
        let mapped = vec![
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 71 }, index: 0 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 72 }, index: 1 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Subtitle, id: 81 }, index: 0 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Subtitle, id: 82 }, index: 1 },
        ];
        let (_pms, mut ps, mut pa, handle, _route, mut meta, _recorded) = setup_uri(mapped.clone());
        assert!(commit_track(&mut ps, &mut pa, &mut meta, sub_commit(0, 81)));
        handle.refuse_next_track_of(
            plx_playback_contract::TrackKind::Subtitle,
            plx_playback_contract::Failure::Busy,
        );
        assert!(commit_track_pair(&mut ps, &mut pa, &mut meta, Some(audio_commit(72)), Some(sub_commit(0, 82))));
        assert!(plx_media::route::play_pending());
        assert!(plx_media::route::wait_resolve_workers_for_test(Duration::from_secs(5)));
        let _ = plx_media::route::pump_play(&mut ps, &mut meta);
        assert_eq!(ps.source_selection().map(|s| (s.audio_sid, s.subtitle_sid)), Some((72, 82)));
        plx_media::route::cancel_play(&mut ps);
        plx_media::route::reset_player_control_for_test(&ps);

        // Case 2: audio is refused synchronously (Busy) while subtitle is also requested -> SourceTracks carries (72, 82).
        let (_pms, mut ps, mut pa, handle, _route, mut meta, _recorded) = setup_uri(mapped);
        handle.refuse_next_track(plx_playback_contract::Failure::Busy);
        assert!(commit_track_pair(&mut ps, &mut pa, &mut meta, Some(audio_commit(72)), Some(sub_commit(0, 82))));
        assert!(plx_media::route::play_pending());
        assert!(plx_media::route::wait_resolve_workers_for_test(Duration::from_secs(5)));
        let _ = plx_media::route::pump_play(&mut ps, &mut meta);
        assert_eq!(ps.source_selection().map(|s| (s.audio_sid, s.subtitle_sid)), Some((72, 82)));
        plx_media::route::cancel_play(&mut ps);
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }

    /// Issue #1927: once an Experimental playback has fallen back to Feed (e.g. after switching to
    /// DD 5.1 or enabling embedded subtitles), picking TrueHD in Forced or Auto mode — or turning
    /// embedded subtitles back Off — must re-enter URI via `ViewerReconfigure` and retire the live
    /// Feed attempt cleanly instead of failing Forced Direct Play or starting a Feed retranscode.
    #[cfg(feature = "play-feed")]
    #[test]
    fn feed_truehd_and_subtitle_off_reenter_uri_under_experimental() {
        use plx_media::route::uri_preflight::{ProductEvidence, ResolvePort};
        use plx_playback_contract::test_support::FakeUriDriver;
        use plx_playback_contract::uri::DisplayEvidence;
        use plx_plex::plex::session::UriEngine;

        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("feed-uri-reentry");
        assert!(plx_net::net::global_init() && plx_net::net::available());

        let pms = Pms::serve(|path| {
            if path.starts_with("/library/metadata/") || path.starts_with("/playQueues") {
                return (
                    "200 OK",
                    r#"{"MediaContainer":{"machineIdentifier":"reentry-pms","size":1,"playQueueID":1,"playQueueSelectedItemID":11,"playQueueTotalCount":1,"Metadata":[{"ratingKey":"42","playQueueItemID":11,"type":"movie","title":"Film","duration":1800000,"Media":[{"id":1,"videoCodec":"hevc","audioCodec":"truehd","bitrate":12000,"width":3840,"height":2160,"Part":[{"id":7,"key":"/library/parts/7/file.mkv","Stream":[{"id":70,"streamType":1,"codec":"hevc","width":3840,"height":2160},{"id":71,"streamType":2,"codec":"truehd","channels":8,"languageCode":"eng"},{"id":72,"streamType":2,"codec":"ac3","channels":6,"languageCode":"eng","selected":true},{"id":81,"streamType":3,"codec":"pgs","languageCode":"eng"}]}]}]}]}}"#.into(),
                );
            }
            if path.starts_with("/video/:/transcode/universal/decision") {
                return (
                    "200 OK",
                    r#"{"MediaContainer":{"generalDecisionCode":1000,"Metadata":[{"Media":[{"Part":[{"id":7,"key":"/library/parts/7/file.mkv","decision":"directplay","Stream":[{"id":70,"streamType":1,"codec":"hevc","decision":"copy"},{"id":72,"streamType":2,"codec":"ac3","channels":6,"decision":"copy"}]}]}]}]}}"#.into(),
                );
            }
            ("200 OK", r#"{"MediaContainer":{}}"#.into())
        });
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("reentry-pms", "127.0.0.1", pms.port, "t", "c-reentry");
        plx_plex::plex::client_for(sid)
            .unwrap()
            .set_link(plx_plex::plex::probe::Location::Local);

        let mut truehd_caps = plx_os::devcaps::Caps::assumed();
        truehd_caps.audio_channels.insert("truehd".into(), 8);
        truehd_caps.dts_restored = true;
        let truehd_caps = std::sync::Arc::new(truehd_caps);

        let caps = Capabilities {
            progressive_uri: true,
            hls_uri: false,
            packet_feed: false,
            pause: true,
            seek: true,
            audio_track: true,
            subtitle_track: false,
            audio_off: false,
            subtitle_off: true,
        };
        let mapped = vec![
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 71 }, index: 0 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 72 }, index: 1 },
        ];
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let prior_engine = plx_media::route::uri_engine();

        struct OptInQualifier(MappedQualifier);
        impl plx_media::route::uri_preflight::OriginalQualifier for OptInQualifier {
            fn qualify(
                &self,
                off: &plx_base::task::OffFrame,
                request: plx_media::route::uri_preflight::OriginalRequest,
            ) -> plx_media::route::uri_preflight::Verdict {
                if !request.uri_opt_in || request.requires_subtitle_burn {
                    return plx_media::route::uri_preflight::Verdict::Unknown(
                        plx_media::route::uri_preflight::UriDecline::NotOffered,
                    );
                }
                self.0.qualify(off, request)
            }
        }

        let run_case = |mode: plx_media::route::DirectPlayMode,
                        initial_sub_sid: i64,
                        commit: plx_appkit::track_menu::TrackCommit,
                        expected_pair: (i64, i64),
                        expected_sub_mode: Option<plx_media::route::SubMode>,
                        label: &str| {
            let mut ps = plx_media::route::PlaybackSession::IDLE;
            plx_media::route::reset_player_control_for_test(&ps);
            ps.install_backends(plx_playback_contract::BackendSet::BOTH);
            ps.install_uri_preflight_port(Some(ResolvePort::new(
                ProductEvidence {
                    display: DisplayEvidence::ready("test"),
                    callable: caps,
                    certified: caps,
                },
                std::sync::Arc::new(OptInQualifier(MappedQualifier {
                    mapped: mapped.clone(),
                    recorded: std::sync::Arc::clone(&recorded),
                })),
            )));

            let mut pa = crate::app::adapters::backends::test_adapter();
            let (driver, handle) = FakeUriDriver::new(caps);
            for track in &mapped {
                handle.map_track(track.selection);
            }
            assert!(pa.install_uri_driver(Box::new(driver)).is_ok());

            // Start a real Feed attempt (playing DD 5.1 on Standard/Feed while Experimental is enabled).
            let mut meta = plx_data::stores::metadata::MetadataStore::default();
            plx_media::route::restore_uri_engine(UriEngine::Off);
            assert!(plx_media::route::request_play(
                &mut ps,
                &mut meta,
                std::sync::Arc::clone(&truehd_caps),
                sid,
                "42",
                "/library/parts/7/file.mkv",
                "hevc",
                "ac3",
                "Film",
                "",
                None,
                "",
            ));
            let deadline = Instant::now() + Duration::from_secs(5);
            let first = loop {
                if let Some(plan) = plx_media::route::pump_play(&mut ps, &mut meta) {
                    break plan;
                }
                assert!(Instant::now() < deadline, "{label}: initial resolve timed out");
                std::thread::sleep(Duration::from_millis(5));
            };
            drop(first.uri_offer);
            let feed_route = match plx_media::player::start_playback_tracked(&mut ps, &mut pa) {
                plx_media::player::BufferfeedStartOutcome::Launched(route) => route,
                other => panic!("{label}: expected live Feed route, got {other:?}"),
            };
            assert!(plx_media::route::settle_route_start(
                &mut ps,
                feed_route,
                plx_media::route::RouteStartResult::Started,
            ));
            assert_eq!(
                ps.attempt_view().backend(),
                Some(plx_media::player::attempt_view::Backend::Feed)
            );
            plx_media::route::set_uri_engine_for_test(&mut ps, UriEngine::On);
            plx_media::route::set_direct_play_mode_for_test(&mut ps, mode);
            ps.bind_source_selection(plx_media::route::SourceSelection {
                server: sid,
                part_id: 7,
                audio_sid: 72,
                subtitle_sid: initial_sub_sid,
                audio_contract: plx_plex::plex::AudioEnhancements::NONE,
            });
            if initial_sub_sid > 0 {
                plx_media::route::set_subtitle(&mut ps, initial_sub_sid);
            }
            assert!(ps.ingest_attempt_facts(
                feed_route,
                plx_media::player::attempt_view::Backend::Feed,
                plx_media::player::attempt_view::AttemptFacts {
                    position_ns: Some(831_000_000_000),
                    ..Default::default()
                },
            ));

            recorded.lock().unwrap().clear();
            assert!(commit_track(&mut ps, &mut pa, &mut meta, commit), "{label}: commit_track failed");
            assert!(
                plx_media::route::play_verdict(&ps).is_none(),
                "{label}: must not raise a refusal verdict"
            );
            assert!(plx_media::route::play_pending(), "{label}: must trigger ViewerReconfigure resolve");
            assert_eq!(
                ps.attempt_origin(),
                plx_media::player::attempt_metrics::Origin::ViewerReconfigure,
                "{label}: origin must be ViewerReconfigure"
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            let replacement = loop {
                if let Some(plan) = plx_media::route::pump_play(&mut ps, &mut meta) {
                    break plan;
                }
                assert!(Instant::now() < deadline, "{label}: reconfigure resolve timed out");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(
                recorded.lock().unwrap().as_slice(),
                &[expected_pair],
                "{label}: URI qualifier must receive the viewer's selected tracks"
            );
            let offer = replacement.uri_offer.expect("reconfigure must qualify URI");
            assert!(pa.offer_qualified_uri(&mut ps, offer).is_ok());
            let uri_route = match plx_media::player::start_playback_tracked(&mut ps, &mut pa) {
                plx_media::player::BufferfeedStartOutcome::Launched(route) => route,
                other => panic!("{label}: expected Feed retirement + Launched URI route, got {other:?}"),
            };
            assert_ne!(uri_route, feed_route);
            assert_eq!(
                ps.attempt_view().backend(),
                Some(plx_media::player::attempt_view::Backend::Uri),
                "{label}: live Feed attempt must be retired and replaced by URI"
            );
            assert_eq!(
                pa.backend_snapshot().backend,
                Some(plx_playback_contract::BackendKind::Uri),
                "{label}: Feed attempt must be retired in favor of URI"
            );
            if let Some(sub_mode) = expected_sub_mode {
                assert_eq!(
                    plx_media::route::cur_sub_mode(&ps),
                    sub_mode,
                    "{label}: URI-original landing must preserve sub_mode"
                );
            }
            assert!(
                !ps.readout().paused() && !ps.readout().seek_preroll(),
                "{label}: Feed transport pause/preroll must be reset on Feed->URI retirement"
            );
            plx_media::player::stop_playback(&mut ps, &mut pa);
            plx_media::route::reset_player_control_for_test(&ps);
        };

        let truehd_pick = || plx_appkit::track_menu::TrackCommit::Audio {
            carried: plx_media::route::CarriedAudio {
                sid: 71,
                ordinal: 0,
                codec: "truehd".into(),
                channels: 8,
                can_normalize_loudness: false,
                immersive: true,
                sample_rate: 48_000,
                bit_depth: 24,
                dts_extension: false,
            },
            memo: None,
        };
        // 1. Forced Direct Play: picking TrueHD from Feed re-enters URI without ForcedFailure.
        run_case(
            plx_media::route::DirectPlayMode::Forced,
            0,
            truehd_pick(),
            (71, 0),
            None,
            "forced TrueHD from Feed",
        );
        // 2. Auto Direct Play: picking TrueHD from Feed re-enters URI instead of Feed retranscode.
        run_case(
            plx_media::route::DirectPlayMode::Auto,
            0,
            truehd_pick(),
            (71, 0),
            None,
            "auto TrueHD from Feed",
        );
        // 3. Embedded PGS on Feed -> Subtitle Off re-enters URI and preserves SubMode::Off.
        run_case(
            plx_media::route::DirectPlayMode::Auto,
            81,
            plx_appkit::track_menu::TrackCommit::Subtitle {
                render_ordinal: -1,
                stream_id: 0,
                sidecar_key: None,
                sidecar_codec: String::new(),
                memo: None,
            },
            (72, 0),
            Some(plx_media::route::SubMode::Off),
            "embedded PGS to Off from Feed",
        );
        // 4. Embedded PGS on Feed -> Forced Only (no forced match -> sid 0) re-enters URI and
        // preserves SubMode::ForcedOnly.
        run_case(
            plx_media::route::DirectPlayMode::Auto,
            81,
            plx_appkit::track_menu::TrackCommit::SubtitleForcedOnly {
                render_ordinal: -1,
                stream_id: 0,
                lang: "eng".into(),
                changed: true,
            },
            (72, 0),
            Some(plx_media::route::SubMode::ForcedOnly),
            "embedded PGS to ForcedOnly from Feed",
        );

        plx_media::route::restore_uri_engine(prior_engine);
        plx_plex::plex::reset_servers_for_test();
    }

    /// Regression for PR #1927 review findings:
    /// 1. Replacing an active Feed transcode via ViewerReconfigure retires the outgoing Feed PMS
    ///    transcode session (`transcode/universal/stop`) once without a spurious stopped scrobble.
    /// 2. If the qualified URI offer is declined before native start (`retry_declined_uri_source`
    ///    changes `attempt_origin` to `Recovery`), the fallback Feed landing still retires the
    ///    outgoing Feed attempt instead of hitting `LiveEngineStartRelation::Conflict`.
    /// 3. When `request_viewer_reconfigure` refuses (e.g. `PLAYER_CONTROL` is `Starting`), Feed
    ///    re-entry branches fall through to normal Feed track commit rather than dropping the pick.
    #[cfg(feature = "play-feed")]
    #[test]
    fn feed_reconfigure_retires_outgoing_transcode_handles_declined_uri_and_falls_back_when_busy() {
        use plx_media::route::uri_preflight::{ProductEvidence, ResolvePort};
        use plx_playback_contract::test_support::FakeUriDriver;
        use plx_playback_contract::uri::DisplayEvidence;
        use plx_plex::plex::session::UriEngine;

        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("feed-uri-reentry-safety");
        assert!(plx_net::net::global_init() && plx_net::net::available());

        static STOP_QUERIES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        static DECISION_SESSIONS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        STOP_QUERIES.lock().unwrap().clear();
        DECISION_SESSIONS.lock().unwrap().clear();
        fn handle_pms(path: &str, query: &str) -> (&'static str, String) {
            if path.starts_with("/video/:/transcode/universal/stop") {
                STOP_QUERIES.lock().unwrap().push(query.to_owned());
                return ("200 OK", String::new());
            }
            if path.starts_with("/library/metadata/") || path.starts_with("/playQueues") {
                return (
                    "200 OK",
                    r#"{"MediaContainer":{"machineIdentifier":"reentry-safe-pms","size":1,"playQueueID":1,"playQueueSelectedItemID":11,"playQueueTotalCount":1,"Metadata":[{"ratingKey":"42","playQueueItemID":11,"type":"movie","title":"Film","duration":1800000,"Media":[{"id":1,"videoCodec":"hevc","audioCodec":"truehd","bitrate":12000,"width":3840,"height":2160,"Part":[{"id":7,"key":"/library/parts/7/file.mkv","Stream":[{"id":70,"streamType":1,"codec":"hevc","width":3840,"height":2160},{"id":71,"streamType":2,"codec":"truehd","channels":8,"languageCode":"eng","selected":true},{"id":72,"streamType":2,"codec":"ac3","channels":6,"languageCode":"eng"},{"id":81,"streamType":3,"codec":"pgs","languageCode":"eng"}]}]}]}]}}"#.into(),
                );
            }
            if path.starts_with("/video/:/transcode/universal/decision") {
                if let Some(sess) = query.split('&').find_map(|kv| kv.strip_prefix("session=")) {
                    DECISION_SESSIONS.lock().unwrap().push(sess.to_owned());
                }
                return (
                    "200 OK",
                    r#"{"MediaContainer":{"generalDecisionCode":1000,"Metadata":[{"Media":[{"Part":[{"id":7,"key":"/library/parts/7/file.mkv","decision":"transcode","Stream":[{"id":70,"streamType":1,"codec":"hevc","decision":"copy"},{"id":71,"streamType":2,"codec":"eac3","channels":6,"decision":"transcode"}]}]}]}]}}"#.into(),
                );
            }
            ("200 OK", r#"{"MediaContainer":{}}"#.into())
        }
        let pms = Pms::serve_query(handle_pms);
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test(
            "reentry-safe-pms",
            "127.0.0.1",
            pms.port,
            "t",
            "c-reentry-safe",
        );
        plx_plex::plex::client_for(sid)
            .unwrap()
            .set_link(plx_plex::plex::probe::Location::Local);

        let mut truehd_caps = plx_os::devcaps::Caps::assumed();
        truehd_caps.audio_channels.insert("truehd".into(), 8);
        truehd_caps.dts_restored = true;
        let truehd_caps = std::sync::Arc::new(truehd_caps);

        let caps = Capabilities {
            progressive_uri: true,
            hls_uri: false,
            packet_feed: false,
            pause: true,
            seek: true,
            audio_track: true,
            subtitle_track: false,
            audio_off: false,
            subtitle_off: true,
        };
        let mapped = vec![
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 71 }, index: 0 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 72 }, index: 1 },
        ];
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let prior_engine = plx_media::route::uri_engine();

        struct OptInQualifier(MappedQualifier);
        impl plx_media::route::uri_preflight::OriginalQualifier for OptInQualifier {
            fn qualify(
                &self,
                off: &plx_base::task::OffFrame,
                request: plx_media::route::uri_preflight::OriginalRequest,
            ) -> plx_media::route::uri_preflight::Verdict {
                if !request.uri_opt_in || request.requires_subtitle_burn {
                    return plx_media::route::uri_preflight::Verdict::Unknown(
                        plx_media::route::uri_preflight::UriDecline::NotOffered,
                    );
                }
                self.0.qualify(off, request)
            }
        }

        let mut ps = plx_media::route::PlaybackSession::IDLE;
        plx_media::route::reset_player_control_for_test(&ps);
        ps.install_backends(plx_playback_contract::BackendSet::BOTH);
        ps.install_uri_preflight_port(Some(ResolvePort::new(
            ProductEvidence {
                display: DisplayEvidence::ready("test"),
                callable: caps,
                certified: caps,
            },
            std::sync::Arc::new(OptInQualifier(MappedQualifier {
                mapped: mapped.clone(),
                recorded: std::sync::Arc::clone(&recorded),
            })),
        )));

        let mut pa = crate::app::adapters::backends::test_adapter();
        let (driver, handle) = FakeUriDriver::new(caps);
        for track in &mapped {
            handle.map_track(track.selection);
        }
        assert!(pa.install_uri_driver(Box::new(driver)).is_ok());

        // Start a Feed transcode (TrueHD converted on Feed because initial UriEngine is Off).
        let mut meta = plx_data::stores::metadata::MetadataStore::default();
        plx_media::route::restore_uri_engine(UriEngine::Off);
        assert!(plx_media::route::request_play(
            &mut ps,
            &mut meta,
            std::sync::Arc::clone(&truehd_caps),
            sid,
            "42",
            "/library/parts/7/file.mkv",
            "hevc",
            "truehd",
            "Film",
            "",
            None,
            "",
        ));
        let deadline = Instant::now() + Duration::from_secs(5);
        let first = loop {
            if let Some(plan) = plx_media::route::pump_play(&mut ps, &mut meta) {
                break plan;
            }
            assert!(Instant::now() < deadline, "initial Feed transcode resolve timed out");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(first.uri_offer.is_none());
        let feed_route = match plx_media::player::start_playback_tracked(&mut ps, &mut pa) {
            plx_media::player::BufferfeedStartOutcome::Launched(route) => route,
            other => panic!("expected live Feed transcode route, got {other:?}"),
        };
        // Case 3: While PLAYER_CONTROL is still Starting (busy), request_viewer_reconfigure
        // refuses. Turning an embedded subtitle Off on Feed must fall through to Feed's own
        // commit_subtitle_track instead of silently dropping the pick.
        plx_media::route::set_uri_engine_for_test(&mut ps, UriEngine::On);
        plx_media::route::set_subtitle(&mut ps, 81);
        ps.bind_source_selection(plx_media::route::SourceSelection {
            server: sid,
            part_id: 7,
            audio_sid: 71,
            subtitle_sid: 81,
            audio_contract: plx_plex::plex::AudioEnhancements::NONE,
        });
        assert!(ps.ingest_attempt_facts(
            feed_route,
            plx_media::player::attempt_view::Backend::Feed,
            plx_media::player::attempt_view::AttemptFacts {
                position_ns: Some(420_000_000_000),
                ..Default::default()
            },
        ));
        assert!(commit_track(
            &mut ps,
            &mut pa,
            &mut meta,
            plx_appkit::track_menu::TrackCommit::Subtitle {
                render_ordinal: -1,
                stream_id: 0,
                sidecar_key: None,
                sidecar_codec: String::new(),
                memo: None,
            },
        ));
        assert!(
            !plx_media::route::play_pending(),
            "busy Starting phase must fall through to Feed commit rather than dropping the pick"
        );
        assert_eq!(plx_media::route::cur_sub_sid(&ps), 0);

        // Now settle Feed to Stable, re-trigger Feed->URI ViewerReconfigure for TrueHD, and verify:
        // (1) outgoing Feed transcode session receives /video/:/transcode/universal/stop, and
        // (2) declining the landed URI offer via retry_declined_uri_source (AttemptOrigin::Recovery)
        //     still retires the outgoing Feed attempt cleanly on the fallback Feed landing.
        assert!(plx_media::route::settle_route_start(
            &mut ps,
            feed_route,
            plx_media::route::RouteStartResult::Started,
        ));
        let outgoing_tsession = DECISION_SESSIONS
            .lock()
            .unwrap()
            .first()
            .cloned()
            .expect("Feed transcode must have sent a /decision session");
        STOP_QUERIES.lock().unwrap().clear();
        assert!(commit_track(
            &mut ps,
            &mut pa,
            &mut meta,
            plx_appkit::track_menu::TrackCommit::Audio {
                carried: plx_media::route::CarriedAudio {
                    sid: 71,
                    ordinal: 0,
                    codec: "truehd".into(),
                    channels: 8,
                    can_normalize_loudness: false,
                    immersive: true,
                    sample_rate: 48_000,
                    bit_depth: 24,
                    dts_extension: false,
                },
                memo: None,
            },
        ));
        let deadline = Instant::now() + Duration::from_secs(5);
        let uri_landing = loop {
            if let Some(plan) = plx_media::route::pump_play(&mut ps, &mut meta) {
                break plan;
            }
            assert!(Instant::now() < deadline, "URI reconfigure resolve timed out");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(plx_media::route::wait_resolve_workers_for_test(Duration::from_secs(5)));
        assert!(
            STOP_QUERIES
                .lock()
                .unwrap()
                .iter()
                .any(|q| q.contains(&outgoing_tsession)),
            "outgoing Feed transcode {outgoing_tsession} must be stopped on reconfigure landing; stops={:?}",
            *STOP_QUERIES.lock().unwrap()
        );
        // Simulate pre-start URI offer decline -> retry_declined_uri_source moves attempt_origin to Recovery.
        let offer = uri_landing.uri_offer.expect("reconfigure must qualify URI");
        let ticket = uri_landing.route_start.expect("reconfigure must carry a route_start ticket");
        assert!(plx_media::route::retry_declined_uri_source(
            &mut ps,
            &mut meta,
            ticket,
            offer.offer_id(),
        ));
        assert_eq!(
            ps.attempt_origin(),
            plx_media::player::attempt_metrics::Origin::Recovery
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let feed_fallback = loop {
            if let Some(plan) = plx_media::route::pump_play(&mut ps, &mut meta) {
                break plan;
            }
            assert!(Instant::now() < deadline, "fallback Feed resolve timed out");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(feed_fallback.uri_offer.is_none(), "declined URI must fall back to Feed");
        assert!(
            plx_media::player::retire_feed_for_reconfigure(&mut ps, &mut pa),
            "fallback Feed landing must still retire outgoing Feed attempt even after Recovery origin"
        );
        let fallback_route = match plx_media::player::start_playback_tracked(&mut ps, &mut pa) {
            plx_media::player::BufferfeedStartOutcome::Launched(route) => route,
            other => panic!("expected Launched fallback Feed route, got {other:?}"),
        };
        assert_ne!(fallback_route, feed_route);
        assert_eq!(
            ps.attempt_view().backend(),
            Some(plx_media::player::attempt_view::Backend::Feed)
        );
        // Case 4: If a ViewerReconfigure from Feed lands an unplayable/refused plan (here Forced
        // Direct Play with TrueHD where URI declines because the qualifier refuses it),
        // `pump_play` returns `None` after `apply_plan` installs `play_verdict` and retires PMS
        // resources; `retire_feed_for_reconfigure` must still tear down the live Feed attempt so
        // it does not keep running behind the Error screen, while preserving `play_verdict`.
        assert!(plx_media::route::settle_route_start(
            &mut ps,
            fallback_route,
            plx_media::route::RouteStartResult::Started,
        ));
        assert!(ps.ingest_attempt_facts(
            fallback_route,
            plx_media::player::attempt_view::Backend::Feed,
            plx_media::player::attempt_view::AttemptFacts {
                position_ns: Some(500_000_000_000),
                ..Default::default()
            },
        ));
        plx_media::route::set_uri_engine_for_test(&mut ps, UriEngine::On);
        plx_media::route::set_direct_play_mode_for_test(
            &mut ps,
            plx_media::route::DirectPlayMode::Forced,
        );
        // Replace URI port with a refusing qualifier so the reconfigure resolves to Forced refusal.
        struct RefuseQualifier;
        impl plx_media::route::uri_preflight::OriginalQualifier for RefuseQualifier {
            fn qualify(
                &self,
                _: &plx_base::task::OffFrame,
                _: plx_media::route::uri_preflight::OriginalRequest,
            ) -> plx_media::route::uri_preflight::Verdict {
                plx_media::route::uri_preflight::Verdict::Refused(
                    plx_media::route::uri_preflight::UriDecline::NotOffered,
                )
            }
        }
        ps.install_uri_preflight_port(Some(ResolvePort::new(
            ProductEvidence {
                display: DisplayEvidence::ready("test"),
                callable: caps,
                certified: caps,
            },
            std::sync::Arc::new(RefuseQualifier),
        )));
        assert!(commit_track(
            &mut ps,
            &mut pa,
            &mut meta,
            plx_appkit::track_menu::TrackCommit::Audio {
                carried: plx_media::route::CarriedAudio {
                    sid: 71,
                    ordinal: 0,
                    codec: "truehd".into(),
                    channels: 8,
                    can_normalize_loudness: false,
                    immersive: true,
                    sample_rate: 48_000,
                    bit_depth: 24,
                    dts_extension: false,
                },
                memo: None,
            },
        ));
        assert!(plx_media::route::wait_resolve_workers_for_test(Duration::from_secs(5)));
        assert!(
            plx_media::route::pump_play(&mut ps, &mut meta).is_none(),
            "refused Forced reconfigure must land unplayable (pump_play -> None)"
        );
        assert!(plx_media::route::play_verdict(&ps).is_some(), "refusal verdict must be installed");
        assert!(
            plx_media::player::retire_feed_for_reconfigure(&mut ps, &mut pa),
            "refused landing must tear down the still-live Feed attempt"
        );
        assert!(
            plx_media::route::play_verdict(&ps).is_some(),
            "Reload-scope Feed teardown must preserve play_verdict for the Error screen"
        );
        assert!(
            !ps.feed_reconfigure_retires(fallback_route),
            "retire marker must be cleared after teardown"
        );
        plx_media::player::stop_playback(&mut ps, &mut pa);
        plx_media::route::restore_uri_engine(prior_engine);
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn paired_audio_and_external_sidecar_commit_in_place_on_captioning_uri_driver() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("commit-pair-sidecar");
        plx_media::player::reset_subtitle();
        let mapped = vec![
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 71 }, index: 0 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Audio, id: 72 }, index: 1 },
            NativeTrackIndex { selection: TrackSelection { kind: TrackKind::Subtitle, id: 81 }, index: 0 },
        ];
        let (_pms, mut ps, mut pa, handle, route, mut meta, _recorded) = setup_uri(mapped);
        handle.set_delivers_captions(true);
        let before = handle.dispatched().len();
        let sidecar = TrackCommit::Subtitle {
            render_ordinal: -1,
            stream_id: 88,
            sidecar_key: Some("/library/streams/88".into()),
            sidecar_codec: "srt".into(),
            memo: None,
        };
        assert!(commit_track_pair(&mut ps, &mut pa, &mut meta, Some(audio_commit(72)), Some(sidecar)));
        let selects: Vec<_> = handle.dispatched()[before..]
            .iter()
            .filter_map(|(attempt, command, op)| match (*attempt == route.contract_id(), *op) {
                (true, Operation::SelectTrack { kind, choice }) => Some((*command, kind, choice)),
                _ => None,
            })
            .collect();
        assert_eq!(
            selects.iter().map(|&(_, kind, choice)| (kind, choice)).collect::<Vec<_>>(),
            vec![
                (TrackKind::Audio, TrackChoice::Selected(72)),
                (TrackKind::Subtitle, TrackChoice::Off),
            ]
        );
        assert!(!plx_media::route::play_pending(), "paired sidecar must not re-resolve");
        handle.queue([
            DriverEvent::Observation {
                attempt: route.contract_id(),
                observation: Observation::TrackSelected(Observed {
                    value: TrackSelection { kind: TrackKind::Audio, id: 72 },
                    from: EvidenceSource::BackendReport,
                }),
            },
            DriverEvent::TrackSettled {
                attempt: route.contract_id(),
                command: selects[0].0,
                kind: TrackKind::Audio,
                choice: TrackChoice::Selected(72),
            },
            DriverEvent::Observation {
                attempt: route.contract_id(),
                observation: Observation::TrackOff(Observed {
                    value: TrackKind::Subtitle,
                    from: EvidenceSource::BackendReport,
                }),
            },
            DriverEvent::TrackSettled {
                attempt: route.contract_id(),
                command: selects[1].0,
                kind: TrackKind::Subtitle,
                choice: TrackChoice::Off,
            },
        ]);
        let at = pa.backend_tick();
        let _ = pa.backend_poll_session_at(&mut ps, at);
        assert_eq!(plx_media::route::cur_audio_sid(&ps), 72);
        assert_eq!(plx_media::route::cur_sub_sid(&ps), 88);
        assert!(plx_media::player::sidecar::selected());
        plx_media::player::reset_subtitle();
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }
}

#[cfg(test)]
mod extension_door_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct GateProbe {
        outcome: Option<crate::app::ExtensionGateOutcome>,
        calls: usize,
    }
    struct GateExt(Arc<Mutex<GateProbe>>);
    impl crate::app::ProductExtension for GateExt {
        fn on_boot(&mut self, _: &plx_os::tv::Services) {}
        fn tick(&mut self, _: u32, _: &mut Vec<plx_screens::registry::ExtensionAction>) {}
        fn admit_play(&mut self, _: bool, _: u32) -> crate::app::ExtensionGateOutcome {
            let mut p = self.0.lock().unwrap();
            p.calls += 1;
            p.outcome.unwrap_or(crate::app::ExtensionGateOutcome::Allow)
        }
        fn allow_preview(&self) -> bool { true }
        fn menu_row(&self) -> Option<plx_screens::registry::ExtensionMenuRow> { None }
        fn mount_screen(&mut self, _: u32, _: plx_machine::machine::EntryId) -> Option<Box<dyn crate::app::ExtensionScreen>> { None }
        fn before_wipe(&mut self) {}
    }

    fn settle(d: &mut plx_ui::dispatch::Dispatcher<super::super::bridge::AppHost>, rig: &mut super::super::bridge::Bridge, t: &mut u32) {
        for _ in 0..24 {
            *t += 16;
            super::super::bridge::frame(d, rig, plx_ui::fixture::tick(*t), vec![]);
        }
    }

    #[test]
    fn key_play_gates_off_player_and_allows_on_player_unpause() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("key-play-door");
        let mut harness = crate::app::runtime_owners::Harness::new(|| 0);
        let mut rig = harness.bridge();
        let mut d = plx_ui::dispatch::Dispatcher::<super::super::bridge::AppHost>::new();
        let mut t = 0;
        super::super::bridge::show_page(&mut d, AppArg::Home);
        settle(&mut d, &mut rig, &mut t);

        let mut ps = plx_media::route::PlaybackSession::default();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut pa = plx_media::player::adapter::PlayerAdapter::new(mt);
        let mut fg = plx_media::player::machine::Player::default().lifecycle;
        let mut repause_at = -1;
        let mut ptr = Pointer::IDLE;

        let probe = Arc::new(Mutex::new(GateProbe {
            outcome: Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1)),
            calls: 0,
        }));
        let mut ext = GateExt(Arc::clone(&probe));
        let mut pending_play = None;

        // Off-player PLAY key is blocked before drive_foreground / pointer hide / Player push.
        {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            unsafe {
                key_play(&mut ps, &mut pa, 50, &mut fg, &mut repause_at, &mut ptr, &mut d, &mut rig);
            }
        }
        assert_eq!(probe.lock().unwrap().calls, 1);
        assert!(matches!(pending_play, Some(crate::app::PendingExtensionPlay::ResumeKeyPlay)));
        assert!(d.has_pending_navigation());
        settle(&mut d, &mut rig, &mut t);
        assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))));
        assert!(!ptr.dpad_mode, "blocked off-player PLAY must not mutate pointer mode");

        // On-player PLAY key (unpause, not awaiting_load) bypasses the gate completely!
        settle(&mut d, &mut rig, &mut t);
        super::super::bridge::show_page(&mut d, AppArg::Home);
        settle(&mut d, &mut rig, &mut t);
        enter_player(&mut d, &mut rig, Origin::Here, None);
        settle(&mut d, &mut rig, &mut t);
        assert!(super::super::bridge::player(&d).is_some());

        pending_play = None;
        let calls_before = probe.lock().unwrap().calls;
        {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            unsafe {
                key_play(&mut ps, &mut pa, 60, &mut fg, &mut repause_at, &mut ptr, &mut d, &mut rig);
            }
        }
        assert_eq!(probe.lock().unwrap().calls, calls_before, "on-player unpause must not invoke admit_play");
        assert!(pending_play.is_none());
        assert!(super::super::bridge::player(&d).is_some());
    }

    #[test]
    fn tune_live_channel_gates_before_stop_and_replaces_active_player_with_paywall() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("live-tune-door");
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("lt-srv", "127.0.0.1", 1, "t", "cid-lt");

        let mut harness = crate::app::runtime_owners::Harness::new(|| 0);
        let mut rig = harness.bridge();
        let mut d = plx_ui::dispatch::Dispatcher::<super::super::bridge::AppHost>::new();
        let mut t = 0;
        super::super::bridge::show_page(&mut d, AppArg::Home);
        settle(&mut d, &mut rig, &mut t);
        let home_id = d.nav.top_page().unwrap().id;
        enter_player(&mut d, &mut rig, Origin::Here, None);
        settle(&mut d, &mut rig, &mut t);
        assert!(super::super::bridge::player(&d).is_some());

        let mut player = plx_media::player::machine::Player::default();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut pa = plx_media::player::adapter::PlayerAdapter::new(mt);
        let mut repause_at = 55;
        let intent = plx_screens::registry::PlayIntent::Live {
            sid,
            dvr: "1".into(),
            channel: "5.1".into(),
            title: "News".into(),
        };

        let probe = Arc::new(Mutex::new(GateProbe {
            outcome: Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1)),
            calls: 0,
        }));
        let mut ext = GateExt(Arc::clone(&probe));
        let mut pending_play = None;
        {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            tune_live_channel(&mut player, &mut pa, &mut repause_at, intent, &mut d, &mut rig);
        }
        assert_eq!(probe.lock().unwrap().calls, 1);
        assert!(matches!(pending_play, Some(crate::app::PendingExtensionPlay::LiveTune(_))));
        assert!(!plx_media::route::play_pending());

        // Player torn down and Paywall opened without PopTo clobbering it.
        settle(&mut d, &mut rig, &mut t);
        assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))));
        assert!(super::super::bridge::player(&d).is_none());
        assert!(d.nav.tabs.stack.entries.iter().any(|e| e.id == home_id));
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn up_next_and_finish_playback_gate_before_ps_finished_and_prevent_pop_to_clobbering_paywall() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("upnext-finish-door");
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("un-srv", "127.0.0.1", 1, "t", "cid-un");

        let mut harness = crate::app::runtime_owners::Harness::new(|| 0);
        let mut rig = harness.bridge();
        let mut d = plx_ui::dispatch::Dispatcher::<super::super::bridge::AppHost>::new();
        let mut t = 0;
        super::super::bridge::show_page(&mut d, AppArg::Home);
        settle(&mut d, &mut rig, &mut t);
        let home_id = d.nav.top_page().unwrap().id;
        enter_player(&mut d, &mut rig, Origin::Here, None);
        settle(&mut d, &mut rig, &mut t);

        let mut player = plx_media::player::machine::Player::default();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut pa = plx_media::player::adapter::PlayerAdapter::new(mt);
        let mut repause_at = -1;
        let mut refresh_hubs = false;

        let up_next = plx_media::route::UpNext {
            rk: "ep-2".into(),
            part: "/library/parts/2/file.mkv".into(),
            vcodec: "h264".into(),
            acodec: "aac".into(),
            show_title: "Show".into(),
            ep_title: "Next Ep".into(),
            season: 1,
            index: 2,
            thumb: String::new(),
            dur_ms: 1_800_000,
            resume_ms: 0,
        };
        plx_media::route::seed_queue_for_test(
            &mut player.session,
            "ep-1",
            vec![plx_plex::plex::QueueRow {
                sid,
                rk: "ep-2".into(),
                kind: "episode".into(),
                title: "Next Ep".into(),
                part: "/library/parts/2/file.mkv".into(),
                ..Default::default()
            }],
            Some(up_next),
        );

        let probe = Arc::new(Mutex::new(GateProbe {
            outcome: Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1)),
            calls: 0,
        }));
        let mut ext = GateExt(Arc::clone(&probe));
        let mut pending_play = None;

        // finish_playback with queued Up Next blocked: ps.finished stays false, Paywall replaces Player (not PopTo!).
        let handed_off = {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            finish_playback(&mut player, &mut pa, &mut repause_at, &mut refresh_hubs, &mut d, &mut rig)
        };
        assert!(!handed_off);
        assert!(!player.session.finished, "ps.finished must stay false when Up Next is blocked");
        assert!(matches!(
            pending_play,
            Some(crate::app::PendingExtensionPlay::QueueRow { set_finished: true, .. })
        ));
        assert!(!plx_media::route::play_pending());
        settle(&mut d, &mut rig, &mut t);
        assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))), "exit_player PopTo must not clobber Paywall");
        assert!(super::super::bridge::player(&d).is_none());
        assert!(d.nav.tabs.stack.entries.iter().any(|e| e.id == home_id));

        // Movie EOS (no Up Next) must exit normally without invoking admit_play or opening Paywall.
        super::super::bridge::nav_pop_to(&mut d, home_id);
        settle(&mut d, &mut rig, &mut t);
        enter_player(&mut d, &mut rig, Origin::Here, None);
        settle(&mut d, &mut rig, &mut t);
        let mut movie_player = plx_media::player::machine::Player::default();
        let calls_before = probe.lock().unwrap().calls;
        pending_play = None;
        let handed_off = {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            finish_playback(&mut movie_player, &mut pa, &mut repause_at, &mut refresh_hubs, &mut d, &mut rig)
        };
        assert!(!handed_off);
        assert_eq!(probe.lock().unwrap().calls, calls_before, "movie EOS with no Up Next must not invoke gate");
        assert!(pending_play.is_none());
        settle(&mut d, &mut rig, &mut t);
        assert_eq!(d.nav.top_page().unwrap().id, home_id);
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn perform_recovery_with_pages_gates_before_mutation_when_blocked_and_allows_when_entitled() {
        use plx_plex::plex::session::DirectPlayMode;
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("recovery-door");
        plx_media::route::restore_direct_play_mode(DirectPlayMode::Forced);

        let mut harness = crate::app::runtime_owners::Harness::new(|| 0);
        let mut rig = harness.bridge();
        let mut d = plx_ui::dispatch::Dispatcher::<super::super::bridge::AppHost>::new();
        let mut t = 0;
        super::super::bridge::show_page(&mut d, AppArg::Home);
        settle(&mut d, &mut rig, &mut t);
        enter_player(&mut d, &mut rig, Origin::Here, None);
        settle(&mut d, &mut rig, &mut t);

        let mut ps = plx_media::route::PlaybackSession::default();
        plx_media::route::seed_request_for_test(&mut ps, "m1");
        plx_media::player::observe_failure(
            &mut ps,
            plx_media::player::FailureTrigger { arm: Some("policy"), armed: false },
            plx_media::player::report::attempt_id(),
        );
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut pa = plx_media::player::adapter::PlayerAdapter::new(mt);
        let mut meta = plx_data::stores::metadata::MetadataStore::default();

        // Blocked: refuses BEFORE DirectPlayModePref / accepted() / retry_failed_playback, leaves Player beneath Paywall.
        let probe = Arc::new(Mutex::new(GateProbe {
            outcome: Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1)),
            calls: 0,
        }));
        let mut ext = GateExt(Arc::clone(&probe));
        let mut pending_play = None;
        let mut accepted_called = false;
        let res = {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            perform_recovery_with_pages(
                &mut ps,
                &mut pa,
                &mut meta,
                Some(&mut d),
                plx_media::player::Recovery::PlayAutomatically,
                || accepted_called = true,
            )
        };
        assert_eq!(res, Recovered::Refused);
        assert!(!accepted_called, "accepted() must not run when gated");
        assert_eq!(
            plx_media::route::direct_play_mode(),
            DirectPlayMode::Forced,
            "DirectPlayModePref must stay untouched on gate block"
        );
        assert!(matches!(
            pending_play,
            Some(crate::app::PendingExtensionPlay::Recovery(plx_media::player::Recovery::PlayAutomatically))
        ));
        assert!(d.has_pending_navigation());
        settle(&mut d, &mut rig, &mut t);
        assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))));

        // Unwind Paywall back to Player, then allow recovery!
        super::super::bridge::nav_pop(&mut d);
        settle(&mut d, &mut rig, &mut t);
        assert!(super::super::bridge::player(&d).is_some());

        probe.lock().unwrap().outcome = Some(crate::app::ExtensionGateOutcome::Allow);
        pending_play = None;
        let res = {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            perform_recovery_with_pages(
                &mut ps,
                &mut pa,
                &mut meta,
                Some(&mut d),
                plx_media::player::Recovery::PlayAutomatically,
                || accepted_called = true,
            )
        };
        assert_eq!(res, Recovered::Started);
        assert!(accepted_called);
        assert_eq!(plx_media::route::direct_play_mode(), DirectPlayMode::Auto);
        plx_media::route::cancel_play(&mut ps);
        let _ = plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5));
        plx_media::route::reset_player_control_for_test(&ps);
    }
}

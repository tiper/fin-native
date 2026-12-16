//! Explicit queue navigation and Up Next share one stop → resolve → start ritual.
use super::*;
use plx_media::route::{queue_neighbor, QueueStep};
use plx_plex::plex::QueueRow;

/// Previous and Next both ask for the neighbouring queue row and play it through [`play`]; neither
/// is ever a seek. The outgoing episode is stopped by the replacement itself
/// (`stop_for_replacement` → `final_report`), which reports the playhead it really reached, so its
/// resume point survives the step. Restarting the current episode is `from_beginning` (the Info
/// tab's action, and a More-menu row in a package that folds it), not a Previous.
pub(super) fn step(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    direction: QueueStep,
    pages: &mut plx_ui::dispatch::Dispatcher<super::super::bridge::AppHost>,
    bridge: &mut super::super::bridge::Bridge,
) {
    let Some(row) = queue_neighbor(ps, direction) else {
        return;
    };
    log(&format!("queue transport: {direction:?} rk={}", row.rk));
    play(ps, pa, row, HUD_LINGER_MS, pages, bridge);
}

pub(super) fn play(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    row: QueueRow,
    hud_ms: u32,
    pages: &mut plx_ui::dispatch::Dispatcher<super::super::bridge::AppHost>,
    bridge: &mut super::super::bridge::Bridge,
) -> bool {
    let had_nav = pages.has_pending_navigation();
    if !super::super::run::admit_door_play(pages, false, crate::app::clock::now(), || {
        Some(super::super::PendingExtensionPlay::QueueRow {
            row: row.clone(),
            hud_ms,
            set_finished: false,
        })
    }) {
        if super::super::bridge::player(pages).is_some() {
            super::stop_session_resources_keeping(ps, pa, pages, Some(row.sid));
            super::finalize_gate_blocked_player(pages, had_nav);
        }
        return false;
    }
    play_admitted(ps, pa, row, hud_ms, pages, bridge)
}

pub(super) fn play_admitted(
    ps: &mut plx_media::route::PlaybackSession,
    pa: &mut plx_media::player::adapter::PlayerAdapter,
    row: QueueRow,
    hud_ms: u32,
    pages: &mut plx_ui::dispatch::Dispatcher<super::super::bridge::AppHost>,
    bridge: &mut super::super::bridge::Bridge,
) -> bool {
    // The row is owned before the outgoing queue or engine can be retired. Its server identity
    // follows it across the handoff, independent of the server being browsed behind the player.
    let resume = plx_data::metadata::resume_ns(row.resume_ms, row.dur_ms);
    let context = if row.kind == "episode" {
        plx_ui::fmt::episode_kicker(row.season, row.index, &row.title)
    } else {
        String::new()
    };
    let from = if super::super::bridge::player(pages).is_some()
        || super::super::bridge::player_arriving(pages)
    {
        Origin::Unchanged
    } else {
        Origin::Here
    };
    close_player_overlays(pages);
    let prior = snapshot_session_sids(ps);
    if !plx_media::player::stop_for_replacement(ps, pa) {
        retire_outgoing_ephemerals(prior, None);
        return false;
    }
    retire_outgoing_ephemerals(prior, Some(row.sid));
    let requested = plx_media::route::request_play_queue_item(ps, bridge.metadata_mut(), start_caps(), &row, &context);
    bridge.start_store_jobs();
    if !requested {
        retire_session_ephemerals(ps, None);
        retire_ephemeral_if_live(row.sid);
        return false;
    }
    bridge.metadata_run(plx_data::stores::metadata::MetadataCmd::RetirePlaying);
    bridge.metadata_run(plx_data::stores::metadata::MetadataCmd::RequestDetail {
            sid: row.sid,
            rk: row.rk,
        });
    start_playback(
        ps,
        pa,
        resume,
        from,
        hud_ms,
        None,
        pages,
        bridge,
    );
    true
}

#[cfg(test)]
mod extension_door_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct GateExt(Arc<Mutex<Option<crate::app::ExtensionGateOutcome>>>);
    impl crate::app::ProductExtension for GateExt {
        fn on_boot(&mut self, _: &plx_os::tv::Services) {}
        fn tick(&mut self, _: u32, _: &mut Vec<plx_screens::registry::ExtensionAction>) {}
        fn admit_play(&mut self, _: bool, _: u32) -> crate::app::ExtensionGateOutcome {
            self.0.lock().unwrap().unwrap_or(crate::app::ExtensionGateOutcome::Allow)
        }
        fn allow_preview(&self) -> bool { true }
        fn menu_row(&self) -> Option<plx_screens::registry::ExtensionMenuRow> { None }
        fn mount_screen(&mut self, _: u32, _: plx_machine::machine::EntryId) -> Option<Box<dyn crate::app::ExtensionScreen>> { None }
        fn before_wipe(&mut self) {}
    }

    fn settle(d: &mut plx_ui::dispatch::Dispatcher<super::super::super::bridge::AppHost>, rig: &mut super::super::super::bridge::Bridge, t: &mut u32) {
        for _ in 0..24 {
            *t += 16;
            super::super::super::bridge::frame(d, rig, plx_ui::fixture::tick(*t), vec![]);
        }
    }

    #[test]
    fn blocked_queue_transport_tears_down_player_without_pop_to_clobbering_paywall() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("qt-door-block");
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("qt-srv", "127.0.0.1", 1, "t", "cid-qt");

        let mut harness = crate::app::runtime_owners::Harness::new(|| 0);
        let mut rig = harness.bridge();
        let mut d = plx_ui::dispatch::Dispatcher::<super::super::super::bridge::AppHost>::new();
        let mut t = 0;

        super::super::super::bridge::show_page(&mut d, AppArg::Home);
        settle(&mut d, &mut rig, &mut t);
        super::super::super::bridge::show_page(
            &mut d,
            AppArg::Content(plx_screens::registry::ContentArg::Detail { sid, rk: "show-1".into() }),
        );
        settle(&mut d, &mut rig, &mut t);
        let detail_id = d.nav.top_page().unwrap().id;
        enter_player(&mut d, &mut rig, Origin::Here, None);
        settle(&mut d, &mut rig, &mut t);
        assert!(super::super::super::bridge::player(&d).is_some());

        let mut ps = plx_media::route::PlaybackSession::default();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut pa = plx_media::player::adapter::PlayerAdapter::new(mt);
        let row = QueueRow {
            sid,
            rk: "ep-2".into(),
            kind: "episode".into(),
            title: "Ep 2".into(),
            part: "/library/parts/2/file.mkv".into(),
            ..Default::default()
        };

        let outcome = Arc::new(Mutex::new(Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1))));
        let mut ext = GateExt(Arc::clone(&outcome));
        let mut pending_play = None;
        let ok = {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            play(&mut ps, &mut pa, row.clone(), HUD_LINGER_MS, &mut d, &mut rig)
        };
        assert!(!ok);
        assert!(matches!(
            pending_play,
            Some(crate::app::PendingExtensionPlay::QueueRow { set_finished: false, .. })
        ));
        assert!(!plx_media::route::play_pending());

        // Settle parked push: Extension(1) opens without PopTo clobbering it.
        settle(&mut d, &mut rig, &mut t);
        assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))));
        assert!(super::super::super::bridge::player(&d).is_none());
        assert!(matches!(d.nav.tabs.stack.entries.last().map(|e| &e.arg), Some(AppArg::Extension(1))));

        // Simulate unlock unwind to Detail, then resume QueueRow: enters Player with Origin = Detail!
        super::super::super::bridge::nav_pop_to(&mut d, detail_id);
        settle(&mut d, &mut rig, &mut t);
        assert_eq!(d.nav.top_page().unwrap().id, detail_id);

        *outcome.lock().unwrap() = Some(crate::app::ExtensionGateOutcome::Allow);
        let Some(crate::app::PendingExtensionPlay::QueueRow { row, hud_ms, .. }) = pending_play.take() else {
            panic!("expected parked QueueRow");
        };
        assert!(play(&mut ps, &mut pa, row, hud_ms, &mut d, &mut rig));
        settle(&mut d, &mut rig, &mut t);
        assert_eq!(
            super::super::super::bridge::player(&d).and_then(|p| p.origin).map(|o| o.entry),
            Some(detail_id),
            "resumed QueueRow after unlock must preserve Detail as Player Origin"
        );
        plx_media::route::cancel_play(&mut ps);
        let _ = plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5));
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }

    #[test]
    fn blocked_companion_queue_transport_keeps_ephemeral_server_until_unlock_or_cancel() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("qt-ephemeral-keep");
        plx_plex::plex::reset_servers_for_test();
        let tls = plx_plex::plex::Origin::parse("https://127.0.0.1:32443").unwrap();
        let sid = plx_plex::plex::register_ephemeral_companion_with_client_id(
            "companion-mid-1",
            &tls,
            "transient-tok",
            None,
            "cid-qt-ephem",
        );
        assert!(sid.is_set() && plx_plex::plex::is_ephemeral_server(sid));

        let mut harness = crate::app::runtime_owners::Harness::new(|| 0);
        let mut rig = harness.bridge();
        let mut d = plx_ui::dispatch::Dispatcher::<super::super::super::bridge::AppHost>::new();
        let mut t = 0;

        super::super::super::bridge::show_page(&mut d, AppArg::Home);
        settle(&mut d, &mut rig, &mut t);
        enter_player(&mut d, &mut rig, Origin::Here, None);
        settle(&mut d, &mut rig, &mut t);

        let mut ps = plx_media::route::PlaybackSession::default();
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let mut pa = plx_media::player::adapter::PlayerAdapter::new(mt);
        let row = QueueRow {
            sid,
            rk: "ep-companion-2".into(),
            kind: "episode".into(),
            title: "Companion Ep 2".into(),
            part: "/library/parts/22/file.mkv".into(),
            ..Default::default()
        };
        assert!(plx_media::route::request_play_queue_item(
            &mut ps,
            rig.metadata_mut(),
            start_caps(),
            &row,
            "",
        ));
        assert_eq!(plx_media::route::request_sid(&ps), Some(sid));

        let outcome = Arc::new(Mutex::new(Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1))));
        let mut ext = GateExt(Arc::clone(&outcome));
        let mut pending_play = None;
        let ok = {
            let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
            play(&mut ps, &mut pa, row.clone(), HUD_LINGER_MS, &mut d, &mut rig)
        };
        assert!(!ok);
        assert!(
            plx_plex::plex::client_for(sid).is_some(),
            "gate-blocked companion queue transport must keep the parked row's ephemeral server alive",
        );

        // Cancelling the parked play retires the ephemeral server slot.
        if let Some(parked) = pending_play.take() {
            parked.retire_ephemeral(None);
        }
        assert!(
            plx_plex::plex::client_for(sid).is_none(),
            "cancelling the parked companion queue request must retire its ephemeral server",
        );

        plx_media::route::cancel_play(&mut ps);
        let _ = plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5));
        plx_media::route::reset_player_control_for_test(&ps);
        plx_plex::plex::reset_servers_for_test();
    }
}

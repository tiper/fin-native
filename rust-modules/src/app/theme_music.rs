//! App loop adapter bridging [`ThemeMusicMachine`] to Plex theme fetches, FFmpeg MP3 decode,
//! and the lazy [`ThemeAudioSink`].

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use plx_data::metadata::{DetailSlot, MetadataView};
use plx_media::player::adapter::PlayerAdapter;
use plx_media::player::theme_music::{
    DesiredTheme, ThemeFx, ThemeInput, ThemeKey, ThemeMusicMachine,
};
use plx_media::player::PlaybackState;
use plx_media::route::PlaybackSession;
use plx_screens::registry::{AppArg, ContentArg};
use plx_shell_sdl::audio::ThemeAudioSink;
use plx_ui::containers::modal::{Phase as ModalPhase, Style as ModalStyle};
use plx_ui::dispatch::Dispatcher;

use super::bridge::AppHost;

type FetchOutcome = (u64, ThemeKey, Result<Arc<[u8]>, String>);

pub(crate) struct ThemeMusicController {
    machine: ThemeMusicMachine,
    sink: ThemeAudioSink,
    tx: Sender<FetchOutcome>,
    rx: Receiver<FetchOutcome>,
    cache: VecDeque<(ThemeKey, Arc<[u8]>)>,
}

impl ThemeMusicController {
    pub(crate) fn new(sink: ThemeAudioSink) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            machine: ThemeMusicMachine::new(),
            sink,
            tx,
            rx,
            cache: VecDeque::new(),
        }
    }

    pub(crate) fn stub() -> Self {
        Self::new(ThemeAudioSink::stub())
    }

    pub(crate) fn stop_immediate(&mut self) {
        let fx = self.machine.step(ThemeInput::StopImmediate);
        if !fx.is_empty() {
            self.apply_fx(fx);
        }
    }

    pub(crate) fn shutdown(&mut self) {
        self.stop_immediate();
        self.sink.shutdown();
    }

    pub(crate) fn tick(
        &mut self,
        pages: &Dispatcher<AppHost>,
        meta: MetadataView<'_>,
        ps: &PlaybackSession,
        pa: &PlayerAdapter,
        foreground: bool,
    ) {
        while let Ok((gen, key, res)) = self.rx.try_recv() {
            if let Ok(ref pcm) = res {
                self.remember(key.clone(), Arc::clone(pcm));
            }
            if let Err(ref err) = res {
                plx_base::eventlog::log(&format!("theme-music: unavailable ({}): {err}", key.path));
            }
            let fx = self.machine.step(ThemeInput::FetchDone { gen, key, pcm: res });
            if !fx.is_empty() {
                self.apply_fx(fx);
            }
        }

        if self.sink.poll_finished() {
            let fx = self.machine.step(ThemeInput::PlaybackFinished);
            if !fx.is_empty() {
                self.apply_fx(fx);
            }
        }

        let desired = desired_theme(pages, meta);
        let player_idle = !matches!(pages.top_arg(), Some(AppArg::Player))
            && plx_media::player::state(ps) == PlaybackState::Idle
            && !pa.is_live()
            && !pa.playback_needs_teardown(ps)
            && !pa.uri_product_plane_owned()
            && !plx_media::route::play_pending();
        let preview_active = plx_media::player::preview::occupies()
            || plx_media::route::is_preview(ps);

        let fx = self.machine.step(ThemeInput::Sync {
            desired,
            pref: plx_media::route::detail_autoplay(),
            player_idle,
            preview_active,
            foreground,
        });
        if !fx.is_empty() {
            self.apply_fx(fx);
        }
    }

    fn remember(&mut self, key: ThemeKey, pcm: Arc<[u8]>) {
        if let Some(pos) = self.cache.iter().position(|(k, _)| k == &key) {
            self.cache.remove(pos);
        }
        while self.cache.len() >= 2 {
            self.cache.pop_front();
        }
        self.cache.push_back((key, pcm));
    }

    fn apply_fx(&mut self, fx: Vec<ThemeFx>) {
        let mut deferred_hits = Vec::new();
        for item in fx {
            match item {
                ThemeFx::StopSink => self.sink.stop_immediate(),
                ThemeFx::BeginFadeOut => self.sink.begin_fade_out(),
                ThemeFx::PlayPcm { pcm } => {
                    if !self.sink.play(pcm) {
                        plx_base::eventlog::log("theme-music: audio open failed");
                        let next = self.machine.step(ThemeInput::PlaybackFinished);
                        if !next.is_empty() {
                            self.apply_fx(next);
                        }
                    }
                }
                ThemeFx::StartFetch { gen, key } => {
                    if let Some(pos) = self.cache.iter().position(|(k, _)| k == &key) {
                        if let Some((k, pcm)) = self.cache.remove(pos) {
                            self.cache.push_back((k.clone(), Arc::clone(&pcm)));
                            deferred_hits.push(ThemeInput::FetchDone {
                                gen,
                                key: k,
                                pcm: Ok(pcm),
                            });
                        }
                    } else {
                        let tx = self.tx.clone();
                        let worker_key = key.clone();
                        if !plx_base::task::spawn_small("theme-music", move || {
                            let res = fetch_and_decode(&worker_key);
                            let _ = tx.send((gen, worker_key, res));
                            plx_machine::present::wake_from_worker();
                        }) {
                            deferred_hits.push(ThemeInput::FetchDone {
                                gen,
                                key,
                                pcm: Err("worker spawn refused".into()),
                            });
                        }
                    }
                }
            }
        }
        for hit in deferred_hits {
            let next = self.machine.step(hit);
            if !next.is_empty() {
                self.apply_fx(next);
            }
        }
    }
}

fn desired_theme(pages: &Dispatcher<AppHost>, meta: MetadataView<'_>) -> DesiredTheme {
    let top_opaque = pages.nav.modals.surfaces.iter().rev().find(|s| {
        !matches!(s.phase, ModalPhase::Hidden | ModalPhase::Closing)
            && matches!(s.style, ModalStyle::Opaque { .. })
    });
    let (sid, rk) = if let Some(surface) = top_opaque {
        let AppArg::Content(ContentArg::Detail { sid, rk }) = &surface.entry.arg else {
            return DesiredTheme::None;
        };
        (*sid, rk.as_str())
    } else if let Some(AppArg::Content(ContentArg::Detail { sid, rk })) = pages.top_arg() {
        (*sid, rk.as_str())
    } else {
        return DesiredTheme::None;
    };
    match meta.detail_slot(sid, rk) {
        DetailSlot::Loaded(d) => {
            if d.theme.is_empty() {
                DesiredTheme::None
            } else {
                DesiredTheme::Theme(ThemeKey { sid, path: d.theme.clone() })
            }
        }
        DetailSlot::Waiting => DesiredTheme::Hold,
        DetailSlot::Failed => DesiredTheme::None,
    }
}

fn fetch_and_decode(key: &ThemeKey) -> Result<Arc<[u8]>, String> {
    let client = plx_plex::plex::client_for(key.sid).ok_or_else(|| "unknown server".to_string())?;
    let mp3 = client.theme_bytes(&key.path)?;
    let pcm = plx_media_codecs::mp3_pcm::decode_mp3_to_stereo_48k(&mp3)
        .map_err(|e| e.to_string())?;
    Ok(Arc::from(pcm))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::bridge::{self, AppHost};
    use crate::app::runtime_owners::Harness;
    use plx_data::metadata::{self, Detail};
    use plx_plex::plex::session::DetailAutoplay;
    use plx_plex::plex::ServerId;
    use plx_screens::family::SettingsPage;
    use plx_shell_sdl::audio::{BYTES_PER_FRAME, FADE_OUT_FRAMES, SAMPLE_RATE};
    use plx_ui::dispatch::Dispatcher;

    struct RestoreAutoplay(DetailAutoplay);
    impl Drop for RestoreAutoplay {
        fn drop(&mut self) {
            plx_media::route::restore_detail_autoplay(self.0);
        }
    }

    fn tick_frames(d: &mut Dispatcher<AppHost>, rig: &mut bridge::Bridge, now: &mut u32, count: u32) {
        for _ in 0..count {
            *now += 16;
            bridge::frame(d, rig, plx_ui::fixture::tick(*now), vec![]);
        }
    }

    fn dummy_pcm(frames: usize) -> Arc<[u8]> {
        let mut buf = Vec::with_capacity(frames * BYTES_PER_FRAME);
        for _ in 0..frames {
            buf.extend_from_slice(&12_000i16.to_le_bytes());
            buf.extend_from_slice(&12_000i16.to_le_bytes());
        }
        Arc::from(buf)
    }

    #[test]
    fn controller_fetches_caches_holds_across_episode_nav_fades_on_settings_and_cuts_immediately() {
        let _serial = plx_base::testlock::serial();
        let _restore = RestoreAutoplay(plx_media::route::detail_autoplay());
        plx_media::route::restore_detail_autoplay(DetailAutoplay::ThemeMusic);

        let sid = ServerId::from_raw(0);
        let mut d = Dispatcher::<AppHost>::new();
        let mut harness = Harness::new(|| 0);
        let mut rig = harness.bridge();
        let mut now = 0u32;
        let ps = plx_media::route::PlaybackSession::default();
        let pa = PlayerAdapter::new(unsafe { plx_base::task::MainThread::assume() });

        bridge::show_page(&mut d, AppArg::Content(ContentArg::Detail { sid, rk: "show-1".into() }));
        tick_frames(&mut d, &mut rig, &mut now, 4);
        assert_eq!(desired_theme(&d, rig.stores.metadata_view()), DesiredTheme::Hold);

        // Seed show metadata with theme path -> Sync emits StartFetch (worker may error with no server,
        // so we deliver the decoded PCM packet manually before polling).
        metadata::set_current_for_test(
            rig.stores.metadata.state_mut(),
            Some(Detail {
                sid,
                rk: "show-1".into(),
                kind: "show".into(),
                theme: "/library/metadata/show-1/theme/1".into(),
                ..Default::default()
            }),
        );
        let key = ThemeKey { sid, path: "/library/metadata/show-1/theme/1".into() };
        assert_eq!(desired_theme(&d, rig.stores.metadata_view()), DesiredTheme::Theme(key.clone()));

        let mut ctl = ThemeMusicController::stub();
        let gen = ctl.machine.step(ThemeInput::Sync {
            desired: DesiredTheme::Theme(key.clone()),
            pref: DetailAutoplay::ThemeMusic,
            player_idle: true,
            preview_active: false,
            foreground: true,
        });
        assert!(matches!(gen.as_slice(), [ThemeFx::StartFetch { .. }]));
        let ThemeFx::StartFetch { gen, .. } = gen[0] else { unreachable!() };
        let pcm = dummy_pcm(SAMPLE_RATE * 6);
        ctl.tx.send((gen, key.clone(), Ok(Arc::clone(&pcm)))).unwrap();
        ctl.tick(&d, rig.stores.metadata_view(), &ps, &pa, true);
        assert!(ctl.sink.is_active(), "decoded theme PCM starts playback");
        assert_eq!(ctl.cache.len(), 1, "decoded PCM is retained in the 2-entry cache");

        // Push Episode Detail while episode metadata is still Loading -> DesiredTheme::Hold keeps playing.
        bridge::show_page(&mut d, AppArg::Content(ContentArg::Detail { sid, rk: "ep-1".into() }));
        tick_frames(&mut d, &mut rig, &mut now, 4);
        assert_eq!(desired_theme(&d, rig.stores.metadata_view()), DesiredTheme::Hold);
        ctl.tick(&d, rig.stores.metadata_view(), &ps, &pa, true);
        assert!(ctl.sink.is_active(), "Show -> Episode transition holds theme music smoothly");

        // Episode loads carrying show's grandparentTheme (Detail.theme) -> continuous same key.
        metadata::set_current_for_test(
            rig.stores.metadata.state_mut(),
            Some(Detail {
                sid,
                rk: "ep-1".into(),
                kind: "episode".into(),
                theme: "/library/metadata/show-1/theme/1".into(),
                ..Default::default()
            }),
        );
        ctl.tick(&d, rig.stores.metadata_view(), &ps, &pa, true);
        assert!(ctl.sink.is_active());

        // Presenting opaque Settings covers Detail -> DesiredTheme::None triggers 2s fade-out.
        d.nav.next_style = plx_ui::containers::modal::Style::Opaque { snapshot: true };
        d.request(plx_machine::machine::MachineId::Nav, plx_machine::machine::NavOp::Present(AppArg::Settings(SettingsPage::Root)));
        tick_frames(&mut d, &mut rig, &mut now, 4);
        assert_eq!(desired_theme(&d, rig.stores.metadata_view()), DesiredTheme::None);
        ctl.tick(&d, rig.stores.metadata_view(), &ps, &pa, true);
        let _ = ctl.sink.step_stub_for_test(FADE_OUT_FRAMES + 1);
        ctl.tick(&d, rig.stores.metadata_view(), &ps, &pa, true);
        assert!(!ctl.sink.is_active(), "opaque Settings fades out theme music to completion");

        // Returning to Detail hits the LRU cache and starts playback again, then StopImmediate cuts at once.
        let settings_id = d.nav.modals.surfaces.last().expect("settings modal").entry.id;
        d.request(plx_machine::machine::MachineId::Nav, plx_machine::machine::NavOp::Dismiss(settings_id));
        tick_frames(&mut d, &mut rig, &mut now, 60);
        ctl.tick(&d, rig.stores.metadata_view(), &ps, &pa, true);
        assert!(ctl.sink.is_active(), "cached theme resumes from in-memory LRU cache without spawning");

        ctl.stop_immediate();
        assert!(!ctl.sink.is_active(), "Play / Play Trailer cuts theme music immediately");

        // Opaque *Also available* Detail modal keeps theme music active for the presented copy.
        d.nav.next_style = plx_ui::containers::modal::Style::Opaque { snapshot: true };
        d.request(
            plx_machine::machine::MachineId::Nav,
            plx_machine::machine::NavOp::Present(AppArg::Content(ContentArg::Detail { sid, rk: "alt-show".into() })),
        );
        tick_frames(&mut d, &mut rig, &mut now, 4);
        assert_eq!(desired_theme(&d, rig.stores.metadata_view()), DesiredTheme::Hold);
        metadata::set_current_for_test(
            rig.stores.metadata.state_mut(),
            Some(Detail {
                sid,
                rk: "alt-show".into(),
                kind: "show".into(),
                theme: "/library/metadata/alt-show/theme/1".into(),
                ..Default::default()
            }),
        );
        assert_eq!(
            desired_theme(&d, rig.stores.metadata_view()),
            DesiredTheme::Theme(ThemeKey { sid, path: "/library/metadata/alt-show/theme/1".into() })
        );
        ctl.shutdown();

        // Clean up static test store state.
        metadata::set_current_for_test(rig.stores.metadata.state_mut(), None);
    }

    #[test]
    fn tick_while_idle_does_not_spam_preview_landing_discarded() {
        let _serial = plx_base::testlock::serial();
        plx_media::player::preview::reset_for_test();
        let d = Dispatcher::<AppHost>::new();
        let mut harness = Harness::new(|| 0);
        let rig = harness.bridge();
        let ps = plx_media::route::PlaybackSession::default();
        let pa = PlayerAdapter::new(unsafe { plx_base::task::MainThread::assume() });
        let mut ctl = ThemeMusicController::stub();

        plx_base::eventlog::with_private_log(|| {
            for _ in 0..10 {
                ctl.tick(&d, rig.stores.metadata_view(), &ps, &pa, true);
            }
            let log =
                std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
            assert!(
                !log.contains("preview: landing discarded"),
                "idle theme_music ticks must not log preview discards: {log:?}"
            );
        });
        ctl.shutdown();
    }
}

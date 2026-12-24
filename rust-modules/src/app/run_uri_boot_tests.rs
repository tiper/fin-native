// Neutral composition regressions using the app lifecycle loopback rig.

mod uri_boot_tests {
    use super::*;

    /// A bare adapter in the rig, the way a platform that composes no Feed starts: nothing installed.
    fn bare_adapter(rig: &mut Rig) {
        rig.app.adapters.player = plx_media::player::adapter::PlayerAdapter::new(unsafe { plx_base::task::MainThread::assume() });
    }


    /// Zero drivers (`Composition::default()` over a bare adapter): the boot publishes `NONE` and
    /// no resolver, and an ordinary title is refused with the typed verdict instead of falling to
    /// a Feed nothing installed.
    #[test]
    fn a_boot_that_composed_no_driver_refuses_an_ordinary_title() {
        let _serial = plx_base::testlock::serial();
        let Some(mut rig) = Rig::serving(false) else { return };
        bare_adapter(&mut rig);
        crate::app::platform::publish_composition(&mut rig.app.player.session,
            &rig.app.adapters.player, crate::app::platform::Composition::default());
        assert_eq!(rig.app.player.session.backends(), plx_playback_contract::BackendSet::NONE);
        assert!(rig.app.player.session.uri_preflight_port().is_none());
        rig.request();
        rig.release.send(()).unwrap();
        poll_until("the refusal did not land", || {
            let _ = plx_media::route::pump_play(&mut rig.app.player.session,
                rig.app.runtime.metadata_mut());
            plx_media::route::play_verdict(&rig.app.player.session).is_some()
        });
        assert_eq!(plx_media::route::play_verdict(&rig.app.player.session).as_deref(),
            Some(plx_os::i18n::msg::widgets_reason_open()),
            "the typed NoQualifiedBackend verdict, worded by the catalog");
        assert!(!rig.requests.lock().unwrap().iter().any(|request| request.contains("/decision?")));
    }

    /// **A platform that composed no Feed has no hero trailer, and says so once, quietly.** The
    /// Detail hero's dwell asks for a preview whenever focus rests on it and the item is not known
    /// to refuse (`player::preview::blocked`). With no Feed composed the request is refused by
    /// `start_hero_preview` through the preview machine's own fact (`Fact::RefusedDirect`), BEFORE
    /// any server work: no PlayQueue request, no resolve, so no standing verdict for `player::state()`
    /// to read as an Error (and for the failure report to tell as a failed preview), and the dwell
    /// gate stops asking, so there is no retry every `DWELL_S`. Nothing reaches the route.
    #[cfg(feature = "play-feed")]
    #[test]
    fn a_boot_that_composed_no_feed_refuses_the_hero_preview_once_and_quietly() {
        use crate::app::content::{start_hero_preview, HeroPreview, HeroPreviewAsk};
        use plx_media::player::preview;
        let _serial = plx_base::testlock::serial();
        let _preview = crate::app::bridge::test_support::PreviewReset;
        let Some(mut rig) = Rig::serving(false) else { return };
        let mut t = product_transition(&mut rig.app);
        settle(&mut rig.app, &mut t);
        bare_adapter(&mut rig);
        crate::app::platform::publish_composition(&mut rig.app.player.session,
            &rig.app.adapters.player, crate::app::platform::Composition::default());
        assert_eq!(rig.app.player.session.backends(), plx_playback_contract::BackendSet::NONE);
        preview::reset_for_test();
        preview::restore_trailer_autoplay(true);
        let route = rig.app.route();
        // No driver at all, and a boot with only the URI driver: neither has a Feed to open a
        // preview on, and no display places a preview rectangle for the URI one.
        for (rk, set) in [("1", plx_playback_contract::BackendSet::NONE),
            ("2", plx_playback_contract::BackendSet::URI)]
        {
            rig.app.player.session.install_backends(set);
            let served = rig.requests.lock().unwrap().len();
            let ask = HeroPreviewAsk { sid: rig.sid, rk, part: "/library/parts/1/file.mkv",
                vcodec: "h264", acodec: "aac", title: "First" };
            assert!(!preview::blocked(rig.sid, rk), "{set:?}: nothing is known about the item yet");
            assert_eq!(start_hero_preview(&mut rig.app.player.session, rig.app.runtime.metadata_mut(),
                &ask, 0), HeroPreview::Refused, "{set:?}");
            assert!(preview::blocked(rig.sid, rk),
                "{set:?}: the refusal is remembered, so the page's dwell gate stops asking: no retry loop");
            assert_eq!(preview::request_start(rig.sid, rk, 1),
                preview::Start::Cached(preview::Fact::RefusedDirect), "{set:?}");
            assert_eq!(start_hero_preview(&mut rig.app.player.session, rig.app.runtime.metadata_mut(),
                &ask, 2_000), HeroPreview::Refused, "{set:?}: a dwell that asks anyway is refused the same way");
            for _ in 0..5 {
                let mut fr = Frame::begin(&rig.app.player.session, rig.app.runtime.metadata_view());
                fr.now = t;
                unsafe {
                    playback_tick(&mut rig.app, &mut fr);
                    update(&mut rig.app, &mut fr);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            // The rig's own background traffic (a `GET /` reachability probe) may reach the server
            // meanwhile; the item's resolve (its metadata, a decision) is what must not. That no
            // resolve was dispatched at all is `play_pending` below.
            let asked: Vec<String> = rig.requests.lock().unwrap()[served..].to_vec();
            assert!(!asked.iter().any(|request| request.contains("/library/metadata/")
                    || request.contains("playQueues") || request.contains("decision")),
                "{set:?}: refused before any server work, yet the server was asked {asked:?}");
            assert!(!preview::occupies(), "{set:?}: the machine stays Idle");
            assert!(!plx_media::route::play_pending(), "{set:?}: no resolve was started");
            assert!(!plx_media::route::play_refused(&rig.app.player.session),
                "{set:?}: no standing verdict, so no Error read-out and no failure report");
            assert!(!plx_media::route::is_preview(&rig.app.player.session), "{set:?}");
            assert_ne!(plx_media::player::state(&rig.app.player.session),
                plx_media::player::PlaybackState::Error,
                "{set:?}: a refused hero trailer is not a playback error");
            assert!(crate::app::bridge::player(&rig.app.pages).is_none(), "{set:?}: no player page");
            assert!(rig.app.route() == route, "{set:?}: the route did not move");
        }
    }

    /// The control for the test above: the same request on a boot that composed a Feed starts the
    /// resolve, which is what the gate must leave alone.
    #[cfg(feature = "play-feed")]
    #[test]
    fn a_boot_that_composed_a_feed_starts_the_hero_preview() {
        use crate::app::content::{start_hero_preview, HeroPreview, HeroPreviewAsk};
        use plx_media::player::preview;
        let _serial = plx_base::testlock::serial();
        let _preview = crate::app::bridge::test_support::PreviewReset;
        let Some(mut rig) = Rig::serving(false) else { return };
        let mut t = product_transition(&mut rig.app);
        settle(&mut rig.app, &mut t);
        assert!(rig.app.player.session.backends().feed, "premise: the rig composes the Feed");
        preview::reset_for_test();
        preview::restore_trailer_autoplay(true);
        let ask = HeroPreviewAsk { sid: rig.sid, rk: "1", part: "/library/parts/1/file.mkv",
            vcodec: "h264", acodec: "aac", title: "First" };
        assert_eq!(start_hero_preview(&mut rig.app.player.session, rig.app.runtime.metadata_mut(),
            &ask, 0), HeroPreview::Started);
        assert!(rig.entered.recv_timeout(Duration::from_secs(1)).is_ok(), "the resolve reached the server");
        assert!(preview::occupies(), "the preview machine holds the request");
        // The page's focus leaves the hero while the resolve is parked on the server (the halted
        // preview's own test): the landing is discarded, so no Engine is left behind to tear down.
        preview::halt(&mut rig.app.player.session, &mut rig.app.adapters.player);
        rig.release.send(()).unwrap();
        poll_until("the halted preview's resolve never settled", || {
            let mut fr = Frame::begin(&rig.app.player.session, rig.app.runtime.metadata_view());
            fr.now = t;
            unsafe {
                playback_tick(&mut rig.app, &mut fr);
                update(&mut rig.app, &mut fr);
            }
            !plx_media::route::play_pending()
        });
    }

}

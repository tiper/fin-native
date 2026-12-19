//! A launch link (`app::deeplink`) driven through production frames against a one-thread loopback
//! PMS that knows one item: the link lands on that item's detail page with Home alone underneath,
//! unwinding whatever page the app was on; a key the server does not know leaves Home in place;
//! and a television with no account signed in keeps the link pending without touching the stack.

use super::*;
use super::test_support::{frame, tick, Pms};
#[cfg(feature = "play-feed")]
use super::test_support::PreviewReset;
use crate::app::deeplink::{self, DeepLink};
use crate::app::input;
use plx_plex::plex::ServerId;

const KNOWN: &str = "12345";

/// Knows one movie, `KNOWN`; every other path is a 404.
fn one_movie(path: &str) -> (&'static str, String) {
    if path == format!("/library/metadata/{KNOWN}") {
        ("200 OK", format!(r#"{{"MediaContainer":{{"size":1,"Metadata":[
            {{"ratingKey":"{KNOWN}","type":"movie","title":"Film","viewOffset":60000,"duration":5400000}}]}}}}"#))
    } else {
        ("404 Not Found", String::new())
    }
}

struct Rig {
    ps: plx_media::route::PlaybackSession,
    pa: plx_media::player::adapter::PlayerAdapter,
    d: Dispatcher<AppHost>,
    bridge: crate::app::runtime_owners::Harness,
    link: DeepLink,
    driver: crate::app::adapters::deeplink_preflight::DeeplinkPreflightDriver,
    wait: Option<input::MenuPlayAwait>,
    sid: ServerId,
    i: u32,
    _pms: Pms,
    _guard: plx_base::testlock::Serial,
}

impl Rig {
    /// Signed in to the loopback server, with `root` mounted as the stack's root.
    fn new(root: AppArg) -> Rig {
        Rig::serving(root, one_movie)
    }

    /// [`Rig::new`] against a loopback server that answers with `respond`.
    fn serving(root: AppArg, respond: fn(&str) -> (&'static str, String)) -> Rig {
        let guard = plx_base::testlock::serial();
        assert!(plx_net::net::global_init() && plx_net::net::available() && plx_net::net::threaded_tls_ready());
        let mt = unsafe { plx_base::task::MainThread::assume() };
        let pms = Pms::serve(respond);
        let _ = plx_os::tv::launch::take_all();
        plx_plex::plex::reset_servers_for_test();
        let sid = plx_plex::plex::register_for_test("deeplink", "127.0.0.1", pms.port, "t", "c-deeplink");
        plx_plex::plex::client_for(sid).unwrap().set_link(plx_plex::plex::probe::Location::Local);
        assert!(plx_plex::plex::set_current(sid));
        let mut d = Dispatcher::<AppHost>::new();
        let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
        let mut bridge = owner.bridge();
        frame(&mut d, &mut bridge, root, tick(0), vec![]);
        d.nav.tabs.stack.transition = Box::new(plx_ui::containers::transition::Immediate);
        Rig {
            ps: plx_media::route::PlaybackSession::default(),
            pa: plx_media::player::adapter::PlayerAdapter::new(mt),
            d,
            bridge: owner,
            link: DeepLink::default(),
            driver: crate::app::adapters::deeplink_preflight::DeeplinkPreflightDriver::new(),
            wait: None,
            sid,
            i: 1,
            _pms: pms,
            _guard: guard,
        }
    }

    /// Production frames, the link and the menu-play wait ticked where `run.rs` ticks them (after
    /// the detail pump), until both settle or ~5 s pass (the bound is a count of 2 ms naps: no clock reads in `app/`).
    fn run(&mut self) {
        for _ in 0..2500 {
            self.once();
            if self.link.is_idle() && self.wait.is_none() && !self.d.has_pending_navigation() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("the link never settled");
    }

    /// `n` production frames of the link, for a test whose link is meant to keep waiting.
    fn frames(&mut self, n: u32) {
        for _ in 0..n {
            self.once();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// One production frame with the link and the menu-play wait ticked where `run.rs` ticks them.
    fn once(&mut self) {
        {
            // A test Bridge's store runner parks a detail fetch until the test runs it; run it
            // here, off the frame, where the worker thread would have.
            let mut bridge = self.bridge.bridge();
            bridge.run_held_store_jobs_for_test();
            {
                let _frame = plx_base::task::FrameScope::enter();
                bridge.metadata_pump_detail();
                let now = tick(self.i).ms;
                deeplink::frame_with_driver(
                    &mut self.d,
                    &mut self.link,
                    &mut self.wait,
                    Some(&mut self.driver),
                    true,
                    false,
                    now,
                );
                unsafe {
                    input::menu_play_tick(&mut self.ps, &mut self.pa, &mut self.d, &mut bridge,
                        &mut self.wait, now);
                }
            }
            super::frame(&mut self.d, &mut bridge, tick(self.i), vec![]);
            bridge.assert_no_store_jobs_left_for_test();
            self.i += 1;
        }
    }

    fn stack(&self) -> Vec<AppArg> {
        self.d.nav.tabs.stack.entries.iter().map(|e| e.arg.clone()).collect()
    }
}

fn payload(rk: &str) -> String {
    format!(r#"{{"event":"launch","parameters":{{"plex":{{"ratingKey":"{rk}","action":"open","unknown":1}}}}}}"#)
}

#[test]
fn a_paramless_relaunch_right_behind_a_link_does_not_lose_it() {
    let mut rig = Rig::new(AppArg::Home);
    // The cold argv link and a second tile press (no `plex` object) both arrive before a frame
    // takes either: the later, link-less payload must not displace the link.
    plx_os::tv::launch::offer(&payload(KNOWN));
    plx_os::tv::launch::offer(r#"{"event":"relaunch","parameters":{}}"#);
    rig.run();
    assert!(rig.stack() == vec![
        AppArg::Home,
        AppArg::Content(ContentArg::Detail { sid: rig.sid, rk: KNOWN.into() }),
    ], "the link was lost; {} entries", rig.stack().len());
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn a_link_lands_on_its_detail_page_with_home_alone_behind_it() {
    let mut rig = Rig::new(AppArg::Home);
    // Whatever stands above Home when the link is due is unwound: here, another item's page.
    open_detail(&mut rig.d, &mut rig.bridge.bridge(), rig.sid, "other", None, None);
    frame(&mut rig.d, &mut rig.bridge.bridge(), AppArg::Content(ContentArg::Detail { sid: rig.sid, rk: "other".into() }),
        tick(rig.i), vec![]);
    assert_eq!(rig.stack().len(), 2);

    // Arrives the way a relaunch does, mid-session, and is taken by the tick.
    plx_os::tv::launch::offer(&payload(KNOWN));
    rig.run();
    assert!(rig.stack() == vec![
        AppArg::Home,
        AppArg::Content(ContentArg::Detail { sid: rig.sid, rk: KNOWN.into() }),
    ], "want [Home, Detail({KNOWN})], have {} entries", rig.stack().len());
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn a_key_the_server_does_not_know_leaves_home_in_place() {
    let mut rig = Rig::new(AppArg::Home);
    plx_os::tv::launch::offer(&payload("999"));
    rig.run();
    assert!(rig.stack() == vec![AppArg::Home], "Home alone stays");
    plx_plex::plex::reset_servers_for_test();
}

/// `KNOWN` in two versions, `Media.id` 501 (4K) and 502 (1080p); every other path is a 404.
fn two_versions(path: &str) -> (&'static str, String) {
    if path == format!("/library/metadata/{KNOWN}") {
        ("200 OK", format!(r#"{{"MediaContainer":{{"size":1,"Metadata":[
            {{"ratingKey":"{KNOWN}","type":"movie","title":"Film","duration":5400000,"Media":[
              {{"id":501,"videoResolution":"4k","width":3840,"height":2160,"Part":[{{"id":601,"key":"/library/parts/601/file.mkv"}}]}},
              {{"id":502,"videoResolution":"1080","width":1920,"height":1080,"Part":[{{"id":602,"key":"/library/parts/602/file.mkv"}}]}}
            ]}}]}}}}"#))
    } else {
        ("404 Not Found", String::new())
    }
}

fn open_version_payload(media: &str) -> String {
    format!(r#"{{"event":"launch","parameters":{{"plex":{{"ratingKey":"{KNOWN}","action":"open","media":{media}}}}}}}"#)
}

/// A seated profile with an empty, seeded version memory: what a signed-in television has.
fn seat_version_memory() -> plx_plex::plex::session::TempSession {
    use plx_plex::plex::session::{Session, VersionChoiceEntry};
    let session = plx_plex::plex::session::TempSession::new("deeplink-version");
    session.seated("", "acct");
    plx_media::route::seed_memory_for_test::<VersionChoiceEntry>(&Session {
        client_id: "cid-1".into(), account_token: "acct".into(), ..Default::default() });
    session
}

/// **A link that names a version makes it the item's chosen one** (`media`, `open`): the page
/// opens as before, and its Play and Resume start the named file, as after Select Version.
#[test]
fn an_open_link_naming_a_version_chooses_it_for_the_page() {
    let mut rig = Rig::serving(AppArg::Home, two_versions);
    let _session = seat_version_memory();
    let sid = rig.sid;
    assert_eq!(plx_media::route::chosen_version(sid, KNOWN), None);

    plx_os::tv::launch::offer(&open_version_payload(r#""502""#));
    rig.run();
    assert!(rig.stack() == vec![AppArg::Home, AppArg::Content(ContentArg::Detail { sid, rk: KNOWN.into() })]);
    assert_eq!(plx_media::route::chosen_version(sid, KNOWN), Some(plx_plex::plex::MediaId(502)));

    plx_media::route::unseed_memory_for_test::<plx_plex::plex::session::VersionChoiceEntry>();
    plx_plex::plex::reset_servers_for_test();
}

/// An id the item does not list is not remembered: the page opens, no version is chosen,
/// and the event log says the id is not one of the item's versions.
#[test]
fn an_open_link_naming_a_version_the_item_lacks_chooses_nothing() {
    plx_base::eventlog::with_private_log(|| {
        let mut rig = Rig::serving(AppArg::Home, two_versions);
        let _session = seat_version_memory();
        let sid = rig.sid;

        plx_os::tv::launch::offer(&open_version_payload("777"));
        rig.run();
        assert!(rig.stack() == vec![AppArg::Home, AppArg::Content(ContentArg::Detail { sid, rk: KNOWN.into() })]);
        assert_eq!(plx_media::route::chosen_version(sid, KNOWN), None);
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(log.contains(&format!("deeplink: version 777 of rk={KNOWN} is not one of its versions, ignored")),
            "log was: {log}");

        plx_media::route::unseed_memory_for_test::<plx_plex::plex::session::VersionChoiceEntry>();
        plx_plex::plex::reset_servers_for_test();
    });
}

/// An item with no choice of versions: the id names nothing, and the log says so rather than
/// calling it a wrong id (it may well be the item's only file).
#[test]
fn a_link_naming_a_version_of_an_item_without_a_choice_says_so() {
    plx_base::eventlog::with_private_log(|| {
        let mut rig = Rig::new(AppArg::Home);
        let _session = seat_version_memory();
        let sid = rig.sid;

        plx_os::tv::launch::offer(&open_version_payload("501"));
        rig.run();
        assert!(rig.stack() == vec![AppArg::Home, AppArg::Content(ContentArg::Detail { sid, rk: KNOWN.into() })]);
        assert_eq!(plx_media::route::chosen_version(sid, KNOWN), None);
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(log.contains(&format!("deeplink: version 501 of rk={KNOWN} names no choice: it offers none, ignored")),
            "log was: {log}");
        assert!(!log.contains("is not one of its versions"), "log was: {log}");

        plx_media::route::unseed_memory_for_test::<plx_plex::plex::session::VersionChoiceEntry>();
        plx_plex::plex::reset_servers_for_test();
    });
}

/// A version that did not come from a link (a Watch Party room's, `with_version`) is not held to
/// the item, logged as a link's, or remembered: only a link's `media` is checked and chosen.
#[test]
fn a_version_from_elsewhere_is_not_checked_as_a_links() {
    plx_base::eventlog::with_private_log(|| {
        let mut rig = Rig::new(AppArg::Home);
        let _session = seat_version_memory();
        let sid = rig.sid;

        rig.bridge.bridge().metadata_run(plx_data::stores::metadata::MetadataCmd::RequestDetail { sid, rk: KNOWN.into() });
        rig.wait = Some(input::MenuPlayAwait::for_external_launch(sid, KNOWN.into(), true, None, None, true, 0)
            .with_version(Some(plx_plex::plex::MediaId(501))));
        rig.run();
        assert!(rig.stack() == vec![AppArg::Home, AppArg::Content(ContentArg::Detail { sid, rk: KNOWN.into() })]);
        assert_eq!(plx_media::route::chosen_version(sid, KNOWN), None);
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(!log.contains("deeplink: version"), "log was: {log}");

        plx_media::route::unseed_memory_for_test::<plx_plex::plex::session::VersionChoiceEntry>();
        plx_plex::plex::reset_servers_for_test();
    });
}

/// Sign-in is never interrupted and no longer drops the link: it stays pending, and the stack is
/// left alone. Its two endings are the two `..._sign_in` tests below.
#[test]
fn a_link_with_no_account_waits_through_sign_in() {
    let mut rig = Rig::new(AppArg::Login);
    plx_os::tv::launch::offer(&payload(KNOWN));
    rig.frames(60);
    assert!(rig.stack() == vec![AppArg::Login], "sign-in stays alone");
    assert!(!rig.link.is_idle(), "the link is still pending");
    plx_plex::plex::reset_servers_for_test();
}

/// The payload for `KNOWN` naming the rig's server by its machine identifier.
fn payload_naming(rig: &Rig) -> String {
    let machine = plx_plex::plex::client_for(rig.sid).unwrap().machine_id().to_owned();
    format!(r#"{{"event":"launch","parameters":{{"plex":{{"server":"{machine}","ratingKey":"{KNOWN}","action":"open"}}}}}}"#)
}

/// A consent question over Home is a surface the viewer has not answered: the link opens nothing
/// under it, and lands once the question is dismissed.
#[test]
fn a_link_waits_under_the_consent_sheet() {
    let mut rig = Rig::new(AppArg::Home);
    open_first_run_consent_at(&mut rig.d, 0);
    rig.frames(20);
    assert!(rig.d.surface_up(), "premise: the sheet is up");
    plx_os::tv::launch::offer(&payload(KNOWN));
    rig.frames(60);
    assert!(rig.bridge.metadata_view().detail_request_status(rig.sid, KNOWN).is_none(),
        "the link asked for its item under the sheet");
    assert!(rig.stack() == vec![AppArg::Home], "the stack moved under the sheet");
    dismiss_surfaces(&mut rig.d);
    rig.run();
    assert!(rig.stack() == vec![
        AppArg::Home,
        AppArg::Content(ContentArg::Detail { sid: rig.sid, rk: KNOWN.into() }),
    ], "the link lands after the dismiss");
    plx_plex::plex::reset_servers_for_test();
}

/// The owner's rule: a link that names its server waits through sign-in and resolves against the
/// roster of the account that signed in.
#[test]
fn a_link_with_a_server_survives_sign_in() {
    let mut rig = Rig::new(AppArg::Login);
    plx_os::tv::launch::offer(&payload_naming(&rig));
    rig.frames(20);
    nav_root(&mut rig.d, AppArg::Home);
    rig.run();
    assert!(rig.stack() == vec![
        AppArg::Home,
        AppArg::Content(ContentArg::Detail { sid: rig.sid, rk: KNOWN.into() }),
    ], "the link named the server and should have survived sign-in");
    plx_plex::plex::reset_servers_for_test();
}

/// A link naming no server means "the signed-in server"; one that waited across a sign-in cannot
/// know which account it was meant for, so it is dropped, and says so.
#[test]
fn a_serverless_link_that_waited_across_sign_in_is_dropped() {
    plx_base::eventlog::with_private_log(|| {
        let mut rig = Rig::new(AppArg::Login);
        plx_os::tv::launch::offer(&payload(KNOWN));
        rig.frames(20);
        nav_root(&mut rig.d, AppArg::Home);
        rig.run();
        assert!(rig.stack() == vec![AppArg::Home], "Home stays");
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(log.contains("deeplink: dropped (signed in after the link arrived; it names no server)"),
            "log was: {log}");
        plx_plex::plex::reset_servers_for_test();
    });
}

#[cfg(feature = "play-feed")]
fn play_payload(rk: &str) -> String {
    format!(r#"{{"event":"launch","parameters":{{"plex":{{"ratingKey":"{rk}","action":"play"}}}}}}"#)
}

#[cfg(feature = "play-feed")]
impl Rig {
    /// Frames until the link's item is the loaded detail, then a few more for the wait to act.
    fn until_loaded(&mut self) {
        for _ in 0..2500 {
            self.once();
            let landed = self.bridge.metadata_view().current()
                .is_some_and(|d| plx_plex::plex::same_item((d.sid, &d.rk), (self.sid, KNOWN)));
            if landed { break; }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.frames(10);
    }
}

/// A preview whose Load has not returned when it is halted (the trailer on the page the link
/// unwinds): the session is a preview and the machine stays `Abandoning` across every halt, as a
/// real one does until the Load returns.
#[cfg(feature = "play-feed")]
fn hold_a_preview(rig: &mut Rig) {
    plx_media::route::mark_preview_for_test(&mut rig.ps);
    plx_media::player::preview::hold_load_for_test(true);
    assert!(plx_media::route::is_preview(&rig.ps));
}

/// A Play link whose item lands while a preview is still letting go of the engine does not play
/// through it: the wait stays armed, and the Play starts once, when the preview is gone.
#[test]
#[cfg(feature = "play-feed")] // drives the Feed engine's preview
fn a_play_landing_waits_for_an_abandoning_preview() {
    use plx_media::player::preview;
    let mut rig = Rig::new(AppArg::Home);
    let _reset = PreviewReset;
    hold_a_preview(&mut rig);
    plx_os::tv::launch::offer(&play_payload(KNOWN));
    rig.until_loaded();
    assert!(preview::abandoning(), "premise: the halt left the preview abandoning");
    assert!(!plx_media::route::play_pending(), "the Play went through an engine a preview still holds");
    assert!(rig.wait.is_some(), "the wait gave up instead of holding");
    preview::hold_load_for_test(false);
    rig.frames(10);
    assert!(plx_media::route::play_pending(), "the Play never started once the engine was free");
    assert!(rig.wait.is_none());
    plx_media::route::cancel_play(&mut rig.ps);
    assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
    plx_plex::plex::reset_servers_for_test();
}

/// …and a preview that never lets go does not hold the link forever: the wait's own deadline ends
/// it, with a line saying why, and nothing plays.
#[test]
#[cfg(feature = "play-feed")] // drives the Feed engine's preview
fn a_play_landing_behind_a_preview_that_never_returns_gives_up() {
    plx_base::eventlog::with_private_log(|| {
        let mut rig = Rig::new(AppArg::Home);
        let _reset = PreviewReset;
        hold_a_preview(&mut rig);
        plx_os::tv::launch::offer(&play_payload(KNOWN));
        rig.run();
        assert!(!plx_media::route::play_pending(), "the Play went through an engine a preview still holds");
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        assert!(log.contains(&format!("deeplink: not opened, rk={KNOWN} (engine busy)")), "log was: {log}");
        plx_plex::plex::reset_servers_for_test();
    });
}

/// A Play link's version is checked once: while the landing waits behind a preview, the frames it
/// waits through do not check and log the version again.
#[test]
#[cfg(feature = "play-feed")] // drives the Feed engine's preview
fn a_play_landing_behind_a_preview_checks_its_version_once() {
    use plx_media::player::preview;
    plx_base::eventlog::with_private_log(|| {
        let mut rig = Rig::new(AppArg::Home);
        let _reset = PreviewReset;
        hold_a_preview(&mut rig);
        plx_os::tv::launch::offer(&format!(
            r#"{{"event":"launch","parameters":{{"plex":{{"ratingKey":"{KNOWN}","action":"play","media":501}}}}}}"#));
        rig.until_loaded();
        assert!(rig.wait.is_some(), "premise: the landing waits behind the preview");
        preview::hold_load_for_test(false);
        rig.frames(10);
        let played = plx_media::route::play_pending();
        // Cleaned up before asserting: a Play left pending is process-wide, and would fail the
        // preview tests that run after this one.
        plx_media::route::cancel_play(&mut rig.ps);
        assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
        plx_plex::plex::reset_servers_for_test();
        assert!(played, "the Play never started once the engine was free");
        let log = std::fs::read_to_string(plx_base::eventlog::events_log()).unwrap_or_default();
        let line = format!("deeplink: version 501 of rk={KNOWN} names no choice: it offers none, ignored");
        assert_eq!(log.matches(&line).count(), 1, "log was: {log}");
    });
}

#[test]
fn companion_link_dismisses_non_consent_modals_and_never_dismisses_first_run_consent() {
    let mut rig = Rig::new(AppArg::Home);
    let machine = plx_plex::plex::client_for(rig.sid).unwrap().machine_id().to_owned();

    // 1. FirstRunConsent must block landing and must never be auto-dismissed.
    open_first_run_consent_at(&mut rig.d, 0);
    rig.frames(20);
    assert!(rig.d.surface_up() && super::consent_up(&rig.d));
    let link = deeplink::Link::for_companion_play(
        Some(machine),
        KNOWN.into(),
        Some(0),
        None,
        None,
        true,
    )
    .unwrap();
    rig.driver.enqueue_external_link(link);
    rig.frames(40);
    assert!(super::consent_up(&rig.d), "FirstRunConsent must never be dismissed");
    assert!(rig.bridge.metadata_view().detail_request_status(rig.sid, KNOWN).is_none());

    // 2. User answers consent -> link 1 lands -> then Settings is opened -> Companion link 2 dismisses Settings and lands.
    dismiss_surfaces(&mut rig.d);
    rig.run();
    assert!(!super::consent_up(&rig.d));
    assert!(plx_media::route::play_pending(), "link 1 started once consent dismissed");
    plx_media::route::cancel_play(&mut rig.ps);
    assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));

    open_settings(&mut rig.d);
    rig.frames(20);
    assert!(super::settings_up(&rig.d));
    let link2 = deeplink::Link::for_companion_play(
        Some(plx_plex::plex::client_for(rig.sid).unwrap().machine_id().to_owned()),
        KNOWN.into(),
        Some(0),
        None,
        None,
        true,
    )
    .unwrap();
    rig.driver.enqueue_external_link(link2);
    rig.run();
    assert!(!super::settings_up(&rig.d), "Settings must be dismissed");
    assert!(plx_media::route::play_pending(), "Companion link started playback");
    plx_media::route::cancel_play(&mut rig.ps);
    assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
    plx_plex::plex::reset_servers_for_test();
}

static PQ_RECORDED_PATHS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn pq_pms(path: &str) -> (&'static str, String) {
    PQ_RECORDED_PATHS.lock().unwrap().push(path.to_owned());
    if path == format!("/library/metadata/{KNOWN}") {
        ("200 OK", format!(r#"{{"MediaContainer":{{"size":1,"Metadata":[
            {{"ratingKey":"{KNOWN}","type":"movie","title":"Film","viewOffset":60000,"duration":5400000,"Media":[{{"Part":[{{"key":"/library/parts/1/f.mkv"}}]}}]}}]}}}}"#))
    } else if path.starts_with("/playQueues/888") {
        ("200 OK", r#"{"MediaContainer":{"playQueueID":888,"playQueueSelectedItemID":1,"Metadata":[]}}"#.into())
    } else {
        ("404 Not Found", String::new())
    }
}

#[test]
fn companion_link_adopts_play_queue_id_through_deeplink_seam() {
    let _guard = plx_base::testlock::serial();
    assert!(plx_net::net::global_init() && plx_net::net::available() && plx_net::net::threaded_tls_ready());
    PQ_RECORDED_PATHS.lock().unwrap().clear();
    let pms = Pms::serve(pq_pms);
    let mt = unsafe { plx_base::task::MainThread::assume() };
    let _ = plx_os::tv::launch::take_all();
    plx_plex::plex::reset_servers_for_test();
    let sid = plx_plex::plex::register_for_test("pq-link", "127.0.0.1", pms.port, "t", "c-pq-link");
    plx_plex::plex::client_for(sid).unwrap().set_link(plx_plex::plex::probe::Location::Local);
    assert!(plx_plex::plex::set_current(sid));
    let mut rig = Rig {
        ps: plx_media::route::PlaybackSession::default(),
        pa: plx_media::player::adapter::PlayerAdapter::new(mt),
        d: Dispatcher::<AppHost>::new(),
        bridge: crate::app::runtime_owners::Harness::new(|| 0),
        link: DeepLink::default(),
        driver: crate::app::adapters::deeplink_preflight::DeeplinkPreflightDriver::new(),
        wait: None,
        sid,
        i: 1,
        _pms: pms,
        _guard,
    };
    {
        let mut b = rig.bridge.bridge();
        frame(&mut rig.d, &mut b, AppArg::Home, tick(0), vec![]);
    }
    rig.d.nav.tabs.stack.transition = Box::new(plx_ui::containers::transition::Immediate);
    let machine = plx_plex::plex::client_for(sid).unwrap().machine_id().to_owned();
    let link = deeplink::Link::for_companion_play(
        Some(machine),
        KNOWN.into(),
        Some(0),
        Some(888),
        None,
        false,
    )
    .unwrap();
    rig.driver.enqueue_external_link(link);
    rig.run();
    assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
    plx_media::route::cancel_play(&mut rig.ps);
    let seen = PQ_RECORDED_PATHS.lock().unwrap().clone();
    assert!(seen.iter().any(|p| p.starts_with("/playQueues/888")), "expected GET /playQueues/888, got {seen:?}");
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn transient_tls_preflight_registers_on_main_thread_and_retires_on_miss_unplayable_and_exit() {
    use plx_net::net::{mint_cert, spawn_scripted, Reply, TestCaGuard};
    use plx_plex::plex::{session, Origin};

    let mut rig = Rig::new(AppArg::Home);
    let _session = session::TempSession::new("deeplink-tls-route");
    session::save(&session::Session {
        client_id: "c-deeplink-tls".into(),
        ..Default::default()
    });

    let cert = std::sync::Arc::new(mint_cert(&["127.0.0.1"]));
    let _ca = TestCaGuard::install(&cert.pem, "deeplink-tls-route");
    let guest_machine = "m-tls-guest";
    let identity_body = format!(r#"{{"MediaContainer":{{"machineIdentifier":"{guest_machine}"}}}}"#).into_bytes();
    let movie_body = r#"{"MediaContainer":{"size":1,"Metadata":[
        {"ratingKey":"101","type":"movie","title":"Guest Film","duration":5400000,"Media":[{"Part":[{"key":"/library/parts/1/f.mkv"}]}]}]}}"#
        .as_bytes()
        .to_vec();
    let empty_show_body = r#"{"MediaContainer":{"size":1,"Metadata":[
        {"ratingKey":"202","type":"show","title":"Empty Show"}]}}"#
        .as_bytes()
        .to_vec();
    let tls_srv = spawn_scripted(
        std::sync::Arc::clone(&cert),
        [
            ("/identity", Reply::ok(identity_body)),
            ("/library/metadata/101", Reply::ok(movie_body)),
            ("/library/metadata/202", Reply::ok(empty_show_body)),
        ],
    );
    let tls_origin = Origin::parse(&format!("https://127.0.0.1:{}", tls_srv.port)).unwrap();
    let perm_count = plx_plex::plex::server_count();

    // 1. Valid TLS preflight -> main-thread registration -> playback -> retired on exit.
    let target = deeplink::TransientPreflight {
        machine_id: guest_machine.into(),
        origin: tls_origin.clone(),
        token: "transient-guest".into(),
        pin: None,
    };
    let link = deeplink::Link::for_companion_play(
        Some(guest_machine.into()),
        "101".into(),
        Some(0),
        None,
        Some(target.clone()),
        false,
    )
    .unwrap();
    rig.driver.enqueue_external_link(link);
    rig.run();
    assert!(plx_media::route::play_pending(), "transient Companion play started");
    let ephem_sid = plx_media::route::request_sid(&rig.ps).expect("request_sid populated");
    assert_ne!(ephem_sid, rig.sid);
    assert!(plx_plex::plex::is_ephemeral_server(ephem_sid));
    assert_eq!(plx_plex::plex::server_count(), perm_count, "ephemeral slot stays outside permanent roster");
    crate::app::run::end_playback_for_exit(&mut rig.ps, &mut rig.pa);
    plx_media::route::cancel_play(&mut rig.ps);
    assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
    assert!(!plx_plex::plex::is_ephemeral_server(ephem_sid), "exit must retire ephemeral slot");

    // 2. 404 miss on transient server retires ephemeral slot and never opens DetailPage.
    let miss_link = deeplink::Link::for_companion_play(
        Some(guest_machine.into()),
        "404".into(),
        Some(0),
        None,
        Some(target.clone()),
        false,
    )
    .unwrap();
    rig.driver.enqueue_external_link(miss_link);
    rig.run();
    let miss_sid = ServerId::from_raw(ephem_sid.raw() + 1);
    assert!(!plx_plex::plex::is_ephemeral_server(miss_sid), "404 miss must retire ephemeral slot");
    assert!(plx_plex::plex::client_for(miss_sid).is_none(), "retired slot no longer resolves");
    assert!(rig.stack() == vec![AppArg::Home], "miss must never open DetailPage");

    // 3. Unplayable item (empty show) retires ephemeral slot and never opens DetailPage.
    let empty_link = deeplink::Link::for_companion_play(
        Some(guest_machine.into()),
        "202".into(),
        Some(0),
        None,
        Some(target.clone()),
        false,
    )
    .unwrap();
    rig.driver.enqueue_external_link(empty_link);
    rig.run();
    let empty_sid = ServerId::from_raw(miss_sid.raw() + 1);
    assert!(!plx_plex::plex::is_ephemeral_server(empty_sid), "unplayable item must retire ephemeral slot");
    assert!(plx_plex::plex::client_for(empty_sid).is_none(), "retired slot no longer resolves");
    assert!(rig.stack() == vec![AppArg::Home], "unplayable must never open DetailPage");

    // 4. Wrong machineIdentifier fails preflight without allocating any slot.
    let bad_next_sid = ServerId::from_raw(empty_sid.raw() + 1);
    let bad_target = deeplink::TransientPreflight {
        machine_id: "m-wrong-id".into(),
        origin: tls_origin,
        token: "transient-bad".into(),
        pin: None,
    };
    let bad_link = deeplink::Link::for_companion_play(
        Some("m-wrong-id".into()),
        "101".into(),
        None,
        None,
        Some(bad_target),
        false,
    )
    .unwrap();
    rig.driver.enqueue_external_link(bad_link);
    rig.run();
    assert!(plx_plex::plex::client_for(bad_next_sid).is_none(), "failed preflight allocates zero slots");

    // Confirm miss + empty allocated exactly two slots and failed preflight allocated zero.
    let after_bad_link = deeplink::Link::for_companion_play(
        Some(guest_machine.into()),
        "101".into(),
        Some(0),
        None,
        Some(target),
        false,
    )
    .unwrap();
    rig.driver.enqueue_external_link(after_bad_link);
    rig.run();
    assert_eq!(plx_media::route::request_sid(&rig.ps), Some(bad_next_sid));
    crate::app::run::end_playback_for_exit(&mut rig.ps, &mut rig.pa);
    plx_media::route::cancel_play(&mut rig.ps);
    assert!(plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5)));
    assert!(!plx_plex::plex::is_ephemeral_server(bad_next_sid));

    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn superseding_preflight_spawns_without_starving_and_drains_stale_without_allocating_slots() {
    let mut rig = Rig::new(AppArg::Home);
    let _session = plx_plex::plex::session::TempSession::new("deeplink-supersede");
    plx_plex::plex::session::save(&plx_plex::plex::session::Session {
        client_id: "c-deeplink-sup".into(),
        ..Default::default()
    });
    let mut fixture_driver = crate::app::adapters::deeplink_preflight::DeeplinkPreflightDriver::fixture();
    let origin = plx_plex::plex::Origin::parse("https://127.0.0.1:32443").unwrap();

    // Link 1 starts preflight gen 1.
    let t1 = deeplink::TransientPreflight {
        machine_id: "m-sup-1".into(),
        origin: origin.clone(),
        token: "transient-1".into(),
        pin: None,
    };
    let l1 = deeplink::Link::for_companion_play(Some("m-sup-1".into()), "1".into(), None, None, Some(t1), false).unwrap();
    fixture_driver.enqueue_external_link(l1);
    deeplink::frame_with_driver(&mut rig.d, &mut rig.link, &mut rig.wait, Some(&mut fixture_driver), true, false, 100);
    let started1 = fixture_driver.take_started_for_test();
    assert_eq!(started1.len(), 1);
    let gen1 = started1[0].gen;

    // Link 2 supersedes Link 1 -> spawns gen 2 immediately without waiting for gen 1.
    let t2 = deeplink::TransientPreflight {
        machine_id: "m-sup-2".into(),
        origin,
        token: "transient-2".into(),
        pin: None,
    };
    let l2 = deeplink::Link::for_companion_play(Some("m-sup-2".into()), "2".into(), None, None, Some(t2), false).unwrap();
    fixture_driver.enqueue_external_link(l2);
    deeplink::frame_with_driver(&mut rig.d, &mut rig.link, &mut rig.wait, Some(&mut fixture_driver), true, false, 116);
    let started2 = fixture_driver.take_started_for_test();
    assert_eq!(started2.len(), 1);
    let gen2 = started2[0].gen;
    assert_ne!(gen1, gen2);

    // Stale gen 1 completion arrives first -> drained cleanly without allocating any ephemeral slot.
    let next_ephem_slot = ServerId::from_raw(rig.sid.raw() + 1);
    fixture_driver.push_completion_for_test(gen1, deeplink::PreflightOutcome::Verified);
    deeplink::frame_with_driver(&mut rig.d, &mut rig.link, &mut rig.wait, Some(&mut fixture_driver), true, false, 132);
    assert!(plx_plex::plex::client_for(next_ephem_slot).is_none(), "stale gen 1 must allocate zero slots");
    assert!(rig.wait.is_none());

    // Now gen 2 completes AND Link 3 arrives in the SAME frame -> Link 3 steps first, so gen 2 never allocates a slot!
    let machine_perm = plx_plex::plex::client_for(rig.sid).unwrap().machine_id().to_owned();
    let l3 = deeplink::Link::for_companion_play(Some(machine_perm), KNOWN.into(), Some(0), None, None, false).unwrap();
    fixture_driver.push_completion_for_test(gen2, deeplink::PreflightOutcome::Verified);
    fixture_driver.enqueue_external_link(l3);
    deeplink::frame_with_driver(&mut rig.d, &mut rig.link, &mut rig.wait, Some(&mut fixture_driver), true, false, 148);
    assert!(plx_plex::plex::client_for(next_ephem_slot).is_none(), "same-frame superseded link 2 must allocate zero slots");
    assert!(rig.wait.is_some(), "Link 3 armed MenuPlayAwait");
    crate::app::input::retire_menu_play_await(&mut rig.wait);

    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn same_frame_superseding_link_for_unavailable_server_prevents_stale_preflight_exit_and_slot_alloc() {
    let mut rig = Rig::new(AppArg::Home);
    let _session = plx_plex::plex::session::TempSession::new("deeplink-same-frame-supersede");
    plx_plex::plex::session::save(&plx_plex::plex::session::Session {
        client_id: "c-same-frame-sup".into(),
        ..Default::default()
    });
    let mut fixture_driver = crate::app::adapters::deeplink_preflight::DeeplinkPreflightDriver::fixture();
    let origin = plx_plex::plex::Origin::parse("https://127.0.0.1:32443").unwrap();

    // Link A starts preflight gen 1 while a playback session stands.
    let t_a = deeplink::TransientPreflight {
        machine_id: "m-guest-a".into(),
        origin,
        token: "transient-a".into(),
        pin: None,
    };
    let l_a = deeplink::Link::for_companion_play(Some("m-guest-a".into()), "10".into(), None, None, Some(t_a), false).unwrap();
    fixture_driver.enqueue_external_link(l_a);
    let (outs_start, leaves_start) = deeplink::step_with_driver(
        &rig.d, &mut rig.link, Some(&mut fixture_driver), true, true, 100,
    );
    assert!(!leaves_start);
    deeplink::perform_all(outs_start, &mut rig.d, &mut rig.wait, Some(&mut fixture_driver), 100);
    let gen_a = fixture_driver.take_started_for_test()[0].gen;

    // Link A's /identity completes in the SAME frame that superseding Link B (unavailable server) arrives.
    let next_ephem_slot = ServerId::from_raw(rig.sid.raw() + 1);
    fixture_driver.push_completion_for_test(gen_a, deeplink::PreflightOutcome::Verified);
    fixture_driver.enqueue_external_link(deeplink::Link::simple(
        Some("m-unavailable".into()),
        "20".into(),
        deeplink::Action::Play,
    ));
    let (outs_same, leaves_same) = deeplink::step_with_driver(
        &rig.d, &mut rig.link, Some(&mut fixture_driver), true, true, 116,
    );
    assert!(!leaves_same, "stale A completion must NOT emit PlayerReq::Exit after B arrived");
    assert!(
        !outs_same.iter().any(|o| o.fx.iter().any(|f| matches!(f, plx_machine::machine::Fx::App(plx_screens::registry::AppFx::Player(_))))),
        "must emit zero PlayerReq::Exit effects"
    );
    deeplink::perform_all(outs_same, &mut rig.d, &mut rig.wait, Some(&mut fixture_driver), 116);
    assert!(plx_plex::plex::client_for(next_ephem_slot).is_none(), "must allocate zero ephemeral slots");
    assert!(rig.wait.is_none());

    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn unresolved_launcher_link_keeps_armed_await_until_new_link_arms() {
    let mut rig = Rig::new(AppArg::Home);
    let _session = plx_plex::plex::session::TempSession::new("deeplink-unresolved-keeps-await");
    plx_plex::plex::session::save(&plx_plex::plex::session::Session {
        client_id: "c-unresolved-await".into(),
        ..Default::default()
    });
    let mut fixture_driver = crate::app::adapters::deeplink_preflight::DeeplinkPreflightDriver::fixture();
    let tls = plx_plex::plex::Origin::parse("https://127.0.0.1:32443").unwrap();
    let ephem_a = plx_plex::plex::register_ephemeral_companion_with_client_id(
        "m-ephem-a", &tls, "transient-a", None, "c-unresolved-await",
    );
    rig.wait = Some(input::MenuPlayAwait::for_external_launch(
        ephem_a, "101".into(), false, Some(0), None, true, 100,
    ));

    // Unresolved launcher link B arrives (naming an unavailable server): must NOT cancel A's armed await.
    fixture_driver.enqueue_external_link(deeplink::Link::simple(
        Some("m-missing-srv".into()),
        KNOWN.into(),
        deeplink::Action::Play,
    ));
    deeplink::frame_with_driver(&mut rig.d, &mut rig.link, &mut rig.wait, Some(&mut fixture_driver), true, false, 116);
    assert!(rig.wait.is_some(), "unresolved link B must not cancel A's active MenuPlayAwait");
    assert!(plx_plex::plex::is_ephemeral_server(ephem_a), "A's ephemeral slot stays live while A is armed");

    // Now a resolvable link C arms on permanent server -> replaces and retires A's ephemeral slot.
    let perm_machine = plx_plex::plex::client_for(rig.sid).unwrap().machine_id().to_owned();
    fixture_driver.enqueue_external_link(deeplink::Link::simple(
        Some(perm_machine),
        KNOWN.into(),
        deeplink::Action::Open,
    ));
    deeplink::frame_with_driver(&mut rig.d, &mut rig.link, &mut rig.wait, Some(&mut fixture_driver), true, false, 132);
    assert!(rig.wait.is_some(), "C armed new MenuPlayAwait");
    assert!(!plx_plex::plex::is_ephemeral_server(ephem_a), "arming C must retire replaced ephemeral A");
    crate::app::input::retire_menu_play_await(&mut rig.wait);

    plx_plex::plex::reset_servers_for_test();
}

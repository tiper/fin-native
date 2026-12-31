use super::lifecycle_rig_support::*;
use super::*;
use crate::app::idle_art::Idle;

/// A phone's Play, Pause and Stop reach the film under the idle art instead of being spent on
/// waking the screen. Its arrows wake the screen, as the television's own remote does.
#[test]
fn a_phones_transport_key_reaches_the_film_under_the_idle_art() {
    if !plx_base::testlock::fresh_process(module_path!(), "a_phones_transport_key_reaches_the_film_under_the_idle_art") {
        return;
    }
    use plx_machine::machine::Edge;
    use plx_ui::consts::Action;
    static PRESSED: std::sync::Mutex<&str> = std::sync::Mutex::new("");
    struct Server;
    impl plx_plex::plex::backend::Backend for Server {
        fn take_remote_keys(&self) -> Vec<String> {
            vec![PRESSED.lock().unwrap().to_string()]
        }
    }
    plx_plex::plex::backend::install(Box::new(Server));
    let _serial = plx_base::testlock::serial();

    let covers = [|| Idle::Showing(0, Default::default()), || Idle::Dark(600_000)];
    let keys = [("play", Action::Play, true), ("pause", Action::Pause, true), ("stop", Action::Stop, true), ("down", Action::Down, false)];
    for (token, action, reaches) in keys {
        for cover in covers {
            let mut app = app();
            super::super::bridge::show_page(&mut app.pages, AppArg::Player);
            frame(&mut app, 0);
            app.idle_art = cover();
            *PRESSED.lock().unwrap() = token;

            let mut toks = Vec::new();
            crate::app::finnative::remote_keys(&mut app, &mut toks);
            assert_eq!(toks, [token]);
            let mut fr = Frame::begin(&app.player.session, app.runtime.metadata_view());
            let press = KeyPress::new(Some(action), Edge::Down, None).unwrap();
            unsafe { ingest_host_event(&mut app, &mut fr, HostEvent::Key(press), |_| {}) };
            assert_eq!(!app.inputs.is_empty(), reaches, "{token}");
            assert!(!app.idle_art.covers_page(), "{token} wakes the screen");
        }
    }
}

//! FinNative's differences in the application loop and the bridge, kept out of `run.rs`,
//! `bridge.rs`, `chrome.rs` and `boot.rs` so those files carry one call per difference.
//!
//! Each item says which upstream site calls it. Nothing here starts work of its own: every
//! function runs on the call site's thread, inside the step that called it, exactly as the code
//! did when it sat at that site. The exceptions are [`scrub_thumbs`], the HUD's scrubbing pictures,
//! which starts its own worker as the art cache's source does, and `syncplay`'s IO, which runs Watch
//! Party's SyncPlay requests and item lookups on workers and returns them as addressed `Arrival`s.
//! (`finnative/favorites/`, which reads the Favorites tab's list on a worker, is `app/watchlist.rs`'s child.)

use plx_screens::registry::AppArg;
use plx_ui::dispatch::Dispatcher;

use super::bridge::AppHost;

mod scrub_thumbs;
pub(crate) mod syncplay;

/// Install FinNative's seams (`boot.rs`'s `install_plex_seams`): the Jellyfin backend, which
/// answers every hooked `Client` call, and the HUD's scrubbing pictures. The backend is not
/// installed in unit tests, which drive the Plex paths against their own fakes.
pub(crate) fn install_seams() {
    #[cfg(not(test))]
    plx_jellyfin::jellyfin::backend::install();
    scrub_thumbs::install();
}

/// Right after the codec boot of an uncontrolled run (`boot.rs`'s `construct`): "Convert audio:
/// on the TV" needs the loaded FFmpeg's components.
pub(crate) fn after_codec_boot() {
    #[cfg(feature = "play-feed")]
    plx_play_feed::publish_audio_converter();
}

/// Whether a `devtools` build paints the frame-rate counter in the top-right corner (`run.rs`'s
/// `draw`). Off in FinNative: its debug build is the one its owner watches, and the number is a
/// distraction there. The counter is still compiled and fed (`make check` builds it, the
/// heartbeat's `fps=` is unchanged); set this to `true` to see it again.
#[cfg(feature = "devtools")]
pub(crate) const PAINT_FPS_COUNTER: bool = false;

/// What the television's keyboard types into right now: the top page's answer
/// ([`plx_ui::screen::Screen::text_entry`]), and nothing while a surface is up over it.
fn text_entry(d: &Dispatcher<AppHost>) -> plx_ui::screen::TextEntry {
    if d.surface_up() {
        return plx_ui::screen::TextEntry::None;
    }
    d.top_screen().map_or(plx_ui::screen::TextEntry::None, |screen| screen.text_entry())
}

/// Record typed text (`run.rs`'s `ingest_text`). A
/// [`TextEntry::Secret`](plx_ui::screen::TextEntry::Secret) field's text is never written to the
/// input recording: the recording is refused instead, the way an effect carrying account
/// credentials is, so no capture ever holds a password.
pub(crate) fn record_text(
    rec: &mut super::recorder::Recplay,
    pages: &Dispatcher<AppHost>,
    text: &str,
    panel: bool,
    at: plx_machine::machine::Tick,
    source: plx_machine::machine::Source,
) {
    if text_entry(pages) == plx_ui::screen::TextEntry::Secret {
        rec.refuse("secret text input");
    } else {
        rec.input(super::recorder::enc_text(text, panel, at, source));
    }
}

/// Keys pressed from another device (a phone app's remote), appended to the FIFO's tokens
/// (`run.rs`'s `ingest`) so they go the FIFO's way. The backend hears the Remote control setting
/// first, so a frame that turned it off takes no key after it.
///
/// Whoever presses play or stop on a phone aims at the film, not at the idle art over it: a
/// transport key takes the art away before it is pressed, so it is not spent on the wake. The
/// arrows and OK wake the screen, as the television's own remote does.
pub(crate) fn remote_keys(app: &mut super::App, toks: &mut Vec<String>) {
    plx_plex::plex::allow_remote_control(plx_media::route::remote_control().is_on());
    let keys = plx_plex::plex::take_remote_keys();
    if keys.iter().any(|key| matches!(key.as_str(), "play" | "pause" | "playpause" | "end" | "rew" | "ff")) {
        super::idle_art::uncover(app, super::clock::now());
    }
    toks.extend(keys);
}

/// What another device's remote asks that no key does (`run.rs`'s `ingress_token`): the tokens
/// `end`, `seek:<ms>`, `next`, `prev`, `audio:<stream id>` and `sub:<stream id>` (`plx_jellyfin::remote`),
/// as the Companion's playback commands, which the Companion's own executor performs with its
/// guards (a seated player, never a live channel) and the same seek, queue steps and track commit.
/// `end` is the exception: it ends whatever is playing or starting, as the Companion's stop does.
pub(crate) fn remote_playback(token: &str) -> Option<super::companion::PlaybackCommand> {
    use super::companion::PlaybackCommand::{SeekTo, SetStreams, SkipNext, SkipPrevious, Stop};
    let (kind, arg) = token.split_once(':').unwrap_or((token, ""));
    let id = || arg.parse().ok();
    Some(match kind {
        "end" => Stop,
        "seek" => SeekTo { offset_ms: id()? },
        "next" => SkipNext,
        "prev" => SkipPrevious,
        "audio" => SetStreams { audio_stream_id: Some(id()?), subtitle_stream_id: None },
        "sub" => SetStreams { audio_stream_id: None, subtitle_stream_id: Some(id()?) },
        _ => return None,
    })
}

/// Whether the Plex Companion may run (`run.rs`'s `companion_policy`). It speaks for a Plex
/// server, so a server behind another backend has none; that backend's own remote follows the
/// same setting (`remote_keys`).
pub(crate) fn plex_companion() -> bool {
    !plx_plex::plex::alt_installed()
}

/// A favourite or a playlist edit the server just took (`run.rs`'s `playback_tick`): Home's
/// Favorites, collection and Playlists shelves are the server's listings, so they are re-read rather than edited
/// (`plx_plex::plex::take_favorite_landed`).
pub(crate) fn refetch_after_favourite(app: &mut super::App) {
    if plx_plex::plex::take_favorite_landed() {
        super::bridge::execute_endpoint_outcomes(
            &mut app.pages,
            app.runtime.bridge(&mut app.bridge).hubs_run(plx_data::stores::hubs::HubsCmd::RefetchHubs).endpoints,
        );
        plx_base::eventlog::log("home: hubs refresh queued after a favourite or playlist changed");
    }
}

/// **FinNative's item-menu actions** (`input.rs`'s `apply_item_action`, its one `Action::Fin` arm): the
/// favourite write, the playlists' picker (presented as a compact surface over the page, once) and the
/// *Edit Playlist* page (pushed).
pub(crate) fn item_action(
    fin: plx_screens::item_menu::finnative::FinAction, pages: &mut Dispatcher<AppHost>, bridge: &mut super::bridge::Bridge,
) {
    use plx_screens::item_menu::finnative::FinAction;
    use plx_screens::playlists::{EditArg, FinArg, PickerArg};
    match fin {
        FinAction::Favorite(rk) => plx_plex::plex::set_favorite_mark(&rk, true),
        FinAction::Unfavorite(rk) => {
            plx_plex::plex::set_favorite_mark(&rk, false);
            bridge.favorite_removed(&rk, super::bridge::Bridge::watchlist_page_on_top(pages));
        }
        // a second press while the first picker is opening would stack two: it is presented once
        FinAction::AddToPlaylist { rk, at: Some(at) } => super::bridge::present_once(
            pages,
            AppArg::Fin(FinArg::AddTo(PickerArg { rk, at })),
            plx_ui::containers::modal::Style::Compact,
        ),
        // a row that was never committed through its menu has nothing to grow out of
        FinAction::AddToPlaylist { at: None, .. } => {
            plx_base::eventlog::log("playlists: Add to Playlist with no opener — not opened");
        }
        FinAction::EditPlaylist { rk, title } => {
            super::bridge::nav_push(pages, AppArg::Fin(FinArg::Edit(EditArg { playlist: rk, title })));
        }
    }
}

/// The account sheet's *Sign out* (`run.rs`'s `execute_loop_command`). Signing out ends the
/// seated user's session alone; the others stay saved and *Change profile* opens on them. The
/// last user is a full sign-out.
pub(crate) fn sign_out(pages: &mut Dispatcher<AppHost>) {
    let others = plx_plex::plex::session::peek().others_saved();
    // The last user's sign-out ends its session where the credentials are revoked
    // (`SessionAdapter::begin_erase`); the others stay saved, so it ends here.
    if others {
        plx_plex::plex::end_session();
    }
    super::bridge::execute_session_command(pages, plx_session::auth::SessionCmd::SignOutUser);
    if others {
        super::bridge::switch_profile(pages);
    } else {
        super::bridge::nav_root(pages, AppArg::Login);
    }
}

/// Whether the strip's Watchlist slot is the Favorites tab (`finnative/favorites/`), under a heart:
/// where there is no plex.tv list.
pub(crate) fn favorites_tab() -> bool {
    plx_plex::plex::alt_installed()
}

/// The account chip's live name and avatar (`chrome.rs`'s `ChromeSnapshot`). An alternative
/// backend names who is signed in, and its answer is the live one: the published profile keeps
/// the name and avatar as of the switch, so a change the server announced later
/// (`plx_plex::plex::signed_in_generation` moved) shows only from here.
pub(crate) fn live_account(account: &mut plx_plex::plex::session::Account, thumb: &mut String) {
    if let Some((name, avatar)) = plx_plex::plex::signed_in_user() {
        account.name = Some(name);
        *thumb = avatar;
    }
}

/// Watch Party's requests while it runs on SyncPlay (`watch_party_ui.rs`'s
/// `execute_watch_party_request`): `true` when the group took the request, so the relay's path does
/// not run. A new group is named after the seated profile.
pub(crate) fn syncplay_request(bridge: &mut super::bridge::Bridge<'_>, request: &plx_appkit::watch_party::WatchPartyReq, now: u32) -> bool {
    let name = bridge.seated_profile_title().and_then(super::watch_party_ui::party_name);
    let Some(group) = bridge.watch_party.group.as_mut() else { return false };
    group.request(now, request.clone(), name);
    true
}

/// The group's new title opens by itself (`run.rs`'s `clock_and_press`, after the Watch Party's
/// pump), through the Watch row's own request, once per title.
pub(crate) fn syncplay_launch(app: &mut super::App) {
    if app.runtime.watch_party.driver.group.as_mut().is_some_and(syncplay::SyncPlay::take_launch) {
        use plx_machine::machine::{Fx, MachineId};
        app.pages.emit(MachineId::Nav, Fx::App(plx_screens::registry::AppFx::Loop(plx_screens::registry::LoopReq::WatchWithRoom)));
    }
}

#[cfg(test)]
mod tests {
    use super::super::companion::PlaybackCommand::{SeekTo, SetStreams, SkipNext, SkipPrevious, Stop};
    use super::remote_playback;

    #[test]
    fn a_remote_asks_in_the_companions_playback_commands() {
        assert_eq!(remote_playback("end"), Some(Stop));
        assert_eq!(remote_playback("seek:90000"), Some(SeekTo { offset_ms: 90_000 }));
        assert_eq!(remote_playback("next"), Some(SkipNext));
        assert_eq!(remote_playback("prev"), Some(SkipPrevious));
        assert_eq!(remote_playback("audio:4"), Some(SetStreams { audio_stream_id: Some(4), subtitle_stream_id: None }));
        assert_eq!(remote_playback("sub:0"), Some(SetStreams { audio_stream_id: None, subtitle_stream_id: Some(0) }));
        for not in ["seek:x", "audio:", "pause", "ok", "txt:next"] {
            assert_eq!(remote_playback(not), None, "{not}");
        }
    }
}

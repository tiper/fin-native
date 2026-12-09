//! FinNative's differences in the application loop and the bridge, kept out of `run.rs`,
//! `bridge.rs`, `chrome.rs` and `boot.rs` so those files carry one call per difference.
//!
//! Each item says which upstream site calls it. Nothing here starts work of its own: every
//! function runs on the call site's thread, inside the step that called it, exactly as the code
//! did when it sat at that site. The exception is [`scrub_thumbs`], the HUD's scrubbing pictures,
//! which starts its own worker as the art cache's source does.

use plx_screens::registry::AppArg;
use plx_ui::dispatch::Dispatcher;

use super::bridge::AppHost;

mod scrub_thumbs;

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
pub(crate) fn remote_keys(toks: &mut Vec<String>) {
    plx_plex::plex::allow_remote_control(plx_media::route::remote_control().is_on());
    toks.extend(plx_plex::plex::take_remote_keys());
}

/// Whether the Plex Companion may run (`run.rs`'s `companion_policy`). It speaks for a Plex
/// server, so a server behind another backend has none; that backend's own remote follows the
/// same setting (`remote_keys`).
pub(crate) fn plex_companion() -> bool {
    !plx_plex::plex::alt_installed()
}

/// A favourite the server just took or dropped, or a playlist edit it took (`run.rs`'s
/// `playback_tick`): Home's Favorites and Playlists shelves are the server's listings, so they are
/// re-read rather than edited (`plx_plex::plex::take_favorite_landed`, `Playlists::take_changed`). Both
/// are taken every call, so one landing never waits behind the other.
pub(crate) fn refetch_after_favourite(app: &mut super::App) {
    let favourite = plx_plex::plex::take_favorite_landed();
    let playlist = plx_plex::plex::playlists().is_some_and(|p| p.take_changed());
    if favourite || playlist {
        super::bridge::execute_endpoint_outcomes(
            &mut app.pages,
            app.runtime.bridge(&mut app.bridge).hubs_run(plx_data::stores::hubs::HubsCmd::RefetchHubs).endpoints,
        );
        plx_base::eventlog::log(if favourite {
            "home: hubs refresh queued after a favourite changed"
        } else {
            "home: hubs refresh queued after a playlist changed"
        });
    }
}

/// **FinNative's item-menu actions** (`input.rs`'s `apply_item_action`, its one `Action::Fin` arm): the
/// favourite write, the playlists' picker (presented as a compact surface over the page, once) and the
/// *Edit Playlist* page (pushed).
pub(crate) fn item_action(fin: plx_screens::item_menu::finnative::FinAction, pages: &mut Dispatcher<AppHost>) {
    use plx_screens::item_menu::finnative::FinAction;
    use plx_screens::playlists::{At, EditArg, FinArg, PickerArg};
    if let Some((rk, on)) = fin.favorite_write() {
        plx_plex::plex::set_favorite_mark(rk, on);
        return;
    }
    match fin {
        FinAction::AddToPlaylist { rk, at: Some(at) } => {
            let at = At { anchor: at.anchor, host: at.host, focus: at.focus, hero: at.hero };
            open_picker(pages, PickerArg { rk, at });
        }
        // a row that was never committed through its menu has nothing to grow out of
        FinAction::AddToPlaylist { at: None, .. } => {
            plx_base::eventlog::log("playlists: Add to Playlist with no opener — not opened");
        }
        FinAction::EditPlaylist { rk, title } => {
            super::bridge::nav_push(pages, AppArg::Fin(FinArg::Edit(EditArg { playlist: rk, title })));
        }
        FinAction::Favorite(_) | FinAction::Unfavorite(_) => {}
    }
}

/// Present the *Add to Playlist* picker, compact, unless one is already up (a second press while the
/// first is opening would stack two).
fn open_picker(d: &mut Dispatcher<AppHost>, arg: plx_screens::playlists::PickerArg) {
    use plx_screens::playlists::FinArg;
    use plx_ui::containers::modal::{Phase, Style};
    let up = d.nav.modals.surfaces.iter().any(|s| matches!(s.entry.arg, AppArg::Fin(FinArg::AddTo(_))) && s.phase != Phase::Hidden);
    if up {
        return;
    }
    d.nav.next_style = Style::Compact;
    d.request(plx_machine::machine::MachineId::Nav, plx_machine::machine::NavOp::Present(AppArg::Fin(FinArg::AddTo(arg))));
}

/// The account sheet's *Sign out* (`run.rs`'s `execute_loop_command`). Signing out ends the
/// seated user's session alone; the others stay saved and *Change profile* opens on them. The
/// last user is a full sign-out.
pub(crate) fn sign_out(pages: &mut Dispatcher<AppHost>) {
    let others = plx_plex::plex::session::peek().others_saved();
    super::bridge::execute_session_command(pages, plx_session::auth::SessionCmd::SignOutUser);
    if others {
        super::bridge::switch_profile(pages);
    } else {
        super::bridge::nav_root(pages, AppArg::Login);
    }
}

/// Whether the top strip offers the Watchlist (`chrome.rs`'s `strip_keys`). The Watchlist is a
/// plex.tv list, so a server behind another backend has none.
pub(crate) fn watchlist_tab() -> bool {
    !plx_plex::plex::alt_installed()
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

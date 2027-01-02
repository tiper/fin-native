#![deny(clippy::wildcard_enum_match_arm)]

use super::bridge::Bridge;
use plx_appkit::watch_party::WatchPartyReq;
use plx_owp::message::Control;
use plx_owp::party::Request;
use plx_plex::plex::session::{Session, UserRef};

pub(crate) const NOTICE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Relay {
    At(String),
    Public,
    Refused,
}

pub(crate) fn relay_for(developer_build: bool, trigger: Option<&str>, own: Option<&str>, notice_accepted: bool) -> Relay {
    if let Some(base) = trigger.filter(|base| !base.is_empty()) {
        return Relay::At(base.to_owned());
    }
    if let Some(own) = own {
        return plx_data::web_address::base(own).map_or(Relay::Refused, |address| Relay::At(address.into_parts().0));
    }
    if developer_build || !notice_accepted {
        return Relay::Refused;
    }
    Relay::Public
}

pub(crate) fn party_name(raw: &str) -> Option<String> {
    let folded = super::watch_party_media::descriptor_text(raw)?;
    let cut: String = folded.chars().take(plx_owp::text::MAX_NAME_LENGTH).collect();
    let cut = cut.trim_end();
    (!cut.is_empty()).then(|| cut.to_owned())
}

pub(crate) fn seat_name(session: &Session, active: Option<&UserRef>) -> Option<String> {
    let account = session.account(active);
    account
        .name
        .as_deref()
        .and_then(party_name)
        .or_else(|| account.signed_in.then(|| plx_plex::plex::identity::PRODUCT.to_owned()))
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    Open(Request),
    Room(Request),
    Notice,
    Relay(Option<String>),
}

pub(crate) fn step_of(request: WatchPartyReq) -> Step {
    match request {
        WatchPartyReq::Create => Step::Open(Request::Create),
        WatchPartyReq::Join { code } => Step::Open(Request::Join { code, create: false }),
        WatchPartyReq::Leave => Step::Room(Request::Leave),
        WatchPartyReq::End => Step::Room(Request::End),
        WatchPartyReq::EveryoneControls(everyone) => {
            Step::Room(Request::SetControl { mode: if everyone { Control::Everyone } else { Control::Host } })
        }
        WatchPartyReq::Lock(locked) => Step::Room(Request::Lock { locked }),
        WatchPartyReq::MakeHost { peer } => Step::Room(Request::TransferHost { peer_id: peer }),
        WatchPartyReq::AcceptMismatch => Step::Room(Request::AcceptMismatch),
        WatchPartyReq::DeclineMismatch => Step::Room(Request::DeclineMismatch),
        WatchPartyReq::SearchAgain => Step::Room(Request::ResolveAgain),
        WatchPartyReq::AcceptNotice => Step::Notice,
        WatchPartyReq::UseRelay { base } => Step::Relay(base),
        WatchPartyReq::Rejoin { code } => {
            Step::Open(Request::Join { code: plx_owp::code::normalize(&code).unwrap_or(code), create: true })
        }
    }
}

#[cfg(feature = "devtriggers")]
fn relay_trigger() -> Option<String> {
    plx_base::devtrig::read("owprelay")
}

#[cfg(not(feature = "devtriggers"))]
fn relay_trigger() -> Option<String> {
    None
}

impl Bridge<'_> {
    pub(crate) fn execute_watch_party_request(&mut self, request: WatchPartyReq, now: u32) {
        if super::finnative::syncplay_request(self, &request, now) { return; }
        let asked = request.asked();
        let request = match step_of(request) {
            Step::Room(request) => return self.watch_party.ask(now, asked, request),
            Step::Notice => return self.accept_watch_party_notice(),
            Step::Relay(base) => return self.use_watch_party_relay(base),
            Step::Open(request) => request,
        };
        let Some(name) = self.seated_name() else { return self.watch_party.refuse(asked, "no_name") };
        let own = self.watch_party_relay();
        match relay_for(cfg!(feature = "devtriggers"), relay_trigger().as_deref(), own.as_deref(), self.watch_party_notice_accepted()) {
            Relay::At(base) => self.watch_party.open(now, &name, Some(&base), asked, request),
            Relay::Public => self.watch_party.open(now, &name, None, asked, request),
            Relay::Refused => self.watch_party.refuse(asked, "no_relay"),
        }
    }
}

pub(crate) fn watch_with_room(
    pages: &mut plx_ui::dispatch::Dispatcher<super::bridge::AppHost>,
    bridge: &mut Bridge<'_>,
    resources: &mut super::content::CommandResources<'_>,
    now: u32,
) {
    let Some(launch) = bridge.watch_party_launch(now) else {
        plx_base::eventlog::log("watchparty: watch refused: no copy is chosen");
        return;
    };
    let Some(sid) = plx_plex::plex::id_of_machine(&launch.machine) else {
        plx_base::eventlog::log("watchparty: watch refused: the chosen copy's server is not in this profile");
        return;
    };
    super::bridge::dismiss_surfaces(pages);
    let replacing = super::bridge::player(pages).is_some();
    if replacing {
        super::playback::exit_player(resources.player, &mut resources.adapters.player, resources.repause_at, resources.refresh_hubs, pages);
    }
    bridge.metadata_run(plx_data::stores::metadata::MetadataCmd::RequestDetail { sid, rk: launch.rating_key.clone() });
    let version = Some(plx_plex::plex::MediaId(launch.version));
    let wait = super::input::MenuPlayAwait::for_external_launch(sid, launch.rating_key, false, launch.resume_ns, None, true, now)
        .with_version(version);
    *resources.menu_play_await = Some(if replacing { wait.outlasting_player() } else { wait });
    plx_base::eventlog::log(&format!(
        "watchparty: watch opens the chosen copy{}{}",
        if replacing { " in place of the playing one" } else { "" },
        if launch.resume_ns.is_some() { " at the room position" } else { "" }
    ));
}

pub(crate) fn pump(app: &mut super::App, now: u32) {
    let in_player = super::bridge::player(&app.pages).is_some();
    let room_shown = app.runtime.bridge(&mut app.bridge).bar_room(&app.pages);
    let following = app.runtime.bridge(&mut app.bridge).watch_party_pump(now, &mut app.player.session, &mut app.adapters.player, in_player);
    if app.runtime.bridge(&mut app.bridge).bar_room(&app.pages) != room_shown {
        app.note_presentation_damage(plx_machine::present::Provenance::Lifecycle);
    }
    follow_room(app, following, now);
}

fn follow_room(app: &mut super::App, following: Vec<super::watch_party_follow::FollowEffect>, now: u32) {
    for effect in following {
        let super::App {
            runtime, bridge, pages, player, adapters, menu_play_await, repause_at, refresh_hubs, ptr, rec, boot_initial,
            theme_music, ..
        } = &mut *app;
        match effect {
            super::watch_party_follow::FollowEffect::Open => {
                let mut resources = super::content::CommandResources {
                    player,
                    adapters,
                    menu_play_await,
                    playback: &mut super::playback::LivePlaybackResources,
                    repause_at,
                    refresh_hubs,
                    ptr,
                    rec,
                    boot_initial,
                    theme_music,
                };
                watch_with_room(pages, &mut runtime.bridge(bridge), &mut resources, now);
            }
            super::watch_party_follow::FollowEffect::Exit => {
                plx_base::eventlog::log("watchparty: the room cleared its media; the player on its copy closes");
                super::playback::exit_player(player, &mut adapters.player, repause_at, refresh_hubs, pages);
            }
        }
    }
}

#[cfg(test)]
#[path = "watch_party_ui_tests.rs"]
mod tests;

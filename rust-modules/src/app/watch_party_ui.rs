#![deny(clippy::wildcard_enum_match_arm)]

use super::bridge::Bridge;
use plx_appkit::watch_party::WatchPartyReq;
use plx_owp::message::Control;
use plx_owp::party::Request;

pub(crate) const NOTICE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Relay {
    Local(String),
    Public,
    Refused,
}

pub(crate) fn relay_for(developer_build: bool, trigger: Option<&str>, notice_accepted: bool) -> Relay {
    if let Some(base) = trigger.filter(|base| !base.is_empty()) {
        return Relay::Local(base.to_owned());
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

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    Open(Request),
    Room(Request),
    Notice,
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
        WatchPartyReq::SearchAgain | WatchPartyReq::ListRooms => Step::Room(Request::ResolveAgain),
        WatchPartyReq::AcceptNotice => Step::Notice,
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
            Step::Open(request) => request,
        };
        let name = self.seated_profile_title().and_then(party_name);
        let Some(name) = name else { return self.watch_party.refuse(asked, "no_name") };
        match relay_for(cfg!(feature = "devtriggers"), relay_trigger().as_deref(), self.watch_party_notice_accepted()) {
            Relay::Local(base) => self.watch_party.open(now, &name, Some(&base), asked, request),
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

#[cfg(test)]
#[path = "watch_party_ui_tests.rs"]
mod tests;

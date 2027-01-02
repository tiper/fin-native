use super::*;
use crate::app::adapters::watch_party::{Arrival, WatchPartyAdapter};
use crate::app::watch_party::WatchParty;
use plx_appkit::watch_party::{Asked, Failure, Refusal};
use plx_owp::party::NetEvent;

#[test]
fn a_relay_trigger_wins_and_the_public_relays_need_a_shipping_build_and_the_notice() {
    let local = Relay::At("http://192.0.2.1:8080".to_owned());
    assert_eq!(relay_for(true, Some("http://192.0.2.1:8080"), None, false), local);
    assert_eq!(relay_for(false, Some("http://192.0.2.1:8080"), None, true), local);
    assert_eq!(relay_for(false, Some("http://192.0.2.1:8080"), Some("https://relay.example.com"), true), local);
    assert_eq!(relay_for(true, Some(""), None, true), Relay::Refused);
    assert_eq!(relay_for(true, None, None, true), Relay::Refused);
    assert_eq!(relay_for(false, None, None, false), Relay::Refused);
    assert_eq!(relay_for(false, None, None, true), Relay::Public);
}

#[test]
fn an_own_relay_is_used_in_every_build_without_the_notice_and_never_gives_way_to_the_public_ones() {
    for developer_build in [true, false] {
        for notice_accepted in [true, false] {
            let picked = |own: &str| relay_for(developer_build, None, Some(own), notice_accepted);
            assert_eq!(picked("https://relay.example.com/"), Relay::At("https://relay.example.com".to_owned()));
            for broken in ["", "relay.example.com", "http://relay.example.com", "https://relay.example.com?x"] {
                assert_eq!(picked(broken), Relay::Refused, "{broken:?}");
            }
        }
    }
}

#[test]
fn every_address_the_page_accepts_is_one_the_session_opens() {
    for typed in [
        "https://relay.example.com",
        "HTTPS://Relay.Example.com:8443/owp//",
        "https://[2001:db8::1]:8443",
        "https://192.0.2.1",
        "http://192.168.1.20:8080",
        "http://10.0.0.2",
    ] {
        let base = plx_data::web_address::base(typed).unwrap_or_else(|why| panic!("{typed:?}: {why:?}"));
        assert!(plx_owp::party::Relays::at(base.url()).is_ok(), "{typed:?} reads as {:?}", base.url());
    }
}

#[test]
fn the_name_is_the_profile_s_folded_and_cut_to_the_protocol_s_length() {
    assert_eq!(party_name("Sam").as_deref(), Some("Sam"));
    assert_eq!(party_name("  Anna \t Maria\n").as_deref(), Some("Anna Maria"));
    assert_eq!(party_name("Ben\u{200f}\u{7}").as_deref(), Some("Ben"));
    let long = "Bartholomew Montgomery-Fitzwilliam the Third";
    let cut = party_name(long).expect("a long name is cut, not refused");
    assert_eq!(cut, "Bartholomew Montgomery-Fitzwilli");
    assert_eq!(cut.chars().count(), plx_owp::text::MAX_NAME_LENGTH);
    assert_eq!(party_name("Aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa Bbb").as_deref(), Some("Aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    assert_eq!(party_name(" \u{200e} "), None);
    assert_eq!(party_name(""), None);
}

#[test]
fn each_request_becomes_its_party_call() {
    use plx_owp::message::Control;
    assert_eq!(step_of(WatchPartyReq::Create), Step::Open(Request::Create));
    assert_eq!(
        step_of(WatchPartyReq::Join { code: "K7MQ2X".to_owned() }),
        Step::Open(Request::Join { code: "K7MQ2X".to_owned(), create: false })
    );
    assert_eq!(
        step_of(WatchPartyReq::Rejoin { code: "K7M-Q2X".to_owned() }),
        Step::Open(Request::Join { code: "K7MQ2X".to_owned(), create: true }),
        "a rejoin opens the shown code again, made if it is gone"
    );
    assert_eq!(step_of(WatchPartyReq::Leave), Step::Room(Request::Leave));
    assert_eq!(step_of(WatchPartyReq::End), Step::Room(Request::End));
    assert_eq!(step_of(WatchPartyReq::EveryoneControls(true)), Step::Room(Request::SetControl { mode: Control::Everyone }));
    assert_eq!(step_of(WatchPartyReq::EveryoneControls(false)), Step::Room(Request::SetControl { mode: Control::Host }));
    assert_eq!(step_of(WatchPartyReq::Lock(true)), Step::Room(Request::Lock { locked: true }));
    assert_eq!(step_of(WatchPartyReq::Lock(false)), Step::Room(Request::Lock { locked: false }));
    assert_eq!(
        step_of(WatchPartyReq::MakeHost { peer: "ben".to_owned() }),
        Step::Room(Request::TransferHost { peer_id: "ben".to_owned() })
    );
    assert_eq!(step_of(WatchPartyReq::AcceptMismatch), Step::Room(Request::AcceptMismatch));
    assert_eq!(step_of(WatchPartyReq::DeclineMismatch), Step::Room(Request::DeclineMismatch));
    assert_eq!(step_of(WatchPartyReq::SearchAgain), Step::Room(Request::ResolveAgain));
    assert_eq!(step_of(WatchPartyReq::AcceptNotice), Step::Notice);
    let base = Some("https://relay.example.com".to_owned());
    assert_eq!(step_of(WatchPartyReq::UseRelay { base: base.clone() }), Step::Relay(base));
}

#[test]
fn a_refused_join_shows_on_the_view_until_the_next_request() {
    let mut party = WatchParty::new(WatchPartyAdapter::fixture());
    party.open(1000, "Ann", Some("http://relay.test"), Asked::Join, Request::Join { code: "K7MQ2X".to_owned(), create: false });
    let key = party.adapter_mut().fixture_mut().opened.last().expect("a join opens a connection").0;
    party.adapter_mut().fixture_mut().arrive(Arrival::Net { key, event: NetEvent::Opened });
    party.pump(1000);
    let refused = r#"{"type":"error","code":"room_not_found","message":"no such room","re":"join"}"#.to_owned();
    party.adapter_mut().fixture_mut().arrive(Arrival::Net { key, event: NetEvent::Text(refused) });
    party.pump(1000);
    assert_eq!(party.view(1000).failure, None, "the outcome counts once the feed has drained it");
    party.drain_feed();
    assert_eq!(party.view(1000).failure, Some(Failure { asked: Asked::Join, refusal: Refusal::NotFound }));
    party.ask(1000, Asked::Leave, Request::Leave);
    assert_eq!(party.view(1000).failure, None);
}

#[test]
fn a_second_party_before_the_first_has_closed_is_refused_as_busy() {
    let mut party = WatchParty::new(WatchPartyAdapter::fixture());
    party.open(1000, "Ann", Some("http://relay.test"), Asked::Create, Request::Create);
    party.open(1000, "Ann", Some("http://relay.test"), Asked::Create, Request::Create);
    assert_eq!(party.view(1000).failure, Some(Failure { asked: Asked::Create, refusal: Refusal::Busy }));
}

#[test]
fn without_a_seated_profile_or_a_party_a_request_is_refused_on_the_view() {
    let _serial = plx_base::testlock::serial();
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    *bridge.watch_party = WatchParty::new(WatchPartyAdapter::fixture());
    plx_base::devtrig::with_private_triggers(|| {
        plx_base::devtrig::write_test_file("owprelay", "http://relay.test");
        bridge.execute_watch_party_request(WatchPartyReq::Create, 1000);
    });
    assert_eq!(bridge.watch_party.view(1000).failure, Some(Failure { asked: Asked::Create, refusal: Refusal::Other }));
    assert!(!bridge.watch_party.started(), "no party starts without a name, even on a local relay");
    bridge.execute_watch_party_request(WatchPartyReq::Lock(true), 1000);
    assert_eq!(bridge.watch_party.view(1000).failure, Some(Failure { asked: Asked::Lock, refusal: Refusal::Other }));
}

#[test]
fn the_screens_code_letters_are_the_protocols() {
    assert_eq!(plx_appkit::watch_party::CODE_LETTERS, plx_owp::code::CODE_ALPHABET);
    assert_eq!(plx_appkit::watch_party::CODE_LENGTH, plx_owp::code::CODE_LENGTH);
}

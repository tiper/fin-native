use super::*;
use plx_appkit::watch_party::{Person, Status};

fn person(name: &str, host: bool, you: bool, status: Option<Status>) -> Person {
    Person { peer: name.to_lowercase(), name: name.to_owned(), you, host, status }
}

fn in_room(host: bool) -> PartyView {
    PartyView {
        phase: Phase::Room,
        code: "K7M-Q2X".to_owned(),
        host,
        people: vec![
            person("Sam", host, true, Some(Status::Playing)),
            person("Anna", !host, false, Some(Status::Playing)),
            person("Ben", false, false, Some(Status::Joining)),
        ],
        ..PartyView::default()
    }
}

fn focusable(form: &RoomForm) -> Vec<RoomRow> {
    [RoomRow::Create, RoomRow::Person(0), RoomRow::Person(1), RoomRow::Person(2), RoomRow::Control, RoomRow::Lock, RoomRow::Leave, RoomRow::End]
        .into_iter()
        .filter(|id| form.contains(id))
        .collect()
}

#[test]
fn outside_a_room_the_panel_offers_create_and_nothing_while_it_connects() {
    assert_eq!(focusable(&panel_form(&PartyView::default())), [RoomRow::Create]);
    assert_eq!(focusable(&panel_form(&PartyView { phase: Phase::Connecting, ..PartyView::default() })), []);
}

#[test]
fn a_guest_sees_the_room_and_can_only_leave() {
    assert_eq!(focusable(&panel_form(&in_room(false))), [RoomRow::Leave]);
}

#[test]
fn the_host_makes_host_switches_and_ends_and_never_on_itself_or_a_joining_person() {
    assert_eq!(focusable(&panel_form(&in_room(true))), [RoomRow::Person(1), RoomRow::Control, RoomRow::Lock, RoomRow::End]);
}

#[test]
fn each_row_is_its_request_and_the_confirmations_go_to_the_player() {
    let host = in_room(true);
    assert_eq!(press_of(RoomAct::Create, &PartyView::default()), Some(Press::Room(WatchPartyReq::Create)));
    assert_eq!(press_of(RoomAct::Create, &PartyView { notice_due: true, ..PartyView::default() }), Some(Press::Ask(RoomAsk::Notice)));
    assert_eq!(press_of(RoomAct::Person(1), &host), Some(Press::Ask(RoomAsk::MakeHost { peer: "anna".to_owned(), name: "Anna".to_owned() })));
    assert_eq!(press_of(RoomAct::Person(0), &host), None, "not on itself");
    assert_eq!(press_of(RoomAct::Person(2), &host), None, "not on a joining person");
    assert_eq!(press_of(RoomAct::Person(9), &host), None);
    assert_eq!(press_of(RoomAct::Control, &host), Some(Press::Room(WatchPartyReq::EveryoneControls(true))));
    assert_eq!(press_of(RoomAct::Lock, &PartyView { locked: true, ..host.clone() }), Some(Press::Room(WatchPartyReq::Lock(false))));
    assert_eq!(press_of(RoomAct::Leave, &host), Some(Press::Room(WatchPartyReq::Leave)));
    assert_eq!(press_of(RoomAct::End, &host), Some(Press::Room(WatchPartyReq::End)));
}

#[test]
fn every_row_has_a_name_of_its_own() {
    let names: Vec<String> = [RoomRow::Create, RoomRow::Person(3), RoomRow::Control, RoomRow::Lock, RoomRow::Leave, RoomRow::End]
        .iter()
        .map(|row| format!("{:?}", row.a11y_path()))
        .collect();
    let mut unique = names.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), names.len(), "{names:?}");
}

#[test]
fn the_panel_heads_with_the_code_and_says_the_link_only_once_it_is_lost() {
    let mut table = plx_ui::form::FormTable::page(plx_ui::table_screen::BAND_BASE);
    table.set(panel_form(&in_room(true)), None);
    let head = &table.table.sections[0];
    assert_eq!((head.header.as_str(), head.accessory.as_str()), (msg::watch_party_title(), "K7M-Q2X"));
    assert!(head.rows.is_empty(), "nothing under the head while the room is connected");
    table.set(panel_form(&PartyView { phase: Phase::Reconnecting, ..in_room(false) }), None);
    let head = &table.table.sections[0];
    assert_eq!(head.accessory, "K7M-Q2X");
    assert_eq!(head.rows.iter().map(|row| (row.label.as_str(), row.is_note())).collect::<Vec<_>>(), [(msg::watch_party_reconnecting(), true)]);
}

#[test]
fn end_room_sits_under_a_rule_and_carries_a_cross() {
    let mut table = plx_ui::form::FormTable::page(plx_ui::table_screen::BAND_BASE);
    table.set(panel_form(&in_room(true)), None);
    let rows: Vec<&Row> = table.table.sections.iter().flat_map(|section| section.rows.iter()).collect();
    let end = table.index_of(&RoomRow::End).expect("the host ends the room");
    assert!(rows[end - 1].sep && rows[end - 1].label.is_empty(), "a rule between the switches and End room");
    assert_eq!(rows[end].licon, Some(plx_ui::icons::Icon::Close));
    assert!(rows[end].danger);
}

#[test]
fn the_host_carries_a_star_in_the_icon_column() {
    let mut table = plx_ui::form::FormTable::page(plx_ui::table_screen::BAND_BASE);
    table.set(panel_form(&in_room(false)), None);
    let rows: Vec<&Row> = table.table.sections.iter().flat_map(|section| section.rows.iter()).collect();
    let icon_of = |label: &str| rows.iter().find(|row| row.label == label).map(|row| row.licon);
    assert_eq!(icon_of("Anna"), Some(Some(plx_ui::icons::Icon::Star)));
    assert_eq!(icon_of(&msg::watch_party_you("Sam")), Some(None));
    assert!(rows.iter().all(|row| row.badges.is_empty()), "no row carries a badge");
}

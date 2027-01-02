use super::*;
use plx_appkit::watch_party::Refusal;
use plx_machine::machine::{FocusRead, InstanceId, MachineId, PressRead, Stamped, Tick};
use plx_machine::present::Present;
use plx_ui::fixture::FixtureMeasure;

fn movie_night() -> Room {
    Room { id: "g1".into(), name: "Movie night".into(), people: 2 }
}

fn two_rooms() -> Rooms {
    Rooms::Ready(vec![movie_night(), Room { id: "g2".into(), name: "Kids".into(), people: 1 }].into())
}

/// The view outside a room, with the server's rooms read.
fn listed() -> PartyView {
    PartyView { rooms: Some(two_rooms()), ..PartyView::default() }
}

fn cx_of(view: PartyView) -> Cx<'static, InnerHost> {
    static MEASURE: FixtureMeasure = FixtureMeasure;
    let mut inputs = crate::registry::publication_fixture().clone();
    inputs.watch_party = std::sync::Arc::new(view);
    let inputs: &'static crate::registry::ScreenInputs = Box::leak(Box::new(inputs));
    Cx {
        views: crate::registry::InnerViews::new(plx_data::stores::browse::DirectoryView::empty_for_test(), inputs),
        tick: Tick::default(),
        measure: &MEASURE,
        press: PressRead::default(),
        modal: Default::default(),
        page_image: Default::default(),
        hold_hint: Default::default(),
        focus: FocusRead::default(),
        owner: plx_machine::machine::InputOwner::Entry(EntryId(0)),
    }
}

fn step(page: &mut RoomsPage, ev: ScreenEvent<InnerHost>, view: PartyView) -> Vec<Stamped<InnerHost>> {
    let cx = cx_of(view);
    let mut out = Vec::new();
    let mut present = Present::new();
    let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
    page.step(&ev, &cx, &mut fx);
    out
}

fn tick(page: &mut RoomsPage, view: PartyView) -> Vec<Stamped<InnerHost>> {
    step(page, ScreenEvent::Tick(Tick { ms: 16, dt_us: 16_000 }), view)
}

fn asks_for_rooms(out: &[Stamped<InnerHost>]) -> usize {
    out.iter().filter(|stamped| matches!(stamped.fx, Fx::App(AppFx::WatchParty(WatchPartyReq::SearchAgain)))).count()
}

fn joins(out: &[Stamped<InnerHost>]) -> Vec<String> {
    out.iter()
        .filter_map(|stamped| match &stamped.fx {
            Fx::App(AppFx::WatchParty(WatchPartyReq::Join { code })) => Some(code.clone()),
            _ => None,
        })
        .collect()
}

fn pops(out: &[Stamped<InnerHost>]) -> usize {
    out.iter().filter(|stamped| matches!(stamped.fx, Fx::Nav(NavOp::Pop))).count()
}

fn rows(form: Form<RoomRow, String, SettingsPage>) -> Vec<(RoomRow, String)> {
    let mut table = FormTable::page(BAND);
    table.set(form, None);
    (0..).map_while(|index| table.binding_at(index).map(|binding| (binding.id, binding.action.clone()))).collect()
}

#[test]
fn each_room_is_a_row_that_joins_it_by_its_id() {
    assert_eq!(rows(rooms_form(&two_rooms(), None)), [(RoomRow::Room(0), "g1".to_owned()), (RoomRow::Room(1), "g2".to_owned())]);
}

#[test]
fn a_list_not_read_yet_failed_or_empty_says_so_on_a_row_that_does_nothing() {
    for rooms in [Rooms::Loading, Rooms::Failed, Rooms::Ready(Vec::new().into())] {
        assert_eq!(rows(rooms_form(&rooms, None)), [(RoomRow::Status, String::new())], "{rooms:?}");
    }
    let mut page = RoomsPage::new(EntryId(0));
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Status.key().0), PartyView::default());
    assert!(joins(&out).is_empty());
}

#[test]
fn the_page_asks_for_the_rooms_when_it_opens_and_again_while_it_stays_open() {
    let mut page = RoomsPage::new(EntryId(0));
    let at = |ms| ScreenEvent::Tick(Tick { ms, dt_us: 16_000 });
    assert_eq!(asks_for_rooms(&step(&mut page, at(1000), PartyView::default())), 1, "on its first frame");
    assert_eq!(asks_for_rooms(&step(&mut page, at(1016), listed())), 0);
    assert_eq!(page.rooms(), 2, "draws what the view holds");
    assert_eq!(asks_for_rooms(&step(&mut page, at(1000 + RELIST_MS - 16), listed())), 0);
    assert_eq!(asks_for_rooms(&step(&mut page, at(1000 + RELIST_MS), listed())), 1, "a group made elsewhere shows up");
}

#[test]
fn ok_on_a_room_asks_to_join_it_and_the_page_goes_back_once_in_the_room() {
    let mut page = RoomsPage::new(EntryId(0));
    tick(&mut page, listed());
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Room(0).key().0), listed());
    assert_eq!(joins(&out), ["g1"]);
    let connecting = PartyView { phase: Phase::Connecting, ..listed() };
    assert_eq!(pops(&tick(&mut page, connecting.clone())), 0);
    assert_eq!(page.message(), Some(msg::watch_party_joining()));
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Room(1).key().0), connecting);
    assert!(joins(&out).is_empty(), "one join at a time");
    let joined = PartyView { phase: Phase::Room, code: "Movie night".into(), ..PartyView::default() };
    assert_eq!(pops(&tick(&mut page, joined.clone())), 1);
    assert_eq!(pops(&tick(&mut page, joined)), 0, "once");
}

#[test]
fn a_refused_join_says_why_under_the_list_and_another_room_can_be_chosen() {
    let mut page = RoomsPage::new(EntryId(0));
    tick(&mut page, listed());
    step(&mut page, ScreenEvent::Activate(RoomRow::Room(0).key().0), listed());
    let refused = PartyView { failure: Some(Failure { asked: Asked::Join, refusal: Refusal::NotFound }), ..listed() };
    tick(&mut page, refused.clone());
    assert_eq!(page.message(), Some(msg::watch_party_refused_not_found()));
    assert_eq!(page.note, Some(msg::watch_party_refused_not_found()), "the note is on the page");
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Room(1).key().0), refused);
    assert_eq!(joins(&out), ["g2"]);
}

#[test]
fn a_refusal_from_an_earlier_visit_is_not_said_when_the_page_opens() {
    let earlier = PartyView { failure: Some(Failure { asked: Asked::Join, refusal: Refusal::NotFound }), ..listed() };
    let mut page = RoomsPage::new(EntryId(0));
    tick(&mut page, earlier.clone());
    assert_eq!(page.message(), None);
    step(&mut page, ScreenEvent::Activate(RoomRow::Room(0).key().0), earlier.clone());
    tick(&mut page, PartyView { failure: None, ..listed() });
    tick(&mut page, earlier);
    assert_eq!(page.message(), Some(msg::watch_party_refused_not_found()), "a refusal of this visit's own join is");
}

#[test]
fn a_join_after_a_refusal_says_joining_and_is_sent_once_while_the_old_refusal_is_still_published() {
    let mut page = RoomsPage::new(EntryId(0));
    tick(&mut page, listed());
    step(&mut page, ScreenEvent::Activate(RoomRow::Room(0).key().0), listed());
    let refused = PartyView { failure: Some(Failure { asked: Asked::Join, refusal: Refusal::NotFound }), ..listed() };
    tick(&mut page, refused.clone());
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Room(1).key().0), refused.clone());
    assert_eq!(joins(&out), ["g2"]);
    tick(&mut page, refused.clone());
    assert_eq!(page.message(), Some(msg::watch_party_joining()), "the refusal before this join is not this join's answer");
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Room(1).key().0), refused);
    assert!(joins(&out).is_empty(), "one join at a time");
}

#[test]
fn the_first_join_of_a_visit_says_joining_while_an_earlier_refusal_is_published() {
    let earlier = PartyView { failure: Some(Failure { asked: Asked::Join, refusal: Refusal::NotFound }), ..listed() };
    let mut page = RoomsPage::new(EntryId(0));
    tick(&mut page, earlier.clone());
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Room(0).key().0), earlier.clone());
    assert_eq!(joins(&out), ["g1"]);
    tick(&mut page, earlier.clone());
    assert_eq!(page.message(), Some(msg::watch_party_joining()));
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Room(1).key().0), earlier);
    assert!(joins(&out).is_empty(), "one join at a time");
}

#[test]
fn two_presses_before_the_join_reaches_the_view_send_one_join() {
    let mut page = RoomsPage::new(EntryId(0));
    tick(&mut page, listed());
    let first = step(&mut page, ScreenEvent::Activate(RoomRow::Room(0).key().0), listed());
    tick(&mut page, listed());
    let second = step(&mut page, ScreenEvent::Activate(RoomRow::Room(1).key().0), listed());
    assert_eq!((joins(&first).len(), joins(&second).len()), (1, 0));
}

#[test]
fn every_row_fits_its_column_in_every_language() {
    use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
    let frame_w = RouteLayout::screen().sectioned_table().w;
    let crowded = Room { people: 12, ..movie_night() };
    let mut out = Vec::new();
    for language in SHIPPED {
        let _guard = language_on_this_thread_for_test(language);
        let listings = [Rooms::Loading, Rooms::Failed, Rooms::Ready(Vec::new().into()), Rooms::Ready(vec![crowded.clone()].into())];
        let said = [None, Some(msg::watch_party_joining()), Some(msg::watch_party_refused_not_found()), Some(msg::watch_party_refused_unreachable())];
        for (listing, said) in listings.iter().zip(said) {
            let mut form = FormTable::page(BAND);
            form.set(rooms_form(listing, said), None);
            out.extend(form.table.app_fit_failures(frame_w, language.tag()));
        }
    }
    plx_ui::table::assert_no_fit_failures(&out);
}

#[test]
fn a_room_row_names_its_room_so_a_press_by_id_must_too() {
    let mut page = RoomsPage::new(EntryId(0));
    tick(&mut page, listed());
    let cx = cx_of(listed());
    let subject = |key: u32| page.a11y(&key, &cx).and_then(|a| a.subject.map(|s| s.into_owned()));
    assert_eq!(subject(RoomRow::Room(1).key().0), Some("g2".into()));
    let mut empty = RoomsPage::new(EntryId(0));
    tick(&mut empty, PartyView::default());
    assert_eq!(empty.a11y(&RoomRow::Status.key().0, &cx_of(PartyView::default())).and_then(|a| a.subject), None, "the status row joins nothing");
}

/// SyncPlay runs on the signed-in server, so the page has no relay to set.
#[test]
fn the_page_offers_a_relay_of_ones_own_only_where_no_server_holds_the_rooms() {
    use super::super::{party_form, RowId};
    let offers = |view: &PartyView| {
        let form = party_form(view, "");
        (form.contains(&RowId::Create), form.contains(&RowId::Join), form.contains(&RowId::Relay))
    };
    assert_eq!(offers(&listed()), (true, true, false));
    assert_eq!(offers(&PartyView { rooms: Some(Rooms::Loading), ..PartyView::default() }), (true, true, false));
    assert_eq!(offers(&PartyView::default()), (true, true, true));
}

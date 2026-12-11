use super::*;
use plx_appkit::watch_party::Refusal;
use plx_jellyfin::jellyfin::syncplay::State;
use plx_machine::machine::{FocusRead, InstanceId, MachineId, PressRead, Stamped, Tick};
use plx_machine::present::Present;
use plx_ui::fixture::FixtureMeasure;

fn movie_night() -> Group {
    Group { id: "g1".into(), name: "Movie night".into(), state: State::Paused, people: vec!["ana".into(), "rui".into()] }
}

fn two_rooms(_again: bool) -> Listing {
    Listing::Ready(vec![movie_night(), Group { id: "g2".into(), name: "Kids".into(), state: State::Idle, people: vec!["mia".into()] }])
}

fn no_rooms(_again: bool) -> Listing {
    Listing::Ready(Vec::new())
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
    let listed = rows(rooms_form(&two_rooms(false), None));
    assert_eq!(listed, [(RoomRow::Room(0), "g1".to_owned()), (RoomRow::Room(1), "g2".to_owned())]);
}

#[test]
fn a_list_not_read_yet_failed_or_empty_says_so_on_a_row_that_does_nothing() {
    for listing in [Listing::Loading, Listing::Failed, Listing::Ready(Vec::new())] {
        assert_eq!(rows(rooms_form(&listing, None)), [(RoomRow::Status, String::new())], "{listing:?}");
    }
    let mut page = RoomsPage::new(EntryId(0), no_rooms);
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Status.key().0), PartyView::default());
    assert!(joins(&out).is_empty());
}

#[test]
fn ok_on_a_room_asks_to_join_it_and_the_page_goes_back_once_in_the_room() {
    let mut page = RoomsPage::new(EntryId(0), two_rooms);
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Room(0).key().0), PartyView::default());
    assert_eq!(joins(&out), ["g1"]);
    let connecting = PartyView { phase: Phase::Connecting, ..PartyView::default() };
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
    let mut page = RoomsPage::new(EntryId(0), two_rooms);
    step(&mut page, ScreenEvent::Activate(RoomRow::Room(0).key().0), PartyView::default());
    let refused = PartyView { failure: Some(Failure { asked: Asked::Join, refusal: Refusal::NotFound }), ..PartyView::default() };
    tick(&mut page, refused.clone());
    assert_eq!(page.message(), Some(msg::watch_party_refused_not_found()));
    assert_eq!(page.said, Some(msg::watch_party_refused_not_found()), "the note is on the page");
    let out = step(&mut page, ScreenEvent::Activate(RoomRow::Room(1).key().0), refused);
    assert_eq!(joins(&out), ["g2"]);
}

#[test]
fn every_row_fits_its_column_in_every_language() {
    use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
    let frame_w = RouteLayout::screen().sectioned_table().w;
    let crowded = Group { people: (0..12).map(|n| format!("user{n}")).collect(), ..movie_night() };
    let mut out = Vec::new();
    for language in SHIPPED {
        let _guard = language_on_this_thread_for_test(language);
        let listings = [Listing::Loading, Listing::Failed, Listing::Ready(Vec::new()), Listing::Ready(vec![crowded.clone()])];
        let said = [None, Some(msg::watch_party_joining()), Some(msg::watch_party_refused_not_found()), Some(msg::watch_party_refused_unreachable())];
        for (listing, said) in listings.iter().zip(said) {
            let mut form = FormTable::page(BAND);
            form.set(rooms_form(listing, said), None);
            out.extend(form.table.app_fit_failures(frame_w, language.tag()));
        }
    }
    plx_ui::table::assert_no_fit_failures(&out);
}

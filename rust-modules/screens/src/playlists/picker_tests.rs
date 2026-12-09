//! The *Add to Playlist* picker against a fake backend: its rows in each state of the list, the read on
//! opening, an add from request to landing or refusal, and *New Playlist…*.

use super::*;
use plx_plex::plex::EditState;
use crate::playlists::fake::{cx, drive, tick, Answer, Fake, Fixture, ENTRY};
use crate::playlists::At as Opener;
use plx_machine::machine::{Fx, NavOp, ScreenEvent};
use plx_ui::screen::Focusable;

fn arg(hero: bool) -> PickerArg {
    let anchor = [1200.0f32, 300.0, 280.0, 420.0].map(f32::to_bits);
    PickerArg { rk: "42".into(), at: Opener { anchor, host: EntryId(2), focus: Some(FocusKey { entry: EntryId(2), elem: 7 }), hero } }
}

fn fake() -> &'static Fake {
    Fake::leak(&[("p1", "Road Trip", 3), ("p2", "Sunday Films", 12)], &[])
}

fn picker(fake: &'static Fake) -> PickerScreen {
    let mut s = PickerScreen::new(ENTRY, arg(false), fake.src());
    drive(&mut s, ScreenEvent::Mount);
    s
}

/// The rows' ids in order (the separator has none).
fn rows(s: &PickerScreen) -> Vec<PickId> {
    let form = s.menu.form();
    (0..form.table.n_rows() as usize).filter_map(|i| form.id_at(i).cloned()).collect()
}

fn row_of<'a>(s: &'a PickerScreen, id: &PickId) -> &'a Row {
    let form = s.menu.form();
    let i = form.index_of(id).expect("the row");
    form.table.sections.iter().flat_map(|sec| sec.rows.iter()).nth(i).expect("a row of the table")
}

/// The value drawn on `rk`'s row.
fn value_of(s: &PickerScreen, rk: &str) -> String {
    row_of(s, &PickId::List(rk.into())).value.clone().unwrap_or_default()
}

fn key_of(s: &PickerScreen, id: &PickId) -> u32 {
    let form = s.menu.form();
    form.key_at(form.index_of(id).expect("a row")).expect("a key").0
}

fn dismissed(fx: &[Fx<Fixture>]) -> bool {
    fx.iter().any(|f| matches!(f, Fx::Nav(NavOp::Dismiss(e)) if *e == ENTRY))
}

/// The picker over a fake that lists two playlists, through the id conformance (`AppArg::Fin`'s
/// `AddTo` arm in the coverage table calls this).
pub(crate) fn picker_conforms() -> plx_ui::a11y::Namespaces {
    let s = picker(fake());
    vec![plx_ui::a11y::conform::<Fixture, _>(&s, &cx())]
}

#[test]
fn the_rows_are_new_then_the_playlists_with_their_counts() {
    let s = picker(fake());
    assert_eq!(rows(&s), vec![PickId::New, PickId::List("p1".into()), PickId::List("p2".into())]);
    assert_eq!(value_of(&s, "p1"), "3");
    assert_eq!(value_of(&s, "p2"), "12");
    assert_eq!(s.menu.form().selected_id(), Some(&PickId::New), "the picker opens on New Playlist…");
}

#[test]
fn a_list_being_read_or_unread_is_one_disabled_row_under_new() {
    for (answer, word) in [(Answer::Loading, msg_loading()), (Answer::Failed, msg_failed())] {
        let f = fake();
        f.with(|i| i.list = answer);
        let s = picker(f);
        assert_eq!(rows(&s), vec![PickId::New, PickId::Status], "{answer:?}");
        assert_eq!(row_of(&s, &PickId::Status).label, word);
        let mut s = s;
        let status = key_of(&s, &PickId::Status);
        assert!(drive(&mut s, ScreenEvent::Activate(status)).is_empty(), "the status row answers nothing");
        assert!(f.edits().is_empty());
    }
}

fn msg_loading() -> String {
    plx_os::i18n::msg::browse_jf_playlist_loading().to_string()
}
fn msg_failed() -> String {
    plx_os::i18n::msg::browse_jf_playlist_load_failed().to_string()
}

#[test]
fn opening_reads_the_list_again_and_a_landing_rebuilds_the_rows() {
    let f = fake();
    f.with(|i| i.list = Answer::Loading);
    let mut s = picker(f);
    assert_eq!(f.with(|i| i.refreshed), 1, "Mount asks for the server's latest");
    f.with(|i| i.list = Answer::Ready);
    drive(&mut s, tick());
    assert_eq!(rows(&s).len(), 3);
}

#[test]
fn a_pick_adds_the_item_says_adding_and_closes_once_the_server_took_it() {
    let f = fake();
    let mut s = picker(f);
    let p2 = key_of(&s, &PickId::List("p2".into()));
    let fx = drive(&mut s, ScreenEvent::Activate(p2));
    assert!(!dismissed(&fx), "the picker waits for the server");
    assert_eq!(f.edits(), vec![PlaylistEdit::Add { playlist: "p2".into(), items: vec!["42".into()] }]);
    assert_eq!(value_of(&s, "p2"), plx_os::i18n::msg::browse_jf_playlist_adding());
    // a second press while one is in flight is spent
    let p1 = key_of(&s, &PickId::List("p1".into()));
    drive(&mut s, ScreenEvent::Activate(p1));
    assert_eq!(f.edits().len(), 1);
    assert!(!dismissed(&drive(&mut s, tick())), "still pending");
    f.settle(EditState::Done);
    assert!(dismissed(&drive(&mut s, tick())));
}

#[test]
fn a_refused_add_says_so_on_its_row_and_the_picker_stays() {
    let f = fake();
    let mut s = picker(f);
    let p1 = key_of(&s, &PickId::List("p1".into()));
    drive(&mut s, ScreenEvent::Activate(p1));
    f.settle(EditState::Failed);
    assert!(!dismissed(&drive(&mut s, tick())));
    assert_eq!(value_of(&s, "p1"), plx_os::i18n::msg::browse_jf_playlist_add_failed());
    assert_eq!(value_of(&s, "p2"), "12");
    // another playlist can still be chosen
    let p2 = key_of(&s, &PickId::List("p2".into()));
    drive(&mut s, ScreenEvent::Activate(p2));
    assert_eq!(f.edits().len(), 2);
    assert_eq!(value_of(&s, "p1"), "3", "a new add withdraws the old refusal");
}

#[test]
fn new_playlist_closes_the_picker_and_opens_the_name_page_with_the_item() {
    let mut s = picker(fake());
    let new = key_of(&s, &PickId::New);
    let fx = drive(&mut s, ScreenEvent::Activate(new));
    assert!(dismissed(&fx));
    let pushed: Vec<_> = fx
        .iter()
        .filter_map(|f| match f {
            Fx::Nav(NavOp::Push(arg)) => Some(arg.clone()),
            _ => None,
        })
        .collect();
    assert!(pushed == vec![AppArg::Fin(FinArg::Name(NameArg::Create { items: vec!["42".into()] }))], "one push, of the name page");
}

#[test]
fn a_reordered_list_keeps_every_playlists_focus_key() {
    let f = fake();
    let mut s = picker(f);
    let before = key_of(&s, &PickId::List("p2".into()));
    f.with(|i| i.playlists.reverse());
    drive(&mut s, tick());
    assert_eq!(rows(&s)[1], PickId::List("p2".into()));
    assert_eq!(key_of(&s, &PickId::List("p2".into())), before);
}

#[test]
fn the_opener_is_the_card_or_hero_control_it_grew_from() {
    let s = PickerScreen::new(ENTRY, arg(true), fake().src());
    let opener = Screen::<Fixture>::opener(&s);
    assert_eq!(opener, Some((EntryId(2), Some(FocusKey { entry: EntryId(2), elem: 7 }))));
    assert_eq!(Screen::<Fixture>::name(&s), WORD);
}

#[test]
fn the_rows_are_named_new_and_by_position() {
    let s = picker(fake());
    let c = cx();
    let new = Focusable::<Fixture>::a11y_find(&s, &A11yPath::parse_relative("new").unwrap(), &c);
    assert_eq!(new, Some(key_of(&s, &PickId::New)));
    let first = Focusable::<Fixture>::a11y(&s, &key_of(&s, &PickId::List("p1".into())), &c).expect("a projection");
    assert!(first.label.is_some_and(|l| l.contains("Road Trip")));
}

#[test]
fn no_backend_lists_nothing_and_adds_nothing() {
    let mut s = PickerScreen::new(ENTRY, arg(false), None);
    drive(&mut s, ScreenEvent::Mount);
    assert_eq!(rows(&s), vec![PickId::New, PickId::Status]);
}

/// OK on a playlist adds the item, so its row names the item (`playlist_add.row.*` is pressed by name,
/// `tests/test_finnative_a11y.py`); *New Playlist…* writes nothing and names nothing.
#[test]
fn a_playlist_row_names_the_item_it_adds_and_new_names_nothing() {
    let s = picker(fake());
    let c = cx();
    let row = Focusable::<Fixture>::a11y(&s, &key_of(&s, &PickId::List("p2".into())), &c).expect("a projection");
    assert_eq!(row.path.to_string(), "row.2", "named rows count in the ordinal");
    assert_eq!(row.subject.as_deref(), Some("42"));
    let new = Focusable::<Fixture>::a11y(&s, &key_of(&s, &PickId::New), &c).expect("a projection");
    assert_eq!(new.subject, None);
}

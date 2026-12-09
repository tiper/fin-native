//! The *Edit Playlist* page against a fake backend: its rows, an entry opened, moved, put back and
//! removed, the server's word on each (taken, or refused and put back), the heading following a rename,
//! and Delete's second press.

use super::*;
use plx_plex::plex::EditState;
use crate::playlists::fake::{cx, drive, key, tick, Answer as Said, Fake, Fixture, ENTRY};
use plx_ui::screen::Focusable;

fn fake() -> &'static Fake {
    Fake::leak(&[("9", "Mix", 3)], &[("e1", "Alien"), ("e2", "Brazil"), ("e3", "Casablanca")])
}

fn page(fake: &'static Fake) -> EditScreen {
    let mut s = EditScreen::new(ENTRY, EditArg { playlist: "9".into(), title: "Mix".into() }, fake.src());
    drive(&mut s, ScreenEvent::Mount);
    s
}

fn entry(e: &str) -> EditId {
    EditId::Entry(e.into())
}

fn order(s: &EditScreen) -> Vec<String> {
    s.shown.iter().map(|row| row.entry.clone()).collect()
}

/// The rows' ids, in order.
fn rows(s: &EditScreen) -> Vec<EditId> {
    (0..s.form.table.n_rows() as usize).filter_map(|i| s.form.id_at(i).cloned()).collect()
}

/// The focus key of `id`'s row.
fn elem_of(s: &EditScreen, id: &EditId) -> u32 {
    key_of(&s.keys, id).0
}

/// OK on `id`'s row.
fn ok(s: &mut EditScreen, id: &EditId) -> Vec<Fx<Fixture>> {
    let elem = elem_of(&s, id);
    drive(s, ScreenEvent::FocusMoved { from: None, to: FocusKey { entry: ENTRY, elem }, by: plx_machine::machine::By::Dir });
    drive(s, ScreenEvent::Activate(elem))
}

fn popped(fx: &[Fx<Fixture>]) -> bool {
    fx.iter().any(|f| matches!(f, Fx::Nav(NavOp::Pop)))
}

/// The page, idle and with an entry opened, through the id conformance (`AppArg::Fin`'s `Edit` arm).
pub(crate) fn edit_conforms() -> plx_ui::a11y::Namespaces {
    let mut s = page(fake());
    let mut out = vec![plx_ui::a11y::conform::<Fixture, _>(&s, &cx())];
    ok(&mut s, &entry("e2"));
    out.push(plx_ui::a11y::conform::<Fixture, _>(&s, &cx()));
    out
}

#[test]
fn the_rows_are_rename_the_entries_and_delete() {
    let s = page(fake());
    assert_eq!(rows(&s), vec![EditId::Rename, entry("e1"), entry("e2"), entry("e3"), EditId::Delete]);
    assert_eq!(Screen::<Fixture>::name(&s), EDIT_WORD);
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_edit_copy());
}

#[test]
fn entries_being_read_stand_as_one_row_and_the_sentence_says_so() {
    let f = fake();
    f.with(|i| i.entries = Said::Loading);
    let mut s = page(f);
    assert_eq!(rows(&s), vec![EditId::Rename, EditId::Status, EditId::Delete]);
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_loading());
    f.with(|i| i.entries = Said::Failed);
    drive(&mut s, tick());
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_entries_failed());
    f.with(|i| {
        i.entries = Said::Ready;
        i.rows.clear();
    });
    drive(&mut s, tick());
    assert_eq!(rows(&s), vec![EditId::Rename, EditId::Delete]);
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_empty());
}

#[test]
fn opening_reads_the_entries_again() {
    let f = fake();
    page(f);
    assert_eq!(f.with(|i| i.refreshed_entries), 1);
}

#[test]
fn ok_on_an_entry_offers_move_and_remove_under_it_and_back_folds_them() {
    let mut s = page(fake());
    ok(&mut s, &entry("e2"));
    assert_eq!(s.mode, Mode::Choosing("e2".into()));
    assert_eq!(
        rows(&s),
        vec![EditId::Rename, entry("e1"), entry("e2"), EditId::Move, EditId::Remove, entry("e3"), EditId::Delete]
    );
    drive(&mut s, key(Key::Back));
    assert_eq!(s.mode, Mode::Idle);
    assert_eq!(rows(&s).len(), 5);
}

#[test]
fn focus_going_elsewhere_folds_the_opened_entry() {
    let mut s = page(fake());
    ok(&mut s, &entry("e2"));
    let e3 = elem_of(&s, &entry("e3"));
    drive(&mut s, ScreenEvent::FocusMoved { from: None, to: FocusKey { entry: ENTRY, elem: e3 }, by: plx_machine::machine::By::Dir });
    assert_eq!(s.mode, Mode::Idle);
}

#[test]
fn a_move_carries_the_entry_and_ok_sends_its_new_place() {
    let f = fake();
    let mut s = page(f);
    ok(&mut s, &entry("e1"));
    ok(&mut s, &EditId::Move);
    assert!(matches!(&s.mode, Mode::Moving { lifted, .. } if lifted == "e1"));
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_moving("Alien"));
    drive(&mut s, key(Key::Down));
    drive(&mut s, key(Key::Down));
    drive(&mut s, key(Key::Down));
    assert_eq!(order(&s), vec!["e2", "e3", "e1"], "the bottom is a wall");
    let elem = elem_of(&s, &entry("e1"));
    drive(&mut s, ScreenEvent::Activate(elem));
    assert_eq!(f.edits(), vec![PlaylistEdit::Move { playlist: "9".into(), entry: "e1".into(), to: 2 }]);
    assert_eq!(s.mode, Mode::Idle);
    // the page keeps its own rows while the server has the edit, and after it, until the new answer
    drive(&mut s, tick());
    assert_eq!(order(&s), vec!["e2", "e3", "e1"]);
    f.settle(EditState::Done);
    drive(&mut s, tick());
    assert_eq!(f.with(|i| i.refreshed_entries), 2, "a landed edit reads the entries again");
    assert_eq!(order(&s), vec!["e2", "e3", "e1"], "the old answer does not put the rows back");
    f.with(|i| i.rows.rotate_left(1));
    drive(&mut s, tick());
    assert_eq!(order(&s), vec!["e2", "e3", "e1"], "the server's new answer is taken");
}

#[test]
fn back_puts_the_held_entry_back_and_a_drop_in_place_sends_nothing() {
    let f = fake();
    let mut s = page(f);
    ok(&mut s, &entry("e2"));
    ok(&mut s, &EditId::Move);
    drive(&mut s, key(Key::Up));
    assert_eq!(order(&s), vec!["e2", "e1", "e3"]);
    drive(&mut s, key(Key::Left));
    assert!(matches!(&s.mode, Mode::Moving { .. }), "Left is swallowed while an entry is held");
    drive(&mut s, key(Key::Back));
    assert_eq!(order(&s), vec!["e1", "e2", "e3"]);
    assert_eq!(s.mode, Mode::Idle);
    ok(&mut s, &entry("e2"));
    ok(&mut s, &EditId::Move);
    let elem = elem_of(&s, &entry("e2"));
    drive(&mut s, ScreenEvent::Activate(elem));
    assert!(f.edits().is_empty());
}

#[test]
fn a_refused_move_puts_the_rows_back_and_says_why() {
    let f = fake();
    let mut s = page(f);
    ok(&mut s, &entry("e3"));
    ok(&mut s, &EditId::Move);
    drive(&mut s, key(Key::Up));
    let elem = elem_of(&s, &entry("e3"));
    drive(&mut s, ScreenEvent::Activate(elem));
    assert_eq!(order(&s), vec!["e1", "e3", "e2"]);
    f.settle(EditState::Failed);
    drive(&mut s, tick());
    assert_eq!(order(&s), vec!["e1", "e2", "e3"]);
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_edit_failed());
    drive(&mut s, key(Key::Down));
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_edit_copy(), "until the next key");
}

#[test]
fn remove_takes_the_entry_out_at_once_and_a_refusal_brings_it_back() {
    let f = fake();
    let mut s = page(f);
    ok(&mut s, &entry("e2"));
    ok(&mut s, &EditId::Remove);
    assert_eq!(f.edits(), vec![PlaylistEdit::Remove { playlist: "9".into(), entry: "e2".into() }]);
    assert_eq!(order(&s), vec!["e1", "e3"]);
    assert_eq!(rows(&s), vec![EditId::Rename, entry("e1"), entry("e3"), EditId::Delete]);
    // while it is with the server, no other edit starts
    ok(&mut s, &entry("e1"));
    assert_eq!(s.mode, Mode::Idle, "the entries are disabled while an edit is pending");
    f.settle(EditState::Failed);
    drive(&mut s, tick());
    assert_eq!(order(&s), vec!["e1", "e2", "e3"]);
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_edit_failed());
}

#[test]
fn a_landed_removal_keeps_the_entry_out_while_the_old_answer_stands() {
    let f = fake();
    let mut s = page(f);
    ok(&mut s, &entry("e1"));
    ok(&mut s, &EditId::Remove);
    f.settle(EditState::Done);
    drive(&mut s, tick());
    assert_eq!(order(&s), vec!["e2", "e3"]);
    f.with(|i| {
        i.rows.remove(0);
    });
    drive(&mut s, tick());
    assert_eq!(order(&s), vec!["e2", "e3"]);
}

#[test]
fn delete_asks_twice_and_the_page_closes_once_the_server_took_it() {
    let f = fake();
    let mut s = page(f);
    ok(&mut s, &EditId::Delete);
    assert_eq!(s.mode, Mode::ConfirmDelete);
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_delete_confirm());
    assert!(f.edits().is_empty());
    // any other key keeps the playlist
    drive(&mut s, key(Key::Up));
    assert_eq!(s.mode, Mode::Idle);
    ok(&mut s, &EditId::Delete);
    let elem = elem_of(&s, &EditId::Delete);
    drive(&mut s, ScreenEvent::Activate(elem));
    assert_eq!(f.edits(), vec![PlaylistEdit::Delete { playlist: "9".into() }]);
    assert_eq!(s.description(), plx_os::i18n::msg::browse_jf_playlist_deleting());
    f.settle(EditState::Done);
    assert!(popped(&drive(&mut s, tick())));
}

#[test]
fn rename_pushes_the_name_page_with_the_current_title_and_the_heading_follows_the_list() {
    let f = fake();
    let mut s = page(f);
    let fx = ok(&mut s, &EditId::Rename);
    let pushed: Vec<_> = fx
        .iter()
        .filter_map(|f| match f {
            Fx::Nav(NavOp::Push(arg)) => Some(arg.clone()),
            _ => None,
        })
        .collect();
    assert!(pushed == vec![AppArg::Fin(FinArg::Name(NameArg::Rename { playlist: "9".into(), title: "Mix".into() }))], "one push, of the name page");
    f.with(|i| i.playlists[0].title = "Mixtape".into());
    drive(&mut s, tick());
    assert_eq!(s.title, "Mixtape");
}

#[test]
fn an_episode_is_told_apart_by_its_show_and_place() {
    let e = PlaylistEntry {
        entry: "e9".into(),
        item: plx_plex::plex::Metadata {
            title: "Pilot".into(),
            kind: "episode".into(),
            grandparent_title: "Lost".into(),
            parent_index: Some(1),
            index: 1,
            ..Default::default()
        },
    };
    let shown = Shown::of(&e);
    assert!(shown.detail.starts_with("Lost · "), "{}", shown.detail);
    assert_eq!(shown.detail, format!("Lost · {}", plx_ui::fmt::episode_address(1, 1)));
}

#[test]
fn the_rows_are_named_and_conform() {
    let mut s = page(fake());
    let c = cx();
    let path = plx_ui::a11y::A11yPath::parse_relative("delete").unwrap();
    assert_eq!(Focusable::<Fixture>::a11y_find(&s, &path, &c), Some(elem_of(&s, &EditId::Delete)));
    ok(&mut s, &entry("e1"));
    let remove = plx_ui::a11y::A11yPath::parse_relative("remove").unwrap();
    assert_eq!(Focusable::<Fixture>::a11y_find(&s, &remove, &c), Some(elem_of(&s, &EditId::Remove)));
}

/// The page's rows fit in every shipped language (the entries' titles are the server's, exempt).
#[test]
fn fit_report() {
    let rows = vec![
        Shown { entry: "e1".into(), rk: "i1".into(), title: "Alien".into(), detail: "1979".into() },
        Shown { entry: "e2".into(), rk: "i2".into(), title: "Brazil".into(), detail: "1985".into() },
    ];
    let mut out = Vec::new();
    for language in plx_os::i18n::SHIPPED {
        let _guard = plx_os::i18n::language_on_this_thread_for_test(language);
        let mut form: FormTable<EditId, EditId, AppArg> = FormTable::page(crate::registry::BAND);
        form.set(form_for_test(&rows, Some("e1")), None);
        out.extend(form.table.app_fit_failures(RouteLayout::screen().sectioned_table().w, language.tag()));
    }
    plx_ui::table::assert_no_fit_failures(&out);
}

/// The real builder, for the fit test: a playlist with `rows`, one of them opened.
fn form_for_test(rows: &[Shown], open: Option<&str>) -> Form<EditId, EditId, AppArg> {
    let arg = EditArg { playlist: "9".into(), title: "Mix".into() };
    let mut keys = Keys::default();
    keys.note(rows.iter().map(|row| row.entry.as_str()));
    let mode = open.map_or(Mode::Idle, |e| Mode::Choosing(e.into()));
    edit_form(&arg, "Mix", &Read::Ready(rows.to_vec()), rows, &mode, &keys, false)
}

/// The rows that write name what they write about (`playlist_edit.row.*|remove|delete` are pressed by name,
/// `tests/test_finnative_a11y.py`): an entry (OK on the held one puts it down) and *Remove* its item, *Delete
/// Playlist* the playlist. *Rename…* and *Move* only open a page or pick the entry up, and name nothing.
#[test]
fn the_rows_that_write_name_what_they_write_about() {
    let mut s = page(fake());
    let c = cx();
    let subject = |s: &EditScreen, id: &EditId| {
        Focusable::<Fixture>::a11y(s, &elem_of(s, id), &c).expect("a projection").subject.map(|s| s.into_owned())
    };
    assert_eq!(subject(&s, &entry("e2")).as_deref(), Some("rke2"));
    assert_eq!(subject(&s, &EditId::Delete).as_deref(), Some("9"));
    assert_eq!(subject(&s, &EditId::Rename), None);
    ok(&mut s, &entry("e2"));
    assert_eq!(subject(&s, &EditId::Remove).as_deref(), Some("rke2"));
    assert_eq!(subject(&s, &EditId::Move), None);
}

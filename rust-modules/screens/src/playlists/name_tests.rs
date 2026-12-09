//! The name page against a fake backend: typing, the refusal of an empty name, a create and a rename from
//! request to landing or refusal, and the keyboard's coming and going.

use super::*;
use plx_plex::plex::EditState;
use crate::playlists::fake::{cx, drive, key, key_sym, tick, Fake, Fixture, ENTRY};
use plx_machine::machine::{InputEvent, Source as InputSource, Tick};

fn create(fake: &'static Fake) -> NameScreen {
    let mut s = NameScreen::new(ENTRY, NameArg::Create { items: vec!["42".into()] }, fake.src());
    drive(&mut s, ScreenEvent::Mount);
    s
}

fn rename(fake: &'static Fake) -> NameScreen {
    NameScreen::new(ENTRY, NameArg::Rename { playlist: "p1".into(), title: "Road Trip".into() }, fake.src())
}

fn typed(text: &str) -> ScreenEvent<Fixture> {
    ScreenEvent::Input(InputEvent { at: Tick::default(), source: InputSource::Script, kind: InputKind::Text(TextEdit::Commit(text.into())) })
}

fn keyboard(fx: &[Fx<Fixture>]) -> Vec<bool> {
    fx.iter()
        .filter_map(|f| match f {
            Fx::Deliver(_, Delivery::Keyboard { up }) => Some(*up),
            _ => None,
        })
        .collect()
}

fn popped(fx: &[Fx<Fixture>]) -> bool {
    fx.iter().any(|f| matches!(f, Fx::Nav(NavOp::Pop)))
}

/// The name page, both modes, through the id conformance (`AppArg::Fin`'s `Name` arm calls this).
pub(crate) fn name_conforms() -> plx_ui::a11y::Namespaces {
    let f = Fake::leak(&[], &[]);
    vec![
        plx_ui::a11y::conform::<Fixture, _>(&create(f), &cx()),
        plx_ui::a11y::conform::<Fixture, _>(&rename(f), &cx()),
    ]
}

#[test]
fn ok_on_the_field_brings_the_keyboard_up_and_typing_fills_it() {
    let f = Fake::leak(&[], &[]);
    let mut s = create(f);
    assert_eq!(Screen::<Fixture>::text_entry(&s), TextEntry::None);
    assert_eq!(keyboard(&drive(&mut s, ScreenEvent::Activate(FIELD))), vec![true]);
    assert_eq!(Screen::<Fixture>::text_entry(&s), TextEntry::Plain);
    drive(&mut s, typed("Road Tripp"));
    drive(&mut s, key_sym(Key::Other, plx_ui::consts::SDLK_BACKSPACE));
    assert_eq!(s.text.text(), "Road Trip");
    // OK takes the keyboard down, and typing then goes nowhere
    assert_eq!(keyboard(&drive(&mut s, key(Key::Ok))), vec![false]);
    drive(&mut s, typed("x"));
    assert_eq!(s.text.text(), "Road Trip");
}

#[test]
fn an_empty_name_is_refused_in_words_and_sends_nothing() {
    let f = Fake::leak(&[], &[]);
    let mut s = create(f);
    drive(&mut s, ScreenEvent::Activate(SUBMIT));
    assert!(f.edits().is_empty());
    assert_eq!(s.said(), Some(plx_os::i18n::msg::browse_jf_playlist_need_name()));
    drive(&mut s, ScreenEvent::Activate(FIELD));
    drive(&mut s, typed("  "));
    drive(&mut s, ScreenEvent::Activate(SUBMIT));
    assert!(f.edits().is_empty(), "blanks are no name");
    drive(&mut s, ScreenEvent::Activate(FIELD));
    drive(&mut s, typed("Mix"));
    assert_eq!(s.said(), None, "an edit withdraws the refusal");
}

#[test]
fn create_sends_the_name_with_the_item_and_closes_once_the_server_took_it() {
    let f = Fake::leak(&[], &[]);
    let mut s = create(f);
    drive(&mut s, ScreenEvent::Activate(FIELD));
    drive(&mut s, typed(" Mix "));
    let fx = drive(&mut s, ScreenEvent::Activate(SUBMIT));
    assert_eq!(keyboard(&fx), vec![false], "the keyboard goes down with the press");
    assert_eq!(f.edits(), vec![PlaylistEdit::Create { title: "Mix".into(), items: vec!["42".into()] }]);
    assert_eq!(s.button(), plx_os::i18n::msg::browse_jf_playlist_saving_c());
    drive(&mut s, ScreenEvent::Activate(SUBMIT));
    assert_eq!(f.edits().len(), 1, "one at a time");
    assert!(!popped(&drive(&mut s, tick())));
    f.settle(EditState::Done);
    assert!(popped(&drive(&mut s, tick())));
}

#[test]
fn rename_is_prefilled_and_a_refusal_keeps_what_was_typed() {
    let f = Fake::leak(&[], &[]);
    let mut s = rename(f);
    assert_eq!(s.text.text(), "Road Trip");
    assert_eq!(s.button(), plx_os::i18n::msg::browse_jf_playlist_save_c());
    drive(&mut s, ScreenEvent::Activate(FIELD));
    drive(&mut s, typed("s"));
    drive(&mut s, ScreenEvent::Activate(SUBMIT));
    assert_eq!(f.edits(), vec![PlaylistEdit::Rename { playlist: "p1".into(), title: "Road Trips".into() }]);
    f.settle(EditState::Failed);
    assert!(!popped(&drive(&mut s, tick())));
    assert_eq!(s.said(), Some(plx_os::i18n::msg::browse_jf_playlist_save_failed()));
    assert_eq!(s.text.text(), "Road Trips");
    assert_eq!(s.button(), plx_os::i18n::msg::browse_jf_playlist_save_c(), "it can be sent again");
}

#[test]
fn leaving_the_field_or_the_page_takes_the_keyboard_down() {
    let f = Fake::leak(&[], &[]);
    let mut s = create(f);
    drive(&mut s, ScreenEvent::Activate(FIELD));
    let fx = drive(&mut s, key(Key::Down));
    assert_eq!(keyboard(&fx), vec![false]);
    drive(&mut s, ScreenEvent::Activate(FIELD));
    assert_eq!(keyboard(&drive(&mut s, ScreenEvent::Unmount)), vec![false]);
    // Back with the keyboard down is the page's own Back (the app pops it)
    assert_eq!(drive(&mut s, key(Key::Back)).len(), 0);
}

#[test]
fn the_field_and_the_button_are_named_and_walk_up_and_down() {
    let f = Fake::leak(&[], &[]);
    let s = create(f);
    let c = cx();
    let k = |elem| FocusKey { entry: ENTRY, elem };
    assert!(matches!(Focusable::<Fixture>::neighbour(&s, k(FIELD), Dir::Down, &c), Step::Move(to) if to == k(SUBMIT)));
    assert!(matches!(Focusable::<Fixture>::neighbour(&s, k(SUBMIT), Dir::Up, &c), Step::Move(to) if to == k(FIELD)));
    assert!(matches!(Focusable::<Fixture>::neighbour(&s, k(SUBMIT), Dir::Right, &c), Step::Edge));
    let submit = Focusable::<Fixture>::a11y(&s, &SUBMIT, &c).expect("a projection");
    assert_eq!(submit.label.as_deref(), Some(plx_os::i18n::msg::browse_jf_playlist_create()));
    assert_eq!(Screen::<Fixture>::name(&s), NAME_WORD);
}

#[test]
fn the_logical_state_holds_the_names_length_not_the_name() {
    let f = Fake::leak(&[], &[]);
    let mut s = create(f);
    drive(&mut s, ScreenEvent::Activate(FIELD));
    drive(&mut s, typed("Secret Mix"));
    let mut probe = String::new();
    LogicalState::probe(&s, &mut probe);
    assert!(!probe.contains("Secret"));
}

/// The button writes, so it names what it writes about (`playlist_name.submit` is pressed by name,
/// `tests/test_finnative_a11y.py`): the item a new playlist is made with, the playlist a rename renames.
/// The field writes nothing and names nothing.
#[test]
fn the_button_names_the_item_created_with_or_the_playlist_renamed() {
    let f = Fake::leak(&[], &[]);
    let c = cx();
    let subject = |s: &NameScreen, elem| Focusable::<Fixture>::a11y(s, &elem, &c).expect("a projection").subject.map(|s| s.into_owned());
    assert_eq!(subject(&create(f), SUBMIT).as_deref(), Some("42"));
    assert_eq!(subject(&rename(f), SUBMIT).as_deref(), Some("p1"));
    assert_eq!(subject(&create(f), FIELD), None);
}

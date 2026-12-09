//! **FinNative: the user's playlists' own screens** — the *Add to Playlist* picker, the page that names
//! a playlist (a new one, or a rename) and the *Edit Playlist* page. They exist only where the server
//! keeps playlists (`plx_plex::plex::playlists`, `None` on Plex): the rows and the hero control that
//! open them are offered there alone (`item_menu::finnative`, `detail::finnative_hero`).
//!
//! **One registry variant for every fork screen.** PlxNative's `registry.rs` knows these screens only as
//! `AppArg::Fin(`[`FinArg`]`)`, and each of its tables hands that variant here in one line: the id
//! ([`FinArg::screen_id`]), the heartbeat word and probe ([`FinArg::probe`]), the canonical write, the
//! mount ([`mount`]) and the a11y coverage table. A new FinNative screen is a new [`FinArg`] variant, not a
//! new registry arm.
//!
//! **What reaches the server is the backend's door, and only that.** Every read and edit goes through the
//! [`Playlists`] surface the mount hands each screen (`plx_plex::plex::playlists()`, the favourites'
//! pattern): a call answers from what is held and at most starts the backend's worker, and a landing wakes
//! the frame, which the screen's tick reads. A screen keeps that handle rather than asking for it again, so
//! its tests hand it a fake one.
//!
//! **How the screens reach each other.** The picker is a compact surface the application presents (the item
//! menu's row and the hero's control both commit `FinAction::AddToPlaylist`, `app::finnative`); the two pages
//! are pushed and popped on the page stack by the screens themselves (`Fx::Nav`), which is all a push is.

use plx_machine::machine::{Canon, EntryId, FocusKey, Host, LogicalState};
use plx_plex::plex::{EditState, EditTicket, Playlists};
use plx_ui::a11y::A11y;
use plx_ui::form::RowKey;
use plx_ui::screen::Screen;

use crate::registry::{AppArg, AppLike, ProbeKind};

pub mod edit;
pub mod name;
pub mod picker;

/// The hosts the playlist screens run under: the application's, whose page ops name an [`AppArg`].
pub trait PlaylistHost: AppLike + Host<Arg = AppArg> {}
impl<H: AppLike + Host<Arg = AppArg>> PlaylistHost for H {}

/// The backend's playlists as a screen holds them (`None`: the server keeps none, every read fails).
pub type Source = Option<&'static dyn Playlists>;

/// **Where the picker grows from** (`FinAction::AddToPlaylist`'s opener, which the item menu's commit or the
/// Detail hero's control fills in): the drawn rect of the card or the hero control (bit-preserving, as every
/// panel argument carries one), the page and the element that opener is (the page leaves it out of its pass;
/// the opener lift draws it), and whether it is a Detail hero control (the glass grows out of it,
/// `plx_ui::detail_layout::hero_host`) or a card (the glass stands beside it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At {
    pub anchor: [u32; 4],
    pub host: EntryId,
    pub focus: Option<FocusKey<u32>>,
    pub hero: bool,
}

/// Where `ticket`'s edit stands, as a screen follows it: `None` while the server has not answered,
/// `Some(true)` once it took the edit, `Some(false)` when it refused (or there is no backend to ask).
fn settled(src: Source, ticket: EditTicket) -> Option<bool> {
    match src.map_or(EditState::Failed, |p| p.edit_state(ticket)) {
        EditState::Pending => None,
        EditState::Done => Some(true),
        EditState::Failed => Some(false),
    }
}

/// **A control that writes names what it writes about.** The picker's playlist rows (the item added), the
/// name page's button (the playlist renamed, or the item a new playlist is made with) and the Edit page's
/// entries, *Remove* and *Delete Playlist* (the entry's item, the playlist) each send a `PlaylistEdit`, so
/// their projection carries that key as its subject and a press by id must name it (`playlist_add.row.*`,
/// `playlist_name.submit`, `playlist_edit.row.*|remove|delete`: `SUBJECT_BEARING_FINNATIVE` in
/// `tools/a11y.py`). The one place a playlist screen sets a subject.
fn naming<'a>(a: A11y<'a>, rk: &str) -> A11y<'a> {
    if rk.is_empty() { a } else { a.with_subject(rk.to_owned()) }
}

/// The first focus key of a listed row (a playlist in the picker, an entry on the Edit page): clear of
/// the fixed rows'.
const LIST_KEY_BASE: u32 = 100;

/// **A listed row's focus key, first seen first served**, so a re-read that reorders the list, or a
/// move, moves no key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Keys(Vec<String>);

impl Keys {
    fn note<'a>(&mut self, ids: impl Iterator<Item = &'a str>) {
        for id in ids {
            if !self.0.iter().any(|seen| seen == id) {
                self.0.push(id.to_owned());
            }
        }
    }
    fn key_of(&self, id: &str) -> RowKey {
        RowKey(LIST_KEY_BASE + self.0.iter().position(|seen| seen == id).unwrap_or(0) as u32)
    }
}

/// *Add to Playlist*: the item (`rk`) and where the list grows from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerArg {
    pub rk: String,
    pub at: At,
}

/// The page that names a playlist: a new one holding `items`, or `playlist` renamed from `title`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameArg {
    Create { items: Vec<String> },
    Rename { playlist: String, title: String },
}

/// *Edit Playlist*: the playlist, and its title as the card showed it (the heading until the list answers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditArg {
    pub playlist: String,
    pub title: String,
}

/// **FinNative's screens, as `AppArg::Fin` carries them.**
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinArg {
    /// The *Add to Playlist* picker: a compact surface.
    AddTo(PickerArg),
    /// The name page: a page.
    Name(NameArg),
    /// The *Edit Playlist* page.
    Edit(EditArg),
}

/// The heartbeat words of the two pages (`route=`); the picker, a surface, is `overlay=` [`picker::WORD`].
pub const NAME_WORD: &str = "playlist_name";
pub const EDIT_WORD: &str = "playlist_edit";

impl FinArg {
    /// The screen's id (`ScreenArg::id`). FinNative's ids are allocated from 1000 up, clear of upstream's,
    /// which grow forward from 1: a merge never hands one of them to an upstream screen.
    pub const fn screen_id(&self) -> u32 {
        match self {
            FinArg::AddTo(_) => 1000,
            FinArg::Name(_) => 1001,
            FinArg::Edit(_) => 1002,
        }
    }

    /// The heartbeat word and the probe's schema (`AppArg::route_probe`): the picker is a surface (its word
    /// is `overlay=`'s, its `Screen::name`); the pages are ordinary screens, probed generically.
    pub const fn probe(&self) -> (&'static str, ProbeKind) {
        match self {
            FinArg::AddTo(_) => ("", ProbeKind::Surface),
            FinArg::Name(_) => (NAME_WORD, ProbeKind::Generic),
            FinArg::Edit(_) => (EDIT_WORD, ProbeKind::Generic),
        }
    }
}

/// The canonical tag of `AppArg::Fin` in a recorded state: like the ids, far above upstream's forward-allocated tags.
pub const CANON_TAG: u32 = 1000;

/// The recorded shape of [`FinArg`] and of the three screens' logical state. Descriptive: it is NOT part
/// of `registry::SCREEN_SHAPES` (adding it would move `SCREEN_SHAPES_PIN` and with it every committed
/// replay fixture), so a recording that reaches one of these screens is not graded on its shape.
pub const SHAPE: &str = "Fin{AddTo{rk:str,anchor:[u32;4],host:u32,focus:Option<{entry:u32,elem:u32}>,hero:bool},\
     Name{Create{items:[str]},Rename{playlist:str,title:str}},Edit{playlist:str,title:str}};\
     PlaylistPicker{arg,sel:u32,listed:u32,adding:Option<str>,failed:Option<str>,table:TableViewMotion};\
     PlaylistName{arg,len:u64,editing:bool,problem:bool,pending:bool,failed:bool};\
     PlaylistEdit{arg,mode:u32,sel:u32,entries:[str],pending:u32,failed:bool,confirm:bool}";

impl LogicalState for FinArg {
    fn write(&self, c: &mut Canon) {
        match self {
            FinArg::AddTo(arg) => {
                c.u32(0).str(&arg.rk);
                for bits in arg.at.anchor {
                    c.u32(bits);
                }
                c.u32(arg.at.host.0);
                match arg.at.focus {
                    Some(key) => { c.bool(true).u32(key.entry.0).u32(key.elem); }
                    None => { c.bool(false); }
                }
                c.bool(arg.at.hero);
            }
            FinArg::Name(NameArg::Create { items }) => {
                c.u32(1).u32(0).seq(items.len());
                for rk in items {
                    c.str(rk);
                }
            }
            FinArg::Name(NameArg::Rename { playlist, title }) => {
                c.u32(1).u32(1).str(playlist).str(title);
            }
            FinArg::Edit(arg) => {
                c.u32(2).str(&arg.playlist).str(&arg.title);
            }
        }
    }
    fn probe(&self, out: &mut String) {
        out.push_str("fin_arg");
    }
}

/// **The registry's mount arm**: each screen with the backend's playlists.
pub fn mount<H: PlaylistHost>(entry: EntryId, arg: &FinArg) -> Box<dyn Screen<H>> {
    let src = plx_plex::plex::playlists();
    match arg {
        FinArg::AddTo(arg) => Box::new(picker::PickerScreen::new(entry, arg.clone(), src)),
        FinArg::Name(arg) => Box::new(name::NameScreen::new(entry, arg.clone(), src)),
        FinArg::Edit(arg) => Box::new(edit::EditScreen::new(entry, arg.clone(), src)),
    }
}

/// One argument of each kind, for the registry's censuses (the a11y coverage table).
#[cfg(test)]
pub(crate) fn every_arg() -> Vec<FinArg> {
    vec![
        FinArg::AddTo(PickerArg { rk: "1".into(), at: At { anchor: [0; 4], host: EntryId(0), focus: None, hero: false } }),
        FinArg::Name(NameArg::Create { items: vec!["1".into()] }),
        FinArg::Edit(EditArg { playlist: "9".into(), title: "Mix".into() }),
    ]
}

/// The a11y coverage table's arm (`registry::a11y_coverage_tests::coverage`): the name and the mount that
/// runs the screen through `plx_ui::a11y::conformance`.
#[cfg(test)]
pub(crate) fn conformance(arg: &FinArg) -> (&'static str, fn() -> plx_ui::a11y::Namespaces) {
    match arg {
        FinArg::AddTo(_) => ("Fin::AddTo", picker::tests::picker_conforms),
        FinArg::Name(_) => ("Fin::Name", name::tests::name_conforms),
        FinArg::Edit(_) => ("Fin::Edit", edit::tests::edit_conforms),
    }
}

#[cfg(test)]
pub(crate) mod fake;

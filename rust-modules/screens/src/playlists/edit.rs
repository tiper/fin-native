//! **The *Edit Playlist* page** (from a playlist card's item menu): the playlist's entries in its order,
//! *Rename…* above them and *Delete Playlist* under them, on the shared table page (`TableScreen` over a
//! `FormTable`, the Settings pages' shape, standing on the page stack with its own ground).
//!
//! **An entry is changed from where it stands.** OK on an entry opens two rows under it, *Move* and
//! *Remove from Playlist* (Back, or focus going anywhere else, folds them away again): every entry
//! offers both, so the removal is found where the entry is. *Move* picks the entry up exactly as the
//! Library order page does (`RowMove`): Up and Down carry it through the list, OK puts it down (one
//! `PlaylistEdit::Move`, and only when its place changed), Back puts it back and changes nothing; Left
//! and Right are swallowed while it is held (`TableScreen::uncommitted`). *Delete Playlist* asks once
//! more ([`Mode::ConfirmDelete`]); a second OK deletes and the page closes once the server took it, any
//! other key keeps the playlist.
//!
//! **What the page shows runs ahead of the server, and says so when the server disagrees.** A move or a
//! removal changes the rows at once; the page then waits for the server's answer ([`Pending`]): once it
//! took the edit the entries are read again (`Playlists::refresh_entries`) and the page keeps its own
//! rows until that new answer differs from the one the edit was made on; when it refused, the rows the
//! edit was made on come back and the sentence beside the table says the change was not made. One edit
//! is in flight at a time.

use std::borrow::Cow;
use std::sync::Arc;

use plx_machine::machine::{
    Canon, Cx, Delivery, Edge, Effects, Enter, EntryId, FocusKey, FocusTarget, Fx, GroupId, Handled, InputEvent,
    InputKind, Key, LogicalState, Machine, NavOp, ScreenEvent,
};
use plx_machine::present::Provenance;
use plx_os::i18n::msg;
use plx_plex::plex::{EditTicket, PlaylistEdit, PlaylistEntry, Read};
use plx_ui::follow_copy::FollowCopy;
use plx_ui::form::{Activation, Form, FormId, FormSection, FormTable, RowKey, RowKind};
use plx_ui::frame::Budget;
use plx_ui::icons::Icon;
use plx_ui::route_screen::{RouteGround, RouteLayout};
use plx_ui::a11y::{A11y, A11yPath};
use plx_ui::screen::{At, Dir, DrawFrame, Focusable, GroupSpec, Placed, RenderStrategy, Screen, Step};
use plx_ui::table::{Row, RowMove};
use plx_ui::table_screen::{Header, TableScreen};
use plx_ui::{Painter, Rect};

use super::{settled, EditArg, FinArg, Keys, NameArg, PlaylistHost, Source, EDIT_WORD, LIST_KEY_BASE};
use crate::registry::AppArg;

const GROUP: GroupId = GroupId(0);

/// A row's identity: the fixed rows, an entry (by the server's entry id), and the two rows an opened
/// entry offers under it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum EditId {
    Rename,
    /// The one row that stands for the entries while they are read, or when they could not be.
    Status,
    Entry(String),
    Move,
    Remove,
    Delete,
}

impl FormId for EditId {
    /// The fixed rows' keys; an entry's is assigned by [`Keys`] (`item_keyed`), so it follows the entry.
    fn key(&self) -> RowKey {
        match self {
            EditId::Rename => RowKey(1),
            EditId::Move => RowKey(2),
            EditId::Remove => RowKey(3),
            EditId::Delete => RowKey(4),
            EditId::Status => RowKey(5),
            EditId::Entry(_) => RowKey(LIST_KEY_BASE),
        }
    }
    fn a11y(&self) -> Option<&'static str> {
        match self {
            EditId::Rename => Some("rename"),
            EditId::Move => Some("move"),
            EditId::Remove => Some("remove"),
            EditId::Delete => Some("delete"),
            EditId::Status => Some("status"),
            // one row per entry: the position names each (`row.<i>`)
            EditId::Entry(_) => None,
        }
    }
}

/// `id`'s focus key: an entry's follows the entry ([`Keys`]), the fixed rows' are their own.
fn key_of(keys: &Keys, id: &EditId) -> RowKey {
    match id {
        EditId::Entry(entry) => keys.key_of(entry),
        _ => id.key(),
    }
}

/// One entry as the page shows it: its id, its title and what tells it apart (a film's year, an
/// episode's show and place in it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Shown {
    pub(super) entry: String,
    /// The item the entry is: what a press that moves or removes it names ([`super::naming`]).
    pub(super) rk: String,
    pub(super) title: String,
    pub(super) detail: String,
}

impl Shown {
    pub(super) fn of(e: &PlaylistEntry) -> Self {
        let item = &e.item;
        let detail = match item.kind.as_str() {
            "episode" => {
                let address = plx_ui::fmt::episode_address(item.parent_index.unwrap_or(0), item.index);
                if item.grandparent_title.is_empty() { address } else { format!("{} · {address}", item.grandparent_title) }
            }
            _ if item.year > 0 => item.year.to_string(),
            _ => String::new(),
        };
        Self { entry: e.entry.clone(), rk: item.rating_key.clone(), title: item.title.clone(), detail }
    }
}

/// **What the page is doing**: the one lifecycle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Idle,
    /// OK was pressed on this entry: *Move* and *Remove* stand under it.
    Choosing(String),
    /// `lifted` is held; `before` is the order it was picked up from (Back restores it, a drop that
    /// changed nothing compares with it).
    Moving { lifted: String, before: Vec<Shown> },
    /// OK was pressed on *Delete Playlist*: a second OK deletes, any other key keeps the playlist.
    ConfirmDelete,
}

/// The edit in flight, and what to put back if the server refuses it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pending {
    Rows { ticket: EditTicket, before: Vec<Shown> },
    Delete(EditTicket),
}

impl Pending {
    fn ticket(&self) -> EditTicket {
        match self {
            Pending::Rows { ticket, .. } | Pending::Delete(ticket) => *ticket,
        }
    }
}

/// The page's rows: *Rename…*, the entries (an opened one with its two rows under it), *Delete Playlist*.
fn edit_form(
    arg: &EditArg, title: &str, answer: &Read<Vec<Shown>>, shown: &[Shown], mode: &Mode, keys: &Keys, busy: bool,
) -> Form<EditId, EditId, AppArg> {
    let rename = FinArg::Name(NameArg::Rename { playlist: arg.playlist.clone(), title: title.to_owned() });
    let head = FormSection::new("").item(
        EditId::Rename,
        RowKind::Nav(AppArg::Fin(rename)),
        EditId::Rename,
        Row::new(msg::browse_jf_playlist_rename()),
    );
    let mut entries = FormSection::new("");
    let status = match answer {
        // placeholder-exempt: builds the row only; counted where drawn (EditScreen::draw, WorkingReadout)
        Read::Loading if shown.is_empty() => Some(msg::browse_jf_playlist_loading()),
        Read::Failed if shown.is_empty() => Some(msg::browse_jf_playlist_entries_failed()),
        _ => None,
    };
    if let Some(status) = status {
        entries = entries.item(EditId::Status, RowKind::Button, EditId::Status, Row::new(status)).disabled(true);
    }
    let n = shown.len();
    for (at, row) in shown.iter().enumerate() {
        let (can_up, can_down) = (at > 0, at + 1 < n);
        let moving = match mode {
            Mode::Moving { lifted, .. } if *lifted == row.entry => RowMove::Lifted { can_up, can_down },
            Mode::Moving { .. } => RowMove::Waiting,
            _ => RowMove::Off,
        };
        let id = EditId::Entry(row.entry.clone());
        let key = key_of(keys, &id);
        let mut label = Row::new(&row.title).server_label().moving(moving);
        if !row.detail.is_empty() {
            label = label.value(&row.detail).server_value();
        }
        entries = entries.item_keyed(id.clone(), key, RowKind::Button, id, label).disabled(busy && !matches!(mode, Mode::Moving { .. }));
        if matches!(mode, Mode::Choosing(open) if *open == row.entry) {
            entries = entries
                .item(EditId::Move, RowKind::Button, EditId::Move, Row::new(msg::browse_jf_playlist_move()).licon(Icon::Sort))
                .disabled(n < 2)
                .item(
                    EditId::Remove,
                    RowKind::Button,
                    EditId::Remove,
                    Row::new(msg::browse_jf_playlist_remove()).licon(Icon::Close).destructive(true),
                );
        }
    }
    let delete = FormSection::new("")
        .item(EditId::Delete, RowKind::Button, EditId::Delete, Row::new(msg::browse_jf_playlist_delete()).licon(Icon::Trash).destructive(true))
        .disabled(busy)
        .inert(matches!(mode, Mode::Moving { .. }));
    Form::new().section(head).section(entries).section(delete)
}

pub struct EditScreen {
    entry: EntryId,
    arg: EditArg,
    src: Source,
    /// The heading: the card's title until the list says another (a rename landed).
    title: String,
    answer: Read<Vec<Shown>>,
    /// The store's entries `answer` was made from: a frame that finds the same ones rebuilds nothing.
    read: Option<Arc<[PlaylistEntry]>>,
    /// The rows the page shows: the server's, or ahead of it while an edit is with it.
    shown: Vec<Shown>,
    mode: Mode,
    pending: Option<Pending>,
    /// The server's entry ids an edit was made on, while the page keeps its own rows until a new answer.
    awaiting: Option<Vec<String>>,
    /// The server refused the last edit (said beside the table until the next one).
    failed: bool,
    keys: Keys,
    form: FormTable<EditId, EditId, AppArg>,
    follow: FollowCopy,
    ground: RouteGround,
}

fn ids(rows: &[Shown]) -> Vec<String> {
    rows.iter().map(|row| row.entry.clone()).collect()
}

/// The entries as the store holds them now, as the page shows them; `None` when they are the very ones
/// `read` holds (the store answered nothing new, so there is nothing to rebuild).
fn reread(src: Source, playlist: &str, read: &mut Option<Arc<[PlaylistEntry]>>) -> Option<Read<Vec<Shown>>> {
    let now = src.map_or(Read::Failed, |p| p.entries(playlist));
    let list = match &now {
        Read::Ready(list) => Some(list),
        _ => None,
    };
    if let (Some(list), Some(held)) = (list, read.as_ref()) {
        if Arc::ptr_eq(held, list) {
            return None;
        }
    }
    *read = list.cloned();
    Some(now.map(|list| list.iter().map(Shown::of).collect()))
}

impl EditScreen {
    pub fn new(entry: EntryId, arg: EditArg, src: Source) -> Self {
        let mut read = None;
        let answer = reread(src, &arg.playlist, &mut read).unwrap_or(Read::Loading);
        let shown = match &answer {
            Read::Ready(rows) => rows.clone(),
            _ => Vec::new(),
        };
        let mut keys = Keys::default();
        keys.note(shown.iter().map(|row| row.entry.as_str()));
        let title = arg.title.clone();
        let mut page = Self {
            entry,
            arg,
            src,
            title,
            answer,
            read,
            shown,
            mode: Mode::Idle,
            pending: None,
            awaiting: None,
            failed: false,
            keys,
            form: FormTable::page(crate::registry::BAND),
            follow: FollowCopy::new(""),
            ground: RouteGround::new(),
        };
        let form = page.build();
        page.form.open(form, Some(&EditId::Rename));
        page.form.table.list_focused = true;
        page.follow = FollowCopy::new(&page.description());
        page
    }

    fn build(&self) -> Form<EditId, EditId, AppArg> {
        edit_form(&self.arg, &self.title, &self.answer, &self.shown, &self.mode, &self.keys, self.pending.is_some())
    }

    /// **The sentence beside the table**: what the page is doing, else what it can say of the entries.
    pub(super) fn description(&self) -> String {
        match &self.mode {
            Mode::Moving { lifted, .. } => {
                let title = self.shown.iter().find(|row| row.entry == *lifted).map_or("", |row| row.title.as_str());
                return msg::browse_jf_playlist_moving(title);
            }
            Mode::ConfirmDelete => return msg::browse_jf_playlist_delete_confirm().to_string(),
            _ => {}
        }
        if matches!(self.pending, Some(Pending::Delete(_))) {
            return msg::browse_jf_playlist_deleting().to_string();
        }
        if self.failed {
            return msg::browse_jf_playlist_edit_failed().to_string();
        }
        match &self.answer {
            // placeholder-exempt: builds the sentence only; counted where drawn (EditScreen::draw, WorkingReadout)
            Read::Loading if self.shown.is_empty() => msg::browse_jf_playlist_loading().to_string(),
            Read::Failed if self.shown.is_empty() => msg::browse_jf_playlist_entries_failed().to_string(),
            Read::Ready(_) if self.shown.is_empty() => msg::browse_jf_playlist_empty().to_string(),
            _ => msg::browse_jf_playlist_edit_copy().to_string(),
        }
    }

    /// Re-derive the rows, keeping the cursor on `keep` (else its row by identity), and the sentence.
    fn rebuild_keeping(&mut self, keep: Option<EditId>) {
        self.keys.note(self.shown.iter().map(|row| row.entry.as_str()));
        let keep = keep.or_else(|| match &self.mode {
            Mode::Moving { lifted, .. } => Some(EditId::Entry(lifted.clone())),
            _ => self.form.selected_id().cloned(),
        });
        let form = self.build();
        let list_focused = self.form.table.list_focused;
        self.form.set_sliding(form, keep.as_ref());
        self.form.table.list_focused = list_focused;
        self.follow.follow(&self.description());
    }

    fn rebuild(&mut self) {
        self.rebuild_keeping(None);
    }

    fn key_of(&self, id: &EditId) -> FocusKey<u32> {
        FocusKey { entry: self.entry, elem: key_of(&self.keys, id).0 }
    }

    /// Hand focus to `id`'s row (a row that just appeared, or the entry its rows folded back into).
    fn seat<H: PlaylistHost>(&self, id: &EditId, fx: &mut Effects<'_, H>) {
        let me = fx.from();
        let focus = FocusTarget::Elem(self.key_of(id));
        fx.push(Fx::Deliver(me, Delivery::Screen(ScreenEvent::Enter(Enter::Fresh { focus }))));
    }

    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.rebuild();
    }

    /// Send `edit`, remembering what to put back (`before`: the rows it changed; `None`: a delete). With
    /// no backend nothing is sent and `before` comes back.
    fn send(&mut self, edit: PlaylistEdit, before: Option<Vec<Shown>>) -> Result<(), Option<Vec<Shown>>> {
        let Some(src) = self.src else {
            self.failed = true;
            return Err(before);
        };
        let ticket = src.edit(edit);
        self.failed = false;
        self.pending = Some(match before {
            Some(before) => {
                self.awaiting = Some(match &self.answer {
                    Read::Ready(rows) => ids(rows),
                    _ => ids(&before),
                });
                Pending::Rows { ticket, before }
            }
            None => Pending::Delete(ticket),
        });
        Ok(())
    }

    /// OK (or a click) on a row, by what the page is doing.
    fn activate<H: PlaylistHost>(&mut self, key: u32, fx: &mut Effects<'_, H>) {
        let Some(index) = self.form.index_of_key(RowKey(key)) else { return };
        if let Mode::Moving { .. } = self.mode {
            self.drop_held();
            return;
        }
        // a disabled row (an entry while an edit is with the server, Delete then too) answers nothing
        let Some(activation) = self.form.activate(index) else { return };
        let action = match activation {
            Activation::Push(dest) => {
                self.mode = Mode::Idle;
                fx.push(Fx::Nav(NavOp::Push(dest)));
                return;
            }
            Activation::Action(action) => action,
        };
        match (self.mode.clone(), action) {
            (Mode::ConfirmDelete, EditId::Delete) => {
                if self.send(PlaylistEdit::Delete { playlist: self.arg.playlist.clone() }, None).is_ok() {
                    self.mode = Mode::Idle;
                }
                self.rebuild();
            }
            (_, EditId::Delete) => self.set_mode(Mode::ConfirmDelete),
            (Mode::Choosing(open), EditId::Entry(entry)) if open == entry => {
                // OK again on the opened entry folds its rows away
                self.set_mode(Mode::Idle);
            }
            (_, EditId::Entry(entry)) => {
                self.set_mode(Mode::Choosing(entry));
                self.seat(&EditId::Move, fx);
            }
            (Mode::Choosing(entry), EditId::Move) => {
                let before = self.shown.clone();
                self.set_mode(Mode::Moving { lifted: entry.clone(), before });
                self.seat(&EditId::Entry(entry), fx);
            }
            (Mode::Choosing(entry), EditId::Remove) => self.remove(entry, fx),
            _ => {}
        }
    }

    /// Remove `entry` from the rows and send the removal; focus goes to the entry that takes its place.
    fn remove<H: PlaylistHost>(&mut self, entry: String, fx: &mut Effects<'_, H>) {
        let Some(at) = self.shown.iter().position(|row| row.entry == entry) else { return };
        let before = self.shown.clone();
        if self.send(PlaylistEdit::Remove { playlist: self.arg.playlist.clone(), entry }, Some(before)).is_err() {
            self.set_mode(Mode::Idle);
            return;
        }
        self.shown.remove(at);
        self.mode = Mode::Idle;
        let next = self.shown.get(at).or_else(|| self.shown.last()).map_or(EditId::Rename, |row| EditId::Entry(row.entry.clone()));
        self.rebuild_keeping(Some(next.clone()));
        self.seat(&next, fx);
    }

    /// Put the held entry down: one move, and only when its place changed.
    fn drop_held(&mut self) {
        let Mode::Moving { lifted, before } = std::mem::replace(&mut self.mode, Mode::Idle) else { return };
        let from = before.iter().position(|row| row.entry == lifted);
        let to = self.shown.iter().position(|row| row.entry == lifted);
        match (from, to) {
            (Some(from), Some(to)) if from != to => {
                let edit = PlaylistEdit::Move { playlist: self.arg.playlist.clone(), entry: lifted.clone(), to };
                if let Err(Some(before)) = self.send(edit, Some(before)) {
                    self.shown = before;
                }
            }
            _ => self.shown = before,
        }
        self.rebuild_keeping(Some(EditId::Entry(lifted)));
    }

    /// Put the held entry back where it was picked up from and send nothing.
    fn restore_held(&mut self) {
        let Mode::Moving { lifted, before } = std::mem::replace(&mut self.mode, Mode::Idle) else { return };
        self.shown = before;
        self.rebuild_keeping(Some(EditId::Entry(lifted)));
    }

    /// Move the held entry one place (`-1` up, `1` down); at either end nothing moves.
    fn carry(&mut self, delta: isize) {
        let Mode::Moving { lifted, .. } = &self.mode else { return };
        let Some(at) = self.shown.iter().position(|row| row.entry == *lifted) else { return };
        let Some(to) = at.checked_add_signed(delta).filter(|to| *to < self.shown.len()) else { return };
        self.shown.swap(at, to);
        self.rebuild();
    }

    /// **The page's own answer to a key**, before the focus engine sees it.
    fn on_key<H: PlaylistHost>(&mut self, key: Key, edge: Edge, fx: &mut Effects<'_, H>) -> Handled {
        match &self.mode {
            Mode::Moving { .. } => match key {
                Key::Up => { self.carry(-1); Handled::Yes }
                Key::Down => { self.carry(1); Handled::Yes }
                Key::Left | Key::Right => Handled::Yes,
                Key::Back if edge == Edge::Down => { self.restore_held(); Handled::Yes }
                Key::Back => Handled::Yes,
                _ => Handled::No,
            },
            Mode::Choosing(entry) if key == Key::Back => {
                if edge == Edge::Down {
                    let back_to = EditId::Entry(entry.clone());
                    self.mode = Mode::Idle;
                    self.rebuild_keeping(Some(back_to.clone()));
                    self.seat(&back_to, fx);
                }
                Handled::Yes
            }
            // OK goes on to the press that activates Delete (the second OK); anything else keeps the playlist
            Mode::ConfirmDelete if key == Key::Ok => Handled::No,
            Mode::ConfirmDelete => {
                self.set_mode(Mode::Idle);
                if matches!(key, Key::Back) { Handled::Yes } else { Handled::No }
            }
            _ => {
                // the sentence about a refused edit lasts until the next key
                if self.failed && key != Key::Ok {
                    self.failed = false;
                    self.follow.follow(&self.description());
                }
                Handled::No
            }
        }
    }

    /// **Focus moved**: the table's selection follows; focus leaving an opened entry's rows folds them,
    /// focus leaving *Delete* withdraws the question, and focus off the held entry (a pointer over
    /// another part of the page) puts it back.
    fn focus_moved(&mut self, elem: u32) {
        let key = RowKey(elem);
        let on_table = self.form.index_of_key(key);
        if on_table.is_some() && !self.form.lands_on(key) {
            return;
        }
        self.form.note_engine_key(on_table.map(|_| key));
        match on_table {
            Some(i) => {
                self.form.table.sel = i as i32;
                self.form.table.list_focused = true;
            }
            None => self.form.table.list_focused = false,
        }
        let at = on_table.and_then(|i| self.form.id_at(i)).cloned();
        match (&self.mode, at) {
            (Mode::Moving { lifted, .. }, at) if !matches!(&at, Some(EditId::Entry(e)) if e == lifted) => self.restore_held(),
            (Mode::Choosing(open), at)
                if !matches!(&at, Some(EditId::Move | EditId::Remove)) && !matches!(&at, Some(EditId::Entry(e)) if e == open) =>
            {
                self.set_mode(Mode::Idle)
            }
            (Mode::ConfirmDelete, at) if at != Some(EditId::Delete) => self.set_mode(Mode::Idle),
            _ => {
                self.follow.follow(&self.description());
            }
        }
    }

    /// **One frame's reading of the backend**: the heading, the edit in flight and the entries.
    fn poll<H: PlaylistHost>(&mut self, fx: &mut Effects<'_, H>) -> bool {
        let Some(src) = self.src else { return false };
        let mut changed = false;
        if let Read::Ready(list) = src.list() {
            if let Some(p) = list.iter().find(|p| p.rk == self.arg.playlist) {
                if p.title != self.title {
                    self.title = p.title.clone();
                    changed = true;
                }
            }
        }
        if let Some(took) = self.pending.as_ref().and_then(|p| settled(self.src, p.ticket())) {
            changed = true;
            match (self.pending.take(), took) {
                (Some(Pending::Rows { .. }), true) => src.refresh_entries(&self.arg.playlist),
                (Some(Pending::Rows { before, .. }), false) => {
                    self.awaiting = None;
                    self.failed = true;
                    if !matches!(self.mode, Mode::Moving { .. }) {
                        self.shown = before;
                        self.mode = Mode::Idle;
                    }
                }
                (Some(Pending::Delete(_)), true) => {
                    fx.push(Fx::Nav(NavOp::Pop));
                    return true;
                }
                (Some(Pending::Delete(_)), false) => self.failed = true,
                (None, _) => {}
            }
        }
        if let Some(answer) = reread(self.src, &self.arg.playlist, &mut self.read) {
            if answer != self.answer {
                self.answer = answer;
                changed = true;
            }
        }
        // the rows follow the server's, unless an entry is held or open, or an edit's rows wait for a new answer
        if let Read::Ready(rows) = &self.answer {
            let new_answer =
                self.awaiting.as_ref().is_none_or(|was| !was.iter().eq(rows.iter().map(|row| &row.entry)));
            if new_answer && self.pending.is_none() {
                self.awaiting = None;
            }
            let free = matches!(self.mode, Mode::Idle | Mode::ConfirmDelete) && self.pending.is_none() && self.awaiting.is_none();
            if free && self.shown != *rows {
                self.shown = rows.clone();
                changed = true;
            }
            if let Mode::Choosing(entry) = &self.mode {
                if !self.shown.iter().any(|row| row.entry == *entry) {
                    self.mode = Mode::Idle;
                    changed = true;
                }
            }
        }
        if changed {
            self.rebuild();
        }
        changed
    }

    fn view<H: PlaylistHost>(&self) -> TableScreen<'_> {
        TableScreen::new(
            Header::new(RouteLayout::screen(), Some(msg::browse_jf_playlists()), &self.title, msg::browse_jf_playlist_edit_copy())
                .with_follow(&self.follow),
            &self.form.table,
            GROUP,
            self.entry,
        )
        .keyed(&self.form)
        .uncommitted(matches!(self.mode, Mode::Moving { .. }))
    }
}

impl<H: PlaylistHost> Machine<H> for EditScreen {
    type Ev = ScreenEvent<H>;
    fn step(&mut self, ev: &Self::Ev, _cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) -> Handled {
        match ev {
            // the entries are read again whenever the page opens: the rows show the last answer until it lands
            ScreenEvent::Mount => {
                if let Some(src) = self.src {
                    src.refresh_entries(&self.arg.playlist);
                }
                Handled::No
            }
            ScreenEvent::Tick(t) => {
                if self.poll(fx) {
                    fx.invalidate(Provenance::Input);
                }
                self.form.table.update(t.dt(), RouteLayout::screen().sectioned_table().h);
                self.follow.update(t.dt());
                Handled::Yes
            }
            ScreenEvent::FocusMoved { to, .. } => {
                self.focus_moved(to.elem);
                Handled::Yes
            }
            ScreenEvent::Activate(key) => {
                self.activate(*key, fx);
                fx.invalidate(Provenance::Input);
                Handled::Yes
            }
            ScreenEvent::Input(InputEvent { kind: InputKind::Key { key, edge, .. }, .. }) if *edge != Edge::Up => {
                let handled = self.on_key(*key, *edge, fx);
                fx.invalidate(Provenance::Input);
                handled
            }
            _ => Handled::No,
        }
    }
}

impl EditScreen {
    /// **What a press of `id` writes about**, when it writes: an entry (OK on the one held puts it down, a
    /// `PlaylistEdit::Move`) and *Remove* (the entry opened) name the entry's item, *Delete Playlist* the
    /// playlist; every other row writes nothing and names nothing.
    fn subject(&self, id: &EditId) -> Option<&str> {
        let item = |entry: &str| self.shown.iter().find(|row| row.entry == entry).map(|row| row.rk.as_str());
        match (id, &self.mode) {
            (EditId::Entry(entry), _) | (EditId::Remove, Mode::Choosing(entry)) => item(entry),
            (EditId::Delete, _) => Some(self.arg.playlist.as_str()),
            _ => None,
        }
    }
}

/// The table page's focus, by delegation to the view (`focusable_via_view!`'s shape), except that a row
/// that writes names what it writes about ([`EditScreen::subject`]).
impl<H: PlaylistHost> Focusable<H> for EditScreen {
    fn groups(&self, cx: &Cx<'_, H>, out: &mut Vec<GroupSpec>) {
        Focusable::<H>::groups(&self.view::<H>(), cx, out)
    }
    fn group_of(&self, key: &u32, cx: &Cx<'_, H>) -> Option<GroupId> {
        Focusable::<H>::group_of(&self.view::<H>(), key, cx)
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, cx: &Cx<'_, H>) -> Step<u32> {
        Focusable::<H>::neighbour(&self.view::<H>(), key, dir, cx)
    }
    fn place(&self, key: &u32, cx: &Cx<'_, H>, at: At) -> Option<Placed> {
        Focusable::<H>::place(&self.view::<H>(), key, cx, at)
    }
    fn reconcile(&self, want: FocusKey<u32>, cx: &Cx<'_, H>) -> FocusKey<u32> {
        Focusable::<H>::reconcile(&self.view::<H>(), want, cx)
    }
    fn seat(&self, g: GroupId, from: Placed, cx: &Cx<'_, H>) -> FocusKey<u32> {
        Focusable::<H>::seat(&self.view::<H>(), g, from, cx)
    }
    fn a11y(&self, key: &u32, cx: &Cx<'_, H>) -> Option<A11y<'_>> {
        let a = Focusable::<H>::a11y(&self.view::<H>(), key, cx).map(A11y::into_owned)?;
        let id = self.form.index_of_key(RowKey(*key)).and_then(|i| self.form.id_at(i));
        Some(match id.and_then(|id| self.subject(id)) {
            Some(rk) => super::naming(a, rk),
            None => a,
        })
    }
    fn a11y_elems(&self, g: GroupId, cx: &Cx<'_, H>, out: &mut Vec<u32>) {
        Focusable::<H>::a11y_elems(&self.view::<H>(), g, cx, out)
    }
    fn a11y_find(&self, path: &A11yPath, cx: &Cx<'_, H>) -> Option<u32> {
        Focusable::<H>::a11y_find(&self.view::<H>(), path, cx)
    }
}

impl<H: PlaylistHost> Screen<H> for EditScreen {
    fn name(&self) -> &'static str {
        EDIT_WORD
    }
    fn state(&self) -> &dyn LogicalState {
        self
    }
    fn crumb(&self, _: &Cx<'_, H>) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(msg::browse_jf_playlists()))
    }
    fn prepare(&mut self, _: &mut Budget, _: &Cx<'_, H>) {}
    fn draw(&mut self, f: &mut DrawFrame<'_, '_, H>) {
        // a page of the page stack stands on its own ground (the Settings sheet is not under it)
        self.ground.draw_default(Painter::root());
        if self.answer == Read::Loading && self.shown.is_empty() {
            plx_ui::placeholder::note(f.painter, plx_ui::placeholder::Reason::WorkingReadout, EDIT_WORD);
        }
        let mut v = self.view::<H>();
        plx_ui::screen::Part::<H>::draw(&mut v, f, Rect::FULL);
    }
    fn render(&self) -> RenderStrategy {
        RenderStrategy::Page
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

impl LogicalState for EditScreen {
    fn write(&self, c: &mut Canon) {
        FinArg::Edit(self.arg.clone()).write(c);
        c.u32(match &self.mode {
            Mode::Idle => 0,
            Mode::Choosing(_) => 1,
            Mode::Moving { .. } => 2,
            Mode::ConfirmDelete => 3,
        });
        c.u32(self.form.selected_key().map_or(0, |key| key.0));
        c.seq(self.shown.len());
        for row in &self.shown {
            c.str(&row.entry);
        }
        c.u32(match &self.pending {
            None => 0,
            Some(Pending::Rows { .. }) => 1,
            Some(Pending::Delete(_)) => 2,
        });
        c.bool(self.failed).bool(self.mode == Mode::ConfirmDelete);
    }
    fn probe(&self, out: &mut String) {
        out.push_str(&format!(
            "playlist_edit mode={:?} entries={} pending={} failed={}",
            self.mode,
            self.shown.len(),
            self.pending.is_some(),
            self.failed
        ));
    }
}

#[cfg(test)]
#[path = "edit_tests.rs"]
pub(crate) mod tests;

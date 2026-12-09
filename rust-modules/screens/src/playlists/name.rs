//! **The page that names a playlist**: a new one (*New Playlist*, from the picker's *New Playlist…*,
//! holding the item the picker was opened for) or a rename (*Rename Playlist*, from the Edit page's
//! *Rename…*, prefilled with the title).
//!
//! It is the sign-in form's shape at its smallest (`login::form`): one field the television's keyboard
//! types into (OK on it brings the keyboard up, OK or Back takes it down) and one button, *Create* or
//! *Save*, beside the narrative column that says what the page does. An empty name is refused in words
//! under the button; a name sent is one `PlaylistEdit` (`Create` or `Rename`), and the button says
//! *Saving…* until the server answers: the page closes (`NavOp::Pop`) once it took it and says it could
//! not when it refused, keeping what was typed.

use std::borrow::Cow;
use std::ffi::CStr;

use plx_machine::machine::{
    Canon, Cx, Delivery, Edge, Effects, EntryId, FocusKey, Fx, GroupId, Handled, InputKind, Key, LogicalState, Machine,
    NavOp, ScreenEvent, TextEdit,
};
use plx_machine::present::Provenance;
use plx_os::i18n::msg;
use plx_plex::plex::{EditTicket, PlaylistEdit};
use plx_ui::a11y::{A11y, A11yPath, Role, Seg};
use plx_ui::frame::Budget;
use plx_ui::route_screen::{RouteGround, RouteLayout};
use plx_ui::screen::{
    Activate, At, AxisMask, Dir, DrawFrame, EdgeRule, ElemKind, Focusable, GroupKind, GroupSpec, Hover, Placed,
    RenderStrategy, Screen, Seat, Step, Stop, TextEntry,
};
use plx_ui::text_buffer::TextBuffer;
use plx_ui::text_field::{TextField, FIELD_H};
use plx_ui::widgets::Button;
use plx_ui::{theme, Env, Painter, Rect, View};

use super::{settled, FinArg, NameArg, PlaylistHost, Source, NAME_WORD};

/// The name field and the button under it, in walk order.
pub const FIELD: u32 = 1;
pub const SUBMIT: u32 = 2;
const ELEMS: [u32; 2] = [FIELD, SUBMIT];
const GROUP: GroupId = GroupId(0);

/// The field's width: the content column, capped as the sign-in form's.
const FIELD_MAX_W: f32 = 820.0;

/// Why the page cannot send the name, or what became of the one it sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    Nothing,
    /// The field is empty.
    NeedName,
    /// The server refused the last one sent.
    Failed,
}

pub struct NameScreen {
    entry: EntryId,
    arg: NameArg,
    src: Source,
    text: TextBuffer,
    editing: bool,
    said: Said,
    /// The edit sent, until the server answers.
    pending: Option<EditTicket>,
    ground: RouteGround,
}

impl NameScreen {
    pub fn new(entry: EntryId, arg: NameArg, src: Source) -> Self {
        let prefill = match &arg {
            NameArg::Create { .. } => String::new(),
            NameArg::Rename { title, .. } => title.clone(),
        };
        let caret = prefill.len();
        Self {
            entry,
            arg,
            src,
            text: TextBuffer::new(prefill, caret),
            editing: false,
            said: Said::Nothing,
            pending: None,
            ground: RouteGround::new(),
        }
    }

    fn creating(&self) -> bool {
        matches!(self.arg, NameArg::Create { .. })
    }

    fn title(&self) -> &'static str {
        if self.creating() { msg::browse_jf_playlist_new_title() } else { msg::browse_jf_playlist_rename_title() }
    }

    fn copy(&self) -> &'static str {
        if self.creating() { msg::browse_jf_playlist_new_copy() } else { msg::browse_jf_playlist_rename_copy() }
    }

    /// The button's word: *Create* or *Save*, and *Saving…* while the name is with the server.
    fn button(&self) -> &'static CStr {
        match (self.pending.is_some(), self.creating()) {
            (true, _) => msg::browse_jf_playlist_saving_c(),
            (false, true) => msg::browse_jf_playlist_create_c(),
            (false, false) => msg::browse_jf_playlist_save_c(),
        }
    }

    /// The sentence under the button, if any.
    fn said(&self) -> Option<&'static str> {
        match self.said {
            Said::Nothing => None,
            Said::NeedName => Some(msg::browse_jf_playlist_need_name()),
            Said::Failed => Some(msg::browse_jf_playlist_save_failed()),
        }
    }

    /// The edit the name makes, or `None` when there is no name (the page then says so).
    pub(super) fn edit_for(&self) -> Option<PlaylistEdit> {
        let title = self.text.text().trim().to_owned();
        if title.is_empty() {
            return None;
        }
        Some(match &self.arg {
            NameArg::Create { items } => PlaylistEdit::Create { title, items: items.clone() },
            NameArg::Rename { playlist, .. } => PlaylistEdit::Rename { playlist: playlist.clone(), title },
        })
    }

    /// The field's and the button's rects: the one geometry focus, hit-testing and drawing share.
    fn rect(elem: u32, measure: &dyn plx_machine::machine::Measure) -> Option<Rect> {
        let layout = RouteLayout::screen();
        let w = layout.content.w.min(FIELD_MAX_W);
        let total = FIELD_H + theme::space::MD + layout.action.h;
        let x = layout.content.x;
        let top = (layout.content.cy() - total * 0.5).max(layout.content.y);
        match elem {
            FIELD => Some(Rect::new(x, top, w, FIELD_H)),
            SUBMIT => {
                // as wide as its widest label, so it does not resize between Create, Save and Saving
                let widest = [msg::browse_jf_playlist_create_c(), msg::browse_jf_playlist_save_c(), msg::browse_jf_playlist_saving_c()]
                    .into_iter()
                    .map(|label| Button::pill_w_measured(label, theme::size::BODY, false, None, measure))
                    .fold(0.0_f32, f32::max);
                Some(Rect::new(x, top + FIELD_H + theme::space::MD, widest, layout.action.h))
            }
            _ => None,
        }
    }

    /// The focus stop of `elem`: the field's plate, or the button's pill.
    fn stop_rect(elem: u32, measure: &dyn plx_machine::machine::Measure) -> Option<Rect> {
        let r = Self::rect(elem, measure)?;
        Some(if elem == FIELD { plx_ui::text_field::plate(r) } else { r })
    }

    /// Put the keyboard up (`true`) or down, sending the effect only when that changes.
    fn set_editing<H: PlaylistHost>(&mut self, editing: bool, fx: &mut Effects<'_, H>) {
        if self.editing == editing {
            return;
        }
        if editing {
            // the keyboard comes up with the caret at the end of what is there
            let text = self.text.text().to_owned();
            let caret = text.len();
            self.text = TextBuffer::new(text, caret);
        }
        self.editing = editing;
        let me = fx.from();
        fx.push(Fx::Deliver(me, Delivery::Keyboard { up: editing }));
        fx.invalidate(Provenance::Input);
    }

    fn type_edit(&mut self, edit: &TextEdit) {
        self.text.edit(edit);
        if self.said == Said::NeedName {
            self.said = Said::Nothing;
        }
    }

    /// *Create* / *Save*: send the name (one at a time), or say why it cannot be sent.
    fn submit<H: PlaylistHost>(&mut self, fx: &mut Effects<'_, H>) {
        if self.pending.is_some() {
            return;
        }
        self.set_editing(false, fx);
        self.said = match (self.edit_for(), self.src) {
            (None, _) => Said::NeedName,
            (Some(_), None) => Said::Failed,
            (Some(edit), Some(src)) => {
                self.pending = Some(src.edit(edit));
                Said::Nothing
            }
        };
        fx.invalidate(Provenance::Input);
    }

    /// One frame's reading of the edit in flight.
    fn poll<H: PlaylistHost>(&mut self, fx: &mut Effects<'_, H>) {
        let Some(took) = self.pending.and_then(|ticket| settled(self.src, ticket)) else { return };
        self.pending = None;
        if took {
            fx.push(Fx::Nav(NavOp::Pop));
        } else {
            self.said = Said::Failed;
            fx.invalidate(Provenance::Input);
        }
    }

    fn key(&self, elem: u32) -> FocusKey<u32> {
        FocusKey { entry: self.entry, elem }
    }

    /// The key's share of the page while the keyboard is up: the arrows that edit, OK and Back that take
    /// the keyboard down, Up and Down that leave the field (and take it down).
    fn on_key<H: PlaylistHost>(&mut self, key: Key, sym: u32, fx: &mut Effects<'_, H>) -> Handled {
        if !self.editing {
            return Handled::No;
        }
        let edit = match (key, sym) {
            (Key::Left, _) => Some(TextEdit::Left),
            (Key::Right, _) => Some(TextEdit::Right),
            (_, plx_ui::consts::SDLK_BACKSPACE) => Some(TextEdit::Backspace),
            (_, plx_ui::consts::SDLK_CLEAR) => Some(TextEdit::Clear),
            _ => None,
        };
        if let Some(edit) = edit {
            self.type_edit(&edit);
            fx.invalidate(Provenance::Input);
            return Handled::Yes;
        }
        match key {
            Key::Back | Key::Ok => {
                self.set_editing(false, fx);
                Handled::Yes
            }
            Key::Up | Key::Down => {
                self.set_editing(false, fx);
                Handled::No
            }
            _ => Handled::Yes,
        }
    }
}

impl<H: PlaylistHost> Machine<H> for NameScreen {
    type Ev = ScreenEvent<H>;
    fn step(&mut self, ev: &Self::Ev, _cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) -> Handled {
        match ev {
            ScreenEvent::Tick(_) => {
                self.poll(fx);
                Handled::Yes
            }
            ScreenEvent::FocusMoved { to, .. } => {
                if to.elem != FIELD {
                    self.set_editing(false, fx);
                }
                fx.invalidate(Provenance::Input);
                Handled::Yes
            }
            ScreenEvent::Activate(elem) => {
                match *elem {
                    FIELD => {
                        let up = !self.editing;
                        self.set_editing(up, fx);
                    }
                    SUBMIT => self.submit(fx),
                    _ => {}
                }
                Handled::Yes
            }
            ScreenEvent::Input(input) => match &input.kind {
                InputKind::SystemKeyboard(up) => {
                    // the television closed its keyboard itself: follow it
                    if !*up {
                        self.editing = false;
                        fx.invalidate(Provenance::Input);
                    }
                    Handled::Yes
                }
                InputKind::Text(edit) => {
                    if self.editing {
                        self.type_edit(edit);
                        fx.invalidate(Provenance::Input);
                    }
                    Handled::Yes
                }
                InputKind::Key { key, sym, edge, .. } if *edge != Edge::Up => self.on_key(*key, *sym, fx),
                _ => Handled::No,
            },
            ScreenEvent::WillLeave(_) | ScreenEvent::Cover | ScreenEvent::Suspend | ScreenEvent::Unmount => {
                self.set_editing(false, fx);
                Handled::No
            }
            _ => Handled::No,
        }
    }
}

impl<H: PlaylistHost> Focusable<H> for NameScreen {
    fn groups(&self, cx: &Cx<'_, H>, out: &mut Vec<GroupSpec>) {
        let extent = ELEMS
            .iter()
            .filter_map(|&e| Self::stop_rect(e, cx.measure))
            .reduce(|a, b| a.union(b))
            .unwrap_or(Rect::FULL);
        out.push(GroupSpec {
            id: GROUP,
            kind: GroupKind::Free,
            seat: Seat::First,
            reachable: AxisMask::BOTH,
            edge: [EdgeRule::Stop; 4],
            extent,
            len: ELEMS.len(),
            elem: ElemKind::Bare,
        });
    }
    fn group_of(&self, elem: &u32, _: &Cx<'_, H>) -> Option<GroupId> {
        ELEMS.contains(elem).then_some(GROUP)
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, _: &Cx<'_, H>) -> Step<u32> {
        match (key.elem, dir) {
            (FIELD, Dir::Down) => Step::Move(self.key(SUBMIT)),
            (SUBMIT, Dir::Up) => Step::Move(self.key(FIELD)),
            _ => Step::Edge,
        }
    }
    fn place(&self, elem: &u32, cx: &Cx<'_, H>, _: At) -> Option<Placed> {
        let index = ELEMS.iter().position(|e| e == elem)?;
        let rect = Self::stop_rect(*elem, cx.measure)?;
        Some(Placed { rect, rest_rect: rect, clip: Rect::FULL, index: Some(index as u32) })
    }
    fn reconcile(&self, want: FocusKey<u32>, _: &Cx<'_, H>) -> FocusKey<u32> {
        if want.entry == self.entry && ELEMS.contains(&want.elem) { want } else { self.key(FIELD) }
    }
    fn seat(&self, _: GroupId, _: Placed, _: &Cx<'_, H>) -> FocusKey<u32> {
        self.key(FIELD)
    }
    /// `field` (the name) and `submit` (*Create* / *Save*). The button writes, so it names what it writes
    /// about ([`super::naming`]): the playlist a rename renames, or the item a new playlist is made with.
    fn a11y(&self, elem: &u32, _: &Cx<'_, H>) -> Option<A11y<'_>> {
        let (word, role, label) = match *elem {
            FIELD => ("field", Role::Field, msg::browse_jf_playlist_name_c()),
            SUBMIT => ("submit", Role::Button, self.button()),
            _ => return None,
        };
        let a = A11y::new(A11yPath::new().name(word), role);
        let a = match label.to_str() {
            Ok(text) => a.with_label(text),
            Err(_) => a,
        };
        Some(if *elem != SUBMIT {
            a
        } else {
            match &self.arg {
                NameArg::Create { items } => super::naming(a, items.first().map_or("", String::as_str)),
                NameArg::Rename { playlist, .. } => super::naming(a, playlist),
            }
        })
    }
    fn a11y_elems(&self, g: GroupId, _: &Cx<'_, H>, out: &mut Vec<u32>) {
        if g == GROUP {
            out.extend(ELEMS);
        }
    }
    fn a11y_find(&self, path: &A11yPath, _: &Cx<'_, H>) -> Option<u32> {
        let mut segs = path.segs();
        match (segs.next(), segs.next()) {
            (Some(Seg::Name("field")), None) => Some(FIELD),
            (Some(Seg::Name("submit")), None) => Some(SUBMIT),
            _ => None,
        }
    }
}

impl<H: PlaylistHost> Screen<H> for NameScreen {
    fn name(&self) -> &'static str {
        NAME_WORD
    }
    fn state(&self) -> &dyn LogicalState {
        self
    }
    fn crumb(&self, _: &Cx<'_, H>) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(msg::browse_jf_playlists()))
    }
    fn prepare(&mut self, _: &mut Budget, _: &Cx<'_, H>) {}
    fn draw(&mut self, f: &mut DrawFrame<'_, '_, H>) {
        let p = f.painter;
        // `Painter::root()` for the ground, as the sign-in page's: the wash must not ride the page's cascade
        self.ground.draw_default(Painter::root());
        let focus = f.focus.current.filter(|k| k.entry == self.entry).map(|k| k.elem);
        let measure = f.measure;
        let layout = RouteLayout::screen();
        layout.draw_narrative(p, Some(msg::browse_jf_playlists()), self.title(), self.copy(), measure);
        if let Some(rect) = Self::rect(FIELD, measure) {
            TextField::new(msg::browse_jf_playlist_name_c(), self.text.text())
                .caret(self.text.caret())
                .hot(if focus == Some(FIELD) { 1.0 } else { 0.0 })
                .editing(self.editing, true)
                .draw(p, rect, measure);
        }
        if let Some(rect) = Self::rect(SUBMIT, measure) {
            let scale = if focus == Some(SUBMIT) { f.press.scale } else { 1.0 };
            Button::new(self.button().as_ptr(), theme::size::BODY, rect)
                .focused(focus == Some(SUBMIT))
                .scale(scale)
                .draw(&Env::inert(), p);
            if let Some(said) = self.said() {
                let y = rect.y + rect.h + theme::space::MD;
                let w = Self::rect(FIELD, measure).map_or(rect.w, |r| r.w);
                plx_ui::text_view::TextView::new(said, theme::size::BODY, theme::TEXT_SECONDARY)
                    .with_measure(measure)
                    .draw(p, Rect::new(rect.x, y, w, theme::size::BODY as f32 * 3.0));
            }
        }
        for elem in ELEMS {
            if let Some(rect) = Self::stop_rect(elem, measure) {
                let key = self.key(elem);
                f.stop(p, Stop { key, rect, rest_rect: rect, clip: Rect::FULL, hover: Hover::Focus, activate: Activate::Direct });
            }
        }
    }
    fn render(&self) -> RenderStrategy {
        RenderStrategy::Page
    }
    fn text_entry(&self) -> TextEntry {
        if self.editing { TextEntry::Plain } else { TextEntry::None }
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

impl LogicalState for NameScreen {
    /// The name's length only: what a person typed is theirs.
    fn write(&self, c: &mut Canon) {
        FinArg::Name(self.arg.clone()).write(c);
        c.u64(self.text.text().len() as u64)
            .bool(self.editing)
            .bool(self.said == Said::NeedName)
            .bool(self.pending.is_some())
            .bool(self.said == Said::Failed);
    }
    fn probe(&self, out: &mut String) {
        out.push_str(&format!(
            "playlist_name editing={} pending={} said={:?}",
            self.editing,
            self.pending.is_some(),
            self.said
        ));
    }
}

#[cfg(test)]
#[path = "name_tests.rs"]
pub(crate) mod tests;

//! FinNative: **Join room** lists the server's SyncPlay groups instead of asking for a code. The list is
//! read again each time the page opens (the last one read stands until the new answer lands); OK on a
//! room asks to join it by its id, the page says *Joining…* or the refusal under the list, and goes back
//! to Watch Party once the room is joined, as the code page does.

use std::borrow::Cow;

use plx_appkit::watch_party::{Asked, Failure, PartyView, Phase, WatchPartyReq};
use plx_jellyfin::jellyfin::syncplay::{Group, Listing};
use plx_machine::machine::{
    Canon, Cx, Effects, EntryId, FocusKey, Fx, GroupId, Handled, LogicalState, Machine, NavOp,
};
use plx_os::i18n::msg;
use plx_ui::a11y::{A11y, A11yPath};
use plx_ui::form::{Activation, Form, FormId, FormSection, FormTable, RowKey, RowKind};
use plx_ui::frame::Budget;
use plx_ui::route_screen::RouteLayout;
use plx_ui::screen::{
    At, Dir, DrawFrame, FocusSource, Focusable, GroupSpec, HitSource, Part, Placed, RenderStrategy, Screen, ScreenEvent,
    Step,
};
use plx_ui::table::Row;
use plx_ui::table_screen::{Header, TableScreen};
use plx_ui::Rect;

use super::super::family::{form_focus, InnerHost, SettingsPage};
use super::super::registry::{word, AppFx, BAND};

/// Where the list comes from: the server's, or a test's.
pub(crate) type Source = fn(again: bool) -> Listing;

const ROOM_KEYS: u32 = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RoomRow {
    Status,
    Room(u32),
}

impl FormId for RoomRow {
    fn key(&self) -> RowKey {
        match self {
            RoomRow::Status => RowKey(0),
            RoomRow::Room(index) => RowKey(ROOM_KEYS + index),
        }
    }
    fn a11y(&self) -> Option<&'static str> {
        match self {
            RoomRow::Status => Some("status"),
            // one row per room: the position names each (`row.<i>`)
            RoomRow::Room(_) => None,
        }
    }
}

/// The page's rows, a pure function of the list and what the page says under it.
pub(crate) fn rooms_form(listing: &Listing, said: Option<&str>) -> Form<RoomRow, String, SettingsPage> {
    let mut section = FormSection::new(msg::watch_party_room_section());
    let status = match listing {
        // placeholder-exempt: a disabled row saying the list is being read, not a stand-in for its rows
        Listing::Loading => Some(msg::watch_party_jf_rooms_loading()),
        Listing::Failed => Some(msg::watch_party_jf_rooms_failed()),
        Listing::Ready(groups) if groups.is_empty() => Some(msg::watch_party_jf_rooms_empty()),
        Listing::Ready(_) => None,
    };
    if let Some(status) = status {
        section = section.item(RoomRow::Status, RowKind::Button, String::new(), Row::new(status)).disabled(true);
    }
    if let Listing::Ready(groups) = listing {
        for (index, Group { id, name, people, .. }) in groups.iter().enumerate() {
            let row = Row::new(name).server_label().value(msg::watch_party_people(people.len() as i64));
            section = section.item(RoomRow::Room(index as u32), RowKind::Button, id.clone(), row);
        }
    }
    if let Some(said) = said {
        section = section.note(said);
    }
    Form::new().section(section)
}

#[derive(Default)]
struct RoomsState {
    sel: u32,
    rooms: u32,
    joining: bool,
}

impl LogicalState for RoomsState {
    fn write(&self, w: &mut Canon) {
        w.u32(self.sel).u32(self.rooms).bool(self.joining);
    }
    fn probe(&self, out: &mut String) {
        out.push_str(&format!("watch-party-rooms sel={} rooms={} joining={}", self.sel, self.rooms, self.joining));
    }
}

pub struct RoomsPage {
    entry: EntryId,
    source: Source,
    form: FormTable<RoomRow, String, SettingsPage>,
    listing: Listing,
    said: Option<&'static str>,
    sent: bool,
    shown: Option<Failure>,
    left: bool,
    state: RoomsState,
}

impl RoomsPage {
    pub fn new(entry: EntryId, source: Source) -> Self {
        let listing = source(true);
        let mut form = FormTable::page(BAND);
        form.set(rooms_form(&listing, None), None);
        form.table.list_focused = true;
        let state = RoomsState { rooms: rooms_in(&listing), ..RoomsState::default() };
        Self { entry, source, form, listing, said: None, sent: false, shown: None, left: false, state }
    }

    fn view(&self) -> TableScreen<'_> {
        let header = Header::new(RouteLayout::screen(), Some(msg::watch_party_title()), msg::watch_party_join_title(), msg::watch_party_join_copy());
        TableScreen::new(header, &self.form.table, GroupId(0), self.entry).keyed(&self.form)
    }

    /// Goes back once the room is joined, and keeps what the page says in step with the join.
    fn landed(&mut self, view: &PartyView, fx: &mut Effects<'_, InnerHost>) {
        if self.left {
            return;
        }
        if view.in_room() {
            self.left = true;
            fx.push(Fx::Nav(NavOp::Pop));
            return;
        }
        let failure = view.failure.filter(|failure| failure.asked == Asked::Join);
        if failure.is_some() && failure != self.shown {
            self.sent = false;
        }
        self.shown = failure;
        self.state.joining = self.sent && view.phase == Phase::Connecting;
    }

    fn message(&self) -> Option<&'static str> {
        if self.state.joining {
            return Some(msg::watch_party_joining());
        }
        self.shown.map(|failure| super::join_refusal(failure.refusal))
    }

    fn refresh(&mut self, listing: Listing, said: Option<&'static str>) -> bool {
        if listing == self.listing && said == self.said {
            return false;
        }
        let held = self.form.selected_id().copied();
        self.form.set(rooms_form(&listing, said), held.as_ref());
        self.state.rooms = rooms_in(&listing);
        self.listing = listing;
        self.said = said;
        true
    }

    fn join(&mut self, key: u32, fx: &mut Effects<'_, InnerHost>) {
        let Some(index) = self.form.index_of_key(RowKey(key)) else { return };
        if let Some(Activation::Action(group)) = self.form.activate(index).filter(|_| !self.state.joining) {
            self.sent = true;
            self.shown = None;
            fx.push(Fx::App(AppFx::WatchParty(WatchPartyReq::Join { code: group })));
        }
    }
}

fn rooms_in(listing: &Listing) -> u32 {
    match listing {
        Listing::Ready(groups) => groups.len() as u32,
        Listing::Loading | Listing::Failed => 0,
    }
}

impl Machine<InnerHost> for RoomsPage {
    type Ev = ScreenEvent<InnerHost>;
    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, InnerHost>, fx: &mut Effects<'_, InnerHost>) -> Handled {
        match ev {
            ScreenEvent::Tick(t) => {
                let view = cx.views.inputs.watch_party.clone();
                self.landed(&view, fx);
                if self.refresh((self.source)(false), self.message()) {
                    fx.invalidate(plx_machine::present::Provenance::Input);
                }
                self.form.table.update(t.dt(), RouteLayout::screen().sectioned_table().h);
                Handled::Yes
            }
            ScreenEvent::FocusMoved { to, .. } => {
                form_focus(&mut self.form, to.elem);
                self.state.sel = self.form.selected_key().map_or(0, |key| key.0);
                Handled::Yes
            }
            ScreenEvent::Activate(key) => {
                self.join(*key, fx);
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

impl Focusable<InnerHost> for RoomsPage {
    fn groups(&self, cx: &Cx<'_, InnerHost>, out: &mut Vec<GroupSpec>) {
        Focusable::<InnerHost>::groups(&self.view(), cx, out)
    }
    fn group_of(&self, key: &u32, cx: &Cx<'_, InnerHost>) -> Option<GroupId> {
        Focusable::<InnerHost>::group_of(&self.view(), key, cx)
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, cx: &Cx<'_, InnerHost>) -> Step<u32> {
        Focusable::<InnerHost>::neighbour(&self.view(), key, dir, cx)
    }
    fn place(&self, key: &u32, cx: &Cx<'_, InnerHost>, at: At) -> Option<Placed> {
        Focusable::<InnerHost>::place(&self.view(), key, cx, at)
    }
    fn reconcile(&self, want: FocusKey<u32>, cx: &Cx<'_, InnerHost>) -> FocusKey<u32> {
        Focusable::<InnerHost>::reconcile(&self.view(), want, cx)
    }
    fn seat(&self, g: GroupId, from: Placed, cx: &Cx<'_, InnerHost>) -> FocusKey<u32> {
        Focusable::<InnerHost>::seat(&self.view(), g, from, cx)
    }
    fn a11y(&self, key: &u32, cx: &Cx<'_, InnerHost>) -> Option<A11y<'_>> {
        Focusable::<InnerHost>::a11y(&self.view(), key, cx).map(A11y::into_owned)
    }
    fn a11y_elems(&self, g: GroupId, cx: &Cx<'_, InnerHost>, out: &mut Vec<u32>) {
        Focusable::<InnerHost>::a11y_elems(&self.view(), g, cx, out)
    }
    fn a11y_find(&self, path: &A11yPath, cx: &Cx<'_, InnerHost>) -> Option<u32> {
        Focusable::<InnerHost>::a11y_find(&self.view(), path, cx)
    }
}

impl Screen<InnerHost> for RoomsPage {
    fn name(&self) -> &'static str {
        word::WATCH_PARTY_JOIN
    }
    fn state(&self) -> &dyn LogicalState {
        &self.state
    }
    fn crumb(&self, _cx: &Cx<'_, InnerHost>) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(msg::watch_party_title()))
    }
    fn prepare(&mut self, _b: &mut Budget, _cx: &Cx<'_, InnerHost>) {}
    fn draw(&mut self, f: &mut DrawFrame<'_, '_, InnerHost>) {
        let mut v = self.view();
        Part::<InnerHost>::draw(&mut v, f, Rect::FULL);
    }
    fn render(&self) -> RenderStrategy {
        RenderStrategy::Page
    }
    fn focus_source(&self) -> FocusSource {
        FocusSource::Engine
    }
    fn hit_source(&self) -> HitSource {
        HitSource::Engine
    }
}

#[cfg(test)]
#[path = "finnative_tests.rs"]
mod tests;

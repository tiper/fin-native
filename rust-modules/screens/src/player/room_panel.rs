use std::sync::Arc;

use plx_appkit::watch_party::{PartyView, Phase, RoomAsk, WatchPartyReq};
use plx_machine::machine::GroupId;
use plx_os::i18n::msg;
use plx_ui::a11y::{A11y, A11yPath};
use plx_ui::geom::IndexElem;
use plx_ui::icons::Icon;
use plx_ui::form::{Form, FormId, FormSection, RowKey, RowKind};
use plx_ui::menu::{Class, Event, Host, Menu, Out, Page, Shade};
use plx_ui::page_stack::{popover_a11y, popover_a11y_elems};
use plx_ui::table::{Row, Section};
use plx_ui::Rect;


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RoomRow {
    Create,
    Person(u8),
    Control,
    Lock,
    Leave,
    End,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RoomAct {
    Create,
    Person(u8),
    Control,
    Lock,
    Leave,
    End,
}

impl FormId for RoomRow {
    fn key(&self) -> RowKey {
        RowKey(match self {
            RoomRow::Create => 1,
            RoomRow::Control => 2,
            RoomRow::Lock => 3,
            RoomRow::Leave => 4,
            RoomRow::End => 5,
            RoomRow::Person(index) => 100 + u32::from(*index),
        })
    }
}

impl RoomRow {
    fn a11y_path(&self) -> A11yPath {
        let path = A11yPath::new();
        match self {
            RoomRow::Create => path.name("create"),
            RoomRow::Person(index) => path.name("person").index(usize::from(*index)),
            RoomRow::Control => path.name("control"),
            RoomRow::Lock => path.name("lock"),
            RoomRow::Leave => path.name("leave"),
            RoomRow::End => path.name("end"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Press {
    Room(WatchPartyReq),
    Ask(RoomAsk),
}

type RoomForm = Form<RoomRow, RoomAct, ()>;

pub fn panel_form(view: &PartyView) -> RoomForm {
    let title = msg::watch_party_title();
    if !view.in_room() {
        let connecting = view.phase == Phase::Connecting;
        let mut section = FormSection::new(title)
            .item(RoomRow::Create, RowKind::Button, RoomAct::Create, Row::new(msg::watch_party_create()))
            .inert(connecting);
        if connecting {
            section = section.note(msg::watch_party_connecting());
        }
        return Form::new().section(section);
    }
    let mut head = FormSection::from_head(Section::new(title).accessory(view.code.clone()));
    if view.phase == Phase::Reconnecting {
        head = head.note(msg::watch_party_reconnecting());
    }
    let mut people = FormSection::new(msg::watch_party_people_section(view.people.len() as i64));
    for (index, person) in view.people.iter().enumerate() {
        let mut row = Row::new(plx_appkit::watch_party::person_label(person));
        if person.host {
            row = row.licon(Icon::Star);
        }
        if let Some(status) = person.status {
            row = row.value(plx_appkit::watch_party::status_text(status));
        }
        let index = index.min(u8::MAX as usize) as u8;
        people = people.item(RoomRow::Person(index), RowKind::Button, RoomAct::Person(index), row).inert(!plx_appkit::watch_party::makes_host(view, person));
    }
    if !view.host {
        people = people.separator().item(RoomRow::Leave, RowKind::Button, RoomAct::Leave, Row::new(msg::watch_party_leave()));
        return Form::new().section(head).section(people);
    }
    let controls = FormSection::new(msg::watch_party_room_section())
        .item(RoomRow::Control, RowKind::Toggle, RoomAct::Control, Row::new(msg::watch_party_everyone_controls()).toggle(view.everyone_controls))
        .item(RoomRow::Lock, RowKind::Toggle, RoomAct::Lock, Row::new(msg::watch_party_lock()).toggle(view.locked))
        .separator()
        .item(RoomRow::End, RowKind::Button, RoomAct::End, Row::new(msg::watch_party_end()).licon(Icon::Close).danger());
    Form::new().section(head).section(people).section(controls)
}

pub fn press_of(act: RoomAct, view: &PartyView) -> Option<Press> {
    Some(match act {
        RoomAct::Create if view.notice_due => Press::Ask(RoomAsk::Notice),
        RoomAct::Create => Press::Room(WatchPartyReq::Create),
        RoomAct::Person(index) => {
            let person = view.people.get(usize::from(index)).filter(|person| plx_appkit::watch_party::makes_host(view, person))?;
            Press::Ask(RoomAsk::MakeHost { peer: person.peer.clone(), name: person.name.clone() })
        }
        RoomAct::Control => Press::Room(WatchPartyReq::EveryoneControls(!view.everyone_controls)),
        RoomAct::Lock => Press::Room(WatchPartyReq::Lock(!view.locked)),
        RoomAct::Leave => Press::Room(WatchPartyReq::Leave),
        RoomAct::End => Press::Room(WatchPartyReq::End),
    })
}

fn build(view: &PartyView, page: Option<()>) -> Option<Page<RoomRow, RoomAct, ()>> {
    page.is_none().then(|| Page::root(panel_form(view)))
}

pub struct RoomMenuState {
    view: Arc<PartyView>,
    menu: Menu<(), RoomRow, RoomAct>,
}

impl RoomMenuState {
    pub fn new(view: Arc<PartyView>, anchor: Rect) -> Self {
        let host = Host::Video {
            anchor: [anchor.x, anchor.y, anchor.w, anchor.h].map(f32::to_bits),
            placement: plx_ui::popover::Placement::PLAYER_MENU,
            shade: Shade::Sheet,
            need_h: None,
        };
        let mut menu = Menu::new(host, Class::Action, plx_ui::table_screen::BAND_BASE);
        menu.step(Event::ReplaceRoot { slide: None }, &mut |page| build(&view, page));
        Self { view, menu }
    }

    pub fn step(&mut self, ev: Event<'_, RoomRow>) -> Out<RoomAct> {
        let view = &self.view;
        self.menu.step(ev, &mut |page| build(view, page))
    }

    pub fn refresh(&mut self, view: &Arc<PartyView>) -> bool {
        if **view == *self.view {
            return false;
        }
        self.view = Arc::clone(view);
        self.step(Event::Refresh { keep: None });
        true
    }

    pub fn update(&mut self, dt: f32, measure: &dyn plx_machine::machine::Measure, view: &Arc<PartyView>) {
        self.refresh(view);
        self.step(Event::Tick { dt, measure, focus: None });
    }

    pub fn view(&self) -> &PartyView {
        &self.view
    }

    pub fn menu(&self) -> &Menu<(), RoomRow, RoomAct> {
        &self.menu
    }

    /// Enable the shared morph animation from the player HUD button `opener`.
    pub fn set_morph_opener(&mut self, opener: Rect, fill: Option<[f32; 4]>) {
        self.menu.set_video_morph(opener, fill);
    }

    /// Track the live drawn rect of the HUD button this menu morphed from (`Screen::opener_rect`).
    pub fn track_opener(&mut self, drawn: Rect) {
        self.menu.track_opener(drawn);
    }

    pub fn sel(&self) -> i32 {
        self.menu.form().table.sel
    }

    pub fn canon(&self, c: &mut plx_machine::machine::Canon) {
        self.menu.stack_canon(c, |_| 0, |row| row.key().0);
        c.u32(self.menu.form().key_at(self.menu.form().table.sel.max(0) as usize).map_or(u32::MAX, |key| key.0));
    }

    pub fn a11y<E: IndexElem>(&self, key: &E) -> Option<A11y<'static>> {
        popover_a11y(self.menu.form(), key, RoomRow::a11y_path)
    }

    pub fn a11y_elems<E: IndexElem>(&self, g: GroupId, group: GroupId, out: &mut Vec<E>) {
        popover_a11y_elems(self.menu.form(), g, group, out)
    }
}

#[cfg(test)]
#[path = "room_panel_tests.rs"]
mod tests;

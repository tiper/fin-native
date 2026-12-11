use plx_appkit::watch_party::{Here, PartyView, Status};
use plx_os::i18n::msg;
use plx_ui::follow_copy::PictureSlot;
use plx_ui::form::{Form, FormSection, RowKind};
use plx_ui::icons::Icon;
use plx_ui::label::{HAlign, Label, VAlign};
use plx_ui::table::{draw_caps_label, Row, BOARD_CAPS_TRACK_PX};
use plx_ui::{theme, Painter, Rect};

use super::super::family::SettingsPage;
use super::{Act, RowId};

pub(crate) use plx_appkit::watch_party::{makes_host, person_label, status_text};

pub(crate) fn delta_text(delta_ms: i64) -> String {
    let delta = plx_ui::fmt::clock(delta_ms.abs());
    if delta_ms < 0 {
        msg::watch_party_here_shorter(&delta)
    } else {
        msg::watch_party_here_longer(&delta)
    }
}

pub(crate) fn here_text(view: &PartyView) -> String {
    match view.here {
        Here::NoMedia if view.host => msg::watch_party_here_nothing_host().to_owned(),
        Here::NoMedia => msg::watch_party_here_nothing_guest().to_owned(),
        Here::Looking => msg::watch_party_here_looking().to_owned(),
        Here::Watching => msg::watch_party_here_watching().to_owned(),
        Here::Away => msg::watch_party_here_ready().to_owned(),
        Here::Mismatch { delta_ms } => delta_text(delta_ms),
        Here::NoCopy => msg::watch_party_here_no_copy().to_owned(),
    }
}

pub(crate) fn media_line(view: &PartyView) -> Option<String> {
    let media = view.media.as_ref()?;
    Some(match &media.episode {
        Some(episode) => format!("{} · {}", episode.show, media.title),
        None => media.title.clone(),
    })
}

pub(crate) fn card_line(view: &PartyView, room_time: &str) -> String {
    let year = view.media.as_ref().filter(|media| media.episode.is_none()).and_then(|media| media.year).map(|year| year.to_string());
    let last = match view.here {
        Here::Away | Here::Mismatch { .. } => Some(room_time.to_owned()).filter(|time| !time.is_empty()),
        Here::NoCopy => Some(msg::watch_party_search_again().to_owned()),
        Here::NoMedia | Here::Looking | Here::Watching => None,
    };
    [year, Some(here_text(view)), last].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

fn card(view: &PartyView) -> Option<(RowId, Act, Icon)> {
    match view.here {
        Here::Away => Some((RowId::Watch, Act::Watch, Icon::Play)),
        Here::Mismatch { .. } => Some((RowId::Mismatch, Act::Mismatch, Icon::Play)),
        Here::NoCopy => Some((RowId::SearchAgain, Act::SearchAgain, Icon::Search)),
        Here::NoMedia | Here::Looking | Here::Watching => None,
    }
}

pub(crate) fn opening_row(view: &PartyView) -> RowId {
    match view.here {
        Here::Away => RowId::Watch,
        Here::Mismatch { .. } => RowId::Mismatch,
        Here::NoCopy => RowId::SearchAgain,
        Here::NoMedia | Here::Looking | Here::Watching if view.host => RowId::Control,
        Here::NoMedia | Here::Looking | Here::Watching => RowId::Leave,
    }
}

pub(crate) fn survivor(id: RowId, view: &PartyView) -> Option<RowId> {
    if room_form(view, "").contains(&id) {
        return Some(id);
    }
    match id {
        RowId::Person(index) if !view.people.is_empty() => {
            let last = u8::try_from(view.people.len() - 1).unwrap_or(u8::MAX);
            Some(RowId::Person(index.min(last)))
        }
        _ => None,
    }
}

pub(crate) fn room_form(view: &PartyView, room_time: &str) -> Form<RowId, Act, SettingsPage> {
    let playing = FormSection::new(msg::watch_party_now_playing_section());
    let detail = card_line(view, room_time);
    let playing = match (media_line(view), card(view)) {
        (Some(title), Some((id, act, icon))) => playing.item(id, RowKind::Button, act, Row::new(title).server_label().detail(detail).licon(icon)),
        (None, Some((id, act, icon))) => playing.item(id, RowKind::Button, act, Row::new(here_text(view)).licon(icon)),
        (Some(title), None) => playing.item(RowId::Media, RowKind::Button, Act::Leave, Row::new(title).server_label().detail(detail)).inert(true),
        (None, None) => playing.note(here_text(view)),
    };
    let mut people = FormSection::new(msg::watch_party_people_section(view.people.len() as i64));
    for (index, person) in view.people.iter().enumerate() {
        let mut row = Row::new(person_label(person));
        if person.host {
            row = row.licon(Icon::Star);
        }
        if let Some(status) = person.status {
            row = row.value(status_text(status));
        }
        let index = index.min(u8::MAX as usize) as u8;
        people = people.item(RowId::Person(index), RowKind::Button, Act::MakeHost(index), row).inert(person.status == Some(Status::Joining));
    }
    let last = if view.host {
        FormSection::new(msg::watch_party_room_section())
            .item(RowId::Control, RowKind::Toggle, Act::Control, Row::new(msg::watch_party_everyone_controls()).toggle(view.everyone_controls))
            .item(RowId::Lock, RowKind::Toggle, Act::Lock, Row::new(msg::watch_party_lock()).toggle(view.locked))
            .separator()
            .item(RowId::Leave, RowKind::Button, Act::Leave, Row::new(msg::watch_party_leave()))
            .item(RowId::End, RowKind::Button, Act::End, Row::new(msg::watch_party_end()).licon(Icon::Close).danger())
    } else {
        people = people.separator().item(RowId::Leave, RowKind::Button, Act::Leave, Row::new(msg::watch_party_leave()));
        let form = Form::new().section(playing).section(people);
        return form;
    };
    Form::new().section(playing).section(people).section(last)
}

pub(crate) struct CodeBlock {
    pub(crate) code: String,
    pub(crate) facts: Vec<super::facts::Fact>,
}

pub(crate) const CODE_SIZE: i32 = theme::size::DISPLAY;

impl CodeBlock {
    pub(crate) fn of(view: &PartyView) -> CodeBlock {
        CodeBlock { code: view.code.clone(), facts: super::facts::in_room(view) }
    }

    pub(crate) fn facts_top(slot_y: f32) -> f32 {
        let (cap_top, baseline) = plx_gfx::text::text_cap_band(CODE_SIZE, 1);
        Self::code_top(slot_y) + (baseline - cap_top) + theme::space::MD
    }

    fn code_top(slot_y: f32) -> f32 {
        slot_y + plx_ui::table::caps_band_h() + theme::space::SM
    }

    pub(crate) fn rules_at(&self, slot_y: f32) -> Vec<f32> {
        super::facts::rules(self.facts.len(), Self::facts_top(slot_y), true)
    }
}

impl PictureSlot for CodeBlock {
    fn draw(&self, p: Painter, slot: Rect, measure: &dyn plx_machine::machine::Measure) {
        let caps = plx_ui::table::caps_band(slot.x, slot.y, slot.w);
        draw_caps_label(p, caps, msg::watch_party_code_section(), slot.w, theme::TEXT_TERTIARY, BOARD_CAPS_TRACK_PX, measure);
        if let Ok(code) = std::ffi::CString::new(self.code.as_str()) {
            Label::new(code.as_ptr(), CODE_SIZE, theme::TEXT_HEADING)
                .bold()
                .h(HAlign::Left)
                .v(VAlign::CapTop)
                .draw(p, Rect::new(slot.x, Self::code_top(slot.y), slot.w, CODE_SIZE as f32));
        }
        super::facts::draw(p, &self.facts, slot.x, Self::facts_top(slot.y), slot.w, &self.rules_at(slot.y), measure);
    }
}

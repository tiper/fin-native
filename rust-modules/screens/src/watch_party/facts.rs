use plx_appkit::watch_party::{PartyView, Phase};
use plx_machine::machine::Measure;
use plx_os::i18n::msg;
use plx_ui::follow_copy::PictureSlot;
use plx_ui::label::{HAlign, Label, VAlign};
use plx_ui::table::{caps_band_h, draw_caps_label, BOARD_CAPS_TRACK_PX};
use plx_ui::{theme, Painter, Rect};

pub(crate) const DOT: f32 = 10.0;
const RULE: f32 = 2.0;
const PAD: f32 = theme::space::SM;
const VALUE_SIZE: i32 = theme::size::LABEL;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fact {
    pub(crate) label: &'static str,
    pub(crate) value: String,
    pub(crate) ink: [f32; 4],
    pub(crate) dot: bool,
}

impl Fact {
    fn plain(label: &'static str, value: impl Into<String>) -> Fact {
        Fact { label, value: value.into(), ink: theme::TEXT_SECONDARY, dot: false }
    }

    fn label_w(&self, measure: &dyn Measure) -> f32 {
        let caps = self.label.to_uppercase();
        measure.width_str(&caps, theme::size::CAPTION, false) + plx_gfx::text::tracking_extra(&caps, BOARD_CAPS_TRACK_PX)
    }

    #[cfg(test)]
    fn value_w(&self, measure: &dyn Measure) -> f32 {
        measure.width_str(&self.value, VALUE_SIZE, true) + if self.dot { DOT + theme::space::XS } else { 0.0 }
    }

    #[cfg(test)]
    pub(crate) fn width(&self, measure: &dyn Measure) -> f32 {
        self.label_w(measure) + theme::space::SM + self.value_w(measure)
    }
}

pub(crate) fn outside(view: &PartyView) -> Vec<Fact> {
    let name = (!view.name.is_empty()).then(|| Fact::plain(msg::watch_party_fact_name(), view.name.clone()));
    name.into_iter().chain([Fact::plain(msg::watch_party_fact_relay(), relay_name(view.relay.as_deref()))]).collect()
}

fn relay_name(own: Option<&str>) -> String {
    match own {
        Some(own) => plx_data::web_address::base(own).map_or_else(|_| own.to_owned(), |address| address.host().to_owned()),
        None => msg::watch_party_relay_public().to_owned(),
    }
}

pub(crate) fn in_room(view: &PartyView) -> Vec<Fact> {
    let role = if view.host { msg::watch_party_role_host() } else { msg::watch_party_role_guest() };
    let (link, ink) = if view.phase == Phase::Reconnecting {
        (msg::watch_party_reconnecting(), theme::PRESENCE_WAIT)
    } else {
        (msg::watch_party_connected(), theme::PRESENCE_ON)
    };
    vec![Fact::plain(msg::watch_party_fact_role(), role), Fact { label: msg::watch_party_fact_status(), value: link.to_owned(), ink, dot: true }]
}

pub(crate) fn line_h() -> f32 {
    RULE + PAD + VALUE_SIZE as f32 + PAD
}

fn rule(p: Painter, x: f32, y: f32, w: f32) {
    p.rect(Rect::new(x, y, w, RULE), 0.0, theme::HAIRLINE, theme::HAIRLINE, 0.0);
}

fn draw_fact(p: Painter, fact: &Fact, x: f32, center: f32, w: f32, measure: &dyn Measure) {
    let value_budget = (w - theme::space::SM - fact.label_w(measure).min(w * 0.5)).max(0.0);
    let dot_w = if fact.dot { DOT + theme::space::XS } else { 0.0 };
    let value = plx_gfx::text::elide_by(&fact.value, value_budget - dot_w, false, |t| measure.width_str(t, VALUE_SIZE, true));
    let value_w = measure.width_str(&value, VALUE_SIZE, true);
    let caps_top = center - caps_band_h() * 0.5;
    let label_budget = (w - theme::space::SM - value_w - dot_w).max(0.0);
    draw_caps_label(p, Rect::new(x, caps_top, w, caps_band_h()), fact.label, label_budget, theme::TEXT_TERTIARY, BOARD_CAPS_TRACK_PX, measure);
    if fact.dot {
        let dot_x = x + w - value_w - theme::space::XS - DOT;
        p.rect(Rect::new(dot_x, center - DOT * 0.5, DOT, DOT), DOT * 0.5, fact.ink, fact.ink, 0.0);
    }
    if let Ok(value) = std::ffi::CString::new(value) {
        let size = VALUE_SIZE as f32;
        Label::new(value.as_ptr(), VALUE_SIZE, fact.ink).bold().h(HAlign::Right).v(VAlign::Middle).draw(p, Rect::new(x, center - size * 0.5, w, size));
    }
}

pub(crate) fn rules(count: usize, top: f32, first_rule: bool) -> Vec<f32> {
    if count == 0 {
        return Vec::new();
    }
    (usize::from(!first_rule)..=count).map(|index| top + line_h() * index as f32).collect()
}

pub(crate) fn draw(p: Painter, facts: &[Fact], x: f32, top: f32, w: f32, rules: &[f32], measure: &dyn Measure) -> f32 {
    let pitch = line_h();
    for y in rules {
        rule(p, x, *y, w);
    }
    for (index, fact) in facts.iter().enumerate() {
        draw_fact(p, fact, x, top + pitch * index as f32 + RULE + PAD + VALUE_SIZE as f32 * 0.5, w, measure);
    }
    top + pitch * facts.len() as f32 + RULE
}

pub(crate) struct Facts(pub(crate) Vec<Fact>);

impl Facts {
    pub(crate) fn rules_at(&self, top: f32) -> Vec<f32> {
        rules(self.0.len(), top, false)
    }
}

impl PictureSlot for Facts {
    fn draw(&self, p: Painter, slot: Rect, measure: &dyn Measure) {
        draw(p, &self.0, slot.x, slot.y, slot.w, &self.rules_at(slot.y), measure);
    }
}

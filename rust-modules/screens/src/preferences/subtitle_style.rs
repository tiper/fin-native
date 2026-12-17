//! **Settings > Audio & Subtitles > Subtitle style** (`SettingsPage::SubtitleStyle`), also what the player's
//! Subtitles > Style editor row opens: a full-screen sample picture with the sample subtitle drawn over it exactly
//! as the player draws a plain-text cue (the same size, face, outline and gap from the bottom edge of the screen,
//! [`plx_appkit::player_hud::draw_caption_sample`]), and a list panel at the top right.
//!
//! **The panel is the shared menu** ([`plx_ui::menu::Menu`], [`Host::Page`]): a standard table on the page's own
//! picture as live glass, under the page's header (`‹ SUBTITLE STYLE`, whose back mark, like BACK, leaves the
//! page). Its rows are steppers ([`RowKind::Stepper`]): Position, Size, Font, Color, Edge and Background, the saved
//! settings, then a **Preview** section with Scene and Aspect, which only change the picture and are never saved.
//! A new option is one more row, so the list grows downwards.
//!
//! **Keys.** Up and Down move between the rows; Left and Right step the focused row's value (a held key walks it)
//! and the picture follows at once; OK steps a row that is a list (Font, Color, Edge, Background, Scene, Aspect) forward. Every
//! change of a saved setting is written as it is made, through the same local transaction the pickers use
//! ([`Txn::save_local`], one write in flight at a time; whatever changed meanwhile is written after it lands),
//! so the page has no save button: BACK leaves. A write that fails says so in a note under the saved settings
//! until the next one lands; a font that lacks the subtitle language's letters says so in a note under Font.
//!
//! **The picture.** Auto, the default, shows the bundled 1920x1080 pictures in turn through the shared
//! [`plx_ui::widgets::ArtCycle`] (each held, then crossfaded into the next, as the HUD preview cycles), so the
//! sample is seen over a bright, a dark and a mixed scene without a key; the Scene row can hold one of them
//! instead ([`SCENES`]; "Neutral" is the plain ground drawn in code). The picture is letterboxed or pillarboxed to the aspect ratio chosen ([`RATIOS`], [`picture_rect`]): position is measured
//! from the bottom of the SCREEN, so the bars show where a line lands against a scope film's picture.
use super::*;
use plx_plex::plex::session::{stored_effective, SubtitleBackgroundPref, SubtitleEdgePref, SubtitleFontPref, SubtitlePositionPref, SubtitleSizePref, SubtitleTonePref};
use plx_ui::a11y::{A11y, A11yPath};
use plx_ui::menu::{Class, Event, Host, Menu, Out, Page};
use plx_ui::screen::{At, Dir, Focusable, GroupSpec, Placed, Step};
use plx_ui::table::Steps;
use plx_ui::theme;
use plx_ui::widgets::Art;
use std::convert::Infallible;

pub const SHAPE: &str = "SubtitleStyleV1{field:u8,gap:u32,size:u32,font:u8,tone:u8,edge:u8,background:u8,scene:u8,ratio:u8,selected:u32,busy:bool,status:str}";

/// The panel's rows, in order (the first [`SAVED_FIELDS`] are saved settings, the rest only change the picture).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Position,
    Size,
    Font,
    Color,
    Edge,
    Background,
    Scene,
    Aspect,
}

const FIELDS: [Field; 8] =
    [Field::Position, Field::Size, Field::Font, Field::Color, Field::Edge, Field::Background, Field::Scene, Field::Aspect];
/// How many of [`FIELDS`] are in the first section (the saved settings).
const SAVED_FIELDS: usize = 6;

impl Field {
    fn index(self) -> usize {
        FIELDS.iter().position(|f| *f == self).unwrap_or(0)
    }

    fn saved(self) -> bool {
        self.index() < SAVED_FIELDS
    }

    fn label(self) -> &'static str {
        use plx_os::i18n::msg;
        match self {
            Field::Position => msg::widgets_tracks_style_position(),
            Field::Size => msg::widgets_tracks_style_size(),
            Field::Font => msg::widgets_tracks_style_font(),
            Field::Color => msg::widgets_tracks_color(),
            Field::Edge => msg::widgets_tracks_style_edge(),
            Field::Background => msg::widgets_tracks_style_background(),
            Field::Scene => msg::settings_subtitle_style_scene(),
            Field::Aspect => msg::settings_subtitle_style_aspect(),
        }
    }
}

impl FormId for Field {
    /// Hand-assigned, never the discriminant: a row keeps its focus key whatever the order.
    fn key(&self) -> RowKey {
        RowKey(match self {
            Field::Position => 1,
            Field::Size => 2,
            Field::Font => 3,
            Field::Color => 4,
            Field::Scene => 5,
            Field::Aspect => 6,
            Field::Edge => 7,
            Field::Background => 8,
        })
    }

    fn a11y(&self) -> Option<&'static str> {
        Some(match self {
            Field::Position => "position",
            Field::Size => "size",
            Field::Font => "font",
            Field::Color => "color",
            Field::Edge => "edge",
            Field::Background => "background",
            Field::Scene => "scene",
            Field::Aspect => "aspect",
        })
    }
}

/// The next (`steps` 1) or previous (-1) entry of a list of `len`, wrapping.
fn cycle(index: usize, len: usize, steps: i32) -> usize {
    (index as i64 + steps as i64).rem_euclid(len as i64) as usize
}

/// One sample picture the Scene row can hold: its bundled image key (`None`: the neutral ground drawn in code)
/// and its name.
struct Scene {
    key: Option<&'static str>,
    label: fn() -> &'static str,
}

const SCENES: [Scene; 4] = [
    Scene { key: Some("/plx/bundled/subscene-day.jpg"), label: plx_os::i18n::msg::settings_subtitle_style_scene_day },
    Scene { key: Some("/plx/bundled/subscene-night.jpg"), label: plx_os::i18n::msg::settings_subtitle_style_scene_night },
    Scene { key: Some("/plx/bundled/subscene-dusk.jpg"), label: plx_os::i18n::msg::settings_subtitle_style_scene_dusk },
    Scene { key: None, label: plx_os::i18n::msg::settings_subtitle_style_scene_neutral },
];

/// The Scene row's choices: Auto (index 0, the default: every picture of [`SCENES`] in turn), then each scene.
const SCENE_CHOICES: usize = SCENES.len() + 1;

/// One aspect ratio the sample picture is shown at: its read-out and its width over its height.
struct Ratio {
    label: &'static str,
    aspect: f32,
}

const RATIOS: [Ratio; 5] = [
    Ratio { label: "16:9", aspect: 16.0 / 9.0 },
    Ratio { label: "1.85:1", aspect: 1.85 },
    Ratio { label: "2.00:1", aspect: 2.0 },
    Ratio { label: "2.39:1", aspect: 2.39 },
    Ratio { label: "4:3", aspect: 4.0 / 3.0 },
];

/// The rect a picture of `aspect` fills on the 16:9 screen: full width with bars above and below for a
/// wider picture, full height with bars at the sides for a narrower one.
fn picture_rect(aspect: f32) -> Rect {
    let (sw, sh) = (plx_ui::consts::SCR_W, plx_ui::consts::SCR_H);
    if aspect >= sw / sh {
        let h = (sw / aspect).round();
        Rect::new(0.0, ((sh - h) * 0.5).round(), sw, h)
    } else {
        let w = (sh * aspect).round();
        Rect::new(((sw - w) * 0.5).round(), 0.0, w, sh)
    }
}

/// What the panel's rows read: each field's value and the ways it can still step (in [`FIELDS`] order), the
/// note under the Font row, and why the last write failed (a note under the saved settings).
struct Readouts {
    rows: [(String, Steps); FIELDS.len()],
    font_note: Option<String>,
    failed: Option<String>,
}

/// A face's name as the Font row reads it out: the player's Font picker's name, but the TV's own
/// face by its short key, which fits between the step arrows in every language (the picker keeps
/// the long one).
fn font_readout(font: SubtitleFont) -> &'static str {
    match font {
        SubtitleFont::LgDisplay => plx_os::i18n::msg::settings_subtitle_style_font_lg_display_short(),
        font => plx_appkit::track_menu::subtitle_font_label(font),
    }
}

/// **The panel's one page**, built from its read-outs alone (so the fit test runs the real builder in every
/// shipped language): one stepper per field, the saved settings first, then the Preview section.
fn style_form(r: &Readouts) -> Form<Field, Field, Infallible> {
    let item = |section: FormSection<Field, Field, Infallible>, field: &Field| {
        let (value, steps) = &r.rows[field.index()];
        let section = section.item(*field, RowKind::Stepper, *field, Row::new(field.label()).value(value.clone()).stepper(*steps));
        // why the sample is not in the chosen face: a sentence, so a note that wraps under the
        // row it is about rather than a sub-line the read-out would squeeze
        match (field, &r.font_note) {
            (Field::Font, Some(note)) => section.note(note.clone()),
            _ => section,
        }
    };
    let style = FIELDS[..SAVED_FIELDS].iter().fold(FormSection::new(""), item);
    let style = match &r.failed {
        Some(failed) => style.note(failed.clone()),
        None => style,
    };
    let preview = FIELDS[SAVED_FIELDS..].iter().fold(FormSection::new(plx_os::i18n::msg::settings_subtitle_style_preview()), item);
    Form::new().section(style).section(preview)
}

fn style_page(r: &Readouts) -> Page<Field, Field, Infallible> {
    Page::new(style_form(r), plx_os::i18n::msg::settings_subtitle_style_title())
}

struct StyleState {
    /// The focused row's index in [`FIELDS`].
    field: u8,
    gap: u16,
    size: u16,
    font: u8,
    tone: u8,
    edge: u8,
    background: u8,
    /// The Scene row's choice (never saved): 0 is Auto, `n` is `SCENES[n - 1]` ([`SCENE_CHOICES`]).
    scene: u8,
    /// The aspect ratio shown, its index in [`RATIOS`] (never saved).
    ratio: u8,
    /// The focused row's key.
    selected: u32,
    io: Io,
}

impl LogicalState for StyleState {
    fn write(&self, c: &mut Canon) {
        c.u8(self.field).u32(self.gap as u32).u32(self.size as u32).u8(self.font).u8(self.tone).u8(self.edge).u8(self.background)
            .u8(self.scene).u8(self.ratio).u32(self.selected).bool(self.io.busy).str(&self.io.status);
    }
    fn probe(&self, out: &mut String) {
        out.push_str(&format!("subtitle-style field={} gap={} size={} font={} tone={} edge={} background={} scene={} ratio={} busy={}",
            self.field, self.gap, self.size, self.font, self.tone, self.edge, self.background, self.scene, self.ratio, self.io.busy));
    }
}

pub struct SubtitleStylePage {
    inputs: crate::registry::ScreenInputs,
    entry: EntryId,
    state: StyleState,
    /// The working settings: the effective ones at open, then whatever Left and Right set.
    position: SubtitlePosition,
    size: SubtitleSize,
    font: SubtitleFont,
    tone: SubtitleTone,
    edge: SubtitleEdge,
    background: SubtitleBackground,
    txn: Txn,
    /// Whose settings the page opened on: the seat and its publication's generation ([`Self::stale`]).
    opened_for: (plx_plex::plex::session::Seat, u32),
    /// The changed settings still to be written after the one in flight.
    queue: Vec<Value>,
    /// A saved setting changed since the last write was asked for.
    dirty: bool,
    /// The write in flight, if any: a step back to the stored value made while it is in flight matches what is
    /// live and stored, yet this write would still land over it ([`Self::changes`]).
    in_flight: Option<Value>,
    /// The panel: the shared menu standing in this page, one root page ([`style_page`]).
    menu: Menu<Infallible, Field, Field>,
    /// Auto's pictures in turn; empty while the Scene row holds one ([`Self::frames`]).
    cycle: plx_ui::widgets::ArtCycle,
    /// The page is on screen (not covered, not left) and the app is in the foreground: Auto turns only then.
    shown: bool,
    suspended: bool,
}

impl SubtitleStylePage {
    pub fn new(entry: EntryId, inputs: &crate::registry::ScreenInputs) -> Self {
        let position = inputs.preference::<SubtitlePositionPref>();
        let size = inputs.preference::<SubtitleSizePref>();
        let font = inputs.preference::<SubtitleFontPref>();
        let tone = inputs.preference::<SubtitleTonePref>();
        let edge = inputs.preference::<SubtitleEdgePref>();
        let background = inputs.preference::<SubtitleBackgroundPref>();
        let mut page = Self {
            inputs: inputs.clone(),
            entry,
            state: StyleState {
                field: 0,
                gap: position.gap_px(),
                size: size.px(),
                font: font.index(),
                tone: tone.index(),
                edge: edge.index(),
                background: background.index(),
                scene: 0,
                ratio: 0,
                selected: Field::Position.key().0,
                io: Io { busy: false, status: String::new() },
            },
            position,
            size,
            font,
            tone,
            edge,
            background,
            txn: Txn::new(true, &inputs.profile),
            opened_for: (inputs.profile.seat(), inputs.profile.generation),
            queue: Vec::new(),
            dirty: false,
            in_flight: None,
            menu: Menu::new(Host::Page, Class::Picker, BAND),
            cycle: plx_ui::widgets::ArtCycle::default(),
            shown: true,
            suspended: false,
        };
        let readouts = page.readouts();
        page.menu.step(Event::ReplaceRoot { slide: None }, &mut |p: Option<Infallible>| p.is_none().then(|| style_page(&readouts)));
        page
    }

    /// The scene the Scene row holds; `None` is Auto.
    fn scene(&self) -> Option<&'static Scene> {
        (self.state.scene as usize).checked_sub(1).map(|i| &SCENES[i.min(SCENES.len() - 1)])
    }

    /// The pictures Auto turns through, and none while the Scene row holds one.
    fn frames(&self) -> Vec<&'static str> {
        if self.scene().is_some() {
            return Vec::new();
        }
        SCENES.iter().filter_map(|s| s.key).collect()
    }

    fn ratio(&self) -> &'static Ratio {
        &RATIOS[(self.state.ratio as usize).min(RATIOS.len() - 1)]
    }

    /// Step `field`'s value one step up (`steps` 1) or down (-1); `false` when nothing moved (the end of a range).
    fn step_field(&mut self, field: Field, steps: i32) -> bool {
        match field {
            Field::Position => {
                let moved = self.position.stepped(steps);
                let changed = moved != self.position;
                self.position = moved;
                self.state.gap = moved.gap_px();
                changed
            }
            Field::Size => {
                let moved = self.size.stepped(steps);
                let changed = moved != self.size;
                self.size = moved;
                self.state.size = moved.px();
                changed
            }
            Field::Font => {
                let i = cycle(self.font.index() as usize, SubtitleFont::LADDER.len(), steps);
                self.font = SubtitleFont::LADDER[i];
                self.state.font = i as u8;
                true
            }
            Field::Color => {
                let i = cycle(self.tone.index() as usize, SubtitleTone::LADDER.len(), steps);
                self.tone = SubtitleTone::LADDER[i];
                self.state.tone = i as u8;
                true
            }
            Field::Edge => {
                let i = cycle(self.edge.index() as usize, SubtitleEdge::LADDER.len(), steps);
                self.edge = SubtitleEdge::LADDER[i];
                self.state.edge = i as u8;
                true
            }
            Field::Background => {
                let i = cycle(self.background.index() as usize, SubtitleBackground::LADDER.len(), steps);
                self.background = SubtitleBackground::LADDER[i];
                self.state.background = i as u8;
                true
            }
            Field::Scene => {
                self.state.scene = cycle(self.state.scene as usize, SCENE_CHOICES, steps) as u8;
                true
            }
            Field::Aspect => {
                self.state.ratio = cycle(self.state.ratio as usize, RATIOS.len(), steps) as u8;
                true
            }
        }
    }

    /// The ways `field` can still step: only Position and Size have ends; the lists wrap.
    fn steps(&self, field: Field) -> Steps {
        let can = |steps: i32| match field {
            Field::Position => self.position.stepped(steps) != self.position,
            Field::Size => self.size.stepped(steps) != self.size,
            Field::Font | Field::Color | Field::Edge | Field::Background | Field::Scene | Field::Aspect => true,
        };
        Steps { back: can(-1), fwd: can(1) }
    }

    /// The working settings not already in force AND stored for the profile seated now, and the one the write in
    /// flight would land over.
    fn changes(&self) -> Vec<Value> {
        let (inputs, seat) = (&self.inputs, self.inputs.profile.seat());
        let session = &inputs.session;
        let overwritten = |value: &Value| {
            self.in_flight.as_ref().is_some_and(|f| std::mem::discriminant(f) == std::mem::discriminant(value) && f != value)
        };
        let mut out = Vec::new();
        for (settled, value) in [
            (inputs.preference::<SubtitlePositionPref>() == self.position
                && stored_effective::<SubtitlePositionPref>(session, &seat) == self.position, Value::SubtitlePosition(self.position)),
            (inputs.preference::<SubtitleSizePref>() == self.size
                && stored_effective::<SubtitleSizePref>(session, &seat) == self.size, Value::SubtitleSize(self.size)),
            (inputs.preference::<SubtitleFontPref>() == self.font
                && stored_effective::<SubtitleFontPref>(session, &seat) == self.font, Value::SubtitleFont(self.font)),
            (inputs.preference::<SubtitleTonePref>() == self.tone
                && stored_effective::<SubtitleTonePref>(session, &seat) == self.tone, Value::SubtitleTone(self.tone)),
            (inputs.preference::<SubtitleEdgePref>() == self.edge
                && stored_effective::<SubtitleEdgePref>(session, &seat) == self.edge, Value::SubtitleEdge(self.edge)),
            (inputs.preference::<SubtitleBackgroundPref>() == self.background
                && stored_effective::<SubtitleBackgroundPref>(session, &seat) == self.background, Value::SubtitleBackground(self.background)),
        ] {
            if !settled || overwritten(&value) {
                out.push(value);
            }
        }
        out
    }

    /// The profile changed under the page since it opened. A write lands on whoever is seated when the app takes it, so
    /// from then on nothing the page holds may be written. The account transaction cannot say so alone: it holds a
    /// request only once an account load has landed, and the page opens from an `Audio & subtitles` page whose load
    /// failed (only Retry and the Style editor row) with none.
    fn stale(&self) -> bool {
        let profile = &self.inputs.profile;
        (profile.seat(), profile.generation) != self.opened_for
    }

    /// Ask for `value` to be written, the write in flight from now on.
    fn save(&mut self, value: Value, fx: &mut Effects<'_, InnerHost>) {
        self.in_flight = Some(value.clone());
        self.txn.save_local(&mut self.state.io, value, fx);
    }

    /// `field` was stepped: the rows say its new value, and a saved setting is written.
    fn changed(&mut self, field: Field, fx: &mut Effects<'_, InnerHost>) {
        if field.saved() {
            self.dirty = true;
            self.flush(fx);
        }
        // after the write is asked for, so a failure note from the last one goes as this one starts
        self.rebuild();
        fx.invalidate(plx_machine::present::Provenance::Input);
    }

    /// Re-declare the panel's rows from the working values, the cursor kept on the row it stands on.
    fn rebuild(&mut self) {
        let readouts = self.readouts();
        self.menu.step(Event::Refresh { keep: None }, &mut |p: Option<Infallible>| p.is_none().then(|| style_page(&readouts)));
    }

    /// Ask for the next write when none is in flight and something changed since the last one.
    fn flush(&mut self, fx: &mut Effects<'_, InnerHost>) {
        if self.state.io.busy {
            return;
        }
        if self.queue.is_empty() && self.dirty {
            self.dirty = false;
            self.queue = self.changes();
        }
        if !self.queue.is_empty() {
            let value = self.queue.remove(0);
            self.save(value, fx);
        }
    }

    /// A step made while a write was in flight waits for that write's receipt (`flush`). A page that leaves
    /// first asks for all of it now, in order behind the write in flight, its receipts unread: the app answers
    /// a receipt nobody reads without fault, and the rows that would have said a failure are gone.
    fn send_rest(&mut self, fx: &mut Effects<'_, InnerHost>) {
        if !(self.dirty || !self.queue.is_empty()) || self.stale() {
            return;
        }
        self.dirty = false;
        self.queue.clear();
        for value in self.changes() {
            self.save(value, fx);
        }
    }

    fn seat(&self, fx: &mut Effects<'_, InnerHost>) {
        fx.push(Fx::Deliver(MachineId::Instance(InstanceId(0)), Delivery::Screen(ScreenEvent::Enter(Enter::Fresh {
            focus: FocusTarget::Elem(self.menu.seat(self.entry)),
        }))));
    }

    fn pop(&self, fx: &mut Effects<'_, InnerHost>) {
        fx.push(Fx::Nav(plx_machine::machine::NavOp::Pop));
        fx.invalidate(plx_machine::present::Provenance::Input);
    }

    /// What the Font row says under its name when the face lacks the letters of the account's subtitle
    /// language (`plx_media::player::text_style::falls_back`). `None` with no subtitle language set.
    fn font_note(&self) -> Option<String> {
        let code = self.txn.prefs()?.subtitle_language.as_deref().filter(|code| !code.is_empty())?;
        let code = plx_plex::plex::languages::canonical(code);
        plx_media::player::text_style::falls_back(self.font, code, self.inputs.system_face)
            .then(|| plx_os::i18n::msg::widgets_tracks_style_font_fallback(plx_plex::plex::languages::label(code)))
    }

    /// The picks the sample is drawn in. The font is the face as the subtitles draw it
    /// (`text_style::drawn_font`): Inter where the set's own face is unread, as libass then draws, so
    /// the sample's box is sized for the face the player shows, not for the one picked.
    fn sample_picks(&self) -> plx_appkit::player_hud::SamplePicks {
        plx_appkit::player_hud::SamplePicks {
            size: self.size,
            position: self.position,
            tone: self.tone,
            font: plx_media::player::text_style::drawn_font(self.font, self.inputs.system_face),
            edge: self.edge,
            background: self.background,
        }
    }

    fn value(&self, field: Field) -> String {
        match field {
            Field::Position => plx_appkit::track_menu::subtitle_gap_label(self.position),
            Field::Size => plx_appkit::track_menu::subtitle_size_px_label(self.size),
            Field::Font => font_readout(self.font).into(),
            Field::Color => plx_appkit::track_menu::subtitle_tone_label(self.tone).into(),
            Field::Edge => plx_appkit::track_menu::subtitle_edge_label(self.edge).into(),
            Field::Background => plx_appkit::track_menu::subtitle_background_label(self.background).into(),
            Field::Scene => self.scene().map_or_else(plx_os::i18n::msg::settings_subtitle_style_scene_auto, |s| (s.label)()).into(),
            Field::Aspect => self.ratio().label.into(),
        }
    }

    fn readouts(&self) -> Readouts {
        let io = &self.state.io;
        Readouts {
            rows: FIELDS.map(|field| (self.value(field), self.steps(field))),
            font_note: self.font_note(),
            // a write in flight says nothing (they land at once); one that failed says so until the next lands
            failed: (!io.busy && !io.status.is_empty()).then(|| io.status.clone()),
        }
    }

    /// What the menu answered: a step moves a value, OK steps a list forward, a dismissal leaves the page.
    fn run(&mut self, out: Out<Field>, fx: &mut Effects<'_, InnerHost>) {
        match out {
            Out::Stepped(field, by) => {
                if self.step_field(field, by) {
                    self.changed(field, fx);
                }
            }
            // Position and Size are ranges, stepped with Left and Right only
            Out::Picked(field @ (Field::Font | Field::Color | Field::Edge | Field::Background | Field::Scene | Field::Aspect)) => {
                if self.step_field(field, 1) {
                    self.changed(field, fx);
                }
            }
            Out::Dismiss => {
                self.send_rest(fx);
                self.pop(fx);
            }
            Out::Picked(Field::Position | Field::Size) | Out::Stay | Out::Moved | Out::Edge => {}
        }
    }

    /// The focused row, as the canon records it.
    fn note_cursor(&mut self) {
        if let Some(field) = self.menu.form().selected_id().copied() {
            self.state.field = field.index() as u8;
            self.state.selected = field.key().0;
        }
    }
}

impl Machine<InnerHost> for SubtitleStylePage {
    type Ev = ScreenEvent<InnerHost>;
    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, InnerHost>, fx: &mut Effects<'_, InnerHost>) -> Handled {
        self.inputs = cx.views.inputs.clone();
        match ev {
            ScreenEvent::Enter(_) | ScreenEvent::Uncover => self.shown = true,
            ScreenEvent::Cover | ScreenEvent::WillLeave(_) | ScreenEvent::Unmount => {
                self.shown = false;
                self.cycle.pause(cx.tick);
            }
            ScreenEvent::Suspend => {
                self.suspended = true;
                self.cycle.pause(cx.tick);
            }
            ScreenEvent::Resume => self.suspended = false,
            _ => {}
        }
        if let ScreenEvent::WillLeave(plx_machine::machine::Leave::ForGood) = ev {
            // the Settings surface closed over the page (HOME, EXIT): what BACK would have written still is
            self.send_rest(fx);
            return Handled::Yes;
        }
        if let ScreenEvent::Tick(t) = ev {
            let frames = self.frames();
            if self.cycle.set_frames(&frames) {
                fx.invalidate(plx_machine::present::Provenance::Resource(plx_machine::present::ResourceKind::Texture));
            }
            self.cycle.tick(*t, self.shown && !self.suspended, &mut fx.present());
            if self.stale() {
                // The profile changed under the page: nothing here can be saved any more.
                self.txn.snapshot = None;
                self.txn.pending = None;
                self.state.io.busy = false;
                self.queue.clear();
                self.dirty = false;
                self.pop(fx);
                return Handled::Yes;
            }
            let landed = self.txn.poll(&mut self.state.io, fx, &self.inputs.profile);
            if landed != Landed::Nothing {
                // its receipt is read: what it wrote is stored, or it failed and is not
                self.in_flight = None;
            }
            if landed != Landed::Nothing {
                // the failure note comes or goes with the write that landed
                self.rebuild();
                fx.invalidate(plx_machine::present::Provenance::Landing(MachineId::Session));
            }
            // A failed write still goes on to the steps made behind it: its pick stays live for the session
            // (`route::How::Optimistic`), so the rows and the picture stay what the player uses only if they reach
            // the app too. A step made while it was in flight writes the failed setting once more, and no more.
            self.flush(fx);
            if cx.focus.current.is_none() {
                self.seat(fx);
            }
        }
        // The rest is the menu's: the springs and the cursor, the focus, OK and a click, BACK and the header,
        // and Left and Right on a stepper.
        let handled = match self.menu.on_screen(ev, cx, self.entry, fx, &mut plx_ui::menu::no_pages) {
            Some(glued) => {
                self.run(glued.out, fx);
                glued.handled
            }
            None => Handled::No,
        };
        self.note_cursor();
        if matches!(ev, ScreenEvent::Tick(_)) {
            Handled::Yes
        } else {
            handled
        }
    }
}

impl Focusable<InnerHost> for SubtitleStylePage {
    fn groups(&self, cx: &Cx<'_, InnerHost>, out: &mut Vec<GroupSpec>) {
        self.menu.groups(GroupId(0), cx.measure, out);
    }
    fn group_of(&self, key: &u32, _cx: &Cx<'_, InnerHost>) -> Option<GroupId> {
        self.menu.group_of(key, GroupId(0))
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, _cx: &Cx<'_, InnerHost>) -> Step<u32> {
        self.menu.neighbour(self.entry, key, dir)
    }
    fn place(&self, key: &u32, cx: &Cx<'_, InnerHost>, _at: At) -> Option<Placed> {
        self.menu.place(key, cx.measure)
    }
    fn reconcile(&self, want: FocusKey<u32>, _cx: &Cx<'_, InnerHost>) -> FocusKey<u32> {
        self.menu.reconcile(self.entry, want, GroupId(0))
    }
    fn seat(&self, _g: GroupId, _from: Placed, _cx: &Cx<'_, InnerHost>) -> FocusKey<u32> {
        self.menu.seat(self.entry)
    }
    /// Each row is named by its field (`position`, `size`, `font`, `color`, `edge`, `background`, `scene`, `aspect`).
    fn a11y(&self, key: &u32, _cx: &Cx<'_, InnerHost>) -> Option<A11y<'_>> {
        let form = self.menu.form();
        plx_ui::geom::table_a11y(&form.table, Some(form), form.index_of_key(RowKey(*key))?)
    }
    fn a11y_elems(&self, g: GroupId, _cx: &Cx<'_, InnerHost>, out: &mut Vec<u32>) {
        if g == GroupId(0) {
            let form = self.menu.form();
            out.extend(plx_ui::geom::table_elems(&form.table, Some(form)).filter_map(|i| form.key_at(i)).map(|k| k.0));
        }
    }
    fn a11y_find(&self, path: &A11yPath, _cx: &Cx<'_, InnerHost>) -> Option<u32> {
        let form = self.menu.form();
        let slot = plx_ui::geom::table_a11y_find(&form.table, Some(form), path)?;
        form.key_at(slot).map(|k| k.0)
    }
}

impl Screen<InnerHost> for SubtitleStylePage {
    fn name(&self) -> &'static str {
        word::SUBTITLE_STYLE
    }
    fn state(&self) -> &dyn LogicalState {
        &self.state
    }
    fn crumb(&self, _cx: &Cx<'_, InnerHost>) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(plx_os::i18n::msg::settings_audio_title()))
    }
    fn prepare(&mut self, _b: &mut Budget, cx: &Cx<'_, InnerHost>) {
        self.menu.prepare(cx.measure);
    }
    fn pointer_held(&self) -> bool {
        self.menu.pointer_held()
    }
    fn draw(&mut self, f: &mut DrawFrame<'_, '_, InnerHost>) {
        let p = f.painter.alpha(f.page_alpha);
        let black = theme::scrim_black(1.0);
        p.rect(Rect::FULL, 0.0, black, black, 0.0);
        let picture = picture_rect(self.ratio().aspect);
        match self.scene() {
            // Auto: the cycle, or its first picture until the first Tick hands the cycle its frames
            None if !self.cycle.is_empty() => self.cycle.draw(p, picture, 0.0),
            scene => match scene.unwrap_or(&SCENES[0]).key {
                Some(key) => plx_ui::widgets::card(p, picture, Art::bundled(key), 0.0, false, 1.0, 0.0),
                None => p.ambient(picture, 1.0, theme::SUBTITLE_SAMPLE_GROUND.map(|c| [c[0], c[1], c[2]]), false),
            },
        }
        let picks = self.sample_picks();
        plx_appkit::player_hud::draw_caption_sample(p, plx_os::i18n::msg::settings_subtitle_style_sample(), &picks, f.cx.measure);
        // the panel over the picture: its glass, its header, its rows and their stops
        self.menu.draw(f, self.entry);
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
pub(super) mod tests {
    use super::*;
    use super::super::tests::tick;
    use plx_ui::a11y::Role;

    /// The fixture's inputs with `uuid` seated at `generation`.
    fn seated(uuid: &str, generation: u32) -> crate::registry::ScreenInputs {
        use plx_plex::plex::session::{CurrentProfile, UserRef};
        crate::registry::ScreenInputs {
            profile: std::sync::Arc::new(CurrentProfile {
                user: Some(UserRef { uuid: uuid.into(), ..Default::default() }),
                stamp: "account".into(),
                generation,
            }),
            ..crate::registry::capture_fixture()
        }
    }

    /// The inputs every page here opens on and is stepped with: one seated profile of their own, so a profile another
    /// test publishes meanwhile is no switch under the page ([`SubtitleStylePage::stale`]).
    fn inputs() -> &'static crate::registry::ScreenInputs {
        Box::leak(Box::new(seated("style", 1)))
    }

    fn context<'a>(focus: u32) -> Cx<'a, InnerHost> {
        let mut cx = super::super::tests::context(focus);
        cx.views.inputs = inputs();
        cx
    }

    fn drive(page: &mut SubtitleStylePage, ev: ScreenEvent<InnerHost>, focus: u32) -> Vec<plx_machine::machine::Stamped<InnerHost>> {
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        Machine::<InnerHost>::step(page, &ev, &context(focus), &mut Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present));
        out
    }

    /// **The page's rows name themselves** by their field, each found again by its id (the registry's
    /// accessibility census, `registry::a11y_coverage`); the header is a pointer target, not a row.
    pub(crate) fn subtitle_style_conforms() -> plx_ui::a11y::Namespaces {
        let mut page = SubtitleStylePage::new(EntryId(0), inputs());
        drive(&mut page, tick(), 1);
        let cx = context(1);
        let namespaces = vec![plx_ui::a11y::conform::<InnerHost, _>(&page, &cx)];
        let mut keys = Vec::new();
        Focusable::<InnerHost>::a11y_elems(&page, GroupId(0), &cx, &mut keys);
        assert_eq!(keys, [1, 2, 3, 4, 7, 8, 5, 6], "in the rows' order: a key is the row's identity, never its place");
        for (key, id) in [(1, "position"), (2, "size"), (3, "font"), (4, "color"), (7, "edge"), (8, "background"), (5, "scene"), (6, "aspect")] {
            let a = Focusable::<InnerHost>::a11y(&page, &key, &cx).expect("a row projects");
            let want = A11yPath::parse_relative(id).unwrap();
            assert_eq!((a.path.clone(), a.role), (want.clone(), Role::Row));
            assert_eq!(Focusable::<InnerHost>::a11y_find(&page, &want, &cx), Some(key));
        }
        assert_eq!(Focusable::<InnerHost>::a11y_find(&page, &A11yPath::parse_relative("save").unwrap(), &cx), None);
        namespaces
    }

    fn page() -> SubtitleStylePage {
        SubtitleStylePage::new(EntryId(1), inputs())
    }

    #[test]
    fn a_wide_picture_is_letterboxed_and_a_narrow_one_pillarboxed() {
        let scope = picture_rect(2.39);
        assert_eq!((scope.x, scope.w), (0.0, 1920.0));
        assert!(scope.y > 130.0 && scope.y + scope.h < 950.0, "bars above and below: {scope:?}");
        let tv = picture_rect(4.0 / 3.0);
        assert_eq!((tv.y, tv.h, tv.w), (0.0, 1080.0, 1440.0));
        assert_eq!(tv.x, 240.0);
        assert_eq!(picture_rect(16.0 / 9.0), Rect::FULL);
    }

    /// **The panel is the shared menu standing in the page**: the page's title is its header, its rows are
    /// steppers in two sections (the saved settings, then the Preview), and it stands at the top right.
    #[test]
    fn the_panel_is_a_titled_list_of_steppers_in_two_sections() {
        let page = page();
        assert_eq!(page.menu.header(), Some(plx_os::i18n::msg::settings_subtitle_style_title()));
        assert_eq!(page.menu.surface(), plx_ui::menu::Surface::Page);
        let table = &page.menu.form().table;
        assert_eq!(table.sections.len(), 2);
        assert_eq!(table.sections[0].rows.len(), SAVED_FIELDS);
        assert_eq!(table.sections[1].header, plx_os::i18n::msg::settings_subtitle_style_preview());
        assert!(table.sections.iter().flat_map(|s| &s.rows).all(|r| r.stepper.is_some()), "every row is a stepper");
        assert_eq!(page.menu.form().selected_id(), Some(&Field::Position), "focus opens on the first row");
    }

    /// The font note is a sentence, so it is a note row that wraps under the Font row (never a stop), and the
    /// TV's own face reads out by its short name while the player's picker keeps the long one.
    #[test]
    fn the_font_note_wraps_under_the_font_row_and_the_tvs_face_reads_short() {
        let mut page = page();
        page.font = SubtitleFont::LgDisplay;
        let mut readouts = page.readouts();
        assert_eq!(readouts.rows[Field::Font.index()].0, plx_os::i18n::msg::settings_subtitle_style_font_lg_display_short());
        assert_ne!(
            plx_os::i18n::msg::settings_subtitle_style_font_lg_display_short(),
            plx_appkit::track_menu::subtitle_font_label(SubtitleFont::LgDisplay),
            "the picker's name is the long one"
        );
        readouts.font_note = Some("No letters".into());
        let mut menu: Menu<Infallible, Field, Field> = Menu::new(Host::Page, Class::Picker, BAND);
        menu.step(Event::ReplaceRoot { slide: None }, &mut |p: Option<Infallible>| p.is_none().then(|| style_page(&readouts)));
        let rows = &menu.form().table.sections[0].rows;
        let font = Field::Font.index();
        assert!(rows[font + 1].is_note() && rows[font + 1].label == "No letters", "the note follows the Font row");
        assert!(!rows[font + 1].selectable(), "and is no stop");
        assert!(rows[font].detail.is_empty(), "the Font row itself carries no sub-line");
        assert_eq!(rows.len(), SAVED_FIELDS + 1);
    }

    /// Left and Right step the setting they are pressed on only: position and size in px steps within their
    /// ranges (the chevron toward an end goes quiet), font, colour, scene and aspect ratio to the next choice,
    /// wrapping.
    #[test]
    fn left_and_right_step_the_focused_setting_only() {
        let mut page = page();
        let (position, font, tone) = (page.position, page.font, page.tone);
        page.size = SubtitleSize::Medium;
        assert!(page.step_field(Field::Size, 1));
        assert_eq!(page.size.px(), 38);
        assert_eq!((page.position, page.font, page.tone), (position, font, tone), "only the stepped setting moves");
        page.size = SubtitleSize::Large; // 45 px, between two even rungs
        assert!(page.step_field(Field::Size, -1));
        assert_eq!(page.size.px(), 44, "an odd named size steps to the nearer even rung");
        page.size = SubtitleSize::from_px(SubtitleSize::MAX_PX);
        assert!(!page.step_field(Field::Size, 1), "the top of the size range");
        assert_eq!(page.steps(Field::Size), Steps { back: true, fwd: false }, "the forward chevron goes quiet at the top");

        page.position = SubtitlePosition::LOW;
        assert!(page.step_field(Field::Position, -1));
        assert_eq!(page.position.gap_px(), SubtitlePosition::LOW.gap_px() - SubtitlePosition::STEP_PX);
        page.position = SubtitlePosition::HIGH;
        assert!(!page.step_field(Field::Position, 1), "the top of the ladder");

        page.font = *SubtitleFont::LADDER.last().unwrap();
        page.step_field(Field::Font, 1);
        assert_eq!(page.font, SubtitleFont::LADDER[0], "the fonts wrap");
        assert_eq!(page.steps(Field::Font), Steps::BOTH, "a list never ends");
        page.edge = *SubtitleEdge::LADDER.last().unwrap();
        page.step_field(Field::Edge, 1);
        assert_eq!(page.edge, SubtitleEdge::LADDER[0], "the edges wrap");
        page.background = SubtitleBackground::LADDER[0];
        page.step_field(Field::Background, -1);
        assert_eq!(page.background, *SubtitleBackground::LADDER.last().unwrap(), "and the backgrounds, both ways");
        assert_eq!((page.steps(Field::Edge), page.steps(Field::Background)), (Steps::BOTH, Steps::BOTH));

        page.tone = SubtitleTone::LADDER[0];
        page.step_field(Field::Color, -1);
        assert_eq!(page.tone, *SubtitleTone::LADDER.last().unwrap(), "the colours wrap");

        page.state.ratio = 0;
        page.step_field(Field::Aspect, 1);
        assert_eq!(page.ratio().label, "1.85:1");
        page.state.scene = (SCENE_CHOICES - 1) as u8;
        page.step_field(Field::Scene, 1);
        assert_eq!(page.state.scene, 0, "the scenes wrap, back to Auto");
        assert_eq!(page.size, SubtitleSize::from_px(SubtitleSize::MAX_PX), "the picture is not a setting");
    }

    /// **A step is written as it is made, and only a saved setting is**: the menu's `Stepped` answer moves the
    /// value, re-declares the row's read-out and writes the setting; the scene and the aspect ratio never are.
    #[test]
    fn a_step_writes_the_setting_at_once_and_the_picture_is_never_written() {
        let mut page = page();
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        page.run(Out::Stepped(Field::Aspect, 1), &mut fx);
        page.run(Out::Picked(Field::Scene), &mut fx);
        assert_eq!(page.changes(), Vec::new(), "the picture is not a setting");
        assert!(!page.state.io.busy, "nothing to write");
        let before = page.size;
        page.run(Out::Stepped(Field::Size, 1), &mut fx);
        assert_ne!(page.size, before);
        assert!(page.state.io.busy, "the size is written at once");
        let size_row = &page.menu.form().table.sections[0].rows[Field::Size.index()];
        assert_eq!(size_row.value.as_deref(), Some(plx_appkit::track_menu::subtitle_size_px_label(page.size).as_str()), "the row reads the new value");
        drop(fx);
        assert_eq!(super::super::tests::preference_commands(&out), 1, "one write");
    }

    /// **A step made while a write is in flight is not lost when the page leaves first**: BACK asks for what the
    /// receipt would have sent, so the last size stepped is the one written.
    #[test]
    fn leaving_with_a_write_in_flight_still_writes_the_last_step() {
        let mut page = page();
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        page.run(Out::Stepped(Field::Size, 1), &mut fx);
        assert!(page.state.io.busy, "the first step's write is in flight");
        page.run(Out::Stepped(Field::Size, 1), &mut fx);
        page.run(Out::Stepped(Field::Font, 1), &mut fx);
        let (size, font) = (page.size, page.font);
        page.run(Out::Dismiss, &mut fx);
        drop(fx);
        use plx_media::route::Choice;
        let chosen = |want: &dyn Fn(&Choice) -> bool| {
            out.iter().any(|e| matches!(&e.fx, Fx::App(AppFx::Preferences(PreferenceCmd::Choose(c, _))) if want(c)))
        };
        assert!(chosen(&|c| matches!(c, Choice::SubtitleSize(s) if *s == size)), "the last size is written");
        assert!(chosen(&|c| matches!(c, Choice::SubtitleFont(f) if *f == font)), "and the font");
        assert!(out.iter().any(|e| matches!(e.fx, Fx::Nav(plx_machine::machine::NavOp::Pop))), "BACK pops the page");
        let writes = super::super::tests::preference_commands(&out);
        let leave = ScreenEvent::WillLeave(plx_machine::machine::Leave::ForGood);
        let mut more = Vec::new();
        let mut present = plx_machine::present::Present::new();
        Machine::<InnerHost>::step(&mut page, &leave, &context(1), &mut Effects::new(&mut more, MachineId::Instance(InstanceId(0)), &mut present));
        assert_eq!((writes, super::super::tests::preference_commands(&more)), (3, 0), "the teardown after BACK writes nothing twice");

        // the Settings surface closed over the page with a step waiting: the teardown writes it
        let mut page = self::page();
        let mut out = Vec::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        page.run(Out::Stepped(Field::Position, 1), &mut fx);
        page.run(Out::Stepped(Field::Position, 1), &mut fx);
        let position = page.position;
        Machine::<InnerHost>::step(&mut page, &leave, &context(1), &mut fx);
        drop(fx);
        assert!(
            out.iter().any(|e| matches!(&e.fx, Fx::App(AppFx::Preferences(PreferenceCmd::Choose(Choice::SubtitlePosition(p), _))) if *p == position)),
            "the last position is written"
        );
    }

    /// **A step back to the stored value while the step away is in flight is still written when the page leaves**:
    /// the working value then matches what is live and stored (the step away's optimistic publish has not reached
    /// the page's inputs yet), but the write in flight would land over it.
    #[test]
    fn leaving_after_a_step_back_during_a_write_still_writes_the_step_back() {
        use plx_media::route::Choice;
        let mut page = page();
        let stored = page.size;
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        page.run(Out::Stepped(Field::Size, 1), &mut fx);
        assert!(page.state.io.busy, "the step away's write is in flight");
        page.run(Out::Stepped(Field::Size, -1), &mut fx);
        assert_eq!(page.size, stored, "stepped back to the stored size");
        page.run(Out::Dismiss, &mut fx);
        drop(fx);
        let written: Vec<_> = out.iter().filter_map(|e| match &e.fx {
            Fx::App(AppFx::Preferences(PreferenceCmd::Choose(Choice::SubtitleSize(s), _))) => Some(*s),
            _ => None,
        }).collect();
        assert_eq!(written.len(), 2, "BACK writes the step back behind the step away: {written:?}");
        assert_eq!(written.last(), Some(&stored), "the stored size is the last one written");

        // the Settings surface closed over the page instead: the teardown writes it the same way
        let mut page = self::page();
        let stored = page.position;
        let mut out = Vec::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        page.run(Out::Stepped(Field::Position, 1), &mut fx);
        page.run(Out::Stepped(Field::Position, -1), &mut fx);
        let leave = ScreenEvent::WillLeave(plx_machine::machine::Leave::ForGood);
        Machine::<InnerHost>::step(&mut page, &leave, &context(1), &mut fx);
        drop(fx);
        let positions: Vec<_> = out.iter().filter_map(|e| match &e.fx {
            Fx::App(AppFx::Preferences(PreferenceCmd::Choose(Choice::SubtitlePosition(p), _))) => Some(*p),
            _ => None,
        }).collect();
        assert_eq!(positions.last(), Some(&stored), "the stored position is the last one written: {positions:?}");
        assert_eq!(positions.len(), 2);
    }

    /// **A profile switch under the page writes nothing for the profile seated next** (PR #1650 review). The account
    /// transaction holds a request only once an account load has landed; opened from an `Audio & subtitles` page whose
    /// load failed (only Retry and the Style editor row) it holds none, so the page itself keeps whose settings it opened
    /// on. A switch with a write in flight and a step waiting behind it pops the page and writes neither, nor does the
    /// teardown that follows.
    #[test]
    fn a_profile_switch_under_the_page_writes_nothing_for_the_next_profile() {
        let mut page = page();
        assert!(page.txn.request.is_none(), "premise: no account load has landed");
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        page.run(Out::Stepped(Field::Size, 1), &mut fx);
        page.run(Out::Stepped(Field::Size, 1), &mut fx);
        drop(fx);
        assert_eq!(super::super::tests::preference_commands(&out), 1, "premise: one write in flight, a step waiting");
        let next = seated("next", 2);
        let mut cx = context(Field::Size.key().0);
        cx.views.inputs = &next;
        for (label, ev) in [("tick", tick()), ("teardown", ScreenEvent::WillLeave(plx_machine::machine::Leave::ForGood))] {
            let mut out = Vec::new();
            Machine::<InnerHost>::step(&mut page, &ev, &cx, &mut Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present));
            assert_eq!(super::super::tests::preference_commands(&out), 0, "{label}: nothing is written for the next profile");
            if label == "tick" {
                assert!(super::super::tests::popped(&out), "the switch pops the page");
            }
        }
    }

    /// **A failed write does not drop the steps made behind it** (PR #1650 review). An optimistic write that fails
    /// keeps its pick live for the session (`route::How::Optimistic`), so the panel and the picture stay what the
    /// player uses only if the steps made while it was in flight still reach the app: they are written after the
    /// failure's receipt as after a success's.
    #[test]
    fn a_failed_write_still_writes_the_steps_made_behind_it() {
        use plx_media::route::Choice;
        let mut page = page();
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        page.run(Out::Stepped(Field::Size, 1), &mut fx);
        page.run(Out::Stepped(Field::Size, 1), &mut fx);
        page.run(Out::Stepped(Field::Font, 1), &mut fx);
        drop(fx);
        let (size, font) = (page.size, page.font);
        let mut answers = vec![false];
        let (mut sizes, mut fonts) = (Vec::new(), Vec::new());
        for _ in 0..6 {
            for e in out {
                if let Fx::App(AppFx::Preferences(PreferenceCmd::Choose(choice, reply))) = e.fx {
                    match choice {
                        Choice::SubtitleSize(s) => sizes.push(s),
                        Choice::SubtitleFont(f) => fonts.push(f),
                        _ => {}
                    }
                    reply.send(if answers.is_empty() { true } else { answers.remove(0) }).unwrap();
                }
            }
            out = drive(&mut page, tick(), Field::Font.key().0);
        }
        assert_eq!(sizes.last(), Some(&size), "the last size stepped is written after the failure: {sizes:?}");
        assert_eq!(fonts.last(), Some(&font), "and the font: {fonts:?}");
        assert!(!page.state.io.busy, "nothing is left in flight");
    }

    /// **The page opens on Auto, the pictures in turn**: its Tick hands the shared cycle every bundled picture, a
    /// scene the row holds empties it (the neutral ground has no picture to cycle), and Auto again refills it. The
    /// cycle turns only while the page is on screen and the app in the foreground.
    #[test]
    fn auto_cycles_the_pictures_and_a_held_scene_stops_it() {
        let mut page = page();
        assert!(page.scene().is_none(), "Auto is the default");
        assert_eq!(page.value(Field::Scene), plx_os::i18n::msg::settings_subtitle_style_scene_auto());
        assert_eq!(page.frames(), ["/plx/bundled/subscene-day.jpg", "/plx/bundled/subscene-night.jpg", "/plx/bundled/subscene-dusk.jpg"]);
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        let tick = ScreenEvent::Tick(plx_machine::machine::Tick { ms: 16, dt_us: 16_000 });
        Machine::<InnerHost>::step(&mut page, &tick, &context(1), &mut fx);
        assert!(!page.cycle.is_empty(), "the first Tick hands the cycle its pictures");
        for (choice, frames) in [(1, false), (SCENES.len(), false), (0, true)] {
            page.state.scene = choice as u8;
            Machine::<InnerHost>::step(&mut page, &tick, &context(1), &mut fx);
            assert_eq!(!page.cycle.is_empty(), frames, "choice {choice}: a held scene stops the cycle, Auto restarts it");
        }
        assert_eq!(page.value(Field::Scene), plx_os::i18n::msg::settings_subtitle_style_scene_auto());
        for (ev, shown, suspended) in [
            (ScreenEvent::Cover, false, false),
            (ScreenEvent::Uncover, true, false),
            (ScreenEvent::Suspend, true, true),
            (ScreenEvent::Resume, true, false),
        ] {
            Machine::<InnerHost>::step(&mut page, &ev, &context(1), &mut fx);
            assert_eq!((page.shown, page.suspended), (shown, suspended));
        }
    }

    /// **A write that fails says so** in a note under the saved settings (the rows read what is in force), and the
    /// next write that lands takes the note away.
    #[test]
    fn a_failed_write_says_so_under_the_settings_until_one_lands() {
        let mut page = page();
        let notes = |page: &SubtitleStylePage| page.menu.form().table.sections[0].rows.iter().filter(|r| r.is_note()).count();
        for (ok, want) in [(false, 1), (true, 0)] {
            let mut out = Vec::new();
            let mut present = plx_machine::present::Present::new();
            let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
            page.run(Out::Stepped(Field::Size, 1), &mut fx);
            drop(fx);
            let Some(Fx::App(AppFx::Preferences(PreferenceCmd::Choose(plx_media::route::Choice::SubtitleSize(_), reply)))) =
                out.into_iter().map(|e| e.fx).find(|f| matches!(f, Fx::App(AppFx::Preferences(_))))
            else {
                panic!("a size step writes")
            };
            assert_eq!(notes(&page), 0, "a write in flight says nothing");
            reply.send(ok).unwrap();
            drive(&mut page, tick(), Field::Size.key().0);
            assert_eq!(notes(&page), want, "written: {ok}");
            assert!(!page.state.io.busy);
        }
    }

    /// OK steps a list forward and leaves a range alone; BACK and the header leave the page.
    #[test]
    fn ok_steps_a_list_forward_and_back_leaves() {
        let mut page = page();
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        let (position, size) = (page.position, page.size);
        page.run(Out::Picked(Field::Position), &mut fx);
        page.run(Out::Picked(Field::Size), &mut fx);
        assert_eq!((page.position, page.size), (position, size), "a range is not stepped by OK");
        let font = page.font;
        page.run(Out::Picked(Field::Font), &mut fx);
        assert_ne!(page.font, font, "OK steps a list forward");
        page.run(Out::Dismiss, &mut fx);
        drop(fx);
        assert!(out.iter().any(|e| matches!(e.fx, Fx::Nav(plx_machine::machine::NavOp::Pop))), "BACK pops the page");
    }

    /// **A face that lacks the account's subtitle language's letters says so** under the Font read-out:
    /// Inter and Arimo have no Arabic, Latin is theirs, and nothing is said of LG Display until the set's
    /// own file has been read, nor before the account's settings have loaded.
    #[test]
    fn a_font_without_the_subtitle_languages_letters_says_so() {
        use plx_plex::plex::account::AudioPreferences;
        let _serial = plx_base::testlock::serial();
        let mut page = page();
        page.font = SubtitleFont::Inter;
        assert_eq!(page.font_note(), None, "no account settings yet: nothing to say");
        for (code, said) in [("ar", true), ("fa", true), ("fi", false), ("", false)] {
            let account = super::super::tests::Account::new("style-note", 3,
                AudioPreferences { subtitle_language: Some(code.into()), ..Default::default() });
            page.txn.snapshot = Some(account.snapshot.clone());
            // named as the account's own language row names it
            let note = plx_os::i18n::msg::widgets_tracks_style_font_fallback(plx_plex::plex::languages::label(code));
            for font in [SubtitleFont::Inter, SubtitleFont::Arimo] {
                page.font = font;
                assert_eq!(page.font_note(), said.then(|| note.clone()), "{code:?} {font:?}");
            }
            page.font = SubtitleFont::LgDisplay;
            page.inputs.system_face = None;
            assert_eq!(page.font_note(), None, "{code:?}: nothing is said of the set's face unread");
            // the host's reading of a face that draws Latin, Greek and Cyrillic only
            page.inputs.system_face = Some(plx_media::player::text_style::Drawn { scripts: 0, cjk: false });
            assert_eq!(page.font_note(), said.then(|| note.clone()), "{code:?}: the set's face as read");
        }
    }

    /// The sample is drawn in the face the subtitles draw, so its box is sized for the face libass draws
    /// (#657): the set's own face while it has been read, Inter while it has not; a bundled face either way.
    #[test]
    fn the_sample_draws_the_face_the_subtitles_draw() {
        use plx_media::player::text_style::Drawn;
        let mut page = page();
        page.font = SubtitleFont::LgDisplay;
        page.background = SubtitleBackground::Solid;
        page.inputs.system_face = None;
        let unread = page.sample_picks();
        assert_eq!(unread.font, SubtitleFont::Inter, "the set's face unread: libass draws Inter");
        assert_eq!(unread.background, SubtitleBackground::Solid, "every other pick is the page's own");
        page.inputs.system_face = Some(Drawn { scripts: 0, cjk: false });
        assert_eq!(page.sample_picks().font, SubtitleFont::LgDisplay, "the set's face as read");
        for system_face in [None, Some(Drawn { scripts: 0, cjk: false })] {
            page.inputs.system_face = system_face;
            page.font = SubtitleFont::Arimo;
            assert_eq!(page.sample_picks().font, SubtitleFont::Arimo, "{system_face:?}: a bundled face draws itself");
        }
    }

    /// A profile's own pick that differs from the legacy install-wide key is what the page opens on.
    #[test]
    fn the_page_opens_on_the_profiles_own_pick() {
        use plx_plex::plex::session::ProfilePrefs;
        let own = SubtitleSize::from_px(48);
        let inputs = crate::registry::ScreenInputs {
            preferences: Some(ProfilePrefs {
                subtitle_size: Some(own),
                subtitle_font: Some(SubtitleFont::Arimo),
                subtitle_edge: Some(SubtitleEdge::DropShadow),
                subtitle_background: Some(SubtitleBackground::Translucent),
                ..Default::default()
            }),
            ..crate::registry::capture_fixture()
        };
        let page = SubtitleStylePage::new(EntryId(1), &inputs);
        assert_eq!((page.size, page.font), (own, SubtitleFont::Arimo));
        assert_eq!((page.edge, page.background), (SubtitleEdge::DropShadow, SubtitleBackground::Translucent));
    }

    /// **Every row, value and note of the panel fits it in every shipped language**, through the real builder
    /// ([`style_form`]) at the width the menu sizes it to: each field's widest read-out, both ways a row can
    /// stand at a range's end, and the Font note named for a long language.
    #[test]
    fn every_row_of_the_panel_fits_in_every_language() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let _serial = plx_base::testlock::serial();
        let mut out = Vec::new();
        for language in SHIPPED {
            let _guard = language_on_this_thread_for_test(language);
            let mut page = page();
            for size in [SubtitleSize::from_px(SubtitleSize::MIN_PX), SubtitleSize::from_px(SubtitleSize::MAX_PX)] {
                for position in [SubtitlePosition::LOW, SubtitlePosition::HIGH] {
                    for (i, font) in SubtitleFont::LADDER.iter().enumerate() {
                        let (scene, tone, ratio) = (i % SCENE_CHOICES, i % SubtitleTone::LADDER.len(), i % RATIOS.len());
                        (page.size, page.position, page.font) = (size, position, *font);
                        page.tone = SubtitleTone::LADDER[tone];
                        (page.state.scene, page.state.ratio) = (scene as u8, ratio as u8);
                        let mut readouts = page.readouts();
                        readouts.font_note = Some(plx_os::i18n::msg::widgets_tracks_style_font_fallback(
                            plx_plex::plex::languages::label("ar"),
                        ));
                        readouts.failed = Some(plx_os::i18n::msg::settings_playback_save_failed().into());
                        let mut menu: Menu<Infallible, Field, Field> = Menu::new(Host::Page, Class::Picker, BAND);
                        menu.step(Event::ReplaceRoot { slide: None }, &mut |p: Option<Infallible>| p.is_none().then(|| style_page(&readouts)));
                        for e in menu.form().table.app_fit_failures_hugged(language.tag()) {
                            if !out.contains(&e) {
                                out.push(e);
                            }
                        }
                    }
                }
            }
            // every edge and background name
            for (i, edge) in SubtitleEdge::LADDER.iter().enumerate() {
                page.edge = *edge;
                page.background = SubtitleBackground::LADDER[i % SubtitleBackground::LADDER.len()];
                let readouts = page.readouts();
                let mut menu: Menu<Infallible, Field, Field> = Menu::new(Host::Page, Class::Picker, BAND);
                menu.step(Event::ReplaceRoot { slide: None }, &mut |p: Option<Infallible>| p.is_none().then(|| style_page(&readouts)));
                for e in menu.form().table.app_fit_failures_hugged(language.tag()) {
                    if !out.contains(&e) {
                        out.push(e);
                    }
                }
            }
            // every scene and colour name, not only the ones the sweep above paired with a font
            for scene in 0..SCENE_CHOICES {
                for tone in SubtitleTone::LADDER {
                    page.state.scene = scene as u8;
                    page.tone = tone;
                    let readouts = page.readouts();
                    let mut menu: Menu<Infallible, Field, Field> = Menu::new(Host::Page, Class::Picker, BAND);
                    menu.step(Event::ReplaceRoot { slide: None }, &mut |p: Option<Infallible>| p.is_none().then(|| style_page(&readouts)));
                    for e in menu.form().table.app_fit_failures_hugged(language.tag()) {
                        if !out.contains(&e) {
                            out.push(e);
                        }
                    }
                }
            }
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }
}

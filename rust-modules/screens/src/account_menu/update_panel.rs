//! **Update available** — the fallback `Style::Alert` sheet when Homebrew Channel cannot be
//! launched automatically (`Opened::Absent | Refused | Bus | Unsupported`).
//!
//! Shares the Alert family frame with [`crate::about_panel`] (`PANEL_W = 1120`, `PAD = 48`,
//! `EDGE_CLEAR = 68`, `Ground::Sheet`, `DIM_PANEL`, closing on `BACK`/`OK` and swallowing every
//! other key and click). Arranges the reading ladder (eyebrow, versions, instructions, release-page
//! caption and URL) in a left reading column (`theme::layout::ROUTE_COPY_W`) opposite a
//! right-aligned, integer-scaled rounded QR plate, closing with the Alert family's hairline and
//! right-aligned `KeyHint` footer.

use plx_data::update_check::Offer;
use plx_machine::machine::{
    Canon, Cx, Edge, Effects, EntryId, FocusKey, Handled, InputKind, Key, LogicalState, Machine,
    Measure, NavOp,
};
use plx_ui::consts::{SCR_H, SCR_W};
use plx_ui::hstack::Item;
use plx_ui::qr::{QrCode, QrLink};
use plx_ui::screen::{At, Dir, Focusable, GroupSpec, Placed, RenderStrategy, Screen, ScreenEvent, Step};
use plx_ui::text_view::TextView;
use plx_ui::theme;
use plx_ui::vstack::{AlertHead, Anchor, VStack};
use plx_ui::widgets::{self, KeyHint};
use plx_ui::{Painter, Rect};

use crate::registry::ScreenInputsLike;

/// Canonical shape for [`UpdatePanelScreen`]. The screen holds no persisted interactive cursor.
pub const SHAPE: &str = "UpdatePanel{}";

const PANEL_W: f32 = 1120.0;
const PAD: f32 = theme::alert::PAD;
pub const CONTENT_W: f32 = PANEL_W - 2.0 * PAD;
const EDGE_CLEAR: f32 = 68.0;

/// Left reading column matches the shared route-copy measure (`660 px`) so release URLs stay on
/// one unbroken line and body prose balances across two lines.
const LEFT_W: f32 = theme::layout::ROUTE_COPY_W;
const COL_GAP: f32 = theme::space::XL;
const QR_COL_W: f32 = CONTENT_W - LEFT_W - COL_GAP;

const EYEBROW_LEAD: f32 = theme::alert::EYEBROW_LEAD;
const TITLE_LEAD: f32 = theme::alert::TITLE_LEAD;
/// Reading leading shared with [`crate::about_panel`]'s `SYN_LEAD` (`BODY × 1.5`).
const BODY_LEAD: f32 = 42.0;

const G_BODY: f32 = theme::space::MD;
const G_LINK: f32 = theme::space::LG;
const G_RULE: f32 = 32.0;
const G_FOOTER: f32 = theme::space::MD;

fn display_address(url: &str) -> &str {
    url.strip_prefix("https://").unwrap_or(url)
}

fn ink_height(view_h: f32, lead: f32, cap_h: f32) -> f32 {
    if view_h <= 0.0 {
        0.0
    } else {
        (view_h - lead + cap_h).max(0.0)
    }
}

fn link_block<'a>(caption: &'a str, addr: &'a str) -> QrLink<'a> {
    QrLink::new(caption, addr)
        .align(theme::alert::TEXT_ALIGN)
        .caption_color(theme::TEXT_TERTIARY)
        .gap(theme::space::SM)
        .wrap_slashes()
}

/// Measured variable-height blocks inside the Update alert's two-column body.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Blocks {
    pub versions: f32,
    pub body: f32,
    pub link: f32,
    pub qr: f32,
}

/// Panel-local y coordinates (relative to the sheet's top edge) and overall panel height.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Stack {
    pub eyebrow: f32,
    pub versions: f32,
    pub body: f32,
    pub link: f32,
    pub qr: f32,
    pub rule: f32,
    pub footer: f32,
    pub h: f32,
}

/// Compute vertical layout positions for the Update alert panel.
pub fn stack(b: Blocks) -> Stack {
    let present = |h: f32, gap: f32| if h > 0.0 { Item::new(h).before(gap) } else { Item::absent() };
    let head = AlertHead::new(0.0, b.versions, None);
    let left_items = [
        Item::new(head.h),
        present(b.body, G_BODY),
        present(b.link, G_LINK),
    ];
    let left = VStack::new(&left_items, 0.0, Anchor::Top(0.0));
    let left_h = (0..left_items.len())
        .rev()
        .find_map(|i| left.span(i).map(|(y, h)| y + h))
        .unwrap_or(0.0);

    let body_h = left_h.max(b.qr);
    let left_top = PAD + (body_h - left_h) * 0.5;
    let qr_top = if b.qr > 0.0 {
        PAD + (body_h - b.qr) * 0.5
    } else {
        0.0
    };
    let left_y = |i: usize| left.span(i).map_or(0.0, |(y, _)| left_top + y);

    let outer_items = [
        Item::new(body_h),
        Item::new(widgets::HAIRLINE_H).before(G_RULE),
        Item::new(KeyHint::height()).before(G_FOOTER),
    ];
    let outer = VStack::new(&outer_items, 0.0, Anchor::Top(PAD));
    let outer_y = |i: usize| outer.span(i).map_or(0.0, |(y, _)| y);
    let footer_end = outer.span(2).map_or(PAD, |(y, h)| y + h);

    Stack {
        eyebrow: left_top + head.eyebrow.y,
        versions: if b.versions > 0.0 { left_top + head.title.y } else { 0.0 },
        body: left_y(1),
        link: left_y(2),
        qr: qr_top,
        rule: outer_y(1),
        footer: outer_y(2),
        h: footer_end + KeyHint::pad_below(),
    }
}

/// Maximum vertical height permitted inside the glass edge keep-out.
pub const fn max_panel_h() -> f32 {
    SCR_H - 2.0 * EDGE_CLEAR
}

/// Centered screen rect for a panel of height `content_h`.
pub fn panel_rect(content_h: f32) -> Rect {
    let h = content_h.min(max_panel_h());
    Rect::new(
        (SCR_W - PANEL_W) * 0.5,
        ((SCR_H - h) * 0.5).max(EDGE_CLEAR),
        PANEL_W,
        h,
    )
}

fn fit_display_address(
    raw: &str,
    versions: f32,
    body: f32,
    caption: &str,
    text_w: f32,
    qr: f32,
    measure: &dyn Measure,
) -> (Stack, String) {
    let measure_with = |addr: &str| {
        let link_h = link_block(caption, addr).text_layout(text_w, measure).height;
        stack(Blocks {
            versions,
            body,
            link: link_h,
            qr,
        })
    };
    let s = measure_with(raw);
    if s.h <= max_panel_h() {
        return (s, raw.to_owned());
    }

    let boundaries: Vec<usize> = raw.char_indices().map(|(i, _)| i).collect();
    let mut lo = 0usize;
    let mut hi = boundaries.len().saturating_sub(1);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let candidate = format!("{}…", &raw[..boundaries[mid]]);
        if measure_with(&candidate).h <= max_panel_h() {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let addr = if lo > 0 {
        format!("{}…", &raw[..boundaries[lo]])
    } else if measure_with("…").h <= max_panel_h() {
        "…".to_owned()
    } else {
        String::new()
    };
    (measure_with(&addr), addr)
}

struct PanelLayout {
    stack: Stack,
    versions_text: String,
    addr: String,
    text_w: f32,
    qr_side: f32,
}

fn measure_panel(offer: &Offer, qr: Option<&QrCode>, measure: &dyn Measure) -> PanelLayout {
    let url = offer.url_or_fallback();
    let raw_addr = display_address(url);
    let versions_text =
        plx_os::i18n::msg::update_panel_versions(&offer.current.to_string(), &offer.latest.to_string());
    let body_text = plx_os::i18n::msg::update_panel_body();
    let caption_text = plx_os::i18n::msg::update_panel_qr_caption();

    let qr_side = qr.map_or(0.0, |code| code.pixel_side(QR_COL_W));
    let text_w = if qr_side > 0.0 { LEFT_W } else { CONTENT_W };

    let versions_view = TextView::new(&versions_text, theme::size::TITLE, theme::TEXT_PRIMARY)
        .with_measure(measure)
        .bold()
        .h(theme::alert::TEXT_ALIGN)
        .leading(TITLE_LEAD);
    let body_view = TextView::new(body_text, theme::size::BODY, theme::TEXT_READING)
        .with_measure(measure)
        .h(theme::alert::TEXT_ALIGN)
        .leading(BODY_LEAD);

    let versions_h = ink_height(
        versions_view.measure_h(text_w),
        TITLE_LEAD,
        measure.cap_h(theme::size::TITLE),
    );
    let body_h = ink_height(
        body_view.measure_h(text_w),
        BODY_LEAD,
        measure.cap_h(theme::size::BODY),
    );

    let (stack, addr) = fit_display_address(
        raw_addr,
        versions_h,
        body_h,
        caption_text,
        text_w,
        qr_side,
        measure,
    );
    PanelLayout {
        stack,
        versions_text,
        addr,
        text_w,
        qr_side,
    }
}

fn qr_prepare_rect() -> Rect {
    Rect::new(0.0, 0.0, QR_COL_W, QR_COL_W)
}

/// Modal `Style::Alert` sheet displaying update instructions and a QR link.
pub struct UpdatePanelScreen {
    entry: EntryId,
    last_offer: Option<Offer>,
    qr: Option<(String, QrCode)>,
    dismiss_requested: bool,
}

impl UpdatePanelScreen {
    pub fn new(entry: EntryId) -> Self {
        Self {
            entry,
            last_offer: None,
            qr: None,
            dismiss_requested: false,
        }
    }

    fn current_offer(&mut self, live: Option<&Offer>) -> Option<Offer> {
        if let Some(offer) = live {
            if self.last_offer.as_ref() != Some(offer) {
                self.last_offer = Some(offer.clone());
            }
            return Some(offer.clone());
        }
        self.last_offer.clone()
    }

    fn ensure_qr(&mut self, url: &str) {
        if self.qr.as_ref().is_some_and(|(cached, _)| cached == url) {
            return;
        }
        self.qr = QrCode::new(url).ok().map(|code| (url.to_owned(), code));
    }
}

impl<H: crate::registry::AppLike + ScreenInputsLike> Machine<H> for UpdatePanelScreen {
    type Ev = ScreenEvent<H>;

    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) -> Handled {
        if let Some(offer) = H::screen_inputs(cx).update.offer.as_ref() {
            self.current_offer(Some(offer));
        }
        match ev {
            ScreenEvent::Tick(_) => {
                if !self.dismiss_requested && H::screen_inputs(cx).update.offer.is_none() {
                    self.dismiss_requested = true;
                    fx.push(plx_machine::machine::Fx::Nav(NavOp::Dismiss(self.entry)));
                }
                Handled::Yes
            }
            ScreenEvent::Input(input) => match input.kind {
                InputKind::Key {
                    key: Key::Back | Key::Ok,
                    edge: Edge::Down,
                    ..
                } => {
                    if !self.dismiss_requested {
                        self.dismiss_requested = true;
                        fx.push(plx_machine::machine::Fx::Nav(NavOp::Dismiss(self.entry)));
                    }
                    Handled::Yes
                }
                InputKind::Key { .. } | InputKind::Click { .. } | InputKind::Pointer { .. } => {
                    Handled::Yes
                }
                _ => Handled::No,
            },
            _ => Handled::No,
        }
    }
}

impl<H: crate::registry::AppLike> Focusable<H> for UpdatePanelScreen {
    fn groups(&self, _cx: &Cx<'_, H>, _out: &mut Vec<GroupSpec>) {}
    fn group_of(&self, _key: &u32, _cx: &Cx<'_, H>) -> Option<plx_machine::machine::GroupId> {
        None
    }
    fn neighbour(&self, _key: FocusKey<u32>, _dir: Dir, _cx: &Cx<'_, H>) -> Step<u32> {
        Step::Edge
    }
    fn place(&self, _key: &u32, _cx: &Cx<'_, H>, _at: At) -> Option<Placed> {
        None
    }
    fn reconcile(&self, want: FocusKey<u32>, _cx: &Cx<'_, H>) -> FocusKey<u32> {
        want
    }
    fn seat(&self, _g: plx_machine::machine::GroupId, _from: Placed, _cx: &Cx<'_, H>) -> FocusKey<u32> {
        FocusKey {
            entry: self.entry,
            elem: 0,
        }
    }
}

impl LogicalState for UpdatePanelScreen {
    fn write(&self, _c: &mut Canon) {}
    fn probe(&self, out: &mut String) {
        out.push_str(crate::registry::word::UPDATE_PANEL);
    }
}

impl<H: crate::registry::AppLike + ScreenInputsLike> Screen<H> for UpdatePanelScreen {
    fn name(&self) -> &'static str {
        crate::registry::word::UPDATE_PANEL
    }
    fn state(&self) -> &dyn LogicalState {
        self
    }
    fn crumb(&self, _cx: &Cx<'_, H>) -> Option<std::borrow::Cow<'_, str>> {
        None
    }
    fn prepare(&mut self, _b: &mut plx_ui::frame::Budget, cx: &Cx<'_, H>) {
        let Some(offer) = self.current_offer(H::screen_inputs(cx).update.offer.as_ref()) else {
            return;
        };
        let url = offer.url_or_fallback();
        self.ensure_qr(url);
        if let Some((_, qr)) = self.qr.as_mut() {
            qr.prepare(qr_prepare_rect());
        }
    }
    fn scrim(&self) -> plx_ui::screen::Scrim {
        plx_ui::screen::Scrim::dim(theme::underlay::DIM_PANEL)
    }
    fn draw(&mut self, f: &mut plx_ui::screen::DrawFrame<'_, '_, H>) {
        let Some(offer) = self.current_offer(H::screen_inputs(f.cx).update.offer.as_ref()) else {
            return;
        };
        let url = offer.url_or_fallback();
        self.ensure_qr(url);

        let appear = f.page_alpha;
        let measure = f.measure;
        let qr_ref = self.qr.as_ref().map(|(_, code)| code);
        let layout = measure_panel(&offer, qr_ref, measure);
        let s = layout.stack;
        let r = panel_rect(s.h);
        let p = Painter::root()
            .alpha(appear)
            .translate(0.0, plx_ui::popover::Popover::RISE * (1.0 - appear));

        plx_ui::widgets::panel_ground(
            p,
            r,
            theme::ALERT_PANEL_RAD,
            f.underlay,
            plx_ui::widgets::Ground::Sheet,
        );

        let cx = r.x + PAD;
        let text_w = layout.text_w;
        TextView::new(
            plx_os::i18n::msg::update_panel_eyebrow(),
            theme::size::CAPTION,
            theme::TEXT_TERTIARY,
        )
        .bold()
        .h(theme::alert::TEXT_ALIGN)
        .leading(EYEBROW_LEAD)
        .max_lines(1)
        .draw(p, Rect::new(cx, r.y + s.eyebrow, text_w, 0.0));

        if s.versions > 0.0 {
            TextView::new(&layout.versions_text, theme::size::TITLE, theme::TEXT_PRIMARY)
                .with_measure(measure)
                .bold()
                .h(theme::alert::TEXT_ALIGN)
                .leading(TITLE_LEAD)
                .draw(p, Rect::new(cx, r.y + s.versions, text_w, 0.0));
        }

        if s.body > 0.0 {
            TextView::new(
                plx_os::i18n::msg::update_panel_body(),
                theme::size::BODY,
                theme::TEXT_READING,
            )
            .with_measure(measure)
            .h(theme::alert::TEXT_ALIGN)
            .leading(BODY_LEAD)
            .draw(p, Rect::new(cx, r.y + s.body, text_w, 0.0));
        }

        if s.link > 0.0 {
            link_block(plx_os::i18n::msg::update_panel_qr_caption(), &layout.addr).draw_text(
                p,
                (cx, r.y + s.link),
                text_w,
                measure,
            );
        }

        if let Some((_, qr)) = self.qr.as_ref() {
            if layout.qr_side > 0.0 {
                // Flush-right on the content padding edge so the QR plate aligns with the
                // hairline and KeyHint right margin, vertically centered against the body band.
                let qr_x = (r.x + r.w - PAD - layout.qr_side).round();
                let qr_y = (r.y + s.qr).round();
                qr.draw(p, Rect::new(qr_x, qr_y, layout.qr_side, layout.qr_side));
            }
        }

        widgets::hairline(p, cx, r.y + s.rule, CONTENT_W);

        let hint = KeyHint::translated(plx_os::i18n::msg::widgets_hint_return("\u{fffc}"), c"BACK");
        hint.draw(
            p,
            r.x + r.w - PAD - hint.width(measure),
            r.y + s.footer + KeyHint::height() * 0.5,
            measure,
        );
    }
    fn render(&self) -> RenderStrategy {
        RenderStrategy::Page
    }
    fn focus_source(&self) -> plx_ui::screen::FocusSource {
        plx_ui::screen::FocusSource::Engine
    }
    fn hit_source(&self) -> plx_ui::screen::HitSource {
        plx_ui::screen::HitSource::Engine
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

/// Outermost bounds of the panel at its maximum safe height, for the app-wide overscan audit.
#[cfg(any(test, feature = "test-support"))]
pub fn overscan_rects(out: &mut Vec<(&'static str, Rect)>) {
    out.push(("update panel", panel_rect(max_panel_h())));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::registry::{AppFx, AppMsg, ScreenInputs};
    use plx_data::update_check::{AppVersion, Offer, UpdateView};
    use plx_machine::machine::{
        FocusRead, Fx, Host, InputEvent, InputOwner, PressRead, ScreenArg, ScreenId, Source,
        Stamped, Tick,
    };
    use plx_machine::present::Present;

    #[derive(Clone, PartialEq, Eq)]
    struct TestArg;
    impl LogicalState for TestArg {
        fn write(&self, c: &mut Canon) {
            c.u32(0);
        }
        fn probe(&self, _: &mut String) {}
    }
    impl ScreenArg for TestArg {
        fn chrome(&self) -> plx_machine::machine::Chrome {
            plx_machine::machine::Chrome::None
        }
        fn id(&self) -> ScreenId {
            ScreenId(702)
        }
        fn title(&self) -> Option<&str> {
            None
        }
        fn same_instance(&self, other: &Self) -> bool {
            self == other
        }
    }

    #[derive(Clone, Default, Debug)]
    struct TestInit;
    impl LogicalState for TestInit {
        fn write(&self, _: &mut Canon) {}
        fn probe(&self, _: &mut String) {}
    }

    struct TestHost;
    impl Host for TestHost {
        type Arg = TestArg;
        type Fx = AppFx;
        type Msg = AppMsg;
        type Elem = u32;
        type Views<'a> = &'a ScreenInputs;
        type Init = TestInit;
        type Memory = TestInit;
    }

    impl ScreenInputsLike for TestHost {
        fn screen_inputs<'a>(cx: &Cx<'a, Self>) -> &'a ScreenInputs {
            cx.views
        }
    }

    const ENTRY: EntryId = EntryId(9);

    fn sample_offer(release_url: Option<&str>) -> Offer {
        Offer {
            current: AppVersion::parse("0.11.0").unwrap(),
            latest: AppVersion::parse("0.12.0").unwrap(),
            dot: false,
            release_url: release_url.map(str::to_owned),
        }
    }

    fn inputs_with_offer(offer: Option<Offer>) -> ScreenInputs {
        let mut inputs = ScreenInputs::default();
        inputs.update = UpdateView {
            enabled: true,
            offer,
        };
        inputs
    }

    fn make_cx<'a>(inputs: &'a ScreenInputs, measure: &'a dyn Measure) -> Cx<'a, TestHost> {
        Cx {
            views: inputs,
            tick: Tick::default(),
            measure,
            press: PressRead::default(),
            modal: Default::default(),
            page_image: Default::default(),
            hold_hint: Default::default(),
            focus: FocusRead::default(),
            owner: InputOwner::Entry(ENTRY),
        }
    }

    fn step_panel(
        panel: &mut UpdatePanelScreen,
        inputs: &ScreenInputs,
        ev: ScreenEvent<TestHost>,
    ) -> (Vec<Stamped<TestHost>>, Handled) {
        let measure = plx_ui::fixture::FixtureMeasure;
        let cx = make_cx(inputs, &measure);
        let (mut out, mut present) = (Vec::new(), Present::new());
        let mut fx = Effects::new(&mut out, plx_machine::machine::MachineId::Nav, &mut present);
        let handled = panel.step(&ev, &cx, &mut fx);
        (out, handled)
    }

    fn dismissed(out: &[Stamped<TestHost>]) -> bool {
        out.iter()
            .any(|s| matches!(&s.fx, Fx::Nav(NavOp::Dismiss(id)) if *id == ENTRY))
    }

    pub(crate) fn update_panel_conforms() -> plx_ui::a11y::Namespaces {
        let inputs = inputs_with_offer(Some(sample_offer(None)));
        let measure = plx_ui::fixture::FixtureMeasure;
        let cx = make_cx(&inputs, &measure);
        vec![plx_ui::a11y::conform::<TestHost, _>(
            &UpdatePanelScreen::new(ENTRY),
            &cx,
        )]
    }

    #[test]
    fn back_and_ok_dismiss_and_other_keys_swallowed() {
        let inputs = inputs_with_offer(Some(sample_offer(None)));
        for key in [Key::Back, Key::Ok] {
            let mut panel = UpdatePanelScreen::new(ENTRY);
            let (out, handled) = step_panel(
                &mut panel,
                &inputs,
                ScreenEvent::Input(InputEvent {
                    kind: InputKind::Key {
                        key,
                        sym: 0,
                        wcode: 0,
                        edge: Edge::Down,
                        at_edge: false,
                    },
                    at: Tick::default(),
                    source: Source::Sdl,
                }),
            );
            assert_eq!(handled, Handled::Yes);
            assert!(dismissed(&out), "{key:?} should dismiss UpdatePanel");
        }

        let mut panel = UpdatePanelScreen::new(ENTRY);
        for key in [Key::Up, Key::Down, Key::Left, Key::Right] {
            let (out, handled) = step_panel(
                &mut panel,
                &inputs,
                ScreenEvent::Input(InputEvent {
                    kind: InputKind::Key {
                        key,
                        sym: 0,
                        wcode: 0,
                        edge: Edge::Down,
                        at_edge: false,
                    },
                    at: Tick::default(),
                    source: Source::Sdl,
                }),
            );
            assert_eq!(handled, Handled::Yes);
            assert!(out.is_empty(), "{key:?} must be swallowed");
        }

        let (out, handled) = step_panel(
            &mut panel,
            &inputs,
            ScreenEvent::Input(InputEvent {
                kind: InputKind::Click {
                    x: 10.0,
                    y: 10.0,
                    hit: None,
                },
                at: Tick::default(),
                source: Source::Sdl,
            }),
        );
        assert_eq!(handled, Handled::Yes);
        assert!(out.is_empty(), "Alert panel must swallow clicks");
    }

    #[test]
    fn disappearing_offer_dismisses_the_panel_and_retains_last_offer_for_fade() {
        let offer = sample_offer(None);
        let with_offer = inputs_with_offer(Some(offer.clone()));
        let no_offer = inputs_with_offer(None);
        let mut panel = UpdatePanelScreen::new(ENTRY);

        let (out, _) = step_panel(&mut panel, &with_offer, ScreenEvent::Tick(Tick::default()));
        assert!(out.is_empty(), "offer present keeps panel open");

        let (out, _) = step_panel(&mut panel, &no_offer, ScreenEvent::Tick(Tick::default()));
        assert!(dismissed(&out), "disappearing offer dismisses panel");
        assert_eq!(
            panel.current_offer(None).as_ref(),
            Some(&offer),
            "closing fade retains last seen offer after live offer clears"
        );

        let (out, _) = step_panel(&mut panel, &no_offer, ScreenEvent::Tick(Tick::default()));
        assert!(out.is_empty(), "dismiss is emitted once");
    }

    #[test]
    fn panel_uses_offer_url_or_fallback_for_display_address() {
        let with_url = sample_offer(Some("https://github.com/plyn-tv/plyn/releases/tag/v0.12.0"));
        assert_eq!(
            display_address(with_url.url_or_fallback()),
            "github.com/plyn-tv/plyn/releases/tag/v0.12.0"
        );
        let without_url = sample_offer(None);
        assert_eq!(
            without_url.url_or_fallback(),
            plx_data::update_check::FALLBACK_RELEASE_URL
        );
        assert_eq!(
            display_address(without_url.url_or_fallback()),
            display_address(plx_data::update_check::FALLBACK_RELEASE_URL)
        );
    }

    #[test]
    fn panel_fits_within_edge_clear_in_every_shipped_language() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let base_prefix = "https://github.com/plyn-tv/plyn/releases/tag/v0.99.99-rc.12/";
        let max_len_url = format!(
            "{base_prefix}{}",
            "a".repeat(plx_data::update_check::RELEASE_URL_BYTE_LIMIT - base_prefix.len())
        );
        assert_eq!(max_len_url.len(), plx_data::update_check::RELEASE_URL_BYTE_LIMIT);
        assert!(QrCode::new(&max_len_url).is_ok());

        let offers = [
            sample_offer(Some("https://github.com/plyn-tv/plyn/releases/tag/v0.99.99-rc.12")),
            sample_offer(Some(&max_len_url)),
        ];
        let measure = plx_base::fontcov::advances::ShippedMeasure;
        for offer in &offers {
            let qr = QrCode::new(offer.url_or_fallback()).ok();
            for language in SHIPPED {
                let _guard = language_on_this_thread_for_test(language);
                let layout = measure_panel(offer, qr.as_ref(), &measure);
                let s = layout.stack;
                assert!(layout.qr_side > 0.0);
                assert!(!layout.addr.is_empty());
                assert!(
                    s.h <= max_panel_h(),
                    "{} UpdatePanel height {} exceeds max_panel_h {} (addr len {})",
                    language.tag(),
                    s.h,
                    max_panel_h(),
                    layout.addr.len()
                );
                let rect = panel_rect(s.h);
                assert_eq!(rect.h, s.h);
                assert!(s.footer + KeyHint::height() + KeyHint::pad_below() <= rect.h + 0.001);
                assert!(rect.y >= EDGE_CLEAR && rect.y + rect.h <= SCR_H - EDGE_CLEAR);
            }
        }
        let mut rects = Vec::new();
        overscan_rects(&mut rects);
        assert_eq!(rects.len(), 1);
    }

    #[test]
    fn release_url_stays_single_line_and_missing_qr_reserves_no_column() {
        let measure = plx_base::fontcov::advances::ShippedMeasure;
        let standard = plx_ui::qr::pack_url_lines(
            "github.com/plyn-tv/plyn/releases/tag/v9.9.9",
            LEFT_W,
            theme::alert::TEXT_ALIGN,
            &measure,
        );
        assert_eq!(
            standard,
            vec!["github.com/plyn-tv/plyn/releases/tag/v9.9.9"],
            "standard release URL must sit on one unbroken line inside LEFT_W"
        );

        let long = plx_ui::qr::pack_url_lines(
            "github.com/plyn-tv/plyn/releases/tag/v0.99.99-rc.12/very-long-release-artifact-name-here",
            LEFT_W,
            theme::alert::TEXT_ALIGN,
            &measure,
        );
        assert_eq!(
            long,
            vec![
                "github.com/plyn-tv/plyn/releases/tag/v0.99.99-rc.12/",
                "very-long-release-artifact-name-here",
            ],
            "multi-segment URL should break cleanly on a slash without splitting the version tag"
        );

        let offer = sample_offer(Some("https://github.com/plyn-tv/plyn/releases/tag/v9.9.9"));
        let no_qr = measure_panel(&offer, None, &measure);
        assert_eq!(no_qr.qr_side, 0.0, "missing QR must not reserve an empty 300 px square");
        assert_eq!(no_qr.text_w, CONTENT_W, "missing QR expands reading column to CONTENT_W");
    }
}

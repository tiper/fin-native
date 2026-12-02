//! The shared item menu's destructive confirmation. Every operation leaves as an addressed effect.
use super::*;
use crate::registry::{MediaDeleteRequest, ScreenInputsLike};
use plx_plex::plex::DeleteResult;
use plx_ui::decision_alert::{AlertAnswers, Answers, Choice, DecisionAlert};
use plx_ui::screen::{Activate, AxisMask, EdgeRule, ElemKind, GroupKind, Hover, Seat, Stop};
use plx_os::i18n::msg;

const CANCEL: u32 = 240;
const DELETE: u32 = 241;

/// **The confirmation's answers as an accessibility id names them** (`alert.cancel` / `alert.delete`),
/// the shared projection every host of a `DecisionAlert` answers its a11y hooks from, so the
/// destructive answer has one name wherever it is asked and no host writes a second table of ids.
const DELETE_ANSWERS: AlertAnswers = AlertAnswers::new(GroupId(1), CANCEL, DELETE, "cancel", "delete");

pub(super) struct DeleteUi {
    pub request: Option<MediaDeleteRequest>,
    title: String,
    alert: DecisionAlert,
    // 0: menu, 1: confirmation, 2: waiting, 3: terminal error.
    phase: u32,
    result: Option<DeleteResult>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::{HostFixture, tick, with_cx};
    use plx_machine::machine::{InputEvent, InstanceId, MachineId, PressId, Source, Tick};

    fn question() -> DeleteUi {
        let mut ui = DeleteUi::new();
        ui.title = "Disposable movie".into();
        ui.request = Some(MediaDeleteRequest { sid: plx_plex::plex::ServerId::UNSET,
            rk: "42".into(), kind: 0, show_rk: String::new(), profile: 7,
            key: plx_plex::plex::ClientKey { instance: 1, token: 2, grant: 3 } });
        ui.open();
        ui
    }
    fn key(key: Key) -> ScreenEvent<HostFixture> {
        ScreenEvent::Input(InputEvent { at: Tick::default(), source: Source::Sdl,
            kind: InputKind::Key { key, sym: 0, wcode: 0, edge: Edge::Down, at_edge: false } })
    }
    fn send(ui: &mut DeleteUi, ev: &ScreenEvent<HostFixture>, elem: u32) -> (bool, usize) {
        with_cx(|base| {
            let cx = Cx { views: base.views, tick: base.tick, measure: base.measure, press: base.press,
                modal: Default::default(), page_image: Default::default(), hold_hint: Default::default(),
                owner: base.owner, focus: plx_machine::machine::FocusRead {
                    current: Some(FocusKey { entry: EntryId(7), elem }), ..Default::default() } };
            let mut out = Vec::new();
            let mut present = plx_machine::present::Present::new();
            let handled = ui.step(EntryId(7), ev, &cx,
                &mut Effects::new(&mut out, MachineId::Instance(InstanceId(8)), &mut present));
            (handled, out.iter().filter(|effect| matches!(effect.fx, Fx::App(AppFx::MediaDelete(_)))).count())
        })
    }
    #[test]
    fn confirmation_keeps_arrow_and_ok_input_in_the_shared_engine() {
        let mut ui = question();
        for key in [Key::Right, Key::Left, Key::Ok] {
            assert_eq!(send(&mut ui, &self::key(key), CANCEL), (false, 0));
        }
        with_cx(|cx| {
            let mut groups = Vec::new();
            assert!(ui.groups(cx, &mut groups));
            assert!(matches!(groups[0].elem, ElemKind::Control), "keyboard OK must use the shared press machine");
        });
        assert_eq!(ui.reconcile(EntryId(7), FocusKey { entry: EntryId(7), elem: 13 }).elem, CANCEL);
        assert!(matches!(ui.neighbour(ui.cancel_key(EntryId(7)), Dir::Right), Step::Move(k) if k.elem == DELETE));
    }
    #[test]
    fn back_cancels_even_if_a_confirm_commit_was_already_queued() {
        let mut ui = question();
        assert_eq!(send(&mut ui, &key(Key::Back), DELETE).1, 0);
        assert!(!ui.alert.is_open());
        assert_eq!(send(&mut ui, &ScreenEvent::PressCommit(PressId(0)), DELETE).1, 0);
    }
    #[test]
    fn changed_profile_or_permission_is_a_failure_without_a_write() {
        let mut ui = question();
        assert_eq!(send(&mut ui, &ScreenEvent::PressCommit(PressId(0)), DELETE).1, 0);
        assert_eq!(ui.phase, 3);
        assert_eq!(ui.alert.answers(), Answers::One);
    }
    #[test]
    fn a_repeat_commit_while_waiting_never_submits_another_delete() {
        let mut ui = question();
        ui.phase = 2;
        assert_eq!(send(&mut ui, &ScreenEvent::PressCommit(PressId(0)), DELETE).1, 0);
        assert_eq!(ui.phase, 2);
    }

    fn hero_arg(rows: Vec<HeroCtl>) -> ItemMenuArg {
        // `rk` is what the hero's Play acts on (a show page's next-up episode); Delete names the page's show.
        ItemMenuArg { sid: plx_plex::plex::ServerId::UNSET, rk: "on-deck".into(),
            kind: ItemMenuKind::HeroOverflow { rows, opener: InstanceId(4), page: "42".into(),
                delete: Some(crate::registry::HeroDelete { rk: "42".into(), kind: 1,
                    title: "Disposable show".into(), show_rk: String::new() }) },
            host: EntryId(1), focus: None, anchor: [0; 4], loaded_episode: false,
            from_home: false, catalog: None, watchlist: None }
    }

    /// The hero's … holds the round buttons' overflow rows and then Delete, which names the page's own item.
    #[test]
    fn the_hero_overflow_ends_with_delete_for_the_pages_item() {
        let _guard = plx_base::testlock::serial();
        for rows in [Vec::new(), vec![HeroCtl::Restart, HeroCtl::Version]] {
            let mut menu = ItemMenuScreen::new(EntryId(7), hero_arg(rows.clone()));
            let mut inputs = crate::registry::ScreenInputs::default();
            inputs.deletable = std::sync::Arc::new(vec![(plx_plex::plex::ServerId::UNSET,
                plx_plex::plex::ClientKey { instance: 1, token: 2, grant: 3 })]);
            with_cx(|cx| menu.deletion.capture(&menu.arg, <HostFixture as crate::registry::MetadataLike>::metadata(cx), &inputs));
            let req = menu.deletion.request.clone().expect("deletion is offered on this server");
            assert_eq!((req.rk.as_str(), req.kind), ("42", 1), "the page's show, not the next-up episode");
            with_cx(|cx| menu.build_rows(<HostFixture as crate::registry::MetadataLike>::metadata(cx), DeckPress::Details));
            for (i, ctl) in rows.iter().enumerate() {
                assert!(matches!(menu.form().binding_at(i), Some(binding) if binding.id == ItemRow::Hero(*ctl)));
            }
            assert!(matches!(menu.form().binding_at(rows.len()), Some(binding) if binding.id == ItemRow::Delete));
            assert!(menu.form().binding_at(rows.len() + 1).is_none());
        }
    }

    /// Without the server's permission the hero's … offers no Delete, whatever the page captured.
    #[test]
    fn the_hero_overflow_offers_no_delete_without_permission() {
        let _guard = plx_base::testlock::serial();
        let mut menu = ItemMenuScreen::new(EntryId(7), hero_arg(vec![HeroCtl::Restart, HeroCtl::Version]));
        with_cx(|cx| menu.deletion.capture(&menu.arg, <HostFixture as crate::registry::MetadataLike>::metadata(cx), cx.views));
        assert!(menu.deletion.request.is_none());
    }

    /// **The confirmation names its answers.** While the sheet is up its two answers are the page's
    /// only elements and they are `alert.cancel` / `alert.delete` — the shared `AlertAnswers`
    /// projection every other `DecisionAlert` host answers from — so the destructive path is
    /// pressable by name, not only by its raw element number. The waiting and error cards offer ONE
    /// answer, so they advertise no Delete slot, and the menu's own rows answer again once it closes.
    /// **The alert stands in front of the lifted card, and the card stays.** A tile's menu keeps its
    /// card whole and lifted above the dim; the delete alert is drawn after that lift
    /// (`Screen::draw_over_opener`) for both its steps, so the card neither covers its text nor
    /// leaves, and the menu's own rows go back to the menu's pass once the alert is gone.
    #[test]
    fn the_delete_alert_is_drawn_over_the_lifted_card() {
        let _guard = plx_base::testlock::serial();
        let mut menu = ItemMenuScreen::new(EntryId(7), hero_arg(Vec::new()));
        let over = |menu: &ItemMenuScreen| Screen::<HostFixture>::draws_over_opener(menu);
        let alpha = |menu: &ItemMenuScreen| Screen::<HostFixture>::opener_alpha(menu);
        let whole = alpha(&menu);
        assert!(!over(&menu), "the rows are drawn in the menu's own pass");
        menu.deletion.request = Some(MediaDeleteRequest { sid: plx_plex::plex::ServerId::UNSET,
            rk: "42".into(), kind: 0, show_rk: String::new(), profile: 7,
            key: plx_plex::plex::ClientKey { instance: 1, token: 2, grant: 3 } });
        menu.deletion.title = "Disposable movie".into();
        menu.deletion.open();
        assert!(over(&menu), "the confirmation is drawn above the lifted card");
        assert_eq!(alpha(&menu), whole, "the card stays as the menu left it under the confirmation");
        menu.deletion.fail(DeleteResult::Forbidden);
        assert!(over(&menu), "so is the result");
        assert_eq!(alpha(&menu), whole, "and the card stays under the result too");
    }

    /// **Cancel closes the hero's … with the alert, not after it.** The alert stands in the glass's
    /// place, so the `…` is whole under it as a card is; Cancel dismisses the surface, and the glass
    /// drains on the frames the alert fades on, its dim with it. Red while the alert took every
    /// event: the glass never heard the close or a tick, so its dim stood at full until the surface
    /// was retired, and the Detail page brightened by a third and its `…` came back on that one frame.
    #[test]
    fn cancel_drains_the_hero_menu_with_the_alert() {
        let _guard = plx_base::testlock::serial();
        let mut menu = ItemMenuScreen::new(EntryId(7), hero_arg(Vec::new()));
        let step = |menu: &mut ItemMenuScreen, ev: &ScreenEvent<HostFixture>| with_cx(|cx| {
            let mut out = Vec::new();
            let mut present = plx_machine::present::Present::new();
            let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(8)), &mut present);
            <ItemMenuScreen as Machine<HostFixture>>::step(menu, ev, cx, &mut fx);
        });
        let dim = |menu: &ItemMenuScreen| {
            let scrim = Screen::<HostFixture>::scrim(menu);
            scrim.alpha * scrim.ramp.unwrap_or(1.0)
        };
        let alpha = |menu: &ItemMenuScreen| Screen::<HostFixture>::opener_alpha(menu);
        let handed = |menu: &ItemMenuScreen| Screen::<HostFixture>::handed_back(menu);
        step(&mut menu, &ScreenEvent::Mount);
        let mut ms = 0;
        tick(&mut menu, &mut ms, 90);
        assert_eq!(alpha(&menu), 0.0, "the glass stands over its button");
        let standing = dim(&menu);
        assert!(standing > 0.0);
        menu.deletion.request = Some(MediaDeleteRequest { sid: plx_plex::plex::ServerId::UNSET,
            rk: "42".into(), kind: 0, show_rk: String::new(), profile: 7,
            key: plx_plex::plex::ClientKey { instance: 1, token: 2, grant: 3 } });
        menu.deletion.title = "Disposable movie".into();
        menu.deletion.open();
        tick(&mut menu, &mut ms, 60);
        assert!(menu.deletion.alert.settled());
        assert_eq!(alpha(&menu), 1.0, "the button is whole under the alert, as a card is");
        assert!((dim(&menu) - standing).abs() < 1e-6, "the menu's dim stands under the alert");
        // Cancel: the alert fades and the surface is dismissed (the dispatcher delivers `Closing`).
        step(&mut menu, &ScreenEvent::PressCommit(PressId(0)));
        assert!(menu.deletion.visible() && !menu.deletion.alert.is_open());
        step(&mut menu, &ScreenEvent::Closing);
        let mut gone = None;
        for frame in 0..120 {
            tick(&mut menu, &mut ms, 1);
            assert!(!handed(&menu) || !menu.deletion.visible(), "frame {frame}: the surface is retired under the alert");
            if gone.is_none() && !menu.deletion.visible() {
                gone = Some(dim(&menu));
            }
            if handed(&menu) { break; }
        }
        let left = gone.expect("the alert faded");
        assert!(left < 0.01 * standing, "the menu's dim drained with the alert ({left} of {standing})");
        assert!(handed(&menu), "the glass handed its button back");
        assert_eq!(alpha(&menu), 1.0);
    }

    #[test]
    fn the_confirmation_names_its_answers_and_the_rows_return_when_it_closes() {
        use plx_ui::fixture::FixtureMeasure;
        use plx_machine::machine::{FocusRead, InputOwner, PressRead};
        let _guard = plx_base::testlock::serial();
        let path = |id: &str| plx_ui::a11y::A11yPath::parse_relative(id).expect("a relative id");
        let mut menu = ItemMenuScreen::new(EntryId(7), hero_arg(Vec::new()));
        let mut inputs = crate::registry::ScreenInputs::default();
        inputs.deletable = std::sync::Arc::new(vec![(plx_plex::plex::ServerId::UNSET,
            plx_plex::plex::ClientKey { instance: 1, token: 2, grant: 3 })]);
        with_cx(|cx| {
            menu.deletion.capture(&menu.arg, <HostFixture as crate::registry::MetadataLike>::metadata(cx), &inputs);
            menu.build_rows(<HostFixture as crate::registry::MetadataLike>::metadata(cx), DeckPress::Details);
        });
        // One event as the dispatcher delivers it, with the ring on `elem` and the server's
        // permission in the frame's inputs (what `with_cx`'s default inputs do not carry).
        let on = |menu: &mut ItemMenuScreen, elem: u32, ev: &ScreenEvent<HostFixture>| {
            let measure = FixtureMeasure;
            let cx = Cx { views: &inputs, tick: Tick::default(), measure: &measure,
                press: PressRead::default(), modal: Default::default(), page_image: Default::default(),
                hold_hint: Default::default(), owner: InputOwner::Entry(EntryId(7)),
                focus: FocusRead { current: Some(FocusKey { entry: EntryId(7), elem }), ..Default::default() } };
            let mut out = Vec::new();
            let mut present = plx_machine::present::Present::new();
            let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(8)), &mut present);
            <ItemMenuScreen as Machine<HostFixture>>::step(menu, ev, &cx, &mut fx);
        };
        let listed = |menu: &ItemMenuScreen, g: GroupId| with_cx(|cx| {
            let mut elems = Vec::new();
            Focusable::<HostFixture>::a11y_elems(menu, g, cx, &mut elems);
            elems
        });
        menu.deletion.open();
        with_cx(|cx| {
            plx_ui::a11y::conform::<HostFixture, _>(&menu, cx);
            for (id, elem) in [("alert.cancel", CANCEL), ("alert.delete", DELETE)] {
                assert_eq!(Focusable::<HostFixture>::a11y_find(&menu, &path(id), cx), Some(elem), "{id}");
                let a = Focusable::<HostFixture>::a11y(&menu, &elem, cx).expect("an answer projects");
                assert_eq!(a.path, path(id));
                assert_eq!(a.role, plx_ui::a11y::Role::Button);
            }
            assert_eq!(Focusable::<HostFixture>::a11y_find(&menu, &path("delete"), cx), None,
                "the menu's own Delete row is under the modal");
        });
        assert!(listed(&menu, GroupId(0)).is_empty(), "the page beneath a modal owns no element");
        assert_eq!(listed(&menu, GroupId(1)), [CANCEL, DELETE]);

        // OK on Delete: the waiting card, then the server's refusal. Each offers ONE answer, so
        // neither advertises a Delete slot.
        on(&mut menu, DELETE, &ScreenEvent::PressCommit(PressId(0)));
        assert_eq!(menu.deletion.phase, 2);
        let one_answer = |menu: &ItemMenuScreen| {
            with_cx(|cx| {
                plx_ui::a11y::conform::<HostFixture, _>(menu, cx);
                assert_eq!(Focusable::<HostFixture>::a11y_find(menu, &path("alert.delete"), cx), None);
                assert_eq!(Focusable::<HostFixture>::a11y_find(menu, &path("alert.cancel"), cx), Some(CANCEL));
            });
            assert_eq!(listed(menu, GroupId(1)), [CANCEL], "a one-answer card has no Delete slot");
        };
        one_answer(&menu);
        on(&mut menu, CANCEL, &ScreenEvent::App(crate::registry::AppMsg::MediaDelete(Some(DeleteResult::Forbidden))));
        assert_eq!(menu.deletion.phase, 3);
        one_answer(&menu);

        // BACK closes it; once the sheet is gone the menu's rows answer again.
        on(&mut menu, CANCEL, &key(Key::Back));
        let mut ms = 0;
        tick(&mut menu, &mut ms, 120);
        assert!(!menu.deletion.visible());
        with_cx(|cx| {
            plx_ui::a11y::conform::<HostFixture, _>(&menu, cx);
            assert_eq!(Focusable::<HostFixture>::a11y_find(&menu, &path("delete"), cx),
                Some(ItemRow::Delete.focus_key()), "the menu's Delete row is back");
            for id in ["alert.cancel", "alert.delete"] {
                assert_eq!(Focusable::<HostFixture>::a11y_find(&menu, &path(id), cx), None, "{id}");
            }
        });
        assert!(listed(&menu, GroupId(1)).is_empty());
    }
}
impl DeleteUi {
    pub fn new() -> Self { Self { request: None, title: String::new(), alert: DecisionAlert::new(), phase: 0, result: None } }
    pub fn capture(&mut self, arg: &ItemMenuArg, meta: plx_data::metadata::MetadataView<'_>, inputs: &crate::registry::ScreenInputs) {
        let Some((_, key)) = inputs.deletable.iter().find(|(sid, _)| *sid == arg.sid) else { return };
        // The target is the menu's own item, except under the Detail hero's …, whose `rk` is what Play
        // acts on (a show page's next-up episode): there it is the page's item the page captured.
        let mut rk = arg.rk.clone();
        let (kind, title, show_rk) = match &arg.kind {
            ItemMenuKind::HeroOverflow { delete: Some(subject), .. } => {
                rk = subject.rk.clone();
                (subject.kind, subject.title.clone(), subject.show_rk.clone())
            }
            ItemMenuKind::Card { row, .. } if (0..=3).contains(&row.kind) =>
                (row.kind, row.title.clone(), row.show_rk.clone()),
            ItemMenuKind::Episode { .. } => {
                let Some(d) = meta.current().filter(|d| d.sid == arg.sid) else { return };
                let Some(ep) = d.episodes.iter_loaded().map(|(_, ep)| ep).chain(d.on_deck.iter()).find(|ep| ep.rk == arg.rk) else { return };
                (3, format!("{} · S{} E{} · {}", d.title, ep.season, ep.index, ep.title), d.rk.clone())
            }
            ItemMenuKind::Season { show_rk, index, .. } => {
                let Some(d) = meta.current().filter(|d| d.sid == arg.sid && d.rk == *show_rk) else { return };
                (2, format!("{} · {}", d.title, d.seasons.iter().find(|season| season.index == *index)
                    .map(|season| season.title.clone()).unwrap_or_else(|| index.to_string())), show_rk.clone())
            }
            _ => return,
        };
        if rk.is_empty() || title.is_empty() { return; }
        self.request = Some(MediaDeleteRequest { sid: arg.sid, rk, kind, show_rk,
            profile: inputs.profile.generation, key: *key });
        self.title = title;
    }
    pub fn open(&mut self) {
        let Some(req) = &self.request else { return };
        let scope = match req.kind { 1 => msg::browse_delete_show(), 2 => msg::browse_delete_season(), _ => msg::browse_delete_leaf() };
        self.phase = 1;
        self.alert.open_card(msg::browse_delete_question_c(), vec![Cow::Owned(self.title.clone()), Cow::Borrowed(scope)], Answers::Two);
    }
    fn fail(&mut self, result: DeleteResult) {
        self.result = Some(result);
        let body = match result {
            DeleteResult::Forbidden => msg::browse_delete_forbidden(),
            DeleteResult::Missing => msg::browse_delete_missing(),
            DeleteResult::IdentityChanged => msg::browse_delete_changed(),
            _ => msg::browse_delete_uncertain(),
        };
        self.phase = 3;
        self.alert.open_card(msg::browse_delete_failed_c(), vec![Cow::Borrowed(body)], Answers::One);
    }
    pub fn visible(&self) -> bool { self.alert.visible() }
    /// The open card's answers, counted by the card that is up: the waiting and terminal-error
    /// cards offer ONE answer, so they name no Delete slot ([`AlertAnswers::counted`]).
    pub fn alert_answers(&self) -> AlertAnswers { DELETE_ANSWERS.counted(self.alert.answers()) }
    pub fn cancel_key(&self, entry: EntryId) -> FocusKey<u32> { FocusKey { entry, elem: CANCEL } }
    pub fn reconcile(&self, entry: EntryId, want: FocusKey<u32>) -> FocusKey<u32> {
        if self.group_of(want.elem).is_some() { want } else { self.cancel_key(entry) }
    }
    pub fn group_of(&self, elem: u32) -> Option<GroupId> {
        (elem == CANCEL || (elem == DELETE && self.phase == 1)).then_some(GroupId(1))
    }
    pub fn groups<H: AppLike>(&self, _: &Cx<'_, H>, out: &mut Vec<GroupSpec>) -> bool {
        if !self.visible() { return false; }
        out.push(GroupSpec { id: GroupId(1), kind: GroupKind::Row { wrap: false }, seat: Seat::First,
            reachable: AxisMask::BOTH, edge: [EdgeRule::Stop; 4], extent: Rect::FULL,
            len: if self.phase == 1 { 2 } else { 1 }, elem: ElemKind::Control });
        true
    }
    pub fn neighbour(&self, key: FocusKey<u32>, dir: Dir) -> Step<u32> {
        match (key.elem, dir, self.phase) {
            (CANCEL, Dir::Right, 1) => Step::Move(FocusKey { elem: DELETE, ..key }),
            (DELETE, Dir::Left, _) => Step::Move(FocusKey { elem: CANCEL, ..key }),
            _ => Step::Edge,
        }
    }
    pub fn place<H: AppLike>(&self, elem: u32, cx: &Cx<'_, H>) -> Option<Placed> {
        self.group_of(elem)?;
        let frames = self.alert.frames(cx.measure);
        let rect = if elem == DELETE { frames.1 } else { frames.0 };
        Some(Placed { rect, rest_rect: rect, clip: Rect::FULL, index: Some(u32::from(elem == DELETE)) })
    }
    pub fn step<H: AppLike + ScreenInputsLike>(&mut self, entry: EntryId, ev: &ScreenEvent<H>, cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) -> bool {
        if let ScreenEvent::App(crate::registry::AppMsg::MediaDelete(Some(result))) = ev {
            if self.phase == 2 {
                if *result == DeleteResult::Deleted { self.alert.dismiss(); fx.push(Fx::Nav(NavOp::Dismiss(entry))); }
                else { self.fail(*result); }
            }
            return true;
        }
        if !self.visible() { return false; }
        match ev {
            ScreenEvent::Tick(tick) => self.alert.update(tick.dt()),
            ScreenEvent::FocusMoved { to, .. } => self.alert.set_choice(if to.elem == DELETE { Choice::Destructive } else { Choice::Cancel }),
            ScreenEvent::Input(input) if matches!(input.kind, InputKind::Key { key: Key::Back, edge: Edge::Down, .. }) => {
                self.alert.dismiss(); fx.push(Fx::Nav(NavOp::Dismiss(entry)));
            }
            ScreenEvent::Input(input) => {
                if let InputKind::Key { key: Key::Up | Key::Down, edge: Edge::Down | Edge::Repeat, .. } = input.kind {
                    let delta = if matches!(input.kind, InputKind::Key { key: Key::Up, .. }) { -1 } else { 1 };
                    self.alert.scroll_by(cx.measure, delta);
                } else {
                    return false; // arrows and OK belong to the shared focus/press engine
                }
            }
            ScreenEvent::Activate(_) => {}, // pointer commits only through the shared press machine
            ScreenEvent::PressCommit(_) => {
                if !self.alert.is_open() { return true; }
                let elem = cx.focus.current.map_or(CANCEL, |k| k.elem);
                if elem == DELETE && self.phase == 1 {
                    let Some(req) = self.request.clone() else { return true };
                    let inputs = H::screen_inputs(cx);
                    if inputs.profile.generation != req.profile || !inputs.deletable.contains(&(req.sid, req.key)) {
                        self.fail(DeleteResult::IdentityChanged);
                    } else {
                        self.phase = 2;
                        self.alert.open_card(msg::browse_delete_working_c(), vec![Cow::Borrowed(msg::browse_delete_wait())], Answers::One);
                        fx.push(Fx::App(AppFx::MediaDelete(req)));
                    }
                } else if elem == CANCEL {
                    self.alert.dismiss(); fx.push(Fx::Nav(NavOp::Dismiss(entry)));
                }
            }
            _ => {},
        }
        true
    }
    /// The alert's dim, drawn in the menu's own pass: under the opener lift, so the card stays lifted.
    pub fn draw_scrim<H: AppLike>(&mut self, f: &mut DrawFrame<'_, '_, H>) {
        self.alert.draw_scrim(f);
    }
    /// The alert's sheet and its answers, drawn above the opener lift (`Screen::draw_over_opener`).
    pub fn draw<H: AppLike>(&mut self, entry: EntryId, f: &mut DrawFrame<'_, '_, H>) {
        let cancel = if self.phase == 1 { msg::settings_cancel_c() } else { msg::settings_login_close_c() };
        self.alert.draw(cancel, msg::settings_delete_c(), f.measure, f.route_navigation(), f.press);
        if self.alert.is_open() && self.alert.settled() {
            for elem in [CANCEL, DELETE] {
                let Some(placed) = self.place(elem, f.cx) else { continue };
                f.stop(plx_ui::Painter::root(), Stop { key: FocusKey { entry, elem }, rect: placed.rect,
                    rest_rect: placed.rest_rect, clip: Rect::FULL, hover: Hover::Focus, activate: Activate::Press });
            }
        }
    }
    pub fn write(&self, c: &mut Canon) {
        c.u32(self.phase).str(&self.title).bool(self.alert.is_open()).u32(self.alert.choice() as u32).u32(self.alert.scroll_target_bits());
        c.option(self.result.as_ref(), |c, result| { c.u32(*result as u32); });
        c.option(self.request.as_ref(), |c, req| { c.u32(req.sid.raw() as u32).str(&req.rk).u32(req.kind as u32).str(&req.show_rk).u32(req.profile).u32(req.key.instance).u32(req.key.token).u32(req.key.grant); });
    }
}

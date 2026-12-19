//! An unregistered screen speaks the existing product effects, not a fixture Host or route enum.
use super::*;
use plx_machine::machine::{Canon, Cx, Effects, FocusKey, Fx, GroupId, Handled, LogicalState, Machine, NavOp};
use plx_ui::frame::Budget;
use plx_ui::screen::{At, Dir, DrawFrame, Focusable, GroupSpec, Placed, Screen, ScreenEvent, Step};

#[derive(Default)]
struct Extension { fired: bool }
impl LogicalState for Extension {
    fn write(&self, c: &mut Canon) { c.bool(self.fired); }
    fn probe(&self, out: &mut String) { out.push_str(if self.fired { "fired" } else { "ready" }); }
}
impl Machine<AppHost> for Extension {
    type Ev = ScreenEvent<AppHost>;
    fn step(&mut self, event: &Self::Ev, _: &Cx<'_, AppHost>, fx: &mut Effects<'_, AppHost>) -> Handled {
        if matches!(event, ScreenEvent::Tick(_)) && !self.fired {
            self.fired = true;
            fx.push(Fx::App(AppFx::Store(plx_data::stores::StoreId::Metadata,
                plx_data::stores::StoreCmd::Metadata(plx_data::stores::metadata::MetadataCmd::Clear))));
            fx.push(Fx::Nav(NavOp::Push(AppArg::Search)));
            return Handled::Yes;
        }
        Handled::No
    }
}
impl Focusable<AppHost> for Extension {
    fn groups(&self, _: &Cx<'_, AppHost>, _: &mut Vec<GroupSpec>) {}
    fn group_of(&self, _: &u32, _: &Cx<'_, AppHost>) -> Option<GroupId> { None }
    fn neighbour(&self, _: FocusKey<u32>, _: Dir, _: &Cx<'_, AppHost>) -> Step<u32> { Step::Edge }
    fn place(&self, _: &u32, _: &Cx<'_, AppHost>, _: At) -> Option<Placed> { None }
    fn reconcile(&self, want: FocusKey<u32>, _: &Cx<'_, AppHost>) -> FocusKey<u32> { want }
    fn seat(&self, _: GroupId, _: Placed, _: &Cx<'_, AppHost>) -> FocusKey<u32> { unreachable!() }
}
impl Screen<AppHost> for Extension {
    fn name(&self) -> &'static str { "unregistered-product-extension" }
    fn state(&self) -> &dyn LogicalState { self }
    fn crumb(&self, _: &Cx<'_, AppHost>) -> Option<std::borrow::Cow<'_, str>> { None }
    fn prepare(&mut self, _: &mut Budget, _: &Cx<'_, AppHost>) {}
    fn draw(&mut self, _: &mut DrawFrame<'_, '_, AppHost>) {}
    fn render(&self) -> plx_ui::screen::RenderStrategy { plx_ui::screen::RenderStrategy::Page }
    fn memory_at(&self, _: Option<FocusKey<u32>>) -> plx_screens::registry::PageMemory { Default::default() }
}

struct ExtensionMounter(plx_screens::registry::AppMounter);
impl plx_ui::screen::Mounter<AppHost> for ExtensionMounter {
    fn mount(&mut self, id: plx_machine::machine::InstanceId, arg: &AppArg,
        ret: &plx_ui::screen::ReturnState<u32, plx_screens::registry::PageMemory>,
        cx: &Cx<'_, AppHost>, fx: &mut Effects<'_, AppHost>) -> Box<dyn Screen<AppHost>> {
        if matches!(arg, AppArg::Home) { Box::<Extension>::default() }
        else { self.0.mount(id, arg, ret, cx, fx) }
    }
}
struct ExtensionRig<'loan, 'owners> {
    bridge: &'loan mut Bridge<'owners>,
    mounter: ExtensionMounter,
}
impl plx_ui::dispatch::Rig<AppHost> for ExtensionRig<'_, '_> {
    fn split(&mut self) -> plx_ui::dispatch::Split<'_, AppHost> {
        let split = plx_ui::dispatch::Rig::split(self.bridge);
        plx_ui::dispatch::Split { mounter: &mut self.mounter, views: split.views, measure: split.measure }
    }
    fn deliver(&mut self, to: MachineId, msg: &plx_screens::registry::AppMsg,
        cx: &plx_ui::dispatch::CxParts<u32>, fx: &mut Effects<'_, AppHost>) -> Handled {
        plx_ui::dispatch::Rig::deliver(self.bridge, to, msg, cx, fx)
    }
    fn timer(&mut self, owner: MachineId, id: plx_machine::machine::TimerId,
        cx: &plx_ui::dispatch::CxParts<u32>, fx: &mut Effects<'_, AppHost>) {
        plx_ui::dispatch::Rig::timer(self.bridge, owner, id, cx, fx);
    }
    fn app_fx(&mut self, from: MachineId, effect: plx_screens::registry::InlineAppFx,
        cx: &plx_ui::dispatch::CxParts<u32>, fx: &mut Effects<'_, AppHost>) {
        plx_ui::dispatch::Rig::app_fx(self.bridge, from, effect, cx, fx);
    }
    fn log(&mut self, line: &str) { plx_ui::dispatch::Rig::log(self.bridge, line); }
    fn prepare(&mut self, budget: &mut Budget, present: &mut plx_machine::present::Present) {
        plx_ui::dispatch::Rig::prepare(self.bridge, budget, present);
    }
    fn ls2_pump(&mut self) { plx_ui::dispatch::Rig::ls2_pump(self.bridge); }
    fn opaque_route(&mut self, bound: bool) { plx_ui::dispatch::Rig::opaque_route(self.bridge, bound); }
    fn clear_opaque_region(&mut self) { plx_ui::dispatch::Rig::clear_opaque_region(self.bridge); }
    fn now_us(&self) -> u64 { plx_ui::dispatch::Rig::now_us(self.bridge) }
}

#[test]
fn an_unregistered_product_screen_uses_generic_navigation_and_actual_store_effects() {
    let _serial = plx_base::testlock::serial();
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    let mut dispatcher = Dispatcher::<AppHost>::new();
    nav_root(&mut dispatcher, AppArg::Home);
    let mut rig = ExtensionRig { bridge: &mut bridge, mounter: ExtensionMounter(Default::default()) };
    dispatcher.frame(&mut rig, super::test_support::tick(0), vec![], vec![], &mut plx_ui::dispatch::NoTap);
    let id = dispatcher.nav.top_page().unwrap().id;
    assert_eq!(dispatcher.nav.top_page().unwrap().inst.as_ref().unwrap().screen.name(), "unregistered-product-extension");
    plx_data::metadata::set_current_for_test(rig.bridge.metadata_mut().state_mut(),
        Some(plx_data::metadata::Detail { rk: "extension-owned".into(), ..Default::default() }));
    assert!(rig.bridge.metadata_view().current().is_some());
    dispatcher.frame(&mut rig, super::test_support::tick(1), vec![], vec![], &mut plx_ui::dispatch::NoTap);
    assert!(rig.bridge.metadata_view().current().is_none(), "the actual Metadata child consumed the generic Store command");
    assert!(matches!(dispatcher.top_arg(), Some(AppArg::Search)), "generic NavOp mounted through the existing product mounter");
    assert_ne!(dispatcher.nav.top_page().unwrap().id, id);
    assert_eq!(dispatcher.nav.entry(id).unwrap().inst.as_ref().unwrap().screen.name(), "unregistered-product-extension");
    assert!(dispatcher.pending_app_command().is_none());
    assert_eq!(dispatcher.queued(), 0);
    rig.bridge.assert_no_store_jobs_left_for_test();
}

#[test]
fn app_arg_extension_has_distinct_screen_ids_and_inert_fallback() {
    use plx_ui::screen::ScreenArg as _;
    let _serial = plx_base::testlock::serial();
    let a = AppArg::Extension(1);
    let b = AppArg::Extension(2);
    assert_eq!(a.id(), plx_machine::machine::ScreenId(1001));
    assert_eq!(b.id(), plx_machine::machine::ScreenId(1002));
    assert!(!a.same_instance(&b), "distinct extension kinds must never collapse under same_instance");
    assert_eq!(a.chrome(), plx_machine::machine::Chrome::None);

    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    let mut resources = super::test_support::TestCommandResources::new();
    let mut d = Dispatcher::<AppHost>::new();
    nav_root(&mut d, AppArg::Extension(1));
    let mut no_ext = crate::app::NoProductExtension;
    let mut actions = Vec::new();
    let mut pending_play = None;
    let (word, _) = super::frame_with_commands_ext(
        &mut d,
        &mut bridge,
        &mut resources.borrow(),
        super::test_support::tick(0),
        vec![],
        &mut plx_ui::dispatch::NoTap,
        &mut no_ext,
        &mut actions,
        &mut pending_play,
    );
    assert_eq!(word, "extension");
    assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))));
}

#[derive(Default)]
struct SharedProbe {
    mounted: Vec<(u32, EntryId)>,
    ticks: Vec<u32>,
    before_wipe_calls: usize,
    inputs: Vec<String>,
    draws: usize,
    allow_preview: bool,
    menu_row: Option<plx_screens::registry::ExtensionMenuRow>,
    admit: Option<crate::app::ExtensionGateOutcome>,
    actions_on_tick: Vec<plx_screens::registry::ExtensionAction>,
    actions_on_back: Vec<plx_screens::registry::ExtensionAction>,
    actions_on_ok: Vec<plx_screens::registry::ExtensionAction>,
    direct_activate: bool,
}

struct FakeExtScreen {
    kind: u32,
    entry: EntryId,
    probe: std::sync::Arc<std::sync::Mutex<SharedProbe>>,
}

struct FakeExtState(u32);
impl LogicalState for FakeExtState {
    fn write(&self, c: &mut Canon) { c.u32(self.0); }
    fn probe(&self, out: &mut String) { out.push_str(&format!("fake-ext-{}", self.0)); }
}
static FAKE_EXT_STATE: FakeExtState = FakeExtState(1);

impl crate::app::ExtensionScreen for FakeExtScreen {
    fn kind(&self) -> u32 { self.kind }
    fn name(&self) -> &'static str { if self.kind == 1 { "ext-paywall" } else { "ext-unlocked" } }
    fn state(&self) -> &dyn LogicalState { &FAKE_EXT_STATE }
    fn step(
        &mut self,
        input: crate::app::ExtensionInput<'_>,
        _: &dyn plx_machine::machine::Measure,
        out: &mut Vec<plx_screens::registry::ExtensionAction>,
    ) -> Handled {
        let mut p = self.probe.lock().unwrap();
        match input {
            crate::app::ExtensionInput::Enter => {
                p.inputs.push("enter".into());
                Handled::Yes
            }
            crate::app::ExtensionInput::Leave => {
                p.inputs.push("leave".into());
                Handled::No
            }
            crate::app::ExtensionInput::Back => {
                p.inputs.push("back".into());
                out.extend(p.actions_on_back.clone());
                Handled::Yes
            }
            crate::app::ExtensionInput::PointerClick { elem, .. } => {
                p.inputs.push(format!("click:{elem}"));
                out.extend(p.actions_on_ok.clone());
                Handled::Yes
            }
            crate::app::ExtensionInput::Key { key: plx_machine::machine::Key::Ok, edge: plx_machine::machine::Edge::Down, .. } => {
                p.inputs.push("ok".into());
                out.extend(p.actions_on_ok.clone());
                Handled::Yes
            }
            crate::app::ExtensionInput::Key { .. } => Handled::No,
            crate::app::ExtensionInput::Tick { .. } => Handled::No,
            crate::app::ExtensionInput::FocusChanged(k) => {
                p.inputs.push(format!("focus:{k:?}"));
                Handled::No
            }
            crate::app::ExtensionInput::Text(s) => {
                p.inputs.push(format!("text:{s}"));
                Handled::Yes
            }
        }
    }
    fn groups(&self, _: &dyn plx_machine::machine::Measure, out: &mut Vec<GroupSpec>) {
        out.push(GroupSpec {
            id: GroupId(0),
            kind: plx_ui::screen::GroupKind::Row { wrap: false },
            seat: plx_ui::screen::Seat::First,
            reachable: plx_ui::screen::AxisMask::BOTH,
            edge: [plx_ui::screen::EdgeRule::Stop; 4],
            extent: plx_ui::Rect::new(0.0, 0.0, 1920.0, 1080.0),
            len: 1,
            elem: plx_ui::screen::ElemKind::Control,
        });
    }
    fn group_of(&self, elem: u32) -> Option<GroupId> { (elem == 1).then_some(GroupId(0)) }
    fn neighbour(&self, _: FocusKey<u32>, _: Dir) -> Step<u32> { Step::Edge }
    fn place(&self, elem: u32, _: At) -> Option<Placed> {
        let r = plx_ui::Rect::new(100.0, 100.0, 200.0, 60.0);
        (elem == 1).then_some(Placed { rect: r, rest_rect: r, clip: r, index: Some(0) })
    }
    fn reconcile(&self, want: FocusKey<u32>) -> FocusKey<u32> { want }
    fn seat(&self, _: GroupId, _: Placed) -> FocusKey<u32> { FocusKey { entry: self.entry, elem: 1 } }
    fn draw(&mut self, args: crate::app::ExtensionDrawArgs<'_>) {
        self.probe.lock().unwrap().draws += 1;
        let r = plx_ui::Rect::new(100.0, 100.0, 200.0, 60.0);
        let activate = if self.probe.lock().unwrap().direct_activate {
            plx_ui::screen::Activate::Direct
        } else {
            plx_ui::screen::Activate::Press
        };
        args.out_stops.push(plx_ui::screen::Stop {
            key: FocusKey { entry: self.entry, elem: 1 },
            rect: r,
            rest_rect: r,
            clip: r,
            hover: plx_ui::screen::Hover::Focus,
            activate,
        });
    }
}

struct FakeExtension {
    probe: std::sync::Arc<std::sync::Mutex<SharedProbe>>,
}

impl crate::app::ProductExtension for FakeExtension {
    fn on_boot(&mut self, _: &plx_os::tv::Services) {}
    fn tick(&mut self, now_ms: u32, out_actions: &mut Vec<plx_screens::registry::ExtensionAction>) {
        let mut p = self.probe.lock().unwrap();
        p.ticks.push(now_ms);
        out_actions.extend(p.actions_on_tick.drain(..));
    }
    fn admit_play(&mut self, _is_preview: bool, _: u32) -> crate::app::ExtensionGateOutcome {
        self.probe.lock().unwrap().admit.unwrap_or(crate::app::ExtensionGateOutcome::Allow)
    }
    fn allow_preview(&self) -> bool { self.probe.lock().unwrap().allow_preview }
    fn menu_row(&self) -> Option<plx_screens::registry::ExtensionMenuRow> { self.probe.lock().unwrap().menu_row.clone() }
    fn mount_screen(&mut self, kind: u32, entry: EntryId) -> Option<Box<dyn crate::app::ExtensionScreen>> {
        self.probe.lock().unwrap().mounted.push((kind, entry));
        Some(Box::new(FakeExtScreen { kind, entry, probe: std::sync::Arc::clone(&self.probe) }))
    }
    fn before_wipe(&mut self) {
        self.probe.lock().unwrap().before_wipe_calls += 1;
    }
}

#[test]
fn extension_rig_mounts_routes_actions_syncs_mounter_and_updates_screen_inputs() {
    let _serial = plx_base::testlock::serial();
    let probe = std::sync::Arc::new(std::sync::Mutex::new(SharedProbe {
        allow_preview: false,
        menu_row: Some(plx_screens::registry::ExtensionMenuRow {
            screen_kind: 1,
            label: "Plyn Store".into(),
            detail: "Trial".into(),
        }),
        ..Default::default()
    }));
    let mut ext = FakeExtension { probe: std::sync::Arc::clone(&probe) };
    let mut actions = Vec::new();
    let mut pending_play = None;

    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    assert!(bridge.publish_extension_inputs(
        crate::app::ProductExtension::allow_preview(&ext),
        crate::app::ProductExtension::menu_row(&ext),
    ));
    let published = &bridge.split().views.inputs;
    assert!(!published.allow_preview);
    assert_eq!(published.extension_menu_row.as_ref().unwrap().label, "Plyn Store");
    let mut other_inputs = (*published).clone();
    assert!(published.same_facts(&other_inputs));
    other_inputs.allow_preview = true;
    assert!(!published.same_facts(&other_inputs));
    other_inputs.allow_preview = false;
    other_inputs.extension_menu_row = None;
    assert!(!published.same_facts(&other_inputs));
    other_inputs.extension_menu_row = published.extension_menu_row.clone();
    assert!(published.same_facts(&other_inputs));

    // Seed AppMounter before frame_with_commands_ext so ExtensionRig syncs AppMounter across Drop.
    let mut d = Dispatcher::<AppHost>::new();
    nav_root(&mut d, AppArg::Extension(1));
    let mut resources = super::test_support::TestCommandResources::new();
    let (word, _) = super::frame_with_commands_ext(
        &mut d,
        &mut bridge,
        &mut resources.borrow(),
        super::test_support::tick(10),
        vec![],
        &mut plx_ui::dispatch::NoTap,
        &mut ext,
        &mut actions,
        &mut pending_play,
    );
    assert_eq!(word, "ext-paywall");
    {
        let p = probe.lock().unwrap();
        assert_eq!(p.mounted.len(), 1);
        assert_eq!(p.mounted[0].0, 1);
        assert!(p.inputs.iter().any(|ev| ev == "enter"));
    }

    // Back key translates to ExtensionInput::Back -> LoopReq::Extension -> ext_actions.
    probe.lock().unwrap().actions_on_back.push(plx_screens::registry::ExtensionAction::CloseScreen);
    let key_back = plx_machine::machine::InputEvent {
        at: super::test_support::tick(11),
        source: plx_machine::machine::Source::Sdl,
        kind: plx_machine::machine::InputKind::Key {
            key: plx_machine::machine::Key::Back,
            sym: 0,
            wcode: 0,
            edge: plx_machine::machine::Edge::Down,
            at_edge: false,
        },
    };
    super::frame_with_commands_ext(
        &mut d,
        &mut bridge,
        &mut resources.borrow(),
        super::test_support::tick(11),
        vec![key_back],
        &mut plx_ui::dispatch::NoTap,
        &mut ext,
        &mut actions,
        &mut pending_play,
    );
    assert_eq!(actions, vec![plx_screens::registry::ExtensionAction::CloseScreen]);
    assert!(probe.lock().unwrap().inputs.iter().any(|ev| ev == "back"));

    // Replacing with kind=2 keeps distinct ScreenId / remounts ext-unlocked.
    super::nav_replace(&mut d, AppArg::Extension(2));
    for t in 12..30 {
        super::frame_with_commands_ext(
            &mut d,
            &mut bridge,
            &mut resources.borrow(),
            super::test_support::tick(t),
            vec![],
            &mut plx_ui::dispatch::NoTap,
            &mut ext,
            &mut actions,
            &mut pending_play,
        );
        if matches!(d.top_arg(), Some(AppArg::Extension(2))) && !d.nav.tabs.stack.transition.in_flight() {
            break;
        }
    }
    assert!(matches!(d.top_arg(), Some(AppArg::Extension(2))));
    assert_eq!(d.top_screen().unwrap().name(), "ext-unlocked");
    // AppMounter synced cleanly across ExtensionRig Drop: mounting a standard Search page works.
    super::nav_push(&mut d, AppArg::Search);
    for t in 30..50 {
        super::frame_with_commands_ext(
            &mut d,
            &mut bridge,
            &mut resources.borrow(),
            super::test_support::tick(t),
            vec![],
            &mut plx_ui::dispatch::NoTap,
            &mut ext,
            &mut actions,
            &mut pending_play,
        );
        if matches!(d.top_arg(), Some(AppArg::Search)) && !d.nav.tabs.stack.transition.in_flight() {
            break;
        }
    }
    assert!(matches!(d.top_arg(), Some(AppArg::Search)));
}

#[test]
fn before_wipe_runs_synchronously_before_erasure_and_refuses_under_replay() {
    let _serial = plx_base::testlock::serial();
    let mt = unsafe { plx_base::task::MainThread::assume() };
    let probe = std::sync::Arc::new(std::sync::Mutex::new(SharedProbe::default()));
    let mut ext = FakeExtension { probe: std::sync::Arc::clone(&probe) };

    let initial = crate::app::bootstrap::Initial::synthetic_home(17, 32517, None).unwrap();
    let (ctrl_rt, ctrl_ret) = crate::app::bridge::BridgeRetained::controlled_home(
        || 0, crate::app::platform::Platform::HOST_TEST.shell, &initial, &mt, true);
    let mut ctrl_harness = crate::app::runtime_owners::Harness::from_parts(ctrl_rt, ctrl_ret);
    let mut ctrl_bridge = ctrl_harness.bridge();
    let mut pages = Dispatcher::<AppHost>::new();
    let mut off = crate::app::recorder::Recplay::Off;
    assert!(!crate::app::run::request_local_erasure_with_ext(&mut off, &mut ctrl_bridge, &mut pages, &mut ext));
    assert_eq!(probe.lock().unwrap().before_wipe_calls, 0, "controlled replay must not invoke before_wipe");

    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    assert!(crate::app::run::request_local_erasure_with_ext(&mut off, &mut bridge, &mut pages, &mut ext));
    assert_eq!(probe.lock().unwrap().before_wipe_calls, 1, "live erasure invokes before_wipe synchronously");
}

#[test]
fn resume_pending_play_unwinds_extension_screens_and_back_cancels_pending_play() {
    let _serial = plx_base::testlock::serial();
    let probe = std::sync::Arc::new(std::sync::Mutex::new(SharedProbe::default()));
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    let mut d = Dispatcher::<AppHost>::new();
    let mut resources = super::test_support::TestCommandResources::new();
    let mut ext = FakeExtension { probe: std::sync::Arc::clone(&probe) };
    let mut actions = Vec::new();
    let mut pending_play = Some(crate::app::PendingExtensionPlay::ResumeKeyPlay);

    nav_root(&mut d, AppArg::Home);
    super::frame_with_commands_ext(
        &mut d, &mut bridge, &mut resources.borrow(), super::test_support::tick(0), vec![],
        &mut plx_ui::dispatch::NoTap, &mut ext, &mut actions, &mut pending_play,
    );
    let home_id = d.nav.top_page().unwrap().id;
    nav_push(&mut d, AppArg::Extension(1));
    for t in 1..25 {
        super::frame_with_commands_ext(
            &mut d, &mut bridge, &mut resources.borrow(), super::test_support::tick(t), vec![],
            &mut plx_ui::dispatch::NoTap, &mut ext, &mut actions, &mut pending_play,
        );
        if matches!(d.top_arg(), Some(AppArg::Extension(1))) && !d.nav.tabs.stack.transition.in_flight() {
            break;
        }
    }
    assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))));

    // Simulate Start Watching / ResumePendingPlay unwind ordering via NavPopTo non-extension ancestor.
    let target = d.nav.tabs.stack.entries.iter().rev()
        .find(|e| !matches!(e.arg, AppArg::Extension(_)))
        .map(|e| e.id)
        .unwrap();
    assert_eq!(target, home_id);
    super::nav_pop_to(&mut d, target);
    for t in 25..50 {
        super::frame_with_commands_ext(
            &mut d, &mut bridge, &mut resources.borrow(), super::test_support::tick(t), vec![],
            &mut plx_ui::dispatch::NoTap, &mut ext, &mut actions, &mut pending_play,
        );
        if matches!(d.top_arg(), Some(AppArg::Home)) && !d.nav.tabs.stack.transition.in_flight() {
            break;
        }
    }
    assert!(matches!(d.top_arg(), Some(AppArg::Home)));
    assert_eq!(d.nav.top_page().unwrap().id, home_id, "origin page restored before draining pending play");
    assert!(pending_play.is_some());
}

#[test]
fn admit_door_play_replaces_player_and_pushes_over_home() {
    let _serial = plx_base::testlock::serial();
    let probe = std::sync::Arc::new(std::sync::Mutex::new(SharedProbe {
        admit: Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1)),
        ..Default::default()
    }));
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    let mut d = Dispatcher::<AppHost>::new();
    let mut resources = super::test_support::TestCommandResources::new();
    let mut ext = FakeExtension { probe: std::sync::Arc::clone(&probe) };
    let mut actions = Vec::new();
    let mut pending_play = None;

    // 1. From Home, admit_door_play pushes Extension(1) on top of Home.
    nav_root(&mut d, AppArg::Home);
    super::frame_with_commands_ext(
        &mut d, &mut bridge, &mut resources.borrow(), super::test_support::tick(0), vec![],
        &mut plx_ui::dispatch::NoTap, &mut ext, &mut actions, &mut pending_play,
    );
    {
        let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
        assert!(!crate::app::run::admit_door_play(&mut d, false, 10, || {
            Some(crate::app::PendingExtensionPlay::ResumeKeyPlay)
        }));
    }
    for t in 1..25 {
        super::frame_with_commands_ext(
            &mut d, &mut bridge, &mut resources.borrow(), super::test_support::tick(t), vec![],
            &mut plx_ui::dispatch::NoTap, &mut ext, &mut actions, &mut pending_play,
        );
        if matches!(d.top_arg(), Some(AppArg::Extension(1))) && !d.nav.tabs.stack.transition.in_flight() {
            break;
        }
    }
    assert!(matches!(
        d.nav.tabs.stack.entries.as_slice(),
        [e0, e1] if matches!(e0.arg, AppArg::Home) && matches!(e1.arg, AppArg::Extension(1))
    ));

    // 2. When Player is on top, admit_door_play replaces Player with Extension(1).
    pending_play = None;
    nav_push(&mut d, AppArg::Player);
    for t in 25..50 {
        super::frame_with_commands_ext(
            &mut d, &mut bridge, &mut resources.borrow(), super::test_support::tick(t), vec![],
            &mut plx_ui::dispatch::NoTap, &mut ext, &mut actions, &mut pending_play,
        );
        if matches!(d.top_arg(), Some(AppArg::Player)) && !d.nav.tabs.stack.transition.in_flight() {
            break;
        }
    }
    assert!(matches!(d.top_arg(), Some(AppArg::Player)));
    {
        let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
        assert!(!crate::app::run::admit_door_play(&mut d, false, 20, || {
            Some(crate::app::PendingExtensionPlay::ResumeKeyPlay)
        }));
    }
    for t in 50..75 {
        super::frame_with_commands_ext(
            &mut d, &mut bridge, &mut resources.borrow(), super::test_support::tick(t), vec![],
            &mut plx_ui::dispatch::NoTap, &mut ext, &mut actions, &mut pending_play,
        );
        if matches!(d.top_arg(), Some(AppArg::Extension(1))) && !d.nav.tabs.stack.transition.in_flight() {
            break;
        }
    }
    assert!(
        !d.nav.tabs.stack.entries.iter().any(|e| matches!(e.arg, AppArg::Player)),
        "Player must be replaced by Extension(1)",
    );
    assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))));
}

#[test]
fn pointer_click_on_direct_extension_stop_activates_once() {
    let _serial = plx_base::testlock::serial();
    let probe = std::sync::Arc::new(std::sync::Mutex::new(SharedProbe {
        direct_activate: true,
        actions_on_ok: vec![plx_screens::registry::ExtensionAction::RefreshInputs],
        ..Default::default()
    }));
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    let mut d = Dispatcher::<AppHost>::new();
    let mut resources = super::test_support::TestCommandResources::new();
    let mut ext = FakeExtension { probe: std::sync::Arc::clone(&probe) };
    let mut actions = Vec::new();
    let mut pending_play = None;

    nav_root(&mut d, AppArg::Extension(1));
    super::frame_with_commands_ext(
        &mut d,
        &mut bridge,
        &mut resources.borrow(),
        super::test_support::tick(0),
        vec![],
        &mut plx_ui::dispatch::NoTap,
        &mut ext,
        &mut actions,
        &mut pending_play,
    );
    d.draw(&mut bridge, true);
    assert!(probe.lock().unwrap().draws >= 1);
    actions.clear();
    probe.lock().unwrap().inputs.clear();

    let click = plx_machine::machine::InputEvent {
        at: super::test_support::tick(1),
        source: plx_machine::machine::Source::Sdl,
        kind: plx_machine::machine::InputKind::Click {
            x: 150.0,
            y: 130.0,
            hit: None,
        },
    };
    super::frame_with_commands_ext(
        &mut d,
        &mut bridge,
        &mut resources.borrow(),
        super::test_support::tick(1),
        vec![click],
        &mut plx_ui::dispatch::NoTap,
        &mut ext,
        &mut actions,
        &mut pending_play,
    );
    // Activate::Press arms a pointer press on Click and commits on the release tick.
    for step in 2..=12 {
        super::frame_with_commands_ext(
            &mut d,
            &mut bridge,
            &mut resources.borrow(),
            super::test_support::tick(step * 16),
            vec![],
            &mut plx_ui::dispatch::NoTap,
            &mut ext,
            &mut actions,
            &mut pending_play,
        );
    }
    let click_count = probe
        .lock()
        .unwrap()
        .inputs
        .iter()
        .filter(|ev| ev.as_str() == "click:1")
        .count();
    assert_eq!(click_count, 1, "Activate::Direct pointer click must fire PointerClick once, not twice");
    assert_eq!(actions, vec![plx_screens::registry::ExtensionAction::RefreshInputs]);
}

#[test]
fn pointer_click_on_press_extension_stop_activates_once() {
    let _serial = plx_base::testlock::serial();
    let probe = std::sync::Arc::new(std::sync::Mutex::new(SharedProbe {
        direct_activate: false,
        actions_on_ok: vec![plx_screens::registry::ExtensionAction::RefreshInputs],
        ..Default::default()
    }));
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    let mut d = Dispatcher::<AppHost>::new();
    let mut resources = super::test_support::TestCommandResources::new();
    let mut ext = FakeExtension { probe: std::sync::Arc::clone(&probe) };
    let mut actions = Vec::new();
    let mut pending_play = None;

    nav_root(&mut d, AppArg::Extension(1));
    super::frame_with_commands_ext(
        &mut d,
        &mut bridge,
        &mut resources.borrow(),
        super::test_support::tick(0),
        vec![],
        &mut plx_ui::dispatch::NoTap,
        &mut ext,
        &mut actions,
        &mut pending_play,
    );
    d.draw(&mut bridge, true);
    assert!(probe.lock().unwrap().draws >= 1);
    actions.clear();
    probe.lock().unwrap().inputs.clear();

    let click = plx_machine::machine::InputEvent {
        at: super::test_support::tick(1),
        source: plx_machine::machine::Source::Sdl,
        kind: plx_machine::machine::InputKind::Click {
            x: 150.0,
            y: 130.0,
            hit: None,
        },
    };
    super::frame_with_commands_ext(
        &mut d,
        &mut bridge,
        &mut resources.borrow(),
        super::test_support::tick(1),
        vec![click],
        &mut plx_ui::dispatch::NoTap,
        &mut ext,
        &mut actions,
        &mut pending_play,
    );
    // Activate::Press arms a pointer press on Click and commits on the release tick.
    for step in 2..=12 {
        super::frame_with_commands_ext(
            &mut d,
            &mut bridge,
            &mut resources.borrow(),
            super::test_support::tick(step * 16),
            vec![],
            &mut plx_ui::dispatch::NoTap,
            &mut ext,
            &mut actions,
            &mut pending_play,
        );
    }
    let click_count = probe
        .lock()
        .unwrap()
        .inputs
        .iter()
        .filter(|ev| ev.as_str() == "click:1")
        .count();
    assert_eq!(click_count, 1, "Activate::Press pointer click must deliver PressCommit -> PointerClick once");
    assert_eq!(actions, vec![plx_screens::registry::ExtensionAction::RefreshInputs]);
}

#[test]
fn show_season_hero_drain_fetches_detail_instead_of_playing_wrong_loaded_item() {
    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("show-season-hero-drain");
    plx_plex::plex::reset_servers_for_test();
    let sid = plx_plex::plex::register_for_test("ssh-srv", "127.0.0.1", 1, "t", "cid-ssh");
    plx_plex::plex::client_for(sid)
        .unwrap()
        .set_link(plx_plex::plex::probe::Location::Local);

    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    let mut d = Dispatcher::<AppHost>::new();
    nav_root(&mut d, AppArg::Home);
    super::frame(&mut d, &mut bridge, super::test_support::tick(0), vec![]);

    let mut ps = plx_media::route::PlaybackSession::default();
    let mt = unsafe { plx_base::task::MainThread::assume() };
    let mut pa = plx_media::player::adapter::PlayerAdapter::new(mt);
    plx_media::route::cancel_play(&mut ps);
    let _ = plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5));
    plx_media::route::reset_player_control_for_test(&ps);

    // 1. Different item is currently loaded with a playable episode — must NOT play it!
    let mut episodes = plx_data::metadata::EpisodeList::with_total(1);
    episodes.set_page(0, vec![plx_data::metadata::Episode {
        rk: "ep-wrong".into(),
        title: "Wrong Pilot".into(),
        part: "/library/parts/99/file.mkv".into(),
        vcodec: "h264".into(),
        acodec: "aac".into(),
        ..Default::default()
    }]);
    let wrong_detail = plx_data::metadata::Detail {
        sid,
        rk: "other-show".into(),
        title: "Wrong Show".into(),
        kind: "show".into(),
        episodes,
        ..Default::default()
    };
    plx_data::metadata::set_current_for_test(bridge.metadata_mut().state_mut(), Some(wrong_detail));

    let mut await_slot = None;
    let started = crate::app::run::drain_show_season_hero(
        &mut ps,
        &mut pa,
        &mut d,
        &mut bridge,
        &mut await_slot,
        sid,
        None,
        "target-show".into(),
        Some(2),
        1_000,
        None,
        None,
        false,
        false,
        None,
        false,
        50,
    );
    assert!(started);
    assert!(!plx_media::route::play_pending(), "must not resolve wrong loaded item");
    assert!(super::player(&d).is_none());
    assert!(await_slot.is_some(), "must arm MenuPlayAwait for target-show");
    assert_eq!(
        bridge.metadata_view().detail_request_status(sid, "target-show"),
        Some(true),
        "must fetch RequestDetail for target-show",
    );

    // 2. Empty metadata_view().current() also fetches RequestDetail and arms MenuPlayAwait.
    crate::app::input::retire_menu_play_await(&mut await_slot);
    plx_data::metadata::set_current_for_test(bridge.metadata_mut().state_mut(), None);
    let started = crate::app::run::drain_show_season_hero(
        &mut ps,
        &mut pa,
        &mut d,
        &mut bridge,
        &mut await_slot,
        sid,
        None,
        "target-show-2".into(),
        None,
        1_000,
        None,
        None,
        false,
        false,
        None,
        false,
        60,
    );
    assert!(started);
    assert!(!plx_media::route::play_pending());
    assert!(await_slot.is_some());
    assert_eq!(
        bridge.metadata_view().detail_request_status(sid, "target-show-2"),
        Some(true),
    );
    assert!(matches!(d.top_arg(), Some(AppArg::Home)));

    crate::app::input::retire_menu_play_await(&mut await_slot);
    plx_media::route::cancel_play(&mut ps);
    let _ = plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5));
    plx_media::route::reset_player_control_for_test(&ps);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn transient_deeplink_gates_before_registration_and_drains_by_registering_and_fetching() {
    use crate::app::deeplink::{perform_with_driver, ArmTarget, LinkArm, LinkOut, TransientPreflight};

    let _serial = plx_base::testlock::serial();
    let _session = plx_plex::plex::session::TempSession::new("transient-deeplink-drain");
    plx_plex::plex::reset_servers_for_test();

    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut bridge = owner.bridge();
    let mut d = Dispatcher::<AppHost>::new();
    nav_root(&mut d, AppArg::Home);
    super::frame(&mut d, &mut bridge, super::test_support::tick(0), vec![]);

    let probe = std::sync::Arc::new(std::sync::Mutex::new(SharedProbe {
        admit: Some(crate::app::ExtensionGateOutcome::BlockOpenScreen(1)),
        ..Default::default()
    }));
    let mut ext = FakeExtension { probe: std::sync::Arc::clone(&probe) };
    let mut pending_play = None;
    let mut await_slot = None;

    let tls = plx_plex::plex::Origin::parse("https://127.0.0.1:32443").unwrap();
    let out = LinkOut {
        arm: Some(LinkArm {
            target: ArmTarget::Transient(TransientPreflight {
                machine_id: "dl-transient-drain".into(),
                origin: tls,
                token: "transient-tok".into(),
                pin: None,
            }),
            rk: "55".into(),
            open: false,
            offset_ns: Some(12_000),
            play_queue_id: Some(777),
            from_companion: true,
            version: Some(plx_plex::plex::MediaId(9)),
        }),
        ..Default::default()
    };
    {
        let _gate = crate::app::run::ExtensionGateGuard::enter(&mut ext, &mut pending_play);
        perform_with_driver(out, &mut d, &mut await_slot, None, 10);
    }
    assert!(await_slot.is_none());
    assert!(plx_plex::plex::id_of_machine("dl-transient-drain").is_none());

    let mut resources = super::test_support::TestCommandResources::new();
    let mut actions = Vec::new();
    for t in 1..25 {
        super::frame_with_commands_ext(
            &mut d, &mut bridge, &mut resources.borrow(), super::test_support::tick(t), vec![],
            &mut plx_ui::dispatch::NoTap, &mut ext, &mut actions, &mut pending_play,
        );
        if matches!(d.top_arg(), Some(AppArg::Extension(1))) && !d.nav.tabs.stack.transition.in_flight() {
            break;
        }
    }
    assert!(matches!(d.top_arg(), Some(AppArg::Extension(1))));

    // Pop Paywall back to Home, then drain the parked ShowSeasonHero.
    super::nav_pop(&mut d);
    for t in 25..50 {
        super::frame_with_commands_ext(
            &mut d, &mut bridge, &mut resources.borrow(), super::test_support::tick(t), vec![],
            &mut plx_ui::dispatch::NoTap, &mut ext, &mut actions, &mut pending_play,
        );
        if matches!(d.top_arg(), Some(AppArg::Home)) && !d.nav.tabs.stack.transition.in_flight() {
            break;
        }
    }
    assert!(matches!(d.top_arg(), Some(AppArg::Home)));

    let Some(crate::app::PendingExtensionPlay::ShowSeasonHero {
        sid,
        transient,
        expect,
        season_index,
        hud_ms,
        offset_ns,
        play_queue_id,
        is_companion,
        stay_on_miss,
        version,
        version_from_link,
    }) = pending_play.take()
    else {
        panic!("expected parked ShowSeasonHero");
    };
    assert!(!sid.is_set(), "blocked transient deeplink must park ServerId::UNSET");
    assert_eq!((version, version_from_link), (Some(plx_plex::plex::MediaId(9)), true),
        "a parked link play keeps the version its link named");
    assert!(transient.is_some(), "blocked transient deeplink must preserve TransientPreflight");

    let mut ps = plx_media::route::PlaybackSession::default();
    let mt = unsafe { plx_base::task::MainThread::assume() };
    let mut pa = plx_media::player::adapter::PlayerAdapter::new(mt);
    let drained = crate::app::run::drain_show_season_hero(
        &mut ps,
        &mut pa,
        &mut d,
        &mut bridge,
        &mut await_slot,
        sid,
        transient,
        expect,
        season_index,
        hud_ms,
        offset_ns,
        play_queue_id,
        is_companion,
        stay_on_miss,
        version,
        version_from_link,
        50,
    );
    assert!(drained);
    let resolved_sid = await_slot
        .as_ref()
        .expect("must arm MenuPlayAwait for resolved transient server")
        .sid();
    assert!(resolved_sid.is_set());
    assert!(
        plx_plex::plex::is_ephemeral_server(resolved_sid),
        "draining transient ShowSeasonHero must register an ephemeral server",
    );
    assert_eq!(
        bridge.metadata_view().detail_request_status(resolved_sid, "55"),
        Some(true),
        "must dispatch RequestDetail for resolved transient server",
    );
    assert!(matches!(d.top_arg(), Some(AppArg::Home)), "must never open Detail(ServerId::UNSET)");

    crate::app::input::retire_menu_play_await(&mut await_slot);
    plx_media::route::cancel_play(&mut ps);
    let _ = plx_media::route::wait_resolve_workers_for_test(std::time::Duration::from_secs(5));
    plx_media::route::reset_player_control_for_test(&ps);
    plx_plex::plex::reset_servers_for_test();
}

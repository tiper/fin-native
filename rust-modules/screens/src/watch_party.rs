use std::borrow::Cow;

use plx_data::web_address::{self, WebAddressError};
use plx_appkit::watch_party::{code_from, Asked, Failure, PartyView, Phase, Refusal, WatchPartyReq, CODE_LENGTH};
use plx_machine::machine::{
    Canon, Cx, Delivery, Edge, Effects, EntryId, FocusKey, Fx, GroupId, Handled, InputEvent, InputKind, InstanceId, Key,
    LogicalState, Machine, MachineId, NavOp, TextEdit,
};
use plx_os::i18n::msg;
use plx_ui::a11y::{A11y, A11yPath, Role, Seg};
use plx_ui::decision_alert::AlertAnswers;
use plx_ui::decision_prompt::{DecisionPrompt, PromptStep};
use plx_ui::follow_copy::FollowCopy;
use plx_ui::form::{Form, FormId, FormSection, FormTable, RowKey, RowKind};
use plx_ui::frame::Budget;
use plx_ui::route_screen::RouteLayout;
use plx_ui::screen::{
    At, AxisMask, Dir, DrawFrame, EdgeRule, ElemKind, Enter, FocusSource, FocusTarget, Focusable, GroupKind, GroupSpec,
    HitSource, Part, Placed, RenderStrategy, Screen, ScreenEvent, Seat, Step,
};
use plx_ui::table::Row;
use plx_ui::table_screen::{Header, TableScreen};
use plx_ui::text_buffer::TextBuffer;
use plx_ui::text_view::TextView;
use plx_ui::{code_boxes, error_flash, theme, Rect};

use super::address_field::{AddressField, Typing};
use super::family::{form_focus, form_right_target, InnerHost, SettingsPage, ALERT_GROUP};
use super::registry::{word, AppFx, ALERT, BAND};

pub(crate) mod facts;
pub(crate) mod room;

const NOTICE_ANSWERS: AlertAnswers = AlertAnswers::new(ALERT_GROUP, ALERT, ALERT + 1, "not_now", "continue");
const HOST_ANSWERS: AlertAnswers = AlertAnswers::new(ALERT_GROUP, ALERT, ALERT + 1, "cancel", "make_host");
const MISMATCH_ANSWERS: AlertAnswers = AlertAnswers::new(ALERT_GROUP, ALERT, ALERT + 1, "dont_play", "play_anyway");
const CODE_FIELD: u32 = 0;
const CODE_GROUP: GroupId = GroupId(0);
const PERSON_KEYS: u32 = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RowId {
    Create,
    Join,
    Leave,
    Media,
    Watch,
    Mismatch,
    Relay,
    SearchAgain,
    Person(u8),
    Control,
    Lock,
    End,
}

impl FormId for RowId {
    fn key(&self) -> RowKey {
        RowKey(match self {
            RowId::Create => 0,
            RowId::Join => 1,
            RowId::Leave => 2,
            RowId::Media => 3,
            RowId::Watch => 4,
            RowId::Mismatch => 5,
            RowId::Relay => 6,
            RowId::SearchAgain => 7,
            RowId::Control => 8,
            RowId::Lock => 9,
            RowId::End => 10,
            RowId::Person(index) => PERSON_KEYS + u32::from(*index),
        })
    }
    fn a11y(&self) -> Option<&'static str> {
        match self {
            RowId::Create => Some("create"),
            RowId::Join => Some("join"),
            RowId::Leave => Some("leave"),
            RowId::Media => None,
            RowId::Watch => Some("watch"),
            RowId::Mismatch => Some("mismatch"),
            RowId::Relay => Some("relay"),
            RowId::SearchAgain => Some("search_again"),
            RowId::Control => Some("everyone_controls"),
            RowId::Lock => Some("lock"),
            RowId::End => Some("end"),
            RowId::Person(_) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Act {
    Create,
    Join,
    Relay,
    Leave,
    Watch,
    Mismatch,
    SearchAgain,
    MakeHost(u8),
    Control,
    Lock,
    End,
}

pub(crate) fn party_form(view: &PartyView, room_time: &str) -> Form<RowId, Act, SettingsPage> {
    if view.in_room() {
        return room::room_form(view, room_time);
    }
    outside_form(view, None)
}

fn outside_form(view: &PartyView, draft: Option<&TextBuffer>) -> Form<RowId, Act, SettingsPage> {
    let connecting = view.phase == Phase::Connecting;
    let relay = Row::new(msg::watch_party_relay_own());
    let relay = match (draft, &view.relay) {
        (Some(draft), _) => relay.detail_typed(draft),
        (None, Some(own)) => relay.detail(own).server_detail(),
        (None, None) => relay.detail(msg::watch_party_relay_hint()),
    };
    Form::new()
        .section(
            FormSection::new(msg::watch_party_room_section())
                .item(RowId::Create, RowKind::Button, Act::Create, Row::new(msg::watch_party_create()))
                .inert(connecting)
                .item(RowId::Join, RowKind::Button, Act::Join, Row::new(msg::watch_party_join()).chevron(true))
                .inert(connecting),
        )
        .section(
            FormSection::new("")
                .item(RowId::Relay, RowKind::Button, Act::Relay, relay)
                .inert(connecting),
        )
}

pub(crate) fn relay_refusal(why: WebAddressError) -> &'static str {
    match why {
        WebAddressError::HttpNotPrivate => msg::settings_hud_address_lan(),
        WebAddressError::Form | WebAddressError::Malformed | WebAddressError::NoHost | WebAddressError::Userinfo | WebAddressError::BadPort => {
            msg::watch_party_relay_form()
        }
    }
}

pub(crate) fn create_refusal(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::RelayFull => msg::watch_party_refused_relay_full(),
        Refusal::Unreachable => msg::watch_party_refused_unreachable(),
        Refusal::NotFound
        | Refusal::Full
        | Refusal::Locked
        | Refusal::InvalidCode
        | Refusal::Busy
        | Refusal::NotAllowed
        | Refusal::Other => msg::watch_party_refused_create(),
    }
}

pub(crate) fn join_refusal(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::NotFound => msg::watch_party_refused_not_found(),
        Refusal::Full => msg::watch_party_refused_full(),
        Refusal::Locked => msg::watch_party_refused_locked(),
        Refusal::InvalidCode => msg::watch_party_refused_invalid(),
        Refusal::RelayFull | Refusal::Unreachable => msg::watch_party_refused_unreachable(),
        Refusal::Busy | Refusal::NotAllowed | Refusal::Other => msg::watch_party_refused_join(),
    }
}

pub(crate) fn sentence(view: &PartyView) -> &'static str {
    match view.failure {
        Some(Failure { asked: Asked::Create, refusal }) if !view.in_room() => create_refusal(refusal),
        Some(Failure { asked: Asked::Relay, .. }) if !view.in_room() => msg::settings_playback_save_failed(),
        Some(_) | None if view.phase == Phase::Connecting => msg::watch_party_connecting(),
        Some(_) | None if matches!(view.here, plx_appkit::watch_party::Here::Mismatch { .. }) && view.in_room() => msg::watch_party_mismatch_sentence(),
        Some(_) | None if view.in_room() && view.host => msg::watch_party_room_copy_host(),
        Some(_) | None if view.in_room() => msg::watch_party_room_copy_guest(),
        Some(_) | None => msg::watch_party_copy(),
    }
}

pub(crate) fn row_sentence(view: &PartyView, id: Option<RowId>) -> Option<String> {
    match id? {
        RowId::Person(index) => view
            .people
            .get(usize::from(index))
            .filter(|person| room::makes_host(view, person))
            .map(|person| msg::watch_party_make_host_sentence(&person.name)),
        RowId::Relay if matches!(view.failure, Some(Failure { asked: Asked::Relay, .. })) => None,
        RowId::Relay => Some(msg::watch_party_relay_sentence().to_owned()),
        RowId::Watch => Some(msg::watch_party_watch_sentence().to_owned()),
        RowId::Control => Some(msg::watch_party_control_sentence().to_owned()),
        RowId::Lock => Some(msg::watch_party_lock_sentence().to_owned()),
        RowId::Leave if view.in_room() => Some(msg::watch_party_leave_sentence().to_owned()),
        RowId::End => Some(msg::watch_party_end_sentence().to_owned()),
        RowId::Create | RowId::Join | RowId::Leave | RowId::Media | RowId::Mismatch | RowId::SearchAgain => None,
    }
}

pub(crate) fn sentences(view: &PartyView) -> Vec<String> {
    if !view.in_room() {
        return [
            msg::watch_party_copy(),
            msg::watch_party_connecting(),
            msg::watch_party_refused_relay_full(),
            msg::watch_party_refused_unreachable(),
            msg::watch_party_refused_create(),
            msg::watch_party_relay_sentence(),
            msg::watch_party_relay_form(),
            msg::settings_hud_address_lan(),
            msg::settings_playback_save_failed(),
        ]
        .map(str::to_owned)
        .into();
    }
    let room = [
        msg::watch_party_room_copy_host(),
        msg::watch_party_room_copy_guest(),
        msg::watch_party_mismatch_sentence(),
        msg::watch_party_watch_sentence(),
        msg::watch_party_control_sentence(),
        msg::watch_party_lock_sentence(),
        msg::watch_party_leave_sentence(),
        msg::watch_party_end_sentence(),
    ]
    .map(str::to_owned);
    let make_host = view.people.iter().filter(|person| !person.you).map(|person| msg::watch_party_make_host_sentence(&person.name));
    room.into_iter().chain(make_host).collect()
}

pub(crate) fn request_of(act: Act, view: &PartyView) -> Option<WatchPartyReq> {
    Some(match act {
        Act::Create => WatchPartyReq::Create,
        Act::Leave => WatchPartyReq::Leave,
        Act::End => WatchPartyReq::End,
        Act::SearchAgain => WatchPartyReq::SearchAgain,
        Act::Control => WatchPartyReq::EveryoneControls(!view.everyone_controls),
        Act::Lock => WatchPartyReq::Lock(!view.locked),
        Act::Join | Act::Relay | Act::Watch | Act::Mismatch | Act::MakeHost(_) => return None,
    })
}

pub(crate) use plx_appkit::watch_party::notice_paragraphs;

pub(crate) fn room_time(view: &PartyView, tick: u32) -> String {
    view.clock.map(|clock| plx_ui::fmt::clock(clock.at(tick))).unwrap_or_default()
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Ask {
    Notice(Act),
    MakeHost(String),
    Mismatch(i64),
}

struct PartyState {
    sel: RowKey,
    asking: bool,
    in_room: bool,
    relay: AddressField,
}

impl LogicalState for PartyState {
    fn write(&self, w: &mut Canon) {
        w.u32(self.sel.0).bool(self.asking).bool(self.in_room).bool(self.relay.is_open());
    }
    fn probe(&self, out: &mut String) {
        out.push_str(&format!("watch-party sel={} asking={} room={} editing={}", self.sel.0, self.asking, self.in_room, self.relay.is_open()));
    }
}

pub struct PartyPage {
    entry: EntryId,
    form: FormTable<RowId, Act, SettingsPage>,
    follow: FollowCopy,
    outside: facts::Facts,
    code: room::CodeBlock,
    said: Vec<String>,
    view: PartyView,
    room_time: String,
    notice: DecisionPrompt,
    host: DecisionPrompt,
    mismatch: DecisionPrompt,
    asking: Option<Ask>,
    relay_error: Option<WebAddressError>,
    state: PartyState,
}

impl PartyPage {
    pub fn new(entry: EntryId, inputs: &super::registry::ScreenInputs) -> Self {
        let view = (*inputs.watch_party).clone();
        let mut form = FormTable::page(BAND);
        let opening = view.in_room().then(|| room::opening_row(&view));
        form.set(party_form(&view, ""), opening.as_ref());
        form.table.list_focused = true;
        let sel = form.key_at(form.table.sel.max(0) as usize).unwrap_or(RowKey(0));
        Self {
            entry,
            form,
            follow: FollowCopy::new(sentence(&view)),
            outside: facts::Facts(facts::outside(&view)),
            code: room::CodeBlock::of(&view),
            said: sentences(&view),
            notice: DecisionPrompt::new(
                ALERT_GROUP,
                ALERT,
                ALERT + 1,
                msg::settings_plaintext_not_now_c(),
                msg::settings_login_continue_unsaved_c(),
            ),
            host: DecisionPrompt::new(ALERT_GROUP, ALERT, ALERT + 1, msg::settings_cancel_c(), msg::watch_party_make_host_confirm_c()),
            mismatch: DecisionPrompt::new(ALERT_GROUP, ALERT, ALERT + 1, msg::watch_party_dont_play_c(), msg::watch_party_play_anyway_c()),
            asking: None,
            relay_error: None,
            room_time: String::new(),
            state: PartyState { sel, asking: false, in_room: view.in_room(), relay: AddressField::new(view.relay.as_deref().unwrap_or_default()) },
            view,
        }
    }

    fn prompt(&self) -> &DecisionPrompt {
        match self.asking {
            Some(Ask::MakeHost(_)) => &self.host,
            Some(Ask::Mismatch(_)) => &self.mismatch,
            Some(Ask::Notice(_)) | None => &self.notice,
        }
    }

    fn prompt_mut(&mut self) -> &mut DecisionPrompt {
        match self.asking {
            Some(Ask::MakeHost(_)) => &mut self.host,
            Some(Ask::Mismatch(_)) => &mut self.mismatch,
            Some(Ask::Notice(_)) | None => &mut self.notice,
        }
    }

    fn answers(&self) -> AlertAnswers {
        match self.asking {
            Some(Ask::MakeHost(_)) => HOST_ANSWERS,
            Some(Ask::Mismatch(_)) => MISMATCH_ANSWERS,
            Some(Ask::Notice(_)) | None => NOTICE_ANSWERS,
        }
    }

    fn view(&self) -> TableScreen<'_> {
        let header = Header::new(RouteLayout::screen(), Some(msg::browse_chrome_home()), msg::watch_party_title(), msg::watch_party_copy())
            .with_follow(&self.follow);
        let header = if self.view.in_room() {
            header.with_picture_under_copy(&self.code, &self.said)
        } else {
            header.with_picture_under_copy(&self.outside, &self.said)
        };
        TableScreen::new(header, &self.form.table, GroupId(0), self.entry).keyed(&self.form)
    }

    fn refresh(&mut self, view: &PartyView, room_time: String) -> Option<bool> {
        if *view == self.view && room_time == self.room_time {
            return None;
        }
        let entering = view.in_room() && !self.view.in_room();
        let given = self.view.in_room().then(|| room::opening_row(&self.view));
        let opening = view.in_room().then(|| room::opening_row(view));
        let held = self.form.selected_id().copied();
        let resting = given.is_some() && held == given;
        let moves = entering || (resting && opening != given);
        let kept = if view.in_room() { held.and_then(|id| room::survivor(id, view)) } else { held };
        let keep = if moves { opening } else { kept.or(opening) };
        let vanished = !moves && view.in_room() && keep != held;
        let form = if view.in_room() { party_form(view, &room_time) } else { outside_form(view, self.state.relay.draft()) };
        if entering {
            self.form.set(form, keep.as_ref());
        } else {
            self.form.set_sliding(form, keep.as_ref());
        }
        self.outside = facts::Facts(facts::outside(view));
        self.code = room::CodeBlock::of(view);
        self.said = sentences(view);
        self.state.in_room = view.in_room();
        self.view = view.clone();
        self.room_time = room_time;
        self.follow_row();
        Some((moves && !entering) || vanished)
    }

    fn follow_row(&mut self) {
        let refused = self.relay_error.map(|why| relay_refusal(why).to_owned());
        let said = refused.or_else(|| row_sentence(&self.view, self.form.selected_id().copied()));
        match said {
            Some(text) => self.follow.follow(&text),
            None => self.follow.follow(sentence(&self.view)),
        };
    }

    fn show_relay(&mut self, fx: &mut Effects<'_, InnerHost>) {
        if !self.view.in_room() {
            let row = self.form.selected_id().copied();
            self.form.set_sliding(outside_form(&self.view, self.state.relay.draft()), row.as_ref());
            self.follow_row();
        }
        fx.invalidate(plx_machine::present::Provenance::Input);
    }

    fn submit_relay(&mut self, fx: &mut Effects<'_, InnerHost>) {
        let typed = self.state.relay.text().trim();
        let base = if typed.is_empty() { Ok(None) } else { web_address::base(typed).map(|address| Some(address.into_parts().0)) };
        match base {
            Ok(base) => {
                self.relay_error = None;
                self.state.relay.close(fx);
                fx.push(Fx::App(AppFx::WatchParty(WatchPartyReq::UseRelay { base })));
            }
            Err(why) => self.relay_error = Some(why),
        }
    }

    fn typing(&mut self, kind: &InputKind<u32>, fx: &mut Effects<'_, InnerHost>) -> Handled {
        match self.state.relay.typing(kind, fx) {
            Typing::Pass => return Handled::No,
            Typing::Held => return Handled::Yes,
            Typing::Edited => self.relay_error = None,
            Typing::Closed => {}
            Typing::Submitted => self.submit_relay(fx),
        }
        self.show_relay(fx);
        Handled::Yes
    }

    fn focus(&self, fx: &mut Effects<'_, InnerHost>, group: GroupId) {
        fx.push(Fx::Deliver(
            MachineId::Instance(InstanceId(0)),
            Delivery::Screen(ScreenEvent::Enter(Enter::Fresh {
                focus: if group == GroupId(0) {
                    FocusTarget::Elem(FocusKey { entry: self.entry, elem: self.state.sel.0 })
                } else {
                    FocusTarget::ContainerGroup(group)
                },
            })),
        ));
    }

    fn ask(&mut self, ask: Ask, fx: &mut Effects<'_, InnerHost>) {
        match &ask {
            Ask::Notice(_) => self.notice.open_noted(msg::watch_party_notice_title_c(), notice_paragraphs(&self.view.name)),
            Ask::MakeHost(peer) => {
                let name = self.view.people.iter().find(|person| person.peer == *peer).map(|person| person.name.clone()).unwrap_or_default();
                self.host.open_paragraphs(msg::watch_party_make_host_question_c(), vec![Cow::Owned(msg::watch_party_make_host_body(&name))]);
            }
            Ask::Mismatch(delta_ms) => self.mismatch.open_paragraphs(msg::watch_party_mismatch_title_c(), vec![Cow::Owned(plx_appkit::watch_party::mismatch_body(*delta_ms))]),
        }
        self.asking = Some(ask);
        self.state.asking = true;
        self.focus(fx, ALERT_GROUP);
    }

    fn act(&mut self, act: Act, fx: &mut Effects<'_, InnerHost>) {
        match act {
            Act::Create | Act::Join if self.view.notice_due => self.ask(Ask::Notice(act), fx),
            Act::Join => fx.push(Fx::Nav(NavOp::Push(SettingsPage::WatchPartyJoin))),
            Act::Relay => {
                self.relay_error = None;
                self.state.relay.open(fx);
                self.show_relay(fx);
            }
            Act::Watch => fx.push(Fx::App(AppFx::Loop(super::registry::LoopReq::WatchWithRoom))),
            Act::Mismatch => {
                if let plx_appkit::watch_party::Here::Mismatch { delta_ms } = self.view.here {
                    self.ask(Ask::Mismatch(delta_ms), fx);
                }
            }
            Act::MakeHost(index) => {
                let Some(person) = self.view.people.get(usize::from(index)).filter(|person| room::makes_host(&self.view, person)) else { return };
                let peer = person.peer.clone();
                self.ask(Ask::MakeHost(peer), fx);
            }
            Act::Create | Act::Leave | Act::End | Act::SearchAgain | Act::Control | Act::Lock => {
                if let Some(request) = request_of(act, &self.view) {
                    fx.push(Fx::App(AppFx::WatchParty(request)));
                }
            }
        }
    }

    fn answer(&mut self, yes: bool, fx: &mut Effects<'_, InnerHost>) {
        self.state.asking = false;
        match self.asking.take() {
            Some(Ask::Notice(act)) if yes => {
                fx.push(Fx::App(AppFx::WatchParty(WatchPartyReq::AcceptNotice)));
                self.view.notice_due = false;
                self.act(act, fx);
            }
            Some(Ask::MakeHost(peer)) if yes => fx.push(Fx::App(AppFx::WatchParty(WatchPartyReq::MakeHost { peer }))),
            Some(Ask::Mismatch(_)) => {
                let answer = if yes { WatchPartyReq::AcceptMismatch } else { WatchPartyReq::DeclineMismatch };
                fx.push(Fx::App(AppFx::WatchParty(answer)));
            }
            Some(Ask::Notice(_) | Ask::MakeHost(_)) | None => {}
        }
        self.focus(fx, GroupId(0));
        fx.invalidate(plx_machine::present::Provenance::Input);
    }

    fn activate(&mut self, key: u32, fx: &mut Effects<'_, InnerHost>) {
        let Some(index) = self.form.index_of_key(RowKey(key)) else { return };
        if self.state.relay.is_open() {
            if self.form.index_of(&RowId::Relay) != Some(index) {
                self.state.relay.close(fx);
                self.show_relay(fx);
            }
            return;
        }
        if let Some(plx_ui::form::Activation::Action(act)) = self.form.activate(index) {
            self.act(act, fx);
        }
    }
}

impl Machine<InnerHost> for PartyPage {
    type Ev = ScreenEvent<InnerHost>;
    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, InnerHost>, fx: &mut Effects<'_, InnerHost>) -> Handled {
        match self.prompt_mut().step(ev, cx) {
            PromptStep::Pass => (),
            PromptStep::Done(handled) => return handled,
            PromptStep::Answer(yes) => {
                self.answer(yes, fx);
                return Handled::Yes;
            }
        }
        match ev {
            ScreenEvent::Input(InputEvent { kind, .. }) if self.state.relay.is_open() || matches!(kind, InputKind::SystemKeyboard(_)) => self.typing(kind, fx),
            ScreenEvent::Suspend | ScreenEvent::WillLeave(_) | ScreenEvent::Unmount | ScreenEvent::Cover => {
                if self.state.relay.close(fx) {
                    self.show_relay(fx);
                }
                Handled::No
            }
            ScreenEvent::Tick(t) => {
                let view = cx.views.inputs.watch_party.clone();
                let time = room_time(&view, cx.tick.ms);
                if view.in_room() {
                    self.state.relay.close(fx);
                }
                if let Some(focus) = self.refresh(&view, time) {
                    fx.invalidate(plx_machine::present::Provenance::Input);
                    if focus && self.asking.is_none() {
                        if let Some(key) = self.form.selected_key() {
                            self.state.sel = key;
                        }
                        self.focus(fx, GroupId(0));
                    }
                }
                self.form.table.update(t.dt(), RouteLayout::screen().sectioned_table().h);
                self.follow.update(t.dt());
                self.notice.update(t.dt());
                self.host.update(t.dt());
                self.mismatch.update(t.dt());
                Handled::Yes
            }
            ScreenEvent::FocusMoved { to, .. } => {
                form_focus(&mut self.form, to.elem);
                if let Some(key) = self.form.key_at(self.form.table.sel.max(0) as usize) {
                    self.state.sel = key;
                }
                if self.form.selected_id() != Some(&RowId::Relay) {
                    self.relay_error = None;
                }
                self.follow_row();
                Handled::Yes
            }
            ScreenEvent::Activate(key) => {
                self.activate(*key, fx);
                Handled::Yes
            }
            ScreenEvent::Input(InputEvent { kind: InputKind::Key { key: Key::Right, at_edge: true, .. }, .. }) => {
                if let Some(key) = cx.focus.current.and_then(|k| form_right_target(&self.form, k.elem)) {
                    self.activate(key, fx);
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

impl Focusable<InnerHost> for PartyPage {
    fn groups(&self, cx: &Cx<'_, InnerHost>, out: &mut Vec<GroupSpec>) {
        if !self.prompt().groups(out, cx.measure) {
            Focusable::<InnerHost>::groups(&self.view(), cx, out)
        }
    }
    fn group_of(&self, key: &u32, cx: &Cx<'_, InnerHost>) -> Option<GroupId> {
        match self.prompt().group_of(*key) {
            Some(answer) => answer,
            None => Focusable::<InnerHost>::group_of(&self.view(), key, cx),
        }
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, cx: &Cx<'_, InnerHost>) -> Step<u32> {
        match self.prompt().neighbour(key, dir) {
            Some(step) => step,
            None => Focusable::<InnerHost>::neighbour(&self.view(), key, dir, cx),
        }
    }
    fn place(&self, key: &u32, cx: &Cx<'_, InnerHost>, at: At) -> Option<Placed> {
        match self.prompt().place(*key, cx.measure) {
            Some(placed) => placed,
            None => Focusable::<InnerHost>::place(&self.view(), key, cx, at),
        }
    }
    fn reconcile(&self, want: FocusKey<u32>, cx: &Cx<'_, InnerHost>) -> FocusKey<u32> {
        if let Some(key) = self.prompt().reconcile(want) {
            return key;
        }
        if self.prompt().owns(want.elem) {
            return FocusKey { entry: self.entry, elem: self.state.sel.0 };
        }
        Focusable::<InnerHost>::reconcile(&self.view(), want, cx)
    }
    fn seat(&self, g: GroupId, from: Placed, cx: &Cx<'_, InnerHost>) -> FocusKey<u32> {
        match self.prompt().seat(g, self.entry) {
            Some(key) => key,
            None => Focusable::<InnerHost>::seat(&self.view(), g, from, cx),
        }
    }
    fn a11y(&self, key: &u32, cx: &Cx<'_, InnerHost>) -> Option<A11y<'_>> {
        if self.prompt().is_open() {
            return self.answers().a11y(*key);
        }
        let item = Focusable::<InnerHost>::a11y(&self.view(), key, cx).map(A11y::into_owned)?;
        let watch = self.form.index_of(&RowId::Watch).and_then(|index| self.form.key_at(index));
        Some(match (watch == Some(RowKey(*key)), self.view.chosen_key.clone()) {
            (true, Some(rating_key)) => item.with_subject(rating_key),
            _ => item,
        })
    }
    fn a11y_elems(&self, g: GroupId, cx: &Cx<'_, InnerHost>, out: &mut Vec<u32>) {
        if self.prompt().is_open() {
            self.answers().elems(g, out);
            return;
        }
        Focusable::<InnerHost>::a11y_elems(&self.view(), g, cx, out)
    }
    fn a11y_find(&self, path: &A11yPath, cx: &Cx<'_, InnerHost>) -> Option<u32> {
        if self.prompt().is_open() {
            return self.answers().find(path);
        }
        Focusable::<InnerHost>::a11y_find(&self.view(), path, cx)
    }
}

impl Screen<InnerHost> for PartyPage {
    fn name(&self) -> &'static str {
        word::WATCH_PARTY
    }
    fn state(&self) -> &dyn LogicalState {
        &self.state
    }
    fn crumb(&self, _cx: &Cx<'_, InnerHost>) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(msg::browse_chrome_home()))
    }
    fn prepare(&mut self, _b: &mut Budget, _cx: &Cx<'_, InnerHost>) {}
    fn draw(&mut self, f: &mut DrawFrame<'_, '_, InnerHost>) {
        let mut v = self.view();
        Part::<InnerHost>::draw(&mut v, f, Rect::FULL);
        let entry = self.entry;
        self.prompt_mut().draw(f, entry);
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Typed {
    pub code: String,
    pub send: Option<String>,
}

pub(crate) fn typed(before: &str, edit: &TextEdit, fresh: bool, sent: Option<&str>) -> Typed {
    let mut buffer = TextBuffer::new(if fresh { String::new() } else { before.to_owned() }, usize::MAX);
    buffer.edit(edit);
    let code = code_from(buffer.text());
    let send = (code.len() == CODE_LENGTH && sent != Some(code.as_str())).then(|| code.clone());
    Typed { code, send }
}

pub(crate) fn digit_edit(sym: u32, wcode: u32) -> Option<TextEdit> {
    plx_ui::consts::pin_digit(sym, wcode).map(|d| TextEdit::Commit(char::from(d).to_string().into()))
}

#[derive(Default)]
struct JoinState {
    code: String,
    typing: bool,
    flashing: bool,
}

impl LogicalState for JoinState {
    fn write(&self, w: &mut Canon) {
        w.str(&self.code).bool(self.typing).bool(self.flashing);
    }
    fn probe(&self, out: &mut String) {
        out.push_str(&format!("watch-party-join len={} typing={} flash={}", self.code.len(), self.typing, self.flashing));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct CodeRow;

impl FormId for CodeRow {
    fn key(&self) -> RowKey {
        RowKey(0)
    }
    fn a11y(&self) -> Option<&'static str> {
        None
    }
}

const CODE_INSET: f32 = 20.0;

fn code_form() -> Form<CodeRow, (), SettingsPage> {
    Form::new().section(FormSection::new(msg::watch_party_code_section()).item(CodeRow, RowKind::Button, (), Row::new("")))
}

pub struct JoinPage {
    entry: EntryId,
    form: FormTable<CodeRow, (), SettingsPage>,
    raised: bool,
    left: bool,
    said: Option<&'static str>,
    sent: Option<String>,
    asked: bool,
    shown: Option<Failure>,
    stale: bool,
    flash_s: f32,
    state: JoinState,
}

impl JoinPage {
    pub fn new(entry: EntryId) -> Self {
        let mut form = FormTable::page(BAND);
        form.set(code_form(), None);
        form.table.list_focused = false;
        Self {
            entry,
            form,
            raised: false,
            left: false,
            said: None,
            sent: None,
            asked: false,
            shown: None,
            stale: false,
            flash_s: 0.0,
            state: JoinState::default(),
        }
    }

    fn boxes_at(&self) -> (f32, f32) {
        let table = RouteLayout::screen().sectioned_table();
        let row = self.form.table.row_rect(table, 0).unwrap_or(table);
        (row.x + CODE_INSET, row.y)
    }

    fn keyboard(&mut self, up: bool, fx: &mut Effects<'_, InnerHost>) {
        self.state.typing = up;
        fx.push(Fx::Deliver(MachineId::Instance(InstanceId(0)), Delivery::Keyboard { up }));
    }

    fn edit(&mut self, edit: &TextEdit, fx: &mut Effects<'_, InnerHost>) {
        let typed = typed(&self.state.code, edit, self.stale, self.sent.as_deref());
        self.stale = false;
        self.flash_s = 0.0;
        self.state.flashing = false;
        self.state.code = typed.code;
        if let Some(code) = typed.send {
            self.sent = Some(code.clone());
            self.asked = true;
            fx.push(Fx::App(AppFx::WatchParty(WatchPartyReq::Join { code })));
        }
        fx.invalidate(plx_machine::present::Provenance::Input);
    }

    fn landed(&mut self, view: &PartyView, fx: &mut Effects<'_, InnerHost>) {
        if self.left {
            return;
        }
        if view.in_room() {
            if self.state.typing {
                self.keyboard(false, fx);
            }
            self.left = true;
            fx.push(Fx::Nav(NavOp::Pop));
            return;
        }
        let failure = view.failure.filter(|failure| failure.asked == Asked::Join);
        if failure.is_some() && failure != self.shown && self.sent.is_some() {
            self.flash_s = error_flash::FLASH_S;
            self.state.flashing = true;
            self.stale = true;
            self.sent = None;
            fx.invalidate(plx_machine::present::Provenance::Input);
        }
        // A refusal left by an earlier visit is not this page's to say.
        self.shown = failure.filter(|_| self.asked);
    }

    fn message(&self, view: &PartyView) -> Option<&'static str> {
        if view.phase == Phase::Connecting && self.sent.is_some() {
            return Some(msg::watch_party_joining());
        }
        self.shown.map(|failure| join_refusal(failure.refusal))
    }
}

impl Machine<InnerHost> for JoinPage {
    type Ev = ScreenEvent<InnerHost>;
    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, InnerHost>, fx: &mut Effects<'_, InnerHost>) -> Handled {
        match ev {
            ScreenEvent::Enter(_) if !self.raised => {
                self.raised = true;
                self.keyboard(true, fx);
                Handled::No
            }
            ScreenEvent::Tick(t) => {
                let view = cx.views.inputs.watch_party.clone();
                self.landed(&view, fx);
                let said = self.message(&view);
                if said != self.said {
                    self.said = said;
                    fx.invalidate(plx_machine::present::Provenance::Input);
                }
                if error_flash::step(&mut self.flash_s, t.dt()) {
                    self.state.flashing = self.flash_s > 0.0;
                    fx.invalidate(plx_machine::present::Provenance::Input);
                }
                Handled::Yes
            }
            ScreenEvent::Input(InputEvent { kind, .. }) => match kind {
                InputKind::SystemKeyboard(up) => {
                    if !*up && self.state.typing {
                        self.state.typing = false;
                        fx.push(Fx::Nav(NavOp::Pop));
                    }
                    Handled::Yes
                }
                InputKind::Text(edit) => {
                    self.edit(edit, fx);
                    Handled::Yes
                }
                InputKind::Key { edge: Edge::Up, .. } => Handled::No,
                InputKind::Key { key: Key::Back, .. } => {
                    if self.state.typing {
                        self.keyboard(false, fx);
                    }
                    Handled::No
                }
                InputKind::Key { sym, wcode, .. } => match digit_edit(*sym, *wcode) {
                    Some(edit) => {
                        self.edit(&edit, fx);
                        Handled::Yes
                    }
                    None if *sym == plx_ui::consts::SDLK_BACKSPACE => {
                        self.edit(&TextEdit::Backspace, fx);
                        Handled::Yes
                    }
                    None => Handled::No,
                },
                _ => Handled::No,
            },
            _ => Handled::No,
        }
    }
}

impl Focusable<InnerHost> for JoinPage {
    fn groups(&self, _cx: &Cx<'_, InnerHost>, out: &mut Vec<GroupSpec>) {
        let (x, y) = self.boxes_at();
        out.push(GroupSpec {
            id: CODE_GROUP,
            kind: GroupKind::Row { wrap: false },
            seat: Seat::Nearest,
            reachable: AxisMask::BOTH,
            edge: [EdgeRule::Geometric; 4],
            extent: Rect::new(x, y, code_boxes::WIDTH, code_boxes::BOX_H),
            len: 1,
            elem: ElemKind::Control,
        });
    }
    fn group_of(&self, key: &u32, _cx: &Cx<'_, InnerHost>) -> Option<GroupId> {
        (*key == CODE_FIELD).then_some(CODE_GROUP)
    }
    fn neighbour(&self, _key: FocusKey<u32>, _dir: Dir, _cx: &Cx<'_, InnerHost>) -> Step<u32> {
        Step::Edge
    }
    fn place(&self, key: &u32, _cx: &Cx<'_, InnerHost>, _at: At) -> Option<Placed> {
        let (x, y) = self.boxes_at();
        let rect = Rect::new(x, y, code_boxes::WIDTH, code_boxes::BOX_H);
        (*key == CODE_FIELD).then_some(Placed { rect, rest_rect: rect, clip: Rect::FULL, index: Some(0) })
    }
    fn reconcile(&self, _want: FocusKey<u32>, _cx: &Cx<'_, InnerHost>) -> FocusKey<u32> {
        FocusKey { entry: self.entry, elem: CODE_FIELD }
    }
    fn seat(&self, _g: GroupId, _from: Placed, _cx: &Cx<'_, InnerHost>) -> FocusKey<u32> {
        FocusKey { entry: self.entry, elem: CODE_FIELD }
    }
    fn a11y(&self, key: &u32, _cx: &Cx<'_, InnerHost>) -> Option<A11y<'_>> {
        (*key == CODE_FIELD).then(|| A11y::new(A11yPath::new().name("code"), Role::Field).with_label(msg::watch_party_code_section()))
    }
    fn a11y_elems(&self, g: GroupId, _cx: &Cx<'_, InnerHost>, out: &mut Vec<u32>) {
        if g == CODE_GROUP {
            out.push(CODE_FIELD);
        }
    }
    fn a11y_find(&self, path: &A11yPath, _cx: &Cx<'_, InnerHost>) -> Option<u32> {
        let mut segs = path.segs();
        match (segs.next(), segs.next()) {
            (Some(Seg::Name("code")), None) => Some(CODE_FIELD),
            _ => None,
        }
    }
}

impl Screen<InnerHost> for JoinPage {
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
        let p = f.painter.alpha(f.page_alpha);
        let header = Header::new(RouteLayout::screen(), Some(msg::watch_party_title()), msg::watch_party_join_title(), msg::watch_party_join_copy());
        TableScreen::new(header, &self.form.table, GroupId(0), self.entry).paint(p, f.cx.measure);
        let (x, y) = self.boxes_at();
        let caret = self.state.typing.then_some(self.state.code.len().min(CODE_LENGTH - 1));
        code_boxes::draw(p, x, y, &self.state.code, caret, error_flash::lit(self.flash_s));
        let view = f.cx.views.inputs.watch_party.clone();
        if let Some(message) = self.message(&view) {
            let top = y + code_boxes::BOX_H + theme::space::LG;
            TextView::new(message, theme::size::LABEL, theme::TEXT_SECONDARY)
                .draw(p, Rect::new(x, top, code_boxes::WIDTH, theme::size::LABEL as f32 * 3.0));
        }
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
#[path = "watch_party_tests.rs"]
mod tests;

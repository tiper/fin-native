//! The **profile menu** — a registered `Style::Sheet` surface on the shared `ModalStack`, opened
//! from the top-left profile chip. Switch Plex Home profile ("Change profile" → who's-watching),
//! "Sign out", "Sign in", Settings, and — in a lab build — "Send diagnostics".
//!
//! **Navigation owns its lifetime, its phase, its input scope and its dim.** It was
//! `ui/account_menu.rs` — a `Popover` plus three `static mut`s (`POP`, `TABLE`, `ROWS`) driven by
//! a `Route::Account { over: BarHost }` and a `key_account` ladder in the loop — until restructure
//! phase 10. What that route existed for is exactly what a surface gives for free: the page under
//! the panel stays on screen and stays the top PAGE, so there is nothing to name and nowhere to
//! "close back to". `BarHost` and the route variant are gone with it.
//!
//! Two things stay here that a reader may expect to find elsewhere, and both are deliberate:
//!
//! **The rows are a function of the account state, and that state is the persisted session** —
//! `Session::account`, read at mount and refreshed when the visible session or the room's count changes. It used to be
//! `session::current().is_some()`, which is a *sentinel*, not a fact: the single-user (no Plex
//! Home) path leaves the active profile an empty `UserRef`, so every surface deciding on its
//! emptiness told a signed-in owner they were signed out. `peek`, not `load`: a menu opening must
//! never be able to WRITE the session file (`ci/check-deps.sh`'s `sessionwrite` gate).
//!
//! **[`chip_label`] lives here, beside the rows it has to agree with.** `ui/widgets.rs`'s
//! `profile_chip` labelled itself from `title.is_empty()`, so on a single-user account the two
//! surfaces disagreed on one screen: the menu headed itself with the owner's name while the chip
//! that opens it said "Sign in". Fixed 2026-08-23 by MOVING THE WORDS to one resolver rather than
//! writing the match a second time; two surfaces cannot drift on a question only one of them
//! answers. That is why `ui/widgets.rs` and `app/chrome.rs` both call INTO this module — the one
//! place in the tree where `ui/` names `screens/` in production code, and a debt that dies with
//! `profile_chip`'s standalone re-derivation when the frame plan lands (phase 11).


pub mod update_panel;

use std::borrow::Cow;

use std::convert::Infallible;

use plx_plex::plex::session::Account;
use crate::registry::{AppFx, AppLike, AuthLike, LoopReq};
use plx_ui::a11y::{A11y, A11yPath, Role};
use plx_ui::form::{Form, FormId, FormSection, RowKey, RowKind};
use plx_machine::machine::{
    Canon, Cx, Effects, EntryId, FocusKey, Fx, GroupId, Handled, LogicalState, Machine, NavOp,
};
use plx_ui::menu::{no_pages, Class, Event, GrowWidth, Host, Menu, Morph, Out};
use plx_ui::screen::{At, Dir, Focusable, GroupSpec, Placed, RenderStrategy, Screen, ScreenEvent, Step};
use plx_ui::table::{Row, Section};
use plx_ui::Rect;

/// What the highlighted row does on OK.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// FinNative: sign another user in beside the saved ones ([`plx_plex::plex::can_add_users`]).
    AddUser,
    ChangeProfile,
    WatchParty,
    SignIn,
    Update,
    SignOut,
    /// **Settings** — the reachable owner of Home sources, Privacy, Legal notices and About
    /// ([`crate::registry::AppArg::Settings`]). Offered in EVERY build and in **both**
    /// account states:
    /// someone who cannot sign in has still received a copy of this software, and LG's Privacy
    /// Guideline requires the policy to be readable *in the app* rather than only on the store
    /// listing.
    Settings,
    /// **Lab builds only** — snapshot the diagnostic ring and upload it (`crate::lab`). It is in
    /// this menu because it must be reachable with the D-PAD ALONE: the remote trigger is a colour
    /// button (BLUE, `wcode` 489 on the dev set), and an LG Cloud Test Lab virtual remote may not
    /// offer colour buttons at all — nor is that code guaranteed on a set nobody here has touched
    /// (`docs/lab-diagnostics.md` §7). Never offered in any other build —
    /// [`plx_os::labcfg::menu_row_enabled`] is `false` at compile time.
    SendDiagnostics,
    /// Host-provided product extension row.
    Extension(u32),
}

/// A row's identity IS its action. Its focus key is hand-assigned, never the enum's discriminant,
/// so reordering the form (or adding a variant) moves no key.
impl FormId for Action {
    fn key(&self) -> RowKey {
        RowKey(match self {
            Action::AddUser => 100,
            Action::ChangeProfile => 1,
            Action::SignIn => 2,
            Action::SignOut => 3,
            Action::Settings => 4,
            Action::SendDiagnostics => 5,
            Action::WatchParty => 6,
            Action::Extension(_) => 7,
            Action::Update => 8,
        })
    }
    fn a11y(&self) -> Option<&'static str> {
        Some(match self {
            Action::AddUser => "add_user",
            Action::ChangeProfile => "change_profile",
            Action::WatchParty => "watch_party",
            Action::SignIn => "sign_in",
            Action::Update => "update",
            Action::SignOut => "sign_out",
            Action::Settings => "settings",
            Action::SendDiagnostics => "send_diagnostics",
            Action::Extension(_) => "extension",
        })
    }
}

impl Action {
    /// The focus element of this row (for a test, or a probe, that addresses it by identity).
    #[cfg(any(test, feature = "test-support"))]
    pub fn focus_key(self) -> u32 {
        self.key().0
    }
}


pub const SHAPE: &str =
    "AccountMenu{header:str,rows:[u32],sel:u32,table:TableViewMotion}";

/// What the menu's rows depend on — the account state, as plain values, so the builder reads no
/// global and a test can drive it with any combination.
struct AccountInputs {
    /// The account's own name (a managed profile or the roster owner), if it has one.
    name: Option<String>,
    signed_in: bool,
    /// *Change profile* is on offer: plex.tv can serve a roster and the Session has not refused this
    /// identity one (`switch_refused`, [`plx_session::auth::owner::SessionSnapshot::switch_refused`]).
    can_switch: bool,
    /// The lab-only *Send diagnostics* row ([`plx_os::labcfg::menu_row_enabled`], compile-time `false`
    /// outside lab builds).
    lab: bool,
    /// Optional host-provided product extension menu row.
    extension_row: Option<crate::registry::ExtensionMenuRow>,
    party: Option<Option<usize>>,
    /// FinNative's *Add user* ([`plx_plex::plex::can_add_users`]).
    add_user: bool,
    update_latest: Option<plx_data::update_check::AppVersion>,
}

fn request_of(act: Action) -> LoopReq {
    match act {
        // FinNative: a sign-in keeps the saved session; the owner lays the new user beside it.
        Action::AddUser => LoopReq::AccountSignIn,
        Action::ChangeProfile => LoopReq::AccountChangeProfile,
        Action::WatchParty => LoopReq::OpenSettings(crate::registry::SettingsPage::WatchParty),
        Action::SignIn => LoopReq::AccountSignIn,
        Action::Update => LoopReq::OpenUpdate,
        Action::SignOut => LoopReq::AccountSignOut,
        Action::Settings => LoopReq::OpenSettings(crate::registry::SettingsPage::Root),
        Action::SendDiagnostics => LoopReq::AccountSendDiagnostics,
        Action::Extension(kind) => LoopReq::OpenExtension(kind),
    }
}

pub(crate) use plx_appkit::watch_party::party_row;

impl AccountInputs {
    /// Signed out, the only truthful action is signing in; offering "Change profile" there
    /// dead-ends in an empty who's-watching screen. Signed in, "Sign in" is a lie, so it is never
    /// offered — "Change profile" is, whenever plex.tv can serve a roster.
    ///
    /// `switch_refused` is the Session's published verdict that it CANNOT for the identity in use:
    /// plex.tv refused this identity a roster with nothing cached, or the session is a dev-token
    /// one. The row is hidden then, the same way a server-only session's is — it would open #132's
    /// read-out and nothing else. No verdict (never asked, plex.tv unreachable) keeps the row,
    /// because the row is what asks.
    fn of(acc: &Account, switch_refused: bool) -> Self {
        Self {
            name: acc.name.clone(),
            signed_in: acc.signed_in,
            can_switch: acc.can_switch && !switch_refused,
            lab: plx_os::labcfg::menu_row_enabled(),
            extension_row: None,
            party: None,
            add_user: acc.signed_in && plx_plex::plex::can_add_users(),
            update_latest: None,
        }
    }

    fn with_extension_row(mut self, extension_row: Option<crate::registry::ExtensionMenuRow>) -> Self {
        self.extension_row = extension_row;
        self
    }
}

/// **What the profile CHIP calls the user** — the unfurled name beside the avatar, and the initial
/// inside it (its first character).
///
/// It lives here, not in `ui::widgets`, because it is a statement about the ACCOUNT and it has to
/// agree with the menu the chip opens. Every arm is one of this module's own answers:
///
/// - a name — the active managed profile, else the persisted roster's owner ([`Account::name`]);
/// - signed in and nameless — the localized Account label, the same word the menu heads itself with, which
///   is a missing NAME and not a missing user;
/// - signed out — the label of the one row the menu then offers, so the chip and the menu behind it
///   cannot say different things about the same press.
///
/// **The bug this replaced** was the chip deciding all three from `current().title.is_empty()`. An
/// account **without Plex Home** never gets a profile written at all, so that title is empty for a
/// signed-in owner and the chip offered them "Sign in" — which is the first thing a reviewer on a
/// fresh test account sees, and the last thing they should.
pub fn chip_label(acc: &Account) -> String {
    chip_text(acc.name.as_deref(), acc.signed_in)
}

/// [`chip_label`] from the two facts it is decided by, so the menu's own builder
/// ([`account_form`], which holds [`AccountInputs`] and no `Account`) asks the SAME rule.
fn chip_text(name: Option<&str>, signed_in: bool) -> String {
    match (name, signed_in) {
        (Some(n), _) => n.to_string(),
        (None, true) => plx_os::i18n::msg::settings_account_title().to_string(),
        (None, false) => label(Action::SignIn).to_string(),
    }
}

fn label(a: Action) -> &'static str {
    match a {
        Action::AddUser => plx_os::i18n::msg::settings_account_add_user(),
        Action::ChangeProfile => plx_os::i18n::msg::settings_account_change_profile(),
        Action::WatchParty => plx_os::i18n::msg::watch_party_title(),
        Action::SignIn => plx_os::i18n::msg::settings_account_sign_in(),
        Action::Update => plx_os::i18n::msg::update_row(),
        Action::SignOut => plx_os::i18n::msg::settings_account_sign_out(),
        Action::Settings => plx_os::i18n::msg::settings_account_settings(),
        Action::SendDiagnostics => plx_os::i18n::msg::settings_account_diagnostics(),
        Action::Extension(_) => "",
    }
}

/// The menu's header text and its one-section [`Form`], from [`AccountInputs`] — pure, so the
/// text-fit suite drives the real builder. A named account's own name is user text (the managed
/// profile or the roster owner), so it is a `server_header`; the fallback "Account" label is this
/// app's own word for a nameless signed-in account. A head that only repeats the chip's own label
/// ([`chip_label`]) is not drawn. **Reordering the menu is moving a line.**
fn account_form(inputs: &AccountInputs) -> (String, Form<Action, Action, Infallible>) {
    let header = inputs
        .name
        .clone()
        .unwrap_or_else(|| plx_os::i18n::msg::settings_account_title().to_string());
    // The chip this menu hangs from already says who the account is (N-c): a head that only repeats
    // it is dropped (an empty header draws no header row), so the panel opens on its first action.
    // Signed out, the chip reads "Sign in" and the head "Account": different words, so it stays.
    let repeats_chip = header == chip_text(inputs.name.as_deref(), inputs.signed_in);
    let mut head = Section::new(if repeats_chip { String::new() } else { header.clone() });
    if inputs.name.is_some() && !repeats_chip {
        head = head.server_header();
    }
    let mut sec = FormSection::from_head(head);
    let signed_in = inputs.signed_in;
    // Where the user goes, then the one way out: Sign out is LAST, behind a rule, so it is never
    // one Down from where the menu opens and never beside the row a stray press would mean.
    let rows = [
        (Action::ChangeProfile, signed_in && inputs.can_switch),
        (Action::WatchParty, signed_in && inputs.party.is_some()),
        (Action::SignIn, !signed_in),
        (Action::Update, inputs.update_latest.is_some()),
        (Action::Settings, true),
        (Action::SendDiagnostics, inputs.lab),
    ];
    for (action, offered) in rows {
        let row = match (action, inputs.party, inputs.update_latest) {
            (Action::WatchParty, Some(Some(count)), _) => action_row(action).value(plx_os::i18n::msg::watch_party_people(count as i64)),
            (Action::Update, _, Some(latest)) => action_row(action).value(latest.to_string()),
            _ => action_row(action),
        };
        sec = sec.item_if(offered, action, RowKind::Button, action, row);
    }
    // FinNative's *Add user* follows them, and leads to the sign-in (`tests/finnative_tests.rs`).
    sec = sec.item_if(inputs.add_user, Action::AddUser, RowKind::Button, Action::AddUser, Row::new(label(Action::AddUser)).chevron(true));
    if let Some(ref ext) = inputs.extension_row {
        let mut row = Row::new(&ext.label).chevron(true);
        if !ext.detail.is_empty() {
            row = row.value(&ext.detail);
        }
        let act = Action::Extension(ext.screen_kind);
        sec = sec.item(act, RowKind::Button, act, row);
    }
    if signed_in {
        sec = sec.separator().item(Action::SignOut, RowKind::Button, Action::SignOut, action_row(Action::SignOut));
    }
    (header, Form::new().section(sec))
}

/// Preserve Settings as the opening seat when Update leads a signed-in menu that has neither
/// Change profile nor Watch Party, so an immediate OK still opens Settings.
fn opening_row(inputs: &AccountInputs) -> Option<Action> {
    if inputs.signed_in && inputs.can_switch {
        Some(Action::ChangeProfile)
    } else if inputs.signed_in && inputs.party.is_some() {
        Some(Action::WatchParty)
    } else if !inputs.signed_in {
        Some(Action::SignIn)
    } else {
        Some(Action::Settings)
    }
}

/// One action's row. Rows that leave for another screen carry the drill-in chevron ("Sign out"
/// acts in place); rows whose action ends something in place are destructive and so never where
/// the menu's focus starts ([`plx_ui::table::TableView::opening_row`]): with *Change profile*
/// hidden *Sign out* is the FIRST row, and a stray OK on a freshly opened menu must not sign
/// anyone out.
fn action_row(a: Action) -> Row {
    Row::new(label(a))
        .chevron(matches!(
            a,
            Action::ChangeProfile
                | Action::WatchParty
                | Action::SignIn
                | Action::Update
                | Action::Settings
                | Action::Extension(_)
        ))
        .destructive(matches!(a, Action::SignOut))
}

/// **The profile menu stands on the profile chip**: a glass that grows over it, the chip's rect read again
/// every frame (the bar tucks and unfurls it: [`Menu::track_opener`], handed in by [`Screen::opener_rect`]) so the
/// morph starts and ends where the chip IS drawn ([`Morph::Fade`]), and the settled panel is laid over it (top and
/// left edges flush, the shared [`plx_ui::popover::cover_opener`] rule, held inside the safe frame): as wide as its
/// rows and never narrower than the chip (a long profile name unfurls a capsule wider than a one-word action list).
/// No `fill`: the chip is itself a glass capsule at every focus, with no flat focused fill for the close's blob to
/// whiten toward. `chip` is the resting circle before the first draw hands in the live rect.
fn account_host(chip: Rect) -> Host {
    Host::Grows { pill: chip, clear_y: None, fill: None, morph: Morph::Fade, width: GrowWidth::Catch }
}

/// The chip's resting rect, the closed circle: the opener a menu that has not been handed its
/// chip's drawn rect yet is laid over.
fn resting_chip() -> Rect {
    plx_ui::widgets::chip_cap(0.0, 0.0)
}

/// The panel at its TALLEST, for the overscan audit ([`plx_ui::consts::SAFE`]): the widest width and a height
/// covering the full header + rows (ChangeProfile, WatchParty, Update, Settings, SendDiagnostics, Extension,
/// separator, SignOut), since the audit grades the widest state a surface can be in and the height comes from a
/// `TableView` no host test can measure.
#[cfg(any(test, feature = "test-support"))]
pub fn overscan_rects(out: &mut Vec<(&'static str, plx_ui::Rect)>) {
    let r = account_host(resting_chip()).grown((plx_ui::table::MENU_MAX_W, 540.0)).unwrap_or_default();
    out.push((
        "account menu panel",
        plx_ui::Rect::new(r.x, r.y, plx_ui::table::MENU_MAX_W, 540.0),
    ));
}

/// Its rows are the account's actions; it has no pages beneath the one it stands on.
type AccountMenu = Menu<Infallible, Action, Action>;

pub struct AccountMenuScreen {
    entry: EntryId,
    header: String,
    menu: AccountMenu,
    /// Rebuild on visible session landings as well as the initial mount. Focus keys name
    /// actions, not row positions, so a landing cannot turn an armed Settings press into Sign out.
    session_watch: Option<(u64, bool, u32)>,
    /// The Session's published switch verdict the rows were built on
    /// ([`plx_session::auth::owner::SessionSnapshot::switch_refused`]) — a change rebuilds them.
    switch_refused: bool,
    extension_watch: Option<crate::registry::ExtensionMenuRow>,
    party: Option<Option<usize>>,
    update_watch: Option<plx_data::update_check::AppVersion>,
    seen_dot_version: Option<plx_data::update_check::AppVersion>,
    built: bool,
}

impl AccountMenuScreen {
    pub fn new(entry: EntryId) -> Self {
        Self {
            entry,
            header: plx_os::i18n::msg::settings_account_title().to_string(),
            menu: Menu::new(account_host(resting_chip()), Class::Action, crate::registry::BAND),
            built: false,
            session_watch: Default::default(),
            switch_refused: false,
            extension_watch: None,
            party: None,
            update_watch: None,
            seen_dot_version: None,
        }
    }

    /// Capture a settled session without blocking storage.
    fn build(&mut self, inputs: &crate::registry::ScreenInputs, switch_refused: bool) {
        if self.built {
            return;
        }
        let Some(sess) = inputs.settled_session() else { return };
        self.built = true;
        let acc = sess.account(inputs.profile.user.as_ref());
        self.switch_refused = switch_refused;
        self.extension_watch = inputs.extension_menu_row.clone();
        self.party = party_row(&inputs.watch_party);
        self.update_watch = inputs.update.offer.as_ref().map(|o| o.latest);
        let account = AccountInputs {
            party: self.party,
            update_latest: self.update_watch,
            ..AccountInputs::of(&acc, switch_refused).with_extension_row(self.extension_watch.clone())
        };
        let (header, form) = account_form(&account);
        self.header = header;
        let opening = opening_row(&account);
        // the first build installs the root, as the Watchlist's options do
        let mut form = Some(form);
        self.menu.step(Event::ReplaceRoot { slide: None }, &mut |page| {
            page.is_none()
                .then(|| form.take())
                .flatten()
                .map(|built| plx_ui::menu::Page::root(built).initial(opening))
        });
    }

    /// The panel as laid this frame (over the chip's live rect).
    #[cfg(test)]
    fn frame(&self, measure: &dyn plx_machine::machine::Measure) -> Rect {
        self.menu.panel_rect(measure)
    }

    fn note_dot_seen<H: AppLike>(&mut self, inputs: &crate::registry::ScreenInputs, fx: &mut Effects<'_, H>) {
        if !self.built {
            return;
        }
        match inputs.update.offer.as_ref().filter(|o| o.dot) {
            Some(offer) if self.seen_dot_version != Some(offer.latest) => {
                self.seen_dot_version = Some(offer.latest);
                fx.push(Fx::App(AppFx::Loop(LoopReq::UpdateNoticeSeen)));
            }
            Some(_) => {}
            None => {
                self.seen_dot_version = None;
            }
        }
    }

    /// Perform what the menu answered. **Every action dismisses**, exactly as the legacy `on_ok` did by
    /// closing before it returned; what differs per action is the request the loop then performs.
    fn run<H: AppLike>(&mut self, out: Out<Action>, fx: &mut Effects<'_, H>) {
        match out {
            Out::Picked(act) => {
                // The five that need the LOOP: three flip `app.route` after an `auth` call, one presents
                // another surface (whose `Style` is the application's to choose, not a screen's), and one
                // reaches `crate::lab`. None of them is expressible as a `Fx::Nav`, which is why they are
                // requests rather than effects a screen performs itself (§2.1, §14).
                fx.push(Fx::App(AppFx::Loop(request_of(act))));
                fx.push(Fx::Nav(NavOp::Dismiss(self.entry)));
            }
            Out::Dismiss => fx.push(Fx::Nav(NavOp::Dismiss(self.entry))),
            Out::Stay | Out::Moved | Out::Edge | Out::Stepped(..) => {}
        }
    }

    /// The menu's glass: its morph, read by the tests that hold it to the scrim's clock.
    pub fn popover(&self) -> &plx_ui::popover::Popover {
        self.menu.glass().expect("the profile menu grows out of its chip")
    }

    /// The highlighted row, for the focus probe — a READ of the cursor the engine moves.
    pub fn sel(&self) -> i32 {
        self.menu.form().table.sel
    }
}

impl plx_ui::menu::HasMenu for AccountMenuScreen {
    type Page = Infallible;
    type Row = Action;
    type Act = Action;
    fn menu(&self) -> &AccountMenu {
        &self.menu
    }
    fn menu_entry(&self) -> EntryId {
        self.entry
    }
}

impl<H: AuthLike> Machine<H> for AccountMenuScreen {
    type Ev = ScreenEvent<H>;
    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) -> Handled {
        let switch_refused = H::auth(cx).0.switch_refused;
        let inputs = H::screen_inputs(cx);
        if matches!(ev, ScreenEvent::Tick(_)) {
            // a visible session landing, or a switch verdict, rebuilds the rows under the open menu
            let party = party_row(&inputs.watch_party);
            let update_latest = inputs.update.offer.as_ref().map(|o| o.latest);
            if self.session_watch != Some(inputs.session_key())
                || switch_refused != self.switch_refused
                || party != self.party
                || self.extension_watch != inputs.extension_menu_row
                || update_latest != self.update_watch
            {
                self.session_watch = Some(inputs.session_key());
                self.party = party;
                self.update_watch = update_latest;
                self.built = false;
            }
            if !self.built {
                self.build(inputs, switch_refused);
                if self.built { fx.invalidate(plx_machine::present::Provenance::Landing(plx_machine::machine::MachineId::Session)); }
            }
            self.note_dot_seen(inputs, fx);
        }
        // all the rest is the menu's (`Menu::on_screen`): the morph out of the chip at the mount and back into it at
        // the close, the cursor following the engine's focus, OK and a click picking a row, BACK closing it
        let glued = self.menu.on_screen(ev, cx, self.entry, fx, &mut no_pages);
        if matches!(ev, ScreenEvent::Mount) {
            self.build(inputs, switch_refused);
            self.note_dot_seen(inputs, fx);
        }
        match glued {
            Some(glued) => {
                self.run(glued.out, fx);
                glued.handled
            }
            None => Handled::No,
        }
    }
}

impl<H: AppLike> Focusable<H> for AccountMenuScreen {
    fn groups(&self, cx: &Cx<'_, H>, out: &mut Vec<GroupSpec>) {
        self.menu.groups(GroupId(0), cx.measure, out);
    }
    fn group_of(&self, elem: &u32, _: &Cx<'_, H>) -> Option<GroupId> {
        self.menu.group_of(elem, GroupId(0))
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, _: &Cx<'_, H>) -> Step<u32> {
        self.menu.neighbour(self.entry, key, dir)
    }
    fn place(&self, elem: &u32, cx: &Cx<'_, H>, _: At) -> Option<Placed> {
        self.menu.place(elem, cx.measure)
    }
    fn reconcile(&self, want: FocusKey<u32>, _: &Cx<'_, H>) -> FocusKey<u32> {
        self.menu.reconcile(self.entry, want, GroupId(0))
    }
    fn seat(&self, _: GroupId, _: Placed, _: &Cx<'_, H>) -> FocusKey<u32> {
        self.menu.seat(self.entry)
    }
    // One row per action, named by it (`change_profile`, `sign_in`, ...), in the table's order.
    fn a11y(&self, elem: &u32, _: &Cx<'_, H>) -> Option<A11y<'_>> {
        let id = self.menu.id_of(*elem)?;
        let row_label = match id {
            Action::Extension(_) => self.extension_watch.as_ref().map_or("", |ext| ext.label.as_str()),
            _ => label(*id),
        };
        Some(A11y::new(A11yPath::new().name(id.a11y()?), Role::Row).with_label(row_label))
    }
    fn a11y_elems(&self, g: GroupId, _: &Cx<'_, H>, out: &mut Vec<u32>) {
        if g == GroupId(0) {
            out.extend(self.menu.focusable());
        }
    }
}

impl<H: AuthLike> Screen<H> for AccountMenuScreen {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn name(&self) -> &'static str {
        crate::registry::word::ACCOUNT
    }
    fn state(&self) -> &dyn LogicalState {
        self
    }
    fn crumb(&self, _: &Cx<'_, H>) -> Option<Cow<'_, str>> {
        None
    }
    /// The CHIP is this menu's opener, like a header pill is the Library menu's: the dispatcher's one
    /// lift pass (`Z::OPENER`, `Dispatcher::lifted_opener`) draws it lit above the dim and the panel
    /// at the morph's `opener_alpha` (gone while the menu stands, back as the droplet drains into
    /// it). The chip is chrome the bar draws, so it is named as a bar member rather than a page
    /// element.
    fn bar_opener(&self) -> Option<u32> {
        Some(plx_ui::widgets::TAB_KEY_CHIP)
    }
    /// The chip's LIVE drawn rect (the bar's tuck and its unfurl included): the rect the morph starts
    /// and ends on, re-read every frame, so a chip that moves while the menu opens or closes is
    /// followed (the Watchlist tucks the bar), and the settled panel is laid over it.
    fn opener_rect(&mut self, drawn: plx_ui::Rect) {
        self.menu.track_opener(drawn);
    }
    // The menu's own (`plx_ui::menu_screen_methods!`): the opener CONSUMED by the morph (the lift paints the chip
    // at the morph's `opener_alpha`, out as the glass detaches from it and back in as it merges into it), the
    // droplet's hand-back (the surface, and the lift that holds the chip above it, end on that frame, not when the
    // container's spring comes to rest), the COMPACT dim as every menu hung off a chip (the morph ramps it), the
    // prewarm, the pointer hold, and the draw (the glass and the rows ride the MORPH, not the container's appear:
    // the panel begins and ends as the chip it grows from).
    plx_ui::menu_screen_methods!(H, "glass.foreground");
    fn render(&self) -> RenderStrategy {
        RenderStrategy::Page
    }
}

impl LogicalState for AccountMenuScreen {
    fn write(&self, c: &mut Canon) {
        let form = self.menu.form();
        c.str(&self.header).seq(form.focusable_len());
        for i in 0..form.table.n_rows() as usize {
            if let Some(key) = form.key_at(i) {
                c.u32(key.0);
            }
        }
        c.u32(form.table.sel as u32);
        form.table.write_motion(c);
    }
    fn probe(&self, out: &mut String) {
        out.push_str("account_menu");
    }
}

/// The (account state → header + rows) table, which is the whole of this module's history: the
/// words the menu says about the user, and the actions it maps them to.
///
/// All eleven moved by NAME from `ui/account_menu.rs` (restructure phase 10). They drive the pure
/// functions — `Session::account`, [`account_form`] and the [`FormTable`] lookups over it (a press resolves by row identity, never by position) — with sessions built in the test,
/// so they touch no global and need no lock; the seventh drives the live `session::set_current`
/// and takes `plx_base::testlock::serial()` for its whole body.
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use plx_ui::form::{Activation, FormTable};
    use plx_ui::screen::DrawFrame;
    use plx_plex::plex::session::{HomeUserRef, ServerRef, Session, UserRef};

    /// The action of every row, in order — read back off the built form, the one place row order lives.
    fn ids(form: Form<Action, Action, Infallible>) -> Vec<Action> {
        let mut t = FormTable::<Action, Action, Infallible>::new(crate::registry::BAND);
        t.set(form, None);
        (0..t.table.n_rows() as usize).filter_map(|i| t.id_at(i).copied()).collect()
    }
    fn rows_of(acc: &Account, switch_refused: bool) -> Vec<Action> {
        ids(account_form(&AccountInputs::of(acc, switch_refused)).1)
    }
    fn menu_rows(menu: &AccountMenuScreen) -> Vec<Action> {
        (0..menu.menu.form().table.n_rows() as usize).filter_map(|i| menu.menu.form().id_at(i).copied()).collect()
    }

    #[test]
    fn watch_party_follows_change_profile_when_offered_and_says_the_room_s_count() {
        use plx_appkit::watch_party::{PartyView, Person, Phase};
        let s = local(Session { account_token: "acct".into(), ..Default::default() });
        let acc = s.account(None);
        let with = |party: Option<Option<usize>>| AccountInputs { party, ..AccountInputs::of(&acc, false) };
        let rows = ids(account_form(&with(Some(None))).1);
        let at = rows.iter().position(|row| *row == Action::WatchParty).expect("offered");
        assert_eq!(rows.get(at + 1), Some(&Action::Settings), "before Settings");
        if at > 0 {
            assert_eq!(rows[at - 1], Action::ChangeProfile, "after Change profile");
        }
        assert!(!ids(account_form(&with(None)).1).contains(&Action::WatchParty));
        let signed_out = Session::default().account(None);
        let out = AccountInputs { party: Some(None), ..AccountInputs::of(&signed_out, false) };
        assert!(!ids(account_form(&out).1).contains(&Action::WatchParty), "never signed out");
        let mut t = FormTable::<Action, Action, Infallible>::new(crate::registry::BAND);
        t.set(account_form(&with(Some(Some(3)))).1, None);
        let values: Vec<String> = t.table.sections.iter().flat_map(|sec| sec.rows.iter()).filter_map(|row| row.value.clone()).collect();
        assert_eq!(values, [plx_os::i18n::msg::watch_party_people(3)]);
        let person = |name: &str| Person { peer: name.to_owned(), name: name.to_owned(), you: false, host: false, status: None };
        let outside = PartyView::default();
        assert_eq!(party_row(&outside), None, "not offered and not in a room");
        assert_eq!(party_row(&PartyView { offered: true, ..outside.clone() }), Some(None));
        let room = PartyView { phase: Phase::Room, people: vec![person("Ann"), person("Ben")], ..outside };
        assert_eq!(party_row(&room), Some(Some(2)), "a room keeps its row even when offering went away");
        assert_eq!(request_of(Action::WatchParty), LoopReq::OpenSettings(crate::registry::SettingsPage::WatchParty));
        assert_eq!(request_of(Action::Settings), LoopReq::OpenSettings(crate::registry::SettingsPage::Root));
    }

    /// N4: the account menu is a compact menu hanging off a chip, the same object as the card menu
    /// and the Library / Watchlist Sort & Filter menus, so it darkens the page by their ONE weight
    /// (it read 28% beside their 20% under the SHEET role, which is for a surface that takes a
    /// side of the screen).
    #[test]
    fn the_account_menu_dims_the_page_by_the_compact_menus_one_weight() {
        let menu = AccountMenuScreen::new(EntryId(1));
        let scrim = <AccountMenuScreen as Screen<MenuHost>>::scrim(&menu);
        assert_eq!(scrim.alpha, plx_ui::theme::underlay::DIM_COMPACT);
    }

    /// **Each row answers the id of its action** (`settings`, `sign_out`, ...), in the table's order, and
    /// the menu's ids conform: the key the engine holds is the row's, and a path finds it back.
    #[test]
    fn each_row_answers_the_id_of_its_action() {
        use plx_ui::a11y::{A11yPath, Role};
        with_signed_in_menu(|menu, cx| {
            plx_ui::a11y::conform::<MenuHost, _>(menu, cx);
            let mut keys = Vec::new();
            Focusable::<MenuHost>::a11y_elems(menu, GroupId(0), cx, &mut keys);
            assert_eq!(keys.len(), 2);
            for (key, id) in keys.iter().zip(["settings", "sign_out"]) {
                let a = Focusable::<MenuHost>::a11y(menu, key, cx).expect("a row projects");
                let want = A11yPath::parse_relative(id).unwrap();
                assert_eq!((a.path.clone(), a.role), (want.clone(), Role::Row));
                assert_eq!(Focusable::<MenuHost>::a11y_find(menu, &want, cx), Some(*key));
            }
        });
    }

    /// The profile menu mounted as the registry mounts it, signed in (so Settings and Sign out are
    /// its rows), and run through the id conformance (`AppArg::AccountMenu`; the coverage table
    /// calls this).
    pub(crate) fn account_menu_conforms() -> plx_ui::a11y::Namespaces {
        with_signed_in_menu(|menu, cx| vec![plx_ui::a11y::conform::<MenuHost, _>(menu, cx)])
    }

    /// The one mounting both the ids test and the coverage table read: a signed-in session's menu
    /// after its first tick, with the rows the ids test names.
    fn with_signed_in_menu<R>(read_menu: impl FnOnce(&AccountMenuScreen, &Cx<'_, MenuHost>) -> R) -> R {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("account-menu-ids");
        plx_plex::plex::session::save(&local(Session { account_token: "acct".into(), ..Default::default() }));
        let read = published(true);
        let mut menu = AccountMenuScreen::new(EntryId(0));
        tick(&mut menu, &read);
        assert_eq!(menu_rows(&menu), [Action::Settings, Action::SignOut], "rig: the rows this test names");
        let cx = cx_of(&read);
        read_menu(&menu, &cx)
    }

    #[test]
    fn opening_focus_stays_on_settings_when_update_leads_the_menu() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("account-menu-update-opening");
        plx_plex::plex::session::save(&local(Session { account_token: "acct".into(), ..Default::default() }));

        let v = |s: &str| plx_data::update_check::AppVersion::parse(s).unwrap();
        let read = published(true);
        let mut inputs = crate::registry::publication_fixture().clone();
        inputs.update = plx_data::update_check::UpdateView {
            enabled: true,
            offer: Some(plx_data::update_check::Offer {
                current: v("0.11.0"),
                latest: v("0.12.0"),
                dot: false,
                release_url: None,
            }),
        };

        let mut menu = AccountMenuScreen::new(EntryId(0));
        let cx = Cx::<MenuHost> {
            views: (read.read(), &inputs),
            tick: plx_machine::machine::Tick::default(),
            measure: &plx_ui::fixture::FixtureMeasure,
            press: Default::default(),
            focus: Default::default(),
            modal: Default::default(),
            page_image: Default::default(),
            hold_hint: Default::default(),
            owner: plx_machine::machine::InputOwner::Entry(EntryId(0)),
        };
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, plx_machine::machine::MachineId::Session, &mut present);
        menu.step(&ScreenEvent::Mount, &cx, &mut fx);

        assert_eq!(menu_rows(&menu), [Action::Update, Action::Settings, Action::SignOut]);
        assert_eq!(
            menu.menu.form().selected_id(),
            Some(&Action::Settings),
            "Update leads the menu visually while opening focus stays on Settings"
        );
        assert_eq!(menu.sel(), 1);
    }

    /// A host whose only view is the Session publication — the one fact the menu reads off it.
    pub(super) struct MenuHost;
    impl plx_machine::machine::Host for MenuHost {
        type Arg = super::super::family::SettingsPage;
        type Fx = AppFx;
        type Msg = crate::registry::AppMsg;
        type Elem = u32;
        type Views<'a> = (plx_session::auth::SessionRead<'a>, &'a crate::registry::ScreenInputs);
        type Init = super::super::family::NoInit;
        type Memory = ();
    }
    impl crate::registry::ScreenInputsLike for MenuHost {
    fn screen_inputs<'a>(cx: &Cx<'a, Self>) -> &'a crate::registry::ScreenInputs { cx.views.1 }
}

impl AuthLike for MenuHost {
        fn auth<'a>(cx: &Cx<'a, Self>) -> plx_session::auth::SessionRead<'a> {
            cx.views.0
        }
    }

    fn published(switch_refused: bool) -> plx_session::auth::owner::SessionSnapshot {
        plx_session::auth::owner::SessionSnapshot {
            flow_epoch: 0, phase: plx_session::auth::Phase::Ready, qr_generation: 0,
            code: std::sync::Arc::from(""), png: std::sync::Arc::from(Vec::<u8>::new()),
            code_replaced: false, users: std::sync::Arc::from(Vec::new()),
            seated: std::sync::Arc::from(""),
            error: std::sync::Arc::from(""), pin_denied: false, profile: None,
            scope: plx_session::auth::owner::ProfileScope(0), delete_leftovers: 0,
            persistence_warning: None, incident: None, link_trouble: false,
            discovery_retry: None, plaintext: None, account: None,
            switch_refused, readout_back_resumes: false, picker: plx_session::auth::Picker::Boot,
            dev_session: false,
        }
    }

    fn tick(menu: &mut AccountMenuScreen, read: &plx_session::auth::owner::SessionSnapshot) {
        step(menu, read, ScreenEvent::Tick(plx_machine::machine::Tick::default()));
    }

    fn cx_of(read: &plx_session::auth::owner::SessionSnapshot) -> Cx<'_, MenuHost> {
        use plx_machine::machine::{InputOwner, Tick};
        Cx::<MenuHost> {
            views: (read.read(), crate::registry::publication_fixture()),
            tick: Tick::default(), measure: &plx_ui::fixture::FixtureMeasure,
            press: Default::default(), focus: Default::default(),
            modal: Default::default(), page_image: Default::default(), hold_hint: Default::default(),
            owner: InputOwner::Entry(EntryId(0)),
        }
    }

    fn step(menu: &mut AccountMenuScreen, read: &plx_session::auth::owner::SessionSnapshot, ev: ScreenEvent<MenuHost>) {
        use plx_machine::machine::MachineId;
        let cx = cx_of(read);
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Session, &mut present);
        menu.step(&ev, &cx, &mut fx);
    }

    fn tick_with(menu: &mut AccountMenuScreen, read: &plx_session::auth::owner::SessionSnapshot, inputs: &'static crate::registry::ScreenInputs) {
        use plx_machine::machine::{InputOwner, MachineId, Tick};
        let cx = Cx::<MenuHost> {
            views: (read.read(), inputs),
            tick: Tick::default(), measure: &plx_ui::fixture::FixtureMeasure,
            press: Default::default(), focus: Default::default(),
            modal: Default::default(), page_image: Default::default(), hold_hint: Default::default(),
            owner: InputOwner::Entry(EntryId(0)),
        };
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Session, &mut present);
        menu.step(&ScreenEvent::Tick(Tick::default()), &cx, &mut fx);
    }

    #[test]
    fn the_room_s_count_moves_the_open_menu_without_a_session_landing() {
        use plx_appkit::watch_party::{PartyView, Person, Phase};
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("account-menu-party");
        plx_plex::plex::session::save(&local(Session { client_id: "synthetic-client".into(),
            account_token: "synthetic-token".into(), ..Default::default() }));
        let person = |name: &str| Person { peer: name.to_owned(), name: name.to_owned(), you: false, host: false, status: None };
        let in_room = |names: &[&str]| -> &'static crate::registry::ScreenInputs {
            let mut inputs = crate::registry::publication_fixture().clone();
            inputs.watch_party = std::sync::Arc::new(PartyView { phase: Phase::Room, people: names.iter().map(|n| person(n)).collect(), ..PartyView::default() });
            Box::leak(Box::new(inputs))
        };
        let count = |menu: &AccountMenuScreen| -> Vec<String> {
            menu.menu.form().table.sections.iter().flat_map(|sec| sec.rows.iter()).filter_map(|row| row.value.clone()).collect()
        };
        let read = published(false);
        let mut menu = AccountMenuScreen::new(EntryId(0));
        let two = in_room(&["Ann", "Ben"]);
        let three = in_room(&["Ann", "Ben", "Cy"]);
        assert_eq!(two.session_key(), three.session_key(), "the same session");
        tick_with(&mut menu, &read, two);
        assert_eq!(count(&menu), [plx_os::i18n::msg::watch_party_people(2)]);
        tick_with(&mut menu, &read, three);
        assert_eq!(count(&menu), [plx_os::i18n::msg::watch_party_people(3)], "Cy came in while the menu was open");
    }

    /// The glass this frame: the panel ground (a `rect_rimmed`, tag 8, on a host with no frozen
    /// field) the surface drew, `Rect::default()` when it drew none.
    fn glass(menu: &mut AccountMenuScreen, read: &plx_session::auth::owner::SessionSnapshot) -> Rect {
        let cx = cx_of(read);
        plx_ui::draw_census::capture(|| {
            let mut f = DrawFrame::new(&cx, plx_ui::Painter::recording());
            Screen::<MenuHost>::draw(menu, &mut f);
        })
        .into_iter()
        .find_map(|(tag, r)| (tag == 8).then_some(r))
        .unwrap_or_default()
    }

    /// **The profile menu GROWS out of the chip it opened from** (design review S11), as every other
    /// header menu does (`Popover::morphing` + `open_from`, the Library's and the Watchlist's one
    /// morph path): the chip is what the host lifts above the dim, and the glass begins as its
    /// surround and ends as the panel. Red while the panel was laid at its final rect on its first
    /// frame and only faded in: three frames in, the glass is still the chip's size or a little
    /// over, and the settled panel is exactly `frame()`. A BACK runs the same morph in reverse and
    /// lands on the chip.
    #[test]
    fn the_panel_grows_out_of_the_chip_and_settles_on_its_frame() {
        use plx_machine::machine::Tick;
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("account-menu-grows");
        plx_plex::plex::session::save(&local(Session { client_id: "synthetic-client".into(),
            account_token: "synthetic-token".into(), ..Default::default() }));
        let read = published(false);
        let mut menu = AccountMenuScreen::new(EntryId(0));
        step(&mut menu, &read, ScreenEvent::Mount);
        // the dispatcher hands the surface the chip's live drawn rect before every draw
        // (`Screen::opener_rect`); this rig has no dispatcher, so it plays that part
        <AccountMenuScreen as Screen<MenuHost>>::opener_rect(&mut menu, plx_ui::widgets::chip_cap(0.0, 0.0));
        let settled = menu.frame(&plx_ui::fixture::FixtureMeasure);
        assert!(settled.w > 120.0 && settled.h > 120.0, "rig: the menu built its rows ({settled:?})");
        let mut ms = 0;
        for _ in 0..3 {
            ms += 16;
            step(&mut menu, &read, ScreenEvent::Tick(Tick { ms, dt_us: 16_667 }));
        }
        let early = glass(&mut menu, &read);
        assert!(
            early.w < settled.w - 20.0 && early.h < settled.h - 20.0,
            "three frames into the open the panel is still growing out of the chip ({early:?}), \
             not laid at its final {settled:?}"
        );
        for _ in 0..90 {
            ms += 16;
            step(&mut menu, &read, ScreenEvent::Tick(Tick { ms, dt_us: 16_667 }));
        }
        let end = glass(&mut menu, &read);
        assert!(
            (end.x - settled.x).abs() < 0.5 && (end.y - settled.y).abs() < 0.5
                && (end.w - settled.w).abs() < 0.5 && (end.h - settled.h).abs() < 0.5,
            "the settled panel is the frame {settled:?}, drew {end:?}"
        );
        // BACK (or any dismissal) runs the morph home: a few frames into the close the glass is
        // already most of the way back to the chip.
        step(&mut menu, &read, ScreenEvent::Closing);
        for _ in 0..3 {
            ms += 16;
            step(&mut menu, &read, ScreenEvent::Tick(Tick { ms, dt_us: 16_667 }));
        }
        // (the measured iOS close: the width leads, the height holds its bulge to ~50 ms)
        let closing = glass(&mut menu, &read);
        assert!(closing.w < settled.w - 20.0, "three frames into the close the panel is narrowing into the chip ({closing:?})");
        for _ in 0..2 {
            ms += 16;
            step(&mut menu, &read, ScreenEvent::Tick(Tick { ms, dt_us: 16_667 }));
        }
        let closing = glass(&mut menu, &read);
        assert!(closing.w < settled.w - 20.0 && closing.h < settled.h - 20.0,
            "five frames into the close the panel is shrinking into the chip ({closing:?})");
    }

    /// **Owner, 2026-11-17: the profile menu opens OVER its chip, as on iOS.** The settled panel
    /// contains the chip's whole rect and its top edge is the chip's, whether the chip is the closed
    /// circle or an unfurled capsule wider than the row list (a long profile name): the panel is
    /// never narrower than the chip. The chip is the rect the dispatcher last handed the surface.
    #[test]
    fn the_panel_covers_the_chip_it_consumed_top_edges_flush() {
        for chip in [
            plx_ui::widgets::chip_cap(0.0, 0.0),
            plx_ui::widgets::chip_cap(1.0, 120.0),
            plx_ui::widgets::CHIP_CAP_MAX,
        ] {
            let mut menu = AccountMenuScreen::new(EntryId(0));
            <AccountMenuScreen as Screen<MenuHost>>::opener_rect(&mut menu, chip);
            let panel = menu.frame(&plx_ui::fixture::FixtureMeasure);
            assert_eq!(panel.y, chip.y, "{chip:?}: the panel's top is the chip's top");
            assert!(panel.x <= chip.x + 1e-3 && panel.x + panel.w >= chip.x + chip.w - 1e-3, "{panel:?} covers {chip:?} across");
            assert!(panel.y + panel.h >= chip.y + chip.h, "{panel:?} covers {chip:?} down");
        }
        let safe = plx_ui::consts::SAFE;
        let menu = AccountMenuScreen::new(EntryId(0));
        let r = menu.frame(&plx_ui::fixture::FixtureMeasure);
        assert_eq!((r.x, r.y), (safe.x, safe.y), "the chip sits on the safe frame's corner, so the panel does");
    }

    /// #132's dead end, not led into: once the Session KNOWS switching is unavailable for the
    /// identity in use (plex.tv refused its roster with nothing cached, or a dev-token session),
    /// *Change profile* is not offered — hidden, the idiom this menu already uses for a server-only
    /// session. No verdict keeps the row: it is what asks plex.tv again. A verdict landing while
    /// the menu is open rebuilds it.
    #[test]
    fn a_known_switch_refusal_hides_change_profile_and_no_verdict_keeps_it() {
        let s = local(Session { account_token: "acct".into(), ..Default::default() });
        let acc = s.account(None);
        assert_eq!(rows_of(&acc, true).iter().map(|a| label(*a)).collect::<Vec<_>>(),
            vec!["Settings", "Sign out"]);
        assert_eq!(rows_of(&acc, false)[0], Action::ChangeProfile);

        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("account-menu-verdict");
        plx_plex::plex::session::save(&s);
        let mut menu = AccountMenuScreen::new(EntryId(0));
        tick(&mut menu, &published(false));
        assert!(menu_rows(&menu).contains(&Action::ChangeProfile), "rig: switching is offered");
        tick(&mut menu, &published(true));
        assert!(!menu_rows(&menu).contains(&Action::ChangeProfile),
            "a verdict landing under an open menu takes the row away");
        assert!(menu_rows(&menu).contains(&Action::SignOut));
    }

    /// **A menu never opens with its focus on a destructive action.** #237 hid *Change profile*
    /// on a refused roster, which left *Sign out* as the first row — and the menu seats its focus on
    /// the first row, so one stray OK signed the user out (seen on the TV). The opening row skips
    /// destructive rows; so does the fallback when the focused row is taken away under an open
    /// menu (the verdict landing while *Change profile* is focused).
    #[test]
    fn a_refused_roster_never_opens_the_menu_on_sign_out() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("account-menu-safe-open");
        plx_plex::plex::session::save(&local(Session { account_token: "acct".into(),
            ..Default::default() }));

        let mut menu = AccountMenuScreen::new(EntryId(0));
        tick(&mut menu, &published(true));
        assert!(!menu_rows(&menu).contains(&Action::ChangeProfile), "rig: the roster was refused");
        assert_eq!(menu_rows(&menu), [Action::Settings, Action::SignOut], "rig: Sign out is behind Settings");
        assert_ne!(menu.menu.form().selected_id(), Some(&Action::SignOut),
            "the menu opened focused on Sign out");
        assert_eq!(menu.menu.form().selected_id(), Some(&Action::Settings));
        assert_eq!(menu.menu.form().opening_key(), Some(Action::Settings.key()),
            "the focus fallback lands on Sign out");

        // The verdict landing under an open menu whose focus sits on Change profile.
        let mut menu = AccountMenuScreen::new(EntryId(0));
        tick(&mut menu, &published(false));
        assert_eq!(menu.menu.form().selected_id(), Some(&Action::ChangeProfile), "rig");
        tick(&mut menu, &published(true));
        assert_eq!(menu.menu.form().selected_id(), Some(&Action::Settings),
            "a removed row's focus fell onto Sign out");
    }

    fn owner(title: &str) -> HomeUserRef {
        HomeUserRef {
            title: title.to_string(),
            admin: true,
            ..Default::default()
        }
    }
    fn managed(title: &str) -> HomeUserRef {
        HomeUserRef {
            title: title.to_string(),
            ..Default::default()
        }
    }
    #[test]
    fn session_refresh_rebuilds_an_open_account_menu() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("account-menu-refresh");
        let mut saved = local(Session { client_id: "synthetic-client".into(),
            account_token: "synthetic-token".into(), ..Default::default() });
        saved.home_users = vec![HomeUserRef { title: "Synthetic owner".into(), admin: true,
            ..Default::default() }];
        plx_plex::plex::session::install_transient_for_test(true);
        let mut menu = AccountMenuScreen::new(EntryId(0));
        menu.build(&crate::registry::capture_fixture(), false);
        assert!(!menu_rows(&menu).contains(&Action::SignOut));
        plx_plex::plex::session::save(&saved);
        tick(&mut menu, &published(false));
        assert!(menu_rows(&menu).contains(&Action::SignOut));
        assert!(!menu_rows(&menu).contains(&Action::SignIn));
        assert_eq!(menu.header, "Synthetic owner");
    }

    #[test]
    fn session_refresh_preserves_action_identity_when_rows_move() {
        let _serial = plx_base::testlock::serial();
        let _session = plx_plex::plex::session::TempSession::new("account-action-identity");
        let mut menu = AccountMenuScreen::new(EntryId(0));
        menu.build(&crate::registry::capture_fixture(), false);
        let settings_key = Action::Settings.focus_key();
        assert_eq!(menu.menu.form().index_of_key(RowKey(settings_key)), Some(1));
        plx_plex::plex::session::save(&local(Session { client_id: "synthetic-client".into(),
            account_token: "synthetic-token".into(), ..Default::default() }));
        menu.built = false;
        menu.build(&crate::registry::capture_fixture(), false);
        // Sign out arrives LAST behind a rule, so Settings holds its seat — and still its key
        assert_eq!(menu.menu.form().index_of_key(RowKey(settings_key)), Some(1));
        assert!(menu.menu.form().index_of_key(RowKey(Action::SignOut.focus_key())) > Some(1));
        assert_eq!(menu.menu.form().index_of_key(RowKey(Action::SignIn.focus_key())), None,
            "an old Sign in key cannot become the new Sign out action");
    }

    /// A session that can reach its server, i.e. one the app actually boots into Home on.
    fn local(mut s: Session) -> Session {
        s.server = ServerRef {
            address: "192.0.2.10".into(),
            port: 32400,
            token: "srv".into(),
            ..Default::default()
        };
        s
    }
    fn menu(s: &Session, active: Option<&UserRef>) -> (String, Vec<&'static str>) {
        let acc = s.account(active);
        let rows = rows_of(&acc, false);
        (
            acc.name.unwrap_or_else(|| plx_os::i18n::msg::settings_account_title().to_string()),
            rows.iter().map(|a| label(*a)).collect(),
        )
    }

    /// No session at all: the one honest ACCOUNT action is signing in, with Settings beside it so
    /// privacy, legal and diagnostics remain reachable without an account.
    #[test]
    fn signed_out_profile_menu_does_not_offer_playback_diagnostics() {
        let (name, rows) = menu(&Session::default(), None);
        assert_eq!(name, "Account");
        assert_eq!(rows, vec!["Sign in", "Settings"]);
    }

    /// THE BUG: a signed-in account with no Plex Home never gets a profile written, so the active
    /// UserRef is empty — which must read as "signed in, unnamed roster entry aside", never as
    /// "signed out". The roster's admin entry is what names it.
    #[test]
    fn signed_in_without_plex_home_is_named_and_never_offered_sign_in() {
        let s = local(Session {
            account_token: "acct".into(),
            home_users: vec![owner("Gleb")],
            ..Default::default()
        });
        let (name, rows) = menu(&s, Some(&UserRef::default()));
        assert_eq!(name, "Gleb");
        assert_eq!(rows, vec!["Change profile", "Settings", "Sign out"]);
    }

    /// A picked managed profile names the header even though the roster also could.
    #[test]
    fn active_profile_outranks_the_roster_owner() {
        let s = local(Session {
            account_token: "acct".into(),
            home_users: vec![owner("Gleb"), managed("Kid")],
            ..Default::default()
        });
        let active = UserRef {
            title: "Kid".into(),
            ..Default::default()
        };
        let (name, rows) = menu(&s, Some(&active));
        assert_eq!(name, "Kid");
        assert_eq!(rows, vec!["Change profile", "Settings", "Sign out"]);
    }

    /// The roster hop looks for a NAMED entry, admin first: an admin tile that happens to carry an
    /// empty title must not swallow the name sitting behind it (find-then-filter, the very shape of
    /// bug this change exists to remove).
    #[test]
    fn an_unnamed_admin_does_not_hide_a_named_roster_entry() {
        let s = local(Session {
            account_token: "acct".into(),
            home_users: vec![owner(""), managed("Kid")],
            ..Default::default()
        });
        assert_eq!(menu(&s, Some(&UserRef::default())).0, "Kid");
    }

    /// An empty roster is UNKNOWN, not "no profiles" (a failed fetch persists an empty vec), so the
    /// row that re-fetches it stays — hiding it would strand a Plex Home created later.
    #[test]
    fn unknown_roster_keeps_the_switch_row_and_says_account() {
        let s = local(Session {
            account_token: "acct".into(),
            ..Default::default()
        });
        let (name, rows) = menu(&s, Some(&UserRef::default()));
        assert_eq!(name, "Account");
        assert_eq!(rows, vec!["Change profile", "Settings", "Sign out"]);
    }

    /// A server-only session (no plex.tv token) is still signed IN — it is streaming — but cannot
    /// switch profiles, because the roster and per-user tokens both come from plex.tv. Only a
    /// legacy/hand-written auth.json reaches this today (`login_thread` stores the account token
    /// before discovery), which is exactly why it is pinned rather than assumed away.
    #[test]
    fn server_only_session_can_sign_out_but_not_switch() {
        let s = local(Session {
            user: UserRef {
                title: "Gleb".into(),
                ..Default::default()
            },
            ..Default::default()
        });
        let (name, rows) = menu(&s, None);
        assert_eq!(name, "Gleb");
        assert_eq!(rows, vec!["Settings", "Sign out"]);
    }

    /// The seam the mount actually uses: the crate-global active profile really does reach the
    /// header, and clearing it (sign-out) really does fall back through the persisted session.
    /// Takes `testlock::serial()` for the whole test — the publication resource is process-global.
    #[test]
    fn the_live_profile_global_feeds_the_header() {
        let _serial = plx_base::testlock::serial();
        let restore = plx_plex::plex::session::current_snapshot();
        let s = local(Session {
            account_token: "acct".into(),
            home_users: vec![owner("Gleb"), managed("Kid")],
            ..Default::default()
        });
        plx_plex::plex::session::publish_profile_for_test(Some(UserRef {
            title: "Kid".into(),
            ..Default::default()
        }), 41);
        let picked = menu(&s, plx_plex::plex::session::current().as_ref()).0;
        plx_plex::plex::session::publish_profile_for_test(None, 42);
        let cleared = menu(&s, plx_plex::plex::session::current().as_ref()).0;
        plx_plex::plex::session::publish_profile_for_test(restore.user.clone(), restore.generation);
        assert_eq!(picked, "Kid");
        assert_eq!(cleared, "Gleb");
    }

    /// **The chip and the menu, on one account state.** The chip used to answer this from
    /// `current().title.is_empty()` and so told a signed-in owner with no Plex Home to sign in; the
    /// menu behind that same press already headed itself "Gleb" and offered "Sign out". One
    /// resolver now, and this is the test that says the two agree.
    #[test]
    fn the_chip_and_its_menu_say_the_same_thing_about_the_account() {
        // THE BUG: single-user account, empty active profile, named by the roster's admin entry
        let s = local(Session {
            account_token: "acct".into(),
            home_users: vec![owner("Gleb")],
            ..Default::default()
        });
        let acc = s.account(Some(&UserRef::default()));
        assert_eq!(chip_label(&acc), "Gleb");
        assert_eq!(
            chip_label(&acc),
            menu(&s, Some(&UserRef::default())).0,
            "chip and header, one name"
        );
        assert!(
            !rows_of(&acc, false).contains(&Action::SignIn),
            "…and the menu never offered Sign in"
        );

        // signed in, no roster has ever landed: a missing NAME, not a missing user
        let nameless = local(Session {
            account_token: "acct".into(),
            ..Default::default()
        })
        .account(None);
        assert_eq!(chip_label(&nameless), plx_os::i18n::msg::settings_account_title());

        // Signed out: the chip says exactly what the ACCOUNT row behind it says. That row is
        // first, and the assertion is on `[0]` rather than on the whole set — the set also carries
        // Settings, which is not an account action and which the chip has never claimed to speak
        // for.
        let out = Session::default().account(None);
        assert_eq!(chip_label(&out), label(Action::SignIn));
        assert_eq!(rows_of(&out, false)[0], Action::SignIn);
    }

    /// Settings is about the SOFTWARE rather than the account and is offered in every state.
    #[test]
    fn the_rows_that_need_no_account_are_offered_in_every_account_state() {
        // LG's Privacy Guideline requires the privacy notice to be reachable IN the app, and the
        // one state where it is easiest to forget is signed OUT — where someone who cannot get past
        // the QR screen has still received a copy of this software. Asserted across every row set
        // rather than on one, because `account_form` has a row set per account state and most of them
        // are the easy ones.
        for s in [
            Session::default(),
            local(Session {
                account_token: "acct".into(),
                ..Default::default()
            }),
            local(Session::default()),
        ] {
            let rows = rows_of(&s.account(None), false);
            assert!(
                rows.contains(&Action::Settings),
                "no Settings row in {rows:?}"
            );
        }
    }

    #[test]
    fn settings_is_reachable_in_every_account_state() {
        for s in [
            Session::default(),
            local(Session {
                account_token: "acct".into(),
                ..Default::default()
            }),
            local(Session::default()),
        ] {
            let rows = rows_of(&s.account(None), false);
            assert!(
                rows.iter().any(|a| label(*a) == "Settings"),
                "no Settings row in {rows:?}"
            );
        }
    }

    /// Every account state names the rows it offers, in order, by identity — and a key the form
    /// does not hold (a stale Sign in after signing in) activates nothing but the dismissal.
    #[test]
    fn each_account_state_offers_its_rows_in_order() {
        assert_eq!(rows_of(&Session::default().account(None), false),
            [Action::SignIn, Action::Settings]);
        let s = local(Session { account_token: "acct".into(), ..Default::default() });
        assert_eq!(rows_of(&s.account(None), false),
            [Action::ChangeProfile, Action::Settings, Action::SignOut]);
        assert_eq!(rows_of(&local(Session::default()).account(None), false),
            [Action::Settings, Action::SignOut]);

        let latest = plx_data::update_check::AppVersion::parse("0.12.0").unwrap();
        let with_update = |acc: &Account| {
            let mut t = FormTable::<Action, Action, Infallible>::new(crate::registry::BAND);
            t.set(
                account_form(&AccountInputs {
                    update_latest: Some(latest),
                    ..AccountInputs::of(acc, false)
                })
                .1,
                None,
            );
            let rows: Vec<Action> = (0..t.table.n_rows() as usize)
                .filter_map(|i| t.id_at(i).copied())
                .collect();
            let update_idx = rows.iter().position(|a| *a == Action::Update).unwrap();
            assert_eq!(rows[update_idx + 1], Action::Settings);
            let vals: Vec<_> = t.table.sections.iter()
                .flat_map(|sec| sec.rows.iter())
                .filter(|r| r.value.is_some())
                .map(|r| r.value.clone().unwrap())
                .collect();
            assert_eq!(vals, ["0.12.0"]);
            rows
        };
        assert_eq!(
            with_update(&Session::default().account(None)),
            [Action::SignIn, Action::Update, Action::Settings]
        );
        assert_eq!(
            with_update(&s.account(None)),
            [Action::ChangeProfile, Action::Update, Action::Settings, Action::SignOut]
        );
    }

    /// **The menu does not head itself with what the chip above it already says** (N-c: "DEMO" over the
    /// panel the chip "DEMO" opened). The head is dropped exactly when it would read as the chip's own
    /// label (`chip_label`); a header the chip does not say stays, and the rows are the same either way.
    #[test]
    fn the_head_is_dropped_only_when_it_repeats_the_chip() {
        let heads = |inputs: &AccountInputs| {
            let (_, form) = account_form(inputs);
            let mut t = FormTable::<Action, Action, Infallible>::new(crate::registry::BAND);
            t.set(form, None);
            t.table.sections.iter().map(|section| section.header.clone()).collect::<Vec<_>>()
        };
        // a named account: the chip says the name, so the menu does not say it again
        let named = local(Session { account_token: "acct".into(), home_users: vec![owner("Gleb")], ..Default::default() });
        let named = named.account(Some(&UserRef::default()));
        assert_eq!(chip_label(&named), "Gleb", "premise: the chip says the name");
        let named_inputs = AccountInputs::of(&named, false);
        assert!(heads(&named_inputs).iter().all(String::is_empty), "named: no head repeats the chip: {:?}", heads(&named_inputs));
        // signed out the chip says "Sign in" and the menu "Account": different words, so the head stays
        let out = Session::default().account(None);
        assert_ne!(chip_label(&out), plx_os::i18n::msg::settings_account_title(), "premise: the chip says another word");
        assert_eq!(heads(&AccountInputs::of(&out, false)), [plx_os::i18n::msg::settings_account_title()],
            "signed out: the \"Account\" head stays");
        // the rows are the same with the head or without
        assert_eq!(ids(account_form(&named_inputs).1), rows_of(&named, false));
    }

    /// **Sign out is the last row, behind a separator.** The account menu used to put it one Down
    /// from the landing row; now the rows go to places, a rule closes them, and the one destructive
    /// row ends the menu in EVERY signed-in state (lab diagnostics included).
    #[test]
    fn sign_out_is_last_behind_a_separator() {
        let s = local(Session { account_token: "acct".into(), ..Default::default() });
        for (inputs, why) in [
            (AccountInputs::of(&s.account(None), false), "signed in"),
            (AccountInputs::of(&s.account(None), true), "roster refused"),
            (AccountInputs { lab: true, ..AccountInputs::of(&s.account(None), false) }, "lab build"),
        ] {
            let mut t = FormTable::<Action, Action, Infallible>::new(crate::registry::BAND);
            t.set(account_form(&inputs).1, None);
            let n = t.table.n_rows() as usize;
            assert_eq!(t.id_at(n - 1).copied(), Some(Action::SignOut), "{why}: Sign out is the last row");
            assert!(t.id_at(n - 2).is_none(), "{why}: a separator, not a row, sits above Sign out");
            assert!(t.id_at(n - 3).is_some(), "{why}: and the rows it closes sit above that");
        }
        assert!(!rows_of(&Session::default().account(None), false).contains(&Action::SignOut));
    }

    /// Reordering the form moves no focus key and no behaviour: two forms that differ only in the
    /// order of their rows resolve every key to the same action.
    #[test]
    fn a_reordered_menu_resolves_every_key_to_the_same_action() {
        let table = |reverse: bool| {
            let mut sec = FormSection::new("");
            let mut rows = vec![Action::ChangeProfile, Action::Update, Action::SignOut, Action::Settings];
            if reverse { rows.reverse(); }
            for a in rows { sec = sec.item(a, RowKind::Button, a, action_row(a)); }
            let mut t = FormTable::<Action, Action, Infallible>::new(crate::registry::BAND);
            t.set(Form::new().section(sec), None);
            t
        };
        let (fwd, rev) = (table(false), table(true));
        for a in [Action::ChangeProfile, Action::Update, Action::SignOut, Action::Settings] {
            let act = |t: &FormTable<Action, Action, Infallible>| {
                match t.activate(t.index_of_key(a.key()).unwrap()) {
                    Some(Activation::Action(x)) => x,
                    _ => panic!("{a:?} is an action row"),
                }
            };
            assert_eq!(act(&fwd), a);
            assert_eq!(act(&rev), a);
        }
        assert_ne!(fwd.index_of_key(Action::ChangeProfile.key()), rev.index_of_key(Action::ChangeProfile.key()),
            "rig: the two forms really differ in order");
        assert_eq!(fwd.opening_key(), Some(Action::ChangeProfile.key()));
        assert_eq!(rev.opening_key(), Some(Action::Settings.key()),
            "a reversed menu still never opens on the destructive row");
    }

    /// **Every app-owned run of the account menu fits its panel, in every shipped language.** Built
    /// through the real [`account_form`] over every action the menu can ever offer (the lab-only
    /// diagnostics row included), for a named account (the header is the user's own name, exempt)
    /// and a nameless one (the header is this app's own "Account" word, judged), in the same
    /// compact table `build` draws, at the shared menu cap.
    #[test]
    fn every_app_owned_run_fits_the_panel_in_every_language() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let mut out = Vec::new();
        for language in SHIPPED {
            let _guard = language_on_this_thread_for_test(language);
            for (name, signed_in) in [None, Some("a-managed-profile-with-a-very-long-name")]
                .into_iter()
                .flat_map(|n| [(n, false), (n, true)])
            {
                // the two account states between them offer every row the menu can (the lab-only
                // diagnostics row included), so every label is judged
                for extension_row in [
                    None,
                    Some(crate::registry::ExtensionMenuRow {
                        screen_kind: 1,
                        label: "Plyn Store".into(),
                        detail: "Active".into(),
                    }),
                ] {
                    let (_, form) = account_form(&AccountInputs {
                        name: name.map(str::to_string),
                        signed_in,
                        can_switch: true,
                        lab: true,
                        extension_row,
                        party: Some(Some(32)),
                    add_user: signed_in,
                        update_latest: Some(plx_data::update_check::AppVersion::parse("0.99.99-rc.12").unwrap()),
                    });
                    let mut form_table = FormTable::<Action, Action, Infallible>::with_class(crate::registry::BAND, Class::Action);
                    form_table.set(form, None);
                    let table = &form_table.table;
                    let what = format!("{} name={name:?} signed_in={signed_in}", language.tag());
                    // Only the nameless menu is app text end to end; a real profile name is server
                    // text that may push the hug to the cap, where it ellipsizes.
                    if name.is_none() {
                        out.extend(table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, &what));
                    }
                    out.extend(table.app_fit_failures(plx_ui::table::MENU_MAX_W, &what));
                    out.extend(table.app_fit_failures_hugged(&what));
                }
            }
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    /// FinNative's *Add user* row.
    mod finnative_tests;
}

#[cfg(test)]
mod retained_input_tests {
    use super::*;
    #[test]
    fn a_cold_account_menu_waits_for_the_retained_settled_session() {
        let mut inputs = crate::registry::ScreenInputs::default();
        let mut menu = AccountMenuScreen::new(EntryId(0));
        menu.build(&inputs, false);
        assert!(!menu.built);
        inputs.settled = true;
        menu.build(&inputs, false);
        assert!(menu.built);
        assert!(menu.menu.form().index_of(&Action::SignIn).is_some());
        assert!(menu.menu.form().index_of(&Action::SignOut).is_none());
    }

    #[test]
    fn opening_the_menu_emits_update_notice_seen_once_per_dotted_version() {
        use plx_data::update_check::{AppVersion, Offer, UpdateView};
        use plx_machine::machine::{InputOwner, MachineId, Tick};
        let v = |s: &str| AppVersion::parse(s).unwrap();
        let snap = plx_session::auth::owner::SessionSnapshot {
            flow_epoch: 0, phase: plx_session::auth::Phase::Ready, qr_generation: 0,
            code: std::sync::Arc::from(""), png: std::sync::Arc::from(Vec::<u8>::new()),
            code_replaced: false, users: std::sync::Arc::from(Vec::new()),
            seated: std::sync::Arc::from(""), error: std::sync::Arc::from(""),
            pin_denied: false, profile: None,
            scope: plx_session::auth::owner::ProfileScope(0), delete_leftovers: 0,
            persistence_warning: None, incident: None, link_trouble: false,
            discovery_retry: None, plaintext: None, account: None,
            switch_refused: false, readout_back_resumes: false,
            picker: plx_session::auth::Picker::Boot, dev_session: false,
        };
        let run_step = |menu: &mut AccountMenuScreen, inputs: &crate::registry::ScreenInputs, ev: ScreenEvent<tests::MenuHost>| {
            let cx = Cx::<tests::MenuHost> {
                views: (snap.read(), inputs),
                tick: Tick::default(), measure: &plx_ui::fixture::FixtureMeasure,
                press: Default::default(), focus: Default::default(),
                modal: Default::default(), page_image: Default::default(), hold_hint: Default::default(),
                owner: InputOwner::Entry(EntryId(0)),
            };
            let mut out = Vec::new();
            let mut present = plx_machine::present::Present::new();
            let mut fx = Effects::new(&mut out, MachineId::Session, &mut present);
            menu.step(&ev, &cx, &mut fx);
            out.into_iter().filter_map(|e| match e.fx {
                Fx::App(AppFx::Loop(req)) => Some(req),
                _ => None,
            }).collect::<Vec<_>>()
        };

        let mut quiet = crate::registry::ScreenInputs::default();
        quiet.settled = true;
        let mut menu = AccountMenuScreen::new(EntryId(0));
        assert!(run_step(&mut menu, &quiet, ScreenEvent::Mount).is_empty(), "no offer emits nothing");

        let mut dotted = quiet.clone();
        dotted.update = UpdateView {
            enabled: true,
            offer: Some(Offer {
                current: v("0.11.0"),
                latest: v("0.12.0"),
                dot: true,
                release_url: None,
            }),
        };
        let mut menu = AccountMenuScreen::new(EntryId(0));
        assert_eq!(run_step(&mut menu, &dotted, ScreenEvent::Mount), vec![LoopReq::UpdateNoticeSeen]);
        assert!(run_step(&mut menu, &dotted, ScreenEvent::Tick(Tick::default())).is_empty(), "same version emits once");

        let mut cleared = dotted.clone();
        cleared.update.offer.as_mut().unwrap().dot = false;
        assert!(run_step(&mut menu, &cleared, ScreenEvent::Tick(Tick::default())).is_empty());

        let mut newer = dotted;
        newer.update.offer.as_mut().unwrap().latest = v("0.13.0");
        assert_eq!(run_step(&mut menu, &newer, ScreenEvent::Tick(Tick::default())), vec![LoopReq::UpdateNoticeSeen]);
    }

    #[test]
    fn update_row_rebuilds_on_tick_and_ok_emits_open_update() {
        use plx_data::update_check::{AppVersion, Offer, UpdateView};
        use plx_machine::machine::{InputOwner, MachineId, NavOp, Tick};
        let v = |s: &str| AppVersion::parse(s).unwrap();
        let snap = plx_session::auth::owner::SessionSnapshot {
            flow_epoch: 0, phase: plx_session::auth::Phase::Ready, qr_generation: 0,
            code: std::sync::Arc::from(""), png: std::sync::Arc::from(Vec::<u8>::new()),
            code_replaced: false, users: std::sync::Arc::from(Vec::new()),
            seated: std::sync::Arc::from(""), error: std::sync::Arc::from(""),
            pin_denied: false, profile: None,
            scope: plx_session::auth::owner::ProfileScope(0), delete_leftovers: 0,
            persistence_warning: None, incident: None, link_trouble: false,
            discovery_retry: None, plaintext: None, account: None,
            switch_refused: false, readout_back_resumes: false,
            picker: plx_session::auth::Picker::Boot, dev_session: false,
        };
        let step_ev = |menu: &mut AccountMenuScreen, inputs: &crate::registry::ScreenInputs, ev: ScreenEvent<tests::MenuHost>| {
            let cx = Cx::<tests::MenuHost> {
                views: (snap.read(), inputs),
                tick: Tick::default(), measure: &plx_ui::fixture::FixtureMeasure,
                press: Default::default(), focus: Default::default(),
                modal: Default::default(), page_image: Default::default(), hold_hint: Default::default(),
                owner: InputOwner::Entry(EntryId(0)),
            };
            let mut out = Vec::new();
            let mut present = plx_machine::present::Present::new();
            let mut fx = Effects::new(&mut out, MachineId::Session, &mut present);
            menu.step(&ev, &cx, &mut fx);
            out
        };

        let mut base = crate::registry::ScreenInputs::default();
        base.settled = true;
        let mut menu = AccountMenuScreen::new(EntryId(0));
        step_ev(&mut menu, &base, ScreenEvent::Mount);
        assert!(menu.menu.form().index_of(&Action::Update).is_none());

        let mut offered = base.clone();
        offered.update = UpdateView {
            enabled: true,
            offer: Some(Offer {
                current: v("0.11.0"),
                latest: v("0.12.0"),
                dot: false,
                release_url: None,
            }),
        };
        step_ev(&mut menu, &offered, ScreenEvent::Tick(Tick::default()));
        assert!(menu.menu.form().index_of(&Action::Update).is_some(), "offer adds Update row on tick");

        step_ev(
            &mut menu,
            &offered,
            ScreenEvent::FocusMoved {
                from: None,
                to: FocusKey {
                    entry: EntryId(0),
                    elem: Action::Update.focus_key(),
                },
                by: plx_ui::screen::By::Dir,
            },
        );
        let out = step_ev(
            &mut menu,
            &offered,
            ScreenEvent::Activate(Action::Update.focus_key()),
        );
        assert!(out.iter().any(|s| matches!(s.fx, Fx::App(AppFx::Loop(LoopReq::OpenUpdate)))));
        assert!(out.iter().any(|s| matches!(s.fx, Fx::Nav(NavOp::Dismiss(_)))));

        step_ev(&mut menu, &base, ScreenEvent::Tick(Tick::default()));
        assert!(menu.menu.form().index_of(&Action::Update).is_none(), "cleared offer removes Update row on tick");
    }
}

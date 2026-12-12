//! **The *Add to Playlist* picker**: a compact glass menu (the shared [`plx_ui::menu::Menu`]) standing beside
//! the card whose menu offered it, or growing out of the Detail hero's control. Its rows are *New Playlist…*,
//! then the user's playlists by title with their entry count; while the list is being read one disabled
//! *Loading…* row stands for them, and a disabled row says so when the server did not answer.
//!
//! The list is read again when the picker opens (`Playlists::refresh`): until the new answer lands the rows
//! are the last one held. OK on a playlist asks the backend to add the item (`PlaylistEdit::Add`); the row
//! says *Adding…* until the server answers, the picker closes when it took the item and the row says it
//! could not when it refused (the picker stays, so another playlist can be chosen). OK on *New Playlist…*
//! closes the picker and opens the name page carrying the item.

use std::borrow::Cow;
use std::convert::Infallible;
use std::sync::Arc;

use plx_machine::machine::{
    Canon, Cx, Effects, EntryId, FocusKey, Fx, GroupId, Handled, LogicalState, Machine, NavOp, ScreenEvent,
};
use plx_machine::present::Provenance;
use plx_plex::plex::{EditTicket, Playlist, PlaylistEdit, Read};
use plx_ui::a11y::{A11y, A11yPath};
use plx_ui::form::{Form, FormId, FormSection, RowKey, RowKind};
use plx_ui::icons::Icon;
use plx_ui::menu::{Class, Event, Host, Menu, Out, Page};
use plx_ui::screen::{At, Dir, Focusable, GroupSpec, Placed, RenderStrategy, Screen, Step};
use plx_ui::table::Row;

use super::{settled, FinArg, Keys, NameArg, PickerArg, PlaylistHost, Source, LIST_KEY_BASE};
use crate::registry::AppArg;

/// The picker's heartbeat word (`overlay=`) and accessibility namespace.
pub const WORD: &str = "playlist_add";

const GROUP: GroupId = GroupId(0);

/// A row's identity: *New Playlist…*, the one status row (loading, or the list failed), or a playlist.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PickId {
    New,
    Status,
    List(String),
}

impl FormId for PickId {
    /// The fixed rows' keys; a playlist's is assigned by [`Keys`] (`item_keyed`), so it follows the playlist.
    fn key(&self) -> RowKey {
        match self {
            PickId::New => RowKey(1),
            PickId::Status => RowKey(2),
            PickId::List(_) => RowKey(LIST_KEY_BASE),
        }
    }
    fn a11y(&self) -> Option<&'static str> {
        match self {
            PickId::New => Some("new"),
            PickId::Status => Some("status"),
            // one row per playlist: the position names each (`row.<i>`)
            PickId::List(_) => None,
        }
    }
}

/// The user's playlists as the picker last read them (`None`: the server keeps none, so the read failed).
pub(super) fn listed(src: Source) -> Read<Arc<[Playlist]>> {
    src.map_or(Read::Failed, |p| p.list())
}

/// What the picker shows: the list, the add in flight and the playlist the last add was refused by.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PickerState {
    pub(super) listed: Read<Arc<[Playlist]>>,
    pub(super) adding: Option<(String, EditTicket)>,
    pub(super) failed: Option<String>,
    pub(super) keys: Keys,
}

impl PickerState {
    /// Hold `listed`, giving each playlist it names a focus key that lasts.
    fn list(&mut self, listed: Read<Arc<[Playlist]>>) {
        if let Read::Ready(list) = &listed {
            self.keys.note(list.iter().map(|p| p.rk.as_str()));
        }
        self.listed = listed;
    }
}

/// **The picker's rows**, a pure function of what it shows.
pub(super) fn picker_form(state: &PickerState) -> Form<PickId, PickId, Infallible> {
    use plx_os::i18n::msg;
    let mut sec = FormSection::new("").item(
        PickId::New,
        RowKind::Button,
        PickId::New,
        Row::new(msg::browse_jf_playlist_new()).licon(Icon::Collection),
    );
    match &state.listed {
        Read::Loading | Read::Failed => {
            // placeholder-exempt: a busy row of a compact action menu while the list is read, beside the
            // menu's one real row (New Playlist…), not a stand-in for page content
            let status = if matches!(state.listed, Read::Loading) {
                msg::browse_jf_playlist_loading()
            } else {
                msg::browse_jf_playlist_load_failed()
            };
            sec = sec.separator().item(PickId::Status, RowKind::Button, PickId::Status, Row::new(status)).disabled(true);
        }
        Read::Ready(list) if !list.is_empty() => {
            sec = sec.separator();
            for playlist in list.iter() {
                let value = match (&state.adding, &state.failed) {
                    (Some((rk, _)), _) if *rk == playlist.rk => msg::browse_jf_playlist_adding().to_string(),
                    (_, Some(rk)) if *rk == playlist.rk => msg::browse_jf_playlist_add_failed().to_string(),
                    _ => playlist.count.to_string(),
                };
                let id = PickId::List(playlist.rk.clone());
                let key = state.keys.key_of(&playlist.rk);
                sec = sec.item_keyed(id.clone(), key, RowKind::Button, id, Row::new(&playlist.title).value(value));
            }
        }
        Read::Ready(_) => {}
    }
    Form::new().section(sec)
}

/// The only page there is.
fn root(state: &PickerState) -> impl FnMut(Option<Infallible>) -> Option<Page<PickId, PickId, Infallible>> + '_ {
    move |page| match page {
        Some(never) => match never {},
        None => Some(Page::root(picker_form(state)).initial(Some(PickId::New))),
    }
}

type PickerMenu = Menu<Infallible, PickId, PickId>;

pub struct PickerScreen {
    entry: EntryId,
    arg: PickerArg,
    src: Source,
    state: PickerState,
    menu: PickerMenu,
}

impl PickerScreen {
    pub fn new(entry: EntryId, arg: PickerArg, src: Source) -> Self {
        let host = if arg.at.hero {
            plx_ui::detail_layout::hero_host(arg.at.anchor)
        } else {
            Host::BesideGlass { anchor: arg.at.anchor }
        };
        let mut state = PickerState { listed: Read::Loading, adding: None, failed: None, keys: Keys::default() };
        state.list(listed(src));
        let mut menu = Menu::new(host, Class::Action, crate::registry::BAND);
        menu.step(Event::ReplaceRoot { slide: None }, &mut root(&state));
        Self { entry, arg, src, state, menu }
    }

    fn dismiss<H: PlaylistHost>(&self, fx: &mut Effects<'_, H>) {
        fx.push(Fx::Nav(NavOp::Dismiss(self.entry)));
    }

    fn rebuild(&mut self) {
        let state = &self.state;
        self.menu.step(Event::Refresh { keep: None }, &mut root(state));
    }

    /// **One frame's reading of the backend**: the list (rebuilt when its answer changed) and the add in
    /// flight (the picker closes once it landed; a refusal says so on its row).
    fn poll<H: PlaylistHost>(&mut self, fx: &mut Effects<'_, H>) {
        let listed = listed(self.src);
        let mut changed = listed != self.state.listed;
        if changed {
            self.state.list(listed);
        }
        if let Some(took) = self.state.adding.as_ref().and_then(|(_, ticket)| settled(self.src, *ticket)) {
            let rk = self.state.adding.take().map(|(rk, _)| rk);
            if took {
                self.dismiss(fx);
                return;
            }
            self.state.failed = rk;
            changed = true;
        }
        if changed {
            self.rebuild();
            fx.invalidate(Provenance::Input);
        }
    }

    fn run<H: PlaylistHost>(&mut self, out: Out<PickId>, fx: &mut Effects<'_, H>) {
        match out {
            Out::Stay | Out::Moved | Out::Edge | Out::Stepped(..) => {}
            Out::Dismiss => self.dismiss(fx),
            Out::Picked(PickId::New) => {
                self.dismiss(fx);
                fx.push(Fx::Nav(NavOp::Push(AppArg::Fin(FinArg::Name(NameArg::Create { items: vec![self.arg.rk.clone()] })))));
            }
            Out::Picked(PickId::List(rk)) => {
                // one add at a time: a press while one is in flight is spent
                let (Some(src), None) = (self.src, &self.state.adding) else { return };
                let ticket = src.edit(PlaylistEdit::Add { playlist: rk.clone(), items: vec![self.arg.rk.clone()] });
                self.state.adding = Some((rk, ticket));
                self.state.failed = None;
                self.rebuild();
                fx.invalidate(Provenance::Input);
            }
            Out::Picked(PickId::Status) => {}
        }
    }
}

impl plx_ui::menu::HasMenu for PickerScreen {
    type Page = Infallible;
    type Row = PickId;
    type Act = PickId;
    fn menu(&self) -> &PickerMenu {
        &self.menu
    }
    fn menu_entry(&self) -> EntryId {
        self.entry
    }
}

impl<H: PlaylistHost> Machine<H> for PickerScreen {
    type Ev = ScreenEvent<H>;
    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) -> Handled {
        match ev {
            // the list is read again whenever the picker opens: the rows show the last answer until it lands
            ScreenEvent::Mount => {
                if let Some(src) = self.src {
                    src.refresh();
                }
            }
            ScreenEvent::Tick(_) => self.poll(fx),
            _ => {}
        }
        let state = &self.state;
        let glued = self.menu.on_screen(ev, cx, self.entry, fx, &mut root(state));
        match glued {
            Some(glued) => {
                self.run(glued.out, fx);
                glued.handled
            }
            None => Handled::No,
        }
    }
}

impl<H: PlaylistHost> Focusable<H> for PickerScreen {
    fn groups(&self, cx: &Cx<'_, H>, out: &mut Vec<GroupSpec>) {
        self.menu.groups(GROUP, cx.measure, out);
    }
    fn group_of(&self, elem: &u32, _: &Cx<'_, H>) -> Option<GroupId> {
        self.menu.group_of(elem, GROUP)
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, _: &Cx<'_, H>) -> Step<u32> {
        self.menu.neighbour(self.entry, key, dir)
    }
    fn place(&self, elem: &u32, cx: &Cx<'_, H>, _: At) -> Option<Placed> {
        self.menu.place(elem, cx.measure)
    }
    fn reconcile(&self, want: FocusKey<u32>, _: &Cx<'_, H>) -> FocusKey<u32> {
        self.menu.reconcile(self.entry, want, GROUP)
    }
    fn seat(&self, _: GroupId, _: Placed, _: &Cx<'_, H>) -> FocusKey<u32> {
        self.menu.seat(self.entry)
    }
    /// `new`, `status` and `row.<n>` (a playlist, by its ordinal among the rows), the shared table rule. OK on a
    /// playlist adds the item to it, so its row names the item ([`super::naming`]).
    fn a11y(&self, elem: &u32, _: &Cx<'_, H>) -> Option<A11y<'_>> {
        let form = self.menu.form();
        let slot = form.index_of_key(RowKey(*elem))?;
        let row = plx_ui::geom::table_a11y(&form.table, Some(form), slot)?;
        Some(match form.id_at(slot) {
            Some(PickId::List(_)) => super::naming(row, &self.arg.rk),
            _ => row,
        })
    }
    fn a11y_elems(&self, g: GroupId, _: &Cx<'_, H>, out: &mut Vec<u32>) {
        if g == GROUP {
            let form = self.menu.form();
            out.extend(plx_ui::geom::table_elems(&form.table, Some(form)).filter_map(|i| form.key_at(i)).map(|k| k.0));
        }
    }
    fn a11y_find(&self, path: &A11yPath, _: &Cx<'_, H>) -> Option<u32> {
        let form = self.menu.form();
        let slot = plx_ui::geom::table_a11y_find(&form.table, Some(form), path)?;
        form.key_at(slot).map(|k| k.0)
    }
}

impl<H: PlaylistHost> Screen<H> for PickerScreen {
    fn name(&self) -> &'static str {
        WORD
    }
    fn a11y_ns(&self) -> &'static str {
        WORD
    }
    /// The card or the hero control the glass stands beside or grew out of: the page leaves it out of its
    /// pass and the opener lift draws it, as the item menu's.
    fn opener(&self) -> Option<(EntryId, Option<FocusKey<u32>>)> {
        Some((self.arg.at.host, self.arg.at.focus))
    }
    plx_ui::menu_screen_methods!(H, "glass.foreground");
    fn state(&self) -> &dyn LogicalState {
        self
    }
    fn crumb(&self, _: &Cx<'_, H>) -> Option<Cow<'_, str>> {
        None
    }
    fn render(&self) -> RenderStrategy {
        RenderStrategy::Page
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

impl LogicalState for PickerScreen {
    fn write(&self, c: &mut Canon) {
        FinArg::AddTo(self.arg.clone()).write(c);
        c.u32(self.menu.form().selected_key().map_or(0, |key| key.0));
        c.u32(match &self.state.listed {
            Read::Loading => u32::MAX,
            Read::Failed => u32::MAX - 1,
            Read::Ready(list) => list.len() as u32,
        });
        for rk in [self.state.adding.as_ref().map(|(rk, _)| rk), self.state.failed.as_ref()] {
            match rk {
                Some(rk) => { c.bool(true).str(rk); }
                None => { c.bool(false); }
            }
        }
        self.menu.form().table.write_motion(c);
    }
    fn probe(&self, out: &mut String) {
        out.push_str(&format!(
            "playlist_add sel={} adding={}",
            self.menu.form().selected_key().map_or(0, |key| key.0),
            self.state.adding.is_some()
        ));
    }
}

#[cfg(test)]
#[path = "picker_tests.rs"]
pub(crate) mod tests;

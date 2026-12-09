//! A test's playlists: what the backend holds, set by the test, and every call the screens make, recorded.

use std::sync::{Arc, Mutex};

use plx_plex::plex::{EditState, EditTicket, Playlist, PlaylistEdit, PlaylistEntry, Playlists, Read};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Answer {
    Loading,
    Ready,
    Failed,
}

pub(crate) struct Fake {
    pub(crate) inner: Mutex<Inner>,
}

pub(crate) struct Inner {
    pub(crate) list: Answer,
    pub(crate) playlists: Vec<Playlist>,
    pub(crate) entries: Answer,
    /// `(entry id, title, kind, year)` of each entry, in order.
    pub(crate) rows: Vec<(String, String, String, i64)>,
    pub(crate) edits: Vec<PlaylistEdit>,
    pub(crate) states: Vec<EditState>,
    pub(crate) refreshed: u32,
    pub(crate) refreshed_entries: u32,
}

impl Fake {
    /// A backend with `playlists` (rk, title, count), answered, and their entries `rows` (entry id, title).
    pub(crate) fn leak(playlists: &[(&str, &str, i64)], rows: &[(&str, &str)]) -> &'static Fake {
        Box::leak(Box::new(Fake {
            inner: Mutex::new(Inner {
                list: Answer::Ready,
                playlists: playlists
                    .iter()
                    .map(|(rk, title, count)| Playlist { rk: (*rk).into(), title: (*title).into(), count: *count })
                    .collect(),
                entries: Answer::Ready,
                rows: rows.iter().map(|(e, t)| ((*e).into(), (*t).into(), "movie".into(), 2001)).collect(),
                edits: Vec::new(),
                states: Vec::new(),
                refreshed: 0,
                refreshed_entries: 0,
            }),
        }))
    }

    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        f(&mut self.inner.lock().expect("fake lock"))
    }

    /// The edits asked for, in order.
    pub(crate) fn edits(&self) -> Vec<PlaylistEdit> {
        self.with(|i| i.edits.clone())
    }

    /// Settle the last edit asked for.
    pub(crate) fn settle(&self, state: EditState) {
        self.with(|i| {
            if let Some(last) = i.states.last_mut() {
                *last = state;
            }
        });
    }

    pub(crate) fn src(&'static self) -> super::Source {
        Some(self)
    }
}

impl Playlists for Fake {
    fn list(&self) -> Read<Arc<[Playlist]>> {
        self.with(|i| match i.list {
            Answer::Loading => Read::Loading,
            Answer::Failed => Read::Failed,
            Answer::Ready => Read::Ready(i.playlists.clone().into()),
        })
    }
    fn refresh(&self) {
        self.with(|i| i.refreshed += 1);
    }
    fn entries(&self, _playlist: &str) -> Read<Arc<[PlaylistEntry]>> {
        self.with(|i| match i.entries {
            Answer::Loading => Read::Loading,
            Answer::Failed => Read::Failed,
            Answer::Ready => Read::Ready(
                i.rows
                    .iter()
                    .map(|(entry, title, kind, year)| PlaylistEntry {
                        entry: entry.clone(),
                        item: plx_plex::plex::Metadata {
                            title: title.clone(),
                            kind: kind.clone(),
                            year: *year,
                            rating_key: format!("rk{entry}"),
                            ..Default::default()
                        },
                    })
                    .collect::<Vec<_>>()
                    .into(),
            ),
        })
    }
    fn refresh_entries(&self, _playlist: &str) {
        self.with(|i| i.refreshed_entries += 1);
    }
    fn edit(&self, edit: PlaylistEdit) -> EditTicket {
        self.with(|i| {
            i.edits.push(edit);
            i.states.push(EditState::Pending);
            EditTicket(i.states.len() as u32 - 1)
        })
    }
    fn edit_state(&self, ticket: EditTicket) -> EditState {
        self.with(|i| i.states.get(ticket.0 as usize).copied().unwrap_or(EditState::Failed))
    }
    fn is_playlist(&self, rk: &str) -> bool {
        self.with(|i| i.playlists.iter().any(|p| p.rk == rk))
    }
    fn take_changed(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------------------------
// the screens' test host
// ---------------------------------------------------------------------------------------------

use plx_machine::machine::{
    Cx, Effects, EntryId, FocusRead, Fx, Host, InputEvent, InputKind, InputOwner, InstanceId, Key, Machine, MachineId,
    PressRead, ScreenEvent, Tick,
};

use crate::registry::{AppArg, AppFx, AppMsg, PageMemory};

/// The application's host as far as the playlist screens see it: its page ops name an [`AppArg`].
pub(crate) struct Fixture;
impl Host for Fixture {
    type Arg = AppArg;
    type Fx = AppFx;
    type Msg = AppMsg;
    type Elem = u32;
    type Views<'a> = ();
    type Init = AppArg;
    type Memory = PageMemory;
}

/// The entry every test mounts its screen as.
pub(crate) const ENTRY: EntryId = EntryId(3);

pub(crate) fn cx() -> Cx<'static, Fixture> {
    Cx {
        views: (),
        tick: Tick::default(),
        measure: &plx_ui::fixture::FixtureMeasure,
        focus: FocusRead::default(),
        press: PressRead::default(),
        modal: Default::default(),
        page_image: Default::default(),
        hold_hint: Default::default(),
        owner: InputOwner::Entry(ENTRY),
    }
}

/// What one event does to a screen: the effects it pushes.
pub(crate) fn drive<S: Machine<Fixture, Ev = ScreenEvent<Fixture>>>(s: &mut S, ev: ScreenEvent<Fixture>) -> Vec<Fx<Fixture>> {
    let mut out = Vec::new();
    let mut present = plx_machine::present::Present::new();
    let mut fx: Effects<'_, Fixture> = Effects::new(&mut out, MachineId::Instance(InstanceId(4)), &mut present);
    s.step(&ev, &cx(), &mut fx);
    out.into_iter().map(|e| e.fx).collect()
}

/// One frame's tick.
pub(crate) fn tick() -> ScreenEvent<Fixture> {
    ScreenEvent::Tick(Tick { ms: 16, dt_us: 16_000 })
}

/// A key's press, as the dispatcher delivers it.
pub(crate) fn key(k: Key) -> ScreenEvent<Fixture> {
    key_sym(k, 0)
}

pub(crate) fn key_sym(k: Key, sym: u32) -> ScreenEvent<Fixture> {
    ScreenEvent::Input(InputEvent {
        at: Tick::default(),
        source: plx_machine::machine::Source::Script,
        kind: InputKind::Key { key: k, sym, wcode: 0, edge: plx_machine::machine::Edge::Down, at_edge: false },
    })
}

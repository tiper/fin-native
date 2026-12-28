//! **The player's overlays, as entries on the page's own `ModalStack`** (restructure spec §6.2
//! "Page-owned panels … Player: its four overlays", §9, phase 9).
//!
//! The track menu, the Info card, the Chapters strip and the `…` options popover were four
//! `Route::Player { overlay }` values driven by four arms of `app/run.rs`'s key ladder, over four
//! modules' worth of `static mut`. They became `AppArg` variants presented on the player
//! page's stack, mounted by the one `Mounter`, styled `PlayerPanel { survives_failure }`, and each
//! owning its panel's state as a field. The container owns the PHASE and the appear spring; the
//! surface owns input while it is `Opening | Open`.
//!
//! (The Info card and the Chapters strip are not overlays any more: they are sections of the player page
//! (`HudState::sections`), and the overlays left are Tracks, More and Timing.)
//!
//! **One screen type with an inner enum, not one type per panel**, because they differ only in which
//! panel they hold and share every rule that matters here: what a transport key does, how a held
//! direction is paced, when a panel dismisses itself, and how a decision reaches the loop. A copy
//! of those rules per panel is exactly the drift `overlay_swallows_key` was written to end.
//!
//! **The transport-key rule is the one behaviour a reader must not lose.** A viewer holding the
//! track menu open still expects PAUSE/PLAY to work, and the
//! panel to stay up (issue 28). While the ladder owned these keys that was expressed by
//! `overlay_swallows_key` answering `false` for exactly those three keys so the press FELL THROUGH
//! to the ordinary transport arms. A surface cannot fall through — the dispatcher hands it the key
//! and the ladder never sees it — so it FORWARDS instead: `PlayerReq::Transport`, which the loop
//! spends on the same toggle, leaving this panel untouched. `More` keeps the old
//! swallow-everything answer for the same reason it always did. `More`'s Quality row is a page
//! (`ui::page_stack`): BACK, LEFT at the edge and a title click pop it, RIGHT and OK push it, and
//! only BACK at the root dismisses; its replay canon carries the page path like Tracks'.
//!
//! **The `Focusable` half is real now (restructure phase 12, D2).** Each panel is the one menu component
//! ([`plx_ui::menu::Menu`], `Host::Video`: a flat card over the picture, no glass; morphs from its HUD button via
//! `Menu::set_video_morph` when opened from a visible control, else fades and rises), which answers the
//! Engine's query protocol (§7.1) over its real row geometry, and the card, its stack of pages, its sizing and its
//! radius are the component's, never this screen's; what stays here is the HUD's timing, the key ladder and the
//! transport keys. And [`PlayerOverlayScreen::step`] no
//! longer moves focus BY HAND: a direction falls through (`Handled::No`) to the engine's own
//! `neighbour`/`EdgeRule` unless this panel's own cadence gate is still waiting
//! ([`PANEL_REPEAT_MS`]) or the engine has just reached this panel's group EDGE and re-delivered
//! the key (`menu_key`, which feeds it to the menu component's one reader and acts on the answer — a
//! tab switch, or dropping focus onto the HUD tabs below). OK is answered the same way: the
//! engine's own `Activate`/press machinery (§7.4) fires `ScreenEvent::Activate`/`PressCommit`,
//! which [`PlayerOverlayScreen::activate`] spends. A click resolves against the real per-row hit
//! map [`PlayerOverlayScreen::draw`] registers, not a hand-rolled pixel scan.

use std::borrow::Cow;
use std::os::raw::c_int;

use crate::registry::{AppFx, AppLike, PlayerReq};
use plx_ui::consts;
use plx_ui::frame::Budget;
use plx_machine::machine::{
    Canon, Cx, Edge, Effects, EntryId, FocusKey, Fx, GroupId, Handled, InputKind, LogicalState,
    Machine, NavOp,
};
use plx_appkit::more_menu::Action as MoreAction;
use plx_ui::screen::{
    At, Dir, DrawFrame, FocusSource, Focusable, GroupSpec, HitSource, Placed, RenderStrategy,
    Screen, ScreenEvent, Step,
};
use plx_appkit::timing_capsule::{CapsuleOut, TimingCapsule};
use plx_ui::menu::{keyed, Event, Keyed, Out};
use plx_appkit::track_menu::TrackOk;

use super::HudPolicy;
use plx_ui::Rect;

use super::input::{HUD_LINGER_MS, HUD_MENU_MS};
use crate::registry::{RepeatGate, PANEL_REPEAT_MS};

/// The fields [`PlayerOverlayScreen::write`] canonicalises, for the recorder's shape pin (§5.4).
/// The selected ROW is in it deliberately: these panels' UP/DOWN changes nothing else in the app,
/// so without it a replay grades a panel opening and closing and nothing between.
///
/// `sel` is the highlighted row's index for every panel but the track menu and More, whose own
/// canons ([`plx_appkit::track_menu::TrackMenuState::canon`], [`plx_appkit::more_menu::MoreMenuState::canon`])
/// replace it: the track menu's `tab`, then for both the page-path depth, each pushed page's
/// `{page,return_key}` and the selected row's KEY.
pub const SHAPE: &str =
    "PlayerOverlayScreen{kind:str,sel:u32|Tracks:{tab:u32,depth:u32,pages:[{page:u32,return_key:u32}],key:u32}|More:{depth:u32,pages:[{page:u32,return_key:u32}],key:u32}}";

/// Which panel a [`PlayerOverlayArg`] names, and — since the argument is what the container holds
/// for the whole life of the entry — the identity `ScreenArg::same_instance` compares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverlayKind {
    /// The audio/subtitle picker (`appkit/track_menu.rs`). `tab` is the panel it opens on: the two
    /// on-screen discs open it directly on theirs.
    Tracks { tab: c_int },
    /// The `…` overflow popover (`appkit/more_menu.rs`). `page` opens it on a drill-in page
    /// instead of the root: Quality, focused on the active rung, is the failure read-out's recovery
    /// path (which is also why this is the one overlay whose style `survives_failure`); Speed is
    /// the `open_more` command's third address. `None` is the root.
    More { page: Option<plx_appkit::more_menu::MorePage> },
    /// The on-video Subtitle Timing capsule (`appkit/timing_capsule.rs`, plan `subtitle-menu-capsule`
    /// §4) — the Subtitles panel's Timing row hands off here
    /// (`appkit::track_menu::TrackOk::OpenTiming`) rather than stepping the offset itself. The only
    /// overlay whose [`Self::hud_policy`] is [`HudPolicy::Hidden`] — the capsule sits where the
    /// transport's caption band and scrubber would, so the two must never be up together.
    Timing,
    WatchParty,
}

impl OverlayKind {
    /// **One of every kind**, parameters at their plain-open value — the list every "each panel"
    /// census iterates (the heartbeat alphabet, `registry::every_surface_arg`, the surface
    /// navigation tests), so a new kind is added here once rather than to each of them.
    /// `every_kind_is_listed_once` fails to compile when a variant is added and not listed.
    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [OverlayKind; 4] = [
        OverlayKind::Tracks { tab: 0 },
        OverlayKind::More { page: None },
        OverlayKind::Timing,
        OverlayKind::WatchParty,
    ];

    /// The heartbeat's `overlay=` word. These spellings are the ones `tests/manifest.json`'s
    /// fps scenes select by; changing one silently disarms a scene rather than failing anything
    /// visible (§15.3). Since phase 10 item 4 they reach the heartbeat DIRECTLY — `app::overlay_word`
    /// is the topmost surface's own `Screen::name`, so there is no mapping table between this
    /// function and the printed line, and `app::heartbeat_word_tests` derives its alphabet by
    /// presenting every surface argument and reading the word back.
    /// **WHICH panel this is, with the parameter thrown away** — the identity
    /// `ScreenArg::same_instance` compares, and the reason it is not the whole `OverlayKind`.
    ///
    /// The two on-screen discs open the SAME track menu on their own tab, and the failure
    /// read-out opens the SAME `…` popover focused on the quality rung. So `tab` and `page` are
    /// a boot ADDRESS, not an identity — exactly as `AppArg::Settings`'s root page is — and a
    /// container that compared them would stack a second track menu on top of the first when the
    /// viewer moved from Subtitles to Audio.
    pub fn slot(self) -> u8 {
        match self {
            OverlayKind::Tracks { .. } => 0,
            OverlayKind::More { .. } => 1,
            OverlayKind::Timing => 2,
            OverlayKind::WatchParty => 3,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            OverlayKind::Tracks { .. } => "menu",
            OverlayKind::More { .. } => "more",
            OverlayKind::Timing => "timing",
            OverlayKind::WatchParty => "watch_party",
        }
    }

    /// **What this panel does to the transport HUD while it is up** (any phase but `Hidden` —
    /// `app::bridge::player_hud_policy`, plan `subtitle-menu-capsule` §4). Only the Timing capsule
    /// HIDES it: it sits at the caption's own band, over the scrubber, so the transport and the
    /// capsule must never both be drawn. The other panels leave it up and lift the captions clear
    /// of it — the same distinction their own `survives_failure`/`swallows_transport` answer for
    /// different questions.
    pub fn hud_policy(self) -> HudPolicy {
        match self {
            OverlayKind::Timing => HudPolicy::Hidden,
            OverlayKind::Tracks { .. } | OverlayKind::More { .. } | OverlayKind::WatchParty => HudPolicy::Lifted,
        }
    }

    /// **Does this panel keep the transport alive while a viewer reads it** (the per-frame
    /// `ExtendHud` of `PlayerOverlayScreen`'s `Tick`, and the ordinary linger a hand-off INTO it
    /// leaves behind)? Every panel that shows the HUD; never one that hides it, since extending a
    /// HUD it is hiding would fight [`HudPolicy::Hidden`].
    pub fn extends_hud(self) -> bool {
        self.hud_policy() != HudPolicy::Hidden
    }

    /// **Does this panel stay up over the terminal failure read-out?**
    ///
    /// Only the `…` popover, and the reason is the read-out's own escape: OK on a failed playback
    /// opens the shared quality ladder, so that panel must remain visible and drivable over the
    /// black failure ground. The other three are stale content about a stream that is not playing
    /// and are gone with the transport — the same rule `app/run.rs`'s `panels` guard applied when
    /// they were routes.
    pub fn survives_failure(self) -> bool {
        matches!(self, OverlayKind::More { .. })
    }

    /// **Does this panel swallow a TRANSPORT key rather than letting it reach the toggle?**
    ///
    /// The successor of `app::playback::overlay_swallows_key`'s `key` term, and the same answer:
    /// the modal panels let PAUSE/PLAY/PLAYPAUSE through and keep themselves up; `More` is
    /// deliberately excluded from that exception — it was reported and reproduced against
    /// the other panels, and its own arm never consulted the predicate at all.
    pub fn swallows_transport(self) -> bool {
        matches!(self, OverlayKind::More { .. })
    }
}

/// What the container is asked to present. The `host` is the player instance the panel reports back
/// to; it rides on the argument rather than being looked up, for `LibraryMenuArg`'s reason — the
/// entry outlives any one frame's idea of which page is on top.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PlayerOverlayArg {
    pub kind: OverlayKind,
}

impl LogicalState for PlayerOverlayArg {
    fn write(&self, c: &mut Canon) {
        c.u32(self.kind.slot() as u32);
        match self.kind {
            OverlayKind::Tracks { tab } => {
                c.u32(tab as u32);
            }
            OverlayKind::More { page } => {
                c.u8(match page {
                    None => 0,
                    Some(plx_appkit::more_menu::MorePage::Quality) => 1,
                    Some(plx_appkit::more_menu::MorePage::Speed) => 2,
                });
            }
            OverlayKind::Timing | OverlayKind::WatchParty => {}
        }
    }
    fn probe(&self, out: &mut String) {
        out.push_str(self.kind.word());
    }
}

/// The panel itself — the state four modules kept in `static mut`s until phase 9.
pub enum Panel {
    Tracks(plx_appkit::track_menu::TrackMenuState),
    More(plx_appkit::more_menu::MoreMenuState),
    Timing(TimingCapsule),
    Room(super::room_panel::RoomMenuState),
}

/// The HUD button a player menu grows out of and collapses back into (`Menu::set_video_morph`
/// + `Screen::opener` / `Z::OPENER` lift).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerMenuOpener {
    pub host: EntryId,
    pub elem: u32,
    pub rect: Rect,
    pub fill: Option<[f32; 4]>,
}

/// Both halves a player menu mount reads from the compiled HUD: `anchor` (the widened segment
/// rect that fixes settled placement under `Placement::PLAYER_MENU`) and `opener` (the single
/// button disc/pill the morph grows out of, `None` when opened with no HUD control on screen).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerMenuAnchor {
    pub anchor: Rect,
    pub opener: Option<PlayerMenuOpener>,
}

pub struct PlayerOverlayScreen {
    entry: EntryId,
    kind: OverlayKind,
    panel: Panel,
    opener: Option<PlayerMenuOpener>,
    /// The cadence a HELD direction walks this panel's list at. The loop's own client-side repeat
    /// timer used to do this at 110 ms for exactly these four panels; the dispatcher delivers the
    /// hardware's ~50 ms `Edge::Repeat` instead, so the surface applies the cadence itself
    /// ([`PANEL_REPEAT_MS`]).
    repeat: RepeatGate,
    /// The panel draws nothing this frame (a FAILED playback hides the content panels with the
    /// transport), so it must ask for no dim either. Resolved in `prepare`, which runs before the
    /// page pass the container paints dims in; `draw` is too late for that.
    suppressed: bool,
}

/// **"Your languages"**, in preference order, for the Subtitles menu's grouping
/// (`metadata::sub_layout::sub_sections`, plan `subtitle-menu-capsule` §2-3): the subtitle-language
/// preference this play resolved under (the show's own, else the account's —
/// `route::cur_sub_pref_lang`), then the playing audio's language, then the current subtitle's
/// own — each only if it names one. `ui/` never sees a Plex account type, only these codes.
fn subtitle_yours_langs(ps: &plx_media::route::PlaybackSession, meta: plx_data::metadata::MetadataView<'_>) -> Vec<String> {
    let mut yours = Vec::new();
    if let Some(pref) = plx_media::route::cur_sub_pref_lang(ps) {
        if !pref.trim().is_empty() {
            yours.push(pref.to_string());
        }
    }
    if let Some(item) = meta.playing() {
        let asid = plx_media::route::cur_audio_sid(ps);
        if let Some(a) = item.audio.iter().find(|s| s.id == asid) {
            if !a.lang_code.trim().is_empty() {
                yours.push(a.lang_code.clone());
            }
        }
        let ssid = plx_media::route::cur_sub_sid(ps);
        if let Some(s) = item.subs.iter().find(|s| s.id == ssid) {
            if !s.lang_code.trim().is_empty() {
                yours.push(s.lang_code.clone());
            }
        }
    }
    yours
}

/// The language the Search page opens on: the account's subtitle language, else the menu's own
/// "your languages" (the playing audio's, the current subtitle's), else English — the first that
/// can be searched (`subsearch::default_language`). The store folds it onto the two-letter code.
fn search_default_lang(ps: &plx_media::route::PlaybackSession, meta: plx_data::metadata::MetadataView<'_>) -> String {
    plx_data::subsearch::default_language(plx_media::route::cur_sub_pref_lang(ps), subtitle_yours_langs(ps, meta))
}

/// **The rect a menu opens beside**, handed to it once when it is mounted: the opener's rest rect,
/// widened across to the end of its segment, so the openers of one segment share the panel's edge.
/// Classic has one segment, the control row, end-aligned at `CTRL_RIGHT`, and every opener (the
/// Subtitles, Audio and `…` discs, and the failure read-out's quality entry that has no disc at
/// all) gets that row's rect: the panels settle where the fixed constants put them.
fn menu_anchor() -> Rect {
    plx_appkit::player_hud::classic::ctrl_row_hit_rect()
}

pub(crate) fn room_row(view: &plx_appkit::watch_party::PartyView, ps: &plx_media::route::PlaybackSession) -> Option<String> {
    let count = plx_appkit::watch_party::party_row(view).filter(|_| plx_appkit::watch_party::shareable(ps))?;
    Some(count.map_or_else(String::new, |count| plx_os::i18n::msg::watch_party_people(count as i64)))
}

impl PlayerOverlayScreen {
    /// Every panel here answers on exactly one focus group — see each menu's own `groups()`
    /// (restructure phase 12); this screen never holds more than one panel at a time, so there is
    /// no second id to reserve.
    const GROUP: GroupId = GroupId(0);

    /// [`Self::new_folded`] with the classic defaults: no search offer, the menus' own anchor, no folded row. The
    /// tests' host; the app mounts through [`Self::new_folded`] alone (`AppMounter::mount`).
    #[cfg(test)]
    pub fn new(ps: &plx_media::route::PlaybackSession, meta: plx_data::metadata::MetadataView<'_>, entry: EntryId, kind: OverlayKind) -> Self {
        Self::new_folded(ps, meta, entry, kind, false, None, Vec::new())
    }

    /// **The one constructor** (`AppMounter::mount`'s): the panel `kind` names, for a host that can run a subtitle
    /// search when `offer_search` (`MetadataLike::subtitle_search`; the Tracks panel is built offering it, never
    /// offered it later, `TrackMenuState::new_with`). `anchor` is the rect the player screen hands a menu to hang
    /// from, which it latches (`None`: [`menu_anchor`], classic's row; panels that are not menus ignore it). `folded`
    /// is what a More menu lists between Speed and Options ([`plx_appkit::more_menu::folded_rows`], which the app
    /// computes from the compiled package when the menu is asked for); the folded rows are the root's alone: Tracks,
    /// Timing and every other kind ignore them.
    pub fn new_folded(
        ps: &plx_media::route::PlaybackSession,
        meta: plx_data::metadata::MetadataView<'_>,
        entry: EntryId,
        kind: OverlayKind,
        offer_search: bool,
        anchor: Option<Rect>,
        folded: Vec<plx_appkit::more_menu::FoldedRow>,
    ) -> Self {
        Self::new_captured(ps, meta, entry, kind, offer_search, anchor, folded, &crate::registry::ScreenInputs::default())
    }

    pub fn new_captured(
        ps: &plx_media::route::PlaybackSession,
        meta: plx_data::metadata::MetadataView<'_>,
        entry: EntryId,
        kind: OverlayKind,
        offer_search: bool,
        anchor: Option<Rect>,
        folded: Vec<plx_appkit::more_menu::FoldedRow>,
        inputs: &crate::registry::ScreenInputs,
    ) -> Self {
        Self::new_captured_with_opener(ps, meta, entry, kind, offer_search, anchor, None, folded, inputs)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_captured_with_opener(
        ps: &plx_media::route::PlaybackSession,
        meta: plx_data::metadata::MetadataView<'_>,
        entry: EntryId,
        kind: OverlayKind,
        offer_search: bool,
        anchor: Option<Rect>,
        opener: Option<PlayerMenuOpener>,
        folded: Vec<plx_appkit::more_menu::FoldedRow>,
        inputs: &crate::registry::ScreenInputs,
    ) -> Self {
        let anchor = anchor.unwrap_or_else(menu_anchor);
        let panel = match kind {
            OverlayKind::Tracks { tab } => Panel::Tracks(plx_base::diag::spans::span("tmnew", || {
                use plx_plex::plex::session::{SubtitleBackgroundPref, SubtitleEdgePref, SubtitleFontPref, SubtitlePositionPref, SubtitleSizePref};
                let prefs = plx_appkit::track_menu::StylePrefs {
                    size: inputs.preference::<SubtitleSizePref>(),
                    position: inputs.preference::<SubtitlePositionPref>(),
                    font: inputs.preference::<SubtitleFontPref>(),
                    edge: inputs.preference::<SubtitleEdgePref>(),
                    background: inputs.preference::<SubtitleBackgroundPref>(),
                };
                let mut tracks = plx_appkit::track_menu::TrackMenuState::new_with_preferences(ps, meta, tab, subtitle_yours_langs(ps, meta), offer_search,
                                    prefs, inputs.system_face, anchor);
                if let Some(op) = opener {
                    tracks.set_morph_opener(op.rect, op.fill);
                }
                tracks
            })),
            // A quality entry is the ordinary menu under Force Direct Play, which offers no
            // Quality section so there is no rung to land on, and so is a Speed entry when the
            // playback takes one speed only: `MoreMenuState::new_on` falls back to the root.
            OverlayKind::More { page } => {
                let mut more = plx_appkit::more_menu::MoreMenuState::new_folded_with_quality(ps, page, folded, inputs.preference::<plx_plex::plex::session::QualityPref>(), anchor);
                more.offer_room(ps, room_row(&inputs.watch_party, ps));
                if let Some(op) = opener {
                    more.set_morph_opener(op.rect, op.fill);
                }
                Panel::More(more)
            }
            OverlayKind::WatchParty => {
                let mut room = super::room_panel::RoomMenuState::new(std::sync::Arc::clone(&inputs.watch_party), anchor);
                if let Some(op) = opener {
                    room.set_morph_opener(op.rect, op.fill);
                }
                Panel::Room(room)
            }
            OverlayKind::Timing => {
                let (lo, hi) = plx_media::player::subtitle_offset_range_ms();
                Panel::Timing(TimingCapsule::new(plx_media::player::subtitle_offset_ms(), lo, hi))
            }
        };
        let opener = (!matches!(kind, OverlayKind::Timing)).then_some(opener).flatten();
        Self {
            entry,
            kind,
            panel,
            opener,
            repeat: RepeatGate::IDLE,
            suppressed: false,
        }
    }

    pub fn kind(&self) -> OverlayKind {
        self.kind
    }

    /// **Re-address a panel that is already up.** The two disc icons open the one track menu on
    /// their own tab, so the second press has to move the tab of the entry that exists rather than
    /// present a second one — `same_instance` says they ARE the same instance, and this is the
    /// other half of that: what "the same instance, at a different address" does.
    pub fn retarget(&mut self, ps: &plx_media::route::PlaybackSession, meta: plx_data::metadata::MetadataView<'_>, kind: OverlayKind) {
        if kind.slot() != self.kind.slot() {
            return;
        }
        self.kind = kind;
        match (&mut self.panel, kind) {
            (Panel::Tracks(p), OverlayKind::Tracks { tab }) => p.focus_tab(ps, meta, tab),
            _ => {}
        }
    }

    pub fn panel(&self) -> &Panel {
        &self.panel
    }

    /// The highlighted row, for the focus probe — a READ of the cursor a key press moves, and the
    /// reason it exists: these panels' UP/DOWN changes nothing else, so without it the fingerprint
    /// records a panel opening and closing and nothing between.
    pub fn sel(&self) -> i32 {
        match &self.panel {
            Panel::Tracks(p) => p.sel(),
            Panel::More(p) => p.sel(),
            Panel::Room(p) => p.sel(),
            // Timing exposes no rows and no cursor — the capsule is driven entirely by its own
            // `key()`, never by the engine's focus movement.
            Panel::Timing(_) => 0,
        }
    }

    /// Resolve `/tmp/plxnative-menupick`'s second field to an absolute row: a plain row number
    /// parses as itself (the original contract); the Audio tab's `"boost"`/`"loudness"` are tried
    /// as NAMED targets through [`plx_appkit::track_menu::TrackMenuState::row_for_audio_target`].
    /// `None` when neither applies — an unparseable number, a name on the wrong tab, or an
    /// unrecognized name. The Subtitles tab's `"track:N"` is not a row at all (the track may sit
    /// on a page that is not showing): see [`Self::resolve_menupick_track`].
    pub fn resolve_menupick_row(&self, target: &str) -> Option<c_int> {
        if let Ok(row) = target.parse::<c_int>() {
            return Some(row);
        }
        match &self.panel {
            Panel::Tracks(p) => p.row_for_audio_target(target),
            _ => None,
        }
    }

    /// Resolve a `"track:N"` target of `/tmp/plxnative-menupick` to the subtitle's index in the
    /// item's list ([`plx_appkit::track_menu::TrackMenuState::sub_track_for_target`]) — root tracks
    /// first, then the ones behind Other languages. `None` for any other target.
    pub fn resolve_menupick_track(&self, target: &str) -> Option<usize> {
        match &self.panel {
            Panel::Tracks(p) => p.sub_track_for_target(target),
            _ => None,
        }
    }

    /// `submenuosc`'s read of the Tracks panel: `(tab, page depth, has Other languages)`; `None`
    /// when the panel on screen is not Tracks.
    pub fn tracks_probe(&self) -> Option<(c_int, usize, bool)> {
        match &self.panel {
            Panel::Tracks(p) => Some(p.osc_probe()),
            _ => None,
        }
    }

    /// `moreosc`'s read of the More panel: how many pages are pushed; `None` when the panel on
    /// screen is not More.
    pub fn more_probe(&self) -> Option<usize> {
        match &self.panel {
            Panel::More(p) => Some(p.osc_depth()),
            _ => None,
        }
    }

    /// `moreosc`'s cursor seat: put the More cursor on the Quality row so the next real RIGHT key
    /// enters it.
    /// `false` when the panel is not More or its root offers no Quality row (Force Direct Play).
    pub fn seat_more_quality(&mut self, ps: &plx_media::route::PlaybackSession) -> bool {
        match &mut self.panel {
            Panel::More(p) => {
                let key = plx_ui::form::FormId::key(&plx_appkit::more_menu::MoreRow::OpenQuality).0;
                p.step(ps, Event::Focused(key));
                p.menu().id_of(key).is_some()
            }
            _ => false,
        }
    }

    /// `submenuosc`'s cursor seat: put the Tracks cursor on `row` so the next real RIGHT key
    /// enters it. `false` when this page has no such row.
    pub fn seat_track_row(&mut self, row: plx_appkit::track_menu::TrackRow) -> bool {
        match &mut self.panel {
            Panel::Tracks(p) => p.focus_id(row),
            _ => false,
        }
    }

    /// **The headless pick of a named subtitle track**: commit the track at `i` by its own index
    /// ([`plx_appkit::track_menu::TrackMenuState::commit_sub_track`]), whatever page its row is on.
    /// Like [`Self::pick_track_row`] it leaves the panel on screen.
    pub fn pick_sub_track(
        &mut self,
        meta: plx_data::metadata::MetadataView<'_>,
        i: usize,
    ) -> Option<plx_appkit::track_menu::TrackCommit> {
        match &mut self.panel {
            Panel::Tracks(p) => match p.commit_sub_track(i, meta) {
                TrackOk::Commit { commit, .. } => Some(commit),
                TrackOk::Dismiss | TrackOk::OpenTiming | TrackOk::Inert | TrackOk::Navigated
                | TrackOk::Search(_) | TrackOk::Edge | TrackOk::OpenStyle => None,
            },
            _ => None,
        }
    }

    /// **The headless track pick** (`/tmp/plxnative-menupick=<tab>,<row>`): seat the cursor on
    /// `row` and confirm it, exactly as a viewer's DOWN…DOWN…OK would. It is a method rather than
    /// two calls at the trigger's site because the panel's state is an INSTANCE now — the trigger
    /// presents the surface and the body is mounted at nav commit, a frame later — so the loop
    /// reaches the cursor through the container or not at all.
    ///
    /// Dismissing afterwards is the caller's business, and deliberately is not done here: the
    /// trigger exists to leave the chosen track's panel on screen for a capture.
    pub fn pick_track_row(
        &mut self,
        ps: &plx_media::route::PlaybackSession,
        meta: plx_data::metadata::MetadataView<'_>,
        row: c_int,
    ) -> Option<plx_appkit::track_menu::TrackCommit> {
        if let Panel::Tracks(p) = &mut self.panel {
            p.focus_row(row);
            let key = p.menu().form().selected_key()?;
            return match p.step(ps, meta, Event::Ok(key.0)) {
                TrackOk::Commit { commit, .. } => Some(commit),
                TrackOk::Dismiss | TrackOk::OpenTiming | TrackOk::Inert | TrackOk::Navigated
                | TrackOk::Search(_) | TrackOk::Edge | TrackOk::OpenStyle => None,
            };
        }
        None
    }

    fn ask<H: AppLike>(fx: &mut Effects<'_, H>, req: PlayerReq) {
        fx.push(Fx::App(AppFx::Player(req)));
    }

    fn dismiss<H: AppLike>(&self, fx: &mut Effects<'_, H>) {
        fx.push(Fx::Nav(NavOp::Dismiss(self.entry)));
    }

    /// A direction moved this panel's cursor: the transport stays up for a MENU's read time, not
    /// the plain linger.
    fn moved<H: AppLike>(&self, fx: &mut Effects<'_, H>) {
        Self::ask(fx, PlayerReq::ExtendHud(HUD_MENU_MS));
    }

    /// This panel is going away by a viewer's own press: hand the transport the ordinary linger.
    fn closing<H: AppLike>(&self, fx: &mut Effects<'_, H>) {
        Self::ask(fx, PlayerReq::ExtendHud(HUD_LINGER_MS));
    }

    /// **Apply whatever the row `elem` decided, at once** (§7.4). Reached from a `Bare` row's
    /// (`Tracks`/`More`) key-down/pointer-click `Activate` and from the engine's press commit, both of which NAME the
    /// row: the panel's menu is stepped with `Event::Ok(elem)` (the title band's key pops a page) and this acts on its
    /// answer.
    fn activate<H: AppLike + crate::registry::MetadataLike>(
        &mut self,
        ps: &plx_media::route::PlaybackSession,
        cx: &Cx<'_, H>,
        elem: u32,
        fx: &mut Effects<'_, H>,
    ) {
        match &mut self.panel {
            Panel::Tracks(p) => match p.step(ps, H::metadata(cx), Event::Ok(elem)) {
                TrackOk::Commit { commit, keep_open } => {
                    fx.push(Fx::App(AppFx::Player(PlayerReq::CommitTrack(commit))));
                    if keep_open {
                        // a Style pick (or an audio toggle): the viewer is watching the change, so
                        // the transport keeps a menu's read time rather than starting to close
                        self.moved(fx);
                    } else {
                        self.dismiss(fx);
                        self.closing(fx);
                    }
                }
                TrackOk::Dismiss => {
                    self.dismiss(fx);
                    self.closing(fx);
                }
                // a dim row (Timing while subtitles are Off, a locked Style row): nothing happens and
                // the panel stays. A Nav row opened a page: the panel stays with its rows replaced.
                TrackOk::Inert | TrackOk::Navigated | TrackOk::Edge => self.moved(fx),
                // a search or a download: the store performs it, and the panel STAYS — the viewer
                // is watching the result land
                TrackOk::Search(cmd) => {
                    fx.push(Fx::App(AppFx::Store(
                        plx_data::stores::StoreId::SubtitleSearch,
                        plx_data::stores::StoreCmd::SubtitleSearch(cmd),
                    )));
                    self.moved(fx);
                }
                TrackOk::OpenStyle => {
                    // Style: close the panel, pause (the page covers the picture and the viewer resumes on
                    // their return), and ask for Settings' subtitle style page. It stands alone on the
                    // Settings surface, so its BACK lands back on the player.
                    self.dismiss(fx);
                    Self::ask(fx, PlayerReq::Transport(Some(false)));
                    fx.push(Fx::App(AppFx::Loop(crate::registry::LoopReq::OpenSettings(
                        crate::registry::SettingsPage::SubtitleStyle,
                    ))));
                    self.closing(fx);
                }
                TrackOk::OpenTiming => {
                    // The Tracks→Timing hand-off (plan §4): dismiss THIS entry and ask for a fresh
                    // `Timing` overlay. `open_player_overlay` sees a different slot
                    // (`OverlayKind::slot`) than the one being dismissed, so it presents a new
                    // entry rather than re-addressing this one. The ordinary linger is left only
                    // if the panel taking over keeps the HUD at all — the capsule hides it.
                    let next = OverlayKind::Timing;
                    self.dismiss(fx);
                    Self::ask(fx, PlayerReq::OpenOverlay(next));
                    if next.extends_hud() {
                        self.closing(fx);
                    }
                }
            },
            Panel::More(p) => match p.step(ps, Event::Ok(elem)) {
                // A folded row is a HUD command: More closes FIRST, then the app's one performer runs it, the
                // order the Tracks->Timing hand-off keeps, so a command that opens a panel or a section finds
                // the menu gone (`open_player_overlay` presents a fresh entry rather than re-addressing this one).
                Out::Picked(MoreAction::Hud(command)) => {
                    self.dismiss(fx);
                    Self::ask(fx, PlayerReq::Command(command));
                    self.closing(fx);
                }
                Out::Picked(MoreAction::OpenWatchParty) => {
                    self.dismiss(fx);
                    Self::ask(fx, PlayerReq::OpenOverlay(OverlayKind::WatchParty));
                    self.closing(fx);
                }
                Out::Picked(action) => {
                    self.dismiss(fx);
                    Self::ask(fx, PlayerReq::More(action));
                    self.closing(fx);
                }
                // the Quality row opened its page: the panel stays with its rows replaced
                Out::Moved => self.moved(fx),
                // a key that names no row only closes the menu
                Out::Dismiss => {
                    self.dismiss(fx);
                    self.closing(fx);
                }
                // a disabled row: nothing happens and the menu stays up
                Out::Stay | Out::Edge | Out::Stepped(..) => {}
            },
            Panel::Room(p) => match p.step(Event::Ok(elem)) {
                Out::Picked(act) => match super::room_panel::press_of(act, p.view()) {
                    Some(super::room_panel::Press::Room(request)) => {
                        fx.push(Fx::App(AppFx::WatchParty(request)));
                        self.moved(fx);
                    }
                    Some(super::room_panel::Press::Ask(ask)) => {
                        self.dismiss(fx);
                        Self::ask(fx, PlayerReq::AskRoom(ask));
                        self.closing(fx);
                    }
                    None => {}
                },
                Out::Moved => self.moved(fx),
                Out::Dismiss => {
                    self.dismiss(fx);
                    self.closing(fx);
                }
                // the room panel has no stepper row
                Out::Stay | Out::Edge | Out::Stepped(..) => {}
            },
            // Unreachable in practice: Timing publishes no focus group and no `ElemKind::Bare`
            // row (`Focusable::groups` answers empty, `key()` returns `Handled::Yes` for every
            // key before `Machine::step` ever reaches its `Activate`/`PressCommit` arms), so
            // nothing ever calls `activate()` while this variant is up. Exhaustiveness only.
            Panel::Timing(_) => {}
        }
    }

    /// **The menu's own keys** (BACK, and LEFT / RIGHT once the engine reached this panel's group EDGE and re-delivered
    /// them under `EdgeRule::Screen`, §7.3 step 3): read by the menu component's one reader ([`keyed`]) and fed to the
    /// panel's one `step`, and this acts on what it answers. BACK pops a page, else closes the panel (silently, as the
    /// old ladder did); LEFT pops a page; RIGHT enters a Nav row. What no row answers is [`TrackOk::Edge`] for Tracks,
    /// which spends it on the tab switch the keys re-address (LEFT shows Audio, RIGHT Subtitles); More has no tabs and
    /// leaves it. A held LEFT or RIGHT is swallowed by the reader: only the press acts.
    fn menu_key<H: AppLike + crate::registry::MetadataLike>(
        &mut self,
        ps: &plx_media::route::PlaybackSession,
        cx: &Cx<'_, H>,
        kind: &InputKind<u32>,
        back: bool,
        fx: &mut Effects<'_, H>,
    ) -> Handled {
        // BACK is classified by this screen (`consts::classify_input`, which reads the symbol and the scancode too):
        // it names the event itself. The directions the engine re-delivered at the edge are the reader's.
        fn read<Id>(back: bool, kind: &InputKind<u32>, focus: Option<u32>) -> Keyed<Id> {
            if back { Keyed::Event(Event::Back) } else { keyed(kind, focus) }
        }
        let focus = cx.focus.current.filter(|key| key.entry == self.entry).map(|key| key.elem);
        let closes = match &mut self.panel {
            Panel::Tracks(p) => match read(back, kind, focus) {
                Keyed::Event(ev) => {
                    let right = matches!(ev, Event::Right(_));
                    match p.step(ps, H::metadata(cx), ev) {
                        TrackOk::Edge => {
                            p.focus_tab(ps, H::metadata(cx), c_int::from(right));
                            false
                        }
                        answer => answer == TrackOk::Dismiss,
                    }
                }
                // a held LEFT or RIGHT, or a direction no row answers at the edge: answered, not a dead press
                Keyed::Swallow | Keyed::Pass => return Handled::Yes,
            },
            Panel::More(p) => match read(back, kind, focus) {
                Keyed::Event(ev) => matches!(p.step(ps, ev), Out::Dismiss),
                Keyed::Swallow | Keyed::Pass => return Handled::Yes,
            },
            Panel::Room(p) => match read(back, kind, focus) {
                Keyed::Event(ev) => matches!(p.step(ev), Out::Dismiss),
                Keyed::Swallow | Keyed::Pass => return Handled::Yes,
            },
            // the capsule owns every key itself (`key`, above): nothing reaches here
            Panel::Timing(_) => return Handled::Yes,
        };
        if closes {
            self.dismiss(fx);
        } else {
            self.moved(fx);
        }
        Handled::Yes
    }

    /// The one key ladder these panels share, for everything the ENGINE does not already resolve
    /// (§7.3 step 1). Transport keys always fall through here first (module doc) — the only keys
    /// this ladder still fully owns. A direction is paced by [`PANEL_REPEAT_MS`] and then handed
    /// to the engine's own `neighbour`/`EdgeRule` (`Handled::No`) unless the engine has already
    /// reached this panel's group edge and re-delivered it (`menu_key`, above). OK is likewise
    /// left to the engine's own `Activate`/press machinery (§7.4; see [`Self::activate`]). BACK
    /// dismisses — except on a Tracks or More sub-page, where it pops one page first (the root, and the
    /// other panels, dismiss). Tracks and More close silently, exactly as the old ladder did.
    fn key<H: AppLike + crate::registry::MetadataLike>(
        &mut self,
        ps: &plx_media::route::PlaybackSession,
        cx: &Cx<'_, H>,
        kind: &InputKind<u32>,
        key: consts::Key,
        edge: Edge,
        at_edge: bool,
        now: u32,
        fx: &mut Effects<'_, H>,
    ) -> Handled {
        use consts::Key;
        // Transport first, above every panel's own arms: this is the rule that outranks modality.
        if matches!(key, Key::Pause | Key::Play | Key::PlayPause) {
            if self.kind.swallows_transport() {
                return Handled::Yes;
            }
            if edge == Edge::Down {
                Self::ask(
                    fx,
                    PlayerReq::Transport(match key {
                        Key::Play => Some(true),
                        Key::Pause => Some(false),
                        _ => None,
                    }),
                );
            }
            return Handled::Yes;
        }
        // The Timing capsule owns every key itself — it has no focus group for the engine to
        // walk, so it never falls through to the directional block below and OK/BACK must not
        // reach `Machine::step`'s `Activate` arm either (the capsule has nothing for that
        // machinery to activate). The cadence is the SAME `RepeatGate` every other panel here
        // paces a held direction with — one admission rule, reused rather than a second copy of
        // it living in `appkit::timing_capsule`.
        if let Panel::Timing(cap) = &mut self.panel {
            match edge {
                Edge::Down => self.repeat.rearm(now),
                Edge::Repeat if !self.repeat.ready_every(now, PANEL_REPEAT_MS) => {
                    return Handled::Yes
                }
                Edge::Up => return Handled::Yes,
                _ => {}
            }
            match cap.key(key, edge, now) {
                Some(CapsuleOut::Step(v)) => {
                    Self::ask(
                        fx,
                        PlayerReq::CommitTrack(plx_appkit::track_menu::TrackCommit::SubtitleOffset(v)),
                    );
                }
                // The transport stays down after the capsule leaves — not asked for here, since a
                // pointer miss closes it without reaching this ladder; `PlayerScreen::set_hud_policy`
                // turns ANY close into a dismissed HUD on the frame the surface is gone.
                Some(CapsuleOut::Close) => self.dismiss(fx),
                Some(CapsuleOut::Bump) | None => {}
            }
            return Handled::Yes;
        }
        // A held direction is paced; a FRESH press is never swallowed by the cadence before it.
        let directional = matches!(key, Key::Up | Key::Down | Key::Left { .. } | Key::Right { .. });
        if directional {
            match edge {
                Edge::Down => self.repeat.rearm(now),
                Edge::Repeat if !self.repeat.ready_every(now, PANEL_REPEAT_MS) => {
                    return Handled::Yes
                }
                Edge::Up => return Handled::Yes,
                _ => {}
            }
            if at_edge {
                return self.menu_key(ps, cx, kind, false, fx);
            }
            // an interior move: let the engine's own `neighbour`/`EdgeRule` answer it (§7.3 steps
            // 2-3) rather than moving the panel's cursor by hand.
            return Handled::No;
        }
        if edge != Edge::Down {
            return Handled::Yes;
        }
        match key {
            // BACK on a Subtitles / Quality sub-page goes up one page; on a root it dismisses
            Key::Back => self.menu_key(ps, cx, kind, true, fx),
            // Not consumed here: the engine's own `Activate`/`PressArm` machinery answers OK by
            // the focused element's `ElemKind` (§7.4), and `Machine::step`'s `Activate`/
            // `PressCommit` arms below spend what it decided (`Self::activate`).
            Key::Ok => Handled::No,
            _ => Handled::Yes,
        }
    }
}

impl<H: crate::registry::PlayerLike + crate::registry::MetadataLike> Machine<H> for PlayerOverlayScreen {
    type Ev = ScreenEvent<H>;
    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) -> Handled {
        // The frame's publication of the playback session (spec §2.3): a screen reads the Player
        // machine's decisions here and asks for a change through an effect, never by writing them.
        let ps = H::session(cx);
        match ev {
            ScreenEvent::Mount => {
                match &mut self.panel {
                    Panel::Tracks(p) => { p.step(ps, H::metadata(cx), Event::Opening); }
                    Panel::More(p) => { p.step(ps, Event::Opening); }
                    Panel::Room(p) => { p.step(Event::Opening); }
                    Panel::Timing(_) => {}
                }
                Handled::No
            }
            ScreenEvent::Closing => {
                match &mut self.panel {
                    Panel::Tracks(p) => { p.step(ps, H::metadata(cx), Event::Closing); }
                    Panel::More(p) => { p.step(ps, Event::Closing); }
                    Panel::Room(p) => { p.step(Event::Closing); }
                    Panel::Timing(_) => {}
                }
                Handled::No
            }
            ScreenEvent::App(crate::registry::AppMsg::PlayerOverlayTrackRow(row)) => {
                if !self.seat_track_row(*row) { plx_base::eventlog::log("submenuosc: requested row is absent"); }
                Handled::Yes
            }
            ScreenEvent::App(crate::registry::AppMsg::PlayerOverlayQuality) => {
                if !self.seat_more_quality(ps) { plx_base::eventlog::log("moreosc: no Quality row"); }
                Handled::Yes
            }
            ScreenEvent::App(crate::registry::AppMsg::PlayerOverlayPick(target)) => {
                let commit = if let Some(i) = self.resolve_menupick_track(target) {
                    self.pick_sub_track(H::metadata(cx), i)
                } else if let Some(row) = self.resolve_menupick_row(target) {
                    self.pick_track_row(ps, H::metadata(cx), row)
                } else { None };
                if let Some(commit) = commit { Self::ask(fx, PlayerReq::CommitTrack(commit)); }
                else { plx_base::eventlog::log("menupick: target absent or already active — no commit"); }
                Handled::Yes
            }
            ScreenEvent::App(crate::registry::AppMsg::PlayerOverlayRetarget(kind)) => {
                self.retarget(ps, H::metadata(cx), *kind);
                Handled::Yes
            }
            ScreenEvent::Input(input) => {
                // The dispatcher's `machine::Key` is the four directions plus OK/BACK; the
                // transport alphabet this ladder turns on lives in `consts::Key`. Preserve the
                // canonical navigation key and consult raw fields only for `Other`.
                if let InputKind::Key {
                    key, sym, wcode, edge, at_edge,
                } = input.kind
                {
                    return self.key(ps, cx, &input.kind, consts::classify_input(key, sym, wcode), edge, at_edge, input.at.ms, fx);
                }
                // **An open panel owns the click and closes on it.** Four `modal_of` arms of
                // the loop's pointer path said this — "the transport is partly hidden while a
                // panel is up, so its rects must not be consulted" — and it is one answer here.
                // `More`'s rows are ACTIONS, so a click that lands on one COMMITS it first and a
                // click outside reports `None`; the other three simply dismiss.
                //
                // The dispatcher hands a `Click`/`Pointer` to the owner whatever its
                // `hit_source()` is. (This comment said `HitSource::Legacy`; this surface has
                // answered `HitSource::Engine` since phase 12's contract freeze, and the property
                // it relies on was never the Legacy answer but the delivery.)
                if let InputKind::Click { .. } | InputKind::Pointer { .. } = input.kind {
                    // The Engine's own hit map now resolves every row (`Focusable::place` below,
                    // `DrawFrame::stop` registered in `draw`): a hit delivers `Activate` directly
                    // (§7.5-7.6, spent by `Self::activate` the same as a key OK), a hover parks
                    // focus through the engine, and a miss reaches `Style::PlayerPanel`'s own
                    // `OnMiss::Dismiss` (`ui/containers/modal.rs`) — this arm no longer scans
                    // pixels or a panel's own cursor by hand.
                    return Handled::No;
                }
                Handled::No
            }
            ScreenEvent::FocusMoved { to, .. } => {
                // §7.3 step 5: the owner's `step` is the only place that mutates in response to a
                // move the engine made — the menu's cursor follows ([`Event::Focused`]), and the transport's
                // read time is extended exactly as a hand-moved cursor used to.
                match &mut self.panel {
                    Panel::Tracks(p) => {
                        p.step(ps, H::metadata(cx), Event::Focused(to.elem));
                    }
                    Panel::More(p) => {
                        p.step(ps, Event::Focused(to.elem));
                    }
                    Panel::Room(p) => {
                        p.step(Event::Focused(to.elem));
                    }
                    // Timing has no cursor the engine could have moved — its own `key()` owns
                    // every press and always returns `Handled::Yes`, so this arm is unreached for
                    // it in practice.
                    Panel::Timing(_) => {}
                }
                self.moved(fx);
                Handled::No
            }
            // A pointer click on ANY row (`Activate::Immediate`, every `Menu::stops` registration above) always applies at
            // once, on the row the event NAMES (the title band's key pops a page and acts on no row).
            ScreenEvent::Activate(elem) => {
                self.activate(ps, cx, *elem, fx);
                Handled::No
            }
            // the engine's key-OK press: on the row the engine has focused here
            ScreenEvent::PressCommit(_) => {
                if let Some(key) = cx.focus.current.filter(|key| key.entry == self.entry) {
                    self.activate(ps, cx, key.elem, fx);
                }
                Handled::No
            }
            ScreenEvent::Tick(tick) => {
                let dt = tick.dt();
                let mut installed = false;
                match &mut self.panel {
                    Panel::Tracks(p) => {
                        if let Some(view) = H::subtitle_search(cx) {
                            let (sid, rk) = (plx_media::route::cur_sid(ps), plx_media::route::cur_rk(ps));
                            // opened LAZILY: only once the viewer is on the Search pages, so opening
                            // the menu never puts a query to the server's subtitle agent. `Open` is
                            // idempotent for the same item, so re-sending it until the store's view
                            // catches up is harmless.
                            let ours = view.item().is_some_and(|item| plx_plex::plex::same_item(item, (sid, &rk)));
                            if p.wants_search() && !ours {
                                let lang = search_default_lang(ps, H::metadata(cx));
                                fx.push(Fx::App(AppFx::Store(
                                    plx_data::stores::StoreId::SubtitleSearch,
                                    plx_data::stores::StoreCmd::SubtitleSearch(
                                        plx_data::subsearch::SubSearchCmd::Open { sid, rk: rk.clone(), lang },
                                    ),
                                )));
                            }
                            // the store lands, polls an install and emits its requests only while it
                            // is pumped, and this panel is what pumps it
                            fx.push(Fx::App(AppFx::StoreWork(plx_data::stores::StoreWork::SubtitleSearch)));
                            p.set_search(view.snapshot_for(sid, &rk));
                            // the download landed: list it on the playing item, then select it by
                            // the same request a pick on its row makes, and close like any pick
                            if let Some((stream, commit)) = p.take_search_commit() {
                                fx.push(Fx::App(AppFx::Store(
                                    plx_data::stores::StoreId::Metadata,
                                    plx_data::stores::StoreCmd::Metadata(
                                        plx_data::stores::metadata::MetadataCmd::AppendPlayingSub { sid, rk, stream },
                                    ),
                                )));
                                Self::ask(fx, PlayerReq::CommitTrack(commit));
                                installed = true;
                            }
                        }
                        p.update(dt, cx.measure, ps, H::metadata(cx))
                    }
                    Panel::More(p) => {
                        p.offer_room(ps, room_row(&H::screen_inputs(cx).watch_party, ps));
                        p.update_with_quality(dt, cx.measure, ps, H::screen_inputs(cx).preference::<plx_plex::plex::session::QualityPref>())
                    }
                    Panel::Room(p) => p.update(dt, cx.measure, &H::screen_inputs(cx).watch_party),
                    Panel::Timing(p) => p.update(dt),
                }
                // The transport must not auto-hide out from under a panel a viewer is reading —
                // the rule `app/run.rs` kept as "keep the HUD alive while the track menu is open",
                // stated once here by the surface that IS open.
                // A panel that HIDES the HUD (the Timing capsule) does not share its read time.
                if installed {
                    self.dismiss(fx);
                    self.closing(fx);
                } else if self.kind.extends_hud() {
                    Self::ask(fx, PlayerReq::ExtendHud(HUD_LINGER_MS));
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

impl PlayerOverlayScreen {
    /// Every visible row registers its own stop (§7.6) — the same per-row geometry
    /// `Focusable::place` answers for focus movement, so the hit map and the focus engine agree on
    /// every rect. The menu component does the registration ([`plx_ui::menu::Menu::stops`], the one registration every
    /// popover shares); the paint happens first ([`plx_ui::menu::Menu::paint`]). Paint-free, so issue #162's pointer
    /// census runs it on the host.
    pub fn record_stops<H>(&self, f: &mut DrawFrame<'_, '_, H>)
    where
        H: crate::registry::PlayerLike + crate::registry::MetadataLike,
    {
        match &self.panel {
            Panel::Tracks(p) => p.menu().stops(f, self.entry),
            Panel::More(p) => p.menu().stops(f, self.entry),
            Panel::Room(p) => p.menu().stops(f, self.entry),
            // Timing owns its own key ladder and never asks the engine for focus, so it has no
            // per-row geometry to register — `draw`, below, paints the capsule itself.
            Panel::Timing(_) => {}
        }
    }
}

/// **Real per-row groups, delegated to whichever panel is ACTIVE** (restructure phase 12, D2 —
/// see `screens/player/mod.rs`'s own `Focusable` impl for the sibling case). Each panel's menu
/// ([`plx_ui::menu::Menu`]) answers over a SHARED reference — every method here is `&self`, and so is every method
/// on this screen's own `Focusable` impl (§7.1: "the engine never mutates a screen"). This
/// screen holds exactly one panel at a time, so there is no `Composed`/`layout()` here — that
/// trait concatenates SEVERAL simultaneous parts, and one instance's panels never coexist.
impl<H: crate::registry::PlayerLike + crate::registry::MetadataLike> Focusable<H> for PlayerOverlayScreen {
    fn groups(&self, cx: &Cx<'_, H>, out: &mut Vec<GroupSpec>) {
        match &self.panel {
            Panel::Tracks(p) => p.menu().groups(Self::GROUP, cx.measure, out),
            Panel::More(p) => p.menu().groups(Self::GROUP, cx.measure, out),
            Panel::Room(p) => p.menu().groups(Self::GROUP, cx.measure, out),
            // Timing declares no group at all — the capsule's own `key()` swallows every press
            // (`Handled::Yes`) before the engine's focus machinery ever sees one.
            Panel::Timing(_) => {}
        }
    }
    fn group_of(&self, key: &u32, _cx: &Cx<'_, H>) -> Option<GroupId> {
        match &self.panel {
            Panel::Tracks(p) => p.menu().group_of(key, Self::GROUP),
            Panel::More(p) => p.menu().group_of(key, Self::GROUP),
            Panel::Room(p) => p.menu().group_of(key, Self::GROUP),
            Panel::Timing(_) => None,
        }
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, _cx: &Cx<'_, H>) -> Step<u32> {
        match &self.panel {
            Panel::Tracks(p) => p.menu().neighbour(self.entry, key, dir),
            Panel::More(p) => p.menu().neighbour(self.entry, key, dir),
            Panel::Room(p) => p.menu().neighbour(self.entry, key, dir),
            Panel::Timing(_) => Step::Edge,
        }
    }
    fn place(&self, key: &u32, cx: &Cx<'_, H>, _at: At) -> Option<Placed> {
        match &self.panel {
            Panel::Tracks(p) => p.menu().place(key, cx.measure),
            Panel::More(p) => p.menu().place(key, cx.measure),
            Panel::Room(p) => p.menu().place(key, cx.measure),
            Panel::Timing(_) => None,
        }
    }
    fn reconcile(&self, want: FocusKey<u32>, _cx: &Cx<'_, H>) -> FocusKey<u32> {
        match &self.panel {
            Panel::Tracks(p) => p.menu().reconcile(self.entry, want, Self::GROUP),
            Panel::More(p) => p.menu().reconcile(self.entry, want, Self::GROUP),
            Panel::Room(p) => p.menu().reconcile(self.entry, want, Self::GROUP),
            Panel::Timing(_) => want,
        }
    }
    fn seat(&self, _g: GroupId, _from: Placed, _cx: &Cx<'_, H>) -> FocusKey<u32> {
        match &self.panel {
            Panel::Tracks(p) => p.menu().seat(self.entry),
            Panel::More(p) => p.menu().seat(self.entry),
            Panel::Room(p) => p.menu().seat(self.entry),
            Panel::Timing(_) => FocusKey { entry: self.entry, elem: 0 },
        }
    }
    /// **The ids are the active panel's own** (`TrackMenuState::a11y`, `MoreMenuState::a11y`), which answer for
    /// their rows; the host qualifies them with this screen's namespace, which is the default
    /// `Screen::a11y_ns` (there is no override): `name()`, the active panel's `OverlayKind::word()`
    /// — `menu` for the track menu, `more` for the More panel, `timing` for Timing. A `tracks.…`
    /// selector therefore finds nothing here; `tracks` is the standalone tracks panel's namespace
    /// (`tracks_panel.rs`). The projection is handed back owning its text. Timing declares no group and so names nothing; `a11y_find`
    /// stays the default walk over these two, which cannot disagree with them.
    fn a11y(&self, key: &u32, cx: &Cx<'_, H>) -> Option<plx_ui::a11y::A11y<'_>> {
        match &self.panel {
            Panel::Tracks(p) => {
                let row = p.a11y(key)?;
                // A track pick selects the part's streams on the PMS and a search result installs its subtitle on the
                // item (`TrackRow::writes_title`): those rows name the title playing. The rest of the menu names none.
                Some(match p.writes_title_at(key).then(|| super::playing_rk(H::session(cx))).flatten() {
                    Some(rk) => row.with_subject(rk),
                    None => row,
                })
            }
            Panel::More(p) => {
                let row = p.a11y(key)?;
                // A folded Previous, Next or From beginning plays a title: the row names the key its command plays,
                // read the way the performer reads it (`HudCommand::plays_rk`). A quality rung re-resolves the title
                // (`super::quality_pick_subject`), a retry of the failed request when the play failed. Every other row
                // (Stats, a speed) names none.
                let ps = H::session(cx);
                use plx_appkit::more_menu::Action;
                let subject = match p.action_at(key) {
                    Some(Action::Hud(command)) => command.plays_rk(ps),
                    Some(Action::SetQuality(_)) => super::quality_pick_subject(ps),
                    // exhaustive, so a new action cannot reach here without deciding whether it acts on a title
                    Some(Action::None | Action::ToggleStats | Action::SetSpeed(_) | Action::SendDiagnostics | Action::OpenWatchParty) | None => None,
                };
                Some(match subject {
                    Some(rk) => row.with_subject(rk),
                    None => row,
                })
            }
            Panel::Room(p) => p.a11y(key),
            Panel::Timing(_) => None,
        }
    }
    fn a11y_elems(&self, g: GroupId, _cx: &Cx<'_, H>, out: &mut Vec<u32>) {
        match &self.panel {
            Panel::Tracks(p) => p.a11y_elems(g, Self::GROUP, out),
            Panel::More(p) => p.a11y_elems(g, Self::GROUP, out),
            Panel::Room(p) => p.a11y_elems(g, Self::GROUP, out),
            Panel::Timing(_) => {}
        }
    }
}

impl LogicalState for PlayerOverlayScreen {
    fn write(&self, c: &mut Canon) {
        c.str(self.kind.word());
        match &self.panel {
            // the tab, the page path with each opener, and the selected row's KEY
            Panel::Tracks(p) => p.canon(c),
            // the Quality page's depth and opener, and the selected row's KEY
            Panel::More(p) => p.canon(c),
            Panel::Room(p) => p.canon(c),
            _ => {
                c.u32(self.sel() as u32);
            }
        }
    }
    fn probe(&self, out: &mut String) {
        out.push_str(self.kind.word());
    }
}

impl<H: crate::registry::PlayerLike + crate::registry::MetadataLike> Screen<H> for PlayerOverlayScreen {
    fn name(&self) -> &'static str {
        self.kind.word()
    }
    fn state(&self) -> &dyn LogicalState {
        self
    }
    fn crumb(&self, _cx: &Cx<'_, H>) -> Option<Cow<'_, str>> {
        None
    }
    fn prepare(&mut self, _b: &mut Budget, cx: &Cx<'_, H>) {
        self.suppressed = plx_appkit::player_hud::transport_hidden(&H::screen_inputs(cx).player_presentation)
            && !self.kind.survives_failure();
        // The first `update` is a frame behind the mount, so the root page's strings are queued
        // here for the open frame's drain instead (`plx_ui::menu::Menu::prepare`).
        if !self.suppressed {
            match &self.panel {
                Panel::Tracks(p) => p.menu().prepare(cx.measure),
                Panel::More(p) => p.menu().prepare(cx.measure),
                Panel::Room(p) => p.menu().prepare(cx.measure),
                Panel::Timing(_) => {}
            }
        }
    }
    /// **The panel's dim, through the container like every other surface's.** The menu component names its own weight
    /// (`Host::Video`'s [`plx_ui::menu::Shade`]) and the container paints it at the end of the player's page pass — over
    /// the transport and subtitles, under the panel — through the stack's one field, which has no page to read over the
    /// video plane and so stays the flat neutral ink (`Scrim::over_video`): the artwork's colour never casts on the
    /// player. The Timing capsule asks for none: it sits in the transport's own band and dims nothing.
    fn scrim(&self) -> plx_ui::screen::Scrim {
        if self.suppressed {
            return plx_ui::screen::Scrim::NONE;
        }
        match &self.panel {
            Panel::Tracks(p) => p.menu().scrim(),
            Panel::More(p) => p.menu().scrim(),
            Panel::Room(p) => p.menu().scrim(),
            // The capsule sits over the video in the transport's own band — no dim.
            Panel::Timing(_) => plx_ui::screen::Scrim::NONE,
        }
    }
    fn draw(&mut self, f: &mut DrawFrame<'_, '_, H>) {

        // Stale content panels are gone with the transport when a playback has FAILED; the `…`
        // popover is the deliberate exception, because the read-out opened it as its own recovery
        // path (`OverlayKind::survives_failure`).
        if plx_appkit::player_hud::transport_hidden(&H::screen_inputs(f.cx).player_presentation) && !self.kind.survives_failure() {
            return;
        }
        // The container owns the appear spring; `DrawFrame::page_alpha` IS `Surface::motion.appear`
        // for a surface, which is what the panels' own `Popover` used to hold.
        match &mut self.panel {
            Panel::Tracks(p) => p.menu().paint(f),
            Panel::More(p) => p.menu().paint(f),
            Panel::Room(p) => p.menu().paint(f),
            // Fixed y, never the live caption's own baseline — see `player_hud::CAPSULE_BOTTOM_Y`.
            Panel::Timing(p) => p.draw(plx_appkit::player_hud::CAPSULE_BOTTOM_Y, f.page_alpha),
        }
        self.record_stops(f);
    }
    fn render(&self) -> RenderStrategy {
        RenderStrategy::VideoPlane
    }
    fn focus_source(&self) -> FocusSource {
        FocusSource::Engine
    }
    fn hit_source(&self) -> HitSource {
        HitSource::Engine
    }
    /// **The pointer is held while the panel's card resizes or a page slides** (`ui::panel_motion`):
    /// the dispatcher swallows it before hit resolution, so a click on a row in motion is neither
    /// a hit on whatever sits under it nor a miss that would dismiss the surface.
    fn pointer_held(&self) -> bool {
        match &self.panel {
            Panel::Tracks(p) => p.menu().pointer_held(),
            Panel::More(p) => p.menu().pointer_held(),
            Panel::Room(p) => p.menu().pointer_held(),
            Panel::Timing(_) => false,
        }
    }
    fn opener(&self) -> Option<(EntryId, Option<FocusKey<u32>>)> {
        self.opener.map(|op| (op.host, Some(FocusKey { entry: op.host, elem: op.elem })))
    }
    fn opener_rect(&mut self, drawn: Rect) {
        match &mut self.panel {
            Panel::Tracks(p) => p.track_opener(drawn),
            Panel::More(p) => p.track_opener(drawn),
            Panel::Room(p) => p.track_opener(drawn),
            Panel::Timing(_) => {}
        }
    }
    fn opener_alpha(&self) -> f32 {
        match &self.panel {
            Panel::Tracks(p) => p.menu().opener_alpha(),
            Panel::More(p) => p.menu().opener_alpha(),
            Panel::Room(p) => p.menu().opener_alpha(),
            Panel::Timing(_) => 1.0,
        }
    }
    fn handed_back(&self) -> bool {
        match &self.panel {
            Panel::Tracks(p) => p.menu().handed_back(),
            Panel::More(p) => p.menu().handed_back(),
            Panel::Room(p) => p.menu().handed_back(),
            Panel::Timing(_) => false,
        }
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}
